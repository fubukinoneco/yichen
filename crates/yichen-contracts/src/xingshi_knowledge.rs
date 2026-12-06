use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ConfirmationBinding, ContractValidationError};

pub const XINGSHI_KNOWLEDGE_MAX_CONTENT_BYTES: usize = 1_048_576;
pub const XINGSHI_KNOWLEDGE_MAX_REFS: usize = 256;
pub const XINGSHI_KNOWLEDGE_MAX_TAGS: usize = 64;
pub const XINGSHI_KNOWLEDGE_REVIEW_MAX_ITEMS: usize = 100;
pub const XINGSHI_KNOWLEDGE_MATERIAL_MAX_ENTRIES: usize = 10_000;
pub const XINGSHI_KNOWLEDGE_MATERIAL_MAX_TOTAL_BYTES: usize = 134_217_728;
pub const RESOURCE_MANAGER_KNOWLEDGE_ENTRIES_LIST_OPERATION: &str =
    "resource.manager_knowledge_entries_list";
pub const RESOURCE_MANAGER_KNOWLEDGE_SEARCH_OPERATION: &str = "resource.manager_knowledge_search";
pub const RESOURCE_MANAGER_KNOWLEDGE_SLICE_PAGE_OPERATION: &str =
    "resource.manager_knowledge_slice_page";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiKnowledgeSourceKind {
    Memory,
    Resource,
    ResourceIndex,
    ResourceParse,
    User,
    Network,
}

impl XingshiKnowledgeSourceKind {
    #[must_use]
    pub const fn requires_resource_context(self) -> bool {
        matches!(
            self,
            Self::Resource | Self::ResourceIndex | Self::ResourceParse
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiPendingKnowledgeStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiPendingKnowledgeSubmission {
    pub workspace_id: String,
    pub candidate_key: String,
    pub title: Option<String>,
    pub content_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub content_payload: Value,
    pub source_kind: XingshiKnowledgeSourceKind,
    pub source_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_detail: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub credential_revision: Option<u64>,
    pub content_anchor: Option<String>,
    pub material_refs: Vec<String>,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub extensions: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub submitted_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiPendingKnowledgeRecord {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_id: u64,
    pub workspace_id: String,
    pub candidate_key: String,
    pub title: Option<String>,
    pub content_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub content_payload: Value,
    pub source_kind: XingshiKnowledgeSourceKind,
    pub source_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_detail: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub credential_revision: Option<u64>,
    pub content_anchor: Option<String>,
    pub material_refs: Vec<String>,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub review_status: XingshiPendingKnowledgeStatus,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub extensions: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeSubmission {
    pub workspace_id: String,
    pub stable_key: String,
    pub title: String,
    pub content_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub content_payload: Value,
    pub source_refs: Vec<String>,
    pub tags: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub extensions: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub submitted_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeRecord {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub knowledge_id: u64,
    pub workspace_id: String,
    pub stable_key: String,
    pub title: String,
    pub content_text: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub content_payload: Value,
    pub source_refs: Vec<String>,
    pub tags: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub extensions: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialEntryInput {
    pub node_key: String,
    pub parent_node_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ordinal: u64,
    pub node_type: String,
    pub title: String,
    pub content_text: String,
    pub summary: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub attributes: Value,
    pub tags: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_locator: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialIngestRequest {
    pub workspace_id: String,
    pub source_kind: XingshiKnowledgeMaterialSourceKind,
    pub source_key: String,
    pub source_revision: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub item_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub credential_revision: Option<u64>,
    pub source_sha256: String,
    pub cleaned_copy_ref: String,
    pub category: String,
    pub ingest_id: String,
    pub entries: Vec<XingshiKnowledgeMaterialEntryInput>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub indexed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialIngestResult {
    pub workspace_id: String,
    pub source_kind: XingshiKnowledgeMaterialSourceKind,
    pub source_key: String,
    pub source_revision: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub item_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub credential_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub knowledge_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub entry_count: u64,
    pub source_sha256: String,
    pub cleaned_copy_ref: String,
    pub category: String,
    pub ingest_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub indexed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialCompletionProbe {
    pub source_key: String,
    pub source_revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialCompletion {
    pub source_key: String,
    pub source_revision: String,
    pub completed: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub knowledge_version: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub indexed_at_unix_ms: Option<u64>,
}

/// Canonical material identity shared by formal knowledge ingestion and its
/// read-only completion projection. It is never persisted outside the formal
/// knowledge material head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XingshiKnowledgeMaterialIdentity {
    pub source_key: String,
    pub source_revision: String,
}

impl XingshiKnowledgeMaterialIdentity {
    #[must_use]
    pub fn completion_probe(&self) -> XingshiKnowledgeMaterialCompletionProbe {
        XingshiKnowledgeMaterialCompletionProbe {
            source_key: self.source_key.clone(),
            source_revision: self.source_revision.clone(),
        }
    }
}

#[must_use]
pub fn local_resource_knowledge_material_identity(
    resource_id: u64,
    credential_revision: u64,
) -> XingshiKnowledgeMaterialIdentity {
    XingshiKnowledgeMaterialIdentity {
        source_key: format!("local:resource:{resource_id}"),
        source_revision: format!("credential-{credential_revision}"),
    }
}

#[must_use]
pub fn local_item_knowledge_material_identity(
    resource_id: u64,
    item_id: &str,
    credential_revision: u64,
) -> XingshiKnowledgeMaterialIdentity {
    XingshiKnowledgeMaterialIdentity {
        source_key: format!("local:resource:{resource_id}:item:{item_id}"),
        source_revision: format!("credential-{credential_revision}"),
    }
}

#[must_use]
pub fn external_item_knowledge_material_identity(
    module_id: &str,
    module_resource_id: u64,
    row_revision: u64,
) -> XingshiKnowledgeMaterialIdentity {
    XingshiKnowledgeMaterialIdentity {
        source_key: format!("external:{module_id}:{module_resource_id}"),
        source_revision: format!("row-{row_revision}"),
    }
}

/// Canonical identity for the current formal external material payload.
/// Unlike the legacy row-revision identity, this revision changes only when
/// the exact material consumed by Stage 3 changes; renames and status edits do
/// not invalidate a completed knowledge head.
#[must_use]
pub fn external_item_knowledge_material_identity_from_content_sha256(
    module_id: &str,
    module_resource_id: u64,
    content_sha256: &str,
) -> XingshiKnowledgeMaterialIdentity {
    XingshiKnowledgeMaterialIdentity {
        source_key: format!("external:{module_id}:{module_resource_id}"),
        source_revision: format!("content-{content_sha256}"),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialEntryRecord {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub knowledge_id: u64,
    pub workspace_id: String,
    pub source_kind: XingshiKnowledgeMaterialSourceKind,
    pub source_key: String,
    pub source_revision: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub item_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub knowledge_version: u64,
    pub stable_key: String,
    pub node_key: String,
    pub parent_node_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ordinal: u64,
    pub category: String,
    pub node_type: String,
    pub title: String,
    pub content_text: String,
    pub summary: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub attributes: Value,
    pub tags: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_locator: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialEntryListRequest {
    pub workspace_id: String,
    pub source_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialEntryListResult {
    pub entries: Vec<XingshiKnowledgeMaterialEntryRecord>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_offset: Option<u64>,
}

/// Read-only projection of one published resource-item database document.
/// `reading_ordinal` is assigned by the authority-owned preorder projection;
/// the persisted `ordinal` remains available for diagnostics and round trips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialSliceEntry {
    pub node_key: String,
    pub parent_node_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ordinal: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reading_ordinal: u64,
    pub node_type: String,
    pub title: String,
    pub content_text: String,
    pub summary: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub attributes: Value,
    pub tags: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_locator: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialSlicePageRequest {
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expected_knowledge_version: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeMaterialSlicePageResult {
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub knowledge_version: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub indexed_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_entries: u64,
    pub entries: Vec<XingshiKnowledgeMaterialSliceEntry>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_offset: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiKnowledgeSearchMode {
    Direct,
    Semantic,
    Vector,
    Hybrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiKnowledgeMaterialSourceKind {
    LocalResource,
    LocalItem,
    ExternalItem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeSearchWeights {
    pub direct: u16,
    pub semantic: u16,
    pub vector: u16,
}

impl Default for XingshiKnowledgeSearchWeights {
    fn default() -> Self {
        Self {
            direct: 400,
            semantic: 300,
            vector: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeSearchRequest {
    pub workspace_id: String,
    pub source_key: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub query: String,
    pub mode: XingshiKnowledgeSearchMode,
    pub weights: Option<XingshiKnowledgeSearchWeights>,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeSearchHit {
    pub entry: XingshiKnowledgeMaterialEntryRecord,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub score: f64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub direct_score: f64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub semantic_score: f64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub vector_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeSearchResult {
    pub hits: Vec<XingshiKnowledgeSearchHit>,
    pub semantic_backend: String,
    pub vector_backend: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiKnowledgeReviewAction {
    Approve,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewItem {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub action: XingshiKnowledgeReviewAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewBatchRequest {
    pub workspace_id: String,
    pub items: Vec<XingshiKnowledgeReviewItem>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reviewed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewPlanRequest {
    pub items: Vec<XingshiKnowledgeReviewItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewPlan {
    pub confirmation: ConfirmationBinding,
    pub items: Vec<XingshiKnowledgeReviewItem>,
    pub approved_count: u32,
    pub rejected_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewConfirmRequest {
    pub confirmation: ConfirmationBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewOutcome {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_id: u64,
    pub status: XingshiPendingKnowledgeStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub knowledge_id: Option<u64>,
    pub knowledge_stable_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiKnowledgeReviewBatchResult {
    pub workspace_id: String,
    pub outcomes: Vec<XingshiKnowledgeReviewOutcome>,
    pub approved_count: u32,
    pub rejected_count: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reviewed_at_unix_ms: u64,
}

impl XingshiPendingKnowledgeSubmission {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_common(
            &self.workspace_id,
            &self.candidate_key,
            self.title.as_deref(),
            &self.content_text,
            &self.content_payload,
            &self.extensions,
            self.submitted_at_unix_ms,
        )?;
        validate_identifier("source_ref", &self.source_ref)?;
        validate_object("source_detail", &self.source_detail)?;
        validate_refs(
            "material_refs",
            &self.material_refs,
            XINGSHI_KNOWLEDGE_MAX_REFS,
        )?;
        validate_optional_identifier("task_id", self.task_id.as_deref())?;
        validate_optional_identifier("run_id", self.run_id.as_deref())?;
        validate_optional_text("content_anchor", self.content_anchor.as_deref(), 1_024)?;
        let resource_pair = self.resource_id.zip(self.credential_revision);
        if self.resource_id.is_some() != self.credential_revision.is_some()
            || resource_pair
                .is_some_and(|(resource_id, revision)| resource_id == 0 || revision == 0)
            || (self.source_kind.requires_resource_context() && resource_pair.is_none())
            || (!self.source_kind.requires_resource_context() && resource_pair.is_some())
        {
            return Err(invalid("resource_context", "does not match source kind"));
        }
        Ok(())
    }
}

impl XingshiPendingKnowledgeRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.pending_id == 0
            || self.revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "pending_record",
                "contains invalid persisted state",
            ));
        }
        XingshiPendingKnowledgeSubmission {
            workspace_id: self.workspace_id.clone(),
            candidate_key: self.candidate_key.clone(),
            title: self.title.clone(),
            content_text: self.content_text.clone(),
            content_payload: self.content_payload.clone(),
            source_kind: self.source_kind,
            source_ref: self.source_ref.clone(),
            source_detail: self.source_detail.clone(),
            resource_id: self.resource_id,
            credential_revision: self.credential_revision,
            content_anchor: self.content_anchor.clone(),
            material_refs: self.material_refs.clone(),
            task_id: self.task_id.clone(),
            run_id: self.run_id.clone(),
            extensions: self.extensions.clone(),
            submitted_at_unix_ms: self.created_at_unix_ms,
        }
        .validate()
    }
}

impl XingshiKnowledgeSubmission {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_common(
            &self.workspace_id,
            &self.stable_key,
            Some(&self.title),
            &self.content_text,
            &self.content_payload,
            &self.extensions,
            self.submitted_at_unix_ms,
        )?;
        validate_refs("source_refs", &self.source_refs, XINGSHI_KNOWLEDGE_MAX_REFS)?;
        validate_refs("tags", &self.tags, XINGSHI_KNOWLEDGE_MAX_TAGS)
    }
}

impl XingshiKnowledgeRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.knowledge_id == 0
            || self.version == 0
            || self.revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "knowledge_record",
                "contains invalid persisted state",
            ));
        }
        XingshiKnowledgeSubmission {
            workspace_id: self.workspace_id.clone(),
            stable_key: self.stable_key.clone(),
            title: self.title.clone(),
            content_text: self.content_text.clone(),
            content_payload: self.content_payload.clone(),
            source_refs: self.source_refs.clone(),
            tags: self.tags.clone(),
            extensions: self.extensions.clone(),
            submitted_at_unix_ms: self.created_at_unix_ms,
        }
        .validate()
    }
}

impl XingshiKnowledgeMaterialIngestRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("ingest_id", &self.ingest_id)?;
        if !valid_material_source(
            self.source_kind,
            &self.source_key,
            &self.source_revision,
            self.resource_id,
            self.item_id.as_deref(),
            self.credential_revision,
        ) || self.indexed_at_unix_ms == 0
            || !valid_sha256(&self.source_sha256)
            || !valid_bounded_text(&self.cleaned_copy_ref, 4_096)
            || !valid_bounded_text(&self.category, 128)
            || self.entries.is_empty()
            || self.entries.len() > XINGSHI_KNOWLEDGE_MATERIAL_MAX_ENTRIES
        {
            return Err(invalid(
                "knowledge_material_ingest",
                "contains invalid source identity or entry count",
            ));
        }

        let mut parents = BTreeMap::new();
        let mut sibling_positions = BTreeSet::new();
        for entry in &self.entries {
            entry.validate()?;
            if parents
                .insert(entry.node_key.clone(), entry.parent_node_key.clone())
                .is_some()
                || !sibling_positions.insert((entry.parent_node_key.clone(), entry.ordinal))
            {
                return Err(invalid(
                    "knowledge_material_entries",
                    "contain duplicate node keys or sibling ordinals",
                ));
            }
        }
        if knowledge_material_ingest_payload_bytes(self)
            > XINGSHI_KNOWLEDGE_MATERIAL_MAX_TOTAL_BYTES
        {
            return Err(invalid(
                "knowledge_material_entries",
                "exceed the bounded batch size",
            ));
        }
        for (node, parent) in &parents {
            if parent
                .as_ref()
                .is_some_and(|parent| !parents.contains_key(parent))
            {
                return Err(invalid(
                    "parent_node_key",
                    "must reference a node in the same resource version",
                ));
            }
            let mut cursor = parent.as_ref();
            let mut visited = BTreeSet::from([node.as_str()]);
            while let Some(current) = cursor {
                if !visited.insert(current.as_str()) {
                    return Err(invalid("parent_node_key", "must not form a cycle"));
                }
                cursor = parents.get(current).and_then(Option::as_ref);
            }
        }
        Ok(())
    }
}

fn knowledge_material_ingest_payload_bytes(
    request: &XingshiKnowledgeMaterialIngestRequest,
) -> usize {
    // This is the logical commit payload, not JSON transport framing: every submitted
    // UTF-8 value, canonical JSON object, tag, and fixed-width numeric value is counted.
    let source_kind_bytes = match request.source_kind {
        XingshiKnowledgeMaterialSourceKind::LocalResource => "local_resource".len(),
        XingshiKnowledgeMaterialSourceKind::LocalItem => "local_item".len(),
        XingshiKnowledgeMaterialSourceKind::ExternalItem => "external_item".len(),
    };
    let mut total = request
        .workspace_id
        .len()
        .saturating_add(source_kind_bytes)
        .saturating_add(request.source_key.len())
        .saturating_add(request.source_revision.len())
        .saturating_add(request.resource_id.map_or(0, |_| size_of::<u64>()))
        .saturating_add(request.item_id.as_ref().map_or(0, String::len))
        .saturating_add(request.credential_revision.map_or(0, |_| size_of::<u64>()))
        .saturating_add(request.source_sha256.len())
        .saturating_add(request.cleaned_copy_ref.len())
        .saturating_add(request.category.len())
        .saturating_add(request.ingest_id.len())
        .saturating_add(size_of::<u64>());

    for entry in &request.entries {
        total = total
            .saturating_add(entry.node_key.len())
            .saturating_add(entry.parent_node_key.as_ref().map_or(0, String::len))
            .saturating_add(size_of::<u64>())
            .saturating_add(entry.node_type.len())
            .saturating_add(entry.title.len())
            .saturating_add(entry.content_text.len())
            .saturating_add(entry.summary.as_ref().map_or(0, String::len))
            .saturating_add(
                serde_json::to_vec(&entry.attributes).map_or(usize::MAX, |value| value.len()),
            )
            .saturating_add(
                entry
                    .tags
                    .iter()
                    .fold(0_usize, |bytes, tag| bytes.saturating_add(tag.len())),
            )
            .saturating_add(
                serde_json::to_vec(&entry.source_locator).map_or(usize::MAX, |value| value.len()),
            );
    }
    total
}

impl XingshiKnowledgeMaterialEntryInput {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("node_key", &self.node_key)?;
        validate_optional_identifier("parent_node_key", self.parent_node_key.as_deref())?;
        if self.parent_node_key.as_deref() == Some(self.node_key.as_str())
            || !valid_bounded_text(&self.node_type, 128)
            || !valid_bounded_text(&self.title, 512)
            || self.content_text.trim().is_empty()
            || self.content_text.len() > XINGSHI_KNOWLEDGE_MAX_CONTENT_BYTES
            || self
                .summary
                .as_deref()
                .is_some_and(|value| !valid_bounded_text(value, 4_096))
        {
            return Err(invalid(
                "knowledge_material_entry",
                "contains invalid identity or text",
            ));
        }
        validate_object("attributes", &self.attributes)?;
        validate_object("source_locator", &self.source_locator)?;
        validate_labels("tags", &self.tags, XINGSHI_KNOWLEDGE_MAX_TAGS)
    }
}

impl XingshiKnowledgeMaterialCompletionProbe {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("source_key", &self.source_key)?;
        validate_identifier("source_revision", &self.source_revision)
    }
}

impl XingshiKnowledgeMaterialEntryRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.knowledge_id == 0
            || self.knowledge_version == 0
            || self.created_at_unix_ms == 0
            || !valid_bounded_text(&self.category, 128)
        {
            return Err(invalid(
                "knowledge_material_record",
                "contains invalid persisted identity",
            ));
        }
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("stable_key", &self.stable_key)?;
        if !valid_material_source(
            self.source_kind,
            &self.source_key,
            &self.source_revision,
            self.resource_id,
            self.item_id.as_deref(),
            match self.source_kind {
                XingshiKnowledgeMaterialSourceKind::ExternalItem => None,
                XingshiKnowledgeMaterialSourceKind::LocalResource
                | XingshiKnowledgeMaterialSourceKind::LocalItem => Some(1),
            },
        ) {
            return Err(invalid(
                "knowledge_material_source",
                "contains an invalid source identity",
            ));
        }
        XingshiKnowledgeMaterialEntryInput {
            node_key: self.node_key.clone(),
            parent_node_key: self.parent_node_key.clone(),
            ordinal: self.ordinal,
            node_type: self.node_type.clone(),
            title: self.title.clone(),
            content_text: self.content_text.clone(),
            summary: self.summary.clone(),
            attributes: self.attributes.clone(),
            tags: self.tags.clone(),
            source_locator: self.source_locator.clone(),
        }
        .validate()
    }
}

impl XingshiKnowledgeMaterialEntryListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.resource_id == Some(0)
            || self
                .source_key
                .as_deref()
                .is_some_and(|value| validate_identifier("source_key", value).is_err())
            || self.limit == 0
            || self.limit > 1_000
        {
            return Err(invalid(
                "knowledge_material_entry_list",
                "contains an invalid scope or limit",
            ));
        }
        Ok(())
    }
}

impl XingshiKnowledgeMaterialSlicePageRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("item_id", &self.item_id)?;
        if self.resource_id == 0
            || self.expected_knowledge_version == Some(0)
            || self.limit == 0
            || self.limit > 1_000
        {
            return Err(invalid(
                "knowledge_material_slice_page",
                "contains an invalid resource, version, offset, or limit",
            ));
        }
        Ok(())
    }
}

impl XingshiKnowledgeSearchWeights {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let total = u32::from(self.direct) + u32::from(self.semantic) + u32::from(self.vector);
        if total == 0 || self.direct > 1_000 || self.semantic > 1_000 || self.vector > 1_000 {
            return Err(invalid(
                "knowledge_search_weights",
                "must contain bounded non-zero weights",
            ));
        }
        Ok(())
    }
}

impl XingshiKnowledgeSearchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.resource_id == Some(0)
            || self
                .source_key
                .as_deref()
                .is_some_and(|value| validate_identifier("source_key", value).is_err())
            || !valid_bounded_text(&self.query, 2_048)
            || self.limit == 0
            || self.limit > 100
        {
            return Err(invalid(
                "knowledge_search",
                "contains an invalid scope, query, or limit",
            ));
        }
        self.weights.unwrap_or_default().validate()
    }
}

impl XingshiKnowledgeReviewBatchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_review_items(&self.items)?;
        if self.reviewed_at_unix_ms == 0 {
            return Err(invalid(
                "knowledge_review_batch",
                "must contain a review time",
            ));
        }
        Ok(())
    }
}

impl XingshiKnowledgeReviewPlanRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_review_items(&self.items)
    }
}

impl XingshiKnowledgeReviewPlan {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.confirmation.validate()?;
        validate_review_items(&self.items)?;
        let approved = self
            .items
            .iter()
            .filter(|item| item.action == XingshiKnowledgeReviewAction::Approve)
            .count() as u32;
        if self.confirmation.target_type != "xingshi.knowledge_review"
            || self.confirmation.expected_revision.is_some()
            || self.approved_count != approved
            || self.rejected_count != self.items.len() as u32 - approved
            || self.created_at_unix_ms == 0
            || self.expires_at_unix_ms <= self.created_at_unix_ms
        {
            return Err(invalid(
                "knowledge_review_plan",
                "contains an inconsistent confirmation plan",
            ));
        }
        Ok(())
    }
}

impl XingshiKnowledgeReviewConfirmRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.confirmation.validate()
    }
}

impl XingshiKnowledgeReviewBatchResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        let approved = self
            .outcomes
            .iter()
            .filter(|item| item.status == XingshiPendingKnowledgeStatus::Approved)
            .count() as u32;
        let rejected = self
            .outcomes
            .iter()
            .filter(|item| item.status == XingshiPendingKnowledgeStatus::Rejected)
            .count() as u32;
        if self.outcomes.is_empty()
            || self.outcomes.len() > XINGSHI_KNOWLEDGE_REVIEW_MAX_ITEMS
            || self.reviewed_at_unix_ms == 0
            || self.approved_count != approved
            || self.rejected_count != rejected
            || usize::try_from(approved + rejected).ok() != Some(self.outcomes.len())
            || self
                .outcomes
                .windows(2)
                .any(|pair| pair[0].pending_id >= pair[1].pending_id)
            || self.outcomes.iter().any(|item| {
                item.pending_id == 0
                    || item.pending_revision == 0
                    || match item.status {
                        XingshiPendingKnowledgeStatus::Approved => {
                            item.knowledge_id.is_none() || item.knowledge_stable_key.is_none()
                        }
                        XingshiPendingKnowledgeStatus::Rejected => {
                            item.knowledge_id.is_some() || item.knowledge_stable_key.is_some()
                        }
                        XingshiPendingKnowledgeStatus::Pending => true,
                    }
            })
        {
            return Err(invalid(
                "knowledge_review_result",
                "contains inconsistent batch outcomes",
            ));
        }
        for item in &self.outcomes {
            if let Some(stable_key) = &item.knowledge_stable_key {
                validate_identifier("knowledge_stable_key", stable_key)?;
            }
        }
        Ok(())
    }
}

fn validate_review_items(
    items: &[XingshiKnowledgeReviewItem],
) -> Result<(), ContractValidationError> {
    if items.is_empty()
        || items.len() > XINGSHI_KNOWLEDGE_REVIEW_MAX_ITEMS
        || items.windows(2).any(|pair| {
            pair[0].pending_id >= pair[1].pending_id
                || pair[0].pending_id == 0
                || pair[0].expected_revision == 0
        })
        || items
            .last()
            .is_some_and(|item| item.pending_id == 0 || item.expected_revision == 0)
    {
        return Err(invalid(
            "knowledge_review_items",
            "must contain a sorted bounded current selection",
        ));
    }
    Ok(())
}

fn validate_common(
    workspace_id: &str,
    stable_key: &str,
    title: Option<&str>,
    content_text: &str,
    content_payload: &Value,
    extensions: &Value,
    submitted_at_unix_ms: u64,
) -> Result<(), ContractValidationError> {
    validate_identifier("workspace_id", workspace_id)?;
    validate_identifier("stable_key", stable_key)?;
    validate_optional_text("title", title, 512)?;
    if content_text.trim().is_empty()
        || content_text.len() > XINGSHI_KNOWLEDGE_MAX_CONTENT_BYTES
        || submitted_at_unix_ms == 0
    {
        return Err(invalid("content", "is empty or outside the bounded size"));
    }
    validate_object("content_payload", content_payload)?;
    validate_object("extensions", extensions)
}

fn validate_object(field: &'static str, value: &Value) -> Result<(), ContractValidationError> {
    if !value.is_object() || serde_json::to_vec(value).map_or(true, |bytes| bytes.len() > 262_144) {
        return Err(invalid(field, "must be a bounded JSON object"));
    }
    Ok(())
}

fn validate_refs(
    field: &'static str,
    values: &[String],
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if values.len() > maximum
        || values.windows(2).any(|pair| pair[0] >= pair[1])
        || values.iter().any(|value| {
            value.trim().is_empty()
                || value.len() > 1_024
                || value.chars().any(char::is_control)
                || value.starts_with('/')
                || value.contains("\\")
                || value.split('/').any(|part| part == "..")
        })
    {
        return Err(invalid(
            field,
            "must contain sorted bounded non-path references",
        ));
    }
    Ok(())
}

fn validate_identifier(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 256
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(invalid(field, "must be a bounded ASCII identifier"));
    }
    Ok(())
}

fn validate_optional_identifier(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    value.map_or(Ok(()), |value| validate_identifier(field, value))
}

fn validate_optional_text(
    field: &'static str,
    value: Option<&str>,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.is_some_and(|value| {
        value.trim().is_empty() || value.len() > maximum || value.chars().any(char::is_control)
    }) {
        return Err(invalid(field, "must be bounded non-control text"));
    }
    Ok(())
}

fn validate_labels(
    field: &'static str,
    values: &[String],
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if values.len() > maximum
        || values.windows(2).any(|pair| pair[0] >= pair[1])
        || values.iter().any(|value| !valid_bounded_text(value, 128))
    {
        return Err(invalid(field, "must contain sorted unique bounded labels"));
    }
    Ok(())
}

fn valid_bounded_text(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= maximum
        && !value
            .chars()
            .any(|character| character.is_control() && character != '\n' && character != '\t')
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_material_source(
    kind: XingshiKnowledgeMaterialSourceKind,
    source_key: &str,
    source_revision: &str,
    resource_id: Option<u64>,
    item_id: Option<&str>,
    credential_revision: Option<u64>,
) -> bool {
    if validate_identifier("source_key", source_key).is_err()
        || validate_identifier("source_revision", source_revision).is_err()
    {
        return false;
    }
    match kind {
        XingshiKnowledgeMaterialSourceKind::LocalResource => {
            resource_id.is_some_and(|value| value > 0)
                && item_id.is_none()
                && credential_revision.is_some_and(|value| value > 0)
        }
        XingshiKnowledgeMaterialSourceKind::LocalItem => {
            resource_id.is_some_and(|value| value > 0)
                && item_id.is_some_and(|value| validate_identifier("item_id", value).is_ok())
                && credential_revision.is_some_and(|value| value > 0)
        }
        XingshiKnowledgeMaterialSourceKind::ExternalItem => {
            resource_id.is_none() && item_id.is_none() && credential_revision.is_none()
        }
    }
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn resource_candidates_require_local_resource_revision_context() {
        let mut submission = pending_submission();
        submission.validate().expect("resource candidate");
        submission.credential_revision = None;
        assert!(submission.validate().is_err());
        submission.source_kind = XingshiKnowledgeSourceKind::Network;
        assert!(submission.validate().is_err());
    }

    #[test]
    fn refs_are_sorted_bounded_and_not_absolute_paths() {
        let mut submission = pending_submission();
        submission.material_refs = vec!["index/z.json".to_owned(), "index/a.json".to_owned()];
        assert!(submission.validate().is_err());
        submission.material_refs = vec!["C:\\secret.txt".to_owned()];
        assert!(submission.validate().is_err());
    }

    #[test]
    fn resource_parse_candidates_and_sorted_review_batches_are_distinct() {
        let mut submission = pending_submission();
        submission.source_kind = XingshiKnowledgeSourceKind::ResourceParse;
        submission.validate().expect("resource parse candidate");
        let mut batch = XingshiKnowledgeReviewBatchRequest {
            workspace_id: "workspace-main".to_owned(),
            items: vec![
                XingshiKnowledgeReviewItem {
                    pending_id: 1,
                    expected_revision: 2,
                    action: XingshiKnowledgeReviewAction::Approve,
                },
                XingshiKnowledgeReviewItem {
                    pending_id: 2,
                    expected_revision: 1,
                    action: XingshiKnowledgeReviewAction::Reject,
                },
            ],
            reviewed_at_unix_ms: 2_000,
        };
        batch.validate().expect("sorted batch");
        batch.items.swap(0, 1);
        assert!(batch.validate().is_err());
    }

    #[test]
    fn resource_knowledge_ingest_requires_one_acyclic_complete_tree() {
        let mut request = resource_ingest_request();
        request.validate().expect("valid resource knowledge tree");
        request.entries[1].parent_node_key = Some("missing".to_owned());
        assert!(request.validate().is_err());

        let mut cycle = resource_ingest_request();
        cycle.entries[0].parent_node_key = Some("child".to_owned());
        assert!(cycle.validate().is_err());
    }

    #[test]
    fn material_ingest_payload_count_includes_identity_and_entry_metadata() {
        let mut request = resource_ingest_request();
        let baseline = knowledge_material_ingest_payload_bytes(&request);
        let original_attributes = serde_json::to_vec(&request.entries[0].attributes)
            .expect("serializable attributes")
            .len();
        let original_locator = serde_json::to_vec(&request.entries[0].source_locator)
            .expect("serializable locator")
            .len();

        request.workspace_id.push('x');
        request.source_kind = XingshiKnowledgeMaterialSourceKind::LocalResource;
        request.source_key.push_str("xx");
        request.source_revision.push_str("xxx");
        request.item_id.as_mut().expect("item id").push_str("xxxx");
        request.source_sha256.push_str("xxxxx");
        request.cleaned_copy_ref.push_str("xxxxxx");
        request.category.push_str("xxxxxxx");
        request.ingest_id.push_str("xxxxxxxx");
        request.entries[0].node_key.push_str("xxxxxxxxx");
        request.entries[0].node_type.push_str("xxxxxxxxxxx");
        request.entries[0].title.push_str("xxxxxxxxxxxx");
        request.entries[0].content_text.push_str("xxxxxxxxxxxxx");
        request.entries[0].summary = Some("xxxxxxxxxxxxxx".to_owned());
        request.entries[0].attributes = json!({"added": "attribute"});
        request.entries[0].tags.push("tag-added".to_owned());
        request.entries[0].source_locator =
            json!({"start_line": 1, "end_line": 2, "added": "locator"});

        let attributes_growth = serde_json::to_vec(&request.entries[0].attributes)
            .expect("serializable attributes")
            .len()
            - original_attributes;
        let locator_growth = serde_json::to_vec(&request.entries[0].source_locator)
            .expect("serializable locator")
            .len()
            - original_locator;
        let source_kind_growth = "local_resource".len() - "local_item".len();
        let expected_growth = 1
            + source_kind_growth
            + 2
            + 3
            + 4
            + 5
            + 6
            + 7
            + 8
            + 9
            + 11
            + 12
            + 13
            + 14
            + attributes_growth
            + "tag-added".len()
            + locator_growth;

        assert_eq!(
            knowledge_material_ingest_payload_bytes(&request),
            baseline + expected_growth
        );

        let with_optional_numbers = knowledge_material_ingest_payload_bytes(&request);
        request.resource_id = None;
        request.credential_revision = None;
        assert_eq!(
            with_optional_numbers - knowledge_material_ingest_payload_bytes(&request),
            size_of::<u64>() * 2
        );
    }

    #[test]
    fn material_ingest_budget_accepts_64_mib_slices_and_rejects_oversized_metadata() {
        let mut near_source_limit = resource_ingest_request();
        let chunk = "x".repeat(128 * 1_024);
        near_source_limit.entries = vec![XingshiKnowledgeMaterialEntryInput {
            node_key: "root".to_owned(),
            parent_node_key: None,
            ordinal: 0,
            node_type: "document".to_owned(),
            title: "Document".to_owned(),
            content_text: "document root".to_owned(),
            summary: Some("Complete document.".to_owned()),
            attributes: json!({"kind": "root"}),
            tags: vec!["document".to_owned()],
            source_locator: json!({"start_line": 1}),
        }];
        near_source_limit
            .entries
            .extend(
                (0_u64..512).map(|ordinal| XingshiKnowledgeMaterialEntryInput {
                    node_key: format!("chunk-{ordinal}"),
                    parent_node_key: Some("root".to_owned()),
                    ordinal,
                    node_type: "chunk".to_owned(),
                    title: format!("Chunk {ordinal}"),
                    content_text: chunk.clone(),
                    summary: Some("Bounded deterministic slice.".to_owned()),
                    attributes: json!({"slice": ordinal}),
                    tags: vec!["slice".to_owned()],
                    source_locator: json!({"slice": ordinal}),
                }),
            );
        let near_source_payload = knowledge_material_ingest_payload_bytes(&near_source_limit);
        assert!(near_source_payload > 64 * 1_024 * 1_024);
        assert!(near_source_payload < XINGSHI_KNOWLEDGE_MATERIAL_MAX_TOTAL_BYTES);
        near_source_limit
            .validate()
            .expect("64 MiB of slices plus ordinary metadata must fit the commit budget");
        drop(near_source_limit);

        let mut oversized_metadata = resource_ingest_request();
        let escaped_attribute = json!({"blob": "\0".repeat(43_000)});
        assert!(
            serde_json::to_vec(&escaped_attribute)
                .expect("serializable test attribute")
                .len()
                < 262_144
        );
        oversized_metadata.entries = (0_u64..521)
            .map(|ordinal| XingshiKnowledgeMaterialEntryInput {
                node_key: format!("node-{ordinal}"),
                parent_node_key: None,
                ordinal,
                node_type: "chunk".to_owned(),
                title: format!("Node {ordinal}"),
                content_text: "content".to_owned(),
                summary: None,
                attributes: escaped_attribute.clone(),
                tags: Vec::new(),
                source_locator: json!({}),
            })
            .collect();
        assert!(
            knowledge_material_ingest_payload_bytes(&oversized_metadata)
                > XINGSHI_KNOWLEDGE_MATERIAL_MAX_TOTAL_BYTES
        );
        let error = oversized_metadata
            .validate()
            .expect_err("payload above the aggregate budget must be rejected");
        assert_eq!(error.field(), "knowledge_material_entries");
    }

    #[test]
    fn knowledge_search_uses_bounded_non_zero_weights() {
        let mut request = XingshiKnowledgeSearchRequest {
            workspace_id: "workspace-main".to_owned(),
            source_key: None,
            resource_id: Some(1),
            query: "chapter opening".to_owned(),
            mode: XingshiKnowledgeSearchMode::Hybrid,
            weights: Some(XingshiKnowledgeSearchWeights::default()),
            limit: 20,
        };
        request.validate().expect("search request");
        request.source_key = Some("external:module:item-1".to_owned());
        request.resource_id = None;
        request.validate().expect("external source-only scope");
        request.weights = Some(XingshiKnowledgeSearchWeights {
            direct: 0,
            semantic: 0,
            vector: 0,
        });
        assert!(request.validate().is_err());
    }

    #[test]
    fn external_material_uses_the_same_ingest_contract_without_local_projection() {
        let mut request = resource_ingest_request();
        request.source_kind = XingshiKnowledgeMaterialSourceKind::ExternalItem;
        request.source_key = "external:module:item-1".to_owned();
        request.source_revision = "external-revision-7".to_owned();
        request.resource_id = None;
        request.item_id = None;
        request.credential_revision = None;
        request.validate().expect("external material ingest");
    }

    #[test]
    fn formal_material_identities_use_current_source_revisions() {
        let resource = local_resource_knowledge_material_identity(7, 3);
        assert_eq!(resource.source_key, "local:resource:7");
        assert_eq!(resource.source_revision, "credential-3");

        let item = local_item_knowledge_material_identity(7, "chapter-1", 3);
        assert_eq!(item.source_key, "local:resource:7:item:chapter-1");
        assert_eq!(item.source_revision, "credential-3");

        let external = external_item_knowledge_material_identity("bilibili", 20, 9);
        assert_eq!(external.source_key, "external:bilibili:20");
        assert_eq!(external.source_revision, "row-9");
        assert_eq!(
            external.completion_probe(),
            XingshiKnowledgeMaterialCompletionProbe {
                source_key: "external:bilibili:20".to_owned(),
                source_revision: "row-9".to_owned(),
            }
        );
    }

    fn resource_ingest_request() -> XingshiKnowledgeMaterialIngestRequest {
        XingshiKnowledgeMaterialIngestRequest {
            workspace_id: "workspace-main".to_owned(),
            source_kind: XingshiKnowledgeMaterialSourceKind::LocalItem,
            source_key: "local:resource:1:item:item-1".to_owned(),
            source_revision: "credential-2".to_owned(),
            resource_id: Some(1),
            item_id: Some("item-1".to_owned()),
            credential_revision: Some(2),
            source_sha256: "a".repeat(64),
            cleaned_copy_ref: "resource-1-cleaned-copy.txt".to_owned(),
            category: "narrative".to_owned(),
            ingest_id: "stage3-resource-1-run-1".to_owned(),
            entries: vec![
                XingshiKnowledgeMaterialEntryInput {
                    node_key: "root".to_owned(),
                    parent_node_key: None,
                    ordinal: 0,
                    node_type: "document".to_owned(),
                    title: "Book".to_owned(),
                    content_text: "Complete source.".to_owned(),
                    summary: None,
                    attributes: json!({}),
                    tags: Vec::new(),
                    source_locator: json!({"start_line": 1, "end_line": 2}),
                },
                XingshiKnowledgeMaterialEntryInput {
                    node_key: "child".to_owned(),
                    parent_node_key: Some("root".to_owned()),
                    ordinal: 0,
                    node_type: "chapter".to_owned(),
                    title: "Chapter".to_owned(),
                    content_text: "Complete source.".to_owned(),
                    summary: Some("One chapter.".to_owned()),
                    attributes: json!({"event": "opening"}),
                    tags: vec!["opening".to_owned()],
                    source_locator: json!({"start_line": 1, "end_line": 2}),
                },
            ],
            indexed_at_unix_ms: 1_000,
        }
    }

    fn pending_submission() -> XingshiPendingKnowledgeSubmission {
        XingshiPendingKnowledgeSubmission {
            workspace_id: "workspace-main".to_owned(),
            candidate_key: "resource-1-candidate-1".to_owned(),
            title: Some("Candidate".to_owned()),
            content_text: "One bounded knowledge candidate.".to_owned(),
            content_payload: json!({}),
            source_kind: XingshiKnowledgeSourceKind::Resource,
            source_ref: "resource-1".to_owned(),
            source_detail: json!({"anchor": "chapter-1"}),
            resource_id: Some(1),
            credential_revision: Some(2),
            content_anchor: Some("chapter-1".to_owned()),
            material_refs: vec!["index/chapter-1.json".to_owned()],
            task_id: Some("task-1".to_owned()),
            run_id: Some("run-1".to_owned()),
            extensions: json!({}),
            submitted_at_unix_ms: 1_000,
        }
    }
}
