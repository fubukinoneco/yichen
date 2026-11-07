use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_index_publication::validate_resource_index_source_locators;
use crate::resource_stage1_pending::{invalid, validate_json, validate_sha256};
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_STAGE1_MAX_FIELD_CATALOG_ENTRIES,
    ResourceIndexClassificationDefinition, ResourceIndexPipelineFieldContract,
    ResourceIndexSourceLocator, validate_resource_index_classification_definitions,
};

pub const RESOURCE_INDEX_UNIFIED_MAX_SECTIONS: usize = 4_096;
pub const RESOURCE_INDEX_UNIFIED_MAX_FIELDS_PER_SECTION: usize = 1_024;
pub const RESOURCE_INDEX_UNIFIED_MAX_EXTENSIONS_PER_SECTION: usize = 256;
pub const RESOURCE_INDEX_UNIFIED_MAX_VALUES_PER_FIELD: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexViewMode {
    #[default]
    Original,
    CurrentProjection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexCompatibility {
    Current,
    DefinitionChanged,
    RemovedLegacy,
    ClassificationChanged,
    LegacyReadable,
    LegacyReadOnly,
    UnmappedLegacy,
    Corrupt,
}

impl ResourceIndexCompatibility {
    #[must_use]
    pub const fn is_blue_compatible(self) -> bool {
        matches!(
            self,
            Self::DefinitionChanged
                | Self::RemovedLegacy
                | Self::ClassificationChanged
                | Self::LegacyReadable
                | Self::LegacyReadOnly
                | Self::UnmappedLegacy
        )
    }

    #[must_use]
    pub const fn is_readable(self) -> bool {
        match self {
            Self::Corrupt => false,
            Self::Current
            | Self::DefinitionChanged
            | Self::RemovedLegacy
            | Self::ClassificationChanged
            | Self::LegacyReadable
            | Self::LegacyReadOnly
            | Self::UnmappedLegacy => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexReadRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub stage_filter: Option<String>,
    pub view_mode: ResourceIndexViewMode,
}

/// Immutable, content-addressed frozen schema. It is created at accepted
/// review time and may be read by every stage, but never recomputed by publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexSchemaManifest {
    pub schema_manifest_sha256: String,
    pub stage_id: String,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    pub field_definitions: Vec<ResourceIndexPipelineFieldContract>,
    pub classification_definitions: Vec<ResourceIndexClassificationDefinition>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

#[derive(Serialize)]
struct ResourceIndexSchemaManifestDigest<'a> {
    stage_id: &'a str,
    schema_id: &'a str,
    schema_version: u64,
    field_definitions: &'a [ResourceIndexPipelineFieldContract],
    classification_definitions: &'a [ResourceIndexClassificationDefinition],
}

pub fn resource_index_schema_manifest_sha256(
    manifest: &ResourceIndexSchemaManifest,
) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(&ResourceIndexSchemaManifestDigest {
        stage_id: &manifest.stage_id,
        schema_id: &manifest.schema_id,
        schema_version: manifest.schema_version,
        field_definitions: &manifest.field_definitions,
        classification_definitions: &manifest.classification_definitions,
    })
    .map_err(|_| {
        invalid(
            "resource_index_schema_manifest",
            "cannot encode digest input",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceIndexPublicationPairState {
    Prepared,
    YcrWritten,
    DataWritten,
    IndexWritten,
    Verified,
}

/// Durable recovery receipt for the official data/index pair. A state only
/// advances after the preceding durable write has returned its own digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexPublicationPair {
    pub owner_id: String,
    pub record_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    pub stage_id: String,
    pub schema_manifest_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_source_revision: u64,
    pub canonical_content_sha256: String,
    pub data_digest: Option<String>,
    pub index_digest: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub ycr_document_revision: Option<u64>,
    pub ycr_document_digest: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub catalog_revision: Option<u64>,
    pub state: ResourceIndexPublicationPairState,
    pub idempotency_key: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub attempt_count: u32,
    pub last_error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

/// Unified view returned by the only official resource-index reader. `owner`
/// is deliberately absent because authorization is injected by the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexView {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub sections: Vec<ResourceIndexViewSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexViewSection {
    /// Stable accepted-target key. Direct Stage 1 uses this for both package
    /// and item targets; consumers distinguish them through the typed boundary
    /// extension instead of guessing from the identifier. Historical
    /// aggregate sections may leave it empty.
    pub item_id: Option<String>,
    pub stage_id: String,
    pub schema_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub schema_version: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub record_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub data_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub index_revision: u64,
    pub schema_manifest_sha256: String,
    pub compatibility: ResourceIndexCompatibility,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_locators: Vec<ResourceIndexSourceLocator>,
    pub fields: Vec<ResourceIndexViewField>,
    pub extensions: Vec<ResourceIndexViewExtension>,
}

/// Generic data view of a stable field. Definitions and values are JSON so the
/// shared reader can preserve an unknown historic stage without inventing a
/// current type or throwing the whole resource away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexViewField {
    pub stable_field_key: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub frozen_definition: Value,
    #[cfg_attr(feature = "typescript", ts(type = "unknown | null"))]
    pub current_definition: Option<Value>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub values: Vec<Value>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub provenance: Vec<Value>,
    pub compatibility: ResourceIndexCompatibility,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexViewExtension {
    pub extension_key: String,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub value: Value,
    pub compatibility: ResourceIndexCompatibility,
}

impl ResourceIndexReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 {
            return Err(invalid(
                "resource_index_read_request.resource_id",
                "must be positive",
            ));
        }
        validate_optional_identifier(
            "resource_index_read_request.item_id",
            self.item_id.as_deref(),
        )?;
        validate_optional_identifier(
            "resource_index_read_request.stage_filter",
            self.stage_filter.as_deref(),
        )
    }
}

impl ResourceIndexSchemaManifest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_sha256(
            "resource_index_schema_manifest.schema_manifest_sha256",
            &self.schema_manifest_sha256,
        )?;
        validate_identifier("resource_index_schema_manifest.stage_id", &self.stage_id)?;
        validate_identifier("resource_index_schema_manifest.schema_id", &self.schema_id)?;
        if self.schema_version == 0
            || self.created_at_unix_ms == 0
            || self.field_definitions.len() > RESOURCE_STAGE1_MAX_FIELD_CATALOG_ENTRIES
        {
            return Err(invalid(
                "resource_index_schema_manifest",
                "contains invalid version, timestamp, or field count",
            ));
        }
        let mut field_ids = BTreeSet::new();
        for definition in &self.field_definitions {
            definition.validate()?;
            if !field_ids.insert(definition.field_id.as_str()) {
                return Err(invalid(
                    "resource_index_schema_manifest.field_definitions",
                    "must use unique field IDs",
                ));
            }
        }
        validate_resource_index_classification_definitions(&self.classification_definitions)?;
        if self.schema_manifest_sha256 != resource_index_schema_manifest_sha256(self)? {
            return Err(invalid(
                "resource_index_schema_manifest.schema_manifest_sha256",
                "does not match the frozen schema content",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexPublicationPair {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_index_publication_pair.owner_id", &self.owner_id)?;
        validate_identifier("resource_index_publication_pair.record_id", &self.record_id)?;
        validate_identifier("resource_index_publication_pair.item_id", &self.item_id)?;
        validate_identifier("resource_index_publication_pair.stage_id", &self.stage_id)?;
        validate_identifier(
            "resource_index_publication_pair.idempotency_key",
            &self.idempotency_key,
        )?;
        if self.publication_revision == 0
            || self.resource_id == 0
            || self.expected_source_revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
        {
            return Err(invalid(
                "resource_index_publication_pair",
                "contains invalid revisions or timestamps",
            ));
        }
        validate_sha256(
            "resource_index_publication_pair.schema_manifest_sha256",
            &self.schema_manifest_sha256,
        )?;
        validate_sha256(
            "resource_index_publication_pair.canonical_content_sha256",
            &self.canonical_content_sha256,
        )?;
        validate_optional_sha256(
            "resource_index_publication_pair.data_digest",
            self.data_digest.as_deref(),
        )?;
        validate_optional_sha256(
            "resource_index_publication_pair.index_digest",
            self.index_digest.as_deref(),
        )?;
        validate_optional_sha256(
            "resource_index_publication_pair.ycr_document_digest",
            self.ycr_document_digest.as_deref(),
        )?;
        if self
            .ycr_document_revision
            .is_some_and(|revision| revision == 0)
            || self.catalog_revision.is_some_and(|revision| revision == 0)
        {
            return Err(invalid(
                "resource_index_publication_pair",
                "must use positive optional document and catalog revisions",
            ));
        }
        validate_optional_text(
            "resource_index_publication_pair.last_error_code",
            self.last_error_code.as_deref(),
            255,
        )?;
        let ycr_complete =
            self.ycr_document_revision.is_some() && self.ycr_document_digest.is_some();
        let data_complete = self.data_digest.is_some() && self.catalog_revision.is_some();
        let index_complete = self.index_digest.is_some();
        let valid_state = match self.state {
            ResourceIndexPublicationPairState::Prepared => {
                !ycr_complete && !data_complete && !index_complete
            }
            ResourceIndexPublicationPairState::YcrWritten => {
                ycr_complete && !data_complete && !index_complete
            }
            ResourceIndexPublicationPairState::DataWritten => {
                ycr_complete && data_complete && !index_complete
            }
            ResourceIndexPublicationPairState::IndexWritten
            | ResourceIndexPublicationPairState::Verified => {
                ycr_complete && data_complete && index_complete
            }
        };
        if !valid_state {
            return Err(invalid(
                "resource_index_publication_pair.state",
                "does not match its durable publication receipts",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexView {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.resource_id == 0 || self.sections.len() > RESOURCE_INDEX_UNIFIED_MAX_SECTIONS {
            return Err(invalid(
                "resource_index_view",
                "contains an invalid resource or section count",
            ));
        }
        validate_optional_identifier("resource_index_view.item_id", self.item_id.as_deref())?;
        let mut stages = BTreeSet::new();
        for section in &self.sections {
            section.validate()?;
            if self
                .item_id
                .as_deref()
                .is_some_and(|item_id| section.item_id.as_deref() != Some(item_id))
            {
                return Err(invalid(
                    "resource_index_view.sections",
                    "must remain within the requested resource item",
                ));
            }
            let key = (
                section.item_id.as_deref(),
                section.stage_id.as_str(),
                section.schema_id.as_str(),
                section.schema_version,
                section.publication_revision,
                section.record_id.as_str(),
            );
            if !stages.insert(key) {
                return Err(invalid(
                    "resource_index_view.sections",
                    "must not repeat a published stage section",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexViewSection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(item_id) = self.item_id.as_deref() {
            validate_identifier("resource_index_view_section.item_id", item_id)?;
        }
        validate_identifier("resource_index_view_section.stage_id", &self.stage_id)?;
        validate_identifier("resource_index_view_section.schema_id", &self.schema_id)?;
        validate_identifier("resource_index_view_section.record_id", &self.record_id)?;
        if self.schema_version == 0
            || self.publication_revision == 0
            || self.data_revision == 0
            || self.index_revision == 0
            || self.fields.len() > RESOURCE_INDEX_UNIFIED_MAX_FIELDS_PER_SECTION
            || self.extensions.len() > RESOURCE_INDEX_UNIFIED_MAX_EXTENSIONS_PER_SECTION
        {
            return Err(invalid(
                "resource_index_view_section",
                "contains invalid revision or projected collection size",
            ));
        }
        validate_sha256(
            "resource_index_view_section.schema_manifest_sha256",
            &self.schema_manifest_sha256,
        )?;
        validate_resource_index_source_locators(&self.source_locators)?;
        let mut fields = BTreeSet::new();
        for field in &self.fields {
            field.validate()?;
            if !fields.insert(field.stable_field_key.as_str()) {
                return Err(invalid(
                    "resource_index_view_section.fields",
                    "must use unique stable field keys",
                ));
            }
        }
        let mut extensions = BTreeSet::new();
        for extension in &self.extensions {
            extension.validate()?;
            if !extensions.insert(extension.extension_key.as_str()) {
                return Err(invalid(
                    "resource_index_view_section.extensions",
                    "must use unique extension keys",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceIndexViewField {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_view_field.stable_field_key",
            &self.stable_field_key,
        )?;
        if self.values.len() > RESOURCE_INDEX_UNIFIED_MAX_VALUES_PER_FIELD
            || self.provenance.len() > RESOURCE_INDEX_UNIFIED_MAX_VALUES_PER_FIELD
        {
            return Err(invalid(
                "resource_index_view_field",
                "exceeds the field value or provenance limit",
            ));
        }
        validate_json(
            "resource_index_view_field.frozen_definition",
            &self.frozen_definition,
        )?;
        if let Some(definition) = &self.current_definition {
            validate_json("resource_index_view_field.current_definition", definition)?;
        }
        for value in &self.values {
            validate_json("resource_index_view_field.values", value)?;
        }
        for value in &self.provenance {
            validate_json("resource_index_view_field.provenance", value)?;
        }
        if self.compatibility == ResourceIndexCompatibility::Corrupt && !self.read_only {
            return Err(invalid(
                "resource_index_view_field.read_only",
                "a corrupt historic field must be read-only",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexViewExtension {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_index_view_extension.extension_key",
            &self.extension_key,
        )?;
        validate_json("resource_index_view_extension.value", &self.value)?;
        Ok(())
    }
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

fn validate_optional_sha256(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_sha256(field, value)?;
    }
    Ok(())
}

fn validate_optional_text(
    field: &'static str,
    value: Option<&str>,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        if value.trim().is_empty() || value.chars().count() > maximum_chars || value.contains('\0')
        {
            return Err(invalid(field, "must be non-empty bounded text without NUL"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn pair(state: ResourceIndexPublicationPairState) -> ResourceIndexPublicationPair {
        let ycr = !matches!(state, ResourceIndexPublicationPairState::Prepared);
        let data = matches!(
            state,
            ResourceIndexPublicationPairState::DataWritten
                | ResourceIndexPublicationPairState::IndexWritten
                | ResourceIndexPublicationPairState::Verified
        );
        let index = matches!(
            state,
            ResourceIndexPublicationPairState::IndexWritten
                | ResourceIndexPublicationPairState::Verified
        );
        ResourceIndexPublicationPair {
            owner_id: "owner-1".to_owned(),
            record_id: "record-1".to_owned(),
            publication_revision: 1,
            resource_id: 1,
            item_id: "item-1".to_owned(),
            stage_id: "stage1".to_owned(),
            schema_manifest_sha256: DIGEST.to_owned(),
            expected_source_revision: 1,
            canonical_content_sha256: DIGEST.to_owned(),
            data_digest: data.then(|| DIGEST.to_owned()),
            index_digest: index.then(|| DIGEST.to_owned()),
            ycr_document_revision: ycr.then_some(1),
            ycr_document_digest: ycr.then(|| DIGEST.to_owned()),
            catalog_revision: data.then_some(1),
            state,
            idempotency_key: "publish-1".to_owned(),
            attempt_count: 0,
            last_error_code: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn publication_pair_requires_contiguous_durable_receipts() {
        pair(ResourceIndexPublicationPairState::Prepared)
            .validate()
            .expect("prepared pair");
        pair(ResourceIndexPublicationPairState::Verified)
            .validate()
            .expect("verified pair");

        let mut invalid_pair = pair(ResourceIndexPublicationPairState::YcrWritten);
        invalid_pair.index_digest = Some(DIGEST.to_owned());
        assert!(invalid_pair.validate().is_err());
    }

    #[test]
    fn compatibility_blue_statuses_remain_readable() {
        assert!(ResourceIndexCompatibility::LegacyReadOnly.is_blue_compatible());
        assert!(ResourceIndexCompatibility::LegacyReadOnly.is_readable());
        assert!(!ResourceIndexCompatibility::Corrupt.is_readable());
    }

    #[test]
    fn schema_manifest_digest_is_bound_to_the_frozen_definitions() {
        let mut manifest = ResourceIndexSchemaManifest {
            schema_manifest_sha256: String::new(),
            stage_id: "stage1".to_owned(),
            schema_id: "schema.stage1".to_owned(),
            schema_version: 1,
            field_definitions: Vec::new(),
            classification_definitions: crate::default_resource_index_classification_definitions(),
            created_at_unix_ms: 1,
        };
        manifest.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&manifest).expect("manifest hashes");
        manifest.validate().expect("matching manifest");
        manifest.schema_id = "schema.changed".to_owned();
        assert!(manifest.validate().is_err());
    }
}
