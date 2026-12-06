//! Reference-only original-file sessions. Identity and workspace come from the host.
use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, FILE_DIRECT_MAX_BYTES, FILE_READ_MAX_BYTES};

pub const NOTEBOOK_SOURCE_MAX_BYTES: u64 = FILE_DIRECT_MAX_BYTES;
pub const NOTEBOOK_SOURCE_CHUNK_MAX_BYTES: u32 = FILE_READ_MAX_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NotebookSourceFailure {
    InvalidRequest,
    SourceChanged,
    PermissionDenied,
    ReferenceExpired,
    NotFound,
    LimitExceeded,
    UnsupportedPlatform,
    WriteProtectionUnavailable,
    IoUnavailable,
    OperationConflict,
    SessionClosed,
    IntegrityMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceBaseline {
    pub version_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceOpenRequest {
    pub read_reference_id: String,
    pub write_reference_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceOpenResult {
    pub session_id: String,
    pub display_name: String,
    pub baseline: NotebookSourceBaseline,
    pub save_supported: bool,
    pub save_unavailable_reason: Option<NotebookSourceFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceReadRequest {
    pub session_id: String,
    pub baseline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceReadResult {
    pub session_id: String,
    pub baseline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub end_of_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceSaveBeginRequest {
    pub session_id: String,
    pub operation_id: String,
    pub expected_baseline_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceSaveChunkRequest {
    pub session_id: String,
    pub operation_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceSaveCommitRequest {
    pub session_id: String,
    pub operation_id: String,
}

pub type NotebookSourceSaveStatusRequest = NotebookSourceSaveCommitRequest;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NotebookSourceSaveState {
    Staging,
    Committing,
    Saved,
    Failed,
    EffectUncertain,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceSaveReceipt {
    pub session_id: String,
    pub operation_id: String,
    pub state: NotebookSourceSaveState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub byte_length: u64,
    pub baseline: Option<NotebookSourceBaseline>,
    pub failure: Option<NotebookSourceFailure>,
    pub recovery_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceCloseRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct NotebookSourceCloseResult {
    pub session_id: String,
    pub closed: bool,
}

impl NotebookSourceBaseline {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("version_id", &self.version_id)?;
        validate_size(self.byte_length)?;
        validate_digest(&self.sha256)
    }
}
impl NotebookSourceOpenRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("read_reference_id", &self.read_reference_id)?;
        if let Some(reference) = &self.write_reference_id {
            validate_identifier("write_reference_id", reference)?;
        }
        Ok(())
    }
}
impl NotebookSourceReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("session_id", &self.session_id)?;
        validate_identifier("baseline_id", &self.baseline_id)?;
        if self.max_bytes == 0 || self.max_bytes > NOTEBOOK_SOURCE_CHUNK_MAX_BYTES {
            return Err(ContractValidationError::new(
                "max_bytes",
                "exceeds bounded source chunk",
            ));
        }
        validate_size(self.offset)
    }
}
impl NotebookSourceSaveBeginRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_operation(&self.session_id, &self.operation_id)?;
        validate_identifier("expected_baseline_id", &self.expected_baseline_id)?;
        validate_size(self.byte_length)?;
        validate_digest(&self.sha256)
    }
}
impl NotebookSourceSaveChunkRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_operation(&self.session_id, &self.operation_id)?;
        if self.bytes.is_empty()
            || self.bytes.len() > NOTEBOOK_SOURCE_CHUNK_MAX_BYTES as usize
            || self
                .offset
                .checked_add(self.bytes.len() as u64)
                .is_none_or(|end| end > NOTEBOOK_SOURCE_MAX_BYTES)
        {
            return Err(ContractValidationError::new(
                "bytes",
                "exceeds bounded source chunk",
            ));
        }
        Ok(())
    }
}
impl NotebookSourceSaveCommitRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_operation(&self.session_id, &self.operation_id)
    }
}
impl NotebookSourceCloseRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("session_id", &self.session_id)
    }
}
fn validate_operation(session: &str, operation: &str) -> Result<(), ContractValidationError> {
    validate_identifier("session_id", session)?;
    validate_identifier("operation_id", operation)
}
fn validate_size(size: u64) -> Result<(), ContractValidationError> {
    if size > NOTEBOOK_SOURCE_MAX_BYTES {
        return Err(ContractValidationError::new(
            "byte_length",
            "exceeds managed source limit",
        ));
    }
    Ok(())
}
fn validate_digest(digest: &str) -> Result<(), ContractValidationError> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(ContractValidationError::new(
            "sha256",
            "must be lowercase SHA-256",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_total_and_chunk_limits_are_independent_and_paths_are_not_requests() {
        let request = NotebookSourceSaveBeginRequest {
            session_id: "source-session".into(),
            operation_id: "save-operation".into(),
            expected_baseline_id: "source-version".into(),
            byte_length: NOTEBOOK_SOURCE_MAX_BYTES,
            sha256: "a".repeat(64),
        };
        assert!(request.validate().is_ok());
        assert!(
            NotebookSourceSaveBeginRequest {
                byte_length: NOTEBOOK_SOURCE_MAX_BYTES + 1,
                ..request
            }
            .validate()
            .is_err()
        );
        assert!(
            serde_json::from_value::<NotebookSourceOpenRequest>(serde_json::json!({
                "read_reference_id": "file-ref", "write_reference_id": null, "path": "secret"
            }))
            .is_err()
        );
        assert!(
            NotebookSourceSaveChunkRequest {
                session_id: "source-session".into(),
                operation_id: "save-operation".into(),
                offset: 0,
                bytes: vec![0; NOTEBOOK_SOURCE_CHUNK_MAX_BYTES as usize + 1],
            }
            .validate()
            .is_err()
        );
    }
}
