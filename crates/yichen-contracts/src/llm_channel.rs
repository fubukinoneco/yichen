use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

pub const LLM_CHANNEL_MAX_MODELS: usize = 128;
pub const LLM_CHANNEL_MAX_ACTIVE_JOBS: usize = 32;
pub const LLM_CHANNEL_LIST_OPERATION: &str = "llm.channels";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum LlmChannelState {
    Idle,
    Queued,
    Running,
    Blocked,
    Failed,
    Cooldown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmChannelDefinition {
    pub channel_id: String,
    pub provider_id: String,
    pub adapter: String,
    pub model_ids: Vec<String>,
    pub max_concurrent: u32,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmChannelSnapshot {
    pub definition: LlmChannelDefinition,
    pub state: LlmChannelState,
    pub active_job_ids: Vec<String>,
    pub waiting_jobs: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub estimated_remaining_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub cooldown_until_unix_ms: Option<u64>,
    pub status_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmChannelReservation {
    pub reservation_id: String,
    pub channel_id: String,
    pub job_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub started_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_finish_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmChannelListRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct LlmChannelListResult {
    pub channels: Vec<LlmChannelSnapshot>,
}

impl LlmChannelListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for channel in &self.channels {
            channel.validate()?;
        }
        Ok(())
    }
}

impl LlmChannelDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("channel_id", &self.channel_id)?;
        validate_identifier("provider_id", &self.provider_id)?;
        validate_namespace("adapter", &self.adapter)?;
        if (self.enabled && self.model_ids.is_empty())
            || self.model_ids.len() > LLM_CHANNEL_MAX_MODELS
            || self
                .model_ids
                .windows(2)
                .any(|models| models[0] >= models[1])
            || self.max_concurrent == 0
            || self.max_concurrent as usize > LLM_CHANNEL_MAX_ACTIVE_JOBS
        {
            return Err(ContractValidationError::new(
                "llm_channel_definition",
                "contains invalid models or concurrency",
            ));
        }
        for model_id in &self.model_ids {
            validate_identifier("model_id", model_id)?;
        }
        Ok(())
    }
}

impl LlmChannelSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.definition.validate()?;
        if self.active_job_ids.len() > LLM_CHANNEL_MAX_ACTIVE_JOBS || self.observed_at_unix_ms == 0
        {
            return Err(ContractValidationError::new(
                "llm_channel_snapshot",
                "contains invalid active jobs or observation time",
            ));
        }
        for job_id in &self.active_job_ids {
            validate_identifier("active_job_id", job_id)?;
        }
        if let Some(code) = &self.status_code {
            validate_namespace("status_code", code)?;
        }
        let valid_state = match self.state {
            LlmChannelState::Idle => {
                self.active_job_ids.is_empty()
                    && self.waiting_jobs == 0
                    && self.cooldown_until_unix_ms.is_none()
                    && self.status_code.is_none()
            }
            LlmChannelState::Queued => {
                self.active_job_ids.is_empty()
                    && self.waiting_jobs > 0
                    && self.cooldown_until_unix_ms.is_none()
                    && self.status_code.is_none()
            }
            LlmChannelState::Running => {
                !self.active_job_ids.is_empty()
                    && self.active_job_ids.len() as u32 <= self.definition.max_concurrent
                    && self.cooldown_until_unix_ms.is_none()
                    && self.status_code.is_none()
            }
            LlmChannelState::Blocked | LlmChannelState::Failed => {
                self.cooldown_until_unix_ms.is_none() && self.status_code.is_some()
            }
            LlmChannelState::Cooldown => {
                self.cooldown_until_unix_ms
                    .is_some_and(|until| until > self.observed_at_unix_ms)
                    && self.status_code.is_some()
            }
        };
        if !valid_state {
            return Err(ContractValidationError::new(
                "llm_channel_snapshot",
                "state does not match occupancy or availability",
            ));
        }
        Ok(())
    }
}

impl LlmChannelReservation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("reservation_id", &self.reservation_id)?;
        validate_identifier("channel_id", &self.channel_id)?;
        validate_identifier("job_id", &self.job_id)?;
        if self.started_at_unix_ms == 0
            || self.expected_finish_at_unix_ms <= self.started_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "llm_channel_reservation",
                "contains invalid execution time",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::LlmChannelDefinition;

    fn channel(enabled: bool, model_ids: Vec<&str>) -> LlmChannelDefinition {
        LlmChannelDefinition {
            channel_id: "channel_a".to_string(),
            provider_id: "provider_a".to_string(),
            adapter: "llm.provider_a".to_string(),
            model_ids: model_ids.into_iter().map(str::to_string).collect(),
            max_concurrent: 1,
            enabled,
        }
    }

    #[test]
    fn disabled_unconfigured_channel_is_valid() {
        assert!(channel(false, vec![]).validate().is_ok());
    }

    #[test]
    fn enabled_channel_requires_a_model() {
        assert!(channel(true, vec![]).validate().is_err());
        assert!(channel(true, vec!["model_a"]).validate().is_ok());
    }
}
