use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ActivityContextEnvelope, ContractValidationError};

pub const BEICHEN_CONVERSATION_EVENT: &str = "beichen.conversation_update";
pub const BEICHEN_CONVERSATION_TERMINAL_PULL_OPERATION: &str = "conversation.terminal_pull";
pub const BEICHEN_CONVERSATION_TERMINAL_ACK_OPERATION: &str = "conversation.terminal_ack";
pub const BEICHEN_CONVERSATION_HISTORY_LIST_OPERATION: &str = "conversation.history_list";
pub const BEICHEN_CONVERSATION_HISTORY_MESSAGES_OPERATION: &str = "conversation.history_messages";
pub const BEICHEN_CONVERSATION_HISTORY_PAGE_SIZE: usize = 30;
pub const BEICHEN_CONVERSATION_MAX_MESSAGE_BYTES: usize = 32_768;
pub const BEICHEN_CONVERSATION_MAX_REASONING_BYTES: usize = 16 * 1024;
pub const BEICHEN_CONVERSATION_MAX_REASONING_TOOL_CALLS: usize = 64;
pub const BEICHEN_CONVERSATION_MAX_MESSAGE_REASONING_BYTES: usize = 64 * 1024;
pub const BEICHEN_CONVERSATION_MAX_PAGE_REASONING_BYTES: usize = 256 * 1024;
pub const BEICHEN_CONVERSATION_MAX_ATTACHMENTS: usize = 16;
pub const BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES: u64 = 64 * 1024 * 1024;
pub const BEICHEN_CONVERSATION_MAX_TOTAL_ATTACHMENT_BYTES: u64 = 256 * 1024 * 1024;
pub const BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES: u64 = 10 * 1024 * 1024;
pub const BEICHEN_CONVERSATION_MAX_VOICE_WAV_BYTES: usize = 2 * 1024 * 1024;
pub const BEICHEN_CONVERSATION_MAX_VOICE_DURATION_MS: u32 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationMediaKind {
    Image,
    Audio,
    Video,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationAttachmentCapability {
    SaveAs,
    Favorite,
    Preview,
    /// Local native Beichen projection only, not a transferable read grant.
    LocalBorrowedReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachment {
    pub attachment_id: String,
    pub transfer_id: String,
    pub display_name: String,
    pub media_kind: BeichenConversationMediaKind,
    pub mime_type: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub temporary: bool,
    pub capabilities: Vec<BeichenConversationAttachmentCapability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<crate::ConversationAttachmentMetadataV1>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationInteractionKind {
    Input,
    Confirmation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationInteractionDecision {
    Accepted,
    Rejected,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationInteractionResponse {
    pub run_id: String,
    pub interaction_id: String,
    pub kind: BeichenConversationInteractionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub decision: Option<BeichenConversationInteractionDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub decision_feedback: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationInteraction {
    pub run_id: String,
    pub interaction_id: String,
    pub kind: BeichenConversationInteractionKind,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub options: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub expected_format: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
    #[serde(default = "empty_json_object")]
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub metadata: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationSendRequest {
    /// Requests without visible or model-context attachments require the conversation- prefix.
    pub request_id: String,
    pub session_id: String,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<BeichenConversationAttachment>,
    #[serde(default)]
    pub context_text: String,
    #[serde(default)]
    pub context_attachments: Vec<BeichenConversationAttachment>,
    #[serde(default)]
    pub speech_input: bool,
    #[serde(default)]
    pub speech_output: bool,
    #[serde(default)]
    pub speech_voice_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub interaction_response: Option<BeichenConversationInteractionResponse>,
    pub activity_context: ActivityContextEnvelope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationVoiceStageRequest {
    pub wav_base64: String,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationVoiceStageResult {
    pub attachment: BeichenConversationAttachment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachmentStageRequest {
    pub item_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAttachmentStageResult {
    pub attachments: Vec<BeichenConversationAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachmentSaveAsRequest {
    pub attachment_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationAttachmentSaveAsStatus {
    Saved,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAttachmentSaveAsResult {
    pub status: BeichenConversationAttachmentSaveAsStatus,
    pub transfer_id: Option<String>,
    pub target_display_name: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachmentDiscardRequest {
    pub attachment_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAttachmentDiscardResult {
    pub attachment_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachmentFavoriteRequest {
    pub attachment_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAttachmentFavoriteResult {
    pub attachment: BeichenConversationAttachment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachmentPreviewOpenRequest {
    pub attachment_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAttachmentPreviewOpenResult {
    pub preview_id: String,
    pub url: String,
    pub mime_type: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct BeichenConversationAttachmentPreviewReleaseRequest {
    pub preview_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAttachmentPreviewReleaseResult {
    pub preview_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationAccepted {
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationCancelRequest {
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationCancelResult {
    pub accepted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationProgressKind {
    Status,
    Thinking,
    ToolCall,
    ToolResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationProgressState {
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationReasoningScope {
    Reply,
    ToolRound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BeichenConversationReasoning {
    pub text: String,
    pub invocation_id: String,
    pub scope: BeichenConversationReasoningScope,
    pub tool_call_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_at_unix_ms: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationProgress {
    pub item_id: String,
    pub kind: BeichenConversationProgressKind,
    pub state: BeichenConversationProgressState,
    pub label: String,
    pub detail: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub subagent_task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub reasoning: Option<BeichenConversationReasoning>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationUpdateKind {
    Started,
    Status,
    Delta,
    Attachment,
    Interaction,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationUpdate {
    pub request_id: String,
    pub sidecar_sequence: Option<u32>,
    pub kind: BeichenConversationUpdateKind,
    pub text: Option<String>,
    pub code: Option<String>,
    pub attachment: Option<BeichenConversationAttachment>,
    pub progress: Option<BeichenConversationProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub interaction: Option<BeichenConversationInteraction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub completion_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub cot_enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationTerminalDelivery {
    pub delivery_id: String,
    pub session_id: String,
    pub user_text: String,
    pub attachments: Vec<BeichenConversationAttachment>,
    pub updates: Vec<BeichenConversationUpdate>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationTerminalPullRequest {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationTerminalPullResult {
    pub deliveries: Vec<BeichenConversationTerminalDelivery>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationTerminalAckRequest {
    pub delivery_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationTerminalAckResult {
    pub acknowledged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistoryListRequest {
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub cursor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistoryMessagesRequest {
    pub workspace_id: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub cursor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistoryAttachment {
    pub attachment_id: String,
    pub display_name: String,
    pub media_kind: BeichenConversationMediaKind,
    pub mime_type: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<crate::ConversationAttachmentMetadataV1>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BeichenConversationHistoryRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistoryMessage {
    pub message_id: String,
    pub request_id: String,
    pub session_id: String,
    pub role: BeichenConversationHistoryRole,
    pub text: String,
    pub attachments: Vec<BeichenConversationHistoryAttachment>,
    #[serde(default)]
    pub progress: Vec<BeichenConversationProgress>,
    #[serde(default)]
    pub blocks: Vec<BeichenConversationHistoryBlock>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BeichenConversationHistoryBlock {
    Text {
        text: String,
    },
    Progress {
        progress: BeichenConversationProgress,
    },
    Attachment {
        attachment_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistorySession {
    pub session_id: String,
    pub title: String,
    pub preview: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub message_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistoryListResult {
    pub sessions: Vec<BeichenConversationHistorySession>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_cursor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct BeichenConversationHistoryMessagesResult {
    pub messages: Vec<BeichenConversationHistoryMessage>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_cursor: Option<u64>,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional))]
    pub cot_enabled: bool,
    #[serde(default)]
    #[cfg_attr(feature = "typescript", ts(as = "Option<bool>", optional))]
    pub cot_truncated: bool,
}

impl BeichenConversationAttachment {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("attachment_id", &self.attachment_id)?;
        validate_identifier("transfer_id", &self.transfer_id)?;
        if self.display_name.trim().is_empty()
            || self.display_name.len() > 255
            || self.display_name.contains(['\0', '/', '\\'])
        {
            return Err(ContractValidationError::new(
                "display_name",
                "must be a bounded file name",
            ));
        }
        if self.size_bytes > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES {
            return Err(ContractValidationError::new(
                "size_bytes",
                "exceeds the conversation attachment limit",
            ));
        }
        if self.mime_type.as_ref().is_some_and(|value| {
            value.is_empty()
                || value.len() > 127
                || !value.is_ascii()
                || value.chars().any(char::is_whitespace)
                || !value.contains('/')
        }) {
            return Err(ContractValidationError::new(
                "mime_type",
                "must be a bounded MIME type",
            ));
        }
        if self.capabilities == [BeichenConversationAttachmentCapability::LocalBorrowedReadOnly]
            && self.temporary && self.size_bytes > BEICHEN_CONVERSATION_LOCAL_COPY_LIMIT_BYTES {
            return Ok(());
        }
        if self.capabilities.is_empty()
            || self.capabilities.contains(&BeichenConversationAttachmentCapability::LocalBorrowedReadOnly)
            || self.capabilities.windows(2).any(|pair| pair[0] >= pair[1])
            || !self
                .capabilities
                .contains(&BeichenConversationAttachmentCapability::SaveAs)
            || (self.temporary
                != self
                    .capabilities
                    .contains(&BeichenConversationAttachmentCapability::Favorite))
        {
            return Err(ContractValidationError::new(
                "capabilities",
                "must be sorted and match the attachment lifetime",
            ));
        }
        let previewable = matches!(
            self.media_kind,
            BeichenConversationMediaKind::Image
                | BeichenConversationMediaKind::Audio
                | BeichenConversationMediaKind::Video
        );
        if self
            .capabilities
            .contains(&BeichenConversationAttachmentCapability::Preview)
            != previewable
        {
            return Err(ContractValidationError::new(
                "capabilities",
                "preview capability must match the attachment media kind",
            ));
        }
        Ok(())
    }
}

impl BeichenConversationInteractionResponse {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("interaction_response.run_id", &self.run_id)?;
        validate_identifier("interaction_response.interaction_id", &self.interaction_id)?;
        if let Some(feedback) = &self.decision_feedback {
            if self.kind != BeichenConversationInteractionKind::Confirmation
                || !matches!(
                    self.decision,
                    Some(BeichenConversationInteractionDecision::Accepted
                        | BeichenConversationInteractionDecision::Rejected)
                )
                || feedback.trim().is_empty()
                || feedback.chars().count() > 1024
            {
                return Err(ContractValidationError::new(
                    "interaction_response.decision_feedback",
                    "must be nonblank, at most 1024 characters, and accompany an approval or a refusal",
                ));
            }
        }
        match (self.kind, self.decision) {
            (BeichenConversationInteractionKind::Input, None)
            | (
                BeichenConversationInteractionKind::Input,
                Some(BeichenConversationInteractionDecision::Cancelled),
            )
            | (BeichenConversationInteractionKind::Confirmation, Some(_)) => Ok(()),
            _ => Err(ContractValidationError::new(
                "interaction_response",
                "input responses cannot include decisions and confirmation responses require one",
            )),
        }
    }
}

impl BeichenConversationInteraction {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("interaction.run_id", &self.run_id)?;
        validate_identifier("interaction.interaction_id", &self.interaction_id)?;
        if self.prompt.trim().is_empty()
            || self.prompt.len() > BEICHEN_CONVERSATION_MAX_MESSAGE_BYTES
        {
            return Err(ContractValidationError::new(
                "interaction.prompt",
                "must contain bounded text",
            ));
        }
        match (self.kind, self.subject.as_deref()) {
            (BeichenConversationInteractionKind::Input, None) => {}
            (BeichenConversationInteractionKind::Confirmation, Some(subject))
                if !subject.trim().is_empty()
                    && subject.len() <= BEICHEN_CONVERSATION_MAX_MESSAGE_BYTES => {}
            _ => {
                return Err(ContractValidationError::new(
                    "interaction.subject",
                    "must match the interaction kind",
                ));
            }
        }
        if self.options.as_ref().is_some_and(|options| {
            (self.kind != BeichenConversationInteractionKind::Input && !options.is_empty())
                || options.len() > 3
                || options
                    .iter()
                    .any(|option| option.trim().is_empty() || option.chars().count() > 240)
        }) {
            return Err(ContractValidationError::new(
                "interaction.options",
                "only input requests can offer up to three nonblank options of at most 240 characters each",
            ));
        }
        if self
            .expected_format
            .as_ref()
            .is_some_and(|value| !value.is_object())
            || !self.metadata.is_object()
            || serde_json::to_vec(&(self.expected_format.as_ref(), &self.metadata))
                .map_or(true, |value| value.len() > 16_384)
        {
            return Err(ContractValidationError::new(
                "interaction.metadata",
                "must contain bounded JSON objects",
            ));
        }
        if self.expires_at_unix_ms == Some(0) {
            return Err(ContractValidationError::new(
                "interaction.expires_at_unix_ms",
                "must be a positive timestamp when present",
            ));
        }
        Ok(())
    }
}

impl BeichenConversationSendRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)?;
        if self.attachments.is_empty()
            && self.context_attachments.is_empty()
            && !self.request_id.starts_with("conversation-")
        {
            return Err(ContractValidationError::new(
                "request_id",
                "must start with conversation- when no attachments are supplied",
            ));
        }
        validate_identifier("session_id", &self.session_id)?;
        if let Some(interaction) = self.interaction_response.as_ref() {
            interaction.validate()?;
        }
        if self.text.trim().is_empty()
            && self.attachments.is_empty()
            && self.context_text.trim().is_empty()
            && self.context_attachments.is_empty()
            && self.interaction_response.is_none()
        {
            return Err(ContractValidationError::new(
                "content",
                "visible or model-context content must be supplied",
            ));
        }
        let text_separator_bytes =
            usize::from(!self.text.trim().is_empty() && !self.context_text.trim().is_empty()) * 2;
        let combined_text_bytes = self
            .text
            .len()
            .checked_add(self.context_text.len())
            .and_then(|value| value.checked_add(text_separator_bytes))
            .ok_or_else(|| ContractValidationError::new("text", "combined size overflowed"))?;
        if combined_text_bytes > BEICHEN_CONVERSATION_MAX_MESSAGE_BYTES {
            return Err(ContractValidationError::new(
                "context_text",
                "combined text exceeds the conversation limit",
            ));
        }
        validate_attachment_groups(&self.attachments, &self.context_attachments)?;
        if self
            .interaction_response
            .as_ref()
            .is_some_and(|interaction| {
                interaction.kind == BeichenConversationInteractionKind::Confirmation
            })
            && (!self.text.trim().is_empty()
                || !self.attachments.is_empty()
                || !self.context_text.trim().is_empty()
                || !self.context_attachments.is_empty()
                || self.speech_input
                || self.speech_output
                || self.speech_voice_id.is_some())
        {
            return Err(ContractValidationError::new(
                "interaction_response",
                "confirmation responses cannot include message or speech content",
            ));
        }
        if self
            .interaction_response
            .as_ref()
            .is_some_and(|interaction| {
                interaction.kind == BeichenConversationInteractionKind::Input
                    && interaction.decision.is_none()
            })
            && self.text.trim().is_empty()
            && self.attachments.is_empty()
            && self.context_text.trim().is_empty()
            && self.context_attachments.is_empty()
        {
            return Err(ContractValidationError::new(
                "interaction_response",
                "input responses require content",
            ));
        }
        if self.speech_input
            && !self
                .attachments
                .iter()
                .any(|attachment| attachment.media_kind == BeichenConversationMediaKind::Audio)
        {
            return Err(ContractValidationError::new(
                "speech_input",
                "requires at least one audio attachment",
            ));
        }
        if let Some(voice_id) = self.speech_voice_id.as_deref() {
            let Some(speaker) = voice_id.strip_prefix("speaker-") else {
                return Err(ContractValidationError::new(
                    "speech_voice_id",
                    "must use speaker-0 through speaker-173",
                ));
            };
            if speaker.is_empty()
                || speaker.len() > 3
                || !speaker.bytes().all(|value| value.is_ascii_digit())
                || speaker.parse::<u16>().map_or(true, |value| value > 173)
            {
                return Err(ContractValidationError::new(
                    "speech_voice_id",
                    "must use speaker-0 through speaker-173",
                ));
            }
        }
        self.activity_context.validate()
    }
}

impl BeichenConversationVoiceStageRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let max_base64 = BEICHEN_CONVERSATION_MAX_VOICE_WAV_BYTES.div_ceil(3) * 4;
        if self.wav_base64.is_empty()
            || self.wav_base64.len() > max_base64
            || !self.wav_base64.is_ascii()
            || !self
                .wav_base64
                .bytes()
                .all(|value| value.is_ascii_alphanumeric() || matches!(value, b'+' | b'/' | b'='))
        {
            return Err(ContractValidationError::new(
                "wav_base64",
                "must contain bounded standard base64 audio",
            ));
        }
        if self.duration_ms == 0 || self.duration_ms > BEICHEN_CONVERSATION_MAX_VOICE_DURATION_MS {
            return Err(ContractValidationError::new(
                "duration_ms",
                "voice duration is outside the allowed range",
            ));
        }
        Ok(())
    }
}

impl BeichenConversationAttachmentStageRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(session_id) = &self.session_id {
            validate_identifier("session_id", session_id)?;
        }
        if self.item_refs.is_empty() || self.item_refs.len() > BEICHEN_CONVERSATION_MAX_ATTACHMENTS
        {
            return Err(ContractValidationError::new(
                "item_refs",
                "must contain a bounded non-empty list",
            ));
        }
        let mut unique = BTreeSet::new();
        for item_ref in &self.item_refs {
            validate_identifier("item_ref", item_ref)?;
            if !unique.insert(item_ref.as_str()) {
                return Err(ContractValidationError::new(
                    "item_refs",
                    "must contain unique references",
                ));
            }
        }
        Ok(())
    }
}

impl BeichenConversationAttachmentSaveAsRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("attachment_id", &self.attachment_id)
    }
}

impl BeichenConversationAttachmentDiscardRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("attachment_id", &self.attachment_id)
    }
}

impl BeichenConversationAttachmentFavoriteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("attachment_id", &self.attachment_id)
    }
}

impl BeichenConversationAttachmentPreviewOpenRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("attachment_id", &self.attachment_id)
    }
}

impl BeichenConversationAttachmentPreviewOpenResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("preview_id", &self.preview_id)?;
        let custom_scheme_url = format!("yichen-attachment://localhost/{}", self.preview_id);
        let windows_url = format!("http://yichen-attachment.localhost/{}", self.preview_id);
        if self.mime_type.is_empty()
            || self.mime_type.len() > 127
            || !self.mime_type.is_ascii()
            || self.mime_type.chars().any(char::is_whitespace)
            || !self.mime_type.contains('/')
            || self.size_bytes > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES
            || (self.url != custom_scheme_url && self.url != windows_url)
        {
            return Err(ContractValidationError::new(
                "attachment_preview",
                "contains invalid bounded preview metadata",
            ));
        }
        Ok(())
    }
}

impl BeichenConversationAttachmentPreviewReleaseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("preview_id", &self.preview_id)
    }
}

fn validate_attachment_groups(
    attachments: &[BeichenConversationAttachment],
    context_attachments: &[BeichenConversationAttachment],
) -> Result<(), ContractValidationError> {
    let attachment_count = attachments
        .len()
        .checked_add(context_attachments.len())
        .ok_or_else(|| ContractValidationError::new("attachments", "count overflowed"))?;
    if attachment_count > BEICHEN_CONVERSATION_MAX_ATTACHMENTS {
        return Err(ContractValidationError::new(
            "attachments",
            "contains too many attachments",
        ));
    }
    let mut total = 0_u64;
    let mut attachment_ids = BTreeSet::new();
    let mut transfer_ids = BTreeSet::new();
    for attachment in attachments.iter().chain(context_attachments) {
        attachment.validate()?;
        if !attachment_ids.insert(attachment.attachment_id.as_str()) {
            return Err(ContractValidationError::new(
                "attachments",
                "must be unique by attachment_id",
            ));
        }
        if !transfer_ids.insert(attachment.transfer_id.as_str()) {
            return Err(ContractValidationError::new(
                "attachments",
                "must be unique by transfer_id",
            ));
        }
        total = total
            .checked_add(attachment.size_bytes)
            .ok_or_else(|| ContractValidationError::new("attachments", "total size overflowed"))?;
    }
    if total > BEICHEN_CONVERSATION_MAX_TOTAL_ATTACHMENT_BYTES {
        return Err(ContractValidationError::new(
            "attachments",
            "total size exceeds the conversation limit",
        ));
    }
    Ok(())
}

impl BeichenConversationCancelRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)
    }
}

impl BeichenConversationReasoning {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("reasoning.invocation_id", &self.invocation_id)?;
        if self.text.trim().is_empty()
            || self.text.len() > BEICHEN_CONVERSATION_MAX_REASONING_BYTES
            || self.observed_at_unix_ms == 0
            || self.tool_call_ids.len() > BEICHEN_CONVERSATION_MAX_REASONING_TOOL_CALLS
            || (self.scope == BeichenConversationReasoningScope::Reply
                && !self.tool_call_ids.is_empty())
            || (self.scope == BeichenConversationReasoningScope::ToolRound
                && self.tool_call_ids.is_empty())
        {
            return Err(ContractValidationError::new(
                "reasoning",
                "contains invalid debug evidence",
            ));
        }
        let mut calls = BTreeSet::new();
        for call_id in &self.tool_call_ids {
            validate_identifier("reasoning.tool_call_id", call_id)?;
            if !calls.insert(call_id) {
                return Err(ContractValidationError::new(
                    "reasoning.tool_call_ids",
                    "must be unique",
                ));
            }
        }
        Ok(())
    }
}

impl BeichenConversationProgress {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("progress.item_id", &self.item_id)?;
        if self.label.trim().is_empty() || self.label.chars().count() > 256 {
            return Err(ContractValidationError::new(
                "progress.label",
                "must be bounded non-empty text",
            ));
        }
        if self
            .detail
            .as_ref()
            .is_some_and(|value| value.chars().count() > 1_024)
        {
            return Err(ContractValidationError::new(
                "progress.detail",
                "is too long",
            ));
        }
        if self
            .subagent_task
            .as_ref()
            .is_some_and(|value| value.chars().count() > 4_096)
        {
            return Err(ContractValidationError::new(
                "progress.subagent_task",
                "is too long",
            ));
        }
        if let Some(reasoning) = &self.reasoning {
            reasoning.validate()?;
            if self.kind != BeichenConversationProgressKind::Thinking {
                return Err(ContractValidationError::new(
                    "progress.reasoning",
                    "requires thinking progress",
                ));
            }
        }
        Ok(())
    }
}

impl BeichenConversationHistoryListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.cursor == Some(0) {
            return Err(ContractValidationError::new("cursor", "must be positive"));
        }
        Ok(())
    }
}

impl BeichenConversationHistoryMessagesRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("session_id", &self.session_id)?;
        if self.cursor == Some(0) {
            return Err(ContractValidationError::new("cursor", "must be positive"));
        }
        Ok(())
    }
}

impl BeichenConversationHistoryListResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.sessions.len() > BEICHEN_CONVERSATION_HISTORY_PAGE_SIZE
            || self.next_cursor == Some(0)
        {
            return Err(ContractValidationError::new(
                "history.sessions",
                "contains an invalid page",
            ));
        }
        for session in &self.sessions {
            validate_identifier("history.session_id", &session.session_id)?;
            if session.title.trim().is_empty()
                || session.title.chars().count() > 72
                || session.preview.trim().is_empty()
                || session.preview.chars().count() > 72
            {
                return Err(ContractValidationError::new(
                    "history.session",
                    "contains invalid summary text",
                ));
            }
        }
        Ok(())
    }
}

impl BeichenConversationHistoryMessagesResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.messages.len() > BEICHEN_CONVERSATION_HISTORY_PAGE_SIZE
            || self.next_cursor == Some(0)
        {
            return Err(ContractValidationError::new(
                "history.messages",
                "contains an invalid page",
            ));
        }
        let mut page_reasoning_bytes = 0;
        for message in &self.messages {
            validate_identifier("history.message_id", &message.message_id)?;
            validate_identifier("history.request_id", &message.request_id)?;
            validate_identifier("history.session_id", &message.session_id)?;
            if message.text.len() > BEICHEN_CONVERSATION_MAX_MESSAGE_BYTES {
                return Err(ContractValidationError::new(
                    "history.message.text",
                    "is too long",
                ));
            }
            if message.attachments.len() > BEICHEN_CONVERSATION_MAX_ATTACHMENTS {
                return Err(ContractValidationError::new(
                    "history.message.attachments",
                    "contains too many attachments",
                ));
            }
            for attachment in &message.attachments {
                validate_identifier("history.attachment_id", &attachment.attachment_id)?;
                if attachment.display_name.trim().is_empty()
                    || attachment.display_name.chars().count() > 255
                    || attachment.size_bytes > BEICHEN_CONVERSATION_MAX_ATTACHMENT_BYTES
                {
                    return Err(ContractValidationError::new(
                        "history.attachment",
                        "contains invalid metadata",
                    ));
                }
            }
            for progress in &message.progress {
                progress.validate()?;
            }
            let reasoning_bytes: usize = message
                .progress
                .iter()
                .filter_map(|progress| progress.reasoning.as_ref())
                .map(|reasoning| reasoning.text.len())
                .sum();
            if reasoning_bytes > BEICHEN_CONVERSATION_MAX_MESSAGE_REASONING_BYTES
                || (!self.cot_enabled && reasoning_bytes != 0)
            {
                return Err(ContractValidationError::new(
                    "history.reasoning",
                    "exceeds the enabled debug budget",
                ));
            }
            let block_reasoning_bytes: usize = message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    BeichenConversationHistoryBlock::Progress { progress } => {
                        progress.reasoning.as_ref()
                    }
                    _ => None,
                })
                .map(|reasoning| reasoning.text.len())
                .sum();
            if block_reasoning_bytes > BEICHEN_CONVERSATION_MAX_MESSAGE_REASONING_BYTES {
                return Err(ContractValidationError::new(
                    "history.blocks.reasoning",
                    "exceeds the message debug budget",
                ));
            }
            page_reasoning_bytes += reasoning_bytes.max(block_reasoning_bytes);
            for block in &message.blocks {
                match block {
                    BeichenConversationHistoryBlock::Text { text } => {
                        if text.len() > BEICHEN_CONVERSATION_MAX_MESSAGE_BYTES {
                            return Err(ContractValidationError::new(
                                "history.message.blocks.text",
                                "is too long",
                            ));
                        }
                    }
                    BeichenConversationHistoryBlock::Attachment {attachment_id} => {
                        if !message.attachments.iter().any(|attachment| attachment.attachment_id==*attachment_id) {
                            return Err(ContractValidationError::new("history.blocks.attachment_id", "must reference this message's attachment"));
                        }
                    }
                    BeichenConversationHistoryBlock::Progress { progress } => {
                        progress.validate()?;
                        if progress.reasoning.is_some() && !self.cot_enabled {
                            return Err(ContractValidationError::new(
                                "history.blocks.reasoning",
                                "requires debug view",
                            ));
                        }
                    }
                }
            }
        }
        if page_reasoning_bytes > BEICHEN_CONVERSATION_MAX_PAGE_REASONING_BYTES {
            return Err(ContractValidationError::new(
                "history.reasoning",
                "exceeds the page debug budget",
            ));
        }
        Ok(())
    }
}

impl BeichenConversationUpdate {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("request_id", &self.request_id)?;
        if self.cot_enabled.is_some() && self.kind != BeichenConversationUpdateKind::Status {
            return Err(ContractValidationError::new(
                "conversation_update.cot_enabled",
                "requires status update",
            ));
        }
        if self.completion_reason.is_some() && self.kind != BeichenConversationUpdateKind::Completed
        {
            return Err(ContractValidationError::new(
                "conversation_update",
                "completion reason requires a completed request",
            ));
        }
        match self.kind {
            BeichenConversationUpdateKind::Started
            | BeichenConversationUpdateKind::Completed
            | BeichenConversationUpdateKind::Cancelled
                if self.text.is_none()
                    && self.code.is_none()
                    && self.attachment.is_none()
                    && self.progress.is_none()
                    && self.interaction.is_none() =>
            {
                Ok(())
            }
            BeichenConversationUpdateKind::Status
                if (self.cot_enabled.is_some()
                    || self.text.as_ref().is_some_and(|value| !value.is_empty())
                    || self
                        .progress
                        .as_ref()
                        .is_some_and(|progress| progress.validate().is_ok()))
                    && (self.code.is_none()
                        || (self.code.as_deref() == Some("ai_avatar.action")
                            && self.text.is_some()
                            && self.progress.is_none()))
                    && self.attachment.is_none()
                    && self.interaction.is_none() =>
            {
                Ok(())
            }
            BeichenConversationUpdateKind::Delta
                if self.text.as_ref().is_some_and(|value| !value.is_empty())
                    && self.code.is_none()
                    && self.attachment.is_none()
                    && self.progress.is_none()
                    && self.interaction.is_none() =>
            {
                Ok(())
            }
            BeichenConversationUpdateKind::Failed
                if self.text.is_none()
                    && self.attachment.is_none()
                    && self.progress.is_none()
                    && self.interaction.is_none()
                    && self.code.as_deref().is_some_and(|code| code.contains('.')) =>
            {
                Ok(())
            }
            BeichenConversationUpdateKind::Attachment
                if self.text.is_none()
                    && self.code.is_none()
                    && self.progress.is_none()
                    && self.interaction.is_none()
                    && self
                        .attachment
                        .as_ref()
                        .is_some_and(|attachment| attachment.validate().is_ok()) =>
            {
                Ok(())
            }
            BeichenConversationUpdateKind::Interaction
                if self.text.is_none()
                    && self.code.is_none()
                    && self.attachment.is_none()
                    && self.progress.is_none()
                    && self
                        .interaction
                        .as_ref()
                        .is_some_and(|interaction| interaction.validate().is_ok()) =>
            {
                Ok(())
            }
            _ => Err(ContractValidationError::new(
                "conversation_update",
                "contains inconsistent fields",
            )),
        }
    }
}

fn empty_json_object() -> serde_json::Value {
    serde_json::json!({})
}

#[cfg(test)]
mod tests {
    #[test]
    fn system_history_role_is_not_deserialized_as_an_assistant() {
        let role: super::BeichenConversationHistoryRole = serde_json::from_str("\"system\"")
            .expect("system history role");
        assert_eq!(role, super::BeichenConversationHistoryRole::System);
        assert_eq!(serde_json::to_string(&role).expect("serialize history role"), "\"system\"");
    }
    use super::*;
    use crate::{
        ActivityContextProjection, ActivitySurfaceKind, ActivitySurfaceRef,
        ACTIVITY_CONTEXT_SCHEMA_VERSION,
    };

    fn activity_context() -> ActivityContextEnvelope {
        ActivityContextEnvelope {
            projection: ActivityContextProjection {
                schema_version: ACTIVITY_CONTEXT_SCHEMA_VERSION,
                surface: ActivitySurfaceRef {
                    kind: ActivitySurfaceKind::Desktop,
                    surface_id: "desktop:personal".to_owned(),
                    title: "Personal desktop".to_owned(),
                },
                workspace: None,
                component: None,
                selection: None,
                available_capabilities: Vec::new(),
                fields: Vec::new(),
            },
            authorized_objects: Vec::new(),
        }
    }

    fn attachment(attachment_id: &str) -> BeichenConversationAttachment {
        BeichenConversationAttachment {
            attachment_id: attachment_id.to_owned(),
            metadata: None,
            transfer_id: format!("transfer-{attachment_id}"),
            display_name: format!("{attachment_id}.txt"),
            media_kind: BeichenConversationMediaKind::File,
            mime_type: Some("text/plain".to_owned()),
            size_bytes: 1,
            temporary: true,
            capabilities: vec![
                BeichenConversationAttachmentCapability::SaveAs,
                BeichenConversationAttachmentCapability::Favorite,
            ],
        }
    }

    #[test]
    fn send_request_binds_session_text_and_safe_activity_projection() {
        let request = BeichenConversationSendRequest {
            request_id: "conversation-01".to_owned(),
            session_id: "session-01".to_owned(),
            text: "hello".to_owned(),
            attachments: Vec::new(),
            context_text: String::new(),
            context_attachments: Vec::new(),
            speech_input: false,
            speech_output: false,
            speech_voice_id: None,
            interaction_response: None,
            activity_context: activity_context(),
        };
        assert!(request.validate().is_ok());

        let invalid = BeichenConversationSendRequest {
            text: " ".to_owned(),
            ..request
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn send_request_without_attachments_matches_the_durable_request_id_contract() {
        let mut request: BeichenConversationSendRequest =
            serde_json::from_value(serde_json::json!({
                "request_id": "conversation-01",
                "session_id": "session-01",
                "text": "hello",
                "activity_context": activity_context(),
            }))
            .expect("conversation send request");
        for request_id in [
            "conversation-".to_owned(),
            "conversation-local:01".to_owned(),
            format!("conversation-{}", "a".repeat(115)),
        ] {
            request.request_id = request_id;
            assert!(request.validate().is_ok());
        }
        for request_id in [
            "request-01",
            "r4-normal-author-20261011-a01-01",
            "Conversation-01",
            "xconversation-01",
        ] {
            request.request_id = request_id.to_owned();
            let error = request.validate().expect_err("durable request ID prefix");
            assert_eq!(error.field(), "request_id");
            assert_eq!(
                error.reason(),
                "must start with conversation- when no attachments are supplied"
            );
        }
        for request_id in [
            String::new(),
            format!("conversation-{}", "a".repeat(116)),
            "conversation-with space".to_owned(),
            "conversation-\u{4f60}".to_owned(),
        ] {
            request.request_id = request_id;
            assert_eq!(
                request.validate().expect_err("bounded ASCII ID").field(),
                "request_id"
            );
        }
    }

    #[test]
    fn send_request_attachment_paths_keep_the_existing_request_id_contract() {
        let request: BeichenConversationSendRequest =
            serde_json::from_value(serde_json::json!({
                "request_id": "request-attachments",
                "session_id": "session-01",
                "text": "hello",
                "activity_context": activity_context(),
            }))
            .expect("conversation send request");
        assert!(request.validate().is_err());
        assert!(BeichenConversationSendRequest {
            attachments: vec![attachment("visible-file")],
            ..request.clone()
        }
        .validate()
        .is_ok());
        assert!(BeichenConversationSendRequest {
            context_attachments: vec![attachment("context-file")],
            ..request
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn interaction_response_is_additive_and_serializes_input_without_decision() {
        let legacy: BeichenConversationSendRequest = serde_json::from_value(serde_json::json!({
            "request_id": "conversation-legacy",
            "session_id": "session-legacy",
            "text": "hello",
            "activity_context": activity_context(),
        }))
        .expect("legacy conversation request");
        assert!(legacy.interaction_response.is_none());
        assert!(legacy.validate().is_ok());

        let response = BeichenConversationInteractionResponse {
            run_id: "run-01".to_owned(),
            interaction_id: "wait-01".to_owned(),
            kind: BeichenConversationInteractionKind::Input,
            decision: None,
            decision_feedback: None,
        };
        let encoded = serde_json::to_value(&response).expect("serialize input response");
        assert_eq!(
            encoded,
            serde_json::json!({
                "run_id": "run-01",
                "interaction_id": "wait-01",
                "kind": "input",
            })
        );
        assert!(response.validate().is_ok());

        let cancelled = BeichenConversationInteractionResponse {
            decision: Some(BeichenConversationInteractionDecision::Cancelled),
            ..response
        };
        assert!(cancelled.validate().is_ok());
    }

    #[test]
    fn interaction_update_preserves_the_complete_resume_envelope() {
        let update = BeichenConversationUpdate {
            request_id: "request-interaction".to_owned(),
            completion_reason: None,
            cot_enabled: None,
            sidecar_sequence: None,
            kind: BeichenConversationUpdateKind::Interaction,
            text: None,
            code: None,
            attachment: None,
            progress: None,
            interaction: Some(BeichenConversationInteraction {
                run_id: "run-01".to_owned(),
                interaction_id: "wait-01".to_owned(),
                kind: BeichenConversationInteractionKind::Confirmation,
                prompt: "允许执行吗？".to_owned(),
                subject: Some("write_file".to_owned()),
                options: None,
                expected_format: None,
                expires_at_unix_ms: Some(1_800_000_000_000),
                metadata: serde_json::json!({"tool_call_id": "call-01"}),
            }),
        };
        assert!(update.validate().is_ok());
        let encoded = serde_json::to_value(&update).expect("serialize interaction update");
        assert_eq!(encoded["interaction"]["interaction_id"], "wait-01");
        assert_eq!(
            encoded["interaction"]["expires_at_unix_ms"],
            1_800_000_000_000_u64
        );
        assert!(encoded["interaction"]["metadata"].is_object());
    }

    #[test]
    fn interaction_choices_and_decision_feedback_are_bounded_and_typed() {
        let mut request: BeichenConversationInteraction = serde_json::from_value(serde_json::json!({
            "run_id": "run-01", "interaction_id": "wait-01", "kind": "input",
            "prompt": "请选择交付格式", "options": ["Markdown", "保留原格式"]
        }))
        .unwrap();
        assert!(request.validate().is_ok());
        assert_eq!(serde_json::to_value(&request).unwrap()["options"][1], "保留原格式");
        request.options = Some(vec!["选".repeat(241)]);
        assert!(request.validate().is_err());
        request.options = Some(vec!["x".into(); 4]);
        assert!(request.validate().is_err());

        for decision in ["accepted", "rejected"] {
            let mut response: BeichenConversationInteractionResponse = serde_json::from_value(serde_json::json!({
                "run_id": "run-01", "interaction_id": "wait-01", "kind": "confirmation",
                "decision": decision, "decision_feedback": "请说明执行结果"
            }))
            .unwrap();
            assert!(response.validate().is_ok());
            assert_eq!(serde_json::to_value(&response).unwrap()["decision_feedback"], "请说明执行结果");
            response.decision_feedback = Some("选".repeat(1024));
            assert!(response.validate().is_ok());
            response.decision_feedback = Some("选".repeat(1025));
            assert!(response.validate().is_err());
            response.decision_feedback = Some("用户未同意".to_owned());
            response.decision = Some(BeichenConversationInteractionDecision::Cancelled);
            assert!(response.validate().is_err());
            response.kind = BeichenConversationInteractionKind::Input;
            response.decision = None;
            assert!(response.validate().is_err());
        }
    }

    #[test]
    fn attachment_requests_preserve_caller_order_and_reject_duplicates() {
        assert!(BeichenConversationAttachmentStageRequest {
            item_refs: vec!["selection-z".to_owned(), "selection-a".to_owned()],
            session_id: Some("local-session".into()),
        }
        .validate()
        .is_ok());
        assert!(BeichenConversationAttachmentStageRequest {
            item_refs: vec!["selection-a".to_owned(), "selection-a".to_owned()],
            session_id: None,
        }
        .validate()
        .is_err());

        let ordered = BeichenConversationSendRequest {
            request_id: "request-order".to_owned(),
            session_id: "session-order".to_owned(),
            text: String::new(),
            attachments: vec![attachment("attachment-z"), attachment("attachment-a")],
            context_text: String::new(),
            context_attachments: Vec::new(),
            speech_input: false,
            speech_output: false,
            speech_voice_id: None,
            interaction_response: None,
            activity_context: activity_context(),
        };
        assert!(ordered.validate().is_ok());
        let duplicate = BeichenConversationSendRequest {
            attachments: vec![attachment("attachment-a"), attachment("attachment-a")],
            ..ordered
        };
        assert!(duplicate.validate().is_err());
    }

    #[test]
    fn send_request_accepts_context_only_and_keeps_attachment_limits_global() {
        let context_only = BeichenConversationSendRequest {
            request_id: "request-context".to_owned(),
            session_id: "session-context".to_owned(),
            text: String::new(),
            attachments: Vec::new(),
            context_text: "hidden visual instruction".to_owned(),
            context_attachments: vec![attachment("context-image")],
            speech_input: false,
            speech_output: false,
            speech_voice_id: None,
            interaction_response: None,
            activity_context: activity_context(),
        };
        assert!(context_only.validate().is_ok());

        let duplicate_across_groups = BeichenConversationSendRequest {
            text: "visible".to_owned(),
            attachments: vec![attachment("context-image")],
            ..context_only.clone()
        };
        assert!(duplicate_across_groups.validate().is_err());

        let mut reused_transfer = attachment("different-id");
        reused_transfer.transfer_id = context_only.context_attachments[0].transfer_id.clone();
        let duplicate_transfer_across_groups = BeichenConversationSendRequest {
            text: "visible".to_owned(),
            attachments: vec![reused_transfer],
            ..context_only.clone()
        };
        assert!(duplicate_transfer_across_groups.validate().is_err());

        let too_many = BeichenConversationSendRequest {
            text: "visible".to_owned(),
            attachments: (0..BEICHEN_CONVERSATION_MAX_ATTACHMENTS)
                .map(|index| attachment(&format!("visible-{index}")))
                .collect(),
            context_attachments: vec![attachment("one-too-many")],
            ..context_only
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn speech_input_requires_visible_audio_not_model_context_audio() {
        let mut context_audio = attachment("context-audio");
        context_audio.media_kind = BeichenConversationMediaKind::Audio;
        context_audio.mime_type = Some("audio/wav".to_owned());
        context_audio.capabilities = vec![
            BeichenConversationAttachmentCapability::SaveAs,
            BeichenConversationAttachmentCapability::Favorite,
            BeichenConversationAttachmentCapability::Preview,
        ];
        let request = BeichenConversationSendRequest {
            request_id: "request-speech-context".to_owned(),
            session_id: "session-speech-context".to_owned(),
            text: String::new(),
            attachments: Vec::new(),
            context_text: String::new(),
            context_attachments: vec![context_audio.clone()],
            speech_input: true,
            speech_output: false,
            speech_voice_id: None,
            interaction_response: None,
            activity_context: activity_context(),
        };
        assert!(request.validate().is_err());

        let visible_audio = BeichenConversationSendRequest {
            attachments: vec![context_audio],
            context_attachments: Vec::new(),
            ..request
        };
        assert!(visible_audio.validate().is_ok());
    }

    #[test]
    fn history_message_blocks_preserve_chronological_order_through_json() {
        let progress = BeichenConversationProgress {
            item_id: "tool-1".to_owned(),
            kind: BeichenConversationProgressKind::ToolCall,
            state: BeichenConversationProgressState::Running,
            label: "工具调用".to_owned(),
            detail: Some("yichen_search_tools".to_owned()),
            subagent_task: None,
            reasoning: None,
        };
        let message = BeichenConversationHistoryMessage {
            message_id: "message-1".to_owned(),
            request_id: "request-1".to_owned(),
            session_id: "session-1".to_owned(),
            role: BeichenConversationHistoryRole::Assistant,
            text: "最终回复".to_owned(),
            attachments: Vec::new(),
            progress: vec![progress.clone()],
            blocks: vec![
                BeichenConversationHistoryBlock::Progress {
                    progress: progress.clone(),
                },
                BeichenConversationHistoryBlock::Text {
                    text: "最终回复".to_owned(),
                },
            ],
            created_at_unix_ms: 1,
        };
        let encoded = serde_json::to_string(&message).expect("encode");
        let decoded: BeichenConversationHistoryMessage =
            serde_json::from_str(&encoded).expect("decode");
        assert_eq!(decoded.blocks.len(), 2);
        assert!(matches!(
            decoded.blocks[0],
            BeichenConversationHistoryBlock::Progress { .. }
        ));
        assert!(matches!(
            decoded.blocks[1],
            BeichenConversationHistoryBlock::Text { ref text } if text == "最终回复"
        ));
    }

    #[test]
    fn media_preview_contracts_require_explicit_capability_and_controlled_urls() {
        let mut media = attachment("attachment-preview");
        media.display_name = "preview.png".to_owned();
        media.media_kind = BeichenConversationMediaKind::Image;
        media.mime_type = Some("image/png".to_owned());
        media
            .capabilities
            .push(BeichenConversationAttachmentCapability::Preview);
        assert!(media.validate().is_ok());

        let mut missing_preview = media.clone();
        missing_preview.capabilities.pop();
        assert!(missing_preview.validate().is_err());

        let controlled = BeichenConversationAttachmentPreviewOpenResult {
            preview_id: "preview-0123456789abcdef".to_owned(),
            url: "http://yichen-attachment.localhost/preview-0123456789abcdef".to_owned(),
            mime_type: "image/png".to_owned(),
            size_bytes: 1,
        };
        assert!(controlled.validate().is_ok());
        assert!(BeichenConversationAttachmentPreviewOpenResult {
            url: "https://example.com/private.png".to_owned(),
            ..controlled
        }
        .validate()
        .is_err());
    }

    #[test]
    fn updates_have_one_consistent_visible_shape() {
        assert!(BeichenConversationUpdate {
            request_id: "request-01".to_owned(),
            completion_reason: None,
            cot_enabled: None,
            sidecar_sequence: Some(0),
            kind: BeichenConversationUpdateKind::Delta,
            text: Some("hello".to_owned()),
            code: None,
            attachment: None,
            progress: None,
            interaction: None,
        }
        .validate()
        .is_ok());
        assert!(BeichenConversationUpdate {
            request_id: "request-01".to_owned(),
            completion_reason: None,
            cot_enabled: None,
            sidecar_sequence: None,
            kind: BeichenConversationUpdateKind::Failed,
            text: Some("raw exception".to_owned()),
            code: None,
            attachment: None,
            progress: None,
            interaction: None,
        }
        .validate()
        .is_err());
        let avatar_action = BeichenConversationUpdate {
            request_id: "request-01".to_owned(),
            completion_reason: None,
            cot_enabled: None,
            sidecar_sequence: Some(1),
            kind: BeichenConversationUpdateKind::Status,
            text: Some("{\"channel\":\"ai_avatar\",\"action\":\"desktop_pet.wave\"}".to_owned()),
            code: Some("ai_avatar.action".to_owned()),
            attachment: None,
            progress: None,
            interaction: None,
        };
        assert!(avatar_action.validate().is_ok());
        assert!(BeichenConversationUpdate {
            code: Some("unregistered.status".to_owned()),
            ..avatar_action
        }
        .validate()
        .is_err());
    }

    #[test]
    fn completed_request_preserves_handoff_reason_without_requiring_it_for_old_events() {
        let value = serde_json::json!({
            "request_id": "request-handoff",
            "sidecar_sequence": null,
            "kind": "completed",
            "text": null,
            "code": null,
            "attachment": null,
            "progress": null
        });
        let mut update: BeichenConversationUpdate =
            serde_json::from_value(value).expect("old completed event");
        assert!(update.validate().is_ok());
        assert_eq!(update.completion_reason, None);
        update.completion_reason = Some("later_same_path_input".to_owned());
        assert!(update.validate().is_ok());
        let encoded = serde_json::to_value(&update).expect("handoff completed event");
        assert_eq!(encoded["completion_reason"], "later_same_path_input");
        update.kind = BeichenConversationUpdateKind::Started;
        assert!(update.validate().is_err());
    }

    #[test]
    fn reasoning_debug_contract_is_optional_bounded_and_process_only() {
        let old = serde_json::json!({
            "item_id": "thinking-01", "kind": "thinking", "state": "completed",
            "label": "Thinking", "detail": null
        });
        let mut progress: BeichenConversationProgress = serde_json::from_value(old).unwrap();
        assert!(progress.reasoning.is_none());
        let reasoning = BeichenConversationReasoning {
            text: "Provider returned summary".to_owned(),
            invocation_id: "inv-main-01".to_owned(),
            scope: BeichenConversationReasoningScope::Reply,
            tool_call_ids: vec![],
            observed_at_unix_ms: 10,
            truncated: false,
        };
        progress.reasoning = Some(reasoning.clone());
        assert!(progress.validate().is_ok());
        progress.kind = BeichenConversationProgressKind::Status;
        assert!(progress.validate().is_err());
        let mut tool_round = reasoning.clone();
        tool_round.scope = BeichenConversationReasoningScope::ToolRound;
        assert!(tool_round.validate().is_err());
        tool_round.tool_call_ids = vec!["tool-call-main".to_owned()];
        assert!(tool_round.validate().is_ok());
        tool_round.tool_call_ids.push("tool-call-main".to_owned());
        assert!(tool_round.validate().is_err());
        let oversized = BeichenConversationReasoning {
            text: "\u{6a21}".repeat(BEICHEN_CONVERSATION_MAX_REASONING_BYTES / 3 + 1),
            ..reasoning
        };
        assert!(oversized.validate().is_err());
    }

    #[test]
    fn debug_view_flags_default_closed_and_can_clear_live_items_without_text() {
        let old: BeichenConversationHistoryMessagesResult =
            serde_json::from_value(serde_json::json!({"messages": [], "next_cursor": null}))
                .unwrap();
        assert!(!old.cot_enabled && !old.cot_truncated);
        let update = BeichenConversationUpdate {
            request_id: "request-01".to_owned(),
            sidecar_sequence: Some(1),
            kind: BeichenConversationUpdateKind::Status,
            completion_reason: None,
            cot_enabled: Some(false),
            text: None,
            code: None,
            attachment: None,
            progress: None,
            interaction: None,
        };
        assert!(update.validate().is_ok());
        assert!(BeichenConversationUpdate {
            kind: BeichenConversationUpdateKind::Delta,
            ..update
        }
        .validate()
        .is_err());
        assert!(
            serde_json::from_value::<BeichenConversationHistoryMessagesResult>(
                serde_json::json!({"messages": [], "next_cursor": null, "cot_enabled": "true"})
            )
            .is_err()
        );
    }
}
