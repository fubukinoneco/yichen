use serde::{Deserialize, Serialize};

use crate::validation::validate_identifier;
use crate::{ContractValidationError, PersonalDeviceLinkPurpose};

pub const TRUSTED_DEVICE_GRANT_SCHEMA_VERSION: u16 = 1;
pub const TRUSTED_DEVICE_MAX_CAPABILITIES: usize = 8;
pub const PERSONAL_DEVICE_TRUST_SCHEMA_VERSION: u16 = 1;
pub const PERSONAL_DEVICE_LINK_SCHEMA_VERSION: u16 = 2;
pub const PERSONAL_TRUST_MAX_DEVICE_LICENSES: usize = 32;
pub const PERSONAL_TRUST_MAX_PROOFS: usize = 256;
pub const PERSONAL_TRUST_MAX_REVOCATIONS: usize = 256;
pub const PERSONAL_TRUST_MAX_WORKSPACE_DESCRIPTORS: usize = 32;
pub const PERSONAL_TRUST_MAX_SUPERSEDED_REVOCATIONS: usize = 32;
pub const PERSONAL_TRUST_MAX_REVOKED_PROOFS: usize = 64;
pub const PERSONAL_TRUST_MAX_CANDIDATE_ADDRESSES: usize = 8;
pub const PERSONAL_TRUST_MAX_DEVICE_LICENSE_BASE64_CHARS: usize = 128 * 1024;
pub const PERSONAL_TRUST_MAX_BUNDLE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TrustedDeviceCapability {
    ViewPersonalWorkspace,
    ReadPersonalResources,
    SubmitPersonalOperations,
    CreateExplicitTransferTask,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TrustedDeviceGrantClaims {
    pub schema_version: u16,
    pub person_id: String,
    pub issuer_device_id: String,
    pub issuer_device_public_key: String,
    pub target_device_id: String,
    pub target_device_public_key: String,
    pub target_device_name: String,
    pub capabilities: Vec<TrustedDeviceCapability>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl TrustedDeviceGrantClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != TRUSTED_DEVICE_GRANT_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("issuer_device_id", &self.issuer_device_id, 32)?;
        validate_lower_hex(
            "issuer_device_public_key",
            &self.issuer_device_public_key,
            64,
        )?;
        validate_lower_hex("target_device_id", &self.target_device_id, 32)?;
        validate_lower_hex(
            "target_device_public_key",
            &self.target_device_public_key,
            64,
        )?;
        validate_visible("target_device_name", &self.target_device_name, 128)?;
        if self.issuer_device_id == self.target_device_id
            || self.issuer_device_public_key == self.target_device_public_key
        {
            return Err(ContractValidationError::new(
                "target_device_id",
                "must describe another formal device",
            ));
        }
        if self.capabilities.is_empty() || self.capabilities.len() > TRUSTED_DEVICE_MAX_CAPABILITIES
        {
            return Err(ContractValidationError::new(
                "capabilities",
                "must contain a bounded capability set",
            ));
        }
        let mut previous = None;
        for capability in &self.capabilities {
            let rank = capability_rank(*capability);
            if previous.is_some_and(|value| value >= rank) {
                return Err(ContractValidationError::new(
                    "capabilities",
                    "must be sorted and unique",
                ));
            }
            previous = Some(rank);
        }
        if self.issued_at_unix_ms == 0 || self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero issue time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct TrustedDeviceGrant {
    pub claims: TrustedDeviceGrantClaims,
    pub issuer_device_signature: String,
}

impl TrustedDeviceGrant {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex(
            "issuer_device_signature",
            &self.issuer_device_signature,
            128,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PersonalDeviceLinkRole {
    InvitationHost,
    JoiningDevice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum PersonalDeviceLinkReceiptStage {
    IdentityAssociated,
}

/// One independently registered side of a same-human personal-device link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkEndpoint {
    pub person_id: String,
    pub identity_public_key: String,
    pub device_id: String,
    pub device_public_key: String,
    pub workspace_id: String,
}

impl PersonalDeviceLinkEndpoint {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("identity_public_key", &self.identity_public_key, 64)?;
        validate_lower_hex("device_id", &self.device_id, 32)?;
        validate_lower_hex("device_public_key", &self.device_public_key, 64)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        if self.identity_public_key == self.device_public_key {
            return Err(ContractValidationError::new(
                "device_public_key",
                "must be distinct from the identity root key",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkJoinProofClaims {
    pub schema_version: u16,
    pub purpose: PersonalDeviceLinkPurpose,
    pub invitation_id: String,
    pub link_id: String,
    pub host: PersonalDeviceLinkEndpoint,
    pub joining: PersonalDeviceLinkEndpoint,
    pub handshake_id: String,
    pub challenge_id: String,
    pub client_nonce: String,
    pub server_nonce: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub signed_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl PersonalDeviceLinkJoinProofClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_link_header(self.schema_version, &self.invitation_id, &self.link_id)?;
        validate_distinct_endpoints(&self.host, &self.joining)?;
        validate_identifier("handshake_id", &self.handshake_id)?;
        validate_identifier("challenge_id", &self.challenge_id)?;
        validate_lower_hex("client_nonce", &self.client_nonce, 64)?;
        validate_lower_hex("server_nonce", &self.server_nonce, 64)?;
        if self.signed_at_unix_ms == 0 || self.expires_at_unix_ms <= self.signed_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero signature time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkJoinProof {
    pub claims: PersonalDeviceLinkJoinProofClaims,
    pub joining_device_signature: String,
}

impl PersonalDeviceLinkJoinProof {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex(
            "joining_device_signature",
            &self.joining_device_signature,
            128,
        )
    }
}

/// A device-signed, direction-specific credential. A usable link contains one credential from
/// each side with reversed endpoints and the same enrollment transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkCredentialClaims {
    pub schema_version: u16,
    pub purpose: PersonalDeviceLinkPurpose,
    pub credential_id: String,
    pub invitation_id: String,
    pub link_id: String,
    pub issuer_role: PersonalDeviceLinkRole,
    pub issuer: PersonalDeviceLinkEndpoint,
    pub peer: PersonalDeviceLinkEndpoint,
    pub handshake_id: String,
    pub challenge_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub issued_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl PersonalDeviceLinkCredentialClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_link_header(self.schema_version, &self.invitation_id, &self.link_id)?;
        validate_lower_hex("credential_id", &self.credential_id, 64)?;
        validate_distinct_endpoints(&self.issuer, &self.peer)?;
        validate_identifier("handshake_id", &self.handshake_id)?;
        validate_identifier("challenge_id", &self.challenge_id)?;
        if self.issued_at_unix_ms == 0 || self.expires_at_unix_ms <= self.issued_at_unix_ms {
            return Err(ContractValidationError::new(
                "expires_at_unix_ms",
                "must be later than a non-zero issue time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkCredential {
    pub claims: PersonalDeviceLinkCredentialClaims,
    pub issuer_device_signature: String,
}

impl PersonalDeviceLinkCredential {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex(
            "issuer_device_signature",
            &self.issuer_device_signature,
            128,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkCredentialPair {
    pub link_id: String,
    pub host_device_license_base64: String,
    pub joining_device_license_base64: String,
    pub host_credential: PersonalDeviceLinkCredential,
    pub joining_credential: PersonalDeviceLinkCredential,
}

impl PersonalDeviceLinkCredentialPair {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("link_id", &self.link_id, 64)?;
        validate_base64url(
            "host_device_license_base64",
            &self.host_device_license_base64,
            PERSONAL_TRUST_MAX_DEVICE_LICENSE_BASE64_CHARS,
        )?;
        validate_base64url(
            "joining_device_license_base64",
            &self.joining_device_license_base64,
            PERSONAL_TRUST_MAX_DEVICE_LICENSE_BASE64_CHARS,
        )?;
        self.host_credential.validate()?;
        self.joining_credential.validate()?;
        let host = &self.host_credential.claims;
        let joining = &self.joining_credential.claims;
        if host.issuer_role != PersonalDeviceLinkRole::InvitationHost
            || joining.issuer_role != PersonalDeviceLinkRole::JoiningDevice
            || host.purpose != joining.purpose
            || host.link_id != self.link_id
            || joining.link_id != self.link_id
            || host.invitation_id != joining.invitation_id
            || host.handshake_id != joining.handshake_id
            || host.challenge_id != joining.challenge_id
            || host.issuer != joining.peer
            || host.peer != joining.issuer
            || host.credential_id == joining.credential_id
        {
            return Err(ContractValidationError::new(
                "credential_pair",
                "must contain reversed host and joining credentials for one transcript",
            ));
        }
        Ok(())
    }
}

/// Local completion receipt created only after the existing native-principal association commits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkReceiptClaims {
    pub schema_version: u16,
    pub purpose: PersonalDeviceLinkPurpose,
    pub receipt_id: String,
    pub link_id: String,
    pub local_role: PersonalDeviceLinkRole,
    pub stage: PersonalDeviceLinkReceiptStage,
    pub local: PersonalDeviceLinkEndpoint,
    pub peer: PersonalDeviceLinkEndpoint,
    pub local_credential_id: String,
    pub peer_credential_id: String,
    pub credential_pair_sha256: String,
    pub ready: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub relationship_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub governance_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_scope_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

impl PersonalDeviceLinkReceiptClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.schema_version != PERSONAL_DEVICE_LINK_SCHEMA_VERSION {
            return Err(ContractValidationError::new(
                "schema_version",
                "is not supported",
            ));
        }
        validate_lower_hex("receipt_id", &self.receipt_id, 64)?;
        validate_lower_hex("link_id", &self.link_id, 64)?;
        validate_distinct_endpoints(&self.local, &self.peer)?;
        validate_lower_hex("local_credential_id", &self.local_credential_id, 64)?;
        validate_lower_hex("peer_credential_id", &self.peer_credential_id, 64)?;
        validate_lower_hex("credential_pair_sha256", &self.credential_pair_sha256, 64)?;
        if let Some(scope) = &self.binding_scope_sha256 {
            validate_lower_hex("binding_scope_sha256", scope, 64)?;
        }
        if self.local_credential_id == self.peer_credential_id
            || !self.ready
            || self.relationship_revision == 0
            || self.governance_revision == 0
            || self.completed_at_unix_ms == 0
        {
            return Err(ContractValidationError::new(
                "receipt_binding",
                "must describe a completed, revisioned local identity association",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLinkReceipt {
    pub claims: PersonalDeviceLinkReceiptClaims,
    pub local_device_signature: String,
}

impl PersonalDeviceLinkReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("local_device_signature", &self.local_device_signature, 128)
    }
}

/// A formal device license carried by a personal trust bundle.
///
/// The duplicated identifiers let the contract enforce ordering and bindings before the
/// cryptographic layer parses the bounded license payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceLicenseRecord {
    pub person_id: String,
    pub device_id: String,
    pub device_public_key: String,
    pub device_name: String,
    pub device_license_base64: String,
}

impl PersonalDeviceLicenseRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("device_id", &self.device_id, 32)?;
        validate_lower_hex("device_public_key", &self.device_public_key, 64)?;
        validate_visible("device_name", &self.device_name, 128)?;
        validate_base64url(
            "device_license_base64",
            &self.device_license_base64,
            PERSONAL_TRUST_MAX_DEVICE_LICENSE_BASE64_CHARS,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceTrustProofClaims {
    pub schema_version: u16,
    pub proof_id: String,
    pub person_id: String,
    pub issuer_device_id: String,
    pub issuer_device_public_key: String,
    pub target_device_id: String,
    pub target_device_public_key: String,
    pub target_device_name: String,
    pub supersedes_revocation_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub approved_at_unix_ms: u64,
}

impl PersonalDeviceTrustProofClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema(self.schema_version)?;
        validate_lower_hex("proof_id", &self.proof_id, 64)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("issuer_device_id", &self.issuer_device_id, 32)?;
        validate_lower_hex(
            "issuer_device_public_key",
            &self.issuer_device_public_key,
            64,
        )?;
        validate_lower_hex("target_device_id", &self.target_device_id, 32)?;
        validate_lower_hex(
            "target_device_public_key",
            &self.target_device_public_key,
            64,
        )?;
        validate_visible("target_device_name", &self.target_device_name, 128)?;
        if self.issuer_device_id == self.target_device_id
            || self.issuer_device_public_key == self.target_device_public_key
        {
            return Err(ContractValidationError::new(
                "target_device_id",
                "must describe another formal device",
            ));
        }
        validate_sorted_hex_ids(
            "supersedes_revocation_ids",
            &self.supersedes_revocation_ids,
            PERSONAL_TRUST_MAX_SUPERSEDED_REVOCATIONS,
            true,
        )?;
        if self.approved_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "approved_at_unix_ms",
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
pub struct PersonalDeviceTrustProof {
    pub claims: PersonalDeviceTrustProofClaims,
    pub issuer_device_signature: String,
}

impl PersonalDeviceTrustProof {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex(
            "issuer_device_signature",
            &self.issuer_device_signature,
            128,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalDeviceRevocationClaims {
    pub schema_version: u16,
    pub revocation_id: String,
    pub person_id: String,
    pub issuer_device_id: String,
    pub issuer_device_public_key: String,
    pub target_device_id: String,
    pub target_device_public_key: String,
    pub revoked_proof_ids: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revoked_at_unix_ms: u64,
}

impl PersonalDeviceRevocationClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema(self.schema_version)?;
        validate_lower_hex("revocation_id", &self.revocation_id, 64)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("issuer_device_id", &self.issuer_device_id, 32)?;
        validate_lower_hex(
            "issuer_device_public_key",
            &self.issuer_device_public_key,
            64,
        )?;
        validate_lower_hex("target_device_id", &self.target_device_id, 32)?;
        validate_lower_hex(
            "target_device_public_key",
            &self.target_device_public_key,
            64,
        )?;
        if self.issuer_device_id == self.target_device_id
            || self.issuer_device_public_key == self.target_device_public_key
        {
            return Err(ContractValidationError::new(
                "target_device_id",
                "must describe another formal device",
            ));
        }
        validate_sorted_hex_ids(
            "revoked_proof_ids",
            &self.revoked_proof_ids,
            PERSONAL_TRUST_MAX_REVOKED_PROOFS,
            false,
        )?;
        if self.revoked_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "revoked_at_unix_ms",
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
pub struct PersonalDeviceRevocation {
    pub claims: PersonalDeviceRevocationClaims,
    pub issuer_device_signature: String,
}

impl PersonalDeviceRevocation {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex(
            "issuer_device_signature",
            &self.issuer_device_signature,
            128,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalWorkspaceDescriptorClaims {
    pub schema_version: u16,
    pub descriptor_id: String,
    pub person_id: String,
    pub owner_device_id: String,
    pub owner_device_public_key: String,
    pub workspace_id: String,
    pub display_name: String,
    /// The public TLS certificate is synchronized with the fingerprint so a newly trusted
    /// device can establish a pinned connection without reusing an expiring invitation.
    pub tls_certificate_der_base64: String,
    pub tls_certificate_sha256: String,
    pub candidate_addresses: Vec<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl PersonalWorkspaceDescriptorClaims {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema(self.schema_version)?;
        validate_lower_hex("descriptor_id", &self.descriptor_id, 64)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("owner_device_id", &self.owner_device_id, 32)?;
        validate_lower_hex("owner_device_public_key", &self.owner_device_public_key, 64)?;
        validate_identifier("workspace_id", &self.workspace_id)?;
        validate_visible("display_name", &self.display_name, 128)?;
        validate_base64url(
            "tls_certificate_der_base64",
            &self.tls_certificate_der_base64,
            PERSONAL_TRUST_MAX_DEVICE_LICENSE_BASE64_CHARS,
        )?;
        validate_lower_hex("tls_certificate_sha256", &self.tls_certificate_sha256, 64)?;
        validate_addresses(&self.candidate_addresses)?;
        if self.revision == 0 || self.updated_at_unix_ms == 0 {
            return Err(ContractValidationError::new(
                "revision",
                "revision and update time must be non-zero",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalWorkspaceDescriptor {
    pub claims: PersonalWorkspaceDescriptorClaims,
    pub owner_device_signature: String,
}

impl PersonalWorkspaceDescriptor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.claims.validate()?;
        validate_lower_hex("owner_device_signature", &self.owner_device_signature, 128)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct PersonalTrustBundle {
    pub schema_version: u16,
    pub person_id: String,
    pub trust_root_device_id: String,
    pub device_licenses: Vec<PersonalDeviceLicenseRecord>,
    pub proofs: Vec<PersonalDeviceTrustProof>,
    pub revocations: Vec<PersonalDeviceRevocation>,
    pub workspace_descriptors: Vec<PersonalWorkspaceDescriptor>,
}

impl PersonalTrustBundle {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_schema(self.schema_version)?;
        validate_lower_hex("person_id", &self.person_id, 64)?;
        validate_lower_hex("trust_root_device_id", &self.trust_root_device_id, 32)?;
        validate_bounded_non_empty(
            "device_licenses",
            self.device_licenses.len(),
            PERSONAL_TRUST_MAX_DEVICE_LICENSES,
        )?;
        if self.proofs.len() > PERSONAL_TRUST_MAX_PROOFS {
            return Err(ContractValidationError::new(
                "proofs",
                "contains too many records",
            ));
        }
        if self.revocations.len() > PERSONAL_TRUST_MAX_REVOCATIONS {
            return Err(ContractValidationError::new(
                "revocations",
                "contains too many records",
            ));
        }
        validate_bounded_non_empty(
            "workspace_descriptors",
            self.workspace_descriptors.len(),
            PERSONAL_TRUST_MAX_WORKSPACE_DESCRIPTORS,
        )?;

        let mut previous_device_id = None;
        let mut root_present = false;
        for license in &self.device_licenses {
            license.validate()?;
            if license.person_id != self.person_id {
                return Err(ContractValidationError::new(
                    "device_licenses",
                    "must belong to the bundle identity",
                ));
            }
            if previous_device_id.is_some_and(|value: &String| value >= &license.device_id) {
                return Err(ContractValidationError::new(
                    "device_licenses",
                    "must be sorted and unique by device ID",
                ));
            }
            root_present |= license.device_id == self.trust_root_device_id;
            previous_device_id = Some(&license.device_id);
        }
        if !root_present {
            return Err(ContractValidationError::new(
                "trust_root_device_id",
                "must identify a bundled device license",
            ));
        }

        validate_sorted_records("proofs", &self.proofs, |proof| {
            proof.validate()?;
            if proof.claims.person_id != self.person_id {
                return Err(ContractValidationError::new(
                    "proofs",
                    "must belong to the bundle identity",
                ));
            }
            Ok(proof.claims.proof_id.as_str())
        })?;
        validate_sorted_records("revocations", &self.revocations, |revocation| {
            revocation.validate()?;
            if revocation.claims.person_id != self.person_id {
                return Err(ContractValidationError::new(
                    "revocations",
                    "must belong to the bundle identity",
                ));
            }
            Ok(revocation.claims.revocation_id.as_str())
        })?;
        validate_sorted_records(
            "workspace_descriptors",
            &self.workspace_descriptors,
            |descriptor| {
                descriptor.validate()?;
                if descriptor.claims.person_id != self.person_id {
                    return Err(ContractValidationError::new(
                        "workspace_descriptors",
                        "must belong to the bundle identity",
                    ));
                }
                Ok(descriptor.claims.descriptor_id.as_str())
            },
        )
    }
}

fn validate_schema(schema_version: u16) -> Result<(), ContractValidationError> {
    if schema_version != PERSONAL_DEVICE_TRUST_SCHEMA_VERSION {
        return Err(ContractValidationError::new(
            "schema_version",
            "is not supported",
        ));
    }
    Ok(())
}

fn validate_sorted_records<T, F>(
    field: &'static str,
    records: &[T],
    mut identifier: F,
) -> Result<(), ContractValidationError>
where
    F: for<'a> FnMut(&'a T) -> Result<&'a str, ContractValidationError>,
{
    let mut previous = None;
    for record in records {
        let current = identifier(record)?;
        if previous.is_some_and(|value: &str| value >= current) {
            return Err(ContractValidationError::new(
                field,
                "must be sorted and unique by stable ID",
            ));
        }
        previous = Some(current);
    }
    Ok(())
}

fn validate_bounded_non_empty(
    field: &'static str,
    length: usize,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if length == 0 || length > maximum {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded non-empty set",
        ));
    }
    Ok(())
}

fn validate_sorted_hex_ids(
    field: &'static str,
    values: &[String],
    maximum: usize,
    allow_empty: bool,
) -> Result<(), ContractValidationError> {
    if values.len() > maximum || (!allow_empty && values.is_empty()) {
        return Err(ContractValidationError::new(
            field,
            "must contain a bounded set",
        ));
    }
    let mut previous = None;
    for value in values {
        validate_lower_hex(field, value, 64)?;
        if previous.is_some_and(|prior: &String| prior >= value) {
            return Err(ContractValidationError::new(
                field,
                "must be sorted and unique",
            ));
        }
        previous = Some(value);
    }
    Ok(())
}

fn validate_addresses(addresses: &[String]) -> Result<(), ContractValidationError> {
    validate_bounded_non_empty(
        "candidate_addresses",
        addresses.len(),
        PERSONAL_TRUST_MAX_CANDIDATE_ADDRESSES,
    )?;
    let mut previous = None;
    for address in addresses {
        let Some(authority) = address.strip_prefix("https://") else {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must contain HTTPS host and port origins",
            ));
        };
        if authority.is_empty()
            || authority.len() > 512
            || !authority.is_ascii()
            || authority.contains(['/', '?', '#', '@'])
            || authority.bytes().any(|byte| byte.is_ascii_whitespace())
            || !has_explicit_port(authority)
            || previous.is_some_and(|value: &String| value >= address)
        {
            return Err(ContractValidationError::new(
                "candidate_addresses",
                "must contain sorted unique HTTPS origins with explicit ports",
            ));
        }
        previous = Some(address);
    }
    Ok(())
}

fn has_explicit_port(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest
            .split_once("]:")
            .is_some_and(|(host, port)| !host.is_empty() && valid_port(port));
    }
    authority
        .rsplit_once(':')
        .is_some_and(|(host, port)| !host.is_empty() && !host.contains(':') && valid_port(port))
}

fn valid_port(value: &str) -> bool {
    value
        .parse::<u16>()
        .is_ok_and(|port| port != 0 && value.bytes().all(|byte| byte.is_ascii_digit()))
}

fn validate_base64url(
    field: &'static str,
    value: &str,
    maximum: usize,
) -> Result<(), ContractValidationError> {
    if value.is_empty()
        || value.len() > maximum
        || value.len() % 4 == 1
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded unpadded base64url data",
        ));
    }
    Ok(())
}

const fn capability_rank(value: TrustedDeviceCapability) -> u8 {
    match value {
        TrustedDeviceCapability::ViewPersonalWorkspace => 1,
        TrustedDeviceCapability::ReadPersonalResources => 2,
        TrustedDeviceCapability::SubmitPersonalOperations => 3,
        TrustedDeviceCapability::CreateExplicitTransferTask => 4,
    }
}

fn validate_visible(
    field: &'static str,
    value: &str,
    max_chars: usize,
) -> Result<(), ContractValidationError> {
    let chars = value.chars().count();
    if chars == 0 || chars > max_chars || value.chars().any(char::is_control) {
        return Err(ContractValidationError::new(
            field,
            "must contain bounded visible text",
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

fn validate_link_header(
    schema_version: u16,
    invitation_id: &str,
    link_id: &str,
) -> Result<(), ContractValidationError> {
    if schema_version != PERSONAL_DEVICE_LINK_SCHEMA_VERSION {
        return Err(ContractValidationError::new(
            "schema_version",
            "is not supported",
        ));
    }
    validate_lower_hex("invitation_id", invitation_id, 32)?;
    validate_lower_hex("link_id", link_id, 64)
}

fn validate_distinct_endpoints(
    left: &PersonalDeviceLinkEndpoint,
    right: &PersonalDeviceLinkEndpoint,
) -> Result<(), ContractValidationError> {
    left.validate()?;
    right.validate()?;
    if left.person_id == right.person_id
        || left.identity_public_key == right.identity_public_key
        || left.device_id == right.device_id
        || left.device_public_key == right.device_public_key
        || left.workspace_id == right.workspace_id
    {
        return Err(ContractValidationError::new(
            "peer",
            "must describe a distinct independently registered identity and workspace",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claims() -> TrustedDeviceGrantClaims {
        TrustedDeviceGrantClaims {
            schema_version: TRUSTED_DEVICE_GRANT_SCHEMA_VERSION,
            person_id: "1111111111111111111111111111111111111111111111111111111111111111".into(),
            issuer_device_id: "22222222222222222222222222222222".into(),
            issuer_device_public_key:
                "3333333333333333333333333333333333333333333333333333333333333333".into(),
            target_device_id: "44444444444444444444444444444444".into(),
            target_device_public_key:
                "5555555555555555555555555555555555555555555555555555555555555555".into(),
            target_device_name: "Laptop".into(),
            capabilities: vec![
                TrustedDeviceCapability::ViewPersonalWorkspace,
                TrustedDeviceCapability::CreateExplicitTransferTask,
            ],
            issued_at_unix_ms: 1_000,
            expires_at_unix_ms: 2_000,
        }
    }

    #[test]
    fn trusted_device_grant_does_not_define_sync_or_root_material() {
        let grant = TrustedDeviceGrant {
            claims: claims(),
            issuer_device_signature: "0123456789abcdef".repeat(8),
        };
        grant.validate().expect("valid grant");
        let json = serde_json::to_string(&grant).expect("json");
        assert!(!json.contains("sync"));
        assert!(!json.contains("root"));
        assert!(!json.contains("private"));
        assert!(!json.contains("password"));
    }

    #[test]
    fn capabilities_are_sorted_and_do_not_include_background_sync() {
        let mut value = claims();
        value.capabilities = vec![
            TrustedDeviceCapability::CreateExplicitTransferTask,
            TrustedDeviceCapability::ViewPersonalWorkspace,
        ];
        assert!(value.validate().is_err());
    }
}
