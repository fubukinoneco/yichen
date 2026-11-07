use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, ResourceStage3NodeKind};

pub const RESOURCE_STAGE3_CLASSIFICATION_LIST_OPERATION: &str =
    "resource.stage3.classification.list";
pub const RESOURCE_STAGE3_CLASSIFICATION_DESIGN_START_OPERATION: &str =
    "resource.stage3.classification.design_start";
pub const RESOURCE_STAGE3_CLASSIFICATION_DESIGN_STATUS_OPERATION: &str =
    "resource.stage3.classification.design_status";
pub const RESOURCE_STAGE3_CLASSIFICATION_DELETE_OPERATION: &str =
    "resource.stage3.classification.delete";
pub const RESOURCE_STAGE3_CLASSIFICATION_CANVAS_OPERATION: &str =
    "resource.stage3.classification.canvas";
pub const RESOURCE_STAGE3_SLICE_PREVIEW_OPERATION: &str = "resource.stage3.slice.preview";
pub const RESOURCE_STAGE3_SLICE_APPLY_OPERATION: &str = "resource.stage3.slice.apply";
pub const RESOURCE_STAGE3_KNOWLEDGE_BATCH_START_OPERATION: &str =
    "resource.stage3.knowledge_batch.start";

pub const RESOURCE_STAGE3_SLICE_MAX_CLASSIFICATIONS: usize = 64;
pub const RESOURCE_STAGE3_SLICE_MAX_PIPELINE_NODES: usize = 8;
pub const RESOURCE_STAGE3_SLICE_MAX_PIPELINE_EDGES: usize = 16;
pub const RESOURCE_STAGE3_SLICE_MAX_RULES: usize = 32;
pub const RESOURCE_STAGE3_SLICE_MAX_LINE_RANGES: usize = 4_096;
pub const RESOURCE_STAGE3_SLICE_MAX_NODE_INSTRUCTION_CHARS: usize = 320;

pub const RESOURCE_STAGE3_NARRATIVE_CLASSIFICATION_ID: &str = "knowledge.narrative";
pub const RESOURCE_STAGE3_ARGUMENTATIVE_CLASSIFICATION_ID: &str = "knowledge.argumentative";
pub const RESOURCE_STAGE3_INSTRUCTIONAL_CLASSIFICATION_ID: &str = "knowledge.instructional";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3SliceToolKind {
    NarrativeHierarchy,
    ArgumentOutline,
    InstructionalUnits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3SlicePipelineNodeKind {
    SourceText,
    LlmPatternRecognition,
    DeterministicSliceTool,
    LlmSemanticMetadata,
    SliceOutput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SlicePipelineNode {
    pub node_id: String,
    pub kind: ResourceStage3SlicePipelineNodeKind,
    pub label: String,
    pub instruction: Option<String>,
    pub tool_kind: Option<ResourceStage3SliceToolKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SlicePipelineEdge {
    pub from_node_id: String,
    pub to_node_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceClassificationDefinition {
    pub classification_id: String,
    pub display_name: String,
    pub purpose: String,
    pub essential: bool,
    pub tool_kind: ResourceStage3SliceToolKind,
    pub nodes: Vec<ResourceStage3SlicePipelineNode>,
    pub edges: Vec<ResourceStage3SlicePipelineEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceCatalogDiagnostic {
    pub file_name: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceClassificationCatalog {
    pub definitions: Vec<ResourceStage3SliceClassificationDefinition>,
    pub diagnostics: Vec<ResourceStage3SliceCatalogDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceClassificationCanvas {
    pub definition: ResourceStage3SliceClassificationDefinition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3HeadingMatcher {
    LiteralPrefix { prefix: String },
    WrappedOrdinal { prefix: String, units: Vec<String> },
    MarkdownLevel { level: u8 },
    DecimalOutline { depth: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3HeadingRule {
    pub rule_id: String,
    pub node_kind: ResourceStage3NodeKind,
    pub hierarchy_depth: u8,
    pub max_title_chars: u16,
    pub matcher: ResourceStage3HeadingMatcher,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ExactLineMarker {
    pub marker_id: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3LineRange {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub start_line: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub end_line: u64,
    pub node_kind: ResourceStage3NodeKind,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3ArgumentBoundaries {
    Paragraphs,
    LineRanges {
        ranges: Vec<ResourceStage3LineRange>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage3InstructionalBoundaries {
    Headings,
    LineRanges {
        ranges: Vec<ResourceStage3LineRange>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3NarrativeSlicePlan {
    pub heading_rules: Vec<ResourceStage3HeadingRule>,
    pub scene_markers: Vec<ResourceStage3ExactLineMarker>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ArgumentSlicePlan {
    pub heading_rules: Vec<ResourceStage3HeadingRule>,
    pub boundaries: ResourceStage3ArgumentBoundaries,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3InstructionalSlicePlan {
    pub heading_rules: Vec<ResourceStage3HeadingRule>,
    pub boundaries: ResourceStage3InstructionalBoundaries,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum ResourceStage3SliceToolPlanKind {
    NarrativeHierarchy(ResourceStage3NarrativeSlicePlan),
    ArgumentOutline(ResourceStage3ArgumentSlicePlan),
    InstructionalUnits(ResourceStage3InstructionalSlicePlan),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceToolPlan {
    pub classification_id: String,
    pub plan: ResourceStage3SliceToolPlanKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SlicePreviewSummary {
    pub classification_id: String,
    pub tool_kind: ResourceStage3SliceToolKind,
    pub source_sha256: String,
    pub plan_sha256: String,
    pub preview_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub covered_byte_length: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub node_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub slice_count: u64,
    pub exact_restoration: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceApplyReceipt {
    pub classification_id: String,
    pub source_sha256: String,
    pub plan_sha256: String,
    pub preview_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub slice_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceSemanticMetadata {
    pub node_id: String,
    pub summary: String,
    pub tags: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub attributes: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ClassificationDesignStartRequest {
    pub request_id: String,
    pub classification_name: String,
    pub purpose: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3ClassificationDesignState {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ClassificationDesignFailure {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ClassificationDesignStatus {
    pub request_id: String,
    pub workbench_run_id: String,
    pub classification_name: String,
    pub purpose: String,
    pub state: ResourceStage3ClassificationDesignState,
    pub classification_id: Option<String>,
    pub failure: Option<ResourceStage3ClassificationDesignFailure>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ClassificationDeleteRequest {
    pub classification_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3ClassificationDeleteResult {
    pub classification_id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "source_kind", rename_all = "snake_case")]
pub enum ResourceStage3KnowledgeBatchSelection {
    Local {
        entry_id: String,
        selected_item_ids: Option<Vec<String>>,
    },
    External {
        module_id: String,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        module_resource_id: u64,
        #[cfg_attr(feature = "typescript", ts(type = "number[] | null"))]
        selected_item_ids: Option<Vec<u64>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "source_kind", rename_all = "snake_case")]
pub enum ResourceStage3KnowledgeBatchTargetIdentity {
    Local {
        item_id: Option<String>,
    },
    External {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        module_resource_id: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3KnowledgeBatchStartRequest {
    pub selections: Vec<ResourceStage3KnowledgeBatchSelection>,
    pub reindex: bool,
}

/// One persisted per-item knowledge slice classification binding chosen by
/// the operator from the resource table. It is a user preference, not part of
/// the resource credential, so it lives outside the catalog document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceClassificationBindingRecord {
    pub owner_id: String,
    pub entry_id: String,
    pub item_id: String,
    pub classification_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceClassificationBindRequest {
    pub entry_id: String,
    pub item_id: String,
    /// `None` clears the binding.
    pub classification_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3SliceClassificationBindResult {
    pub bindings: Vec<ResourceStage3SliceClassificationBindingRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage3KnowledgeTargetDisposition {
    Queued,
    Completed,
    Failed,
    ExcludedNotSelected,
    SkippedUnsupportedFormat,
    SkippedCompleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3KnowledgeBatchTarget {
    pub source_key: String,
    /// Frozen revision of the exact formal source admitted for this target.
    /// Workers must re-resolve the formal roster and reject a changed revision
    /// rather than indexing a newer source under an older task.
    pub source_revision: String,
    pub identity: ResourceStage3KnowledgeBatchTargetIdentity,
    pub file_name: String,
    pub disposition: ResourceStage3KnowledgeTargetDisposition,
    pub reason_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3KnowledgeBatchPackageResult {
    pub selection: ResourceStage3KnowledgeBatchSelection,
    pub targets: Vec<ResourceStage3KnowledgeBatchTarget>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub queued_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage3KnowledgeBatchStartResult {
    pub batch_id: String,
    pub reindex: bool,
    pub packages: Vec<ResourceStage3KnowledgeBatchPackageResult>,
}

impl ResourceStage3SliceClassificationDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_classification_id(&self.classification_id)?;
        validate_single_line_text(
            "resource_stage3_slice.display_name",
            &self.display_name,
            128,
        )?;
        validate_single_line_text("resource_stage3_slice.purpose", &self.purpose, 512)?;
        if self.nodes.is_empty()
            || self.nodes.len() > RESOURCE_STAGE3_SLICE_MAX_PIPELINE_NODES
            || self.edges.is_empty()
            || self.edges.len() > RESOURCE_STAGE3_SLICE_MAX_PIPELINE_EDGES
        {
            return Err(invalid(
                "resource_stage3_slice.pipeline",
                "must contain a bounded node graph",
            ));
        }
        let mut nodes = BTreeMap::new();
        let mut role_counts = BTreeMap::new();
        for node in &self.nodes {
            node.validate(self.tool_kind)?;
            if nodes.insert(node.node_id.as_str(), node).is_some() {
                return Err(invalid(
                    "resource_stage3_slice.nodes",
                    "must use unique node IDs",
                ));
            }
            *role_counts.entry(node.kind).or_insert(0_usize) += 1;
        }
        for required in [
            ResourceStage3SlicePipelineNodeKind::SourceText,
            ResourceStage3SlicePipelineNodeKind::LlmPatternRecognition,
            ResourceStage3SlicePipelineNodeKind::DeterministicSliceTool,
            ResourceStage3SlicePipelineNodeKind::LlmSemanticMetadata,
            ResourceStage3SlicePipelineNodeKind::SliceOutput,
        ] {
            if role_counts.get(&required) != Some(&1) {
                return Err(invalid(
                    "resource_stage3_slice.nodes",
                    "must contain one source, pattern, tool, semantic, and output node",
                ));
            }
        }
        validate_edges_and_dag(&nodes, &self.edges)
    }
}

impl ResourceStage3SliceSemanticMetadata {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_slice.metadata_node_id", &self.node_id)?;
        validate_text(
            "resource_stage3_slice.metadata_summary",
            &self.summary,
            4_096,
        )?;
        if self.tags.len() > 64 || !self.attributes.is_object() {
            return Err(invalid(
                "resource_stage3_slice.metadata",
                "must contain a bounded tag list and an attributes object",
            ));
        }
        if serde_json::to_vec(&self.attributes).map_or(true, |bytes| bytes.len() > 4_096) {
            return Err(invalid(
                "resource_stage3_slice.metadata_attributes",
                "must fit the bounded attributes object",
            ));
        }
        let mut tags = BTreeSet::new();
        for tag in &self.tags {
            validate_single_line_text("resource_stage3_slice.metadata_tag", tag, 128)?;
            if !tags.insert(tag.as_str()) {
                return Err(invalid(
                    "resource_stage3_slice.metadata_tags",
                    "must be unique",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceStage3SlicePipelineNode {
    fn validate(
        &self,
        expected_tool: ResourceStage3SliceToolKind,
    ) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_slice.node_id", &self.node_id)?;
        validate_single_line_text("resource_stage3_slice.node_label", &self.label, 128)?;
        match self.kind {
            ResourceStage3SlicePipelineNodeKind::LlmPatternRecognition
            | ResourceStage3SlicePipelineNodeKind::LlmSemanticMetadata => {
                let instruction = self.instruction.as_deref().ok_or_else(|| {
                    invalid(
                        "resource_stage3_slice.node_instruction",
                        "is required for an LLM node",
                    )
                })?;
                validate_single_line_text(
                    "resource_stage3_slice.node_instruction",
                    instruction,
                    RESOURCE_STAGE3_SLICE_MAX_NODE_INSTRUCTION_CHARS,
                )?;
                if self.tool_kind.is_some() {
                    return Err(invalid(
                        "resource_stage3_slice.node_tool",
                        "LLM nodes cannot execute a slicing tool",
                    ));
                }
            }
            ResourceStage3SlicePipelineNodeKind::DeterministicSliceTool => {
                if self.tool_kind != Some(expected_tool) || self.instruction.is_some() {
                    return Err(invalid(
                        "resource_stage3_slice.node_tool",
                        "must select the pipeline whitelist tool without a prompt",
                    ));
                }
            }
            ResourceStage3SlicePipelineNodeKind::SourceText
            | ResourceStage3SlicePipelineNodeKind::SliceOutput => {
                if self.instruction.is_some() || self.tool_kind.is_some() {
                    return Err(invalid(
                        "resource_stage3_slice.node",
                        "script nodes cannot carry a prompt or model-selected tool",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl ResourceStage3SliceToolPlan {
    #[must_use]
    pub const fn tool_kind(&self) -> ResourceStage3SliceToolKind {
        match &self.plan {
            ResourceStage3SliceToolPlanKind::NarrativeHierarchy(_) => {
                ResourceStage3SliceToolKind::NarrativeHierarchy
            }
            ResourceStage3SliceToolPlanKind::ArgumentOutline(_) => {
                ResourceStage3SliceToolKind::ArgumentOutline
            }
            ResourceStage3SliceToolPlanKind::InstructionalUnits(_) => {
                ResourceStage3SliceToolKind::InstructionalUnits
            }
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_classification_id(&self.classification_id)?;
        match &self.plan {
            ResourceStage3SliceToolPlanKind::NarrativeHierarchy(plan) => {
                validate_heading_rules(&plan.heading_rules)?;
                validate_heading_rule_kinds(
                    &plan.heading_rules,
                    &[
                        ResourceStage3NodeKind::Part,
                        ResourceStage3NodeKind::Volume,
                        ResourceStage3NodeKind::Chapter,
                        ResourceStage3NodeKind::Section,
                    ],
                )?;
                if plan.scene_markers.len() > RESOURCE_STAGE3_SLICE_MAX_RULES {
                    return Err(invalid(
                        "resource_stage3_slice.scene_markers",
                        "contains too many markers",
                    ));
                }
                let mut ids = BTreeSet::new();
                for marker in &plan.scene_markers {
                    validate_identifier("resource_stage3_slice.marker_id", &marker.marker_id)?;
                    validate_single_line_text(
                        "resource_stage3_slice.marker_text",
                        &marker.text,
                        128,
                    )?;
                    if !ids.insert(marker.marker_id.as_str()) {
                        return Err(invalid(
                            "resource_stage3_slice.scene_markers",
                            "must use unique marker IDs",
                        ));
                    }
                }
            }
            ResourceStage3SliceToolPlanKind::ArgumentOutline(plan) => {
                validate_heading_rules(&plan.heading_rules)?;
                validate_heading_rule_kinds(
                    &plan.heading_rules,
                    &[
                        ResourceStage3NodeKind::Part,
                        ResourceStage3NodeKind::Chapter,
                        ResourceStage3NodeKind::Section,
                        ResourceStage3NodeKind::Outline,
                    ],
                )?;
                if let ResourceStage3ArgumentBoundaries::LineRanges { ranges } = &plan.boundaries {
                    validate_line_ranges(ranges)?;
                    validate_line_range_kinds(ranges, &[ResourceStage3NodeKind::ArgumentSegment])?;
                }
            }
            ResourceStage3SliceToolPlanKind::InstructionalUnits(plan) => {
                validate_heading_rules(&plan.heading_rules)?;
                let allowed = [
                    ResourceStage3NodeKind::Part,
                    ResourceStage3NodeKind::Chapter,
                    ResourceStage3NodeKind::Section,
                    ResourceStage3NodeKind::FunctionalUnit,
                    ResourceStage3NodeKind::RuleUnit,
                    ResourceStage3NodeKind::ProcedureUnit,
                    ResourceStage3NodeKind::FaqUnit,
                ];
                validate_heading_rule_kinds(&plan.heading_rules, &allowed)?;
                if let ResourceStage3InstructionalBoundaries::LineRanges { ranges } =
                    &plan.boundaries
                {
                    validate_line_ranges(ranges)?;
                    validate_line_range_kinds(
                        ranges,
                        &[
                            ResourceStage3NodeKind::Section,
                            ResourceStage3NodeKind::FunctionalUnit,
                            ResourceStage3NodeKind::RuleUnit,
                            ResourceStage3NodeKind::ProcedureUnit,
                            ResourceStage3NodeKind::FaqUnit,
                        ],
                    )?;
                }
            }
        }
        Ok(())
    }
}

impl ResourceStage3ClassificationDesignStartRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_slice.request_id", &self.request_id)?;
        validate_single_line_text(
            "resource_stage3_slice.classification_name",
            &self.classification_name,
            128,
        )?;
        validate_single_line_text("resource_stage3_slice.purpose", &self.purpose, 512)?;
        if self.requested_at_unix_ms == 0 {
            return Err(invalid(
                "resource_stage3_slice.requested_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceStage3KnowledgeBatchStartRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.selections.is_empty() || self.selections.len() > 10_000 {
            return Err(invalid(
                "resource_stage3_batch.selections",
                "must contain a bounded non-empty package selection",
            ));
        }
        let mut packages = BTreeSet::new();
        for selection in &self.selections {
            match selection {
                ResourceStage3KnowledgeBatchSelection::Local {
                    entry_id,
                    selected_item_ids,
                } => {
                    validate_identifier("resource_stage3_batch.entry_id", entry_id)?;
                    if !packages.insert(format!("local\0{entry_id}")) {
                        return Err(invalid(
                            "resource_stage3_batch.selections",
                            "must not select the same package twice",
                        ));
                    }
                    validate_local_item_selection(selected_item_ids.as_deref())?;
                }
                ResourceStage3KnowledgeBatchSelection::External {
                    module_id,
                    module_resource_id,
                    selected_item_ids,
                } => {
                    validate_identifier("resource_stage3_batch.module_id", module_id)?;
                    if *module_resource_id == 0
                        || !packages.insert(format!("external\0{module_id}\0{module_resource_id}"))
                    {
                        return Err(invalid(
                            "resource_stage3_batch.selections",
                            "external identity must be positive and selected only once",
                        ));
                    }
                    validate_external_item_selection(selected_item_ids.as_deref())?;
                }
            }
        }
        Ok(())
    }
}

impl ResourceStage3KnowledgeBatchStartResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_batch.batch_id", &self.batch_id)?;
        if self.packages.is_empty() || self.packages.len() > 10_000 {
            return Err(invalid(
                "resource_stage3_batch.packages",
                "must contain the bounded package roster admitted by the request",
            ));
        }
        ResourceStage3KnowledgeBatchStartRequest {
            selections: self
                .packages
                .iter()
                .map(|package| package.selection.clone())
                .collect(),
            reindex: self.reindex,
        }
        .validate()?;

        for package in &self.packages {
            let mut queued_count = 0_u64;
            let mut source_keys = BTreeSet::new();
            let mut identities = BTreeSet::new();
            let mut previous_order = None;
            for target in &package.targets {
                validate_single_line_text(
                    "resource_stage3_batch.source_key",
                    &target.source_key,
                    512,
                )?;
                validate_single_line_text(
                    "resource_stage3_batch.source_revision",
                    &target.source_revision,
                    512,
                )?;
                validate_single_line_text(
                    "resource_stage3_batch.file_name",
                    &target.file_name,
                    1_024,
                )?;
                let identity_matches = match (&package.selection, &target.identity) {
                    (
                        ResourceStage3KnowledgeBatchSelection::Local { .. },
                        ResourceStage3KnowledgeBatchTargetIdentity::Local { item_id },
                    ) => {
                        if let Some(item_id) = item_id {
                            validate_identifier("resource_stage3_batch.item_id", item_id)?;
                        }
                        true
                    }
                    (
                        ResourceStage3KnowledgeBatchSelection::External { .. },
                        ResourceStage3KnowledgeBatchTargetIdentity::External { module_resource_id },
                    ) => *module_resource_id > 0,
                    _ => false,
                };
                if !identity_matches
                    || !source_keys.insert(target.source_key.as_str())
                    || !identities.insert(&target.identity)
                {
                    return Err(invalid(
                        "resource_stage3_batch.targets",
                        "must contain unique source and identity values from the selected package",
                    ));
                }
                let order = (&target.identity, target.source_key.as_str());
                if previous_order.is_some_and(|previous| previous >= order) {
                    return Err(invalid(
                        "resource_stage3_batch.targets",
                        "must use deterministic identity and source order",
                    ));
                }
                previous_order = Some(order);

                match target.disposition {
                    ResourceStage3KnowledgeTargetDisposition::Queued => {
                        if target.reason_code.is_some() {
                            return Err(invalid(
                                "resource_stage3_batch.reason_code",
                                "must be absent for queued work",
                            ));
                        }
                        queued_count = queued_count.checked_add(1).ok_or_else(|| {
                            invalid(
                                "resource_stage3_batch.queued_count",
                                "exceeds the durable count range",
                            )
                        })?;
                    }
                    ResourceStage3KnowledgeTargetDisposition::Completed => {
                        if target.reason_code.is_some() {
                            return Err(invalid(
                                "resource_stage3_batch.reason_code",
                                "must be absent for completed work",
                            ));
                        }
                    }
                    ResourceStage3KnowledgeTargetDisposition::Failed
                    | ResourceStage3KnowledgeTargetDisposition::ExcludedNotSelected
                    | ResourceStage3KnowledgeTargetDisposition::SkippedUnsupportedFormat
                    | ResourceStage3KnowledgeTargetDisposition::SkippedCompleted => {
                        let reason = target.reason_code.as_deref().ok_or_else(|| {
                            invalid(
                                "resource_stage3_batch.reason_code",
                                "is required for failed, excluded, or skipped work",
                            )
                        })?;
                        validate_identifier("resource_stage3_batch.reason_code", reason)?;
                    }
                }
            }
            if queued_count != package.queued_count {
                return Err(invalid(
                    "resource_stage3_batch.queued_count",
                    "must equal the exact queued target count",
                ));
            }
        }
        Ok(())
    }
}

fn validate_local_item_selection(
    item_ids: Option<&[String]>,
) -> Result<(), ContractValidationError> {
    if let Some(item_ids) = item_ids {
        if item_ids.is_empty() || item_ids.len() > 10_000 {
            return Err(invalid(
                "resource_stage3_batch.selected_item_ids",
                "must be absent or contain a bounded non-empty selection",
            ));
        }
        let mut unique = BTreeSet::new();
        for item_id in item_ids {
            validate_identifier("resource_stage3_batch.item_id", item_id)?;
            if !unique.insert(item_id.as_str()) {
                return Err(invalid(
                    "resource_stage3_batch.selected_item_ids",
                    "must contain unique item IDs",
                ));
            }
        }
    }
    Ok(())
}

fn validate_external_item_selection(
    item_ids: Option<&[u64]>,
) -> Result<(), ContractValidationError> {
    if let Some(item_ids) = item_ids {
        if item_ids.is_empty() || item_ids.len() > 10_000 {
            return Err(invalid(
                "resource_stage3_batch.selected_item_ids",
                "must be absent or contain a bounded non-empty selection",
            ));
        }
        let mut unique = BTreeSet::new();
        for item_id in item_ids {
            if *item_id == 0 || !unique.insert(*item_id) {
                return Err(invalid(
                    "resource_stage3_batch.selected_item_ids",
                    "must contain unique positive item IDs",
                ));
            }
        }
    }
    Ok(())
}

impl ResourceStage3ClassificationDesignStatus {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage3_slice.request_id", &self.request_id)?;
        validate_identifier(
            "resource_stage3_slice.workbench_run_id",
            &self.workbench_run_id,
        )?;
        validate_single_line_text(
            "resource_stage3_slice.classification_name",
            &self.classification_name,
            128,
        )?;
        validate_single_line_text("resource_stage3_slice.purpose", &self.purpose, 512)?;
        if self.requested_at_unix_ms == 0 || self.updated_at_unix_ms < self.requested_at_unix_ms {
            return Err(invalid(
                "resource_stage3_slice.design_status",
                "contains invalid timestamps",
            ));
        }
        match self.state {
            ResourceStage3ClassificationDesignState::Running => {
                if self.classification_id.is_some() || self.failure.is_some() {
                    return Err(invalid(
                        "resource_stage3_slice.design_status",
                        "running work cannot contain a result",
                    ));
                }
            }
            ResourceStage3ClassificationDesignState::Succeeded => {
                let id = self.classification_id.as_deref().ok_or_else(|| {
                    invalid(
                        "resource_stage3_slice.classification_id",
                        "is required after success",
                    )
                })?;
                validate_classification_id(id)?;
                if self.failure.is_some() {
                    return Err(invalid(
                        "resource_stage3_slice.design_status",
                        "success cannot contain a failure",
                    ));
                }
            }
            ResourceStage3ClassificationDesignState::Failed => {
                let failure = self.failure.as_ref().ok_or_else(|| {
                    invalid("resource_stage3_slice.failure", "is required after failure")
                })?;
                validate_identifier("resource_stage3_slice.failure_code", &failure.code)?;
                validate_single_line_text(
                    "resource_stage3_slice.failure_message",
                    &failure.message,
                    512,
                )?;
                if self.classification_id.is_some() {
                    return Err(invalid(
                        "resource_stage3_slice.design_status",
                        "failure cannot contain a classification",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn validate_heading_rules(
    rules: &[ResourceStage3HeadingRule],
) -> Result<(), ContractValidationError> {
    if rules.len() > RESOURCE_STAGE3_SLICE_MAX_RULES {
        return Err(invalid(
            "resource_stage3_slice.heading_rules",
            "contains too many rules",
        ));
    }
    let mut ids = BTreeSet::new();
    for rule in rules {
        validate_identifier("resource_stage3_slice.rule_id", &rule.rule_id)?;
        if !ids.insert(rule.rule_id.as_str())
            || rule.hierarchy_depth == 0
            || rule.hierarchy_depth > 16
            || rule.max_title_chars == 0
            || usize::from(rule.max_title_chars) > 512
        {
            return Err(invalid(
                "resource_stage3_slice.heading_rule",
                "contains a duplicate ID or invalid bound",
            ));
        }
        match &rule.matcher {
            ResourceStage3HeadingMatcher::LiteralPrefix { prefix } => {
                validate_single_line_text("resource_stage3_slice.heading_prefix", prefix, 128)?;
            }
            ResourceStage3HeadingMatcher::WrappedOrdinal { prefix, units } => {
                if prefix.chars().count() > 32 || units.is_empty() || units.len() > 16 {
                    return Err(invalid(
                        "resource_stage3_slice.ordinal_matcher",
                        "contains invalid prefix or units",
                    ));
                }
                for unit in units {
                    validate_single_line_text("resource_stage3_slice.ordinal_unit", unit, 16)?;
                }
            }
            ResourceStage3HeadingMatcher::MarkdownLevel { level } => {
                if !(1..=6).contains(level) {
                    return Err(invalid(
                        "resource_stage3_slice.markdown_level",
                        "must be between one and six",
                    ));
                }
            }
            ResourceStage3HeadingMatcher::DecimalOutline { depth } => {
                if !(1..=6).contains(depth) {
                    return Err(invalid(
                        "resource_stage3_slice.outline_depth",
                        "must be between one and six",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_line_ranges(ranges: &[ResourceStage3LineRange]) -> Result<(), ContractValidationError> {
    if ranges.is_empty() || ranges.len() > RESOURCE_STAGE3_SLICE_MAX_LINE_RANGES {
        return Err(invalid(
            "resource_stage3_slice.line_ranges",
            "must contain a bounded non-empty range list",
        ));
    }
    for range in ranges {
        if range.start_line == 0 || range.end_line < range.start_line {
            return Err(invalid(
                "resource_stage3_slice.line_range",
                "contains an invalid inclusive line range",
            ));
        }
        if let Some(title) = &range.title {
            validate_single_line_text("resource_stage3_slice.line_range_title", title, 512)?;
        }
    }
    Ok(())
}

fn validate_heading_rule_kinds(
    rules: &[ResourceStage3HeadingRule],
    allowed: &[ResourceStage3NodeKind],
) -> Result<(), ContractValidationError> {
    if rules.iter().any(|rule| !allowed.contains(&rule.node_kind)) {
        return Err(invalid(
            "resource_stage3_slice.heading_rule_kind",
            "is not supported by the selected slicing tool",
        ));
    }
    Ok(())
}

fn validate_line_range_kinds(
    ranges: &[ResourceStage3LineRange],
    allowed: &[ResourceStage3NodeKind],
) -> Result<(), ContractValidationError> {
    if ranges
        .iter()
        .any(|range| !allowed.contains(&range.node_kind))
    {
        return Err(invalid(
            "resource_stage3_slice.line_range_kind",
            "is not supported by the selected slicing tool",
        ));
    }
    Ok(())
}

fn validate_edges_and_dag(
    nodes: &BTreeMap<&str, &ResourceStage3SlicePipelineNode>,
    edges: &[ResourceStage3SlicePipelineEdge],
) -> Result<(), ContractValidationError> {
    let mut adjacency = BTreeMap::<&str, Vec<&str>>::new();
    let mut reverse_adjacency = BTreeMap::<&str, Vec<&str>>::new();
    let mut indegree = nodes
        .keys()
        .map(|id| (*id, 0_usize))
        .collect::<BTreeMap<_, _>>();
    let mut unique = BTreeSet::new();
    for edge in edges {
        validate_identifier("resource_stage3_slice.edge_from", &edge.from_node_id)?;
        validate_identifier("resource_stage3_slice.edge_to", &edge.to_node_id)?;
        if edge.from_node_id == edge.to_node_id
            || !nodes.contains_key(edge.from_node_id.as_str())
            || !nodes.contains_key(edge.to_node_id.as_str())
            || !unique.insert((edge.from_node_id.as_str(), edge.to_node_id.as_str()))
        {
            return Err(invalid(
                "resource_stage3_slice.edges",
                "must be unique and reference two different nodes",
            ));
        }
        adjacency
            .entry(edge.from_node_id.as_str())
            .or_default()
            .push(edge.to_node_id.as_str());
        reverse_adjacency
            .entry(edge.to_node_id.as_str())
            .or_default()
            .push(edge.from_node_id.as_str());
        if let Some(value) = indegree.get_mut(edge.to_node_id.as_str()) {
            *value += 1;
        }
    }
    let mut queue = indegree
        .iter()
        .filter_map(|(id, degree)| (*degree == 0).then_some(*id))
        .collect::<VecDeque<_>>();
    let mut visited = 0_usize;
    while let Some(id) = queue.pop_front() {
        visited += 1;
        for target in adjacency.get(id).into_iter().flatten() {
            if let Some(degree) = indegree.get_mut(target) {
                *degree -= 1;
                if *degree == 0 {
                    queue.push_back(target);
                }
            }
        }
    }
    if visited != nodes.len() {
        return Err(invalid(
            "resource_stage3_slice.edges",
            "must form an acyclic graph",
        ));
    }
    let source = nodes
        .values()
        .find(|node| node.kind == ResourceStage3SlicePipelineNodeKind::SourceText)
        .map(|node| node.node_id.as_str())
        .ok_or_else(|| invalid("resource_stage3_slice.nodes", "source node is missing"))?;
    let output = nodes
        .values()
        .find(|node| node.kind == ResourceStage3SlicePipelineNodeKind::SliceOutput)
        .map(|node| node.node_id.as_str())
        .ok_or_else(|| invalid("resource_stage3_slice.nodes", "output node is missing"))?;
    let mut reachable = BTreeSet::new();
    let mut queue = VecDeque::from([source]);
    while let Some(id) = queue.pop_front() {
        if reachable.insert(id) {
            queue.extend(adjacency.get(id).into_iter().flatten().copied());
        }
    }
    let mut reaches_output = BTreeSet::new();
    let mut queue = VecDeque::from([output]);
    while let Some(id) = queue.pop_front() {
        if reaches_output.insert(id) {
            queue.extend(reverse_adjacency.get(id).into_iter().flatten().copied());
        }
    }
    if !reachable.contains(output)
        || reachable.len() != nodes.len()
        || reaches_output.len() != nodes.len()
    {
        return Err(invalid(
            "resource_stage3_slice.edges",
            "every node must lie on the source graph and reach the output path",
        ));
    }
    Ok(())
}

fn validate_classification_id(value: &str) -> Result<(), ContractValidationError> {
    validate_identifier("resource_stage3_slice.classification_id", value)?;
    if !value.contains('.')
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte)
        })
    {
        return Err(invalid(
            "resource_stage3_slice.classification_id",
            "must be a lowercase dotted safe identifier",
        ));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.chars().count() > max_chars {
        return Err(invalid(
            field,
            "must be non-empty and within its character limit",
        ));
    }
    Ok(())
}

fn validate_single_line_text(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    validate_text(field, value, max_chars)?;
    if value.contains('\r') || value.contains('\n') {
        return Err(invalid(field, "must contain one line"));
    }
    Ok(())
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition() -> ResourceStage3SliceClassificationDefinition {
        ResourceStage3SliceClassificationDefinition {
            classification_id: "knowledge.custom_narrative".to_owned(),
            display_name: "Custom narrative".to_owned(),
            purpose: "Split a recurring narrative form.".to_owned(),
            essential: false,
            tool_kind: ResourceStage3SliceToolKind::NarrativeHierarchy,
            nodes: vec![
                ResourceStage3SlicePipelineNode {
                    node_id: "source".to_owned(),
                    kind: ResourceStage3SlicePipelineNodeKind::SourceText,
                    label: "Source".to_owned(),
                    instruction: None,
                    tool_kind: None,
                },
                ResourceStage3SlicePipelineNode {
                    node_id: "recognize".to_owned(),
                    kind: ResourceStage3SlicePipelineNodeKind::LlmPatternRecognition,
                    label: "Recognize".to_owned(),
                    instruction: Some(
                        "Identify heading and scene markers; return tool parameters only."
                            .to_owned(),
                    ),
                    tool_kind: None,
                },
                ResourceStage3SlicePipelineNode {
                    node_id: "slice".to_owned(),
                    kind: ResourceStage3SlicePipelineNodeKind::DeterministicSliceTool,
                    label: "Slice".to_owned(),
                    instruction: None,
                    tool_kind: Some(ResourceStage3SliceToolKind::NarrativeHierarchy),
                },
                ResourceStage3SlicePipelineNode {
                    node_id: "metadata".to_owned(),
                    kind: ResourceStage3SlicePipelineNodeKind::LlmSemanticMetadata,
                    label: "Metadata".to_owned(),
                    instruction: Some(
                        "Summarize and tag every verified slice without repeating source text."
                            .to_owned(),
                    ),
                    tool_kind: None,
                },
                ResourceStage3SlicePipelineNode {
                    node_id: "output".to_owned(),
                    kind: ResourceStage3SlicePipelineNodeKind::SliceOutput,
                    label: "Output".to_owned(),
                    instruction: None,
                    tool_kind: None,
                },
            ],
            edges: vec![
                ResourceStage3SlicePipelineEdge {
                    from_node_id: "source".to_owned(),
                    to_node_id: "recognize".to_owned(),
                },
                ResourceStage3SlicePipelineEdge {
                    from_node_id: "recognize".to_owned(),
                    to_node_id: "slice".to_owned(),
                },
                ResourceStage3SlicePipelineEdge {
                    from_node_id: "slice".to_owned(),
                    to_node_id: "metadata".to_owned(),
                },
                ResourceStage3SlicePipelineEdge {
                    from_node_id: "metadata".to_owned(),
                    to_node_id: "output".to_owned(),
                },
            ],
        }
    }

    #[test]
    fn generated_pipeline_is_a_small_whitelisted_dag() {
        definition().validate().expect("valid definition");
        let mut invalid = definition();
        invalid.nodes[2].instruction = Some("invent a script".to_owned());
        assert!(invalid.validate().is_err());
        let mut cyclic = definition();
        cyclic.edges.push(ResourceStage3SlicePipelineEdge {
            from_node_id: "output".to_owned(),
            to_node_id: "source".to_owned(),
        });
        assert!(cyclic.validate().is_err());
    }

    #[test]
    fn generated_pipeline_rejects_a_source_reachable_dead_end() {
        let mut invalid = definition();
        invalid.edges.retain(|edge| edge.from_node_id != "metadata");
        invalid.edges.push(ResourceStage3SlicePipelineEdge {
            from_node_id: "slice".to_owned(),
            to_node_id: "output".to_owned(),
        });

        assert!(invalid.validate().is_err());
    }

    #[test]
    fn knowledge_batch_result_freezes_a_sorted_exact_package_roster() {
        let result = ResourceStage3KnowledgeBatchStartResult {
            batch_id: "stage3-knowledge-batch-1".to_owned(),
            reindex: false,
            packages: vec![ResourceStage3KnowledgeBatchPackageResult {
                selection: ResourceStage3KnowledgeBatchSelection::Local {
                    entry_id: "resource-1".to_owned(),
                    selected_item_ids: None,
                },
                targets: vec![
                    ResourceStage3KnowledgeBatchTarget {
                        source_key: "local:resource-1".to_owned(),
                        source_revision: "revision-1".to_owned(),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: None,
                        },
                        file_name: "resource.txt".to_owned(),
                        disposition: ResourceStage3KnowledgeTargetDisposition::Queued,
                        reason_code: None,
                    },
                    ResourceStage3KnowledgeBatchTarget {
                        source_key: "local:resource-1:item-1".to_owned(),
                        source_revision: "revision-2".to_owned(),
                        identity: ResourceStage3KnowledgeBatchTargetIdentity::Local {
                            item_id: Some("item-1".to_owned()),
                        },
                        file_name: "item-1.txt".to_owned(),
                        disposition: ResourceStage3KnowledgeTargetDisposition::SkippedCompleted,
                        reason_code: Some("resource.stage3.knowledge_already_completed".to_owned()),
                    },
                ],
                queued_count: 1,
            }],
        };
        result.validate().expect("valid frozen result roster");

        let mut wrong_count = result.clone();
        wrong_count.packages[0].queued_count = 0;
        assert!(wrong_count.validate().is_err());

        let mut wrong_order = result;
        wrong_order.packages[0].targets.reverse();
        assert!(wrong_order.validate().is_err());
    }
}
