use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::{
    RESOURCE_STAGE2_MAX_CATALOG_ENTRIES, RESOURCE_STAGE2_MAX_EDGES, RESOURCE_STAGE2_MAX_FIELDS,
    RESOURCE_STAGE2_MAX_NODES, RESOURCE_STAGE2_MAX_PROMPT_TASK_BYTES, RESOURCE_STAGE2_SCHEMA_ID,
    RESOURCE_STAGE2_SCHEMA_VERSION, ResourceIndexClassificationDefinition,
    ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldContract,
    ResourceIndexPipelineFieldProducer, ResourceIndexPipelineNodeKind,
    ResourceIndexPipelineUnknownPolicy, ResourceStage2ClassificationCatalogAggregate,
    ResourceStage2LegacyClassificationMapping, ResourceStage2PipelineCatalogAggregate,
    ResourceStage2PipelineNode, ResourceStage2PipelineNodeConfig, ResourceStage2PipelineVersion,
    resource_index_schema_manifest_sha256,
};

use super::Stage2DomainError;

pub use yichen_contracts::RESOURCE_STAGE2_PUBLICATION_STAGE_ID;

pub const RESOURCE_STAGE1_PUBLICATION_STAGE_ID: &str = "resource.index.stage1";

/// Publishes one direct task-text revision while retaining the exact version
/// frozen by sessions that have already started.
pub fn revise_stage2_pipeline_prompt_goal(
    catalog: &ResourceStage2PipelineCatalogAggregate,
    pipeline_id: &str,
    pipeline_version: u64,
    prompt_entry_id: &str,
    task_template: &str,
    published_at_unix_ms: u64,
) -> Result<ResourceStage2PipelineCatalogAggregate, Stage2DomainError> {
    let task_template = task_template.trim();
    if pipeline_id.trim().is_empty()
        || pipeline_version == 0
        || prompt_entry_id.trim().is_empty()
        || task_template.is_empty()
        || task_template.len() > RESOURCE_STAGE2_MAX_PROMPT_TASK_BYTES
        || task_template.chars().any(|value| value == '\0')
        || published_at_unix_ms == 0
    {
        return Err(Stage2DomainError::validation(
            "Stage 2 task prompt revision is invalid",
        ));
    }
    if !catalog.bindings.iter().any(|binding| {
        binding.stage_id == RESOURCE_STAGE2_PUBLICATION_STAGE_ID
            && binding.pipeline_id == pipeline_id
            && binding.pipeline_version == pipeline_version
    }) {
        return Err(Stage2DomainError::conflict(
            "Stage 2 pipeline binding changed before the task prompt was saved",
        ));
    }

    let mut next = catalog.clone();
    let entry = next
        .pipelines
        .iter_mut()
        .find(|entry| entry.pipeline_id == pipeline_id)
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 pipeline is missing"))?;
    let source = entry
        .versions
        .iter()
        .find(|version| version.version == pipeline_version)
        .cloned()
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 pipeline version is missing"))?;
    let current_prompt = source
        .prompts
        .iter()
        .find(|prompt| prompt.prompt_entry_id == prompt_entry_id)
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 task prompt is missing"))?;
    if current_prompt.goal == task_template {
        return Ok(next);
    }

    let next_pipeline_version = entry
        .versions
        .last()
        .map(|version| version.version)
        .unwrap_or_default()
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::validation("Stage 2 pipeline version overflow"))?;
    let mut revised = source;
    revised.version = next_pipeline_version;
    revised.published_at_unix_ms = published_at_unix_ms;
    let revised_prompt = revised
        .prompts
        .iter_mut()
        .find(|prompt| prompt.prompt_entry_id == prompt_entry_id)
        .ok_or_else(|| Stage2DomainError::not_found("Stage 2 task prompt is missing"))?;
    revised_prompt.goal = task_template.to_owned();
    entry.versions.push(revised);
    for binding in &mut next.bindings {
        if binding.stage_id == RESOURCE_STAGE2_PUBLICATION_STAGE_ID
            && binding.pipeline_id == pipeline_id
            && binding.pipeline_version == pipeline_version
        {
            binding.pipeline_version = next_pipeline_version;
        }
    }
    next.generation = next
        .generation
        .checked_add(1)
        .ok_or_else(|| Stage2DomainError::validation("Stage 2 pipeline generation overflow"))?;
    validate_stage2_pipeline_catalog_for_storage(&next)?;
    Ok(next)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStage2Pipeline {
    pub requested_classification_id: String,
    pub classification_catalog_version: u64,
    pub classification: ResourceIndexClassificationDefinition,
    pub pipeline_id: String,
    pub pipeline: ResourceStage2PipelineVersion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage2ClassificationOptionTone {
    Normal,
    LegacyBlue,
}

/// Stage-neutral read projection for Stage 1 classification choice and future
/// Stage 3 routing. `display_text` always uses `分类：分类说明`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stage2ClassificationOption {
    pub classification_id: String,
    pub current_classification_id: String,
    pub classification: String,
    pub explanation: String,
    pub display_text: String,
    pub tone: Stage2ClassificationOptionTone,
}

pub fn stage2_classification_options(
    classifications: &ResourceStage2ClassificationCatalogAggregate,
) -> Result<Vec<Stage2ClassificationOption>, Stage2DomainError> {
    classifications
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    let current = classifications
        .versions
        .last()
        .ok_or_else(|| Stage2DomainError::not_found("classification catalog has no version"))?;
    validate_classification_set(&current.definitions, &current.legacy_mappings)?;
    let definitions = current
        .definitions
        .iter()
        .map(|definition| (definition.classification_id.as_str(), definition))
        .collect::<BTreeMap<_, _>>();
    let mut options = current
        .definitions
        .iter()
        .map(|definition| Stage2ClassificationOption {
            classification_id: definition.classification_id.clone(),
            current_classification_id: definition.classification_id.clone(),
            classification: definition.display_name.clone(),
            explanation: definition.explanation.clone(),
            display_text: format!("{}：{}", definition.display_name, definition.explanation),
            tone: Stage2ClassificationOptionTone::Normal,
        })
        .collect::<Vec<_>>();
    for mapping in &current.legacy_mappings {
        let target = definitions
            .get(mapping.current_classification_id.as_str())
            .ok_or_else(|| Stage2DomainError::validation("legacy mapping target is missing"))?;
        let explanation = format!(
            "已过期；按“{}”继续读取。{}",
            target.display_name, mapping.note
        );
        options.push(Stage2ClassificationOption {
            classification_id: mapping.legacy_classification_id.clone(),
            current_classification_id: mapping.current_classification_id.clone(),
            classification: mapping.legacy_classification_id.clone(),
            display_text: format!("{}：{}", mapping.legacy_classification_id, explanation),
            explanation,
            tone: Stage2ClassificationOptionTone::LegacyBlue,
        });
    }
    options.sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
    Ok(options)
}

pub fn validate_stage2_catalogs(
    classifications: &ResourceStage2ClassificationCatalogAggregate,
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> Result<(), Stage2DomainError> {
    validate_stage2_classification_catalog_for_storage(classifications)?;
    validate_stage2_pipeline_catalog_for_storage(pipelines)?;

    let latest_classifications = &classifications
        .versions
        .last()
        .ok_or_else(|| Stage2DomainError::validation("classification catalog is empty"))?
        .definitions;
    let definition_ids = latest_classifications
        .iter()
        .map(|definition| definition.classification_id.as_str())
        .collect::<BTreeSet<_>>();

    for binding in &pipelines.bindings {
        if !definition_ids.contains(binding.classification_id.as_str()) {
            return Err(Stage2DomainError::validation(format!(
                "pipeline binding references unknown classification {}",
                binding.classification_id
            )));
        }
        let version = bound_pipeline_version(pipelines, binding)?;
        if !version
            .output_manifest
            .classification_definitions
            .iter()
            .any(|definition| definition.classification_id == binding.classification_id)
        {
            return Err(Stage2DomainError::validation(format!(
                "pipeline {} output manifest does not include bound classification {}",
                binding.pipeline_id, binding.classification_id
            )));
        }
    }
    Ok(())
}

/// Validates the published classification side independently. Drafts are
/// deliberately storage-valid even while incomplete; publish-time promotion
/// must still pass the full current-classification checks below.
pub fn validate_stage2_classification_catalog_for_storage(
    classifications: &ResourceStage2ClassificationCatalogAggregate,
) -> Result<(), Stage2DomainError> {
    classifications
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    let mut prior_catalog_version = 0;
    for version in &classifications.versions {
        if version.version <= prior_catalog_version || version.published_at_unix_ms == 0 {
            return Err(Stage2DomainError::validation(
                "classification catalog versions must be positive and strictly increasing",
            ));
        }
        prior_catalog_version = version.version;
    }
    let current = classifications
        .versions
        .last()
        .ok_or_else(|| Stage2DomainError::validation("classification catalog is empty"))?;
    validate_classification_set(&current.definitions, &current.legacy_mappings)?;
    if let Some(draft) = &classifications.draft {
        if draft.revision == 0
            || draft.updated_by_run_id.trim().is_empty()
            || draft.definitions.len() > RESOURCE_STAGE2_MAX_CATALOG_ENTRIES
            || draft.legacy_mappings.len() > RESOURCE_STAGE2_MAX_CATALOG_ENTRIES
        {
            return Err(Stage2DomainError::validation(
                "classification catalog draft exceeds its storage boundary",
            ));
        }
    }
    Ok(())
}

/// Validates one pipeline aggregate without requiring the classification
/// aggregate to exist yet. Only currently bound published versions are deeply
/// executable; historical unbound versions remain readable under their old
/// contract, while an incomplete draft can be saved and diagnosed separately.
pub fn validate_stage2_pipeline_catalog_for_storage(
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> Result<(), Stage2DomainError> {
    pipelines
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    let mut binding_keys = BTreeSet::new();
    for entry in &pipelines.pipelines {
        if let Some(draft) = &entry.draft {
            let content = &draft.content;
            if draft.revision == 0
                || draft.updated_by_run_id.trim().is_empty()
                || content.nodes.len() > RESOURCE_STAGE2_MAX_NODES
                || content.edges.len() > RESOURCE_STAGE2_MAX_EDGES
                || content.output_manifest.field_definitions.len() > RESOURCE_STAGE2_MAX_FIELDS
                || content.prompts.len() > RESOURCE_STAGE2_MAX_NODES
                || content.annotations.len() > RESOURCE_STAGE2_MAX_NODES
            {
                return Err(Stage2DomainError::validation(format!(
                    "pipeline {} draft exceeds its storage boundary",
                    entry.pipeline_id
                )));
            }
        }
    }
    for binding in &pipelines.bindings {
        if binding.stage_id != RESOURCE_STAGE2_PUBLICATION_STAGE_ID {
            return Err(Stage2DomainError::validation(
                "the Stage 2 pipeline catalog cannot bind another stage",
            ));
        }
        if !binding_keys.insert((
            binding.classification_id.as_str(),
            binding.stage_id.as_str(),
        )) {
            return Err(Stage2DomainError::validation(format!(
                "classification {} has more than one Stage 2 pipeline binding",
                binding.classification_id
            )));
        }
        // Only versions eligible for new work must satisfy today's graph
        // rules. Older unbound versions remain readable even when a later
        // contract would reject their historical shape.
        validate_stage2_pipeline(bound_pipeline_version(pipelines, binding)?)?;
    }
    Ok(())
}

/// Aggregates every field currently owned by Stage 2 classification pipelines.
/// This is the read-only source for the pipeline field-management table.
pub fn stage2_all_pipeline_fields(
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> Result<Vec<ResourceIndexPipelineFieldContract>, Stage2DomainError> {
    validate_stage2_pipeline_catalog_for_storage(pipelines)?;
    let mut fields = BTreeMap::<String, ResourceIndexPipelineFieldContract>::new();
    for binding in &pipelines.bindings {
        let version = bound_pipeline_version(pipelines, binding)?;
        for field in &version.output_manifest.field_definitions {
            fields.insert(field.field_id.clone(), field.clone());
        }
    }
    Ok(fields.into_values().collect())
}

/// Validates the Stage 2 processing bindings against the classification
/// definitions published by Stage 1. Stage 2 owns pipelines, never a second
/// classification catalog: every published Stage 1 ID must have exactly one
/// exact binding and no extra binding may invent another category.
pub fn validate_stage2_pipeline_coverage_for_stage1(
    stage1_definitions: &[ResourceIndexClassificationDefinition],
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> Result<(), Stage2DomainError> {
    validate_stage2_pipeline_catalog_for_storage(pipelines)?;
    if stage1_definitions.is_empty() {
        return Err(Stage2DomainError::validation(
            "published Stage 1 classification catalog is empty",
        ));
    }
    let mut definitions = BTreeMap::new();
    for definition in stage1_definitions {
        definition
            .validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        if definitions
            .insert(definition.classification_id.as_str(), definition)
            .is_some()
        {
            return Err(Stage2DomainError::validation(format!(
                "published Stage 1 classification {} is duplicated",
                definition.classification_id
            )));
        }
    }
    let binding_ids = pipelines
        .bindings
        .iter()
        .map(|binding| binding.classification_id.as_str())
        .collect::<BTreeSet<_>>();
    let definition_ids = definitions.keys().copied().collect::<BTreeSet<_>>();
    if binding_ids != definition_ids {
        let missing = definition_ids
            .difference(&binding_ids)
            .copied()
            .collect::<Vec<_>>();
        let extra = binding_ids
            .difference(&definition_ids)
            .copied()
            .collect::<Vec<_>>();
        return Err(Stage2DomainError::validation(format!(
            "Stage 2 binding coverage does not match Stage 1 (missing: {}; extra: {})",
            missing.join(", "),
            extra.join(", ")
        )));
    }
    let mut bound_pipeline_versions = BTreeSet::new();
    for binding in &pipelines.bindings {
        if !bound_pipeline_versions.insert((binding.pipeline_id.as_str(), binding.pipeline_version))
        {
            return Err(Stage2DomainError::validation(format!(
                "pipeline {} version {} is bound to more than one Stage 1 classification",
                binding.pipeline_id, binding.pipeline_version
            )));
        }
        let definition = definitions
            .get(binding.classification_id.as_str())
            .ok_or_else(|| Stage2DomainError::validation("Stage 2 binding is not in Stage 1"))?;
        let pipeline = bound_pipeline_version(pipelines, binding)?;
        if pipeline.output_manifest.classification_definitions.len() != 1
            || pipeline.output_manifest.classification_definitions[0].classification_id
                != definition.classification_id
        {
            return Err(Stage2DomainError::validation(format!(
                "pipeline {} does not declare the bound Stage 1 ID {}",
                binding.pipeline_id, binding.classification_id
            )));
        }
    }
    Ok(())
}

/// Stable compatibility key stored in the legacy numeric session column. The
/// authoritative Stage 1 version remains the full schema-manifest digest that
/// is frozen separately on the session.
pub fn stage1_classification_catalog_version_key(
    schema_manifest_sha256: &str,
) -> Result<u64, Stage2DomainError> {
    if schema_manifest_sha256.len() != 64
        || !schema_manifest_sha256
            .bytes()
            .all(|value| value.is_ascii_hexdigit() && !value.is_ascii_uppercase())
    {
        return Err(Stage2DomainError::validation(
            "Stage 1 schema manifest digest is invalid",
        ));
    }
    let prefix = u64::from_str_radix(&schema_manifest_sha256[..16], 16)
        .map_err(|_| Stage2DomainError::validation("Stage 1 schema digest is invalid"))?;
    // The legacy database column is a signed bigint. Preserve all previously
    // representable 63-bit keys while deterministically folding high hashes.
    Ok((prefix & 0x7fff_ffff_ffff_ffff).max(1))
}

/// Resolves a new Stage 2 session directly from a definition frozen by the
/// published Stage 1 source. No legacy mapping or Stage 2 classification
/// aggregate participates in this path.
pub fn resolve_stage2_pipeline_for_stage1(
    stage1_definition: &ResourceIndexClassificationDefinition,
    stage1_catalog_version_key: u64,
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> Result<ResolvedStage2Pipeline, Stage2DomainError> {
    if stage1_catalog_version_key == 0 {
        return Err(Stage2DomainError::validation(
            "Stage 1 classification version key must be positive",
        ));
    }
    stage1_definition
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    validate_stage2_pipeline_catalog_for_storage(pipelines)?;
    let mut bindings = pipelines.bindings.iter().filter(|binding| {
        binding.stage_id == RESOURCE_STAGE2_PUBLICATION_STAGE_ID
            && binding.classification_id == stage1_definition.classification_id
    });
    let binding = bindings.next().ok_or_else(|| {
        Stage2DomainError::not_found("Stage 1 classification has no Stage 2 binding")
    })?;
    if bindings.next().is_some() {
        return Err(Stage2DomainError::validation(
            "Stage 1 classification has more than one Stage 2 binding",
        ));
    }
    let pipeline = materialize_stage2_pipeline_for_stage1(
        bound_pipeline_version(pipelines, binding)?,
        stage1_definition,
    )?;
    Ok(ResolvedStage2Pipeline {
        requested_classification_id: stage1_definition.classification_id.clone(),
        classification_catalog_version: stage1_catalog_version_key,
        classification: stage1_definition.clone(),
        pipeline_id: binding.pipeline_id.clone(),
        pipeline,
    })
}

/// Builds the effective immutable pipeline used by one session. The stored
/// pipeline catalog owns graph/field/prompt structure only; the classification
/// definition is injected from the published Stage 1 source and the effective
/// manifest digest is recomputed deterministically.
pub fn materialize_stage2_pipeline_for_stage1(
    pipeline: &ResourceStage2PipelineVersion,
    stage1_definition: &ResourceIndexClassificationDefinition,
) -> Result<ResourceStage2PipelineVersion, Stage2DomainError> {
    if pipeline.output_manifest.classification_definitions.len() != 1
        || pipeline.output_manifest.classification_definitions[0].classification_id
            != stage1_definition.classification_id
    {
        return Err(Stage2DomainError::validation(
            "pipeline does not declare the bound Stage 1 classification ID",
        ));
    }
    let mut effective = pipeline.clone();
    effective.output_manifest.classification_definitions = vec![stage1_definition.clone()];
    effective.output_manifest.schema_manifest_sha256 = "0".repeat(64);
    effective.output_manifest.schema_manifest_sha256 =
        resource_index_schema_manifest_sha256(&effective.output_manifest)
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    effective.output_schema_manifest_sha256 =
        effective.output_manifest.schema_manifest_sha256.clone();
    validate_stage2_pipeline(&effective)?;
    Ok(effective)
}

fn bound_pipeline_version<'a>(
    pipelines: &'a ResourceStage2PipelineCatalogAggregate,
    binding: &yichen_contracts::ResourceStage2PipelineBinding,
) -> Result<&'a ResourceStage2PipelineVersion, Stage2DomainError> {
    let entry = pipelines
        .pipelines
        .iter()
        .find(|entry| entry.pipeline_id == binding.pipeline_id)
        .ok_or_else(|| {
            Stage2DomainError::validation(format!(
                "pipeline binding references unknown pipeline {}",
                binding.pipeline_id
            ))
        })?;
    entry
        .versions
        .iter()
        .find(|version| version.version == binding.pipeline_version)
        .ok_or_else(|| {
            Stage2DomainError::validation(format!(
                "pipeline binding references missing version {} of {}",
                binding.pipeline_version, binding.pipeline_id
            ))
        })
}

pub fn resolve_stage2_pipeline(
    classifications: &ResourceStage2ClassificationCatalogAggregate,
    pipelines: &ResourceStage2PipelineCatalogAggregate,
    requested_classification_id: &str,
) -> Result<ResolvedStage2Pipeline, Stage2DomainError> {
    validate_stage2_catalogs(classifications, pipelines)?;
    let current = classifications
        .versions
        .last()
        .ok_or_else(|| Stage2DomainError::not_found("classification catalog has no version"))?;
    let canonical_id = if current
        .definitions
        .iter()
        .any(|definition| definition.classification_id == requested_classification_id)
    {
        requested_classification_id
    } else {
        current
            .legacy_mappings
            .iter()
            .find(|mapping| mapping.legacy_classification_id == requested_classification_id)
            .map(|mapping| mapping.current_classification_id.as_str())
            .ok_or_else(|| {
                Stage2DomainError::not_found(format!(
                    "classification {requested_classification_id} is not in the current catalog"
                ))
            })?
    };
    let classification = current
        .definitions
        .iter()
        .find(|definition| definition.classification_id == canonical_id)
        .cloned()
        .ok_or_else(|| Stage2DomainError::not_found("legacy classification target is missing"))?;
    let binding = pipelines
        .bindings
        .iter()
        .find(|binding| {
            binding.stage_id == RESOURCE_STAGE2_PUBLICATION_STAGE_ID
                && binding.classification_id == canonical_id
        })
        .ok_or_else(|| Stage2DomainError::not_found("classification has no Stage 2 binding"))?;
    let entry = pipelines
        .pipelines
        .iter()
        .find(|entry| entry.pipeline_id == binding.pipeline_id)
        .ok_or_else(|| Stage2DomainError::not_found("bound pipeline is missing"))?;
    let pipeline = entry
        .versions
        .iter()
        .find(|version| version.version == binding.pipeline_version)
        .cloned()
        .ok_or_else(|| Stage2DomainError::not_found("bound pipeline version is missing"))?;
    Ok(ResolvedStage2Pipeline {
        requested_classification_id: requested_classification_id.to_owned(),
        classification_catalog_version: current.version,
        classification,
        pipeline_id: binding.pipeline_id.clone(),
        pipeline,
    })
}

pub fn validate_stage2_pipeline(
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<(), Stage2DomainError> {
    pipeline
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    if pipeline.output_manifest.stage_id != RESOURCE_STAGE2_PUBLICATION_STAGE_ID
        || pipeline.output_manifest.schema_id != RESOURCE_STAGE2_SCHEMA_ID
        || pipeline.output_manifest.schema_version != u64::from(RESOURCE_STAGE2_SCHEMA_VERSION)
    {
        return Err(Stage2DomainError::validation(
            "output manifest must identify the Stage 2 publication schema",
        ));
    }
    if pipeline.display_name.trim().is_empty() || pipeline.description.trim().is_empty() {
        return Err(Stage2DomainError::validation(
            "pipeline display name and description must not be empty",
        ));
    }

    let mut prompt_ids = BTreeSet::new();
    for prompt in &pipeline.prompts {
        if prompt.prompt_entry_id.trim().is_empty()
            || prompt.goal.trim().is_empty()
            || !prompt_ids.insert(prompt.prompt_entry_id.as_str())
        {
            return Err(Stage2DomainError::validation(
                "prompt IDs must be unique and each prompt needs a goal",
            ));
        }
    }

    let node_by_id = pipeline
        .nodes
        .iter()
        .map(|node| (node.node_id.as_str(), node))
        .collect::<BTreeMap<_, _>>();
    let mut fixed_inputs = Vec::new();
    let mut completions = Vec::new();
    let mut produced_fields = BTreeMap::<&str, &str>::new();
    let manifest_fields = pipeline
        .output_manifest
        .field_definitions
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<BTreeMap<_, _>>();

    for node in &pipeline.nodes {
        if !node.position.x.is_finite() || !node.position.y.is_finite() {
            return Err(Stage2DomainError::validation(format!(
                "node {} has a non-finite canvas position",
                node.node_id
            )));
        }
        validate_ports(node)?;
        match &node.config {
            ResourceStage2PipelineNodeConfig::FixedInput => {
                fixed_inputs.push(node.node_id.as_str());
                if !node.input_ports.is_empty() {
                    return Err(Stage2DomainError::validation(
                        "fixed input entry cannot expose input ports",
                    ));
                }
            }
            ResourceStage2PipelineNodeConfig::PromptStep { prompt_entry_id } => {
                if !prompt_ids.contains(prompt_entry_id.as_str()) {
                    return Err(Stage2DomainError::validation(format!(
                        "node {} references missing prompt {}",
                        node.node_id, prompt_entry_id
                    )));
                }
            }
            ResourceStage2PipelineNodeConfig::FinalVerification { prompt_entry_id } => {
                if !prompt_ids.contains(prompt_entry_id.as_str()) {
                    return Err(Stage2DomainError::validation(format!(
                        "final verification references missing prompt {prompt_entry_id}"
                    )));
                }
                if !node.output_field_ids.is_empty() {
                    return Err(Stage2DomainError::validation(
                        "final verification checks locked candidates and must not produce fields",
                    ));
                }
            }
            ResourceStage2PipelineNodeConfig::Completion => {
                completions.push(node.node_id.as_str());
                if !node.output_field_ids.is_empty() || !node.output_ports.is_empty() {
                    return Err(Stage2DomainError::validation(
                        "completion node must not produce fields or output ports",
                    ));
                }
            }
            ResourceStage2PipelineNodeConfig::InternalScript { .. }
            | ResourceStage2PipelineNodeConfig::PolicyGate { .. } => {}
        }
        if matches!(&node.config, ResourceStage2PipelineNodeConfig::FixedInput)
            && !node.output_field_ids.is_empty()
        {
            return Err(Stage2DomainError::validation(
                "fixed input node must not produce Stage 2 fields",
            ));
        }
        for field_id in &node.output_field_ids {
            let field = manifest_fields.get(field_id.as_str()).ok_or_else(|| {
                Stage2DomainError::validation(format!(
                    "node {} produces field {} outside the output manifest",
                    node.node_id, field_id
                ))
            })?;
            if let Some(prior_node) =
                produced_fields.insert(field_id.as_str(), node.node_id.as_str())
            {
                return Err(Stage2DomainError::validation(format!(
                    "field {field_id} has two producers: {prior_node} and {}",
                    node.node_id
                )));
            }
            let expected_producer = producer_for_node_kind(node.kind).ok_or_else(|| {
                Stage2DomainError::validation("commit nodes cannot produce output fields")
            })?;
            if field.producer != expected_producer {
                return Err(Stage2DomainError::validation(format!(
                    "field {field_id} producer does not match node {}",
                    node.node_id
                )));
            }
        }
    }
    if fixed_inputs.as_slice() != [pipeline.entry_node_id.as_str()] {
        return Err(Stage2DomainError::validation(
            "pipeline must have exactly one fixed input and it must be the entry node",
        ));
    }
    if completions.as_slice() != [pipeline.terminal_node_id.as_str()] {
        return Err(Stage2DomainError::validation(
            "pipeline must have exactly one completion node and it must be terminal",
        ));
    }
    for field_id in manifest_fields.keys() {
        if !produced_fields.contains_key(field_id) {
            return Err(Stage2DomainError::validation(format!(
                "manifest field {field_id} has no producer"
            )));
        }
    }

    let graph = validate_edges(pipeline, &node_by_id)?;
    validate_reachability(pipeline, &graph)?;
    let _ = stage2_topological_order(pipeline)?;
    validate_annotations(pipeline, &node_by_id)?;
    Ok(())
}

pub fn stage2_topological_order(
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<Vec<String>, Stage2DomainError> {
    let mut indegree = pipeline
        .nodes
        .iter()
        .map(|node| (node.node_id.clone(), 0_usize))
        .collect::<BTreeMap<_, _>>();
    let mut forward = BTreeMap::<String, Vec<String>>::new();
    for edge in &pipeline.edges {
        let degree = indegree.get_mut(&edge.to_node).ok_or_else(|| {
            Stage2DomainError::validation(format!("edge target {} is missing", edge.to_node))
        })?;
        *degree += 1;
        if !indegree.contains_key(&edge.from_node) {
            return Err(Stage2DomainError::validation(format!(
                "edge source {} is missing",
                edge.from_node
            )));
        }
        forward
            .entry(edge.from_node.clone())
            .or_default()
            .push(edge.to_node.clone());
    }
    for successors in forward.values_mut() {
        successors.sort();
        successors.dedup();
    }
    let mut ready = indegree
        .iter()
        .filter_map(|(node_id, degree)| (*degree == 0).then_some(node_id.clone()))
        .collect::<BTreeSet<_>>();
    let mut ordered = Vec::with_capacity(pipeline.nodes.len());
    while let Some(node_id) = ready.pop_first() {
        ordered.push(node_id.clone());
        if let Some(successors) = forward.get(&node_id) {
            for successor in successors {
                let degree = indegree
                    .get_mut(successor)
                    .ok_or_else(|| Stage2DomainError::validation("edge target disappeared"))?;
                *degree -= 1;
                if *degree == 0 {
                    ready.insert(successor.clone());
                }
            }
        }
    }
    if ordered.len() != pipeline.nodes.len() {
        return Err(Stage2DomainError::validation(
            "pipeline graph must be acyclic",
        ));
    }
    Ok(ordered)
}

pub fn validate_stage2_field_values(
    contract: &ResourceIndexPipelineFieldContract,
    values: &[Value],
) -> Result<(), Stage2DomainError> {
    contract
        .validate()
        .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
    if values.is_empty() {
        if contract.unknown_policy == ResourceIndexPipelineUnknownPolicy::Forbidden
            && contract.minimum_values > 0
        {
            return Err(Stage2DomainError::validation(format!(
                "field {} requires at least one value",
                contract.field_id
            )));
        }
        return Ok(());
    }
    let projection = match contract.cardinality {
        ResourceIndexPipelineFieldCardinality::Single if values.len() == 1 => values[0].clone(),
        ResourceIndexPipelineFieldCardinality::Single => {
            return Err(Stage2DomainError::validation(format!(
                "field {} requires exactly one value",
                contract.field_id
            )));
        }
        ResourceIndexPipelineFieldCardinality::Multiple => Value::Array(values.to_vec()),
    };
    crate::pipeline_field_io::validate_stage1_field_value(&projection, contract).map_err(|paths| {
        Stage2DomainError::validation(format!(
            "field {} violates its value contract at {}",
            contract.field_id,
            paths.join(", ")
        ))
    })
}

struct ValidatedGraph<'a> {
    forward: BTreeMap<&'a str, Vec<&'a str>>,
    reverse: BTreeMap<&'a str, Vec<&'a str>>,
}

fn validate_edges<'a>(
    pipeline: &'a ResourceStage2PipelineVersion,
    nodes: &BTreeMap<&'a str, &'a ResourceStage2PipelineNode>,
) -> Result<ValidatedGraph<'a>, Stage2DomainError> {
    let mut edge_keys = BTreeSet::new();
    let mut input_counts = BTreeMap::<(&str, &str), usize>::new();
    let mut output_counts = BTreeMap::<(&str, &str), usize>::new();
    let mut forward = BTreeMap::<&str, Vec<&str>>::new();
    let mut reverse = BTreeMap::<&str, Vec<&str>>::new();
    for edge in &pipeline.edges {
        edge.validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        if !edge_keys.insert((
            edge.from_node.as_str(),
            edge.from_port.as_str(),
            edge.to_node.as_str(),
            edge.to_port.as_str(),
        )) {
            return Err(Stage2DomainError::validation(
                "pipeline contains a duplicate edge",
            ));
        }
        if edge.from_node == edge.to_node {
            return Err(Stage2DomainError::validation(
                "pipeline cannot contain a self edge",
            ));
        }
        let from = nodes.get(edge.from_node.as_str()).ok_or_else(|| {
            Stage2DomainError::validation(format!("edge source {} is missing", edge.from_node))
        })?;
        let to = nodes.get(edge.to_node.as_str()).ok_or_else(|| {
            Stage2DomainError::validation(format!("edge target {} is missing", edge.to_node))
        })?;
        let from_port = from
            .output_ports
            .iter()
            .find(|port| port.port_id == edge.from_port)
            .ok_or_else(|| {
                Stage2DomainError::validation(format!(
                    "edge references missing output port {}.{}",
                    edge.from_node, edge.from_port
                ))
            })?;
        let to_port = to
            .input_ports
            .iter()
            .find(|port| port.port_id == edge.to_port)
            .ok_or_else(|| {
                Stage2DomainError::validation(format!(
                    "edge references missing input port {}.{}",
                    edge.to_node, edge.to_port
                ))
            })?;
        if from_port.data_kind != to_port.data_kind {
            return Err(Stage2DomainError::validation(format!(
                "edge {}.{} -> {}.{} connects different data kinds",
                edge.from_node, edge.from_port, edge.to_node, edge.to_port
            )));
        }
        let output_count = output_counts
            .entry((edge.from_node.as_str(), edge.from_port.as_str()))
            .or_default();
        *output_count += 1;
        if *output_count > 1 && !from_port.allow_multiple {
            return Err(Stage2DomainError::validation(format!(
                "output port {}.{} does not allow multiple edges",
                edge.from_node, edge.from_port
            )));
        }
        let input_count = input_counts
            .entry((edge.to_node.as_str(), edge.to_port.as_str()))
            .or_default();
        *input_count += 1;
        if *input_count > 1 && !to_port.allow_multiple {
            return Err(Stage2DomainError::validation(format!(
                "input port {}.{} does not allow multiple edges",
                edge.to_node, edge.to_port
            )));
        }
        forward
            .entry(edge.from_node.as_str())
            .or_default()
            .push(edge.to_node.as_str());
        reverse
            .entry(edge.to_node.as_str())
            .or_default()
            .push(edge.from_node.as_str());
    }
    for adjacent in forward.values_mut() {
        adjacent.sort_unstable();
        adjacent.dedup();
    }
    for adjacent in reverse.values_mut() {
        adjacent.sort_unstable();
        adjacent.dedup();
    }
    if reverse.contains_key(pipeline.entry_node_id.as_str())
        || forward.contains_key(pipeline.terminal_node_id.as_str())
    {
        return Err(Stage2DomainError::validation(
            "entry cannot have predecessors and completion cannot have successors",
        ));
    }
    Ok(ValidatedGraph { forward, reverse })
}

fn validate_reachability<'a>(
    pipeline: &'a ResourceStage2PipelineVersion,
    graph: &ValidatedGraph<'a>,
) -> Result<(), Stage2DomainError> {
    let from_entry = reachable(&graph.forward, pipeline.entry_node_id.as_str());
    let to_terminal = reachable(&graph.reverse, pipeline.terminal_node_id.as_str());
    for node in &pipeline.nodes {
        if !from_entry.contains(node.node_id.as_str())
            || !to_terminal.contains(node.node_id.as_str())
        {
            return Err(Stage2DomainError::validation(format!(
                "node {} is not on an entry-to-completion path",
                node.node_id
            )));
        }
    }
    Ok(())
}

fn reachable<'a>(graph: &BTreeMap<&'a str, Vec<&'a str>>, start: &'a str) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([start]);
    while let Some(node_id) = queue.pop_front() {
        if !seen.insert(node_id) {
            continue;
        }
        if let Some(adjacent) = graph.get(node_id) {
            queue.extend(adjacent.iter().copied());
        }
    }
    seen
}

fn validate_ports(node: &ResourceStage2PipelineNode) -> Result<(), Stage2DomainError> {
    let mut input_ids = BTreeSet::new();
    for port in &node.input_ports {
        port.validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        if !input_ids.insert(port.port_id.as_str()) {
            return Err(Stage2DomainError::validation(format!(
                "node {} repeats input port {}",
                node.node_id, port.port_id
            )));
        }
    }
    let mut output_ids = BTreeSet::new();
    for port in &node.output_ports {
        port.validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        if !output_ids.insert(port.port_id.as_str()) {
            return Err(Stage2DomainError::validation(format!(
                "node {} repeats output port {}",
                node.node_id, port.port_id
            )));
        }
    }
    if !input_ids.is_disjoint(&output_ids) {
        return Err(Stage2DomainError::validation(format!(
            "node {} reuses one port ID for input and output",
            node.node_id
        )));
    }
    Ok(())
}

fn validate_annotations(
    pipeline: &ResourceStage2PipelineVersion,
    nodes: &BTreeMap<&str, &ResourceStage2PipelineNode>,
) -> Result<(), Stage2DomainError> {
    let edge_keys = pipeline
        .edges
        .iter()
        .map(|edge| {
            (
                edge.from_node.as_str(),
                edge.from_port.as_str(),
                edge.to_node.as_str(),
                edge.to_port.as_str(),
            )
        })
        .collect::<BTreeSet<_>>();
    let mut annotation_ids = BTreeSet::new();
    for annotation in &pipeline.annotations {
        if annotation.annotation_id.trim().is_empty()
            || annotation.text.trim().is_empty()
            || !annotation_ids.insert(annotation.annotation_id.as_str())
            || !annotation.position.x.is_finite()
            || !annotation.position.y.is_finite()
        {
            return Err(Stage2DomainError::validation(
                "canvas annotations need unique IDs, text, and finite positions",
            ));
        }
        match &annotation.anchor {
            yichen_contracts::ResourceStage2CanvasAnnotationAnchor::Canvas => {}
            yichen_contracts::ResourceStage2CanvasAnnotationAnchor::Node { node_id } => {
                if !nodes.contains_key(node_id.as_str()) {
                    return Err(Stage2DomainError::validation(format!(
                        "annotation references missing node {node_id}"
                    )));
                }
            }
            yichen_contracts::ResourceStage2CanvasAnnotationAnchor::Edge {
                from_node,
                from_port,
                to_node,
                to_port,
            } => {
                if !edge_keys.contains(&(
                    from_node.as_str(),
                    from_port.as_str(),
                    to_node.as_str(),
                    to_port.as_str(),
                )) {
                    return Err(Stage2DomainError::validation(
                        "annotation references a missing edge",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_classification_set(
    definitions: &[ResourceIndexClassificationDefinition],
    legacy_mappings: &[ResourceStage2LegacyClassificationMapping],
) -> Result<(), Stage2DomainError> {
    if definitions.is_empty() {
        return Err(Stage2DomainError::validation(
            "classification version must not be empty",
        ));
    }
    let mut definition_ids = BTreeSet::new();
    for definition in definitions {
        definition
            .validate()
            .map_err(|error| Stage2DomainError::validation(error.to_string()))?;
        if !definition_ids.insert(definition.classification_id.as_str()) {
            return Err(Stage2DomainError::validation(
                "classification IDs must be unique",
            ));
        }
    }
    let mut legacy_ids = BTreeSet::new();
    for mapping in legacy_mappings {
        if mapping.legacy_classification_id.trim().is_empty()
            || mapping.current_classification_id.trim().is_empty()
            || mapping.note.trim().is_empty()
            || definition_ids.contains(mapping.legacy_classification_id.as_str())
            || !definition_ids.contains(mapping.current_classification_id.as_str())
            || !legacy_ids.insert(mapping.legacy_classification_id.as_str())
        {
            return Err(Stage2DomainError::validation(
                "legacy classification mapping is ambiguous or points outside the current catalog",
            ));
        }
    }
    Ok(())
}

fn producer_for_node_kind(
    kind: ResourceIndexPipelineNodeKind,
) -> Option<ResourceIndexPipelineFieldProducer> {
    match kind {
        ResourceIndexPipelineNodeKind::Script => Some(ResourceIndexPipelineFieldProducer::Script),
        ResourceIndexPipelineNodeKind::Llm => Some(ResourceIndexPipelineFieldProducer::Llm),
        ResourceIndexPipelineNodeKind::Policy => Some(ResourceIndexPipelineFieldProducer::Policy),
        ResourceIndexPipelineNodeKind::Commit => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::{
        RESOURCE_STAGE2_SEED_ALT_CLASSIFICATION_ID, RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        seed_stage2_catalogs,
    };
    use yichen_contracts::ResourceIndexPipelineEdge;

    #[test]
    fn seed_catalogs_resolve_both_unrelated_pipelines() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let default = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("default pipeline");
        let alternate = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_ALT_CLASSIFICATION_ID,
        )
        .expect("alternate pipeline");
        let default_fields = default
            .pipeline
            .output_manifest
            .field_definitions
            .iter()
            .map(|field| field.field_id.as_str())
            .collect::<BTreeSet<_>>();
        let alternate_fields = alternate
            .pipeline
            .output_manifest
            .field_definitions
            .iter()
            .map(|field| field.field_id.as_str())
            .collect::<BTreeSet<_>>();
        assert_ne!(default.pipeline_id, alternate.pipeline_id);
        assert!(default_fields.contains("resource_definition"));
        assert!(alternate_fields.contains("resource_definition"));
        assert!(default_fields.contains("text_genre_tags"));
        assert!(alternate_fields.contains("music_style_tags"));
    }

    #[test]
    fn direct_prompt_revision_keeps_the_frozen_version_and_moves_only_its_binding() {
        let (_, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        pipelines.additional_prompt = "保留追加要求。".to_owned();
        let original = pipelines.clone();
        let binding = original.bindings[0].clone();
        let original_entry = original
            .pipelines
            .iter()
            .find(|entry| entry.pipeline_id == binding.pipeline_id)
            .expect("bound pipeline");
        let original_version = original_entry
            .versions
            .iter()
            .find(|version| version.version == binding.pipeline_version)
            .expect("bound pipeline version");
        let prompt_id = original_version.prompts[0].prompt_entry_id.clone();

        let revised = revise_stage2_pipeline_prompt_goal(
            &original,
            &binding.pipeline_id,
            binding.pipeline_version,
            &prompt_id,
            "  只执行这个节点的新任务。  ",
            2_000,
        )
        .expect("revise prompt");

        assert_eq!(revised.generation, original.generation + 1);
        assert_eq!(revised.additional_prompt, original.additional_prompt);
        let revised_binding = revised
            .bindings
            .iter()
            .find(|candidate| {
                candidate.classification_id == binding.classification_id
                    && candidate.stage_id == binding.stage_id
            })
            .expect("revised binding");
        assert_eq!(revised_binding.pipeline_id, binding.pipeline_id);
        assert_eq!(
            revised_binding.pipeline_version,
            binding.pipeline_version + 1
        );

        let revised_entry = revised
            .pipelines
            .iter()
            .find(|entry| entry.pipeline_id == binding.pipeline_id)
            .expect("revised pipeline");
        assert_eq!(
            revised_entry
                .versions
                .iter()
                .find(|version| version.version == binding.pipeline_version),
            Some(original_version),
            "the version frozen by an existing session must remain byte-for-byte available",
        );
        let next_version = revised_entry
            .versions
            .iter()
            .find(|version| version.version == revised_binding.pipeline_version)
            .expect("new bound version");
        let mut expected_version = original_version.clone();
        expected_version.version = binding.pipeline_version + 1;
        expected_version.published_at_unix_ms = 2_000;
        expected_version
            .prompts
            .iter_mut()
            .find(|prompt| prompt.prompt_entry_id == prompt_id)
            .expect("expected prompt")
            .goal = "只执行这个节点的新任务。".to_owned();
        assert_eq!(next_version, &expected_version);

        for original_other in original
            .pipelines
            .iter()
            .filter(|entry| entry.pipeline_id != binding.pipeline_id)
        {
            assert_eq!(
                revised
                    .pipelines
                    .iter()
                    .find(|entry| entry.pipeline_id == original_other.pipeline_id),
                Some(original_other),
            );
        }
    }

    #[test]
    fn unbound_legacy_pipeline_shape_does_not_block_the_current_catalog() {
        let (classifications, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let pipeline_id = pipelines.pipelines[0].pipeline_id.clone();
        let mut current = pipelines.pipelines[0].versions[0].clone();
        current.version = 2;
        let mut legacy = current.clone();
        legacy.version = 1;
        legacy.terminal_node_id = "legacy-missing-terminal".to_owned();
        pipelines.pipelines[0].versions = vec![legacy, current];
        pipelines
            .bindings
            .iter_mut()
            .filter(|binding| binding.pipeline_id == pipeline_id)
            .for_each(|binding| binding.pipeline_version = 2);

        validate_stage2_catalogs(&classifications, &pipelines)
            .expect("an unbound historical version stays compatible");
    }

    #[test]
    fn unbound_legacy_pipeline_with_no_current_version_remains_readable() {
        let (classifications, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let mut legacy = pipelines.pipelines[0].clone();
        legacy.pipeline_id = "legacy-unbound-pipeline".to_owned();
        legacy.versions[0].terminal_node_id = "legacy-missing-terminal".to_owned();
        legacy.draft = None;
        pipelines.pipelines.push(legacy);

        validate_stage2_catalogs(&classifications, &pipelines)
            .expect("an unbound legacy pipeline must not block current work");
    }

    #[test]
    fn duplicate_binding_is_rejected() {
        let (classifications, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        pipelines.bindings.push(pipelines.bindings[0].clone());
        assert_eq!(
            validate_stage2_catalogs(&classifications, &pipelines)
                .expect_err("duplicate binding")
                .kind(),
            super::super::Stage2DomainErrorKind::Validation
        );
    }

    #[test]
    fn incomplete_pipeline_draft_is_saved_but_cannot_be_published() {
        let (classifications, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let mut incomplete = pipelines.pipelines[0].versions[0].clone();
        incomplete.terminal_node_id = "not-yet-connected".to_owned();
        pipelines.pipelines[0].draft = Some(yichen_contracts::ResourceStage2PipelineDraft {
            revision: 1,
            content: incomplete.clone(),
            updated_by_run_id: "run-authoring-1".to_owned(),
        });

        validate_stage2_catalogs(&classifications, &pipelines)
            .expect("an incomplete draft must not block the current published route");
        assert!(validate_stage2_pipeline(&incomplete).is_err());
    }

    #[test]
    fn current_classification_can_wait_for_a_pipeline_binding() {
        let (mut classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let mut unconfigured = classifications.versions[0].definitions[0].clone();
        unconfigured.classification_id = "resource.waiting".to_owned();
        unconfigured.display_name = "等待配置".to_owned();
        unconfigured.explanation = "当前尚未绑定第二阶段分类管道。".to_owned();
        classifications.versions[0].definitions.push(unconfigured);

        validate_stage2_catalogs(&classifications, &pipelines)
            .expect("an unconfigured classification remains a valid catalog option");
        assert!(
            resolve_stage2_pipeline(&classifications, &pipelines, "resource.waiting",).is_err()
        );
    }

    #[test]
    fn cycle_is_rejected_deterministically() {
        let (_, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let mut pipeline = pipelines.pipelines[0].versions[0].clone();
        pipeline.edges.push(ResourceIndexPipelineEdge {
            from_node: "complete".to_owned(),
            from_port: "out".to_owned(),
            to_node: "comment-review".to_owned(),
            to_port: "in".to_owned(),
        });
        assert!(validate_stage2_pipeline(&pipeline).is_err());
    }

    #[test]
    fn structured_comment_rejects_the_wrong_scalar_type() {
        let (_, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let fields = &pipelines.pipelines[0].versions[0]
            .output_manifest
            .field_definitions;
        let comment = fields
            .iter()
            .find(|field| field.field_id == "comment")
            .expect("comment field");
        assert!(validate_stage2_field_values(comment, &[Value::Bool(true)]).is_err());
        assert!(
            validate_stage2_field_values(
                comment,
                &[serde_json::json!({
                    "kind": "评论",
                    "title": "A complete review",
                    "url": "https://example.com/review",
                    "full_text": "Complete source text"
                })],
            )
            .is_ok()
        );
        assert!(
            validate_stage2_field_values(
                comment,
                &[serde_json::json!({
                    "kind": "评论",
                    "title": "Only a summary",
                    "url": "https://example.com/review"
                })],
            )
            .is_err()
        );
    }

    #[test]
    fn stage2_reuses_strict_http_url_validation() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let resolved = resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("default pipeline");
        let field = resolved
            .pipeline
            .output_manifest
            .field_definitions
            .iter()
            .find(|field| field.field_id == "comment")
            .expect("comment field");
        assert!(
            validate_stage2_field_values(
                field,
                &[serde_json::json!({
                    "kind": "评论",
                    "title": "Reference",
                    "url": "https://example.com/reference",
                    "full_text": "Complete source text"
                })],
            )
            .is_ok()
        );
        assert!(
            validate_stage2_field_values(
                field,
                &[serde_json::json!({
                    "kind": "评论",
                    "title": "Reference",
                    "url": "ftp://example.com/reference",
                    "full_text": "Complete source text"
                })],
            )
            .is_err()
        );
    }

    #[test]
    fn classification_options_use_strict_display_and_keep_legacy_blue() {
        let (mut classifications, _) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        classifications.versions[0].legacy_mappings =
            vec![ResourceStage2LegacyClassificationMapping {
                legacy_classification_id: "resource.old_general".to_owned(),
                current_classification_id: RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID
                    .to_owned(),
                note: "历史记录仍可使用。".to_owned(),
            }];
        let options = stage2_classification_options(&classifications).expect("options");
        assert!(
            options
                .iter()
                .all(|option| option.display_text.contains('：'))
        );
        assert_eq!(
            options
                .iter()
                .find(|option| option.classification_id == "resource.old_general")
                .expect("legacy option")
                .tone,
            Stage2ClassificationOptionTone::LegacyBlue
        );
    }

    #[test]
    fn stage1_document_classification_resolves_to_the_text_pipeline() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let definition = classifications.versions[0]
            .definitions
            .iter()
            .find(|definition| definition.classification_id == "resource.document")
            .expect("document definition");
        let resolved = resolve_stage2_pipeline_for_stage1(definition, 7, &pipelines)
            .expect("direct document binding");
        assert_eq!(resolved.requested_classification_id, "resource.document");
        assert_eq!(
            resolved.classification.classification_id,
            RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID
        );
        assert_eq!(
            resolved.pipeline_id,
            crate::stage2::RESOURCE_STAGE2_SEED_DEFAULT_PIPELINE_ID
        );
        for legacy_id in ["resource.text", "resource.general"] {
            let mut legacy = definition.clone();
            legacy.classification_id = legacy_id.to_owned();
            assert!(resolve_stage2_pipeline_for_stage1(&legacy, 7, &pipelines).is_err());
        }
    }

    #[test]
    fn stage1_catalog_version_key_fits_the_persistent_signed_integer() {
        assert_eq!(
            stage1_classification_catalog_version_key(
                &("8961dc43ac40c553".to_owned() + &"0".repeat(48))
            )
            .expect("high prefix key"),
            0x0961_dc43_ac40_c553
        );
        assert_eq!(
            stage1_classification_catalog_version_key(
                &("7fffffffffffffff".to_owned() + &"0".repeat(48))
            )
            .expect("highest signed key"),
            i64::MAX as u64
        );
        assert_eq!(
            stage1_classification_catalog_version_key(&"0".repeat(64)).expect("zero digest key"),
            1
        );
    }

    #[test]
    fn shared_stage1_coverage_requires_unique_single_classification_pipelines() {
        let (classifications, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let definitions = &classifications.versions[0].definitions;
        validate_stage2_pipeline_coverage_for_stage1(definitions, &pipelines)
            .expect("six exact bindings");

        pipelines.bindings[1].pipeline_id = pipelines.bindings[0].pipeline_id.clone();
        pipelines.bindings[1].pipeline_version = pipelines.bindings[0].pipeline_version;
        assert!(validate_stage2_pipeline_coverage_for_stage1(definitions, &pipelines).is_err());

        let (_, mut pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let pipeline_id = pipelines.bindings[0].pipeline_id.clone();
        let version = pipelines
            .pipelines
            .iter_mut()
            .find(|entry| entry.pipeline_id == pipeline_id)
            .and_then(|entry| entry.versions.first_mut())
            .expect("bound pipeline");
        version
            .output_manifest
            .classification_definitions
            .push(definitions[1].clone());
        version.output_manifest.schema_manifest_sha256 = "0".repeat(64);
        version.output_manifest.schema_manifest_sha256 =
            yichen_contracts::resource_index_schema_manifest_sha256(&version.output_manifest)
                .expect("manifest digest");
        version.output_schema_manifest_sha256 =
            version.output_manifest.schema_manifest_sha256.clone();
        assert!(validate_stage2_pipeline_coverage_for_stage1(definitions, &pipelines).is_err());
    }

    #[test]
    fn effective_pipeline_freezes_stage1_wording_without_mutating_the_catalog() {
        let (classifications, pipelines) = seed_stage2_catalogs(1_000).expect("seed catalogs");
        let mut definition = classifications.versions[0].definitions[0].clone();
        let stored = &pipelines.pipelines[0].versions[0];
        definition.display_name = "重新发布的分类名称".to_owned();
        definition.explanation = "来自本次 Stage 1 发布的精确说明。".to_owned();

        let first = materialize_stage2_pipeline_for_stage1(stored, &definition)
            .expect("effective pipeline");
        let second = materialize_stage2_pipeline_for_stage1(stored, &definition)
            .expect("deterministic effective pipeline");
        assert_eq!(first, second);
        assert_eq!(
            first.output_manifest.classification_definitions,
            vec![definition]
        );
        assert_ne!(
            first.output_schema_manifest_sha256,
            stored.output_schema_manifest_sha256
        );
        assert_ne!(
            first.output_manifest.classification_definitions,
            stored.output_manifest.classification_definitions
        );
    }
}
