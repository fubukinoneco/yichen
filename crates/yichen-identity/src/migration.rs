use std::error::Error;
use std::fmt;
use std::io::Read;

use chacha20poly1305::aead::stream::{
    DecryptorBE32, EncryptorBE32, Nonce as StreamNonce, StreamBE32,
};
use chacha20poly1305::{Key, XChaCha20Poly1305};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::encoding::{decode_array, encode};
use crate::{IdentityCrypto, PersonIdentity, SigningKeyHandle};

pub const MIGRATION_MAX_HEADER_BYTES: usize = 4_096;
pub const MIGRATION_PLAINTEXT_FRAME_BYTES: u32 = 1_048_576;
const TAG_BYTES: u64 = 16;
const SCHEMA_VERSION: u16 = 1;
const FORMAT: &str = "yichen-xingshi-migration";
const KDF: &str = "hkdf-sha256";
const ALGORITHM: &str = "xchacha20-poly1305-stream-be32";
const KEY_DOMAIN: &[u8] = b"yichen.identity.xingshi-migration.key.v1\0";
const AAD_DOMAIN: &[u8] = b"yichen.identity.xingshi-migration.aad.v1\0";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MigrationResourceBudget {
    max_plaintext_bytes: u64,
    max_ciphertext_bytes: u64,
    max_frames: u32,
}

impl MigrationResourceBudget {
    pub fn new(
        max_plaintext_bytes: u64,
        max_ciphertext_bytes: u64,
        max_frames: u32,
    ) -> Result<Self, MigrationCryptoError> {
        if max_frames == 0 || max_ciphertext_bytes < TAG_BYTES {
            return Err(failure(MigrationCryptoErrorKind::InvalidBudget));
        }
        Ok(Self {
            max_plaintext_bytes,
            max_ciphertext_bytes,
            max_frames,
        })
    }

    fn check(
        &self,
        plaintext: u64,
        ciphertext: u64,
        frames: u32,
    ) -> Result<(), MigrationCryptoError> {
        if plaintext > self.max_plaintext_bytes
            || ciphertext > self.max_ciphertext_bytes
            || frames > self.max_frames
        {
            return Err(failure(MigrationCryptoErrorKind::ResourceBudgetExceeded));
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeaderWire {
    format: String,
    schema_version: u16,
    kdf: String,
    algorithm: String,
    root_public_key: String,
    person_id: String,
    package_id: String,
    salt: String,
    nonce: String,
    plaintext_frame_bytes: u32,
    plaintext_bytes: u64,
    frame_count: u32,
}

struct StreamContext {
    header_bytes: Vec<u8>,
    aad: Vec<u8>,
    salt: [u8; 32],
    nonce: [u8; 19],
    plaintext_bytes: u64,
    frame_count: u32,
    budget: MigrationResourceBudget,
    consumed: StreamTotals,
}

#[derive(Clone, Copy, Default)]
struct StreamTotals {
    plaintext_bytes: u64,
    ciphertext_bytes: u64,
    frames: u32,
}

impl StreamContext {
    fn parse(
        bytes: &[u8],
        identity: &PersonIdentity,
        budget: MigrationResourceBudget,
    ) -> Result<Self, MigrationCryptoError> {
        if bytes.len() > MIGRATION_MAX_HEADER_BYTES {
            return Err(failure(MigrationCryptoErrorKind::HeaderTooLarge));
        }
        let wire: HeaderWire = serde_json::from_slice(bytes)
            .map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?;
        if serde_json::to_vec(&wire)
            .map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?
            != bytes
        {
            return Err(failure(MigrationCryptoErrorKind::InvalidHeader));
        }
        if wire.format != FORMAT || wire.schema_version != SCHEMA_VERSION {
            return Err(failure(MigrationCryptoErrorKind::UnsupportedVersion));
        }
        if wire.kdf != KDF || wire.algorithm != ALGORITHM {
            return Err(failure(MigrationCryptoErrorKind::UnsupportedAlgorithm));
        }
        if wire.plaintext_frame_bytes != MIGRATION_PLAINTEXT_FRAME_BYTES
            || wire.frame_count != frame_count(wire.plaintext_bytes)?
        {
            return Err(failure(MigrationCryptoErrorKind::InvalidHeader));
        }
        let root_public_key: [u8; 32] = decode_array(&wire.root_public_key)
            .map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?;
        let _: [u8; 16] = decode_array(&wire.package_id)
            .map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?;
        let salt = decode_array(&wire.salt)
            .map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?;
        let nonce = decode_array(&wire.nonce)
            .map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?;
        if root_public_key != *identity.identity_public_key().as_bytes()
            || wire.person_id != identity.person_id().as_str()
        {
            return Err(failure(MigrationCryptoErrorKind::RootMismatch));
        }
        budget.check(
            wire.plaintext_bytes,
            ciphertext_bytes(wire.plaintext_bytes, wire.frame_count)?,
            wire.frame_count,
        )?;
        Ok(Self {
            header_bytes: bytes.to_vec(),
            aad: domain_payload(AAD_DOMAIN, bytes),
            salt,
            nonce,
            plaintext_bytes: wire.plaintext_bytes,
            frame_count: wire.frame_count,
            budget,
            consumed: StreamTotals::default(),
        })
    }

    fn next_totals(
        &self,
        input_bytes: usize,
        encrypted_input: bool,
        last: bool,
    ) -> Result<StreamTotals, MigrationCryptoError> {
        let frames = self
            .consumed
            .frames
            .checked_add(1)
            .ok_or_else(|| failure(MigrationCryptoErrorKind::ResourceBudgetExceeded))?;
        if frames > self.frame_count || last != (frames == self.frame_count) {
            return Err(failure(MigrationCryptoErrorKind::FrameOrderMismatch));
        }
        let input_bytes = u64::try_from(input_bytes)
            .map_err(|_| failure(MigrationCryptoErrorKind::ResourceBudgetExceeded))?;
        let plaintext = if encrypted_input {
            input_bytes
                .checked_sub(TAG_BYTES)
                .ok_or_else(|| failure(MigrationCryptoErrorKind::FrameLengthMismatch))?
        } else {
            input_bytes
        };
        let expected_plaintext = if last {
            self.plaintext_bytes
                .checked_sub(self.consumed.plaintext_bytes)
                .ok_or_else(|| failure(MigrationCryptoErrorKind::FrameLengthMismatch))?
        } else {
            u64::from(MIGRATION_PLAINTEXT_FRAME_BYTES)
        };
        if plaintext > u64::from(MIGRATION_PLAINTEXT_FRAME_BYTES) || plaintext != expected_plaintext
        {
            return Err(failure(MigrationCryptoErrorKind::FrameLengthMismatch));
        }
        let totals = StreamTotals {
            plaintext_bytes: self
                .consumed
                .plaintext_bytes
                .checked_add(plaintext)
                .ok_or_else(|| failure(MigrationCryptoErrorKind::ResourceBudgetExceeded))?,
            ciphertext_bytes: self
                .consumed
                .ciphertext_bytes
                .checked_add(plaintext + TAG_BYTES)
                .ok_or_else(|| failure(MigrationCryptoErrorKind::ResourceBudgetExceeded))?,
            frames,
        };
        self.budget.check(
            totals.plaintext_bytes,
            totals.ciphertext_bytes,
            totals.frames,
        )?;
        Ok(totals)
    }

    fn final_frame(&self) -> MigrationFinalFrameVerified {
        MigrationFinalFrameVerified {
            header_sha256: Sha256::digest(&self.header_bytes).into(),
            totals: self.consumed,
        }
    }
}

fn frame_count(plaintext_bytes: u64) -> Result<u32, MigrationCryptoError> {
    let frame_bytes = u64::from(MIGRATION_PLAINTEXT_FRAME_BYTES);
    let count =
        (plaintext_bytes / frame_bytes + u64::from(plaintext_bytes % frame_bytes != 0)).max(1);
    u32::try_from(count).map_err(|_| failure(MigrationCryptoErrorKind::ResourceBudgetExceeded))
}

fn ciphertext_bytes(plaintext_bytes: u64, frames: u32) -> Result<u64, MigrationCryptoError> {
    plaintext_bytes
        .checked_add(u64::from(frames) * TAG_BYTES)
        .ok_or_else(|| failure(MigrationCryptoErrorKind::ResourceBudgetExceeded))
}

fn domain_payload(domain: &[u8], header_bytes: &[u8]) -> Vec<u8> {
    let mut value = Vec::with_capacity(domain.len() + header_bytes.len());
    value.extend_from_slice(domain);
    value.extend_from_slice(header_bytes);
    value
}

fn derive_key(
    root: &SigningKeyHandle,
    context: &StreamContext,
) -> Result<Zeroizing<[u8; 32]>, MigrationCryptoError> {
    let seed = root.export_secret();
    // Our seed/output are zeroized. The standard HKDF's internal copies are a documented limit.
    let hkdf = Hkdf::<Sha256>::new(Some(&context.salt), seed.expose());
    let mut key = Zeroizing::new([0_u8; 32]);
    hkdf.expand(
        &domain_payload(KEY_DOMAIN, &context.header_bytes),
        key.as_mut(),
    )
    .map_err(|_| failure(MigrationCryptoErrorKind::CryptoUnavailable))?;
    Ok(key)
}

pub(crate) fn begin_export(
    identity: &PersonIdentity,
    root: &SigningKeyHandle,
    plaintext_bytes: u64,
    budget: MigrationResourceBudget,
) -> Result<IdentityMigrationEncryptor, MigrationCryptoError> {
    let frames = frame_count(plaintext_bytes)?;
    budget.check(
        plaintext_bytes,
        ciphertext_bytes(plaintext_bytes, frames)?,
        frames,
    )?;
    let crypto = IdentityCrypto::new();
    let wire = HeaderWire {
        format: FORMAT.to_owned(),
        schema_version: SCHEMA_VERSION,
        kdf: KDF.to_owned(),
        algorithm: ALGORITHM.to_owned(),
        root_public_key: encode(identity.identity_public_key().as_bytes()),
        person_id: identity.person_id().as_str().to_owned(),
        package_id: encode(
            &crypto
                .random_identifier::<16>()
                .map_err(|_| failure(MigrationCryptoErrorKind::CryptoUnavailable))?,
        ),
        salt: encode(
            &crypto
                .random_identifier::<32>()
                .map_err(|_| failure(MigrationCryptoErrorKind::CryptoUnavailable))?,
        ),
        nonce: encode(
            &crypto
                .random_identifier::<19>()
                .map_err(|_| failure(MigrationCryptoErrorKind::CryptoUnavailable))?,
        ),
        plaintext_frame_bytes: MIGRATION_PLAINTEXT_FRAME_BYTES,
        plaintext_bytes,
        frame_count: frames,
    };
    let bytes =
        serde_json::to_vec(&wire).map_err(|_| failure(MigrationCryptoErrorKind::InvalidHeader))?;
    let context = StreamContext::parse(&bytes, identity, budget)?;
    let key = derive_key(root, &context)?;
    let stream = EncryptorBE32::<XChaCha20Poly1305>::new(
        Key::from_slice(key.as_ref()),
        StreamNonce::<XChaCha20Poly1305, StreamBE32<XChaCha20Poly1305>>::from_slice(&context.nonce),
    );
    Ok(IdentityMigrationEncryptor {
        stream: Some(stream),
        context,
    })
}

pub(crate) fn open_import(
    identity: &PersonIdentity,
    root: &SigningKeyHandle,
    header_bytes: &[u8],
    budget: MigrationResourceBudget,
) -> Result<IdentityMigrationDecryptor, MigrationCryptoError> {
    let context = StreamContext::parse(header_bytes, identity, budget)?;
    let key = derive_key(root, &context)?;
    let stream = DecryptorBE32::<XChaCha20Poly1305>::new(
        Key::from_slice(key.as_ref()),
        StreamNonce::<XChaCha20Poly1305, StreamBE32<XChaCha20Poly1305>>::from_slice(&context.nonce),
    );
    Ok(IdentityMigrationDecryptor {
        stream: Some(stream),
        context,
    })
}

/// Native-only, one-use stream state. It has no secret export, Debug, Clone or serialization API.
pub struct IdentityMigrationEncryptor {
    stream: Option<EncryptorBE32<XChaCha20Poly1305>>,
    context: StreamContext,
}

impl IdentityMigrationEncryptor {
    #[must_use]
    pub fn header_bytes(&self) -> &[u8] {
        &self.context.header_bytes
    }

    #[must_use]
    pub const fn plaintext_bytes(&self) -> u64 {
        self.context.plaintext_bytes
    }

    #[must_use]
    pub const fn frame_count(&self) -> u32 {
        self.context.frame_count
    }

    pub fn encrypt_next(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, MigrationCryptoError> {
        let mut stream = self
            .stream
            .take()
            .ok_or_else(|| failure(MigrationCryptoErrorKind::StreamClosed))?;
        let totals = self.context.next_totals(plaintext.len(), false, false)?;
        let mut buffer = Zeroizing::new(plaintext.to_vec());
        stream
            .encrypt_next_in_place(&self.context.aad, &mut *buffer)
            .map_err(|_| failure(MigrationCryptoErrorKind::CryptoUnavailable))?;
        self.context.consumed = totals;
        self.stream = Some(stream);
        Ok(std::mem::take(&mut *buffer))
    }

    pub fn encrypt_last(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, MigrationCryptoError> {
        let stream = self
            .stream
            .take()
            .ok_or_else(|| failure(MigrationCryptoErrorKind::StreamClosed))?;
        let totals = self.context.next_totals(plaintext.len(), false, true)?;
        let mut buffer = Zeroizing::new(plaintext.to_vec());
        stream
            .encrypt_last_in_place(&self.context.aad, &mut *buffer)
            .map_err(|_| failure(MigrationCryptoErrorKind::CryptoUnavailable))?;
        self.context.consumed = totals;
        Ok(std::mem::take(&mut *buffer))
    }
}

/// Plaintext is for isolated native staging only, never an early import or AI delivery.
pub struct MigrationPlaintextChunk(Zeroizing<Vec<u8>>);

impl MigrationPlaintextChunk {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

pub struct IdentityMigrationDecryptor {
    stream: Option<DecryptorBE32<XChaCha20Poly1305>>,
    context: StreamContext,
}

impl IdentityMigrationDecryptor {
    #[must_use]
    pub const fn plaintext_bytes(&self) -> u64 {
        self.context.plaintext_bytes
    }

    #[must_use]
    pub const fn frame_count(&self) -> u32 {
        self.context.frame_count
    }

    pub fn decrypt_next(
        &mut self,
        ciphertext: &[u8],
    ) -> Result<MigrationPlaintextChunk, MigrationCryptoError> {
        let mut stream = self
            .stream
            .take()
            .ok_or_else(|| failure(MigrationCryptoErrorKind::StreamClosed))?;
        let totals = self.context.next_totals(ciphertext.len(), true, false)?;
        let mut buffer = Zeroizing::new(ciphertext.to_vec());
        stream
            .decrypt_next_in_place(&self.context.aad, &mut *buffer)
            .map_err(|_| failure(MigrationCryptoErrorKind::AuthenticationFailed))?;
        self.context.consumed = totals;
        self.stream = Some(stream);
        Ok(MigrationPlaintextChunk(buffer))
    }

    pub fn decrypt_last(
        &mut self,
        ciphertext: &[u8],
    ) -> Result<(MigrationPlaintextChunk, MigrationFinalFrameVerified), MigrationCryptoError> {
        let stream = self
            .stream
            .take()
            .ok_or_else(|| failure(MigrationCryptoErrorKind::StreamClosed))?;
        let totals = self.context.next_totals(ciphertext.len(), true, true)?;
        let mut buffer = Zeroizing::new(ciphertext.to_vec());
        stream
            .decrypt_last_in_place(&self.context.aad, &mut *buffer)
            .map_err(|_| failure(MigrationCryptoErrorKind::AuthenticationFailed))?;
        self.context.consumed = totals;
        Ok((MigrationPlaintextChunk(buffer), self.context.final_frame()))
    }
}

/// A final STREAM tag is not an outer-package completion. This marker cannot be forged or deserialized.
pub struct MigrationFinalFrameVerified {
    header_sha256: [u8; 32],
    totals: StreamTotals,
}

impl MigrationFinalFrameVerified {
    /// The trusted native caller must pass the actual physical source positioned after the final frame.
    /// All plaintext remains quarantined until this and the caller's outer framing checks succeed.
    pub fn verify_physical_eof(
        self,
        source: &mut impl Read,
    ) -> Result<MigrationContainerCompletion, MigrationCryptoError> {
        let mut probe = [0_u8; 1];
        match source.read(&mut probe) {
            Ok(0) => Ok(MigrationContainerCompletion { final_frame: self }),
            Ok(_) => Err(failure(MigrationCryptoErrorKind::TrailingData)),
            Err(_) => Err(failure(MigrationCryptoErrorKind::IoFailure)),
        }
    }
}

pub struct MigrationContainerCompletion {
    final_frame: MigrationFinalFrameVerified,
}

impl MigrationContainerCompletion {
    #[must_use]
    pub const fn header_sha256(&self) -> &[u8; 32] {
        &self.final_frame.header_sha256
    }

    #[must_use]
    pub const fn plaintext_bytes(&self) -> u64 {
        self.final_frame.totals.plaintext_bytes
    }

    #[must_use]
    pub const fn ciphertext_bytes(&self) -> u64 {
        self.final_frame.totals.ciphertext_bytes
    }

    #[must_use]
    pub const fn frame_count(&self) -> u32 {
        self.final_frame.totals.frames
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MigrationCryptoErrorKind {
    InvalidBudget,
    HeaderTooLarge,
    InvalidHeader,
    UnsupportedVersion,
    UnsupportedAlgorithm,
    RootMismatch,
    ResourceBudgetExceeded,
    FrameLengthMismatch,
    FrameOrderMismatch,
    StreamClosed,
    AuthenticationFailed,
    CryptoUnavailable,
    TrailingData,
    IoFailure,
}

#[derive(Debug)]
pub struct MigrationCryptoError {
    kind: MigrationCryptoErrorKind,
}

impl MigrationCryptoError {
    #[must_use]
    pub const fn kind(&self) -> MigrationCryptoErrorKind {
        self.kind
    }
}

fn failure(kind: MigrationCryptoErrorKind) -> MigrationCryptoError {
    MigrationCryptoError { kind }
}

impl fmt::Display for MigrationCryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "identity migration crypto failed: {:?}", self.kind)
    }
}

impl Error for MigrationCryptoError {}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::{FormalIdentityPackageService, KdfParameters, SecretInput, UnlockedFormalIdentity};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    struct TestIdentity {
        root: PathBuf,
        identity: UnlockedFormalIdentity,
    }

    impl TestIdentity {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-migration-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            let password =
                SecretInput::from_utf8("synthetic migration fixture password".into()).unwrap();
            let mut created =
                FormalIdentityPackageService::with_kdf_parameters(KdfParameters::testing())
                    .unwrap()
                    .create_at_path(
                        &root.join("identity.yid"),
                        "fixture-account",
                        "Fixture Person",
                        &password,
                        1_000,
                    )
                    .unwrap();
            created.confirm_backup();
            Self {
                root,
                identity: created.into_unlocked().unwrap(),
            }
        }
    }

    impl Drop for TestIdentity {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    fn budget(bytes: u64) -> MigrationResourceBudget {
        let frames = frame_count(bytes).unwrap();
        MigrationResourceBudget::new(bytes, ciphertext_bytes(bytes, frames).unwrap(), frames)
            .unwrap()
    }

    fn sealed(identity: &UnlockedFormalIdentity, data: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut encryptor = identity
            .begin_migration_export(data.len() as u64, budget(data.len() as u64))
            .unwrap();
        let header = encryptor.header_bytes().to_vec();
        let mut frames = Vec::new();
        let mut remaining = data;
        while remaining.len() > MIGRATION_PLAINTEXT_FRAME_BYTES as usize {
            let (next, rest) = remaining.split_at(MIGRATION_PLAINTEXT_FRAME_BYTES as usize);
            frames.push(encryptor.encrypt_next(next).unwrap());
            remaining = rest;
        }
        frames.push(encryptor.encrypt_last(remaining).unwrap());
        assert_eq!(
            encryptor.encrypt_last(&[]).err().unwrap().kind(),
            MigrationCryptoErrorKind::StreamClosed
        );
        (header, frames)
    }

    #[test]
    fn empty_and_exact_frame_boundaries_require_final_tag_totals_and_physical_eof() {
        let fixture = TestIdentity::new();
        for size in [
            0,
            1,
            MIGRATION_PLAINTEXT_FRAME_BYTES as usize,
            MIGRATION_PLAINTEXT_FRAME_BYTES as usize + 1,
            2 * MIGRATION_PLAINTEXT_FRAME_BYTES as usize,
        ] {
            let data = vec![0x71; size];
            let (header, frames) = sealed(&fixture.identity, &data);
            assert!(!String::from_utf8_lossy(&header).contains("fixture-account"));
            assert!(!String::from_utf8_lossy(&header).contains("Fixture Person"));
            let mut decryptor = fixture
                .identity
                .open_migration_import(&header, budget(size as u64))
                .unwrap();
            let mut quarantined = Zeroizing::new(Vec::new());
            for frame in &frames[..frames.len() - 1] {
                quarantined.extend_from_slice(decryptor.decrypt_next(frame).unwrap().as_bytes());
            }
            let (last, final_frame) = decryptor.decrypt_last(frames.last().unwrap()).unwrap();
            quarantined.extend_from_slice(last.as_bytes());
            let completion = final_frame
                .verify_physical_eof(&mut Cursor::new([]))
                .unwrap();
            assert_eq!(completion.plaintext_bytes(), size as u64);
            assert_eq!(
                completion.ciphertext_bytes(),
                frames.iter().map(|frame| frame.len() as u64).sum::<u64>()
            );
            assert_eq!(completion.frame_count(), frames.len() as u32);
            assert_eq!(
                completion.header_sha256(),
                &<[u8; 32]>::from(Sha256::digest(&header))
            );
            assert_eq!(quarantined.as_slice(), data);
            assert_eq!(
                decryptor
                    .decrypt_last(frames.last().unwrap())
                    .err()
                    .unwrap()
                    .kind(),
                MigrationCryptoErrorKind::StreamClosed
            );
        }
    }

    #[test]
    fn an_independently_unlocked_copy_can_import_but_another_root_cannot() {
        let fixture = TestIdentity::new();
        let password =
            SecretInput::from_utf8("synthetic migration fixture password".into()).unwrap();
        let copy = FormalIdentityPackageService::new()
            .unlock_path(
                &fixture.root.join("identity.yid"),
                "fixture-account",
                &password,
            )
            .unwrap();
        let (header, frames) = sealed(&fixture.identity, b"retained source memory material");
        let mut imported = copy.open_migration_import(&header, budget(31)).unwrap();
        let (data, marker) = imported.decrypt_last(&frames[0]).unwrap();
        assert_eq!(data.as_bytes(), b"retained source memory material");
        marker.verify_physical_eof(&mut Cursor::new([])).unwrap();
        let outsider = TestIdentity::new();
        assert_eq!(
            outsider
                .identity
                .open_migration_import(&header, budget(31))
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::RootMismatch
        );
    }

    #[test]
    fn header_parsing_and_resource_budgets_fail_before_a_stream_is_created() {
        let fixture = TestIdentity::new();
        let (header, _) = sealed(&fixture.identity, &[0x31; 17]);
        for (bytes, expected) in [
            (
                vec![b' '; MIGRATION_MAX_HEADER_BYTES + 1],
                MigrationCryptoErrorKind::HeaderTooLarge,
            ),
            (
                serde_json::to_vec_pretty(
                    &serde_json::from_slice::<serde_json::Value>(&header).unwrap(),
                )
                .unwrap(),
                MigrationCryptoErrorKind::InvalidHeader,
            ),
        ] {
            assert_eq!(
                fixture
                    .identity
                    .open_migration_import(&bytes, budget(17))
                    .err()
                    .unwrap()
                    .kind(),
                expected
            );
        }
        let mut wire: HeaderWire = serde_json::from_slice(&header).unwrap();
        wire.algorithm = "unknown-crypto".into();
        assert_eq!(
            fixture
                .identity
                .open_migration_import(&serde_json::to_vec(&wire).unwrap(), budget(17))
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::UnsupportedAlgorithm
        );
        for (change, expected) in [
            (0, MigrationCryptoErrorKind::UnsupportedVersion),
            (1, MigrationCryptoErrorKind::InvalidHeader),
            (2, MigrationCryptoErrorKind::InvalidHeader),
        ] {
            let mut wire: HeaderWire = serde_json::from_slice(&header).unwrap();
            match change {
                0 => wire.schema_version = 2,
                1 => wire.frame_count += 1,
                _ => wire.plaintext_frame_bytes += 1,
            }
            assert_eq!(
                fixture
                    .identity
                    .open_migration_import(&serde_json::to_vec(&wire).unwrap(), budget(17))
                    .err()
                    .unwrap()
                    .kind(),
                expected
            );
        }
        let mut unknown: serde_json::Value = serde_json::from_slice(&header).unwrap();
        unknown["account_name"] = serde_json::Value::String("must-not-be-in-header".into());
        assert_eq!(
            fixture
                .identity
                .open_migration_import(&serde_json::to_vec(&unknown).unwrap(), budget(17))
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::InvalidHeader
        );
        for (plain, cipher, frames) in [(0, 16, 0), (0, 15, 1)] {
            assert_eq!(
                MigrationResourceBudget::new(plain, cipher, frames)
                    .err()
                    .unwrap()
                    .kind(),
                MigrationCryptoErrorKind::InvalidBudget
            );
        }
        for limits in [
            MigrationResourceBudget::new(16, 33, 1).unwrap(),
            MigrationResourceBudget::new(17, 32, 1).unwrap(),
        ] {
            assert_eq!(
                fixture
                    .identity
                    .open_migration_import(&header, limits)
                    .err()
                    .unwrap()
                    .kind(),
                MigrationCryptoErrorKind::ResourceBudgetExceeded
            );
        }
        let two_frames = u64::from(MIGRATION_PLAINTEXT_FRAME_BYTES) + 1;
        let one_frame_budget =
            MigrationResourceBudget::new(two_frames, ciphertext_bytes(two_frames, 2).unwrap(), 1)
                .unwrap();
        assert_eq!(
            fixture
                .identity
                .begin_migration_export(two_frames, one_frame_budget)
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::ResourceBudgetExceeded
        );
        let mut wire: HeaderWire = serde_json::from_slice(&header).unwrap();
        wire.plaintext_bytes = two_frames;
        wire.frame_count = 2;
        assert_eq!(
            fixture
                .identity
                .open_migration_import(&serde_json::to_vec(&wire).unwrap(), one_frame_budget)
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::ResourceBudgetExceeded
        );
        assert_eq!(
            fixture
                .identity
                .begin_migration_export(17, budget(16))
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::ResourceBudgetExceeded
        );
        assert_eq!(
            fixture
                .identity
                .begin_migration_export(
                    u64::MAX,
                    MigrationResourceBudget::new(u64::MAX, u64::MAX, u32::MAX).unwrap()
                )
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::ResourceBudgetExceeded
        );
        let mut encryptor = fixture
            .identity
            .begin_migration_export(17, budget(17))
            .unwrap();
        assert_eq!(
            encryptor
                .encrypt_last(&vec![0_u8; MIGRATION_PLAINTEXT_FRAME_BYTES as usize + 1])
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::FrameLengthMismatch
        );
        assert_eq!(
            encryptor.encrypt_last(&[0_u8; 17]).err().unwrap().kind(),
            MigrationCryptoErrorKind::StreamClosed
        );
    }

    #[test]
    fn aad_tampering_cross_package_splicing_reordering_and_replay_poison_import() {
        let fixture = TestIdentity::new();
        let size = 3 * MIGRATION_PLAINTEXT_FRAME_BYTES as usize;
        let data = vec![0x52; size];
        let (header, frames) = sealed(&fixture.identity, &data);
        let (_, other_frames) = sealed(&fixture.identity, &data);
        for first in [&other_frames[0], &frames[1]] {
            let mut decryptor = fixture
                .identity
                .open_migration_import(&header, budget(size as u64))
                .unwrap();
            assert_eq!(
                decryptor.decrypt_next(first).err().unwrap().kind(),
                MigrationCryptoErrorKind::AuthenticationFailed
            );
            assert_eq!(
                decryptor.decrypt_next(&frames[0]).err().unwrap().kind(),
                MigrationCryptoErrorKind::StreamClosed
            );
        }
        let mut decryptor = fixture
            .identity
            .open_migration_import(&header, budget(size as u64))
            .unwrap();
        decryptor.decrypt_next(&frames[0]).unwrap();
        assert_eq!(
            decryptor.decrypt_next(&frames[0]).err().unwrap().kind(),
            MigrationCryptoErrorKind::AuthenticationFailed
        );
        let mut wire: HeaderWire = serde_json::from_slice(&header).unwrap();
        wire.package_id = encode(&[0x91; 16]);
        let mut altered = fixture
            .identity
            .open_migration_import(&serde_json::to_vec(&wire).unwrap(), budget(size as u64))
            .unwrap();
        assert_eq!(
            altered.decrypt_next(&frames[0]).err().unwrap().kind(),
            MigrationCryptoErrorKind::AuthenticationFailed
        );
    }

    #[test]
    fn missing_truncated_wrong_final_frames_and_trailing_bytes_never_complete() {
        let fixture = TestIdentity::new();
        let size = 3 * MIGRATION_PLAINTEXT_FRAME_BYTES as usize;
        let (header, frames) = sealed(&fixture.identity, &vec![0x61; size]);
        for last in [&frames[2][..frames[2].len() - 1], &frames[1][..], &[][..]] {
            let mut decryptor = fixture
                .identity
                .open_migration_import(&header, budget(size as u64))
                .unwrap();
            decryptor.decrypt_next(&frames[0]).unwrap();
            decryptor.decrypt_next(&frames[1]).unwrap();
            assert!(decryptor.decrypt_last(last).is_err());
            assert_eq!(
                decryptor.decrypt_last(&frames[2]).err().unwrap().kind(),
                MigrationCryptoErrorKind::StreamClosed
            );
        }
        let mut early = fixture
            .identity
            .open_migration_import(&header, budget(size as u64))
            .unwrap();
        assert_eq!(
            early.decrypt_last(&frames[0]).err().unwrap().kind(),
            MigrationCryptoErrorKind::FrameOrderMismatch
        );
        let mut decryptor = fixture
            .identity
            .open_migration_import(&header, budget(size as u64))
            .unwrap();
        decryptor.decrypt_next(&frames[0]).unwrap();
        decryptor.decrypt_next(&frames[1]).unwrap();
        let (_, marker) = decryptor.decrypt_last(&frames[2]).unwrap();
        assert_eq!(
            marker
                .verify_physical_eof(&mut Cursor::new([0x01]))
                .err()
                .unwrap()
                .kind(),
            MigrationCryptoErrorKind::TrailingData
        );
        let (small_header, mut small_frames) = sealed(&fixture.identity, b"one frame");
        let last_byte = small_frames[0].len() - 1;
        small_frames[0][last_byte] ^= 1;
        let mut altered = fixture
            .identity
            .open_migration_import(&small_header, budget(9))
            .unwrap();
        assert_eq!(
            altered.decrypt_last(&small_frames[0]).err().unwrap().kind(),
            MigrationCryptoErrorKind::AuthenticationFailed
        );
    }
}
