use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::validation::{validate_identifier, validate_namespace};
use crate::{ContractValidationError, TraceContext};

pub const SIDECAR_PROTOCOL_VERSION: u16 = 3;
pub const SIDECAR_SESSION_TOKEN_HEX_LENGTH: usize = 64;
pub const SIDECAR_MAX_FRAME_BYTES: usize = 4_194_304;
pub const SIDECAR_MAX_REQUEST_BYTES: usize = 2_097_152;
pub const SIDECAR_MAX_RESULT_BYTES: usize = 4_194_304;
pub const SIDECAR_MAX_HOST_PAYLOAD_BYTES: usize = 2_097_152;
pub const SIDECAR_MAX_IN_FLIGHT: u16 = 4;
pub const SIDECAR_MAX_RETRY_AFTER_MS: u64 = 3_600_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarHello {
    pub protocol_version: u16,
    pub session_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarHelloAccepted {
    pub protocol_version: u16,
    pub max_frame_bytes: u32,
    pub max_request_bytes: u32,
    pub max_result_bytes: u32,
    pub max_in_flight: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarRequest {
    pub protocol_version: u16,
    pub request_id: String,
    pub operation: String,
    pub trace: TraceContext,
    pub payload: Value,
    pub max_output_bytes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarCancel {
    pub protocol_version: u16,
    pub request_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarShutdown {
    pub protocol_version: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarHostRequest {
    pub protocol_version: u16,
    pub parent_request_id: String,
    pub gateway_request_id: String,
    pub operation: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarHostResult {
    pub protocol_version: u16,
    pub gateway_request_id: String,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarHostFailure {
    pub protocol_version: u16,
    pub gateway_request_id: String,
    pub code: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidecarStreamEventKind {
    Status,
    Delta,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarStreamEvent {
    pub protocol_version: u16,
    pub request_id: String,
    pub sequence: u32,
    pub event: SidecarStreamEventKind,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarResult {
    pub protocol_version: u16,
    pub request_id: String,
    pub sequence: u32,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarFailure {
    pub protocol_version: u16,
    pub request_id: Option<String>,
    pub sequence: Option<u32>,
    pub code: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidecarCancelAccepted {
    pub protocol_version: u16,
    pub request_id: String,
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarInboundFrame {
    Hello(SidecarHello),
    Request(SidecarRequest),
    Cancel(SidecarCancel),
    HostResult(SidecarHostResult),
    HostFailure(SidecarHostFailure),
    Shutdown(SidecarShutdown),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SidecarOutboundFrame {
    HelloAccepted(SidecarHelloAccepted),
    Event(SidecarStreamEvent),
    Result(SidecarResult),
    Failure(SidecarFailure),
    CancelAccepted(SidecarCancelAccepted),
    HostRequest(SidecarHostRequest),
}

impl SidecarHello {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_lower_hex(
            "session_token",
            &self.session_token,
            SIDECAR_SESSION_TOKEN_HEX_LENGTH,
        )
    }
}

impl SidecarRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("request_id", &self.request_id)?;
        validate_namespace("operation", &self.operation)?;
        self.trace.validate()?;
        validate_object("payload", &self.payload)?;
        if self.max_output_bytes == 0 || self.max_output_bytes as usize > SIDECAR_MAX_RESULT_BYTES {
            return Err(ContractValidationError::new(
                "max_output_bytes",
                "is outside the supported range",
            ));
        }
        if serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("request", "cannot be serialized"))?
            .len()
            > SIDECAR_MAX_REQUEST_BYTES
        {
            return Err(ContractValidationError::new("request", "is too large"));
        }
        Ok(())
    }
}

impl SidecarCancel {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("request_id", &self.request_id)
    }
}

impl SidecarShutdown {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)
    }
}

impl SidecarHelloAccepted {
    pub const fn current() -> Self {
        Self {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            max_frame_bytes: SIDECAR_MAX_FRAME_BYTES as u32,
            max_request_bytes: SIDECAR_MAX_REQUEST_BYTES as u32,
            max_result_bytes: SIDECAR_MAX_RESULT_BYTES as u32,
            max_in_flight: SIDECAR_MAX_IN_FLIGHT,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        if self != &Self::current() {
            return Err(ContractValidationError::new(
                "hello_accepted",
                "contains unsupported transport limits",
            ));
        }
        Ok(())
    }
}

impl SidecarInboundFrame {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Hello(value) => value.validate()?,
            Self::Request(value) => value.validate()?,
            Self::Cancel(value) => value.validate()?,
            Self::HostResult(value) => value.validate()?,
            Self::HostFailure(value) => value.validate()?,
            Self::Shutdown(value) => value.validate()?,
        }
        validate_frame_size(self)
    }
}

impl SidecarOutboundFrame {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::HelloAccepted(value) => value.validate()?,
            Self::Event(value) => value.validate()?,
            Self::Result(value) => value.validate()?,
            Self::Failure(value) => value.validate()?,
            Self::CancelAccepted(value) => value.validate()?,
            Self::HostRequest(value) => value.validate()?,
        }
        validate_frame_size(self)
    }
}

impl SidecarStreamEvent {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("request_id", &self.request_id)?;
        validate_object("payload", &self.payload)
    }
}

impl SidecarResult {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("request_id", &self.request_id)?;
        validate_object("payload", &self.payload)
    }
}

impl SidecarFailure {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        if let Some(request_id) = &self.request_id {
            validate_identifier("request_id", request_id)?;
        }
        if self.sequence.is_some() && self.request_id.is_none() {
            return Err(ContractValidationError::new(
                "sequence",
                "requires a request identifier",
            ));
        }
        if self.retry_after_ms.is_some_and(|retry_after_ms| {
            retry_after_ms == 0 || retry_after_ms > SIDECAR_MAX_RETRY_AFTER_MS
        }) {
            return Err(ContractValidationError::new(
                "retry_after_ms",
                "is outside the supported range",
            ));
        }
        if self.retry_after_ms.is_some() && !self.retryable {
            return Err(ContractValidationError::new(
                "retry_after_ms",
                "requires a retryable failure",
            ));
        }
        validate_namespace("code", &self.code)
    }
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[test]
    fn failure_retry_hint_is_optional_and_frames_with_the_current_version_remain_valid() {
        let old = r#"{
            "type":"failure",
            "protocol_version":3,
            "request_id":"request-1",
            "sequence":0,
            "code":"llm.web_search.rate_limited",
            "retryable":true
        }"#;
        let decoded: SidecarOutboundFrame =
            serde_json::from_str(old).expect("current failure frame");
        let SidecarOutboundFrame::Failure(failure) = decoded else {
            panic!("failure frame");
        };
        assert_eq!(failure.retry_after_ms, None);
        failure.validate().expect("current frame remains valid");

        let stale = r#"{
            "type":"failure",
            "protocol_version":2,
            "request_id":"request-1",
            "sequence":0,
            "code":"llm.web_search.rate_limited",
            "retryable":true
        }"#;
        let decoded: SidecarOutboundFrame =
            serde_json::from_str(stale).expect("stale failure frame");
        assert!(decoded.validate().is_err());

        let hinted = SidecarFailure {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: Some("request-2".to_owned()),
            sequence: Some(0),
            code: "llm.web_search.rate_limited".to_owned(),
            retryable: true,
            retry_after_ms: Some(900_000),
        };
        hinted.validate().expect("bounded retry hint");
        assert_eq!(
            serde_json::to_value(hinted)
                .expect("serialize")
                .get("retry_after_ms")
                .and_then(Value::as_u64),
            Some(900_000)
        );
    }

    #[test]
    fn failure_retry_hint_is_strictly_bounded() {
        for retry_after_ms in [0, SIDECAR_MAX_RETRY_AFTER_MS + 1] {
            let failure = SidecarFailure {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                request_id: Some("request-1".to_owned()),
                sequence: Some(0),
                code: "llm.web_search.rate_limited".to_owned(),
                retryable: true,
                retry_after_ms: Some(retry_after_ms),
            };
            assert!(failure.validate().is_err());
        }
        let non_retryable = SidecarFailure {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: Some("request-1".to_owned()),
            sequence: Some(0),
            code: "llm.web_search.request_rejected".to_owned(),
            retryable: false,
            retry_after_ms: Some(1_000),
        };
        assert!(non_retryable.validate().is_err());
    }
}

impl SidecarCancelAccepted {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("request_id", &self.request_id)
    }
}

impl SidecarHostRequest {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("parent_request_id", &self.parent_request_id)?;
        validate_identifier("gateway_request_id", &self.gateway_request_id)?;
        validate_namespace("operation", &self.operation)?;
        validate_host_payload(&self.payload)
    }
}

impl SidecarHostResult {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("gateway_request_id", &self.gateway_request_id)?;
        validate_host_payload(&self.payload)
    }
}

impl SidecarHostFailure {
    fn validate(&self) -> Result<(), ContractValidationError> {
        validate_version(self.protocol_version)?;
        validate_identifier("gateway_request_id", &self.gateway_request_id)?;
        validate_namespace("code", &self.code)
    }
}

fn validate_version(value: u16) -> Result<(), ContractValidationError> {
    if value != SIDECAR_PROTOCOL_VERSION {
        return Err(ContractValidationError::new(
            "protocol_version",
            "is unsupported",
        ));
    }
    Ok(())
}

fn validate_object(field: &'static str, value: &Value) -> Result<(), ContractValidationError> {
    if !value.is_object() {
        return Err(ContractValidationError::new(field, "must be a JSON object"));
    }
    Ok(())
}

fn validate_host_payload(value: &Value) -> Result<(), ContractValidationError> {
    validate_object("payload", value)?;
    if serde_json::to_vec(value)
        .map_err(|_| ContractValidationError::new("payload", "cannot be serialized"))?
        .len()
        > SIDECAR_MAX_HOST_PAYLOAD_BYTES
    {
        return Err(ContractValidationError::new(
            "payload",
            "exceeds the host gateway payload limit",
        ));
    }
    Ok(())
}

fn validate_frame_size<T: Serialize>(value: &T) -> Result<(), ContractValidationError> {
    let size = serde_json::to_vec(value)
        .map_err(|_| ContractValidationError::new("frame", "cannot be serialized"))?
        .len()
        + 1;
    if size > SIDECAR_MAX_FRAME_BYTES {
        return Err(ContractValidationError::new("frame", "is too large"));
    }
    Ok(())
}

fn validate_lower_hex(
    field: &'static str,
    value: &str,
    expected_length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != expected_length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must be non-zero lowercase hexadecimal with the required length",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn request() -> SidecarRequest {
        SidecarRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: "request-01".to_owned(),
            operation: "system.health".to_owned(),
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            payload: serde_json::json!({}),
            max_output_bytes: 4096,
        }
    }

    #[test]
    fn handshake_uses_a_single_launch_token_and_frozen_limits() {
        let hello = SidecarHello {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            session_token: TOKEN.to_owned(),
        };
        assert!(hello.validate().is_ok());
        assert_eq!(
            SidecarHelloAccepted::current(),
            SidecarHelloAccepted {
                protocol_version: 3,
                max_frame_bytes: 4_194_304,
                max_request_bytes: 2_097_152,
                max_result_bytes: 4_194_304,
                max_in_flight: 4,
            }
        );

        let invalid = SidecarHello {
            session_token: TOKEN.to_uppercase(),
            ..hello
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn request_requires_object_payload_trace_namespace_and_output_budget() {
        assert!(request().validate().is_ok());

        let mut invalid = request();
        invalid.payload = serde_json::json!("body");
        assert!(invalid.validate().is_err());

        invalid = request();
        invalid.max_output_bytes = SIDECAR_MAX_RESULT_BYTES as u32 + 1;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn frames_use_explicit_ndjson_discriminators() {
        let frame = SidecarInboundFrame::Request(request());
        assert!(frame.validate().is_ok());
        let value = serde_json::to_value(frame).expect("frame");
        assert_eq!(value["type"], "request");
        assert_eq!(value["operation"], "system.health");

        let output = SidecarOutboundFrame::HelloAccepted(SidecarHelloAccepted::current());
        assert!(output.validate().is_ok());
        assert_eq!(
            serde_json::to_value(output).expect("output")["type"],
            "hello_accepted"
        );
    }

    #[test]
    fn host_gateway_frames_are_correlated_and_object_bounded() {
        let outbound = SidecarOutboundFrame::HostRequest(SidecarHostRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "conversation-01".to_owned(),
            gateway_request_id: "gateway-01".to_owned(),
            operation: "yichen.tools.search".to_owned(),
            payload: serde_json::json!({"query": "resource"}),
        });
        assert!(outbound.validate().is_ok());
        let inbound = SidecarInboundFrame::HostResult(SidecarHostResult {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            gateway_request_id: "gateway-01".to_owned(),
            payload: serde_json::json!({"tools": []}),
        });
        assert!(inbound.validate().is_ok());
    }

    #[test]
    fn outbound_frames_reject_non_object_payloads_and_oversized_content() {
        let invalid = SidecarOutboundFrame::Result(SidecarResult {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: "request-01".to_owned(),
            sequence: 0,
            payload: serde_json::json!("text"),
        });
        assert!(invalid.validate().is_err());

        let oversized = SidecarOutboundFrame::Result(SidecarResult {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: "request-01".to_owned(),
            sequence: 0,
            payload: serde_json::json!({"text": "x".repeat(SIDECAR_MAX_FRAME_BYTES)}),
        });
        assert!(oversized.validate().is_err());
    }
}
