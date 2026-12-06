use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::resource_index_publication::validate_resource_index_source_locators;
use crate::resource_stage1_pending::{invalid, validate_sha256};
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_STAGE2_SCHEMA_ID, RESOURCE_STAGE2_SCHEMA_VERSION,
    ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldIndexProjection,
    ResourceIndexPublishedFieldIndex, ResourceIndexPublishedIndexRecord,
    ResourceIndexPublishedRecordKey, ResourceIndexSchemaManifest, ResourceIndexSourceLocator,
    ResourceStage2AcceptedField, ResourceStage2AcceptedFieldStatus,
    ResourceStage2AcceptedReviewRecord, ResourceStage2Stage1SourceRef,
    resource_index_classification_catalog_sha256, resource_index_field_catalog_sha256,
    resource_index_published_index_digest, resource_index_stable_field_key,
};

pub const RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID: &str =
    "yichen.resource.index.published.stage2";
pub const RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE2_PUBLICATION_STAGE_ID: &str = "resource.index.stage2";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PublishedDataRecord {
    pub key: ResourceIndexPublishedRecordKey,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub data_revision: u64,
    pub source_stage1: ResourceStage2Stage1SourceRef,
    pub accepted: ResourceStage2AcceptedReviewRecord,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_locators: Vec<ResourceIndexSourceLocator>,
    pub data_digest: String,
}

/// Typed Stage 2 entry for the existing YCR `published_sections` array. It does
/// not replace the Stage 1 section or create a parallel resource index table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PublishedSection {
    pub schema_id: String,
    pub schema_version: u16,
    pub manifest: ResourceIndexSchemaManifest,
    pub data: ResourceStage2PublishedDataRecord,
    pub index: ResourceIndexPublishedIndexRecord,
}

#[derive(Serialize)]
struct ResourceStage2PublishedDataDigest<'a> {
    key: &'a ResourceIndexPublishedRecordKey,
    data_revision: u64,
    source_stage1: &'a ResourceStage2Stage1SourceRef,
    accepted: &'a ResourceStage2AcceptedReviewRecord,
    source_locators: &'a [ResourceIndexSourceLocator],
}

pub fn resource_stage2_published_data_digest(
    record: &ResourceStage2PublishedDataRecord,
) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(&ResourceStage2PublishedDataDigest {
        key: &record.key,
        data_revision: record.data_revision,
        source_stage1: &record.source_stage1,
        accepted: &record.accepted,
        source_locators: &record.source_locators,
    })
    .map_err(|_| {
        invalid(
            "resource_stage2_published_data",
            "cannot encode digest input",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub fn resource_stage2_accepted_canonical_content_sha256(
    accepted: &ResourceStage2AcceptedReviewRecord,
) -> Result<String, ContractValidationError> {
    sha256_json(&(
        &accepted.classification_id,
        &accepted.classification_explanation,
        &accepted.output_manifest_sha256,
        accepted.accepted_revision,
        &accepted.fields,
    ))
}

pub fn resource_stage2_source_digest(
    source: &ResourceStage2Stage1SourceRef,
) -> Result<String, ContractValidationError> {
    sha256_json(source)
}

pub fn resource_stage2_published_field_sha256(
    field: &ResourceStage2AcceptedField,
) -> Result<String, ContractValidationError> {
    sha256_json(field)
}

impl ResourceStage2PublishedDataRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.key.validate()?;
        self.accepted.validate()?;
        self.source_stage1.validate()?;
        validate_resource_index_source_locators(&self.source_locators)?;
        if self.data_revision == 0 {
            return Err(invalid(
                "resource_stage2_published_data.data_revision",
                "must be positive",
            ));
        }
        validate_identifier(
            "resource_stage2_published_data.source_record_id",
            &self.source_stage1.record_id,
        )?;
        validate_sha256(
            "resource_stage2_published_data.data_digest",
            &self.data_digest,
        )?;
        if self.source_stage1 != self.accepted.source
            || self.key.source_digest != resource_stage2_source_digest(&self.source_stage1)?
            || self.key.canonical_content_sha256
                != resource_stage2_accepted_canonical_content_sha256(&self.accepted)?
            || self.key.schema_manifest_sha256 != self.accepted.output_manifest_sha256
        {
            return Err(invalid(
                "resource_stage2_published_data.source_stage1",
                "must match accepted source",
            ));
        }
        if self.data_digest != resource_stage2_published_data_digest(self)? {
            return Err(invalid(
                "resource_stage2_published_data.data_digest",
                "does not match record content",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2PublishedSection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_ID
            || self.schema_version != RESOURCE_STAGE2_PUBLISHED_SECTION_SCHEMA_VERSION
        {
            return Err(invalid(
                "resource_stage2_published_section.schema",
                "does not identify the Stage 2 section contract",
            ));
        }
        self.manifest.validate()?;
        self.data.validate()?;
        self.index.validate()?;
        if self.manifest.schema_id != RESOURCE_STAGE2_SCHEMA_ID
            || self.manifest.schema_version != u64::from(RESOURCE_STAGE2_SCHEMA_VERSION)
            || self.manifest.stage_id != RESOURCE_STAGE2_PUBLICATION_STAGE_ID
            || self.data.key != self.index.key
            || self.data.data_revision != self.index.index_revision
            || self.data.data_digest != self.index.data_digest
            || self.data.key.stage_id != self.manifest.stage_id
            || self.data.key.schema_id != self.manifest.schema_id
            || self.data.key.schema_version != self.manifest.schema_version
            || self.data.key.schema_manifest_sha256 != self.manifest.schema_manifest_sha256
            || self.data.accepted.output_manifest_sha256 != self.manifest.schema_manifest_sha256
            || self.data.key.field_catalog_sha256
                != resource_index_field_catalog_sha256(&self.manifest)?
            || self.data.key.classification_catalog_sha256
                != resource_index_classification_catalog_sha256(&self.manifest)?
            || self.data.accepted.classification_id != self.index.classification_id
            || self.index.fields.len() != self.data.accepted.fields.len()
            || self.index.index_digest != resource_index_published_index_digest(&self.index)?
        {
            return Err(invalid(
                "resource_stage2_published_section",
                "contains mismatched manifest, key, or data/index pair",
            ));
        }
        let Some(classification) =
            self.manifest
                .classification_definitions
                .iter()
                .find(|definition| {
                    definition.classification_id == self.data.accepted.classification_id
                })
        else {
            return Err(invalid(
                "resource_stage2_published_section.classification",
                "is absent from the frozen schema",
            ));
        };
        if classification.explanation != self.data.accepted.classification_explanation {
            return Err(invalid(
                "resource_stage2_published_section.classification",
                "does not match the frozen classification definition",
            ));
        }
        let manifest_field_ids = self
            .manifest
            .field_definitions
            .iter()
            .map(|definition| definition.field_id.as_str())
            .collect::<BTreeSet<_>>();
        let accepted_field_ids = self
            .data
            .accepted
            .fields
            .iter()
            .map(|field| field.field_id.as_str())
            .collect::<BTreeSet<_>>();
        if accepted_field_ids != manifest_field_ids {
            return Err(invalid(
                "resource_stage2_published_section.fields",
                "must exactly match the frozen manifest field set",
            ));
        }
        for accepted in &self.data.accepted.fields {
            let Some(definition) = self
                .manifest
                .field_definitions
                .iter()
                .find(|definition| definition.field_id == accepted.field_id)
            else {
                return Err(invalid(
                    "resource_stage2_published_section.fields",
                    "references a field absent from the frozen schema",
                ));
            };
            let Some(indexed) = self
                .index
                .fields
                .iter()
                .find(|indexed| indexed.field_id == accepted.field_id)
            else {
                return Err(invalid(
                    "resource_stage2_published_section.fields",
                    "has no matching index projection",
                ));
            };
            if accepted.status == ResourceStage2AcceptedFieldStatus::Accepted
                && (accepted.values.len() < usize::from(definition.minimum_values)
                    || accepted.values.len() > usize::from(definition.maximum_values))
            {
                return Err(invalid(
                    "resource_stage2_published_section.fields",
                    "does not satisfy the frozen field cardinality",
                ));
            }
            let expected_searchable = stage2_searchable_value(accepted, definition);
            if accepted.field_contract != *definition
                || indexed.stable_field_key
                    != resource_index_stable_field_key(
                        &self.data.key.stage_id,
                        &self.data.key.schema_id,
                        &accepted.field_id,
                    )
                || indexed.projection != definition.index_projection
                || indexed.data_field_sha256 != resource_stage2_published_field_sha256(accepted)?
                || indexed.searchable_value != expected_searchable
            {
                return Err(invalid(
                    "resource_stage2_published_section.fields",
                    "does not project the accepted field under its frozen contract",
                ));
            }
        }
        Ok(())
    }
}

fn stage2_searchable_value(
    accepted: &ResourceStage2AcceptedField,
    definition: &crate::ResourceIndexPipelineFieldContract,
) -> Option<serde_json::Value> {
    if accepted.status != ResourceStage2AcceptedFieldStatus::Accepted
        || definition.index_projection != ResourceIndexPipelineFieldIndexProjection::Searchable
    {
        return None;
    }
    match definition.cardinality {
        ResourceIndexPipelineFieldCardinality::Single => accepted.values.first().cloned(),
        ResourceIndexPipelineFieldCardinality::Multiple => {
            Some(serde_json::Value::Array(accepted.values.clone()))
        }
    }
}

fn sha256_json<T: Serialize + ?Sized>(value: &T) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(value).map_err(|_| {
        invalid(
            "resource_stage2_publication.digest",
            "cannot encode canonical digest input",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// One immutable sparse Stage 2 version appended to the existing unified
/// resource catalog projection. Values are either searchable or reference-only
/// according to the frozen field projection contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2CatalogProjectionVersion {
    pub record_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub stage_id: String,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    pub schema_manifest_sha256: String,
    pub classification_id: String,
    pub data_digest: String,
    pub index_digest: String,
    pub fields: Vec<ResourceIndexPublishedFieldIndex>,
}

/// Optimistic patch contract only. The resource-manager adapter will append
/// `version` and move the current Stage 2 pointer atomically after publication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2CatalogProjectionPatch {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_resource_revision: u64,
    pub version: ResourceStage2CatalogProjectionVersion,
    pub set_current_stage_record_id: String,
}

impl ResourceStage2CatalogProjectionPatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0
            || self.expected_catalog_generation == 0
            || self.expected_resource_revision == 0
        {
            return Err(invalid(
                "resource_stage2_catalog_patch",
                "contains invalid resource or optimistic revisions",
            ));
        }
        validate_identifier("resource_stage2_catalog_patch.item_id", &self.item_id)?;
        validate_identifier(
            "resource_stage2_catalog_patch.record_id",
            &self.version.record_id,
        )?;
        validate_identifier(
            "resource_stage2_catalog_patch.stage_id",
            &self.version.stage_id,
        )?;
        validate_identifier(
            "resource_stage2_catalog_patch.schema_id",
            &self.version.schema_id,
        )?;
        validate_identifier(
            "resource_stage2_catalog_patch.classification_id",
            &self.version.classification_id,
        )?;
        validate_sha256(
            "resource_stage2_catalog_patch.schema_manifest_sha256",
            &self.version.schema_manifest_sha256,
        )?;
        validate_sha256(
            "resource_stage2_catalog_patch.data_digest",
            &self.version.data_digest,
        )?;
        validate_sha256(
            "resource_stage2_catalog_patch.index_digest",
            &self.version.index_digest,
        )?;
        if self.version.publication_revision == 0
            || self.version.schema_version == 0
            || self.version.stage_id != RESOURCE_STAGE2_PUBLICATION_STAGE_ID
            || self.version.schema_id != RESOURCE_STAGE2_SCHEMA_ID
            || self.version.schema_version != u64::from(RESOURCE_STAGE2_SCHEMA_VERSION)
            || self.set_current_stage_record_id != self.version.record_id
        {
            return Err(invalid(
                "resource_stage2_catalog_patch",
                "contains invalid version or current pointer",
            ));
        }
        for field in &self.version.fields {
            field.validate()?;
            if field.stable_field_key
                != resource_index_stable_field_key(
                    &self.version.stage_id,
                    &self.version.schema_id,
                    &field.field_id,
                )
            {
                return Err(invalid(
                    "resource_stage2_catalog_patch.fields",
                    "must use the Stage 2 stable field namespace",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_catalog_patch() -> ResourceStage2CatalogProjectionPatch {
        ResourceStage2CatalogProjectionPatch {
            resource_id: 1,
            item_id: "item-1".to_owned(),
            expected_catalog_generation: 1,
            expected_resource_revision: 1,
            version: ResourceStage2CatalogProjectionVersion {
                record_id: "record-1".to_owned(),
                publication_revision: 1,
                stage_id: RESOURCE_STAGE2_PUBLICATION_STAGE_ID.to_owned(),
                schema_id: RESOURCE_STAGE2_SCHEMA_ID.to_owned(),
                schema_version: u64::from(RESOURCE_STAGE2_SCHEMA_VERSION),
                schema_manifest_sha256: "a".repeat(64),
                classification_id: "article".to_owned(),
                data_digest: "b".repeat(64),
                index_digest: "c".repeat(64),
                fields: vec![ResourceIndexPublishedFieldIndex {
                    stable_field_key: resource_index_stable_field_key(
                        RESOURCE_STAGE2_PUBLICATION_STAGE_ID,
                        RESOURCE_STAGE2_SCHEMA_ID,
                        "tags",
                    ),
                    field_id: "tags".to_owned(),
                    projection: ResourceIndexPipelineFieldIndexProjection::Searchable,
                    data_field_sha256: "d".repeat(64),
                    searchable_value: Some(serde_json::json!(["music"])),
                }],
            },
            set_current_stage_record_id: "record-1".to_owned(),
        }
    }

    #[test]
    fn catalog_patch_rejects_pointer_to_other_record() {
        let patch = ResourceStage2CatalogProjectionPatch {
            resource_id: 1,
            item_id: "item-1".to_owned(),
            expected_catalog_generation: 1,
            expected_resource_revision: 1,
            version: ResourceStage2CatalogProjectionVersion {
                record_id: "12".to_owned(),
                publication_revision: 1,
                stage_id: "stage2".to_owned(),
                schema_id: RESOURCE_STAGE2_SCHEMA_ID.to_owned(),
                schema_version: 1,
                schema_manifest_sha256: "a".repeat(64),
                classification_id: "article".to_owned(),
                data_digest: "b".repeat(64),
                index_digest: "c".repeat(64),
                fields: Vec::new(),
            },
            set_current_stage_record_id: "13".to_owned(),
        };
        assert_eq!(
            patch
                .validate()
                .expect_err("pointer mismatch must fail")
                .field(),
            "resource_stage2_catalog_patch"
        );
    }

    #[test]
    fn catalog_patch_cannot_spoof_another_stage_or_unscoped_field_owner() {
        let patch = valid_catalog_patch();
        patch.validate().expect("valid Stage 2 projection");

        let mut spoofed_stage = patch.clone();
        spoofed_stage.version.stage_id = "resource.index.stage1".to_owned();
        assert_eq!(
            spoofed_stage
                .validate()
                .expect_err("Stage 2 record cannot claim the Stage 1 namespace")
                .field(),
            "resource_stage2_catalog_patch"
        );

        let mut unscoped_field = patch;
        unscoped_field.version.fields[0].stable_field_key = "tags".to_owned();
        assert_eq!(
            unscoped_field
                .validate()
                .expect_err("Stage 2 field requires its stable namespace")
                .field(),
            "resource_stage2_catalog_patch.fields"
        );
    }

    #[test]
    fn data_digest_changes_with_revision() {
        let key = ResourceIndexPublishedRecordKey {
            record_id: "1".to_owned(),
            resource_id: 1,
            item_id: "item-1".to_owned(),
            stage_id: "stage2".to_owned(),
            schema_id: RESOURCE_STAGE2_SCHEMA_ID.to_owned(),
            schema_version: 1,
            publication_revision: 1,
            source_digest: "a".repeat(64),
            canonical_content_sha256: "b".repeat(64),
            field_catalog_sha256: "c".repeat(64),
            classification_catalog_sha256: "d".repeat(64),
            schema_manifest_sha256: "e".repeat(64),
        };
        let source = ResourceStage2Stage1SourceRef {
            record_id: "1".to_owned(),
            publication_revision: 1,
            data_revision: 1,
            index_revision: 1,
            stage_id: "stage1".to_owned(),
            schema_manifest_sha256: "f".repeat(64),
        };
        let accepted = ResourceStage2AcceptedReviewRecord {
            pending_id: "1".to_owned(),
            session_id: "1".to_owned(),
            source: source.clone(),
            classification_id: "article".to_owned(),
            classification_explanation: "Article".to_owned(),
            output_manifest_sha256: "e".repeat(64),
            accepted_revision: 1,
            fields: Vec::new(),
            accepted_at_unix_ms: 1,
        };
        let mut data = ResourceStage2PublishedDataRecord {
            key,
            data_revision: 1,
            source_stage1: source,
            accepted,
            source_locators: Vec::new(),
            data_digest: String::new(),
        };
        let first = resource_stage2_published_data_digest(&data).expect("digest");
        data.data_revision = 2;
        let second = resource_stage2_published_data_digest(&data).expect("digest");
        assert_ne!(first, second);
    }
}
