use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, ErrorEnvelope, ProtocolVersion, TraceContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
    Interrupted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct TaskProgress {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_units: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub total_units: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_key: Option<String>,
}

impl TaskProgress {
    pub fn new(
        completed_units: u64,
        total_units: Option<u64>,
        message_key: Option<String>,
    ) -> Result<Self, ContractValidationError> {
        let progress = Self {
            completed_units,
            total_units,
            message_key,
        };
        progress.validate()?;
        Ok(progress)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(total) = self.total_units {
            if self.completed_units > total {
                return Err(ContractValidationError::new(
                    "completed_units",
                    "must not exceed total_units",
                ));
            }
        }
        if let Some(key) = self.message_key.as_deref() {
            crate::validation::validate_namespace("message_key", key)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct TaskEnvelope<T> {
    pub protocol_version: ProtocolVersion,
    pub trace: TraceContext,
    pub task_id: String,
    pub task: String,
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<TaskProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorEnvelope>,
}

impl<T> TaskEnvelope<T> {
    pub fn new(
        trace: TraceContext,
        task_id: impl Into<String>,
        task: impl Into<String>,
        state: TaskState,
    ) -> Result<Self, ContractValidationError> {
        let task_id = task_id.into();
        let task = task.into();
        crate::validation::validate_identifier("task_id", &task_id)?;
        crate::validation::validate_namespace("task", &task)?;
        Ok(Self {
            protocol_version: crate::CURRENT_PROTOCOL_VERSION,
            trace,
            task_id,
            task,
            state,
            progress: None,
            result: None,
            error: None,
        })
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.protocol_version.validate_current()?;
        self.trace.validate()?;
        crate::validation::validate_identifier("task_id", &self.task_id)?;
        crate::validation::validate_namespace("task", &self.task)?;
        if let Some(progress) = &self.progress {
            progress.validate()?;
        }
        if let Some(error) = &self.error {
            error.validate()?;
            if error.trace_id != self.trace.trace_id {
                return Err(ContractValidationError::new(
                    "error.trace_id",
                    "must match the task trace",
                ));
            }
        }
        match self.state {
            TaskState::Succeeded if self.result.is_none() || self.error.is_some() => Err(
                ContractValidationError::new("task", "succeeded state requires only a result"),
            ),
            TaskState::Failed if self.error.is_none() || self.result.is_some() => Err(
                ContractValidationError::new("task", "failed state requires only an error"),
            ),
            TaskState::Queued
            | TaskState::Running
            | TaskState::Paused
            | TaskState::Cancelled
            | TaskState::Interrupted
                if self.result.is_some() || self.error.is_some() =>
            {
                Err(ContractValidationError::new(
                    "task",
                    "non-terminal state must not carry a result or error",
                ))
            }
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TaskEnvelope, TaskState};
    use crate::TraceContext;

    #[test]
    fn succeeded_task_requires_a_result() {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("valid trace");
        let task =
            TaskEnvelope::<String>::new(trace, "task-1", "resource.scan", TaskState::Succeeded)
                .expect("valid task envelope");
        assert!(task.validate().is_err());
    }
}
