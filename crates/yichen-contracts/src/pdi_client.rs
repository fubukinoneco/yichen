use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, REMOTE_DEVICE_LICENSE_MAX_BASE64_BYTES, RemoteAuthenticatedSession,
    RemoteAuthenticatedSessionKind, RemoteChallengeProof, RemoteHandshakeChallenge,
    RemoteHandshakeHello, RemoteHandshakeIntent,
};

pub const PDI_CLIENT_VERSION: &str = "yichen.pdi.client.v2";
// Data-only support does not change the version advertised by native endpoints.
pub const PDI_CLIENT_V3_VERSION: &str = "yichen.pdi.client.v3";
pub const PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION: u16 = 1;
pub const PDI_CLIENT_CREDENTIAL_DOMAIN: &str = "workspace.pdi.clientcredential.v1";
pub const PDI_CLIENT_CREDENTIAL_LIFETIME_MS: u64 = 15 * 60 * 1_000;
pub const PDI_CLIENT_CLOCK_SKEW_MS: u64 = 120_000;
pub const PDI_CLIENT_SESSION_IDLE_MS: u64 = 15 * 60 * 1_000;
pub const PDI_CLIENT_SESSION_ABSOLUTE_MS: u64 = 8 * 60 * 60 * 1_000;
pub const PDI_CLIENT_MIN_ONLINE_TTL_MS: u64 = 1_000;
pub const PDI_CLIENT_MAX_ONLINE_TTL_MS: u64 = 2_100_000;
pub const PDI_CLIENT_CAPABILITIES: &[&str] = &[
    "pdi.client_only.v1",
    "pdi.conversation.v1",
    "pdi.directory.v1",
    "pdi.presence.v1",
    "pdi.profile.v1",
    "pdi.receipt.v1",
    "pdi.standard_message.v1",
];
pub const PDI_CLIENT_V3_CAPABILITIES: &[&str] = &[
    "pdi.client_only.v1",
    "pdi.conversation.v1",
    "pdi.directory.v1",
    "pdi.pixel_ai_appearance.v1",
    "pdi.presence.v1",
    "pdi.profile.v1",
    "pdi.receipt.v1",
    "pdi.server_origin.v1",
    "pdi.standard_message.v1",
];

// Field order and explicit nulls are part of the Android native signature contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiClientCredentialClaims {
    pub schema_version: u16,
    pub client_version: String,
    pub person_id: String,
    pub device_id: String,
    pub device_public_key: String,
    pub source_workspace_id: String,
    pub target_device_id: Option<String>,
    pub target_workspace_id: Option<String>,
    pub handshake_id: Option<String>,
    pub client_nonce: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl PdiClientCredentialClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_pdi_client_version(&self.client_version)?;
        if self.schema_version != PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION {
            return Err(invalid("schema_version", "is not supported"));
        }
        lower_hex("person_id", &self.person_id, 64)?;
        lower_hex("device_id", &self.device_id, 32)?;
        lower_hex("device_public_key", &self.device_public_key, 64)?;
        validate_identifier("source_workspace_id", &self.source_workspace_id)?;
        match (
            &self.target_device_id,
            &self.target_workspace_id,
            &self.handshake_id,
            &self.client_nonce,
        ) {
            (None, None, None, None) => {}
            (Some(device), Some(workspace), Some(handshake), Some(nonce)) => {
                lower_hex("target_device_id", device, 32)?;
                validate_identifier("target_workspace_id", workspace)?;
                validate_identifier("handshake_id", handshake)?;
                lower_hex("client_nonce", nonce, 64)?;
            }
            _ => {
                return Err(invalid(
                    "client_credential",
                    "requires all four bindings or none",
                ));
            }
        }
        if self.issued_at_unix_ms == 0
            || self
                .issued_at_unix_ms
                .checked_add(PDI_CLIENT_CREDENTIAL_LIFETIME_MS)
                != Some(self.expires_at_unix_ms)
        {
            return Err(invalid(
                "expires_at_unix_ms",
                "must be exactly fifteen minutes after issue",
            ));
        }
        Ok(())
    }

    pub fn validate_target_binding(
        &self,
        hello: &RemoteHandshakeHello,
    ) -> Result<(), ContractValidationError> {
        self.validate()?;
        if self.person_id != hello.person_id
            || self.device_id != hello.device_id
            || self.target_device_id.is_none()
            || self.target_workspace_id.as_deref() != Some(hello.target_workspace_id.as_str())
            || self.handshake_id.as_deref() != Some(hello.handshake_id.as_str())
            || self.client_nonce.as_deref() != Some(hello.client_nonce.as_str())
        {
            return Err(invalid(
                "client_credential",
                "must bind the authenticating device and exact hello",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiClientCredential {
    pub claims: PdiClientCredentialClaims,
    pub device_signature: String,
}

impl PdiClientCredential {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        lower_hex("device_signature", &self.device_signature, 128)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PdiClientPresentationKind {
    ClientOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiClientPresentation {
    pub kind: PdiClientPresentationKind,
    pub client_version: String,
    pub person_id: String,
    pub device_id: String,
    pub source_workspace_id: String,
    pub identity_public_key: String,
    pub device_public_key: String,
    pub device_license_base64: String,
    pub client_credential: PdiClientCredential,
}

impl PdiClientPresentation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_pdi_client_version(&self.client_version)?;
        self.client_credential.validate()?;
        lower_hex("identity_public_key", &self.identity_public_key, 64)?;
        let claims = &self.client_credential.claims;
        if self.client_version != claims.client_version
            || self.person_id != claims.person_id
            || self.device_id != claims.device_id
            || self.device_public_key != claims.device_public_key
            || self.source_workspace_id != claims.source_workspace_id
            || claims.target_device_id.is_none()
            || self.device_license_base64.is_empty()
            || self.device_license_base64.len() > REMOTE_DEVICE_LICENSE_MAX_BASE64_BYTES
            || !self
                .device_license_base64
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(invalid(
                "credential",
                "must contain a bound client-only device presentation",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiClientCompletion {
    pub hello: RemoteHandshakeHello,
    pub challenge: RemoteHandshakeChallenge,
    pub proof: RemoteChallengeProof,
    pub credential: PdiClientPresentation,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub desired_online_ttl_ms: u64,
}

impl PdiClientCompletion {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_pdi_client_begin(&self.hello, &self.credential, self.desired_online_ttl_ms)?;
        self.challenge.validate()?;
        self.proof.validate()?;
        if self.challenge.handshake_id != self.hello.handshake_id
            || self.challenge.protocol_version != crate::REMOTE_PROTOCOL_SUPPORT.current
            || self.challenge.trace != self.hello.trace
            || self.challenge.workspace_id != self.hello.target_workspace_id
            || self
                .credential
                .client_credential
                .claims
                .target_device_id
                .as_deref()
                != Some(self.challenge.server_id.as_str())
            || self.proof.handshake_id != self.hello.handshake_id
            || self.proof.challenge_id != self.challenge.challenge_id
            || self.proof.person_id != self.hello.person_id
            || self.proof.device_id != self.hello.device_id
            || self
                .challenge
                .expires_at_unix_ms
                .saturating_sub(self.challenge.issued_at_unix_ms)
                > PDI_CLIENT_CLOCK_SKEW_MS
        {
            return Err(invalid(
                "completion",
                "must describe one exact bounded client challenge transcript",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiClientAuthenticationResult {
    pub session: RemoteAuthenticatedSession,
    pub source_device_id: String,
    pub source_workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_online_ttl_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub handshake_sequence: u64,
}

impl PdiClientAuthenticationResult {
    /// Validates the legacy v2 result when no authenticated envelope version is available.
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.validate_for_version(PDI_CLIENT_VERSION)
    }

    pub fn validate_for_version(
        &self,
        client_version: &str,
    ) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        lower_hex("person_id", &self.session.person_id, 64)?;
        lower_hex("device_id", &self.session.device_id, 32)?;
        lower_hex("source_device_id", &self.source_device_id, 32)?;
        validate_identifier("source_workspace_id", &self.source_workspace_id)?;
        validate_pdi_client_capabilities_for_version(
            client_version,
            &self.session.granted_capabilities,
        )?;
        validate_pdi_online_ttl(self.accepted_online_ttl_ms)?;
        if self.session.kind != RemoteAuthenticatedSessionKind::TrustedDevice
            || self.session.server_id.is_some()
            || self.session.member_id.is_some()
            || self.session.workspace_id != self.source_workspace_id
            || self.session.device_id == self.source_device_id
            || self
                .session
                .idle_expires_at_unix_ms
                .saturating_sub(self.session.created_at_unix_ms)
                > PDI_CLIENT_SESSION_IDLE_MS
            || self
                .session
                .expires_at_unix_ms
                .saturating_sub(self.session.created_at_unix_ms)
                > PDI_CLIENT_SESSION_ABSOLUTE_MS
            || self.handshake_sequence == 0
        {
            return Err(invalid(
                "result",
                "must describe a bounded Personal-only authenticated source",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PersonalDeviceSourceKind {
    #[default]
    ListenerDescriptor,
    ClientOnlySource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct PdiClientOnlySource {
    pub client_credential: PdiClientCredential,
}

impl PdiClientOnlySource {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.client_credential.validate()?;
        if self.client_credential.claims.target_device_id.is_none() {
            return Err(invalid(
                "client_only_source",
                "must retain a network-bound signed source",
            ));
        }
        Ok(())
    }
}

pub fn validate_pdi_client_version(version: &str) -> Result<(), ContractValidationError> {
    if !matches!(version, PDI_CLIENT_VERSION | PDI_CLIENT_V3_VERSION) {
        return Err(invalid("client_version", "is not supported"));
    }
    Ok(())
}

pub fn validate_pdi_client_capabilities(
    capabilities: &[String],
) -> Result<(), ContractValidationError> {
    validate_pdi_client_capabilities_for_version(PDI_CLIENT_VERSION, capabilities)
}

pub fn validate_pdi_client_capabilities_for_version(
    client_version: &str,
    capabilities: &[String],
) -> Result<(), ContractValidationError> {
    let expected = match client_version {
        PDI_CLIENT_VERSION => PDI_CLIENT_CAPABILITIES,
        PDI_CLIENT_V3_VERSION => PDI_CLIENT_V3_CAPABILITIES,
        _ => return Err(invalid("client_version", "is not supported")),
    };
    if !capabilities
        .iter()
        .map(String::as_str)
        .eq(expected.iter().copied())
    {
        return Err(invalid(
            "capabilities",
            "must be the complete ordered restricted PDI capability set",
        ));
    }
    Ok(())
}

pub fn validate_pdi_client_begin(
    hello: &RemoteHandshakeHello,
    credential: &PdiClientPresentation,
    desired_online_ttl_ms: u64,
) -> Result<(), ContractValidationError> {
    hello.validate()?;
    credential.validate()?;
    validate_pdi_client_capabilities_for_version(
        &credential.client_credential.claims.client_version,
        &hello.requested_capabilities,
    )?;
    validate_pdi_online_ttl(desired_online_ttl_ms)?;
    credential
        .client_credential
        .claims
        .validate_target_binding(hello)?;
    if hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
        || hello.protocol_support != crate::REMOTE_PROTOCOL_SUPPORT
    {
        return Err(invalid(
            "hello.intent",
            "must be trusted device authentication",
        ));
    }
    Ok(())
}

fn validate_pdi_online_ttl(ttl: u64) -> Result<(), ContractValidationError> {
    if !(PDI_CLIENT_MIN_ONLINE_TTL_MS..=PDI_CLIENT_MAX_ONLINE_TTL_MS).contains(&ttl) {
        return Err(invalid(
            "online_ttl_ms",
            "is outside the bounded source presence range",
        ));
    }
    Ok(())
}

fn lower_hex(
    field: &'static str,
    value: &str,
    length: usize,
) -> Result<(), ContractValidationError> {
    if value.len() != length
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(field, "must be canonical lower hex"));
    }
    Ok(())
}

fn invalid(field: &'static str, reason: &'static str) -> ContractValidationError {
    ContractValidationError::new(field, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capabilities(version: &str) -> Vec<String> {
        match version {
            PDI_CLIENT_VERSION => PDI_CLIENT_CAPABILITIES,
            PDI_CLIENT_V3_VERSION => PDI_CLIENT_V3_CAPABILITIES,
            _ => panic!("test version must be supported"),
        }
        .iter()
        .map(|value| (*value).into())
        .collect()
    }

    fn completion(version: &str) -> PdiClientCompletion {
        let hello = RemoteHandshakeHello {
            protocol_support: crate::REMOTE_PROTOCOL_SUPPORT,
            trace: crate::TraceContext::root(
                "0123456789abcdef0123456789abcdef",
                "0123456789abcdef",
            )
            .unwrap(),
            handshake_id: "handshake-test".into(),
            target_workspace_id: "host-workspace".into(),
            person_id: "a".repeat(64),
            device_id: "b".repeat(32),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: capabilities(version),
            client_nonce: "c".repeat(64),
            client_time_unix_ms: 1_000,
        };
        let claims = PdiClientCredentialClaims {
            schema_version: PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION,
            client_version: version.into(),
            person_id: hello.person_id.clone(),
            device_id: hello.device_id.clone(),
            device_public_key: "d".repeat(64),
            source_workspace_id: "client-workspace".into(),
            target_device_id: Some("e".repeat(32)),
            target_workspace_id: Some(hello.target_workspace_id.clone()),
            handshake_id: Some(hello.handshake_id.clone()),
            client_nonce: Some(hello.client_nonce.clone()),
            issued_at_unix_ms: 1_000,
            expires_at_unix_ms: 901_000,
        };
        PdiClientCompletion {
            challenge: RemoteHandshakeChallenge {
                protocol_version: crate::REMOTE_PROTOCOL_SUPPORT.current,
                trace: hello.trace.clone(),
                handshake_id: hello.handshake_id.clone(),
                challenge_id: "challenge-test".into(),
                server_id: claims.target_device_id.clone().unwrap(),
                workspace_id: hello.target_workspace_id.clone(),
                server_nonce: "f".repeat(64),
                issued_at_unix_ms: 1_000,
                expires_at_unix_ms: 121_000,
            },
            proof: RemoteChallengeProof {
                handshake_id: hello.handshake_id.clone(),
                challenge_id: "challenge-test".into(),
                person_id: hello.person_id.clone(),
                device_id: hello.device_id.clone(),
                signature: "a".repeat(128),
                signed_at_unix_ms: 1_000,
            },
            credential: PdiClientPresentation {
                kind: PdiClientPresentationKind::ClientOnly,
                client_version: version.into(),
                person_id: claims.person_id.clone(),
                device_id: claims.device_id.clone(),
                source_workspace_id: claims.source_workspace_id.clone(),
                identity_public_key: "f".repeat(64),
                device_public_key: claims.device_public_key.clone(),
                device_license_base64: "AA".into(),
                client_credential: PdiClientCredential {
                    claims,
                    device_signature: "a".repeat(128),
                },
            },
            hello,
            desired_online_ttl_ms: PDI_CLIENT_MAX_ONLINE_TTL_MS,
        }
    }

    fn authentication(version: &str) -> PdiClientAuthenticationResult {
        PdiClientAuthenticationResult {
            session: RemoteAuthenticatedSession {
                schema_version: 1,
                session_id: "session-test".into(),
                kind: RemoteAuthenticatedSessionKind::TrustedDevice,
                server_id: None,
                workspace_id: "host-workspace".into(),
                person_id: "a".repeat(64),
                device_id: "b".repeat(32),
                member_id: None,
                granted_capabilities: capabilities(version),
                policy_generation: 1,
                created_at_unix_ms: 1_000,
                idle_expires_at_unix_ms: 901_000,
                expires_at_unix_ms: 28_801_000,
            },
            source_device_id: "c".repeat(32),
            source_workspace_id: "host-workspace".into(),
            accepted_online_ttl_ms: 2_100_000,
            handshake_sequence: 1,
        }
    }

    fn malformed_capabilities(version: &str) -> Vec<Vec<String>> {
        let expected = capabilities(version);
        let mut malformed = vec![Vec::new()];
        for index in 0..expected.len() {
            let mut missing = expected.clone();
            missing.remove(index);
            malformed.push(missing);
        }
        let mut reordered = expected.clone();
        reordered.swap(0, 1);
        malformed.push(reordered);
        let mut duplicate = expected.clone();
        duplicate.insert(0, expected[0].clone());
        malformed.push(duplicate);
        let mut extra = expected.clone();
        extra.push("workspace.admin".into());
        malformed.push(extra);
        let mut unknown = expected;
        unknown[0] = "pdi.future.v1".into();
        malformed.push(unknown);
        let mut old_append_order = capabilities(PDI_CLIENT_VERSION);
        old_append_order.push("pdi.server_origin.v1".into());
        old_append_order.push("pdi.pixel_ai_appearance.v1".into());
        malformed.push(old_append_order);
        malformed
    }

    #[test]
    fn pdi_client_credential_payload_matches_android_native_golden() {
        let claims = PdiClientCredentialClaims {
            schema_version: 1,
            client_version: "yichen.pdi.client.v1".into(),
            person_id: "p".into(),
            device_id: "d".into(),
            device_public_key: "k".into(),
            source_workspace_id: "local".into(),
            target_device_id: Some("target".into()),
            target_workspace_id: Some("source".into()),
            handshake_id: Some("h".into()),
            client_nonce: Some("n".into()),
            issued_at_unix_ms: 1000,
            expires_at_unix_ms: 901000,
        };
        assert_eq!(
            serde_json::to_string(&claims).unwrap(),
            include_str!("../tests/golden/pdi_client_credential_v1.json").trim_end()
        );
        let mut current = claims.clone();
        current.client_version = PDI_CLIENT_VERSION.into();
        assert_eq!(
            serde_json::to_string(&current).unwrap(),
            include_str!("../tests/golden/pdi_client_credential_v2.json").trim_end()
        );
        current.client_version = PDI_CLIENT_V3_VERSION.into();
        assert_eq!(
            serde_json::to_string(&current).unwrap(),
            include_str!("../tests/golden/pdi_client_credential_v3.json").trim_end()
        );
        let mut unscoped = claims;
        unscoped.target_device_id = None;
        unscoped.target_workspace_id = None;
        unscoped.handshake_id = None;
        unscoped.client_nonce = None;
        let json = serde_json::to_string(&unscoped).unwrap();
        assert!(json.contains("\"target_device_id\":null,\"target_workspace_id\":null,\"handshake_id\":null,\"client_nonce\":null"));
    }

    #[test]
    fn pdi_claims_reject_partial_bindings_lifetime_and_unknown_fields() {
        let mut claims = PdiClientCredentialClaims {
            schema_version: 1,
            client_version: PDI_CLIENT_VERSION.into(),
            person_id: "a".repeat(64),
            device_id: "b".repeat(32),
            device_public_key: "c".repeat(64),
            source_workspace_id: "local".into(),
            target_device_id: Some("d".repeat(32)),
            target_workspace_id: Some("source".into()),
            handshake_id: Some("h".into()),
            client_nonce: Some("e".repeat(64)),
            issued_at_unix_ms: 1000,
            expires_at_unix_ms: 901000,
        };
        claims.validate().unwrap();
        let current = claims.client_version.clone();
        claims.client_version = "yichen.pdi.client.v1".into();
        assert!(
            claims.validate().is_err(),
            "old client cannot silently omit named groups"
        );
        claims.client_version = current;
        claims.client_nonce = None;
        assert!(claims.validate().is_err());
        claims.target_device_id = None;
        claims.target_workspace_id = None;
        claims.handshake_id = None;
        claims.validate().unwrap();
        claims.expires_at_unix_ms += 1;
        assert!(claims.validate().is_err());
        let mut value = serde_json::to_value(&claims).unwrap();
        value["authenticated"] = true.into();
        assert!(serde_json::from_value::<PdiClientCredentialClaims>(value).is_err());
    }

    #[test]
    fn pdi_version_capabilities_are_exact_pairs_without_negotiation() {
        assert_eq!(PDI_CLIENT_VERSION, "yichen.pdi.client.v2");
        assert_eq!(
            PDI_CLIENT_CAPABILITIES,
            [
                "pdi.client_only.v1",
                "pdi.conversation.v1",
                "pdi.directory.v1",
                "pdi.presence.v1",
                "pdi.profile.v1",
                "pdi.receipt.v1",
                "pdi.standard_message.v1",
            ]
        );
        assert_eq!(PDI_CLIENT_V3_VERSION, "yichen.pdi.client.v3");
        assert_eq!(
            PDI_CLIENT_V3_CAPABILITIES,
            [
                "pdi.client_only.v1",
                "pdi.conversation.v1",
                "pdi.directory.v1",
                "pdi.pixel_ai_appearance.v1",
                "pdi.presence.v1",
                "pdi.profile.v1",
                "pdi.receipt.v1",
                "pdi.server_origin.v1",
                "pdi.standard_message.v1",
            ]
        );
        for version in [
            PDI_CLIENT_VERSION,
            PDI_CLIENT_V3_VERSION,
            "yichen.pdi.client.v1",
            "unknown",
        ] {
            for capability_version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
                let requested = capabilities(capability_version);
                assert_eq!(
                    validate_pdi_client_capabilities_for_version(version, &requested).is_ok(),
                    version == capability_version,
                    "version={version}, capabilities={capability_version}",
                );
                assert_eq!(
                    validate_pdi_client_capabilities(&requested).is_ok(),
                    capability_version == PDI_CLIENT_VERSION,
                );
                for malformed in malformed_capabilities(capability_version) {
                    assert!(
                        validate_pdi_client_capabilities_for_version(version, &malformed).is_err()
                    );
                    assert!(validate_pdi_client_capabilities(&malformed).is_err());
                }
            }
        }
    }

    #[test]
    fn pdi_wire_requests_bind_outer_presentation_signed_version_and_capabilities() {
        let versions = [
            PDI_CLIENT_VERSION,
            PDI_CLIENT_V3_VERSION,
            "yichen.pdi.client.v1",
            "unknown",
        ];
        for outer in versions {
            for presentation in versions {
                for signed in versions {
                    for capability_version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
                        let mut candidate = completion(capability_version);
                        candidate.credential.client_version = presentation.into();
                        candidate.credential.client_credential.claims.client_version =
                            signed.into();
                        let expected = outer == presentation
                            && presentation == signed
                            && signed == capability_version;
                        let begin = crate::RemoteWireRequest::PdiClientBegin {
                            client_version: outer.into(),
                            hello: Box::new(candidate.hello.clone()),
                            credential: Box::new(candidate.credential.clone()),
                            desired_online_ttl_ms: candidate.desired_online_ttl_ms,
                        };
                        let complete = crate::RemoteWireRequest::PdiClientComplete {
                            client_version: outer.into(),
                            completion: Box::new(candidate),
                        };
                        let label = format!(
                            "outer={outer}, presentation={presentation}, signed={signed}, capabilities={capability_version}"
                        );
                        assert_eq!(begin.validate().is_ok(), expected, "begin {label}");
                        assert_eq!(complete.validate().is_ok(), expected, "complete {label}");
                    }
                }
            }
        }
        for version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
            let original = completion(version);
            original.hello.validate().unwrap();
            original.validate().unwrap();
            for malformed in malformed_capabilities(version) {
                let mut candidate = original.clone();
                candidate.hello.requested_capabilities = malformed;
                assert!(candidate.validate().is_err());
                assert!(
                    validate_pdi_client_begin(
                        &candidate.hello,
                        &candidate.credential,
                        candidate.desired_online_ttl_ms,
                    )
                    .is_err()
                );
            }
            assert_eq!(
                original,
                completion(version),
                "validation must not rewrite the transcript"
            );
        }
    }

    #[test]
    fn pdi_wire_responses_bind_outer_version_to_the_exact_capabilities() {
        for outer in [
            PDI_CLIENT_VERSION,
            PDI_CLIENT_V3_VERSION,
            "yichen.pdi.client.v1",
            "unknown",
        ] {
            for capability_version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
                let challenge = crate::RemoteWireResponse::PdiClientChallenge {
                    client_version: outer.into(),
                    challenge: Box::new(completion(capability_version).challenge),
                    capabilities: capabilities(capability_version),
                };
                let result = authentication(capability_version);
                let authenticated = crate::RemoteWireResponse::PdiClientAuthenticated {
                    client_version: outer.into(),
                    result: Box::new(result.clone()),
                };
                let expected = outer == capability_version;
                assert_eq!(challenge.validate().is_ok(), expected);
                assert_eq!(authenticated.validate().is_ok(), expected);
                assert_eq!(result.validate_for_version(outer).is_ok(), expected);
                assert_eq!(
                    result.validate().is_ok(),
                    capability_version == PDI_CLIENT_VERSION,
                    "version-less validation remains strictly v2",
                );
            }
        }
        for version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
            let original = authentication(version);
            original.session.validate().unwrap();
            for malformed in malformed_capabilities(version) {
                let challenge = crate::RemoteWireResponse::PdiClientChallenge {
                    client_version: version.into(),
                    challenge: Box::new(completion(version).challenge),
                    capabilities: malformed.clone(),
                };
                let mut result = original.clone();
                result.session.granted_capabilities = malformed;
                assert!(challenge.validate().is_err());
                assert!(result.validate_for_version(version).is_err());
                assert!(
                    crate::RemoteWireResponse::PdiClientAuthenticated {
                        client_version: version.into(),
                        result: Box::new(result),
                    }
                    .validate()
                    .is_err()
                );
            }
            assert_eq!(original, authentication(version));
        }
    }

    #[test]
    fn pdi_v3_retains_original_claim_shape_domain_and_identifier_bounds() {
        assert_eq!(PDI_CLIENT_CREDENTIAL_SCHEMA_VERSION, 1);
        assert_eq!(
            PDI_CLIENT_CREDENTIAL_DOMAIN,
            "workspace.pdi.clientcredential.v1"
        );
        for version in [PDI_CLIENT_VERSION, PDI_CLIENT_V3_VERSION] {
            let mut claims = completion(version).credential.client_credential.claims;
            claims.validate().unwrap();
            claims.source_workspace_id = "w".repeat(128);
            claims.validate().unwrap();
            claims.source_workspace_id.push('w');
            assert!(claims.validate().is_err());
            claims.source_workspace_id = "\u{5de5}\u{4f5c}\u{533a}".into();
            assert!(claims.validate().is_err());
            claims.source_workspace_id = "local".into();
            claims.target_device_id = None;
            claims.target_workspace_id = None;
            claims.handshake_id = None;
            claims.client_nonce = None;
            claims.validate().unwrap();
            let json = serde_json::to_value(&claims).unwrap();
            for field in [
                "target_device_id",
                "target_workspace_id",
                "handshake_id",
                "client_nonce",
            ] {
                assert!(json.get(field).unwrap().is_null());
            }
            assert_eq!(json.as_object().unwrap().len(), 12);
        }
    }

    #[test]
    fn pdi_authenticated_wire_is_personal_only_exact_capabilities_and_bounded() {
        let mut result = authentication(PDI_CLIENT_VERSION);
        result.validate().unwrap();
        let wire = crate::RemoteWireResponse::PdiClientAuthenticated {
            client_version: PDI_CLIENT_VERSION.into(),
            result: Box::new(result.clone()),
        };
        let value = serde_json::to_value(&wire).unwrap();
        assert_eq!(value["kind"], "pdi_client_authenticated");
        assert_eq!(value["client_version"], PDI_CLIENT_VERSION);
        assert!(value["result"]["session"].get("member_id").is_none());
        serde_json::from_value::<crate::RemoteWireResponse>(value)
            .unwrap()
            .validate()
            .unwrap();
        result.session.member_id = Some("fake-member".into());
        assert!(result.validate().is_err());
        result.session.member_id = None;
        result
            .session
            .granted_capabilities
            .push("workspace.admin".into());
        assert!(result.validate().is_err());
        result.session.granted_capabilities.pop();
        result.session.idle_expires_at_unix_ms += 1;
        assert!(result.validate().is_err());
        result.session.idle_expires_at_unix_ms -= 1;
        result.session.expires_at_unix_ms += 1;
        assert!(result.validate().is_err());
        result.session.expires_at_unix_ms -= 1;
        result.handshake_sequence = 0;
        assert!(result.validate().is_err());
    }
}
