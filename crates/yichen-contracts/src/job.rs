use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, ErrorEnvelope, TaskProgress, TraceContext};

pub const JOB_MAX_STEPS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Created,
    Queued,
    Running,
    PauseRequested,
    Paused,
    CancelRequested,
    Cancelled,
    Succeeded,
    Failed,
    Interrupted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum JobStepState {
    Pending,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum JobStepReplayPolicy {
    Idempotent,
    Checkpointed,
    NonReplayable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobStep {
    pub step_id: String,
    pub operation: String,
    pub state: JobStepState,
    pub replay_policy: JobStepReplayPolicy,
    pub checkpoint_ref: Option<String>,
    pub attempt: u32,
    pub max_attempts: u32,
    pub progress: TaskProgress,
    pub error: Option<ErrorEnvelope>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub started_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub finished_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobCancellation {
    pub requested_by: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
    pub reason_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobRecord {
    pub trace: TraceContext,
    pub job_id: String,
    pub job_type: String,
    pub workspace_id: String,
    pub created_by: String,
    pub state: JobState,
    pub steps: Vec<JobStep>,
    pub current_step_id: Option<String>,
    pub progress: TaskProgress,
    pub cancellation: Option<JobCancellation>,
    pub error: Option<ErrorEnvelope>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobQueueLimits {
    pub max_concurrent: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub lease_duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobLease {
    pub worker_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub lease_expires_at_unix_ms: u64,
    pub job: JobRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobRecoverySummary {
    pub inspected: u32,
    pub requeued: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobListRequest {
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobListResult {
    pub jobs: Vec<JobRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum JobControlAction {
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct JobControlRequest {
    pub job_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub action: JobControlAction,
}

impl JobListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.limit == 0 || self.limit > 500 {
            return Err(ContractValidationError::new(
                "job_list.limit",
                "must be between 1 and 500",
            ));
        }
        Ok(())
    }
}

impl JobListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.jobs.len() > 500 {
            return Err(ContractValidationError::new(
                "job_list.jobs",
                "exceeds the list limit",
            ));
        }
        for job in &self.jobs {
            job.validate()?;
        }
        Ok(())
    }
}

impl JobControlRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("job_id", &self.job_id)?;
        if self.expected_revision == 0 {
            return Err(ContractValidationError::new(
                "expected_revision",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl JobQueueLimits {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.max_concurrent == 0
            || self.max_concurrent > 32
            || self.lease_duration_ms < 1_000
            || self.lease_duration_ms > 600_000
        {
            return Err(ContractValidationError::new(
                "job_queue_limits",
                "contains unsupported concurrency or lease duration",
            ));
        }
        Ok(())
    }
}

impl JobLease {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("worker_id", &self.worker_id)?;
        self.job.validate()?;
        if self.lease_expires_at_unix_ms <= self.job.updated_at_unix_ms
            || self.job.state != JobState::Running
        {
            return Err(ContractValidationError::new(
                "job_lease",
                "must expire after a running job update",
            ));
        }
        Ok(())
    }
}

impl JobStep {
    pub fn validate(&self, trace_id: &str) -> Result<(), ContractValidationError> {
        validate_identifier("step_id", &self.step_id)?;
        validate_namespace("operation", &self.operation)?;
        self.progress.validate()?;
        if self.max_attempts == 0 || self.attempt > self.max_attempts {
            return Err(ContractValidationError::new(
                "attempt",
                "must fit the declared retry budget",
            ));
        }
        if let Some(checkpoint) = &self.checkpoint_ref {
            validate_identifier("checkpoint_ref", checkpoint)?;
        }
        if self.replay_policy == JobStepReplayPolicy::Checkpointed
            && matches!(
                self.state,
                JobStepState::Running | JobStepState::Interrupted
            )
            && self.checkpoint_ref.is_none()
        {
            return Err(ContractValidationError::new(
                "checkpoint_ref",
                "checkpointed active steps require a checkpoint reference",
            ));
        }
        if let Some(error) = &self.error {
            error.validate()?;
            if error.trace_id != trace_id {
                return Err(ContractValidationError::new(
                    "step.error.trace_id",
                    "must match the job trace",
                ));
            }
        }
        let terminal = matches!(
            self.state,
            JobStepState::Succeeded
                | JobStepState::Failed
                | JobStepState::Cancelled
                | JobStepState::Skipped
        );
        if terminal != self.finished_at_unix_ms.is_some()
            || matches!(self.state, JobStepState::Running | JobStepState::Paused)
                && self.started_at_unix_ms.is_none()
            || (self.state == JobStepState::Failed) != self.error.is_some()
        {
            return Err(ContractValidationError::new(
                "job_step",
                "contains inconsistent state, timestamps, or error",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn can_resume_after_interruption(&self) -> bool {
        self.state == JobStepState::Interrupted
            && match self.replay_policy {
                JobStepReplayPolicy::Idempotent => true,
                JobStepReplayPolicy::Checkpointed => self.checkpoint_ref.is_some(),
                JobStepReplayPolicy::NonReplayable => false,
            }
    }
}

impl JobCancellation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("requested_by", &self.requested_by)?;
        if self.requested_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "requested_at_unix_ms",
                "must be positive",
            ));
        }
        if let Some(reason_key) = &self.reason_key {
            validate_namespace("reason_key", reason_key)?;
        }
        Ok(())
    }
}

impl JobRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.trace.validate()?;
        validate_identifier("job_id", &self.job_id)?;
        validate_namespace("job_type", &self.job_type)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("created_by", &self.created_by)?;
        self.progress.validate()?;
        if self.steps.is_empty()
            || self.steps.len() > JOB_MAX_STEPS
            || self
                .steps
                .windows(2)
                .any(|pair| pair[0].step_id >= pair[1].step_id)
        {
            return Err(ContractValidationError::new(
                "steps",
                "must be sorted, unique, and within the step limit",
            ));
        }
        for step in &self.steps {
            step.validate(&self.trace.trace_id)?;
        }
        if let Some(current_step_id) = &self.current_step_id {
            validate_identifier("current_step_id", current_step_id)?;
            if !self
                .steps
                .iter()
                .any(|step| &step.step_id == current_step_id)
            {
                return Err(ContractValidationError::new(
                    "current_step_id",
                    "must identify a declared step",
                ));
            }
        }
        if let Some(cancellation) = &self.cancellation {
            cancellation.validate()?;
        }
        if let Some(error) = &self.error {
            error.validate()?;
            if error.trace_id != self.trace.trace_id {
                return Err(ContractValidationError::new(
                    "error.trace_id",
                    "must match the job trace",
                ));
            }
        }
        if self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self.revision == 0
        {
            return Err(ContractValidationError::new(
                "job_record",
                "contains invalid timestamps or revision",
            ));
        }
        self.validate_state_consistency()
    }

    fn validate_state_consistency(&self) -> Result<(), ContractValidationError> {
        let active_steps = self
            .steps
            .iter()
            .filter(|step| {
                matches!(
                    step.state,
                    JobStepState::Running | JobStepState::Paused | JobStepState::Interrupted
                )
            })
            .count();
        let cancellation_required =
            matches!(self.state, JobState::CancelRequested | JobState::Cancelled);
        let cancellation_forbidden = self.state != JobState::Interrupted && !cancellation_required;
        let failure_state = self.state == JobState::Failed;
        let succeeded = self.state == JobState::Succeeded;
        let current_step = self
            .current_step_id
            .as_ref()
            .and_then(|current| self.steps.iter().find(|step| &step.step_id == current));
        let current_state_matches = match self.state {
            JobState::Running | JobState::PauseRequested | JobState::CancelRequested => {
                current_step.is_some_and(|step| step.state == JobStepState::Running)
            }
            JobState::Paused => current_step.is_some_and(|step| step.state == JobStepState::Paused),
            JobState::Interrupted => {
                current_step.is_some_and(|step| step.state == JobStepState::Interrupted)
            }
            _ => current_step.is_none(),
        };
        if cancellation_required && self.cancellation.is_none()
            || cancellation_forbidden && self.cancellation.is_some()
            || failure_state != self.error.is_some()
            || active_steps > 1
            || !current_state_matches
            || (self.current_step_id.is_some()
                != matches!(
                    self.state,
                    JobState::Running
                        | JobState::PauseRequested
                        | JobState::Paused
                        | JobState::CancelRequested
                        | JobState::Interrupted
                ))
            || succeeded
                && self.steps.iter().any(|step| {
                    !matches!(step.state, JobStepState::Succeeded | JobStepState::Skipped)
                })
        {
            return Err(ContractValidationError::new(
                "job_state",
                "is inconsistent with steps, cancellation, or failure",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn can_resume_after_interruption(&self) -> bool {
        if self.state != JobState::Interrupted {
            return false;
        }
        let Some(current_step_id) = &self.current_step_id else {
            return false;
        };
        self.steps
            .iter()
            .find(|step| &step.step_id == current_step_id)
            .is_some_and(JobStep::can_resume_after_interruption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_non_replayable_step_never_auto_resumes() {
        let step = JobStep {
            step_id: "step-01".to_owned(),
            operation: "resource.commit".to_owned(),
            state: JobStepState::Interrupted,
            replay_policy: JobStepReplayPolicy::NonReplayable,
            checkpoint_ref: None,
            attempt: 1,
            max_attempts: 1,
            progress: TaskProgress::new(0, Some(1), None).expect("progress"),
            error: None,
            started_at_unix_ms: Some(1),
            finished_at_unix_ms: None,
        };
        assert!(!step.can_resume_after_interruption());
    }
}
