use std::fmt;

/// Stable rejection classes for the Stage 1 direct-write state machine.
///
/// These errors deliberately describe a rejected transition rather than a
/// storage implementation failure. The storage adapter can map its own
/// transport/database failures before or after calling this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage1DirectErrorKind {
    InvalidSession,
    InvalidBinding,
    InvalidPolicy,
    InvalidWorkflow,
    InvalidTransition,
    MissingAgentFinalize,
    MissingWorkbenchSuccess,
    TargetNotReady,
    TargetMismatch,
    StageMismatch,
    SessionMismatch,
    OwnerMismatch,
    GenerationMismatch,
    SourceFenceMismatch,
    RevisionConflict,
    Paused,
    Cancelled,
    Terminal,
    UnauthorizedToolContext,
    DuplicateActiveBinding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1DirectError {
    kind: Stage1DirectErrorKind,
    field_path: Option<String>,
}

impl Stage1DirectError {
    #[must_use]
    pub const fn new(kind: Stage1DirectErrorKind) -> Self {
        Self {
            kind,
            field_path: None,
        }
    }

    #[must_use]
    pub fn at(kind: Stage1DirectErrorKind, field_path: impl Into<String>) -> Self {
        Self {
            kind,
            field_path: Some(field_path.into()),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Stage1DirectErrorKind {
        self.kind
    }

    #[must_use]
    pub fn field_path(&self) -> Option<&str> {
        self.field_path.as_deref()
    }
}

impl fmt::Display for Stage1DirectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "stage1 direct-write error: {:?}", self.kind)
    }
}

impl std::error::Error for Stage1DirectError {}

pub(crate) fn error(kind: Stage1DirectErrorKind) -> Stage1DirectError {
    Stage1DirectError::new(kind)
}

pub(crate) fn error_at(
    kind: Stage1DirectErrorKind,
    field_path: impl Into<String>,
) -> Stage1DirectError {
    Stage1DirectError::at(kind, field_path)
}
