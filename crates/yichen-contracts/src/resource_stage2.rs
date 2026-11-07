use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_stage1_pending::{
    ResourceStage1PendingResourceRelation, ResourceStage1PendingResourceTargetKind, invalid,
    validate_json, validate_sha256,
};
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, ResourceIndexClassificationDefinition, ResourceIndexPipelineEdge,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineNodeKind, ResourceIndexPipelinePort,
    ResourceIndexSchemaManifest,
};

pub const RESOURCE_STAGE2_SCHEMA_ID: &str = "yichen.resource.index.stage2";
pub const RESOURCE_STAGE2_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE2_MAX_CATALOG_ENTRIES: usize = 1_024;
pub const RESOURCE_STAGE2_MAX_PIPELINES: usize = 1_024;
pub const RESOURCE_STAGE2_MAX_NODES: usize = 256;
pub const RESOURCE_STAGE2_MAX_EDGES: usize = 1_024;
pub const RESOURCE_STAGE2_MAX_FIELDS: usize = 1_024;
pub const RESOURCE_STAGE2_MAX_VALUES_PER_FIELD: usize = 128;
pub const RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_ID: &str =
    "yichen.resource.index.stage2.stage1-fact-context";
pub const RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_LEGACY_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_VERSION: u16 = 2;
pub const RESOURCE_STAGE2_MAX_STAGE1_FACT_CONTEXT_BYTES: usize = 65_536;
pub const RESOURCE_STAGE2_MAX_STAGE1_FACTS: usize = 128;
pub const RESOURCE_STAGE2_MAX_STAGE1_FACT_VALUES: usize = 32;
pub const RESOURCE_STAGE2_MAX_START_SELECTIONS: usize = 512;
pub const RESOURCE_STAGE2_MAX_START_ITEM_TARGETS: usize = 16_384;
pub const RESOURCE_STAGE2_MAX_PROMPT_TASK_BYTES: usize = 16_384;

/// Authoring is an ordinary optimistic-revision binding. IDs are allocated by
/// the owning store and are deliberately not content hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2AuthoringBinding {
    pub binding_id: String,
    pub run_id: String,
    pub target_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2LegacyClassificationMapping {
    pub legacy_classification_id: String,
    pub current_classification_id: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ClassificationCatalogDraft {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub definitions: Vec<ResourceIndexClassificationDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_mappings: Vec<ResourceStage2LegacyClassificationMapping>,
    pub updated_by_run_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ClassificationCatalogVersion {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub version: u64,
    pub definitions: Vec<ResourceIndexClassificationDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_mappings: Vec<ResourceStage2LegacyClassificationMapping>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub published_at_unix_ms: u64,
}

/// The shared classification catalog is one of the two Stage 2 configuration
/// aggregates. Display text always represents `classification: explanation`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ClassificationCatalogAggregate {
    pub catalog_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub draft: Option<ResourceStage2ClassificationCatalogDraft>,
    pub versions: Vec<ResourceStage2ClassificationCatalogVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PromptEntry {
    pub prompt_entry_id: String,
    pub goal: String,
    pub method_guidance: String,
    pub extra_requirements: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2CanvasPosition {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage2CanvasAnnotationAnchor {
    Canvas,
    Node {
        node_id: String,
    },
    Edge {
        from_node: String,
        from_port: String,
        to_node: String,
        to_port: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2CanvasAnnotation {
    pub annotation_id: String,
    pub text: String,
    pub anchor: ResourceStage2CanvasAnnotationAnchor,
    pub position: ResourceStage2CanvasPosition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceStage2PipelineNodeConfig {
    FixedInput,
    PromptStep {
        prompt_entry_id: String,
    },
    InternalScript {
        operation_id: String,
        operation_version: u32,
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        parameters: Value,
    },
    PolicyGate {
        policy_id: String,
    },
    FinalVerification {
        prompt_entry_id: String,
    },
    Completion,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PipelineNode {
    pub node_id: String,
    pub kind: ResourceIndexPipelineNodeKind,
    pub title: String,
    pub description: String,
    pub config: ResourceStage2PipelineNodeConfig,
    pub input_ports: Vec<ResourceIndexPipelinePort>,
    pub output_ports: Vec<ResourceIndexPipelinePort>,
    pub output_field_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_features: Vec<String>,
    pub position: ResourceStage2CanvasPosition,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PipelineVersion {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub version: u64,
    pub display_name: String,
    pub description: String,
    pub entry_node_id: String,
    pub terminal_node_id: String,
    pub prompts: Vec<ResourceStage2PromptEntry>,
    pub nodes: Vec<ResourceStage2PipelineNode>,
    pub edges: Vec<ResourceIndexPipelineEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub annotations: Vec<ResourceStage2CanvasAnnotation>,
    pub output_manifest: ResourceIndexSchemaManifest,
    pub output_schema_manifest_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub published_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PipelineDraft {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub content: ResourceStage2PipelineVersion,
    pub updated_by_run_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PipelineEntry {
    pub pipeline_id: String,
    pub draft: Option<ResourceStage2PipelineDraft>,
    pub versions: Vec<ResourceStage2PipelineVersion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PipelineBinding {
    pub classification_id: String,
    pub stage_id: String,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
}

/// Owner/profile-wide pipeline catalog, the second Stage 2 configuration
/// aggregate. It contains the canvas, prompt skeletons, fields and bindings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PipelineCatalogAggregate {
    pub catalog_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    /// Owner-wide text appended once after every Stage 2 node task template.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub additional_prompt: String,
    pub pipelines: Vec<ResourceStage2PipelineEntry>,
    pub bindings: Vec<ResourceStage2PipelineBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2Stage1SourceRef {
    pub record_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub data_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub index_revision: u64,
    pub stage_id: String,
    pub schema_manifest_sha256: String,
}

/// The only Stage 1 material that Stage 2 may place in prompts or expose
/// through `ReadContext`. It intentionally excludes source locators,
/// provenance, human-decision references and credential material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2Stage1FactContext {
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub identity: Value,
    pub source_classification: ResourceStage2Stage1ClassificationFact,
    pub resolved_classification: ResourceStage2Stage1ClassificationFact,
    /// A minimal mechanical boundary projection from the exact published
    /// Stage 1 section. V1 sessions did not freeze this field and remain
    /// readable through the absent value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary: Option<ResourceStage2Stage1BoundaryFact>,
    pub facts: Vec<ResourceStage2Stage1Fact>,
    pub context_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2Stage1BoundaryFact {
    pub target_kind: ResourceStage1PendingResourceTargetKind,
    pub mechanical_label: String,
    pub relation: ResourceStage1PendingResourceRelation,
    pub containing_group: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2Stage1ClassificationFact {
    pub classification_id: String,
    pub display_name: String,
    /// Frozen Stage 1 classification meaning. `default` keeps historical
    /// Stage 2 sessions readable after this field was introduced.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2Stage1Fact {
    pub field_id: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub values: Vec<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2SessionState {
    Prepared,
    Running,
    Paused,
    Cancelling,
    ReadyForReview,
    Failed,
    Cancelled,
    Frozen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2NodeStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2NodeState {
    pub node_id: String,
    pub status: ResourceStage2NodeStatus,
    pub finalized: bool,
    pub writer_run_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub attempt_count: u32,
    pub error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2Session {
    pub session_id: String,
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    pub source: ResourceStage2Stage1SourceRef,
    pub source_schema_manifest_sha256: String,
    pub stage1_fact_context: ResourceStage2Stage1FactContext,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub classification_catalog_version: u64,
    pub classification_id: String,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    pub output_schema_manifest_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub state: ResourceStage2SessionState,
    pub nodes: Vec<ResourceStage2NodeState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2CandidateStatus {
    Missing,
    Present,
    Unknown,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2VerificationStatus {
    Pending,
    Passed,
    NeedsModification,
    AllowedUnknown,
}

/// Sparse row for one field. Model candidate, verification and human draft
/// columns have independent writers so later steps cannot silently overwrite
/// each other.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PendingField {
    pub session_id: String,
    pub field_id: String,
    pub field_contract: ResourceIndexPipelineFieldContract,
    pub candidate_status: ResourceStage2CandidateStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub candidate_values: Vec<Value>,
    pub candidate_source_refs: Vec<String>,
    pub candidate_writer_run_id: Option<String>,
    pub verification_status: ResourceStage2VerificationStatus,
    pub verification_note: String,
    pub verification_writer_run_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[] | null"))]
    pub human_draft_values: Option<Vec<Value>>,
    pub human_draft_reason: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub human_draft_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

impl ResourceStage2ClassificationCatalogAggregate {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage2_classification_catalog.catalog_id",
            &self.catalog_id,
        )?;
        if self.generation == 0 || self.versions.len() > RESOURCE_STAGE2_MAX_CATALOG_ENTRIES {
            return Err(invalid(
                "resource_stage2_classification_catalog",
                "contains invalid generation or version count",
            ));
        }
        let Some(latest) = self.versions.last() else {
            return Err(invalid(
                "resource_stage2_classification_catalog.versions",
                "must not be empty",
            ));
        };
        if latest.version == 0
            || latest.definitions.is_empty()
            || latest.definitions.len() > RESOURCE_STAGE2_MAX_CATALOG_ENTRIES
        {
            return Err(invalid(
                "resource_stage2_classification_catalog.versions",
                "contains invalid latest version",
            ));
        }
        validate_unique_classifications(&latest.definitions)
    }
}

impl ResourceStage2PipelineVersion {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.version == 0
            || self.published_at_unix_ms == 0
            || self.nodes.is_empty()
            || self.nodes.len() > RESOURCE_STAGE2_MAX_NODES
            || self.edges.len() > RESOURCE_STAGE2_MAX_EDGES
        {
            return Err(invalid(
                "resource_stage2_pipeline_version",
                "contains invalid version, timestamp, or graph size",
            ));
        }
        validate_identifier(
            "resource_stage2_pipeline_version.entry_node_id",
            &self.entry_node_id,
        )?;
        validate_identifier(
            "resource_stage2_pipeline_version.terminal_node_id",
            &self.terminal_node_id,
        )?;
        validate_sha256(
            "resource_stage2_pipeline_version.output_schema_manifest_sha256",
            &self.output_schema_manifest_sha256,
        )?;
        self.output_manifest.validate()?;
        if self.output_manifest.schema_manifest_sha256 != self.output_schema_manifest_sha256 {
            return Err(invalid(
                "resource_stage2_pipeline_version.output_schema_manifest_sha256",
                "must match output manifest",
            ));
        }
        let mut node_ids = BTreeSet::new();
        for node in &self.nodes {
            validate_identifier("resource_stage2_pipeline_node.node_id", &node.node_id)?;
            if !node_ids.insert(node.node_id.as_str()) {
                return Err(invalid(
                    "resource_stage2_pipeline_version.nodes",
                    "must use unique node IDs",
                ));
            }
            validate_node_kind(node)?;
        }
        if !node_ids.contains(self.entry_node_id.as_str())
            || !node_ids.contains(self.terminal_node_id.as_str())
        {
            return Err(invalid(
                "resource_stage2_pipeline_version",
                "entry and terminal nodes must exist",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2PipelineCatalogAggregate {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage2_pipeline_catalog.catalog_id",
            &self.catalog_id,
        )?;
        if self.generation == 0
            || self.pipelines.is_empty()
            || self.pipelines.len() > RESOURCE_STAGE2_MAX_PIPELINES
            || self.additional_prompt.len() > 16_384
            || self.additional_prompt.chars().any(|value| value == '\0')
        {
            return Err(invalid(
                "resource_stage2_pipeline_catalog",
                "contains invalid generation or pipeline count",
            ));
        }
        let mut ids = BTreeSet::new();
        for entry in &self.pipelines {
            validate_identifier(
                "resource_stage2_pipeline_entry.pipeline_id",
                &entry.pipeline_id,
            )?;
            if !ids.insert(entry.pipeline_id.as_str()) {
                return Err(invalid(
                    "resource_stage2_pipeline_catalog.pipelines",
                    "must use unique pipeline IDs",
                ));
            }
            if entry.versions.is_empty()
                || entry.versions.len() > RESOURCE_STAGE2_MAX_CATALOG_ENTRIES
            {
                return Err(invalid(
                    "resource_stage2_pipeline_entry.versions",
                    "must contain a bounded published history",
                ));
            }
            let mut previous_version = 0;
            for version in &entry.versions {
                if version.version <= previous_version || version.published_at_unix_ms == 0 {
                    return Err(invalid(
                        "resource_stage2_pipeline_entry.versions",
                        "must use positive, strictly increasing versions and timestamps",
                    ));
                }
                previous_version = version.version;
            }
        }
        Ok(())
    }
}

impl ResourceStage2Session {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_session.session_id", &self.session_id)?;
        validate_identifier("resource_stage2_session.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage2_session.item_id", &self.item_id)?;
        validate_identifier(
            "resource_stage2_session.classification_id",
            &self.classification_id,
        )?;
        validate_identifier("resource_stage2_session.pipeline_id", &self.pipeline_id)?;
        if self.resource_id == 0
            || self.classification_catalog_version == 0
            || self.pipeline_version == 0
            || self.generation == 0
            || self.revision == 0
            || self.nodes.len() > RESOURCE_STAGE2_MAX_NODES
        {
            return Err(invalid(
                "resource_stage2_session",
                "contains invalid IDs, revisions, or node count",
            ));
        }
        self.source.validate()?;
        self.stage1_fact_context.validate()?;
        validate_sha256(
            "resource_stage2_session.source_schema_manifest_sha256",
            &self.source_schema_manifest_sha256,
        )?;
        validate_sha256(
            "resource_stage2_session.output_schema_manifest_sha256",
            &self.output_schema_manifest_sha256,
        )?;
        if self.source.schema_manifest_sha256 != self.source_schema_manifest_sha256 {
            return Err(invalid(
                "resource_stage2_session.source_schema_manifest_sha256",
                "must match the frozen Stage 1 source",
            ));
        }
        if self
            .stage1_fact_context
            .resolved_classification
            .classification_id
            != self.classification_id
        {
            return Err(invalid(
                "resource_stage2_session.stage1_fact_context",
                "must match the frozen Stage 2 classification",
            ));
        }
        let mut node_ids = BTreeSet::new();
        for node in &self.nodes {
            node.validate()?;
            if !node_ids.insert(node.node_id.as_str()) {
                return Err(invalid(
                    "resource_stage2_session.nodes",
                    "must use unique node IDs",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceStage2NodeState {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_node_state.node_id", &self.node_id)?;
        if self.revision == 0 || (self.writer_run_id.is_some() && self.attempt_count == 0) {
            return Err(invalid(
                "resource_stage2_node_state",
                "contains an invalid revision or run attempt binding",
            ));
        }
        if let Some(run_id) = &self.writer_run_id {
            validate_identifier("resource_stage2_node_state.writer_run_id", run_id)?;
        }
        match self.status {
            ResourceStage2NodeStatus::Pending if self.finalized || self.writer_run_id.is_some() => {
                Err(invalid(
                    "resource_stage2_node_state",
                    "pending nodes cannot be finalized or retain a writer run",
                ))
            }
            ResourceStage2NodeStatus::Running if self.writer_run_id.is_none() => Err(invalid(
                "resource_stage2_node_state",
                "running nodes require an active run",
            )),
            ResourceStage2NodeStatus::Succeeded
                if !self.finalized || self.writer_run_id.is_none() =>
            {
                Err(invalid(
                    "resource_stage2_node_state",
                    "succeeded nodes require a run and must be finalized",
                ))
            }
            ResourceStage2NodeStatus::Skipped
                if !self.finalized || self.writer_run_id.is_some() =>
            {
                Err(invalid(
                    "resource_stage2_node_state",
                    "skipped nodes must be finalized without a writer run",
                ))
            }
            ResourceStage2NodeStatus::Failed if self.writer_run_id.is_none() => Err(invalid(
                "resource_stage2_node_state.writer_run_id",
                "failed nodes require the run that failed",
            )),
            _ => Ok(()),
        }
    }
}

impl ResourceStage2Stage1SourceRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_source.record_id", &self.record_id)?;
        validate_identifier("resource_stage2_source.stage_id", &self.stage_id)?;
        validate_sha256(
            "resource_stage2_source.schema_manifest_sha256",
            &self.schema_manifest_sha256,
        )?;
        if self.publication_revision == 0 || self.data_revision == 0 || self.index_revision == 0 {
            return Err(invalid(
                "resource_stage2_source",
                "contains invalid frozen revisions",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2Stage1FactContext {
    pub fn new(
        identity: Value,
        source_classification: ResourceStage2Stage1ClassificationFact,
        resolved_classification: ResourceStage2Stage1ClassificationFact,
        boundary: ResourceStage2Stage1BoundaryFact,
        facts: Vec<ResourceStage2Stage1Fact>,
    ) -> Result<Self, ContractValidationError> {
        let mut context = Self {
            schema_id: RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_VERSION,
            identity,
            source_classification,
            resolved_classification,
            boundary: Some(boundary),
            facts,
            context_sha256: String::new(),
        };
        validate_stage1_fact_context_payload(&context)?;
        context.context_sha256 = resource_stage2_stage1_fact_context_sha256(&context)?;
        context.validate()?;
        Ok(context)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stage1_fact_context_payload(self)?;
        validate_sha256(
            "resource_stage2_stage1_fact_context.context_sha256",
            &self.context_sha256,
        )?;
        if resource_stage2_stage1_fact_context_sha256(self)? != self.context_sha256 {
            return Err(invalid(
                "resource_stage2_stage1_fact_context.context_sha256",
                "does not match the frozen restricted facts",
            ));
        }
        Ok(())
    }
}

pub fn resource_stage2_stage1_fact_context_sha256(
    context: &ResourceStage2Stage1FactContext,
) -> Result<String, ContractValidationError> {
    #[derive(Serialize)]
    struct DigestPayload<'a> {
        schema_id: &'a str,
        schema_version: u16,
        identity: &'a Value,
        source_classification: &'a ResourceStage2Stage1ClassificationFact,
        resolved_classification: &'a ResourceStage2Stage1ClassificationFact,
        facts: &'a [ResourceStage2Stage1Fact],
    }

    #[derive(Serialize)]
    struct DigestPayloadV2<'a> {
        schema_id: &'a str,
        schema_version: u16,
        identity: &'a Value,
        source_classification: &'a ResourceStage2Stage1ClassificationFact,
        resolved_classification: &'a ResourceStage2Stage1ClassificationFact,
        boundary: &'a ResourceStage2Stage1BoundaryFact,
        facts: &'a [ResourceStage2Stage1Fact],
    }

    let value = match context.schema_version {
        RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_LEGACY_SCHEMA_VERSION => {
            if context.boundary.is_some() {
                return Err(invalid(
                    "resource_stage2_stage1_fact_context.boundary",
                    "must be absent from a legacy v1 context",
                ));
            }
            serde_json::to_value(DigestPayload {
                schema_id: &context.schema_id,
                schema_version: context.schema_version,
                identity: &context.identity,
                source_classification: &context.source_classification,
                resolved_classification: &context.resolved_classification,
                facts: &context.facts,
            })
        }
        RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_VERSION => {
            let boundary = context.boundary.as_ref().ok_or_else(|| {
                invalid(
                    "resource_stage2_stage1_fact_context.boundary",
                    "is required by a v2 context",
                )
            })?;
            serde_json::to_value(DigestPayloadV2 {
                schema_id: &context.schema_id,
                schema_version: context.schema_version,
                identity: &context.identity,
                source_classification: &context.source_classification,
                resolved_classification: &context.resolved_classification,
                boundary,
                facts: &context.facts,
            })
        }
        _ => {
            return Err(invalid(
                "resource_stage2_stage1_fact_context.schema_version",
                "is not a supported fact-context version",
            ));
        }
    }
    .map_err(|_| {
        invalid(
            "resource_stage2_stage1_fact_context",
            "must be serializable JSON",
        )
    })?;
    let canonical = canonicalize_json_value(&value);
    let bytes = serde_json::to_vec(&canonical).map_err(|_| {
        invalid(
            "resource_stage2_stage1_fact_context",
            "must be serializable JSON",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn validate_stage1_fact_context_payload(
    context: &ResourceStage2Stage1FactContext,
) -> Result<(), ContractValidationError> {
    if context.schema_id != RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_ID
        || !matches!(
            context.schema_version,
            RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_LEGACY_SCHEMA_VERSION
                | RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_VERSION
        )
        || !context.identity.is_object()
        || context.facts.len() > RESOURCE_STAGE2_MAX_STAGE1_FACTS
    {
        return Err(invalid(
            "resource_stage2_stage1_fact_context",
            "contains an invalid schema, identity, or fact count",
        ));
    }
    match context.schema_version {
        RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_LEGACY_SCHEMA_VERSION => {
            if context.boundary.is_some() {
                return Err(invalid(
                    "resource_stage2_stage1_fact_context.boundary",
                    "must be absent from a legacy v1 context",
                ));
            }
        }
        RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_VERSION => {
            let boundary = context.boundary.as_ref().ok_or_else(|| {
                invalid(
                    "resource_stage2_stage1_fact_context.boundary",
                    "is required by a v2 context",
                )
            })?;
            validate_stage1_fact_label(
                "resource_stage2_stage1_fact_context.boundary.mechanical_label",
                &boundary.mechanical_label,
            )?;
            if let Some(containing_group) = boundary.containing_group.as_deref() {
                validate_stage1_fact_label(
                    "resource_stage2_stage1_fact_context.boundary.containing_group",
                    containing_group,
                )?;
            }
        }
        _ => unreachable!("schema version was checked above"),
    }
    validate_identifier(
        "resource_stage2_stage1_fact_context.source_classification.classification_id",
        &context.source_classification.classification_id,
    )?;
    validate_stage1_fact_label(
        "resource_stage2_stage1_fact_context.source_classification.display_name",
        &context.source_classification.display_name,
    )?;
    if !context.source_classification.explanation.is_empty() {
        validate_stage1_fact_explanation(
            "resource_stage2_stage1_fact_context.source_classification.explanation",
            &context.source_classification.explanation,
        )?;
    }
    validate_identifier(
        "resource_stage2_stage1_fact_context.resolved_classification.classification_id",
        &context.resolved_classification.classification_id,
    )?;
    validate_stage1_fact_label(
        "resource_stage2_stage1_fact_context.resolved_classification.display_name",
        &context.resolved_classification.display_name,
    )?;
    if !context.resolved_classification.explanation.is_empty() {
        validate_stage1_fact_explanation(
            "resource_stage2_stage1_fact_context.resolved_classification.explanation",
            &context.resolved_classification.explanation,
        )?;
    }
    let mut nodes = 0usize;
    validate_restricted_stage1_value(&context.identity, 0, &mut nodes)?;
    let mut previous_field_id: Option<&str> = None;
    for fact in &context.facts {
        validate_identifier(
            "resource_stage2_stage1_fact_context.facts.field_id",
            &fact.field_id,
        )?;
        validate_stage1_fact_label(
            "resource_stage2_stage1_fact_context.facts.display_name",
            &fact.display_name,
        )?;
        if fact.values.is_empty()
            || fact.values.len() > RESOURCE_STAGE2_MAX_STAGE1_FACT_VALUES
            || previous_field_id.is_some_and(|previous| previous >= fact.field_id.as_str())
            || resource_stage2_stage1_fact_key_is_restricted(&fact.field_id)
        {
            return Err(invalid(
                "resource_stage2_stage1_fact_context.facts",
                "must contain ordered unique, bounded and non-sensitive facts",
            ));
        }
        previous_field_id = Some(&fact.field_id);
        for value in &fact.values {
            validate_restricted_stage1_value(value, 0, &mut nodes)?;
        }
    }
    if context
        .identity
        .as_object()
        .is_some_and(serde_json::Map::is_empty)
        && context.facts.is_empty()
    {
        return Err(invalid(
            "resource_stage2_stage1_fact_context",
            "must retain at least one identity or field fact",
        ));
    }
    let bytes = serde_json::to_vec(context).map_err(|_| {
        invalid(
            "resource_stage2_stage1_fact_context",
            "must be serializable JSON",
        )
    })?;
    if bytes.len() > RESOURCE_STAGE2_MAX_STAGE1_FACT_CONTEXT_BYTES {
        return Err(invalid(
            "resource_stage2_stage1_fact_context",
            "exceeds the restricted Stage 1 fact-context size limit",
        ));
    }
    Ok(())
}

fn validate_stage1_fact_label(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(invalid(field, "must be bounded non-control text"));
    }
    Ok(())
}

fn validate_stage1_fact_explanation(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > 2_048 || value.chars().any(char::is_control) {
        return Err(invalid(field, "must be bounded non-control text"));
    }
    Ok(())
}

fn validate_restricted_stage1_value(
    value: &Value,
    depth: usize,
    nodes: &mut usize,
) -> Result<(), ContractValidationError> {
    *nodes = nodes.saturating_add(1);
    if depth > 16 || *nodes > 4_096 {
        return Err(invalid(
            "resource_stage2_stage1_fact_context",
            "contains overly deep or complex JSON",
        ));
    }
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if resource_stage2_stage1_fact_key_is_restricted(key) {
                    return Err(invalid(
                        "resource_stage2_stage1_fact_context",
                        "contains a forbidden path, credential, or provenance key",
                    ));
                }
                validate_restricted_stage1_value(child, depth + 1, nodes)?;
            }
        }
        Value::Array(values) => {
            for child in values {
                validate_restricted_stage1_value(child, depth + 1, nodes)?;
            }
        }
        Value::String(value) if restricted_stage1_string(value) => {
            return Err(invalid(
                "resource_stage2_stage1_fact_context",
                "contains a forbidden path or credential-like value",
            ));
        }
        _ => {}
    }
    Ok(())
}

#[must_use]
pub fn resource_stage2_stage1_fact_key_is_restricted(value: &str) -> bool {
    let normalized = value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect::<String>();
    normalized.ends_with("path")
        || normalized.contains("credential")
        || normalized.contains("password")
        || normalized.contains("passwd")
        || normalized.contains("provenance")
        || normalized.contains("humandecisionref")
        || normalized.contains("sourcelocator")
        || normalized == "sourceref"
        || normalized == "sourcerefs"
        || normalized == "secret"
        || normalized.ends_with("secret")
        || normalized == "token"
        || normalized.ends_with("token")
        || normalized == "apikey"
        || normalized.ends_with("apikey")
        || normalized == "cookie"
        || normalized.ends_with("cookie")
        || normalized == "authorization"
        || normalized == "boundary"
}

/// Removes restricted keys and path/credential-like scalar values without
/// rewriting any retained fact. Security projections such as identity may use
/// this directly; published fact builders must compare the result and fail
/// closed instead of silently dropping part of an accepted fact.
#[must_use]
pub fn resource_stage2_sanitize_stage1_fact_value(value: &Value) -> Option<Value> {
    match value {
        Value::Object(map) => {
            let sanitized = map
                .iter()
                .filter(|(key, _)| !resource_stage2_stage1_fact_key_is_restricted(key))
                .filter_map(|(key, value)| {
                    resource_stage2_sanitize_stage1_fact_value(value)
                        .filter(|value| !restricted_stage1_value_is_empty(value))
                        .map(|value| (key.clone(), value))
                })
                .collect::<serde_json::Map<_, _>>();
            (!sanitized.is_empty()).then_some(Value::Object(sanitized))
        }
        Value::Array(values) => {
            let sanitized = values
                .iter()
                .filter_map(resource_stage2_sanitize_stage1_fact_value)
                .filter(|value| !restricted_stage1_value_is_empty(value))
                .collect::<Vec<_>>();
            (!sanitized.is_empty()).then_some(Value::Array(sanitized))
        }
        Value::Null => None,
        Value::String(value) if restricted_stage1_string(value) => None,
        _ => Some(value.clone()),
    }
}

fn restricted_stage1_value_is_empty(value: &Value) -> bool {
    matches!(value, Value::Null)
        || value.as_object().is_some_and(serde_json::Map::is_empty)
        || value.as_array().is_some_and(Vec::is_empty)
}

fn restricted_stage1_string(value: &str) -> bool {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let bytes = trimmed.as_bytes();
    let windows_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let credential_query = [
        "?token=",
        "&token=",
        "?api_key=",
        "&api_key=",
        "?apikey=",
        "&apikey=",
        "?password=",
        "&password=",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    let credential_assignment = [
        "token=",
        "token:",
        "api_key=",
        "api_key:",
        "apikey=",
        "apikey:",
        "password=",
        "password:",
        "passwd=",
        "passwd:",
        "secret=",
        "secret:",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    let url_has_userinfo = lower.split_once("://").is_some_and(|(_, rest)| {
        rest.split('/')
            .next()
            .is_some_and(|authority| authority.contains('@'))
    });
    trimmed.starts_with('/')
        || trimmed.starts_with("\\\\")
        || windows_absolute
        || lower.starts_with("file://")
        || lower.starts_with("bearer ")
        || lower.starts_with("basic ")
        || lower.contains("-----begin private key-----")
        || lower.contains("-----begin rsa private key-----")
        || credential_query
        || credential_assignment
        || url_has_userinfo
}

fn canonicalize_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            let mut canonical = serde_json::Map::new();
            for key in keys {
                canonical.insert(key.clone(), canonicalize_json_value(&map[key]));
            }
            Value::Object(canonical)
        }
        Value::Array(values) => Value::Array(values.iter().map(canonicalize_json_value).collect()),
        _ => value.clone(),
    }
}

impl ResourceStage2PendingField {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_pending_field.session_id", &self.session_id)?;
        validate_identifier("resource_stage2_pending_field.field_id", &self.field_id)?;
        self.field_contract.validate()?;
        if self.field_contract.field_id != self.field_id
            || self.candidate_values.len() > RESOURCE_STAGE2_MAX_VALUES_PER_FIELD
            || self.revision == 0
        {
            return Err(invalid(
                "resource_stage2_pending_field",
                "contains a mismatched field contract or invalid value count/revision",
            ));
        }
        match self.candidate_status {
            ResourceStage2CandidateStatus::Missing
                if !self.candidate_values.is_empty() || self.candidate_writer_run_id.is_some() =>
            {
                return Err(invalid(
                    "resource_stage2_pending_field.candidate",
                    "missing candidates cannot retain values or a writer run",
                ));
            }
            ResourceStage2CandidateStatus::Present
                if self.candidate_values.is_empty() || self.candidate_writer_run_id.is_none() =>
            {
                return Err(invalid(
                    "resource_stage2_pending_field.candidate",
                    "present candidates require values and a writer run",
                ));
            }
            ResourceStage2CandidateStatus::Unknown
            | ResourceStage2CandidateStatus::NotApplicable
                if !self.candidate_values.is_empty() || self.candidate_writer_run_id.is_none() =>
            {
                return Err(invalid(
                    "resource_stage2_pending_field.candidate",
                    "unknown or not-applicable candidates require a writer run and no values",
                ));
            }
            _ => {}
        }
        if (self.verification_status == ResourceStage2VerificationStatus::Pending)
            != self.verification_writer_run_id.is_none()
        {
            return Err(invalid(
                "resource_stage2_pending_field.verification",
                "pending verification has no writer; completed verification requires one",
            ));
        }
        for value in &self.candidate_values {
            validate_json("resource_stage2_pending_field.candidate_values", value)?;
        }
        if let Some(values) = &self.human_draft_values {
            if values.len() > RESOURCE_STAGE2_MAX_VALUES_PER_FIELD {
                return Err(invalid(
                    "resource_stage2_pending_field.human_draft_values",
                    "contains too many values",
                ));
            }
            for value in values {
                validate_json("resource_stage2_pending_field.human_draft_values", value)?;
            }
        }
        Ok(())
    }
}

fn validate_unique_classifications(
    definitions: &[ResourceIndexClassificationDefinition],
) -> Result<(), ContractValidationError> {
    let mut ids = BTreeSet::new();
    for definition in definitions {
        validate_identifier(
            "resource_stage2_classification.classification_id",
            &definition.classification_id,
        )?;
        if definition.display_name.trim().is_empty()
            || definition.explanation.trim().is_empty()
            || !ids.insert(definition.classification_id.as_str())
        {
            return Err(invalid(
                "resource_stage2_classification.definitions",
                "must use unique IDs and non-empty name/explanation",
            ));
        }
    }
    Ok(())
}

fn validate_node_kind(node: &ResourceStage2PipelineNode) -> Result<(), ContractValidationError> {
    let expected = match &node.config {
        ResourceStage2PipelineNodeConfig::FixedInput
        | ResourceStage2PipelineNodeConfig::InternalScript { .. } => {
            ResourceIndexPipelineNodeKind::Script
        }
        ResourceStage2PipelineNodeConfig::PromptStep { .. }
        | ResourceStage2PipelineNodeConfig::FinalVerification { .. } => {
            ResourceIndexPipelineNodeKind::Llm
        }
        ResourceStage2PipelineNodeConfig::PolicyGate { .. } => {
            ResourceIndexPipelineNodeKind::Policy
        }
        ResourceStage2PipelineNodeConfig::Completion => ResourceIndexPipelineNodeKind::Commit,
    };
    if node.kind != expected {
        return Err(invalid(
            "resource_stage2_pipeline_node.kind",
            "does not match the closed node config",
        ));
    }
    if let ResourceStage2PipelineNodeConfig::InternalScript {
        parameters,
        operation_version,
        operation_id,
    } = &node.config
    {
        validate_identifier("resource_stage2_pipeline_node.operation_id", operation_id)?;
        if *operation_version == 0 {
            return Err(invalid(
                "resource_stage2_pipeline_node.operation_version",
                "must be positive",
            ));
        }
        validate_json("resource_stage2_pipeline_node.parameters", parameters)?;
        if !parameters.is_object() {
            return Err(invalid(
                "resource_stage2_pipeline_node.parameters",
                "must be a JSON object",
            ));
        }
    }
    Ok(())
}

/// Typed desktop boundary for the Stage 2 settings snapshot. Stage 2 owns
/// processing pipelines only; classification definitions come from Stage 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2SettingsRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2ClassificationSource {
    Stage1SharedScheme,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2ClassificationWrite {
    Stage1SettingsOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2PipelineWrite {
    ReadOnly,
    PromptGoalsOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2SettingsCapabilities {
    pub classification_write: ResourceManagerStage2ClassificationWrite,
    pub pipeline_write: ResourceManagerStage2PipelineWrite,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2SettingsResult {
    pub classification_source: ResourceManagerStage2ClassificationSource,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub stage1_scheme_revision: u64,
    pub stage1_profile_id: String,
    pub stage1_classifications: Vec<ResourceIndexClassificationDefinition>,
    pub pipelines: ResourceStage2PipelineCatalogAggregate,
    pub all_fields: Vec<ResourceIndexPipelineFieldContract>,
    pub coverage_complete: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_review_count: u64,
    pub capabilities: ResourceManagerStage2SettingsCapabilities,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub loaded_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2AdditionalPromptSaveRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub additional_prompt: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2AdditionalPromptSaveResult {
    pub pipelines: ResourceStage2PipelineCatalogAggregate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2PromptSaveRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_generation: u64,
    pub pipeline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pipeline_version: u64,
    pub prompt_entry_id: String,
    pub task_template: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2PromptSaveResult {
    pub pipelines: ResourceStage2PipelineCatalogAggregate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2PackageSelection {
    pub entry_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    /// Empty selects the whole package. A non-empty sorted unique list only
    /// filters the package's internal execution plan; it never creates an
    /// independent item-level admission path.
    #[serde(default)]
    pub target_item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2StartRequest {
    pub selections: Vec<ResourceManagerStage2PackageSelection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2RuntimeOutcome {
    NoSession,
    Deferred,
    Waiting,
    Progressed,
    Submitted,
    ReadyForReview,
    Cancelled,
    Frozen,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2PackageRunState {
    Prepared,
    Running,
    Paused,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2StartResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub started_package_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub started_item_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_completed_item_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_stage1_required_item_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub skipped_unsupported_item_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2PackageRevisionRequest {
    pub package_run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2PackageControlResult {
    pub package_run_id: String,
    pub state: ResourceStage2PackageRunState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2SessionRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2SessionRevisionRequest {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2RetryRequest {
    pub session_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub node_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2SessionResult {
    pub outcome: ResourceManagerStage2RuntimeOutcome,
    pub session: Option<ResourceStage2Session>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewLoadRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub session_id: Option<u64>,
    pub entry_id: Option<String>,
    pub item_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2ReviewState {
    Pending,
    Publishing,
    Published,
    Returned,
    Rejected,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewRecord {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub review_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_id: u64,
    pub owner_id: String,
    pub state: ResourceManagerStage2ReviewState,
    pub pending: crate::ResourceStage2InformationReviewPending,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_revision: u64,
    pub draft: Option<crate::ResourceStage2InformationReviewDraft>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    pub publishing: Option<crate::ResourceStage2InformationPublishing>,
    pub receipt: Option<crate::ResourceStage2InformationPublicationReceipt>,
    pub closure: Option<crate::ResourceStage2ReviewClosureReceipt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewLoadResult {
    pub review: Option<ResourceManagerStage2ReviewRecord>,
    pub session: Option<ResourceStage2Session>,
}

/// Loads the complete actionable Stage 2 review sheet in one bounded request.
/// The sheet is owner-scoped by the authenticated command boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSheetLoadRequest {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSheetRow {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub entry_id: String,
    pub package_name: String,
    pub item_id: String,
    pub item_display_name: String,
    pub item_containing_group: Option<String>,
    pub review: Option<ResourceManagerStage2ReviewRecord>,
    pub session: Option<ResourceStage2Session>,
    /// Read-only projection of the canonical pending artifacts referenced by
    /// each field. URLs are not copied into the review draft.
    pub sources: Vec<ResourceManagerStage2ReviewSheetSource>,
    /// Row-local load or integrity failures. They are rendered in the normal
    /// system cell and therefore participate in the same red-cell rule.
    pub system_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSheetSource {
    pub field_id: String,
    pub source_ref: String,
    pub url: Option<String>,
    pub title: Option<String>,
    /// Present when the referenced artifact is absent, malformed, or is not a
    /// URL source artifact. The owning field must render this as red.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSheetLoadResult {
    pub rows: Vec<ResourceManagerStage2ReviewSheetRow>,
    /// True means the safety bound was reached. The UI must render this as a
    /// red system condition rather than pretending the visible subset is all.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewCellSaveRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_id: u64,
    pub field_id: String,
    pub decision: crate::ResourceStage2InformationReviewFieldDecision,
    /// Authoritative source URLs for a replacement decision. The host stores
    /// them in the existing pending-artifact table and writes only their new
    /// canonical refs into the typed draft.
    #[serde(default)]
    pub replacement_sources: Vec<ResourceManagerStage2ReviewSourceInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSourceInput {
    pub url: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewCellSaveResult {
    pub review: ResourceManagerStage2ReviewRecord,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSheetApproveRequest {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceManagerStage2ReviewApprovalStatus {
    Published,
    Failed,
    NotAttempted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewApprovalRowResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub session_id: u64,
    pub item_id: String,
    pub status: ResourceManagerStage2ReviewApprovalStatus,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2ReviewSheetApproveResult {
    pub rows: Vec<ResourceManagerStage2ReviewApprovalRowResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2DetailRequest {
    pub entry_id: String,
    pub item_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceManagerStage2DetailResult {
    pub stage2_sections: Vec<crate::ResourceIndexViewSection>,
}

impl ResourceManagerStage2StartRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.selections.is_empty()
            || self.selections.len() > RESOURCE_STAGE2_MAX_START_SELECTIONS
            || self
                .selections
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(invalid(
                "resource_manager_stage2_start.selections",
                "must be a bounded entry-sorted package selection",
            ));
        }
        for selection in &self.selections {
            selection.validate()?;
        }
        Ok(())
    }
}

impl ResourceManagerStage2PromptSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.expected_generation == 0 || self.pipeline_version == 0 {
            return Err(invalid(
                "resource_manager_stage2_prompt_save",
                "expected generation and pipeline version must be positive",
            ));
        }
        validate_identifier(
            "resource_manager_stage2_prompt_save.pipeline_id",
            &self.pipeline_id,
        )?;
        validate_identifier(
            "resource_manager_stage2_prompt_save.prompt_entry_id",
            &self.prompt_entry_id,
        )?;
        let task_template = self.task_template.trim();
        if task_template.is_empty()
            || task_template.len() > RESOURCE_STAGE2_MAX_PROMPT_TASK_BYTES
            || task_template.chars().any(|value| value == '\0')
        {
            return Err(invalid(
                "resource_manager_stage2_prompt_save.task_template",
                "must be non-empty and within the Stage 2 task prompt limit",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerStage2PackageSelection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_manager_stage2_start.selection.entry_id",
            &self.entry_id,
        )?;
        if self.expected_revision == 0
            || self.target_item_ids.len() > RESOURCE_STAGE2_MAX_START_ITEM_TARGETS
            || self
                .target_item_ids
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(invalid(
                "resource_manager_stage2_start.selection",
                "must fence a positive package revision and sorted unique item targets",
            ));
        }
        for item_id in &self.target_item_ids {
            validate_identifier(
                "resource_manager_stage2_start.selection.target_item_id",
                item_id,
            )?;
        }
        Ok(())
    }
}

impl ResourceManagerStage2SessionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stage2_session_id(
            "resource_manager_stage2_session.session_id",
            &self.session_id,
        )
    }
}

impl ResourceManagerStage2SessionRevisionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stage2_session_id(
            "resource_manager_stage2_session.session_id",
            &self.session_id,
        )?;
        if self.expected_revision == 0 {
            return Err(invalid(
                "resource_manager_stage2_session.expected_revision",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerStage2PackageRevisionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stage2_session_id(
            "resource_manager_stage2_package.package_run_id",
            &self.package_run_id,
        )?;
        if self.expected_revision == 0 {
            return Err(invalid(
                "resource_manager_stage2_package.expected_revision",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl ResourceManagerStage2RetryRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stage2_session_id("resource_manager_stage2_retry.session_id", &self.session_id)?;
        if self.expected_revision == 0 {
            return Err(invalid(
                "resource_manager_stage2_retry.expected_revision",
                "must be positive",
            ));
        }
        validate_identifier("resource_manager_stage2_retry.node_id", &self.node_id)
    }
}

impl ResourceManagerStage2ReviewLoadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match (&self.session_id, &self.entry_id, &self.item_id) {
            (Some(session_id), None, None) if *session_id > 0 => Ok(()),
            (None, Some(entry_id), Some(item_id)) => {
                validate_identifier("resource_manager_stage2_review.entry_id", entry_id)?;
                validate_identifier("resource_manager_stage2_review.item_id", item_id)
            }
            _ => Err(invalid(
                "resource_manager_stage2_review",
                "requires either one positive session ID or an entry/item pair",
            )),
        }
    }
}

impl ResourceManagerStage2ReviewCellSaveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        let is_replacement =
            self.decision.decision == crate::ResourceStage2ReviewDecisionKind::Replace;
        if self.session_id == 0
            || self.field_id != self.decision.field_id
            || !self.decision.replacement_source_refs.is_empty()
            || (!is_replacement && !self.replacement_sources.is_empty())
            || self.replacement_sources.len() > 64
        {
            return Err(invalid(
                "resource_manager_stage2_review_cell_save",
                "requires one matching decision and bounded host-managed replacement sources",
            ));
        }
        validate_identifier(
            "resource_manager_stage2_review_cell_save.field_id",
            &self.field_id,
        )?;
        let probe = crate::ResourceStage2InformationReviewDraft {
            pending_id: "pending-probe".to_owned(),
            expected_pending_revision: 1,
            draft_revision: 1,
            classification_id: "classification-probe".to_owned(),
            classification_explanation: "validation probe".to_owned(),
            field_decisions: vec![self.decision.clone()],
        };
        probe.validate()?;
        let mut urls = BTreeSet::new();
        for source in &self.replacement_sources {
            let url = source.url.trim();
            if !resource_stage2_review_source_url_is_valid(url)
                || !urls.insert(url)
                || source.title.as_deref().is_some_and(|title| {
                    title.trim().is_empty()
                        || title.trim() != title
                        || title.len() > 512
                        || title.chars().any(char::is_control)
                })
            {
                return Err(invalid(
                    "resource_manager_stage2_review_cell_save.replacement_sources",
                    "must contain unique bounded HTTP or HTTPS sources",
                ));
            }
        }
        Ok(())
    }
}

#[must_use]
pub fn resource_stage2_review_source_url_is_valid(value: &str) -> bool {
    if value.trim() != value || value.len() > 4_096 || value.chars().any(char::is_whitespace) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|host| !host.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

impl ResourceManagerStage2DetailRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_manager_stage2_detail.entry_id", &self.entry_id)?;
        validate_identifier("resource_manager_stage2_detail.item_id", &self.item_id)
    }
}

fn validate_stage2_session_id(
    field: &'static str,
    session_id: &str,
) -> Result<(), ContractValidationError> {
    let canonical = session_id
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0)
        .is_some_and(|value| value.to_string() == session_id);
    if !canonical {
        return Err(invalid(field, "must be a canonical positive numeric ID"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage2_review_source_requires_a_real_public_web_host_shape() {
        assert!(resource_stage2_review_source_url_is_valid(
            "https://example.com/article?id=1"
        ));
        assert!(!resource_stage2_review_source_url_is_valid("https://"));
        assert!(!resource_stage2_review_source_url_is_valid("https://?id=1"));
        assert!(!resource_stage2_review_source_url_is_valid(
            "https://user:secret@example.com/article"
        ));
    }

    #[test]
    fn stage2_start_selection_distinguishes_package_and_explicit_items() {
        let request = ResourceManagerStage2StartRequest {
            selections: vec![
                ResourceManagerStage2PackageSelection {
                    entry_id: "entry-a".to_owned(),
                    expected_revision: 2,
                    target_item_ids: Vec::new(),
                },
                ResourceManagerStage2PackageSelection {
                    entry_id: "entry-b".to_owned(),
                    expected_revision: 3,
                    target_item_ids: vec!["item-a".to_owned(), "item-b".to_owned()],
                },
            ],
        };
        assert!(request.validate().is_ok());

        let mut duplicate_item = request.clone();
        duplicate_item.selections[1]
            .target_item_ids
            .push("item-b".to_owned());
        assert!(duplicate_item.validate().is_err());

        let mut duplicate_package = request;
        duplicate_package.selections[1].entry_id = "entry-a".to_owned();
        assert!(duplicate_package.validate().is_err());
    }

    #[test]
    fn stage2_prompt_save_requires_one_bounded_task_body_and_generation_fence() {
        let request = ResourceManagerStage2PromptSaveRequest {
            expected_generation: 4,
            pipeline_id: "stage2.pipeline.text".to_owned(),
            pipeline_version: 4,
            prompt_entry_id: "stage2.prompt.text.tags".to_owned(),
            task_template: "填写本节点字段并复查。".to_owned(),
        };
        assert!(request.validate().is_ok());

        let mut empty = request.clone();
        empty.task_template = " \n\t ".to_owned();
        assert!(empty.validate().is_err());

        let mut oversized = request.clone();
        oversized.task_template = "a".repeat(RESOURCE_STAGE2_MAX_PROMPT_TASK_BYTES + 1);
        assert!(oversized.validate().is_err());

        let mut stale = request;
        stale.expected_generation = 0;
        assert!(stale.validate().is_err());
    }

    fn stage1_boundary() -> ResourceStage2Stage1BoundaryFact {
        ResourceStage2Stage1BoundaryFact {
            target_kind: ResourceStage1PendingResourceTargetKind::Item,
            mechanical_label: "fixture.txt".to_owned(),
            relation: ResourceStage1PendingResourceRelation::Standalone,
            containing_group: None,
        }
    }

    #[test]
    fn node_kind_is_closed_by_config() {
        let node = ResourceStage2PipelineNode {
            node_id: "prompt-1".to_owned(),
            kind: ResourceIndexPipelineNodeKind::Script,
            title: "Prompt".to_owned(),
            description: String::new(),
            config: ResourceStage2PipelineNodeConfig::PromptStep {
                prompt_entry_id: "prompt-entry-1".to_owned(),
            },
            input_ports: Vec::new(),
            output_ports: Vec::new(),
            output_field_ids: Vec::new(),
            required_features: Vec::new(),
            position: ResourceStage2CanvasPosition { x: 0.0, y: 0.0 },
            note: String::new(),
        };
        assert_eq!(
            validate_node_kind(&node)
                .expect_err("kind mismatch must fail")
                .field(),
            "resource_stage2_pipeline_node.kind"
        );
    }

    #[test]
    fn ordinary_ids_are_not_hash_constrained() {
        assert!(validate_identifier("id", "1234").is_ok());
        assert!(validate_identifier("id", "pipeline-7").is_ok());
    }

    #[test]
    fn pending_retry_keeps_attempt_count_without_writer() {
        let state = ResourceStage2NodeState {
            node_id: "node-1".to_owned(),
            status: ResourceStage2NodeStatus::Pending,
            finalized: false,
            writer_run_id: None,
            attempt_count: 2,
            error_code: None,
            revision: 3,
        };
        assert!(state.validate().is_ok());
    }

    #[test]
    fn bound_run_requires_positive_attempt_count() {
        let state = ResourceStage2NodeState {
            node_id: "node-1".to_owned(),
            status: ResourceStage2NodeStatus::Running,
            finalized: false,
            writer_run_id: Some("run-1".to_owned()),
            attempt_count: 0,
            error_code: None,
            revision: 1,
        };
        assert_eq!(
            state
                .validate()
                .expect_err("zero attempt must fail")
                .field(),
            "resource_stage2_node_state"
        );
    }

    #[test]
    fn running_node_may_hold_a_persisted_tool_finalize_fence() {
        let state = ResourceStage2NodeState {
            node_id: "node-1".to_owned(),
            status: ResourceStage2NodeStatus::Running,
            finalized: true,
            writer_run_id: Some("run-1".to_owned()),
            attempt_count: 1,
            error_code: None,
            revision: 2,
        };
        assert!(state.validate().is_ok());
    }

    #[test]
    fn stage1_fact_context_is_digest_bound_and_rejects_sensitive_material() {
        let context = ResourceStage2Stage1FactContext::new(
            serde_json::json!({"title": "The Republic", "creator": "Plato"}),
            ResourceStage2Stage1ClassificationFact {
                classification_id: "resource.document".to_owned(),
                display_name: "Document".to_owned(),
                explanation: "Published document classification".to_owned(),
            },
            ResourceStage2Stage1ClassificationFact {
                classification_id: "resource.text".to_owned(),
                display_name: "Text".to_owned(),
                explanation: "Resolved text classification".to_owned(),
            },
            stage1_boundary(),
            vec![ResourceStage2Stage1Fact {
                field_id: "language".to_owned(),
                display_name: "Language".to_owned(),
                values: vec![serde_json::json!("English")],
            }],
        )
        .expect("restricted facts");
        assert!(context.validate().is_ok());

        let mut tampered = context.clone();
        tampered.facts[0].values = vec![serde_json::json!("Greek")];
        assert_eq!(
            tampered
                .validate()
                .expect_err("digest must bind every prompt fact")
                .field(),
            "resource_stage2_stage1_fact_context.context_sha256"
        );

        let mut boundary_tampered = context.clone();
        boundary_tampered
            .boundary
            .as_mut()
            .expect("v2 boundary")
            .mechanical_label = "different.txt".to_owned();
        assert_eq!(
            boundary_tampered
                .validate()
                .expect_err("digest must bind the mechanical boundary")
                .field(),
            "resource_stage2_stage1_fact_context.context_sha256"
        );

        assert!(
            ResourceStage2Stage1FactContext::new(
                serde_json::json!({"absolute_path": "C:\\private\\book.txt"}),
                context.source_classification.clone(),
                context.resolved_classification.clone(),
                stage1_boundary(),
                Vec::new(),
            )
            .is_err(),
            "paths and path keys are never legal frozen prompt facts"
        );
        assert!(
            ResourceStage2Stage1FactContext::new(
                serde_json::json!({"title": "Book"}),
                context.source_classification,
                context.resolved_classification,
                stage1_boundary(),
                vec![ResourceStage2Stage1Fact {
                    field_id: "access_token".to_owned(),
                    display_name: "Token".to_owned(),
                    values: vec![serde_json::json!("secret-value")],
                }],
            )
            .is_err(),
            "credential-shaped fields are forbidden even when manually constructed"
        );
    }

    #[test]
    fn stage1_fact_context_digest_is_stable_across_object_key_order() {
        let classification = ResourceStage2Stage1ClassificationFact {
            classification_id: "text".to_owned(),
            display_name: "Text".to_owned(),
            explanation: "Text resource".to_owned(),
        };
        let left = ResourceStage2Stage1FactContext::new(
            serde_json::from_str(r#"{"title":"Book","creator":"Author"}"#).expect("json"),
            classification.clone(),
            classification.clone(),
            stage1_boundary(),
            Vec::new(),
        )
        .expect("left");
        let right = ResourceStage2Stage1FactContext::new(
            serde_json::from_str(r#"{"creator":"Author","title":"Book"}"#).expect("json"),
            classification.clone(),
            classification,
            stage1_boundary(),
            Vec::new(),
        )
        .expect("right");
        assert_eq!(left.context_sha256, right.context_sha256);
    }

    #[test]
    fn legacy_v1_fact_context_keeps_its_original_digest_shape_and_remains_readable() {
        let classification = ResourceStage2Stage1ClassificationFact {
            classification_id: "resource.document".to_owned(),
            display_name: "Document".to_owned(),
            explanation: String::new(),
        };
        let mut legacy = ResourceStage2Stage1FactContext {
            schema_id: RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_LEGACY_SCHEMA_VERSION,
            identity: serde_json::json!({"title": "Legacy title"}),
            source_classification: classification.clone(),
            resolved_classification: classification,
            boundary: None,
            facts: vec![ResourceStage2Stage1Fact {
                field_id: "language".to_owned(),
                display_name: "Language".to_owned(),
                values: vec![serde_json::json!("Chinese")],
            }],
            context_sha256: String::new(),
        };
        legacy.context_sha256 =
            resource_stage2_stage1_fact_context_sha256(&legacy).expect("legacy digest");
        let encoded = serde_json::to_value(&legacy).expect("legacy JSON");
        assert!(encoded.get("boundary").is_none());
        let decoded: ResourceStage2Stage1FactContext =
            serde_json::from_value(encoded).expect("legacy context still deserializes");
        decoded.validate().expect("legacy context still validates");
        assert_eq!(
            decoded.schema_version,
            RESOURCE_STAGE2_STAGE1_FACT_CONTEXT_LEGACY_SCHEMA_VERSION
        );
    }
}
