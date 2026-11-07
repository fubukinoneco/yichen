use std::error::Error;
use std::fmt;

use yichen_contracts::{
    RESOURCE_STAGE3_SOURCE_EMPTY_CODE, RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE,
    RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE, RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3DomainErrorKind {
    Validation,
    UnsupportedFileType,
    SourceEmpty,
    UnsupportedEncoding,
    SourceTooLarge,
    InvalidState,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3DomainError {
    kind: Stage3DomainErrorKind,
    code: &'static str,
    message: String,
}

impl Stage3DomainError {
    #[must_use]
    pub fn new(
        kind: Stage3DomainErrorKind,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Stage3DomainErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn validation(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::Validation,
            "resource.stage3.validation_failed",
            message,
        )
    }

    pub(crate) fn unsupported_file_type(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::UnsupportedFileType,
            RESOURCE_STAGE3_UNSUPPORTED_FILE_TYPE_CODE,
            message,
        )
    }

    pub(crate) fn source_empty(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::SourceEmpty,
            RESOURCE_STAGE3_SOURCE_EMPTY_CODE,
            message,
        )
    }

    pub(crate) fn unsupported_encoding(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::UnsupportedEncoding,
            RESOURCE_STAGE3_SOURCE_ENCODING_UNSUPPORTED_CODE,
            message,
        )
    }

    pub(crate) fn source_too_large(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::SourceTooLarge,
            RESOURCE_STAGE3_SOURCE_TOO_LARGE_CODE,
            message,
        )
    }

    pub(crate) fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::InvalidState,
            "resource.stage3.invalid_state",
            message,
        )
    }

    pub(crate) fn integrity(message: impl Into<String>) -> Self {
        Self::new(
            Stage3DomainErrorKind::Integrity,
            "resource.stage3.integrity_failed",
            message,
        )
    }
}

impl fmt::Display for Stage3DomainError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Stage 3 resource-index error [{}]: {}",
            self.code, self.message
        )
    }
}

impl Error for Stage3DomainError {}
