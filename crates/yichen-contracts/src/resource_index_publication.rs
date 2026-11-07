use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_stage1_pending::{invalid, validate_json, validate_sha256};
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, ResourceBoundaryEntryKind, ResourceIndexPipelineFieldIndexProjection,
    ResourceIndexSchemaManifest, ResourceStage1AcceptedField, ResourceStage1AcceptedFieldStatus,
    ResourceStage1AcceptedReviewRecord,
};

pub const RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID: &str =
    "yichen.resource_index.published_section";
pub const RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_INDEX_PUBLISHED_SECTION_MAX_FIELDS: usize = 1_024;
pub const RESOURCE_INDEX_PUBLISHED_SECTION_MAX_COUNT: usize = 4_096;
pub const RESOURCE_INDEX_SOURCE_LOCATOR_MAX_COUNT: usize = 4_096;

/// Host-resolved, portable location of one formally indexed source. Models
/// can select opaque snapshot nodes, but only the trusted host may create this
/// relative locator. Absolute paths never enter a portable YCR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSourceLocator {
    pub relative_ref: String,
    pub kind: ResourceBoundaryEntryKind,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub size_bytes: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub modified_at_unix_ms: Option<u64>,
}

/// Keys shared byte-for-byte by the formal data and index records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPublishedRecordKey {
    pub record_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    pub stage_id: String,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub source_digest: String,
    pub canonical_content_sha256: String,
    pub field_catalog_sha256: String,
    pub classification_catalog_sha256: String,
    pub schema_manifest_sha256: String,
}

/// Formal data record. The normalized accepted record is retained intact so
/// later readers never need an obsolete prompt catalog or pending-review row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPublishedDataRecord {
    pub key: ResourceIndexPublishedRecordKey,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub data_revision: u64,
    pub accepted: ResourceStage1AcceptedReviewRecord,
    /// Optional host-managed representative image for this published resource
    /// record. Stage 1 currently leaves the slot empty; it is not a model field
    /// and therefore does not participate in research or verification coverage.
    #[serde(default)]
    pub representative_image_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_locators: Vec<ResourceIndexSourceLocator>,
    pub data_digest: String,
}

/// One formal index row for one accepted field. `ReferenceOnly` rows retain a
/// digest and the stable data reference without duplicating the field value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPublishedFieldIndex {
    pub stable_field_key: String,
    pub field_id: String,
    pub projection: ResourceIndexPipelineFieldIndexProjection,
    pub data_field_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub searchable_value: Option<Value>,
}

/// Formal index record paired one-to-one with one formal data record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPublishedIndexRecord {
    pub key: ResourceIndexPublishedRecordKey,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub index_revision: u64,
    pub data_digest: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub identity: Value,
    pub classification_id: String,
    pub fields: Vec<ResourceIndexPublishedFieldIndex>,
    pub index_digest: String,
}

/// Typed Stage 1 segment stored as one raw entry in a YCR document's
/// stage-neutral `published_sections` list. Unknown future segments remain raw
/// JSON and therefore cannot make a different readable stage disappear.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPublishedSection {
    pub schema_id: String,
    pub schema_version: u16,
    pub manifest: ResourceIndexSchemaManifest,
    pub data: ResourceIndexPublishedDataRecord,
    pub index: ResourceIndexPublishedIndexRecord,
}

#[derive(Serialize)]
struct PublishedDataDigest<'a> {
    key: &'a ResourceIndexPublishedRecordKey,
    data_revision: u64,
    accepted: &'a ResourceStage1AcceptedReviewRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    representative_image_ref: Option<&'a str>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    source_locators: &'a [ResourceIndexSourceLocator],
}

#[derive(Serialize)]
struct PublishedIndexDigest<'a> {
    key: &'a ResourceIndexPublishedRecordKey,
    index_revision: u64,
    data_digest: &'a str,
    identity: &'a Value,
    classification_id: &'a str,
    fields: &'a [ResourceIndexPublishedFieldIndex],
}

#[must_use]
pub fn resource_index_stable_field_key(stage_id: &str, schema_id: &str, field_id: &str) -> String {
    format!("{stage_id}:{schema_id}:{field_id}")
}

pub fn resource_index_field_catalog_sha256(
    manifest: &ResourceIndexSchemaManifest,
) -> Result<String, ContractValidationError> {
    sha256_json(&manifest.field_definitions)
}

pub fn resource_index_classification_catalog_sha256(
    manifest: &ResourceIndexSchemaManifest,
) -> Result<String, ContractValidationError> {
    sha256_json(&manifest.classification_definitions)
}

pub fn resource_stage1_accepted_canonical_content_sha256(
    record: &ResourceStage1AcceptedReviewRecord,
) -> Result<String, ContractValidationError> {
    sha256_json(&(
        &record.identity,
        &record.identity_provenance,
        &record.identity_human_decision_ref,
        &record.classification_id,
        &record.classification_provenance,
        &record.classification_human_decision_ref,
        &record.fields,
        &record.boundary,
        record.source_draft_revision,
    ))
}

pub fn resource_index_published_data_digest(
    data: &ResourceIndexPublishedDataRecord,
) -> Result<String, ContractValidationError> {
    sha256_json(&PublishedDataDigest {
        key: &data.key,
        data_revision: data.data_revision,
        accepted: &data.accepted,
        representative_image_ref: data.representative_image_ref.as_deref(),
        source_locators: &data.source_locators,
    })
}

pub fn resource_index_published_index_digest(
    index: &ResourceIndexPublishedIndexRecord,
) -> Result<String, ContractValidationError> {
    sha256_json(&PublishedIndexDigest {
        key: &index.key,
        index_revision: index.index_revision,
        data_digest: &index.data_digest,
        identity: &index.identity,
        classification_id: &index.classification_id,
        fields: &index.fields,
    })
}

pub fn resource_index_published_field_sha256(
    field: &ResourceStage1AcceptedField,
) -> Result<String, ContractValidationError> {
    sha256_json(field)
}

impl ResourceIndexPublishedRecordKey {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_published_key.record_id", &self.record_id)?;
        validate_identifier("resource_index_published_key.item_id", &self.item_id)?;
        validate_identifier("resource_index_published_key.stage_id", &self.stage_id)?;
        validate_identifier("resource_index_published_key.schema_id", &self.schema_id)?;
        if self.resource_id == 0 || self.schema_version == 0 || self.publication_revision == 0 {
            return Err(invalid(
                "resource_index_published_key",
                "contains an invalid resource or revision",
            ));
        }
        for digest in [
            &self.source_digest,
            &self.canonical_content_sha256,
            &self.field_catalog_sha256,
            &self.classification_catalog_sha256,
            &self.schema_manifest_sha256,
        ] {
            validate_sha256("resource_index_published_key.digest", digest)?;
        }
        Ok(())
    }
}

impl ResourceIndexPublishedDataRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.key.validate()?;
        self.accepted.validate()?;
        if self
            .representative_image_ref
            .as_ref()
            .is_some_and(|reference| {
                reference.trim().is_empty()
                    || reference.len() > 2_048
                    || reference.chars().any(char::is_control)
            })
        {
            return Err(invalid(
                "resource_index_published_data.representative_image_ref",
                "must be a bounded visible host-managed reference when present",
            ));
        }
        validate_resource_index_source_locators(&self.source_locators)?;
        validate_sha256(
            "resource_index_published_data.data_digest",
            &self.data_digest,
        )?;
        if self.data_revision == 0
            || self.key.record_id != self.accepted.record_id
            || self.key.resource_id != self.accepted.resource_id
            || self.key.item_id != self.accepted.item_id
            || self.key.stage_id != self.accepted.stage_id
            || self.key.publication_revision != self.accepted.publication_revision
            || self.key.source_digest != self.accepted.source_fence_sha256
            || self.key.canonical_content_sha256 != self.accepted.canonical_content_sha256
            || self.key.schema_manifest_sha256 != self.accepted.schema_manifest_sha256
            || self.accepted.canonical_content_sha256
                != resource_stage1_accepted_canonical_content_sha256(&self.accepted)?
            || self.data_digest != resource_index_published_data_digest(self)?
        {
            return Err(invalid(
                "resource_index_published_data",
                "does not match its accepted record or canonical digest",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexSourceLocator {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_portable_relative_ref(&self.relative_ref)?;
        if self.relative_ref == "." && self.kind != ResourceBoundaryEntryKind::Directory {
            return Err(invalid(
                "resource_index_source_locator.kind",
                "the package root must be a directory locator",
            ));
        }
        match self.kind {
            ResourceBoundaryEntryKind::File if self.size_bytes.is_none() => {
                return Err(invalid(
                    "resource_index_source_locator.size_bytes",
                    "a file locator must retain its trusted size",
                ));
            }
            ResourceBoundaryEntryKind::Directory if self.size_bytes.is_some() => {
                return Err(invalid(
                    "resource_index_source_locator.size_bytes",
                    "a directory locator must not claim a file size",
                ));
            }
            ResourceBoundaryEntryKind::Virtual if self.size_bytes.is_some() => {
                return Err(invalid(
                    "resource_index_source_locator.size_bytes",
                    "a virtual locator must not claim a file size",
                ));
            }
            ResourceBoundaryEntryKind::File
            | ResourceBoundaryEntryKind::Directory
            | ResourceBoundaryEntryKind::Virtual => {}
        }
        if self.modified_at_unix_ms == Some(0) {
            return Err(invalid(
                "resource_index_source_locator.modified_at_unix_ms",
                "must be positive when present",
            ));
        }
        Ok(())
    }
}

pub(crate) fn validate_resource_index_source_locators(
    locators: &[ResourceIndexSourceLocator],
) -> Result<(), ContractValidationError> {
    if locators.len() > RESOURCE_INDEX_SOURCE_LOCATOR_MAX_COUNT {
        return Err(invalid(
            "resource_index_source_locators",
            "exceeds the portable source locator limit",
        ));
    }
    let mut previous_relative_ref: Option<&str> = None;
    for locator in locators {
        locator.validate()?;
        if previous_relative_ref.is_some_and(|previous| previous >= locator.relative_ref.as_str()) {
            return Err(invalid(
                "resource_index_source_locators",
                "must be strictly ordered by relative source",
            ));
        }
        previous_relative_ref = Some(locator.relative_ref.as_str());
    }
    Ok(())
}

impl ResourceIndexPublishedFieldIndex {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_published_field.stable_field_key",
            &self.stable_field_key,
        )?;
        validate_identifier("resource_index_published_field.field_id", &self.field_id)?;
        validate_sha256(
            "resource_index_published_field.data_field_sha256",
            &self.data_field_sha256,
        )?;
        if let Some(value) = &self.searchable_value {
            validate_json("resource_index_published_field.searchable_value", value)?;
        }
        if self.projection == ResourceIndexPipelineFieldIndexProjection::ReferenceOnly
            && self.searchable_value.is_some()
        {
            return Err(invalid(
                "resource_index_published_field.searchable_value",
                "must be absent for a reference-only field",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexPublishedIndexRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.validate_with_empty_fields(false)
    }

    fn validate_with_empty_fields(
        &self,
        allow_empty_fields: bool,
    ) -> Result<(), ContractValidationError> {
        self.key.validate()?;
        validate_json("resource_index_published_index.identity", &self.identity)?;
        validate_identifier(
            "resource_index_published_index.classification_id",
            &self.classification_id,
        )?;
        validate_sha256(
            "resource_index_published_index.data_digest",
            &self.data_digest,
        )?;
        validate_sha256(
            "resource_index_published_index.index_digest",
            &self.index_digest,
        )?;
        if self.index_revision == 0
            || (!allow_empty_fields && self.fields.is_empty())
            || self.fields.len() > RESOURCE_INDEX_PUBLISHED_SECTION_MAX_FIELDS
            || self.index_digest != resource_index_published_index_digest(self)?
        {
            return Err(invalid(
                "resource_index_published_index",
                "contains an invalid revision, field count, or digest",
            ));
        }
        let mut keys = BTreeSet::new();
        let mut previous = None;
        for field in &self.fields {
            field.validate()?;
            if previous.is_some_and(|last: &str| last >= field.field_id.as_str())
                || !keys.insert(field.stable_field_key.as_str())
            {
                return Err(invalid(
                    "resource_index_published_index.fields",
                    "must use unique ordered fields and stable keys",
                ));
            }
            previous = Some(field.field_id.as_str());
        }
        Ok(())
    }
}

impl ResourceIndexPublishedSection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_ID
            || self.schema_version != RESOURCE_INDEX_PUBLISHED_SECTION_SCHEMA_VERSION
        {
            return Err(invalid(
                "resource_index_published_section",
                "contains an unsupported section schema",
            ));
        }
        self.manifest.validate()?;
        self.data.validate()?;
        self.index.validate_with_empty_fields(
            self.data.accepted.boundary.target_kind
                == crate::ResourceStage1PendingResourceTargetKind::Package,
        )?;
        if self.data.key != self.index.key
            || self.data.data_revision != self.index.index_revision
            || self.data.data_digest != self.index.data_digest
            || self.data.accepted.identity != self.index.identity
            || self.data.accepted.classification_id != self.index.classification_id
            || self.data.key.stage_id != self.manifest.stage_id
            || self.data.key.schema_id != self.manifest.schema_id
            || self.data.key.schema_version != self.manifest.schema_version
            || self.data.key.schema_manifest_sha256 != self.manifest.schema_manifest_sha256
            || self.data.key.field_catalog_sha256
                != resource_index_field_catalog_sha256(&self.manifest)?
            || self.data.key.classification_catalog_sha256
                != resource_index_classification_catalog_sha256(&self.manifest)?
            || self.index.fields.len() != self.data.accepted.fields.len()
        {
            return Err(invalid(
                "resource_index_published_section",
                "formal data, index, and frozen schema do not share one identity",
            ));
        }

        for (accepted, indexed) in self.data.accepted.fields.iter().zip(&self.index.fields) {
            let Some(definition) = self
                .manifest
                .field_definitions
                .iter()
                .find(|definition| definition.field_id == accepted.field_id)
            else {
                return Err(invalid(
                    "resource_index_published_section.fields",
                    "references a field absent from the frozen schema",
                ));
            };
            let expected_searchable = match (definition.index_projection, accepted.status) {
                (
                    ResourceIndexPipelineFieldIndexProjection::Searchable,
                    ResourceStage1AcceptedFieldStatus::Value,
                ) => accepted.value.clone(),
                _ => None,
            };
            if indexed.field_id != accepted.field_id
                || indexed.stable_field_key
                    != resource_index_stable_field_key(
                        &self.data.key.stage_id,
                        &self.data.key.schema_id,
                        &accepted.field_id,
                    )
                || indexed.projection != definition.index_projection
                || indexed.data_field_sha256 != resource_index_published_field_sha256(accepted)?
                || indexed.searchable_value != expected_searchable
            {
                return Err(invalid(
                    "resource_index_published_section.fields",
                    "does not project the accepted field under its frozen contract",
                ));
            }
        }
        Ok(())
    }
}

fn sha256_json<T: Serialize + ?Sized>(value: &T) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(value).map_err(|_| {
        invalid(
            "resource_index_publication.digest",
            "cannot encode canonical digest input",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn slice_is_empty<T>(values: &[T]) -> bool {
    values.is_empty()
}

fn validate_portable_relative_ref(value: &str) -> Result<(), ContractValidationError> {
    if value == "." {
        return Ok(());
    }
    if value.is_empty()
        || value.len() > 1_024
        || value.starts_with('/')
        || value.ends_with('/')
        || value.contains('\\')
        || value.contains('\0')
        || value.contains(':')
        || value
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(invalid(
            "resource_index_source_locator.relative_ref",
            "must be a normalized portable path relative to the resource root",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::{ResourceBoundaryEntryKind, ResourceIndexPublishedRecordKey};

    use super::{
        ResourceIndexPublishedIndexRecord, ResourceIndexSourceLocator,
        resource_index_published_index_digest, validate_resource_index_source_locators,
    };

    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn empty_index_record() -> ResourceIndexPublishedIndexRecord {
        let key = ResourceIndexPublishedRecordKey {
            record_id: "record-1".to_owned(),
            resource_id: 1,
            item_id: "package-1".to_owned(),
            stage_id: "stage-1".to_owned(),
            schema_id: "schema-1".to_owned(),
            schema_version: 1,
            publication_revision: 1,
            source_digest: DIGEST.to_owned(),
            canonical_content_sha256: DIGEST.to_owned(),
            field_catalog_sha256: DIGEST.to_owned(),
            classification_catalog_sha256: DIGEST.to_owned(),
            schema_manifest_sha256: DIGEST.to_owned(),
        };
        let mut record = ResourceIndexPublishedIndexRecord {
            key,
            index_revision: 1,
            data_digest: DIGEST.to_owned(),
            identity: serde_json::json!({"standard_name": "Package"}),
            classification_id: "resource.package".to_owned(),
            fields: Vec::new(),
            index_digest: String::new(),
        };
        record.index_digest = resource_index_published_index_digest(&record).expect("index digest");
        record
    }

    fn file(relative_ref: &str) -> ResourceIndexSourceLocator {
        ResourceIndexSourceLocator {
            relative_ref: relative_ref.to_owned(),
            kind: ResourceBoundaryEntryKind::File,
            size_bytes: Some(128),
            modified_at_unix_ms: Some(10),
        }
    }

    #[test]
    fn formal_source_locators_are_portable_typed_and_canonical() {
        validate_resource_index_source_locators(&[
            ResourceIndexSourceLocator {
                relative_ref: ".".to_owned(),
                kind: ResourceBoundaryEntryKind::Directory,
                size_bytes: None,
                modified_at_unix_ms: Some(10),
            },
            file("OST/01_Elden_Ring.mp3"),
        ])
        .expect("ordered host locators");

        assert!(
            validate_resource_index_source_locators(&[
                file("OST/02_Opening.mp3"),
                file("OST/01_Elden_Ring.mp3"),
            ])
            .is_err()
        );
        assert!(
            ResourceIndexSourceLocator {
                relative_ref: "OST/no-size.mp3".to_owned(),
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: None,
                modified_at_unix_ms: Some(10),
            }
            .validate()
            .is_err()
        );
        assert!(
            ResourceIndexSourceLocator {
                relative_ref: "C:/private/track.mp3".to_owned(),
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: Some(128),
                modified_at_unix_ms: Some(10),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn standalone_published_index_stays_strict_without_package_context() {
        let record = empty_index_record();
        record
            .validate()
            .expect_err("a standalone index cannot infer package ownership");
        record
            .validate_with_empty_fields(true)
            .expect("a Stage 1 package section may provide the missing ownership context");
    }
}
