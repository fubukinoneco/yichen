use yichen_contracts::{
    JobRecord, JobState, JobStep, JobStepReplayPolicy, JobStepState, TaskProgress, TraceContext,
};
use yichen_jobs::{JobQueueErrorKind, PostgresJobQueue};

use crate::model::FormalTaskKind;
use crate::{FormalRunRecord, XingshiFormalError, XingshiFormalErrorKind};

pub fn build_formal_job(
    run: &FormalRunRecord,
    trace: TraceContext,
    created_by: &str,
) -> Result<JobRecord, XingshiFormalError> {
    let operations: &[(&str, &str, JobStepReplayPolicy)] = match run.task_kind {
        FormalTaskKind::DailyEvent => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-source-manifest",
                "xingshi.formal.source_manifest",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-daily-event",
                "xingshi.formal.daily_event",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "04-commit",
                "xingshi.formal.commit",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "05-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-source-manifest",
                "xingshi.formal.source_manifest",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-daily-cognition-and-temporary-knowledge",
                "xingshi.formal.daily_cognition_and_temporary_knowledge",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "04-commit",
                "xingshi.formal.commit",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "05-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
        FormalTaskKind::DailyRelationshipAndOrganization => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-source-manifest",
                "xingshi.formal.source_manifest",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-daily-relationship-and-organization",
                "xingshi.formal.daily_relationship_and_organization",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "04-commit",
                "xingshi.formal.commit",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "05-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
        FormalTaskKind::MonthlyBackup => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-backup",
                "xingshi.formal.backup",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
        FormalTaskKind::WeeklyJournal => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-source-manifest",
                "xingshi.formal.source_manifest",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-weekly-journal-write",
                "xingshi.formal.weekly_journal_write",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "04-commit",
                "xingshi.formal.commit",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "05-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
        FormalTaskKind::MonthlyJournal => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-source-manifest",
                "xingshi.formal.source_manifest",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-monthly-journal-write",
                "xingshi.formal.monthly_journal_write",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "04-commit",
                "xingshi.formal.commit",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "05-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
        FormalTaskKind::YearlyJournal => &[
            (
                "01-preflight",
                "xingshi.formal.preflight",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "02-source-manifest",
                "xingshi.formal.source_manifest",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "03-yearly-journal-write",
                "xingshi.formal.yearly_journal_write",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "04-commit",
                "xingshi.formal.commit",
                JobStepReplayPolicy::Idempotent,
            ),
            (
                "05-finalize",
                "xingshi.formal.finalize",
                JobStepReplayPolicy::Idempotent,
            ),
        ],
    };
    let total = operations.len() as u64;
    let steps = operations
        .iter()
        .map(|(step_id, operation, replay_policy)| {
            Ok(JobStep {
                step_id: (*step_id).to_owned(),
                operation: (*operation).to_owned(),
                state: JobStepState::Pending,
                replay_policy: *replay_policy,
                checkpoint_ref: None,
                attempt: 0,
                max_attempts: 3,
                progress: TaskProgress::new(0, Some(1), None).map_err(contract)?,
                error: None,
                started_at_unix_ms: None,
                finished_at_unix_ms: None,
            })
        })
        .collect::<Result<Vec<_>, XingshiFormalError>>()?;
    let job = JobRecord {
        trace,
        job_id: run.job_id.clone(),
        job_type: format!("xingshi.formal.{}", run.task_kind.as_str()),
        workspace_id: run.workspace_id.clone(),
        created_by: created_by.to_owned(),
        state: JobState::Created,
        steps,
        current_step_id: None,
        progress: TaskProgress::new(0, Some(total), None).map_err(contract)?,
        cancellation: None,
        error: None,
        created_at_unix_ms: run.created_at_unix_ms,
        updated_at_unix_ms: run.created_at_unix_ms,
        revision: 1,
    };
    job.validate().map_err(contract)?;
    Ok(job)
}

pub fn enqueue_formal_job(
    queue: &PostgresJobQueue,
    run: &FormalRunRecord,
    trace: TraceContext,
    created_by: &str,
    now_unix_ms: u64,
) -> Result<JobRecord, XingshiFormalError> {
    if now_unix_ms < run.created_at_unix_ms {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    queue
        .enqueue(build_formal_job(run, trace, created_by)?, now_unix_ms)
        .map_err(|error| match error.kind() {
            JobQueueErrorKind::DuplicateJob | JobQueueErrorKind::RevisionConflict => {
                XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
            }
            JobQueueErrorKind::InvalidRecord | JobQueueErrorKind::InvalidTransition => {
                XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
            }
            JobQueueErrorKind::LeaseRejected => {
                XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition)
            }
            JobQueueErrorKind::StorageUnavailable => {
                XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
            }
            JobQueueErrorKind::StorageIntegrity => {
                XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
            }
        })
}

fn contract(_: yichen_contracts::ContractValidationError) -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{FormalRunStatus, FormalTaskKind};

    #[test]
    fn formal_job_uses_existing_replay_contracts() {
        let run = FormalRunRecord {
            source_selection: None,
            run_id: "run-1".to_owned(),
            job_id: "job-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::WeeklyJournal,
            period_key: "2026-W30".to_owned(),
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "manual".to_owned(),
            status: FormalRunStatus::Pending,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            graph_id: "default-memory".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id": "test", "model_id": "controlled"}),
            source_manifest_sha256: Some("c".repeat(64)),
            source_fingerprint_sha256: Some("c".repeat(64)),
            error_code: None,
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let job = build_formal_job(&run, trace, "person-1").expect("job");
        assert_eq!(job.steps.len(), 5);
        assert_eq!(
            job.steps
                .iter()
                .map(|step| step.step_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "01-preflight",
                "02-source-manifest",
                "03-weekly-journal-write",
                "04-commit",
                "05-finalize",
            ]
        );
        assert!(
            job.steps
                .iter()
                .all(|step| step.replay_policy == JobStepReplayPolicy::Idempotent)
        );
        assert!(job.steps.iter().all(|step| step.checkpoint_ref.is_none()));
        assert!(job.validate().is_ok());
    }

    #[test]
    fn daily_cognition_uses_one_long_running_business_step() {
        let run = FormalRunRecord {
            source_selection: None,
            run_id: "run-reflection".to_owned(),
            job_id: "job-reflection".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
            period_key: "2026-08-27".to_owned(),
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "scheduled".to_owned(),
            status: FormalRunStatus::Pending,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            graph_id: "default-memory".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id": "test", "model_id": "controlled"}),
            source_manifest_sha256: Some("c".repeat(64)),
            source_fingerprint_sha256: Some("c".repeat(64)),
            error_code: None,
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        };
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let job = build_formal_job(&run, trace, "person-1").expect("daily job");
        assert_eq!(
            job.steps
                .iter()
                .map(|step| (step.step_id.as_str(), step.operation.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("01-preflight", "xingshi.formal.preflight"),
                ("02-source-manifest", "xingshi.formal.source_manifest"),
                (
                    "03-daily-cognition-and-temporary-knowledge",
                    "xingshi.formal.daily_cognition_and_temporary_knowledge",
                ),
                ("04-commit", "xingshi.formal.commit"),
                ("05-finalize", "xingshi.formal.finalize"),
            ]
        );
        assert!(
            job.steps
                .iter()
                .all(|step| step.replay_policy == JobStepReplayPolicy::Idempotent)
        );
    }
}
