use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

use crate::atomic_file::{
    AtomicFileErrorKind, commit_new_file_no_replace, validate_new_target, write_new_atomically,
};
use crate::encoding::{decode_array as decode_base64_array, encode, hex};
use crate::sealed_container::{SealedContainerErrorKind, parse_container, seal_container};
use crate::{
    AeadNonce, Ciphertext, CryptoErrorKind, ENCRYPTION_ALGORITHM_ID, IdentityCrypto,
    KDF_ALGORITHM_ID, KdfParameters, KdfSalt, PublicSigningKey, SIGNATURE_ALGORITHM_ID,
    SecretBytes, SecretInput, SignatureBytes, SignatureDomain, SigningKeyHandle,
};

const PACKAGE_MAGIC: &str = "YICHEN_IDENTITY_PACKAGE";
const CONTAINER_VERSION: u16 = 1;
const IDENTITY_VERSION: u16 = 2;
const PAYLOAD_VERSION: u16 = 2;
const AAD_PREFIX: &[u8] = b"yichen.identity.package.aad.v2\0";
const LOGIN_SECRET_PREFIX: &[u8] = b"yichen.identity.login.v1\0";
const PERSON_ID_PREFIX: &[u8] = b"yichen.person.v1\0";
const MAX_PACKAGE_BYTES: u64 = 1_048_576;
const MAX_HEADER_BYTES: usize = 65_536;
const MAX_DISPLAY_NAME_CHARS: usize = 128;
const MAX_ACCOUNT_NAME_CHARS: usize = 64;
const MAX_EXTENSIONS: usize = 32;
const MAX_EXTENSION_VALUE_BYTES: usize = 256;

pub struct FormalIdentityPackageService {
    crypto: IdentityCrypto,
    kdf_parameters: KdfParameters,
    #[cfg(test)]
    fail_provisioning_cleanup: bool,
    #[cfg(test)]
    fail_provisioning_write: bool,
    #[cfg(test)]
    inject_target_before_commit: bool,
}

impl FormalIdentityPackageService {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            crypto: IdentityCrypto::new(),
            kdf_parameters: KdfParameters::v1_default(),
            #[cfg(test)]
            fail_provisioning_cleanup: false,
            #[cfg(test)]
            fail_provisioning_write: false,
            #[cfg(test)]
            inject_target_before_commit: false,
        }
    }

    pub fn with_kdf_parameters(
        kdf_parameters: KdfParameters,
    ) -> Result<Self, IdentityPackageError> {
        kdf_parameters
            .validate()
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::InvalidMetadata))?;
        Ok(Self {
            crypto: IdentityCrypto::new(),
            kdf_parameters,
            #[cfg(test)]
            fail_provisioning_cleanup: false,
            #[cfg(test)]
            fail_provisioning_write: false,
            #[cfg(test)]
            inject_target_before_commit: false,
        })
    }

    pub fn create_at_path(
        &self,
        target: &Path,
        account_name: &str,
        display_name: &str,
        passphrase: &SecretInput,
        created_at_unix_ms: u64,
    ) -> Result<IdentityCreation, IdentityPackageError> {
        validate_new_target(target, "yid").map_err(map_atomic_file_error)?;
        validate_account_name(account_name)?;
        validate_display_name(display_name)?;
        if created_at_unix_ms == 0 {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::InvalidMetadata,
            ));
        }
        let package_bytes =
            self.create_package_bytes(account_name, display_name, passphrase, created_at_unix_ms)?;
        if u64::try_from(package_bytes.len()).unwrap_or(u64::MAX) > MAX_PACKAGE_BYTES {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::PackageTooLarge,
            ));
        }
        write_new_atomically(
            target,
            "yid",
            MAX_PACKAGE_BYTES,
            &package_bytes,
            &self.crypto,
        )
        .map_err(map_atomic_file_error)?;

        let unlocked = match self.unlock_path(target, account_name, passphrase) {
            Ok(unlocked) => unlocked,
            Err(error) => {
                self.remove_provisioning_file(target)?;
                return Err(error);
            }
        };
        let package_fingerprint = sha256(&package_bytes);
        Ok(IdentityCreation {
            unlocked,
            package_fingerprint,
            backup_state: BackupConfirmationState::Required,
        })
    }

    pub fn inspect_path(&self, path: &Path) -> Result<FormalIdentityHeader, IdentityPackageError> {
        let bytes = read_package(path)?;
        parse_package(&bytes).map(|parsed| parsed.header)
    }

    pub fn unlock_path(
        &self,
        path: &Path,
        account_name: &str,
        passphrase: &SecretInput,
    ) -> Result<UnlockedFormalIdentity, IdentityPackageError> {
        let bytes = read_package(path)?;
        self.unlock_bytes(&bytes, account_name, passphrase)
    }

    /// Reads the exact encrypted package that was previously authenticated.
    pub fn read_verified_copy(
        &self,
        source: &Path,
        expected_fingerprint: &[u8; 32],
    ) -> Result<Vec<u8>, IdentityPackageError> {
        let bytes = read_package(source)?;
        if &sha256(&bytes) != expected_fingerprint {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::IdentityMismatch,
            ));
        }
        Ok(bytes)
    }

    pub fn install_created_path(
        &self,
        source: &Path,
        target: &Path,
    ) -> Result<ProvisionedFormalIdentityPackage, IdentityPackageError> {
        validate_new_target(target, "yid").map_err(map_atomic_file_error)?;
        if !source.is_file() {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::InvalidPath,
            ));
        }
        commit_new_file_no_replace(source, target).map_err(map_atomic_file_error)?;
        Ok(ProvisionedFormalIdentityPackage::created(
            target.to_path_buf(),
        ))
    }

    pub fn install_imported_path(
        &self,
        source: &Path,
        target: &Path,
        account_name: &str,
        passphrase: &SecretInput,
        expected_identity: &PersonIdentity,
    ) -> Result<ProvisionedFormalIdentityPackage, IdentityPackageError> {
        self.install_imported_path_with_fingerprint(
            source,
            target,
            account_name,
            passphrase,
            expected_identity,
        )
        .map(|(package, _)| package)
    }

    /// The fingerprint describes the installed bytes, including when the fixed
    /// target was reused instead of copying the import source.
    pub fn install_imported_path_with_fingerprint(
        &self,
        source: &Path,
        target: &Path,
        account_name: &str,
        passphrase: &SecretInput,
        expected_identity: &PersonIdentity,
    ) -> Result<(ProvisionedFormalIdentityPackage, [u8; 32]), IdentityPackageError> {
        if target.exists() {
            let installed = self.unlock_path(target, account_name, passphrase)?;
            if !same_auth_identity(installed.identity(), expected_identity) {
                return Err(IdentityPackageError::new(
                    IdentityPackageErrorKind::IdentityMismatch,
                ));
            }
            return Ok((
                ProvisionedFormalIdentityPackage::reused(target.to_path_buf()),
                installed.package_fingerprint,
            ));
        }
        validate_new_target(target, "yid").map_err(map_atomic_file_error)?;
        let source = source
            .canonicalize()
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::InvalidPath))?;
        if !source.is_file() {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::InvalidPath,
            ));
        }
        let random = self
            .crypto
            .random_identifier::<16>()
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::CryptoUnavailable))?;
        let temporary = target.with_file_name(format!(".formal-{}.importing.yid", hex(&random)));
        let source_file = File::open(&source)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::IoFailure))?;
        let mut package_bytes = Vec::new();
        source_file
            .take(MAX_PACKAGE_BYTES + 1)
            .read_to_end(&mut package_bytes)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::IoFailure))?;
        if u64::try_from(package_bytes.len()).unwrap_or(u64::MAX) > MAX_PACKAGE_BYTES {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::PackageTooLarge,
            ));
        }
        let copied = self.unlock_bytes(&package_bytes, account_name, passphrase)?;
        if !same_auth_identity(copied.identity(), expected_identity) {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::IdentityMismatch,
            ));
        }
        let mut temporary_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::IoFailure))?;
        #[cfg(test)]
        if self.fail_provisioning_write {
            drop(temporary_file);
            self.remove_provisioning_file(&temporary)?;
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::IoFailure,
            ));
        }
        if temporary_file.write_all(&package_bytes).is_err() || temporary_file.sync_all().is_err() {
            drop(temporary_file);
            self.remove_provisioning_file(&temporary)?;
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::IoFailure,
            ));
        }
        drop(temporary_file);
        #[cfg(test)]
        if self.inject_target_before_commit {
            fs::write(target, b"competing-target").expect("inject competing target");
        }
        if let Err(error) = commit_new_file_no_replace(&temporary, target) {
            self.remove_provisioning_file(&temporary)?;
            return Err(map_atomic_file_error(error));
        }
        Ok((
            ProvisionedFormalIdentityPackage::created(target.to_path_buf()),
            copied.package_fingerprint,
        ))
    }

    fn remove_provisioning_file(&self, path: &Path) -> Result<(), IdentityPackageError> {
        #[cfg(test)]
        if self.fail_provisioning_cleanup {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::RollbackFailed,
            ));
        }
        remove_provisioning_file(path)
    }

    pub fn unlock_bytes(
        &self,
        bytes: &[u8],
        account_name: &str,
        passphrase: &SecretInput,
    ) -> Result<UnlockedFormalIdentity, IdentityPackageError> {
        validate_account_name(account_name)?;
        let parsed = parse_package(bytes)?;
        if parsed.header.account_name != account_name {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::PackageAuthenticationFailed,
            ));
        }
        let login_secret = account_bound_secret(account_name, passphrase)?;
        let key = self
            .crypto
            .derive_encryption_key(
                &login_secret,
                &parsed.header.kdf_salt,
                parsed.header.kdf_parameters,
            )
            .map_err(|_| {
                IdentityPackageError::new(IdentityPackageErrorKind::PackageAuthenticationFailed)
            })?;
        let associated_data = associated_data(&parsed.header_bytes);
        let plaintext = self
            .crypto
            .decrypt(
                &key,
                &parsed.header.nonce,
                &associated_data,
                &parsed.ciphertext,
            )
            .map_err(|error| match error.kind() {
                CryptoErrorKind::AuthenticationFailed => {
                    IdentityPackageError::new(IdentityPackageErrorKind::PackageAuthenticationFailed)
                }
                _ => IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage),
            })?;
        let payload: PrivatePayload = serde_json::from_slice(plaintext.expose())
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
        if payload.payload_version != PAYLOAD_VERSION {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::UnsupportedVersion,
            ));
        }
        validate_display_name(&payload.display_name)?;
        validate_extensions(&payload.extensions)?;
        let signing_secret = SecretBytes::from_bytes(payload.root_signing_key.clone())
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
        let signing_key = SigningKeyHandle::from_secret_bytes(signing_secret)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
        if signing_key.public_key() != parsed.header.identity_public_key
            || derive_person_id(&signing_key.public_key()) != parsed.header.person_id
        {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::IdentityMismatch,
            ));
        }

        Ok(UnlockedFormalIdentity {
            identity: PersonIdentity {
                person_id: parsed.header.person_id,
                identity_public_key: parsed.header.identity_public_key,
                account_name: parsed.header.account_name,
                display_name: payload.display_name.clone(),
                identity_version: parsed.header.identity_version,
                created_at_unix_ms: parsed.header.created_at_unix_ms,
            },
            signing_key,
            package_fingerprint: sha256(bytes),
        })
    }

    fn create_package_bytes(
        &self,
        account_name: &str,
        display_name: &str,
        passphrase: &SecretInput,
        created_at_unix_ms: u64,
    ) -> Result<Vec<u8>, IdentityPackageError> {
        let signing_key = self
            .crypto
            .generate_signing_key()
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::CryptoUnavailable))?;
        let identity_public_key = signing_key.public_key();
        let person_id = derive_person_id(&identity_public_key);
        let kdf_salt = self
            .crypto
            .generate_kdf_salt()
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::CryptoUnavailable))?;
        let nonce = self
            .crypto
            .generate_nonce()
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::CryptoUnavailable))?;
        let header_wire = FormalIdentityHeaderWire {
            credential_type: "formal".to_owned(),
            identity_version: IDENTITY_VERSION,
            account_name: account_name.to_owned(),
            person_id: person_id.as_str().to_owned(),
            identity_public_key: encode(identity_public_key.as_bytes()),
            created_at_unix_ms,
            signature_algorithm: SIGNATURE_ALGORITHM_ID.to_owned(),
            kdf_algorithm: KDF_ALGORITHM_ID.to_owned(),
            kdf_memory_kib: self.kdf_parameters.memory_kib,
            kdf_iterations: self.kdf_parameters.iterations,
            kdf_parallelism: self.kdf_parameters.parallelism,
            kdf_salt: encode(kdf_salt.as_bytes()),
            encryption_algorithm: ENCRYPTION_ALGORITHM_ID.to_owned(),
            nonce: encode(nonce.as_bytes()),
            aad_version: 1,
            payload_version: PAYLOAD_VERSION,
            extensions: BTreeMap::new(),
        };
        let header_bytes = serde_json::to_vec(&header_wire)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
        let mut payload = PrivatePayload {
            payload_version: PAYLOAD_VERSION,
            root_signing_key: signing_key.export_secret().expose().to_vec(),
            display_name: display_name.to_owned(),
            extensions: BTreeMap::new(),
        };
        let plaintext_bytes = serde_json::to_vec(&payload)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
        payload.root_signing_key.zeroize();
        let plaintext = SecretBytes::from_bytes(plaintext_bytes)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
        let login_secret = account_bound_secret(account_name, passphrase)?;
        let key = self
            .crypto
            .derive_encryption_key(&login_secret, &kdf_salt, self.kdf_parameters)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::CryptoUnavailable))?;
        let ciphertext = self
            .crypto
            .encrypt(&key, &nonce, &associated_data(&header_bytes), &plaintext)
            .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::CryptoUnavailable))?;
        seal_container(PACKAGE_MAGIC, CONTAINER_VERSION, &header_bytes, &ciphertext)
            .map_err(map_sealed_container_error)
    }
}

fn same_auth_identity(left: &PersonIdentity, right: &PersonIdentity) -> bool {
    left.person_id == right.person_id
        && left.identity_public_key == right.identity_public_key
        && left.account_name == right.account_name
        && left.display_name == right.display_name
        && left.identity_version == right.identity_version
        && left.created_at_unix_ms == right.created_at_unix_ms
}

fn remove_provisioning_file(path: &Path) -> Result<(), IdentityPackageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(IdentityPackageError::new(
            IdentityPackageErrorKind::RollbackFailed,
        )),
    }
}

pub struct ProvisionedFormalIdentityPackage {
    path: PathBuf,
    created: bool,
}

impl ProvisionedFormalIdentityPackage {
    fn created(path: PathBuf) -> Self {
        Self {
            path,
            created: true,
        }
    }

    fn reused(path: PathBuf) -> Self {
        Self {
            path,
            created: false,
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub const fn was_created(&self) -> bool {
        self.created
    }

    pub fn rollback(mut self) -> Result<(), IdentityPackageError> {
        if self.created {
            match fs::remove_file(&self.path) {
                Ok(()) => self.created = false,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.created = false;
                }
                Err(_) => {
                    return Err(IdentityPackageError::new(
                        IdentityPackageErrorKind::RollbackFailed,
                    ));
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn commit(mut self) -> PathBuf {
        self.created = false;
        self.path.clone()
    }
}

impl Drop for ProvisionedFormalIdentityPackage {
    fn drop(&mut self) {
        if self.created {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Default for FormalIdentityPackageService {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupConfirmationState {
    Required,
    Confirmed,
}

pub struct IdentityCreation {
    unlocked: UnlockedFormalIdentity,
    package_fingerprint: [u8; 32],
    backup_state: BackupConfirmationState,
}

impl IdentityCreation {
    #[must_use]
    pub fn identity(&self) -> &PersonIdentity {
        self.unlocked.identity()
    }

    #[must_use]
    pub const fn package_fingerprint(&self) -> &[u8; 32] {
        &self.package_fingerprint
    }

    #[must_use]
    pub const fn backup_state(&self) -> BackupConfirmationState {
        self.backup_state
    }

    pub fn confirm_backup(&mut self) {
        self.backup_state = BackupConfirmationState::Confirmed;
    }

    pub fn into_unlocked(self) -> Result<UnlockedFormalIdentity, IdentityPackageError> {
        if self.backup_state != BackupConfirmationState::Confirmed {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::BackupConfirmationRequired,
            ));
        }
        Ok(self.unlocked)
    }
}

pub struct UnlockedFormalIdentity {
    identity: PersonIdentity,
    signing_key: SigningKeyHandle,
    package_fingerprint: [u8; 32],
}

impl UnlockedFormalIdentity {
    #[must_use]
    pub const fn identity(&self) -> &PersonIdentity {
        &self.identity
    }

    #[must_use]
    pub const fn package_fingerprint(&self) -> &[u8; 32] {
        &self.package_fingerprint
    }

    #[must_use]
    pub fn sign_root(&self, domain: &SignatureDomain, message: &[u8]) -> SignatureBytes {
        self.signing_key.sign(domain, message)
    }

    /// Opens a bounded native stream without exporting the root seed or a package key.
    pub fn begin_migration_export(
        &self,
        plaintext_bytes: u64,
        budget: crate::MigrationResourceBudget,
    ) -> Result<crate::IdentityMigrationEncryptor, crate::MigrationCryptoError> {
        crate::migration::begin_export(&self.identity, &self.signing_key, plaintext_bytes, budget)
    }

    /// Decrypted chunks remain isolated until outer framing and physical EOF are verified.
    pub fn open_migration_import(
        &self,
        header_bytes: &[u8],
        budget: crate::MigrationResourceBudget,
    ) -> Result<crate::IdentityMigrationDecryptor, crate::MigrationCryptoError> {
        crate::migration::open_import(&self.identity, &self.signing_key, header_bytes, budget)
    }
}

#[derive(Clone)]
pub struct PersonIdentity {
    person_id: PersonId,
    identity_public_key: PublicSigningKey,
    account_name: String,
    display_name: String,
    identity_version: u16,
    created_at_unix_ms: u64,
}

impl PersonIdentity {
    #[must_use]
    pub const fn person_id(&self) -> &PersonId {
        &self.person_id
    }

    #[must_use]
    pub const fn identity_public_key(&self) -> &PublicSigningKey {
        &self.identity_public_key
    }

    #[must_use]
    pub fn account_name(&self) -> &str {
        &self.account_name
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    #[must_use]
    pub const fn identity_version(&self) -> u16 {
        self.identity_version
    }

    #[must_use]
    pub const fn created_at_unix_ms(&self) -> u64 {
        self.created_at_unix_ms
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PersonId(String);

impl PersonId {
    #[must_use]
    pub fn from_public_key(public_key: &PublicSigningKey) -> Self {
        derive_person_id(public_key)
    }

    pub fn parse(value: impl Into<String>) -> Result<Self, IdentityPackageError> {
        let value = value.into();
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(IdentityPackageError::new(
                IdentityPackageErrorKind::MalformedPackage,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub struct FormalIdentityHeader {
    person_id: PersonId,
    identity_public_key: PublicSigningKey,
    account_name: String,
    identity_version: u16,
    created_at_unix_ms: u64,
    kdf_parameters: KdfParameters,
    kdf_salt: KdfSalt,
    nonce: AeadNonce,
    extensions: BTreeMap<String, String>,
}

impl FormalIdentityHeader {
    #[must_use]
    pub const fn person_id(&self) -> &PersonId {
        &self.person_id
    }

    #[must_use]
    pub const fn identity_public_key(&self) -> &PublicSigningKey {
        &self.identity_public_key
    }

    #[must_use]
    pub fn account_name(&self) -> &str {
        &self.account_name
    }

    #[must_use]
    pub const fn identity_version(&self) -> u16 {
        self.identity_version
    }

    #[must_use]
    pub const fn created_at_unix_ms(&self) -> u64 {
        self.created_at_unix_ms
    }

    #[must_use]
    pub const fn kdf_parameters(&self) -> KdfParameters {
        self.kdf_parameters
    }

    #[must_use]
    pub fn extensions(&self) -> &BTreeMap<String, String> {
        &self.extensions
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityPackageErrorKind {
    InvalidPath,
    TargetExists,
    IoFailure,
    PackageTooLarge,
    MalformedPackage,
    UnsupportedVersion,
    UnsupportedAlgorithm,
    InvalidMetadata,
    PackageAuthenticationFailed,
    IdentityMismatch,
    CryptoUnavailable,
    BackupConfirmationRequired,
    RollbackFailed,
}

pub struct IdentityPackageError {
    kind: IdentityPackageErrorKind,
}

impl IdentityPackageError {
    const fn new(kind: IdentityPackageErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> IdentityPackageErrorKind {
        self.kind
    }
}

impl fmt::Debug for IdentityPackageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IdentityPackageError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for IdentityPackageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "identity package operation failed: {:?}",
            self.kind
        )
    }
}

impl Error for IdentityPackageError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalIdentityHeaderWire {
    credential_type: String,
    identity_version: u16,
    account_name: String,
    person_id: String,
    identity_public_key: String,
    created_at_unix_ms: u64,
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
    extensions: BTreeMap<String, String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PrivatePayload {
    payload_version: u16,
    root_signing_key: Vec<u8>,
    display_name: String,
    extensions: BTreeMap<String, String>,
}

impl Drop for PrivatePayload {
    fn drop(&mut self) {
        self.root_signing_key.zeroize();
    }
}

struct ParsedPackage {
    header: FormalIdentityHeader,
    header_bytes: Vec<u8>,
    ciphertext: Ciphertext,
}

fn parse_package(bytes: &[u8]) -> Result<ParsedPackage, IdentityPackageError> {
    let envelope = parse_container(bytes, MAX_PACKAGE_BYTES).map_err(map_sealed_container_error)?;
    if envelope.magic != PACKAGE_MAGIC {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::MalformedPackage,
        ));
    }
    if envelope.version != CONTAINER_VERSION {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::UnsupportedVersion,
        ));
    }
    let header_bytes = envelope.header_bytes;
    if header_bytes.is_empty() || header_bytes.len() > MAX_HEADER_BYTES {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::MalformedPackage,
        ));
    }
    let wire: FormalIdentityHeaderWire = serde_json::from_slice(&header_bytes)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
    let canonical = serde_json::to_vec(&wire)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
    if canonical != header_bytes {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::MalformedPackage,
        ));
    }
    let header = validate_header(wire)?;
    Ok(ParsedPackage {
        header,
        header_bytes,
        ciphertext: envelope.ciphertext,
    })
}

fn validate_header(
    wire: FormalIdentityHeaderWire,
) -> Result<FormalIdentityHeader, IdentityPackageError> {
    if wire.credential_type != "formal"
        || wire.identity_version != IDENTITY_VERSION
        || wire.payload_version != PAYLOAD_VERSION
        || wire.aad_version != 1
        || wire.created_at_unix_ms == 0
    {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::UnsupportedVersion,
        ));
    }
    validate_account_name(&wire.account_name)?;
    if wire.signature_algorithm != SIGNATURE_ALGORITHM_ID
        || wire.kdf_algorithm != KDF_ALGORITHM_ID
        || wire.encryption_algorithm != ENCRYPTION_ALGORITHM_ID
    {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::UnsupportedAlgorithm,
        ));
    }
    validate_extensions(&wire.extensions)?;
    let public_key = PublicSigningKey::from_bytes(decode_array(&wire.identity_public_key)?)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))?;
    let person_id = PersonId::parse(wire.person_id)?;
    if person_id != derive_person_id(&public_key) {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::IdentityMismatch,
        ));
    }
    let kdf_parameters = KdfParameters {
        memory_kib: wire.kdf_memory_kib,
        iterations: wire.kdf_iterations,
        parallelism: wire.kdf_parallelism,
    };
    kdf_parameters
        .validate()
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::InvalidMetadata))?;
    Ok(FormalIdentityHeader {
        person_id,
        identity_public_key: public_key,
        account_name: wire.account_name,
        identity_version: wire.identity_version,
        created_at_unix_ms: wire.created_at_unix_ms,
        kdf_parameters,
        kdf_salt: KdfSalt::from_bytes(decode_array(&wire.kdf_salt)?),
        nonce: AeadNonce::from_bytes(decode_array(&wire.nonce)?),
        extensions: wire.extensions,
    })
}

fn validate_account_name(account_name: &str) -> Result<(), IdentityPackageError> {
    let count = account_name.chars().count();
    if account_name.trim() != account_name
        || account_name.is_empty()
        || count > MAX_ACCOUNT_NAME_CHARS
        || account_name.chars().any(char::is_control)
    {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::InvalidMetadata,
        ));
    }
    Ok(())
}

fn validate_display_name(display_name: &str) -> Result<(), IdentityPackageError> {
    let count = display_name.chars().count();
    if display_name.trim().is_empty()
        || count > MAX_DISPLAY_NAME_CHARS
        || display_name.chars().any(char::is_control)
    {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::InvalidMetadata,
        ));
    }
    Ok(())
}

fn account_bound_secret(
    account_name: &str,
    passphrase: &SecretInput,
) -> Result<SecretInput, IdentityPackageError> {
    let account_bytes = account_name.as_bytes();
    let account_length = u32::try_from(account_bytes.len())
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::InvalidMetadata))?;
    let mut value = Vec::with_capacity(
        LOGIN_SECRET_PREFIX.len()
            + std::mem::size_of::<u32>()
            + account_bytes.len()
            + passphrase.expose().len(),
    );
    value.extend_from_slice(LOGIN_SECRET_PREFIX);
    value.extend_from_slice(&account_length.to_le_bytes());
    value.extend_from_slice(account_bytes);
    value.extend_from_slice(passphrase.expose());
    SecretInput::from_bytes(value)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::InvalidMetadata))
}

fn validate_extensions(extensions: &BTreeMap<String, String>) -> Result<(), IdentityPackageError> {
    if extensions.len() > MAX_EXTENSIONS
        || extensions.iter().any(|(key, value)| {
            key.len() < 3
                || key.len() > 96
                || !key.is_ascii()
                || !key.contains('.')
                || key.starts_with('.')
                || key.ends_with('.')
                || key.split('.').any(str::is_empty)
                || key.bytes().any(|byte| {
                    !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
                })
                || value.len() > MAX_EXTENSION_VALUE_BYTES
        })
    {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::InvalidMetadata,
        ));
    }
    Ok(())
}

fn read_package(path: &Path) -> Result<Vec<u8>, IdentityPackageError> {
    if !path.is_absolute() {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::InvalidPath,
        ));
    }
    let file = File::open(path)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::IoFailure))?;
    let metadata = file
        .metadata()
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::IoFailure))?;
    if !metadata.is_file() {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::InvalidPath,
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_PACKAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::IoFailure))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PACKAGE_BYTES {
        return Err(IdentityPackageError::new(
            IdentityPackageErrorKind::PackageTooLarge,
        ));
    }
    Ok(bytes)
}

fn derive_person_id(public_key: &PublicSigningKey) -> PersonId {
    let mut hasher = Sha256::new();
    hasher.update(PERSON_ID_PREFIX);
    hasher.update(public_key.as_bytes());
    PersonId(hex(&hasher.finalize()))
}

fn associated_data(header_bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(AAD_PREFIX.len() + header_bytes.len());
    output.extend_from_slice(AAD_PREFIX);
    output.extend_from_slice(header_bytes);
    output
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn decode_array<const N: usize>(value: &str) -> Result<[u8; N], IdentityPackageError> {
    decode_base64_array(value)
        .map_err(|_| IdentityPackageError::new(IdentityPackageErrorKind::MalformedPackage))
}

fn map_atomic_file_error(error: AtomicFileErrorKind) -> IdentityPackageError {
    let kind = match error {
        AtomicFileErrorKind::InvalidPath => IdentityPackageErrorKind::InvalidPath,
        AtomicFileErrorKind::TargetExists => IdentityPackageErrorKind::TargetExists,
        AtomicFileErrorKind::TooLarge => IdentityPackageErrorKind::PackageTooLarge,
        AtomicFileErrorKind::IoFailure => IdentityPackageErrorKind::IoFailure,
        AtomicFileErrorKind::RandomUnavailable => IdentityPackageErrorKind::CryptoUnavailable,
        AtomicFileErrorKind::RollbackFailed => IdentityPackageErrorKind::RollbackFailed,
    };
    IdentityPackageError::new(kind)
}

fn map_sealed_container_error(error: SealedContainerErrorKind) -> IdentityPackageError {
    let kind = match error {
        SealedContainerErrorKind::TooLarge => IdentityPackageErrorKind::PackageTooLarge,
        SealedContainerErrorKind::Empty | SealedContainerErrorKind::Malformed => {
            IdentityPackageErrorKind::MalformedPackage
        }
    };
    IdentityPackageError::new(kind)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::encoding::decode as decode_base64;
    use crate::sealed_container::SealedContainerWire;

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn package_file_diagnostics_only_expose_fixed_stages_and_preserve_error_kinds() {
        use crate::atomic_file::{AtomicFileFailureStage as Stage, failure_diagnostic};
        let stages = [
            (Stage::RandomIdentifier, "random_identifier"),
            (Stage::TemporaryOpen, "temporary_open"),
            (Stage::WriteAndSync, "write_and_sync"),
            (Stage::CommitLink, "commit_link"),
            (Stage::RemoveCommittedTemporary, "remove_committed_temporary"),
            (Stage::RemoveRollbackTarget, "remove_rollback_target"),
            (Stage::CleanupTemporary, "cleanup_temporary"),
        ];
        for (stage, expected) in stages {
            assert_eq!(failure_diagnostic(stage, AtomicFileErrorKind::IoFailure, Some(5)),
                format!("YICHEN-IDENTITY-FILE-FAILED stage={expected} kind=IoFailure os_code=5"));
            assert_eq!(failure_diagnostic(stage, AtomicFileErrorKind::IoFailure, None),
                format!("YICHEN-IDENTITY-FILE-FAILED stage={expected} kind=IoFailure os_code=none"));
        }
        for (atomic, package) in [
            (AtomicFileErrorKind::InvalidPath, IdentityPackageErrorKind::InvalidPath),
            (AtomicFileErrorKind::TargetExists, IdentityPackageErrorKind::TargetExists),
            (AtomicFileErrorKind::TooLarge, IdentityPackageErrorKind::PackageTooLarge),
            (AtomicFileErrorKind::IoFailure, IdentityPackageErrorKind::IoFailure),
            (AtomicFileErrorKind::RandomUnavailable, IdentityPackageErrorKind::CryptoUnavailable),
            (AtomicFileErrorKind::RollbackFailed, IdentityPackageErrorKind::RollbackFailed),
        ] {
            assert_eq!(map_atomic_file_error(atomic).kind(), package);
        }
    }

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-identity-package-{}-{}",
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

    fn service() -> FormalIdentityPackageService {
        FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("test service")
    }

    fn passphrase(value: &str) -> SecretInput {
        SecretInput::from_utf8(value.to_owned()).expect("passphrase")
    }

    #[test]
    fn fixed_root_fixture_round_trips_with_explicit_byte_encoding() {
        let crypto = IdentityCrypto::new();
        let seed = (0_u8..32).collect::<Vec<_>>();
        let signing = SigningKeyHandle::from_secret_bytes(
            SecretBytes::from_bytes(seed.clone()).expect("synthetic seed"),
        )
        .expect("synthetic signing key");
        let public = signing.public_key();
        let password = passphrase("portable fixture password");
        let salt = KdfSalt::from_bytes([0x42; 16]);
        let nonce = AeadNonce::from_bytes([0x24; 24]);
        let parameters = KdfParameters::testing();
        let header = FormalIdentityHeaderWire {
            credential_type: "formal".to_owned(),
            identity_version: IDENTITY_VERSION,
            account_name: "fixture-account".to_owned(),
            person_id: derive_person_id(&public).as_str().to_owned(),
            identity_public_key: encode(public.as_bytes()),
            created_at_unix_ms: 0x0102_0304_0506_0708,
            signature_algorithm: SIGNATURE_ALGORITHM_ID.to_owned(),
            kdf_algorithm: KDF_ALGORITHM_ID.to_owned(),
            kdf_memory_kib: parameters.memory_kib,
            kdf_iterations: parameters.iterations,
            kdf_parallelism: parameters.parallelism,
            kdf_salt: encode(salt.as_bytes()),
            encryption_algorithm: ENCRYPTION_ALGORITHM_ID.to_owned(),
            nonce: encode(nonce.as_bytes()),
            aad_version: 1,
            payload_version: PAYLOAD_VERSION,
            extensions: BTreeMap::new(),
        };
        let header_bytes = serde_json::to_vec(&header).expect("canonical header");
        assert!(String::from_utf8_lossy(&header_bytes).contains("72623859790382856"));
        let login = account_bound_secret("fixture-account", &password).expect("bound login");
        assert_eq!(
            login.expose(),
            b"yichen.identity.login.v1\0\x0f\0\0\0fixture-accountportable fixture password",
        );
        let plaintext = SecretBytes::from_bytes(
            serde_json::to_vec(&PrivatePayload {
                payload_version: PAYLOAD_VERSION,
                root_signing_key: seed,
                display_name: "Fixture Person".to_owned(),
                extensions: BTreeMap::new(),
            })
            .expect("payload"),
        )
        .expect("secret payload");
        let key = crypto
            .derive_encryption_key(&login, &salt, parameters)
            .expect("key");
        let ciphertext = crypto
            .encrypt(&key, &nonce, &associated_data(&header_bytes), &plaintext)
            .expect("ciphertext");
        let bytes = seal_container(PACKAGE_MAGIC, CONTAINER_VERSION, &header_bytes, &ciphertext)
            .expect("portable bytes");
        let parsed = parse_package(&bytes).expect("fixed fixture parse");
        assert_eq!(parsed.header.kdf_salt.as_bytes(), &[0x42; 16]);
        assert_eq!(parsed.header.nonce.as_bytes(), &[0x24; 24]);
        let unlocked = service()
            .unlock_bytes(&bytes, "fixture-account", &password)
            .expect("fixed fixture unlock");
        assert!(unlocked.identity().identity_public_key() == &public);
        let domain = SignatureDomain::new("identity.portable.fixture").expect("domain");
        assert_eq!(
            unlocked
                .sign_root(&domain, b"same root on every device")
                .as_bytes(),
            signing
                .sign(&domain, b"same root on every device")
                .as_bytes(),
        );
    }

    #[test]
    fn creates_reloads_and_confirms_a_formal_identity_package() {
        let root = TestRoot::new();
        let target = root.0.join("identity.yid");
        let password = passphrase("a long personal password");
        let mut creation = service()
            .create_at_path(
                &target,
                "test-account",
                "Test Person",
                &password,
                1_750_000_000_000,
            )
            .expect("create identity");
        let original_person_id = creation.identity().person_id().as_str().to_owned();

        assert_eq!(creation.backup_state(), BackupConfirmationState::Required);
        assert_ne!(creation.package_fingerprint(), &[0_u8; 32]);
        creation.confirm_backup();
        assert_eq!(creation.backup_state(), BackupConfirmationState::Confirmed);
        let unlocked_after_confirmation = creation
            .into_unlocked()
            .expect("confirmed creation can release root capability");
        let domain = SignatureDomain::new("identity.package").expect("domain");
        let signature = unlocked_after_confirmation.sign_root(&domain, b"verification");
        unlocked_after_confirmation
            .identity()
            .identity_public_key()
            .verify(&domain, b"verification", &signature)
            .expect("unlocked root key matches public identity");
        let unlocked = service()
            .unlock_path(&target, "test-account", &password)
            .expect("unlock identity");

        assert_eq!(unlocked.identity().person_id().as_str(), original_person_id);
        assert_eq!(unlocked.identity().account_name(), "test-account");
        assert_eq!(unlocked.identity().display_name(), "Test Person");
        assert!(
            !String::from_utf8_lossy(&fs::read(target).expect("read package"))
                .contains("Test Person")
        );
        assert_eq!(fs::read_dir(&root.0).expect("read root").count(), 1);
    }

    #[test]
    fn backup_confirmation_gates_new_root_capability() {
        let root = TestRoot::new();
        let target = root.0.join("identity.yid");
        let creation = service()
            .create_at_path(
                &target,
                "person-account",
                "Person",
                &passphrase("backup gate password"),
                1_750_000_000_005,
            )
            .expect("create identity");

        let Err(error) = creation.into_unlocked() else {
            panic!("backup confirmation must gate root signing access");
        };
        assert_eq!(
            error.kind(),
            IdentityPackageErrorKind::BackupConfirmationRequired
        );
    }

    #[test]
    fn copied_package_preserves_person_but_not_path_identity() {
        let root = TestRoot::new();
        let source = root.0.join("source.yid");
        let copied = root.0.join("copied.yid");
        let password = passphrase("copy verification password");
        let creation = service()
            .create_at_path(
                &source,
                "portable-account",
                "Portable Person",
                &password,
                1_750_000_000_001,
            )
            .expect("create identity");
        fs::copy(&source, &copied).expect("copy package");

        let copied_identity = service()
            .unlock_path(&copied, "portable-account", &password)
            .expect("unlock copy");
        assert!(creation.identity().person_id() == copied_identity.identity().person_id());
    }

    #[test]
    fn wrong_password_and_tampered_ciphertext_share_one_error() {
        let root = TestRoot::new();
        let target = root.0.join("identity.yid");
        let password = passphrase("correct identity password");
        service()
            .create_at_path(
                &target,
                "person-account",
                "Person",
                &password,
                1_750_000_000_002,
            )
            .expect("create identity");
        let bytes = fs::read(&target).expect("read package");
        let Err(wrong_error) = service().unlock_bytes(
            &bytes,
            "person-account",
            &passphrase("wrong identity password"),
        ) else {
            panic!("wrong password must fail");
        };

        let mut envelope: SealedContainerWire =
            serde_json::from_slice(&bytes).expect("parse envelope");
        let mut ciphertext = decode_base64(&envelope.ciphertext).expect("decode ciphertext");
        ciphertext[0] ^= 1;
        envelope.ciphertext = encode(&ciphertext);
        let tampered = serde_json::to_vec(&envelope).expect("serialize envelope");
        let Err(tampered_error) = service().unlock_bytes(&tampered, "person-account", &password)
        else {
            panic!("tampered package must fail");
        };

        let mut envelope: SealedContainerWire =
            serde_json::from_slice(&bytes).expect("parse envelope");
        let header_bytes = decode_base64(&envelope.header).expect("decode header");
        let mut header: FormalIdentityHeaderWire =
            serde_json::from_slice(&header_bytes).expect("parse header");
        header.created_at_unix_ms += 1;
        envelope.header = encode(&serde_json::to_vec(&header).expect("serialize changed header"));
        let tampered_header = serde_json::to_vec(&envelope).expect("serialize envelope");
        let Err(tampered_header_error) =
            service().unlock_bytes(&tampered_header, "person-account", &password)
        else {
            panic!("tampered public header must fail");
        };

        assert_eq!(
            wrong_error.kind(),
            IdentityPackageErrorKind::PackageAuthenticationFailed
        );
        assert_eq!(wrong_error.kind(), tampered_error.kind());
        assert_eq!(wrong_error.kind(), tampered_header_error.kind());
    }

    #[test]
    fn existing_target_is_never_overwritten() {
        let root = TestRoot::new();
        let target = root.0.join("identity.yid");
        fs::write(&target, b"existing user file").expect("existing file");

        let Err(error) = service().create_at_path(
            &target,
            "person-account",
            "Person",
            &passphrase("non-overwrite password"),
            1_750_000_000_003,
        ) else {
            panic!("existing file must block creation");
        };

        assert_eq!(error.kind(), IdentityPackageErrorKind::TargetExists);
        assert_eq!(
            fs::read(target).expect("read existing"),
            b"existing user file"
        );
    }

    #[test]
    fn package_header_is_inspectable_without_private_metadata() {
        let root = TestRoot::new();
        let target = root.0.join("identity.yid");
        let password = passphrase("header inspection password");
        let creation = service()
            .create_at_path(
                &target,
                "private-account",
                "Private Display Name",
                &password,
                1_750_000_000_004,
            )
            .expect("create identity");

        let header = service().inspect_path(&target).expect("inspect header");
        assert!(header.person_id() == creation.identity().person_id());
        assert_eq!(header.account_name(), "private-account");
        assert_eq!(header.identity_version(), 2);
        assert_eq!(header.created_at_unix_ms(), 1_750_000_000_004);
        assert!(header.extensions().is_empty());
    }

    #[test]
    fn created_package_receipt_removes_only_the_installed_target() {
        let root = TestRoot::new();
        let pending = root.0.join("pending.yid");
        let target = root.0.join("formal.yid");
        let password = passphrase("created receipt password");
        service()
            .create_at_path(
                &pending,
                "receipt-account",
                "Receipt Person",
                &password,
                1_750_000_000_006,
            )
            .expect("pending package");
        let provisioned = service()
            .install_created_path(&pending, &target)
            .expect("install created package");
        assert!(provisioned.was_created());
        assert!(!pending.exists());
        assert!(target.is_file());

        provisioned.rollback().expect("rollback package");
        assert!(!target.exists());
    }

    #[test]
    fn imported_package_receipt_preserves_source_and_reused_target() {
        let root = TestRoot::new();
        let source = root.0.join("portable.yid");
        let target = root.0.join("formal.yid");
        let password = passphrase("imported receipt password");
        let creation = service()
            .create_at_path(
                &source,
                "portable-receipt",
                "Portable Receipt",
                &password,
                1_750_000_000_007,
            )
            .expect("portable package");
        let expected_identity = creation.identity().clone();
        let source_bytes = fs::read(&source).expect("source bytes");
        let provisioned = service()
            .install_imported_path(
                &source,
                &target,
                "portable-receipt",
                &password,
                &expected_identity,
            )
            .expect("install imported package");
        assert!(provisioned.was_created());
        provisioned.rollback().expect("rollback imported package");
        assert_eq!(fs::read(&source).expect("preserved source"), source_bytes);
        assert!(!target.exists());

        let installed = service()
            .install_imported_path(
                &source,
                &target,
                "portable-receipt",
                &password,
                &expected_identity,
            )
            .expect("install target");
        let _ = installed.commit();
        let target_bytes = fs::read(&target).expect("target bytes");
        let reused = service()
            .install_imported_path(
                &source,
                &target,
                "portable-receipt",
                &password,
                &expected_identity,
            )
            .expect("reuse target");
        assert!(!reused.was_created());
        reused.rollback().expect("rollback reused receipt");
        assert_eq!(fs::read(&target).expect("preserved target"), target_bytes);
        assert_eq!(fs::read(&source).expect("preserved source"), source_bytes);
    }

    #[test]
    fn imported_package_reports_cleanup_failure_instead_of_masking_it() {
        let root = TestRoot::new();
        let source = root.0.join("changing-source.yid");
        let target = root.0.join("formal.yid");
        let password = passphrase("cleanup failure password");
        let creation = service()
            .create_at_path(
                &source,
                "cleanup-account",
                "Cleanup Person",
                &password,
                1_750_000_000_008,
            )
            .expect("source package");
        let expected_identity = creation.identity().clone();
        let mut failing_service = service();
        failing_service.fail_provisioning_cleanup = true;
        failing_service.fail_provisioning_write = true;

        let Err(error) = failing_service.install_imported_path(
            &source,
            &target,
            "cleanup-account",
            &password,
            &expected_identity,
        ) else {
            panic!("invalid copied package must fail");
        };
        assert_eq!(error.kind(), IdentityPackageErrorKind::RollbackFailed);
        let temporary = fs::read_dir(&root.0)
            .expect("read root")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".importing.yid"))
            })
            .expect("diagnostic temporary remains");
        assert!(!target.exists());
        fs::remove_file(temporary).expect("test cleanup");
    }

    #[test]
    fn imported_package_never_replaces_a_racing_target() {
        let root = TestRoot::new();
        let source = root.0.join("portable-race.yid");
        let target = root.0.join("formal.yid");
        let password = passphrase("race target password");
        let creation = service()
            .create_at_path(
                &source,
                "race-account",
                "Race Person",
                &password,
                1_750_000_000_009,
            )
            .expect("source package");
        let expected_identity = creation.identity().clone();
        let mut racing_service = service();
        racing_service.inject_target_before_commit = true;

        let Err(error) = racing_service.install_imported_path(
            &source,
            &target,
            "race-account",
            &password,
            &expected_identity,
        ) else {
            panic!("racing target must reject install");
        };
        assert_eq!(error.kind(), IdentityPackageErrorKind::TargetExists);
        assert_eq!(
            fs::read(&target).expect("preserved racing target"),
            b"competing-target"
        );
        assert!(
            fs::read_dir(&root.0)
                .expect("read root")
                .filter_map(Result::ok)
                .all(|entry| !entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".importing.yid"))
        );
    }

    #[test]
    fn package_reader_rejects_more_than_the_maximum_from_one_open_handle() {
        let root = TestRoot::new();
        let oversized = root.0.join("oversized.yid");
        fs::write(
            &oversized,
            vec![0_u8; usize::try_from(MAX_PACKAGE_BYTES + 1).expect("test size")],
        )
        .expect("oversized package");

        let Err(error) = service().inspect_path(&oversized) else {
            panic!("oversized package must be rejected");
        };
        assert_eq!(error.kind(), IdentityPackageErrorKind::PackageTooLarge);
    }
}
