use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, validation::validate_identifier};

/// Selects host-local member-attributed results; it grants no remote authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NativeMemberComponentProjectionSelector {
    pub workspace_id: String,
    pub member_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub object: Option<NativeMemberComponentProjectionObject>,
}

impl NativeMemberComponentProjectionSelector {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.workspace_id.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(ContractValidationError::new("workspace_id", "contains a control character"));
        }
        if !lower_hex(&self.member_id, 32) || self.member_id.bytes().all(|byte| byte == b'0') {
            return Err(ContractValidationError::new("member_id", "must be a nonzero member identifier"));
        }
        if let Some(object) = &self.object {
            object.validate()?;
        }
        Ok(())
    }
}

/// Original whole-content identities, not file paths or temporary-instance IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeMemberComponentProjectionObject {
    ReaderDocumentSha256 { sha256: String },
    VideoContentSha256 { sha256: String },
}

impl NativeMemberComponentProjectionObject {
    pub fn sha256(&self) -> &str {
        match self {
            Self::ReaderDocumentSha256 { sha256 } | Self::VideoContentSha256 { sha256 } => sha256,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if !lower_hex(self.sha256(), 64) {
            return Err(ContractValidationError::new("object.sha256", "must be a full lowercase SHA-256"));
        }
        Ok(())
    }

    pub fn validate_for_component(&self, component_id: &str) -> Result<(), ContractValidationError> {
        self.validate()?;
        let expected = match self {
            Self::ReaderDocumentSha256 { .. } => "yichen.reader",
            Self::VideoContentSha256 { .. } => "yichen.video_player",
        };
        if component_id != expected {
            return Err(ContractValidationError::new("object.kind", "does not match the original component"));
        }
        Ok(())
    }
}

fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value.bytes().all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_member_projection_selector_preserves_optional_object_and_rejects_actor_fields() {
        let selector = NativeMemberComponentProjectionSelector {
            workspace_id: "workspace-1".into(),
            member_id: "a".repeat(32),
            object: None,
        };
        selector.validate().unwrap();
        let mut value = serde_json::to_value(&selector).unwrap();
        assert!(value.get("object").is_none());
        assert_eq!(serde_json::from_value::<NativeMemberComponentProjectionSelector>(value.clone()).unwrap(), selector);
        value["host_person_id"] = serde_json::json!("b".repeat(64));
        assert!(serde_json::from_value::<NativeMemberComponentProjectionSelector>(value).is_err());
        for member in ["0".repeat(32), "A".repeat(32), "a".repeat(31)] {
            assert!(NativeMemberComponentProjectionSelector { member_id: member, ..selector.clone() }.validate().is_err());
        }
    }

    #[test]
    fn native_member_projection_object_requires_original_component_and_full_sha256() {
        let object = NativeMemberComponentProjectionObject::ReaderDocumentSha256 { sha256: "b".repeat(64) };
        object.validate_for_component("yichen.reader").unwrap();
        assert!(object.validate_for_component("yichen.video_player").is_err());
        let value = serde_json::to_value(&object).unwrap();
        assert_eq!(value["kind"], "reader_document_sha256");
        assert_eq!(serde_json::from_value::<NativeMemberComponentProjectionObject>(value).unwrap(), object);
        for sha256 in ["b".repeat(63), "B".repeat(64), "path/to/document".into()] {
            assert!(NativeMemberComponentProjectionObject::VideoContentSha256 { sha256 }.validate().is_err());
        }
    }
}
