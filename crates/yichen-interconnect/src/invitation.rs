use std::error::Error;
use std::fmt;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    PERSONAL_DEVICE_LINK_INVITATION_SCHEMA_VERSION, PersonalDeviceLinkInvitation,
    PersonalDeviceLinkInvitationClaims, PersonalDeviceLinkInvitationPublic,
    PersonalDeviceLinkPurpose, PersonalDeviceLinkSecret, REMOTE_CONTROL_MAX_FRAME_BYTES,
    ServerLicense, TRUSTED_DEVICE_INVITATION_SCHEMA_VERSION, TrustedDeviceInvitation,
    TrustedDeviceInvitationClaims, WORKSPACE_INVITATION_CODE_PREFIX,
    WORKSPACE_INVITATION_MAX_CODE_CHARS, WORKSPACE_INVITATION_SCHEMA_VERSION, WorkspaceInvitation,
    WorkspaceInvitationEnvelope,
};
use yichen_identity::{
    DeviceLicense, IdentityCrypto, PersonId, PublicSigningKey, RegisteredDevice, SignatureBytes,
    SignatureDomain, UnlockedFormalIdentity,
};

use crate::{
    GeneratedTlsIdentity, PERSONAL_LINK_CLOCK_SKEW_MS, PinnedServerCertificate,
    ServerCertificateFingerprint, TlsConfigErrorKind,
};

const SERVER_LICENSE_SIGNATURE_DOMAIN: &str = "server.license";
const TRUSTED_DEVICE_INVITATION_SIGNATURE_DOMAIN: &str = "workspace.deviceinvite";
const PERSONAL_DEVICE_LINK_INVITATION_SIGNATURE_DOMAIN: &str =
    "workspace.personal.device.link.invitation.v2";
const PERSONAL_DEVICE_LINK_SECRET_DIGEST_DOMAIN: &[u8] =
    b"yichen.personal-device-link.secret-digest.v2\0";

pub struct VerifiedTrustedDeviceInvitation {
    host_device_license: DeviceLicense,
    pinned_server_certificate: PinnedServerCertificate,
}

pub struct VerifiedPersonalDeviceLinkInvitation {
    host_identity_public_key: PublicSigningKey,
    host_device_license: DeviceLicense,
    pinned_server_certificate: PinnedServerCertificate,
}

impl VerifiedPersonalDeviceLinkInvitation {
    #[must_use]
    pub const fn host_identity_public_key(&self) -> &PublicSigningKey {
        &self.host_identity_public_key
    }

    #[must_use]
    pub const fn host_device_license(&self) -> &DeviceLicense {
        &self.host_device_license
    }

    #[must_use]
    pub const fn pinned_server_certificate(&self) -> &PinnedServerCertificate {
        &self.pinned_server_certificate
    }
}

impl VerifiedTrustedDeviceInvitation {
    #[must_use]
    pub const fn host_device_license(&self) -> &DeviceLicense {
        &self.host_device_license
    }

    #[must_use]
    pub const fn pinned_server_certificate(&self) -> &PinnedServerCertificate {
        &self.pinned_server_certificate
    }
}

pub fn encode_invitation_code(invitation: &WorkspaceInvitation) -> Result<String, InvitationError> {
    invitation
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    match invitation {
        WorkspaceInvitation::Server { server_license } => {
            verify_server_license_signature(server_license)?;
        }
        WorkspaceInvitation::TrustedDevice { invitation } => {
            verify_embedded_host_signature(invitation)?;
        }
        WorkspaceInvitation::PersonalDeviceLink { invitation } => {
            verify_personal_device_link_invitation(
                invitation,
                invitation.public.claims.issued_at_unix_ms,
            )?;
        }
    }
    let envelope = WorkspaceInvitationEnvelope {
        schema_version: WORKSPACE_INVITATION_SCHEMA_VERSION,
        invitation: invitation.clone(),
    };
    let bytes = serde_json::to_vec(&envelope)
        .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?;
    if bytes.len() > REMOTE_CONTROL_MAX_FRAME_BYTES {
        return Err(InvitationError::new(InvitationErrorKind::CodeTooLarge));
    }
    let encoded = encode_base64url(&bytes);
    if WORKSPACE_INVITATION_CODE_PREFIX.len() + encoded.len() > WORKSPACE_INVITATION_MAX_CODE_CHARS
    {
        return Err(InvitationError::new(InvitationErrorKind::CodeTooLarge));
    }
    Ok(format!("{WORKSPACE_INVITATION_CODE_PREFIX}{encoded}"))
}

pub fn decode_invitation_code(code: &str) -> Result<WorkspaceInvitation, InvitationError> {
    if code.len() > WORKSPACE_INVITATION_MAX_CODE_CHARS {
        return Err(InvitationError::new(InvitationErrorKind::CodeTooLarge));
    }
    let encoded = code
        .strip_prefix(WORKSPACE_INVITATION_CODE_PREFIX)
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidCode))?;
    if encoded.is_empty() || !encoded.is_ascii() {
        return Err(InvitationError::new(InvitationErrorKind::InvalidCode));
    }
    let bytes = decode_base64url(encoded)
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidCode))?;
    if bytes.is_empty() || bytes.len() > REMOTE_CONTROL_MAX_FRAME_BYTES {
        return Err(InvitationError::new(InvitationErrorKind::CodeTooLarge));
    }
    let envelope: WorkspaceInvitationEnvelope = serde_json::from_slice(&bytes)
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidCode))?;
    envelope
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    if serde_json::to_vec(&envelope)
        .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?
        != bytes
    {
        return Err(InvitationError::new(InvitationErrorKind::InvalidCode));
    }
    match &envelope.invitation {
        WorkspaceInvitation::Server { server_license } => {
            verify_server_license_signature(server_license)?;
        }
        WorkspaceInvitation::TrustedDevice { invitation } => {
            verify_embedded_host_signature(invitation)?;
        }
        WorkspaceInvitation::PersonalDeviceLink { invitation } => {
            verify_personal_device_link_invitation(
                invitation,
                invitation.public.claims.issued_at_unix_ms,
            )?;
        }
    }
    Ok(envelope.invitation)
}

#[allow(clippy::too_many_arguments)]
pub fn create_personal_device_link_invitation(
    host_identity: &UnlockedFormalIdentity,
    host: &RegisteredDevice,
    workspace_id: impl Into<String>,
    display_name: impl Into<String>,
    mut candidate_addresses: Vec<String>,
    tls_identity: &GeneratedTlsIdentity,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<PersonalDeviceLinkInvitation, InvitationError> {
    host.license()
        .verify(host_identity.identity())
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    let expected_server_name = format!("{}.yichen.local", host.license().device_id().as_str());
    if tls_identity.server_name() != expected_server_name {
        return Err(InvitationError::new(InvitationErrorKind::BindingMismatch));
    }
    candidate_addresses.sort();
    if candidate_addresses
        .windows(2)
        .any(|pair| pair[0] == pair[1])
    {
        return Err(InvitationError::new(InvitationErrorKind::InvalidContract));
    }
    let crypto = IdentityCrypto::new();
    let invitation_id = hex(&crypto
        .random_identifier::<16>()
        .map_err(|_| InvitationError::new(InvitationErrorKind::CryptoUnavailable))?);
    let link_id = hex(&crypto
        .random_identifier::<32>()
        .map_err(|_| InvitationError::new(InvitationErrorKind::CryptoUnavailable))?);
    let secret = PersonalDeviceLinkSecret::new(hex(&crypto
        .random_identifier::<32>()
        .map_err(|_| InvitationError::new(InvitationErrorKind::CryptoUnavailable))?))
    .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    let host_device_license_base64 = encode_base64url(
        &host
            .license()
            .to_bytes()
            .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?,
    );
    let claims = PersonalDeviceLinkInvitationClaims {
        schema_version: PERSONAL_DEVICE_LINK_INVITATION_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        invitation_id,
        link_id,
        host_person_id: host_identity.identity().person_id().as_str().to_owned(),
        host_identity_public_key: hex(host_identity.identity().identity_public_key().as_bytes()),
        host_device_id: host.license().device_id().as_str().to_owned(),
        host_device_public_key: hex(host.license().device_public_key().as_bytes()),
        host_workspace_id: workspace_id.into(),
        display_name: display_name.into(),
        candidate_addresses,
        tls_certificate_der_base64: encode_base64url(tls_identity.certificate_der()),
        tls_certificate_sha256: tls_identity.fingerprint().as_str().to_owned(),
        host_device_license_base64,
        invitation_secret_sha256: personal_device_link_secret_digest(&secret),
        issued_at_unix_ms,
        expires_at_unix_ms,
    };
    claims
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    let signature = host.sign_device(
        &signature_domain(PERSONAL_DEVICE_LINK_INVITATION_SIGNATURE_DOMAIN)?,
        &serde_json::to_vec(&claims)
            .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?,
    );
    let invitation = PersonalDeviceLinkInvitation {
        public: PersonalDeviceLinkInvitationPublic {
            claims,
            host_device_signature: hex(signature.as_bytes()),
        },
        invitation_secret: secret,
    };
    invitation
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    Ok(invitation)
}

pub fn verify_personal_device_link_invitation(
    invitation: &PersonalDeviceLinkInvitation,
    now_unix_ms: u64,
) -> Result<VerifiedPersonalDeviceLinkInvitation, InvitationError> {
    invitation
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    verify_personal_device_link_secret(
        &invitation.public.claims.invitation_secret_sha256,
        &invitation.invitation_secret,
    )?;
    verify_personal_device_link_invitation_public(&invitation.public, now_unix_ms)
}

pub fn verify_personal_device_link_invitation_public(
    invitation: &PersonalDeviceLinkInvitationPublic,
    now_unix_ms: u64,
) -> Result<VerifiedPersonalDeviceLinkInvitation, InvitationError> {
    invitation
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    if now_unix_ms == 0 || now_unix_ms >= invitation.claims.expires_at_unix_ms {
        return Err(InvitationError::new(InvitationErrorKind::InvitationExpired));
    }
    if invitation.claims.issued_at_unix_ms > now_unix_ms.saturating_add(PERSONAL_LINK_CLOCK_SKEW_MS)
    {
        return Err(InvitationError::new(
            InvitationErrorKind::InvitationNotYetValid,
        ));
    }
    let host_identity_public_key = PublicSigningKey::from_bytes(
        decode_hex::<32>(&invitation.claims.host_identity_public_key)
            .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?,
    )
    .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    let person_id = PersonId::from_public_key(&host_identity_public_key);
    if person_id.as_str() != invitation.claims.host_person_id {
        return Err(InvitationError::new(InvitationErrorKind::BindingMismatch));
    }
    let license_bytes = decode_base64url(&invitation.claims.host_device_license_base64)
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    let host_device_license = DeviceLicense::from_bytes(&license_bytes)
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    host_device_license
        .verify_public(&person_id, &host_identity_public_key)
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    if host_device_license.device_id().as_str() != invitation.claims.host_device_id
        || hex(host_device_license.device_public_key().as_bytes())
            != invitation.claims.host_device_public_key
    {
        return Err(InvitationError::new(InvitationErrorKind::BindingMismatch));
    }
    verify_personal_device_link_invitation_signature(invitation, &host_device_license)?;
    let pinned_server_certificate = pinned_certificate(
        &invitation.claims.host_device_id,
        &invitation.claims.tls_certificate_der_base64,
        &invitation.claims.tls_certificate_sha256,
    )?;
    Ok(VerifiedPersonalDeviceLinkInvitation {
        host_identity_public_key,
        host_device_license,
        pinned_server_certificate,
    })
}

pub fn personal_device_link_secret_digest(secret: &PersonalDeviceLinkSecret) -> String {
    let mut digest = Sha256::new();
    digest.update(PERSONAL_DEVICE_LINK_SECRET_DIGEST_DOMAIN);
    digest.update(secret.expose().as_bytes());
    hex(&digest.finalize())
}

pub fn verify_personal_device_link_secret(
    expected_sha256: &str,
    supplied: &PersonalDeviceLinkSecret,
) -> Result<(), InvitationError> {
    let expected = decode_hex::<32>(expected_sha256)
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    let actual = decode_hex::<32>(&personal_device_link_secret_digest(supplied))
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::CryptoUnavailable))?;
    let mut difference = 0_u8;
    for (left, right) in expected.iter().zip(actual.iter()) {
        difference |= left ^ right;
    }
    if difference == 0 {
        Ok(())
    } else {
        Err(InvitationError::new(
            InvitationErrorKind::InvitationSecretMismatch,
        ))
    }
}

fn verify_personal_device_link_invitation_signature(
    invitation: &PersonalDeviceLinkInvitationPublic,
    host_device_license: &DeviceLicense,
) -> Result<(), InvitationError> {
    let signature = SignatureBytes::from_bytes(
        decode_hex::<64>(&invitation.host_device_signature)
            .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidDeviceSignature))?,
    );
    host_device_license
        .device_public_key()
        .verify(
            &signature_domain(PERSONAL_DEVICE_LINK_INVITATION_SIGNATURE_DOMAIN)?,
            &serde_json::to_vec(&invitation.claims)
                .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?,
            &signature,
        )
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceSignature))
}

pub fn verify_server_license(
    license: &ServerLicense,
    now_unix_ms: u64,
) -> Result<PinnedServerCertificate, InvitationError> {
    if now_unix_ms == 0
        || now_unix_ms < license.claims.created_at_unix_ms
        || license
            .claims
            .expires_at_unix_ms
            .is_some_and(|expires_at| now_unix_ms >= expires_at)
    {
        return Err(InvitationError::new(InvitationErrorKind::InvitationExpired));
    }
    verify_known_server_license(license)
}

pub fn verify_known_server_license(
    license: &ServerLicense,
) -> Result<PinnedServerCertificate, InvitationError> {
    verify_server_license_signature(license)?;
    pinned_certificate(
        &license.claims.server_id,
        &license.claims.tls_certificate_der_base64,
        &license.claims.tls_certificate_sha256,
    )
}

pub fn verify_server_license_signature(license: &ServerLicense) -> Result<(), InvitationError> {
    license
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    let public_key = PublicSigningKey::from_bytes(
        decode_hex::<32>(&license.claims.server_public_key)
            .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidServerSignature))?,
    )
    .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidServerSignature))?;
    let signature = SignatureBytes::from_bytes(
        decode_hex::<64>(&license.signature)
            .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidServerSignature))?,
    );
    public_key
        .verify(
            &signature_domain(SERVER_LICENSE_SIGNATURE_DOMAIN)?,
            &serde_json::to_vec(&license.claims)
                .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?,
            &signature,
        )
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidServerSignature))
}

#[allow(clippy::too_many_arguments)]
pub fn create_trusted_device_invitation(
    host: &RegisteredDevice,
    workspace_id: impl Into<String>,
    display_name: impl Into<String>,
    candidate_addresses: Vec<String>,
    tls_identity: &GeneratedTlsIdentity,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<TrustedDeviceInvitation, InvitationError> {
    let expected_server_name = format!("{}.yichen.local", host.license().device_id().as_str());
    if tls_identity.server_name() != expected_server_name {
        return Err(InvitationError::new(InvitationErrorKind::BindingMismatch));
    }
    let host_device_license = host
        .license()
        .to_bytes()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    let claims = TrustedDeviceInvitationClaims {
        schema_version: TRUSTED_DEVICE_INVITATION_SCHEMA_VERSION,
        host_person_id: host.license().person_id().as_str().to_owned(),
        host_device_id: host.license().device_id().as_str().to_owned(),
        workspace_id: workspace_id.into(),
        display_name: display_name.into(),
        candidate_addresses,
        tls_certificate_der_base64: encode_base64url(tls_identity.certificate_der()),
        tls_certificate_sha256: tls_identity.fingerprint().as_str().to_owned(),
        host_device_license_base64: encode_base64url(&host_device_license),
        issued_at_unix_ms,
        expires_at_unix_ms,
    };
    claims
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    let signature = host.sign_device(
        &signature_domain(TRUSTED_DEVICE_INVITATION_SIGNATURE_DOMAIN)?,
        &serde_json::to_vec(&claims)
            .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?,
    );
    let invitation = TrustedDeviceInvitation {
        claims,
        host_device_signature: hex(signature.as_bytes()),
    };
    invitation
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    Ok(invitation)
}

pub fn verify_trusted_device_invitation(
    invitation: &TrustedDeviceInvitation,
    client_device: &DeviceLicense,
    identity_public_key: &PublicSigningKey,
    now_unix_ms: u64,
) -> Result<VerifiedTrustedDeviceInvitation, InvitationError> {
    if now_unix_ms == 0
        || now_unix_ms < invitation.claims.issued_at_unix_ms
        || now_unix_ms >= invitation.claims.expires_at_unix_ms
    {
        return Err(InvitationError::new(InvitationErrorKind::InvitationExpired));
    }
    verify_known_trusted_device_invitation(invitation, client_device, identity_public_key)
}

pub fn verify_known_trusted_device_invitation(
    invitation: &TrustedDeviceInvitation,
    client_device: &DeviceLicense,
    identity_public_key: &PublicSigningKey,
) -> Result<VerifiedTrustedDeviceInvitation, InvitationError> {
    invitation
        .validate()
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidContract))?;
    let host_device_license = decode_host_device_license(invitation)?;
    let person_id = PersonId::parse(invitation.claims.host_person_id.clone())
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    host_device_license
        .verify_public(&person_id, identity_public_key)
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    client_device
        .verify_public(&person_id, identity_public_key)
        .map_err(|_| InvitationError::new(InvitationErrorKind::BindingMismatch))?;
    if host_device_license.person_id() != client_device.person_id()
        || host_device_license.device_id() == client_device.device_id()
        || host_device_license.person_id().as_str() != invitation.claims.host_person_id
        || host_device_license.device_id().as_str() != invitation.claims.host_device_id
    {
        return Err(InvitationError::new(InvitationErrorKind::BindingMismatch));
    }
    verify_host_signature(invitation, &host_device_license)?;
    let pinned_server_certificate = pinned_certificate(
        &invitation.claims.host_device_id,
        &invitation.claims.tls_certificate_der_base64,
        &invitation.claims.tls_certificate_sha256,
    )?;
    Ok(VerifiedTrustedDeviceInvitation {
        host_device_license,
        pinned_server_certificate,
    })
}

fn verify_embedded_host_signature(
    invitation: &TrustedDeviceInvitation,
) -> Result<(), InvitationError> {
    let host_device_license = decode_host_device_license(invitation)?;
    if host_device_license.person_id().as_str() != invitation.claims.host_person_id
        || host_device_license.device_id().as_str() != invitation.claims.host_device_id
    {
        return Err(InvitationError::new(InvitationErrorKind::BindingMismatch));
    }
    verify_host_signature(invitation, &host_device_license)
}

fn verify_host_signature(
    invitation: &TrustedDeviceInvitation,
    host_device_license: &DeviceLicense,
) -> Result<(), InvitationError> {
    let signature = SignatureBytes::from_bytes(
        decode_hex::<64>(&invitation.host_device_signature)
            .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidDeviceSignature))?,
    );
    host_device_license
        .device_public_key()
        .verify(
            &signature_domain(TRUSTED_DEVICE_INVITATION_SIGNATURE_DOMAIN)?,
            &serde_json::to_vec(&invitation.claims)
                .map_err(|_| InvitationError::new(InvitationErrorKind::SerializationFailed))?,
            &signature,
        )
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceSignature))
}

fn decode_host_device_license(
    invitation: &TrustedDeviceInvitation,
) -> Result<DeviceLicense, InvitationError> {
    let bytes = decode_base64url(&invitation.claims.host_device_license_base64)
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))?;
    DeviceLicense::from_bytes(&bytes)
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidDeviceLicense))
}

fn pinned_certificate(
    server_id: &str,
    certificate_base64: &str,
    fingerprint: &str,
) -> Result<PinnedServerCertificate, InvitationError> {
    let certificate_der = decode_base64url(certificate_base64)
        .ok_or_else(|| InvitationError::new(InvitationErrorKind::InvalidCertificate))?;
    let fingerprint = ServerCertificateFingerprint::parse(fingerprint.to_owned())
        .map_err(|_| InvitationError::new(InvitationErrorKind::InvalidCertificate))?;
    PinnedServerCertificate::new(server_id, certificate_der, fingerprint).map_err(|error| {
        InvitationError::new(if error.kind() == TlsConfigErrorKind::FingerprintMismatch {
            InvitationErrorKind::FingerprintMismatch
        } else {
            InvitationErrorKind::InvalidCertificate
        })
    })
}

fn signature_domain(value: &str) -> Result<SignatureDomain, InvitationError> {
    SignatureDomain::new(value)
        .map_err(|_| InvitationError::new(InvitationErrorKind::CryptoUnavailable))
}

fn encode_base64url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        output.push(char::from(TABLE[usize::from(first >> 2)]));
        let second_index = (first & 0x03) << 4 | chunk.get(1).copied().unwrap_or(0) >> 4;
        output.push(char::from(TABLE[usize::from(second_index)]));
        if let Some(second) = chunk.get(1).copied() {
            let third_index = (second & 0x0f) << 2 | chunk.get(2).copied().unwrap_or(0) >> 6;
            output.push(char::from(TABLE[usize::from(third_index)]));
            if let Some(third) = chunk.get(2).copied() {
                output.push(char::from(TABLE[usize::from(third & 0x3f)]));
            }
        }
    }
    output
}

pub(crate) fn decode_base64url(value: &str) -> Option<Vec<u8>> {
    if value.is_empty() || value.len() % 4 == 1 || !value.is_ascii() {
        return None;
    }
    let mut output = Vec::with_capacity(value.len() / 4 * 3 + 2);
    let bytes = value.as_bytes();
    let full_len = bytes.len() / 4 * 4;
    for chunk in bytes[..full_len].chunks_exact(4) {
        let a = decode_base64url_value(chunk[0])?;
        let b = decode_base64url_value(chunk[1])?;
        let c = decode_base64url_value(chunk[2])?;
        let d = decode_base64url_value(chunk[3])?;
        output.push(a << 2 | b >> 4);
        output.push(b << 4 | c >> 2);
        output.push(c << 6 | d);
    }
    match &bytes[full_len..] {
        [] => {}
        [a, b] => {
            let a = decode_base64url_value(*a)?;
            let b = decode_base64url_value(*b)?;
            if b & 0x0f != 0 {
                return None;
            }
            output.push(a << 2 | b >> 4);
        }
        [a, b, c] => {
            let a = decode_base64url_value(*a)?;
            let b = decode_base64url_value(*b)?;
            let c = decode_base64url_value(*c)?;
            if c & 0x03 != 0 {
                return None;
            }
            output.push(a << 2 | b >> 4);
            output.push(b << 4 | c >> 2);
        }
        _ => return None,
    }
    Some(output)
}

fn decode_base64url_value(value: u8) -> Option<u8> {
    match value {
        b'A'..=b'Z' => Some(value - b'A'),
        b'a'..=b'z' => Some(value - b'a' + 26),
        b'0'..=b'9' => Some(value - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 {
        return None;
    }
    let mut output = [0_u8; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        output[index] = decode_nibble(pair[0])? << 4 | decode_nibble(pair[1])?;
    }
    Some(output)
}

fn decode_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvitationErrorKind {
    InvalidCode,
    CodeTooLarge,
    InvalidContract,
    InvalidServerSignature,
    InvalidDeviceLicense,
    InvalidDeviceSignature,
    BindingMismatch,
    InvitationSecretMismatch,
    InvitationNotYetValid,
    InvitationExpired,
    InvalidCertificate,
    FingerprintMismatch,
    SerializationFailed,
    CryptoUnavailable,
}

pub struct InvitationError {
    kind: InvitationErrorKind,
}

impl InvitationError {
    const fn new(kind: InvitationErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> InvitationErrorKind {
        self.kind
    }
}

impl fmt::Debug for InvitationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InvitationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for InvitationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "workspace invitation failed ({:?})", self.kind)
    }
}

impl Error for InvitationError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use yichen_contracts::{
        SERVER_LICENSE_SCHEMA_VERSION, SERVER_REGISTRATION_PATH, ServerLicenseClaims,
    };
    use yichen_identity::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService, IdentityCrypto,
        KdfParameters, ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
        ProtectedSecretStoreErrorKind, SecretBytes, SecretInput, SignatureDomain,
    };

    use super::*;

    const SERVER_ID: &str = "0123456789abcdef0123456789abcdef";
    const WORKSPACE_ID: &str = "fedcba9876543210fedcba9876543210";
    static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(1);

    #[derive(Default)]
    struct MemorySecretStore {
        values: Mutex<BTreeMap<String, Vec<u8>>>,
    }

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            let bytes = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.values
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-device-invitation-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("test root");
            Self(path)
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_server_invitation_detects_changed_signed_claims() {
        let signing = IdentityCrypto::new()
            .generate_signing_key()
            .expect("signing key");
        let tls = crate::generate_tls_identity(SERVER_ID).expect("TLS identity");
        let claims = ServerLicenseClaims {
            schema_version: SERVER_LICENSE_SCHEMA_VERSION,
            server_id: SERVER_ID.into(),
            workspace_id: WORKSPACE_ID.into(),
            display_name: "Test server".into(),
            server_public_key: hex(signing.public_key().as_bytes()),
            tls_server_name: tls.server_name().into(),
            tls_certificate_der_base64: encode_base64url(tls.certificate_der()),
            tls_certificate_sha256: tls.fingerprint().as_str().into(),
            candidate_addresses: vec!["https://127.0.0.1:28451".into()],
            registration_path: SERVER_REGISTRATION_PATH.into(),
            created_at_unix_ms: 1_000,
            expires_at_unix_ms: Some(3_000),
        };
        let signature = signing.sign(
            &SignatureDomain::new(SERVER_LICENSE_SIGNATURE_DOMAIN).expect("domain"),
            &serde_json::to_vec(&claims).expect("claims"),
        );
        let license = ServerLicense {
            claims,
            signature: hex(signature.as_bytes()),
        };
        let error = match verify_server_license(&license, 3_000) {
            Ok(_) => panic!("expired first-use license must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), InvitationErrorKind::InvitationExpired);
        verify_known_server_license(&license).expect("persisted server trust");
        let invitation = WorkspaceInvitation::Server {
            server_license: license,
        };
        let code = encode_invitation_code(&invitation).expect("invitation code");
        let decoded = decode_invitation_code(&code).expect("verified code");
        let WorkspaceInvitation::Server { mut server_license } = decoded else {
            panic!("server invitation");
        };
        server_license.claims.display_name = "Tampered".into();
        let tampered = WorkspaceInvitationEnvelope {
            schema_version: WORKSPACE_INVITATION_SCHEMA_VERSION,
            invitation: WorkspaceInvitation::Server { server_license },
        };
        let bytes = serde_json::to_vec(&tampered).expect("tampered JSON");
        let code = format!(
            "{WORKSPACE_INVITATION_CODE_PREFIX}{}",
            encode_base64url(&bytes)
        );
        assert_eq!(
            decode_invitation_code(&code)
                .expect_err("changed claims must fail")
                .kind(),
            InvitationErrorKind::InvalidServerSignature
        );
    }

    #[test]
    fn a_different_formal_device_of_the_same_person_verifies_the_host_invitation() {
        let root = TestRoot::new();
        let password = SecretInput::from_utf8("device invitation test".into()).expect("password");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("identity service");
        let mut creation = package
            .create_at_path(
                &root.0.join("identity.yid"),
                "invitation-test",
                "Invitation Test",
                &password,
                1_000,
            )
            .expect("identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("unlocked identity");
        let store = MemorySecretStore::default();
        let devices = DeviceRegistrationService::new(&store);
        let host = devices
            .register_current_device(
                &root.0.join("host.ydevice"),
                &identity,
                "Host desktop",
                DeviceType::Desktop,
                1_100,
            )
            .expect("host device");
        let client = devices
            .register_current_device(
                &root.0.join("client.ydevice"),
                &identity,
                "Client laptop",
                DeviceType::Laptop,
                1_200,
            )
            .expect("client device");
        let tls = crate::generate_tls_identity(host.license().device_id().as_str())
            .expect("host TLS identity");
        let invitation = create_trusted_device_invitation(
            &host,
            WORKSPACE_ID,
            "Personal workspace",
            vec!["https://127.0.0.1:28450".into()],
            &tls,
            2_000,
            3_000,
        )
        .expect("trusted-device invitation");
        let verified = verify_trusted_device_invitation(
            &invitation,
            client.license(),
            identity.identity().identity_public_key(),
            2_500,
        )
        .expect("same-person verification");
        assert_eq!(
            verified.host_device_license().device_id().as_str(),
            host.license().device_id().as_str()
        );
        assert_eq!(
            verified.pinned_server_certificate().fingerprint().as_str(),
            tls.fingerprint().as_str()
        );
        let error = match verify_trusted_device_invitation(
            &invitation,
            client.license(),
            identity.identity().identity_public_key(),
            3_000,
        ) {
            Ok(_) => panic!("expired first-use invitation must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), InvitationErrorKind::InvitationExpired);
        verify_known_trusted_device_invitation(
            &invitation,
            client.license(),
            identity.identity().identity_public_key(),
        )
        .expect("persisted peer trust");

        let code = encode_invitation_code(&WorkspaceInvitation::TrustedDevice {
            invitation: invitation.clone(),
        })
        .expect("invitation code");
        assert!(matches!(
            decode_invitation_code(&code).expect("decoded invitation"),
            WorkspaceInvitation::TrustedDevice { .. }
        ));

        let mut tampered = invitation;
        tampered.claims.display_name = "Changed workspace".into();
        let error = match verify_trusted_device_invitation(
            &tampered,
            client.license(),
            identity.identity().identity_public_key(),
            2_500,
        ) {
            Ok(_) => panic!("changed invitation must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), InvitationErrorKind::InvalidDeviceSignature);
    }

    #[test]
    fn personal_device_link_invitation_separates_and_redacts_the_one_time_secret() {
        let root = TestRoot::new();
        let password = SecretInput::from_utf8("personal link invitation".into()).expect("password");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("identity service");
        let mut creation = package
            .create_at_path(
                &root.0.join("host-link.yid"),
                "host-link",
                "Host Link",
                &password,
                1_000,
            )
            .expect("identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("identity");
        let store = MemorySecretStore::default();
        let host = DeviceRegistrationService::new(&store)
            .register_current_device(
                &root.0.join("host-link.ydevice"),
                &identity,
                "Host",
                DeviceType::Desktop,
                1_100,
            )
            .expect("host device");
        let tls = crate::generate_tls_identity(host.license().device_id().as_str()).expect("TLS");
        let invitation = create_personal_device_link_invitation(
            &identity,
            &host,
            WORKSPACE_ID,
            "Personal workspace",
            vec!["https://127.0.0.1:28450".into()],
            &tls,
            2_000,
            3_000,
        )
        .expect("link invitation");
        let secret = invitation.invitation_secret.expose().to_owned();
        assert!(!format!("{invitation:?}").contains(&secret));
        assert!(
            !serde_json::to_string(&invitation.public)
                .expect("public JSON")
                .contains(&secret)
        );

        let verified = verify_personal_device_link_invitation(&invitation, 2_500)
            .expect("verified invitation");
        assert_eq!(
            verified.host_device_license().device_id().as_str(),
            host.license().device_id().as_str()
        );
        assert!(verified.host_identity_public_key() == identity.identity().identity_public_key());
        assert_eq!(
            verify_personal_device_link_invitation(&invitation, 3_000)
                .err()
                .expect("expired invitation")
                .kind(),
            InvitationErrorKind::InvitationExpired
        );

        let code = encode_invitation_code(&WorkspaceInvitation::PersonalDeviceLink {
            invitation: invitation.clone(),
        })
        .expect("code");
        assert!(matches!(
            decode_invitation_code(&code).expect("decode"),
            WorkspaceInvitation::PersonalDeviceLink { .. }
        ));

        let mut wrong_secret = invitation.clone();
        let replacement = if secret.starts_with('0') { '1' } else { '0' };
        let mut changed_secret = secret.clone();
        changed_secret.replace_range(..1, &replacement.to_string());
        wrong_secret.invitation_secret =
            PersonalDeviceLinkSecret::new(changed_secret).expect("wrong secret");
        assert_eq!(
            verify_personal_device_link_invitation(&wrong_secret, 2_500)
                .err()
                .expect("wrong secret")
                .kind(),
            InvitationErrorKind::InvitationSecretMismatch
        );

        let mut tampered = invitation;
        tampered.public.claims.host_workspace_id = "another-workspace".into();
        assert_eq!(
            verify_personal_device_link_invitation(&tampered, 2_500)
                .err()
                .expect("tampered public claims")
                .kind(),
            InvitationErrorKind::InvalidDeviceSignature
        );
    }
}
