use serde::{Deserialize, Serialize};

use crate::ContractValidationError;

pub const TRACE_ID_HEX_LENGTH: usize = 32;
pub const SPAN_ID_HEX_LENGTH: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct TraceContext {
    pub trace_id: String,
    pub span_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
}

impl TraceContext {
    pub fn root(
        trace_id: impl Into<String>,
        span_id: impl Into<String>,
    ) -> Result<Self, ContractValidationError> {
        Self::new(trace_id, span_id, None)
    }

    pub fn child(&self, span_id: impl Into<String>) -> Result<Self, ContractValidationError> {
        self.validate()?;
        Self::new(self.trace_id.clone(), span_id, Some(self.span_id.clone()))
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_hex_id("trace_id", &self.trace_id, TRACE_ID_HEX_LENGTH)?;
        validate_hex_id("span_id", &self.span_id, SPAN_ID_HEX_LENGTH)?;
        if let Some(parent_span_id) = &self.parent_span_id {
            validate_hex_id("parent_span_id", parent_span_id, SPAN_ID_HEX_LENGTH)?;
        }
        Ok(())
    }

    pub fn safe_log_fields(&self) -> Result<SafeTraceFields<'_>, ContractValidationError> {
        self.validate()?;
        Ok(SafeTraceFields {
            trace_id: &self.trace_id,
            span_id: &self.span_id,
            parent_span_id: self.parent_span_id.as_deref(),
        })
    }

    fn new(
        trace_id: impl Into<String>,
        span_id: impl Into<String>,
        parent_span_id: Option<String>,
    ) -> Result<Self, ContractValidationError> {
        let context = Self {
            trace_id: trace_id.into(),
            span_id: span_id.into(),
            parent_span_id,
        };
        context.validate()?;
        Ok(context)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SafeTraceFields<'a> {
    pub trace_id: &'a str,
    pub span_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<&'a str>,
}

pub(crate) fn validate_trace_id(value: &str) -> Result<(), ContractValidationError> {
    validate_hex_id("trace_id", value, TRACE_ID_HEX_LENGTH)
}

fn validate_hex_id(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length {
        return Err(ContractValidationError::new(
            field,
            "has an invalid hexadecimal length",
        ));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(ContractValidationError::new(
            field,
            "must contain lowercase hexadecimal characters",
        ));
    }
    if value.bytes().all(|byte| byte == b'0') {
        return Err(ContractValidationError::new(field, "must not be all zero"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::TraceContext;

    const TRACE_ID: &str = "0123456789abcdef0123456789abcdef";
    const ROOT_SPAN_ID: &str = "0123456789abcdef";
    const CHILD_SPAN_ID: &str = "fedcba9876543210";

    #[test]
    fn child_span_preserves_trace_and_records_parent() {
        let root = TraceContext::root(TRACE_ID, ROOT_SPAN_ID).expect("valid root trace");
        let child = root.child(CHILD_SPAN_ID).expect("valid child trace");

        assert_eq!(child.trace_id, TRACE_ID);
        assert_eq!(child.span_id, CHILD_SPAN_ID);
        assert_eq!(child.parent_span_id.as_deref(), Some(ROOT_SPAN_ID));
    }

    #[test]
    fn trace_fields_reject_text_and_zero_identifiers() {
        assert!(TraceContext::root("private journal text", ROOT_SPAN_ID).is_err());
        assert!(TraceContext::root("00000000000000000000000000000000", ROOT_SPAN_ID).is_err());
        assert!(TraceContext::root(TRACE_ID, "ABCDEF0123456789").is_err());
    }

    #[test]
    fn safe_log_projection_has_no_payload_slot() {
        let trace = TraceContext::root(TRACE_ID, ROOT_SPAN_ID).expect("valid trace");
        assert_eq!(
            serde_json::to_value(trace.safe_log_fields().expect("safe fields"))
                .expect("serialize safe fields"),
            serde_json::json!({
                "trace_id": TRACE_ID,
                "span_id": ROOT_SPAN_ID
            })
        );
    }
}
