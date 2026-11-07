use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const BEICHEN_ACTIVITY_EVENT: &str = "beichen-activity-update";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BeichenActivitySnapshotRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenActivityChannel {
    Native,
    PersonalFramework,
    ServerFramework,
    Qq,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenActivityPhase {
    Queued,
    Thinking,
    Tool,
    Responding,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BeichenChannelActivity {
    pub channel: BeichenActivityChannel,
    pub phase: BeichenActivityPhase,
}

/// Host-private coarse activity. This never grants access to conversation content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BeichenActivitySnapshot {
    pub owner_id: String,
    pub workspace_id: String,
    pub stream_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    pub channels: Vec<BeichenChannelActivity>,
}

impl BeichenActivitySnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if [&self.owner_id, &self.workspace_id, &self.stream_id]
            .iter()
            .any(|value| {
                value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
            })
            || self.revision == 0
            || self.channels.len() > 5
        {
            return Err(ContractValidationError::new(
                "beichen_activity",
                "invalid activity snapshot",
            ));
        }
        for (index, item) in self.channels.iter().enumerate() {
            if self.channels[..index]
                .iter()
                .any(|prior| prior.channel == item.channel)
            {
                return Err(ContractValidationError::new(
                    "channels",
                    "duplicate activity channel",
                ));
            }
            if item.channel == BeichenActivityChannel::Qq
                && item.phase != BeichenActivityPhase::Thinking
            {
                return Err(ContractValidationError::new(
                    "channels",
                    "QQ activity must be coarse",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_rejects_private_payload_and_noncoarse_qq() {
        let mut value = serde_json::json!({"owner_id":"owner","workspace_id":"personal","stream_id":"worker-1","revision":1,"updated_at_unix_ms":1,"channels":[{"channel":"qq","phase":"thinking"}]});
        let snapshot: BeichenActivitySnapshot = serde_json::from_value(value.clone()).unwrap();
        snapshot.validate().unwrap();
        value["channels"][0]["text"] = serde_json::json!("private");
        assert!(serde_json::from_value::<BeichenActivitySnapshot>(value.clone()).is_err());
        value["channels"][0].as_object_mut().unwrap().remove("text");
        value["channels"][0]["phase"] = serde_json::json!("tool");
        assert!(
            serde_json::from_value::<BeichenActivitySnapshot>(value)
                .unwrap()
                .validate()
                .is_err()
        );
    }
}
