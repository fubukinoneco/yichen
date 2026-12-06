use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{ContractValidationError, XingshiKnowledgeMaterialEntryInput};

pub const RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID: &str =
    "yichen.resource.database_index.section";
pub const RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID: &str = "yichen.resource.database.v1";
pub const RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_DATABASE_INDEX_STAGE_ID: &str = "resource_database_index";
pub const RESOURCE_DATABASE_INDEX_MAX_ENTRIES: usize = 65_536;
pub const RESOURCE_DATABASE_INDEX_MAX_RELATIVE_REF_BYTES: usize = 2_048;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceDatabaseSourceBinding {
    pub item_id: String,
    /// Canonical digest of the credential's formal structure item projection
    /// (boundary, source refs, and script facts). It deliberately excludes
    /// Stage 1 fact publication and the mutable document revision.
    pub item_projection_sha256: String,
    pub source_relative_ref: String,
    pub source_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceDatabaseArtifactBinding {
    pub relative_ref: String,
    pub sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
}

/// Portable YCR authority for one formal resource item's database build.
/// Local resource IDs and central database IDs are deliberately absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceDatabaseIndexSection {
    pub schema_id: String,
    pub schema_version: u16,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub source: ResourceDatabaseSourceBinding,
    pub resource_copy: ResourceDatabaseArtifactBinding,
    pub database: ResourceDatabaseArtifactBinding,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub database_schema_version: u16,
    pub classification_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub entry_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub indexed_at_unix_ms: u64,
    pub section_sha256: String,
}

/// Canonical package-local database payload. This retains the complete entry
/// inputs needed to rebuild the optional central query cache.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceDatabaseDocument {
    pub schema_id: String,
    pub schema_version: u16,
    pub source: ResourceDatabaseSourceBinding,
    pub classification_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub indexed_at_unix_ms: u64,
    pub entries: Vec<XingshiKnowledgeMaterialEntryInput>,
}

#[derive(Serialize)]
struct SectionDigest<'a> {
    schema_id: &'a str,
    schema_version: u16,
    publication_revision: u64,
    source: &'a ResourceDatabaseSourceBinding,
    resource_copy: &'a ResourceDatabaseArtifactBinding,
    database: &'a ResourceDatabaseArtifactBinding,
    database_schema_version: u16,
    classification_id: &'a str,
    entry_count: u64,
    indexed_at_unix_ms: u64,
}

pub fn resource_database_index_section_sha256(
    section: &ResourceDatabaseIndexSection,
) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(&SectionDigest {
        schema_id: &section.schema_id,
        schema_version: section.schema_version,
        publication_revision: section.publication_revision,
        source: &section.source,
        resource_copy: &section.resource_copy,
        database: &section.database,
        database_schema_version: section.database_schema_version,
        classification_id: &section.classification_id,
        entry_count: section.entry_count,
        indexed_at_unix_ms: section.indexed_at_unix_ms,
    })
    .map_err(|_| invalid("resource_database_index.section", "cannot encode digest"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl ResourceDatabaseSourceBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("resource_database_index.item_id", &self.item_id, 256)?;
        validate_sha256(
            "resource_database_index.item_projection_sha256",
            &self.item_projection_sha256,
        )?;
        validate_portable_relative_ref(&self.source_relative_ref)?;
        validate_sha256("resource_database_index.source_sha256", &self.source_sha256)
    }
}

impl ResourceDatabaseArtifactBinding {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_portable_relative_ref(&self.relative_ref)?;
        validate_sha256("resource_database_index.artifact_sha256", &self.sha256)
    }
}

impl ResourceDatabaseIndexSection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_ID
            || self.schema_version != RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION
            || self.database_schema_version != RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION
            || self.publication_revision == 0
            || self.entry_count == 0
            || self.entry_count as usize > RESOURCE_DATABASE_INDEX_MAX_ENTRIES
            || self.indexed_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_database_index.section",
                "contains an invalid schema, revision, count, or timestamp",
            ));
        }
        self.source.validate()?;
        self.resource_copy.validate()?;
        self.database.validate()?;
        validate_visible(
            "resource_database_index.classification_id",
            &self.classification_id,
            256,
        )?;
        validate_sha256(
            "resource_database_index.section_sha256",
            &self.section_sha256,
        )?;
        if self.section_sha256 != resource_database_index_section_sha256(self)? {
            return Err(invalid(
                "resource_database_index.section_sha256",
                "does not match the canonical section",
            ));
        }
        Ok(())
    }
}

impl ResourceDatabaseDocument {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_DATABASE_DOCUMENT_SCHEMA_ID
            || self.schema_version != RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION
            || self.indexed_at_unix_ms == 0
            || self.entries.is_empty()
            || self.entries.len() > RESOURCE_DATABASE_INDEX_MAX_ENTRIES
        {
            return Err(invalid(
                "resource_database_document",
                "contains an invalid schema, timestamp, or entry count",
            ));
        }
        self.source.validate()?;
        validate_visible(
            "resource_database_document.classification_id",
            &self.classification_id,
            256,
        )?;
        for entry in &self.entries {
            entry.validate()?;
        }
        Ok(())
    }
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(invalid(field, "must be bounded visible text"));
    }
    Ok(())
}

fn validate_sha256(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(invalid(field, "must be a lowercase SHA-256 digest"));
    }
    Ok(())
}

fn validate_portable_relative_ref(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > RESOURCE_DATABASE_INDEX_MAX_RELATIVE_REF_BYTES
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.contains('\\')
        || value.chars().any(char::is_control)
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || value.as_bytes().get(1) == Some(&b':')
    {
        return Err(invalid(
            "resource_database_index.relative_ref",
            "must be a portable relative path",
        ));
    }
    Ok(())
}

fn invalid(field: &'static str, message: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_refs_reject_escape_and_windows_absolute_paths() {
        for invalid in [
            "../outside",
            "a/../outside",
            "C:/outside",
            "/outside",
            "a\\b",
        ] {
            assert!(
                validate_portable_relative_ref(invalid).is_err(),
                "{invalid}"
            );
        }
        assert!(validate_portable_relative_ref("易辰数据/数据库/item.json").is_ok());
    }
}
