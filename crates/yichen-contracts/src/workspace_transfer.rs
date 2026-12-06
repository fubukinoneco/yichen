use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, TransferCommitReceipt, TransferManagementRequest,
    TransferTaskStatus, UnifiedTransferIdentity, validate_transfer_sha256};
use crate::validation::validate_identifier;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferQueueRequest {
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub after_sequence: u64,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferTaskRequest {
    pub workspace_id: String,
    pub identity: UnifiedTransferIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferCancelDownloadRequest {
    pub workspace_id: String,
    pub identity: UnifiedTransferIdentity,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferUploadRequest {
    pub workspace_id: String,
    pub picker_item_ref: String,
    pub parent_ref: String,
    pub name: String,
    pub operation_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceTransferDownloadDestinationChoice {
    CreateNew,
    OverwriteExisting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferDownloadRequest {
    pub workspace_id: String,
    pub entry_ref: String,
    pub expected_revision: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_total_bytes: u64,
    pub destination_item_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(optional))]
    pub destination_choice: Option<WorkspaceTransferDownloadDestinationChoice>,
    pub name: String,
    pub operation_id: String,
}

/// Renderer projection only: task bindings/session/ticket/proof and physical references
/// never leave the trusted native transfer owner through these commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferQueuePage {
    pub workspace_id: String,
    pub tasks: Vec<TransferTaskStatus>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub next_sequence: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferReceipt {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTransferTaskView {
    pub workspace_id: String,
    pub task: TransferTaskStatus,
    pub receipt: Option<WorkspaceTransferReceipt>,
}

impl WorkspaceTransferQueueRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        TransferManagementRequest::Queue { after_sequence: self.after_sequence, limit: self.limit }.validate()
    }
}
impl WorkspaceTransferTaskRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identity(&self.workspace_id, &self.identity)
    }
}
impl WorkspaceTransferCancelDownloadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identity(&self.workspace_id, &self.identity)?;
        TransferManagementRequest::Cancel { identity: self.identity.clone(), expected_revision: self.expected_revision }.validate()
    }
}
impl WorkspaceTransferUploadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("picker_item_ref", &self.picker_item_ref)?;
        validate_identifier("operation_id", &self.operation_id)?;
        opaque("parent_ref", &self.parent_ref)?;
        file_name(&self.name)
    }
}
impl WorkspaceTransferDownloadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("destination_item_ref", &self.destination_item_ref)?;
        validate_identifier("expected_revision", &self.expected_revision)?;
        validate_identifier("operation_id", &self.operation_id)?;
        opaque("entry_ref", &self.entry_ref)?;
        file_name(&self.name)?;
        if self.expected_total_bytes > 64 * 1024 * 1024 * 1024 {
            return Err(ContractValidationError::new("expected_total_bytes", "exceeds the file transfer limit"));
        }
        Ok(())
    }
}
impl WorkspaceTransferReceipt {
    pub fn from_native(receipt: &TransferCommitReceipt) -> Result<Self, ContractValidationError> {
        receipt.validate()?;
        Ok(Self { size_bytes: receipt.size_bytes, sha256: receipt.sha256.clone() })
    }
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_transfer_sha256(&self.sha256)
    }
}
fn validate_identity(workspace_id: &str, identity: &UnifiedTransferIdentity) -> Result<(), ContractValidationError> {
    validate_identifier("workspace_id", workspace_id)?;
    identity.validate()?;
    if identity.source_id != workspace_id {
        return Err(ContractValidationError::new("identity", "does not belong to the selected source"));
    }
    Ok(())
}
fn opaque(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ContractValidationError::new(field, "is not an opaque file reference"));
    }
    Ok(())
}
fn file_name(value: &str) -> Result<(), ContractValidationError> {
    if value.is_empty() || value.len() > 1024 || matches!(value, "." | "..")
        || value.chars().any(|character| character.is_control() || character == '/' || character == '\\')
    {
        return Err(ContractValidationError::new("name", "is not a single file name"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_destination_choice_is_explicit_and_omitted_default_preserves_original_input() {
        let original = r#"{"workspace_id":"source","entry_ref":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","expected_revision":"revision","expected_total_bytes":7,"destination_item_ref":"selected","name":"file.bin","operation_id":"operation"}"#;
        let mut request: WorkspaceTransferDownloadRequest = serde_json::from_str(original).unwrap();
        request.validate().unwrap();
        assert_eq!(request.destination_choice, None);
        assert_eq!(serde_json::to_string(&request).unwrap(), original);

        for (choice, encoded) in [
            (WorkspaceTransferDownloadDestinationChoice::CreateNew, "create_new"),
            (WorkspaceTransferDownloadDestinationChoice::OverwriteExisting, "overwrite_existing"),
        ] {
            request.destination_choice = Some(choice);
            request.validate().unwrap();
            let value = serde_json::to_value(&request).unwrap();
            assert_eq!(value["destination_choice"], encoded);
            assert_eq!(serde_json::from_value::<WorkspaceTransferDownloadRequest>(value).unwrap(), request);
        }
        let mut forged = serde_json::to_value(&request).unwrap();
        forged["destination_choice"] = "replace_current_name".into();
        assert!(serde_json::from_value::<WorkspaceTransferDownloadRequest>(forged).is_err());
        let mut forged = serde_json::to_value(&request).unwrap();
        forged["target_path"] = r"I:\private\file.bin".into();
        assert!(serde_json::from_value::<WorkspaceTransferDownloadRequest>(forged).is_err());
    }

    #[test]
    fn native_file_commands_are_finite_source_bound_and_never_accept_paths_or_tickets() {
        let request = WorkspaceTransferUploadRequest { workspace_id: "source".into(), picker_item_ref: "picked-file".into(),
            parent_ref: "a".repeat(64), name: "file.bin".into(), operation_id: "b".repeat(32) };
        request.validate().unwrap();
        let mut forged = serde_json::to_value(&request).unwrap();
        forged["path"] = serde_json::json!("C:\\private.bin");
        assert!(serde_json::from_value::<WorkspaceTransferUploadRequest>(forged).is_err());
        let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "other".into(),
            transfer_id: "task".into(), idempotency_key: "operation".into() };
        assert!(WorkspaceTransferTaskRequest { workspace_id: "source".into(), identity }.validate().is_err());
        let mut invalid = request;
        invalid.name = "../file.bin".into();
        assert!(invalid.validate().is_err());
    }
}
