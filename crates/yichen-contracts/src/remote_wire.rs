use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::validation::{validate_identifier, validate_namespace};
use crate::{
    ContractValidationError, ErrorEnvelope, PdiClientAuthenticationResult, PdiClientCompletion,
    PdiClientPresentation, PersonalDeviceLinkCredential, PersonalDeviceLinkCredentialPair,
    PersonalDeviceLinkInvitationPublic, PersonalDeviceLinkJoinProof, PersonalDeviceLinkReceipt,
    PersonalDeviceLinkRole, PersonalDeviceLinkSecret, PersonalTrustBundle,
    PersonalWorkspaceDescriptor, RemoteChallengeProof, RemoteHandshakeChallenge,
    RemoteHandshakeHello, RemoteHandshakeIntent, RemoteRequestEnvelope, RemoteRequestScope,
    RemoteResponseEnvelope, ServerMemberCard, ServerRegistrationApplication,
    ServerRegistrationApplicationStatus, ServerRegistrationPolicy,
    ServerRegistrationSubmissionResult, WorkspaceEntryKind, WorkspacePageDeclaration,
};

pub const REMOTE_WIRE_SCHEMA_VERSION: u16 = 1;
pub const REMOTE_AUTH_SESSION_SCHEMA_VERSION: u16 = 1;
pub const REMOTE_REGISTRATION_SECRET_MAX_CHARS: usize = 256;
pub const REMOTE_DEVICE_LICENSE_MAX_BASE64_BYTES: usize = 96 * 1024;
pub const REMOTE_SESSION_MAX_CAPABILITIES: usize = 64;
/// Leaves headroom for the authentication envelope inside the 192 KiB control frame.
pub const REMOTE_PERSONAL_TRUST_MAX_BUNDLE_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalTrustPresentation {
    pub workspace_descriptor: PersonalWorkspaceDescriptor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_bundle: Option<PersonalTrustBundle>,
}

impl PersonalTrustPresentation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.workspace_descriptor.validate()?;
        if let Some(bundle) = &self.trust_bundle {
            bundle.validate()?;
            if serde_json::to_vec(bundle).map_or(true, |bytes| {
                bytes.len() > REMOTE_PERSONAL_TRUST_MAX_BUNDLE_BYTES
            }) {
                return Err(ContractValidationError::new(
                    "trust_bundle",
                    "is too large for one bounded authentication exchange",
                ));
            }
            if bundle.person_id != self.workspace_descriptor.claims.person_id {
                return Err(ContractValidationError::new(
                    "trust_bundle.person_id",
                    "must match the presented personal workspace",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PersonalDeviceLinkBindingStage {
    InvitationIssued,
    ChallengeIssued,
    PeerAuthenticated,
    DeviceRegistered,
    IdentityAssociated,
    Confirmed,
    Revoked,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkStatus {
    pub link_id: String,
    pub host_stage: PersonalDeviceLinkBindingStage,
    pub joining_stage: PersonalDeviceLinkBindingStage,
    pub host_ready: bool,
    pub joining_ready: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub observed_at_unix_ms: u64,
}

impl PersonalDeviceLinkStatus {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("link_id", &self.link_id, 64)?;
        if self.observed_at_unix_ms == 0
            || self.host_ready != (self.host_stage == PersonalDeviceLinkBindingStage::Confirmed)
            || self.joining_ready
                != (self.joining_stage == PersonalDeviceLinkBindingStage::Confirmed)
        {
            return Err(ContractValidationError::new(
                "link_status",
                "ready flags must exactly reflect independently confirmed stages",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub const fn fully_ready(&self) -> bool {
        self.host_ready && self.joining_ready
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkEnrollmentBegin {
    pub invitation: PersonalDeviceLinkInvitationPublic,
    pub invitation_secret: PersonalDeviceLinkSecret,
    #[cfg_attr(feature = "typescript", ts(type = "string | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_password: Option<RemoteRegistrationSecret>,
    pub hello: RemoteHandshakeHello,
    pub joining_identity_public_key: String,
    pub joining_device_license_base64: String,
    pub joining_workspace_descriptor: PersonalWorkspaceDescriptor,
}

impl PersonalDeviceLinkEnrollmentBegin {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(password) = &self.join_password {
            password.validate()?;
        }
        self.invitation.validate()?;
        self.hello.validate()?;
        validate_lower_hex(
            "joining_identity_public_key",
            &self.joining_identity_public_key,
            64,
        )?;
        validate_bounded_base64(
            "joining_device_license_base64",
            &self.joining_device_license_base64,
        )?;
        self.joining_workspace_descriptor.validate()?;
        let descriptor = &self.joining_workspace_descriptor.claims;
        if self.hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
            || self.hello.target_workspace_id != self.invitation.claims.host_workspace_id
            || self.hello.person_id != descriptor.person_id
            || self.hello.device_id != descriptor.owner_device_id
            || descriptor.person_id == self.invitation.claims.host_person_id
            || descriptor.workspace_id == self.invitation.claims.host_workspace_id
        {
            return Err(ContractValidationError::new(
                "enrollment_binding",
                "must bind a distinct joining identity to the personal-link invitation",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkEnrollmentComplete {
    pub link_id: String,
    pub hello: RemoteHandshakeHello,
    pub challenge: RemoteHandshakeChallenge,
    pub challenge_proof: RemoteChallengeProof,
    pub join_proof: PersonalDeviceLinkJoinProof,
}

impl PersonalDeviceLinkEnrollmentComplete {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("link_id", &self.link_id, 64)?;
        self.hello.validate()?;
        self.challenge.validate()?;
        self.challenge_proof.validate()?;
        self.join_proof.validate()?;
        if self.hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
            || self.link_id != self.join_proof.claims.link_id
            || self.hello.handshake_id != self.challenge.handshake_id
            || self.hello.handshake_id != self.challenge_proof.handshake_id
            || self.hello.handshake_id != self.join_proof.claims.handshake_id
            || self.challenge.challenge_id != self.challenge_proof.challenge_id
            || self.challenge.challenge_id != self.join_proof.claims.challenge_id
            || self.hello.person_id != self.challenge_proof.person_id
            || self.hello.device_id != self.challenge_proof.device_id
            || self.hello.person_id != self.join_proof.claims.joining.person_id
            || self.hello.device_id != self.join_proof.claims.joining.device_id
        {
            return Err(ContractValidationError::new(
                "enrollment_transcript",
                "must describe one personal-link challenge transcript",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkEnrollmentResult {
    pub link_id: String,
    pub host_workspace_descriptor: PersonalWorkspaceDescriptor,
    pub host_credential: PersonalDeviceLinkCredential,
    pub status: PersonalDeviceLinkStatus,
}

impl PersonalDeviceLinkEnrollmentResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("link_id", &self.link_id, 64)?;
        self.host_workspace_descriptor.validate()?;
        self.host_credential.validate()?;
        self.status.validate()?;
        let credential = &self.host_credential.claims;
        let descriptor = &self.host_workspace_descriptor.claims;
        if credential.issuer_role != PersonalDeviceLinkRole::InvitationHost
            || credential.link_id != self.link_id
            || self.status.link_id != self.link_id
            || credential.issuer.person_id != descriptor.person_id
            || credential.issuer.device_id != descriptor.owner_device_id
            || credential.issuer.device_public_key != descriptor.owner_device_public_key
            || credential.issuer.workspace_id != descriptor.workspace_id
        {
            return Err(ContractValidationError::new(
                "enrollment_result",
                "host descriptor, credential, and stage must describe one link",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkEnrollmentCommit {
    pub link_id: String,
    pub joining_credential: PersonalDeviceLinkCredential,
    pub joining_receipt: PersonalDeviceLinkReceipt,
}

impl PersonalDeviceLinkEnrollmentCommit {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("link_id", &self.link_id, 64)?;
        self.joining_credential.validate()?;
        self.joining_receipt.validate()?;
        if self.joining_credential.claims.issuer_role != PersonalDeviceLinkRole::JoiningDevice
            || self.joining_credential.claims.link_id != self.link_id
            || self.joining_receipt.claims.link_id != self.link_id
            || self.joining_receipt.claims.local_role != PersonalDeviceLinkRole::JoiningDevice
            || self.joining_receipt.claims.local_credential_id
                != self.joining_credential.claims.credential_id
        {
            return Err(ContractValidationError::new(
                "enrollment_commit",
                "must carry the joining side credential and local binding receipt",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkEnrollmentCommitResult {
    pub credential_pair: PersonalDeviceLinkCredentialPair,
    pub host_receipt: PersonalDeviceLinkReceipt,
    pub joining_receipt: PersonalDeviceLinkReceipt,
    pub status: PersonalDeviceLinkStatus,
}

impl PersonalDeviceLinkEnrollmentCommitResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.credential_pair.validate()?;
        self.host_receipt.validate()?;
        self.joining_receipt.validate()?;
        self.status.validate()?;
        validate_link_receipt_pair_binding(
            &self.host_receipt,
            &self.credential_pair,
            PersonalDeviceLinkRole::InvitationHost,
        )?;
        validate_link_receipt_pair_binding(
            &self.joining_receipt,
            &self.credential_pair,
            PersonalDeviceLinkRole::JoiningDevice,
        )?;
        if self.status.link_id != self.credential_pair.link_id
            || self.host_receipt.claims.link_id != self.credential_pair.link_id
            || self.joining_receipt.claims.link_id != self.credential_pair.link_id
            || self.host_receipt.claims.local_role != PersonalDeviceLinkRole::InvitationHost
            || self.joining_receipt.claims.local_role != PersonalDeviceLinkRole::JoiningDevice
            || self.host_receipt.claims.credential_pair_sha256
                != self.joining_receipt.claims.credential_pair_sha256
            || !self.status.fully_ready()
        {
            return Err(ContractValidationError::new(
                "commit_result",
                "must contain independently confirmed receipts for one credential pair",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkAuthentication {
    pub hello: RemoteHandshakeHello,
    pub challenge: RemoteHandshakeChallenge,
    pub challenge_proof: RemoteChallengeProof,
    pub authenticating_identity_public_key: String,
    pub authenticating_device_license_base64: String,
    pub authenticating_workspace_descriptor: PersonalWorkspaceDescriptor,
    pub credential_pair: PersonalDeviceLinkCredentialPair,
    pub authenticating_receipt: PersonalDeviceLinkReceipt,
}

impl PersonalDeviceLinkAuthentication {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.hello.validate()?;
        self.challenge.validate()?;
        self.challenge_proof.validate()?;
        validate_lower_hex(
            "authenticating_identity_public_key",
            &self.authenticating_identity_public_key,
            64,
        )?;
        validate_bounded_base64(
            "authenticating_device_license_base64",
            &self.authenticating_device_license_base64,
        )?;
        self.authenticating_workspace_descriptor.validate()?;
        self.credential_pair.validate()?;
        self.authenticating_receipt.validate()?;
        validate_link_receipt_pair_binding(
            &self.authenticating_receipt,
            &self.credential_pair,
            self.authenticating_receipt.claims.local_role,
        )?;
        let descriptor = &self.authenticating_workspace_descriptor.claims;
        if self.hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
            || self.hello.handshake_id != self.challenge.handshake_id
            || self.hello.handshake_id != self.challenge_proof.handshake_id
            || self.challenge.challenge_id != self.challenge_proof.challenge_id
            || self.hello.person_id != self.challenge_proof.person_id
            || self.hello.device_id != self.challenge_proof.device_id
            || self.hello.person_id != descriptor.person_id
            || self.hello.device_id != descriptor.owner_device_id
            || self.authenticating_receipt.claims.link_id != self.credential_pair.link_id
            || self.authenticating_receipt.claims.local.person_id != self.hello.person_id
            || self.authenticating_receipt.claims.local.device_id != self.hello.device_id
            || self.authenticating_receipt.claims.local.workspace_id != descriptor.workspace_id
        {
            return Err(ContractValidationError::new(
                "link_authentication",
                "must bind one linked device, challenge, descriptor, and receipt",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkAuthenticationResult {
    pub session: RemoteAuthenticatedSession,
    pub workspace_page: WorkspacePageDeclaration,
    pub host_workspace_descriptor: PersonalWorkspaceDescriptor,
    pub host_receipt: PersonalDeviceLinkReceipt,
    pub authenticated_peer: crate::PersonalDeviceLinkEndpoint,
}

impl PersonalDeviceLinkAuthenticationResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        self.workspace_page.validate()?;
        self.host_workspace_descriptor.validate()?;
        self.host_receipt.validate()?;
        self.authenticated_peer.validate()?;
        if self.session.kind != RemoteAuthenticatedSessionKind::TrustedDevice
            || self.session.workspace_id != self.workspace_page.workspace_id
            || self.workspace_page.kind != WorkspaceEntryKind::TrustedDevice
            || self.host_workspace_descriptor.claims.workspace_id != self.session.workspace_id
            || self.host_receipt.claims.local.workspace_id != self.session.workspace_id
            || self.host_receipt.claims.peer != self.authenticated_peer
            || self.session.person_id != self.authenticated_peer.person_id
            || self.session.device_id != self.authenticated_peer.device_id
        {
            return Err(ContractValidationError::new(
                "link_authentication_result",
                "must bind the host receipt and descriptor to a trusted-device session",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteRegistrationPolicyGet {
    pub server_id: String,
    pub workspace_id: String,
}

impl RemoteRegistrationPolicyGet {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("server_id", &self.server_id)?;
        validate_identifier("workspace_id", &self.workspace_id)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RemoteRegistrationSecret(String);

impl RemoteRegistrationSecret {
    pub fn new(value: impl Into<String>) -> Result<Self, ContractValidationError> {
        let value = value.into();
        validate_registration_secret(&value)?;
        Ok(Self(value))
    }

    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_registration_secret(&self.0)
    }
}

impl fmt::Debug for RemoteRegistrationSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RemoteRegistrationSecret([REDACTED])")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
pub struct RemoteRegistrationSubmit {
    #[cfg_attr(feature = "typescript", ts(type = "string | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_password: Option<RemoteRegistrationSecret>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<crate::ServerAccountRegistration>,
    pub application: ServerRegistrationApplication,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteRegistrationSubmitWire {
    #[serde(default)]
    join_password: Option<RemoteRegistrationSecret>,
    #[serde(default)]
    registration_secret: Option<RemoteRegistrationSecret>,
    #[serde(default)]
    account: Option<crate::ServerAccountRegistration>,
    application: ServerRegistrationApplication,
}

impl<'de> Deserialize<'de> for RemoteRegistrationSubmit {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = RemoteRegistrationSubmitWire::deserialize(deserializer)?;
        if wire.join_password.is_some() && wire.registration_secret.is_some() {
            return Err(serde::de::Error::custom(
                "join_password and registration_secret cannot both be provided",
            ));
        }
        Ok(Self {
            join_password: wire.join_password.or(wire.registration_secret),
            account: wire.account,
            application: wire.application,
        })
    }
}

impl fmt::Debug for RemoteRegistrationSubmit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RemoteRegistrationSubmit")
            .field("join_password", &self.join_password)
            .field("account", &self.account)
            .field("application", &self.application)
            .finish()
    }
}

impl RemoteRegistrationSubmit {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(password) = &self.join_password {
            password.validate()?;
        }
        if let Some(account) = &self.account {
            account.validate()?;
        }
        self.application.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteAuthenticationComplete {
    pub hello: RemoteHandshakeHello,
    pub challenge: RemoteHandshakeChallenge,
    pub proof: RemoteChallengeProof,
    pub device_license_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_card: Option<ServerMemberCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_auth: Option<crate::ServerAccountAuthentication>,
    #[cfg_attr(feature = "typescript", ts(type = "string | null"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_password: Option<RemoteRegistrationSecret>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_trust: Option<PersonalTrustPresentation>,
}

impl RemoteAuthenticationComplete {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.hello.validate()?;
        if self.hello.intent == RemoteHandshakeIntent::Registration {
            return Err(ContractValidationError::new(
                "hello.intent",
                "registration uses the dedicated registration submission request",
            ));
        }
        self.challenge.validate()?;
        self.proof.validate()?;
        validate_bounded_base64("device_license_base64", &self.device_license_base64)?;
        if self.hello.handshake_id != self.challenge.handshake_id
            || self.hello.handshake_id != self.proof.handshake_id
            || self.challenge.challenge_id != self.proof.challenge_id
            || self.hello.person_id != self.proof.person_id
            || self.hello.device_id != self.proof.device_id
            || self.hello.target_workspace_id != self.challenge.workspace_id
        {
            return Err(ContractValidationError::new(
                "authentication_binding",
                "hello, challenge, and proof must describe one authentication transcript",
            ));
        }
        if let Some(card) = &self.member_card {
            if self.hello.intent != RemoteHandshakeIntent::MemberAuthentication {
                return Err(ContractValidationError::new(
                    "member_card",
                    "is only valid for server member authentication",
                ));
            }
            card.validate()?;
            if card.claims.person_id != self.hello.person_id
                || card.claims.workspace_id != self.challenge.workspace_id
                || card.claims.server_id != self.challenge.server_id
            {
                return Err(ContractValidationError::new(
                    "member_card",
                    "must belong to the authenticated person and target workspace",
                ));
            }
        }
        if let Some(account) = &self.account_auth {
            if self.hello.intent != RemoteHandshakeIntent::MemberAuthentication {
                return Err(ContractValidationError::new(
                    "account_auth",
                    "is only valid for server member authentication",
                ));
            }
            account.validate()?;
        }
        if let Some(password) = &self.join_password {
            if self.hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication {
                return Err(ContractValidationError::new(
                    "join_password",
                    "is only valid for personal-device authentication",
                ));
            }
            password.validate()?;
        }
        if let Some(presentation) = &self.personal_trust {
            if self.hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication {
                return Err(ContractValidationError::new(
                    "personal_trust",
                    "is only valid for personal-device authentication",
                ));
            }
            presentation.validate()?;
            if presentation.workspace_descriptor.claims.person_id != self.hello.person_id
                || presentation.workspace_descriptor.claims.owner_device_id != self.hello.device_id
            {
                return Err(ContractValidationError::new(
                    "personal_trust",
                    "must describe the authenticating personal device",
                ));
            }
        } else if self.hello.intent == RemoteHandshakeIntent::TrustedDeviceAuthentication {
            return Err(ContractValidationError::new(
                "personal_trust",
                "is required for personal-device authentication",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum RemoteAuthenticatedSessionKind {
    ServerMember,
    TrustedDevice,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteAuthenticatedSession {
    pub schema_version: u16,
    pub session_id: String,
    pub kind: RemoteAuthenticatedSessionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    pub workspace_id: String,
    pub person_id: String,
    pub device_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<String>,
    pub granted_capabilities: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub policy_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub idle_expires_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl RemoteAuthenticatedSession {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != REMOTE_AUTH_SESSION_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_identifier("session_id", &self.session_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_identifier("person_id", &self.person_id)?;
        validate_identifier("device_id", &self.device_id)?;
        match self.kind {
            RemoteAuthenticatedSessionKind::ServerMember => {
                validate_identifier(
                    "server_id",
                    self.server_id.as_deref().ok_or_else(|| {
                        ContractValidationError::new(
                            "server_id",
                            "is required for a server member session",
                        )
                    })?,
                )?;
                validate_identifier(
                    "member_id",
                    self.member_id.as_deref().ok_or_else(|| {
                        ContractValidationError::new(
                            "member_id",
                            "is required for a server member session",
                        )
                    })?,
                )?;
            }
            RemoteAuthenticatedSessionKind::TrustedDevice => {
                if self.server_id.is_some() || self.member_id.is_some() {
                    return Err(ContractValidationError::new(
                        "server_id",
                        "trusted-device sessions do not carry server membership identifiers",
                    ));
                }
            }
        }
        validate_capabilities(&self.granted_capabilities)?;
        if self.policy_generation == 0
            || self.created_at_unix_ms == 0
            || self.idle_expires_at_unix_ms <= self.created_at_unix_ms
            || self.expires_at_unix_ms < self.idle_expires_at_unix_ms
        {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must describe a live bounded session",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteAuthenticationResult {
    pub session: RemoteAuthenticatedSession,
    pub workspace_page: WorkspacePageDeclaration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_card: Option<ServerMemberCard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_grant: Option<crate::ServerAccountGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_role_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_role_display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub personal_trust_bundle: Option<PersonalTrustBundle>,
}

impl RemoteAuthenticationResult {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.session.validate()?;
        if let Some(grant) = &self.account_grant {
            grant.validate()?;
            if self.session.kind != RemoteAuthenticatedSessionKind::ServerMember
                || self.session.member_id.as_deref() != Some(grant.member_id.as_str())
            {
                return Err(ContractValidationError::new(
                    "account_grant",
                    "must describe the established member account",
                ));
            }
            if self
                .member_card
                .as_ref()
                .and_then(|card| card.claims.account_authorization.as_ref())
                .is_none_or(|authorization| {
                    authorization.grant_id != grant.grant_id
                        || authorization.credential_generation != grant.credential_generation
                })
            {
                return Err(ContractValidationError::new(
                    "account_grant",
                    "must match the member card authorization",
                ));
            }
        }
        self.workspace_page.validate()?;
        if self.workspace_page.workspace_id != self.session.workspace_id {
            return Err(ContractValidationError::new(
                "workspace_page.workspace_id",
                "must match the established session",
            ));
        }
        match self.session.kind {
            RemoteAuthenticatedSessionKind::ServerMember => {
                if self.workspace_page.kind != WorkspaceEntryKind::Server {
                    return Err(ContractValidationError::new(
                        "workspace_page.kind",
                        "must be a server workspace for a member session",
                    ));
                }
                if self.personal_trust_bundle.is_some() {
                    return Err(ContractValidationError::new(
                        "personal_trust_bundle",
                        "is only valid for a trusted-device session",
                    ));
                }
            }
            RemoteAuthenticatedSessionKind::TrustedDevice => {
                if self.workspace_page.kind != WorkspaceEntryKind::TrustedDevice {
                    return Err(ContractValidationError::new(
                        "workspace_page.kind",
                        "must be a trusted-device workspace",
                    ));
                }
            }
        }
        if self.member_role_id.is_some() != self.member_role_display_name.is_some() {
            return Err(ContractValidationError::new(
                "member_role_id",
                "role ID and display name must be present together",
            ));
        }
        match self.session.kind {
            RemoteAuthenticatedSessionKind::ServerMember => {
                let role_id = self.member_role_id.as_deref().ok_or_else(|| {
                    ContractValidationError::new(
                        "member_role_id",
                        "is required for a server member session",
                    )
                })?;
                validate_identifier("member_role_id", role_id)?;
                let display_name = self.member_role_display_name.as_deref().ok_or_else(|| {
                    ContractValidationError::new(
                        "member_role_display_name",
                        "is required for a server member session",
                    )
                })?;
                if display_name.is_empty()
                    || display_name.chars().count() > 128
                    || display_name.chars().any(char::is_control)
                {
                    return Err(ContractValidationError::new(
                        "member_role_display_name",
                        "must contain bounded visible text",
                    ));
                }
            }
            RemoteAuthenticatedSessionKind::TrustedDevice => {
                if self.member_role_id.is_some() {
                    return Err(ContractValidationError::new(
                        "member_role_id",
                        "trusted-device sessions do not carry server roles",
                    ));
                }
                let bundle = self.personal_trust_bundle.as_ref().ok_or_else(|| {
                    ContractValidationError::new(
                        "personal_trust_bundle",
                        "is required for a trusted-device session",
                    )
                })?;
                bundle.validate()?;
                if serde_json::to_vec(bundle).map_or(true, |bytes| {
                    bytes.len() > REMOTE_PERSONAL_TRUST_MAX_BUNDLE_BYTES
                }) {
                    return Err(ContractValidationError::new(
                        "personal_trust_bundle",
                        "is too large for one bounded authentication exchange",
                    ));
                }
                if bundle.person_id != self.session.person_id {
                    return Err(ContractValidationError::new(
                        "personal_trust_bundle.person_id",
                        "must match the trusted-device session",
                    ));
                }
            }
        }
        if let Some(card) = &self.member_card {
            card.validate()?;
            if self.session.kind != RemoteAuthenticatedSessionKind::ServerMember
                || Some(card.claims.server_id.as_str()) != self.session.server_id.as_deref()
                || Some(card.claims.member_id.as_str()) != self.session.member_id.as_deref()
                || card.claims.workspace_id != self.session.workspace_id
                || card.claims.person_id != self.session.person_id
                || self.member_role_id.as_deref() != Some(card.claims.primary_role_id.as_str())
            {
                return Err(ContractValidationError::new(
                    "member_card",
                    "must match the established server member session",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceApprovalPending {
    pub application_id: String,
    pub workspace_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub requested_at_unix_ms: u64,
}

impl PersonalDeviceApprovalPending {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("application_id", &self.application_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.requested_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "requested_at_unix_ms",
                "must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteMembershipPending {
    pub application_id: String,
    pub server_id: String,
    pub workspace_id: String,
    pub status: ServerRegistrationApplicationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub poll_after_unix_ms: Option<u64>,
}

impl RemoteMembershipPending {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("application_id", &self.application_id)?;
        validate_identifier("server_id", &self.server_id)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        if !matches!(
            self.status,
            ServerRegistrationApplicationStatus::Submitted
                | ServerRegistrationApplicationStatus::PendingReview
        ) {
            return Err(ContractValidationError::new(
                "status",
                "must represent a pending membership application",
            ));
        }
        if self.poll_after_unix_ms == Some(0) {
            return Err(ContractValidationError::new(
                "poll_after_unix_ms",
                "must not be zero when present",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteWireRequest {
    PdiClientBegin {
        client_version: String,
        hello: Box<RemoteHandshakeHello>,
        credential: Box<PdiClientPresentation>,
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        desired_online_ttl_ms: u64,
    },
    PdiClientComplete {
        client_version: String,
        completion: Box<PdiClientCompletion>,
    },
    RegistrationPolicyGet {
        request: Box<RemoteRegistrationPolicyGet>,
    },
    RegistrationSubmit {
        submission: Box<RemoteRegistrationSubmit>,
    },
    AuthenticationBegin {
        hello: Box<RemoteHandshakeHello>,
    },
    AuthenticationComplete {
        completion: Box<RemoteAuthenticationComplete>,
    },
    PersonalDeviceLinkEnrollmentBegin {
        request: Box<PersonalDeviceLinkEnrollmentBegin>,
    },
    PersonalDeviceLinkEnrollmentComplete {
        completion: Box<PersonalDeviceLinkEnrollmentComplete>,
    },
    PersonalDeviceLinkEnrollmentCommit {
        commit: Box<PersonalDeviceLinkEnrollmentCommit>,
    },
    PersonalDeviceLinkAuthentication {
        authentication: Box<PersonalDeviceLinkAuthentication>,
    },
    Session {
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        request: Box<RemoteRequestEnvelope<Value>>,
    },
}

impl RemoteWireRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::PdiClientBegin {
                client_version,
                hello,
                credential,
                desired_online_ttl_ms,
            } => {
                crate::validate_pdi_client_version(client_version)?;
                if client_version != &credential.client_version {
                    return Err(ContractValidationError::new(
                        "client_version",
                        "must match the client presentation",
                    ));
                }
                crate::validate_pdi_client_begin(hello, credential, *desired_online_ttl_ms)
            }
            Self::PdiClientComplete {
                client_version,
                completion,
            } => {
                crate::validate_pdi_client_version(client_version)?;
                if client_version != &completion.credential.client_version {
                    return Err(ContractValidationError::new(
                        "client_version",
                        "must match the client presentation",
                    ));
                }
                completion.validate()
            }
            Self::RegistrationPolicyGet { request } => request.validate(),
            Self::RegistrationSubmit { submission } => submission.validate(),
            Self::AuthenticationBegin { hello } => {
                hello.validate()?;
                if hello.intent == RemoteHandshakeIntent::Registration {
                    return Err(ContractValidationError::new(
                        "hello.intent",
                        "registration uses the dedicated registration submission request",
                    ));
                }
                Ok(())
            }
            Self::AuthenticationComplete { completion } => completion.validate(),
            Self::PersonalDeviceLinkEnrollmentBegin { request } => request.validate(),
            Self::PersonalDeviceLinkEnrollmentComplete { completion } => completion.validate(),
            Self::PersonalDeviceLinkEnrollmentCommit { commit } => commit.validate(),
            Self::PersonalDeviceLinkAuthentication { authentication } => authentication.validate(),
            Self::Session { request } => {
                request.validate_wire_size()?;
                if !matches!(request.scope, RemoteRequestScope::Session { .. }) {
                    return Err(ContractValidationError::new(
                        "request.scope",
                        "wire session requests require an established short-term session",
                    ));
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteWireResponse {
    PdiClientChallenge {
        client_version: String,
        challenge: Box<RemoteHandshakeChallenge>,
        capabilities: Vec<String>,
    },
    PdiClientAuthenticated {
        client_version: String,
        result: Box<PdiClientAuthenticationResult>,
    },
    RegistrationPolicy {
        policy: Box<ServerRegistrationPolicy>,
    },
    Challenge {
        challenge: Box<RemoteHandshakeChallenge>,
    },
    RegistrationResult {
        result: Box<ServerRegistrationSubmissionResult>,
    },
    MembershipPending {
        pending: Box<RemoteMembershipPending>,
    },
    PersonalDeviceApprovalPending {
        pending: Box<PersonalDeviceApprovalPending>,
    },
    AuthenticationResult {
        result: Box<RemoteAuthenticationResult>,
    },
    PersonalDeviceLinkEnrollmentResult {
        result: Box<PersonalDeviceLinkEnrollmentResult>,
    },
    PersonalDeviceLinkEnrollmentCommitResult {
        result: Box<PersonalDeviceLinkEnrollmentCommitResult>,
    },
    PersonalDeviceLinkAuthenticationResult {
        result: Box<PersonalDeviceLinkAuthenticationResult>,
    },
    Session {
        #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
        response: Box<RemoteResponseEnvelope<Value>>,
    },
    Failure {
        error: Box<ErrorEnvelope>,
    },
}

impl RemoteWireResponse {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::PdiClientChallenge {
                client_version,
                challenge,
                capabilities,
            } => {
                crate::validate_pdi_client_capabilities_for_version(client_version, capabilities)?;
                challenge.validate()?;
                if challenge.protocol_version != crate::REMOTE_PROTOCOL_SUPPORT.current
                    || challenge
                        .expires_at_unix_ms
                        .saturating_sub(challenge.issued_at_unix_ms)
                        > crate::PDI_CLIENT_CLOCK_SKEW_MS
                {
                    return Err(ContractValidationError::new(
                        "challenge",
                        "must expire within two minutes",
                    ));
                }
                Ok(())
            }
            Self::PdiClientAuthenticated {
                client_version,
                result,
            } => {
                result.validate_for_version(client_version)
            }
            Self::RegistrationPolicy { policy } => policy.validate(),
            Self::Challenge { challenge } => challenge.validate(),
            Self::RegistrationResult { result } => validate_registration_result(result),
            Self::MembershipPending { pending } => pending.validate(),
            Self::PersonalDeviceApprovalPending { pending } => pending.validate(),
            Self::AuthenticationResult { result } => result.validate(),
            Self::PersonalDeviceLinkEnrollmentResult { result } => result.validate(),
            Self::PersonalDeviceLinkEnrollmentCommitResult { result } => result.validate(),
            Self::PersonalDeviceLinkAuthenticationResult { result } => result.validate(),
            Self::Session { response } => response.validate(),
            Self::Failure { error } => error.validate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteWireRequestEnvelope {
    pub schema_version: u16,
    pub message_id: String,
    pub request: RemoteWireRequest,
}

impl RemoteWireRequestEnvelope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_wire_header(self.schema_version, &self.message_id)?;
        self.request.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct RemoteWireResponseEnvelope {
    pub schema_version: u16,
    pub message_id: String,
    pub response: RemoteWireResponse,
}

impl RemoteWireResponseEnvelope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_wire_header(self.schema_version, &self.message_id)?;
        self.response.validate()
    }
}

fn validate_wire_header(
    schema_version: u16,
    message_id: &str,
) -> Result<(), ContractValidationError> {
    if schema_version != REMOTE_WIRE_SCHEMA_VERSION {
        return Err(ContractValidationError::new(
            "schema_version",
            "is not supported",
        ));
    }
    validate_identifier("message_id", message_id)
}

fn validate_registration_result(
    result: &ServerRegistrationSubmissionResult,
) -> Result<(), ContractValidationError> {
    if let Some(grant) = &result.account_grant {
        grant.validate()?;
        if result.application_id.is_none()
            || result.status != ServerRegistrationApplicationStatus::PendingReview
        {
            return Err(ContractValidationError::new(
                "account_grant",
                "requires a pending account registration application",
            ));
        }
    }
    if let Some(application_id) = &result.application_id {
        validate_identifier("application_id", application_id)?;
    }
    if result.retry_after_unix_ms == Some(0) {
        return Err(ContractValidationError::new(
            "retry_after_unix_ms",
            "must not be zero when present",
        ));
    }
    Ok(())
}

fn validate_registration_secret(value: &str) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0
        || chars > REMOTE_REGISTRATION_SECRET_MAX_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ContractValidationError::new(
            "registration_secret",
            "must contain bounded non-control text",
        ));
    }
    Ok(())
}

fn validate_bounded_base64(
    field: &'static str,
    value: &str,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > REMOTE_DEVICE_LICENSE_MAX_BASE64_BYTES
        || !value.is_ascii()
        || value.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded unpadded base64url data",
        ));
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
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || value.bytes().all(|byte| byte == b'0')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain non-zero lowercase hexadecimal characters",
        ));
    }
    Ok(())
}

fn validate_link_receipt_pair_binding(
    receipt: &PersonalDeviceLinkReceipt,
    pair: &PersonalDeviceLinkCredentialPair,
    role: PersonalDeviceLinkRole,
) -> Result<(), ContractValidationError> {
    let (local, peer) = match role {
        PersonalDeviceLinkRole::InvitationHost => (&pair.host_credential, &pair.joining_credential),
        PersonalDeviceLinkRole::JoiningDevice => (&pair.joining_credential, &pair.host_credential),
    };
    if receipt.claims.local_role != role
        || receipt.claims.purpose != local.claims.purpose
        || receipt.claims.link_id != pair.link_id
        || receipt.claims.local != local.claims.issuer
        || receipt.claims.peer != local.claims.peer
        || receipt.claims.local_credential_id != local.claims.credential_id
        || receipt.claims.peer_credential_id != peer.claims.credential_id
    {
        return Err(ContractValidationError::new(
            "link_receipt",
            "must bind the selected side of the credential pair",
        ));
    }
    Ok(())
}

fn validate_capabilities(capabilities: &[String]) -> Result<(), ContractValidationError> {
    if capabilities.is_empty() || capabilities.len() > REMOTE_SESSION_MAX_CAPABILITIES {
        return Err(ContractValidationError::new(
            "granted_capabilities",
            "must contain a bounded non-empty capability set",
        ));
    }
    let mut previous = None;
    for capability in capabilities {
        validate_namespace("granted_capabilities", capability)?;
        if previous.is_some_and(|value: &String| value >= capability) {
            return Err(ContractValidationError::new(
                "granted_capabilities",
                "must be sorted and unique",
            ));
        }
        previous = Some(capability);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::{
        ErrorCategory, ErrorSeverity, REMOTE_PROTOCOL_CURRENT_VERSION, Retryability, TraceContext,
        WORKSPACE_PAGE_SCHEMA_VERSION,
    };

    use super::*;

    #[test]
    fn personal_link_enrollment_password_is_optional_bounded_and_redacted() {
        let mut wire = json!({
            "invitation": {
                "claims": {
                    "schema_version": 2,
                    "purpose": "same_human_personal_device",
                    "invitation_id": "1".repeat(32),
                    "link_id": "2".repeat(64),
                    "host_person_id": "3".repeat(64),
                    "host_identity_public_key": "4".repeat(64),
                    "host_device_id": "5".repeat(32),
                    "host_device_public_key": "6".repeat(64),
                    "host_workspace_id": "host-workspace",
                    "display_name": "Host",
                    "candidate_addresses": ["https://192.0.2.1:28450"],
                    "tls_certificate_der_base64": "AA",
                    "tls_certificate_sha256": "7".repeat(64),
                    "host_device_license_base64": "AA",
                    "invitation_secret_sha256": "8".repeat(64),
                    "issued_at_unix_ms": 1,
                    "expires_at_unix_ms": 100
                },
                "host_device_signature": "9".repeat(128)
            },
            "invitation_secret": "a".repeat(64),
            "hello": {
                "protocol_support": {
                    "minimum": REMOTE_PROTOCOL_CURRENT_VERSION,
                    "current": REMOTE_PROTOCOL_CURRENT_VERSION
                },
                "trace": TraceContext::root(
                    "0123456789abcdef0123456789abcdef", "0123456789abcdef"
                ).expect("trace"),
                "handshake_id": "handshake-01",
                "target_workspace_id": "host-workspace",
                "person_id": "b".repeat(64),
                "device_id": "c".repeat(32),
                "intent": "trusted_device_authentication",
                "requested_capabilities": ["workspace.page.get"],
                "client_nonce": "d".repeat(64),
                "client_time_unix_ms": 1
            },
            "joining_identity_public_key": "e".repeat(64),
            "joining_device_license_base64": "AA",
            "joining_workspace_descriptor": {
                "claims": {
                    "schema_version": 1,
                    "descriptor_id": "1".repeat(64),
                    "person_id": "b".repeat(64),
                    "owner_device_id": "c".repeat(32),
                    "owner_device_public_key": "f".repeat(64),
                    "workspace_id": "joining-workspace",
                    "display_name": "Joining",
                    "tls_certificate_der_base64": "AA",
                    "tls_certificate_sha256": "2".repeat(64),
                    "candidate_addresses": ["https://192.0.2.2:28450"],
                    "revision": 1,
                    "updated_at_unix_ms": 1
                },
                "owner_device_signature": "3".repeat(128)
            }
        });
        let without: PersonalDeviceLinkEnrollmentBegin =
            serde_json::from_value(wire.clone()).expect("legacy password-free wire");
        without.validate().expect("valid enrollment");
        assert!(without.join_password.is_none());
        assert!(
            serde_json::to_value(&without)
                .expect("wire")
                .get("join_password")
                .is_none()
        );

        wire["join_password"] = json!("private-join-password");
        let with: PersonalDeviceLinkEnrollmentBegin =
            serde_json::from_value(wire.clone()).expect("password wire");
        with.validate().expect("valid password");
        assert_eq!(
            with.join_password
                .as_ref()
                .expect("enrollment password preserved")
                .expose(),
            "private-join-password"
        );
        assert!(!format!("{with:?}").contains("private-join-password"));
        assert_eq!(serde_json::to_value(&with).expect("wire"), wire);

        for invalid in [
            String::new(),
            "x".repeat(REMOTE_REGISTRATION_SECRET_MAX_CHARS + 1),
        ] {
            wire["join_password"] = json!(invalid);
            let invalid: PersonalDeviceLinkEnrollmentBegin =
                serde_json::from_value(wire.clone()).expect("deserializable invalid password");
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn registration_secret_is_request_only_and_redacted_from_debug() {
        let secret = RemoteRegistrationSecret::new("join-only-secret").expect("secret");
        assert!(!format!("{secret:?}").contains("join-only-secret"));
        let request_json = serde_json::to_string(&secret).expect("request secret");
        assert_eq!(request_json, "\"join-only-secret\"");
    }

    #[test]
    fn every_response_shape_excludes_password_and_registration_secrets() {
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        let error = ErrorEnvelope::new(
            "remote.invalid_request",
            ErrorCategory::Validation,
            "error.remote.invalid_request",
            Retryability::Never,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("error");
        let responses = [
            RemoteWireResponse::Failure {
                error: Box::new(error),
            },
            RemoteWireResponse::MembershipPending {
                pending: Box::new(RemoteMembershipPending {
                    application_id: "application-01".into(),
                    server_id: "server-01".into(),
                    workspace_id: "workspace-01".into(),
                    status: ServerRegistrationApplicationStatus::PendingReview,
                    poll_after_unix_ms: Some(2_000),
                }),
            },
            RemoteWireResponse::Session {
                response: Box::new(RemoteResponseEnvelope {
                    protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
                    trace,
                    request_id: "request-01".into(),
                    server_time_unix_ms: 1_000,
                    outcome: crate::RemoteResponseOutcome::Succeeded { data: json!({}) },
                    idempotency: None,
                }),
            },
        ];
        for response in responses {
            response.validate().expect("valid response");
            let json = serde_json::to_string(&response).expect("response JSON");
            for forbidden in [
                "password",
                "passphrase",
                "registration_secret",
                "entry_secret",
                "invitation_secret",
                "private_key",
                "identity_package",
                "database",
            ] {
                assert!(!json.contains(forbidden), "response leaked {forbidden}");
            }
        }
    }

    #[test]
    fn authentication_result_binds_session_to_workspace_page() {
        let result = RemoteAuthenticationResult {
            account_grant: None,
            session: RemoteAuthenticatedSession {
                schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
                session_id: "session-01".into(),
                kind: RemoteAuthenticatedSessionKind::TrustedDevice,
                server_id: None,
                workspace_id: "workspace-01".into(),
                person_id: "1".repeat(64),
                device_id: "2".repeat(32),
                member_id: None,
                granted_capabilities: vec!["workspace.read".into()],
                policy_generation: 1,
                created_at_unix_ms: 1_000,
                idle_expires_at_unix_ms: 2_000,
                expires_at_unix_ms: 3_000,
            },
            workspace_page: WorkspacePageDeclaration {
                public_description: None,
                schema_version: WORKSPACE_PAGE_SCHEMA_VERSION,
                workspace_id: "workspace-01".into(),
                display_name: "Trusted device".into(),
                kind: WorkspaceEntryKind::TrustedDevice,
                fixed_modules: Vec::new(),
                components: Vec::new(),
                channels: Vec::new(),
                missing_components: Vec::new(),
            },
            member_card: None,
            member_role_id: None,
            member_role_display_name: None,
            personal_trust_bundle: Some(PersonalTrustBundle {
                schema_version: crate::PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                person_id: "1".repeat(64),
                trust_root_device_id: "2".repeat(32),
                device_licenses: vec![crate::PersonalDeviceLicenseRecord {
                    person_id: "1".repeat(64),
                    device_id: "2".repeat(32),
                    device_public_key: "3".repeat(64),
                    device_name: "Test device".into(),
                    device_license_base64: "AA".into(),
                }],
                proofs: Vec::new(),
                revocations: Vec::new(),
                workspace_descriptors: vec![PersonalWorkspaceDescriptor {
                    claims: crate::PersonalWorkspaceDescriptorClaims {
                        schema_version: crate::PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                        descriptor_id: "4".repeat(64),
                        person_id: "1".repeat(64),
                        owner_device_id: "2".repeat(32),
                        owner_device_public_key: "3".repeat(64),
                        workspace_id: "workspace-01".into(),
                        display_name: "Trusted device".into(),
                        tls_certificate_der_base64: "AA".into(),
                        tls_certificate_sha256: "5".repeat(64),
                        candidate_addresses: vec!["https://192.0.2.1:28450".into()],
                        revision: 1,
                        updated_at_unix_ms: 1,
                    },
                    owner_device_signature: "6".repeat(128),
                }],
            }),
        };
        result.validate().expect("bound result");
    }

    #[test]
    fn session_wire_variant_cannot_carry_a_pre_session_request() {
        let request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            request_id: "request-01".into(),
            workspace_id: "workspace-01".into(),
            scope: RemoteRequestScope::PreSession,
            operation: "workspace.page.read".into(),
            effect: crate::RemoteRequestEffect::ReadOnly,
            client_time_unix_ms: 1_000,
            payload: json!({}),
            idempotency: None,
        };
        let wire = RemoteWireRequest::Session {
            request: Box::new(request),
        };
        assert_eq!(
            wire.validate()
                .expect_err("pre-session scope must use a dedicated wire request")
                .field(),
            "request.scope"
        );
    }
}
