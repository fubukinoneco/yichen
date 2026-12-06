use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::atomic_file::{AtomicFileErrorKind, stage_new_file, write_new_atomically};
use crate::encoding::{decode, decode_array, encode, hex};
use crate::secret::SecretKey;
use crate::{
    AeadNonce, Ciphertext, ENCRYPTION_ALGORITHM_ID, EncryptionKey, IdentityCrypto,
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind, SecretBytes,
};

const DESCRIPTOR_VERSION: u16 = 1;
const MAX_DESCRIPTOR_BYTES: u64 = 65_536;
const MAX_SEALED_MATERIAL_BYTES: usize = 128 * 1024;
const SEALED_MATERIAL_VERSION: u16 = 1;
const REVOCATION_MAGIC: &str = "YICHEN_SERVER_RUNTIME_REVOKED_V1";
const RUNTIME_AAD_PREFIX: &[u8] = b"yichen.server.runtime.material.v1\0";

#[derive(Clone, PartialEq, Eq)]
pub struct ServerWorkspaceId(String);

impl ServerWorkspaceId {
    pub fn parse(value: impl Into<String>) -> Result<Self, ServerRuntimeCredentialError> {
        let value = value.into();
        if !is_lower_hex(&value, 32) {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::InvalidMetadata,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ServerWorkspaceDatabaseKey(String);

impl ServerWorkspaceDatabaseKey {
    pub fn parse(value: impl Into<String>) -> Result<Self, ServerRuntimeCredentialError> {
        let value = value.into();
        if !is_lower_hex(&value, 32) {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::InvalidMetadata,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerRuntimeMaterialKind {
    ServerSigningKey,
    TlsPrivateKey,
    WorkspaceSecret,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerRuntimeCredentialStatus {
    Active,
    Revoked,
}

pub struct ServerRuntimeCredentialDescriptor {
    credential_id: String,
    workspace_id: ServerWorkspaceId,
    workspace_database_key: ServerWorkspaceDatabaseKey,
    protected_secret_ref: ProtectedSecretRef,
    created_at_unix_ms: u64,
    status: ServerRuntimeCredentialStatus,
}

impl ServerRuntimeCredentialDescriptor {
    #[must_use]
    pub fn credential_id(&self) -> &str {
        &self.credential_id
    }

    #[must_use]
    pub const fn workspace_id(&self) -> &ServerWorkspaceId {
        &self.workspace_id
    }

    #[must_use]
    pub const fn workspace_database_key(&self) -> &ServerWorkspaceDatabaseKey {
        &self.workspace_database_key
    }

    #[must_use]
    pub const fn protected_secret_ref(&self) -> &ProtectedSecretRef {
        &self.protected_secret_ref
    }

    #[must_use]
    pub const fn created_at_unix_ms(&self) -> u64 {
        self.created_at_unix_ms
    }

    #[must_use]
    pub const fn status(&self) -> ServerRuntimeCredentialStatus {
        self.status
    }
}

pub struct ActiveServerRuntimeCredential {
    descriptor: ServerRuntimeCredentialDescriptor,
    runtime_key: SecretKey,
}

impl ActiveServerRuntimeCredential {
    #[must_use]
    pub const fn descriptor(&self) -> &ServerRuntimeCredentialDescriptor {
        &self.descriptor
    }

    pub fn seal_material(
        &self,
        kind: ServerRuntimeMaterialKind,
        plaintext: &SecretBytes,
    ) -> Result<ServerRuntimeSealedMaterial, ServerRuntimeCredentialError> {
        let crypto = IdentityCrypto::new();
        let nonce = crypto
            .generate_nonce()
            .map_err(|_| ServerRuntimeCredentialError::crypto())?;
        let key = EncryptionKey(SecretKey::from_bytes(*self.runtime_key.expose()));
        let associated_data = material_aad(&self.descriptor, kind);
        let ciphertext = crypto
            .encrypt(&key, &nonce, &associated_data, plaintext)
            .map_err(|_| ServerRuntimeCredentialError::crypto())?;
        Ok(ServerRuntimeSealedMaterial {
            kind,
            nonce,
            ciphertext,
        })
    }

    pub fn unseal_material(
        &self,
        sealed: &ServerRuntimeSealedMaterial,
    ) -> Result<SecretBytes, ServerRuntimeCredentialError> {
        let crypto = IdentityCrypto::new();
        let key = EncryptionKey(SecretKey::from_bytes(*self.runtime_key.expose()));
        crypto
            .decrypt(
                &key,
                &sealed.nonce,
                &material_aad(&self.descriptor, sealed.kind),
                &sealed.ciphertext,
            )
            .map_err(|_| {
                ServerRuntimeCredentialError::new(
                    ServerRuntimeCredentialErrorKind::MaterialAuthenticationFailed,
                )
            })
    }
}

pub struct ServerRuntimeSealedMaterial {
    kind: ServerRuntimeMaterialKind,
    nonce: AeadNonce,
    ciphertext: Ciphertext,
}

impl ServerRuntimeSealedMaterial {
    #[must_use]
    pub const fn kind(&self) -> ServerRuntimeMaterialKind {
        self.kind
    }

    #[must_use]
    pub const fn nonce(&self) -> &AeadNonce {
        &self.nonce
    }

    #[must_use]
    pub fn ciphertext(&self) -> &Ciphertext {
        &self.ciphertext
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, ServerRuntimeCredentialError> {
        serde_json::to_vec(&ServerRuntimeSealedMaterialWire {
            material_version: SEALED_MATERIAL_VERSION,
            kind: self.kind,
            nonce: encode(self.nonce.as_bytes()),
            ciphertext: encode(self.ciphertext.as_bytes()),
        })
        .map_err(|_| {
            ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::MaterialMalformed)
        })
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ServerRuntimeCredentialError> {
        if bytes.is_empty() || bytes.len() > MAX_SEALED_MATERIAL_BYTES {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::MaterialMalformed,
            ));
        }
        let wire: ServerRuntimeSealedMaterialWire =
            serde_json::from_slice(bytes).map_err(|_| {
                ServerRuntimeCredentialError::new(
                    ServerRuntimeCredentialErrorKind::MaterialMalformed,
                )
            })?;
        if wire.material_version != SEALED_MATERIAL_VERSION
            || serde_json::to_vec(&wire).map_err(|_| {
                ServerRuntimeCredentialError::new(
                    ServerRuntimeCredentialErrorKind::MaterialMalformed,
                )
            })? != bytes
        {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::MaterialMalformed,
            ));
        }
        let nonce = AeadNonce::from_bytes(decode_array(&wire.nonce).map_err(|()| {
            ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::MaterialMalformed)
        })?);
        let ciphertext = Ciphertext::from_bytes(decode(&wire.ciphertext).map_err(|()| {
            ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::MaterialMalformed)
        })?)
        .map_err(|_| {
            ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::MaterialMalformed)
        })?;
        Ok(Self {
            kind: wire.kind,
            nonce,
            ciphertext,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct ServerRuntimeSealedMaterialWire {
    material_version: u16,
    kind: ServerRuntimeMaterialKind,
    nonce: String,
    ciphertext: String,
}

pub struct ServerRuntimeCredentialService<'a, S: ProtectedSecretStore> {
    secret_store: &'a S,
    crypto: IdentityCrypto,
}

impl<'a, S: ProtectedSecretStore> ServerRuntimeCredentialService<'a, S> {
    #[must_use]
    pub const fn new(secret_store: &'a S) -> Self {
        Self {
            secret_store,
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn create(
        &self,
        descriptor_path: &Path,
        workspace_id: &ServerWorkspaceId,
        workspace_database_key: &ServerWorkspaceDatabaseKey,
        created_at_unix_ms: u64,
    ) -> Result<ServerRuntimeCredentialDescriptor, ServerRuntimeCredentialError> {
        if created_at_unix_ms == 0 {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::InvalidMetadata,
            ));
        }
        validate_descriptor_target(descriptor_path)?;
        let credential_id = hex(&self
            .crypto
            .random_identifier::<16>()
            .map_err(|_| ServerRuntimeCredentialError::crypto())?);
        let protected_secret_ref =
            ProtectedSecretRef::new(format!("serverruntime.{credential_id}")).map_err(|_| {
                ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::InvalidMetadata)
            })?;
        let runtime_secret = SecretBytes::from_bytes(
            self.crypto
                .random_identifier::<32>()
                .map_err(|_| ServerRuntimeCredentialError::crypto())?
                .to_vec(),
        )
        .map_err(|_| ServerRuntimeCredentialError::crypto())?;
        let wire = ServerRuntimeCredentialWire {
            descriptor_version: DESCRIPTOR_VERSION,
            credential_id,
            workspace_id: workspace_id.as_str().to_owned(),
            workspace_database_key: workspace_database_key.as_str().to_owned(),
            protected_secret_ref: protected_secret_ref.as_str().to_owned(),
            secret_commitment: commitment(&runtime_secret),
            encryption_algorithm: ENCRYPTION_ALGORITHM_ID.to_owned(),
            created_at_unix_ms,
        };
        let bytes = serde_json::to_vec(&wire).map_err(|_| {
            ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::InvalidMetadata)
        })?;
        let mut staged = stage_new_file(
            descriptor_path,
            "json",
            MAX_DESCRIPTOR_BYTES,
            &bytes,
            &self.crypto,
        )
        .map_err(map_atomic_error)?;
        self.secret_store
            .store_new(&protected_secret_ref, &runtime_secret)
            .map_err(map_secret_store_error)?;
        if let Err(error) = staged.try_commit().map_err(map_atomic_error) {
            match self.secret_store.delete(&protected_secret_ref) {
                Ok(()) => { staged.abort().map_err(map_atomic_error)?; }
                Err(cleanup) if cleanup.kind() == ProtectedSecretStoreErrorKind::NotFound => {
                    staged.abort().map_err(map_atomic_error)?;
                }
                Err(_) => {
                    staged.preserve_for_retirement();
                    eprintln!("YICHEN-SERVER-RUNTIME-RETIREMENT-PENDING stage=descriptor_commit");
                }
            }
            return Err(error);
        }
        self.inspect(descriptor_path)
    }

    pub fn inspect(
        &self,
        descriptor_path: &Path,
    ) -> Result<ServerRuntimeCredentialDescriptor, ServerRuntimeCredentialError> {
        let wire = read_descriptor(descriptor_path)?;
        let mut descriptor = descriptor_from_wire(wire, false)?;
        if validate_revocation_marker(descriptor_path, descriptor.credential_id())? {
            descriptor.status = ServerRuntimeCredentialStatus::Revoked;
        }
        Ok(descriptor)
    }

    pub fn load_active(
        &self,
        descriptor_path: &Path,
    ) -> Result<ActiveServerRuntimeCredential, ServerRuntimeCredentialError> {
        let wire = read_descriptor(descriptor_path)?;
        let descriptor = descriptor_from_wire(wire.clone(), false)?;
        if validate_revocation_marker(descriptor_path, descriptor.credential_id())? {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::Revoked,
            ));
        }
        let runtime_secret = self
            .secret_store
            .load(descriptor.protected_secret_ref())
            .map_err(map_secret_store_error)?;
        let runtime_key: [u8; 32] = runtime_secret.expose().try_into().map_err(|_| {
            ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::SecretIntegrityFailed,
            )
        })?;
        if commitment(&runtime_secret) != wire.secret_commitment {
            return Err(ServerRuntimeCredentialError::new(
                ServerRuntimeCredentialErrorKind::SecretIntegrityFailed,
            ));
        }
        Ok(ActiveServerRuntimeCredential {
            descriptor,
            runtime_key: SecretKey::from_bytes(runtime_key),
        })
    }

    pub fn revoke(
        &self,
        descriptor_path: &Path,
    ) -> Result<ServerRuntimeCredentialDescriptor, ServerRuntimeCredentialError> {
        let wire = read_descriptor(descriptor_path)?;
        let descriptor = descriptor_from_wire(wire, false)?;
        let marker_path = revocation_path(descriptor_path);
        if marker_path.exists() {
            validate_revocation_marker(descriptor_path, descriptor.credential_id())?;
        } else {
            write_new_atomically(
                &marker_path,
                "revoked",
                256,
                format!("{REVOCATION_MAGIC}\n{}\n", descriptor.credential_id()).as_bytes(),
                &self.crypto,
            )
            .map_err(map_atomic_error)?;
        }
        match self.secret_store.delete(descriptor.protected_secret_ref()) {
            Ok(()) => {}
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => {}
            Err(error) => return Err(map_secret_store_error(error)),
        }
        self.inspect(descriptor_path)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct ServerRuntimeCredentialWire {
    descriptor_version: u16,
    credential_id: String,
    workspace_id: String,
    workspace_database_key: String,
    protected_secret_ref: String,
    secret_commitment: String,
    encryption_algorithm: String,
    created_at_unix_ms: u64,
}

fn descriptor_from_wire(
    wire: ServerRuntimeCredentialWire,
    revoked: bool,
) -> Result<ServerRuntimeCredentialDescriptor, ServerRuntimeCredentialError> {
    if wire.descriptor_version != DESCRIPTOR_VERSION {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::UnsupportedVersion,
        ));
    }
    if !is_lower_hex(&wire.credential_id, 32)
        || !is_lower_hex(&wire.secret_commitment, 64)
        || wire.encryption_algorithm != ENCRYPTION_ALGORITHM_ID
        || wire.created_at_unix_ms == 0
    {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::InvalidMetadata,
        ));
    }
    Ok(ServerRuntimeCredentialDescriptor {
        credential_id: wire.credential_id,
        workspace_id: ServerWorkspaceId::parse(wire.workspace_id)?,
        workspace_database_key: ServerWorkspaceDatabaseKey::parse(wire.workspace_database_key)?,
        protected_secret_ref: ProtectedSecretRef::new(wire.protected_secret_ref).map_err(|_| {
            ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::InvalidMetadata)
        })?,
        created_at_unix_ms: wire.created_at_unix_ms,
        status: if revoked {
            ServerRuntimeCredentialStatus::Revoked
        } else {
            ServerRuntimeCredentialStatus::Active
        },
    })
}

fn read_descriptor(
    path: &Path,
) -> Result<ServerRuntimeCredentialWire, ServerRuntimeCredentialError> {
    if !path.is_absolute() || path.extension().and_then(|value| value.to_str()) != Some("json") {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::InvalidPath,
        ));
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| {
        ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::IoFailure)
    })?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.len() > MAX_DESCRIPTOR_BYTES
    {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::DescriptorMalformed,
        ));
    }
    let bytes = fs::read(path).map_err(|_| {
        ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::IoFailure)
    })?;
    serde_json::from_slice(&bytes).map_err(|_| {
        ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::DescriptorMalformed)
    })
}

fn validate_descriptor_target(path: &Path) -> Result<(), ServerRuntimeCredentialError> {
    if !path.is_absolute()
        || path.extension().and_then(|value| value.to_str()) != Some("json")
        || path.parent().is_none_or(|parent| !parent.is_dir())
        || path.exists()
        || revocation_path(path).exists()
    {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::InvalidPath,
        ));
    }
    Ok(())
}

fn revocation_path(descriptor_path: &Path) -> PathBuf {
    descriptor_path.with_extension("revoked")
}

fn validate_revocation_marker(
    descriptor_path: &Path,
    credential_id: &str,
) -> Result<bool, ServerRuntimeCredentialError> {
    let marker_path = revocation_path(descriptor_path);
    if !marker_path.exists() {
        return Ok(false);
    }
    let metadata = fs::symlink_metadata(&marker_path).map_err(|_| {
        ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::IoFailure)
    })?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 256 {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::DescriptorMalformed,
        ));
    }
    let expected = format!("{REVOCATION_MAGIC}\n{credential_id}\n");
    let marker = fs::read_to_string(marker_path).map_err(|_| {
        ServerRuntimeCredentialError::new(ServerRuntimeCredentialErrorKind::DescriptorMalformed)
    })?;
    if marker != expected {
        return Err(ServerRuntimeCredentialError::new(
            ServerRuntimeCredentialErrorKind::DescriptorMalformed,
        ));
    }
    Ok(true)
}

fn commitment(secret: &SecretBytes) -> String {
    let mut digest = Sha256::new();
    digest.update(b"yichen.server.runtime.commitment.v1\0");
    digest.update(secret.expose());
    format!("{:x}", digest.finalize())
}

fn material_aad(
    descriptor: &ServerRuntimeCredentialDescriptor,
    kind: ServerRuntimeMaterialKind,
) -> Vec<u8> {
    let mut aad = Vec::from(RUNTIME_AAD_PREFIX);
    aad.extend_from_slice(descriptor.credential_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(descriptor.workspace_id.as_str().as_bytes());
    aad.push(0);
    aad.extend_from_slice(descriptor.workspace_database_key.as_str().as_bytes());
    aad.push(0);
    aad.extend_from_slice(match kind {
        ServerRuntimeMaterialKind::ServerSigningKey => b"server_signing_key",
        ServerRuntimeMaterialKind::TlsPrivateKey => b"tls_private_key",
        ServerRuntimeMaterialKind::WorkspaceSecret => b"workspace_secret",
    });
    aad
}

fn is_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn map_atomic_error(kind: AtomicFileErrorKind) -> ServerRuntimeCredentialError {
    let kind = match kind {
        AtomicFileErrorKind::InvalidPath | AtomicFileErrorKind::TargetExists => {
            ServerRuntimeCredentialErrorKind::InvalidPath
        }
        AtomicFileErrorKind::TooLarge => ServerRuntimeCredentialErrorKind::DescriptorMalformed,
        AtomicFileErrorKind::IoFailure => ServerRuntimeCredentialErrorKind::IoFailure,
        AtomicFileErrorKind::RollbackFailed => ServerRuntimeCredentialErrorKind::IoFailure,
        AtomicFileErrorKind::RandomUnavailable => {
            ServerRuntimeCredentialErrorKind::CryptoUnavailable
        }
    };
    ServerRuntimeCredentialError::new(kind)
}

fn map_secret_store_error(error: crate::ProtectedSecretStoreError) -> ServerRuntimeCredentialError {
    let kind = match error.kind() {
        ProtectedSecretStoreErrorKind::AlreadyExists => {
            ServerRuntimeCredentialErrorKind::SecretAlreadyExists
        }
        ProtectedSecretStoreErrorKind::NotFound => ServerRuntimeCredentialErrorKind::SecretMissing,
        ProtectedSecretStoreErrorKind::Unavailable
        | ProtectedSecretStoreErrorKind::ResourceExhausted => {
            ServerRuntimeCredentialErrorKind::SecretStoreUnavailable
        }
        ProtectedSecretStoreErrorKind::InvalidSecret => {
            ServerRuntimeCredentialErrorKind::SecretIntegrityFailed
        }
    };
    ServerRuntimeCredentialError::new(kind)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerRuntimeCredentialErrorKind {
    InvalidPath,
    IoFailure,
    DescriptorMalformed,
    UnsupportedVersion,
    InvalidMetadata,
    SecretAlreadyExists,
    SecretMissing,
    SecretStoreUnavailable,
    SecretIntegrityFailed,
    CryptoUnavailable,
    MaterialAuthenticationFailed,
    MaterialMalformed,
    Revoked,
}

pub struct ServerRuntimeCredentialError {
    kind: ServerRuntimeCredentialErrorKind,
}

impl ServerRuntimeCredentialError {
    const fn new(kind: ServerRuntimeCredentialErrorKind) -> Self {
        Self { kind }
    }

    const fn crypto() -> Self {
        Self::new(ServerRuntimeCredentialErrorKind::CryptoUnavailable)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerRuntimeCredentialErrorKind {
        self.kind
    }
}

impl fmt::Debug for ServerRuntimeCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerRuntimeCredentialError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerRuntimeCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "server runtime credential failed: {:?}",
            self.kind
        )
    }
}

impl Error for ServerRuntimeCredentialError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::{ProtectedSecretStoreError, ProtectedSecretStoreErrorKind};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[derive(Default)]
    struct MemorySecretStore(Mutex<BTreeMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().expect("secret store");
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
                .expect("secret store")
                .get(reference.as_str())
                .cloned()
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
                .and_then(|value| {
                    SecretBytes::from_bytes(value).map_err(|_| {
                        ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
                    })
                })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .expect("secret store")
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    struct CommitCollisionStore {
        inner: MemorySecretStore,
        target: PathBuf,
        fail_delete: bool,
    }

    impl ProtectedSecretStore for CommitCollisionStore {
        fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
            self.inner.store_new(reference, secret)?;
            fs::write(&self.target, b"unrelated existing target").expect("introduce publish conflict");
            Ok(())
        }

        fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
            self.inner.load(reference)
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            if self.fail_delete {
                return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable));
            }
            self.inner.delete(reference)
        }
    }

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-server-runtime-{}-{}",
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

    fn workspace(value: char) -> ServerWorkspaceId {
        ServerWorkspaceId::parse(value.to_string().repeat(32)).expect("workspace id")
    }

    fn database(value: char) -> ServerWorkspaceDatabaseKey {
        ServerWorkspaceDatabaseKey::parse(value.to_string().repeat(32)).expect("database key")
    }

    #[test]
    fn credential_only_unseals_material_for_its_bound_workspace_and_kind() {
        let root = TestRoot::new();
        let store = MemorySecretStore::default();
        let service = ServerRuntimeCredentialService::new(&store);
        let descriptor_path = root.0.join("server-runtime.json");
        let descriptor = service
            .create(&descriptor_path, &workspace('a'), &database('b'), 100)
            .expect("create credential");
        assert_eq!(descriptor.status(), ServerRuntimeCredentialStatus::Active);
        let active = service
            .load_active(&descriptor_path)
            .expect("load credential");
        let plaintext =
            SecretBytes::from_bytes(b"server signing material".to_vec()).expect("plaintext");
        let sealed = active
            .seal_material(ServerRuntimeMaterialKind::ServerSigningKey, &plaintext)
            .expect("seal material");
        let unsealed = active.unseal_material(&sealed).expect("unseal material");
        assert_eq!(unsealed.expose(), plaintext.expose());
        let encoded = sealed.to_bytes().expect("serialize sealed material");
        let restored =
            ServerRuntimeSealedMaterial::from_bytes(&encoded).expect("deserialize sealed material");
        let restored_plaintext = active
            .unseal_material(&restored)
            .expect("unseal restored material");
        assert_eq!(restored_plaintext.expose(), plaintext.expose());

        let other_path = root.0.join("other-runtime.json");
        service
            .create(&other_path, &workspace('c'), &database('d'), 101)
            .expect("other credential");
        let other = service.load_active(&other_path).expect("other active");
        let Err(error) = other.unseal_material(&sealed) else {
            panic!("other workspace must not unseal");
        };
        assert_eq!(
            error.kind(),
            ServerRuntimeCredentialErrorKind::MaterialAuthenticationFailed
        );
    }

    #[test]
    fn revocation_blocks_future_load_and_removes_secret() {
        let root = TestRoot::new();
        let store = MemorySecretStore::default();
        let service = ServerRuntimeCredentialService::new(&store);
        let descriptor_path = root.0.join("server-runtime.json");
        let descriptor = service
            .create(&descriptor_path, &workspace('a'), &database('b'), 100)
            .expect("create credential");
        let revoked = service.revoke(&descriptor_path).expect("revoke credential");
        assert_eq!(revoked.status(), ServerRuntimeCredentialStatus::Revoked);
        assert!(descriptor_path.with_extension("revoked").is_file());
        let Err(error) = service.load_active(&descriptor_path) else {
            panic!("revoked credential must fail");
        };
        assert_eq!(error.kind(), ServerRuntimeCredentialErrorKind::Revoked);
        let Err(missing) = store.load(descriptor.protected_secret_ref()) else {
            panic!("secret must be removed");
        };
        assert_eq!(missing.kind(), ProtectedSecretStoreErrorKind::NotFound);
    }

    #[test]
    fn public_descriptor_never_contains_runtime_secret() {
        let root = TestRoot::new();
        let store = MemorySecretStore::default();
        let service = ServerRuntimeCredentialService::new(&store);
        let descriptor_path = root.0.join("server-runtime.json");
        let descriptor = service
            .create(&descriptor_path, &workspace('a'), &database('b'), 100)
            .expect("create credential");
        let secret = store
            .load(descriptor.protected_secret_ref())
            .expect("load secret");
        let bytes = fs::read(&descriptor_path).expect("descriptor bytes");
        assert!(
            !bytes
                .windows(secret.expose().len())
                .any(|window| window == secret.expose())
        );
        assert!(
            !String::from_utf8(bytes)
                .expect("descriptor text")
                .contains(&crate::encoding::encode(secret.expose()))
        );
    }

    #[test]
    fn malformed_revocation_marker_cannot_silently_change_status() {
        let root = TestRoot::new();
        let store = MemorySecretStore::default();
        let service = ServerRuntimeCredentialService::new(&store);
        let descriptor_path = root.0.join("server-runtime.json");
        service
            .create(&descriptor_path, &workspace('a'), &database('b'), 100)
            .expect("create credential");
        fs::write(descriptor_path.with_extension("revoked"), b"invalid")
            .expect("write malformed marker");

        let Err(error) = service.inspect(&descriptor_path) else {
            panic!("malformed marker must fail closed");
        };
        assert_eq!(
            error.kind(),
            ServerRuntimeCredentialErrorKind::DescriptorMalformed
        );
    }

    #[test]
    fn commit_conflict_retires_only_the_new_secret_before_removing_its_temporary_reference() {
        let root = TestRoot::new();
        let target = root.0.join("server-runtime.json");
        let store = CommitCollisionStore { inner: MemorySecretStore::default(), target: target.clone(), fail_delete: false };
        let service = ServerRuntimeCredentialService::new(&store);
        let Err(error) = service.create(&target, &workspace('a'), &database('b'), 100) else { panic!("publish conflict"); };
        assert_eq!(error.kind(), ServerRuntimeCredentialErrorKind::InvalidPath);
        assert!(store.inner.0.lock().expect("store").is_empty());
        assert_eq!(fs::read(&target).expect("conflicting target"), b"unrelated existing target");
        assert_eq!(fs::read_dir(&root.0).expect("files").count(), 1);
    }

    #[test]
    fn failed_secret_retirement_keeps_the_original_public_temporary_reference() {
        let root = TestRoot::new();
        let target = root.0.join("server-runtime.json");
        let store = CommitCollisionStore { inner: MemorySecretStore::default(), target: target.clone(), fail_delete: true };
        let service = ServerRuntimeCredentialService::new(&store);
        let Err(error) = service.create(&target, &workspace('a'), &database('b'), 100) else { panic!("publish conflict"); };
        assert_eq!(error.kind(), ServerRuntimeCredentialErrorKind::InvalidPath);
        assert_eq!(fs::read(&target).expect("conflicting target"), b"unrelated existing target");
        let temporary: Vec<_> = fs::read_dir(&root.0).expect("files").map(|entry| entry.expect("entry").path())
            .filter(|path| path.extension().is_some_and(|value| value == "tmp")).collect();
        assert_eq!(temporary.len(), 1);
        let bytes = fs::read(&temporary[0]).expect("retained public reference");
        let wire: ServerRuntimeCredentialWire = serde_json::from_slice(&bytes).expect("original descriptor schema");
        let values = store.inner.0.lock().expect("store");
        assert_eq!(values.len(), 1);
        let secret = values.get(&wire.protected_secret_ref).expect("same live reference");
        assert_eq!(wire.workspace_id, workspace('a').as_str());
        assert_eq!(wire.workspace_database_key, database('b').as_str());
        assert!(!bytes.windows(secret.len()).any(|part| part == secret));
        assert!(!String::from_utf8(bytes).expect("public JSON").contains(&crate::encoding::encode(secret)));
    }
}
