use std::path::Path;

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    PERSONAL_DEVICE_LINK_SCHEMA_VERSION, PersonalDeviceLinkCredential,
    PersonalDeviceLinkCredentialClaims, PersonalDeviceLinkCredentialPair,
    PersonalDeviceLinkEndpoint, PersonalDeviceLinkJoinProof, PersonalDeviceLinkJoinProofClaims,
    PersonalDeviceLinkPurpose, PersonalDeviceLinkReceipt, PersonalDeviceLinkReceiptClaims,
    PersonalDeviceLinkReceiptStage, PersonalDeviceLinkRole, PersonalWorkspaceDescriptor,
};
use yichen_identity::{
    DeviceRegistrationService, DeviceType, FormalIdentityPackageService, KdfParameters,
    ProtectedSecretStore, RegisteredDevice, SecretInput, SignatureDomain, UnlockedFormalIdentity,
};

use crate::personal_identity_link_store::PersonalIdentityLinkRecord;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn digest(domain: &[u8], value: &impl Serialize) -> String {
    let mut hash = Sha256::new();
    hash.update(domain);
    hash.update(serde_json::to_vec(value).unwrap());
    hex(&hash.finalize())
}

fn sign(device: &RegisteredDevice, domain: &str, claims: &impl Serialize) -> String {
    let domain = SignatureDomain::new(domain).unwrap();
    let bytes = serde_json::to_vec(claims).unwrap();
    let signature = device.sign_device(&domain, &bytes);
    device
        .license()
        .device_public_key()
        .verify(&domain, &bytes, &signature)
        .unwrap();
    hex(signature.as_bytes())
}

fn credential(
    device: &RegisteredDevice,
    proof: &PersonalDeviceLinkJoinProof,
    role: PersonalDeviceLinkRole,
    now: u64,
) -> PersonalDeviceLinkCredential {
    let (issuer, peer) = match role {
        PersonalDeviceLinkRole::InvitationHost => (&proof.claims.host, &proof.claims.joining),
        PersonalDeviceLinkRole::JoiningDevice => (&proof.claims.joining, &proof.claims.host),
    };
    let mut claims = PersonalDeviceLinkCredentialClaims {
        schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        credential_id: "0".repeat(64),
        invitation_id: proof.claims.invitation_id.clone(),
        link_id: proof.claims.link_id.clone(),
        issuer_role: role,
        issuer: issuer.clone(),
        peer: peer.clone(),
        handshake_id: proof.claims.handshake_id.clone(),
        challenge_id: proof.claims.challenge_id.clone(),
        issued_at_unix_ms: now,
        expires_at_unix_ms: now + 60_000,
    };
    claims.credential_id = digest(b"yichen.personal-device-link.credential-id.v2\0", &claims);
    claims.validate().unwrap();
    PersonalDeviceLinkCredential {
        issuer_device_signature: sign(
            device,
            "workspace.personal.device.link.credential.v2",
            &claims,
        ),
        claims,
    }
}

fn receipt(
    device: &RegisteredDevice,
    pair: &PersonalDeviceLinkCredentialPair,
    role: PersonalDeviceLinkRole,
    now: u64,
) -> PersonalDeviceLinkReceipt {
    let (local, peer) = match role {
        PersonalDeviceLinkRole::InvitationHost => (&pair.host_credential, &pair.joining_credential),
        PersonalDeviceLinkRole::JoiningDevice => (&pair.joining_credential, &pair.host_credential),
    };
    let mut claims = PersonalDeviceLinkReceiptClaims {
        schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        receipt_id: "0".repeat(64),
        link_id: pair.link_id.clone(),
        local_role: role,
        stage: PersonalDeviceLinkReceiptStage::IdentityAssociated,
        local: local.claims.issuer.clone(),
        peer: peer.claims.issuer.clone(),
        local_credential_id: local.claims.credential_id.clone(),
        peer_credential_id: peer.claims.credential_id.clone(),
        credential_pair_sha256: digest(b"yichen.personal-device-link.credential-pair.v2\0", pair),
        ready: true,
        relationship_revision: 1,
        governance_revision: 1,
        binding_scope_sha256: None,
        completed_at_unix_ms: now,
    };
    claims.receipt_id = digest(b"yichen.personal-device-link.receipt-id.v2\0", &claims);
    claims.validate().unwrap();
    PersonalDeviceLinkReceipt {
        local_device_signature: sign(device, "workspace.personal.device.link.receipt.v2", &claims),
        claims,
    }
}

pub(super) fn signed_retired_link(
    identity: &UnlockedFormalIdentity,
    host: &RegisteredDevice,
    host_descriptor: &PersonalWorkspaceDescriptor,
    root: &Path,
    secrets: &dyn ProtectedSecretStore,
    now: u64,
) -> (PersonalIdentityLinkRecord, String) {
    let password = SecretInput::from_utf8("synthetic retired identity password".into()).unwrap();
    let mut created = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
        memory_kib: 19_456,
        iterations: 1,
        parallelism: 1,
    })
    .unwrap()
    .create_at_path(
        &root.join("retired-peer.yid"),
        "retired-peer",
        "Retired Peer",
        &password,
        now,
    )
    .unwrap();
    created.confirm_backup();
    let peer_identity = created.into_unlocked().unwrap();
    let peer = DeviceRegistrationService::new(secrets)
        .register_current_device(
            &root.join("retired-peer.ydevice"),
            &peer_identity,
            "Retired Peer Device",
            DeviceType::Desktop,
            now,
        )
        .unwrap();
    let tls =
        yichen_interconnect::generate_tls_identity(host.license().device_id().as_str()).unwrap();
    let invitation = yichen_interconnect::create_personal_device_link_invitation(
        identity,
        host,
        &host_descriptor.claims.workspace_id,
        "Retired invitation",
        vec!["https://127.0.0.1:28450".into()],
        &tls,
        now,
        now + 60_000,
    )
    .unwrap();
    let peer_tls =
        yichen_interconnect::generate_tls_identity(peer.license().device_id().as_str()).unwrap();
    let peer_descriptor = yichen_interconnect::create_personal_workspace_descriptor(
        &peer,
        "retired-personal-workspace",
        "Retired Workspace",
        peer_tls.certificate_der(),
        peer_tls.fingerprint().as_str(),
        vec!["https://127.0.0.1:28451".into()],
        1,
        now,
    )
    .unwrap();
    let endpoint = |owner: &UnlockedFormalIdentity, device: &RegisteredDevice, workspace: &str| {
        PersonalDeviceLinkEndpoint {
            person_id: owner.identity().person_id().as_str().to_owned(),
            identity_public_key: hex(owner.identity().identity_public_key().as_bytes()),
            device_id: device.license().device_id().as_str().to_owned(),
            device_public_key: hex(device.license().device_public_key().as_bytes()),
            workspace_id: workspace.into(),
        }
    };
    let local = endpoint(identity, host, &host_descriptor.claims.workspace_id);
    let joining = endpoint(&peer_identity, &peer, &peer_descriptor.claims.workspace_id);
    assert_ne!(local.person_id, joining.person_id);
    // Synthesize the retired signed format directly: its public creators now correctly reject it.
    let claims = PersonalDeviceLinkJoinProofClaims {
        schema_version: PERSONAL_DEVICE_LINK_SCHEMA_VERSION,
        purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
        invitation_id: invitation.public.claims.invitation_id.clone(),
        link_id: invitation.public.claims.link_id.clone(),
        host: local.clone(),
        joining: joining.clone(),
        handshake_id: "retired-handshake".into(),
        challenge_id: "retired-challenge".into(),
        client_nonce: "1".repeat(64),
        server_nonce: "2".repeat(64),
        signed_at_unix_ms: now,
        expires_at_unix_ms: now + 60_000,
    };
    let proof = PersonalDeviceLinkJoinProof {
        joining_device_signature: sign(&peer, "workspace.personal.device.link.join.v2", &claims),
        claims,
    };
    proof.validate().unwrap();
    let pair = PersonalDeviceLinkCredentialPair {
        link_id: invitation.public.claims.link_id.clone(),
        host_device_license_base64: Base64UrlUnpadded::encode_string(
            &host.license().to_bytes().unwrap(),
        ),
        joining_device_license_base64: Base64UrlUnpadded::encode_string(
            &peer.license().to_bytes().unwrap(),
        ),
        host_credential: credential(host, &proof, PersonalDeviceLinkRole::InvitationHost, now),
        joining_credential: credential(&peer, &proof, PersonalDeviceLinkRole::JoiningDevice, now),
    };
    pair.validate().unwrap();
    let invitation_code = yichen_interconnect::encode_invitation_code(
        &yichen_contracts::WorkspaceInvitation::PersonalDeviceLink {
            invitation: invitation.clone(),
        },
    )
    .unwrap();
    let record = PersonalIdentityLinkRecord {
        link_id: pair.link_id.clone(),
        invitation_id: invitation.public.claims.invitation_id.clone(),
        enrollment_proof_sha256: yichen_interconnect::personal_device_link_join_proof_sha256(
            &proof,
        )
        .unwrap(),
        local_role: PersonalDeviceLinkRole::InvitationHost,
        local,
        peer: joining,
        invitation: invitation.public,
        host_device_license_base64: pair.host_device_license_base64.clone(),
        joining_device_license_base64: pair.joining_device_license_base64.clone(),
        host_workspace_descriptor: host_descriptor.clone(),
        joining_workspace_descriptor: peer_descriptor,
        host_credential: pair.host_credential.clone(),
        joining_credential: Some(pair.joining_credential.clone()),
        local_receipt: Some(receipt(
            host,
            &pair,
            PersonalDeviceLinkRole::InvitationHost,
            now,
        )),
        peer_receipt: Some(receipt(
            &peer,
            &pair,
            PersonalDeviceLinkRole::JoiningDevice,
            now,
        )),
        revoked_at_unix_ms: None,
        created_at_unix_ms: now,
        updated_at_unix_ms: now,
    };
    (record, invitation_code)
}
