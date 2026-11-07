//! Stage 1 direct-review publication records and durable pair transitions.
//!
//! This module does not parse model output and never calls the legacy review
//! publisher. It transforms one immutable accepted direct record into a typed
//! data/index pair and advances only one durable publication receipt at a time.

use std::fmt;

use serde_json::Value;
use yichen_contracts::{
    RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID, RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION,
    ResourceIndexPipelineFieldIndexProjection, ResourceIndexPublicationPair,
    ResourceIndexPublicationPairState, ResourceIndexPublishedDataRecord,
    ResourceIndexPublishedFieldIndex, ResourceIndexPublishedIndexRecord,
    ResourceIndexPublishedRecordKey, ResourceIndexPublishedSection, ResourceIndexSchemaManifest,
    ResourceIndexSourceLocator, ResourceStage1AcceptedFieldStatus,
    ResourceStage1AcceptedReviewPayload, resource_index_classification_catalog_sha256,
    resource_index_field_catalog_sha256, resource_index_published_data_digest,
    resource_index_published_field_sha256, resource_index_published_index_digest,
    resource_index_stable_field_key,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1DirectPublicationErrorKind {
    InvalidAcceptedPayload,
    InvalidManifest,
    InvalidPair,
    InvalidTransition,
    ExistingSectionCorrupt,
    DuplicateConflict,
    SerializationFailed,
}

#[derive(Debug)]
pub struct Stage1DirectPublicationError {
    kind: Stage1DirectPublicationErrorKind,
}

impl Stage1DirectPublicationError {
    #[must_use]
    pub const fn kind(&self) -> Stage1DirectPublicationErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self.kind {
            Stage1DirectPublicationErrorKind::InvalidAcceptedPayload => {
                "resource.stage1.publish.accepted_invalid"
            }
            Stage1DirectPublicationErrorKind::InvalidManifest => {
                "resource.stage1.publish.manifest_invalid"
            }
            Stage1DirectPublicationErrorKind::InvalidPair => "resource.stage1.publish.pair_invalid",
            Stage1DirectPublicationErrorKind::InvalidTransition => {
                "resource.stage1.publish.transition_invalid"
            }
            Stage1DirectPublicationErrorKind::ExistingSectionCorrupt => {
                "resource.stage1.publish.existing_section_corrupt"
            }
            Stage1DirectPublicationErrorKind::DuplicateConflict => {
                "resource.stage1.publish.duplicate_conflict"
            }
            Stage1DirectPublicationErrorKind::SerializationFailed => {
                "resource.stage1.publish.serialization_failed"
            }
        }
    }
}

impl fmt::Display for Stage1DirectPublicationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Stage1DirectPublicationError {}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Stage1DirectPublishedSectionInspection {
    NotFound,
    Found(ResourceIndexPublishedSection),
    Corrupt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1DirectPublishedSectionMerge {
    pub wrote_section: bool,
    pub raw_section: Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage1DirectPublicationReceipt {
    YcrWritten {
        document_revision: u64,
        document_digest: String,
    },
    DataWritten {
        data_digest: String,
        catalog_revision: u64,
    },
    IndexWritten {
        index_digest: String,
    },
    Verified,
}

pub fn build_stage1_direct_published_section(
    accepted: &ResourceStage1AcceptedReviewPayload,
    manifest: &ResourceIndexSchemaManifest,
) -> Result<ResourceIndexPublishedSection, Stage1DirectPublicationError> {
    build_stage1_direct_published_section_inner(accepted, manifest, &[])
}

/// Builds a new formal direct-publication segment with host-resolved source
/// locations. Production publication must use this entry point; the empty
/// legacy builder above remains only for reading and deterministic migration
/// fixtures created before source locators became part of the formal record.
pub fn build_stage1_direct_published_section_with_sources(
    accepted: &ResourceStage1AcceptedReviewPayload,
    manifest: &ResourceIndexSchemaManifest,
    source_locators: &[ResourceIndexSourceLocator],
) -> Result<ResourceIndexPublishedSection, Stage1DirectPublicationError> {
    if source_locators.is_empty() {
        return Err(error(
            Stage1DirectPublicationErrorKind::InvalidAcceptedPayload,
        ));
    }
    build_stage1_direct_published_section_inner(accepted, manifest, source_locators)
}

fn build_stage1_direct_published_section_inner(
    accepted: &ResourceStage1AcceptedReviewPayload,
    manifest: &ResourceIndexSchemaManifest,
    source_locators: &[ResourceIndexSourceLocator],
) -> Result<ResourceIndexPublishedSection, Stage1DirectPublicationError> {
    accepted
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidAcceptedPayload))?;
    manifest
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidManifest))?;
    let record = &accepted.record;
    if manifest.schema_manifest_sha256 != record.schema_manifest_sha256
        || manifest.stage_id != record.stage_id
    {
        return Err(error(Stage1DirectPublicationErrorKind::InvalidManifest));
    }
    let key = ResourceIndexPublishedRecordKey {
        record_id: record.record_id.clone(),
        resource_id: record.resource_id,
        item_id: record.item_id.clone(),
        stage_id: record.stage_id.clone(),
        schema_id: manifest.schema_id.clone(),
        schema_version: manifest.schema_version,
        publication_revision: record.publication_revision,
        source_digest: record.source_fence_sha256.clone(),
        canonical_content_sha256: record.canonical_content_sha256.clone(),
        field_catalog_sha256: resource_index_field_catalog_sha256(manifest)
            .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidManifest))?,
        classification_catalog_sha256: resource_index_classification_catalog_sha256(manifest)
            .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidManifest))?,
        schema_manifest_sha256: manifest.schema_manifest_sha256.clone(),
    };
    let mut data = ResourceIndexPublishedDataRecord {
        key: key.clone(),
        data_revision: record.publication_revision,
        accepted: record.clone(),
        representative_image_ref: None,
        source_locators: source_locators.to_vec(),
        data_digest: String::new(),
    };
    data.data_digest = resource_index_published_data_digest(&data)
        .map_err(|_| error(Stage1DirectPublicationErrorKind::SerializationFailed))?;

    let mut fields = Vec::with_capacity(record.fields.len());
    for accepted_field in &record.fields {
        let definition = manifest
            .field_definitions
            .iter()
            .find(|definition| definition.field_id == accepted_field.field_id)
            .ok_or_else(|| error(Stage1DirectPublicationErrorKind::InvalidManifest))?;
        fields.push(ResourceIndexPublishedFieldIndex {
            stable_field_key: resource_index_stable_field_key(
                &record.stage_id,
                &manifest.schema_id,
                &accepted_field.field_id,
            ),
            field_id: accepted_field.field_id.clone(),
            projection: definition.index_projection,
            data_field_sha256: resource_index_published_field_sha256(accepted_field)
                .map_err(|_| error(Stage1DirectPublicationErrorKind::SerializationFailed))?,
            searchable_value: match (definition.index_projection, accepted_field.status) {
                (
                    ResourceIndexPipelineFieldIndexProjection::Searchable,
                    ResourceStage1AcceptedFieldStatus::Value,
                ) => accepted_field.value.clone(),
                _ => None,
            },
        });
    }
    let mut index = ResourceIndexPublishedIndexRecord {
        key,
        index_revision: record.publication_revision,
        data_digest: data.data_digest.clone(),
        identity: record.identity.clone(),
        classification_id: record.classification_id.clone(),
        fields,
        index_digest: String::new(),
    };
    index.index_digest = resource_index_published_index_digest(&index)
        .map_err(|_| error(Stage1DirectPublicationErrorKind::SerializationFailed))?;
    let section = ResourceIndexPublishedSection {
        schema_id: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION,
        manifest: manifest.clone(),
        data,
        index,
    };
    section
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidAcceptedPayload))?;
    Ok(section)
}

pub fn merge_stage1_direct_published_section(
    sections: &mut Vec<Value>,
    section: &ResourceIndexPublishedSection,
) -> Result<Stage1DirectPublishedSectionMerge, Stage1DirectPublicationError> {
    section
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidAcceptedPayload))?;
    let raw = serde_json::to_value(section)
        .map_err(|_| error(Stage1DirectPublicationErrorKind::SerializationFailed))?;
    for existing in sections.iter() {
        if !is_same_published_record(
            existing,
            &section.data.key.record_id,
            section.data.key.publication_revision,
        ) {
            continue;
        }
        let existing = serde_json::from_value::<ResourceIndexPublishedSection>(existing.clone())
            .map_err(|_| error(Stage1DirectPublicationErrorKind::ExistingSectionCorrupt))?;
        existing
            .validate()
            .map_err(|_| error(Stage1DirectPublicationErrorKind::ExistingSectionCorrupt))?;
        if existing == *section {
            return Ok(Stage1DirectPublishedSectionMerge {
                wrote_section: false,
                raw_section: raw,
            });
        }
        return Err(error(Stage1DirectPublicationErrorKind::DuplicateConflict));
    }
    sections.push(raw.clone());
    Ok(Stage1DirectPublishedSectionMerge {
        wrote_section: true,
        raw_section: raw,
    })
}

#[must_use]
pub fn inspect_stage1_direct_published_section(
    sections: &[Value],
    record_id: &str,
    publication_revision: u64,
) -> Stage1DirectPublishedSectionInspection {
    for existing in sections {
        if !is_same_published_record(existing, record_id, publication_revision) {
            continue;
        }
        let Ok(section) = serde_json::from_value::<ResourceIndexPublishedSection>(existing.clone())
        else {
            return Stage1DirectPublishedSectionInspection::Corrupt;
        };
        if section.data.key.record_id == record_id
            && section.data.key.publication_revision == publication_revision
        {
            return if section.validate().is_ok() {
                Stage1DirectPublishedSectionInspection::Found(section)
            } else {
                Stage1DirectPublishedSectionInspection::Corrupt
            };
        }
    }
    Stage1DirectPublishedSectionInspection::NotFound
}

pub fn advance_stage1_direct_publication_pair(
    current: &ResourceIndexPublicationPair,
    receipt: Stage1DirectPublicationReceipt,
    section: &ResourceIndexPublishedSection,
    now_unix_ms: u64,
) -> Result<ResourceIndexPublicationPair, Stage1DirectPublicationError> {
    current
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidPair))?;
    section
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidAcceptedPayload))?;
    if now_unix_ms < current.updated_at_unix_ms
        || current.record_id != section.data.key.record_id
        || current.publication_revision != section.data.key.publication_revision
        || current.resource_id != section.data.key.resource_id
        || current.item_id != section.data.key.item_id
        || current.stage_id != section.data.key.stage_id
        || current.schema_manifest_sha256 != section.data.key.schema_manifest_sha256
        || current.canonical_content_sha256 != section.data.key.canonical_content_sha256
    {
        return Err(error(Stage1DirectPublicationErrorKind::InvalidPair));
    }
    let mut next = current.clone();
    next.updated_at_unix_ms = now_unix_ms;
    next.last_error_code = None;
    match (current.state, receipt) {
        (
            ResourceIndexPublicationPairState::Prepared,
            Stage1DirectPublicationReceipt::YcrWritten {
                document_revision,
                document_digest,
            },
        ) if document_revision > 0 && valid_sha256(&document_digest) => {
            next.ycr_document_revision = Some(document_revision);
            next.ycr_document_digest = Some(document_digest);
            next.state = ResourceIndexPublicationPairState::YcrWritten;
        }
        (
            ResourceIndexPublicationPairState::YcrWritten,
            Stage1DirectPublicationReceipt::DataWritten {
                data_digest,
                catalog_revision,
            },
        ) if data_digest == section.data.data_digest && catalog_revision > 0 => {
            next.data_digest = Some(data_digest);
            next.catalog_revision = Some(catalog_revision);
            next.state = ResourceIndexPublicationPairState::DataWritten;
        }
        (
            ResourceIndexPublicationPairState::DataWritten,
            Stage1DirectPublicationReceipt::IndexWritten { index_digest },
        ) if index_digest == section.index.index_digest => {
            next.index_digest = Some(index_digest);
            next.state = ResourceIndexPublicationPairState::IndexWritten;
        }
        (
            ResourceIndexPublicationPairState::IndexWritten,
            Stage1DirectPublicationReceipt::Verified,
        ) if current.data_digest.as_deref() == Some(section.data.data_digest.as_str())
            && current.index_digest.as_deref() == Some(section.index.index_digest.as_str()) =>
        {
            next.state = ResourceIndexPublicationPairState::Verified;
        }
        _ => return Err(error(Stage1DirectPublicationErrorKind::InvalidTransition)),
    }
    next.validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidTransition))?;
    Ok(next)
}

pub fn mark_stage1_direct_publication_pair_error(
    current: &ResourceIndexPublicationPair,
    error_code: &str,
    now_unix_ms: u64,
) -> Result<ResourceIndexPublicationPair, Stage1DirectPublicationError> {
    current
        .validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidPair))?;
    if error_code.trim().is_empty()
        || error_code.contains(char::is_whitespace)
        || error_code.len() > 255
        || now_unix_ms < current.updated_at_unix_ms
    {
        return Err(error(Stage1DirectPublicationErrorKind::InvalidTransition));
    }
    let mut next = current.clone();
    next.last_error_code = Some(error_code.to_owned());
    next.updated_at_unix_ms = now_unix_ms;
    next.validate()
        .map_err(|_| error(Stage1DirectPublicationErrorKind::InvalidTransition))?;
    Ok(next)
}

fn is_known_published_section(value: &Value) -> bool {
    value
        .get("schema_id")
        .and_then(Value::as_str)
        .is_some_and(|schema_id| schema_id == RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID)
}

fn is_same_published_record(value: &Value, record_id: &str, publication_revision: u64) -> bool {
    if !is_known_published_section(value) {
        return false;
    }
    let key = value.get("data").and_then(|data| data.get("key"));
    key.and_then(|key| key.get("record_id"))
        .and_then(Value::as_str)
        == Some(record_id)
        && key
            .and_then(|key| key.get("publication_revision"))
            .and_then(Value::as_u64)
            == Some(publication_revision)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

const fn error(kind: Stage1DirectPublicationErrorKind) -> Stage1DirectPublicationError {
    Stage1DirectPublicationError { kind }
}
