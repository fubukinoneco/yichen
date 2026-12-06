use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const RESOURCE_CREDENTIAL_SCHEMA_ID: &str = "yichen.resource_credential";
pub const RESOURCE_CREDENTIAL_SCHEMA_VERSION: u32 = 1;
pub const RESOURCE_CREDENTIAL_FILE: &str = "credential.json";
pub const RESOURCE_MANIFEST_FILE: &str = "manifest.json";
pub const RESOURCE_CHECKSUMS_FILE: &str = "checksums.json";
pub const RESOURCE_CREDENTIAL_MAX_BOUNDARY_ENTRIES: usize = 4_096;
pub const RESOURCE_CREDENTIAL_MAX_ASSOCIATED_FILES: usize = 2_048;
pub const RESOURCE_CREDENTIAL_MAX_EXTENSIONS: usize = 64;
pub const RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES: u64 = 262_144;
pub const RESOURCE_CREDENTIAL_MAX_TOTAL_EXTENSION_BYTES: u64 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceBoundaryKind {
    SingleFile,
    Directory,
    MultipleEntries,
    Archive,
    Virtual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceBoundaryEntryKind {
    File,
    Directory,
    Virtual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceExtensionDeclaration {
    pub metadata_ref: String,
    pub schema_ref: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceCredential {
    pub schema_id: String,
    pub schema_version: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    pub display_name: String,
    pub boundary_kind: ResourceBoundaryKind,
    pub primary_entry: String,
    pub manifest_ref: String,
    pub extensions: BTreeMap<String, ResourceExtensionDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceBoundaryEntry {
    pub relative_ref: String,
    pub kind: ResourceBoundaryEntryKind,
    pub media_type: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub size_bytes: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub modified_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceAssociatedFile {
    pub association_id: String,
    pub relation_type: String,
    pub relative_ref: String,
    pub media_type: String,
    pub display_name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    pub producer: String,
    pub schema_ref: Option<String>,
    pub extensions: BTreeMap<String, ResourceExtensionDeclaration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceBoundaryManifest {
    pub schema_id: String,
    pub schema_version: u32,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub container_relative_root: String,
    pub primary_entry: String,
    pub entries: Vec<ResourceBoundaryEntry>,
    pub include_rules: Vec<String>,
    pub exclude_rules: Vec<String>,
    pub associated_files: Vec<ResourceAssociatedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceCredentialChecksums {
    pub algorithm: String,
    pub files: BTreeMap<String, String>,
}

impl ResourceExtensionDeclaration {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_extension_ref(&self.metadata_ref)?;
        if self.size_bytes == 0 || self.size_bytes > RESOURCE_CREDENTIAL_MAX_EXTENSION_BYTES {
            return Err(invalid(
                "extension.size_bytes",
                "is outside the metadata limit",
            ));
        }
        if let Some(schema_ref) = &self.schema_ref {
            validate_bounded_text("extension.schema_ref", schema_ref, 512)?;
        }
        Ok(())
    }
}

impl ResourceCredential {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_id != RESOURCE_CREDENTIAL_SCHEMA_ID
            || self.schema_version != RESOURCE_CREDENTIAL_SCHEMA_VERSION
            || self.resource_id == 0
            || self.credential_revision == 0
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self.manifest_ref != RESOURCE_MANIFEST_FILE
        {
            return Err(invalid(
                "resource_credential",
                "contains an invalid core identity",
            ));
        }
        validate_bounded_text("display_name", &self.display_name, 255)?;
        if self.primary_entry == "." {
            if self.boundary_kind != ResourceBoundaryKind::Directory {
                return Err(invalid(
                    "primary_entry",
                    "may identify the container root only for a directory resource",
                ));
            }
        } else {
            validate_relative_ref("primary_entry", &self.primary_entry, false)?;
        }
        validate_extensions(&self.extensions)
    }
}

impl ResourceBoundaryEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.relative_ref == "." {
            if self.kind != ResourceBoundaryEntryKind::Directory {
                return Err(invalid(
                    "entry.relative_ref",
                    "may identify the container root only as a directory",
                ));
            }
        } else {
            validate_relative_ref("entry.relative_ref", &self.relative_ref, true)?;
        }
        if self.kind == ResourceBoundaryEntryKind::File && self.size_bytes.is_none()
            || self.kind != ResourceBoundaryEntryKind::File && self.size_bytes.is_some()
            || self.modified_at_unix_ms == Some(0)
        {
            return Err(invalid(
                "boundary_entry",
                "contains inconsistent file facts",
            ));
        }
        if let Some(media_type) = &self.media_type {
            validate_media_type(media_type)?;
        }
        Ok(())
    }
}

impl ResourceAssociatedFile {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_ascii_token("association_id", &self.association_id, 128)?;
        validate_relation_type(&self.relation_type)?;
        validate_relative_ref("associated.relative_ref", &self.relative_ref, false)?;
        validate_media_type(&self.media_type)?;
        validate_bounded_text("associated.display_name", &self.display_name, 255)?;
        if self.created_at_unix_ms == 0 || self.updated_at_unix_ms < self.created_at_unix_ms {
            return Err(invalid("associated.timestamps", "are invalid"));
        }
        validate_ascii_token("associated.producer", &self.producer, 128)?;
        if let Some(schema_ref) = &self.schema_ref {
            validate_bounded_text("associated.schema_ref", schema_ref, 512)?;
        }
        validate_extensions(&self.extensions)
    }
}

impl ResourceBoundaryManifest {
    pub fn validate_with(
        &self,
        credential: &ResourceCredential,
    ) -> Result<(), ContractValidationError> {
        credential.validate()?;
        if self.schema_id != "yichen.resource_manifest"
            || self.schema_version != RESOURCE_CREDENTIAL_SCHEMA_VERSION
            || self.resource_id != credential.resource_id
            || self.credential_revision != credential.credential_revision
            || self.primary_entry != credential.primary_entry
            || self.container_relative_root != "."
            || self.entries.is_empty()
            || self.entries.len() > RESOURCE_CREDENTIAL_MAX_BOUNDARY_ENTRIES
            || self
                .entries
                .windows(2)
                .any(|pair| pair[0].relative_ref >= pair[1].relative_ref)
            || self.associated_files.len() > RESOURCE_CREDENTIAL_MAX_ASSOCIATED_FILES
            || self
                .associated_files
                .windows(2)
                .any(|pair| pair[0].association_id >= pair[1].association_id)
            || self.include_rules.len() > 256
            || self.exclude_rules.len() > 256
        {
            return Err(invalid(
                "resource_manifest",
                "does not match the credential core",
            ));
        }
        let mut entry_refs = BTreeSet::new();
        for entry in &self.entries {
            entry.validate()?;
            if !entry_refs.insert(entry.relative_ref.as_str()) {
                return Err(invalid("entries", "contain duplicate relative references"));
            }
        }
        if !entry_refs.contains(self.primary_entry.as_str()) {
            return Err(invalid("primary_entry", "is not declared by the boundary"));
        }
        let mut association_ids = BTreeSet::new();
        for associated in &self.associated_files {
            associated.validate()?;
            if !association_ids.insert(associated.association_id.as_str())
                || !entry_refs.contains(associated.relative_ref.as_str())
                || associated
                    .extensions
                    .iter()
                    .any(|(namespace, declaration)| {
                        credential.extensions.get(namespace) != Some(declaration)
                    })
            {
                return Err(invalid(
                    "associated_files",
                    "contain a duplicate or undeclared reference",
                ));
            }
        }
        validate_rules("include_rules", &self.include_rules)?;
        validate_rules("exclude_rules", &self.exclude_rules)
    }
}

impl ResourceCredentialChecksums {
    pub fn validate_with(
        &self,
        credential: &ResourceCredential,
    ) -> Result<(), ContractValidationError> {
        credential.validate()?;
        if self.algorithm != "sha256" || self.files.len() != credential.extensions.len() + 2 {
            return Err(invalid(
                "checksums",
                "must cover only credential metadata files",
            ));
        }
        let expected = [RESOURCE_CREDENTIAL_FILE, RESOURCE_MANIFEST_FILE]
            .into_iter()
            .chain(
                credential
                    .extensions
                    .values()
                    .map(|value| value.metadata_ref.as_str()),
            )
            .collect::<BTreeSet<_>>();
        if self
            .files
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            != expected
        {
            return Err(invalid(
                "checksums.files",
                "do not match declared metadata files",
            ));
        }
        if self.files.values().any(|checksum| {
            checksum.len() != 64 || !checksum.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(invalid(
                "checksums.files",
                "contain an invalid SHA-256 value",
            ));
        }
        Ok(())
    }
}

fn validate_extensions(
    extensions: &BTreeMap<String, ResourceExtensionDeclaration>,
) -> Result<(), ContractValidationError> {
    if extensions.len() > RESOURCE_CREDENTIAL_MAX_EXTENSIONS {
        return Err(invalid("extensions", "exceed the extension limit"));
    }
    let total_bytes = extensions.values().try_fold(0_u64, |total, declaration| {
        total.checked_add(declaration.size_bytes)
    });
    if total_bytes.is_none_or(|total| total > RESOURCE_CREDENTIAL_MAX_TOTAL_EXTENSION_BYTES) {
        return Err(invalid(
            "extensions",
            "exceed the total metadata byte limit",
        ));
    }
    let mut refs = BTreeSet::new();
    for (namespace, declaration) in extensions {
        validate_namespace(namespace)?;
        declaration.validate()?;
        if !refs.insert(declaration.metadata_ref.as_str()) {
            return Err(invalid("extensions", "reuse a metadata file"));
        }
    }
    Ok(())
}

fn validate_extension_ref(value: &str) -> Result<(), ContractValidationError> {
    validate_relative_ref("extension.metadata_ref", value, false)?;
    if !value.starts_with("extensions/") || !value.ends_with(".json") {
        return Err(invalid(
            "extension.metadata_ref",
            "must reference extensions/*.json",
        ));
    }
    Ok(())
}

fn validate_rules(field: &'static str, rules: &[String]) -> Result<(), ContractValidationError> {
    for rule in rules {
        validate_bounded_text(field, rule, 512)?;
        if rule.starts_with('/') || rule.contains('\\') || rule.split('/').any(|part| part == "..")
        {
            return Err(invalid(field, "contains an unsafe relative pattern"));
        }
    }
    Ok(())
}

fn validate_relative_ref(
    field: &'static str,
    value: &str,
    allow_directory: bool,
) -> Result<(), ContractValidationError> {
    validate_bounded_text(field, value, 1_024)?;
    if value == "."
        || value.starts_with('/')
        || value.ends_with('/') && !allow_directory
        || value.contains('\\')
        || value.contains(':')
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid(
            field,
            "must be a normalized container-relative reference",
        ));
    }
    Ok(())
}

fn validate_namespace(value: &str) -> Result<(), ContractValidationError> {
    let parts = value.split('.').collect::<Vec<_>>();
    if parts.len() < 2
        || parts.iter().any(|part| {
            part.is_empty()
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
    {
        return Err(invalid(
            "extension.namespace",
            "must be a lowercase dotted namespace",
        ));
    }
    Ok(())
}

fn validate_relation_type(value: &str) -> Result<(), ContractValidationError> {
    const BUILT_INS: [&str; 11] = [
        "note",
        "commentary",
        "review",
        "paper",
        "annotation",
        "mind_map",
        "chunk_set",
        "training_set",
        "subtitle",
        "transcript",
        "custom",
    ];
    if BUILT_INS.contains(&value) {
        Ok(())
    } else {
        validate_namespace(value)
    }
}

fn validate_media_type(value: &str) -> Result<(), ContractValidationError> {
    if value.len() > 128
        || !value.is_ascii()
        || value.split_once('/').is_none_or(|(kind, subtype)| {
            kind.is_empty()
                || subtype.is_empty()
                || !value.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'+' | b'-')
                })
        })
    {
        return Err(invalid("media_type", "must be a bounded MIME type"));
    }
    Ok(())
}

fn validate_ascii_token(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > max
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(invalid(field, "must be bounded ASCII without whitespace"));
    }
    Ok(())
}

fn validate_bounded_text(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max || value.contains('\0') {
        return Err(invalid(field, "must contain bounded non-blank text"));
    }
    Ok(())
}

const fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credential() -> ResourceCredential {
        ResourceCredential {
            schema_id: RESOURCE_CREDENTIAL_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_CREDENTIAL_SCHEMA_VERSION,
            resource_id: 1,
            credential_revision: 1,
            created_at_unix_ms: 1_000,
            updated_at_unix_ms: 1_000,
            display_name: "示例论文".to_owned(),
            boundary_kind: ResourceBoundaryKind::SingleFile,
            primary_entry: "paper.pdf".to_owned(),
            manifest_ref: RESOURCE_MANIFEST_FILE.to_owned(),
            extensions: BTreeMap::from([(
                "xingshi.parser".to_owned(),
                ResourceExtensionDeclaration {
                    metadata_ref: "extensions/xingshi-parser.json".to_owned(),
                    schema_ref: Some("xingshi.parser.v1".to_owned()),
                    size_bytes: 512,
                },
            )]),
        }
    }

    fn manifest() -> ResourceBoundaryManifest {
        ResourceBoundaryManifest {
            schema_id: "yichen.resource_manifest".to_owned(),
            schema_version: 1,
            resource_id: 1,
            credential_revision: 1,
            container_relative_root: ".".to_owned(),
            primary_entry: "paper.pdf".to_owned(),
            entries: vec![
                ResourceBoundaryEntry {
                    relative_ref: "notes/reading.md".to_owned(),
                    kind: ResourceBoundaryEntryKind::File,
                    media_type: Some("text/markdown".to_owned()),
                    size_bytes: Some(42),
                    modified_at_unix_ms: Some(1_000),
                },
                ResourceBoundaryEntry {
                    relative_ref: "paper.pdf".to_owned(),
                    kind: ResourceBoundaryEntryKind::File,
                    media_type: Some("application/pdf".to_owned()),
                    size_bytes: Some(1_024),
                    modified_at_unix_ms: Some(1_000),
                },
            ],
            include_rules: vec!["paper.pdf".to_owned(), "notes/**".to_owned()],
            exclude_rules: Vec::new(),
            associated_files: vec![ResourceAssociatedFile {
                association_id: "association-01".to_owned(),
                relation_type: "note".to_owned(),
                relative_ref: "notes/reading.md".to_owned(),
                media_type: "text/markdown".to_owned(),
                display_name: "读书笔记".to_owned(),
                created_at_unix_ms: 1_000,
                updated_at_unix_ms: 1_000,
                producer: "user".to_owned(),
                schema_ref: None,
                extensions: BTreeMap::new(),
            }],
        }
    }

    #[test]
    fn directory_resource_can_identify_the_container_root_without_enumerating_children() {
        let credential = ResourceCredential {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry: ".".to_owned(),
            extensions: BTreeMap::new(),
            ..credential()
        };
        let manifest = ResourceBoundaryManifest {
            schema_id: "yichen.resource_manifest".to_owned(),
            schema_version: 1,
            resource_id: credential.resource_id,
            credential_revision: credential.credential_revision,
            container_relative_root: ".".to_owned(),
            primary_entry: ".".to_owned(),
            entries: vec![ResourceBoundaryEntry {
                relative_ref: ".".to_owned(),
                kind: ResourceBoundaryEntryKind::Directory,
                media_type: None,
                size_bytes: None,
                modified_at_unix_ms: None,
            }],
            include_rules: Vec::new(),
            exclude_rules: Vec::new(),
            associated_files: Vec::new(),
        };

        assert!(credential.validate().is_ok());
        assert!(manifest.validate_with(&credential).is_ok());
    }

    #[test]
    fn stable_core_and_metadata_only_extensions_validate_together() {
        let credential = credential();
        assert!(credential.validate().is_ok());
        assert!(manifest().validate_with(&credential).is_ok());
        let checksums = ResourceCredentialChecksums {
            algorithm: "sha256".to_owned(),
            files: BTreeMap::from([
                (RESOURCE_CREDENTIAL_FILE.to_owned(), "a".repeat(64)),
                (RESOURCE_MANIFEST_FILE.to_owned(), "b".repeat(64)),
                ("extensions/xingshi-parser.json".to_owned(), "c".repeat(64)),
            ]),
        };
        assert!(checksums.validate_with(&credential).is_ok());
    }

    #[test]
    fn absolute_traversal_and_undeclared_associated_files_are_rejected() {
        let credential = credential();
        let mut unsafe_manifest = manifest();
        unsafe_manifest.entries[0].relative_ref = "../private.txt".to_owned();
        assert!(unsafe_manifest.validate_with(&credential).is_err());
        let mut missing_manifest = manifest();
        missing_manifest.associated_files[0].relative_ref = "notes/missing.md".to_owned();
        assert!(missing_manifest.validate_with(&credential).is_err());
    }

    #[test]
    fn unknown_core_fields_and_inline_body_slots_fail_closed() {
        let mut value = serde_json::to_value(credential()).expect("serialize");
        value.as_object_mut().expect("object").insert(
            "body".to_owned(),
            serde_json::Value::String("正文".to_owned()),
        );
        assert!(serde_json::from_value::<ResourceCredential>(value).is_err());
        let serialized = serde_json::to_value(manifest()).expect("serialize manifest");
        assert!(serialized.get("content").is_none());
        assert!(serialized.get("body").is_none());
        assert!(serialized.get("payload").is_none());
    }
}
