use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::validate_identifier;
use crate::{ContractValidationError, ResourceBoundaryKind, ResourceLocalFacts};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum XingshiResourceIndexStatus {
    PendingIndex,
    Indexing,
    Indexed,
    UpdateRequired,
    Updating,
    Failed,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiResourceIndexClaimRequest {
    pub workspace_id: String,
    pub authorization_batch_id: String,
    pub run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub claimed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiResourceIndexCompletion {
    pub workspace_id: String,
    pub authorization_batch_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub local_facts: ResourceLocalFacts,
    pub index_output_refs: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown>"))]
    pub index_cache_summary: Value,
    pub run_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub indexed_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexOutputWriteRequest {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_credential_revision: u64,
    pub association_id: String,
    pub relative_ref: String,
    pub display_name: String,
    pub run_id: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceIndexOutputWriteResult {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub relative_ref: String,
    pub local_facts: ResourceLocalFacts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiResourceFactSubmission {
    pub workspace_id: String,
    pub credential_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub display_name: String,
    pub resource_kind: ResourceBoundaryKind,
    pub primary_entry_ref: String,
    pub local_facts: ResourceLocalFacts,
    pub index_output_refs: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub submitted_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiResourceIndexRecord {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub record_id: u64,
    pub workspace_id: String,
    pub credential_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub credential_revision: u64,
    pub display_name: String,
    pub resource_kind: ResourceBoundaryKind,
    pub primary_entry_ref: String,
    pub local_facts: ResourceLocalFacts,
    pub index_output_refs: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub effective_modified_at_unix_ms: Option<u64>,
    pub index_status: XingshiResourceIndexStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub indexed_at_unix_ms: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub indexed_revision: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiResourceVirtualFolder {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub parent_folder_id: Option<u64>,
    pub name: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct XingshiResourceVirtualMembership {
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub folder_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

impl XingshiResourceFactSubmission {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_location_key(&self.credential_ref)?;
        validate_text("display_name", &self.display_name, 255)?;
        validate_relative_ref(&self.primary_entry_ref)?;
        self.local_facts.validate()?;
        if self.index_output_refs.len() > 256
            || self
                .index_output_refs
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(ContractValidationError::new(
                "index_output_refs",
                "must be a bounded sorted unique list",
            ));
        }
        for value in &self.index_output_refs {
            validate_relative_ref(value)?;
        }
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.submitted_at_unix_ms == 0
            || self.submitted_at_unix_ms != self.local_facts.inspected_at_unix_ms
            || self.local_facts.resource_id != self.resource_id
            || self.local_facts.credential_revision != self.credential_revision
            || self.local_facts.primary_file_name
                != self
                    .primary_entry_ref
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
        {
            return Err(ContractValidationError::new(
                "xingshi_resource_submission",
                "does not identify one credential fact revision",
            ));
        }
        Ok(())
    }
}

impl XingshiResourceIndexClaimRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("authorization_batch_id", &self.authorization_batch_id)?;
        validate_identifier("run_id", &self.run_id)?;
        if self.claimed_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "claimed_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

impl XingshiResourceIndexCompletion {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("authorization_batch_id", &self.authorization_batch_id)?;
        validate_identifier("run_id", &self.run_id)?;
        self.local_facts.validate()?;
        if self.resource_id == 0
            || self.expected_revision == 0
            || self.credential_revision == 0
            || self.indexed_at_unix_ms == 0
            || self.local_facts.resource_id != self.resource_id
            || self.local_facts.credential_revision != self.credential_revision
            || self.index_output_refs.is_empty()
            || self.index_output_refs.len() > 256
            || self
                .index_output_refs
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
            || !self.index_cache_summary.is_object()
            || serde_json::to_vec(&self.index_cache_summary)
                .map_err(|_| ContractValidationError::new("index_cache_summary", "invalid"))?
                .len()
                > 262_144
        {
            return Err(ContractValidationError::new(
                "resource_index_completion",
                "contains invalid index output state",
            ));
        }
        for value in &self.index_output_refs {
            validate_relative_ref(value)?;
        }
        Ok(())
    }
}

impl ResourceIndexOutputWriteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_ascii_token("association_id", &self.association_id, 128)?;
        validate_relative_ref(&self.relative_ref)?;
        validate_text("display_name", &self.display_name, 255)?;
        validate_identifier("run_id", &self.run_id)?;
        if self.resource_id == 0
            || self.expected_credential_revision == 0
            || self.bytes.is_empty()
            || self.bytes.len() > 1_048_576
        {
            return Err(ContractValidationError::new(
                "resource_index_output",
                "must identify one bounded non-empty output",
            ));
        }
        Ok(())
    }
}

impl ResourceIndexOutputWriteResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_relative_ref(&self.relative_ref)?;
        self.local_facts.validate()?;
        if self.resource_id == 0
            || self.credential_revision == 0
            || self.local_facts.resource_id != self.resource_id
            || self.local_facts.credential_revision != self.credential_revision
        {
            return Err(ContractValidationError::new(
                "resource_index_output_result",
                "does not match the revised resource credential",
            ));
        }
        Ok(())
    }
}

impl XingshiResourceIndexRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_location_key(&self.credential_ref)?;
        validate_text("display_name", &self.display_name, 255)?;
        validate_relative_ref(&self.primary_entry_ref)?;
        self.local_facts.validate()?;
        if self.index_output_refs.len() > 256
            || self
                .index_output_refs
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(ContractValidationError::new(
                "index_output_refs",
                "must be a bounded sorted unique list",
            ));
        }
        for value in &self.index_output_refs {
            validate_relative_ref(value)?;
        }
        if self.record_id == 0
            || self.resource_id == 0
            || self.credential_revision == 0
            || self.revision == 0
            || self.updated_at_unix_ms == 0
            || self.local_facts.resource_id != self.resource_id
            || self.local_facts.credential_revision != self.credential_revision
            || self.indexed_at_unix_ms.is_some() != self.indexed_revision.is_some()
            || (self.index_status == XingshiResourceIndexStatus::Indexed
                && self.indexed_at_unix_ms.is_none())
        {
            return Err(ContractValidationError::new(
                "xingshi_resource_record",
                "contains inconsistent index state",
            ));
        }
        Ok(())
    }
}

impl XingshiResourceVirtualFolder {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_text("folder_name", &self.name, 128)?;
        if self.folder_id == 0
            || self.revision == 0
            || self.parent_folder_id == Some(self.folder_id)
        {
            return Err(ContractValidationError::new(
                "resource_virtual_folder",
                "contains an invalid folder identity",
            ));
        }
        Ok(())
    }
}

impl XingshiResourceVirtualMembership {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.resource_id == 0 || self.folder_id == 0 || self.revision == 0 {
            return Err(ContractValidationError::new(
                "resource_virtual_membership",
                "contains an invalid primary folder assignment",
            ));
        }
        Ok(())
    }
}

fn validate_location_key(value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ContractValidationError::new(
            "credential_ref",
            "must be an opaque location key",
        ));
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
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(ContractValidationError::new(field, "invalid token"));
    }
    Ok(())
}

fn validate_relative_ref(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 1_024
        || value.starts_with(['/', '\\'])
        || value.contains('\\')
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ContractValidationError::new(
            "primary_entry_ref",
            "must be a normalized relative reference",
        ));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(field, "contains invalid text"));
    }
    Ok(())
}
