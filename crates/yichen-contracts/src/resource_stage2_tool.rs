use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::resource_stage1_pending::{invalid, validate_json};
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES,
    RESOURCE_INDEX_ARTIFACT_MAX_COUNT, ResourceStage2CandidateStatus,
    ResourceStage2VerificationStatus,
};

pub const RESOURCE_STAGE2_READ_TOOL_NAME: &str = "resource_stage2_read";
pub const RESOURCE_STAGE2_WRITE_TOOL_NAME: &str = "resource_stage2_write";
pub const RESOURCE_STAGE2_SUBMIT_TOOL_NAME: &str = "submit_stage2_node_result";
pub const RESOURCE_STAGE2_BAIDU_BAIKE_SEARCH_TOOL_NAME: &str = "search_baidu_baike";
pub const RESOURCE_STAGE2_BAIDU_BAIKE_READ_TOOL_NAME: &str = "read_baidu_baike";
pub const RESOURCE_STAGE2_WIKIPEDIA_SEARCH_TOOL_NAME: &str = "search_wikipedia";
pub const RESOURCE_STAGE2_WIKIPEDIA_READ_TOOL_NAME: &str = "read_wikipedia_page";
pub const RESOURCE_STAGE2_WEB_PAGE_READ_TOOL_NAME: &str = "read_web_page_full";
pub const RESOURCE_STAGE2_TOOL_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE2_TOOL_MAX_PAGE_SIZE: u16 = 100;
pub const RESOURCE_STAGE2_TOOL_MAX_BATCH_ITEMS: usize = 64;
pub const RESOURCE_STAGE2_RESEARCH_QUERY_MAX_BYTES: usize = 512;
pub const RESOURCE_STAGE2_RESEARCH_MAX_RESULTS: u8 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2ToolBindingMode {
    Information,
    Verification,
    PipelineAuthoring,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2AuthoringTargetKind {
    ClassificationCatalog,
    PipelineCatalog,
}

/// Server-injected authority. This context is never accepted from model tool
/// arguments, preventing owner/session/run spoofing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ToolTrustedContext {
    pub owner_id: String,
    pub run_id: String,
    pub mode: ResourceStage2ToolBindingMode,
    pub session_id: Option<String>,
    pub node_id: Option<String>,
    pub authoring_target: Option<ResourceStage2AuthoringTargetKind>,
    pub authoring_target_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub generation: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage2ReadAction {
    ReadContext,
    ReadFieldContractPage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadVisibleCandidatePage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadArtifactRef {
        artifact_ref: String,
    },
    ReadLockedCandidatePage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadCatalogDraft {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadPipelineDraft {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadValidationPage {
        cursor: Option<String>,
        page_size: u16,
    },
}

/// Model-visible read request. Authority identifiers are intentionally absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ReadRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub base_revision: u64,
    pub action: ResourceStage2ReadAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2FieldWrite {
    pub field_id: String,
    pub status: ResourceStage2CandidateStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub values: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_refs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2NodeSource {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2NodeResultField {
    pub field_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub values: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ResourceStage2NodeSource>,
}

/// The only model-visible submission for a Stage 2 content node. The host
/// owns the current session revision, source artifacts and node finalization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2NodeSubmitRequest {
    pub fields: Vec<ResourceStage2NodeResultField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2NodeSubmitResult {
    pub submitted_field_ids: Vec<String>,
}

/// Searches Baidu Baike by title. Authentication is deliberately absent from
/// the model-visible request and is supplied by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2BaiduBaikeSearchRequest {
    pub title: String,
    pub limit: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2BaiduBaikeCandidate {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub lemma_id: u64,
    pub title: String,
    pub description: Option<String>,
    pub is_default: bool,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2BaiduBaikeSearchResult {
    pub candidates: Vec<ResourceStage2BaiduBaikeCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2BaiduBaikeReadRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub lemma_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2BaiduBaikeReadResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub lemma_id: u64,
    pub title: String,
    pub description: Option<String>,
    pub url: String,
    pub summary: Option<String>,
    pub abstract_text: Option<String>,
    pub content_text: Option<String>,
    pub classifications: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WikipediaSearchRequest {
    pub query: String,
    pub language: String,
    pub limit: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WikipediaCandidate {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_id: u64,
    pub title: String,
    pub snippet_html: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WikipediaSearchResult {
    pub language: String,
    pub candidates: Vec<ResourceStage2WikipediaCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WikipediaReadRequest {
    pub language: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WikipediaReadResult {
    pub language: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_id: u64,
    pub title: String,
    pub url: String,
    pub extract: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WebPageReadRequest {
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WebPageReadResult {
    pub source_url: String,
    pub final_url: String,
    pub content_type: String,
    pub body: String,
    pub lossy_utf8: bool,
}

impl ResourceStage2BaiduBaikeSearchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_research_query("resource_stage2_tool.baidu_title", &self.title)?;
        validate_research_limit("resource_stage2_tool.baidu_limit", self.limit)
    }
}

impl ResourceStage2BaiduBaikeReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.lemma_id == 0 {
            return Err(invalid(
                "resource_stage2_tool.baidu_lemma_id",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2WikipediaSearchRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_research_query("resource_stage2_tool.wikipedia_query", &self.query)?;
        validate_wikipedia_language(&self.language)?;
        validate_research_limit("resource_stage2_tool.wikipedia_limit", self.limit)
    }
}

impl ResourceStage2WikipediaReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_wikipedia_language(&self.language)?;
        if self.page_id == 0 {
            return Err(invalid(
                "resource_stage2_tool.wikipedia_page_id",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2WebPageReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let url = self.url.as_str();
        if url != url.trim()
            || url.len() > 8_192
            || !(url.starts_with("https://") || url.starts_with("http://"))
            || url.chars().any(char::is_whitespace)
        {
            return Err(invalid(
                "resource_stage2_tool.web_page_url",
                "must be an absolute HTTP or HTTPS URL of at most 8192 bytes",
            ));
        }
        Ok(())
    }
}

fn validate_research_query(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value != value.trim()
        || value.len() > RESOURCE_STAGE2_RESEARCH_QUERY_MAX_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(invalid(
            field,
            "must be trimmed, non-empty, and at most 512 bytes",
        ));
    }
    Ok(())
}

fn validate_research_limit(field: &'static str, limit: u8) -> Result<(), ContractValidationError> {
    if limit == 0 || limit > RESOURCE_STAGE2_RESEARCH_MAX_RESULTS {
        return Err(invalid(field, "must be between 1 and 20"));
    }
    Ok(())
}

fn validate_wikipedia_language(value: &str) -> Result<(), ContractValidationError> {
    if !(2..=16).contains(&value.len())
        || !value.as_bytes()[0].is_ascii_lowercase()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
        || value.ends_with('-')
        || value.contains("--")
    {
        return Err(invalid(
            "resource_stage2_tool.wikipedia_language",
            "must be a lowercase Wikipedia language code",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2VerificationWrite {
    pub field_id: String,
    pub status: ResourceStage2VerificationStatus,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage2AuthoringOperation {
    ReplaceAggregate {
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        payload: Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage2WriteAction {
    UpsertFields {
        fields: Vec<ResourceStage2FieldWrite>,
    },
    AppendArtifact {
        artifact: ResourceStage2ArtifactWrite,
    },
    FinalizeStep,
    UpsertVerifications {
        verifications: Vec<ResourceStage2VerificationWrite>,
    },
    FinalizeVerification,
    ApplyCatalogOps {
        operations: Vec<ResourceStage2AuthoringOperation>,
    },
    ApplyPipelineOps {
        operations: Vec<ResourceStage2AuthoringOperation>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ArtifactWrite {
    pub media_type: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub content: Value,
}

/// Model-visible write request. `base_revision` is the complete optimistic
/// concurrency fence; owner, session and run stay in trusted context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2WriteRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub base_revision: u64,
    pub action: ResourceStage2WriteAction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ToolPage {
    pub next_cursor: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub entries: Vec<Value>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ToolWriteReceipt {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub finalized: bool,
    pub artifact_ref: Option<String>,
}

impl ResourceStage2NodeSubmitRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.fields.is_empty() || self.fields.len() > RESOURCE_STAGE2_TOOL_MAX_BATCH_ITEMS {
            return Err(invalid(
                "resource_stage2_tool.fields",
                "must contain between 1 and 64 items",
            ));
        }
        let mut field_ids = std::collections::BTreeSet::new();
        for field in &self.fields {
            validate_identifier("resource_stage2_tool.field_id", &field.field_id)?;
            if !field_ids.insert(field.field_id.as_str()) {
                return Err(invalid(
                    "resource_stage2_tool.field_id",
                    "must not repeat within one submission",
                ));
            }
            for value in &field.values {
                validate_json("resource_stage2_tool.field_value", value)?;
            }
            if field.sources.len() > RESOURCE_INDEX_ARTIFACT_MAX_COUNT {
                return Err(invalid(
                    "resource_stage2_tool.sources",
                    "contains too many sources",
                ));
            }
            if field.values.is_empty() && !field.sources.is_empty() {
                return Err(invalid(
                    "resource_stage2_tool.sources",
                    "empty results cannot retain sources",
                ));
            }
            for source in &field.sources {
                let url = source.url.trim();
                if url != source.url
                    || !(url.starts_with("https://") || url.starts_with("http://"))
                    || url.chars().any(char::is_whitespace)
                {
                    return Err(invalid(
                        "resource_stage2_tool.source_url",
                        "must be an absolute HTTP or HTTPS URL",
                    ));
                }
                if source
                    .title
                    .as_deref()
                    .is_some_and(|title| title.trim().is_empty() || title.len() > 1_024)
                {
                    return Err(invalid(
                        "resource_stage2_tool.source_title",
                        "must be non-empty and at most 1024 bytes when present",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl ResourceStage2ToolTrustedContext {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.validate_base()
    }

    pub fn validate_read(
        &self,
        request: &ResourceStage2ReadRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate_base()?;
        if request.base_revision == 0 {
            return Err(invalid(
                "resource_stage2_tool.base_revision",
                "must be positive",
            ));
        }
        let action = &request.action;
        let allowed = match self.mode {
            ResourceStage2ToolBindingMode::Information => matches!(
                action,
                ResourceStage2ReadAction::ReadContext
                    | ResourceStage2ReadAction::ReadFieldContractPage { .. }
                    | ResourceStage2ReadAction::ReadVisibleCandidatePage { .. }
                    | ResourceStage2ReadAction::ReadArtifactRef { .. }
            ),
            ResourceStage2ToolBindingMode::Verification => matches!(
                action,
                ResourceStage2ReadAction::ReadContext
                    | ResourceStage2ReadAction::ReadFieldContractPage { .. }
                    | ResourceStage2ReadAction::ReadLockedCandidatePage { .. }
                    | ResourceStage2ReadAction::ReadArtifactRef { .. }
            ),
            ResourceStage2ToolBindingMode::PipelineAuthoring => matches!(
                action,
                ResourceStage2ReadAction::ReadCatalogDraft { .. }
                    | ResourceStage2ReadAction::ReadPipelineDraft { .. }
                    | ResourceStage2ReadAction::ReadValidationPage { .. }
            ),
        };
        if !allowed {
            return Err(invalid(
                "resource_stage2_tool.read_action",
                "is not allowed by the trusted binding mode",
            ));
        }
        match (&self.authoring_target, action) {
            (
                Some(ResourceStage2AuthoringTargetKind::ClassificationCatalog),
                ResourceStage2ReadAction::ReadPipelineDraft { .. },
            )
            | (
                Some(ResourceStage2AuthoringTargetKind::PipelineCatalog),
                ResourceStage2ReadAction::ReadCatalogDraft { .. },
            ) => {
                return Err(invalid(
                    "resource_stage2_tool.read_action",
                    "does not match the trusted authoring target",
                ));
            }
            _ => {}
        }
        validate_read_action(action)
    }

    pub fn validate_write(
        &self,
        request: &ResourceStage2WriteRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate_base()?;
        if request.base_revision == 0 {
            return Err(invalid(
                "resource_stage2_tool.base_revision",
                "must be positive",
            ));
        }
        let allowed = match self.mode {
            ResourceStage2ToolBindingMode::Information => matches!(
                &request.action,
                ResourceStage2WriteAction::UpsertFields { .. }
                    | ResourceStage2WriteAction::AppendArtifact { .. }
                    | ResourceStage2WriteAction::FinalizeStep
            ),
            ResourceStage2ToolBindingMode::Verification => matches!(
                &request.action,
                ResourceStage2WriteAction::UpsertVerifications { .. }
                    | ResourceStage2WriteAction::FinalizeVerification
            ),
            ResourceStage2ToolBindingMode::PipelineAuthoring => matches!(
                &request.action,
                ResourceStage2WriteAction::ApplyCatalogOps { .. }
                    | ResourceStage2WriteAction::ApplyPipelineOps { .. }
            ),
        };
        if !allowed {
            return Err(invalid(
                "resource_stage2_tool.write_action",
                "is not allowed by the trusted binding mode",
            ));
        }
        match (&self.authoring_target, &request.action) {
            (
                Some(ResourceStage2AuthoringTargetKind::ClassificationCatalog),
                ResourceStage2WriteAction::ApplyPipelineOps { .. },
            )
            | (
                Some(ResourceStage2AuthoringTargetKind::PipelineCatalog),
                ResourceStage2WriteAction::ApplyCatalogOps { .. },
            ) => {
                return Err(invalid(
                    "resource_stage2_tool.write_action",
                    "does not match the trusted authoring target",
                ));
            }
            _ => {}
        }
        validate_write_action(&request.action)
    }

    fn validate_base(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_tool.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage2_tool.run_id", &self.run_id)?;
        if self.expires_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage2_tool.expires_at_unix_ms",
                "must be positive",
            ));
        }
        match self.mode {
            ResourceStage2ToolBindingMode::Information
            | ResourceStage2ToolBindingMode::Verification => {
                let session = self.session_id.as_deref().ok_or_else(|| {
                    invalid(
                        "resource_stage2_tool.session_id",
                        "is required for session work",
                    )
                })?;
                validate_identifier("resource_stage2_tool.session_id", session)?;
                let node = self.node_id.as_deref().ok_or_else(|| {
                    invalid(
                        "resource_stage2_tool.node_id",
                        "is required for session work",
                    )
                })?;
                validate_identifier("resource_stage2_tool.node_id", node)?;
                if self.generation.unwrap_or(0) == 0 {
                    return Err(invalid(
                        "resource_stage2_tool.generation",
                        "must be positive for session work",
                    ));
                }
                if self.authoring_target.is_some() || self.authoring_target_id.is_some() {
                    return Err(invalid(
                        "resource_stage2_tool.authoring",
                        "session work cannot retain an authoring target",
                    ));
                }
            }
            ResourceStage2ToolBindingMode::PipelineAuthoring => {
                let target_id = self.authoring_target_id.as_deref().ok_or_else(|| {
                    invalid("resource_stage2_tool.authoring_target_id", "is required")
                })?;
                validate_identifier("resource_stage2_tool.authoring_target_id", target_id)?;
                if target_id
                    .parse::<u64>()
                    .ok()
                    .filter(|value| *value > 0 && value.to_string() == target_id)
                    .is_none()
                {
                    return Err(invalid(
                        "resource_stage2_tool.authoring_target_id",
                        "must be a canonical positive aggregate ID",
                    ));
                }
                if self.authoring_target.is_none()
                    || self.generation.unwrap_or(0) == 0
                    || self.session_id.is_some()
                    || self.node_id.is_some()
                {
                    return Err(invalid(
                        "resource_stage2_tool.authoring",
                        "requires only a target ID, target kind, and generation",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn validate_read_action(action: &ResourceStage2ReadAction) -> Result<(), ContractValidationError> {
    let page = match action {
        ResourceStage2ReadAction::ReadFieldContractPage { cursor, page_size }
        | ResourceStage2ReadAction::ReadVisibleCandidatePage { cursor, page_size }
        | ResourceStage2ReadAction::ReadLockedCandidatePage { cursor, page_size }
        | ResourceStage2ReadAction::ReadCatalogDraft { cursor, page_size }
        | ResourceStage2ReadAction::ReadPipelineDraft { cursor, page_size }
        | ResourceStage2ReadAction::ReadValidationPage { cursor, page_size } => {
            Some((cursor, page_size))
        }
        ResourceStage2ReadAction::ReadContext
        | ResourceStage2ReadAction::ReadArtifactRef { .. } => None,
    };
    if let Some((cursor, page_size)) = page {
        if *page_size == 0 || *page_size > RESOURCE_STAGE2_TOOL_MAX_PAGE_SIZE {
            return Err(invalid(
                "resource_stage2_tool.page_size",
                "is outside the supported range",
            ));
        }
        if cursor.as_ref().is_some_and(|cursor| cursor.len() > 512) {
            return Err(invalid(
                "resource_stage2_tool.cursor",
                "must contain at most 512 bytes",
            ));
        }
    }
    if let ResourceStage2ReadAction::ReadArtifactRef { artifact_ref } = action {
        validate_identifier("resource_stage2_tool.artifact_ref", artifact_ref)?;
        if artifact_ref
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0 && value.to_string() == artifact_ref.as_str())
            .is_none()
        {
            return Err(invalid(
                "resource_stage2_tool.artifact_ref",
                "must be a canonical positive artifact ID",
            ));
        }
    }
    Ok(())
}

fn validate_write_action(
    action: &ResourceStage2WriteAction,
) -> Result<(), ContractValidationError> {
    match action {
        ResourceStage2WriteAction::UpsertFields { fields } => {
            if fields.is_empty() || fields.len() > RESOURCE_STAGE2_TOOL_MAX_BATCH_ITEMS {
                return Err(invalid(
                    "resource_stage2_tool.fields",
                    "must contain between 1 and 64 items",
                ));
            }
            for field in fields {
                validate_identifier("resource_stage2_tool.field_id", &field.field_id)?;
                match field.status {
                    ResourceStage2CandidateStatus::Missing => {
                        return Err(invalid(
                            "resource_stage2_tool.field_status",
                            "model writes cannot submit missing",
                        ));
                    }
                    ResourceStage2CandidateStatus::Present if field.values.is_empty() => {
                        return Err(invalid(
                            "resource_stage2_tool.field_value",
                            "present fields require values",
                        ));
                    }
                    ResourceStage2CandidateStatus::Unknown
                    | ResourceStage2CandidateStatus::NotApplicable
                        if !field.values.is_empty() =>
                    {
                        return Err(invalid(
                            "resource_stage2_tool.field_value",
                            "unknown or not-applicable fields cannot contain values",
                        ));
                    }
                    _ => {}
                }
                for value in &field.values {
                    validate_json("resource_stage2_tool.field_value", value)?;
                }
                if field.source_refs.len() > RESOURCE_INDEX_ARTIFACT_MAX_COUNT
                    || field.source_refs.iter().any(|reference| {
                        reference
                            .parse::<u64>()
                            .ok()
                            .filter(|value| *value > 0 && value.to_string() == reference.as_str())
                            .is_none()
                    })
                    || field.source_refs.windows(2).any(|pair| pair[0] >= pair[1])
                {
                    return Err(invalid(
                        "resource_stage2_tool.source_refs",
                        "must be sorted unique positive artifact IDs",
                    ));
                }
            }
        }
        ResourceStage2WriteAction::AppendArtifact { artifact } => {
            let encoded = serde_json::to_vec(&artifact.content).map_err(|_| {
                invalid("resource_stage2_tool.artifact_content", "cannot be encoded")
            })?;
            if artifact.media_type.trim().is_empty()
                || encoded.len() > RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES
            {
                return Err(invalid(
                    "resource_stage2_tool.media_type",
                    "must be non-empty and use the managed artifact size limit",
                ));
            }
            validate_json("resource_stage2_tool.artifact_content", &artifact.content)?;
        }
        ResourceStage2WriteAction::UpsertVerifications { verifications } => {
            if verifications.is_empty()
                || verifications.len() > RESOURCE_STAGE2_TOOL_MAX_BATCH_ITEMS
            {
                return Err(invalid(
                    "resource_stage2_tool.verifications",
                    "must contain between 1 and 64 items",
                ));
            }
            for verification in verifications {
                validate_identifier("resource_stage2_tool.field_id", &verification.field_id)?;
                if verification.status == ResourceStage2VerificationStatus::Pending {
                    return Err(invalid(
                        "resource_stage2_tool.verification_status",
                        "model writes cannot submit pending verification",
                    ));
                }
            }
        }
        ResourceStage2WriteAction::ApplyCatalogOps { operations }
        | ResourceStage2WriteAction::ApplyPipelineOps { operations } => {
            if operations.len() != 1 {
                return Err(invalid(
                    "resource_stage2_tool.operations",
                    "must contain exactly one aggregate replacement",
                ));
            }
            for operation in operations {
                match operation {
                    ResourceStage2AuthoringOperation::ReplaceAggregate { payload } => {
                        validate_json("resource_stage2_tool.operation.payload", payload)?;
                        if !payload.is_object() {
                            return Err(invalid(
                                "resource_stage2_tool.operation.payload",
                                "must be an object",
                            ));
                        }
                    }
                }
            }
        }
        ResourceStage2WriteAction::FinalizeStep
        | ResourceStage2WriteAction::FinalizeVerification => {}
    }
    Ok(())
}

impl ResourceStage2ToolPage {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.revision == 0
            || self.entries.len() > usize::from(RESOURCE_STAGE2_TOOL_MAX_PAGE_SIZE)
        {
            return Err(invalid(
                "resource_stage2_tool.page",
                "contains an invalid revision or more than 100 entries",
            ));
        }
        for entry in &self.entries {
            validate_json("resource_stage2_tool.page.entries", entry)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(mode: ResourceStage2ToolBindingMode) -> ResourceStage2ToolTrustedContext {
        ResourceStage2ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-1".to_owned(),
            mode,
            session_id: Some("session-1".to_owned()),
            node_id: Some("node-1".to_owned()),
            authoring_target: None,
            authoring_target_id: None,
            generation: Some(1),
            expires_at_unix_ms: 1,
        }
    }

    #[test]
    fn mode_rejects_cross_lane_write() {
        let request = ResourceStage2WriteRequest {
            base_revision: 1,
            action: ResourceStage2WriteAction::FinalizeVerification,
        };
        assert_eq!(
            context(ResourceStage2ToolBindingMode::Information)
                .validate_write(&request)
                .expect_err("wrong lane must fail")
                .field(),
            "resource_stage2_tool.write_action"
        );
    }

    #[test]
    fn model_request_has_no_authority_fields() {
        let json = serde_json::to_value(ResourceStage2ReadRequest {
            base_revision: 1,
            action: ResourceStage2ReadAction::ReadContext,
        })
        .expect("serialize");
        assert!(json.get("owner_id").is_none());
        assert!(json.get("session_id").is_none());
        assert!(json.get("run_id").is_none());
    }

    #[test]
    fn research_requests_contain_only_business_arguments() {
        let baidu = serde_json::to_value(ResourceStage2BaiduBaikeSearchRequest {
            title: "示例作品".to_owned(),
            limit: 5,
        })
        .expect("serialize Baidu search");
        assert_eq!(baidu, serde_json::json!({"title": "示例作品", "limit": 5}));
        assert!(baidu.get("api_key").is_none());
        assert!(baidu.get("session_id").is_none());

        let page = ResourceStage2WebPageReadRequest {
            url: "http://example.com/article".to_owned(),
        };
        assert!(page.validate().is_ok());
        assert!(
            ResourceStage2WebPageReadRequest {
                url: "file:///C:/secret.txt".to_owned(),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn node_submit_result_hides_host_bookkeeping() {
        let json = serde_json::to_value(ResourceStage2NodeSubmitResult {
            submitted_field_ids: vec!["tags".to_owned()],
        })
        .expect("serialize submit result");
        assert_eq!(json, serde_json::json!({"submitted_field_ids": ["tags"]}));
        assert!(json.get("revision").is_none());
        assert!(json.get("completed").is_none());
        assert!(json.get("finalized").is_none());
    }

    #[test]
    fn research_request_limits_are_small_and_explicit() {
        assert!(
            ResourceStage2BaiduBaikeSearchRequest {
                title: "title".to_owned(),
                limit: RESOURCE_STAGE2_RESEARCH_MAX_RESULTS,
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceStage2BaiduBaikeSearchRequest {
                title: "title".to_owned(),
                limit: RESOURCE_STAGE2_RESEARCH_MAX_RESULTS + 1,
            }
            .validate()
            .is_err()
        );
        assert!(
            ResourceStage2WikipediaReadRequest {
                language: "zh".to_owned(),
                page_id: 1,
            }
            .validate()
            .is_ok()
        );
        assert!(
            ResourceStage2WikipediaReadRequest {
                language: "ZH".to_owned(),
                page_id: 1,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn model_cannot_submit_ambiguous_empty_present_field() {
        let request = ResourceStage2WriteRequest {
            base_revision: 1,
            action: ResourceStage2WriteAction::UpsertFields {
                fields: vec![ResourceStage2FieldWrite {
                    field_id: "summary".to_owned(),
                    status: ResourceStage2CandidateStatus::Present,
                    values: Vec::new(),
                    source_refs: Vec::new(),
                }],
            },
        };
        assert_eq!(
            context(ResourceStage2ToolBindingMode::Information)
                .validate_write(&request)
                .expect_err("empty present must fail")
                .field(),
            "resource_stage2_tool.field_value"
        );
    }

    #[test]
    fn field_evidence_refs_are_canonical_pending_artifact_ids() {
        let request = ResourceStage2WriteRequest {
            base_revision: 1,
            action: ResourceStage2WriteAction::UpsertFields {
                fields: vec![ResourceStage2FieldWrite {
                    field_id: "summary".to_owned(),
                    status: ResourceStage2CandidateStatus::Present,
                    values: vec![Value::String("summary".to_owned())],
                    source_refs: vec!["01".to_owned()],
                }],
            },
        };
        assert_eq!(
            context(ResourceStage2ToolBindingMode::Information)
                .validate_write(&request)
                .expect_err("non-canonical artifact reference must fail")
                .field(),
            "resource_stage2_tool.source_refs"
        );
    }

    #[test]
    fn artifact_write_uses_the_managed_index_artifact_limit() {
        let request = ResourceStage2WriteRequest {
            base_revision: 1,
            action: ResourceStage2WriteAction::AppendArtifact {
                artifact: ResourceStage2ArtifactWrite {
                    media_type: "text/plain".to_owned(),
                    content: Value::String("x".repeat(RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES)),
                },
            },
        };
        assert!(
            context(ResourceStage2ToolBindingMode::Information)
                .validate_write(&request)
                .is_err()
        );
    }

    #[test]
    fn authoring_context_requires_exact_target_id() {
        let mut trusted = context(ResourceStage2ToolBindingMode::PipelineAuthoring);
        trusted.session_id = None;
        trusted.node_id = None;
        trusted.authoring_target = Some(ResourceStage2AuthoringTargetKind::PipelineCatalog);
        trusted.authoring_target_id = Some("1".to_owned());
        trusted.generation = Some(1);
        assert!(
            trusted
                .validate_read(&ResourceStage2ReadRequest {
                    base_revision: 1,
                    action: ResourceStage2ReadAction::ReadPipelineDraft {
                        cursor: None,
                        page_size: 100,
                    },
                })
                .is_ok()
        );
        trusted.authoring_target_id = None;
        assert_eq!(
            trusted
                .validate_read(&ResourceStage2ReadRequest {
                    base_revision: 1,
                    action: ResourceStage2ReadAction::ReadPipelineDraft {
                        cursor: None,
                        page_size: 100,
                    },
                })
                .expect_err("target ID is mandatory")
                .field(),
            "resource_stage2_tool.authoring_target_id"
        );
    }

    #[test]
    fn tool_page_and_batch_limits_match_host_boundary() {
        let page = ResourceStage2ToolPage {
            next_cursor: None,
            entries: vec![Value::Null; 101],
            revision: 1,
        };
        assert!(page.validate().is_err());
        let request = ResourceStage2WriteRequest {
            base_revision: 1,
            action: ResourceStage2WriteAction::ApplyPipelineOps {
                operations: vec![
                    ResourceStage2AuthoringOperation::ReplaceAggregate {
                        payload: serde_json::json!({}),
                    },
                    ResourceStage2AuthoringOperation::ReplaceAggregate {
                        payload: serde_json::json!({}),
                    },
                ],
            },
        };
        let mut trusted = context(ResourceStage2ToolBindingMode::PipelineAuthoring);
        trusted.session_id = None;
        trusted.node_id = None;
        trusted.authoring_target = Some(ResourceStage2AuthoringTargetKind::PipelineCatalog);
        trusted.authoring_target_id = Some("1".to_owned());
        trusted.generation = Some(1);
        assert!(trusted.validate_write(&request).is_err());
    }

    #[test]
    fn wire_schema_matches_workbench_base_revision_and_kind_shape() {
        let read = serde_json::to_value(ResourceStage2ReadRequest {
            base_revision: 7,
            action: ResourceStage2ReadAction::ReadFieldContractPage {
                cursor: Some("next".to_owned()),
                page_size: 25,
            },
        })
        .expect("serialize read");
        assert_eq!(read["base_revision"], 7);
        assert_eq!(read["action"]["kind"], "read_field_contract_page");
        assert_eq!(read["action"]["cursor"], "next");
        assert_eq!(read["action"]["page_size"], 25);
        assert!(read["action"].get("page").is_none());

        let write = serde_json::to_value(ResourceStage2WriteRequest {
            base_revision: 7,
            action: ResourceStage2WriteAction::AppendArtifact {
                artifact: ResourceStage2ArtifactWrite {
                    media_type: "application/json".to_owned(),
                    content: serde_json::json!({"ok": true}),
                },
            },
        })
        .expect("serialize write");
        assert_eq!(write["action"]["kind"], "append_artifact");
        assert_eq!(
            write["action"]["artifact"]["media_type"],
            "application/json"
        );
        assert!(write["action"].get("content").is_none());
    }
}
