//! External index v2 contracts for the resource manager external modules.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const EXTERNAL_INDEX_V2_CONTRACT_VERSION: u32 = 1;
pub const EXTERNAL_INDEX_V2_MAX_CANDIDATES: usize = 512;
pub const EXTERNAL_INDEX_V2_LIST_LIMIT: u32 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ExternalIndexV2Role {
    Package,
    Item,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ExternalIndexV2UsagePipeline {
    Audio,
    Video,
    Web,
}

impl ExternalIndexV2UsagePipeline {
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Audio => "external.audio",
            Self::Video => "external.video",
            Self::Web => "external.web",
        }
    }

    pub fn from_id(value: &str) -> Option<Self> {
        match value {
            "external.audio" => Some(Self::Audio),
            "external.video" => Some(Self::Video),
            "external.web" => Some(Self::Web),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ChannelDescriptor {
    pub channel_id: String,
    pub display_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ResourceKindDescriptor {
    pub resource_kind: String,
    pub display_name: String,
    pub usage_pipeline: Option<ExternalIndexV2UsagePipeline>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2SourceFieldDescriptor {
    pub key: String,
    pub display_name: String,
    pub value_kind: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ModuleDescriptor {
    pub module_id: String,
    pub display_name: String,
    pub channels: Vec<ExternalIndexV2ChannelDescriptor>,
    pub resource_kinds: Vec<ExternalIndexV2ResourceKindDescriptor>,
    pub source_fields: Vec<ExternalIndexV2SourceFieldDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2CatalogResult {
    pub modules: Vec<ExternalIndexV2ModuleDescriptor>,
}

/// Platform-owned text projected from the latest explicitly imported source payload.
/// A missing value means that the provider response did not reliably supply
/// text for this exact resource.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ExternalIndexV2SourceContent {
    pub author: Option<String>,
    pub description: Option<String>,
}

/// User-authored display text. `None` follows the platform value while an
/// empty string is an intentional blank value. Exact-URL re-import clears
/// this layer before exposing the newly imported source payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ExternalIndexV2UserContent {
    pub author: Option<String>,
    pub description: Option<String>,
    pub comments: Option<String>,
}

/// Effective text displayed by list and detail views after applying the
/// user-authored layer over the latest explicitly imported source layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(default)]
pub struct ExternalIndexV2EffectiveContent {
    pub author: Option<String>,
    pub description: Option<String>,
    pub comments: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2Entry {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub module_resource_id: u64,
    pub role: ExternalIndexV2Role,
    pub resource_kind: String,
    pub remote_provider: Option<String>,
    pub remote_id: String,
    pub canonical_url: Option<String>,
    pub user_display_name: Option<String>,
    pub mechanical_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_fields: Value,
    pub source_content: ExternalIndexV2SourceContent,
    pub user_content: ExternalIndexV2UserContent,
    pub effective_content: ExternalIndexV2EffectiveContent,
    /// True only on list/search projections whose editable text is truncated.
    /// Call the detail endpoint before saving a full replacement.
    #[serde(default)]
    pub content_is_preview: bool,
    /// Opaque identity-scoped reference served only by the authenticated
    /// desktop cover protocol. Remote cover URLs never occupy this field.
    pub cover_ref: Option<String>,
    pub usage_pipeline: Option<ExternalIndexV2UsagePipeline>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_module_resource_id: Option<u64>,
    pub remote_status: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub row_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    /// Read-only formal knowledge projection for the current source version.
    /// Null means completion was not observed. This is not external-index state.
    #[serde(default)]
    pub knowledge_indexed: Option<bool>,
}

impl ExternalIndexV2Entry {
    #[must_use]
    pub fn public_key(&self) -> String {
        format!("{}:{}", self.module_id, self.module_resource_id)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ListRequest {
    pub module_id: Option<String>,
    /// Optional provider partition inside a module (for example `netease`).
    /// Filtering it in storage avoids loading every provider into the UI.
    pub remote_provider: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_module_resource_id: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub after_module_resource_id: Option<u64>,
    /// Case-insensitive text query applied before keyset pagination.
    pub query: Option<String>,
    /// Counts can be omitted on subsequent pages because they are stable for
    /// one navigation session and are more expensive than the page read.
    pub include_total: Option<bool>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ListResult {
    pub entries: Vec<ExternalIndexV2Entry>,
    pub has_more: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_after_module_resource_id: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub total_count: Option<u64>,
    /// Latest source-row update across the complete healthy aggregate. It is
    /// returned only for an unfiltered first-page overview with totals.
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub source_updated_at_unix_ms: Option<u64>,
    pub module_status: Vec<ExternalIndexV2ModuleStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ModuleStatus {
    pub module_id: String,
    pub status: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub entry_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub last_aggregate_sync_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ImportCandidate {
    pub resource_kind: String,
    pub remote_provider: Option<String>,
    pub remote_id: String,
    pub canonical_url: Option<String>,
    pub mechanical_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub source_fields: Value,
    pub usage_pipeline: ExternalIndexV2UsagePipeline,
    pub remote_status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ImportRequest {
    pub module_id: String,
    pub candidates: Vec<ExternalIndexV2ImportCandidate>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2Skipped {
    pub remote_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ImportResult {
    pub created: Vec<ExternalIndexV2Entry>,
    pub existing: Vec<ExternalIndexV2Entry>,
    pub skipped: Vec<ExternalIndexV2Skipped>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2SearchRequest {
    pub module_id: String,
    pub provider: Option<String>,
    pub query: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2SearchResult {
    pub candidates: Vec<ExternalIndexV2ImportCandidate>,
    pub skipped: Vec<ExternalIndexV2Skipped>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginStartRequest {
    pub module_id: String,
    pub provider: Option<String>,
    /// 登录方式：qr（默认）、qr_qq、qr_wechat 或 password；
    /// 渠道不支持的方式必须明确拒绝。
    #[serde(default)]
    pub login_method: Option<String>,
    /// 账号（密码登录时使用）。
    #[serde(default)]
    pub account: Option<String>,
    /// 密码（密码登录时使用，仅经本机 IPC 传递，不落库不进日志）。
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginStartResult {
    pub login_session_id: String,
    pub qr_content: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Array<Array<boolean>>"))]
    pub qr_matrix: Vec<Vec<bool>>,
    pub qr_image_png_base64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub qr_image_mime_type: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginPollRequest {
    pub module_id: String,
    pub provider: Option<String>,
    pub login_session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginCancelRequest {
    pub module_id: String,
    pub provider: Option<String>,
    pub login_session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginPollResult {
    pub status: String,
    pub account_name: Option<String>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginStatusRequest {
    pub module_id: String,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginStatusResult {
    pub logged_in: bool,
    pub account_name: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2LoginLogoutRequest {
    pub module_id: String,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2GetDetailRequest {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub module_resource_id: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2GetDetailResult {
    pub entry: ExternalIndexV2Entry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2UpdateEntryRequest {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub module_resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_row_revision: u64,
    /// `None` leaves the current override unchanged; an empty string clears it
    /// and restores the platform/mechanical name.
    pub user_display_name: Option<String>,
    /// `Some` fully replaces the user-authored text layer. `None` leaves the
    /// current layer unchanged. Inside a replacement, null fields follow
    /// source text and empty strings intentionally suppress it.
    pub user_content: Option<ExternalIndexV2UserContent>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2UpdateEntryResult {
    pub entry: ExternalIndexV2Entry,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2MergeRequest {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "Array<number>"))]
    pub package_ids: Vec<u64>,
    pub new_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2SplitRequest {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub package_module_resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "Array<number>"))]
    pub item_ids: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2DeleteRequest {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub module_resource_id: u64,
    pub expected_remote_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_row_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2MutationResult {
    pub entries: Vec<ExternalIndexV2Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2CreateWebPageRequest {
    pub url: String,
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2CreateWebPageResult {
    pub entry: ExternalIndexV2Entry,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ImportSourcesRequest {
    pub module_id: String,
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ImportSourceSummary {
    pub source_kind: String,
    pub remote_source_id: String,
    pub title: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub last_synced_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub reported_count: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ImportSourcesResult {
    pub sources: Vec<ExternalIndexV2ImportSourceSummary>,
    pub imported: Vec<ExternalIndexV2Entry>,
    pub skipped: Vec<ExternalIndexV2Skipped>,
}

/// Explicit, provider-scoped maintenance request for the persistent external
/// cover store. Index records are read-only inputs to this operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2CoverCacheCleanRequest {
    pub module_id: String,
    pub provider: String,
}

/// Counts returned by an explicit invalid-cover cleanup. Referenced valid
/// files are retained and no external-index row is changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2CoverCacheCleanResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scanned_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub scanned_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub retained_referenced_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub retained_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub deleted_orphan_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub deleted_temporary_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub deleted_invalid_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub deleted_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub delete_failed_count: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2PrepareLaunchRequest {
    pub module_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub module_resource_id: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExternalIndexV2LaunchPreparation {
    AudioReady {
        entry: Box<ExternalIndexV2Entry>,
        stream_url: String,
        mime_type: String,
        lyrics_lrc: Option<String>,
        lyrics_tlrc: Option<String>,
    },
    VideoReady {
        entry: Box<ExternalIndexV2Entry>,
        play_url: String,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        danmaku_cid: Option<u64>,
    },
    WebReady {
        url: String,
        entry: Box<ExternalIndexV2Entry>,
    },
    Unavailable {
        reason_code: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(rename_all = "snake_case")]
pub enum ExternalIndexV2BrowserKind {
    Chrome,
    Edge,
    Firefox,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserProfile {
    pub profile_id: String,
    pub profile_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserDetectEntry {
    pub browser: ExternalIndexV2BrowserKind,
    pub display_name: String,
    pub available: bool,
    pub reason: Option<String>,
    pub profiles: Vec<ExternalIndexV2BrowserProfile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserDetectResult {
    pub browsers: Vec<ExternalIndexV2BrowserDetectEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserImportBookmarksRequest {
    pub browser: ExternalIndexV2BrowserKind,
    pub profile_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserImportBookmarksResult {
    pub source_title: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub read_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub committed_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_count: u64,
    pub completed: bool,
    pub failure: Option<ExternalIndexV2BrowserImportBookmarksFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserImportBookmarksFailure {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2BrowserCaptureActiveTabRequest {
    pub browser: ExternalIndexV2BrowserKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ExternalIndexV2BrowserCaptureActiveTabResult {
    Captured {
        url: String,
        title: Option<String>,
    },
    NeedsPairing {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        port: u16,
        pairing_code: String,
        message: String,
    },
    BridgeUnavailable {
        code: String,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2WebPageTitleFailure {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ProbeWebPageRequest {
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ExternalIndexV2ProbeWebPageResult {
    pub url: String,
    pub title: Option<String>,
    pub fallback_display_name: String,
    pub failure: Option<ExternalIndexV2WebPageTitleFailure>,
}
