//! Stage-neutral reader for current direct sections and historical YCR data.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID, RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID,
    ResourceIndexCompatibility, ResourceIndexDocument, ResourceIndexPublishedSection,
    ResourceIndexReadRequest, ResourceIndexSchemaManifest, ResourceIndexView,
    ResourceIndexViewExtension, ResourceIndexViewField, ResourceIndexViewMode,
    ResourceIndexViewSection, ResourceStage2PublishedSection, resource_index_stable_field_key,
};

use crate::temporary_index_commit::read_existing_index_document;
use crate::{CredentialFileLock, read_package, recover_backup};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexReadErrorKind {
    InvalidRequest,
    CredentialUnavailable,
    IndexUnavailable,
    ResourceMismatch,
    InvalidDocument,
    ResultInvalid,
}

#[derive(Debug)]
pub struct ResourceIndexReadError {
    kind: ResourceIndexReadErrorKind,
}

impl ResourceIndexReadError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexReadErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            ResourceIndexReadErrorKind::InvalidRequest => "resource.index_read.request_invalid",
            ResourceIndexReadErrorKind::CredentialUnavailable => {
                "resource.index_read.credential_unavailable"
            }
            ResourceIndexReadErrorKind::IndexUnavailable => "resource.index_read.index_unavailable",
            ResourceIndexReadErrorKind::ResourceMismatch => "resource.index_read.resource_mismatch",
            ResourceIndexReadErrorKind::InvalidDocument => "resource.index_read.document_invalid",
            ResourceIndexReadErrorKind::ResultInvalid => "resource.index_read.result_invalid",
        }
    }
}

impl fmt::Display for ResourceIndexReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for ResourceIndexReadError {}

/// Stateless official read port. Authorization and owner identity are absent
/// by design; the authenticated host supplies the already-authorized YCR.
pub struct ResourceIndexReadService;

impl ResourceIndexReadService {
    /// Reads the authorized live YCR under the same per-credential lock used by
    /// writers, then projects it through the stage-neutral reader. The caller
    /// remains responsible for owner authorization and catalog path selection.
    pub fn read_credential(
        credential_path: &Path,
        request: &ResourceIndexReadRequest,
        current_manifests: &[ResourceIndexSchemaManifest],
    ) -> Result<ResourceIndexView, ResourceIndexReadError> {
        request
            .validate()
            .map_err(|_| read_error(ResourceIndexReadErrorKind::InvalidRequest))?;
        let _lock = CredentialFileLock::acquire(credential_path)
            .map_err(|_| read_error(ResourceIndexReadErrorKind::CredentialUnavailable))?;
        recover_backup(credential_path)
            .map_err(|_| read_error(ResourceIndexReadErrorKind::CredentialUnavailable))?;
        let package = read_package(credential_path)
            .map_err(|_| read_error(ResourceIndexReadErrorKind::CredentialUnavailable))?;
        if package.credential.resource_id != request.resource_id {
            return Err(read_error(ResourceIndexReadErrorKind::ResourceMismatch));
        }
        let document = read_existing_index_document(&package)
            .map_err(|_| read_error(ResourceIndexReadErrorKind::InvalidDocument))?
            .ok_or_else(|| read_error(ResourceIndexReadErrorKind::IndexUnavailable))?;
        Self::read(
            package.credential.resource_id,
            &document,
            request,
            current_manifests,
        )
    }

    pub fn read(
        resource_id: u64,
        document: &ResourceIndexDocument,
        request: &ResourceIndexReadRequest,
        current_manifests: &[ResourceIndexSchemaManifest],
    ) -> Result<ResourceIndexView, ResourceIndexReadError> {
        request
            .validate()
            .map_err(|_| read_error(ResourceIndexReadErrorKind::InvalidRequest))?;
        if resource_id == 0 || request.resource_id != resource_id {
            return Err(read_error(ResourceIndexReadErrorKind::InvalidRequest));
        }
        document
            .validate()
            .map_err(|_| read_error(ResourceIndexReadErrorKind::InvalidDocument))?;
        if current_manifests
            .iter()
            .any(|manifest| manifest.validate().is_err())
        {
            return Err(read_error(ResourceIndexReadErrorKind::InvalidRequest));
        }

        let mut sections = Vec::new();
        for raw in &document.published_sections {
            let metadata = RawSectionMetadata::from_value(raw);
            if !metadata.matches(request) {
                continue;
            }
            if metadata.schema_id.as_deref() == Some(RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID) {
                let Ok(section) =
                    serde_json::from_value::<ResourceStage2PublishedSection>(raw.clone())
                else {
                    sections.push(project_raw_section(
                        raw,
                        metadata,
                        ResourceIndexCompatibility::Corrupt,
                    ));
                    continue;
                };
                if section.data.key.resource_id != resource_id {
                    sections.push(project_raw_section(
                        raw,
                        metadata,
                        ResourceIndexCompatibility::Corrupt,
                    ));
                    continue;
                }
                let current_manifest = select_current_manifest_for_contract(
                    &section.data.key.stage_id,
                    &section.data.key.schema_id,
                    &section.data.accepted.classification_id,
                    current_manifests,
                );
                match crate::stage2_read_adapter::project_stage2_section(
                    &section,
                    request.view_mode,
                    current_manifest,
                ) {
                    Ok(section) => sections.push(section),
                    Err(_) => sections.push(project_raw_section(
                        raw,
                        metadata,
                        ResourceIndexCompatibility::Corrupt,
                    )),
                }
                continue;
            }
            if metadata.schema_id.as_deref() != Some(RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID) {
                sections.push(project_raw_section(
                    raw,
                    metadata,
                    ResourceIndexCompatibility::LegacyReadOnly,
                ));
                continue;
            }
            let Ok(section) = serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone())
            else {
                sections.push(project_raw_section(
                    raw,
                    metadata,
                    ResourceIndexCompatibility::Corrupt,
                ));
                continue;
            };
            if section.validate().is_err() || section.data.key.resource_id != resource_id {
                sections.push(project_raw_section(
                    raw,
                    metadata,
                    ResourceIndexCompatibility::Corrupt,
                ));
                continue;
            }
            sections.push(project_direct_section(
                &section,
                request.view_mode,
                select_current_manifest(&section, current_manifests),
            )?);
        }

        let has_legacy_state =
            document.published_sections.is_empty() || document.index_stage != Default::default();
        if has_legacy_state
            && request
                .stage_filter
                .as_deref()
                .is_none_or(is_legacy_stage_filter)
            && request
                .item_id
                .as_deref()
                .is_none_or(|item_id| document.items.iter().any(|item| item.item_id == item_id))
        {
            sections.push(project_legacy_document(
                document,
                request.item_id.as_deref(),
            )?);
        }
        sections.sort_by(|left, right| {
            (
                left.item_id.as_deref(),
                left.stage_id.as_str(),
                left.record_id.as_str(),
                left.publication_revision,
            )
                .cmp(&(
                    right.item_id.as_deref(),
                    right.stage_id.as_str(),
                    right.record_id.as_str(),
                    right.publication_revision,
                ))
        });
        let view = ResourceIndexView {
            resource_id,
            item_id: request.item_id.clone(),
            sections,
        };
        view.validate()
            .map_err(|_| read_error(ResourceIndexReadErrorKind::ResultInvalid))?;
        Ok(view)
    }
}

/// Returns whether the current Stage 1 field contract differs from the
/// accepted, frozen contract represented by this current-projection view.
/// Classification and legacy-format compatibility are intentionally excluded:
/// this signal only drives the standard catalog's field-contract stale hint.
#[must_use]
pub fn stage1_field_contract_update_detected(view: &ResourceIndexView) -> bool {
    view.sections
        .iter()
        .filter(|section| {
            section.stage_id == crate::stage1_direct::RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID
        })
        .flat_map(|section| &section.fields)
        .any(|field| {
            matches!(
                field.compatibility,
                ResourceIndexCompatibility::DefinitionChanged
                    | ResourceIndexCompatibility::RemovedLegacy
            )
        })
}

fn project_direct_section(
    section: &ResourceIndexPublishedSection,
    mode: ResourceIndexViewMode,
    current_manifest: Option<&ResourceIndexSchemaManifest>,
) -> Result<ResourceIndexViewSection, ResourceIndexReadError> {
    let key = &section.data.key;
    let mut fields = Vec::with_capacity(section.data.accepted.fields.len());
    let mut seen = BTreeSet::new();
    let mut section_compatibility = if section.data.source_locators.is_empty() {
        ResourceIndexCompatibility::LegacyReadable
    } else {
        ResourceIndexCompatibility::Current
    };
    for accepted in &section.data.accepted.fields {
        let frozen = section
            .manifest
            .field_definitions
            .iter()
            .find(|definition| definition.field_id == accepted.field_id)
            .expect("a validated direct section binds every accepted field");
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
        let stable_field_key =
            resource_index_stable_field_key(&key.stage_id, &key.schema_id, &accepted.field_id);
        seen.insert(accepted.field_id.as_str());
        fields.push(ResourceIndexViewField {
            stable_field_key,
            frozen_definition: json_value(frozen)?,
            current_definition,
            values: accepted.value.clone().into_iter().collect(),
            provenance: accepted
                .provenance
                .iter()
                .map(json_value)
                .collect::<Result<Vec<_>, _>>()?,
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

    let classification_definition = section
        .manifest
        .classification_definitions
        .iter()
        .find(|definition| definition.classification_id == section.data.accepted.classification_id);
    let extensions = vec![
        ResourceIndexViewExtension {
            extension_key: "identity".to_owned(),
            value: json!({
                "value": section.data.accepted.identity,
                "provenance": section.data.accepted.identity_provenance,
                "human_decision_ref": section.data.accepted.identity_human_decision_ref,
            }),
            compatibility: section_compatibility,
        },
        ResourceIndexViewExtension {
            extension_key: "classification".to_owned(),
            value: json!({
                "classification_id": section.data.accepted.classification_id,
                "frozen_definition": classification_definition,
                "provenance": section.data.accepted.classification_provenance,
                "human_decision_ref": section.data.accepted.classification_human_decision_ref,
            }),
            compatibility: section_compatibility,
        },
        ResourceIndexViewExtension {
            extension_key: "boundary".to_owned(),
            value: json_value(&section.data.accepted.boundary)?,
            compatibility: ResourceIndexCompatibility::Current,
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

fn project_raw_section(
    raw: &Value,
    metadata: RawSectionMetadata,
    compatibility: ResourceIndexCompatibility,
) -> ResourceIndexViewSection {
    let digest = sha256_json(raw);
    ResourceIndexViewSection {
        item_id: metadata.item_id,
        stage_id: metadata
            .stage_id
            .unwrap_or_else(|| "unknown_stage".to_owned()),
        schema_id: metadata
            .payload_schema_id
            .or(metadata.schema_id)
            .unwrap_or_else(|| "unknown.schema".to_owned()),
        schema_version: metadata.schema_version.unwrap_or(1).max(1),
        publication_revision: metadata.publication_revision.unwrap_or(1).max(1),
        record_id: metadata
            .record_id
            .unwrap_or_else(|| format!("unknown_record_{}", &digest[..32])),
        data_revision: metadata.data_revision.unwrap_or(1).max(1),
        index_revision: metadata.index_revision.unwrap_or(1).max(1),
        schema_manifest_sha256: metadata
            .schema_manifest_sha256
            .filter(|value| valid_sha256(value))
            .unwrap_or_else(|| digest.clone()),
        compatibility,
        source_locators: Vec::new(),
        fields: Vec::new(),
        extensions: vec![ResourceIndexViewExtension {
            extension_key: "raw_section".to_owned(),
            value: raw.clone(),
            compatibility,
        }],
    }
}

fn project_legacy_document(
    document: &ResourceIndexDocument,
    item_id: Option<&str>,
) -> Result<ResourceIndexViewSection, ResourceIndexReadError> {
    let payload = match item_id {
        Some(item_id) => json!({
            "source_snapshot": document.source_snapshot,
            "item": document.items.iter().find(|item| item.item_id == item_id),
            "index_stage": document.index_stage,
            "provenance": document.provenance,
        }),
        None => json!({
            "source_snapshot": document.source_snapshot,
            "package_script_facts": document.package_script_facts,
            "package_semantics": document.package_semantics,
            "items": document.items,
            "index_stage": document.index_stage,
            "provenance": document.provenance,
        }),
    };
    let digest = sha256_json(&payload);
    let record_id = format!("legacy_record_{}", &digest[..40]);
    let extension = ResourceIndexViewExtension {
        extension_key: "legacy_document".to_owned(),
        value: payload,
        compatibility: ResourceIndexCompatibility::LegacyReadOnly,
    };
    Ok(ResourceIndexViewSection {
        item_id: item_id.map(str::to_owned),
        stage_id: "stage1_legacy".to_owned(),
        schema_id: document.schema_id.clone(),
        schema_version: u64::from(document.schema_version),
        publication_revision: document.document_revision,
        record_id,
        data_revision: document.document_revision,
        index_revision: document.document_revision,
        schema_manifest_sha256: digest,
        compatibility: ResourceIndexCompatibility::LegacyReadOnly,
        source_locators: Vec::new(),
        fields: Vec::new(),
        extensions: vec![extension],
    })
}

fn select_current_manifest<'a>(
    section: &ResourceIndexPublishedSection,
    manifests: &'a [ResourceIndexSchemaManifest],
) -> Option<&'a ResourceIndexSchemaManifest> {
    select_current_manifest_for_contract(
        &section.data.key.stage_id,
        &section.data.key.schema_id,
        &section.data.accepted.classification_id,
        manifests,
    )
}

fn select_current_manifest_for_contract<'a>(
    stage_id: &str,
    schema_id: &str,
    classification_id: &str,
    manifests: &'a [ResourceIndexSchemaManifest],
) -> Option<&'a ResourceIndexSchemaManifest> {
    let candidates = manifests
        .iter()
        .filter(|manifest| manifest.stage_id == stage_id && manifest.schema_id == schema_id)
        .collect::<Vec<_>>();
    candidates
        .iter()
        .copied()
        .filter(|manifest| {
            manifest
                .classification_definitions
                .iter()
                .any(|definition| definition.classification_id == classification_id)
        })
        .max_by_key(|manifest| manifest.schema_version)
        // Historical callers supplied one stage-wide manifest. Keep that
        // projection readable, but never guess once target-specific manifests
        // coexist for the same stage/schema.
        .or_else(|| (candidates.len() == 1).then_some(candidates[0]))
}

fn merge_compatibility(
    current: ResourceIndexCompatibility,
    candidate: ResourceIndexCompatibility,
) -> ResourceIndexCompatibility {
    let rank = |value| match value {
        ResourceIndexCompatibility::Current => 0,
        ResourceIndexCompatibility::LegacyReadable => 1,
        ResourceIndexCompatibility::DefinitionChanged => 2,
        ResourceIndexCompatibility::ClassificationChanged => 3,
        ResourceIndexCompatibility::RemovedLegacy => 4,
        ResourceIndexCompatibility::LegacyReadOnly => 5,
        ResourceIndexCompatibility::UnmappedLegacy => 6,
        ResourceIndexCompatibility::Corrupt => 7,
    };
    if rank(candidate) > rank(current) {
        candidate
    } else {
        current
    }
}

fn is_legacy_stage_filter(value: &str) -> bool {
    value == "stage1_legacy"
}

fn json_value<T: Serialize>(value: &T) -> Result<Value, ResourceIndexReadError> {
    serde_json::to_value(value).map_err(|_| read_error(ResourceIndexReadErrorKind::ResultInvalid))
}

fn sha256_json(value: &Value) -> String {
    let bytes = serde_json::to_vec(value).expect("JSON values always serialize");
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Default)]
struct RawSectionMetadata {
    schema_id: Option<String>,
    payload_schema_id: Option<String>,
    schema_version: Option<u64>,
    publication_revision: Option<u64>,
    record_id: Option<String>,
    resource_id: Option<u64>,
    item_id: Option<String>,
    stage_id: Option<String>,
    schema_manifest_sha256: Option<String>,
    data_revision: Option<u64>,
    index_revision: Option<u64>,
}

impl RawSectionMetadata {
    fn from_value(value: &Value) -> Self {
        let data = value.get("data");
        let key = data.and_then(|value| value.get("key"));
        let index = value.get("index");
        Self {
            schema_id: string_at(value, "schema_id"),
            payload_schema_id: key.and_then(|value| string_at(value, "schema_id")),
            schema_version: key
                .and_then(|value| u64_at(value, "schema_version"))
                .or_else(|| u64_at(value, "schema_version")),
            publication_revision: key.and_then(|value| u64_at(value, "publication_revision")),
            record_id: key.and_then(|value| string_at(value, "record_id")),
            resource_id: key.and_then(|value| u64_at(value, "resource_id")),
            item_id: key.and_then(|value| string_at(value, "item_id")),
            stage_id: key.and_then(|value| string_at(value, "stage_id")),
            schema_manifest_sha256: key
                .and_then(|value| string_at(value, "schema_manifest_sha256")),
            data_revision: data.and_then(|value| u64_at(value, "data_revision")),
            index_revision: index.and_then(|value| u64_at(value, "index_revision")),
        }
    }

    fn matches(&self, request: &ResourceIndexReadRequest) -> bool {
        if self
            .resource_id
            .is_some_and(|resource_id| resource_id != request.resource_id)
        {
            return false;
        }
        if let Some(expected) = request.item_id.as_deref() {
            if self.item_id.as_deref() != Some(expected) {
                return false;
            }
        }
        if let Some(expected) = request.stage_filter.as_deref() {
            if self.stage_id.as_deref() != Some(expected) {
                return false;
            }
        }
        true
    }
}

fn string_at(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| {
            !value.is_empty() && value.is_ascii() && !value.contains(char::is_whitespace)
        })
        .map(str::to_owned)
}

fn u64_at(value: &Value, key: &str) -> Option<u64> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
}

const fn read_error(kind: ResourceIndexReadErrorKind) -> ResourceIndexReadError {
    ResourceIndexReadError { kind }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        RESOURCE_INDEX_PIPELINE_PROFILE_QUICK, RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
        RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION, ResourceBoundaryKind,
        ResourceIndexClassificationDefinition, ResourceIndexCompatibility, ResourceIndexDocument,
        ResourceIndexDocumentProvenance, ResourceIndexReadRequest, ResourceIndexSchemaManifest,
        ResourceIndexSourceSnapshot, ResourceIndexView, ResourceIndexViewField,
        ResourceIndexViewMode, ResourceIndexViewSection, ResourceManagerFactCompleteness,
        ResourceManagerPackageLlmSemantics, ResourceManagerPackageScriptFacts,
        ResourceStage1PendingResourceTargetKind, resource_index_schema_manifest_sha256,
    };

    use crate::stage1_direct::{
        RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID, stage1_direct_pipeline_target_field_catalog,
    };

    use super::{
        ResourceIndexReadErrorKind, ResourceIndexReadService, select_current_manifest_for_contract,
        stage1_field_contract_update_detected,
    };

    fn compatibility_view(
        stage_id: &str,
        compatibility: ResourceIndexCompatibility,
        value: serde_json::Value,
    ) -> ResourceIndexView {
        ResourceIndexView {
            resource_id: 1,
            item_id: None,
            sections: vec![ResourceIndexViewSection {
                item_id: Some("item_1".to_owned()),
                stage_id: stage_id.to_owned(),
                schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
                schema_version: 1,
                publication_revision: 1,
                record_id: "record_1".to_owned(),
                data_revision: 1,
                index_revision: 1,
                schema_manifest_sha256: "a".repeat(64),
                compatibility,
                source_locators: Vec::new(),
                fields: vec![ResourceIndexViewField {
                    stable_field_key:
                        "resource.index.stage1:yichen.resource.stage1_review_projection:legacy_name"
                            .to_owned(),
                    frozen_definition: json!({
                        "field_id": "legacy_name",
                        "display_name": "旧名称"
                    }),
                    current_definition: None,
                    values: vec![value],
                    provenance: Vec::new(),
                    compatibility,
                    read_only: true,
                }],
                extensions: Vec::new(),
            }],
        }
    }

    #[test]
    fn stage1_field_contract_drift_detects_added_changed_and_removed_fields_only() {
        for compatibility in [
            ResourceIndexCompatibility::DefinitionChanged,
            ResourceIndexCompatibility::RemovedLegacy,
        ] {
            let view = compatibility_view(
                RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID,
                compatibility,
                json!("保留的旧值"),
            );
            assert!(stage1_field_contract_update_detected(&view));
            assert!(view.sections[0].fields[0].read_only);
            assert_eq!(view.sections[0].fields[0].values, vec![json!("保留的旧值")]);
        }

        for compatibility in [
            ResourceIndexCompatibility::Current,
            ResourceIndexCompatibility::ClassificationChanged,
            ResourceIndexCompatibility::LegacyReadable,
            ResourceIndexCompatibility::LegacyReadOnly,
            ResourceIndexCompatibility::UnmappedLegacy,
            ResourceIndexCompatibility::Corrupt,
        ] {
            let view = compatibility_view(
                RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID,
                compatibility,
                json!("value"),
            );
            assert!(!stage1_field_contract_update_detected(&view));
        }
        let stage2 = compatibility_view(
            "resource.index.stage2",
            ResourceIndexCompatibility::DefinitionChanged,
            json!("value"),
        );
        assert!(!stage1_field_contract_update_detected(&stage2));
    }

    #[test]
    fn current_projection_manifests_are_selected_by_target_classification() {
        let pipeline = crate::pipeline::resource_index_pipeline_batch_snapshot(
            RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
        )
        .expect("pipeline snapshot");
        let left = pipeline.item_plans.first().expect("first item contract");
        let right = pipeline
            .item_plans
            .iter()
            .find(|plan| plan.classification_id != left.classification_id)
            .expect("second item contract");
        let mut custom = pipeline
            .root_plan
            .steps
            .iter()
            .flat_map(|step| step.fields.iter())
            .next()
            .expect("root field")
            .field
            .clone();
        custom.field_id = "custom.reader_note".to_owned();
        custom.display_name = "Reader note".to_owned();
        let custom_fields = vec![custom];

        let root_definition = ResourceIndexClassificationDefinition {
            classification_id: pipeline.root_plan.classification_id.clone(),
            display_name: pipeline.root_plan.display_name.clone(),
            explanation: pipeline.root_plan.classification_description.clone(),
        };
        let left_definition = pipeline
            .classification_definitions
            .iter()
            .find(|definition| definition.classification_id == left.classification_id)
            .expect("left definition")
            .clone();
        let right_definition = pipeline
            .classification_definitions
            .iter()
            .find(|definition| definition.classification_id == right.classification_id)
            .expect("right definition")
            .clone();
        let make_manifest = |target_kind, definition: ResourceIndexClassificationDefinition| {
            let fields = stage1_direct_pipeline_target_field_catalog(
                &pipeline,
                &custom_fields,
                target_kind,
                &definition.classification_id,
            )
            .expect("target fields");
            let mut manifest = ResourceIndexSchemaManifest {
                schema_manifest_sha256: String::new(),
                stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
                schema_id: RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
                schema_version: u64::from(RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION),
                field_definitions: fields,
                classification_definitions: vec![definition],
                created_at_unix_ms: 1,
            };
            manifest.schema_manifest_sha256 =
                resource_index_schema_manifest_sha256(&manifest).expect("manifest hash");
            manifest.validate().expect("manifest");
            manifest
        };
        let manifests = vec![
            make_manifest(
                ResourceStage1PendingResourceTargetKind::Package,
                root_definition,
            ),
            make_manifest(
                ResourceStage1PendingResourceTargetKind::Item,
                left_definition,
            ),
            make_manifest(
                ResourceStage1PendingResourceTargetKind::Item,
                right_definition,
            ),
        ];

        let selected_manifest = |classification_id: &str| {
            let manifest = select_current_manifest_for_contract(
                RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID,
                RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
                classification_id,
                &manifests,
            )
            .expect("matching target manifest");
            assert_eq!(
                manifest.classification_definitions[0].classification_id,
                classification_id
            );
            manifest
        };
        let selected_ids = |classification_id: &str| {
            selected_manifest(classification_id)
                .field_definitions
                .iter()
                .map(|field| field.field_id.clone())
                .collect::<BTreeSet<_>>()
        };
        let expected_items = crate::pipeline::builtin_stage1_identity_field_definitions()
            .into_iter()
            .map(|field| field.field_id)
            .collect::<BTreeSet<_>>();

        assert_eq!(
            selected_ids(&pipeline.root_plan.classification_id),
            BTreeSet::new()
        );
        assert_eq!(selected_ids(&left.classification_id), expected_items);
        assert_eq!(selected_ids(&right.classification_id), expected_items);
        assert!(!expected_items.contains("custom.reader_note"));
        assert!(
            select_current_manifest_for_contract(
                RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID,
                RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
                "resource.unknown",
                &manifests,
            )
            .is_none()
        );
    }

    #[test]
    fn unified_reader_isolates_unknown_and_corrupt_sections() {
        let document = ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(512),
                captured_at_unix_ms: 20,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(10),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(512),
                observed_at_unix_ms: 20,
                extractor_id: "fixture.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: vec![
                json!({
                    "schema_id": "future.index_section",
                    "schema_version": 1,
                    "data": {"key": {
                        "stage_id": "future_stage",
                        "schema_id": "future.payload",
                        "schema_version": 1,
                        "publication_revision": 1,
                        "record_id": "future_record",
                        "item_id": "track_01",
                        "schema_manifest_sha256": "a".repeat(64)
                    }},
                    "index": {"index_revision": 1}
                }),
                json!({
                    "schema_id": yichen_contracts::RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID,
                    "schema_version": 1,
                    "data": {"key": {
                        "resource_id": 41,
                        "stage_id": "resource.index.stage1",
                        "schema_id": "yichen.resource.stage1_review_projection",
                        "schema_version": 1,
                        "publication_revision": 1,
                        "record_id": "broken_record",
                        "item_id": "track_01",
                        "schema_manifest_sha256": "b".repeat(64)
                    }},
                    "index": {"index_revision": 1}
                }),
            ],
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "resource-index-run-fixture".to_owned(),
                pipeline_id: "fixture.pipeline".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["fixture.extractor".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 30,
            },
        };
        let request = ResourceIndexReadRequest {
            resource_id: 41,
            item_id: None,
            stage_filter: None,
            view_mode: ResourceIndexViewMode::Original,
        };
        document.validate().expect("valid fixture document");
        let mut forbidden_unknown = document.clone();
        forbidden_unknown.published_sections[0]["resource_id"] = json!(41);
        assert!(
            forbidden_unknown.validate().is_err(),
            "unknown raw sections must not gain a resource_id exemption"
        );

        let view =
            ResourceIndexReadService::read(41, &document, &request, &[]).expect("unified view");

        assert_eq!(view.sections.len(), 2);
        assert!(
            view.sections
                .iter()
                .all(|section| section.item_id.as_deref() == Some("track_01"))
        );
        assert!(view.sections.iter().any(|section| {
            section.record_id == "future_record"
                && section.compatibility == ResourceIndexCompatibility::LegacyReadOnly
        }));
        assert!(view.sections.iter().any(|section| {
            section.record_id == "broken_record"
                && section.compatibility == ResourceIndexCompatibility::Corrupt
        }));

        let filtered = ResourceIndexReadService::read(
            41,
            &document,
            &ResourceIndexReadRequest {
                resource_id: 41,
                item_id: Some("track_02".to_owned()),
                stage_filter: None,
                view_mode: ResourceIndexViewMode::Original,
            },
            &[],
        )
        .expect("non-matching item view");
        assert!(filtered.sections.is_empty());
    }

    #[test]
    fn credential_reader_rejects_an_unavailable_authorized_path() {
        let request = ResourceIndexReadRequest {
            resource_id: 41,
            item_id: None,
            stage_filter: None,
            view_mode: ResourceIndexViewMode::Original,
        };
        let missing = std::env::temp_dir().join(format!(
            "yichen-unified-index-missing-{}-{}.ycr",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("test clock")
                .as_nanos()
        ));

        assert_eq!(
            ResourceIndexReadService::read_credential(&missing, &request, &[])
                .expect_err("missing credential")
                .kind(),
            ResourceIndexReadErrorKind::CredentialUnavailable
        );
    }
}
