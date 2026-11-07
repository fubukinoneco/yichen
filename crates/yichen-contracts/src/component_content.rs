use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ContractValidationError;

pub const COMPONENT_CONTENT_CONTRACT_VERSION: u16 = 1;
pub const COMPONENT_CONTENT_MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
pub const COMPONENT_CONTENT_MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
pub const COMPONENT_CONTENT_MAX_PENDING_PATCHES: usize = 16;
pub const COMPONENT_CONTENT_MAX_PATCH_OUTCOMES: usize = 64;
pub const COMPONENT_CONTENT_PATCH_EVENT: &str = "component:content-patch";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentDocument {
    pub title: Option<String>,
    pub format_id: String,
    pub text: String,
    #[cfg_attr(feature = "typescript", ts(type = "Record<string, unknown> | null"))]
    pub rich_document: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentSnapshot {
    pub contract_version: u16,
    pub component_id: String,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    pub document: ComponentContentDocument,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComponentContentPatch {
    AppendText {
        text: String,
    },
    ReplaceText {
        search: String,
        replacement: String,
        replace_all: bool,
    },
    ReplaceSelection {
        text: String,
    },
    ReplaceDocument {
        title: Option<String>,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentPatchEnvelope {
    pub contract_version: u16,
    pub patch_id: String,
    pub component_id: String,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub patch: ComponentContentPatch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentState {
    pub snapshot: Option<ComponentContentSnapshot>,
    pub pending_patches: Vec<ComponentContentPatchEnvelope>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentPublishRequest {
    pub contract_version: u16,
    pub component_id: String,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub document: ComponentContentDocument,
    pub applied_patch_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentPatchRejectRequest {
    pub contract_version: u16,
    pub component_id: String,
    pub instance_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub patch_id: String,
    pub cause: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ComponentContentPatchOutcomeStatus {
    Queued,
    Applied,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentPatchOutcome {
    pub contract_version: u16,
    pub component_id: String,
    pub instance_id: String,
    pub patch_id: String,
    pub status: ComponentContentPatchOutcomeStatus,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resulting_revision: Option<u64>,
    pub cause: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentPatchStatusRequest {
    pub contract_version: u16,
    pub instance_id: String,
    pub patch_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ComponentContentGetRequest {
    pub contract_version: u16,
    pub instance_id: String,
}

impl ComponentContentDocument {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_display_text("title", self.title.as_deref(), 256)?;
        validate_format_id("format_id", &self.format_id)?;
        if self.text.len() > COMPONENT_CONTENT_MAX_TEXT_BYTES {
            return Err(ContractValidationError::new("text", "is too large"));
        }
        if self.text.chars().any(|value| value == '\0') {
            return Err(ContractValidationError::new(
                "text",
                "must not contain null characters",
            ));
        }
        let serialized = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("document", "is not serializable"))?;
        if serialized.len() > COMPONENT_CONTENT_MAX_DOCUMENT_BYTES {
            return Err(ContractValidationError::new("document", "is too large"));
        }
        Ok(())
    }
}

impl ComponentContentSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_revision("revision", self.revision)?;
        self.document.validate()
    }
}

impl ComponentContentPatch {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::AppendText { text } | Self::ReplaceSelection { text } => {
                validate_patch_text("text", text, false)
            }
            Self::ReplaceText {
                search,
                replacement,
                ..
            } => {
                validate_patch_text("search", search, false)?;
                validate_patch_text("replacement", replacement, true)
            }
            Self::ReplaceDocument { title, text } => {
                validate_optional_display_text("title", title.as_deref(), 256)?;
                validate_patch_text("text", text, true)
            }
        }
    }
}

impl ComponentContentPatchEnvelope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_runtime_id("patch_id", &self.patch_id)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_revision("expected_revision", self.expected_revision)?;
        self.patch.validate()
    }
}

impl ComponentContentState {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.pending_patches.len() > COMPONENT_CONTENT_MAX_PENDING_PATCHES {
            return Err(ContractValidationError::new(
                "pending_patches",
                "contains too many entries",
            ));
        }
        if let Some(snapshot) = &self.snapshot {
            snapshot.validate()?;
        } else if !self.pending_patches.is_empty() {
            return Err(ContractValidationError::new(
                "pending_patches",
                "requires a current snapshot",
            ));
        }
        let mut patch_ids = BTreeSet::new();
        for patch in &self.pending_patches {
            patch.validate()?;
            if !patch_ids.insert(patch.patch_id.as_str()) {
                return Err(ContractValidationError::new(
                    "pending_patches",
                    "must contain unique patch ids",
                ));
            }
            if let Some(snapshot) = &self.snapshot
                && (patch.instance_id != snapshot.instance_id
                    || patch.component_id != snapshot.component_id
                    || patch.expected_revision != snapshot.revision)
            {
                return Err(ContractValidationError::new(
                    "pending_patches",
                    "must belong to and target the current snapshot",
                ));
            }
        }
        Ok(())
    }
}

impl ComponentContentPublishRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        self.document.validate()?;
        if self.applied_patch_ids.len() > COMPONENT_CONTENT_MAX_PENDING_PATCHES {
            return Err(ContractValidationError::new(
                "applied_patch_ids",
                "contains too many entries",
            ));
        }
        let mut ids = BTreeSet::new();
        for value in &self.applied_patch_ids {
            validate_runtime_id("applied_patch_ids", value)?;
            if !ids.insert(value.as_str()) {
                return Err(ContractValidationError::new(
                    "applied_patch_ids",
                    "must contain unique values",
                ));
            }
        }
        Ok(())
    }
}

impl ComponentContentPatchRejectRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_revision("expected_revision", self.expected_revision)?;
        validate_runtime_id("patch_id", &self.patch_id)?;
        validate_scoped_cause(&self.component_id, &self.cause)
    }
}

impl ComponentContentPatchOutcome {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_namespace("component_id", &self.component_id)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_runtime_id("patch_id", &self.patch_id)?;
        validate_revision("expected_revision", self.expected_revision)?;
        match self.status {
            ComponentContentPatchOutcomeStatus::Queued => {
                if self.resulting_revision.is_some() || self.cause.is_some() {
                    return Err(ContractValidationError::new(
                        "status",
                        "queued outcomes must not have a result revision or cause",
                    ));
                }
            }
            ComponentContentPatchOutcomeStatus::Applied => {
                if self.resulting_revision != self.expected_revision.checked_add(1)
                    || self.cause.is_some()
                {
                    return Err(ContractValidationError::new(
                        "status",
                        "applied outcomes require the next revision and no cause",
                    ));
                }
            }
            ComponentContentPatchOutcomeStatus::Rejected => {
                if self.resulting_revision != Some(self.expected_revision) {
                    return Err(ContractValidationError::new(
                        "resulting_revision",
                        "must preserve the expected revision for a rejection",
                    ));
                }
                validate_scoped_cause(
                    &self.component_id,
                    self.cause.as_deref().ok_or_else(|| {
                        ContractValidationError::new("cause", "is required for a rejected outcome")
                    })?,
                )?;
            }
        }
        Ok(())
    }
}

impl ComponentContentPatchStatusRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_runtime_id("instance_id", &self.instance_id)?;
        validate_runtime_id("patch_id", &self.patch_id)
    }
}

impl ComponentContentGetRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_contract_version(self.contract_version)?;
        validate_runtime_id("instance_id", &self.instance_id)
    }
}

fn validate_contract_version(value: u16) -> Result<(), ContractValidationError> {
    if value == COMPONENT_CONTENT_CONTRACT_VERSION {
        Ok(())
    } else {
        Err(ContractValidationError::new(
            "contract_version",
            "is unsupported",
        ))
    }
}

fn validate_revision(field: &'static str, value: u64) -> Result<(), ContractValidationError> {
    if value == 0 {
        Err(ContractValidationError::new(
            field,
            "must be greater than zero",
        ))
    } else {
        Ok(())
    }
}

fn validate_namespace(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() < 3
        || value.len() > 192
        || value.split('.').count() < 2
        || value.split('.').any(|segment| {
            segment.is_empty()
                || !segment.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'_' | b'-' | b'+' | b'/')
                })
        })
    {
        Err(ContractValidationError::new(field, "must be a namespace"))
    } else {
        Ok(())
    }
}

fn validate_scoped_cause(component_id: &str, cause: &str) -> Result<(), ContractValidationError> {
    validate_namespace("cause", cause)?;
    if !cause.starts_with(&format!("{component_id}.")) {
        return Err(ContractValidationError::new(
            "cause",
            "must be namespaced below component_id",
        ));
    }
    Ok(())
}

fn validate_format_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 192
        || !value.is_ascii()
        || !value.contains('/')
        || value.chars().any(char::is_whitespace)
    {
        return Err(ContractValidationError::new(
            field,
            "must be a MIME identifier",
        ));
    }
    Ok(())
}

fn validate_runtime_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > 192
        || value == "."
        || value == ".."
        || value.contains(['/', '\\'])
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':'))
    {
        Err(ContractValidationError::new(
            field,
            "must be an opaque identifier",
        ))
    } else {
        Ok(())
    }
}

fn validate_optional_display_text(
    field: &'static str,
    value: Option<&str>,
    maximum_chars: usize,
) -> Result<(), ContractValidationError> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.trim() != value
        || value.is_empty()
        || value.chars().count() > maximum_chars
        || value.chars().any(|character| character.is_control())
    {
        Err(ContractValidationError::new(
            field,
            "must be bounded, trimmed display text",
        ))
    } else {
        Ok(())
    }
}

fn validate_patch_text(
    field: &'static str,
    value: &str,
    allow_empty: bool,
) -> Result<(), ContractValidationError> {
    if (!allow_empty && value.is_empty())
        || value.len() > 262_144
        || value.chars().any(|character| character == '\0')
    {
        Err(ContractValidationError::new(
            field,
            "must be bounded text without null characters",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn document() -> ComponentContentDocument {
        ComponentContentDocument {
            title: Some("A draft".to_owned()),
            format_id: "application/vnd.yichen.rich-document+json;version=1".to_owned(),
            text: "hello".to_owned(),
            rich_document: Some(json!({"root": {"children": []}})),
        }
    }

    #[test]
    fn document_and_snapshot_are_bounded() {
        assert!(document().validate().is_ok());
        assert!(
            ComponentContentSnapshot {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                revision: 1,
                document: document(),
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn patch_rejects_empty_search_and_unbounded_text() {
        assert!(
            ComponentContentPatch::ReplaceText {
                search: String::new(),
                replacement: "x".to_owned(),
                replace_all: false,
            }
            .validate()
            .is_err()
        );
        assert!(
            ComponentContentPatch::AppendText {
                text: "x".repeat(262_145),
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn pending_patch_and_rejection_are_bound_to_the_current_snapshot() {
        let mut state = ComponentContentState {
            snapshot: Some(ComponentContentSnapshot {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                revision: 2,
                document: document(),
            }),
            pending_patches: vec![ComponentContentPatchEnvelope {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                patch_id: "patch-01".to_owned(),
                component_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                expected_revision: 2,
                patch: ComponentContentPatch::AppendText {
                    text: " world".to_owned(),
                },
            }],
        };
        assert!(state.validate().is_ok());
        state.pending_patches[0].expected_revision = 1;
        assert!(state.validate().is_err());
        assert!(
            ComponentContentPatchRejectRequest {
                contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
                component_id: "yichen.journal".to_owned(),
                instance_id: "instance-01".to_owned(),
                expected_revision: 2,
                patch_id: "patch-01".to_owned(),
                cause: "yichen.journal.content_patch_revision_mismatch".to_owned(),
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn patch_outcomes_are_bounded_and_semantically_closed() {
        let queued = ComponentContentPatchOutcome {
            contract_version: COMPONENT_CONTENT_CONTRACT_VERSION,
            component_id: "yichen.journal".to_owned(),
            instance_id: "instance-01".to_owned(),
            patch_id: "patch-01".to_owned(),
            status: ComponentContentPatchOutcomeStatus::Queued,
            expected_revision: 2,
            resulting_revision: None,
            cause: None,
        };
        assert!(queued.validate().is_ok());

        let mut applied = queued.clone();
        applied.status = ComponentContentPatchOutcomeStatus::Applied;
        applied.resulting_revision = Some(3);
        assert!(applied.validate().is_ok());
        applied.resulting_revision = Some(2);
        assert!(applied.validate().is_err());

        let mut rejected = queued;
        rejected.status = ComponentContentPatchOutcomeStatus::Rejected;
        rejected.resulting_revision = Some(2);
        rejected.cause = Some("yichen.journal.content_patch_unsupported_kind".to_owned());
        assert!(rejected.validate().is_ok());
        rejected.cause = Some("yichen.other.content_patch_unsupported_kind".to_owned());
        assert!(rejected.validate().is_err());
    }
}
