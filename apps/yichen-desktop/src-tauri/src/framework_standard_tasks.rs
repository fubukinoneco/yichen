//! Standard views and original CAS controls over the one host PostgreSQL queue.
use std::sync::Arc;

use tauri::{AppHandle, Manager};
use yichen_contracts::{
    JobCancellation, JobRecord, JobState, StandardTaskAction, StandardTaskControlRequest,
    StandardTaskListRequest, StandardTaskOwnerDetail, StandardTaskProjection,
    StandardTaskReference, StandardTaskTypeDeclaration,
};
use yichen_jobs::{
    JobQueueError, JobQueueErrorKind, LocalTaskOwnerScope, PostgresJobQueue,
    StandardTaskOwnerAdapter, StandardTaskProviderError, StandardTaskProviderPage,
    StandardTaskProviderRegistration, can_resume_interrupted_pause,
};

use crate::auth::DesktopIdentityState;
use crate::diagnostics::support_log::{SchedulerOperation, SchedulerOutcome, process_log};
use crate::postgres::DesktopPostgresState;
use crate::standard_tasks::authenticated_task_owner;

pub(crate) const FRAMEWORK_TASK_PROVIDER: &str = "yichen.framework_jobs";
pub(crate) const FRAMEWORK_TASK_TYPE: &str = "yichen.framework_jobs.job";
pub(crate) const FRAMEWORK_TASK_ADAPTER: &str = "framework.postgres_jobs.v1";

pub(crate) fn registration(app: &AppHandle) -> Option<StandardTaskProviderRegistration> {
    app.try_state::<DesktopPostgresState>()?;
    Some(StandardTaskProviderRegistration {
        provider_id: FRAMEWORK_TASK_PROVIDER.to_owned(),
        display_name: "Framework Jobs".to_owned(),
        task_types: vec![StandardTaskTypeDeclaration {
            type_id: FRAMEWORK_TASK_TYPE.to_owned(),
            type_version: 1,
            owner_adapter: FRAMEWORK_TASK_ADAPTER.to_owned(),
            display_name: "System Job".to_owned(),
            actions: vec![
                StandardTaskAction::Pause,
                StandardTaskAction::Resume,
                StandardTaskAction::Cancel,
            ],
        }],
    })
}

pub(crate) struct FrameworkTaskOwnerAdapter {
    pub(crate) app: AppHandle,
}

impl FrameworkTaskOwnerAdapter {
    fn with_queue<T>(
        &self,
        scope: &LocalTaskOwnerScope,
        operation: impl FnOnce(&PostgresJobQueue, &str) -> Result<T, StandardTaskProviderError>,
    ) -> Result<T, StandardTaskProviderError> {
        let native = authenticated_task_owner(&self.app, scope)?;
        let identity = self.app.state::<DesktopIdentityState>();
        let database = identity
            .authenticated_workspace_database_context()
            .map_err(|_| StandardTaskProviderError::OwnerDenied)?
            .ok_or(StandardTaskProviderError::OwnerDenied)?;
        let postgres = self.app.state::<DesktopPostgresState>();
        if database.0 != native.owner_person_id
            || postgres
                .active_workspace_database_key()
                .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?
                .as_deref()
                != Some(database.1.as_str())
        {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        let queue = postgres
            .jobs_observation()
            .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?;
        let result = operation(&queue, &native.owner_person_id);
        if authenticated_task_owner(&self.app, scope)? != native
            || identity
                .authenticated_workspace_database_context()
                .map_err(|_| StandardTaskProviderError::OwnerDenied)?
                .as_ref()
                != Some(&database)
            || postgres
                .active_workspace_database_key()
                .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?
                .as_deref()
                != Some(database.1.as_str())
            || !Arc::ptr_eq(
                &queue,
                &postgres
                    .jobs_observation()
                    .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?,
            )
        {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        result
    }
}

impl StandardTaskOwnerAdapter for FrameworkTaskOwnerAdapter {
    fn supported_actions(&self) -> &[StandardTaskAction] {
        &[
            StandardTaskAction::Pause,
            StandardTaskAction::Resume,
            StandardTaskAction::Cancel,
        ]
    }

    fn list(
        &self,
        scope: &LocalTaskOwnerScope,
        provider: &StandardTaskProviderRegistration,
        request: &StandardTaskListRequest,
    ) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        if provider.provider_id != FRAMEWORK_TASK_PROVIDER
            || request
                .type_id
                .as_deref()
                .is_some_and(|id| id != FRAMEWORK_TASK_TYPE)
        {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        self.with_queue(scope, |queue, _| {
            let mut jobs = queue
                .observe_list(request.limit + 1)
                .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?;
            let has_more = jobs.len() > request.limit as usize;
            jobs.truncate(request.limit as usize);
            let tasks = jobs
                .into_iter()
                .map(|job| projection(scope, job))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(StandardTaskProviderPage { tasks, has_more })
        })
    }

    fn get(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        let job_id = reference_job_id(reference)?;
        self.with_queue(scope, |queue, _| {
            let job = queue
                .get(job_id)
                .map_err(queue_error)?
                .ok_or(StandardTaskProviderError::TaskNotFound)?;
            projection(scope, job)
        })
    }

    fn control(
        &self,
        scope: &LocalTaskOwnerScope,
        request: &StandardTaskControlRequest,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        let job_id = reference_job_id(&request.reference)?;
        let revision = original_revision(&request.expected_revision)?;
        let started = std::time::Instant::now();
        let result = self.with_queue(scope, |queue, person_id| {
            let now = crate::ipc::unix_time_ms()
                .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?;
            if request.action == StandardTaskAction::Cancel {
                crate::xingshi_formal::require_formal_cancel_evidence(&self.app, queue, job_id, revision)
                    .map_err(|code| match code {
                        "xingshi.formal.model_cancellation_unconfirmed" => StandardTaskProviderError::ActionUnavailable,
                        _ => StandardTaskProviderError::OwnerUnavailable,
                    })?;
            }
            let job = match request.action {
                StandardTaskAction::Pause => queue.request_pause(job_id, revision, now),
                StandardTaskAction::Resume => queue.resume(job_id, revision, now),
                StandardTaskAction::Cancel => queue.request_cancel(
                    job_id,
                    revision,
                    JobCancellation {
                        requested_by: person_id.to_owned(),
                        requested_at_unix_ms: now,
                        reason_key: Some("job.cancel.user".to_owned()),
                    },
                    now,
                ),
            }
            .map_err(queue_error)?;
            projection(scope, job)
        });
        if let Some(log) = process_log() {
            let operation = match request.action {
                StandardTaskAction::Pause => SchedulerOperation::FrameworkJobPause,
                StandardTaskAction::Resume => SchedulerOperation::FrameworkJobResume,
                StandardTaskAction::Cancel => SchedulerOperation::FrameworkJobCancel,
            };
            log.record_scheduler(
                operation,
                if result.is_ok() { SchedulerOutcome::Completed } else { SchedulerOutcome::Failed },
                started,
                None,
                result.as_ref().err().map(|error| error.code()),
            );
        }
        result
    }
}

fn reference_job_id(reference: &StandardTaskReference) -> Result<&str, StandardTaskProviderError> {
    reference
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
    if reference.provider_id != FRAMEWORK_TASK_PROVIDER
        || reference.type_id != FRAMEWORK_TASK_TYPE
        || reference.owner_locator.is_some()
    {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    Ok(&reference.task_ref)
}

fn original_revision(value: &str) -> Result<u64, StandardTaskProviderError> {
    let revision = value
        .strip_prefix("job:")
        .and_then(|digits| digits.parse::<u64>().ok())
        .filter(|revision| *revision > 0 && value == format!("job:{revision}"));
    revision.ok_or(StandardTaskProviderError::InvalidRequest)
}

fn queue_error(error: JobQueueError) -> StandardTaskProviderError {
    match error.kind() {
        JobQueueErrorKind::InvalidRecord => StandardTaskProviderError::InvalidRequest,
        JobQueueErrorKind::RevisionConflict | JobQueueErrorKind::DuplicateJob => {
            StandardTaskProviderError::RevisionConflict
        }
        JobQueueErrorKind::InvalidTransition | JobQueueErrorKind::LeaseRejected => {
            StandardTaskProviderError::ActionUnavailable
        }
        JobQueueErrorKind::StorageUnavailable => StandardTaskProviderError::OwnerUnavailable,
        JobQueueErrorKind::StorageIntegrity => StandardTaskProviderError::InvalidProjection,
    }
}

fn projection(
    scope: &LocalTaskOwnerScope,
    job: JobRecord,
) -> Result<StandardTaskProjection, StandardTaskProviderError> {
    job.validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    let actions = match job.state {
        JobState::Queued | JobState::PauseRequested => vec![StandardTaskAction::Cancel],
        JobState::Running => vec![StandardTaskAction::Pause, StandardTaskAction::Cancel],
        JobState::Paused => vec![StandardTaskAction::Resume, StandardTaskAction::Cancel],
        JobState::Interrupted if can_resume_interrupted_pause(&job) => {
            vec![StandardTaskAction::Resume]
        }
        _ => Vec::new(),
    };
    let terminal = matches!(
        job.state,
        JobState::Cancelled | JobState::Succeeded | JobState::Failed
    );
    let state = serde_json::to_value(job.state)
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    let result = StandardTaskProjection {
        schema_version: 1,
        provider_id: FRAMEWORK_TASK_PROVIDER.to_owned(),
        type_id: FRAMEWORK_TASK_TYPE.to_owned(),
        type_version: 1,
        task_ref: job.job_id.clone(),
        owner_locator: None,
        revision: format!("job:{}", job.revision),
        workspace_id: scope.workspace_id.clone(),
        title: job.job_type.clone(),
        state: state
            .as_str()
            .ok_or(StandardTaskProviderError::InvalidProjection)?
            .to_owned(),
        phase: job.current_step_id.clone(),
        terminal: Some(terminal),
        progress: Some(job.progress.clone()),
        available_actions: actions,
        receipt: None,
        created_at_unix_ms: Some(job.created_at_unix_ms),
        updated_at_unix_ms: Some(job.updated_at_unix_ms),
        owner_detail: Some(StandardTaskOwnerDetail::Framework { job }),
        presentation_provenance: None,
    };
    result
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        ErrorCategory, ErrorEnvelope, ErrorSeverity, JobStep, JobStepReplayPolicy, JobStepState,
        Retryability, TaskProgress, TraceContext,
    };

    fn original(state: JobState) -> JobRecord {
        let active = matches!(
            state,
            JobState::Running
                | JobState::Paused
                | JobState::PauseRequested
                | JobState::CancelRequested
                | JobState::Interrupted
        );
        let terminal = matches!(
            state,
            JobState::Succeeded | JobState::Failed | JobState::Cancelled
        );
        let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace");
        let error = (state == JobState::Failed).then(|| {
            ErrorEnvelope::new(
                "job.test_failure",
                ErrorCategory::Internal,
                "error.job.test_failure",
                Retryability::Manual,
                ErrorSeverity::Error,
                trace.trace_id.clone(),
            )
            .expect("original error")
        });
        JobRecord {
            trace,
            job_id: "original-pg-job".to_owned(),
            job_type: "xingshi.formal.weekly_journal".to_owned(),
            workspace_id: "original-business-workspace".to_owned(),
            created_by: "original-person".to_owned(),
            state,
            steps: vec![JobStep {
                step_id: "original-step".to_owned(),
                operation: "xingshi.formal.preflight".to_owned(),
                state: match state {
                    JobState::Running | JobState::PauseRequested | JobState::CancelRequested => {
                        JobStepState::Running
                    }
                    JobState::Paused => JobStepState::Paused,
                    JobState::Interrupted => JobStepState::Interrupted,
                    JobState::Succeeded => JobStepState::Succeeded,
                    JobState::Failed => JobStepState::Failed,
                    JobState::Cancelled => JobStepState::Cancelled,
                    _ => JobStepState::Pending,
                },
                replay_policy: JobStepReplayPolicy::Idempotent,
                checkpoint_ref: Some("original-checkpoint".to_owned()),
                attempt: u32::from(active || terminal),
                max_attempts: 3,
                progress: TaskProgress::new(0, None, None).expect("progress"),
                error: error.clone(),
                started_at_unix_ms: (active || terminal).then_some(10),
                finished_at_unix_ms: terminal.then_some(20),
            }],
            current_step_id: active.then(|| "original-step".to_owned()),
            progress: TaskProgress::new(0, None, None).expect("progress"),
            cancellation: matches!(state, JobState::CancelRequested | JobState::Cancelled).then(
                || JobCancellation {
                    requested_by: "original-person".to_owned(),
                    requested_at_unix_ms: 15,
                    reason_key: Some("job.cancel.user".to_owned()),
                },
            ),
            error,
            created_at_unix_ms: 10,
            updated_at_unix_ms: 20,
            revision: 7,
        }
    }

    #[test]
    fn framework_standard_projection_preserves_the_original_queue_record_and_only_real_actions() {
        let scope = LocalTaskOwnerScope {
            principal_id: "native-owner".to_owned(),
            workspace_id: "personal-source".to_owned(),
        };
        for (state, actions) in [
            (JobState::Created, vec![]),
            (JobState::Queued, vec![StandardTaskAction::Cancel]),
            (
                JobState::Running,
                vec![StandardTaskAction::Pause, StandardTaskAction::Cancel],
            ),
            (
                JobState::Paused,
                vec![StandardTaskAction::Resume, StandardTaskAction::Cancel],
            ),
            (JobState::PauseRequested, vec![StandardTaskAction::Cancel]),
            (JobState::CancelRequested, vec![]),
            (JobState::Interrupted, vec![StandardTaskAction::Resume]),
            (JobState::Succeeded, vec![]),
            (JobState::Failed, vec![]),
            (JobState::Cancelled, vec![]),
        ] {
            let job = original(state);
            let task = projection(&scope, job.clone()).expect("original queue projection");
            assert_eq!(task.task_ref, job.job_id);
            assert_eq!(
                task.owner_detail,
                Some(StandardTaskOwnerDetail::Framework { job })
            );
            assert_eq!(task.available_actions, actions);
            assert_eq!(
                task.terminal,
                Some(matches!(
                    state,
                    JobState::Succeeded | JobState::Failed | JobState::Cancelled
                ))
            );
            assert_eq!(task.revision, "job:7");
            assert_eq!(task.workspace_id, "personal-source");
            assert_eq!(
                task.progress
                    .as_ref()
                    .expect("original progress")
                    .total_units,
                None
            );
            assert!(task.receipt.is_none() && task.owner_locator.is_none());
        }
    }

    #[test]
    fn interrupted_control_only_exposes_resume_for_a_replayable_pause() {
        let scope = LocalTaskOwnerScope {
            principal_id: "native-owner".to_owned(),
            workspace_id: "personal-source".to_owned(),
        };
        let mut cancellation = original(JobState::Interrupted);
        cancellation.cancellation = original(JobState::CancelRequested).cancellation;
        let mut nonreplayable = original(JobState::Interrupted);
        nonreplayable.steps[0].replay_policy = JobStepReplayPolicy::NonReplayable;
        let mut exhausted = original(JobState::Interrupted);
        exhausted.steps[0].max_attempts = exhausted.steps[0].attempt;
        for held in [cancellation, nonreplayable, exhausted] {
            let task = projection(&scope, held.clone()).expect("interrupted job is observable");
            assert!(task.available_actions.is_empty());
            assert_eq!(task.owner_detail, Some(StandardTaskOwnerDetail::Framework { job: held }));
        }
    }

    #[test]
    fn framework_standard_controls_require_the_original_reference_and_canonical_cas_revision() {
        let mut reference = StandardTaskReference {
            schema_version: 1,
            provider_id: FRAMEWORK_TASK_PROVIDER.to_owned(),
            type_id: FRAMEWORK_TASK_TYPE.to_owned(),
            task_ref: "original-pg-job".to_owned(),
            owner_locator: None,
        };
        assert_eq!(reference_job_id(&reference), Ok("original-pg-job"));
        assert_eq!(original_revision("job:7"), Ok(7));
        for revision in [
            "7",
            "job:0",
            "job:07",
            "job:-1",
            "job:18446744073709551616",
            "owner:epoch:7",
        ] {
            assert_eq!(
                original_revision(revision),
                Err(StandardTaskProviderError::InvalidRequest)
            );
        }
        reference.owner_locator = Some("resource:7".to_owned());
        assert_eq!(
            reference_job_id(&reference),
            Err(StandardTaskProviderError::InvalidRequest)
        );
        reference.owner_locator = None;
        reference.type_id = "yichen.foreign.job".to_owned();
        assert_eq!(
            reference_job_id(&reference),
            Err(StandardTaskProviderError::InvalidRequest)
        );
    }
}
