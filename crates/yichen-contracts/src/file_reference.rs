use serde::{Deserialize, Serialize};

use crate::ContractValidationError;
use crate::validation::validate_identifier;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FileReferenceKind {
    File,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FileReferenceRootKind {
    Workspace,
    TransferStaging,
    ModuleStaging,
    UserSelection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FileReferenceCapability {
    Read,
    Enumerate,
    Create,
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileReference {
    pub reference_id: String,
    pub display_name: String,
    pub kind: FileReferenceKind,
    pub root_kind: FileReferenceRootKind,
    pub capabilities: Vec<FileReferenceCapability>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub expires_at_unix_ms: Option<u64>,
}

impl FileReference {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("reference_id", &self.reference_id)?;
        if self.display_name.trim().is_empty()
            || self.display_name.len() > 255
            || self.display_name.contains('\0')
        {
            return Err(ContractValidationError::new(
                "display_name",
                "must contain bounded non-blank text",
            ));
        }
        if self.capabilities.is_empty()
            || self.capabilities.windows(2).any(|pair| pair[0] >= pair[1])
            || self.expires_at_unix_ms == Some(0)
        {
            return Err(ContractValidationError::new(
                "file_reference",
                "must contain sorted unique capabilities and a valid lifetime",
            ));
        }
        if self.kind == FileReferenceKind::File
            && self
                .capabilities
                .contains(&FileReferenceCapability::Enumerate)
        {
            return Err(ContractValidationError::new(
                "capabilities",
                "file references cannot enumerate children",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_reference_has_no_path_or_scope_fields() {
        let reference = FileReference {
            reference_id: "file-ref-01".to_owned(),
            display_name: "notes.txt".to_owned(),
            kind: FileReferenceKind::File,
            root_kind: FileReferenceRootKind::UserSelection,
            capabilities: vec![FileReferenceCapability::Read],
            expires_at_unix_ms: Some(2_000),
        };
        assert!(reference.validate().is_ok());
        let value = serde_json::to_value(reference).expect("serialize");
        assert!(value.get("path").is_none());
        assert!(value.get("relative_path").is_none());
        assert!(value.get("person_id").is_none());
        assert!(value.get("workspace_id").is_none());
    }
}
