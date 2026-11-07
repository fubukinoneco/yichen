use serde::{Deserialize, Serialize};

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    ContractValidationError, ErrorEnvelope, IdempotencyContext, IdempotencyResult, TraceContext,
};

pub const REMOTE_PROTOCOL_MINIMUM_VERSION: RemoteProtocolVersion = RemoteProtocolVersion::new(0, 1);
pub const REMOTE_PROTOCOL_CURRENT_VERSION: RemoteProtocolVersion = RemoteProtocolVersion::new(0, 1);
pub const REMOTE_PROTOCOL_SUPPORT: RemoteProtocolSupport = RemoteProtocolSupport {
    minimum: REMOTE_PROTOCOL_MINIMUM_VERSION,
    current: REMOTE_PROTOCOL_CURRENT_VERSION,
};
pub const REMOTE_CONTROL_MAX_FRAME_BYTES: usize = 256 * 1024;
pub const REMOTE_CONTROL_MAX_PAYLOAD_BYTES: usize = 192 * 1024;
pub const REMOTE_NONCE_HEX_LENGTH: usize = 64;
pub const REMOTE_SIGNATURE_HEX_LENGTH: usize = 128;
pub const REMOTE_HANDSHAKE_MAX_CAPABILITIES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RemoteProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

impl RemoteProtocolVersion {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RemoteProtocolSupport {
    pub minimum: RemoteProtocolVersion,
    pub current: RemoteProtocolVersion,
}

impl RemoteProtocolSupport {
    pub fn validate(self) -> Result<(), ContractValidationError> {
        if self.minimum.major != self.current.major {
            return Err(ContractValidationError::new(
                "remote_protocol_support",
                "minimum and current major versions must match",
            ));
        }
        if self.minimum.minor > self.current.minor {
            return Err(ContractValidationError::new(
                "remote_protocol_support",
                "minimum version must not exceed current version",
            ));
        }
        Ok(())
    }

    pub fn negotiate(
        self,
        peer: Self,
    ) -> Result<RemoteProtocolVersion, RemoteProtocolCompatibility> {
        if self.validate().is_err() || peer.validate().is_err() {
            return Err(RemoteProtocolCompatibility::InvalidSupportWindow);
        }
        if self.current.major != peer.current.major {
            return Err(RemoteProtocolCompatibility::IncompatibleMajor);
        }

        let minimum_minor = self.minimum.minor.max(peer.minimum.minor);
        let current_minor = self.current.minor.min(peer.current.minor);
        if minimum_minor > current_minor {
            return Err(if self.minimum.minor > peer.current.minor {
                RemoteProtocolCompatibility::PeerTooOld
            } else {
                RemoteProtocolCompatibility::PeerTooNew
            });
        }

        Ok(RemoteProtocolVersion::new(
            self.current.major,
            current_minor,
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoteProtocolCompatibility {
    IncompatibleMajor,
    PeerTooOld,
    PeerTooNew,
    InvalidSupportWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoteHandshakeIntent {
    Registration,
    MemberAuthentication,
    TrustedDeviceAuthentication,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteHandshakeHello {
    pub protocol_support: RemoteProtocolSupport,
    pub trace: TraceContext,
    pub handshake_id: String,
    pub target_workspace_id: String,
    pub person_id: String,
    pub device_id: String,
    pub intent: RemoteHandshakeIntent,
    pub requested_capabilities: Vec<String>,
    pub client_nonce: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub client_time_unix_ms: u64,
}

impl RemoteHandshakeHello {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.protocol_support.validate()?;
        self.trace.validate()?;
        validate_identifier("handshake_id", &self.handshake_id)?;
        validate_identifier("target_workspace_id", &self.target_workspace_id)?;
        validate_identifier("person_id", &self.person_id)?;
        validate_identifier("device_id", &self.device_id)?;
        if self.requested_capabilities.is_empty()
            || self.requested_capabilities.len() > REMOTE_HANDSHAKE_MAX_CAPABILITIES
        {
            return Err(ContractValidationError::new(
                "requested_capabilities",
                "must contain a bounded capability set",
            ));
        }
        let mut previous = None;
        for capability in &self.requested_capabilities {
            validate_namespace("requested_capabilities", capability)?;
            if previous.is_some_and(|value: &String| value >= capability) {
                return Err(ContractValidationError::new(
                    "requested_capabilities",
                    "must be sorted and unique",
                ));
            }
            previous = Some(capability);
        }
        validate_lower_hex("client_nonce", &self.client_nonce, REMOTE_NONCE_HEX_LENGTH)?;
        if self.client_time_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "client_time_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteChallengeProof {
    pub handshake_id: String,
    pub challenge_id: String,
    pub person_id: String,
    pub device_id: String,
    pub signature: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub signed_at_unix_ms: u64,
}

impl RemoteChallengeProof {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("handshake_id", &self.handshake_id)?;
        validate_identifier("challenge_id", &self.challenge_id)?;
        validate_identifier("person_id", &self.person_id)?;
        validate_identifier("device_id", &self.device_id)?;
        validate_lower_hex("signature", &self.signature, REMOTE_SIGNATURE_HEX_LENGTH)?;
        if self.signed_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "signed_at_unix_ms",
                "must not be zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteHandshakeChallenge {
    pub protocol_version: RemoteProtocolVersion,
    pub trace: TraceContext,
    pub handshake_id: String,
    pub challenge_id: String,
    pub server_id: String,
    pub workspace_id: String,
    pub server_nonce: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl RemoteHandshakeChallenge {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_remote_version(self.protocol_version)?;
        self.trace.validate()?;
        validate_identifier("handshake_id", &self.handshake_id)?;
        validate_identifier("challenge_id", &self.challenge_id)?;
        validate_identifier("server_id", &self.server_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_lower_hex("server_nonce", &self.server_nonce, REMOTE_NONCE_HEX_LENGTH)?;
        if self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than issued_at_unix_ms",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum RemoteRequestScope {
    PreSession,
    Session { session_id: String },
}

impl RemoteRequestScope {
    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::PreSession => Ok(()),
            Self::Session { session_id } => validate_identifier("session_id", session_id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoteRequestEffect {
    ReadOnly,
    Mutation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RemoteRequestEnvelope<T> {
    pub protocol_version: RemoteProtocolVersion,
    pub trace: TraceContext,
    pub request_id: String,
    pub workspace_id: String,
    pub scope: RemoteRequestScope,
    pub operation: String,
    pub effect: RemoteRequestEffect,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub client_time_unix_ms: u64,
    pub payload: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<IdempotencyContext>,
}

impl<T> RemoteRequestEnvelope<T> {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_remote_version(self.protocol_version)?;
        self.trace.validate()?;
        validate_identifier("request_id", &self.request_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        self.scope.validate()?;
        validate_namespace("operation", &self.operation)?;
        if self.client_time_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "client_time_unix_ms",
                "must not be zero",
            ));
        }
        if self.effect == RemoteRequestEffect::Mutation && self.idempotency.is_none() {
            return Err(ContractValidationError::new(
                "idempotency",
                "is required for remote mutation requests",
            ));
        }
        if let Some(idempotency) = &self.idempotency {
            idempotency.validate()?;
            if idempotency.scope != self.operation {
                return Err(ContractValidationError::new(
                    "idempotency.scope",
                    "must equal the remote operation",
                ));
            }
        }
        Ok(())
    }
}

impl<T: Serialize> RemoteRequestEnvelope<T> {
    pub fn validate_wire_size(&self) -> Result<(), ContractValidationError> {
        self.validate()?;
        let payload_size = serde_json::to_vec(&self.payload)
            .map_err(|_| ContractValidationError::new("payload", "cannot be serialized"))?
            .len();
        if payload_size > REMOTE_CONTROL_MAX_PAYLOAD_BYTES {
            return Err(ContractValidationError::new(
                "payload",
                "exceeds the remote control payload limit",
            ));
        }
        let frame_size = serde_json::to_vec(self)
            .map_err(|_| ContractValidationError::new("request", "cannot be serialized"))?
            .len();
        if frame_size > REMOTE_CONTROL_MAX_FRAME_BYTES {
            return Err(ContractValidationError::new(
                "request",
                "exceeds the remote control frame limit",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RemoteResponseOutcome<T> {
    Succeeded { data: T },
    Failed { error: Box<ErrorEnvelope> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RemoteResponseEnvelope<T> {
    pub protocol_version: RemoteProtocolVersion,
    pub trace: TraceContext,
    pub request_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub server_time_unix_ms: u64,
    pub outcome: RemoteResponseOutcome<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency: Option<IdempotencyResult>,
}

impl<T> RemoteResponseEnvelope<T> {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_remote_version(self.protocol_version)?;
        self.trace.validate()?;
        validate_identifier("request_id", &self.request_id)?;
        if self.server_time_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "server_time_unix_ms",
                "must not be zero",
            ));
        }
        if let RemoteResponseOutcome::Failed { error } = &self.outcome {
            error.validate()?;
            if error.trace_id != self.trace.trace_id {
                return Err(ContractValidationError::new(
                    "error.trace_id",
                    "must match the remote response trace",
                ));
            }
        }
        if let Some(idempotency) = &self.idempotency {
            idempotency.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoteProtocolErrorCode {
    IncompatibleVersion,
    InvalidRequest,
    PayloadTooLarge,
    IdempotencyRequired,
    IdempotencyConflict,
    UnsupportedOperation,
    SessionRequired,
    SessionExpired,
    RateLimited,
    TemporarilyUnavailable,
}

impl RemoteProtocolErrorCode {
    pub const fn as_code(self) -> &'static str {
        match self {
            Self::IncompatibleVersion => "remote.incompatible_version",
            Self::InvalidRequest => "remote.invalid_request",
            Self::PayloadTooLarge => "remote.payload_too_large",
            Self::IdempotencyRequired => "remote.idempotency_required",
            Self::IdempotencyConflict => "remote.idempotency_conflict",
            Self::UnsupportedOperation => "remote.unsupported_operation",
            Self::SessionRequired => "remote.session_required",
            Self::SessionExpired => "remote.session_expired",
            Self::RateLimited => "remote.rate_limited",
            Self::TemporarilyUnavailable => "remote.temporarily_unavailable",
        }
    }
}

fn validate_remote_version(version: RemoteProtocolVersion) -> Result<(), ContractValidationError> {
    if REMOTE_PROTOCOL_SUPPORT
        .negotiate(RemoteProtocolSupport {
            minimum: version,
            current: version,
        })
        .is_err()
    {
        return Err(ContractValidationError::new(
            "protocol_version",
            "is outside the supported remote protocol window",
        ));
    }
    Ok(())
}

fn validate_lower_hex(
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
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain non-zero lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const TRACE_ID: &str = "0123456789abcdef0123456789abcdef";
    const SPAN_ID: &str = "0123456789abcdef";
    const NONCE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const KEY: &str = "0123456789abcdef0123456789abcdef";
    const FINGERPRINT: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

    fn trace() -> TraceContext {
        TraceContext::root(TRACE_ID, SPAN_ID).expect("valid trace")
    }

    #[test]
    fn remote_version_negotiation_uses_the_highest_shared_minor() {
        let client = RemoteProtocolSupport {
            minimum: RemoteProtocolVersion::new(0, 1),
            current: RemoteProtocolVersion::new(0, 4),
        };
        let server = RemoteProtocolSupport {
            minimum: RemoteProtocolVersion::new(0, 2),
            current: RemoteProtocolVersion::new(0, 3),
        };
        assert_eq!(
            client.negotiate(server),
            Ok(RemoteProtocolVersion::new(0, 3))
        );
        assert_eq!(
            client.negotiate(RemoteProtocolSupport {
                minimum: RemoteProtocolVersion::new(1, 0),
                current: RemoteProtocolVersion::new(1, 0),
            }),
            Err(RemoteProtocolCompatibility::IncompatibleMajor)
        );
    }

    #[test]
    fn handshake_has_bounded_identity_and_expiring_challenge_shapes() {
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: trace(),
            handshake_id: "handshake-01".into(),
            target_workspace_id: "workspace-01".into(),
            person_id: "person-01".into(),
            device_id: "device-01".into(),
            intent: RemoteHandshakeIntent::MemberAuthentication,
            requested_capabilities: vec!["workspace.read".into()],
            client_nonce: NONCE.into(),
            client_time_unix_ms: 100,
        };
        hello.validate().expect("valid hello");

        let mut challenge = RemoteHandshakeChallenge {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: trace(),
            handshake_id: hello.handshake_id.clone(),
            challenge_id: "challenge-01".into(),
            server_id: "server-01".into(),
            workspace_id: "workspace-01".into(),
            server_nonce: NONCE.into(),
            issued_at_unix_ms: 100,
            expires_at_unix_ms: 200,
        };
        challenge.validate().expect("valid challenge");
        challenge.expires_at_unix_ms = 100;
        assert!(challenge.validate().is_err());

        let mut unsorted = hello;
        unsorted.requested_capabilities = vec!["workspace.write".into(), "workspace.read".into()];
        assert!(unsorted.validate().is_err());
    }

    #[test]
    fn every_remote_mutation_requires_operation_scoped_idempotency() {
        let mut request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: trace(),
            request_id: "request-01".into(),
            workspace_id: "workspace-01".into(),
            scope: RemoteRequestScope::Session {
                session_id: "session-01".into(),
            },
            operation: "forum.topic.create".into(),
            effect: RemoteRequestEffect::Mutation,
            client_time_unix_ms: 100,
            payload: json!({"title": "example"}),
            idempotency: None,
        };
        assert_eq!(
            request
                .validate()
                .expect_err("mutation must be idempotent")
                .field(),
            "idempotency"
        );
        request.idempotency = Some(
            IdempotencyContext::new(KEY, FINGERPRINT, "forum.topic.create")
                .expect("valid idempotency"),
        );
        request.validate_wire_size().expect("valid mutation");
        request.idempotency.as_mut().expect("context").scope = "forum.reply.create".into();
        assert_eq!(
            request.validate().expect_err("scope mismatch").field(),
            "idempotency.scope"
        );
    }

    #[test]
    fn local_command_shape_cannot_decode_as_a_remote_request() {
        let local = json!({
            "protocol_version": {"major": 0, "minor": 1},
            "trace": {"trace_id": TRACE_ID, "span_id": SPAN_ID},
            "command_id": "command-01",
            "command": "workspace.open",
            "payload": {}
        });
        assert!(serde_json::from_value::<RemoteRequestEnvelope<serde_json::Value>>(local).is_err());
    }

    #[test]
    fn remote_error_codes_are_stable_namespaces() {
        assert_eq!(
            RemoteProtocolErrorCode::SessionExpired.as_code(),
            "remote.session_expired"
        );
        assert_eq!(
            RemoteProtocolErrorCode::IdempotencyRequired.as_code(),
            "remote.idempotency_required"
        );
    }
}
