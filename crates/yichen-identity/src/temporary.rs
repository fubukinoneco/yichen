use std::error::Error;
use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::atomic_file::{AtomicFileErrorKind, validate_new_target, write_new_atomically};
use crate::encoding::{decode, decode_array, encode, hex};
use crate::sealed_container::{SealedContainerErrorKind, parse_container, seal_container};
use crate::{
    AeadNonce, CryptoErrorKind, DeviceId, DeviceLicense, ENCRYPTION_ALGORITHM_ID, IdentityCrypto,
    KDF_ALGORITHM_ID, KdfParameters, KdfSalt, PersonId, PersonIdentity, PublicSigningKey,
    RegisteredDevice, SIGNATURE_ALGORITHM_ID, SecretBytes, SecretInput, SignatureBytes,
    SignatureDomain, SigningKeyHandle,
};

const PACKAGE_MAGIC: &str = "YICHEN_TEMPORARY_IDENTITY_PACKAGE";
const CONTAINER_VERSION: u16 = 1;
const DELEGATION_VERSION: u16 = 1;
const PAYLOAD_VERSION: u16 = 1;
const MAX_PACKAGE_BYTES: u64 = 1_048_576;
const MAX_HEADER_BYTES: usize = 131_072;
const MAX_VALIDITY_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const AAD_PREFIX: &[u8] = b"yichen.temporary.identity.aad.v1\0";
const DELEGATION_DOMAIN: &str = "identity.temporary";
const PROHIBITED_CAPABILITIES: [&str; 5] = [
    "identity.authorize_device",
    "identity.export_formal",
    "identity.modify_root",
    "server.owner_control",
    "server.runtime_credential",
];

pub struct TemporaryIdentityPackageService {
    crypto: IdentityCrypto,
    kdf_parameters: KdfParameters,
}

impl TemporaryIdentityPackageService {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            crypto: IdentityCrypto::new(),
            kdf_parameters: KdfParameters::v1_default(),
        }
    }

    pub fn with_kdf_parameters(
        kdf_parameters: KdfParameters,
    ) -> Result<Self, TemporaryIdentityError> {
        kdf_parameters.validate().map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::InvalidMetadata)
        })?;
        Ok(Self {
            crypto: IdentityCrypto::new(),
            kdf_parameters,
        })
    }

    pub fn issue(
        &self,
        request: TemporaryIdentityIssueRequest<'_>,
    ) -> Result<TemporaryIdentityHeader, TemporaryIdentityError> {
        let TemporaryIdentityIssueRequest {
            target,
            issuer,
            identity,
            target_workspace,
            passphrase,
            validity,
        } = request;
        let issued_at_unix_ms = validity.issued_at_unix_ms;
        let expires_at_unix_ms = validity.expires_at_unix_ms;
        validate_new_target(target, "ytid").map_err(map_atomic_error)?;
        validate_validity(issued_at_unix_ms, expires_at_unix_ms, issued_at_unix_ms)?;
        issuer
            .license()
            .verify(identity)
            .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::IssuerInvalid))?;

        let temporary_key = self.crypto.generate_signing_key().map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::CryptoUnavailable)
        })?;
        let claims = TemporaryDelegationClaims {
            delegation_version: DELEGATION_VERSION,
            activation_id: ActivationId::random(&self.crypto)?,
            person_id: identity.person_id().clone(),
            identity_public_key: *identity.identity_public_key(),
            issuer_device_id: issuer.license().device_id().clone(),
            temporary_public_key: temporary_key.public_key(),
            target_workspace,
            issued_at_unix_ms,
            expires_at_unix_ms,
            single_activation: true,
            prohibited_capabilities: prohibited_capabilities(),
        };
        let signature = issuer.sign_device(&delegation_domain()?, &claims.canonical_bytes()?);
        let salt = self.crypto.generate_kdf_salt().map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::CryptoUnavailable)
        })?;
        let nonce = self.crypto.generate_nonce().map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::CryptoUnavailable)
        })?;
        let header_wire = TemporaryIdentityHeaderWire {
            claims: claims.to_wire(),
            issuer_device_license: encode(&issuer.license().to_bytes().map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::IssuerInvalid)
            })?),
            issuer_signature: encode(signature.as_bytes()),
            signature_algorithm: SIGNATURE_ALGORITHM_ID.to_owned(),
            kdf_algorithm: KDF_ALGORITHM_ID.to_owned(),
            kdf_memory_kib: self.kdf_parameters.memory_kib,
            kdf_iterations: self.kdf_parameters.iterations,
            kdf_parallelism: self.kdf_parameters.parallelism,
            kdf_salt: encode(salt.as_bytes()),
            encryption_algorithm: ENCRYPTION_ALGORITHM_ID.to_owned(),
            nonce: encode(nonce.as_bytes()),
            aad_version: 1,
            payload_version: PAYLOAD_VERSION,
        };
        let header_bytes = serde_json::to_vec(&header_wire).map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?;
        let mut payload = TemporaryPrivatePayload {
            payload_version: PAYLOAD_VERSION,
            temporary_signing_key: temporary_key.export_secret().expose().to_vec(),
        };
        let plaintext_bytes = serde_json::to_vec(&payload).map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?;
        payload.temporary_signing_key.zeroize();
        let plaintext = SecretBytes::from_bytes(plaintext_bytes).map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?;
        let key = self
            .crypto
            .derive_encryption_key(passphrase, &salt, self.kdf_parameters)
            .map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::CryptoUnavailable)
            })?;
        let ciphertext = self
            .crypto
            .encrypt(&key, &nonce, &associated_data(&header_bytes), &plaintext)
            .map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::CryptoUnavailable)
            })?;
        let package = seal_container(PACKAGE_MAGIC, CONTAINER_VERSION, &header_bytes, &ciphertext)
            .map_err(map_container_error)?;
        let verified = self.unlock_bytes(&package, passphrase, issued_at_unix_ms)?;
        let result_header = verified.header.clone();
        drop(verified);
        write_new_atomically(target, "ytid", MAX_PACKAGE_BYTES, &package, &self.crypto)
            .map_err(map_atomic_error)?;
        Ok(result_header)
    }

    pub fn inspect_path(
        &self,
        path: &Path,
        _now_unix_ms: u64,
    ) -> Result<TemporaryIdentityHeader, TemporaryIdentityError> {
        let bytes = read_package(path)?;
        let parsed = parse_package(&bytes)?;
        verify_header_authenticity(&parsed.header)?;
        Ok(parsed.header)
    }

    pub fn import_once(
        &self,
        path: &Path,
        passphrase: &SecretInput,
        now_unix_ms: u64,
    ) -> Result<ImportedTemporaryIdentity, TemporaryIdentityError> {
        let bytes = read_package(path)?;
        let imported = self.unlock_bytes(&bytes, passphrase, now_unix_ms)?;
        fs::remove_file(path).map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::ImportCleanupFailed)
        })?;
        Ok(imported)
    }

    fn unlock_bytes(
        &self,
        bytes: &[u8],
        passphrase: &SecretInput,
        now_unix_ms: u64,
    ) -> Result<ImportedTemporaryIdentity, TemporaryIdentityError> {
        let parsed = parse_package(bytes)?;
        verify_header_authenticity(&parsed.header)?;
        validate_validity(
            parsed.header.claims.issued_at_unix_ms,
            parsed.header.claims.expires_at_unix_ms,
            now_unix_ms,
        )?;
        let key = self
            .crypto
            .derive_encryption_key(
                passphrase,
                &parsed.header.kdf_salt,
                parsed.header.kdf_parameters,
            )
            .map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::PackageAuthenticationFailed)
            })?;
        let plaintext = self
            .crypto
            .decrypt(
                &key,
                &parsed.header.nonce,
                &associated_data(&parsed.header_bytes),
                &parsed.ciphertext,
            )
            .map_err(|error| match error.kind() {
                CryptoErrorKind::AuthenticationFailed => TemporaryIdentityError::new(
                    TemporaryIdentityErrorKind::PackageAuthenticationFailed,
                ),
                _ => TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage),
            })?;
        let payload: TemporaryPrivatePayload =
            serde_json::from_slice(plaintext.expose()).map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?;
        if payload.payload_version != PAYLOAD_VERSION {
            return Err(TemporaryIdentityError::new(
                TemporaryIdentityErrorKind::UnsupportedVersion,
            ));
        }
        let secret =
            SecretBytes::from_bytes(payload.temporary_signing_key.clone()).map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?;
        let signing_key = SigningKeyHandle::from_secret_bytes(secret).map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?;
        if signing_key.public_key() != parsed.header.claims.temporary_public_key {
            return Err(TemporaryIdentityError::new(
                TemporaryIdentityErrorKind::TemporaryKeyMismatch,
            ));
        }
        Ok(ImportedTemporaryIdentity {
            header: parsed.header,
            signing_key,
        })
    }
}

pub struct TemporaryIdentityIssueRequest<'a> {
    pub target: &'a Path,
    pub issuer: &'a RegisteredDevice,
    pub identity: &'a PersonIdentity,
    pub target_workspace: TemporaryWorkspaceId,
    pub passphrase: &'a SecretInput,
    pub validity: TemporaryValidityWindow,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TemporaryValidityWindow {
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

impl Default for TemporaryIdentityPackageService {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ImportedTemporaryIdentity {
    header: TemporaryIdentityHeader,
    signing_key: SigningKeyHandle,
}

impl ImportedTemporaryIdentity {
    #[must_use]
    pub const fn header(&self) -> &TemporaryIdentityHeader {
        &self.header
    }

    pub fn activate(
        self,
        workspace: &TemporaryWorkspaceId,
        now_unix_ms: u64,
        replay_store: &dyn ActivationReplayStore,
    ) -> Result<ActiveTemporaryIdentity, TemporaryIdentityError> {
        validate_validity(
            self.header.claims.issued_at_unix_ms,
            self.header.claims.expires_at_unix_ms,
            now_unix_ms,
        )?;
        if workspace != &self.header.claims.target_workspace {
            return Err(TemporaryIdentityError::new(
                TemporaryIdentityErrorKind::TargetMismatch,
            ));
        }
        replay_store
            .consume_once(
                workspace,
                &self.header.claims.person_id,
                &self.header.claims.activation_id,
                self.header.claims.expires_at_unix_ms,
                now_unix_ms,
            )
            .map_err(|error| match error.kind() {
                ActivationReplayStoreErrorKind::AlreadyConsumed => {
                    TemporaryIdentityError::new(TemporaryIdentityErrorKind::AlreadyConsumed)
                }
                ActivationReplayStoreErrorKind::Unavailable => {
                    TemporaryIdentityError::new(TemporaryIdentityErrorKind::ReplayStoreUnavailable)
                }
            })?;
        Ok(ActiveTemporaryIdentity {
            header: self.header,
            signing_key: self.signing_key,
        })
    }
}

pub struct ActiveTemporaryIdentity {
    header: TemporaryIdentityHeader,
    signing_key: SigningKeyHandle,
}

impl ActiveTemporaryIdentity {
    #[must_use]
    pub const fn header(&self) -> &TemporaryIdentityHeader {
        &self.header
    }

    #[must_use]
    pub fn sign_temporary(&self, domain: &SignatureDomain, message: &[u8]) -> SignatureBytes {
        self.signing_key.sign(domain, message)
    }
}

#[derive(Clone)]
pub struct TemporaryIdentityHeader {
    claims: TemporaryDelegationClaims,
    issuer_device_license: Vec<u8>,
    issuer_signature: SignatureBytes,
    kdf_parameters: KdfParameters,
    kdf_salt: KdfSalt,
    nonce: AeadNonce,
}

impl TemporaryIdentityHeader {
    #[must_use]
    pub const fn activation_id(&self) -> &ActivationId {
        &self.claims.activation_id
    }

    #[must_use]
    pub const fn person_id(&self) -> &PersonId {
        &self.claims.person_id
    }

    #[must_use]
    pub const fn identity_public_key(&self) -> &PublicSigningKey {
        &self.claims.identity_public_key
    }

    #[must_use]
    pub const fn issuer_device_id(&self) -> &DeviceId {
        &self.claims.issuer_device_id
    }

    #[must_use]
    pub const fn temporary_public_key(&self) -> &PublicSigningKey {
        &self.claims.temporary_public_key
    }

    #[must_use]
    pub const fn target_workspace(&self) -> &TemporaryWorkspaceId {
        &self.claims.target_workspace
    }

    #[must_use]
    pub const fn issued_at_unix_ms(&self) -> u64 {
        self.claims.issued_at_unix_ms
    }

    #[must_use]
    pub const fn expires_at_unix_ms(&self) -> u64 {
        self.claims.expires_at_unix_ms
    }

    #[must_use]
    pub fn prohibited_capabilities(&self) -> &[String] {
        &self.claims.prohibited_capabilities
    }

    #[must_use]
    pub const fn validity_at(&self, now_unix_ms: u64) -> TemporaryValidityState {
        if now_unix_ms < self.claims.issued_at_unix_ms {
            TemporaryValidityState::NotYetValid
        } else if now_unix_ms >= self.claims.expires_at_unix_ms {
            TemporaryValidityState::Expired
        } else {
            TemporaryValidityState::Valid
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemporaryValidityState {
    NotYetValid,
    Valid,
    Expired,
}

#[derive(Clone)]
struct TemporaryDelegationClaims {
    delegation_version: u16,
    activation_id: ActivationId,
    person_id: PersonId,
    identity_public_key: PublicSigningKey,
    issuer_device_id: DeviceId,
    temporary_public_key: PublicSigningKey,
    target_workspace: TemporaryWorkspaceId,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    single_activation: bool,
    prohibited_capabilities: Vec<String>,
}

impl TemporaryDelegationClaims {
    fn canonical_bytes(&self) -> Result<Vec<u8>, TemporaryIdentityError> {
        serde_json::to_vec(&self.to_wire())
            .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage))
    }

    fn to_wire(&self) -> TemporaryDelegationClaimsWire {
        TemporaryDelegationClaimsWire {
            delegation_version: self.delegation_version,
            activation_id: self.activation_id.as_str().to_owned(),
            person_id: self.person_id.as_str().to_owned(),
            identity_public_key: encode(self.identity_public_key.as_bytes()),
            issuer_device_id: self.issuer_device_id.as_str().to_owned(),
            temporary_public_key: encode(self.temporary_public_key.as_bytes()),
            target_workspace_id: self.target_workspace.as_str().to_owned(),
            issued_at_unix_ms: self.issued_at_unix_ms,
            expires_at_unix_ms: self.expires_at_unix_ms,
            single_activation: self.single_activation,
            prohibited_capabilities: self.prohibited_capabilities.clone(),
        }
    }

    fn from_wire(wire: TemporaryDelegationClaimsWire) -> Result<Self, TemporaryIdentityError> {
        let claims = Self {
            delegation_version: wire.delegation_version,
            activation_id: ActivationId::parse(wire.activation_id)?,
            person_id: PersonId::parse(wire.person_id).map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?,
            identity_public_key: PublicSigningKey::from_bytes(
                decode_array(&wire.identity_public_key).map_err(|()| {
                    TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
                })?,
            )
            .map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?,
            issuer_device_id: DeviceId::parse(wire.issuer_device_id).map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?,
            temporary_public_key: PublicSigningKey::from_bytes(
                decode_array(&wire.temporary_public_key).map_err(|()| {
                    TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
                })?,
            )
            .map_err(|_| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?,
            target_workspace: TemporaryWorkspaceId::parse(wire.target_workspace_id)?,
            issued_at_unix_ms: wire.issued_at_unix_ms,
            expires_at_unix_ms: wire.expires_at_unix_ms,
            single_activation: wire.single_activation,
            prohibited_capabilities: wire.prohibited_capabilities,
        };
        validate_claims(&claims)?;
        Ok(claims)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ActivationId(String);

impl ActivationId {
    fn random(crypto: &IdentityCrypto) -> Result<Self, TemporaryIdentityError> {
        crypto
            .random_identifier::<16>()
            .map(|bytes| Self(hex(&bytes)))
            .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::CryptoUnavailable))
    }

    pub fn parse(value: impl Into<String>) -> Result<Self, TemporaryIdentityError> {
        parse_hex_id(value.into()).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TemporaryWorkspaceId(String);

impl TemporaryWorkspaceId {
    pub fn parse(value: impl Into<String>) -> Result<Self, TemporaryIdentityError> {
        parse_hex_id(value.into()).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub trait ActivationReplayStore: Send + Sync {
    fn consume_once(
        &self,
        workspace: &TemporaryWorkspaceId,
        person_id: &PersonId,
        activation_id: &ActivationId,
        expires_at_unix_ms: u64,
        consumed_at_unix_ms: u64,
    ) -> Result<(), ActivationReplayStoreError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivationReplayStoreErrorKind {
    AlreadyConsumed,
    Unavailable,
}

pub struct ActivationReplayStoreError {
    kind: ActivationReplayStoreErrorKind,
}

impl ActivationReplayStoreError {
    #[must_use]
    pub const fn new(kind: ActivationReplayStoreErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ActivationReplayStoreErrorKind {
        self.kind
    }
}

impl fmt::Debug for ActivationReplayStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ActivationReplayStoreError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ActivationReplayStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "activation replay store failed: {:?}", self.kind)
    }
}

impl Error for ActivationReplayStoreError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemporaryIdentityErrorKind {
    InvalidPath,
    TargetExists,
    IoFailure,
    PackageTooLarge,
    MalformedPackage,
    UnsupportedVersion,
    UnsupportedAlgorithm,
    InvalidMetadata,
    IssuerInvalid,
    DelegationSignatureInvalid,
    PackageAuthenticationFailed,
    TemporaryKeyMismatch,
    NotYetValid,
    Expired,
    TargetMismatch,
    AlreadyConsumed,
    ReplayStoreUnavailable,
    ImportCleanupFailed,
    CryptoUnavailable,
}

pub struct TemporaryIdentityError {
    kind: TemporaryIdentityErrorKind,
}

impl TemporaryIdentityError {
    const fn new(kind: TemporaryIdentityErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> TemporaryIdentityErrorKind {
        self.kind
    }
}

impl fmt::Debug for TemporaryIdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TemporaryIdentityError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for TemporaryIdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "temporary identity operation failed: {:?}",
            self.kind
        )
    }
}

impl Error for TemporaryIdentityError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporaryIdentityHeaderWire {
    claims: TemporaryDelegationClaimsWire,
    issuer_device_license: String,
    issuer_signature: String,
    signature_algorithm: String,
    kdf_algorithm: String,
    kdf_memory_kib: u32,
    kdf_iterations: u32,
    kdf_parallelism: u32,
    kdf_salt: String,
    encryption_algorithm: String,
    nonce: String,
    aad_version: u16,
    payload_version: u16,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporaryDelegationClaimsWire {
    delegation_version: u16,
    activation_id: String,
    person_id: String,
    identity_public_key: String,
    issuer_device_id: String,
    temporary_public_key: String,
    target_workspace_id: String,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    single_activation: bool,
    prohibited_capabilities: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporaryPrivatePayload {
    payload_version: u16,
    temporary_signing_key: Vec<u8>,
}

impl Drop for TemporaryPrivatePayload {
    fn drop(&mut self) {
        self.temporary_signing_key.zeroize();
    }
}

struct ParsedTemporaryPackage {
    header: TemporaryIdentityHeader,
    header_bytes: Vec<u8>,
    ciphertext: crate::Ciphertext,
}

fn parse_package(bytes: &[u8]) -> Result<ParsedTemporaryPackage, TemporaryIdentityError> {
    let container = parse_container(bytes, MAX_PACKAGE_BYTES).map_err(map_container_error)?;
    if container.magic != PACKAGE_MAGIC {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::MalformedPackage,
        ));
    }
    if container.version != CONTAINER_VERSION {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::UnsupportedVersion,
        ));
    }
    if container.header_bytes.is_empty() || container.header_bytes.len() > MAX_HEADER_BYTES {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::MalformedPackage,
        ));
    }
    let wire: TemporaryIdentityHeaderWire = serde_json::from_slice(&container.header_bytes)
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage))?;
    if serde_json::to_vec(&wire)
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage))?
        != container.header_bytes
    {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::MalformedPackage,
        ));
    }
    if wire.signature_algorithm != SIGNATURE_ALGORITHM_ID
        || wire.kdf_algorithm != KDF_ALGORITHM_ID
        || wire.encryption_algorithm != ENCRYPTION_ALGORITHM_ID
    {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::UnsupportedAlgorithm,
        ));
    }
    if wire.aad_version != 1 || wire.payload_version != PAYLOAD_VERSION {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::UnsupportedVersion,
        ));
    }
    let kdf_parameters = KdfParameters {
        memory_kib: wire.kdf_memory_kib,
        iterations: wire.kdf_iterations,
        parallelism: wire.kdf_parallelism,
    };
    kdf_parameters
        .validate()
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::InvalidMetadata))?;
    let claims = TemporaryDelegationClaims::from_wire(wire.claims)?;
    let header = TemporaryIdentityHeader {
        claims,
        issuer_device_license: decode(&wire.issuer_device_license).map_err(|()| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?,
        issuer_signature: SignatureBytes::from_bytes(
            decode_array(&wire.issuer_signature).map_err(|()| {
                TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
            })?,
        ),
        kdf_parameters,
        kdf_salt: KdfSalt::from_bytes(decode_array(&wire.kdf_salt).map_err(|()| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?),
        nonce: AeadNonce::from_bytes(decode_array(&wire.nonce).map_err(|()| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::MalformedPackage)
        })?),
    };
    Ok(ParsedTemporaryPackage {
        header,
        header_bytes: container.header_bytes,
        ciphertext: container.ciphertext,
    })
}

fn verify_header_authenticity(
    header: &TemporaryIdentityHeader,
) -> Result<(), TemporaryIdentityError> {
    validate_claims(&header.claims)?;
    if PersonId::from_public_key(&header.claims.identity_public_key) != header.claims.person_id {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::IssuerInvalid,
        ));
    }
    let license = DeviceLicense::from_bytes(&header.issuer_device_license)
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::IssuerInvalid))?;
    license
        .verify_public(&header.claims.person_id, &header.claims.identity_public_key)
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::IssuerInvalid))?;
    if license.device_id() != &header.claims.issuer_device_id {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::IssuerInvalid,
        ));
    }
    license
        .device_public_key()
        .verify(
            &delegation_domain()?,
            &header.claims.canonical_bytes()?,
            &header.issuer_signature,
        )
        .map_err(|_| {
            TemporaryIdentityError::new(TemporaryIdentityErrorKind::DelegationSignatureInvalid)
        })
}

fn validate_claims(claims: &TemporaryDelegationClaims) -> Result<(), TemporaryIdentityError> {
    if claims.delegation_version != DELEGATION_VERSION
        || !claims.single_activation
        || claims.prohibited_capabilities != prohibited_capabilities()
    {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::InvalidMetadata,
        ));
    }
    validate_validity(
        claims.issued_at_unix_ms,
        claims.expires_at_unix_ms,
        claims.issued_at_unix_ms,
    )
}

fn validate_validity(
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
    now_unix_ms: u64,
) -> Result<(), TemporaryIdentityError> {
    if issued_at_unix_ms == 0
        || expires_at_unix_ms <= issued_at_unix_ms
        || expires_at_unix_ms.saturating_sub(issued_at_unix_ms) > MAX_VALIDITY_MS
    {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::InvalidMetadata,
        ));
    }
    if now_unix_ms < issued_at_unix_ms {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::NotYetValid,
        ));
    }
    if now_unix_ms >= expires_at_unix_ms {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::Expired,
        ));
    }
    Ok(())
}

fn prohibited_capabilities() -> Vec<String> {
    PROHIBITED_CAPABILITIES
        .iter()
        .map(|value| (*value).to_owned())
        .collect()
}

fn delegation_domain() -> Result<SignatureDomain, TemporaryIdentityError> {
    SignatureDomain::new(DELEGATION_DOMAIN)
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::InvalidMetadata))
}

fn associated_data(header_bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(AAD_PREFIX.len() + header_bytes.len());
    output.extend_from_slice(AAD_PREFIX);
    output.extend_from_slice(header_bytes);
    output
}

fn parse_hex_id(value: String) -> Result<String, TemporaryIdentityError> {
    if value.len() != 32
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::InvalidMetadata,
        ));
    }
    Ok(value)
}

fn read_package(path: &Path) -> Result<Vec<u8>, TemporaryIdentityError> {
    if !path.is_absolute() {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::InvalidPath,
        ));
    }
    let metadata = fs::metadata(path)
        .map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::IoFailure))?;
    if !metadata.is_file() {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::InvalidPath,
        ));
    }
    if metadata.len() > MAX_PACKAGE_BYTES {
        return Err(TemporaryIdentityError::new(
            TemporaryIdentityErrorKind::PackageTooLarge,
        ));
    }
    fs::read(path).map_err(|_| TemporaryIdentityError::new(TemporaryIdentityErrorKind::IoFailure))
}

fn map_atomic_error(error: AtomicFileErrorKind) -> TemporaryIdentityError {
    let kind = match error {
        AtomicFileErrorKind::InvalidPath => TemporaryIdentityErrorKind::InvalidPath,
        AtomicFileErrorKind::TargetExists => TemporaryIdentityErrorKind::TargetExists,
        AtomicFileErrorKind::TooLarge => TemporaryIdentityErrorKind::PackageTooLarge,
        AtomicFileErrorKind::IoFailure => TemporaryIdentityErrorKind::IoFailure,
        AtomicFileErrorKind::RollbackFailed => TemporaryIdentityErrorKind::IoFailure,
        AtomicFileErrorKind::RandomUnavailable => TemporaryIdentityErrorKind::CryptoUnavailable,
    };
    TemporaryIdentityError::new(kind)
}

fn map_container_error(error: SealedContainerErrorKind) -> TemporaryIdentityError {
    let kind = match error {
        SealedContainerErrorKind::TooLarge => TemporaryIdentityErrorKind::PackageTooLarge,
        SealedContainerErrorKind::Empty | SealedContainerErrorKind::Malformed => {
            TemporaryIdentityErrorKind::MalformedPackage
        }
    };
    TemporaryIdentityError::new(kind)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use zeroize::Zeroize;

    use crate::sealed_container::SealedContainerWire;
    use crate::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService, ProtectedSecretRef,
        ProtectedSecretStore, ProtectedSecretStoreError, ProtectedSecretStoreErrorKind,
        UnlockedFormalIdentity,
    };

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-temporary-identity-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path.canonicalize().expect("canonical test root"))
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    #[derive(Default)]
    struct MemoryProtectedStore(Mutex<HashMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemoryProtectedStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().map_err(|_| {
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
            self.0
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .get(reference.as_str())
                .cloned()
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
                .and_then(|bytes| {
                    SecretBytes::from_bytes(bytes).map_err(|_| {
                        ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
                    })
                })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .remove(reference.as_str())
                .map(|mut bytes| bytes.zeroize())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    #[derive(Default)]
    struct MemoryReplayStore(Mutex<HashSet<(String, String, String)>>);

    impl ActivationReplayStore for MemoryReplayStore {
        fn consume_once(
            &self,
            workspace: &TemporaryWorkspaceId,
            person_id: &PersonId,
            activation_id: &ActivationId,
            _expires_at_unix_ms: u64,
            _consumed_at_unix_ms: u64,
        ) -> Result<(), ActivationReplayStoreError> {
            let mut consumed = self.0.lock().map_err(|_| {
                ActivationReplayStoreError::new(ActivationReplayStoreErrorKind::Unavailable)
            })?;
            if !consumed.insert((
                workspace.as_str().to_owned(),
                person_id.as_str().to_owned(),
                activation_id.as_str().to_owned(),
            )) {
                return Err(ActivationReplayStoreError::new(
                    ActivationReplayStoreErrorKind::AlreadyConsumed,
                ));
            }
            Ok(())
        }
    }

    fn test_service() -> TemporaryIdentityPackageService {
        TemporaryIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("temporary service")
    }

    fn passphrase(value: &str) -> SecretInput {
        SecretInput::from_utf8(value.to_owned()).expect("passphrase")
    }

    fn issuer(root: &TestRoot) -> (PersonIdentity, RegisteredDevice) {
        let package = root.0.join("formal.yid");
        let password = passphrase("formal package password");
        let package_service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("formal service");
        let mut creation = package_service
            .create_at_path(
                &package,
                "temporary-test",
                "Temporary Test Person",
                &password,
                1_750_001_000_000,
            )
            .expect("create formal identity");
        creation.confirm_backup();
        let root_identity: UnlockedFormalIdentity =
            creation.into_unlocked().expect("root identity");
        let public_identity = root_identity.identity().clone();
        let secret_store = MemoryProtectedStore::default();
        let registered = DeviceRegistrationService::new(&secret_store)
            .register_current_device(
                &root.0.join("device.ydevice"),
                &root_identity,
                "Issuer Device",
                DeviceType::Desktop,
                1_750_001_000_001,
            )
            .expect("register issuer device");
        drop(root_identity);
        (public_identity, registered)
    }

    fn workspace(value: u8) -> TemporaryWorkspaceId {
        TemporaryWorkspaceId::parse(format!("{value:032x}")).expect("workspace")
    }

    #[test]
    fn imports_deletes_activates_and_rejects_replayed_copy() {
        let root = TestRoot::new();
        let (identity, issuer) = issuer(&root);
        let package = root.0.join("temporary.ytid");
        let copied = root.0.join("copied.ytid");
        let password = passphrase("one use temporary password");
        let target_workspace = workspace(1);
        let service = test_service();
        let issued = service
            .issue(TemporaryIdentityIssueRequest {
                target: &package,
                issuer: &issuer,
                identity: &identity,
                target_workspace: target_workspace.clone(),
                passphrase: &password,
                validity: TemporaryValidityWindow {
                    issued_at_unix_ms: 1_750_001_100_000,
                    expires_at_unix_ms: 1_750_001_200_000,
                },
            })
            .expect("issue temporary package");
        fs::copy(&package, &copied).expect("copy package before import");
        assert_eq!(
            issued.prohibited_capabilities(),
            prohibited_capabilities().as_slice()
        );
        assert_eq!(
            issued.validity_at(1_750_001_100_001),
            TemporaryValidityState::Valid
        );

        let imported = service
            .import_once(&package, &password, 1_750_001_100_001)
            .expect("import package");
        assert!(!package.exists());
        let replay_store = MemoryReplayStore::default();
        let active = imported
            .activate(&target_workspace, 1_750_001_100_002, &replay_store)
            .expect("activate package");
        let domain = SignatureDomain::new("workspace.temporary").expect("domain");
        let signature = active.sign_temporary(&domain, b"temporary request");
        active
            .header()
            .temporary_public_key()
            .verify(&domain, b"temporary request", &signature)
            .expect("temporary signature");

        let copied_import = service
            .import_once(&copied, &password, 1_750_001_100_003)
            .expect("import copied package");
        let Err(error) =
            copied_import.activate(&target_workspace, 1_750_001_100_004, &replay_store)
        else {
            panic!("copied activation must be rejected");
        };
        assert_eq!(error.kind(), TemporaryIdentityErrorKind::AlreadyConsumed);
    }

    #[test]
    fn exact_workspace_scope_is_enforced() {
        let root = TestRoot::new();
        let (identity, issuer) = issuer(&root);
        let package = root.0.join("temporary.ytid");
        let password = passphrase("target scoped password");
        let service = test_service();
        service
            .issue(TemporaryIdentityIssueRequest {
                target: &package,
                issuer: &issuer,
                identity: &identity,
                target_workspace: workspace(2),
                passphrase: &password,
                validity: TemporaryValidityWindow {
                    issued_at_unix_ms: 1_750_001_300_000,
                    expires_at_unix_ms: 1_750_001_400_000,
                },
            })
            .expect("issue package");
        let imported = service
            .import_once(&package, &password, 1_750_001_300_001)
            .expect("import package");

        let Err(error) = imported.activate(
            &workspace(3),
            1_750_001_300_002,
            &MemoryReplayStore::default(),
        ) else {
            panic!("other workspace must be rejected");
        };
        assert_eq!(error.kind(), TemporaryIdentityErrorKind::TargetMismatch);
    }

    #[test]
    fn expired_package_is_not_deleted_as_successful_import() {
        let root = TestRoot::new();
        let (identity, issuer) = issuer(&root);
        let package = root.0.join("temporary.ytid");
        let password = passphrase("expired package password");
        let service = test_service();
        service
            .issue(TemporaryIdentityIssueRequest {
                target: &package,
                issuer: &issuer,
                identity: &identity,
                target_workspace: workspace(4),
                passphrase: &password,
                validity: TemporaryValidityWindow {
                    issued_at_unix_ms: 1_750_001_500_000,
                    expires_at_unix_ms: 1_750_001_500_100,
                },
            })
            .expect("issue package");

        let Err(error) = service.import_once(&package, &password, 1_750_001_500_100) else {
            panic!("expired package must fail");
        };
        assert_eq!(error.kind(), TemporaryIdentityErrorKind::Expired);
        assert!(package.exists());
        assert_eq!(
            service
                .inspect_path(&package, 1_750_001_500_100)
                .expect("expired package remains inspectable")
                .validity_at(1_750_001_500_100),
            TemporaryValidityState::Expired
        );
    }

    #[test]
    fn wrong_password_and_tampered_ciphertext_are_indistinguishable() {
        let root = TestRoot::new();
        let (identity, issuer) = issuer(&root);
        let package = root.0.join("temporary.ytid");
        let password = passphrase("temporary package password");
        let service = test_service();
        service
            .issue(TemporaryIdentityIssueRequest {
                target: &package,
                issuer: &issuer,
                identity: &identity,
                target_workspace: workspace(5),
                passphrase: &password,
                validity: TemporaryValidityWindow {
                    issued_at_unix_ms: 1_750_001_600_000,
                    expires_at_unix_ms: 1_750_001_700_000,
                },
            })
            .expect("issue package");
        let bytes = fs::read(&package).expect("read package");
        let Err(wrong_password) = service.unlock_bytes(
            &bytes,
            &passphrase("wrong temporary password"),
            1_750_001_600_001,
        ) else {
            panic!("wrong password must fail");
        };
        let mut wire: SealedContainerWire = serde_json::from_slice(&bytes).expect("container");
        let mut ciphertext = decode(&wire.ciphertext).expect("ciphertext");
        ciphertext[0] ^= 1;
        wire.ciphertext = encode(&ciphertext);
        let tampered = serde_json::to_vec(&wire).expect("tampered package");
        let Err(tampered_error) = service.unlock_bytes(&tampered, &password, 1_750_001_600_001)
        else {
            panic!("tampered ciphertext must fail");
        };

        assert_eq!(
            wrong_password.kind(),
            TemporaryIdentityErrorKind::PackageAuthenticationFailed
        );
        assert_eq!(wrong_password.kind(), tampered_error.kind());
        assert!(package.exists());
    }
}
