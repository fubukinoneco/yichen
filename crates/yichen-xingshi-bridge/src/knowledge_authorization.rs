use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Mutex;

use yichen_contracts::{
    ConfirmationBinding, JobRecord, JobState, XINGSHI_KNOWLEDGE_REVIEW_MAX_ITEMS,
    XingshiKnowledgeReviewAction, XingshiKnowledgeReviewBatchRequest,
    XingshiKnowledgeReviewBatchResult,
};

use crate::{PostgresXingshiKnowledgeStore, XingshiKnowledgeError};

const USER_GRANT_MAX_LIFETIME_MS: u64 = 86_400_000;
const SCHEDULED_GRANT_MAX_LIFETIME_MS: u64 = 600_000;
const SCHEDULED_JOB_TYPE: &str = "xingshi.knowledge_review_schedule";
const SCHEDULED_STEP_OPERATION: &str = "xingshi.knowledge_review";
const USER_TARGET_TYPE: &str = "xingshi.knowledge_review_llm";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnowledgeReviewGrantSource {
    UserConfirmedBatch,
    ScheduledJobRun,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeReviewGrantSummary {
    pub authorization_id: String,
    pub workspace_id: String,
    pub source: KnowledgeReviewGrantSource,
    pub candidate_count: u32,
    pub allow_approve: bool,
    pub allow_reject: bool,
    pub expires_at_unix_ms: u64,
}

struct Grant {
    summary: KnowledgeReviewGrantSummary,
    candidates: BTreeMap<u64, u64>,
}

#[derive(Default)]
pub struct KnowledgeReviewAuthorizationGate {
    grants: Mutex<BTreeMap<String, Grant>>,
}

impl KnowledgeReviewAuthorizationGate {
    #[allow(clippy::too_many_arguments)]
    pub fn issue_user_batch(
        &self,
        confirmation: &ConfirmationBinding,
        workspace_id: &str,
        candidates: &[(u64, u64)],
        allow_approve: bool,
        allow_reject: bool,
        issued_at_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<KnowledgeReviewGrantSummary, KnowledgeReviewAuthorizationError> {
        confirmation
            .validate()
            .map_err(|_| auth_error(KnowledgeReviewAuthorizationErrorKind::InvalidRequest))?;
        if confirmation.target_type != USER_TARGET_TYPE {
            return Err(auth_error(
                KnowledgeReviewAuthorizationErrorKind::AuthorizationRejected,
            ));
        }
        self.issue(
            confirmation.plan_id.clone(),
            workspace_id,
            candidates,
            allow_approve,
            allow_reject,
            issued_at_unix_ms,
            expires_at_unix_ms,
            USER_GRANT_MAX_LIFETIME_MS,
            KnowledgeReviewGrantSource::UserConfirmedBatch,
        )
    }

    pub fn issue_scheduled_run(
        &self,
        job: &JobRecord,
        candidates: &[(u64, u64)],
        allow_approve: bool,
        allow_reject: bool,
        issued_at_unix_ms: u64,
        expires_at_unix_ms: u64,
    ) -> Result<KnowledgeReviewGrantSummary, KnowledgeReviewAuthorizationError> {
        job.validate()
            .map_err(|_| auth_error(KnowledgeReviewAuthorizationErrorKind::InvalidRequest))?;
        let scheduled = job.state == JobState::Running
            && job.job_type == SCHEDULED_JOB_TYPE
            && job.current_step_id.as_ref().is_some_and(|step_id| {
                job.steps.iter().any(|step| {
                    &step.step_id == step_id && step.operation == SCHEDULED_STEP_OPERATION
                })
            });
        if !scheduled {
            return Err(auth_error(
                KnowledgeReviewAuthorizationErrorKind::ScheduledProofRejected,
            ));
        }
        self.issue(
            format!("{}-run-{}", job.job_id, job.revision),
            &job.workspace_id,
            candidates,
            allow_approve,
            allow_reject,
            issued_at_unix_ms,
            expires_at_unix_ms,
            SCHEDULED_GRANT_MAX_LIFETIME_MS,
            KnowledgeReviewGrantSource::ScheduledJobRun,
        )
    }

    pub fn consume(
        &self,
        authorization_id: &str,
        request: &XingshiKnowledgeReviewBatchRequest,
        now_unix_ms: u64,
    ) -> Result<KnowledgeReviewGrantSummary, KnowledgeReviewAuthorizationError> {
        request
            .validate()
            .map_err(|_| auth_error(KnowledgeReviewAuthorizationErrorKind::InvalidRequest))?;
        let grant = self
            .grants
            .lock()
            .map_err(|_| auth_error(KnowledgeReviewAuthorizationErrorKind::StateUnavailable))?
            .remove(authorization_id)
            .ok_or_else(|| {
                auth_error(KnowledgeReviewAuthorizationErrorKind::AuthorizationRejected)
            })?;
        let request_candidates = request
            .items
            .iter()
            .map(|item| (item.pending_id, item.expected_revision))
            .collect::<BTreeMap<_, _>>();
        let action_allowed = request.items.iter().all(|item| match item.action {
            XingshiKnowledgeReviewAction::Approve => grant.summary.allow_approve,
            XingshiKnowledgeReviewAction::Reject => grant.summary.allow_reject,
        });
        if grant.summary.workspace_id != request.workspace_id
            || now_unix_ms > grant.summary.expires_at_unix_ms
            || request_candidates != grant.candidates
            || !action_allowed
        {
            return Err(auth_error(
                KnowledgeReviewAuthorizationErrorKind::AuthorizationRejected,
            ));
        }
        Ok(grant.summary)
    }

    pub fn clear(&self) -> Result<(), KnowledgeReviewAuthorizationError> {
        self.grants
            .lock()
            .map_err(|_| auth_error(KnowledgeReviewAuthorizationErrorKind::StateUnavailable))?
            .clear();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn issue(
        &self,
        authorization_id: String,
        workspace_id: &str,
        candidates: &[(u64, u64)],
        allow_approve: bool,
        allow_reject: bool,
        issued_at_unix_ms: u64,
        expires_at_unix_ms: u64,
        max_lifetime_ms: u64,
        source: KnowledgeReviewGrantSource,
    ) -> Result<KnowledgeReviewGrantSummary, KnowledgeReviewAuthorizationError> {
        let sorted = candidates.iter().copied().collect::<BTreeSet<_>>();
        if authorization_id.is_empty()
            || workspace_id.is_empty()
            || candidates.is_empty()
            || candidates.len() > XINGSHI_KNOWLEDGE_REVIEW_MAX_ITEMS
            || sorted.len() != candidates.len()
            || candidates.windows(2).any(|pair| pair[0].0 >= pair[1].0)
            || sorted
                .iter()
                .any(|(id, revision)| *id == 0 || *revision == 0)
            || !(allow_approve || allow_reject)
            || issued_at_unix_ms == 0
            || expires_at_unix_ms <= issued_at_unix_ms
            || expires_at_unix_ms - issued_at_unix_ms > max_lifetime_ms
        {
            return Err(auth_error(
                KnowledgeReviewAuthorizationErrorKind::InvalidRequest,
            ));
        }
        let summary = KnowledgeReviewGrantSummary {
            authorization_id: authorization_id.clone(),
            workspace_id: workspace_id.to_owned(),
            source,
            candidate_count: candidates.len() as u32,
            allow_approve,
            allow_reject,
            expires_at_unix_ms,
        };
        let mut grants = self
            .grants
            .lock()
            .map_err(|_| auth_error(KnowledgeReviewAuthorizationErrorKind::StateUnavailable))?;
        if grants.contains_key(&authorization_id) {
            return Err(auth_error(
                KnowledgeReviewAuthorizationErrorKind::AuthorizationConflict,
            ));
        }
        grants.insert(
            authorization_id,
            Grant {
                summary: summary.clone(),
                candidates: sorted.into_iter().collect(),
            },
        );
        Ok(summary)
    }
}

impl PostgresXingshiKnowledgeStore {
    pub fn review_authorized(
        &self,
        gate: &KnowledgeReviewAuthorizationGate,
        authorization_id: &str,
        request: &XingshiKnowledgeReviewBatchRequest,
        now_unix_ms: u64,
    ) -> Result<XingshiKnowledgeReviewBatchResult, AuthorizedKnowledgeReviewError> {
        gate.consume(authorization_id, request, now_unix_ms)
            .map_err(AuthorizedKnowledgeReviewError::Authorization)?;
        self.review_batch(request)
            .map_err(AuthorizedKnowledgeReviewError::Knowledge)
    }
}

pub enum AuthorizedKnowledgeReviewError {
    Authorization(KnowledgeReviewAuthorizationError),
    Knowledge(XingshiKnowledgeError),
}

impl fmt::Debug for AuthorizedKnowledgeReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Authorization(error) => {
                formatter.debug_tuple("Authorization").field(error).finish()
            }
            Self::Knowledge(error) => formatter.debug_tuple("Knowledge").field(error).finish(),
        }
    }
}

impl fmt::Display for AuthorizedKnowledgeReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen authorized knowledge review failed")
    }
}

impl std::error::Error for AuthorizedKnowledgeReviewError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnowledgeReviewAuthorizationErrorKind {
    InvalidRequest,
    AuthorizationRejected,
    ScheduledProofRejected,
    AuthorizationConflict,
    StateUnavailable,
}

pub struct KnowledgeReviewAuthorizationError {
    kind: KnowledgeReviewAuthorizationErrorKind,
}

impl KnowledgeReviewAuthorizationError {
    #[must_use]
    pub const fn kind(&self) -> KnowledgeReviewAuthorizationErrorKind {
        self.kind
    }
}

impl fmt::Debug for KnowledgeReviewAuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KnowledgeReviewAuthorizationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for KnowledgeReviewAuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen knowledge review authorization error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for KnowledgeReviewAuthorizationError {}

const fn auth_error(
    kind: KnowledgeReviewAuthorizationErrorKind,
) -> KnowledgeReviewAuthorizationError {
    KnowledgeReviewAuthorizationError { kind }
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        JobStep, JobStepReplayPolicy, JobStepState, TaskProgress, TraceContext,
        XingshiKnowledgeReviewItem,
    };

    use super::*;

    #[test]
    fn confirmed_grant_is_exact_and_consumed_on_first_attempt() {
        let gate = KnowledgeReviewAuthorizationGate::default();
        let confirmation = ConfirmationBinding {
            plan_id: "llm-review-plan-1".to_owned(),
            plan_version: 1,
            target_type: USER_TARGET_TYPE.to_owned(),
            target_id: "pending-selection-1".to_owned(),
            expected_revision: None,
        };
        gate.issue_user_batch(
            &confirmation,
            "workspace-main",
            &[(1, 2)],
            true,
            false,
            100,
            200,
        )
        .expect("grant");
        let request = review_request(XingshiKnowledgeReviewAction::Approve);
        gate.consume("llm-review-plan-1", &request, 150)
            .expect("consume exact grant");
        assert_eq!(
            gate.consume("llm-review-plan-1", &request, 151)
                .expect_err("grant cannot be reused")
                .kind(),
            KnowledgeReviewAuthorizationErrorKind::AuthorizationRejected
        );
    }

    #[test]
    fn scheduled_grant_requires_a_current_matching_job_step() {
        let gate = KnowledgeReviewAuthorizationGate::default();
        let mut job = scheduled_job();
        job.state = JobState::Queued;
        job.current_step_id = None;
        job.steps[0].state = JobStepState::Pending;
        job.steps[0].started_at_unix_ms = None;
        assert_eq!(
            gate.issue_scheduled_run(&job, &[(1, 2)], true, false, 100, 200)
                .expect_err("queued job is not proof")
                .kind(),
            KnowledgeReviewAuthorizationErrorKind::ScheduledProofRejected
        );
        let job = scheduled_job();
        let grant = gate
            .issue_scheduled_run(&job, &[(1, 2)], true, false, 100, 200)
            .expect("running scheduled grant");
        assert_eq!(grant.source, KnowledgeReviewGrantSource::ScheduledJobRun);
    }

    fn review_request(action: XingshiKnowledgeReviewAction) -> XingshiKnowledgeReviewBatchRequest {
        XingshiKnowledgeReviewBatchRequest {
            workspace_id: "workspace-main".to_owned(),
            items: vec![XingshiKnowledgeReviewItem {
                pending_id: 1,
                expected_revision: 2,
                action,
            }],
            reviewed_at_unix_ms: 150,
        }
    }

    fn scheduled_job() -> JobRecord {
        JobRecord {
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            job_id: "scheduled-review-1".to_owned(),
            job_type: SCHEDULED_JOB_TYPE.to_owned(),
            workspace_id: "workspace-main".to_owned(),
            created_by: "person-1".to_owned(),
            state: JobState::Running,
            steps: vec![JobStep {
                step_id: "review-step".to_owned(),
                operation: SCHEDULED_STEP_OPERATION.to_owned(),
                state: JobStepState::Running,
                replay_policy: JobStepReplayPolicy::NonReplayable,
                checkpoint_ref: None,
                attempt: 1,
                max_attempts: 1,
                progress: TaskProgress::new(0, Some(1), None).expect("progress"),
                error: None,
                started_at_unix_ms: Some(100),
                finished_at_unix_ms: None,
            }],
            current_step_id: Some("review-step".to_owned()),
            progress: TaskProgress::new(0, Some(1), None).expect("progress"),
            cancellation: None,
            error: None,
            created_at_unix_ms: 90,
            updated_at_unix_ms: 100,
            revision: 1,
        }
    }
}
