use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::resource_manager::RESOURCE_MANAGER_MAX_PIPELINE_FIELDS;
use crate::{ContractValidationError, ResourceIndexModelBindingIntent};

pub const RESOURCE_INDEX_PIPELINE_SCHEMA_VERSION: u16 = 2;
pub const RESOURCE_INDEX_PIPELINE_COMPILER_VERSION: u16 = 1;
pub const RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS: u64 = 20 * 60;
pub const RESOURCE_STAGE1_TASK_TIMEOUT_MIN_SECONDS: u64 = 60;
pub const RESOURCE_STAGE1_TASK_TIMEOUT_MAX_SECONDS: u64 = 24 * 60 * 60;

const fn default_resource_stage1_task_timeout_seconds() -> u64 {
    RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS
}
pub const RESOURCE_INDEX_PIPELINE_PROFILE_QUICK: &str = "quick";
pub const RESOURCE_INDEX_PIPELINE_PROFILE_STUDY: &str = "study";
pub const RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH: &str = "research";
pub const RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID: &str = "read_folder_snapshot";
pub const RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID: &str = "commit_index_package";
pub const RESOURCE_INDEX_PIPELINE_ENTRY_OPERATION: &str = "resource.index.read_folder_snapshot";
pub const RESOURCE_INDEX_PIPELINE_TERMINAL_OPERATION: &str = "resource.index.commit_index_package";
pub const RESOURCE_INDEX_PIPELINE_MAX_PIPELINES: usize = 32;
pub const RESOURCE_INDEX_PIPELINE_MAX_NODES: usize = 64;
pub const RESOURCE_INDEX_PIPELINE_MAX_EDGES: usize = 256;
pub const RESOURCE_INDEX_PIPELINE_MAX_PORTS_PER_NODE: usize = 16;
pub const RESOURCE_INDEX_PIPELINE_MAX_FIELDS_PER_NODE: usize = 64;
pub const RESOURCE_INDEX_PIPELINE_MAX_QUALITY_RULES_PER_FIELD: usize = 16;
pub const RESOURCE_INDEX_PIPELINE_MAX_FIELD_VALUES: u16 = 64;
pub const RESOURCE_INDEX_PIPELINE_MAX_JSON_OBJECT_PROPERTIES: usize = 64;
/// One batch persists at most this many paid LLM work receipts. Two slots are
/// permanently reserved for the root classifier and package aggregator.
pub const RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK: usize = 32;
pub const RESOURCE_INDEX_PIPELINE_REQUIRED_ROOT_LLM_WORK: usize = 2;
pub const RESOURCE_INDEX_PIPELINE_MAX_ITEM_LLM_WORK: usize =
    RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK - RESOURCE_INDEX_PIPELINE_REQUIRED_ROOT_LLM_WORK;
pub const RESOURCE_INDEX_PIPELINE_FIELD_OUTPUT_MAX_BYTES: usize = 262_144;
pub const RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS: u32 = 8_192;
pub const RESOURCE_INDEX_MIN_MAX_OUTPUT_TOKENS: u32 = 256;
pub const RESOURCE_INDEX_MAX_MAX_OUTPUT_TOKENS: u32 = 1_048_576;
pub const RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID: &str =
    "yichen.resource_index.pipeline_checkpoint";
pub const RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION: u16 = 1;
/// This is a serialization ceiling, not a preallocated buffer. One output-sized
/// budget retains each validated node response, a second covers the bounded
/// evidence projection, and one MiB covers routes, work, classification, and
/// JSON envelope overhead. Provider and final-document limits stay unchanged.
pub const RESOURCE_INDEX_PIPELINE_CHECKPOINT_FIXED_OVERHEAD_MAX_BYTES: usize = 1_048_576;
pub const RESOURCE_INDEX_PIPELINE_CHECKPOINT_MAX_BYTES: usize =
    RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK * RESOURCE_INDEX_PIPELINE_FIELD_OUTPUT_MAX_BYTES * 2
        + RESOURCE_INDEX_PIPELINE_CHECKPOINT_FIXED_OVERHEAD_MAX_BYTES;
pub const RESOURCE_INDEX_PIPELINE_MAX_REGISTRY_DIAGNOSTICS: usize =
    RESOURCE_INDEX_PIPELINE_MAX_PIPELINES * 4 + 1;
pub const RESOURCE_INDEX_MAX_CLASSIFICATION_DEFINITIONS: usize = 128;
const RESOURCE_INDEX_PIPELINE_REGISTRY_DIAGNOSTIC_FILE_NAME_MAX_BYTES: usize = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineCategory {
    DocumentText,
    ImageCollection,
    AudioMusic,
    VideoAv,
    SoftwareGame,
    MixedCollection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineRole {
    PublishedRoot,
    ResourceItem,
    Enrichment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineNodeKind {
    Script,
    Llm,
    Policy,
    Commit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineDataKind {
    ResourceRootReference,
    FolderSnapshot,
    ResourceItemCandidates,
    ResolvedResourceItems,
    ResourceItemTechnicalFacts,
    ResourceItemEvidence,
    ResourceItemSemanticIndex,
    ResourcePackageSemanticIndex,
    ValidatedIndexDocument,
    IndexCommitReceipt,
    /// Published Stage 1 input for a future knowledge pipeline.
    PublishedFactSnapshot,
    /// Published Stage 2 semantic/classification input for a future knowledge pipeline.
    PublishedClassificationIndex,
    /// Published YCR artifact references; never an inline long-form body.
    PublishedArtifactReferences,
    /// Future Stage 3 output interface. No knowledge execution is implied.
    KnowledgeIndex,
    /// Terminal Stage 3 receipt interface.
    KnowledgeStageReceipt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineFieldValueType {
    Text,
    LongText,
    Integer,
    Decimal,
    Boolean,
    Url,
    Date,
    JsonObject,
}

impl ResourceIndexPipelineFieldValueType {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::LongText => "long_text",
            Self::Integer => "integer",
            Self::Decimal => "decimal",
            Self::Boolean => "boolean",
            Self::Url => "url",
            Self::Date => "date",
            Self::JsonObject => "json_object",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineFieldCardinality {
    Single,
    Multiple,
}

impl ResourceIndexPipelineFieldCardinality {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::Multiple => "multiple",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineFieldScope {
    ResourcePackage,
    ResourceItem,
    Relationship,
}

impl ResourceIndexPipelineFieldScope {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ResourcePackage => "resource_package",
            Self::ResourceItem => "resource_item",
            Self::Relationship => "relationship",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineFieldProducer {
    Script,
    Llm,
    Policy,
}

impl ResourceIndexPipelineFieldProducer {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Script => "script",
            Self::Llm => "llm",
            Self::Policy => "policy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineUnknownPolicy {
    Forbidden,
    Allowed,
    RequiredWhenUnverified,
}

impl ResourceIndexPipelineUnknownPolicy {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::Allowed => "allowed",
            Self::RequiredWhenUnverified => "required_when_unverified",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineEvidenceRequirement {
    None,
    Optional,
    Required,
}

/// Controls how one accepted field is represented by the formal search index.
///
/// `Searchable` is the historical behavior and is deliberately omitted from
/// serialized catalogs. That keeps pre-existing catalog and manifest digests
/// stable after this additive contract is introduced.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPipelineFieldIndexProjection {
    #[default]
    Searchable,
    ReferenceOnly,
}

impl ResourceIndexPipelineFieldIndexProjection {
    #[must_use]
    pub const fn is_searchable(&self) -> bool {
        matches!(self, Self::Searchable)
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Searchable => "searchable",
            Self::ReferenceOnly => "reference_only",
        }
    }
}

impl ResourceIndexPipelineEvidenceRequirement {
    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Optional => "optional",
            Self::Required => "required",
        }
    }
}

/// Declarative schema for one property inside a JSON-object field value.
///
/// Properties deliberately reuse the pipeline's atomic value vocabulary but
/// cannot recursively contain another JSON object. A `multiple` property is
/// represented by one JSON array; a `single` property is represented directly.
/// `minimum_values > 0` makes the property required.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineJsonObjectPropertyContract {
    pub property_id: String,
    pub display_name: String,
    pub explanation: String,
    pub filling_requirement: String,
    pub value_type: ResourceIndexPipelineFieldValueType,
    pub cardinality: ResourceIndexPipelineFieldCardinality,
    pub minimum_values: u16,
    pub maximum_values: u16,
}

/// Bounded, user-extensible shape contract for one JSON-object field value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineJsonObjectContract {
    pub allow_additional_properties: bool,
    pub properties: Vec<ResourceIndexPipelineJsonObjectPropertyContract>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineFieldContract {
    pub field_id: String,
    pub display_name: String,
    pub explanation: String,
    pub filling_requirement: String,
    pub value_type: ResourceIndexPipelineFieldValueType,
    pub cardinality: ResourceIndexPipelineFieldCardinality,
    pub minimum_values: u16,
    pub maximum_values: u16,
    #[serde(default)]
    pub json_object_contract: Option<ResourceIndexPipelineJsonObjectContract>,
    pub scope: ResourceIndexPipelineFieldScope,
    pub producer: ResourceIndexPipelineFieldProducer,
    pub unknown_policy: ResourceIndexPipelineUnknownPolicy,
    pub evidence_requirement: ResourceIndexPipelineEvidenceRequirement,
    #[serde(
        default,
        skip_serializing_if = "ResourceIndexPipelineFieldIndexProjection::is_searchable"
    )]
    pub index_projection: ResourceIndexPipelineFieldIndexProjection,
    pub quality_rules: Vec<String>,
    pub activation_profiles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineApplicability {
    pub classification_id: String,
    pub display_name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexClassificationDefinition {
    pub classification_id: String,
    pub display_name: String,
    pub explanation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineProfile {
    pub profile_id: String,
    pub display_name: String,
    pub description: String,
    pub audience_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelinePort {
    pub port_id: String,
    pub data_kind: ResourceIndexPipelineDataKind,
    pub allow_multiple: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineNode {
    pub node_id: String,
    pub kind: ResourceIndexPipelineNodeKind,
    pub title: String,
    pub description: String,
    pub operation: String,
    pub input_ports: Vec<ResourceIndexPipelinePort>,
    pub output_ports: Vec<ResourceIndexPipelinePort>,
    pub execution_binding: Option<ResourceIndexModelBindingIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    pub capability_hints: Vec<String>,
    pub activation_profiles: Vec<String>,
    pub field_contracts: Vec<ResourceIndexPipelineFieldContract>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineEdge {
    pub from_node: String,
    pub from_port: String,
    pub to_node: String,
    pub to_port: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineDefinition {
    pub schema_version: u16,
    pub package_id: String,
    pub package_version: u16,
    pub pipeline_version: u16,
    pub pipeline_id: String,
    pub role: ResourceIndexPipelineRole,
    /// Legacy catalog/display projection only. Dispatch and extensibility use
    /// `applicability.classification_id`; this enum must never select a plan.
    pub category: ResourceIndexPipelineCategory,
    pub applicability: ResourceIndexPipelineApplicability,
    pub default_profile_id: String,
    pub profiles: Vec<ResourceIndexPipelineProfile>,
    pub display_name: String,
    pub description: String,
    pub entry_node_id: String,
    pub terminal_node_id: String,
    pub nodes: Vec<ResourceIndexPipelineNode>,
    pub edges: Vec<ResourceIndexPipelineEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineCompiledField {
    pub field: ResourceIndexPipelineFieldContract,
    pub prompt_projection: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineCompiledStep {
    pub ordinal: u16,
    pub node_id: String,
    pub kind: ResourceIndexPipelineNodeKind,
    pub title: String,
    pub description: String,
    pub operation: String,
    pub dependency_node_ids: Vec<String>,
    pub incoming_edges: Vec<ResourceIndexPipelineEdge>,
    pub input_ports: Vec<ResourceIndexPipelinePort>,
    pub output_ports: Vec<ResourceIndexPipelinePort>,
    pub execution_binding: Option<ResourceIndexModelBindingIntent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    pub capability_hints: Vec<String>,
    pub fields: Vec<ResourceIndexPipelineCompiledField>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineCompiledPlan {
    pub compiler_version: u16,
    pub plan_hash: String,
    pub package_id: String,
    pub package_version: u16,
    pub pipeline_id: String,
    pub pipeline_version: u16,
    /// Frozen user-facing name. Empty is accepted only for historical
    /// snapshots written before this projection was added.
    #[serde(default)]
    pub display_name: String,
    pub role: ResourceIndexPipelineRole,
    pub classification_id: String,
    /// Frozen `applicability.description`. Empty is accepted only when reading
    /// historical snapshots written before this projection was added.
    #[serde(default)]
    pub classification_description: String,
    pub profile_id: String,
    pub entry_node_id: String,
    pub terminal_node_id: String,
    pub steps: Vec<ResourceIndexPipelineCompiledStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineRegistryDiagnostic {
    pub file_name: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineCatalog {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub pipelines: Vec<ResourceIndexPipelineDefinition>,
    pub compiled_plans: Vec<ResourceIndexPipelineCompiledPlan>,
    #[serde(default)]
    pub registry_diagnostics: Vec<ResourceIndexPipelineRegistryDiagnostic>,
}

/// Immutable pipeline truth stored with one accepted Resource index batch.
/// It intentionally contains executable plans rather than registry pointers so
/// a restart or later catalog update cannot reinterpret work already accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineBatchSnapshot {
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_generation: u64,
    pub profile_id: String,
    /// Resource-manager-owned watchdog for one complete Stage 1 run. This is
    /// never forwarded to the Workbench as an agent or provider timeout.
    #[serde(default = "default_resource_stage1_task_timeout_seconds")]
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub stage1_task_timeout_seconds: u64,
    /// Classification truth frozen when the batch is accepted. Empty means a
    /// historical snapshot whose options must be projected from `item_plans`.
    #[serde(default)]
    pub classification_definitions: Vec<ResourceIndexClassificationDefinition>,
    pub root_plan: ResourceIndexPipelineCompiledPlan,
    pub item_plans: Vec<ResourceIndexPipelineCompiledPlan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPipelineCatalogRequest {}

impl ResourceIndexPipelineJsonObjectPropertyContract {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("json_object_property.property_id", &self.property_id)?;
        validate_text("json_object_property.display_name", &self.display_name, 128)?;
        validate_text("json_object_property.explanation", &self.explanation, 2_048)?;
        validate_text(
            "json_object_property.filling_requirement",
            &self.filling_requirement,
            4_096,
        )?;
        if self.value_type == ResourceIndexPipelineFieldValueType::JsonObject {
            return Err(invalid(
                "json_object_property.value_type",
                "must use a non-object atomic value type",
            ));
        }
        if self.maximum_values == 0
            || self.minimum_values > self.maximum_values
            || self.maximum_values > RESOURCE_INDEX_PIPELINE_MAX_FIELD_VALUES
            || (self.cardinality == ResourceIndexPipelineFieldCardinality::Single
                && self.maximum_values != 1)
        {
            return Err(invalid(
                "json_object_property.cardinality",
                "must use one bounded and internally consistent value range",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexPipelineJsonObjectContract {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.properties.is_empty()
            || self.properties.len() > RESOURCE_INDEX_PIPELINE_MAX_JSON_OBJECT_PROPERTIES
        {
            return Err(invalid(
                "json_object_contract.properties",
                "must define a bounded non-empty property set",
            ));
        }
        let mut property_ids = BTreeSet::new();
        let mut has_required_property = false;
        for property in &self.properties {
            property.validate()?;
            if !property_ids.insert(property.property_id.as_str()) {
                return Err(invalid(
                    "json_object_contract.properties",
                    "must use unique property IDs",
                ));
            }
            has_required_property |= property.minimum_values > 0;
        }
        if !has_required_property {
            return Err(invalid(
                "json_object_contract.properties",
                "must require at least one declared property",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexPipelineFieldContract {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("field_id", &self.field_id)?;
        validate_text("field.display_name", &self.display_name, 128)?;
        validate_text("field.explanation", &self.explanation, 2_048)?;
        validate_text(
            "field.filling_requirement",
            &self.filling_requirement,
            4_096,
        )?;
        if self.maximum_values == 0
            || self.minimum_values > self.maximum_values
            || self.maximum_values > RESOURCE_INDEX_PIPELINE_MAX_FIELD_VALUES
            || (self.cardinality == ResourceIndexPipelineFieldCardinality::Single
                && self.maximum_values != 1)
            || (self.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden
                && self.minimum_values == 0)
        {
            return Err(invalid(
                "field.cardinality",
                "must use one bounded and internally consistent value range",
            ));
        }
        match (self.value_type, &self.json_object_contract) {
            (ResourceIndexPipelineFieldValueType::JsonObject, Some(contract)) => {
                contract.validate()?;
            }
            (ResourceIndexPipelineFieldValueType::JsonObject, None) => {
                return Err(invalid(
                    "field.json_object_contract",
                    "must define a shape for every JSON-object field",
                ));
            }
            (_, Some(_)) => {
                return Err(invalid(
                    "field.json_object_contract",
                    "is only valid for a JSON-object field",
                ));
            }
            (_, None) => {}
        }
        if self.quality_rules.len() > RESOURCE_INDEX_PIPELINE_MAX_QUALITY_RULES_PER_FIELD {
            return Err(invalid(
                "field.quality_rules",
                "exceed the per-field quality-rule limit",
            ));
        }
        let mut rules = BTreeSet::new();
        for rule in &self.quality_rules {
            validate_text("field.quality_rule", rule, 1_024)?;
            if !rules.insert(rule.as_str()) {
                return Err(invalid("field.quality_rules", "must be unique"));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn prompt_projection(&self) -> String {
        let quality_rules = if self.quality_rules.is_empty() {
            "none".to_owned()
        } else {
            self.quality_rules.join(" | ")
        };
        let activation_profiles = if self.activation_profiles.is_empty() {
            "all".to_owned()
        } else {
            self.activation_profiles.join(",")
        };
        let json_object_contract = self.json_object_contract.as_ref().map_or_else(
            || "none".to_owned(),
            |contract| {
                serde_json::to_string(contract)
                    .expect("JSON-object field contracts always serialize to JSON")
            },
        );
        format!(
            "field_id: {}\ndisplay_name: {}\nexplanation: {}\nfilling_requirement: {}\nvalue_type: {}\ncardinality: {}\nminimum_values: {}\nmaximum_values: {}\njson_object_contract: {}\nscope: {}\nproducer: {}\nunknown_policy: {}\nevidence_requirement: {}\nindex_projection: {}\nquality_rules: {}\nactivation_profiles: {}",
            self.field_id,
            self.display_name,
            self.explanation,
            self.filling_requirement,
            self.value_type.as_str(),
            self.cardinality.as_str(),
            self.minimum_values,
            self.maximum_values,
            json_object_contract,
            self.scope.as_str(),
            self.producer.as_str(),
            self.unknown_policy.as_str(),
            self.evidence_requirement.as_str(),
            self.index_projection.as_str(),
            quality_rules,
            activation_profiles,
        )
    }
}

impl ResourceIndexPipelineApplicability {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("classification_id", &self.classification_id)?;
        validate_text("classification.display_name", &self.display_name, 128)?;
        validate_text("classification.description", &self.description, 2_048)?;
        Ok(())
    }
}

impl ResourceIndexClassificationDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id(
            "classification_definition.classification_id",
            &self.classification_id,
        )?;
        validate_text(
            "classification_definition.display_name",
            &self.display_name,
            128,
        )?;
        validate_text(
            "classification_definition.explanation",
            &self.explanation,
            2_048,
        )
    }
}

pub fn default_resource_index_classification_definitions()
-> Vec<ResourceIndexClassificationDefinition> {
    [
        (
            "resource.document",
            "Document or book",
            "Documents, books, papers, and text-oriented works with bibliographic and study-oriented fields.",
        ),
        (
            "resource.game",
            "Game",
            "Video games and other interactive digital games. Choose resource.game for a game; never route a game through resource.software.",
        ),
        (
            "resource.image",
            "Image or graphic work",
            "Standalone images and image collections such as illustrations, photographs, scans, comics, artbooks, and design assets.",
        ),
        (
            "resource.music",
            "Music release or recording",
            "Audio recordings and music releases with track, credit, release, and reception fields.",
        ),
        (
            "resource.software",
            "Software",
            "Non-game applications, utilities, developer tools, and other software packages. Choose resource.software only when the primary resource is not a game.",
        ),
        (
            "resource.video",
            "Video or audiovisual work",
            "Films, episodes, captured recordings, and other audiovisual works whose primary content is moving image.",
        ),
    ]
    .into_iter()
    .map(
        |(classification_id, display_name, explanation)| {
            ResourceIndexClassificationDefinition {
                classification_id: classification_id.to_owned(),
                display_name: display_name.to_owned(),
                explanation: explanation.to_owned(),
            }
        },
    )
    .collect()
}

/// Reconciles a saved Stage 1 classification catalog with the built-in game
/// split without overwriting operator-authored classifications. The exact
/// historical software/game default is upgraded; custom software wording is
/// preserved, and an existing custom `resource.game` definition wins.
pub fn reconcile_resource_index_classification_definitions(
    current: &[ResourceIndexClassificationDefinition],
) -> Result<Vec<ResourceIndexClassificationDefinition>, ContractValidationError> {
    validate_resource_index_classification_definitions(current)?;

    let defaults = default_resource_index_classification_definitions();
    let software_default = defaults
        .iter()
        .find(|definition| definition.classification_id == "resource.software")
        .expect("built-in software classification must exist");
    let game_default = defaults
        .iter()
        .find(|definition| definition.classification_id == "resource.game")
        .expect("built-in game classification must exist");
    let historical_software_default = ResourceIndexClassificationDefinition {
        classification_id: "resource.software".to_owned(),
        display_name: "Software or game".to_owned(),
        explanation:
            "Software packages and games indexed through static inspection without executing resource binaries."
                .to_owned(),
    };

    let mut reconciled = current.to_vec();
    if let Ok(index) = reconciled.binary_search_by(|definition| {
        definition
            .classification_id
            .as_str()
            .cmp("resource.software")
    }) && reconciled[index] == historical_software_default
    {
        reconciled[index] = software_default.clone();
    }
    if reconciled
        .binary_search_by(|definition| definition.classification_id.as_str().cmp("resource.game"))
        .is_err()
    {
        reconciled.push(game_default.clone());
        reconciled.sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
    }

    validate_resource_index_classification_definitions(&reconciled)?;
    Ok(reconciled)
}

pub fn validate_resource_index_classification_definitions(
    definitions: &[ResourceIndexClassificationDefinition],
) -> Result<(), ContractValidationError> {
    if definitions.is_empty() || definitions.len() > RESOURCE_INDEX_MAX_CLASSIFICATION_DEFINITIONS {
        return Err(invalid(
            "classification_definitions",
            "must contain a bounded non-empty classification catalog",
        ));
    }
    let mut previous_id: Option<&str> = None;
    for definition in definitions {
        definition.validate()?;
        if previous_id.is_some_and(|previous| previous >= definition.classification_id.as_str()) {
            return Err(invalid(
                "classification_definitions",
                "must use deterministic unique classification identifier order",
            ));
        }
        previous_id = Some(definition.classification_id.as_str());
    }
    Ok(())
}

impl ResourceIndexPipelineProfile {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("profile_id", &self.profile_id)?;
        validate_text("profile.display_name", &self.display_name, 128)?;
        validate_text("profile.description", &self.description, 2_048)?;
        if self.audience_ids.is_empty() || self.audience_ids.len() > 16 {
            return Err(invalid(
                "profile.audience_ids",
                "must identify a bounded non-empty audience set",
            ));
        }
        let mut audience_ids = BTreeSet::new();
        for audience_id in &self.audience_ids {
            validate_stable_id("profile.audience_id", audience_id)?;
            if !audience_ids.insert(audience_id.as_str()) {
                return Err(invalid("profile.audience_ids", "must be unique"));
            }
        }
        Ok(())
    }
}

impl ResourceIndexPipelinePort {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("port_id", &self.port_id)
    }
}

impl ResourceIndexPipelineNode {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("node_id", &self.node_id)?;
        validate_stable_id("operation", &self.operation)?;
        validate_text("title", &self.title, 128)?;
        validate_text("description", &self.description, 2_048)?;
        if self.input_ports.len() > RESOURCE_INDEX_PIPELINE_MAX_PORTS_PER_NODE
            || self.output_ports.len() > RESOURCE_INDEX_PIPELINE_MAX_PORTS_PER_NODE
        {
            return Err(invalid(
                "pipeline_node_ports",
                "exceed the per-node port limit",
            ));
        }
        let mut port_ids = BTreeSet::new();
        for port in self.input_ports.iter().chain(&self.output_ports) {
            port.validate()?;
            if !port_ids.insert(port.port_id.as_str()) {
                return Err(invalid(
                    "pipeline_node_ports",
                    "must use unique input and output port IDs",
                ));
            }
        }
        if self.output_ports.is_empty() {
            return Err(invalid(
                "pipeline_node_ports",
                "every node must expose an output",
            ));
        }

        match (&self.kind, &self.execution_binding) {
            (ResourceIndexPipelineNodeKind::Llm, Some(binding)) => binding.validate()?,
            (ResourceIndexPipelineNodeKind::Llm, None) => {
                return Err(invalid(
                    "node.execution_binding",
                    "LLM nodes must explicitly use the Workbench default or one channel/model",
                ));
            }
            (_, Some(_)) => {
                return Err(invalid(
                    "node.execution_binding",
                    "only LLM nodes may declare a model binding",
                ));
            }
            (_, None) => {}
        }
        match (self.kind, self.max_output_tokens) {
            (ResourceIndexPipelineNodeKind::Llm, Some(value)) => {
                validate_max_output_tokens("node.max_output_tokens", value)?;
            }
            (ResourceIndexPipelineNodeKind::Llm, None) | (_, None) => {}
            (_, Some(_)) => {
                return Err(invalid(
                    "node.max_output_tokens",
                    "only LLM nodes may declare an output token override",
                ));
            }
        }

        let mut capability_hints = BTreeSet::new();
        for capability_hint in &self.capability_hints {
            validate_stable_id("node.capability_hint", capability_hint)?;
            if !capability_hints.insert(capability_hint.as_str()) {
                return Err(invalid("node.capability_hints", "must be unique"));
            }
        }

        let mut activation_profiles = BTreeSet::new();
        for profile_id in &self.activation_profiles {
            validate_stable_id("node.activation_profile", profile_id)?;
            if !activation_profiles.insert(profile_id.as_str()) {
                return Err(invalid("node.activation_profiles", "must be unique"));
            }
        }

        if self.field_contracts.len() > RESOURCE_INDEX_PIPELINE_MAX_FIELDS_PER_NODE {
            return Err(invalid(
                "node.field_contracts",
                "exceed the per-node field limit",
            ));
        }
        let mut field_ids = BTreeSet::new();
        for field in &self.field_contracts {
            field.validate()?;
            if !field_ids.insert(field.field_id.as_str()) {
                return Err(invalid("node.field_contracts", "must use unique field IDs"));
            }
            let matching_producer = matches!(
                (self.kind, field.producer),
                (
                    ResourceIndexPipelineNodeKind::Script,
                    ResourceIndexPipelineFieldProducer::Script
                ) | (
                    ResourceIndexPipelineNodeKind::Llm,
                    ResourceIndexPipelineFieldProducer::Llm
                ) | (
                    ResourceIndexPipelineNodeKind::Policy,
                    ResourceIndexPipelineFieldProducer::Policy
                )
            );
            if !matching_producer {
                return Err(invalid(
                    "node.field_contracts",
                    "field producer must match its owning node kind",
                ));
            }
            let mut field_profiles = BTreeSet::new();
            for profile_id in &field.activation_profiles {
                validate_stable_id("field.activation_profile", profile_id)?;
                if !field_profiles.insert(profile_id.as_str()) {
                    return Err(invalid("field.activation_profiles", "must be unique"));
                }
            }
        }
        Ok(())
    }
}

impl ResourceIndexPipelineEdge {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_stable_id("from_node", &self.from_node)?;
        validate_stable_id("from_port", &self.from_port)?;
        validate_stable_id("to_node", &self.to_node)?;
        validate_stable_id("to_port", &self.to_port)?;
        if self.from_node == self.to_node {
            return Err(invalid("pipeline_edge", "cannot connect a node to itself"));
        }
        Ok(())
    }
}

impl ResourceIndexPipelineDefinition {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.validate_structure()?;
        for profile in &self.profiles {
            self.compile_for_profile(&profile.profile_id)?;
        }
        Ok(())
    }

    pub fn compile(&self) -> Result<ResourceIndexPipelineCompiledPlan, ContractValidationError> {
        self.compile_for_profile(&self.default_profile_id)
    }

    pub fn compile_for_profile(
        &self,
        profile_id: &str,
    ) -> Result<ResourceIndexPipelineCompiledPlan, ContractValidationError> {
        let structural_order = self.validate_structure()?;
        let ordered_node_ids = self.active_compile_order(profile_id, &structural_order)?;
        let nodes = self
            .nodes
            .iter()
            .map(|node| (node.node_id.as_str(), node))
            .collect::<BTreeMap<_, _>>();
        let mut dependencies = self
            .nodes
            .iter()
            .map(|node| (node.node_id.as_str(), BTreeSet::<&str>::new()))
            .collect::<BTreeMap<_, _>>();
        let mut incoming_edges = self
            .nodes
            .iter()
            .map(|node| {
                (
                    node.node_id.as_str(),
                    Vec::<ResourceIndexPipelineEdge>::new(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let active_node_ids = ordered_node_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        for edge in &self.edges {
            if !active_node_ids.contains(edge.from_node.as_str())
                || !active_node_ids.contains(edge.to_node.as_str())
            {
                continue;
            }
            dependencies
                .get_mut(edge.to_node.as_str())
                .expect("validated target node")
                .insert(edge.from_node.as_str());
            incoming_edges
                .get_mut(edge.to_node.as_str())
                .expect("validated target node")
                .push(edge.clone());
        }
        for edges in incoming_edges.values_mut() {
            edges.sort_by(|left, right| {
                left.from_node
                    .cmp(&right.from_node)
                    .then_with(|| left.from_port.cmp(&right.from_port))
                    .then_with(|| left.to_port.cmp(&right.to_port))
            });
        }
        let steps: Vec<ResourceIndexPipelineCompiledStep> = ordered_node_ids
            .iter()
            .enumerate()
            .map(|(ordinal, node_id)| {
                let node = nodes
                    .get(node_id.as_str())
                    .expect("validated compiled node");
                ResourceIndexPipelineCompiledStep {
                    ordinal: u16::try_from(ordinal).expect("bounded node count"),
                    node_id: node.node_id.clone(),
                    kind: node.kind,
                    title: node.title.clone(),
                    description: node.description.clone(),
                    operation: node.operation.clone(),
                    dependency_node_ids: dependencies
                        .get(node_id.as_str())
                        .expect("validated dependency set")
                        .iter()
                        .map(|dependency| (*dependency).to_owned())
                        .collect(),
                    incoming_edges: incoming_edges
                        .get(node_id.as_str())
                        .expect("validated incoming edges")
                        .clone(),
                    input_ports: node.input_ports.clone(),
                    output_ports: node.output_ports.clone(),
                    execution_binding: node.execution_binding.clone(),
                    max_output_tokens: node.max_output_tokens,
                    capability_hints: node.capability_hints.clone(),
                    fields: node
                        .field_contracts
                        .iter()
                        .filter(|field| {
                            field.activation_profiles.is_empty()
                                || field
                                    .activation_profiles
                                    .iter()
                                    .any(|active_profile| active_profile == profile_id)
                        })
                        .cloned()
                        .map(|field| ResourceIndexPipelineCompiledField {
                            prompt_projection: field.prompt_projection(),
                            field,
                        })
                        .collect(),
                }
            })
            .collect();
        validate_compiled_plan_publication_budget(self.role, &steps)?;

        Ok(ResourceIndexPipelineCompiledPlan {
            compiler_version: RESOURCE_INDEX_PIPELINE_COMPILER_VERSION,
            plan_hash: String::new(),
            package_id: self.package_id.clone(),
            package_version: self.package_version,
            pipeline_id: self.pipeline_id.clone(),
            pipeline_version: self.pipeline_version,
            display_name: self.display_name.clone(),
            role: self.role,
            classification_id: self.applicability.classification_id.clone(),
            classification_description: self.applicability.description.clone(),
            profile_id: profile_id.to_owned(),
            entry_node_id: self.entry_node_id.clone(),
            terminal_node_id: self.terminal_node_id.clone(),
            steps,
        })
    }

    fn validate_structure(&self) -> Result<Vec<String>, ContractValidationError> {
        if self.schema_version != RESOURCE_INDEX_PIPELINE_SCHEMA_VERSION
            || self.package_version == 0
            || self.pipeline_version == 0
        {
            return Err(invalid(
                "pipeline_version",
                "must use supported non-zero package and pipeline versions",
            ));
        }
        validate_stable_id("package_id", &self.package_id)?;
        validate_stable_id("pipeline_id", &self.pipeline_id)?;
        self.applicability.validate()?;
        validate_stable_id("default_profile_id", &self.default_profile_id)?;
        if self.profiles.is_empty() || self.profiles.len() > 16 {
            return Err(invalid(
                "pipeline_profiles",
                "must define a bounded non-empty profile set",
            ));
        }
        let mut profile_ids = BTreeSet::new();
        for profile in &self.profiles {
            profile.validate()?;
            if !profile_ids.insert(profile.profile_id.as_str()) {
                return Err(invalid("pipeline_profiles", "must use unique profile IDs"));
            }
        }
        if !profile_ids.contains(self.default_profile_id.as_str()) {
            return Err(invalid(
                "default_profile_id",
                "must reference one defined pipeline profile",
            ));
        }
        validate_text("display_name", &self.display_name, 128)?;
        validate_text("description", &self.description, 4_096)?;
        validate_stable_id("entry_node_id", &self.entry_node_id)?;
        validate_stable_id("terminal_node_id", &self.terminal_node_id)?;
        if self.entry_node_id == self.terminal_node_id {
            return Err(invalid(
                "pipeline_boundary",
                "entry and terminal nodes must be different",
            ));
        }
        if self.nodes.is_empty()
            || self.nodes.len() > RESOURCE_INDEX_PIPELINE_MAX_NODES
            || self.edges.len() > RESOURCE_INDEX_PIPELINE_MAX_EDGES
        {
            return Err(invalid(
                "pipeline_graph",
                "must contain a bounded non-empty graph",
            ));
        }

        let mut nodes = BTreeMap::new();
        let mut field_ids = BTreeSet::new();
        for node in &self.nodes {
            node.validate()?;
            if nodes.insert(node.node_id.as_str(), node).is_some() {
                return Err(invalid("pipeline_nodes", "must use unique node IDs"));
            }
            for field in &node.field_contracts {
                if !field_ids.insert(field.field_id.as_str()) {
                    return Err(invalid(
                        "pipeline_fields",
                        "must have one authoritative producer for every field ID",
                    ));
                }
                for field_profile in &field.activation_profiles {
                    if !profile_ids.contains(field_profile.as_str()) {
                        return Err(invalid(
                            "field.activation_profiles",
                            "must reference a defined pipeline profile",
                        ));
                    }
                    if !node.activation_profiles.is_empty()
                        && !node
                            .activation_profiles
                            .iter()
                            .any(|node_profile| node_profile == field_profile)
                    {
                        return Err(invalid(
                            "field.activation_profiles",
                            "cannot activate when its owning node is inactive",
                        ));
                    }
                }
            }
            for node_profile in &node.activation_profiles {
                if !profile_ids.contains(node_profile.as_str()) {
                    return Err(invalid(
                        "node.activation_profiles",
                        "must reference a defined pipeline profile",
                    ));
                }
            }
        }

        let Some(entry) = nodes.get(self.entry_node_id.as_str()) else {
            return Err(invalid("entry_node_id", "must reference a known node"));
        };
        let Some(terminal) = nodes.get(self.terminal_node_id.as_str()) else {
            return Err(invalid("terminal_node_id", "must reference a known node"));
        };
        if !entry.activation_profiles.is_empty() || !terminal.activation_profiles.is_empty() {
            return Err(invalid(
                "pipeline_boundary",
                "entry and terminal must remain active for every profile",
            ));
        }
        let commit_nodes = self
            .nodes
            .iter()
            .filter(|node| node.kind == ResourceIndexPipelineNodeKind::Commit)
            .collect::<Vec<_>>();
        match self.role {
            ResourceIndexPipelineRole::PublishedRoot => {
                if self.entry_node_id != RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID
                    || self.terminal_node_id != RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID
                    || commit_nodes.len() != 1
                    || commit_nodes[0].node_id != self.terminal_node_id
                    || entry.kind != ResourceIndexPipelineNodeKind::Script
                    || terminal.kind != ResourceIndexPipelineNodeKind::Commit
                    || entry.operation != RESOURCE_INDEX_PIPELINE_ENTRY_OPERATION
                    || terminal.operation != RESOURCE_INDEX_PIPELINE_TERMINAL_OPERATION
                    || entry.input_ports.len() != 1
                    || entry.input_ports[0].data_kind
                        != ResourceIndexPipelineDataKind::ResourceRootReference
                    || entry.output_ports.len() != 1
                    || entry.output_ports[0].data_kind
                        != ResourceIndexPipelineDataKind::FolderSnapshot
                    || terminal.input_ports.len() != 1
                    || terminal.input_ports[0].data_kind
                        != ResourceIndexPipelineDataKind::ValidatedIndexDocument
                    || terminal.output_ports.len() != 1
                    || terminal.output_ports[0].data_kind
                        != ResourceIndexPipelineDataKind::IndexCommitReceipt
                {
                    return Err(invalid(
                        "pipeline_boundary",
                        "published roots must own exactly one standard typed commit boundary",
                    ));
                }
            }
            ResourceIndexPipelineRole::ResourceItem | ResourceIndexPipelineRole::Enrichment => {
                if !commit_nodes.is_empty()
                    || self
                        .nodes
                        .iter()
                        .any(|node| node.operation == RESOURCE_INDEX_PIPELINE_TERMINAL_OPERATION)
                {
                    return Err(invalid(
                        "pipeline_boundary",
                        "composable pipelines cannot own credential commit authority",
                    ));
                }
            }
        }

        let mut indegree = BTreeMap::from_iter(nodes.keys().map(|id| (*id, 0_usize)));
        let mut outgoing = BTreeMap::from_iter(
            nodes
                .keys()
                .map(|id| (*id, Vec::<&ResourceIndexPipelineEdge>::new())),
        );
        let mut incoming_ports: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        let mut outgoing_ports: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        let mut edge_keys = BTreeSet::new();

        for edge in &self.edges {
            edge.validate()?;
            let Some(from_node) = nodes.get(edge.from_node.as_str()) else {
                return Err(invalid(
                    "pipeline_edge",
                    "references an unknown source node",
                ));
            };
            let Some(to_node) = nodes.get(edge.to_node.as_str()) else {
                return Err(invalid(
                    "pipeline_edge",
                    "references an unknown target node",
                ));
            };
            let Some(from_port) = from_node
                .output_ports
                .iter()
                .find(|port| port.port_id == edge.from_port)
            else {
                return Err(invalid(
                    "pipeline_edge",
                    "references an unknown output port",
                ));
            };
            let Some(to_port) = to_node
                .input_ports
                .iter()
                .find(|port| port.port_id == edge.to_port)
            else {
                return Err(invalid("pipeline_edge", "references an unknown input port"));
            };
            if from_port.data_kind != to_port.data_kind {
                return Err(invalid(
                    "pipeline_edge",
                    "must connect ports with the same data kind",
                ));
            }
            let edge_key = (
                edge.from_node.as_str(),
                edge.from_port.as_str(),
                edge.to_node.as_str(),
                edge.to_port.as_str(),
            );
            if !edge_keys.insert(edge_key) {
                return Err(invalid("pipeline_edges", "must be unique"));
            }

            let input_count = incoming_ports
                .entry((edge.to_node.as_str(), edge.to_port.as_str()))
                .or_default();
            *input_count += 1;
            if *input_count > 1 && !to_port.allow_multiple {
                return Err(invalid(
                    "pipeline_edge",
                    "cannot fan in to a single-value input port",
                ));
            }
            let output_count = outgoing_ports
                .entry((edge.from_node.as_str(), edge.from_port.as_str()))
                .or_default();
            *output_count += 1;
            if *output_count > 1 && !from_port.allow_multiple {
                return Err(invalid(
                    "pipeline_edge",
                    "cannot fan out from a single-consumer output port",
                ));
            }
            *indegree
                .get_mut(edge.to_node.as_str())
                .expect("known target node") += 1;
            outgoing
                .get_mut(edge.from_node.as_str())
                .expect("known source node")
                .push(edge);
        }

        let sources = indegree
            .iter()
            .filter_map(|(id, degree)| (*degree == 0).then_some(*id))
            .collect::<Vec<_>>();
        let sinks = outgoing
            .iter()
            .filter_map(|(id, edges)| edges.is_empty().then_some(*id))
            .collect::<Vec<_>>();
        if sources != [self.entry_node_id.as_str()] || sinks != [self.terminal_node_id.as_str()] {
            return Err(invalid(
                "pipeline_graph",
                "must have exactly one declared entry and one declared terminal",
            ));
        }

        for (node_id, node) in &nodes {
            if *node_id != self.entry_node_id {
                for port in &node.input_ports {
                    if !incoming_ports.contains_key(&(*node_id, port.port_id.as_str())) {
                        return Err(invalid(
                            "pipeline_graph",
                            "must connect every non-entry input port",
                        ));
                    }
                }
            }
            if *node_id != self.terminal_node_id {
                for port in &node.output_ports {
                    if !outgoing_ports.contains_key(&(*node_id, port.port_id.as_str())) {
                        return Err(invalid(
                            "pipeline_graph",
                            "must connect every non-terminal output port",
                        ));
                    }
                }
            }
        }

        let mut remaining_indegree = indegree;
        let mut queue = VecDeque::from([self.entry_node_id.as_str()]);
        let mut ordered_node_ids = Vec::with_capacity(nodes.len());
        while let Some(node_id) = queue.pop_front() {
            ordered_node_ids.push(node_id.to_owned());
            let mut next_edges = outgoing.get(node_id).expect("known graph node").to_vec();
            next_edges.sort_by(|left, right| {
                left.to_node
                    .cmp(&right.to_node)
                    .then_with(|| left.to_port.cmp(&right.to_port))
            });
            for edge in next_edges {
                let degree = remaining_indegree
                    .get_mut(edge.to_node.as_str())
                    .expect("known graph target");
                *degree -= 1;
                if *degree == 0 {
                    queue.push_back(edge.to_node.as_str());
                }
            }
        }
        if ordered_node_ids.len() != nodes.len() {
            return Err(invalid(
                "pipeline_graph",
                "must be acyclic and reachable from its entry",
            ));
        }
        Ok(ordered_node_ids)
    }

    fn active_compile_order(
        &self,
        profile_id: &str,
        structural_order: &[String],
    ) -> Result<Vec<String>, ContractValidationError> {
        if !self
            .profiles
            .iter()
            .any(|profile| profile.profile_id == profile_id)
        {
            return Err(invalid(
                "compile.profile_id",
                "must reference one defined pipeline profile",
            ));
        }
        let nodes = self
            .nodes
            .iter()
            .map(|node| (node.node_id.as_str(), node))
            .collect::<BTreeMap<_, _>>();
        let active_node_ids = structural_order
            .iter()
            .filter(|node_id| {
                let node = nodes
                    .get(node_id.as_str())
                    .expect("validated structural node");
                node.activation_profiles.is_empty()
                    || node
                        .activation_profiles
                        .iter()
                        .any(|active_profile| active_profile == profile_id)
            })
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if !active_node_ids.contains(self.entry_node_id.as_str())
            || !active_node_ids.contains(self.terminal_node_id.as_str())
        {
            return Err(invalid(
                "compile.profile_graph",
                "must keep the declared entry and terminal active",
            ));
        }

        for node_id in &active_node_ids {
            if *node_id == self.entry_node_id {
                continue;
            }
            let node = nodes.get(node_id).expect("active node");
            for port in &node.input_ports {
                if !self.edges.iter().any(|edge| {
                    edge.to_node == *node_id
                        && edge.to_port == port.port_id
                        && active_node_ids.contains(edge.from_node.as_str())
                }) {
                    return Err(invalid(
                        "compile.profile_graph",
                        "active node inputs must have active producers",
                    ));
                }
            }
        }

        let mut reachable = BTreeSet::from([self.entry_node_id.as_str()]);
        let mut queue = VecDeque::from([self.entry_node_id.as_str()]);
        while let Some(node_id) = queue.pop_front() {
            let mut targets = self
                .edges
                .iter()
                .filter(|edge| {
                    edge.from_node == node_id && active_node_ids.contains(edge.to_node.as_str())
                })
                .map(|edge| edge.to_node.as_str())
                .collect::<Vec<_>>();
            targets.sort_unstable();
            targets.dedup();
            for target in targets {
                if reachable.insert(target) {
                    queue.push_back(target);
                }
            }
        }
        if reachable != active_node_ids {
            return Err(invalid(
                "compile.profile_graph",
                "all active nodes must remain reachable from the entry",
            ));
        }
        Ok(structural_order
            .iter()
            .filter(|node_id| active_node_ids.contains(node_id.as_str()))
            .cloned()
            .collect())
    }
}

impl ResourceIndexPipelineBatchSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION
            || self.catalog_generation == 0
        {
            return Err(invalid(
                "pipeline_batch_snapshot",
                "must identify one supported catalog generation",
            ));
        }
        validate_stable_id("pipeline_batch_snapshot.profile_id", &self.profile_id)?;
        validate_resource_stage1_task_timeout_seconds(self.stage1_task_timeout_seconds)?;
        if !matches!(
            self.profile_id.as_str(),
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK
                | RESOURCE_INDEX_PIPELINE_PROFILE_STUDY
                | RESOURCE_INDEX_PIPELINE_PROFILE_RESEARCH
        ) {
            return Err(invalid(
                "pipeline_batch_snapshot.profile_id",
                "must use one supported built-in execution depth",
            ));
        }
        validate_frozen_plan(&self.root_plan)?;
        if self.root_plan.role != ResourceIndexPipelineRole::PublishedRoot
            || self.root_plan.profile_id != self.profile_id
        {
            return Err(invalid(
                "pipeline_batch_snapshot.root_plan",
                "must contain the published root plan for the frozen profile",
            ));
        }
        validate_required_root_llm_work(&self.root_plan)?;
        if !self.classification_definitions.is_empty() {
            validate_resource_index_classification_definitions(&self.classification_definitions)?;
        }
        if (self.classification_definitions.is_empty() && self.item_plans.is_empty())
            || self.item_plans.len() >= RESOURCE_INDEX_PIPELINE_MAX_PIPELINES
        {
            return Err(invalid(
                "pipeline_batch_snapshot.item_plans",
                "must contain a bounded set of resource-item plans consistent with its classification catalog",
            ));
        }
        let frozen_classifications = self
            .classification_definitions
            .iter()
            .map(|definition| definition.classification_id.as_str())
            .collect::<BTreeSet<_>>();
        let mut previous_key: Option<(&str, u16, &str, u16)> = None;
        let mut classifications = BTreeSet::new();
        let mut pipeline_ids = BTreeSet::from([self.root_plan.pipeline_id.as_str()]);
        for plan in &self.item_plans {
            validate_frozen_plan(plan)?;
            if plan.role != ResourceIndexPipelineRole::ResourceItem
                || plan.profile_id != self.profile_id
                || (!frozen_classifications.is_empty()
                    && !frozen_classifications.contains(plan.classification_id.as_str()))
                || !classifications.insert(plan.classification_id.as_str())
                || !pipeline_ids.insert(plan.pipeline_id.as_str())
            {
                return Err(invalid(
                    "pipeline_batch_snapshot.item_plans",
                    "must contain one resource-item plan per classification with a globally unique pipeline ID distinct from the root plan",
                ));
            }
            let key = (
                plan.package_id.as_str(),
                plan.package_version,
                plan.pipeline_id.as_str(),
                plan.pipeline_version,
            );
            if previous_key.is_some_and(|previous| previous >= key) {
                return Err(invalid(
                    "pipeline_batch_snapshot.item_plans",
                    "must use deterministic package and pipeline version order",
                ));
            }
            previous_key = Some(key);
        }
        if serde_json::to_vec(self).map_or(true, |bytes| bytes.len() > 2_097_152) {
            return Err(invalid(
                "pipeline_batch_snapshot",
                "exceeds the frozen execution-plan size limit",
            ));
        }
        Ok(())
    }

    /// Returns the conservative paid-work upper bound before classification.
    /// At most one distinct item pipeline can be selected per mechanical item,
    /// so the largest `min(item_count, plan_count)` plans form the safe bound.
    pub fn conservative_llm_work_upper_bound(
        &self,
        item_count: usize,
    ) -> Result<usize, ContractValidationError> {
        self.validate()?;
        if item_count == 0 {
            return Err(invalid(
                "pipeline_batch_snapshot.execution_budget",
                "requires at least one mechanical resource item",
            ));
        }
        let mut item_work = self
            .item_plans
            .iter()
            .map(compiled_plan_llm_work)
            .collect::<Vec<_>>();
        item_work.sort_unstable_by(|left, right| right.cmp(left));
        let upper_bound = item_work
            .into_iter()
            .take(item_count.min(self.item_plans.len()))
            .try_fold(
                RESOURCE_INDEX_PIPELINE_REQUIRED_ROOT_LLM_WORK,
                usize::checked_add,
            )
            .ok_or_else(|| {
                invalid(
                    "pipeline_batch_snapshot.execution_budget",
                    "overflows the bounded paid-work counter",
                )
            })?;
        if upper_bound > RESOURCE_INDEX_PIPELINE_MAX_LLM_WORK {
            return Err(invalid(
                "pipeline_batch_snapshot.execution_budget",
                "can select more paid LLM work than one resumable checkpoint supports",
            ));
        }
        Ok(upper_bound)
    }
}

fn validate_frozen_plan(
    plan: &ResourceIndexPipelineCompiledPlan,
) -> Result<(), ContractValidationError> {
    if plan.compiler_version != RESOURCE_INDEX_PIPELINE_COMPILER_VERSION
        || plan.package_version == 0
        || plan.pipeline_version == 0
        || plan.steps.is_empty()
        || plan.steps.len() > RESOURCE_INDEX_PIPELINE_MAX_NODES
        || !is_sha256_hex(&plan.plan_hash)
    {
        return Err(invalid(
            "pipeline_batch_snapshot.plan",
            "contains an unsupported or incomplete compiled plan",
        ));
    }
    validate_stable_id("compiled_plan.package_id", &plan.package_id)?;
    validate_stable_id("compiled_plan.pipeline_id", &plan.pipeline_id)?;
    if !plan.display_name.is_empty() {
        validate_text("compiled_plan.display_name", &plan.display_name, 128)?;
    }
    validate_stable_id("compiled_plan.classification_id", &plan.classification_id)?;
    if !plan.classification_description.is_empty() {
        validate_text(
            "compiled_plan.classification_description",
            &plan.classification_description,
            2_048,
        )?;
    }
    validate_stable_id("compiled_plan.profile_id", &plan.profile_id)?;
    validate_stable_id("compiled_plan.entry_node_id", &plan.entry_node_id)?;
    validate_stable_id("compiled_plan.terminal_node_id", &plan.terminal_node_id)?;
    let mut node_ids = BTreeSet::new();
    for (index, step) in plan.steps.iter().enumerate() {
        if usize::from(step.ordinal) != index || !node_ids.insert(step.node_id.as_str()) {
            return Err(invalid(
                "pipeline_batch_snapshot.plan.steps",
                "must contain contiguous, unique compiled steps",
            ));
        }
        match (step.kind, step.max_output_tokens) {
            (ResourceIndexPipelineNodeKind::Llm, Some(value)) => {
                validate_max_output_tokens("compiled_step.max_output_tokens", value)?;
            }
            (ResourceIndexPipelineNodeKind::Llm, None) | (_, None) => {}
            (_, Some(_)) => {
                return Err(invalid(
                    "compiled_step.max_output_tokens",
                    "only LLM steps may declare an output token override",
                ));
            }
        }
    }
    if !node_ids.contains(plan.entry_node_id.as_str())
        || !node_ids.contains(plan.terminal_node_id.as_str())
    {
        return Err(invalid(
            "pipeline_batch_snapshot.plan.steps",
            "must contain its entry and terminal nodes",
        ));
    }
    validate_compiled_plan_publication_budget(plan.role, &plan.steps)?;
    Ok(())
}

fn compiled_plan_llm_work(plan: &ResourceIndexPipelineCompiledPlan) -> usize {
    plan.steps
        .iter()
        .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
        .count()
}

fn validate_compiled_plan_publication_budget(
    role: ResourceIndexPipelineRole,
    steps: &[ResourceIndexPipelineCompiledStep],
) -> Result<(), ContractValidationError> {
    if role != ResourceIndexPipelineRole::ResourceItem {
        return Ok(());
    }
    let llm_work = steps
        .iter()
        .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
        .count();
    if llm_work > RESOURCE_INDEX_PIPELINE_MAX_ITEM_LLM_WORK {
        return Err(invalid(
            "compiled_plan.llm_work",
            "leaves no room for the required root classifier and package aggregator",
        ));
    }
    let published_fields = steps.iter().map(|step| step.fields.len()).sum::<usize>();
    if published_fields > RESOURCE_MANAGER_MAX_PIPELINE_FIELDS {
        return Err(invalid(
            "compiled_plan.fields",
            "publishes more fields than item.pipeline_fields can store",
        ));
    }
    Ok(())
}

fn validate_required_root_llm_work(
    plan: &ResourceIndexPipelineCompiledPlan,
) -> Result<(), ContractValidationError> {
    validate_required_root_llm_steps(&plan.steps)
}

fn validate_required_root_llm_steps(
    steps: &[ResourceIndexPipelineCompiledStep],
) -> Result<(), ContractValidationError> {
    let required_operations = [
        "resource.index.classify_and_resolve_items",
        "resource.index.aggregate_package_semantics",
    ];
    let llm_work = steps
        .iter()
        .filter(|step| step.kind == ResourceIndexPipelineNodeKind::Llm)
        .count();
    if llm_work != RESOURCE_INDEX_PIPELINE_REQUIRED_ROOT_LLM_WORK
        || required_operations.iter().any(|operation| {
            steps
                .iter()
                .filter(|step| {
                    step.operation == *operation && step.kind == ResourceIndexPipelineNodeKind::Llm
                })
                .count()
                != 1
        })
    {
        return Err(invalid(
            "compiled_plan.llm_work",
            "must contain only one LLM classifier and one LLM package aggregator",
        ));
    }
    Ok(())
}

impl ResourceIndexPipelineCatalog {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.generation == 0
            || self.pipelines.is_empty()
            || self.pipelines.len() > RESOURCE_INDEX_PIPELINE_MAX_PIPELINES
        {
            return Err(invalid(
                "pipeline_catalog",
                "must identify one bounded compiled generation",
            ));
        }
        let mut version_keys = BTreeSet::new();
        let mut logical_pipeline_identities = BTreeMap::new();
        let mut previous_key: Option<(&str, u16, &str, u16)> = None;
        for pipeline in &self.pipelines {
            pipeline.validate()?;
            let logical_identity = (
                pipeline.package_id.as_str(),
                pipeline.role,
                pipeline.applicability.classification_id.as_str(),
            );
            if logical_pipeline_identities
                .get(pipeline.pipeline_id.as_str())
                .is_some_and(|registered| *registered != logical_identity)
            {
                return Err(invalid(
                    "pipeline_catalog.pipeline_id",
                    "must identify one stable package, role, and classification across every version",
                ));
            }
            logical_pipeline_identities
                .entry(pipeline.pipeline_id.as_str())
                .or_insert(logical_identity);
            let key = (
                pipeline.package_id.as_str(),
                pipeline.package_version,
                pipeline.pipeline_id.as_str(),
                pipeline.pipeline_version,
            );
            if !version_keys.insert(key) {
                return Err(invalid(
                    "pipeline_catalog",
                    "must use unique package and pipeline version keys",
                ));
            }
            if previous_key.is_some_and(|previous| previous >= key) {
                return Err(invalid(
                    "pipeline_catalog",
                    "must use deterministic package and pipeline version order",
                ));
            }
            previous_key = Some(key);
        }

        let mut expected_plans = Vec::new();
        for pipeline in &self.pipelines {
            for profile in &pipeline.profiles {
                expected_plans.push(pipeline.compile_for_profile(&profile.profile_id)?);
            }
        }
        sort_compiled_plans(&mut expected_plans);
        let mut actual_plans = self.compiled_plans.clone();
        sort_compiled_plans(&mut actual_plans);
        if actual_plans != self.compiled_plans {
            return Err(invalid(
                "pipeline_catalog",
                "compiled plans must use deterministic package, pipeline, and profile order",
            ));
        }
        if actual_plans.len() != expected_plans.len() {
            return Err(invalid(
                "pipeline_catalog",
                "must compile every registered pipeline profile exactly once",
            ));
        }
        let mut compiled_keys = BTreeSet::new();
        for (expected, actual) in expected_plans.iter().zip(&actual_plans) {
            if !is_sha256_hex(&actual.plan_hash) {
                return Err(invalid(
                    "compiled_plan.plan_hash",
                    "must contain one lowercase SHA-256 digest",
                ));
            }
            let key = (
                actual.package_id.as_str(),
                actual.package_version,
                actual.pipeline_id.as_str(),
                actual.pipeline_version,
                actual.profile_id.as_str(),
            );
            if !compiled_keys.insert(key) {
                return Err(invalid(
                    "pipeline_catalog",
                    "must use unique compiled pipeline profile keys",
                ));
            }
            let mut actual_without_hash = actual.clone();
            actual_without_hash.plan_hash.clear();
            if actual_without_hash != *expected {
                return Err(invalid(
                    "pipeline_catalog",
                    "compiled plans must be exact projections of registered definitions",
                ));
            }
        }
        if !self
            .pipelines
            .iter()
            .any(|pipeline| pipeline.role == ResourceIndexPipelineRole::PublishedRoot)
        {
            return Err(invalid(
                "pipeline_catalog",
                "must include at least one published root plan",
            ));
        }
        if self.registry_diagnostics.len() > RESOURCE_INDEX_PIPELINE_MAX_REGISTRY_DIAGNOSTICS {
            return Err(invalid(
                "pipeline_catalog.registry_diagnostics",
                "must remain within the bounded registry diagnostic limit",
            ));
        }
        let mut diagnostic_keys = BTreeSet::new();
        let mut previous_diagnostic_key: Option<(&str, &str)> = None;
        for diagnostic in &self.registry_diagnostics {
            if diagnostic.file_name.is_empty()
                || diagnostic.file_name.len()
                    > RESOURCE_INDEX_PIPELINE_REGISTRY_DIAGNOSTIC_FILE_NAME_MAX_BYTES
                || diagnostic.file_name.contains('\0')
            {
                return Err(invalid(
                    "pipeline_catalog.registry_diagnostic.file_name",
                    "must contain one bounded file name",
                ));
            }
            validate_stable_id(
                "pipeline_catalog.registry_diagnostic.code",
                &diagnostic.code,
            )?;
            if !diagnostic_keys.insert((diagnostic.file_name.as_str(), diagnostic.code.as_str())) {
                return Err(invalid(
                    "pipeline_catalog.registry_diagnostics",
                    "must not contain duplicate registry diagnostics",
                ));
            }
            let key = (diagnostic.file_name.as_str(), diagnostic.code.as_str());
            if previous_diagnostic_key.is_some_and(|previous| previous >= key) {
                return Err(invalid(
                    "pipeline_catalog.registry_diagnostics",
                    "must use deterministic file-name and error-code order",
                ));
            }
            previous_diagnostic_key = Some(key);
        }
        Ok(())
    }
}

fn sort_compiled_plans(plans: &mut [ResourceIndexPipelineCompiledPlan]) {
    plans.sort_by(|left, right| {
        left.package_id
            .cmp(&right.package_id)
            .then_with(|| left.package_version.cmp(&right.package_version))
            .then_with(|| left.pipeline_id.cmp(&right.pipeline_id))
            .then_with(|| left.pipeline_version.cmp(&right.pipeline_version))
            .then_with(|| left.profile_id.cmp(&right.profile_id))
    });
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_stable_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    let mut characters = value.chars();
    if value.len() > 128
        || characters
            .next()
            .is_none_or(|first| !first.is_ascii_lowercase())
        || characters.any(|character| {
            !(character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '_' | '-' | '.'))
        })
    {
        return Err(invalid(
            field,
            "must use one bounded stable lowercase ASCII identifier",
        ));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > maximum
        || value.contains('\0')
    {
        return Err(invalid(field, "must contain bounded non-blank text"));
    }
    Ok(())
}

pub fn validate_resource_index_max_output_tokens(
    value: u32,
) -> Result<(), ContractValidationError> {
    validate_max_output_tokens("max_output_tokens", value)
}

pub fn validate_resource_stage1_task_timeout_seconds(
    value: u64,
) -> Result<(), ContractValidationError> {
    if !(RESOURCE_STAGE1_TASK_TIMEOUT_MIN_SECONDS..=RESOURCE_STAGE1_TASK_TIMEOUT_MAX_SECONDS)
        .contains(&value)
        || value % 60 != 0
    {
        return Err(invalid(
            "stage1_task_timeout_seconds",
            "must contain a bounded whole-minute complete-task watchdog duration",
        ));
    }
    Ok(())
}

fn validate_max_output_tokens(
    field: &'static str,
    value: u32,
) -> Result<(), ContractValidationError> {
    if !(RESOURCE_INDEX_MIN_MAX_OUTPUT_TOKENS..=RESOURCE_INDEX_MAX_MAX_OUTPUT_TOKENS)
        .contains(&value)
    {
        return Err(invalid(
            field,
            "must stay within the Resource Index output token range",
        ));
    }
    Ok(())
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_classifications_split_games_from_software_and_reconcile_legacy_catalogs() {
        let defaults = default_resource_index_classification_definitions();
        assert_eq!(
            defaults
                .iter()
                .map(|definition| definition.classification_id.as_str())
                .collect::<Vec<_>>(),
            vec![
                "resource.document",
                "resource.game",
                "resource.image",
                "resource.music",
                "resource.software",
                "resource.video",
            ]
        );
        let game = defaults
            .iter()
            .find(|definition| definition.classification_id == "resource.game")
            .expect("game classification");
        let software = defaults
            .iter()
            .find(|definition| definition.classification_id == "resource.software")
            .expect("software classification");
        assert!(game.explanation.contains("never route a game"));
        assert!(software.explanation.contains("not a game"));

        let mut legacy = defaults
            .iter()
            .filter(|definition| definition.classification_id != "resource.game")
            .cloned()
            .collect::<Vec<_>>();
        let legacy_software = legacy
            .iter_mut()
            .find(|definition| definition.classification_id == "resource.software")
            .expect("legacy software classification");
        legacy_software.display_name = "Software or game".to_owned();
        legacy_software.explanation =
            "Software packages and games indexed through static inspection without executing resource binaries."
                .to_owned();
        assert_eq!(
            reconcile_resource_index_classification_definitions(&legacy)
                .expect("legacy built-ins reconcile"),
            defaults
        );

        let mut custom = legacy;
        let custom_software = custom
            .iter_mut()
            .find(|definition| definition.classification_id == "resource.software")
            .expect("custom software classification");
        custom_software.display_name = "Operator software".to_owned();
        custom_software.explanation = "Operator-authored non-game software definition.".to_owned();
        custom.push(ResourceIndexClassificationDefinition {
            classification_id: "resource.game".to_owned(),
            display_name: "Operator game".to_owned(),
            explanation: "Operator-authored interactive game definition.".to_owned(),
        });
        custom.sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
        assert_eq!(
            reconcile_resource_index_classification_definitions(&custom)
                .expect("operator catalog remains authoritative"),
            custom
        );
    }

    fn port(port_id: &str, data_kind: ResourceIndexPipelineDataKind) -> ResourceIndexPipelinePort {
        ResourceIndexPipelinePort {
            port_id: port_id.to_owned(),
            data_kind,
            allow_multiple: false,
        }
    }

    fn node(
        node_id: &str,
        kind: ResourceIndexPipelineNodeKind,
        input_ports: Vec<ResourceIndexPipelinePort>,
        output_ports: Vec<ResourceIndexPipelinePort>,
    ) -> ResourceIndexPipelineNode {
        ResourceIndexPipelineNode {
            node_id: node_id.to_owned(),
            kind,
            title: node_id.to_owned(),
            description: format!("Execute {node_id}."),
            operation: format!("resource.index.{node_id}"),
            input_ports,
            output_ports,
            execution_binding: (kind == ResourceIndexPipelineNodeKind::Llm)
                .then_some(ResourceIndexModelBindingIntent::UseDefault),
            max_output_tokens: None,
            capability_hints: Vec::new(),
            activation_profiles: Vec::new(),
            field_contracts: Vec::new(),
        }
    }

    fn field() -> ResourceIndexPipelineFieldContract {
        ResourceIndexPipelineFieldContract {
            field_id: "canonical_title".to_owned(),
            display_name: "Canonical title".to_owned(),
            explanation: "The title by which the resource is officially identified.".to_owned(),
            filling_requirement:
                "Use the verified title; return explicit unknown when no reliable source exists."
                    .to_owned(),
            value_type: ResourceIndexPipelineFieldValueType::Text,
            cardinality: ResourceIndexPipelineFieldCardinality::Single,
            minimum_values: 1,
            maximum_values: 1,
            json_object_contract: None,
            scope: ResourceIndexPipelineFieldScope::ResourceItem,
            producer: ResourceIndexPipelineFieldProducer::Llm,
            unknown_policy: ResourceIndexPipelineUnknownPolicy::RequiredWhenUnverified,
            evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Required,
            index_projection: Default::default(),
            quality_rules: vec!["Do not infer a title from an unrelated folder name.".to_owned()],
            activation_profiles: Vec::new(),
        }
    }

    fn edge(
        from_node: &str,
        from_port: &str,
        to_node: &str,
        to_port: &str,
    ) -> ResourceIndexPipelineEdge {
        ResourceIndexPipelineEdge {
            from_node: from_node.to_owned(),
            from_port: from_port.to_owned(),
            to_node: to_node.to_owned(),
            to_port: to_port.to_owned(),
        }
    }

    fn applicability() -> ResourceIndexPipelineApplicability {
        ResourceIndexPipelineApplicability {
            classification_id: "resource.document".to_owned(),
            display_name: "Document study".to_owned(),
            description: "A document pipeline suitable for study.".to_owned(),
        }
    }

    fn profiles() -> Vec<ResourceIndexPipelineProfile> {
        vec![
            ResourceIndexPipelineProfile {
                profile_id: "quick".to_owned(),
                display_name: "Quick".to_owned(),
                description: "Fast facts for ordinary use.".to_owned(),
                audience_ids: vec!["general".to_owned()],
            },
            ResourceIndexPipelineProfile {
                profile_id: "study".to_owned(),
                display_name: "Study".to_owned(),
                description: "Identity and learning context for students.".to_owned(),
                audience_ids: vec!["student".to_owned()],
            },
            ResourceIndexPipelineProfile {
                profile_id: "research".to_owned(),
                display_name: "Research".to_owned(),
                description: "Evidence and long-form context for researchers.".to_owned(),
                audience_ids: vec!["researcher".to_owned()],
            },
        ]
    }

    fn definition() -> ResourceIndexPipelineDefinition {
        use ResourceIndexPipelineDataKind::{
            FolderSnapshot, ResourcePackageSemanticIndex, ResourceRootReference,
            ValidatedIndexDocument,
        };

        let mut interpretation = node(
            "interpret_resource",
            ResourceIndexPipelineNodeKind::Llm,
            vec![port("folder_snapshot", FolderSnapshot)],
            vec![port("semantic_index", ResourcePackageSemanticIndex)],
        );
        interpretation.field_contracts.push(field());
        ResourceIndexPipelineDefinition {
            schema_version: RESOURCE_INDEX_PIPELINE_SCHEMA_VERSION,
            package_id: "resource.index.builtin".to_owned(),
            package_version: 1,
            pipeline_version: 1,
            pipeline_id: "resource.index_pipeline.document_text".to_owned(),
            role: ResourceIndexPipelineRole::PublishedRoot,
            category: ResourceIndexPipelineCategory::DocumentText,
            applicability: applicability(),
            default_profile_id: "quick".to_owned(),
            profiles: profiles(),
            display_name: "Document and text".to_owned(),
            description: "Index a document-oriented resource package.".to_owned(),
            entry_node_id: RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID.to_owned(),
            terminal_node_id: RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID.to_owned(),
            nodes: vec![
                node(
                    RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
                    ResourceIndexPipelineNodeKind::Script,
                    vec![port("resource_root", ResourceRootReference)],
                    vec![port("folder_snapshot", FolderSnapshot)],
                ),
                interpretation,
                node(
                    "validate_index",
                    ResourceIndexPipelineNodeKind::Policy,
                    vec![port("semantic_index", ResourcePackageSemanticIndex)],
                    vec![port("validated_index", ValidatedIndexDocument)],
                ),
                node(
                    RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID,
                    ResourceIndexPipelineNodeKind::Commit,
                    vec![port("validated_index", ValidatedIndexDocument)],
                    vec![port(
                        "commit_receipt",
                        ResourceIndexPipelineDataKind::IndexCommitReceipt,
                    )],
                ),
            ],
            edges: vec![
                edge(
                    RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
                    "folder_snapshot",
                    "interpret_resource",
                    "folder_snapshot",
                ),
                edge(
                    "interpret_resource",
                    "semantic_index",
                    "validate_index",
                    "semantic_index",
                ),
                edge(
                    "validate_index",
                    "validated_index",
                    RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID,
                    "validated_index",
                ),
            ],
        }
    }

    fn catalog_from_definitions(
        mut pipelines: Vec<ResourceIndexPipelineDefinition>,
    ) -> ResourceIndexPipelineCatalog {
        pipelines.sort_by(|left, right| {
            left.package_id
                .cmp(&right.package_id)
                .then_with(|| left.package_version.cmp(&right.package_version))
                .then_with(|| left.pipeline_id.cmp(&right.pipeline_id))
                .then_with(|| left.pipeline_version.cmp(&right.pipeline_version))
        });
        let mut compiled_plans = pipelines
            .iter()
            .flat_map(|pipeline| {
                pipeline.profiles.iter().map(|profile| {
                    let mut plan = pipeline
                        .compile_for_profile(&profile.profile_id)
                        .expect("compiled profile");
                    plan.plan_hash = "0".repeat(64);
                    plan
                })
            })
            .collect::<Vec<_>>();
        sort_compiled_plans(&mut compiled_plans);
        ResourceIndexPipelineCatalog {
            generation: 1,
            pipelines,
            compiled_plans,
            registry_diagnostics: Vec::new(),
        }
    }

    #[test]
    fn published_root_accepts_typed_graph_and_compiles_deterministically() {
        let definition = definition();
        let compiled = definition.compile().expect("compiled plan");
        assert_eq!(compiled.steps.len(), definition.nodes.len());
        assert_eq!(
            compiled.steps[0].node_id,
            RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID
        );
        assert_eq!(
            compiled.steps.last().expect("terminal step").node_id,
            RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID
        );
        assert_eq!(compiled.steps[1].fields.len(), 1);
    }

    #[test]
    fn compiled_plan_freezes_classification_description_and_reads_historical_omission() {
        let definition = definition();
        let compiled = definition.compile().expect("compiled plan");
        assert_eq!(
            compiled.classification_description.as_str(),
            definition.applicability.description.as_str()
        );

        let mut historical = serde_json::to_value(compiled).expect("compiled plan JSON");
        historical
            .as_object_mut()
            .expect("compiled plan object")
            .remove("classification_description");
        let historical = serde_json::from_value::<ResourceIndexPipelineCompiledPlan>(historical)
            .expect("historical compiled plan");
        assert!(historical.classification_description.is_empty());
    }

    #[test]
    fn field_prompt_projection_keeps_the_atomic_contract_together() {
        let field = field();
        let prompt = field.prompt_projection();
        for expected in [
            "field_id: canonical_title",
            "display_name: Canonical title",
            "explanation: The title by which",
            "filling_requirement: Use the verified title",
            "value_type: text",
            "cardinality: single",
            "unknown_policy: required_when_unverified",
            "evidence_requirement: required",
            "index_projection: searchable",
            "quality_rules: Do not infer",
            "activation_profiles: all",
        ] {
            assert!(prompt.contains(expected), "missing {expected}");
        }
    }

    #[test]
    fn historical_field_contract_without_json_object_shape_still_deserializes() {
        let serialized = serde_json::to_value(field()).expect("field JSON");
        let mut historical = serialized.as_object().expect("field object").clone();
        historical.remove("json_object_contract");
        let historical = serde_json::from_value::<ResourceIndexPipelineFieldContract>(
            serde_json::Value::Object(historical),
        )
        .expect("historical field contract");
        assert!(historical.json_object_contract.is_none());
    }

    #[test]
    fn historical_searchable_projection_is_omitted_and_keeps_catalog_json_stable() {
        let legacy_json = serde_json::to_value(field()).expect("legacy field JSON");
        assert!(legacy_json.get("index_projection").is_none());

        let restored =
            serde_json::from_value::<ResourceIndexPipelineFieldContract>(legacy_json.clone())
                .expect("historical field contract");
        assert_eq!(
            restored.index_projection,
            ResourceIndexPipelineFieldIndexProjection::Searchable
        );
        assert_eq!(
            serde_json::to_value(&restored).expect("restored field JSON"),
            legacy_json
        );

        let mut reference_only = restored;
        reference_only.index_projection = ResourceIndexPipelineFieldIndexProjection::ReferenceOnly;
        assert_eq!(
            serde_json::to_value(reference_only)
                .expect("reference-only JSON")
                .get("index_projection")
                .and_then(serde_json::Value::as_str),
            Some("reference_only")
        );
    }

    #[test]
    fn json_object_field_requires_a_non_recursive_shape_only_for_object_values() {
        let mut object_field = field();
        object_field.value_type = ResourceIndexPipelineFieldValueType::JsonObject;
        assert!(object_field.validate().is_err());

        object_field.json_object_contract = Some(ResourceIndexPipelineJsonObjectContract {
            allow_additional_properties: false,
            properties: vec![ResourceIndexPipelineJsonObjectPropertyContract {
                property_id: "canonical_name".to_owned(),
                display_name: "Canonical name".to_owned(),
                explanation: "The verified name represented by this object.".to_owned(),
                filling_requirement: "Use one non-blank verified name.".to_owned(),
                value_type: ResourceIndexPipelineFieldValueType::Text,
                cardinality: ResourceIndexPipelineFieldCardinality::Single,
                minimum_values: 1,
                maximum_values: 1,
            }],
        });
        object_field.validate().expect("valid object shape");
        let projection = object_field.prompt_projection();
        for expected in [
            "json_object_contract:",
            "canonical_name",
            "Canonical name",
            "The verified name represented by this object.",
            "Use one non-blank verified name.",
        ] {
            assert!(projection.contains(expected), "missing {expected}");
        }

        object_field.value_type = ResourceIndexPipelineFieldValueType::Text;
        assert!(object_field.validate().is_err());

        object_field.value_type = ResourceIndexPipelineFieldValueType::JsonObject;
        object_field
            .json_object_contract
            .as_mut()
            .expect("object shape")
            .properties[0]
            .value_type = ResourceIndexPipelineFieldValueType::JsonObject;
        assert!(object_field.validate().is_err());
    }

    #[test]
    fn graph_rejects_port_type_mismatch_cycles_and_extra_sources() {
        let mut mismatch = definition();
        mismatch.nodes[1].input_ports[0].data_kind =
            ResourceIndexPipelineDataKind::ResourceItemEvidence;
        assert!(mismatch.validate().is_err());

        let mut cycle = definition();
        cycle.nodes[0].input_ports.clear();
        cycle.nodes[3].output_ports[0].allow_multiple = true;
        cycle.nodes[0].input_ports.push(port(
            "commit_receipt",
            ResourceIndexPipelineDataKind::IndexCommitReceipt,
        ));
        cycle.edges.push(edge(
            RESOURCE_INDEX_PIPELINE_TERMINAL_NODE_ID,
            "commit_receipt",
            RESOURCE_INDEX_PIPELINE_ENTRY_NODE_ID,
            "commit_receipt",
        ));
        assert!(cycle.validate().is_err());

        let mut extra_source = definition();
        extra_source.edges.remove(0);
        assert!(extra_source.validate().is_err());
    }

    #[test]
    fn published_root_rejects_extra_commit_authority() {
        let mut invalid = definition();
        invalid.nodes[2].kind = ResourceIndexPipelineNodeKind::Commit;
        invalid.nodes[2].operation = "resource.index.other_commit".to_owned();
        invalid.nodes[2].execution_binding = None;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn composable_item_pipeline_may_omit_llm_and_cannot_commit() {
        let mut item = ResourceIndexPipelineDefinition {
            role: ResourceIndexPipelineRole::ResourceItem,
            entry_node_id: "read_item_facts".to_owned(),
            terminal_node_id: "validate_item".to_owned(),
            nodes: vec![
                node(
                    "read_item_facts",
                    ResourceIndexPipelineNodeKind::Script,
                    vec![port(
                        "resolved_items",
                        ResourceIndexPipelineDataKind::ResolvedResourceItems,
                    )],
                    vec![port(
                        "technical_facts",
                        ResourceIndexPipelineDataKind::ResourceItemTechnicalFacts,
                    )],
                ),
                node(
                    "validate_item",
                    ResourceIndexPipelineNodeKind::Policy,
                    vec![port(
                        "technical_facts",
                        ResourceIndexPipelineDataKind::ResourceItemTechnicalFacts,
                    )],
                    vec![port(
                        "semantic_index",
                        ResourceIndexPipelineDataKind::ResourceItemSemanticIndex,
                    )],
                ),
            ],
            edges: vec![edge(
                "read_item_facts",
                "technical_facts",
                "validate_item",
                "technical_facts",
            )],
            ..definition()
        };
        assert!(item.validate().is_ok());

        item.nodes[1].kind = ResourceIndexPipelineNodeKind::Commit;
        assert!(item.validate().is_err());
    }

    #[test]
    fn llm_binding_is_explicitly_default_or_channel_model() {
        let mut valid = definition();
        {
            let llm = valid
                .nodes
                .iter_mut()
                .find(|node| node.kind == ResourceIndexPipelineNodeKind::Llm)
                .expect("LLM node");
            llm.execution_binding = Some(ResourceIndexModelBindingIntent::Explicit {
                channel_id: "openai-compatible".to_owned(),
                model_id: "research-model".to_owned(),
            });
        }
        assert!(valid.validate().is_ok());

        valid
            .nodes
            .iter_mut()
            .find(|node| node.kind == ResourceIndexPipelineNodeKind::Llm)
            .expect("LLM node")
            .execution_binding = None;
        assert!(valid.validate().is_err());
    }

    #[test]
    fn catalog_binds_pipeline_id_to_one_package_and_classification_across_versions() {
        let first = definition();
        let mut next_version = first.clone();
        next_version.package_version += 1;
        next_version.pipeline_version += 1;
        catalog_from_definitions(vec![first.clone(), next_version])
            .validate()
            .expect("one logical pipeline may publish multiple versions");

        let mut package_rebind = first.clone();
        package_rebind.package_id = "resource.index.other_package".to_owned();
        package_rebind.pipeline_version += 1;
        assert!(
            catalog_from_definitions(vec![first.clone(), package_rebind])
                .validate()
                .is_err()
        );

        let mut classification_rebind = first.clone();
        classification_rebind.applicability.classification_id = "resource.dataset".to_owned();
        classification_rebind.pipeline_version += 1;
        assert!(
            catalog_from_definitions(vec![first, classification_rebind])
                .validate()
                .is_err()
        );
    }

    #[test]
    fn catalog_allows_same_classification_and_pipeline_id_versions() {
        let first = definition();
        let mut same_classification = definition();
        same_classification.pipeline_id = "resource.index_pipeline.document_research".to_owned();
        let mut next_version = first.clone();
        next_version.pipeline_version = 2;
        let mut catalog = catalog_from_definitions(vec![same_classification, next_version, first]);
        catalog.validate().expect("compiled catalog");
        assert_eq!(catalog.pipelines.len(), 3);
        assert_eq!(catalog.compiled_plans.len(), 9);

        catalog.registry_diagnostics = vec![ResourceIndexPipelineRegistryDiagnostic {
            file_name: format!("{}.pipeline.json", "管道".repeat(100)),
            code: "resource.index_pipeline_definition_invalid".to_owned(),
        }];
        catalog
            .validate()
            .expect("bounded Unicode file name remains reportable");

        catalog.registry_diagnostics = (0..RESOURCE_INDEX_PIPELINE_MAX_REGISTRY_DIAGNOSTICS)
            .map(|index| ResourceIndexPipelineRegistryDiagnostic {
                file_name: format!("rejected-{index:03}.pipeline.json"),
                code: "resource.index_pipeline_definition_invalid".to_owned(),
            })
            .collect();
        catalog.validate().expect("bounded diagnostics");
        catalog
            .registry_diagnostics
            .push(ResourceIndexPipelineRegistryDiagnostic {
                file_name: "rejected-overflow.pipeline.json".to_owned(),
                code: "resource.index_pipeline_definition_invalid".to_owned(),
            });
        assert!(catalog.validate().is_err());

        catalog.registry_diagnostics = vec![
            ResourceIndexPipelineRegistryDiagnostic {
                file_name: "duplicate.pipeline.json".to_owned(),
                code: "resource.index_pipeline_definition_invalid".to_owned(),
            },
            ResourceIndexPipelineRegistryDiagnostic {
                file_name: "duplicate.pipeline.json".to_owned(),
                code: "resource.index_pipeline_definition_invalid".to_owned(),
            },
        ];
        assert!(catalog.validate().is_err());
    }
}
