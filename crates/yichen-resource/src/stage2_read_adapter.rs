use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Value, json};
use yichen_contracts::{
    RESOURCE_STAGE2_MAX_STAGE1_FACT_CONTEXT_BYTES, RESOURCE_STAGE2_MAX_STAGE1_FACT_VALUES,
    RESOURCE_STAGE2_MAX_STAGE1_FACTS, ResourceIndexClassificationDefinition,
    ResourceIndexCompatibility, ResourceIndexPipelineEvidenceRequirement,
    ResourceIndexPipelineFieldContract, ResourceIndexPipelineUnknownPolicy,
    ResourceIndexReadRequest, ResourceIndexSchemaManifest, ResourceIndexView,
    ResourceIndexViewExtension, ResourceIndexViewField, ResourceIndexViewMode,
    ResourceIndexViewSection, ResourceStage1PendingResourceRelation,
    ResourceStage1PendingResourceTargetKind, ResourceStage2AcceptedFieldStatus,
    ResourceStage2PublishedSection, ResourceStage2Stage1BoundaryFact,
    ResourceStage2Stage1ClassificationFact, ResourceStage2Stage1Fact,
    ResourceStage2Stage1FactContext, resource_index_stable_field_key,
    resource_stage2_sanitize_stage1_fact_value, resource_stage2_stage1_fact_key_is_restricted,
};

use crate::stage2_storage::StageNeutralPublicationPairSelector;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2ReadAdapterErrorKind {
    InvalidSection,
    InvalidProjection,
    SourceSectionMissing,
    SourcePairMismatch,
    SourceNotReadable,
    RestrictedContextInvalid,
}

const RESOURCE_STAGE2_MAX_SINGLE_STAGE1_FACT_VALUE_BYTES: usize = 8_192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2ReadAdapterError {
    kind: Stage2ReadAdapterErrorKind,
    code: &'static str,
    safe_detail: Option<String>,
}

impl Stage2ReadAdapterError {
    #[must_use]
    pub const fn kind(&self) -> Stage2ReadAdapterErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    #[must_use]
    pub fn safe_detail(&self) -> Option<&str> {
        self.safe_detail.as_deref()
    }
}

impl fmt::Display for Stage2ReadAdapterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.code)?;
        if let Some(detail) = self.safe_detail.as_deref() {
            write!(formatter, ": {detail}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Stage2ReadAdapterError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleStage1PublishedSource {
    pub section: ResourceIndexViewSection,
}

/// Eligibility consumes an already-authorized unified `Original` projection.
/// It intentionally has no access to Stage 1 sessions, pending tables, or
/// database-side publication pairs: the portable credential section is the
/// sole authority for Stage 2 qualification.
pub fn select_stage1_published_source(
    request: &ResourceIndexReadRequest,
    original: &ResourceIndexView,
    selector: &StageNeutralPublicationPairSelector,
) -> Result<EligibleStage1PublishedSource, Stage2ReadAdapterError> {
    if request.view_mode != ResourceIndexViewMode::Original
        || request.resource_id != selector.resource_id
        || request.item_id.as_deref() != Some(selector.item_id.as_str())
        || request.stage_filter.as_deref() != Some(selector.stage_id.as_str())
    {
        return Err(read_error(Stage2ReadAdapterErrorKind::InvalidProjection));
    }
    if original.resource_id != selector.resource_id {
        return Err(read_error(Stage2ReadAdapterErrorKind::SourcePairMismatch));
    }
    let section = original
        .sections
        .iter()
        .find(|section| {
            section.record_id == selector.record_id
                && section.publication_revision == selector.publication_revision
                && section.data_revision == selector.data_revision
                && section.index_revision == selector.index_revision
                && section.stage_id == selector.stage_id
                && section.schema_manifest_sha256 == selector.schema_manifest_sha256
                && section.item_id.as_deref() == Some(selector.item_id.as_str())
        })
        .ok_or_else(|| read_error(Stage2ReadAdapterErrorKind::SourceSectionMissing))?;
    if !section.compatibility.is_readable() {
        return Err(read_error(Stage2ReadAdapterErrorKind::SourceNotReadable));
    }
    Ok(EligibleStage1PublishedSource {
        section: section.clone(),
    })
}

/// Builds the immutable prompt context only from the already-authorized Stage
/// 1 `Original` section. Definitions, accepted values and the minimal typed
/// boundary fact are retained; source locators, provenance, boundary refs and
/// human-decision references are never copied into the result.
pub fn build_stage2_stage1_fact_context(
    section: &ResourceIndexViewSection,
    resolved_classification: &ResourceIndexClassificationDefinition,
) -> Result<ResourceStage2Stage1FactContext, Stage2ReadAdapterError> {
    let identity_extension = exactly_one_extension(section, "identity")?;
    let identity = identity_extension
        .value
        .get("value")
        .filter(|value| value.is_object())
        .and_then(resource_stage2_sanitize_stage1_fact_value)
        .filter(Value::is_object)
        .ok_or_else(|| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
    if serde_json::to_vec(&identity)
        .map_err(|_| {
            fact_context_detail_error(
                "resource.stage2.fact_context.identity_invalid",
                "field_id=identity",
            )
        })?
        .len()
        > RESOURCE_STAGE2_MAX_STAGE1_FACT_CONTEXT_BYTES
    {
        return Err(fact_context_detail_error(
            "resource.stage2.fact_context.identity_size_exceeded",
            "field_id=identity",
        ));
    }
    let boundary = stage2_stage1_boundary_fact(section)?;

    let source_classification = stage2_stage1_source_classification(section)?;
    resolved_classification
        .validate()
        .map_err(|_| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
    let source_classification = ResourceStage2Stage1ClassificationFact {
        classification_id: source_classification.classification_id,
        display_name: source_classification.display_name,
        explanation: source_classification.explanation,
    };
    let resolved_classification = ResourceStage2Stage1ClassificationFact {
        classification_id: resolved_classification.classification_id.clone(),
        display_name: resolved_classification.display_name.clone(),
        explanation: resolved_classification.explanation.clone(),
    };

    let mut seen = BTreeSet::new();
    let mut facts = Vec::new();
    for field in &section.fields {
        let contract: ResourceIndexPipelineFieldContract =
            serde_json::from_value(field.frozen_definition.clone())
                .map_err(|_| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
        contract
            .validate()
            .map_err(|_| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
        if field.stable_field_key
            != resource_index_stable_field_key(
                &section.stage_id,
                &section.schema_id,
                &contract.field_id,
            )
            || !seen.insert(contract.field_id.clone())
        {
            return Err(read_error(
                Stage2ReadAdapterErrorKind::RestrictedContextInvalid,
            ));
        }
        if field.values.is_empty() {
            continue;
        }
        if resource_stage2_stage1_fact_key_is_restricted(&contract.field_id) {
            return Err(fact_context_field_error(
                "resource.stage2.fact_context.field_restricted",
                &contract.field_id,
            ));
        }
        if field.values.len() > RESOURCE_STAGE2_MAX_STAGE1_FACT_VALUES {
            return Err(fact_context_field_error(
                "resource.stage2.fact_context.value_count_exceeded",
                &contract.field_id,
            ));
        }
        let mut values = Vec::with_capacity(field.values.len());
        for value in &field.values {
            let sanitized = resource_stage2_sanitize_stage1_fact_value(value).ok_or_else(|| {
                fact_context_field_error(
                    "resource.stage2.fact_context.value_restricted",
                    &contract.field_id,
                )
            })?;
            if sanitized != *value || empty_json_value(&sanitized) {
                return Err(fact_context_field_error(
                    "resource.stage2.fact_context.value_restricted",
                    &contract.field_id,
                ));
            }
            let value_bytes = serde_json::to_vec(&sanitized).map_err(|_| {
                fact_context_field_error(
                    "resource.stage2.fact_context.value_invalid",
                    &contract.field_id,
                )
            })?;
            if value_bytes.len() > RESOURCE_STAGE2_MAX_SINGLE_STAGE1_FACT_VALUE_BYTES {
                return Err(fact_context_field_error(
                    "resource.stage2.fact_context.value_size_exceeded",
                    &contract.field_id,
                ));
            }
            values.push(sanitized);
        }
        facts.push(ResourceStage2Stage1Fact {
            field_id: contract.field_id.clone(),
            display_name: contract.display_name,
            values,
        });
        if facts.len() > RESOURCE_STAGE2_MAX_STAGE1_FACTS {
            return Err(fact_context_field_error(
                "resource.stage2.fact_context.field_count_exceeded",
                &contract.field_id,
            ));
        }
    }
    facts.sort_by(|left, right| left.field_id.cmp(&right.field_id));

    ResourceStage2Stage1FactContext::new(
        identity.clone(),
        source_classification.clone(),
        resolved_classification.clone(),
        boundary.clone(),
        Vec::new(),
    )
    .map_err(|_| {
        fact_context_detail_error(
            "resource.stage2.fact_context.identity_or_boundary_invalid",
            "field_id=identity_or_boundary",
        )
    })?;
    let last_field_detail = facts
        .last()
        .map(|fact| format!("field_id={}", fact.field_id))
        .unwrap_or_else(|| "field_id=identity_or_boundary".to_owned());
    ResourceStage2Stage1FactContext::new(
        identity,
        source_classification,
        resolved_classification,
        boundary,
        facts,
    )
    .map_err(|_| {
        fact_context_detail_error(
            "resource.stage2.fact_context.size_or_contract_exceeded",
            &last_field_detail,
        )
    })
}

pub fn stage2_stage1_source_classification(
    section: &ResourceIndexViewSection,
) -> Result<ResourceIndexClassificationDefinition, Stage2ReadAdapterError> {
    let classification_extension = exactly_one_extension(section, "classification")?;
    let classification_id = classification_extension
        .value
        .get("classification_id")
        .and_then(Value::as_str)
        .ok_or_else(|| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
    let definition = classification_extension
        .value
        .get("frozen_definition")
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<ResourceIndexClassificationDefinition>(value).ok()
        })
        .filter(|definition| definition.classification_id == classification_id)
        .ok_or_else(|| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
    definition
        .validate()
        .map_err(|_| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
    Ok(definition)
}

fn stage2_stage1_boundary_fact(
    section: &ResourceIndexViewSection,
) -> Result<ResourceStage2Stage1BoundaryFact, Stage2ReadAdapterError> {
    let value = &exactly_one_extension(section, "boundary")?.value;
    let target_kind = value
        .get("target_kind")
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<ResourceStage1PendingResourceTargetKind>(value).ok()
        })
        .ok_or_else(|| {
            fact_context_detail_error(
                "resource.stage2.fact_context.boundary_invalid",
                "field_id=boundary.target_kind",
            )
        })?;
    let mechanical_label = value
        .get("mechanical_label")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            fact_context_detail_error(
                "resource.stage2.fact_context.boundary_invalid",
                "field_id=boundary.mechanical_label",
            )
        })?;
    let relation = value
        .get("relation")
        .cloned()
        .and_then(|value| {
            serde_json::from_value::<ResourceStage1PendingResourceRelation>(value).ok()
        })
        .ok_or_else(|| {
            fact_context_detail_error(
                "resource.stage2.fact_context.boundary_invalid",
                "field_id=boundary.relation",
            )
        })?;
    let containing_group = match value.get("containing_group") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(fact_context_detail_error(
                "resource.stage2.fact_context.boundary_invalid",
                "field_id=boundary.containing_group",
            ));
        }
    };
    Ok(ResourceStage2Stage1BoundaryFact {
        target_kind,
        mechanical_label,
        relation,
        containing_group,
    })
}

fn exactly_one_extension<'a>(
    section: &'a ResourceIndexViewSection,
    extension_key: &str,
) -> Result<&'a ResourceIndexViewExtension, Stage2ReadAdapterError> {
    let mut matches = section
        .extensions
        .iter()
        .filter(|extension| extension.extension_key == extension_key);
    let extension = matches
        .next()
        .ok_or_else(|| read_error(Stage2ReadAdapterErrorKind::RestrictedContextInvalid))?;
    if matches.next().is_some() {
        return Err(read_error(
            Stage2ReadAdapterErrorKind::RestrictedContextInvalid,
        ));
    }
    Ok(extension)
}

fn empty_json_value(value: &Value) -> bool {
    matches!(value, Value::Null)
        || value.as_object().is_some_and(serde_json::Map::is_empty)
        || value.as_array().is_some_and(Vec::is_empty)
}

/// Projects one typed Stage 2 section into the same `ResourceIndexViewSection`
/// used by the official reader. The caller adds this section to its existing
/// view; this module does not duplicate authorization, YCR I/O, or reader APIs.
pub fn project_stage2_section(
    section: &ResourceStage2PublishedSection,
    mode: ResourceIndexViewMode,
    current_manifest: Option<&ResourceIndexSchemaManifest>,
) -> Result<ResourceIndexViewSection, Stage2ReadAdapterError> {
    section
        .validate()
        .map_err(|_| read_error(Stage2ReadAdapterErrorKind::InvalidSection))?;
    for field in &section.data.accepted.fields {
        match field.status {
            ResourceStage2AcceptedFieldStatus::Accepted => {
                crate::stage2::validate_stage2_field_values(&field.field_contract, &field.values)
                    .map_err(|_| read_error(Stage2ReadAdapterErrorKind::InvalidSection))?;
                if field.field_contract.evidence_requirement
                    == ResourceIndexPipelineEvidenceRequirement::Required
                    && field.source_refs.is_empty()
                {
                    return Err(read_error(Stage2ReadAdapterErrorKind::InvalidSection));
                }
            }
            ResourceStage2AcceptedFieldStatus::Unknown => {
                if field.field_contract.unknown_policy
                    == ResourceIndexPipelineUnknownPolicy::Forbidden
                {
                    return Err(read_error(Stage2ReadAdapterErrorKind::InvalidSection));
                }
            }
            ResourceStage2AcceptedFieldStatus::NotApplicable => {}
        }
    }
    if let Some(manifest) = current_manifest {
        manifest
            .validate()
            .map_err(|_| read_error(Stage2ReadAdapterErrorKind::InvalidProjection))?;
        if manifest.stage_id != section.data.key.stage_id
            || manifest.schema_id != section.data.key.schema_id
        {
            return Err(read_error(Stage2ReadAdapterErrorKind::InvalidProjection));
        }
    }
    let key = &section.data.key;
    let mut fields = Vec::with_capacity(section.data.accepted.fields.len());
    let mut seen = BTreeSet::new();
    let mut section_compatibility = ResourceIndexCompatibility::Current;
    for accepted in &section.data.accepted.fields {
        let frozen = section
            .manifest
            .field_definitions
            .iter()
            .find(|definition| definition.field_id == accepted.field_id)
            .ok_or_else(|| read_error(Stage2ReadAdapterErrorKind::InvalidSection))?;
        let (current_definition, compatibility) = match mode {
            ResourceIndexViewMode::Original => (None, ResourceIndexCompatibility::Current),
            ResourceIndexViewMode::CurrentProjection => match current_manifest {
                Some(manifest) => match manifest
                    .field_definitions
                    .iter()
                    .find(|definition| definition.field_id == accepted.field_id)
                {
                    Some(current) if current == frozen => (
                        Some(json_value(current)?),
                        ResourceIndexCompatibility::Current,
                    ),
                    Some(current) => (
                        Some(json_value(current)?),
                        ResourceIndexCompatibility::DefinitionChanged,
                    ),
                    None => (None, ResourceIndexCompatibility::RemovedLegacy),
                },
                None => (None, ResourceIndexCompatibility::LegacyReadable),
            },
        };
        section_compatibility = merge_compatibility(section_compatibility, compatibility);
        seen.insert(accepted.field_id.as_str());
        fields.push(ResourceIndexViewField {
            stable_field_key: resource_index_stable_field_key(
                &key.stage_id,
                &key.schema_id,
                &accepted.field_id,
            ),
            frozen_definition: json_value(frozen)?,
            current_definition,
            values: accepted.values.clone(),
            provenance: vec![json!({
                "status": accepted.status,
                "source_refs": accepted.source_refs.clone(),
                "candidate_writer_run_id": accepted.candidate_writer_run_id.clone(),
                "verification_writer_run_id": accepted.verification_writer_run_id.clone(),
                "human_modified": accepted.human_modified,
                "decision_reason": accepted.decision_reason.clone(),
            })],
            compatibility,
            read_only: true,
        });
    }
    if mode == ResourceIndexViewMode::CurrentProjection {
        if let Some(current) = current_manifest {
            for definition in &current.field_definitions {
                if seen.contains(definition.field_id.as_str()) {
                    continue;
                }
                section_compatibility = merge_compatibility(
                    section_compatibility,
                    ResourceIndexCompatibility::DefinitionChanged,
                );
                let definition_json = json_value(definition)?;
                fields.push(ResourceIndexViewField {
                    stable_field_key: resource_index_stable_field_key(
                        &key.stage_id,
                        &key.schema_id,
                        &definition.field_id,
                    ),
                    frozen_definition: definition_json.clone(),
                    current_definition: Some(definition_json),
                    values: Vec::new(),
                    provenance: Vec::new(),
                    compatibility: ResourceIndexCompatibility::DefinitionChanged,
                    read_only: true,
                });
            }
            let frozen_classification =
                section
                    .manifest
                    .classification_definitions
                    .iter()
                    .find(|definition| {
                        definition.classification_id == section.data.accepted.classification_id
                    });
            let current_classification =
                current
                    .classification_definitions
                    .iter()
                    .find(|definition| {
                        definition.classification_id == section.data.accepted.classification_id
                    });
            if frozen_classification != current_classification {
                section_compatibility = merge_compatibility(
                    section_compatibility,
                    ResourceIndexCompatibility::ClassificationChanged,
                );
            }
        }
    }
    fields.sort_by(|left, right| left.stable_field_key.cmp(&right.stable_field_key));
    let frozen_classification = section
        .manifest
        .classification_definitions
        .iter()
        .find(|definition| definition.classification_id == section.data.accepted.classification_id);
    let classification_display_name = frozen_classification
        .map(|definition| definition.display_name.clone())
        .unwrap_or_else(|| section.data.accepted.classification_id.clone());
    if frozen_classification.is_none() {
        section_compatibility = merge_compatibility(
            section_compatibility,
            ResourceIndexCompatibility::UnmappedLegacy,
        );
    }
    let classification_display_text = format!(
        "{}：{}",
        classification_display_name, section.data.accepted.classification_explanation
    );
    let extensions = vec![
        ResourceIndexViewExtension {
            extension_key: "identity".to_owned(),
            value: section.index.identity.clone(),
            compatibility: section_compatibility,
        },
        ResourceIndexViewExtension {
            extension_key: "classification".to_owned(),
            value: json!({
                "classification_id": section.data.accepted.classification_id.clone(),
                "display_name": classification_display_name,
                "display_text": classification_display_text,
                "explanation": section.data.accepted.classification_explanation.clone(),
            }),
            compatibility: section_compatibility,
        },
        ResourceIndexViewExtension {
            extension_key: "stage1_source".to_owned(),
            value: json_value(&section.data.source_stage1)?,
            compatibility: section_compatibility,
        },
    ];
    Ok(ResourceIndexViewSection {
        item_id: Some(key.item_id.clone()),
        stage_id: key.stage_id.clone(),
        schema_id: key.schema_id.clone(),
        schema_version: key.schema_version,
        publication_revision: key.publication_revision,
        record_id: key.record_id.clone(),
        data_revision: section.data.data_revision,
        index_revision: section.index.index_revision,
        schema_manifest_sha256: key.schema_manifest_sha256.clone(),
        compatibility: section_compatibility,
        source_locators: section.data.source_locators.clone(),
        fields,
        extensions,
    })
}

fn json_value<T: serde::Serialize>(value: &T) -> Result<Value, Stage2ReadAdapterError> {
    serde_json::to_value(value)
        .map_err(|_| read_error(Stage2ReadAdapterErrorKind::InvalidProjection))
}

const fn merge_compatibility(
    left: ResourceIndexCompatibility,
    right: ResourceIndexCompatibility,
) -> ResourceIndexCompatibility {
    use ResourceIndexCompatibility::{
        ClassificationChanged, Corrupt, Current, DefinitionChanged, LegacyReadOnly, LegacyReadable,
        RemovedLegacy, UnmappedLegacy,
    };
    match (left, right) {
        (Corrupt, _) | (_, Corrupt) => Corrupt,
        (UnmappedLegacy, _) | (_, UnmappedLegacy) => UnmappedLegacy,
        (LegacyReadOnly, _) | (_, LegacyReadOnly) => LegacyReadOnly,
        (RemovedLegacy, _) | (_, RemovedLegacy) => RemovedLegacy,
        (ClassificationChanged, _) | (_, ClassificationChanged) => ClassificationChanged,
        (DefinitionChanged, _) | (_, DefinitionChanged) => DefinitionChanged,
        (LegacyReadable, _) | (_, LegacyReadable) => LegacyReadable,
        (Current, Current) => Current,
    }
}

const fn read_error(kind: Stage2ReadAdapterErrorKind) -> Stage2ReadAdapterError {
    let code = match kind {
        Stage2ReadAdapterErrorKind::InvalidSection => "resource.stage2.read.invalid_section",
        Stage2ReadAdapterErrorKind::InvalidProjection => "resource.stage2.read.invalid_projection",
        Stage2ReadAdapterErrorKind::SourceSectionMissing => {
            "resource.stage2.read.source_section_missing"
        }
        Stage2ReadAdapterErrorKind::SourcePairMismatch => {
            "resource.stage2.read.source_pair_mismatch"
        }
        Stage2ReadAdapterErrorKind::SourceNotReadable => "resource.stage2.read.source_not_readable",
        Stage2ReadAdapterErrorKind::RestrictedContextInvalid => {
            "resource.stage2.fact_context.invalid"
        }
    };
    Stage2ReadAdapterError {
        kind,
        code,
        safe_detail: None,
    }
}

fn fact_context_field_error(code: &'static str, field_id: &str) -> Stage2ReadAdapterError {
    fact_context_detail_error(code, &format!("field_id={field_id}"))
}

fn fact_context_detail_error(code: &'static str, detail: &str) -> Stage2ReadAdapterError {
    Stage2ReadAdapterError {
        kind: Stage2ReadAdapterErrorKind::RestrictedContextInvalid,
        code,
        safe_detail: Some(detail.chars().take(256).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldIndexProjection,
        ResourceIndexPipelineFieldProducer, ResourceIndexPipelineFieldScope,
        ResourceIndexPipelineFieldValueType,
    };

    fn field_contract(field_id: &str, display_name: &str) -> ResourceIndexPipelineFieldContract {
        ResourceIndexPipelineFieldContract {
            field_id: field_id.to_owned(),
            display_name: display_name.to_owned(),
            explanation: "A confirmed Stage 1 fact".to_owned(),
            filling_requirement: "Use the confirmed value".to_owned(),
            value_type: ResourceIndexPipelineFieldValueType::Text,
            cardinality: ResourceIndexPipelineFieldCardinality::Single,
            minimum_values: 0,
            maximum_values: 1,
            json_object_contract: None,
            scope: ResourceIndexPipelineFieldScope::ResourceItem,
            producer: ResourceIndexPipelineFieldProducer::Llm,
            unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
            evidence_requirement: ResourceIndexPipelineEvidenceRequirement::Optional,
            index_projection: ResourceIndexPipelineFieldIndexProjection::Searchable,
            quality_rules: Vec::new(),
            activation_profiles: Vec::new(),
        }
    }

    fn original_section_with_sensitive_material() -> ResourceIndexViewSection {
        let classification = ResourceIndexClassificationDefinition {
            classification_id: "resource.document".to_owned(),
            display_name: "Document".to_owned(),
            explanation: "A Stage 1 document".to_owned(),
        };
        let language = field_contract("language", "Language");
        ResourceIndexViewSection {
            item_id: Some("item-1".to_owned()),
            stage_id: "resource.index.stage1".to_owned(),
            schema_id: "stage1-schema".to_owned(),
            schema_version: 1,
            publication_revision: 1,
            record_id: "record-1".to_owned(),
            data_revision: 1,
            index_revision: 1,
            schema_manifest_sha256: "a".repeat(64),
            compatibility: ResourceIndexCompatibility::Current,
            source_locators: Vec::new(),
            fields: vec![ResourceIndexViewField {
                stable_field_key: resource_index_stable_field_key(
                    "resource.index.stage1",
                    "stage1-schema",
                    "language",
                ),
                frozen_definition: serde_json::to_value(&language).expect("field"),
                current_definition: None,
                values: vec![serde_json::json!("Chinese")],
                provenance: vec![serde_json::json!({
                    "source_ref": "C:\\private\\source.txt",
                    "password": "do-not-copy"
                })],
                compatibility: ResourceIndexCompatibility::Current,
                read_only: true,
            }],
            extensions: vec![
                ResourceIndexViewExtension {
                    extension_key: "identity".to_owned(),
                    value: serde_json::json!({
                        "value": {
                            "title": "The Analects",
                            "absolute_path": "C:\\private\\source.txt",
                            "nested": {"api_key": "do-not-copy"}
                        },
                        "provenance": [{"source_ref": "C:\\private\\source.txt"}],
                        "human_decision_ref": "decision-1"
                    }),
                    compatibility: ResourceIndexCompatibility::Current,
                },
                ResourceIndexViewExtension {
                    extension_key: "classification".to_owned(),
                    value: serde_json::json!({
                        "classification_id": "resource.document",
                        "frozen_definition": classification,
                        "provenance": [{"source_ref": "private"}],
                        "human_decision_ref": "decision-2"
                    }),
                    compatibility: ResourceIndexCompatibility::Current,
                },
                ResourceIndexViewExtension {
                    extension_key: "boundary".to_owned(),
                    value: serde_json::json!({
                        "target_kind": "item",
                        "mechanical_label": "analects.txt",
                        "relation": "standalone",
                        "containing_group": null,
                        "root_path": "C:\\private"
                    }),
                    compatibility: ResourceIndexCompatibility::Current,
                },
            ],
        }
    }

    #[test]
    fn old_field_compatibility_is_blue_and_readable() {
        for compatibility in [
            ResourceIndexCompatibility::DefinitionChanged,
            merge_compatibility(
                ResourceIndexCompatibility::Current,
                ResourceIndexCompatibility::RemovedLegacy,
            ),
            ResourceIndexCompatibility::LegacyReadable,
        ] {
            assert!(compatibility.is_blue_compatible());
            assert!(compatibility.is_readable());
        }
    }

    #[test]
    fn corrupt_source_is_not_eligible() {
        assert!(!ResourceIndexCompatibility::Corrupt.is_readable());
    }

    #[test]
    fn source_gate_requires_original_request() {
        let selector = StageNeutralPublicationPairSelector {
            owner_id: "owner-1".to_owned(),
            record_id: "1".to_owned(),
            publication_revision: 1,
            data_revision: 1,
            index_revision: 1,
            resource_id: 1,
            item_id: "item-1".to_owned(),
            stage_id: "stage1".to_owned(),
            schema_manifest_sha256: "a".repeat(64),
        };
        let request = ResourceIndexReadRequest {
            resource_id: 1,
            item_id: Some("item-1".to_owned()),
            stage_filter: Some("stage1".to_owned()),
            view_mode: ResourceIndexViewMode::CurrentProjection,
        };
        let view = ResourceIndexView {
            resource_id: 1,
            item_id: Some("item-1".to_owned()),
            sections: Vec::new(),
        };
        assert_eq!(
            select_stage1_published_source(&request, &view, &selector)
                .expect_err("current projection must fail")
                .kind(),
            Stage2ReadAdapterErrorKind::InvalidProjection
        );
    }

    #[test]
    fn fact_context_keeps_only_factual_original_values() {
        let resolved = ResourceIndexClassificationDefinition {
            classification_id: "resource.text".to_owned(),
            display_name: "Text".to_owned(),
            explanation: "The canonical Stage 2 text pipeline".to_owned(),
        };
        let context = build_stage2_stage1_fact_context(
            &original_section_with_sensitive_material(),
            &resolved,
        )
        .expect("restricted context");
        assert_eq!(
            context.identity,
            serde_json::json!({"title": "The Analects"})
        );
        assert_eq!(
            context.source_classification.classification_id,
            "resource.document"
        );
        assert_eq!(
            context.resolved_classification.classification_id,
            "resource.text"
        );
        assert_eq!(context.facts.len(), 1);
        assert_eq!(context.facts[0].field_id, "language");
        assert_eq!(context.facts[0].values, vec![serde_json::json!("Chinese")]);
        assert_eq!(context.schema_version, 2);
        assert_eq!(
            context
                .boundary
                .as_ref()
                .expect("v2 boundary")
                .mechanical_label,
            "analects.txt"
        );
        let encoded = serde_json::to_string(&context).expect("context JSON");
        for forbidden in [
            "private",
            "do-not-copy",
            "provenance",
            "human_decision_ref",
            "source_ref",
            "absolute_path",
        ] {
            assert!(!encoded.contains(forbidden), "leaked {forbidden}");
        }
        context.validate().expect("digest-bound context");
    }

    #[test]
    fn fact_context_requires_exact_original_extensions() {
        let mut section = original_section_with_sensitive_material();
        section
            .extensions
            .retain(|extension| extension.extension_key != "identity");
        assert_eq!(
            build_stage2_stage1_fact_context(
                &section,
                &ResourceIndexClassificationDefinition {
                    classification_id: "resource.text".to_owned(),
                    display_name: "Text".to_owned(),
                    explanation: "Text".to_owned(),
                },
            )
            .expect_err("missing identity must fail closed")
            .kind(),
            Stage2ReadAdapterErrorKind::RestrictedContextInvalid
        );
    }

    #[test]
    fn published_custom_fact_is_never_silently_sanitized_or_dropped() {
        let mut section = original_section_with_sensitive_material();
        let source_path = field_contract("custom.source_path", "Source path");
        section.fields.push(ResourceIndexViewField {
            stable_field_key: resource_index_stable_field_key(
                "resource.index.stage1",
                "stage1-schema",
                "custom.source_path",
            ),
            frozen_definition: serde_json::to_value(&source_path).expect("field"),
            current_definition: None,
            values: vec![serde_json::json!("C:\\private\\source.txt")],
            provenance: Vec::new(),
            compatibility: ResourceIndexCompatibility::Current,
            read_only: true,
        });
        let error = build_stage2_stage1_fact_context(
            &section,
            &ResourceIndexClassificationDefinition {
                classification_id: "resource.text".to_owned(),
                display_name: "Text".to_owned(),
                explanation: "Text".to_owned(),
            },
        )
        .expect_err("restricted published custom fact must fail closed");
        assert_eq!(
            error.code(),
            "resource.stage2.fact_context.field_restricted"
        );
        assert_eq!(error.safe_detail(), Some("field_id=custom.source_path"));
    }

    #[test]
    fn oversized_custom_fact_reports_the_exact_field_without_truncation() {
        let mut section = original_section_with_sensitive_material();
        let summary = field_contract("custom.summary", "Summary");
        section.fields.push(ResourceIndexViewField {
            stable_field_key: resource_index_stable_field_key(
                "resource.index.stage1",
                "stage1-schema",
                "custom.summary",
            ),
            frozen_definition: serde_json::to_value(&summary).expect("field"),
            current_definition: None,
            values: vec![serde_json::json!(
                "x".repeat(RESOURCE_STAGE2_MAX_SINGLE_STAGE1_FACT_VALUE_BYTES + 1)
            )],
            provenance: Vec::new(),
            compatibility: ResourceIndexCompatibility::Current,
            read_only: true,
        });
        let error = build_stage2_stage1_fact_context(
            &section,
            &ResourceIndexClassificationDefinition {
                classification_id: "resource.text".to_owned(),
                display_name: "Text".to_owned(),
                explanation: "Text".to_owned(),
            },
        )
        .expect_err("oversized published value must fail closed");
        assert_eq!(
            error.code(),
            "resource.stage2.fact_context.value_size_exceeded"
        );
        assert_eq!(error.safe_detail(), Some("field_id=custom.summary"));
    }

    #[test]
    fn published_custom_fact_count_excess_fails_instead_of_truncating_the_tail() {
        let mut section = original_section_with_sensitive_material();
        for index in 0..RESOURCE_STAGE2_MAX_STAGE1_FACTS {
            let field_id = format!("custom.field_{index:03}");
            let contract = field_contract(&field_id, "Custom fact");
            section.fields.push(ResourceIndexViewField {
                stable_field_key: resource_index_stable_field_key(
                    "resource.index.stage1",
                    "stage1-schema",
                    &field_id,
                ),
                frozen_definition: serde_json::to_value(&contract).expect("field"),
                current_definition: None,
                values: vec![serde_json::json!(index)],
                provenance: Vec::new(),
                compatibility: ResourceIndexCompatibility::Current,
                read_only: true,
            });
        }
        let error = build_stage2_stage1_fact_context(
            &section,
            &ResourceIndexClassificationDefinition {
                classification_id: "resource.text".to_owned(),
                display_name: "Text".to_owned(),
                explanation: "Text".to_owned(),
            },
        )
        .expect_err("the original language fact plus 128 custom facts exceeds the contract");
        assert_eq!(
            error.code(),
            "resource.stage2.fact_context.field_count_exceeded"
        );
        assert_eq!(error.safe_detail(), Some("field_id=custom.field_127"));
    }

    #[test]
    fn oversized_identity_fails_without_rewriting_or_truncating_it() {
        let mut section = original_section_with_sensitive_material();
        section
            .extensions
            .iter_mut()
            .find(|extension| extension.extension_key == "identity")
            .expect("identity extension")
            .value["value"] = serde_json::json!({
            "title": "x".repeat(RESOURCE_STAGE2_MAX_STAGE1_FACT_CONTEXT_BYTES + 1)
        });
        let error = build_stage2_stage1_fact_context(
            &section,
            &ResourceIndexClassificationDefinition {
                classification_id: "resource.text".to_owned(),
                display_name: "Text".to_owned(),
                explanation: "Text".to_owned(),
            },
        )
        .expect_err("oversized identity must fail closed");
        assert_eq!(
            error.code(),
            "resource.stage2.fact_context.identity_size_exceeded"
        );
        assert_eq!(error.safe_detail(), Some("field_id=identity"));
    }
}
