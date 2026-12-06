use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, ResourceBoundaryKind};

pub const RESOURCE_STAGE3_SCHEMA_ID: &str = "yichen.resource.index.stage3";
pub const RESOURCE_STAGE3_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE3_DECODER_VERSION: &str = "stage3-text-decoder-v1";
pub const RESOURCE_STAGE3_MAX_RELATIVE_REF_BYTES: usize = 4_096;
pub const RESOURCE_STAGE3_MAX_ARTIFACTS: usize = 128;
pub const RESOURCE_STAGE3_MAX_GATES: usize = 64;
pub const RESOURCE_STAGE3_MAX_WARNINGS: usize = 128;
pub const RESOURCE_STAGE3_MAX_QUERY_CHARS: usize = 4_096;
pub const RESOURCE_STAGE3_MAX_QUERY_TOP_K: u16 = 100;
pub const RESOURCE_STAGE3_MAX_OCR_ENGINES: usize = 32;
pub const RESOURCE_STAGE3_MAX_OCR_REGIONS_PER_PAGE: usize = 100_000;

pub const RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE: &str =
    "resource.stage3.unsupported_file_type";
pub const RESOURCE_STAGE3_SOURCE_EMPTY_CODE: &str = "resource.stage3.source_empty";
pub const RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE: &str =
    "resource.stage3.source_encoding_unsupported";
pub const RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE: &str = "resource.stage3.source_too_large";
pub const RESOURCE_STAGE3_SOURCE_CHANGED_CODE: &str = "resource.stage3.source_changed";
pub const RESOURCE_STAGE3_PIPELINE_SELECTION_REQUIRED_CODE: &str =
    "resource.stage3.pipeline_selection_required";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3SourceEncoding {
    Utf8,
    Utf8Bom,
    Utf16LeBom,
    Utf16BeBom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3ContentScope {
    WholeFile,
}

/// Stable material subject inside one resource package. Historical Stage 3
/// records addressed the package itself, so omitted subjects deserialize as
/// `Resource`. Item subjects always use the Stage 1 published item identity;
/// a path is never used as an identity substitute.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3Subject {
    #[default]
    Resource,
    Item {
        item_id: String,
    },
}

impl ResourceStage3Subject {
    #[must_use]
    pub fn item_id(&self) -> Option<&str> {
        match self {
            Self::Resource => None,
            Self::Item { item_id } => Some(item_id),
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Resource => Ok(()),
            Self::Item { item_id } => {
                validate_identifier("resource_stage3_subject.item_id", item_id)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3SessionState {
    Queued,
    Preflight,
    Reading,
    Cleaning,
    Structuring,
    Analyzing,
    Validating,
    Completed,
    ReadyForReview,
    Unsupported,
    Failed,
    Cancelled,
    Stale,
}

impl ResourceStage3SessionState {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed
                | Self::ReadyForReview
                | Self::Unsupported
                | Self::Failed
                | Self::Cancelled
                | Self::Stale
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3ArtifactKind {
    SourceOriginal,
    NormalizedText,
    SourceMap,
    CleanedText,
    Structure,
    Analysis,
    Evidence,
    RetrievalProjection,
    CandidateManifest,
    OcrExperiment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3NodeKind {
    Document,
    Part,
    Volume,
    Chapter,
    Section,
    Outline,
    Scene,
    Segment,
    ArgumentSegment,
    FunctionalUnit,
    RuleUnit,
    ProcedureUnit,
    FaqUnit,
    Retrieval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3GateStatus {
    Passed,
    Failed,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3CandidateState {
    Building,
    ReadyForReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3ReviewDecision {
    PublishTestCorpus,
    ReturnForNewGeneration,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3CorpusTier {
    Test,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3QueryNamespace {
    Test,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3OcrEngineKind {
    LightweightCpu,
    VisionModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3OcrAvailability {
    Available,
    Unavailable,
    Unsupported,
    Degraded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3OcrDevice {
    Cpu,
    Cuda,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3PipelineBinding {
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    pub pipeline_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ParserBinding {
    pub parser_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub parser_version: u64,
    pub decoder_version: String,
    pub parser_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3StartSelection {
    pub parser: ResourceStage3ParserBinding,
    pub read_pipeline: ResourceStage3PipelineBinding,
    pub rag_pipeline: ResourceStage3PipelineBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SourceLocator {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub normalized_start_byte: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub normalized_end_byte: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub start_line: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub end_line: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub original_start_byte: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub original_end_byte: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SourceRef {
    pub owner_id: String,
    pub workspace_id: Option<String>,
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[serde(default)]
    pub subject: ResourceStage3Subject,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub boundary_kind: ResourceBoundaryKind,
    pub primary_entry_ref: String,
    pub controlled_file_reference_id: String,
    pub content_scope: ResourceStage3ContentScope,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub modified_at_unix_ms: u64,
    pub content_sha256: String,
    pub encoding: ResourceStage3SourceEncoding,
    pub decoder_version: String,
    pub source_fence_sha256: String,
}

#[derive(Debug, Serialize)]
struct ResourceStage3SourceFenceBody<'a> {
    owner_id: &'a str,
    workspace_id: &'a Option<String>,
    entry_id: &'a str,
    resource_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<&'a ResourceStage3Subject>,
    credential_revision: u64,
    boundary_kind: ResourceBoundaryKind,
    primary_entry_ref: &'a str,
    controlled_file_reference_id: &'a str,
    content_scope: ResourceStage3ContentScope,
    byte_length: u64,
    modified_at_unix_ms: u64,
    content_sha256: &'a str,
    encoding: ResourceStage3SourceEncoding,
    decoder_version: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3Session {
    pub session_id: String,
    pub owner_id: String,
    pub workspace_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub source: ResourceStage3SourceRef,
    /// New sessions freeze the selected versioned parser. Historical session
    /// payloads predate this field and remain readable as `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parser_binding: Option<ResourceStage3ParserBinding>,
    pub read_pipeline: ResourceStage3PipelineBinding,
    pub rag_pipeline: Option<ResourceStage3PipelineBinding>,
    pub prompt_bundle_sha256: String,
    pub tool_package_id: String,
    pub tool_package_version: String,
    pub tool_package_sha256: String,
    pub state: ResourceStage3SessionState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub operation_ordinal: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub last_error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ArtifactRef {
    pub artifact_id: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub kind: ResourceStage3ArtifactKind,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    pub content_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_count: u64,
    pub managed_ref: String,
    pub source_artifact_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3Node {
    pub node_id: String,
    pub session_id: String,
    pub parent_node_id: Option<String>,
    pub kind: ResourceStage3NodeKind,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ordinal: u64,
    pub title: Option<String>,
    pub source_locator: ResourceStage3SourceLocator,
    pub body_artifact_id: String,
    pub body_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub analysis_revision: Option<u64>,
    pub retrievable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3CandidateGate {
    pub gate_id: String,
    pub status: ResourceStage3GateStatus,
    pub summary: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub checked_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3CandidateManifest {
    pub candidate_id: String,
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub source_fence_sha256: String,
    pub manifest_sha256: String,
    pub state: ResourceStage3CandidateState,
    pub artifact_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub node_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub retrieval_node_count: u64,
    pub gates: Vec<ResourceStage3CandidateGate>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub unresolved_effect_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3CorpusReviewPending {
    pub pending_id: String,
    pub candidate_id: String,
    pub candidate_manifest_sha256: String,
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[serde(default)]
    pub subject: ResourceStage3Subject,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub content_scope: ResourceStage3ContentScope,
    pub source_fence_sha256: String,
    pub summary: String,
    pub artifact_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub node_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub retrieval_node_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ReviewDecisionRecord {
    pub decision_id: String,
    pub pending_id: String,
    pub candidate_manifest_sha256: String,
    pub decision: ResourceStage3ReviewDecision,
    pub reason_code: String,
    pub note: String,
    pub decided_by: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decided_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3TestCorpus {
    pub corpus_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub corpus_version: u64,
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[serde(default)]
    pub subject: ResourceStage3Subject,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub source_fence_sha256: String,
    pub content_scope: ResourceStage3ContentScope,
    pub candidate_id: String,
    pub candidate_manifest_sha256: String,
    pub root_artifact_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub node_count: u64,
    pub corpus_tier: ResourceStage3CorpusTier,
    pub default_query_enabled: bool,
    pub publication_decision_id: String,
    pub published_by: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub published_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ReviewDecisionOutcome {
    pub decision: ResourceStage3ReviewDecisionRecord,
    pub corpus: Option<ResourceStage3TestCorpus>,
    pub replacement_session: Option<ResourceStage3Session>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3QueryRequest {
    pub owner_id: String,
    pub namespace: ResourceStage3QueryNamespace,
    pub corpus_id: Option<String>,
    pub query: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub top_k: u16,
    pub include_source_preview: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3QueryHit {
    pub corpus_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub corpus_version: u64,
    pub node_id: String,
    pub node_kind: ResourceStage3NodeKind,
    pub score: f64,
    pub preview: String,
    pub source_locator: ResourceStage3SourceLocator,
    pub body_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub analysis_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3QueryResult {
    pub query: String,
    pub projection_id: String,
    pub hits: Vec<ResourceStage3QueryHit>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub executed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3OcrCapability {
    pub engine_id: String,
    pub display_name: String,
    pub engine_kind: ResourceStage3OcrEngineKind,
    pub availability: ResourceStage3OcrAvailability,
    pub device: ResourceStage3OcrDevice,
    pub engine_version: Option<String>,
    pub model_id: Option<String>,
    pub model_revision: Option<String>,
    pub license_spdx: String,
    pub supports_images: bool,
    pub supports_pdf: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub max_input_bytes: Option<u64>,
    pub reason_code: Option<String>,
    pub detail: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub checked_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3OcrCapabilitySnapshot {
    pub capabilities: Vec<ResourceStage3OcrCapability>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub checked_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3OcrPoint {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub x: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3OcrRegion {
    pub region_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub order: u32,
    pub polygon: Vec<ResourceStage3OcrPoint>,
    pub text: String,
    pub confidence: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3OcrPage {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_index: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub width: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub height: u32,
    pub source_sha256: String,
    pub text: String,
    pub regions: Vec<ResourceStage3OcrRegion>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3OcrResult {
    pub experiment_id: String,
    pub source_sha256: String,
    pub engine_id: String,
    pub engine_version: String,
    pub model_revision: Option<String>,
    /// Present for Workbench-owned executions. The legacy isolated test host
    /// predates frozen model/dependency receipts and therefore omits them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_digest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_digest_sha256: Option<String>,
    pub config_sha256: String,
    pub pages: Vec<ResourceStage3OcrPage>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub wall_time_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub peak_rss_bytes: Option<u64>,
    pub output_sha256: String,
}

impl ResourceStage3PipelineBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_pipeline.pipeline_id", &self.pipeline_id)?;
        if self.pipeline_version == 0 {
            return Err(invalid(
                "resource_stage3_pipeline.pipeline_version",
                "must be positive",
            ));
        }
        validate_sha256(
            "resource_stage3_pipeline.pipeline_sha256",
            &self.pipeline_sha256,
        )
    }
}

impl ResourceStage3ParserBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_parser.parser_id", &self.parser_id)?;
        validate_identifier(
            "resource_stage3_parser.decoder_version",
            &self.decoder_version,
        )?;
        if self.parser_version == 0 {
            return Err(invalid(
                "resource_stage3_parser.parser_version",
                "must be positive",
            ));
        }
        validate_sha256("resource_stage3_parser.parser_sha256", &self.parser_sha256)
    }
}

impl ResourceStage3StartSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.parser.validate()?;
        self.read_pipeline.validate()?;
        self.rag_pipeline.validate()
    }
}

impl ResourceStage3SourceLocator {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.normalized_start_byte >= self.normalized_end_byte
            || self.start_line == 0
            || self.start_line > self.end_line
        {
            return Err(invalid(
                "resource_stage3_source_locator",
                "must contain a non-empty ordered byte and line range",
            ));
        }
        if let (Some(start), Some(end)) = (self.original_start_byte, self.original_end_byte) {
            if start >= end {
                return Err(invalid(
                    "resource_stage3_source_locator.original_range",
                    "must be ordered and non-empty",
                ));
            }
        } else if self.original_start_byte.is_some() || self.original_end_byte.is_some() {
            return Err(invalid(
                "resource_stage3_source_locator.original_range",
                "must provide both endpoints or neither",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3SourceRef {
    pub fn canonical_fence_sha256(&self) -> Result<String, ContractValidationError> {
        let body = ResourceStage3SourceFenceBody {
            owner_id: &self.owner_id,
            workspace_id: &self.workspace_id,
            entry_id: &self.entry_id,
            resource_id: self.resource_id,
            // Preserve the byte-for-byte legacy package fence. Item identity
            // is additive and is included only for the new item subject.
            subject: match &self.subject {
                ResourceStage3Subject::Resource => None,
                subject @ ResourceStage3Subject::Item { .. } => Some(subject),
            },
            credential_revision: self.credential_revision,
            boundary_kind: self.boundary_kind,
            primary_entry_ref: &self.primary_entry_ref,
            controlled_file_reference_id: &self.controlled_file_reference_id,
            content_scope: self.content_scope,
            byte_length: self.byte_length,
            modified_at_unix_ms: self.modified_at_unix_ms,
            content_sha256: &self.content_sha256,
            encoding: self.encoding,
            decoder_version: &self.decoder_version,
        };
        let bytes = serde_json::to_vec(&body).map_err(|_| {
            invalid(
                "resource_stage3_source_ref",
                "must be serializable for source fencing",
            )
        })?;
        Ok(hex_sha256(&bytes))
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_source_ref.owner_id", &self.owner_id)?;
        validate_optional_identifier(
            "resource_stage3_source_ref.workspace_id",
            self.workspace_id.as_deref(),
        )?;
        validate_identifier("resource_stage3_source_ref.entry_id", &self.entry_id)?;
        self.subject.validate()?;
        validate_identifier(
            "resource_stage3_source_ref.controlled_file_reference_id",
            &self.controlled_file_reference_id,
        )?;
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.boundary_kind != ResourceBoundaryKind::SingleFile
            || self.byte_length == 0
        {
            return Err(invalid(
                "resource_stage3_source_ref",
                "requires a non-empty single-file mechanical source",
            ));
        }
        validate_relative_ref(&self.primary_entry_ref)?;
        validate_sha256(
            "resource_stage3_source_ref.content_sha256",
            &self.content_sha256,
        )?;
        validate_identifier(
            "resource_stage3_source_ref.decoder_version",
            &self.decoder_version,
        )?;
        validate_sha256(
            "resource_stage3_source_ref.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        if self.canonical_fence_sha256()? != self.source_fence_sha256 {
            return Err(invalid(
                "resource_stage3_source_ref.source_fence_sha256",
                "does not bind the complete Stage 3 source",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3Session {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_session.session_id", &self.session_id)?;
        validate_identifier("resource_stage3_session.owner_id", &self.owner_id)?;
        validate_optional_identifier(
            "resource_stage3_session.workspace_id",
            self.workspace_id.as_deref(),
        )?;
        self.source.validate()?;
        if let Some(parser) = &self.parser_binding {
            parser.validate()?;
            if parser.decoder_version != self.source.decoder_version {
                return Err(invalid(
                    "resource_stage3_session.parser_binding",
                    "must freeze the decoder used by the source fence",
                ));
            }
        }
        self.read_pipeline.validate()?;
        if let Some(pipeline) = &self.rag_pipeline {
            pipeline.validate()?;
        }
        if self.resource_id == 0
            || self.generation == 0
            || self.revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self.owner_id != self.source.owner_id
            || self.workspace_id != self.source.workspace_id
            || self.resource_id != self.source.resource_id
        {
            return Err(invalid(
                "resource_stage3_session",
                "contains invalid identity, generation, revision, or timestamps",
            ));
        }
        if matches!(
            self.state,
            ResourceStage3SessionState::Analyzing
                | ResourceStage3SessionState::Validating
                | ResourceStage3SessionState::ReadyForReview
        ) && self.rag_pipeline.is_none()
        {
            return Err(invalid(
                "resource_stage3_session.rag_pipeline",
                "is required after analysis starts",
            ));
        }
        for (field, value) in [
            (
                "resource_stage3_session.prompt_bundle_sha256",
                &self.prompt_bundle_sha256,
            ),
            (
                "resource_stage3_session.tool_package_sha256",
                &self.tool_package_sha256,
            ),
        ] {
            validate_sha256(field, value)?;
        }
        validate_identifier(
            "resource_stage3_session.tool_package_id",
            &self.tool_package_id,
        )?;
        validate_identifier(
            "resource_stage3_session.tool_package_version",
            &self.tool_package_version,
        )?;
        if let Some(code) = &self.last_error_code {
            validate_identifier("resource_stage3_session.last_error_code", code)?;
        }
        Ok(())
    }
}

impl ResourceStage3ArtifactRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_artifact.artifact_id", &self.artifact_id)?;
        validate_identifier("resource_stage3_artifact.session_id", &self.session_id)?;
        validate_identifier("resource_stage3_artifact.schema_id", &self.schema_id)?;
        validate_identifier("resource_stage3_artifact.managed_ref", &self.managed_ref)?;
        validate_optional_identifier(
            "resource_stage3_artifact.source_artifact_id",
            self.source_artifact_id.as_deref(),
        )?;
        validate_sha256(
            "resource_stage3_artifact.content_sha256",
            &self.content_sha256,
        )?;
        if self.generation == 0
            || self.schema_version == 0
            || self.byte_length == 0
            || self.created_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage3_artifact",
                "requires positive generation, schema version, size and timestamp",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3Node {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_node.node_id", &self.node_id)?;
        validate_identifier("resource_stage3_node.session_id", &self.session_id)?;
        validate_optional_identifier(
            "resource_stage3_node.parent_node_id",
            self.parent_node_id.as_deref(),
        )?;
        validate_identifier(
            "resource_stage3_node.body_artifact_id",
            &self.body_artifact_id,
        )?;
        validate_sha256("resource_stage3_node.body_sha256", &self.body_sha256)?;
        self.source_locator.validate()?;
        if self.analysis_revision == Some(0) {
            return Err(invalid(
                "resource_stage3_node.analysis_revision",
                "must be positive when present",
            ));
        }
        if let Some(title) = &self.title {
            validate_bounded_text("resource_stage3_node.title", title, 512, false)?;
        }
        Ok(())
    }
}

impl ResourceStage3CandidateGate {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_candidate_gate.gate_id", &self.gate_id)?;
        validate_bounded_text(
            "resource_stage3_candidate_gate.summary",
            &self.summary,
            2_048,
            true,
        )?;
        if self.checked_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage3_candidate_gate.checked_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3CandidateManifest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_candidate.candidate_id", &self.candidate_id)?;
        validate_identifier("resource_stage3_candidate.session_id", &self.session_id)?;
        validate_sha256(
            "resource_stage3_candidate.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_stage3_candidate.manifest_sha256",
            &self.manifest_sha256,
        )?;
        if self.generation == 0
            || self.artifact_ids.is_empty()
            || self.artifact_ids.len() > RESOURCE_STAGE3_MAX_ARTIFACTS
            || self.node_count == 0
            || self.retrieval_node_count > self.node_count
            || self.gates.is_empty()
            || self.gates.len() > RESOURCE_STAGE3_MAX_GATES
            || self.created_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage3_candidate",
                "contains invalid counts, generation, artifacts, gates or timestamp",
            ));
        }
        validate_ordered_unique_identifiers(
            "resource_stage3_candidate.artifact_ids",
            &self.artifact_ids,
        )?;
        let mut gate_ids = BTreeSet::new();
        for gate in &self.gates {
            gate.validate()?;
            if !gate_ids.insert(gate.gate_id.as_str()) {
                return Err(invalid(
                    "resource_stage3_candidate.gates",
                    "must use unique gate IDs",
                ));
            }
        }
        if self.state == ResourceStage3CandidateState::ReadyForReview
            && (self.unresolved_effect_count != 0
                || self
                    .gates
                    .iter()
                    .any(|gate| gate.status != ResourceStage3GateStatus::Passed))
        {
            return Err(invalid(
                "resource_stage3_candidate.state",
                "ready-for-review candidates require passed gates and no unresolved effects",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3CorpusReviewPending {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            ("resource_stage3_review.pending_id", &self.pending_id),
            ("resource_stage3_review.candidate_id", &self.candidate_id),
            ("resource_stage3_review.owner_id", &self.owner_id),
        ] {
            validate_identifier(field, value)?;
        }
        self.subject.validate()?;
        validate_sha256(
            "resource_stage3_review.candidate_manifest_sha256",
            &self.candidate_manifest_sha256,
        )?;
        validate_sha256(
            "resource_stage3_review.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_bounded_text("resource_stage3_review.summary", &self.summary, 4_096, true)?;
        validate_ordered_unique_identifiers(
            "resource_stage3_review.artifact_ids",
            &self.artifact_ids,
        )?;
        if self.resource_id == 0
            || self.generation == 0
            || self.node_count == 0
            || self.retrieval_node_count > self.node_count
            || self.artifact_ids.is_empty()
            || self.artifact_ids.len() > RESOURCE_STAGE3_MAX_ARTIFACTS
            || self.created_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage3_review",
                "contains invalid identity, counts, artifacts or timestamp",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3ReviewDecisionRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            (
                "resource_stage3_review_decision.decision_id",
                &self.decision_id,
            ),
            (
                "resource_stage3_review_decision.pending_id",
                &self.pending_id,
            ),
            (
                "resource_stage3_review_decision.reason_code",
                &self.reason_code,
            ),
            (
                "resource_stage3_review_decision.decided_by",
                &self.decided_by,
            ),
        ] {
            validate_identifier(field, value)?;
        }
        validate_sha256(
            "resource_stage3_review_decision.candidate_manifest_sha256",
            &self.candidate_manifest_sha256,
        )?;
        validate_bounded_text(
            "resource_stage3_review_decision.note",
            &self.note,
            8_192,
            false,
        )?;
        if self.decided_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage3_review_decision.decided_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3TestCorpus {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            ("resource_stage3_test_corpus.corpus_id", &self.corpus_id),
            ("resource_stage3_test_corpus.owner_id", &self.owner_id),
            (
                "resource_stage3_test_corpus.candidate_id",
                &self.candidate_id,
            ),
            (
                "resource_stage3_test_corpus.root_artifact_id",
                &self.root_artifact_id,
            ),
            (
                "resource_stage3_test_corpus.publication_decision_id",
                &self.publication_decision_id,
            ),
            (
                "resource_stage3_test_corpus.published_by",
                &self.published_by,
            ),
        ] {
            validate_identifier(field, value)?;
        }
        self.subject.validate()?;
        validate_sha256(
            "resource_stage3_test_corpus.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_stage3_test_corpus.candidate_manifest_sha256",
            &self.candidate_manifest_sha256,
        )?;
        if self.corpus_version == 0
            || self.resource_id == 0
            || self.generation == 0
            || self.node_count == 0
            || self.default_query_enabled
            || self.published_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage3_test_corpus",
                "must be an immutable, non-default test corpus with positive identity and counts",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3ReviewDecisionOutcome {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.decision.validate()?;
        if let Some(corpus) = &self.corpus {
            corpus.validate()?;
        }
        if let Some(replacement) = &self.replacement_session {
            replacement.validate()?;
        }
        let shape_is_valid = match self.decision.decision {
            ResourceStage3ReviewDecision::PublishTestCorpus => {
                self.corpus.as_ref().is_some_and(|corpus| {
                    corpus.publication_decision_id == self.decision.decision_id
                        && corpus.candidate_manifest_sha256
                            == self.decision.candidate_manifest_sha256
                        && corpus.published_by == self.decision.decided_by
                        && corpus.published_at_unix_ms == self.decision.decided_at_unix_ms
                }) && self.replacement_session.is_none()
            }
            ResourceStage3ReviewDecision::ReturnForNewGeneration => {
                self.corpus.is_none()
                    && self.replacement_session.as_ref().is_some_and(|session| {
                        session.state == ResourceStage3SessionState::Queued
                            && session.revision == 1
                            && session.operation_ordinal == 0
                            && session.created_at_unix_ms == self.decision.decided_at_unix_ms
                            && session.updated_at_unix_ms == self.decision.decided_at_unix_ms
                    })
            }
            ResourceStage3ReviewDecision::Reject => {
                self.corpus.is_none() && self.replacement_session.is_none()
            }
        };
        if !shape_is_valid {
            return Err(invalid(
                "resource_stage3_review_decision_outcome",
                "does not match the trusted decision result shape",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3QueryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_query.owner_id", &self.owner_id)?;
        validate_optional_identifier("resource_stage3_query.corpus_id", self.corpus_id.as_deref())?;
        validate_bounded_text(
            "resource_stage3_query.query",
            &self.query,
            RESOURCE_STAGE3_MAX_QUERY_CHARS,
            true,
        )?;
        if self.top_k == 0 || self.top_k > RESOURCE_STAGE3_MAX_QUERY_TOP_K {
            return Err(invalid(
                "resource_stage3_query.top_k",
                "must be within the supported positive range",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3QueryHit {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_query_hit.corpus_id", &self.corpus_id)?;
        validate_identifier("resource_stage3_query_hit.node_id", &self.node_id)?;
        validate_sha256("resource_stage3_query_hit.body_sha256", &self.body_sha256)?;
        self.source_locator.validate()?;
        if self.corpus_version == 0
            || !self.score.is_finite()
            || self.score < 0.0
            || self.analysis_revision == Some(0)
        {
            return Err(invalid(
                "resource_stage3_query_hit",
                "contains an invalid version, score, or analysis revision",
            ));
        }
        validate_bounded_text(
            "resource_stage3_query_hit.preview",
            &self.preview,
            4_096,
            false,
        )
    }
}

impl ResourceStage3QueryResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_bounded_text(
            "resource_stage3_query_result.query",
            &self.query,
            RESOURCE_STAGE3_MAX_QUERY_CHARS,
            true,
        )?;
        validate_identifier(
            "resource_stage3_query_result.projection_id",
            &self.projection_id,
        )?;
        if self.hits.len() > usize::from(RESOURCE_STAGE3_MAX_QUERY_TOP_K)
            || self.executed_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage3_query_result",
                "contains too many hits or an invalid timestamp",
            ));
        }
        for hit in &self.hits {
            hit.validate()?;
        }
        Ok(())
    }
}

impl ResourceStage3OcrCapability {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_ocr.engine_id", &self.engine_id)?;
        validate_bounded_text(
            "resource_stage3_ocr.display_name",
            &self.display_name,
            256,
            true,
        )?;
        validate_identifier("resource_stage3_ocr.license_spdx", &self.license_spdx)?;
        validate_optional_identifier(
            "resource_stage3_ocr.engine_version",
            self.engine_version.as_deref(),
        )?;
        validate_optional_identifier("resource_stage3_ocr.model_id", self.model_id.as_deref())?;
        validate_optional_identifier(
            "resource_stage3_ocr.model_revision",
            self.model_revision.as_deref(),
        )?;
        validate_optional_identifier(
            "resource_stage3_ocr.reason_code",
            self.reason_code.as_deref(),
        )?;
        validate_bounded_text("resource_stage3_ocr.detail", &self.detail, 4_096, false)?;
        if self.checked_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage3_ocr.checked_at_unix_ms",
                "must be positive",
            ));
        }
        if self.availability == ResourceStage3OcrAvailability::Available
            && (self.engine_version.is_none() || (!self.supports_images && !self.supports_pdf))
        {
            return Err(invalid(
                "resource_stage3_ocr.availability",
                "available engines require a version and at least one supported input kind",
            ));
        }
        if self.availability != ResourceStage3OcrAvailability::Available
            && self.reason_code.is_none()
        {
            return Err(invalid(
                "resource_stage3_ocr.reason_code",
                "is required when an engine is not fully available",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3OcrCapabilitySnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.capabilities.len() > RESOURCE_STAGE3_MAX_OCR_ENGINES || self.checked_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage3_ocr_capability_snapshot",
                "contains too many engines or an invalid timestamp",
            ));
        }
        let mut ids = BTreeSet::new();
        for capability in &self.capabilities {
            capability.validate()?;
            if !ids.insert(capability.engine_id.as_str()) {
                return Err(invalid(
                    "resource_stage3_ocr_capability_snapshot.capabilities",
                    "must use unique engine IDs",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceStage3OcrResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage3_ocr_result.experiment_id",
            &self.experiment_id,
        )?;
        validate_identifier("resource_stage3_ocr_result.engine_id", &self.engine_id)?;
        validate_identifier(
            "resource_stage3_ocr_result.engine_version",
            &self.engine_version,
        )?;
        validate_optional_identifier(
            "resource_stage3_ocr_result.model_revision",
            self.model_revision.as_deref(),
        )?;
        if let Some(value) = self.model_digest_sha256.as_deref() {
            validate_sha256("resource_stage3_ocr_result.model_digest_sha256", value)?;
        }
        if let Some(value) = self.dependency_digest_sha256.as_deref() {
            validate_sha256("resource_stage3_ocr_result.dependency_digest_sha256", value)?;
        }
        if self.model_digest_sha256.is_some() != self.dependency_digest_sha256.is_some() {
            return Err(invalid(
                "resource_stage3_ocr_result.execution_digests",
                "must provide both frozen model and dependency digests or neither",
            ));
        }
        for (field, value) in [
            (
                "resource_stage3_ocr_result.source_sha256",
                &self.source_sha256,
            ),
            (
                "resource_stage3_ocr_result.config_sha256",
                &self.config_sha256,
            ),
            (
                "resource_stage3_ocr_result.output_sha256",
                &self.output_sha256,
            ),
        ] {
            validate_sha256(field, value)?;
        }
        if self.pages.is_empty() || self.wall_time_ms == 0 {
            return Err(invalid(
                "resource_stage3_ocr_result",
                "requires at least one page and a positive duration",
            ));
        }
        let mut expected_page_index = 0_u32;
        for page in &self.pages {
            if page.page_index != expected_page_index
                || page.width == 0
                || page.height == 0
                || page.regions.len() > RESOURCE_STAGE3_MAX_OCR_REGIONS_PER_PAGE
                || page.warnings.len() > RESOURCE_STAGE3_MAX_WARNINGS
            {
                return Err(invalid(
                    "resource_stage3_ocr_result.pages",
                    "must use ordered pages with bounded regions and warnings",
                ));
            }
            expected_page_index = expected_page_index.saturating_add(1);
            validate_sha256(
                "resource_stage3_ocr_result.page.source_sha256",
                &page.source_sha256,
            )?;
            let mut expected_region_order = 0_u32;
            for region in &page.regions {
                validate_identifier(
                    "resource_stage3_ocr_result.region.region_id",
                    &region.region_id,
                )?;
                if region.order != expected_region_order
                    || region.polygon.len() < 3
                    || region
                        .confidence
                        .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
                {
                    return Err(invalid(
                        "resource_stage3_ocr_result.region",
                        "must use ordered polygons and optional normalized confidence",
                    ));
                }
                expected_region_order = expected_region_order.saturating_add(1);
            }
        }
        Ok(())
    }
}

fn validate_sha256(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(field, "must be a lowercase SHA-256 hex digest"));
    }
    Ok(())
}

fn validate_optional_identifier(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_identifier(field, value)?;
    }
    Ok(())
}

fn validate_bounded_text(
    field: &'static str,
    value: &str,
    max_bytes: usize,
    required: bool,
) -> Result<(), ContractValidationError> {
    if (required && value.trim().is_empty())
        || value.len() > max_bytes
        || value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(invalid(
            field,
            "must be bounded text without unsafe controls",
        ));
    }
    Ok(())
}

fn validate_relative_ref(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > RESOURCE_STAGE3_MAX_RELATIVE_REF_BYTES
        || value.starts_with(['/', '\\'])
        || value.as_bytes().get(1) == Some(&b':')
        || value.chars().any(char::is_control)
        || value
            .split(['/', '\\'])
            .any(|segment| segment.is_empty() || matches!(segment, "." | ".."))
    {
        return Err(invalid(
            "resource_stage3_source_ref.primary_entry_ref",
            "must be a normalized package-relative file reference",
        ));
    }
    Ok(())
}

fn validate_ordered_unique_identifiers(
    field: &'static str,
    values: &[String],
) -> Result<(), ContractValidationError> {
    let mut previous: Option<&str> = None;
    for value in values {
        validate_identifier(field, value)?;
        if previous.is_some_and(|previous| previous >= value.as_str()) {
            return Err(invalid(field, "must be sorted and unique"));
        }
        previous = Some(value);
    }
    Ok(())
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> ResourceStage3SourceRef {
        let mut source = ResourceStage3SourceRef {
            owner_id: "owner-1".to_owned(),
            workspace_id: Some("workspace-1".to_owned()),
            entry_id: "entry-1".to_owned(),
            resource_id: 7,
            subject: ResourceStage3Subject::Resource,
            credential_revision: 2,
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_ref: "books/republic.txt".to_owned(),
            controlled_file_reference_id: "file-ref-1".to_owned(),
            content_scope: ResourceStage3ContentScope::WholeFile,
            byte_length: 12,
            modified_at_unix_ms: 100,
            content_sha256: "a".repeat(64),
            encoding: ResourceStage3SourceEncoding::Utf8,
            decoder_version: RESOURCE_STAGE3_DECODER_VERSION.to_owned(),
            source_fence_sha256: String::new(),
        };
        source.source_fence_sha256 = source.canonical_fence_sha256().expect("fence");
        source
    }

    #[test]
    fn source_fence_is_independent_from_stage1_and_stage2() {
        let source = source();
        source.validate().expect("valid source");
        let json = serde_json::to_value(&source).expect("serialize");
        assert!(json.get("fact_snapshot").is_none());
        assert!(json.get("classification_receipts").is_none());
        assert!(json.get("stage1").is_none());
        assert!(json.get("stage2").is_none());
    }

    #[test]
    fn resource_subject_keeps_legacy_fence_and_item_subject_is_fenced() {
        #[derive(Serialize)]
        struct LegacySourceFenceBody<'a> {
            owner_id: &'a str,
            workspace_id: &'a Option<String>,
            entry_id: &'a str,
            resource_id: u64,
            credential_revision: u64,
            boundary_kind: ResourceBoundaryKind,
            primary_entry_ref: &'a str,
            controlled_file_reference_id: &'a str,
            content_scope: ResourceStage3ContentScope,
            byte_length: u64,
            modified_at_unix_ms: u64,
            content_sha256: &'a str,
            encoding: ResourceStage3SourceEncoding,
            decoder_version: &'a str,
        }

        let resource = source();
        let legacy_body = LegacySourceFenceBody {
            owner_id: &resource.owner_id,
            workspace_id: &resource.workspace_id,
            entry_id: &resource.entry_id,
            resource_id: resource.resource_id,
            credential_revision: resource.credential_revision,
            boundary_kind: resource.boundary_kind,
            primary_entry_ref: &resource.primary_entry_ref,
            controlled_file_reference_id: &resource.controlled_file_reference_id,
            content_scope: resource.content_scope,
            byte_length: resource.byte_length,
            modified_at_unix_ms: resource.modified_at_unix_ms,
            content_sha256: &resource.content_sha256,
            encoding: resource.encoding,
            decoder_version: &resource.decoder_version,
        };
        assert_eq!(
            resource.canonical_fence_sha256().expect("resource fence"),
            hex_sha256(&serde_json::to_vec(&legacy_body).expect("legacy bytes")),
        );

        let mut item = resource.clone();
        item.subject = ResourceStage3Subject::Item {
            item_id: "item-1".to_owned(),
        };
        item.source_fence_sha256 = item.canonical_fence_sha256().expect("item fence");
        item.validate().expect("item source");
        assert_ne!(item.source_fence_sha256, resource.source_fence_sha256);
    }

    #[test]
    fn source_fence_detects_mechanical_source_changes() {
        let mut source = source();
        source.credential_revision += 1;
        assert_eq!(
            source.validate().expect_err("stale digest").field(),
            "resource_stage3_source_ref.source_fence_sha256"
        );
    }

    #[test]
    fn source_ref_rejects_directories_and_parent_escape() {
        let mut directory = source();
        directory.boundary_kind = ResourceBoundaryKind::Directory;
        directory.source_fence_sha256 = directory.canonical_fence_sha256().expect("fence");
        assert!(directory.validate().is_err());

        let mut escaped = source();
        escaped.primary_entry_ref = "../private.txt".to_owned();
        escaped.source_fence_sha256 = escaped.canonical_fence_sha256().expect("fence");
        assert!(escaped.validate().is_err());
    }

    #[test]
    fn ready_candidate_requires_every_gate_and_effect_to_close() {
        let base = ResourceStage3CandidateManifest {
            candidate_id: "candidate-1".to_owned(),
            session_id: "session-1".to_owned(),
            generation: 1,
            source_fence_sha256: "b".repeat(64),
            manifest_sha256: "c".repeat(64),
            state: ResourceStage3CandidateState::ReadyForReview,
            artifact_ids: vec!["artifact-1".to_owned()],
            node_count: 1,
            retrieval_node_count: 1,
            gates: vec![ResourceStage3CandidateGate {
                gate_id: "source-integrity".to_owned(),
                status: ResourceStage3GateStatus::Passed,
                summary: "passed".to_owned(),
                checked_at_unix_ms: 10,
            }],
            unresolved_effect_count: 0,
            created_at_unix_ms: 10,
        };
        base.validate().expect("ready candidate");

        let mut failed = base.clone();
        failed.gates[0].status = ResourceStage3GateStatus::Failed;
        assert_eq!(
            failed.validate().expect_err("failed gate").field(),
            "resource_stage3_candidate.state"
        );
    }

    #[test]
    fn test_corpus_can_never_enable_default_queries() {
        let mut corpus = ResourceStage3TestCorpus {
            corpus_id: "corpus-1".to_owned(),
            corpus_version: 1,
            owner_id: "owner-1".to_owned(),
            resource_id: 7,
            subject: ResourceStage3Subject::Resource,
            generation: 1,
            source_fence_sha256: "a".repeat(64),
            content_scope: ResourceStage3ContentScope::WholeFile,
            candidate_id: "candidate-1".to_owned(),
            candidate_manifest_sha256: "b".repeat(64),
            root_artifact_id: "artifact-1".to_owned(),
            node_count: 1,
            corpus_tier: ResourceStage3CorpusTier::Test,
            default_query_enabled: false,
            publication_decision_id: "decision-1".to_owned(),
            published_by: "reviewer-1".to_owned(),
            published_at_unix_ms: 100,
        };
        corpus.validate().expect("test corpus");
        corpus.default_query_enabled = true;
        assert!(corpus.validate().is_err());
    }

    #[test]
    fn review_outcome_exposes_only_the_trusted_decision_product() {
        let source = source();
        let replacement = ResourceStage3Session {
            session_id: "stage3-return-session-2".to_owned(),
            owner_id: source.owner_id.clone(),
            workspace_id: source.workspace_id.clone(),
            resource_id: source.resource_id,
            generation: 2,
            source,
            parser_binding: None,
            read_pipeline: ResourceStage3PipelineBinding {
                pipeline_id: "stage3.read.direct_text".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "b".repeat(64),
            },
            rag_pipeline: Some(ResourceStage3PipelineBinding {
                pipeline_id: "stage3.rag.baseline".to_owned(),
                pipeline_version: 1,
                pipeline_sha256: "c".repeat(64),
            }),
            prompt_bundle_sha256: "d".repeat(64),
            tool_package_id: "resource_index.stage3".to_owned(),
            tool_package_version: "1.0.0".to_owned(),
            tool_package_sha256: "e".repeat(64),
            state: ResourceStage3SessionState::Queued,
            operation_ordinal: 0,
            revision: 1,
            last_error_code: None,
            created_at_unix_ms: 101,
            updated_at_unix_ms: 101,
        };
        let decision = ResourceStage3ReviewDecisionRecord {
            decision_id: "decision-return".to_owned(),
            pending_id: "pending-1".to_owned(),
            candidate_manifest_sha256: "f".repeat(64),
            decision: ResourceStage3ReviewDecision::ReturnForNewGeneration,
            reason_code: "needs_revision".to_owned(),
            note: String::new(),
            decided_by: "reviewer-1".to_owned(),
            decided_at_unix_ms: 101,
        };
        let outcome = ResourceStage3ReviewDecisionOutcome {
            decision,
            corpus: None,
            replacement_session: Some(replacement),
        };
        outcome.validate().expect("trusted return outcome");

        let mut forged = outcome;
        forged.decision.decision = ResourceStage3ReviewDecision::Reject;
        assert!(forged.validate().is_err());
    }

    #[test]
    fn unavailable_ocr_capability_requires_reason() {
        let mut capability = ResourceStage3OcrCapability {
            engine_id: "deepseek-ocr-nvidia-gpu".to_owned(),
            display_name: "DeepSeek OCR NVIDIA GPU".to_owned(),
            engine_kind: ResourceStage3OcrEngineKind::VisionModel,
            availability: ResourceStage3OcrAvailability::Unavailable,
            device: ResourceStage3OcrDevice::Cuda,
            engine_version: None,
            model_id: Some("deepseek-ai/DeepSeek-OCR".to_owned()),
            model_revision: None,
            license_spdx: "MIT".to_owned(),
            supports_images: true,
            supports_pdf: false,
            max_input_bytes: None,
            reason_code: Some("dependency-unavailable".to_owned()),
            detail: "CUDA-oriented official runtime is not installed.".to_owned(),
            checked_at_unix_ms: 100,
        };
        capability.validate().expect("diagnostic capability");
        capability.reason_code = None;
        assert!(capability.validate().is_err());
    }
}
