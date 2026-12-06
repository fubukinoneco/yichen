use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, ResourceBoundaryKind};

pub const RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION: u16 = 1;
pub const RESOURCE_INFORMATION_PACKAGE_MAX_FILES: usize = 128;
pub const RESOURCE_INFORMATION_PACKAGE_MAX_FILE_BYTES: usize = 524_288;
pub const RESOURCE_INFORMATION_PACKAGE_MAX_TOTAL_BYTES: usize = 4_194_304;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceInformationPackageKind {
    ResourceIndexData,
    ResourceAssociatedInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceInformationTargetMatchStatus {
    Matched,
    NoLocalTarget,
    Ambiguous,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceInformationTargetDecisionActor {
    User,
    Llm,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationTargetHint {
    pub display_name: String,
    pub resource_kind: ResourceBoundaryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_entry_name: Option<String>,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationDataPolicy {
    pub contains_original_resource: bool,
    pub contains_executable_code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationPackageFile {
    pub path: String,
    pub relation_type: String,
    pub media_type: String,
    pub display_name: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationPackageDraft {
    pub contract_version: u16,
    pub package_id: String,
    pub package_kind: ResourceInformationPackageKind,
    pub target_hint: ResourceInformationTargetHint,
    pub data_policy: ResourceInformationDataPolicy,
    pub files: Vec<ResourceInformationPackageFile>,
    pub content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationTargetMatch {
    pub package_id: String,
    pub target_hint: ResourceInformationTargetHint,
    pub status: ResourceInformationTargetMatchStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_resource_id: Option<u64>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_credential_revision: Option<u64>,
    pub retained_without_target: bool,
    pub decided_by: ResourceInformationTargetDecisionActor,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decided_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationPackageUploadDraft {
    pub contract_version: u16,
    pub package_id: String,
    pub repository_id: String,
    pub package_kind: ResourceInformationPackageKind,
    pub zip_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub zip_size_bytes: u64,
    pub requires_llm_review: bool,
    pub requires_user_confirmation: bool,
}

impl ResourceInformationTargetHint {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_visible("target.display_name", &self.display_name, 255)?;
        if let Some(primary) = &self.primary_entry_name {
            validate_visible("target.primary_entry_name", primary, 255)?;
        }
        if self.aliases.len() > 32 || self.aliases.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(ContractValidationError::new(
                "target.aliases",
                "must be a bounded sorted unique list",
            ));
        }
        for alias in &self.aliases {
            validate_visible("target.alias", alias, 255)?;
        }
        Ok(())
    }
}

impl ResourceInformationDataPolicy {
    pub const fn shareable_information_only() -> Self {
        Self {
            contains_original_resource: false,
            contains_executable_code: false,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contains_original_resource || self.contains_executable_code {
            return Err(ContractValidationError::new(
                "data_policy",
                "must exclude original resources and executable code",
            ));
        }
        Ok(())
    }
}

impl ResourceInformationPackageFile {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_information_path(&self.path)?;
        validate_relation_type(&self.relation_type)?;
        validate_information_media_type(&self.media_type)?;
        validate_visible("file.display_name", &self.display_name, 255)?;
        if self.content.is_empty()
            || self.content.len() > RESOURCE_INFORMATION_PACKAGE_MAX_FILE_BYTES
        {
            return Err(ContractValidationError::new(
                "file.content",
                "must be bounded non-empty text",
            ));
        }
        Ok(())
    }
}

impl ResourceInformationPackageDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_identifier("package_id", &self.package_id)?;
        self.target_hint.validate()?;
        self.data_policy.validate()?;
        if self.files.is_empty() || self.files.len() > RESOURCE_INFORMATION_PACKAGE_MAX_FILES {
            return Err(ContractValidationError::new(
                "files",
                "must contain a bounded non-empty list",
            ));
        }
        if self
            .files
            .windows(2)
            .any(|pair| pair[0].path >= pair[1].path)
        {
            return Err(ContractValidationError::new(
                "files",
                "must be sorted and unique",
            ));
        }
        let mut total = 0_usize;
        for file in &self.files {
            file.validate()?;
            total = total
                .checked_add(file.content.len())
                .ok_or_else(|| ContractValidationError::new("files", "are too large"))?;
        }
        if total > RESOURCE_INFORMATION_PACKAGE_MAX_TOTAL_BYTES {
            return Err(ContractValidationError::new("files", "are too large"));
        }
        validate_lower_hex("content_hash", &self.content_hash, 64)
    }
}

impl ResourceInformationTargetMatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("package_id", &self.package_id)?;
        self.target_hint.validate()?;
        if self.decided_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "decided_at_unix_ms",
                "must be non-zero",
            ));
        }
        match self.status {
            ResourceInformationTargetMatchStatus::Matched => {
                if self.local_resource_id.is_none()
                    || self.local_credential_revision.is_none()
                    || self.retained_without_target
                {
                    return Err(ContractValidationError::new(
                        "target_match",
                        "must bind a local resource",
                    ));
                }
            }
            ResourceInformationTargetMatchStatus::NoLocalTarget => {
                if self.local_resource_id.is_some()
                    || self.local_credential_revision.is_some()
                    || !self.retained_without_target
                {
                    return Err(ContractValidationError::new(
                        "target_match",
                        "must retain without a local target",
                    ));
                }
            }
            ResourceInformationTargetMatchStatus::Ambiguous
            | ResourceInformationTargetMatchStatus::Rejected => {
                if self.local_resource_id.is_some()
                    || self.local_credential_revision.is_some()
                    || self.retained_without_target
                {
                    return Err(ContractValidationError::new(
                        "target_match",
                        "must not bind a local resource",
                    ));
                }
            }
        }
        Ok(())
    }
}

impl ResourceInformationPackageUploadDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.contract_version != RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION {
            return Err(ContractValidationError::new(
                "contract_version",
                "is unsupported",
            ));
        }
        validate_identifier("package_id", &self.package_id)?;
        validate_identifier("repository_id", &self.repository_id)?;
        validate_lower_hex("zip_sha256", &self.zip_sha256, 64)?;
        if self.zip_size_bytes == 0 {
            return Err(ContractValidationError::new(
                "zip_size_bytes",
                "must be non-zero",
            ));
        }
        if !self.requires_llm_review || !self.requires_user_confirmation {
            return Err(ContractValidationError::new(
                "upload",
                "must require LLM review and user confirmation",
            ));
        }
        Ok(())
    }
}

fn validate_information_path(value: &str) -> Result<(), ContractValidationError> {
    validate_identifier("file.path", value)?;
    if !value.starts_with("items/")
        || value.ends_with('/')
        || value.contains('\\')
        || value.contains(':')
        || value.contains("//")
        || value.split('/').any(|segment| {
            segment.is_empty()
                || segment == "."
                || segment == ".."
                || !segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        || executable_extension(value)
    {
        return Err(ContractValidationError::new(
            "file.path",
            "must be a safe information-package path",
        ));
    }
    Ok(())
}

fn executable_extension(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    matches!(
        lower.rsplit('.').next(),
        Some("exe" | "dll" | "bat" | "cmd" | "ps1" | "sh" | "msi" | "scr" | "com")
    )
}

fn validate_information_media_type(value: &str) -> Result<(), ContractValidationError> {
    if matches!(
        value,
        "application/json"
            | "text/markdown"
            | "text/plain"
            | "text/csv"
            | "application/yaml"
            | "text/yaml"
    ) {
        Ok(())
    } else {
        Err(ContractValidationError::new(
            "file.media_type",
            "must be textual resource information",
        ))
    }
}

fn validate_relation_type(value: &str) -> Result<(), ContractValidationError> {
    validate_identifier("file.relation_type", value)?;
    let mut segments = value.split('.');
    if segments.clone().count() < 2
        || segments.any(|segment| {
            segment.is_empty()
                || !segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_' || byte.is_ascii_digit())
        })
    {
        return Err(ContractValidationError::new(
            "file.relation_type",
            "must be a lowercase dotted relation type",
        ));
    }
    Ok(())
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_len: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > max_len || value.chars().any(|ch| ch.is_control()) {
        return Err(ContractValidationError::new(
            field,
            "must be bounded visible text",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_len: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_len
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            field,
            "must be lowercase hexadecimal",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint() -> ResourceInformationTargetHint {
        ResourceInformationTargetHint {
            display_name: "Dream Notes".to_owned(),
            resource_kind: ResourceBoundaryKind::SingleFile,
            primary_entry_name: Some("dream.txt".to_owned()),
            aliases: vec!["dream-notes".to_owned()],
        }
    }

    fn file() -> ResourceInformationPackageFile {
        ResourceInformationPackageFile {
            path: "items/notes.json".to_owned(),
            relation_type: "resource.commentary".to_owned(),
            media_type: "application/json".to_owned(),
            display_name: "Notes".to_owned(),
            content: "{}".to_owned(),
        }
    }

    #[test]
    fn resource_information_packages_cannot_claim_raw_or_executable_content() {
        let draft = ResourceInformationPackageDraft {
            contract_version: RESOURCE_INFORMATION_PACKAGE_CONTRACT_VERSION,
            package_id: "resource.notes.0_1_0".to_owned(),
            package_kind: ResourceInformationPackageKind::ResourceAssociatedInfo,
            target_hint: hint(),
            data_policy: ResourceInformationDataPolicy::shareable_information_only(),
            files: vec![file()],
            content_hash: "a".repeat(64),
        };
        assert!(draft.validate().is_ok());

        let mut raw = draft.clone();
        raw.data_policy.contains_original_resource = true;
        assert!(raw.validate().is_err());

        let mut executable = draft;
        executable.files[0].path = "items/install.exe".to_owned();
        executable.files[0].media_type = "application/octet-stream".to_owned();
        assert!(executable.validate().is_err());
    }

    #[test]
    fn no_local_target_must_be_retained_without_binding() {
        let retained = ResourceInformationTargetMatch {
            package_id: "resource.notes.0_1_0".to_owned(),
            target_hint: hint(),
            status: ResourceInformationTargetMatchStatus::NoLocalTarget,
            local_resource_id: None,
            local_credential_revision: None,
            retained_without_target: true,
            decided_by: ResourceInformationTargetDecisionActor::Llm,
            decided_at_unix_ms: 1,
        };
        assert!(retained.validate().is_ok());

        let mut invalid = retained;
        invalid.local_resource_id = Some(1);
        assert!(invalid.validate().is_err());
    }
}
