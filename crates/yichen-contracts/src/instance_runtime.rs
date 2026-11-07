use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::{validate_identifier, validate_namespace};

pub const INSTANCE_RUNTIME_CONTRACT_VERSION: u16 = 1;
pub const INSTANCE_STATUS_MAX_TITLE_BYTES: usize = 256;
pub const INSTANCE_STATUS_MAX_SUMMARY_BYTES: usize = 1_024;
pub const INSTANCE_STATUS_MAX_SAFE_FIELDS: usize = 32;
pub const INSTANCE_STATUS_MAX_SAFE_FIELD_STRING_BYTES: usize = 256;
pub const INSTANCE_STATUS_MAX_AVAILABLE_COMMANDS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InstanceOwnerKind {
    Module,
    Component,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InstanceLifecycle {
    Active,
    Suspended,
    PendingDestroy,
    Destroyed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceOwnerRef {
    pub owner_kind: InstanceOwnerKind,
    pub owner_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceRuntimeRecord {
    pub contract_version: u16,
    pub owner_kind: InstanceOwnerKind,
    pub owner_id: String,
    pub instance_id: String,
    pub person_id: String,
    pub workspace_id: String,
    pub lifecycle: InstanceLifecycle,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceObjectRef {
    pub object_type: String,
    pub object_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub committed_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum InstanceSafeFieldValue {
    String(String),
    Integer(#[cfg_attr(feature = "typescript", ts(type = "number"))] i64),
    Boolean(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceSafeField {
    pub key: String,
    pub value: InstanceSafeFieldValue,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceStatusDraft {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub dirty: bool,
    pub current_object_ref: Option<InstanceObjectRef>,
    pub selection_ref: Option<InstanceObjectRef>,
    pub safe_fields: Vec<InstanceSafeField>,
    pub available_commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceStatusSnapshot {
    pub contract_version: u16,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub dirty: bool,
    pub current_object_ref: Option<InstanceObjectRef>,
    pub selection_ref: Option<InstanceObjectRef>,
    pub safe_fields: Vec<InstanceSafeField>,
    pub available_commands: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceRuntimeEntry {
    pub instance: InstanceRuntimeRecord,
    pub status: Option<InstanceStatusSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceCreateRequest {
    pub contract_version: u16,
    pub owner_kind: InstanceOwnerKind,
    pub owner_id: String,
    pub instance_id: String,
    pub person_id: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum InstanceCreateDisposition {
    Created,
    Reused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceCreateResult {
    pub disposition: InstanceCreateDisposition,
    pub entry: InstanceRuntimeEntry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceAccessRequest {
    pub contract_version: u16,
    pub instance_id: String,
    pub person_id: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceRevisionRequest {
    pub contract_version: u16,
    pub instance_id: String,
    pub person_id: String,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceStatusPublishRequest {
    pub contract_version: u16,
    pub instance_id: String,
    pub person_id: String,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub status: InstanceStatusDraft,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct InstanceListRequest {
    pub contract_version: u16,
    pub person_id: String,
    pub workspace_id: Option<String>,
    pub owner: Option<InstanceOwnerRef>,
    pub include_destroyed: bool,
}

impl InstanceOwnerRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("owner_id", &self.owner_id)
    }
}

impl InstanceRuntimeRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_namespace("owner_id", &self.owner_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_runtime_id("person_id", &self.person_id)?;
        validate_runtime_id("workspace_id", &self.workspace_id)?;
        validate_revision("revision", self.revision)
    }
}

impl InstanceObjectRef {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("object_type", &self.object_type)?;
        validate_runtime_id("object_id", &self.object_id)
    }
}

impl InstanceSafeField {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("safe_fields.key", &self.key)?;
        if self.key.split('.').any(forbidden_status_segment) {
            return Err(ContractValidationError::new(
                "safe_fields.key",
                "must not describe content, paths, credentials, or secrets",
            ));
        }
        if let InstanceSafeFieldValue::String(value) = &self.value {
            validate_safe_status_text(
                "safe_fields.value",
                value,
                INSTANCE_STATUS_MAX_SAFE_FIELD_STRING_BYTES,
            )?;
        }
        Ok(())
    }
}

impl InstanceStatusDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_status_text(
            "title",
            self.title.as_deref(),
            INSTANCE_STATUS_MAX_TITLE_BYTES,
        )?;
        validate_optional_status_text(
            "summary",
            self.summary.as_deref(),
            INSTANCE_STATUS_MAX_SUMMARY_BYTES,
        )?;
        if let Some(reference) = &self.current_object_ref {
            reference.validate()?;
        }
        if let Some(reference) = &self.selection_ref {
            reference.validate()?;
        }
        validate_safe_fields(&self.safe_fields)?;
        validate_available_commands(&self.available_commands)
    }
}

impl InstanceStatusSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_revision("revision", self.revision)?;
        self.as_draft().validate()
    }

    fn as_draft(&self) -> InstanceStatusDraft {
        InstanceStatusDraft {
            title: self.title.clone(),
            summary: self.summary.clone(),
            dirty: self.dirty,
            current_object_ref: self.current_object_ref.clone(),
            selection_ref: self.selection_ref.clone(),
            safe_fields: self.safe_fields.clone(),
            available_commands: self.available_commands.clone(),
        }
    }
}

impl InstanceRuntimeEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.instance.validate()?;
        if let Some(status) = &self.status {
            status.validate()?;
            if status.instance_id != self.instance.instance_id
                || status.revision > self.instance.revision
            {
                return Err(ContractValidationError::new(
                    "status",
                    "must belong to the instance and not exceed its revision",
                ));
            }
        }
        if self.instance.lifecycle == InstanceLifecycle::Destroyed && self.status.is_some() {
            return Err(ContractValidationError::new(
                "status",
                "must be absent after instance destruction",
            ));
        }
        Ok(())
    }
}

impl InstanceCreateRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_namespace("owner_id", &self.owner_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_runtime_id("person_id", &self.person_id)?;
        validate_runtime_id("workspace_id", &self.workspace_id)
    }
}

impl InstanceCreateResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.entry.validate()
    }
}

impl InstanceAccessRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_runtime_id("person_id", &self.person_id)?;
        validate_runtime_id("workspace_id", &self.workspace_id)
    }
}

impl InstanceRevisionRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        InstanceAccessRequest {
            contract_version: self.contract_version,
            instance_id: self.instance_id.clone(),
            person_id: self.person_id.clone(),
            workspace_id: self.workspace_id.clone(),
        }
        .validate()?;
        validate_revision("expected_revision", self.expected_revision)
    }
}

impl InstanceStatusPublishRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        InstanceRevisionRequest {
            contract_version: self.contract_version,
            instance_id: self.instance_id.clone(),
            person_id: self.person_id.clone(),
            workspace_id: self.workspace_id.clone(),
            expected_revision: self.expected_revision,
        }
        .validate()?;
        self.status.validate()
    }
}

impl InstanceListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_runtime_id("person_id", &self.person_id)?;
        if let Some(workspace_id) = &self.workspace_id {
            validate_runtime_id("workspace_id", workspace_id)?;
        }
        if let Some(owner) = &self.owner {
            owner.validate()?;
        }
        Ok(())
    }
}

fn validate_contract_version(value: u16) -> Result<(), ContractValidationError> {
    if value != INSTANCE_RUNTIME_CONTRACT_VERSION {
        return Err(ContractValidationError::new(
            "contract_version",
            "is unsupported",
        ));
    }
    Ok(())
}

fn validate_revision(field: &'static str, value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        return Err(ContractValidationError::new(
            field,
            "must be greater than zero",
        ));
    }
    Ok(())
}

fn validate_runtime_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_identifier(field, value)?;
    if value == "."
        || value == ".."
        || value.contains(['/', '\\'])
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':'))
    {
        return Err(ContractValidationError::new(
            field,
            "must be an opaque identifier and not a path",
        ));
    }
    Ok(())
}

fn validate_optional_status_text(
    field: &'static str,
    value: Option<&str>,
    maximum_bytes: usize,
) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Ok(());
    };
    validate_safe_status_text(field, value, maximum_bytes)
}

fn validate_safe_status_text(
    field: &'static str,
    value: &str,
    maximum_bytes: usize,
) -> Result<(), ContractValidationError> {
    if value.trim() != value
        || value.is_empty()
        || value.len() > maximum_bytes
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            field,
            "must be bounded, trimmed, and single-line",
        ));
    }
    let lowercase = value.to_ascii_lowercase();
    if lowercase.starts_with('/')
        || lowercase.starts_with("~/")
        || lowercase.starts_with("\\\\")
        || lowercase.contains(":\\")
        || lowercase.contains(":/")
        || lowercase.contains("../")
        || lowercase.contains("..\\")
        || lowercase.contains("file://")
    {
        return Err(ContractValidationError::new(
            field,
            "must not contain a filesystem path",
        ));
    }
    if [
        "password=",
        "secret=",
        "token=",
        "api_key=",
        "apikey=",
        "-----begin private key-----",
    ]
    .iter()
    .any(|marker| lowercase.contains(marker))
    {
        return Err(ContractValidationError::new(
            field,
            "must not contain a secret",
        ));
    }
    Ok(())
}

fn validate_safe_fields(values: &[InstanceSafeField]) -> Result<(), ContractValidationError> {
    if values.len() > INSTANCE_STATUS_MAX_SAFE_FIELDS {
        return Err(ContractValidationError::new(
            "safe_fields",
            "contains too many entries",
        ));
    }
    let mut keys = BTreeSet::new();
    for value in values {
        value.validate()?;
        if !keys.insert(value.key.as_str()) {
            return Err(ContractValidationError::new(
                "safe_fields",
                "must contain unique keys",
            ));
        }
    }
    Ok(())
}

fn validate_available_commands(values: &[String]) -> Result<(), ContractValidationError> {
    if values.len() > INSTANCE_STATUS_MAX_AVAILABLE_COMMANDS {
        return Err(ContractValidationError::new(
            "available_commands",
            "contains too many entries",
        ));
    }
    let mut commands = BTreeSet::new();
    for value in values {
        validate_namespace("available_commands", value)?;
        if !commands.insert(value.as_str()) {
            return Err(ContractValidationError::new(
                "available_commands",
                "must contain unique commands",
            ));
        }
    }
    Ok(())
}

fn forbidden_status_segment(segment: &str) -> bool {
    matches!(
        segment,
        "body"
            | "content"
            | "draft"
            | "raw"
            | "text"
            | "path"
            | "file"
            | "filename"
            | "secret"
            | "password"
            | "token"
            | "credential"
            | "api_key"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> InstanceStatusDraft {
        InstanceStatusDraft {
            title: Some("Draft journal".to_owned()),
            summary: Some("Editing a local journal entry".to_owned()),
            dirty: true,
            current_object_ref: Some(InstanceObjectRef {
                object_type: "journal.entry".to_owned(),
                object_id: "entry-01".to_owned(),
                committed_revision: Some(3),
            }),
            selection_ref: None,
            safe_fields: vec![InstanceSafeField {
                key: "journal.word_count".to_owned(),
                value: InstanceSafeFieldValue::Integer(120),
            }],
            available_commands: vec!["journal.insert".to_owned()],
        }
    }

    #[test]
    fn status_accepts_only_bounded_safe_metadata() {
        assert!(status().validate().is_ok());

        let mut body = status();
        body.safe_fields[0].key = "journal.body".to_owned();
        assert!(body.validate().is_err());

        let mut path = status();
        path.safe_fields[0] = InstanceSafeField {
            key: "journal.mode".to_owned(),
            value: InstanceSafeFieldValue::String("C:\\private\\journal.txt".to_owned()),
        };
        assert!(path.validate().is_err());

        let mut secret = status();
        secret.summary = Some("token=not-allowed".to_owned());
        assert!(secret.validate().is_err());
    }

    #[test]
    fn status_limits_fields_commands_and_text() {
        let mut too_many_fields = status();
        too_many_fields.safe_fields = (0..=INSTANCE_STATUS_MAX_SAFE_FIELDS)
            .map(|index| InstanceSafeField {
                key: format!("journal.field_{index}"),
                value: InstanceSafeFieldValue::Boolean(true),
            })
            .collect();
        assert!(too_many_fields.validate().is_err());

        let mut too_many_commands = status();
        too_many_commands.available_commands = (0..=INSTANCE_STATUS_MAX_AVAILABLE_COMMANDS)
            .map(|index| format!("journal.command_{index}"))
            .collect();
        assert!(too_many_commands.validate().is_err());

        let mut long_title = status();
        long_title.title = Some("x".repeat(INSTANCE_STATUS_MAX_TITLE_BYTES + 1));
        assert!(long_title.validate().is_err());
    }

    #[test]
    fn entry_rejects_foreign_or_future_status() {
        let record = InstanceRuntimeRecord {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            owner_kind: InstanceOwnerKind::Component,
            owner_id: "yichen.journal".to_owned(),
            instance_id: "instance-01".to_owned(),
            person_id: "person-01".to_owned(),
            workspace_id: "workspace-01".to_owned(),
            lifecycle: InstanceLifecycle::Active,
            revision: 2,
        };
        let draft = status();
        let snapshot = InstanceStatusSnapshot {
            contract_version: INSTANCE_RUNTIME_CONTRACT_VERSION,
            instance_id: "instance-02".to_owned(),
            revision: 3,
            title: draft.title,
            summary: draft.summary,
            dirty: draft.dirty,
            current_object_ref: draft.current_object_ref,
            selection_ref: draft.selection_ref,
            safe_fields: draft.safe_fields,
            available_commands: draft.available_commands,
        };
        assert!(
            InstanceRuntimeEntry {
                instance: record,
                status: Some(snapshot),
            }
            .validate()
            .is_err()
        );
    }
}
