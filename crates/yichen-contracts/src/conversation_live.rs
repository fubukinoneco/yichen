use crate::{BeichenActivityChannel, ContractValidationError};
use serde::{Deserialize, Serialize};

pub const BEICHEN_CONVERSATION_LIVE_EVENT: &str = "beichen-conversation-live-body";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BeichenConversationLiveReadyRequest {
    pub session_id: String,
    pub subscription_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationLiveReady {
    pub owner_id: String,
    pub workspace_id: String,
    pub session_id: String,
    pub subscription_id: String,
    pub stream_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct ConversationLiveBody {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub sequence: u64,
    pub channel: BeichenActivityChannel,
    pub workspace_id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub author_id: String,
    pub role: String,
    pub text: String,
}

impl ConversationLiveBody {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.sequence == 0
            || !matches!(
                self.channel,
                BeichenActivityChannel::Native
                    | BeichenActivityChannel::PersonalFramework
                    | BeichenActivityChannel::ServerFramework
            )
            || !matches!(self.role.as_str(), "user" | "assistant")
            || self.text.trim().is_empty()
            || self.text.chars().count() > 8192
            || [
                &self.workspace_id,
                &self.conversation_id,
                &self.message_id,
                &self.author_id,
            ]
            .iter()
            .any(|value| {
                value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
            })
        {
            return Err(ContractValidationError::new(
                "conversation_live_body",
                "invalid live body",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationLiveBodyEvent {
    pub owner_id: String,
    pub stream_id: String,
    pub body: ConversationLiveBody,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ConversationLivePollResult {
    pub epoch: String,
    pub event: Option<ConversationLiveBody>,
}
