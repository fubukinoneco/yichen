use std::error::Error;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2DomainErrorKind {
    Validation,
    NotFound,
    Conflict,
    Forbidden,
    Expired,
    InvalidState,
    Storage,
    StorageIntegrity,
    Gateway,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2DomainError {
    kind: Stage2DomainErrorKind,
    message: String,
}

impl Stage2DomainError {
    #[must_use]
    pub fn new(kind: Stage2DomainErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Stage2DomainErrorKind {
        self.kind
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    pub(crate) fn validation(message: impl Into<String>) -> Self {
        Self::new(Stage2DomainErrorKind::Validation, message)
    }

    pub(crate) fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(Stage2DomainErrorKind::InvalidState, message)
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(Stage2DomainErrorKind::Conflict, message)
    }

    pub(crate) fn forbidden(message: impl Into<String>) -> Self {
        Self::new(Stage2DomainErrorKind::Forbidden, message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(Stage2DomainErrorKind::NotFound, message)
    }
}

impl fmt::Display for Stage2DomainError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Stage 2 resource-index error: {}", self.message)
    }
}

impl Error for Stage2DomainError {}
