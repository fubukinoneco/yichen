use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{ContractValidationError, validation::validate_namespace};

pub const UNKNOWN_ERROR_MESSAGE_KEY: &str = "error.system.unknown";
const MAX_SAFE_PARAMETERS: usize = 16;
const MAX_SAFE_VALUE_STRING_BYTES: usize = 256;
const MAX_FIELD_ERRORS: usize = 16;
const MAX_SUGGESTED_ACTIONS: usize = 8;
const FORBIDDEN_SAFE_PARAMETER_KEYS: &[&str] = &[
    "absolute_path",
    "body",
    "content",
    "draft",
    "file_path",
    "passphrase",
    "password",
    "private_key",
    "raw",
    "secret",
    "text",
    "token",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    Validation,
    Authentication,
    Authorization,
    NotFound,
    Conflict,
    RateLimited,
    TemporarilyUnavailable,
    DependencyUnavailable,
    Integrity,
    Internal,
}

impl ErrorCategory {
    pub const fn permits(self, retryability: Retryability) -> bool {
        match retryability {
            Retryability::Never | Retryability::Manual => true,
            Retryability::Automatic => matches!(
                self,
                Self::RateLimited | Self::TemporarilyUnavailable | Self::DependencyUnavailable
            ),
            Retryability::AfterCondition => matches!(
                self,
                Self::Authentication
                    | Self::Conflict
                    | Self::RateLimited
                    | Self::TemporarilyUnavailable
                    | Self::DependencyUnavailable
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum Retryability {
    Never,
    Manual,
    Automatic,
    AfterCondition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ErrorSeverity {
    Info,
    Warning,
    Error,
    Fatal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(untagged)]
pub enum SafeValue {
    String(String),
    Integer(#[cfg_attr(feature = "typescript", ts(type = "number"))] i64),
    Boolean(bool),
}

impl SafeValue {
    fn validate(&self) -> Result<(), ContractValidationError> {
        if let Self::String(value) = self {
            if value.len() > MAX_SAFE_VALUE_STRING_BYTES {
                return Err(ContractValidationError::new(
                    "safe_value",
                    "string exceeds the public error summary limit",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct FieldError {
    pub path: String,
    pub code: String,
    pub message_key: String,
}

impl FieldError {
    pub fn new(
        path: impl Into<String>,
        code: impl Into<String>,
        message_key: impl Into<String>,
    ) -> Result<Self, ContractValidationError> {
        let path = path.into();
        let code = code.into();
        let message_key = message_key.into();
        let field_error = Self {
            path,
            code,
            message_key,
        };
        field_error.validate()?;
        Ok(field_error)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.path.is_empty() {
            return Err(ContractValidationError::new("path", "must not be empty"));
        }
        validate_namespace("field_error.code", &self.code)?;
        validate_namespace("field_error.message_key", &self.message_key)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct ErrorEnvelope {
    pub code: String,
    pub category: ErrorCategory,
    pub message_key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub safe_params: BTreeMap<String, SafeValue>,
    pub retryability: Retryability,
    pub severity: ErrorSeverity,
    pub trace_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_errors: Vec<FieldError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub current_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conflict_summary: BTreeMap<String, SafeValue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause_code: Option<String>,
}

impl ErrorEnvelope {
    pub fn new(
        code: impl Into<String>,
        category: ErrorCategory,
        message_key: impl Into<String>,
        retryability: Retryability,
        severity: ErrorSeverity,
        trace_id: impl Into<String>,
    ) -> Result<Self, ContractValidationError> {
        let code = code.into();
        let message_key = message_key.into();
        let trace_id = trace_id.into();
        let envelope = Self {
            code,
            category,
            message_key,
            safe_params: BTreeMap::new(),
            retryability,
            severity,
            trace_id,
            field_errors: Vec::new(),
            current_revision: None,
            conflict_summary: BTreeMap::new(),
            suggested_actions: Vec::new(),
            cause_code: None,
        };
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_namespace("error.code", &self.code)?;
        validate_namespace("error.message_key", &self.message_key)?;
        if self.message_key != format!("error.{}", self.code) {
            return Err(ContractValidationError::new(
                "error.message_key",
                "must equal error.<code>",
            ));
        }
        crate::trace::validate_trace_id(&self.trace_id)?;
        if !self.category.permits(self.retryability) {
            return Err(ContractValidationError::new(
                "retryability",
                "is not allowed for this error category",
            ));
        }
        validate_safe_summary("safe_params", &self.safe_params)?;
        if !self.field_errors.is_empty() && self.category != ErrorCategory::Validation {
            return Err(ContractValidationError::new(
                "field_errors",
                "are only allowed for validation errors",
            ));
        }
        if (self.current_revision.is_some() || !self.conflict_summary.is_empty())
            && self.category != ErrorCategory::Conflict
        {
            return Err(ContractValidationError::new(
                "conflict",
                "revision fields are only allowed for conflict errors",
            ));
        }
        validate_safe_summary("conflict_summary", &self.conflict_summary)?;
        if self.field_errors.len() > MAX_FIELD_ERRORS {
            return Err(ContractValidationError::new(
                "field_errors",
                "contains too many entries",
            ));
        }
        for field_error in &self.field_errors {
            field_error.validate()?;
        }
        if self.suggested_actions.len() > MAX_SUGGESTED_ACTIONS {
            return Err(ContractValidationError::new(
                "suggested_actions",
                "contains too many entries",
            ));
        }
        for action in &self.suggested_actions {
            validate_namespace("suggested_action", action)?;
        }
        if let Some(cause_code) = &self.cause_code {
            crate::validation::validate_identifier("cause_code", cause_code)?;
        }
        Ok(())
    }
}

fn validate_safe_summary(
    field: &'static str,
    values: &BTreeMap<String, SafeValue>,
) -> Result<(), ContractValidationError> {
    if values.len() > MAX_SAFE_PARAMETERS {
        return Err(ContractValidationError::new(
            field,
            "contains too many entries",
        ));
    }
    for (key, value) in values {
        validate_safe_parameter_key(field, key)?;
        value.validate()?;
    }
    Ok(())
}

fn validate_safe_parameter_key(
    field: &'static str,
    key: &str,
) -> Result<(), ContractValidationError> {
    if key.is_empty()
        || key.len() > 64
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(ContractValidationError::new(
            field,
            "contains an invalid public summary key",
        ));
    }
    if FORBIDDEN_SAFE_PARAMETER_KEYS.contains(&key) {
        return Err(ContractValidationError::new(
            field,
            "contains a protected content key",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        ErrorCategory, ErrorEnvelope, ErrorSeverity, FieldError, MAX_SAFE_VALUE_STRING_BYTES,
        Retryability, SafeValue,
    };

    const TRACE_ID_1: &str = "0123456789abcdef0123456789abcdef";
    const TRACE_ID_2: &str = "fedcba9876543210fedcba9876543210";

    #[test]
    fn numeric_or_unscoped_error_codes_are_rejected() {
        assert!(
            ErrorEnvelope::new(
                "E10001",
                ErrorCategory::Internal,
                "error.internal",
                Retryability::Never,
                ErrorSeverity::Error,
                TRACE_ID_1,
            )
            .is_err()
        );
    }

    #[test]
    fn message_key_must_be_derived_from_stable_code() {
        let error = ErrorEnvelope::new(
            "workspace.session_expired",
            ErrorCategory::Authentication,
            "error.session.expired",
            Retryability::Manual,
            ErrorSeverity::Warning,
            TRACE_ID_1,
        );
        assert!(error.is_err());
    }

    #[test]
    fn automatic_retry_is_limited_to_transient_categories() {
        let rejected = ErrorEnvelope::new(
            "identity.invalid_password",
            ErrorCategory::Authentication,
            "error.identity.invalid_password",
            Retryability::Automatic,
            ErrorSeverity::Warning,
            TRACE_ID_1,
        );
        assert!(rejected.is_err());

        let accepted = ErrorEnvelope::new(
            "workspace.temporarily_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            "error.workspace.temporarily_unavailable",
            Retryability::Automatic,
            ErrorSeverity::Warning,
            TRACE_ID_2,
        );
        assert!(accepted.is_ok());
    }

    #[test]
    fn category_specific_fields_cannot_leak_into_other_errors() {
        let mut error = ErrorEnvelope::new(
            "workspace.access_denied",
            ErrorCategory::Authorization,
            "error.workspace.access_denied",
            Retryability::Never,
            ErrorSeverity::Warning,
            TRACE_ID_1,
        )
        .expect("base authorization error");
        error.field_errors.push(
            FieldError::new(
                "display_name",
                "validation.too_long",
                "error.validation.too_long",
            )
            .expect("valid field error"),
        );
        error
            .conflict_summary
            .insert("current_state".into(), SafeValue::String("active".into()));
        assert!(error.validate().is_err());
    }

    #[test]
    fn public_error_summaries_are_bounded_and_content_free() {
        let mut error = ErrorEnvelope::new(
            "workspace.temporarily_unavailable",
            ErrorCategory::TemporarilyUnavailable,
            "error.workspace.temporarily_unavailable",
            Retryability::Automatic,
            ErrorSeverity::Error,
            TRACE_ID_1,
        )
        .expect("valid temporary error");
        error
            .safe_params
            .insert("body".into(), SafeValue::String("private".into()));
        assert!(error.validate().is_err());

        error.safe_params.clear();
        error.safe_params.insert(
            "summary".into(),
            SafeValue::String("x".repeat(MAX_SAFE_VALUE_STRING_BYTES + 1)),
        );
        assert!(error.validate().is_err());
    }
}
