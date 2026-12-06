use std::collections::HashMap;
use std::error::Error;
use std::fmt;

use yichen_contracts::{
    REMOTE_PROTOCOL_SUPPORT, RemoteChallengeProof, RemoteHandshakeChallenge, RemoteHandshakeHello,
    RemoteHandshakeIntent,
};
use yichen_identity::{
    DeviceLicense, IdentityCrypto, PublicSigningKey, RegisteredDevice, SignatureBytes,
    SignatureDomain,
};

const SIGNATURE_DOMAIN: &str = "workspace.challenge";
const MAX_PENDING_CHALLENGES: usize = 1_024;
const MAX_PENDING_CHALLENGE_BYTES: usize = 8 * 1024 * 1024;
const MIN_CHALLENGE_TTL_MS: u64 = 1_000;
const MAX_CHALLENGE_TTL_MS: u64 = 120_000;

#[derive(Clone)]
struct PendingChallenge {
    hello: RemoteHandshakeHello,
    challenge: RemoteHandshakeChallenge,
    bytes: usize,
}

pub struct RemoteChallengeService {
    pending: HashMap<String, PendingChallenge>,
    crypto: IdentityCrypto,
    pending_bytes: usize,
    max_pending: usize,
    max_pending_bytes: usize,
}

impl RemoteChallengeService {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending: HashMap::new(),
            crypto: IdentityCrypto::new(),
            pending_bytes: 0,
            max_pending: MAX_PENDING_CHALLENGES,
            max_pending_bytes: MAX_PENDING_CHALLENGE_BYTES,
        }
    }

    pub fn with_limits(
        max_pending: usize,
        max_pending_bytes: usize,
    ) -> Result<Self, ChallengeError> {
        if max_pending == 0
            || max_pending > MAX_PENDING_CHALLENGES
            || max_pending_bytes == 0
            || max_pending_bytes > MAX_PENDING_CHALLENGE_BYTES
        {
            return Err(ChallengeError::new(ChallengeErrorKind::CapacityExceeded));
        }
        Ok(Self {
            max_pending,
            max_pending_bytes,
            ..Self::new()
        })
    }

    pub fn issue(
        &mut self,
        hello: &RemoteHandshakeHello,
        server_id: &str,
        workspace_id: &str,
        now_unix_ms: u64,
        ttl_ms: u64,
    ) -> Result<RemoteHandshakeChallenge, ChallengeError> {
        hello
            .validate()
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidHello))?;
        if hello.target_workspace_id != workspace_id || now_unix_ms == 0 {
            return Err(ChallengeError::new(ChallengeErrorKind::BindingMismatch));
        }
        let max_ttl_ms = match hello.intent {
            RemoteHandshakeIntent::TrustedDeviceAuthentication => {
                crate::PERSONAL_LINK_ENROLLMENT_TTL_MS
            }
            _ => MAX_CHALLENGE_TTL_MS,
        };
        if !(MIN_CHALLENGE_TTL_MS..=max_ttl_ms).contains(&ttl_ms) {
            return Err(ChallengeError::new(ChallengeErrorKind::InvalidLifetime));
        }
        self.pending.retain(|_, pending| {
            let keep = pending.challenge.expires_at_unix_ms > now_unix_ms;
            if !keep {
                self.pending_bytes = self.pending_bytes.saturating_sub(pending.bytes);
            }
            keep
        });
        if self.pending.len() >= self.max_pending || self.pending.contains_key(&hello.handshake_id)
        {
            return Err(ChallengeError::new(ChallengeErrorKind::CapacityExceeded));
        }
        let protocol_version = REMOTE_PROTOCOL_SUPPORT
            .negotiate(hello.protocol_support)
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::IncompatibleProtocol))?;
        let challenge = RemoteHandshakeChallenge {
            protocol_version,
            trace: hello.trace.clone(),
            handshake_id: hello.handshake_id.clone(),
            challenge_id: hex(&self
                .crypto
                .random_identifier::<16>()
                .map_err(|_| ChallengeError::new(ChallengeErrorKind::CryptoUnavailable))?),
            server_id: server_id.to_owned(),
            workspace_id: workspace_id.to_owned(),
            server_nonce: hex(&self
                .crypto
                .random_identifier::<32>()
                .map_err(|_| ChallengeError::new(ChallengeErrorKind::CryptoUnavailable))?),
            issued_at_unix_ms: now_unix_ms,
            expires_at_unix_ms: now_unix_ms.saturating_add(ttl_ms),
        };
        challenge
            .validate()
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidChallenge))?;
        let bytes = serde_json::to_vec(&(hello, &challenge))
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidChallenge))?
            .len();
        if self
            .pending_bytes
            .checked_add(bytes)
            .is_none_or(|total| total > self.max_pending_bytes)
        {
            return Err(ChallengeError::new(ChallengeErrorKind::CapacityExceeded));
        }
        self.pending_bytes += bytes;
        self.pending.insert(
            hello.handshake_id.clone(),
            PendingChallenge {
                hello: hello.clone(),
                challenge: challenge.clone(),
                bytes,
            },
        );
        Ok(challenge)
    }

    pub fn verify_and_consume(
        &mut self,
        hello: &RemoteHandshakeHello,
        challenge: &RemoteHandshakeChallenge,
        proof: &RemoteChallengeProof,
        device_license: &DeviceLicense,
        now_unix_ms: u64,
    ) -> Result<(), ChallengeError> {
        let pending = self
            .pending
            .remove(&hello.handshake_id)
            .ok_or_else(|| ChallengeError::new(ChallengeErrorKind::MissingOrConsumed))?;
        self.pending_bytes = self.pending_bytes.saturating_sub(pending.bytes);
        hello
            .validate()
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidHello))?;
        challenge
            .validate()
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidChallenge))?;
        proof
            .validate()
            .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidProof))?;
        if pending.hello != *hello || pending.challenge != *challenge {
            return Err(ChallengeError::new(ChallengeErrorKind::BindingMismatch));
        }
        if now_unix_ms < challenge.issued_at_unix_ms || now_unix_ms >= challenge.expires_at_unix_ms
        {
            return Err(ChallengeError::new(ChallengeErrorKind::Expired));
        }
        if proof.handshake_id != hello.handshake_id
            || proof.challenge_id != challenge.challenge_id
            || proof.person_id != hello.person_id
            || proof.device_id != hello.device_id
            || device_license.person_id().as_str() != hello.person_id
            || device_license.device_id().as_str() != hello.device_id
        {
            return Err(ChallengeError::new(ChallengeErrorKind::BindingMismatch));
        }
        verify_signature(device_license.device_public_key(), hello, challenge, proof)
    }
}

impl Default for RemoteChallengeService {
    fn default() -> Self {
        Self::new()
    }
}

pub fn create_device_challenge_proof(
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    device: &RegisteredDevice,
    signed_at_unix_ms: u64,
) -> Result<RemoteChallengeProof, ChallengeError> {
    hello
        .validate()
        .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidHello))?;
    challenge
        .validate()
        .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidChallenge))?;
    if device.license().person_id().as_str() != hello.person_id
        || device.license().device_id().as_str() != hello.device_id
        || challenge.handshake_id != hello.handshake_id
        || signed_at_unix_ms == 0
    {
        return Err(ChallengeError::new(ChallengeErrorKind::BindingMismatch));
    }
    let mut proof = RemoteChallengeProof {
        handshake_id: hello.handshake_id.clone(),
        challenge_id: challenge.challenge_id.clone(),
        person_id: hello.person_id.clone(),
        device_id: hello.device_id.clone(),
        signature: "0".repeat(128),
        signed_at_unix_ms,
    };
    let domain = signature_domain()?;
    let signature = device.sign_device(&domain, &signature_payload(hello, challenge, &proof));
    proof.signature = hex(signature.as_bytes());
    proof
        .validate()
        .map_err(|_| ChallengeError::new(ChallengeErrorKind::InvalidProof))?;
    Ok(proof)
}

fn verify_signature(
    public_key: &PublicSigningKey,
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    proof: &RemoteChallengeProof,
) -> Result<(), ChallengeError> {
    let bytes = decode_hex::<64>(&proof.signature)
        .ok_or_else(|| ChallengeError::new(ChallengeErrorKind::InvalidProof))?;
    public_key
        .verify(
            &signature_domain()?,
            &signature_payload(hello, challenge, proof),
            &SignatureBytes::from_bytes(bytes),
        )
        .map_err(|_| ChallengeError::new(ChallengeErrorKind::SignatureInvalid))
}

fn signature_payload(
    hello: &RemoteHandshakeHello,
    challenge: &RemoteHandshakeChallenge,
    proof: &RemoteChallengeProof,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(512);
    payload.extend_from_slice(b"yichen.workspace.challenge.payload.v1\0");
    push_u16(&mut payload, challenge.protocol_version.major);
    push_u16(&mut payload, challenge.protocol_version.minor);
    push_text(&mut payload, &hello.handshake_id);
    push_text(&mut payload, &challenge.challenge_id);
    push_text(&mut payload, &challenge.server_id);
    push_text(&mut payload, &challenge.workspace_id);
    push_text(&mut payload, &hello.target_workspace_id);
    push_text(&mut payload, &hello.person_id);
    push_text(&mut payload, &hello.device_id);
    payload.push(match hello.intent {
        RemoteHandshakeIntent::Registration => 1,
        RemoteHandshakeIntent::MemberAuthentication => 2,
        RemoteHandshakeIntent::TrustedDeviceAuthentication => 3,
    });
    push_u32(
        &mut payload,
        u32::try_from(hello.requested_capabilities.len()).unwrap_or(u32::MAX),
    );
    for capability in &hello.requested_capabilities {
        push_text(&mut payload, capability);
    }
    push_text(&mut payload, &hello.client_nonce);
    push_text(&mut payload, &challenge.server_nonce);
    push_u64(&mut payload, challenge.issued_at_unix_ms);
    push_u64(&mut payload, challenge.expires_at_unix_ms);
    push_u64(&mut payload, proof.signed_at_unix_ms);
    payload
}

fn push_text(target: &mut Vec<u8>, value: &str) {
    push_u32(target, u32::try_from(value.len()).unwrap_or(u32::MAX));
    target.extend_from_slice(value.as_bytes());
}

fn push_u16(target: &mut Vec<u8>, value: u16) {
    target.extend_from_slice(&value.to_be_bytes());
}

fn push_u32(target: &mut Vec<u8>, value: u32) {
    target.extend_from_slice(&value.to_be_bytes());
}

fn push_u64(target: &mut Vec<u8>, value: u64) {
    target.extend_from_slice(&value.to_be_bytes());
}

fn signature_domain() -> Result<SignatureDomain, ChallengeError> {
    SignatureDomain::new(SIGNATURE_DOMAIN)
        .map_err(|_| ChallengeError::new(ChallengeErrorKind::CryptoUnavailable))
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
    let mut result = [0_u8; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        result[index] = (decode_nibble(pair[0])? << 4) | decode_nibble(pair[1])?;
    }
    Some(result)
}

fn decode_nibble(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChallengeErrorKind {
    InvalidHello,
    InvalidChallenge,
    InvalidProof,
    InvalidLifetime,
    IncompatibleProtocol,
    BindingMismatch,
    MissingOrConsumed,
    Expired,
    CapacityExceeded,
    SignatureInvalid,
    CryptoUnavailable,
}

pub struct ChallengeError {
    kind: ChallengeErrorKind,
}

impl ChallengeError {
    const fn new(kind: ChallengeErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ChallengeErrorKind {
        self.kind
    }
}

impl fmt::Debug for ChallengeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChallengeError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ChallengeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "remote challenge failed ({:?})", self.kind)
    }
}

impl Error for ChallengeError {}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use yichen_contracts::{
        REMOTE_PROTOCOL_SUPPORT, RemoteHandshakeHello, RemoteHandshakeIntent, TraceContext,
    };
    use yichen_identity::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService, IdentityCrypto,
        ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
        ProtectedSecretStoreErrorKind, SecretBytes, SecretInput,
    };

    use super::*;

    #[test]
    fn pdi_original_challenge_bytes_match_android_native_golden() {
        use yichen_contracts::TraceContext;
        let trace = TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap();
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: trace.clone(),
            handshake_id: "h".into(),
            target_workspace_id: "w".into(),
            person_id: "p".into(),
            device_id: "d".into(),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: vec!["pdi.client_only.v1".into()],
            client_nonce: "c".into(),
            client_time_unix_ms: 1,
        };
        let challenge = RemoteHandshakeChallenge {
            protocol_version: REMOTE_PROTOCOL_SUPPORT.current,
            trace,
            handshake_id: "h".into(),
            challenge_id: "q".into(),
            server_id: "s".into(),
            workspace_id: "w".into(),
            server_nonce: "n".into(),
            issued_at_unix_ms: 1,
            expires_at_unix_ms: 2,
        };
        let proof = RemoteChallengeProof {
            handshake_id: "h".into(),
            challenge_id: "q".into(),
            person_id: "p".into(),
            device_id: "d".into(),
            signature: String::new(),
            signed_at_unix_ms: 1,
        };
        let expected = concat!(
            "79696368656e2e776f726b73706163652e6368616c6c656e67652e7061796c6f61642e76310000000001",
            "00000001680000000171000000017300000001770000000177000000017000000001640300000001",
            "000000127064692e636c69656e745f6f6e6c792e76310000000163000000016e000000000000000100000000000000020000000000000001"
        );
        assert_eq!(
            hex(&signature_payload(&hello, &challenge, &proof)),
            expected
        );
    }

    struct MemoryStore {
        values: Mutex<HashMap<String, Vec<u8>>>,
    }

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl MemoryStore {
        fn new() -> Self {
            Self {
                values: Mutex::new(HashMap::new()),
            }
        }
    }

    impl ProtectedSecretStore for MemoryStore {
        fn store_new(
            &self,
            key: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.values.lock().expect("secret store");
            if values.contains_key(key.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(key.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(&self, key: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.values.lock().expect("secret store");
            let bytes = values.get(key.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(bytes.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, key: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.values
                .lock()
                .expect("secret store")
                .remove(key.as_str());
            Ok(())
        }
    }

    #[test]
    fn extended_enrollment_lifetime_does_not_change_server_challenge_limits() {
        let (_temp, device) = registered_device();
        let mut hello = hello(&device);
        let mut service = RemoteChallengeService::new();
        assert_eq!(
            service
                .issue(
                    &hello,
                    "server-01",
                    "workspace-01",
                    10_000,
                    crate::PERSONAL_LINK_ENROLLMENT_TTL_MS,
                )
                .expect_err("server authentication retains its original lifetime limit")
                .kind(),
            ChallengeErrorKind::InvalidLifetime,
        );
        hello.intent = RemoteHandshakeIntent::TrustedDeviceAuthentication;
        assert_eq!(
            service
                .issue(
                    &hello,
                    "server-01",
                    "workspace-01",
                    10_000,
                    crate::PERSONAL_LINK_ENROLLMENT_TTL_MS + 1,
                )
                .expect_err("personal enrollment lifetime remains bounded")
                .kind(),
            ChallengeErrorKind::InvalidLifetime,
        );
        let challenge = service
            .issue(
                &hello,
                "server-01",
                "workspace-01",
                10_000,
                crate::PERSONAL_LINK_ENROLLMENT_TTL_MS,
            )
            .expect("personal enrollment challenge");
        assert_eq!(
            challenge.expires_at_unix_ms,
            10_000 + crate::PERSONAL_LINK_ENROLLMENT_TTL_MS,
        );
    }

    #[test]
    fn valid_device_proof_is_accepted_once_only() {
        let (temp, device) = registered_device();
        let hello = hello(&device);
        let mut service = RemoteChallengeService::new();
        let challenge = service
            .issue(&hello, "server-01", "workspace-01", 10_000, 30_000)
            .expect("challenge");
        assert_eq!(challenge.expires_at_unix_ms, 40_000);
        let proof = create_device_challenge_proof(&hello, &challenge, &device, 10_100)
            .expect("device proof");
        service
            .verify_and_consume(&hello, &challenge, &proof, device.license(), 10_200)
            .expect("first verification");
        assert_eq!(
            service
                .verify_and_consume(&hello, &challenge, &proof, device.license(), 10_300,)
                .expect_err("replay must fail")
                .kind(),
            ChallengeErrorKind::MissingOrConsumed
        );
        drop(temp);
    }

    #[test]
    fn a_failed_signature_attempt_also_consumes_the_challenge() {
        let (temp, device) = registered_device();
        let hello = hello(&device);
        let mut service = RemoteChallengeService::new();
        let challenge = service
            .issue(&hello, "server-01", "workspace-01", 10_000, 30_000)
            .expect("challenge");
        let mut proof = create_device_challenge_proof(&hello, &challenge, &device, 10_100)
            .expect("device proof");
        proof.signature.replace_range(0..2, "ff");
        assert_eq!(
            service
                .verify_and_consume(&hello, &challenge, &proof, device.license(), 10_200,)
                .expect_err("changed signature")
                .kind(),
            ChallengeErrorKind::SignatureInvalid
        );
        assert_eq!(
            service
                .verify_and_consume(&hello, &challenge, &proof, device.license(), 10_300,)
                .expect_err("failed attempt consumed challenge")
                .kind(),
            ChallengeErrorKind::MissingOrConsumed
        );
        drop(temp);
    }

    fn hello(device: &RegisteredDevice) -> RemoteHandshakeHello {
        RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT,
            trace: TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace"),
            handshake_id: "handshake-01".into(),
            target_workspace_id: "workspace-01".into(),
            person_id: device.license().person_id().as_str().to_owned(),
            device_id: device.license().device_id().as_str().to_owned(),
            intent: RemoteHandshakeIntent::MemberAuthentication,
            requested_capabilities: vec!["workspace.read".into()],
            client_nonce: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            client_time_unix_ms: 10_000,
        }
    }

    fn registered_device() -> (TempRoot, RegisteredDevice) {
        let root = TempRoot(std::env::temp_dir().join(format!(
            "yichen-interconnect-{}",
            hex(&IdentityCrypto::new()
                .random_identifier::<16>()
                .expect("random"))
        )));
        std::fs::create_dir_all(root.path()).expect("temp directory");
        let identity_path = root.path().join("identity.yid");
        let device_path = root.path().join("device.ydevice");
        let password =
            SecretInput::from_utf8("correct horse battery staple".into()).expect("password");
        let identity_service = FormalIdentityPackageService::new();
        let mut creation = identity_service
            .create_at_path(&identity_path, "test-account", "Test", &password, 1_000)
            .expect("identity");
        creation.confirm_backup();
        let unlocked = creation.into_unlocked().expect("backup confirmation");
        let store = MemoryStore::new();
        let device = DeviceRegistrationService::new(&store)
            .register_current_device(
                &device_path,
                &unlocked,
                "Test device",
                DeviceType::Desktop,
                2_000,
            )
            .expect("device");
        (root, device)
    }
}
