use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, FileReference, FileReferenceKind};

pub const FILE_READ_MAX_BYTES: u32 = 1_048_576;
pub const FILE_DIRECT_MAX_BYTES: u64 = 67_108_864;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileMetadata {
    pub reference_id: String,
    pub kind: FileReferenceKind,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub size_bytes: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub modified_at_unix_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileReadRequest {
    pub reference_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileReadChunk {
    pub reference_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub end_of_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileWriteRequest {
    pub target_reference_id: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileCopyRequest {
    pub source_reference_id: String,
    pub target_reference_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileMoveRequest {
    pub source_reference_id: String,
    pub target_reference_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum FilePreviewKind {
    Text,
    Image,
    MediaMetadata,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FilePreviewRequest {
    pub reference_id: String,
    pub max_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FilePreview {
    pub metadata: FileMetadata,
    pub kind: FilePreviewKind,
    pub text: Option<String>,
    pub bytes: Vec<u8>,
    pub media_type: Option<String>,
    pub truncated: bool,
}

impl FilePreview {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.metadata.validate()?;
        if self.bytes.len() > FILE_READ_MAX_BYTES as usize
            || self
                .media_type
                .as_ref()
                .is_some_and(|value| value.is_empty() || value.len() > 127)
        {
            return Err(ContractValidationError::new(
                "file_preview",
                "contains invalid bounded preview data",
            ));
        }
        let shape_valid = match self.kind {
            FilePreviewKind::Text => {
                self.text.is_some()
                    && self.bytes.is_empty()
                    && self.media_type.as_deref() == Some("text/plain")
            }
            FilePreviewKind::Image => {
                self.text.is_none()
                    && !self.bytes.is_empty()
                    && self
                        .media_type
                        .as_ref()
                        .is_some_and(|value| value.starts_with("image/"))
                    && !self.truncated
            }
            FilePreviewKind::MediaMetadata => {
                self.text.is_none() && self.bytes.is_empty() && self.media_type.is_some()
            }
            FilePreviewKind::Unsupported => {
                self.text.is_none() && self.bytes.is_empty() && self.media_type.is_none()
            }
        };
        if !shape_valid {
            return Err(ContractValidationError::new(
                "file_preview",
                "payload does not match the preview kind",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct FileOperationResult {
    pub target: FileReference,
    pub metadata: FileMetadata,
}

impl FileMetadata {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("reference_id", &self.reference_id)?;
        if self.modified_at_unix_ms == Some(0) {
            return Err(ContractValidationError::new(
                "modified_at_unix_ms",
                "must be positive when supplied",
            ));
        }
        Ok(())
    }
}

impl FileReadRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("reference_id", &self.reference_id)?;
        validate_max_bytes(self.max_bytes)
    }
}

impl FileWriteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("target_reference_id", &self.target_reference_id)?;
        if self.bytes.len() > FILE_READ_MAX_BYTES as usize {
            return Err(ContractValidationError::new(
                "bytes",
                "exceeds the direct write limit",
            ));
        }
        Ok(())
    }
}

impl FileCopyRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_pair(&self.source_reference_id, &self.target_reference_id)
    }
}

impl FileMoveRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_pair(&self.source_reference_id, &self.target_reference_id)
    }
}

impl FilePreviewRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("reference_id", &self.reference_id)?;
        validate_max_bytes(self.max_bytes)
    }
}

fn validate_max_bytes(max_bytes: u32) -> Result<(), ContractValidationError> {
    if max_bytes == 0 || max_bytes > FILE_READ_MAX_BYTES {
        Err(ContractValidationError::new(
            "max_bytes",
            "must be within the direct read limit",
        ))
    } else {
        Ok(())
    }
}

fn validate_pair(source: &str, target: &str) -> Result<(), ContractValidationError> {
    validate_identifier("source_reference_id", source)?;
    validate_identifier("target_reference_id", target)?;
    if source == target {
        return Err(ContractValidationError::new(
            "target_reference_id",
            "must differ from the source reference",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_file_requests_are_bounded_and_reference_only() {
        assert!(
            FileReadRequest {
                reference_id: "file-ref-01".to_owned(),
                offset: 0,
                max_bytes: FILE_READ_MAX_BYTES,
            }
            .validate()
            .is_ok()
        );
        assert!(
            FileReadRequest {
                reference_id: "file-ref-01".to_owned(),
                offset: 0,
                max_bytes: FILE_READ_MAX_BYTES + 1,
            }
            .validate()
            .is_err()
        );
    }
}
