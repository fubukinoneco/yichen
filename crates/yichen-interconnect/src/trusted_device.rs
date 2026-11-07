use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    PERSONAL_DEVICE_LINK_SCHEMA_VERSION, PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
    PERSONAL_TRUST_MAX_BUNDLE_BYTES, PERSONAL_TRUST_MAX_REVOCATIONS, PersonalDeviceLicenseRecord,
    PersonalDeviceLinkCredential, PersonalDeviceLinkCredentialClaims,
    PersonalDeviceLinkCredentialPair, PersonalDeviceLinkEndpoint,
    PersonalDeviceLinkInvitationPublic, PersonalDeviceLinkJoinProof,
    PersonalDeviceLinkJoinProofClaims, PersonalDeviceLinkPurpose, PersonalDeviceLinkReceipt,
    PersonalDeviceLinkReceiptClaims, PersonalDeviceLinkReceiptStage, PersonalDeviceLinkRole,
    PersonalDeviceLinkSecret, PersonalDeviceRevocation, PersonalDeviceRevocationClaims,
    PersonalDeviceTrustProof, PersonalDeviceTrustProofClaims, PersonalTrustBundle,
    PersonalWorkspaceDescriptor, PersonalWorkspaceDescriptorClaims, RemoteHandshakeChallenge,
    RemoteHandshakeHello, RemoteHandshakeIntent, TRUSTED_DEVICE_GRANT_SCHEMA_VERSION,
    TrustedDeviceCapability, TrustedDeviceGrant, TrustedDeviceGrantClaims,
};
use yichen_identity::{
    DeviceLicense, PersonId, PublicSigningKey, RegisteredDevice, SignatureBytes, SignatureDomain,
    UnlockedFormalIdentity,
};

use crate::PERSONAL_LINK_CLOCK_SKEW_MS;

const TRUSTED_DEVICE_SIGNATURE_DOMAIN: &str = "workspace.devicetrust";
const PERSONAL_TRUST_PROOF_SIGNATURE_DOMAIN: &str = "workspace.personaltrustproof";
const PERSONAL_REVOCATION_SIGNATURE_DOMAIN: &str = "workspace.personalrevocation";
const PERSONAL_DESCRIPTOR_SIGNATURE_DOMAIN: &str = "workspace.personaldescriptor";
const PERSONAL_TRUST_PROOF_ID_DOMAIN: &[u8] = b"yichen.personal-trust-proof-id.v1\0";
const PERSONAL_REVOCATION_ID_DOMAIN: &[u8] = b"yichen.personal-revocation-id.v1\0";
const PERSONAL_DESCRIPTOR_ID_DOMAIN: &[u8] = b"yichen.personal-descriptor-id.v1\0";
const PERSONAL_LINK_JOIN_SIGNATURE_DOMAIN: &str = "workspace.personal.device.link.join.v2";
const PERSONAL_LINK_CREDENTIAL_SIGNATURE_DOMAIN: &str =
    "workspace.personal.device.link.credential.v2";
const PERSONAL_LINK_RECEIPT_SIGNATURE_DOMAIN: &str = "workspace.personal.device.link.receipt.v2";
const PERSONAL_LINK_CREDENTIAL_ID_DOMAIN: &[u8] = b"yichen.personal-device-link.credential-id.v2\0";
const PERSONAL_LINK_RECEIPT_ID_DOMAIN: &[u8] = b"yichen.personal-device-link.receipt-id.v2\0";
const PERSONAL_LINK_JOIN_PROOF_DIGEST_DOMAIN: &[u8] =
    b"yichen.personal-device-link.verified-join-proof.v2\0";
const PERSONAL_LINK_INVITATION_DIGEST_DOMAIN: &[u8] =
    b"yichen.personal-device-link.verified-invitation.v2\0";
const PERSONAL_LINK_PAIR_DIGEST_DOMAIN: &[u8] = b"yichen.personal-device-link.credential-pair.v2\0";

pub fn create_trusted_device_grant(
    issuer: &RegisteredDevice,
    target: &DeviceLicense,
    capabilities: Vec<TrustedDeviceCapability>,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<TrustedDeviceGrant, TrustedDeviceGrantError> {
    if issuer.license().person_id() != target.person_id()
        || issuer.license().device_id() == target.device_id()
    {
        return Err(TrustedDeviceGrantError::new(
            TrustedDeviceGrantErrorKind::BindingMismatch,
        ));
    }
    let claims = TrustedDeviceGrantClaims {
        schema_version: TRUSTED_DEVICE_GRANT_SCHEMA_VERSION,
        person_id: issuer.license().person_id().as_str().to_owned(),
        issuer_device_id: issuer.license().device_id().as_str().to_owned(),
        issuer_device_public_key: hex(issuer.license().device_public_key().as_bytes()),
        target_device_id: target.device_id().as_str().to_owned(),
        target_device_public_key: hex(target.device_public_key().as_bytes()),
        target_device_name: target.device_name().to_owned(),
        capabilities,
        issued_at_unix_ms,
        expires_at_unix_ms,
    };
    claims
        .validate()
        .map_err(|_| TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::InvalidGrant))?;
    let signature = issuer.sign_device(
        &signature_domain()?,
        &serde_json::to_vec(&claims)
            .map_err(|_| TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::InvalidGrant))?,
    );
    let grant = TrustedDeviceGrant {
        claims,
        issuer_device_signature: hex(signature.as_bytes()),
    };
    grant
        .validate()
        .map_err(|_| TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::InvalidGrant))?;
    Ok(grant)
}

pub fn verify_trusted_device_grant(
    grant: &TrustedDeviceGrant,
    issuer: &DeviceLicense,
    target: &DeviceLicense,
    now_unix_ms: u64,
) -> Result<(), TrustedDeviceGrantError> {
    grant
        .validate()
        .map_err(|_| TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::InvalidGrant))?;
    if now_unix_ms == 0 || now_unix_ms >= grant.claims.expires_at_unix_ms {
        return Err(TrustedDeviceGrantError::new(
            TrustedDeviceGrantErrorKind::Expired,
        ));
    }
    if issuer.person_id() != target.person_id()
        || issuer.person_id().as_str() != grant.claims.person_id
        || issuer.device_id().as_str() != grant.claims.issuer_device_id
        || target.device_id().as_str() != grant.claims.target_device_id
        || hex(issuer.device_public_key().as_bytes()) != grant.claims.issuer_device_public_key
        || hex(target.device_public_key().as_bytes()) != grant.claims.target_device_public_key
    {
        return Err(TrustedDeviceGrantError::new(
            TrustedDeviceGrantErrorKind::BindingMismatch,
        ));
    }
    let signature =
        SignatureBytes::from_bytes(decode_hex::<64>(&grant.issuer_device_signature).ok_or_else(
            || TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::InvalidGrant),
        )?);
    issuer
        .device_public_key()
        .verify(
            &signature_domain()?,
            &serde_json::to_vec(&grant.claims).map_err(|_| {
                TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::InvalidGrant)
            })?,
            &signature,
        )
        .map_err(|_| TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::SignatureInvalid))
}

#[allow(clippy::too_many_arguments)]
pub fn create_personal_device_link_join_proof(
    invitation: &PersonalDeviceLinkInvitationPublic,
    invitation_secret: &PersonalDeviceLinkSecret,
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    joining_identity: &UnlockedFormalIdentity,
    joining_device: &RegisteredDevice,
    joining_workspace_id: impl Into<String>,
    signed_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<PersonalDeviceLinkJoinProof, PersonalTrustError> {
    let verified_invitation =
        crate::verify_personal_device_link_invitation_public(invitation, signed_at_unix_ms)
            .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidInvitation))?;
    require_same_identity_root(
        verified_invitation.host_identity_public_key(),
        joining_identity.identity().identity_public_key(),
    )?;
    crate::verify_personal_device_link_secret(
        &invitation.claims.invitation_secret_sha256,
        invitation_secret,
    )
    .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvitationSecretMismatch))?;
    joining_device
        .license()
        .verify(joining_identity.identity())
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    validate_link_transcript(hello, challenge, invitation)?;
    if hello.person_id != joining_identity.identity().person_id().as_str()
        || hello.device_id != joining_device.license().device_id().as_str()
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    let host = endpoint_from_invitation(invitation);
    let joining = personal_device_link_endpoint(
        joining_identity.identity().identity_public_key(),
        joining_device.license(),
        joining_workspace_id,
    )?;
    let claims = PersonalDeviceLinkJoinProofClaims {
        schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        invitation_id: invitation.claims.invitation_id.clone(),
        link_id: invitation.claims.link_id.clone(),
        host,
        joining,
        handshake_id: hello.handshake_id.clone(),
        challenge_id: challenge.challenge_id.clone(),
        client_nonce: hello.client_nonce.clone(),
        server_nonce: challenge.server_nonce.clone(),
        signed_at_unix_ms,
        expires_at_unix_ms,
    };
    claims
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    Ok(PersonalDeviceLinkJoinProof {
        joining_device_signature: sign_claims(
            joining_device,
            PERSONAL_LINK_JOIN_SIGNATURE_DOMAIN,
            &claims,
        )?,
        claims,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn verify_personal_device_link_join_proof(
    proof: &PersonalDeviceLinkJoinProof,
    invitation: &PersonalDeviceLinkInvitationPublic,
    invitation_secret: &PersonalDeviceLinkSecret,
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    joining_identity_public_key: &PublicSigningKey,
    joining_device_license: &DeviceLicense,
    now_unix_ms: u64,
) -> Result<VerifiedPersonalDeviceLinkJoinProof, PersonalTrustError> {
    let verified_invitation =
        crate::verify_personal_device_link_invitation_public(invitation, now_unix_ms)
            .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidInvitation))?;
    require_same_identity_root(
        verified_invitation.host_identity_public_key(),
        joining_identity_public_key,
    )?;
    crate::verify_personal_device_link_secret(
        &invitation.claims.invitation_secret_sha256,
        invitation_secret,
    )
    .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvitationSecretMismatch))?;
    proof
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    if now_unix_ms == 0 || now_unix_ms >= proof.claims.expires_at_unix_ms {
        return Err(PersonalTrustError::new(PersonalTrustErrorKind::Expired));
    }
    if proof.claims.signed_at_unix_ms > now_unix_ms.saturating_add(PERSONAL_LINK_CLOCK_SKEW_MS) {
        return Err(PersonalTrustError::new(PersonalTrustErrorKind::NotYetValid));
    }
    validate_link_transcript(hello, challenge, invitation)?;
    let host = endpoint_from_invitation(invitation);
    let joining = proof.claims.joining.clone();
    verify_link_endpoint(
        &host,
        verified_invitation.host_identity_public_key(),
        verified_invitation.host_device_license(),
    )?;
    verify_link_endpoint(
        &joining,
        joining_identity_public_key,
        joining_device_license,
    )?;
    if proof.claims.invitation_id != invitation.claims.invitation_id
        || proof.claims.link_id != invitation.claims.link_id
        || proof.claims.purpose != invitation.claims.purpose
        || proof.claims.host != host
        || proof.claims.handshake_id != hello.handshake_id
        || proof.claims.challenge_id != challenge.challenge_id
        || proof.claims.client_nonce != hello.client_nonce
        || proof.claims.server_nonce != challenge.server_nonce
        || joining.person_id != hello.person_id
        || joining.device_id != hello.device_id
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    verify_claims_signature(
        joining_device_license.device_public_key(),
        PERSONAL_LINK_JOIN_SIGNATURE_DOMAIN,
        &proof.claims,
        &proof.joining_device_signature,
    )?;
    Ok(VerifiedPersonalDeviceLinkJoinProof {
        host,
        joining,
        invitation_sha256: personal_link_invitation_digest(invitation)?,
        join_proof_sha256: personal_device_link_join_proof_sha256(proof)?,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn create_personal_device_link_credential(
    issuer_role: PersonalDeviceLinkRole,
    invitation: &PersonalDeviceLinkInvitationPublic,
    join_proof: &PersonalDeviceLinkJoinProof,
    verified_join_proof: &VerifiedPersonalDeviceLinkJoinProof,
    issuer_identity: &UnlockedFormalIdentity,
    issuer_device: &RegisteredDevice,
    issuer_workspace_id: impl Into<String>,
    peer_identity_public_key: &PublicSigningKey,
    peer_device_license: &DeviceLicense,
    peer_workspace_id: impl Into<String>,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
) -> Result<PersonalDeviceLinkCredential, PersonalTrustError> {
    require_same_identity_root(
        issuer_identity.identity().identity_public_key(),
        peer_identity_public_key,
    )?;
    crate::verify_personal_device_link_invitation_public(invitation, issued_at_unix_ms)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidInvitation))?;
    join_proof
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    if issued_at_unix_ms >= join_proof.claims.expires_at_unix_ms {
        return Err(PersonalTrustError::new(PersonalTrustErrorKind::Expired));
    }
    if join_proof.claims.signed_at_unix_ms
        > issued_at_unix_ms.saturating_add(PERSONAL_LINK_CLOCK_SKEW_MS)
    {
        return Err(PersonalTrustError::new(PersonalTrustErrorKind::NotYetValid));
    }
    issuer_device
        .license()
        .verify(issuer_identity.identity())
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    let issuer = personal_device_link_endpoint(
        issuer_identity.identity().identity_public_key(),
        issuer_device.license(),
        issuer_workspace_id,
    )?;
    let peer = personal_device_link_endpoint(
        peer_identity_public_key,
        peer_device_license,
        peer_workspace_id,
    )?;
    let (expected_issuer, expected_peer) = match issuer_role {
        PersonalDeviceLinkRole::InvitationHost => {
            (&join_proof.claims.host, &join_proof.claims.joining)
        }
        PersonalDeviceLinkRole::JoiningDevice => {
            (&join_proof.claims.joining, &join_proof.claims.host)
        }
    };
    if &issuer != expected_issuer
        || &peer != expected_peer
        || verified_join_proof.host != join_proof.claims.host
        || verified_join_proof.joining != join_proof.claims.joining
        || verified_join_proof.invitation_sha256 != personal_link_invitation_digest(invitation)?
        || verified_join_proof.join_proof_sha256
            != personal_device_link_join_proof_sha256(join_proof)?
        || join_proof.claims.invitation_id != invitation.claims.invitation_id
        || join_proof.claims.link_id != invitation.claims.link_id
        || join_proof.claims.purpose != invitation.claims.purpose
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    let mut claims = PersonalDeviceLinkCredentialClaims {
        schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        credential_id: placeholder_stable_id(),
        invitation_id: invitation.claims.invitation_id.clone(),
        link_id: invitation.claims.link_id.clone(),
        issuer_role,
        issuer,
        peer,
        handshake_id: join_proof.claims.handshake_id.clone(),
        challenge_id: join_proof.claims.challenge_id.clone(),
        issued_at_unix_ms,
        expires_at_unix_ms,
    };
    let join_proof_signer = match issuer_role {
        PersonalDeviceLinkRole::InvitationHost => peer_device_license,
        PersonalDeviceLinkRole::JoiningDevice => issuer_device.license(),
    };
    verify_claims_signature(
        join_proof_signer.device_public_key(),
        PERSONAL_LINK_JOIN_SIGNATURE_DOMAIN,
        &join_proof.claims,
        &join_proof.joining_device_signature,
    )?;
    claims.credential_id = personal_link_credential_id(&claims)?;
    claims
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    Ok(PersonalDeviceLinkCredential {
        issuer_device_signature: sign_claims(
            issuer_device,
            PERSONAL_LINK_CREDENTIAL_SIGNATURE_DOMAIN,
            &claims,
        )?,
        claims,
    })
}

pub fn verify_personal_device_link_credential(
    credential: &PersonalDeviceLinkCredential,
    issuer_identity_public_key: &PublicSigningKey,
    issuer_device_license: &DeviceLicense,
    peer_identity_public_key: &PublicSigningKey,
    peer_device_license: &DeviceLicense,
    now_unix_ms: u64,
) -> Result<(), PersonalTrustError> {
    require_same_identity_root(issuer_identity_public_key, peer_identity_public_key)?;
    credential
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    if credential.claims.credential_id != personal_link_credential_id(&credential.claims)? {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::StableIdentifierMismatch,
        ));
    }
    if now_unix_ms == 0 {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::InvalidContract,
        ));
    }
    if credential.claims.issued_at_unix_ms > now_unix_ms.saturating_add(PERSONAL_LINK_CLOCK_SKEW_MS)
    {
        return Err(PersonalTrustError::new(PersonalTrustErrorKind::NotYetValid));
    }
    if now_unix_ms >= credential.claims.expires_at_unix_ms {
        return Err(PersonalTrustError::new(PersonalTrustErrorKind::Expired));
    }
    verify_link_endpoint(
        &credential.claims.issuer,
        issuer_identity_public_key,
        issuer_device_license,
    )?;
    verify_link_endpoint(
        &credential.claims.peer,
        peer_identity_public_key,
        peer_device_license,
    )?;
    verify_claims_signature(
        issuer_device_license.device_public_key(),
        PERSONAL_LINK_CREDENTIAL_SIGNATURE_DOMAIN,
        &credential.claims,
        &credential.issuer_device_signature,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_personal_device_link_credential_pair(
    host_credential: PersonalDeviceLinkCredential,
    joining_credential: PersonalDeviceLinkCredential,
    host_device_license: &DeviceLicense,
    joining_device_license: &DeviceLicense,
) -> Result<PersonalDeviceLinkCredentialPair, PersonalTrustError> {
    if host_credential.claims.issuer.identity_public_key
        != joining_credential.claims.issuer.identity_public_key
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::IdentityMismatch,
        ));
    }
    let pair =
        PersonalDeviceLinkCredentialPair {
            link_id: host_credential.claims.link_id.clone(),
            host_device_license_base64: encode_base64url(&host_device_license.to_bytes().map_err(
                |_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense),
            )?),
            joining_device_license_base64: encode_base64url(
                &joining_device_license.to_bytes().map_err(|_| {
                    PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense)
                })?,
            ),
            host_credential,
            joining_credential,
        };
    pair.validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    Ok(pair)
}

pub fn verify_personal_device_link_credential_pair(
    pair: &PersonalDeviceLinkCredentialPair,
    now_unix_ms: u64,
) -> Result<VerifiedPersonalDeviceLinkCredentialPair, PersonalTrustError> {
    pair.validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    let host_identity_public_key =
        decode_link_identity_public_key(&pair.host_credential.claims.issuer.identity_public_key)?;
    let joining_identity_public_key = decode_link_identity_public_key(
        &pair.joining_credential.claims.issuer.identity_public_key,
    )?;
    let host_device_license = decode_link_device_license(&pair.host_device_license_base64)?;
    let joining_device_license = decode_link_device_license(&pair.joining_device_license_base64)?;
    verify_personal_device_link_credential(
        &pair.host_credential,
        &host_identity_public_key,
        &host_device_license,
        &joining_identity_public_key,
        &joining_device_license,
        now_unix_ms,
    )?;
    verify_personal_device_link_credential(
        &pair.joining_credential,
        &joining_identity_public_key,
        &joining_device_license,
        &host_identity_public_key,
        &host_device_license,
        now_unix_ms,
    )?;
    Ok(VerifiedPersonalDeviceLinkCredentialPair {
        link_id: pair.link_id.clone(),
        credential_pair_sha256: personal_link_pair_digest(pair)?,
        host: pair.host_credential.claims.issuer.clone(),
        joining: pair.joining_credential.claims.issuer.clone(),
        host_identity_public_key,
        host_device_license,
        joining_identity_public_key,
        joining_device_license,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn verify_personal_device_link_connection(
    pair: &PersonalDeviceLinkCredentialPair,
    local_identity_public_key: &PublicSigningKey,
    local_device_license: &DeviceLicense,
    local_workspace_id: &str,
    peer_workspace_descriptor: &PersonalWorkspaceDescriptor,
    now_unix_ms: u64,
) -> Result<VerifiedPersonalDeviceLinkCredentialPair, PersonalTrustError> {
    let local_person_id = PersonId::from_public_key(local_identity_public_key);
    local_device_license
        .verify_public(&local_person_id, local_identity_public_key)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    let verified = verify_personal_device_link_credential_pair(pair, now_unix_ms)?;
    let host_is_local = verified.host.person_id == local_person_id.as_str();
    let local = if host_is_local {
        verified.host()
    } else {
        verified.joining()
    };
    let peer = verified
        .peer_for_local_person(local_person_id.as_str())
        .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::BindingMismatch))?;
    let peer_device_license = if host_is_local {
        &verified.joining_device_license
    } else {
        &verified.host_device_license
    };
    verify_personal_workspace_descriptor(peer_workspace_descriptor, peer_device_license)?;
    let descriptor = &peer_workspace_descriptor.claims;
    if local.device_id != local_device_license.device_id().as_str()
        || local.identity_public_key != hex(local_identity_public_key.as_bytes())
        || local.device_public_key != hex(local_device_license.device_public_key().as_bytes())
        || local.workspace_id != local_workspace_id
        || peer.person_id != descriptor.person_id
        || peer.device_id != descriptor.owner_device_id
        || peer.device_public_key != descriptor.owner_device_public_key
        || peer.workspace_id != descriptor.workspace_id
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    Ok(verified)
}

#[allow(clippy::too_many_arguments)]
pub fn create_personal_device_link_receipt(
    pair: &PersonalDeviceLinkCredentialPair,
    verified_pair: &VerifiedPersonalDeviceLinkCredentialPair,
    local_role: PersonalDeviceLinkRole,
    local_device: &RegisteredDevice,
    relationship_revision: u64,
    governance_revision: u64,
    binding_scope_sha256: Option<String>,
    completed_at_unix_ms: u64,
) -> Result<PersonalDeviceLinkReceipt, PersonalTrustError> {
    pair.validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    let credential_pair_sha256 = personal_link_pair_digest(pair)?;
    if verified_pair.link_id != pair.link_id
        || verified_pair.credential_pair_sha256 != credential_pair_sha256
        || verified_pair.host != pair.host_credential.claims.issuer
        || verified_pair.joining != pair.joining_credential.claims.issuer
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    let (local_credential, peer_credential) = match local_role {
        PersonalDeviceLinkRole::InvitationHost => (&pair.host_credential, &pair.joining_credential),
        PersonalDeviceLinkRole::JoiningDevice => (&pair.joining_credential, &pair.host_credential),
    };
    if local_credential.claims.issuer.device_id != local_device.license().device_id().as_str() {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    let mut claims = PersonalDeviceLinkReceiptClaims {
        schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        receipt_id: placeholder_stable_id(),
        link_id: pair.link_id.clone(),
        local_role,
        stage: PersonalDeviceLinkReceiptStage::IdentityAssociated,
        local: local_credential.claims.issuer.clone(),
        peer: local_credential.claims.peer.clone(),
        local_credential_id: local_credential.claims.credential_id.clone(),
        peer_credential_id: peer_credential.claims.credential_id.clone(),
        credential_pair_sha256,
        ready: true,
        relationship_revision,
        governance_revision,
        binding_scope_sha256,
        completed_at_unix_ms,
    };
    claims.receipt_id = personal_link_receipt_id(&claims)?;
    claims
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    Ok(PersonalDeviceLinkReceipt {
        local_device_signature: sign_claims(
            local_device,
            PERSONAL_LINK_RECEIPT_SIGNATURE_DOMAIN,
            &claims,
        )?,
        claims,
    })
}

pub fn verify_personal_device_link_receipt(
    receipt: &PersonalDeviceLinkReceipt,
    pair: &PersonalDeviceLinkCredentialPair,
    verified_pair: &VerifiedPersonalDeviceLinkCredentialPair,
    local_device_license: &DeviceLicense,
) -> Result<(), PersonalTrustError> {
    receipt
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    pair.validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    let credential_pair_sha256 = personal_link_pair_digest(pair)?;
    if verified_pair.link_id != pair.link_id
        || verified_pair.credential_pair_sha256 != credential_pair_sha256
        || verified_pair.host != pair.host_credential.claims.issuer
        || verified_pair.joining != pair.joining_credential.claims.issuer
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    if receipt.claims.receipt_id != personal_link_receipt_id(&receipt.claims)? {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::StableIdentifierMismatch,
        ));
    }
    let (local_credential, peer_credential) = match receipt.claims.local_role {
        PersonalDeviceLinkRole::InvitationHost => (&pair.host_credential, &pair.joining_credential),
        PersonalDeviceLinkRole::JoiningDevice => (&pair.joining_credential, &pair.host_credential),
    };
    if receipt.claims.link_id != pair.link_id
        || receipt.claims.credential_pair_sha256 != credential_pair_sha256
        || receipt.claims.purpose != local_credential.claims.purpose
        || receipt.claims.local != local_credential.claims.issuer
        || receipt.claims.peer != local_credential.claims.peer
        || receipt.claims.local_credential_id != local_credential.claims.credential_id
        || receipt.claims.peer_credential_id != peer_credential.claims.credential_id
        || receipt.claims.local.device_id != local_device_license.device_id().as_str()
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    verify_claims_signature(
        local_device_license.device_public_key(),
        PERSONAL_LINK_RECEIPT_SIGNATURE_DOMAIN,
        &receipt.claims,
        &receipt.local_device_signature,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPersonalDeviceLinkJoinProof {
    host: PersonalDeviceLinkEndpoint,
    joining: PersonalDeviceLinkEndpoint,
    invitation_sha256: String,
    join_proof_sha256: String,
}

impl VerifiedPersonalDeviceLinkJoinProof {
    #[must_use]
    pub const fn host(&self) -> &PersonalDeviceLinkEndpoint {
        &self.host
    }

    #[must_use]
    pub const fn joining(&self) -> &PersonalDeviceLinkEndpoint {
        &self.joining
    }

    #[must_use]
    pub fn invitation_sha256(&self) -> &str {
        &self.invitation_sha256
    }

    #[must_use]
    pub fn join_proof_sha256(&self) -> &str {
        &self.join_proof_sha256
    }
}

pub struct VerifiedPersonalDeviceLinkCredentialPair {
    link_id: String,
    credential_pair_sha256: String,
    host: PersonalDeviceLinkEndpoint,
    joining: PersonalDeviceLinkEndpoint,
    host_identity_public_key: PublicSigningKey,
    host_device_license: DeviceLicense,
    joining_identity_public_key: PublicSigningKey,
    joining_device_license: DeviceLicense,
}

impl VerifiedPersonalDeviceLinkCredentialPair {
    #[must_use]
    pub fn link_id(&self) -> &str {
        &self.link_id
    }

    #[must_use]
    pub fn credential_pair_sha256(&self) -> &str {
        &self.credential_pair_sha256
    }

    #[must_use]
    pub const fn host(&self) -> &PersonalDeviceLinkEndpoint {
        &self.host
    }

    #[must_use]
    pub const fn joining(&self) -> &PersonalDeviceLinkEndpoint {
        &self.joining
    }

    #[must_use]
    pub const fn host_identity_public_key(&self) -> &PublicSigningKey {
        &self.host_identity_public_key
    }

    #[must_use]
    pub const fn host_device_license(&self) -> &DeviceLicense {
        &self.host_device_license
    }

    #[must_use]
    pub const fn joining_identity_public_key(&self) -> &PublicSigningKey {
        &self.joining_identity_public_key
    }

    #[must_use]
    pub const fn joining_device_license(&self) -> &DeviceLicense {
        &self.joining_device_license
    }

    #[must_use]
    pub fn peer_for_local_person(
        &self,
        local_person_id: &str,
    ) -> Option<&PersonalDeviceLinkEndpoint> {
        if self.host.person_id == local_person_id {
            Some(&self.joining)
        } else if self.joining.person_id == local_person_id {
            Some(&self.host)
        } else {
            None
        }
    }

    #[must_use]
    pub fn local_role(&self, local_person_id: &str) -> Option<PersonalDeviceLinkRole> {
        if self.host.person_id == local_person_id {
            Some(PersonalDeviceLinkRole::InvitationHost)
        } else if self.joining.person_id == local_person_id {
            Some(PersonalDeviceLinkRole::JoiningDevice)
        } else {
            None
        }
    }

    #[must_use]
    pub fn peer_identity_public_key_for_local_person(
        &self,
        local_person_id: &str,
    ) -> Option<&PublicSigningKey> {
        match self.local_role(local_person_id)? {
            PersonalDeviceLinkRole::InvitationHost => Some(&self.joining_identity_public_key),
            PersonalDeviceLinkRole::JoiningDevice => Some(&self.host_identity_public_key),
        }
    }

    #[must_use]
    pub fn peer_device_license_for_local_person(
        &self,
        local_person_id: &str,
    ) -> Option<&DeviceLicense> {
        match self.local_role(local_person_id)? {
            PersonalDeviceLinkRole::InvitationHost => Some(&self.joining_device_license),
            PersonalDeviceLinkRole::JoiningDevice => Some(&self.host_device_license),
        }
    }
}

/// Encodes a formal identity-signed device license for bounded trust-bundle transport.
pub fn personal_device_license_record(
    license: &DeviceLicense,
) -> Result<PersonalDeviceLicenseRecord, PersonalTrustError> {
    let record =
        PersonalDeviceLicenseRecord {
            person_id: license.person_id().as_str().to_owned(),
            device_id: license.device_id().as_str().to_owned(),
            device_public_key: hex(license.device_public_key().as_bytes()),
            device_name: license.device_name().to_owned(),
            device_license_base64: encode_base64url(&license.to_bytes().map_err(|_| {
                PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense)
            })?),
        };
    record
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    Ok(record)
}

pub fn create_personal_device_trust_proof(
    issuer: &RegisteredDevice,
    target: &DeviceLicense,
    mut supersedes_revocation_ids: Vec<String>,
    approved_at_unix_ms: u64,
) -> Result<PersonalDeviceTrustProof, PersonalTrustError> {
    require_distinct_same_person(issuer.license(), target)?;
    supersedes_revocation_ids.sort();
    if supersedes_revocation_ids
        .windows(2)
        .any(|pair| pair[0] == pair[1])
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::InvalidContract,
        ));
    }
    let mut claims = PersonalDeviceTrustProofClaims {
        schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
        proof_id: placeholder_stable_id(),
        person_id: issuer.license().person_id().as_str().to_owned(),
        issuer_device_id: issuer.license().device_id().as_str().to_owned(),
        issuer_device_public_key: hex(issuer.license().device_public_key().as_bytes()),
        target_device_id: target.device_id().as_str().to_owned(),
        target_device_public_key: hex(target.device_public_key().as_bytes()),
        target_device_name: target.device_name().to_owned(),
        supersedes_revocation_ids,
        approved_at_unix_ms,
    };
    claims.proof_id = personal_trust_proof_id(&claims)?;
    claims
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    let signature = sign_claims(issuer, PERSONAL_TRUST_PROOF_SIGNATURE_DOMAIN, &claims)?;
    Ok(PersonalDeviceTrustProof {
        claims,
        issuer_device_signature: signature,
    })
}

pub fn verify_personal_device_trust_proof(
    proof: &PersonalDeviceTrustProof,
    issuer: &DeviceLicense,
    target: &DeviceLicense,
) -> Result<(), PersonalTrustError> {
    proof
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    require_distinct_same_person(issuer, target)?;
    if proof.claims.proof_id != personal_trust_proof_id(&proof.claims)? {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::StableIdentifierMismatch,
        ));
    }
    if !proof_binding_matches(
        &proof.claims.person_id,
        &proof.claims.issuer_device_id,
        &proof.claims.issuer_device_public_key,
        &proof.claims.target_device_id,
        &proof.claims.target_device_public_key,
        issuer,
        target,
    ) || proof.claims.target_device_name != target.device_name()
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    verify_claims_signature(
        issuer.device_public_key(),
        PERSONAL_TRUST_PROOF_SIGNATURE_DOMAIN,
        &proof.claims,
        &proof.issuer_device_signature,
    )
}

pub fn create_personal_device_revocation(
    issuer: &RegisteredDevice,
    target: &DeviceLicense,
    mut revoked_proof_ids: Vec<String>,
    revoked_at_unix_ms: u64,
) -> Result<PersonalDeviceRevocation, PersonalTrustError> {
    require_distinct_same_person(issuer.license(), target)?;
    revoked_proof_ids.sort();
    if revoked_proof_ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::InvalidContract,
        ));
    }
    let mut claims = PersonalDeviceRevocationClaims {
        schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
        revocation_id: placeholder_stable_id(),
        person_id: issuer.license().person_id().as_str().to_owned(),
        issuer_device_id: issuer.license().device_id().as_str().to_owned(),
        issuer_device_public_key: hex(issuer.license().device_public_key().as_bytes()),
        target_device_id: target.device_id().as_str().to_owned(),
        target_device_public_key: hex(target.device_public_key().as_bytes()),
        revoked_proof_ids,
        revoked_at_unix_ms,
    };
    claims.revocation_id = personal_revocation_id(&claims)?;
    claims
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    let signature = sign_claims(issuer, PERSONAL_REVOCATION_SIGNATURE_DOMAIN, &claims)?;
    Ok(PersonalDeviceRevocation {
        claims,
        issuer_device_signature: signature,
    })
}

pub fn verify_personal_device_revocation(
    revocation: &PersonalDeviceRevocation,
    issuer: &DeviceLicense,
    target: &DeviceLicense,
) -> Result<(), PersonalTrustError> {
    revocation
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    require_distinct_same_person(issuer, target)?;
    if revocation.claims.revocation_id != personal_revocation_id(&revocation.claims)? {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::StableIdentifierMismatch,
        ));
    }
    if !proof_binding_matches(
        &revocation.claims.person_id,
        &revocation.claims.issuer_device_id,
        &revocation.claims.issuer_device_public_key,
        &revocation.claims.target_device_id,
        &revocation.claims.target_device_public_key,
        issuer,
        target,
    ) {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    verify_claims_signature(
        issuer.device_public_key(),
        PERSONAL_REVOCATION_SIGNATURE_DOMAIN,
        &revocation.claims,
        &revocation.issuer_device_signature,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn create_personal_workspace_descriptor(
    owner: &RegisteredDevice,
    workspace_id: impl Into<String>,
    display_name: impl Into<String>,
    tls_certificate_der: &[u8],
    tls_certificate_sha256: impl Into<String>,
    mut candidate_addresses: Vec<String>,
    revision: u64,
    updated_at_unix_ms: u64,
) -> Result<PersonalWorkspaceDescriptor, PersonalTrustError> {
    candidate_addresses.sort();
    if candidate_addresses
        .windows(2)
        .any(|pair| pair[0] == pair[1])
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::InvalidContract,
        ));
    }
    let mut claims = PersonalWorkspaceDescriptorClaims {
        schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
        descriptor_id: placeholder_stable_id(),
        person_id: owner.license().person_id().as_str().to_owned(),
        owner_device_id: owner.license().device_id().as_str().to_owned(),
        owner_device_public_key: hex(owner.license().device_public_key().as_bytes()),
        workspace_id: workspace_id.into(),
        display_name: display_name.into(),
        tls_certificate_der_base64: encode_base64url(tls_certificate_der),
        tls_certificate_sha256: tls_certificate_sha256.into(),
        candidate_addresses,
        revision,
        updated_at_unix_ms,
    };
    claims.descriptor_id = personal_workspace_descriptor_id(&claims)?;
    claims
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    let signature = sign_claims(owner, PERSONAL_DESCRIPTOR_SIGNATURE_DOMAIN, &claims)?;
    Ok(PersonalWorkspaceDescriptor {
        claims,
        owner_device_signature: signature,
    })
}

pub fn verify_personal_workspace_descriptor(
    descriptor: &PersonalWorkspaceDescriptor,
    owner: &DeviceLicense,
) -> Result<(), PersonalTrustError> {
    descriptor
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    if descriptor.claims.descriptor_id != personal_workspace_descriptor_id(&descriptor.claims)? {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::StableIdentifierMismatch,
        ));
    }
    if owner.person_id().as_str() != descriptor.claims.person_id
        || owner.device_id().as_str() != descriptor.claims.owner_device_id
        || hex(owner.device_public_key().as_bytes()) != descriptor.claims.owner_device_public_key
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    verify_claims_signature(
        owner.device_public_key(),
        PERSONAL_DESCRIPTOR_SIGNATURE_DOMAIN,
        &descriptor.claims,
        &descriptor.owner_device_signature,
    )
}

/// Verifies every cryptographic record, then derives the devices reachable from the fixed root.
/// Records issued by an unreachable (including revoked) device remain auditable but cannot grant
/// trust or publish an active workspace descriptor.
pub fn verify_personal_trust_bundle(
    bundle: &PersonalTrustBundle,
    identity_public_key: &PublicSigningKey,
) -> Result<VerifiedPersonalTrustBundle, PersonalTrustError> {
    verify_personal_trust_bundle_with_local_rejections(bundle, identity_public_key, &[])
}

pub fn verify_personal_trust_bundle_with_local_rejections(
    bundle: &PersonalTrustBundle,
    identity_public_key: &PublicSigningKey,
    locally_rejected_device_ids: &[String],
) -> Result<VerifiedPersonalTrustBundle, PersonalTrustError> {
    bundle
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    if serde_json::to_vec(bundle)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::SerializationFailed))?
        .len()
        > PERSONAL_TRUST_MAX_BUNDLE_BYTES
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BundleTooLarge,
        ));
    }

    let expected_person_id = PersonId::from_public_key(identity_public_key);
    if expected_person_id.as_str() != bundle.person_id {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::IdentityMismatch,
        ));
    }
    let local_rejections = validate_local_rejections(locally_rejected_device_ids)?;
    if local_rejections.contains(&bundle.trust_root_device_id) {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::TrustRootRejected,
        ));
    }

    let mut licenses = BTreeMap::new();
    let mut public_keys = BTreeSet::new();
    for record in &bundle.device_licenses {
        let license =
            decode_and_verify_device_license(record, &expected_person_id, identity_public_key)?;
        if !public_keys.insert(record.device_public_key.clone())
            || licenses.insert(record.device_id.clone(), license).is_some()
        {
            return Err(PersonalTrustError::new(
                PersonalTrustErrorKind::DeviceBindingConflict,
            ));
        }
    }
    if !licenses.contains_key(&bundle.trust_root_device_id) {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::MissingDeviceLicense,
        ));
    }

    for proof in &bundle.proofs {
        let issuer = require_license(&licenses, &proof.claims.issuer_device_id)?;
        let target = require_license(&licenses, &proof.claims.target_device_id)?;
        verify_personal_device_trust_proof(proof, issuer, target)?;
    }
    ensure_acyclic_proof_graph(bundle)?;
    let mut revocations_by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut revocation_targets = BTreeMap::new();
    for revocation in &bundle.revocations {
        if revocation.claims.target_device_id == bundle.trust_root_device_id {
            return Err(PersonalTrustError::new(
                PersonalTrustErrorKind::TrustRootRejected,
            ));
        }
        let issuer = require_license(&licenses, &revocation.claims.issuer_device_id)?;
        let target = require_license(&licenses, &revocation.claims.target_device_id)?;
        verify_personal_device_revocation(revocation, issuer, target)?;
        for proof_id in &revocation.claims.revoked_proof_ids {
            let proof = bundle
                .proofs
                .binary_search_by(|proof| proof.claims.proof_id.cmp(proof_id))
                .ok()
                .and_then(|index| bundle.proofs.get(index));
            if proof.is_none_or(|proof| {
                proof.claims.target_device_id != revocation.claims.target_device_id
            }) {
                return Err(PersonalTrustError::new(
                    PersonalTrustErrorKind::MissingProof,
                ));
            }
        }
        revocation_targets.insert(
            revocation.claims.revocation_id.clone(),
            revocation.claims.target_device_id.clone(),
        );
        revocations_by_target
            .entry(revocation.claims.target_device_id.clone())
            .or_default()
            .insert(revocation.claims.revocation_id.clone());
    }
    for proof in &bundle.proofs {
        for revocation_id in &proof.claims.supersedes_revocation_ids {
            if revocation_targets
                .get(revocation_id)
                .is_none_or(|target| target != &proof.claims.target_device_id)
            {
                return Err(PersonalTrustError::new(
                    PersonalTrustErrorKind::MissingRevocation,
                ));
            }
        }
    }
    for descriptor in &bundle.workspace_descriptors {
        let owner = require_license(&licenses, &descriptor.claims.owner_device_id)?;
        verify_personal_workspace_descriptor(descriptor, owner)?;
    }

    let mut reachable_device_ids = BTreeSet::from([bundle.trust_root_device_id.clone()]);
    loop {
        let before = reachable_device_ids.len();
        for proof in &bundle.proofs {
            if !reachable_device_ids.contains(&proof.claims.issuer_device_id)
                || local_rejections.contains(&proof.claims.target_device_id)
                || !proof_covers_revocations(proof, &revocations_by_target)
            {
                continue;
            }
            reachable_device_ids.insert(proof.claims.target_device_id.clone());
        }
        if reachable_device_ids.len() == before {
            break;
        }
    }

    let active_proof_ids = bundle
        .proofs
        .iter()
        .filter(|proof| {
            reachable_device_ids.contains(&proof.claims.issuer_device_id)
                && reachable_device_ids.contains(&proof.claims.target_device_id)
                && proof_covers_revocations(proof, &revocations_by_target)
        })
        .map(|proof| proof.claims.proof_id.clone())
        .collect();
    let active_descriptor_ids = bundle
        .workspace_descriptors
        .iter()
        .filter(|descriptor| reachable_device_ids.contains(&descriptor.claims.owner_device_id))
        .map(|descriptor| descriptor.claims.descriptor_id.clone())
        .collect();

    Ok(VerifiedPersonalTrustBundle {
        person_id: bundle.person_id.clone(),
        trust_root_device_id: bundle.trust_root_device_id.clone(),
        reachable_device_ids,
        active_proof_ids,
        active_descriptor_ids,
        locally_rejected_device_ids: local_rejections,
    })
}

/// Deterministically unions two already signed trust bundles. Local rejection state is never
/// carried by a bundle and is supplied separately so a synchronized approval cannot erase it.
pub fn merge_personal_trust_bundles(
    local: &PersonalTrustBundle,
    incoming: &PersonalTrustBundle,
    identity_public_key: &PublicSigningKey,
    locally_rejected_device_ids: &[String],
) -> Result<PersonalTrustBundle, PersonalTrustError> {
    verify_personal_trust_bundle_with_local_rejections(
        local,
        identity_public_key,
        locally_rejected_device_ids,
    )?;
    verify_personal_trust_bundle_with_local_rejections(
        incoming,
        identity_public_key,
        locally_rejected_device_ids,
    )?;
    if local.person_id != incoming.person_id {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::IdentityMismatch,
        ));
    }
    if local.trust_root_device_id != incoming.trust_root_device_id {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::TrustRootChanged,
        ));
    }

    let device_licenses = merge_records(
        &local.device_licenses,
        &incoming.device_licenses,
        |record| record.device_id.as_str(),
    )?;
    let proofs = merge_records(&local.proofs, &incoming.proofs, |proof| {
        proof.claims.proof_id.as_str()
    })?;
    let revocations = merge_records(&local.revocations, &incoming.revocations, |revocation| {
        revocation.claims.revocation_id.as_str()
    })?;

    let mut descriptors = BTreeMap::<String, PersonalWorkspaceDescriptor>::new();
    for descriptor in local
        .workspace_descriptors
        .iter()
        .chain(&incoming.workspace_descriptors)
    {
        match descriptors.get(&descriptor.claims.descriptor_id) {
            None => {
                descriptors.insert(descriptor.claims.descriptor_id.clone(), descriptor.clone());
            }
            Some(existing) if existing == descriptor => {}
            Some(existing) if existing.claims.revision < descriptor.claims.revision => {
                descriptors.insert(descriptor.claims.descriptor_id.clone(), descriptor.clone());
            }
            Some(existing) if existing.claims.revision == descriptor.claims.revision => {
                return Err(PersonalTrustError::new(
                    PersonalTrustErrorKind::DescriptorConflict,
                ));
            }
            Some(_) => {}
        }
    }

    let merged = PersonalTrustBundle {
        schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
        person_id: local.person_id.clone(),
        trust_root_device_id: local.trust_root_device_id.clone(),
        device_licenses,
        proofs,
        revocations,
        workspace_descriptors: descriptors.into_values().collect(),
    };
    verify_personal_trust_bundle_with_local_rejections(
        &merged,
        identity_public_key,
        locally_rejected_device_ids,
    )?;
    Ok(merged)
}

fn merge_records<T, F>(
    local: &[T],
    incoming: &[T],
    mut identifier: F,
) -> Result<Vec<T>, PersonalTrustError>
where
    T: Clone + Eq,
    F: for<'a> FnMut(&'a T) -> &'a str,
{
    let mut records = BTreeMap::<String, T>::new();
    for record in local.iter().chain(incoming) {
        let id = identifier(record);
        if records.get(id).is_some_and(|existing| existing != record) {
            return Err(PersonalTrustError::new(
                PersonalTrustErrorKind::RecordConflict,
            ));
        }
        records
            .entry(id.to_owned())
            .or_insert_with(|| record.clone());
    }
    Ok(records.into_values().collect())
}

fn proof_covers_revocations(
    proof: &PersonalDeviceTrustProof,
    revocations_by_target: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    revocations_by_target
        .get(&proof.claims.target_device_id)
        .is_none_or(|revocations| {
            revocations.iter().all(|revocation_id| {
                proof
                    .claims
                    .supersedes_revocation_ids
                    .binary_search(revocation_id)
                    .is_ok()
            })
        })
}

fn ensure_acyclic_proof_graph(bundle: &PersonalTrustBundle) -> Result<(), PersonalTrustError> {
    let mut adjacency: BTreeMap<String, BTreeSet<String>> = bundle
        .device_licenses
        .iter()
        .map(|license| (license.device_id.clone(), BTreeSet::new()))
        .collect();
    let mut indegree: BTreeMap<String, usize> = adjacency
        .keys()
        .map(|device_id| (device_id.clone(), 0))
        .collect();
    for proof in &bundle.proofs {
        let targets = adjacency
            .get_mut(&proof.claims.issuer_device_id)
            .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::MissingDeviceLicense))?;
        if targets.insert(proof.claims.target_device_id.clone()) {
            let value = indegree
                .get_mut(&proof.claims.target_device_id)
                .ok_or_else(|| {
                    PersonalTrustError::new(PersonalTrustErrorKind::MissingDeviceLicense)
                })?;
            *value = value.saturating_add(1);
        }
    }
    let mut ready = indegree
        .iter()
        .filter(|(_, value)| **value == 0)
        .map(|(device_id, _)| device_id.clone())
        .collect::<BTreeSet<_>>();
    let mut visited = 0_usize;
    while let Some(device_id) = ready.pop_first() {
        visited = visited.saturating_add(1);
        if let Some(targets) = adjacency.get(&device_id) {
            for target in targets {
                let value = indegree.get_mut(target).ok_or_else(|| {
                    PersonalTrustError::new(PersonalTrustErrorKind::MissingDeviceLicense)
                })?;
                *value = value.saturating_sub(1);
                if *value == 0 {
                    ready.insert(target.clone());
                }
            }
        }
    }
    if visited != indegree.len() {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::CyclicProofGraph,
        ));
    }
    Ok(())
}

fn validate_local_rejections(values: &[String]) -> Result<BTreeSet<String>, PersonalTrustError> {
    if values.len() > PERSONAL_TRUST_MAX_REVOCATIONS {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::InvalidLocalRejection,
        ));
    }
    let mut output = BTreeSet::new();
    for value in values {
        if decode_hex::<16>(value).is_none() || !output.insert(value.clone()) {
            return Err(PersonalTrustError::new(
                PersonalTrustErrorKind::InvalidLocalRejection,
            ));
        }
    }
    Ok(output)
}

fn decode_and_verify_device_license(
    record: &PersonalDeviceLicenseRecord,
    expected_person_id: &PersonId,
    identity_public_key: &PublicSigningKey,
) -> Result<DeviceLicense, PersonalTrustError> {
    let bytes = decode_base64url(&record.device_license_base64)
        .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    let license = DeviceLicense::from_bytes(&bytes)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    license
        .verify_public(expected_person_id, identity_public_key)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    if license.person_id().as_str() != record.person_id
        || license.device_id().as_str() != record.device_id
        || hex(license.device_public_key().as_bytes()) != record.device_public_key
        || license.device_name() != record.device_name
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::DeviceBindingConflict,
        ));
    }
    Ok(license)
}

fn require_license<'a>(
    licenses: &'a BTreeMap<String, DeviceLicense>,
    device_id: &str,
) -> Result<&'a DeviceLicense, PersonalTrustError> {
    licenses
        .get(device_id)
        .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::MissingDeviceLicense))
}

fn require_distinct_same_person(
    issuer: &DeviceLicense,
    target: &DeviceLicense,
) -> Result<(), PersonalTrustError> {
    if issuer.person_id() != target.person_id()
        || issuer.device_id() == target.device_id()
        || issuer.device_public_key() == target.device_public_key()
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn proof_binding_matches(
    person_id: &str,
    issuer_device_id: &str,
    issuer_device_public_key: &str,
    target_device_id: &str,
    target_device_public_key: &str,
    issuer: &DeviceLicense,
    target: &DeviceLicense,
) -> bool {
    issuer.person_id() == target.person_id()
        && issuer.person_id().as_str() == person_id
        && issuer.device_id().as_str() == issuer_device_id
        && target.device_id().as_str() == target_device_id
        && hex(issuer.device_public_key().as_bytes()) == issuer_device_public_key
        && hex(target.device_public_key().as_bytes()) == target_device_public_key
}

fn require_same_identity_root(
    host: &PublicSigningKey,
    peer: &PublicSigningKey,
) -> Result<(), PersonalTrustError> {
    if host != peer {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::IdentityMismatch,
        ));
    }
    Ok(())
}

fn validate_link_transcript(
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    invitation: &PersonalDeviceLinkInvitationPublic,
) -> Result<(), PersonalTrustError> {
    hello
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    challenge
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    if hello.intent != RemoteHandshakeIntent::TrustedDeviceAuthentication
        || hello.target_workspace_id != invitation.claims.host_workspace_id
        || challenge.workspace_id != invitation.claims.host_workspace_id
        || challenge.server_id != invitation.claims.host_device_id
        || challenge.handshake_id != hello.handshake_id
    {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

fn endpoint_from_invitation(
    invitation: &PersonalDeviceLinkInvitationPublic,
) -> PersonalDeviceLinkEndpoint {
    PersonalDeviceLinkEndpoint {
        person_id: invitation.claims.host_person_id.clone(),
        identity_public_key: invitation.claims.host_identity_public_key.clone(),
        device_id: invitation.claims.host_device_id.clone(),
        device_public_key: invitation.claims.host_device_public_key.clone(),
        workspace_id: invitation.claims.host_workspace_id.clone(),
    }
}

fn personal_device_link_endpoint(
    identity_public_key: &PublicSigningKey,
    device_license: &DeviceLicense,
    workspace_id: impl Into<String>,
) -> Result<PersonalDeviceLinkEndpoint, PersonalTrustError> {
    let person_id = PersonId::from_public_key(identity_public_key);
    device_license
        .verify_public(&person_id, identity_public_key)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    let endpoint = PersonalDeviceLinkEndpoint {
        person_id: person_id.as_str().to_owned(),
        identity_public_key: hex(identity_public_key.as_bytes()),
        device_id: device_license.device_id().as_str().to_owned(),
        device_public_key: hex(device_license.device_public_key().as_bytes()),
        workspace_id: workspace_id.into(),
    };
    endpoint
        .validate()
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?;
    Ok(endpoint)
}

fn verify_link_endpoint(
    endpoint: &PersonalDeviceLinkEndpoint,
    identity_public_key: &PublicSigningKey,
    device_license: &DeviceLicense,
) -> Result<(), PersonalTrustError> {
    let expected = personal_device_link_endpoint(
        identity_public_key,
        device_license,
        endpoint.workspace_id.clone(),
    )?;
    if &expected != endpoint {
        return Err(PersonalTrustError::new(
            PersonalTrustErrorKind::BindingMismatch,
        ));
    }
    Ok(())
}

fn decode_link_identity_public_key(value: &str) -> Result<PublicSigningKey, PersonalTrustError> {
    PublicSigningKey::from_bytes(
        decode_hex::<32>(value)
            .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?,
    )
    .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))
}

fn decode_link_device_license(value: &str) -> Result<DeviceLicense, PersonalTrustError> {
    let bytes = decode_base64url(value)
        .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))?;
    DeviceLicense::from_bytes(&bytes)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::InvalidDeviceLicense))
}

fn sign_claims<T: Serialize>(
    signer: &RegisteredDevice,
    domain: &str,
    claims: &T,
) -> Result<String, PersonalTrustError> {
    let domain = SignatureDomain::new(domain)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::CryptoUnavailable))?;
    let bytes = serde_json::to_vec(claims)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::SerializationFailed))?;
    Ok(hex(signer.sign_device(&domain, &bytes).as_bytes()))
}

fn verify_claims_signature<T: Serialize>(
    public_key: &PublicSigningKey,
    domain: &str,
    claims: &T,
    signature: &str,
) -> Result<(), PersonalTrustError> {
    let domain = SignatureDomain::new(domain)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::CryptoUnavailable))?;
    let signature = SignatureBytes::from_bytes(
        decode_hex::<64>(signature)
            .ok_or_else(|| PersonalTrustError::new(PersonalTrustErrorKind::InvalidContract))?,
    );
    let bytes = serde_json::to_vec(claims)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::SerializationFailed))?;
    public_key
        .verify(&domain, &bytes, &signature)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::SignatureInvalid))
}

fn personal_trust_proof_id(
    claims: &PersonalDeviceTrustProofClaims,
) -> Result<String, PersonalTrustError> {
    let mut material = claims.clone();
    material.proof_id = placeholder_stable_id();
    stable_identifier(PERSONAL_TRUST_PROOF_ID_DOMAIN, &material)
}

fn personal_revocation_id(
    claims: &PersonalDeviceRevocationClaims,
) -> Result<String, PersonalTrustError> {
    let mut material = claims.clone();
    material.revocation_id = placeholder_stable_id();
    stable_identifier(PERSONAL_REVOCATION_ID_DOMAIN, &material)
}

fn personal_workspace_descriptor_id(
    claims: &PersonalWorkspaceDescriptorClaims,
) -> Result<String, PersonalTrustError> {
    #[derive(Serialize)]
    struct StableDescriptorIdentity<'a> {
        schema_version: u16,
        person_id: &'a str,
        owner_device_id: &'a str,
        owner_device_public_key: &'a str,
        workspace_id: &'a str,
    }
    stable_identifier(
        PERSONAL_DESCRIPTOR_ID_DOMAIN,
        &StableDescriptorIdentity {
            schema_version: claims.schema_version,
            person_id: &claims.person_id,
            owner_device_id: &claims.owner_device_id,
            owner_device_public_key: &claims.owner_device_public_key,
            workspace_id: &claims.workspace_id,
        },
    )
}

fn personal_link_credential_id(
    claims: &PersonalDeviceLinkCredentialClaims,
) -> Result<String, PersonalTrustError> {
    let mut material = claims.clone();
    material.credential_id = placeholder_stable_id();
    stable_identifier(PERSONAL_LINK_CREDENTIAL_ID_DOMAIN, &material)
}

fn personal_link_receipt_id(
    claims: &PersonalDeviceLinkReceiptClaims,
) -> Result<String, PersonalTrustError> {
    let mut material = claims.clone();
    material.receipt_id = placeholder_stable_id();
    stable_identifier(PERSONAL_LINK_RECEIPT_ID_DOMAIN, &material)
}

fn personal_link_invitation_digest(
    invitation: &PersonalDeviceLinkInvitationPublic,
) -> Result<String, PersonalTrustError> {
    stable_identifier(PERSONAL_LINK_INVITATION_DIGEST_DOMAIN, invitation)
}

/// Returns the canonical digest of the complete signed join proof.
///
/// This only provides exact replay equality for already-verified proofs; it does not verify the
/// proof, invitation secret, challenge, licenses, expiry, or signatures.
pub fn personal_device_link_join_proof_sha256(
    proof: &PersonalDeviceLinkJoinProof,
) -> Result<String, PersonalTrustError> {
    stable_identifier(PERSONAL_LINK_JOIN_PROOF_DIGEST_DOMAIN, proof)
}

fn personal_link_pair_digest(
    pair: &PersonalDeviceLinkCredentialPair,
) -> Result<String, PersonalTrustError> {
    stable_identifier(PERSONAL_LINK_PAIR_DIGEST_DOMAIN, pair)
}

fn stable_identifier<T: Serialize>(domain: &[u8], value: &T) -> Result<String, PersonalTrustError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| PersonalTrustError::new(PersonalTrustErrorKind::SerializationFailed))?;
    let mut digest = Sha256::new();
    digest.update(domain);
    digest.update(bytes);
    Ok(hex(&digest.finalize()))
}

fn placeholder_stable_id() -> String {
    "0".repeat(64)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPersonalTrustBundle {
    person_id: String,
    trust_root_device_id: String,
    reachable_device_ids: BTreeSet<String>,
    active_proof_ids: BTreeSet<String>,
    active_descriptor_ids: BTreeSet<String>,
    locally_rejected_device_ids: BTreeSet<String>,
}

impl VerifiedPersonalTrustBundle {
    #[must_use]
    pub fn person_id(&self) -> &str {
        &self.person_id
    }

    #[must_use]
    pub fn trust_root_device_id(&self) -> &str {
        &self.trust_root_device_id
    }

    #[must_use]
    pub fn is_device_trusted(&self, device_id: &str) -> bool {
        self.reachable_device_ids.contains(device_id)
    }

    #[must_use]
    pub fn is_proof_active(&self, proof_id: &str) -> bool {
        self.active_proof_ids.contains(proof_id)
    }

    #[must_use]
    pub fn is_descriptor_active(&self, descriptor_id: &str) -> bool {
        self.active_descriptor_ids.contains(descriptor_id)
    }

    pub fn trusted_device_ids(&self) -> impl Iterator<Item = &str> {
        self.reachable_device_ids.iter().map(String::as_str)
    }

    #[must_use]
    pub fn is_locally_rejected(&self, device_id: &str) -> bool {
        self.locally_rejected_device_ids.contains(device_id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonalTrustErrorKind {
    InvalidContract,
    InvalidInvitation,
    InvitationSecretMismatch,
    InvalidDeviceLicense,
    IdentityMismatch,
    BindingMismatch,
    DeviceBindingConflict,
    StableIdentifierMismatch,
    SignatureInvalid,
    NotYetValid,
    Expired,
    MissingDeviceLicense,
    MissingProof,
    MissingRevocation,
    CyclicProofGraph,
    TrustRootRejected,
    TrustRootChanged,
    InvalidLocalRejection,
    RecordConflict,
    DescriptorConflict,
    BundleTooLarge,
    SerializationFailed,
    CryptoUnavailable,
}

pub struct PersonalTrustError {
    kind: PersonalTrustErrorKind,
}

impl PersonalTrustError {
    const fn new(kind: PersonalTrustErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> PersonalTrustErrorKind {
        self.kind
    }
}

impl fmt::Debug for PersonalTrustError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PersonalTrustError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for PersonalTrustError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "personal device trust failed ({:?})", self.kind)
    }
}

impl Error for PersonalTrustError {}

fn signature_domain() -> Result<SignatureDomain, TrustedDeviceGrantError> {
    SignatureDomain::new(TRUSTED_DEVICE_SIGNATURE_DOMAIN)
        .map_err(|_| TrustedDeviceGrantError::new(TrustedDeviceGrantErrorKind::CryptoUnavailable))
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

fn decode_base64url(value: &str) -> Option<Vec<u8>> {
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
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push(char::from(DIGITS[usize::from(byte >> 4)]));
        value.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    value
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
pub enum TrustedDeviceGrantErrorKind {
    InvalidGrant,
    BindingMismatch,
    SignatureInvalid,
    Expired,
    CryptoUnavailable,
}

pub struct TrustedDeviceGrantError {
    kind: TrustedDeviceGrantErrorKind,
}

impl TrustedDeviceGrantError {
    const fn new(kind: TrustedDeviceGrantErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> TrustedDeviceGrantErrorKind {
        self.kind
    }
}

impl fmt::Debug for TrustedDeviceGrantError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TrustedDeviceGrantError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for TrustedDeviceGrantError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "trusted device grant failed ({:?})", self.kind)
    }
}

impl Error for TrustedDeviceGrantError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use yichen_contracts::{
        PERSONAL_DEVICE_TRUST_SCHEMA_VERSION, PersonalTrustBundle, REMOTE_PROTOCOL_SUPPORT,
        RemoteHandshakeHello, RemoteHandshakeIntent, TraceContext, TrustedDeviceCapability,
    };
    use yichen_identity::{
        BackupConfirmationState, DeviceRegistrationService, DeviceType,
        FormalIdentityPackageService, KdfParameters, ProtectedSecretRef, ProtectedSecretStore,
        ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, RegisteredDevice, SecretBytes,
        SecretInput, UnlockedFormalIdentity,
    };

    use super::*;

    static SEQUENCE: AtomicUsize = AtomicUsize::new(1);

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
                "yichen-trusted-device-test-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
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

    fn registered_mesh() -> (
        TestRoot,
        UnlockedFormalIdentity,
        RegisteredDevice,
        RegisteredDevice,
        RegisteredDevice,
    ) {
        let root = TestRoot::new();
        let package_path = root.0.join("mesh-identity.yid");
        let password =
            SecretInput::from_utf8("personal trust mesh test".to_owned()).expect("password");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package");
        let mut creation = package
            .create_at_path(
                &package_path,
                "personal-mesh",
                "Personal Mesh",
                &password,
                1_000,
            )
            .expect("identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("unlocked");
        let store = MemorySecretStore::default();
        let service = DeviceRegistrationService::new(&store);
        let desktop = service
            .register_current_device(
                &root.0.join("desktop.ydevice"),
                &identity,
                "Desktop",
                DeviceType::Desktop,
                1_001,
            )
            .expect("desktop");
        let phone = service
            .register_current_device(
                &root.0.join("phone.ydevice"),
                &identity,
                "Phone",
                DeviceType::Phone,
                1_002,
            )
            .expect("phone");
        let tablet = service
            .register_current_device(
                &root.0.join("tablet.ydevice"),
                &identity,
                "Tablet",
                DeviceType::Tablet,
                1_003,
            )
            .expect("tablet");
        (root, identity, desktop, phone, tablet)
    }

    fn bundle(
        identity: &UnlockedFormalIdentity,
        root: &RegisteredDevice,
        devices: &[&RegisteredDevice],
        mut proofs: Vec<PersonalDeviceTrustProof>,
        mut revocations: Vec<PersonalDeviceRevocation>,
        mut descriptors: Vec<PersonalWorkspaceDescriptor>,
    ) -> PersonalTrustBundle {
        let mut device_licenses = devices
            .iter()
            .map(|device| personal_device_license_record(device.license()).expect("license record"))
            .collect::<Vec<_>>();
        device_licenses.sort_by(|left, right| left.device_id.cmp(&right.device_id));
        proofs.sort_by(|left, right| left.claims.proof_id.cmp(&right.claims.proof_id));
        revocations
            .sort_by(|left, right| left.claims.revocation_id.cmp(&right.claims.revocation_id));
        descriptors
            .sort_by(|left, right| left.claims.descriptor_id.cmp(&right.claims.descriptor_id));
        PersonalTrustBundle {
            schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
            person_id: identity.identity().person_id().as_str().to_owned(),
            trust_root_device_id: root.license().device_id().as_str().to_owned(),
            device_licenses,
            proofs,
            revocations,
            workspace_descriptors: descriptors,
        }
    }

    fn registered_identity(
        root: &TestRoot,
        name: &str,
        device_type: DeviceType,
        created_at_unix_ms: u64,
    ) -> (UnlockedFormalIdentity, RegisteredDevice) {
        let password =
            SecretInput::from_utf8(format!("{name} personal link password")).expect("password");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package");
        let mut creation = package
            .create_at_path(
                &root.0.join(format!("{name}.yid")),
                name,
                name,
                &password,
                created_at_unix_ms,
            )
            .expect("identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("unlocked");
        let store = MemorySecretStore::default();
        let device = DeviceRegistrationService::new(&store)
            .register_current_device(
                &root.0.join(format!("{name}.ydevice")),
                &identity,
                name,
                device_type,
                created_at_unix_ms + 1,
            )
            .expect("device");
        (identity, device)
    }

    #[test]
    fn independent_roots_cannot_create_or_verify_personal_link_proofs() {
        const HOST_WORKSPACE: &str = "host-personal-workspace";
        let root = TestRoot::new();
        let (host_identity, host) =
            registered_identity(&root, "host-person", DeviceType::Desktop, 1_000);
        let (joining_identity, joining) =
            registered_identity(&root, "joining-person", DeviceType::Desktop, 1_002);
        let tls = crate::generate_tls_identity(host.license().device_id().as_str())
            .expect("TLS identity");
        let invitation = crate::create_personal_device_link_invitation(
            &host_identity,
            &host,
            HOST_WORKSPACE,
            "Host",
            vec!["https://127.0.0.1:28450".into()],
            &tls,
            2_000,
            20_000,
        )
        .unwrap();
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
            handshake_id: "retired-personal-link".into(),
            target_workspace_id: HOST_WORKSPACE.into(),
            person_id: joining.license().person_id().as_str().to_owned(),
            device_id: joining.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: vec!["workspace.read".into()],
            client_nonce: "1".repeat(64),
            client_time_unix_ms: 3_000,
        };
        let mut challenges = crate::RemoteChallengeService::new();
        let challenge = challenges
            .issue(
                &hello,
                host.license().device_id().as_str(),
                HOST_WORKSPACE,
                3_000,
                5_000,
            )
            .unwrap();
        assert_eq!(
            create_personal_device_link_join_proof(
                &invitation.public,
                &invitation.invitation_secret,
                &hello,
                &challenge,
                &joining_identity,
                &joining,
                "joining-personal-workspace",
                3_100,
                7_000,
            )
            .err()
            .expect("independent root rejected")
            .kind(),
            PersonalTrustErrorKind::IdentityMismatch
        );

        // A fully signed legacy proof must also fail the current policy, not just its creator.
        let claims = PersonalDeviceLinkJoinProofClaims {
            schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
            purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
            invitation_id: invitation.public.claims.invitation_id.clone(),
            link_id: invitation.public.claims.link_id.clone(),
            host: endpoint_from_invitation(&invitation.public),
            joining: personal_device_link_endpoint(
                joining_identity.identity().identity_public_key(),
                joining.license(),
                "joining-personal-workspace",
            )
            .unwrap(),
            handshake_id: hello.handshake_id.clone(),
            challenge_id: challenge.challenge_id.clone(),
            client_nonce: hello.client_nonce.clone(),
            server_nonce: challenge.server_nonce.clone(),
            signed_at_unix_ms: 3_100,
            expires_at_unix_ms: 7_000,
        };
        let proof = PersonalDeviceLinkJoinProof {
            joining_device_signature: sign_claims(
                &joining,
                PERSONAL_LINK_JOIN_SIGNATURE_DOMAIN,
                &claims,
            )
            .unwrap(),
            claims,
        };
        proof.validate().unwrap();
        assert_eq!(
            verify_personal_device_link_join_proof(
                &proof,
                &invitation.public,
                &invitation.invitation_secret,
                &hello,
                &challenge,
                joining_identity.identity().identity_public_key(),
                joining.license(),
                3_200,
            )
            .err()
            .expect("legacy proof rejected")
            .kind(),
            PersonalTrustErrorKind::IdentityMismatch
        );
    }

    #[test]
    fn trusted_device_grant_is_signed_by_issuer_device_and_has_no_sync_capability() {
        let root = TestRoot::new();
        let package_path = root.0.join("identity.yid");
        let password = SecretInput::from_utf8("trusted device test".to_owned()).expect("password");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package");
        let mut creation = package
            .create_at_path(
                &package_path,
                "trusted-device",
                "Trusted Device Person",
                &password,
                1_000,
            )
            .expect("identity");
        assert_eq!(creation.backup_state(), BackupConfirmationState::Required);
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("unlocked");
        let store = MemorySecretStore::default();
        let device_service = DeviceRegistrationService::new(&store);
        let issuer = device_service
            .register_current_device(
                &root.0.join("desktop.ydevice"),
                &identity,
                "Desktop",
                DeviceType::Desktop,
                1_001,
            )
            .expect("issuer device");
        let target = device_service
            .register_current_device(
                &root.0.join("laptop.ydevice"),
                &identity,
                "Laptop",
                DeviceType::Laptop,
                1_002,
            )
            .expect("target device");
        let grant = create_trusted_device_grant(
            &issuer,
            target.license(),
            vec![
                TrustedDeviceCapability::ViewPersonalWorkspace,
                TrustedDeviceCapability::CreateExplicitTransferTask,
            ],
            2_000,
            3_000,
        )
        .expect("grant");
        verify_trusted_device_grant(&grant, issuer.license(), target.license(), 2_500)
            .expect("verified grant");
        let json = serde_json::to_string(&grant).expect("json");
        assert!(!json.contains("sync"));
    }

    #[test]
    fn trust_graph_is_transitive_and_revocation_requires_explicit_supersession() {
        let (_root, identity, desktop, phone, tablet) = registered_mesh();
        let desktop_to_phone =
            create_personal_device_trust_proof(&desktop, phone.license(), Vec::new(), 2_000)
                .expect("desktop approves phone");
        let phone_to_tablet =
            create_personal_device_trust_proof(&phone, tablet.license(), Vec::new(), 2_100)
                .expect("phone approves tablet");
        let descriptor = create_personal_workspace_descriptor(
            &tablet,
            "personal.tablet",
            "Tablet workspace",
            b"test-certificate",
            "6".repeat(64),
            vec!["https://192.0.2.12:28450".to_owned()],
            1,
            2_200,
        )
        .expect("descriptor");
        let initial = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone, &tablet],
            vec![desktop_to_phone.clone(), phone_to_tablet.clone()],
            Vec::new(),
            vec![descriptor.clone()],
        );
        let verified =
            verify_personal_trust_bundle(&initial, identity.identity().identity_public_key())
                .expect("verified graph");
        assert!(verified.is_device_trusted(tablet.license().device_id().as_str()));
        assert!(verified.is_descriptor_active(&descriptor.claims.descriptor_id));

        let revocation = create_personal_device_revocation(
            &desktop,
            phone.license(),
            vec![desktop_to_phone.claims.proof_id.clone()],
            3_000,
        )
        .expect("revoke phone");
        let revoked = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone, &tablet],
            vec![desktop_to_phone.clone(), phone_to_tablet.clone()],
            vec![revocation.clone()],
            vec![descriptor.clone()],
        );
        let verified =
            verify_personal_trust_bundle(&revoked, identity.identity().identity_public_key())
                .expect("verified revoked graph");
        assert!(!verified.is_device_trusted(phone.license().device_id().as_str()));
        assert!(!verified.is_device_trusted(tablet.license().device_id().as_str()));
        assert!(!verified.is_descriptor_active(&descriptor.claims.descriptor_id));

        let restored_phone = create_personal_device_trust_proof(
            &desktop,
            phone.license(),
            vec![revocation.claims.revocation_id.clone()],
            4_000,
        )
        .expect("restore phone");
        let restored = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone, &tablet],
            vec![desktop_to_phone, phone_to_tablet, restored_phone],
            vec![revocation],
            vec![descriptor],
        );
        let verified =
            verify_personal_trust_bundle(&restored, identity.identity().identity_public_key())
                .expect("verified restored graph");
        assert!(verified.is_device_trusted(phone.license().device_id().as_str()));
        assert!(verified.is_device_trusted(tablet.license().device_id().as_str()));
    }

    #[test]
    fn stable_ids_and_signatures_reject_tampering() {
        let (_root, _identity, desktop, phone, _tablet) = registered_mesh();
        let proof =
            create_personal_device_trust_proof(&desktop, phone.license(), Vec::new(), 2_000)
                .expect("proof");
        let duplicate =
            create_personal_device_trust_proof(&desktop, phone.license(), Vec::new(), 2_000)
                .expect("same proof");
        assert_eq!(proof.claims.proof_id, duplicate.claims.proof_id);

        let first = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "First name",
            b"test-certificate",
            "7".repeat(64),
            vec!["https://192.0.2.10:28450".to_owned()],
            1,
            2_000,
        )
        .expect("first descriptor");
        let second = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "Renamed",
            b"test-certificate-renamed",
            "8".repeat(64),
            vec!["https://192.0.2.11:28450".to_owned()],
            2,
            3_000,
        )
        .expect("second descriptor");
        assert_eq!(first.claims.descriptor_id, second.claims.descriptor_id);

        let mut tampered = proof;
        tampered.claims.target_device_name = "Tampered".to_owned();
        assert_eq!(
            verify_personal_device_trust_proof(&tampered, desktop.license(), phone.license())
                .expect_err("tampering must fail")
                .kind(),
            PersonalTrustErrorKind::StableIdentifierMismatch
        );
    }

    #[test]
    fn local_rejection_overrides_a_synchronized_approval() {
        let (_root, identity, desktop, phone, _tablet) = registered_mesh();
        let proof =
            create_personal_device_trust_proof(&desktop, phone.license(), Vec::new(), 2_000)
                .expect("proof");
        let descriptor = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "Desktop",
            b"test-certificate",
            "9".repeat(64),
            vec!["https://192.0.2.10:28450".to_owned()],
            1,
            2_000,
        )
        .expect("descriptor");
        let value = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone],
            vec![proof],
            Vec::new(),
            vec![descriptor],
        );
        let rejected = vec![phone.license().device_id().as_str().to_owned()];
        let verified = verify_personal_trust_bundle_with_local_rejections(
            &value,
            identity.identity().identity_public_key(),
            &rejected,
        )
        .expect("verified with local rejection");
        assert!(verified.is_locally_rejected(phone.license().device_id().as_str()));
        assert!(!verified.is_device_trusted(phone.license().device_id().as_str()));
    }

    #[test]
    fn cyclic_proof_graph_is_rejected_instead_of_selecting_an_arbitrary_root_path() {
        let (_root, identity, desktop, phone, _tablet) = registered_mesh();
        let forward =
            create_personal_device_trust_proof(&desktop, phone.license(), Vec::new(), 2_000)
                .expect("forward proof");
        let reverse =
            create_personal_device_trust_proof(&phone, desktop.license(), Vec::new(), 2_100)
                .expect("reverse proof");
        let descriptor = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "Desktop",
            b"test-certificate",
            "b".repeat(64),
            vec!["https://192.0.2.10:28450".to_owned()],
            1,
            2_000,
        )
        .expect("descriptor");
        let value = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone],
            vec![forward, reverse],
            Vec::new(),
            vec![descriptor],
        );
        assert_eq!(
            verify_personal_trust_bundle(&value, identity.identity().identity_public_key())
                .expect_err("cycle must fail")
                .kind(),
            PersonalTrustErrorKind::CyclicProofGraph
        );
    }

    #[test]
    fn bundle_merge_uses_latest_descriptor_and_quarantines_equal_revision_conflicts() {
        let (_root, identity, desktop, phone, _tablet) = registered_mesh();
        let proof =
            create_personal_device_trust_proof(&desktop, phone.license(), Vec::new(), 2_000)
                .expect("proof");
        let first = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "Desktop",
            b"test-certificate",
            "c".repeat(64),
            vec!["https://192.0.2.10:28450".to_owned()],
            1,
            2_000,
        )
        .expect("first descriptor");
        let latest = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "Desktop renamed",
            b"test-certificate-latest",
            "d".repeat(64),
            vec!["https://192.0.2.11:28450".to_owned()],
            2,
            3_000,
        )
        .expect("latest descriptor");
        let conflict = create_personal_workspace_descriptor(
            &desktop,
            "personal.desktop",
            "Conflicting rename",
            b"test-certificate-conflict",
            "e".repeat(64),
            vec!["https://192.0.2.12:28450".to_owned()],
            2,
            3_100,
        )
        .expect("conflicting descriptor");
        let local = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone],
            vec![proof.clone()],
            Vec::new(),
            vec![first],
        );
        let incoming = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone],
            vec![proof.clone()],
            Vec::new(),
            vec![latest.clone()],
        );
        let merged = merge_personal_trust_bundles(
            &local,
            &incoming,
            identity.identity().identity_public_key(),
            &[],
        )
        .expect("merged bundle");
        assert_eq!(merged.workspace_descriptors, vec![latest]);

        let conflicting = bundle(
            &identity,
            &desktop,
            &[&desktop, &phone],
            vec![proof],
            Vec::new(),
            vec![conflict],
        );
        assert_eq!(
            merge_personal_trust_bundles(
                &incoming,
                &conflicting,
                identity.identity().identity_public_key(),
                &[],
            )
            .expect_err("same revision conflict must be isolated")
            .kind(),
            PersonalTrustErrorKind::DescriptorConflict
        );
    }
}
