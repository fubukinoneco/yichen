use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XingshiFormalErrorKind {
    InvalidRequest,
    NotFound,
    Conflict,
    InvalidTransition,
    StorageUnavailable,
    StorageIntegrity,
    CognitionQueryUnavailable,
    SidecarUnavailable,
    BackupUnavailable,
    BackupIntegrity,
}

pub struct XingshiFormalError {
    kind: XingshiFormalErrorKind,
    diagnostic_code: &'static str,
    diagnostic_stage: Option<&'static str>,
}

impl XingshiFormalError {
    pub(crate) const fn new(kind: XingshiFormalErrorKind) -> Self {
        Self {
            kind,
            diagnostic_code: default_diagnostic_code(kind),
            diagnostic_stage: None,
        }
    }

    pub(crate) const fn with_diagnostic_code(
        kind: XingshiFormalErrorKind,
        diagnostic_code: &'static str,
    ) -> Self {
        Self {
            kind,
            diagnostic_code,
            diagnostic_stage: None,
        }
    }

    pub(crate) const fn at_diagnostic_stage(mut self, diagnostic_stage: &'static str) -> Self {
        if self.diagnostic_stage.is_none() {
            self.diagnostic_stage = Some(diagnostic_stage);
        }
        self
    }

    #[must_use]
    pub const fn kind(&self) -> XingshiFormalErrorKind {
        self.kind
    }

    /// Stable, non-sensitive failure category for internal health and recovery
    /// diagnostics. It deliberately never contains SQL, credentials, or server
    /// error text.
    #[must_use]
    pub const fn diagnostic_code(&self) -> &'static str {
        self.diagnostic_code
    }

    /// Optional non-sensitive operation stage for diagnostics. This is kept
    /// separate from `diagnostic_code` so existing business-code consumers do
    /// not need to parse or special-case stage suffixes.
    #[must_use]
    pub const fn diagnostic_stage(&self) -> Option<&'static str> {
        self.diagnostic_stage
    }
}

impl fmt::Debug for XingshiFormalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("XingshiFormalError")
            .field("kind", &self.kind)
            .field("diagnostic_code", &self.diagnostic_code)
            .field("diagnostic_stage", &self.diagnostic_stage)
            .finish()
    }
}

impl fmt::Display for XingshiFormalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen Xingshi formal runtime operation failed: {:?} ({})",
            self.kind, self.diagnostic_code
        )
    }
}

impl std::error::Error for XingshiFormalError {}

const fn default_diagnostic_code(kind: XingshiFormalErrorKind) -> &'static str {
    match kind {
        XingshiFormalErrorKind::InvalidRequest => "xingshi.formal.invalid_request",
        XingshiFormalErrorKind::NotFound => "xingshi.formal.not_found",
        XingshiFormalErrorKind::Conflict => "xingshi.formal.conflict",
        XingshiFormalErrorKind::InvalidTransition => "xingshi.formal.invalid_transition",
        XingshiFormalErrorKind::StorageUnavailable => "xingshi.formal.storage_unavailable",
        XingshiFormalErrorKind::StorageIntegrity => "xingshi.formal.storage_integrity",
        XingshiFormalErrorKind::CognitionQueryUnavailable => {
            "xingshi.formal.cognition_query_unavailable"
        }
        XingshiFormalErrorKind::SidecarUnavailable => "xingshi.formal.sidecar_unavailable",
        XingshiFormalErrorKind::BackupUnavailable => "xingshi.formal.backup_unavailable",
        XingshiFormalErrorKind::BackupIntegrity => "xingshi.formal.backup_integrity",
    }
}

#[cfg(test)]
mod tests {
    use super::{XingshiFormalError, XingshiFormalErrorKind};

    #[test]
    fn diagnostic_code_is_stable_and_does_not_embed_backend_detail() {
        let error = XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::StorageUnavailable,
            "xingshi.formal.storage_connection_closed",
        );

        assert_eq!(error.kind(), XingshiFormalErrorKind::StorageUnavailable);
        assert_eq!(
            error.diagnostic_code(),
            "xingshi.formal.storage_connection_closed"
        );
        assert_eq!(error.diagnostic_stage(), None);
        assert!(!error.to_string().contains("SELECT"));
    }

    #[test]
    fn diagnostic_stage_does_not_change_the_business_code_or_kind() {
        let error = XingshiFormalError::new(XingshiFormalErrorKind::BackupIntegrity)
            .at_diagnostic_stage("restore.target_schema_fingerprint");

        assert_eq!(error.kind(), XingshiFormalErrorKind::BackupIntegrity);
        assert_eq!(error.diagnostic_code(), "xingshi.formal.backup_integrity");
        assert_eq!(
            error.diagnostic_stage(),
            Some("restore.target_schema_fingerprint")
        );
        assert!(!error.to_string().contains("target_schema_fingerprint"));
    }

    #[test]
    fn innermost_diagnostic_stage_is_preserved() {
        let error = XingshiFormalError::new(XingshiFormalErrorKind::BackupIntegrity)
            .at_diagnostic_stage("restore.baseline_table")
            .at_diagnostic_stage("restore.outer");

        assert_eq!(error.diagnostic_stage(), Some("restore.baseline_table"));
    }
}
