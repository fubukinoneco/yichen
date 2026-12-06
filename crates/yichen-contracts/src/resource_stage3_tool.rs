use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::resource_stage1_pending::invalid;
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, ResourceStage3ArtifactKind, ResourceStage3CandidateState,
    ResourceStage3ContentScope, ResourceStage3NodeKind, ResourceStage3SessionState,
    ResourceStage3SourceEncoding, ResourceStage3SourceLocator,
    resource_stage3_tool_package_digest_is_supported,
};

pub const RESOURCE_STAGE3_READ_TOOL_NAME: &str = "resource_stage3_read";
pub const RESOURCE_STAGE3_WRITE_TOOL_NAME: &str = "resource_stage3_write";
pub const RESOURCE_STAGE3_READ_HANDLER_REF: &str = "resource.stage3.resource_stage3_read";
pub const RESOURCE_STAGE3_WRITE_HANDLER_REF: &str = "resource.stage3.resource_stage3_write";
pub const RESOURCE_STAGE3_TOOL_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE3_TOOL_MAX_PAGE_SIZE: u16 = 8;
pub const RESOURCE_STAGE3_TOOL_MAX_BATCH_ITEMS: usize = 64;
pub const RESOURCE_STAGE3_TOOL_MAX_TOTAL_RECORDS: usize = 2_048;
pub const RESOURCE_STAGE3_TOOL_MAX_RECORD_TEXT_CHARS: usize = 16_384;
pub const RESOURCE_STAGE3_TOOL_MAX_NOTE_CHARS: usize = 8_192;
pub const RESOURCE_STAGE3_TOOL_MAX_OPERATION_RECEIPTS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3ToolMode {
    SemanticAuthoring,
    Verification,
}

/// Host-injected authority for one Stage 3 Workbench run. None of these
/// fields are accepted from model tool arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolTrustedContext {
    pub owner_id: String,
    pub run_id: String,
    pub draft_id: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub mode: ResourceStage3ToolMode,
    pub source_fence_sha256: String,
    pub tool_package_sha256: String,
    pub bound_ocr_experiment_id: Option<String>,
    pub bound_ocr_source_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3ToolReadAction {
    ReadContext,
    ReadFrozenSource,
    ReadFrozenSession,
    ReadArtifactPage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadNodePage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadCandidateSummary,
    ReadSemanticRecordPage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadVerificationRecordPage {
        cursor: Option<String>,
        page_size: u16,
    },
    ReadBoundOcrSummary,
    ReadBoundOcrTextPage {
        cursor: Option<String>,
        page_size: u16,
    },
}

/// Model-visible read request. Owner, resource, session, run and OCR binding
/// coordinates intentionally do not appear here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolReadRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub base_revision: u64,
    pub action: ResourceStage3ToolReadAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3SemanticRecordKind {
    Summary,
    Topic,
    Claim,
    Relation,
    Keyword,
    QuestionAnswer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SemanticRecord {
    pub record_id: String,
    pub node_id: String,
    pub record_kind: ResourceStage3SemanticRecordKind,
    pub statement: String,
    pub evidence_node_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3VerificationVerdict {
    Supported,
    NeedsRevision,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3VerificationRecord {
    pub verification_id: String,
    pub semantic_record_id: String,
    pub verdict: ResourceStage3VerificationVerdict,
    pub note: String,
    pub evidence_node_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3ToolWriteAction {
    UpsertSemanticRecords {
        records: Vec<ResourceStage3SemanticRecord>,
    },
    UpsertVerificationRecords {
        records: Vec<ResourceStage3VerificationRecord>,
    },
    Finalize,
}

/// Model-visible, replay-safe write request. `operation_id` identifies one
/// exact mutation; `base_revision` is the complete optimistic CAS fence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolWriteRequest {
    pub operation_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub base_revision: u64,
    pub action: ResourceStage3ToolWriteAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolContextSummary {
    pub run_id: String,
    pub draft_id: String,
    pub mode: ResourceStage3ToolMode,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub finalized: bool,
    pub final_digest: Option<String>,
    pub ocr_result_bound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolSourceSummary {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub content_scope: ResourceStage3ContentScope,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub content_sha256: String,
    pub encoding: ResourceStage3SourceEncoding,
    pub decoder_version: String,
    pub source_fence_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolSessionSummary {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub read_pipeline_id: String,
    pub read_pipeline_sha256: String,
    pub rag_pipeline_id: Option<String>,
    pub rag_pipeline_sha256: Option<String>,
    pub prompt_bundle_sha256: String,
    pub tool_package_id: String,
    pub tool_package_version: String,
    pub tool_package_sha256: String,
    pub state: ResourceStage3SessionState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolArtifactSummary {
    pub artifact_id: String,
    pub kind: ResourceStage3ArtifactKind,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    pub content_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_count: u64,
    pub source_artifact_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolNodeSummary {
    pub node_id: String,
    pub parent_node_id: Option<String>,
    pub kind: ResourceStage3NodeKind,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ordinal: u64,
    pub title: Option<String>,
    pub source_locator: ResourceStage3SourceLocator,
    pub body_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub analysis_revision: Option<u64>,
    pub retrievable: bool,
    pub text: Option<String>,
    pub text_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolCandidateSummary {
    pub candidate_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub source_fence_sha256: String,
    pub manifest_sha256: String,
    pub state: ResourceStage3CandidateState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub artifact_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub node_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub retrieval_node_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unresolved_effect_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolOcrSummary {
    pub experiment_id: String,
    pub source_sha256: String,
    pub engine_id: String,
    pub engine_version: String,
    pub model_revision: Option<String>,
    pub config_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub wall_time_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub peak_rss_bytes: Option<u64>,
    pub output_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolOcrTextChunk {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_index: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub chunk_index: u32,
    pub page_source_sha256: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ResourceStage3ToolReadEntry {
    Context(ResourceStage3ToolContextSummary),
    Source(ResourceStage3ToolSourceSummary),
    Session(ResourceStage3ToolSessionSummary),
    Artifact(ResourceStage3ToolArtifactSummary),
    Node(ResourceStage3ToolNodeSummary),
    Candidate(ResourceStage3ToolCandidateSummary),
    SemanticRecord(ResourceStage3SemanticRecord),
    VerificationRecord(ResourceStage3VerificationRecord),
    OcrSummary(ResourceStage3ToolOcrSummary),
    OcrTextChunk(ResourceStage3ToolOcrTextChunk),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolReadPage {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub finalized: bool,
    pub next_cursor: Option<String>,
    pub entries: Vec<ResourceStage3ToolReadEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolOperationReceipt {
    pub operation_id: String,
    pub request_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resulting_revision: u64,
    pub finalized: bool,
    pub final_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ToolDraft {
    pub draft_id: String,
    pub owner_id: String,
    pub run_id: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub mode: ResourceStage3ToolMode,
    pub parent_draft_id: Option<String>,
    pub source_fence_sha256: String,
    pub tool_package_sha256: String,
    pub bound_ocr_experiment_id: Option<String>,
    pub bound_ocr_source_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub finalized: bool,
    pub semantic_records: Vec<ResourceStage3SemanticRecord>,
    pub verification_records: Vec<ResourceStage3VerificationRecord>,
    pub applied_operations: Vec<ResourceStage3ToolOperationReceipt>,
    pub final_digest: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceStage3ToolTrustedContext {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_tool.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage3_tool.run_id", &self.run_id)?;
        validate_identifier("resource_stage3_tool.draft_id", &self.draft_id)?;
        validate_identifier("resource_stage3_tool.session_id", &self.session_id)?;
        if self.resource_id == 0 || self.generation == 0 || self.expires_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage3_tool.context",
                "resource, generation and expiry must be positive",
            ));
        }
        validate_sha256(
            "resource_stage3_tool.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_stage3_tool.tool_package_sha256",
            &self.tool_package_sha256,
        )?;
        if !resource_stage3_tool_package_digest_is_supported(&self.tool_package_sha256) {
            return Err(invalid(
                "resource_stage3_tool.tool_package_sha256",
                "does not match the installed Stage 3 package manifest",
            ));
        }
        match (
            self.bound_ocr_experiment_id.as_deref(),
            self.bound_ocr_source_sha256.as_deref(),
        ) {
            (Some(experiment_id), Some(source_sha256)) => {
                validate_identifier(
                    "resource_stage3_tool.bound_ocr_experiment_id",
                    experiment_id,
                )?;
                validate_sha256(
                    "resource_stage3_tool.bound_ocr_source_sha256",
                    source_sha256,
                )?;
            }
            (None, None) => {}
            _ => {
                return Err(invalid(
                    "resource_stage3_tool.ocr_binding",
                    "experiment ID and source digest must be supplied together",
                ));
            }
        }
        Ok(())
    }

    pub fn validate_read(
        &self,
        request: &ResourceStage3ToolReadRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if request.base_revision == 0 {
            return Err(invalid(
                "resource_stage3_tool.base_revision",
                "must be positive",
            ));
        }
        if matches!(
            request.action,
            ResourceStage3ToolReadAction::ReadBoundOcrSummary
                | ResourceStage3ToolReadAction::ReadBoundOcrTextPage { .. }
        ) && self.bound_ocr_experiment_id.is_none()
        {
            return Err(invalid(
                "resource_stage3_tool.read_action",
                "the run has no host-bound OCR experiment",
            ));
        }
        validate_read_action(&request.action)
    }

    pub fn validate_write(
        &self,
        request: &ResourceStage3ToolWriteRequest,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        validate_identifier("resource_stage3_tool.operation_id", &request.operation_id)?;
        if request.base_revision == 0 {
            return Err(invalid(
                "resource_stage3_tool.base_revision",
                "must be positive",
            ));
        }
        let lane_matches = matches!(
            (&self.mode, &request.action),
            (
                ResourceStage3ToolMode::SemanticAuthoring,
                ResourceStage3ToolWriteAction::UpsertSemanticRecords { .. }
                    | ResourceStage3ToolWriteAction::Finalize
            ) | (
                ResourceStage3ToolMode::Verification,
                ResourceStage3ToolWriteAction::UpsertVerificationRecords { .. }
                    | ResourceStage3ToolWriteAction::Finalize
            )
        );
        if !lane_matches {
            return Err(invalid(
                "resource_stage3_tool.write_action",
                "is not allowed by the trusted Stage 3 tool mode",
            ));
        }
        validate_write_action(&request.action)
    }
}

impl ResourceStage3ToolDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_tool_draft.draft_id", &self.draft_id)?;
        validate_identifier("resource_stage3_tool_draft.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage3_tool_draft.run_id", &self.run_id)?;
        validate_identifier("resource_stage3_tool_draft.session_id", &self.session_id)?;
        if let Some(parent) = &self.parent_draft_id {
            validate_identifier("resource_stage3_tool_draft.parent_draft_id", parent)?;
        }
        validate_sha256(
            "resource_stage3_tool_draft.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_stage3_tool_draft.tool_package_sha256",
            &self.tool_package_sha256,
        )?;
        match (
            self.bound_ocr_experiment_id.as_deref(),
            self.bound_ocr_source_sha256.as_deref(),
        ) {
            (Some(experiment_id), Some(source_sha256)) => {
                validate_identifier(
                    "resource_stage3_tool_draft.bound_ocr_experiment_id",
                    experiment_id,
                )?;
                validate_sha256(
                    "resource_stage3_tool_draft.bound_ocr_source_sha256",
                    source_sha256,
                )?;
            }
            (None, None) => {}
            _ => {
                return Err(invalid(
                    "resource_stage3_tool_draft.ocr_binding",
                    "experiment ID and source digest must be supplied together",
                ));
            }
        }
        if self.resource_id == 0
            || self.generation == 0
            || self.revision == 0
            || self.expires_at_unix_ms == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "resource_stage3_tool_draft",
                "contains an invalid revision, timestamp or resource binding",
            ));
        }
        match self.mode {
            ResourceStage3ToolMode::SemanticAuthoring => {
                if self.parent_draft_id.is_some() || !self.verification_records.is_empty() {
                    return Err(invalid(
                        "resource_stage3_tool_draft.mode",
                        "semantic authoring cannot bind a parent or verification records",
                    ));
                }
            }
            ResourceStage3ToolMode::Verification => {
                if self.parent_draft_id.is_none() || !self.semantic_records.is_empty() {
                    return Err(invalid(
                        "resource_stage3_tool_draft.mode",
                        "verification requires a parent and cannot own semantic records",
                    ));
                }
            }
        }
        validate_semantic_records(&self.semantic_records, true)?;
        validate_verification_records(&self.verification_records, true)?;
        if self.applied_operations.len() > RESOURCE_STAGE3_TOOL_MAX_OPERATION_RECEIPTS {
            return Err(invalid(
                "resource_stage3_tool_draft.applied_operations",
                "exceeds the bounded replay receipt count",
            ));
        }
        let mut operations = BTreeSet::new();
        for receipt in &self.applied_operations {
            validate_identifier(
                "resource_stage3_tool_draft.operation_id",
                &receipt.operation_id,
            )?;
            validate_sha256(
                "resource_stage3_tool_draft.request_sha256",
                &receipt.request_sha256,
            )?;
            if receipt.resulting_revision == 0 || !operations.insert(&receipt.operation_id) {
                return Err(invalid(
                    "resource_stage3_tool_draft.applied_operations",
                    "contains an invalid or duplicated receipt",
                ));
            }
            if let Some(digest) = &receipt.final_digest {
                validate_sha256("resource_stage3_tool_draft.final_digest", digest)?;
            }
        }
        match (&self.finalized, &self.final_digest) {
            (true, Some(digest)) => {
                validate_sha256("resource_stage3_tool_draft.final_digest", digest)
            }
            (false, None) => Ok(()),
            _ => Err(invalid(
                "resource_stage3_tool_draft.final_digest",
                "must be present exactly when the draft is finalized",
            )),
        }
    }
}

fn validate_read_action(
    action: &ResourceStage3ToolReadAction,
) -> Result<(), ContractValidationError> {
    let page = match action {
        ResourceStage3ToolReadAction::ReadArtifactPage { cursor, page_size }
        | ResourceStage3ToolReadAction::ReadNodePage { cursor, page_size }
        | ResourceStage3ToolReadAction::ReadSemanticRecordPage { cursor, page_size }
        | ResourceStage3ToolReadAction::ReadVerificationRecordPage { cursor, page_size }
        | ResourceStage3ToolReadAction::ReadBoundOcrTextPage { cursor, page_size } => {
            Some((cursor, page_size))
        }
        _ => None,
    };
    if let Some((cursor, page_size)) = page {
        if *page_size == 0 || *page_size > RESOURCE_STAGE3_TOOL_MAX_PAGE_SIZE {
            return Err(invalid(
                "resource_stage3_tool.page_size",
                "must be between 1 and 8",
            ));
        }
        if let Some(cursor) = cursor {
            if cursor.len() > 20
                || cursor
                    .parse::<usize>()
                    .ok()
                    .filter(|value| value.to_string() == *cursor)
                    .is_none()
            {
                return Err(invalid(
                    "resource_stage3_tool.cursor",
                    "must be a canonical decimal offset",
                ));
            }
        }
    }
    Ok(())
}

fn validate_write_action(
    action: &ResourceStage3ToolWriteAction,
) -> Result<(), ContractValidationError> {
    match action {
        ResourceStage3ToolWriteAction::UpsertSemanticRecords { records } => {
            validate_semantic_records(records, false)
        }
        ResourceStage3ToolWriteAction::UpsertVerificationRecords { records } => {
            validate_verification_records(records, false)
        }
        ResourceStage3ToolWriteAction::Finalize => Ok(()),
    }
}

fn validate_semantic_records(
    records: &[ResourceStage3SemanticRecord],
    allow_empty: bool,
) -> Result<(), ContractValidationError> {
    validate_batch_len(
        "resource_stage3_tool.semantic_records",
        records.len(),
        allow_empty,
    )?;
    let mut ids = BTreeSet::new();
    for record in records {
        validate_identifier("resource_stage3_tool.record_id", &record.record_id)?;
        validate_identifier("resource_stage3_tool.node_id", &record.node_id)?;
        validate_bounded_text(
            "resource_stage3_tool.statement",
            &record.statement,
            RESOURCE_STAGE3_TOOL_MAX_RECORD_TEXT_CHARS,
        )?;
        if !ids.insert(&record.record_id) {
            return Err(invalid(
                "resource_stage3_tool.semantic_records",
                "contains duplicated record IDs",
            ));
        }
        validate_evidence_ids(&record.evidence_node_ids)?;
    }
    Ok(())
}

fn validate_verification_records(
    records: &[ResourceStage3VerificationRecord],
    allow_empty: bool,
) -> Result<(), ContractValidationError> {
    validate_batch_len(
        "resource_stage3_tool.verification_records",
        records.len(),
        allow_empty,
    )?;
    let mut ids = BTreeSet::new();
    for record in records {
        validate_identifier(
            "resource_stage3_tool.verification_id",
            &record.verification_id,
        )?;
        validate_identifier(
            "resource_stage3_tool.semantic_record_id",
            &record.semantic_record_id,
        )?;
        validate_bounded_text(
            "resource_stage3_tool.verification_note",
            &record.note,
            RESOURCE_STAGE3_TOOL_MAX_NOTE_CHARS,
        )?;
        if !ids.insert(&record.verification_id) {
            return Err(invalid(
                "resource_stage3_tool.verification_records",
                "contains duplicated verification IDs",
            ));
        }
        validate_evidence_ids(&record.evidence_node_ids)?;
    }
    Ok(())
}

fn validate_batch_len(
    field: &'static str,
    len: usize,
    allow_empty: bool,
) -> Result<(), ContractValidationError> {
    let maximum = if allow_empty {
        RESOURCE_STAGE3_TOOL_MAX_TOTAL_RECORDS
    } else {
        RESOURCE_STAGE3_TOOL_MAX_BATCH_ITEMS
    };
    if len > maximum || (!allow_empty && len == 0) {
        return Err(invalid(field, "contains an invalid number of items"));
    }
    Ok(())
}

fn validate_evidence_ids(values: &[String]) -> Result<(), ContractValidationError> {
    if values.is_empty() || values.len() > RESOURCE_STAGE3_TOOL_MAX_BATCH_ITEMS {
        return Err(invalid(
            "resource_stage3_tool.evidence_node_ids",
            "must contain between 1 and 64 node IDs",
        ));
    }
    let mut unique = BTreeSet::new();
    for value in values {
        validate_identifier("resource_stage3_tool.evidence_node_id", value)?;
        if !unique.insert(value) {
            return Err(invalid(
                "resource_stage3_tool.evidence_node_ids",
                "contains duplicated node IDs",
            ));
        }
    }
    Ok(())
}

fn validate_bounded_text(
    field: &'static str,
    value: &str,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty()
        || value.chars().count() > maximum_chars
        || value.chars().any(|character| character == '\0')
    {
        return Err(invalid(
            field,
            "must be non-empty, bounded text without NUL",
        ));
    }
    Ok(())
}

fn validate_sha256(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(invalid(field, "must be a lowercase SHA-256 digest"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(mode: ResourceStage3ToolMode) -> ResourceStage3ToolTrustedContext {
        ResourceStage3ToolTrustedContext {
            owner_id: "owner-1".to_owned(),
            run_id: "run-1".to_owned(),
            draft_id: "draft-1".to_owned(),
            session_id: "session-1".to_owned(),
            resource_id: 1,
            generation: 1,
            mode,
            source_fence_sha256: "a".repeat(64),
            tool_package_sha256: crate::RESOURCE_STAGE3_TOOL_PACKAGE_DIGEST.to_owned(),
            bound_ocr_experiment_id: None,
            bound_ocr_source_sha256: None,
            expires_at_unix_ms: 100,
        }
    }

    #[test]
    fn model_request_has_no_authority_coordinates() {
        let value = serde_json::to_value(ResourceStage3ToolReadRequest {
            base_revision: 1,
            action: ResourceStage3ToolReadAction::ReadFrozenSource,
        })
        .expect("serialize");
        for field in [
            "owner_id",
            "run_id",
            "session_id",
            "resource_id",
            "generation",
            "source_fence_sha256",
            "experiment_id",
            "engine_id",
        ] {
            assert!(
                value.get(field).is_none(),
                "authority field leaked: {field}"
            );
        }
    }

    #[test]
    fn trusted_lane_rejects_cross_mode_write() {
        let request = ResourceStage3ToolWriteRequest {
            operation_id: "operation-1".to_owned(),
            base_revision: 1,
            action: ResourceStage3ToolWriteAction::UpsertVerificationRecords {
                records: vec![ResourceStage3VerificationRecord {
                    verification_id: "verification-1".to_owned(),
                    semantic_record_id: "semantic-1".to_owned(),
                    verdict: ResourceStage3VerificationVerdict::Supported,
                    note: "supported".to_owned(),
                    evidence_node_ids: vec!["node-1".to_owned()],
                }],
            },
        };
        assert_eq!(
            context(ResourceStage3ToolMode::SemanticAuthoring)
                .validate_write(&request)
                .expect_err("wrong lane must fail")
                .field(),
            "resource_stage3_tool.write_action"
        );
    }

    #[test]
    fn ocr_read_requires_a_host_bound_experiment() {
        let request = ResourceStage3ToolReadRequest {
            base_revision: 1,
            action: ResourceStage3ToolReadAction::ReadBoundOcrSummary,
        };
        assert!(
            context(ResourceStage3ToolMode::SemanticAuthoring)
                .validate_read(&request)
                .is_err()
        );
    }

    #[test]
    fn semantic_records_require_real_evidence() {
        let request = ResourceStage3ToolWriteRequest {
            operation_id: "operation-1".to_owned(),
            base_revision: 1,
            action: ResourceStage3ToolWriteAction::UpsertSemanticRecords {
                records: vec![ResourceStage3SemanticRecord {
                    record_id: "semantic-1".to_owned(),
                    node_id: "node-1".to_owned(),
                    record_kind: ResourceStage3SemanticRecordKind::Claim,
                    statement: "A bounded statement".to_owned(),
                    evidence_node_ids: Vec::new(),
                }],
            },
        };
        assert_eq!(
            context(ResourceStage3ToolMode::SemanticAuthoring)
                .validate_write(&request)
                .expect_err("evidence-free semantic writes must fail")
                .field(),
            "resource_stage3_tool.evidence_node_ids"
        );
    }
}
