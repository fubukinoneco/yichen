#![forbid(unsafe_code)]

use yichen_contracts::{JobRecord, JobState, JobStepReplayPolicy, JobStepState};

mod executor;
mod queue;
mod standard_provider;

pub use executor::{
    JobCleanupReason, JobControl, JobExecutionContext, JobExecutionLeaseGuard, JobExecutor,
    JobExecutorError, JobExecutorErrorKind, JobHandlerRegistry, JobStepDiagnostic, JobStepHandler,
    JobStepOutcome, JobWorkerPool,
};
pub use queue::{
    JobObservationError, JobQueueError, JobQueueErrorKind, PostgresJobQueue,
    StoppedJobCancellationDisposition, can_resume_interrupted_pause, cancel_job_record_after_worker_stop,
    effect_checkpoint_binding, effect_checkpoint_revision, has_pending_effect_dispatch, job_migration_set,
};
pub use standard_provider::{
    LocalTaskOwnerScope, StandardTaskOwnerAdapter, StandardTaskProviderError,
    StandardTaskProviderPage, StandardTaskProviderRegistration, StandardTaskProviderRegistry,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobRecoveryDisposition {
    NotInterrupted,
    ResumeIdempotentStep,
    ResumeFromCheckpoint,
    FailAndRequireNewRequest,
}

/// Classifies the generic replay policy, not authority to reissue an effect.
/// A job with unresolved effect dispatch must remain on its hold regardless.
pub fn classify_recovery(job: &JobRecord) -> JobRecoveryDisposition {
    if job.state != JobState::Interrupted {
        return JobRecoveryDisposition::NotInterrupted;
    }
    let Some(current_step_id) = &job.current_step_id else {
        return JobRecoveryDisposition::FailAndRequireNewRequest;
    };
    let Some(step) = job
        .steps
        .iter()
        .find(|step| &step.step_id == current_step_id)
    else {
        return JobRecoveryDisposition::FailAndRequireNewRequest;
    };
    if step.state != JobStepState::Interrupted {
        return JobRecoveryDisposition::FailAndRequireNewRequest;
    }
    match step.replay_policy {
        JobStepReplayPolicy::Idempotent => JobRecoveryDisposition::ResumeIdempotentStep,
        JobStepReplayPolicy::Checkpointed if step.checkpoint_ref.is_some() => {
            JobRecoveryDisposition::ResumeFromCheckpoint
        }
        JobStepReplayPolicy::Checkpointed | JobStepReplayPolicy::NonReplayable => {
            JobRecoveryDisposition::FailAndRequireNewRequest
        }
    }
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{JobCancellation, JobStep, TaskProgress, TraceContext};

    use super::*;

    fn interrupted(policy: JobStepReplayPolicy, checkpoint_ref: Option<&str>) -> JobRecord {
        JobRecord {
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            job_id: "job-01".to_owned(),
            job_type: "resource.scan".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            created_by: "person-01".to_owned(),
            state: JobState::Interrupted,
            steps: vec![JobStep {
                step_id: "step-01".to_owned(),
                operation: "resource.scan".to_owned(),
                state: JobStepState::Interrupted,
                replay_policy: policy,
                checkpoint_ref: checkpoint_ref.map(str::to_owned),
                attempt: 1,
                max_attempts: 3,
                progress: TaskProgress::new(2, Some(10), None).expect("progress"),
                error: None,
                started_at_unix_ms: Some(1),
                finished_at_unix_ms: None,
            }],
            current_step_id: Some("step-01".to_owned()),
            progress: TaskProgress::new(2, Some(10), None).expect("progress"),
            cancellation: None::<JobCancellation>,
            error: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
            revision: 2,
        }
    }

    #[test]
    fn recovery_requires_idempotency_or_a_real_checkpoint() {
        let idempotent = interrupted(JobStepReplayPolicy::Idempotent, None);
        assert!(idempotent.validate().is_ok());
        assert_eq!(
            classify_recovery(&idempotent),
            JobRecoveryDisposition::ResumeIdempotentStep
        );
        let checkpointed = interrupted(JobStepReplayPolicy::Checkpointed, Some("checkpoint-01"));
        assert!(checkpointed.validate().is_ok());
        assert_eq!(
            classify_recovery(&checkpointed),
            JobRecoveryDisposition::ResumeFromCheckpoint
        );
        let non_replayable = interrupted(JobStepReplayPolicy::NonReplayable, None);
        assert!(non_replayable.validate().is_ok());
        assert_eq!(
            classify_recovery(&non_replayable),
            JobRecoveryDisposition::FailAndRequireNewRequest
        );
    }
}
