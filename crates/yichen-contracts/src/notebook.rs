use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NOTEBOOK_MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
pub const NOTEBOOK_MAX_PAGE_SIZE: u16 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum NotebookOfficeKind {
    Workbook,
    Deck,
}

/// The host record is versioned independently of its native Office snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NotebookOfficeRecord {
    #[cfg_attr(feature = "typescript", ts(type = "1"))]
    pub record_version: u16,
    pub kind: NotebookOfficeKind,
    pub id: String,
    pub title: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub updated_at: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub native_document: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookScopeToken {
    pub owner_person_id: String,
    pub workspace_id: String,
    pub auth_epoch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookInspectResult {
    pub scope_token: NotebookScopeToken,
    pub store_version: u16,
    pub max_document_bytes: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookScopeRequest {
    pub scope_token: NotebookScopeToken,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookListRequest {
    pub scope_token: NotebookScopeToken,
    pub after_id: Option<String>,
    pub limit: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookDocumentSummary {
    pub id: String,
    pub title: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub updated_at: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookListResult {
    pub documents: Vec<NotebookDocumentSummary>,
    pub next_after_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookGetRequest {
    pub scope_token: NotebookScopeToken,
    pub document_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookCommitRequest {
    pub scope_token: NotebookScopeToken,
    pub operation_id: String,
    pub document_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: Value,
    pub draft_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub draft_generation: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookCommitReceipt {
    pub operation_id: String,
    pub document_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookCommitResult {
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: Value,
    pub receipt: NotebookCommitReceipt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookOperationRequest {
    pub scope_token: NotebookScopeToken,
    pub operation_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookCheckpointGetRequest {
    pub scope_token: NotebookScopeToken,
    pub instance_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookCheckpointPutRequest {
    pub scope_token: NotebookScopeToken,
    pub instance_id: String,
    pub draft_id: String,
    pub document_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_checkpoint_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub base_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: Value,
    #[serde(default)]
    pub recovery_intent: Option<NotebookRecoveryIntent>,
}

/// Immutable pending commit data. Authorization is supplied afresh on recovery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookRecoveryIntent {
    #[cfg_attr(feature = "typescript", ts(type = "1"))]
    pub version: u16,
    pub operation_id: String,
    pub document_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: Value,
    pub draft_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookCheckpoint {
    pub instance_id: String,
    pub draft_id: String,
    pub document_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub base_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub document: Value,
    #[serde(default)]
    pub recovery_intent: Option<NotebookRecoveryIntent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookCheckpointClearRequest {
    pub scope_token: NotebookScopeToken,
    pub operation_id: String,
    pub instance_id: String,
    pub draft_id: String,
    pub document_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_checkpoint_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub through_generation: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookCheckpointClearResult {
    pub cleared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct NotebookTemplateRecord {
    pub id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub template: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookTemplateCommitRequest {
    pub scope_token: NotebookScopeToken,
    pub operation_id: String,
    pub template_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub template: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookTemplateDeleteRequest {
    pub scope_token: NotebookScopeToken,
    pub operation_id: String,
    pub template_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}
