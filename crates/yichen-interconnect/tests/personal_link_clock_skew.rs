use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use yichen_contracts::{
    PersonalDeviceLinkCredentialPair, PersonalDeviceLinkRole, REMOTE_PROTOCOL_SUPPORT,
    RemoteHandshakeHello, RemoteHandshakeIntent, TraceContext,
};
use yichen_identity::{
    DeviceRegistrationService, DeviceType, FormalIdentityPackageService, KdfParameters,
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, RegisteredDevice, SecretBytes, SecretInput,
    UnlockedFormalIdentity,
};
use yichen_interconnect::{
    ChallengeErrorKind, InvitationErrorKind, PERSONAL_LINK_CLOCK_SKEW_MS,
    PERSONAL_LINK_ENROLLMENT_TTL_MS, PersonalTrustErrorKind, RemoteChallengeService,
    create_device_challenge_proof, create_personal_device_link_credential,
    create_personal_device_link_credential_pair, create_personal_device_link_invitation,
    create_personal_device_link_join_proof, create_personal_workspace_descriptor,
    generate_tls_identity, verify_personal_device_link_connection,
    verify_personal_device_link_credential, verify_personal_device_link_credential_pair,
    verify_personal_device_link_invitation_public, verify_personal_device_link_join_proof,
};

const HOST_NOW: u64 = 10_000_000;
const HOST_WORKSPACE: &str = "clock-host-workspace";
const JOINING_WORKSPACE: &str = "clock-joining-workspace";
static SEQUENCE: AtomicUsize = AtomicUsize::new(1);

#[derive(Default)]
struct MemorySecretStore(Mutex<BTreeMap<String, Vec<u8>>>);

impl ProtectedSecretStore for MemorySecretStore {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().expect("secret store lock");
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
        let values = self.0.lock().expect("secret store lock");
        let bytes = values.get(reference.as_str()).ok_or_else(|| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
        })?;
        SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
            ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
        })
    }

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0
            .lock()
            .expect("secret store lock")
            .remove(reference.as_str())
            .map(|_| ())
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
    }
}

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "yichen-personal-clock-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).expect("test root");
        Self(path)
    }

    fn register(&self, name: &str) -> (UnlockedFormalIdentity, RegisteredDevice) {
        let password =
            SecretInput::from_utf8(format!("{name} clock test password")).expect("password");
        let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package service");
        let mut creation = package
            .create_at_path(
                &self.0.join(format!("{name}.yid")),
                name,
                name,
                &password,
                1_000_000,
            )
            .expect("independent identity");
        creation.confirm_backup();
        let identity = creation.into_unlocked().expect("unlocked identity");
        let store = MemorySecretStore::default();
        let device = DeviceRegistrationService::new(&store)
            .register_current_device(
                &self.0.join(format!("{name}.ydevice")),
                &identity,
                name,
                DeviceType::Desktop,
                1_000_001,
            )
            .expect("registered device");
        (identity, device)
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Both timestamps describe the same instant on independent device clocks.
fn exercise_two_clocks(joining_now: u64, processing_delay_ms: u64) {
    let root = TestRoot::new();
    let (host_identity, host) = root.register("clock-host");
    let (joining_identity, joining) = root.register("clock-joining");
    assert_ne!(
        host.license().person_id().as_str(),
        joining.license().person_id().as_str(),
    );
    let host_tls = generate_tls_identity(host.license().device_id().as_str()).expect("host TLS");
    let joining_tls =
        generate_tls_identity(joining.license().device_id().as_str()).expect("joining TLS");
    let invitation = create_personal_device_link_invitation(
        &host_identity,
        &host,
        HOST_WORKSPACE,
        "Clock host",
        vec!["https://127.0.0.2:28450".into()],
        &host_tls,
        HOST_NOW - PERSONAL_LINK_ENROLLMENT_TTL_MS,
        HOST_NOW + 86_400_000,
    )
    .expect("host invitation");
    verify_personal_device_link_invitation_public(&invitation.public, joining_now)
        .expect("joining clock accepts host invitation");
    let hello = RemoteHandshakeHello {
        protocol_support: REMOTE_PROTOCOL_SUPPORT,
        trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace"),
        handshake_id: "clock-link-handshake".into(),
        target_workspace_id: HOST_WORKSPACE.into(),
        person_id: joining.license().person_id().as_str().to_owned(),
        device_id: joining.license().device_id().as_str().to_owned(),
        intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
        requested_capabilities: vec!["workspace.read".into()],
        client_nonce: "1".repeat(64),
        client_time_unix_ms: joining_now,
    };
    let mut challenges = RemoteChallengeService::new();
    let challenge = challenges
        .issue(
            &hello,
            host.license().device_id().as_str(),
            HOST_WORKSPACE,
            HOST_NOW,
            PERSONAL_LINK_ENROLLMENT_TTL_MS,
        )
        .expect("ten-minute enrollment challenge");
    assert_eq!(challenge.issued_at_unix_ms, HOST_NOW);
    assert_eq!(
        challenge.expires_at_unix_ms,
        HOST_NOW + PERSONAL_LINK_ENROLLMENT_TTL_MS,
    );
    let host_completed_at = HOST_NOW + processing_delay_ms;
    let joining_signed_at = joining_now + processing_delay_ms;
    let proof = create_device_challenge_proof(&hello, &challenge, &joining, joining_signed_at)
        .expect("device challenge proof");
    let join_proof = create_personal_device_link_join_proof(
        &invitation.public,
        &invitation.invitation_secret,
        &hello,
        &challenge,
        &joining_identity,
        &joining,
        JOINING_WORKSPACE,
        joining_signed_at,
        challenge.expires_at_unix_ms,
    )
    .expect("joining clock signs join proof");
    let verified_join = verify_personal_device_link_join_proof(
        &join_proof,
        &invitation.public,
        &invitation.invitation_secret,
        &hello,
        &challenge,
        joining_identity.identity().identity_public_key(),
        joining.license(),
        host_completed_at,
    )
    .expect("host clock verifies remote join proof");
    let before_proof_window = joining_signed_at - PERSONAL_LINK_CLOCK_SKEW_MS - 1;
    assert_eq!(
        verify_personal_device_link_join_proof(
            &join_proof,
            &invitation.public,
            &invitation.invitation_secret,
            &hello,
            &challenge,
            joining_identity.identity().identity_public_key(),
            joining.license(),
            before_proof_window,
        )
        .expect_err("join proof exceeds future window by one millisecond")
        .kind(),
        PersonalTrustErrorKind::NotYetValid,
    );
    challenges
        .verify_and_consume(
            &hello,
            &challenge,
            &proof,
            joining.license(),
            host_completed_at,
        )
        .expect("host consumes live challenge");
    assert_eq!(
        challenges
            .verify_and_consume(
                &hello,
                &challenge,
                &proof,
                joining.license(),
                host_completed_at
            )
            .expect_err("challenge remains single-use")
            .kind(),
        ChallengeErrorKind::MissingOrConsumed,
    );
    let expires_at = HOST_NOW + 86_400_000;
    assert_eq!(
        create_personal_device_link_credential(
            PersonalDeviceLinkRole::InvitationHost,
            &invitation.public,
            &join_proof,
            &verified_join,
            &host_identity,
            &host,
            HOST_WORKSPACE,
            joining_identity.identity().identity_public_key(),
            joining.license(),
            JOINING_WORKSPACE,
            before_proof_window,
            expires_at,
        )
        .expect_err("issuer cannot accept proof beyond future window")
        .kind(),
        PersonalTrustErrorKind::NotYetValid,
    );
    let host_credential = create_personal_device_link_credential(
        PersonalDeviceLinkRole::InvitationHost,
        &invitation.public,
        &join_proof,
        &verified_join,
        &host_identity,
        &host,
        HOST_WORKSPACE,
        joining_identity.identity().identity_public_key(),
        joining.license(),
        JOINING_WORKSPACE,
        host_completed_at,
        expires_at,
    )
    .expect("host issues credential against remote proof time");
    assert_eq!(host_credential.claims.issued_at_unix_ms, host_completed_at);
    let joining_credential = create_personal_device_link_credential(
        PersonalDeviceLinkRole::JoiningDevice,
        &invitation.public,
        &join_proof,
        &verified_join,
        &joining_identity,
        &joining,
        JOINING_WORKSPACE,
        host_identity.identity().identity_public_key(),
        host.license(),
        HOST_WORKSPACE,
        joining_signed_at,
        expires_at,
    )
    .expect("joining issues reciprocal credential");
    assert_eq!(
        joining_credential.claims.issued_at_unix_ms,
        joining_signed_at,
    );
    verify_personal_device_link_credential(
        &host_credential,
        host_identity.identity().identity_public_key(),
        host.license(),
        joining_identity.identity().identity_public_key(),
        joining.license(),
        joining_signed_at,
    )
    .expect("joining clock verifies host credential");
    for (credential, issuer, issuer_device, peer, peer_device) in [
        (
            &host_credential,
            &host_identity,
            &host,
            &joining_identity,
            &joining,
        ),
        (
            &joining_credential,
            &joining_identity,
            &joining,
            &host_identity,
            &host,
        ),
    ] {
        for (now, expected) in [
            (
                credential.claims.issued_at_unix_ms - PERSONAL_LINK_CLOCK_SKEW_MS - 1,
                PersonalTrustErrorKind::NotYetValid,
            ),
            (expires_at, PersonalTrustErrorKind::Expired),
        ] {
            assert_eq!(
                verify_personal_device_link_credential(
                    credential,
                    issuer.identity().identity_public_key(),
                    issuer_device.license(),
                    peer.identity().identity_public_key(),
                    peer_device.license(),
                    now,
                )
                .expect_err("strict outer time boundary")
                .kind(),
                expected,
            );
        }
    }
    let pair = create_personal_device_link_credential_pair(
        host_credential,
        joining_credential,
        host.license(),
        joining.license(),
    )
    .expect("reciprocal pair");
    let recovered: PersonalDeviceLinkCredentialPair =
        serde_json::from_slice(&serde_json::to_vec(&pair).expect("persist signed pair"))
            .expect("restore signed pair");
    for pair in [&pair, &recovered] {
        for now in [host_completed_at, joining_signed_at, expires_at - 1] {
            verify_personal_device_link_credential_pair(pair, now)
                .expect("both clocks and restored state verify both directional credentials");
        }
        for (
            local_identity,
            local,
            local_workspace,
            peer,
            peer_workspace,
            peer_tls,
            now,
            peer_now,
        ) in [
            (
                &host_identity,
                &host,
                HOST_WORKSPACE,
                &joining,
                JOINING_WORKSPACE,
                &joining_tls,
                host_completed_at,
                joining_signed_at,
            ),
            (
                &joining_identity,
                &joining,
                JOINING_WORKSPACE,
                &host,
                HOST_WORKSPACE,
                &host_tls,
                joining_signed_at,
                host_completed_at,
            ),
        ] {
            let descriptor = create_personal_workspace_descriptor(
                peer,
                peer_workspace,
                "Peer workspace",
                peer_tls.certificate_der(),
                "d".repeat(64),
                vec!["https://127.0.0.3:28450".into()],
                1,
                peer_now,
            )
            .expect("signed peer descriptor");
            verify_personal_device_link_connection(
                pair,
                local_identity.identity().identity_public_key(),
                local.license(),
                local_workspace,
                &descriptor,
                now,
            )
            .expect("bidirectional link connection after persistence");
        }
    }
    assert!(
        verify_personal_device_link_invitation_public(
            &invitation.public,
            invitation.public.claims.expires_at_unix_ms,
        )
        .is_err(),
        "real invitation expiry is not extended"
    );
    let fresh_invitation = create_personal_device_link_invitation(
        &host_identity,
        &host,
        HOST_WORKSPACE,
        "Fresh clock host",
        vec!["https://127.0.0.2:28450".into()],
        &host_tls,
        HOST_NOW,
        HOST_NOW + PERSONAL_LINK_ENROLLMENT_TTL_MS,
    )
    .expect("fresh host invitation");
    verify_personal_device_link_invitation_public(&fresh_invitation.public, joining_now)
        .expect("fresh invitation accepts remote clock within the future window");
    assert_eq!(
        verify_personal_device_link_invitation_public(
            &fresh_invitation.public,
            HOST_NOW - PERSONAL_LINK_CLOCK_SKEW_MS - 1,
        )
        .err()
        .expect("invitation exceeds future window by one millisecond")
        .kind(),
        InvitationErrorKind::InvitationNotYetValid,
    );
    assert_eq!(
        verify_personal_device_link_join_proof(
            &join_proof,
            &invitation.public,
            &invitation.invitation_secret,
            &hello,
            &challenge,
            joining_identity.identity().identity_public_key(),
            joining.license(),
            join_proof.claims.expires_at_unix_ms,
        )
        .expect_err("join proof expires while its invitation remains valid")
        .kind(),
        PersonalTrustErrorKind::Expired,
    );
    let fresh = challenges
        .issue(
            &hello,
            host.license().device_id().as_str(),
            HOST_WORKSPACE,
            HOST_NOW,
            PERSONAL_LINK_ENROLLMENT_TTL_MS,
        )
        .expect("new one-time challenge");
    let fresh_proof = create_device_challenge_proof(&hello, &fresh, &joining, joining_signed_at)
        .expect("fresh signed challenge proof");
    assert_eq!(
        challenges
            .verify_and_consume(
                &hello,
                &fresh,
                &fresh_proof,
                joining.license(),
                fresh.expires_at_unix_ms,
            )
            .expect_err("challenge expiry remains strict")
            .kind(),
        ChallengeErrorKind::Expired
    );
}

#[test]
fn personal_link_joining_clock_eight_seconds_behind() {
    exercise_two_clocks(HOST_NOW - 8_000, 0);
}

#[test]
fn personal_link_joining_clock_eight_seconds_ahead() {
    exercise_two_clocks(HOST_NOW + 8_000, 0);
}

#[test]
fn personal_link_five_minute_boundaries_and_processing_delay() {
    exercise_two_clocks(HOST_NOW - PERSONAL_LINK_CLOCK_SKEW_MS, 0);
    exercise_two_clocks(HOST_NOW + PERSONAL_LINK_CLOCK_SKEW_MS, 0);
    exercise_two_clocks(HOST_NOW + PERSONAL_LINK_CLOCK_SKEW_MS, 60_000);
}
