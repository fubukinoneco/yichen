use std::error::Error;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use base64ct::{Base64UrlUnpadded, Encoding};
use yichen_contracts::{
    SERVER_LICENSE_SCHEMA_VERSION, SERVER_REGISTRATION_PATH, ServerLicense, ServerLicenseClaims,
};
use yichen_identity::{
    DeviceLicense, IdentityCrypto, PersonIdentity, ProtectedSecretStore, RegisteredDevice,
    ServerRuntimeCredentialError, ServerRuntimeCredentialErrorKind, ServerRuntimeCredentialService,
    ServerRuntimeMaterialKind, ServerWorkspaceDatabaseKey, ServerWorkspaceId, SignatureBytes,
    SignatureDomain, SigningKeyHandle,
};
use yichen_interconnect::generate_tls_identity;
use yichen_postgres_runtime::{DatabaseTarget, PostgresDatabaseCatalog, WorkspaceDatabaseKey};

use crate::store::{
    PostgresServerStore, ServerOwnerRecord, ServerWorkspaceRecord, ServerWorkspaceState,
    server_migration_set,
};

pub const SERVER_RUNTIME_DESCRIPTOR_FILE: &str = "server-runtime.json";
pub const SERVER_SIGNING_MATERIAL_FILE: &str = "server-signing.sealed";
pub const TLS_PRIVATE_MATERIAL_FILE: &str = "tls-private-key.sealed";
pub const SERVER_LICENSE_FILE: &str = "server-license.ysl";

const LICENSE_SIGNATURE_DOMAIN: &str = "server.license";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInitializationRequest {
    pub display_name: String,
    pub candidate_addresses: Vec<String>,
    pub created_at_unix_ms: u64,
    pub license_expires_at_unix_ms: Option<u64>,
}

pub struct ServerInitializationResult {
    pub workspace: ServerWorkspaceRecord,
    pub owner: ServerOwnerRecord,
    pub license: ServerLicense,
    database_key: String,
    server_root: PathBuf,
}

/// The authenticated local owner material required before an interrupted
/// initialization may be promoted from `provisioning` to `active`.
pub struct ServerInitializationRecoveryBinding<'a> {
    pub owner_person_id: &'a str,
    pub owner_identity_public_key: &'a str,
    pub owner_device_id: &'a str,
    pub owner_device_public_key: &'a str,
}

pub struct VerifiedServerRuntimeBinding {
    pub workspace: ServerWorkspaceRecord,
    pub owner: ServerOwnerRecord,
}

impl ServerInitializationResult {
    #[must_use]
    pub fn database_key(&self) -> &str {
        &self.database_key
    }

    #[must_use]
    pub fn server_root(&self) -> &Path {
        &self.server_root
    }
}

pub struct ServerInitializationService<'a, S: ProtectedSecretStore> {
    secret_store: &'a S,
    crypto: IdentityCrypto,
}

impl<'a, S: ProtectedSecretStore> ServerInitializationService<'a, S> {
    #[must_use]
    pub const fn new(secret_store: &'a S) -> Self {
        Self {
            secret_store,
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn initialize(
        &self,
        final_root: &Path,
        catalog: &PostgresDatabaseCatalog<'_>,
        owner_identity: &PersonIdentity,
        owner_device: &RegisteredDevice,
        request: &ServerInitializationRequest,
    ) -> Result<ServerInitializationResult, ServerInitializationError> {
        validate_target(final_root)?;
        validate_request(request)?;
        owner_device.license().verify(owner_identity).map_err(|_| {
            ServerInitializationError::new(ServerInitializationErrorKind::OwnerInvalid)
        })?;
        cleanup_stale_initialization_stages(final_root, catalog, self.secret_store)?;

        let server_id = random_hex::<16>(&self.crypto)?;
        let workspace_id = random_hex::<16>(&self.crypto)?;
        let database_key = random_hex::<16>(&self.crypto)?;
        let runtime_workspace = ServerWorkspaceId::parse(workspace_id.clone())
            .map_err(|_| ServerInitializationError::invalid())?;
        let runtime_database = ServerWorkspaceDatabaseKey::parse(database_key.clone())
            .map_err(|_| ServerInitializationError::invalid())?;
        let database_key_value = WorkspaceDatabaseKey::new(database_key.clone())
            .map_err(|_| ServerInitializationError::invalid())?;
        let stage_root = final_root.with_file_name(format!(".server-init-{server_id}"));
        if stage_root.exists() {
            return Err(ServerInitializationError::new(
                ServerInitializationErrorKind::TargetExists,
            ));
        }
        fs::create_dir(&stage_root).map_err(|_| ServerInitializationError::io())?;

        let descriptor_path = stage_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE);
        let runtime_service = ServerRuntimeCredentialService::new(self.secret_store);
        if let Err(error) = runtime_service.create(
            &descriptor_path,
            &runtime_workspace,
            &runtime_database,
            request.created_at_unix_ms,
        ) {
            // A failed create can retain the original reference for exact cleanup.
            let _ = fs::remove_dir(&stage_root);
            return Err(ServerInitializationError::runtime_credential(
                RuntimeCredentialFailureStage::Create,
                error,
            ));
        }

        let built = self.build_stage(
            &stage_root,
            &descriptor_path,
            &runtime_service,
            owner_identity,
            owner_device.license(),
            &server_id,
            &workspace_id,
            request,
        );
        let (workspace, owner, license) = match built {
            Ok(value) => value,
            Err(error) => {
                cleanup_uncommitted(&runtime_service, &descriptor_path, &stage_root)?;
                return Err(error);
            }
        };

        if catalog
            .ensure_workspace_database(&database_key_value)
            .and_then(|_| {
                catalog.apply_migrations(
                    &DatabaseTarget::workspace(&database_key_value),
                    &server_migration_set()?,
                )
            })
            .is_err()
        {
            cleanup_precommit_database(
                catalog,
                &database_key_value,
                &runtime_service,
                &descriptor_path,
                &stage_root,
            )?;
            return Err(ServerInitializationError::new(
                ServerInitializationErrorKind::DatabaseFailed,
            ));
        }
        let target = DatabaseTarget::workspace(&database_key_value);
        let client = match catalog.connect(&target) {
            Ok(client) => client,
            Err(_) => {
                cleanup_precommit_database(
                    catalog,
                    &database_key_value,
                    &runtime_service,
                    &descriptor_path,
                    &stage_root,
                )?;
                return Err(ServerInitializationError::new(
                    ServerInitializationErrorKind::DatabaseFailed,
                ));
            }
        };
        let store = PostgresServerStore::new(client);
        if store.prepare(&workspace, &owner).is_err() {
            drop(store);
            cleanup_precommit_database(
                catalog,
                &database_key_value,
                &runtime_service,
                &descriptor_path,
                &stage_root,
            )?;
            return Err(ServerInitializationError::new(
                ServerInitializationErrorKind::DatabaseFailed,
            ));
        }
        let active = match commit_stage_and_activate(&stage_root, final_root, || {
            store
                .activate(&workspace_id, request.created_at_unix_ms)
                .map_err(|_| {
                    ServerInitializationError::new(ServerInitializationErrorKind::DatabaseFailed)
                })
        }) {
            Ok(active) => active,
            Err(error) if error.kind() == ServerInitializationErrorKind::IoFailed => {
                let _ = store.abort_provisioning(&workspace_id);
                drop(store);
                cleanup_precommit_database(
                    catalog,
                    &database_key_value,
                    &runtime_service,
                    &descriptor_path,
                    &stage_root,
                )?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        Ok(ServerInitializationResult {
            workspace: active,
            owner,
            license,
            database_key,
            server_root: final_root.to_path_buf(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_stage(
        &self,
        stage_root: &Path,
        descriptor_path: &Path,
        runtime_service: &ServerRuntimeCredentialService<'_, S>,
        owner_identity: &PersonIdentity,
        owner_device: &DeviceLicense,
        server_id: &str,
        workspace_id: &str,
        request: &ServerInitializationRequest,
    ) -> Result<(ServerWorkspaceRecord, ServerOwnerRecord, ServerLicense), ServerInitializationError>
    {
        let active_runtime = runtime_service.load_active(descriptor_path).map_err(|error| {
            ServerInitializationError::runtime_credential(
                RuntimeCredentialFailureStage::BuildStageLoad,
                error,
            )
        })?;
        let server_signing = self
            .crypto
            .generate_signing_key()
            .map_err(|_| ServerInitializationError::crypto())?;
        let tls =
            generate_tls_identity(server_id).map_err(|_| ServerInitializationError::crypto())?;
        let signing_secret = server_signing.export_secret();
        let sealed_signing = active_runtime
            .seal_material(ServerRuntimeMaterialKind::ServerSigningKey, &signing_secret)
            .map_err(|_| ServerInitializationError::crypto())?;
        let sealed_tls = active_runtime
            .seal_material(
                ServerRuntimeMaterialKind::TlsPrivateKey,
                tls.private_key_pkcs8_der(),
            )
            .map_err(|_| ServerInitializationError::crypto())?;
        write_new_file(
            &stage_root.join(SERVER_SIGNING_MATERIAL_FILE),
            &sealed_signing
                .to_bytes()
                .map_err(|_| ServerInitializationError::crypto())?,
        )?;
        write_new_file(
            &stage_root.join(TLS_PRIVATE_MATERIAL_FILE),
            &sealed_tls
                .to_bytes()
                .map_err(|_| ServerInitializationError::crypto())?,
        )?;
        let license = create_license(&server_signing, &tls, server_id, workspace_id, request)?;
        write_new_file(
            &stage_root.join(SERVER_LICENSE_FILE),
            &serde_json::to_vec(&license).map_err(|_| ServerInitializationError::invalid())?,
        )?;
        let workspace = ServerWorkspaceRecord {
            workspace_id: workspace_id.to_owned(),
            server_id: server_id.to_owned(),
            display_name: request.display_name.clone(),
            server_public_key: hex(server_signing.public_key().as_bytes()),
            tls_certificate_sha256: tls.fingerprint().as_str().to_owned(),
            license_expires_at_unix_ms: request.license_expires_at_unix_ms,
            state: ServerWorkspaceState::Provisioning,
            created_at_unix_ms: request.created_at_unix_ms,
            activated_at_unix_ms: None,
        };
        let owner = ServerOwnerRecord {
            workspace_id: workspace_id.to_owned(),
            person_id: owner_identity.person_id().as_str().to_owned(),
            identity_public_key: hex(owner_identity.identity_public_key().as_bytes()),
            device_id: owner_device.device_id().as_str().to_owned(),
            device_public_key: hex(owner_device.device_public_key().as_bytes()),
            bound_at_unix_ms: request.created_at_unix_ms,
        };
        Ok((workspace, owner, license))
    }
}

fn commit_stage_and_activate<T>(
    stage_root: &Path,
    final_root: &Path,
    activate: impl FnOnce() -> Result<T, ServerInitializationError>,
) -> Result<T, ServerInitializationError> {
    fs::rename(stage_root, final_root).map_err(|_| ServerInitializationError::io())?;
    // The root rename is the durable commit point. If the process or database
    // fails after this point, keep both the committed root and its provisioning
    // row so explicit repair can finish activation. Deleting either side here
    // would turn a recoverable crash into data loss.
    activate()
}

/// Completes the only recoverable post-commit initialization state. This is
/// intentionally separate from ordinary reads: callers must authenticate the
/// local owner and explicitly invoke repair before calling it.
pub fn recover_interrupted_server_activation(
    store: &PostgresServerStore,
    license: &ServerLicense,
    binding: &ServerInitializationRecoveryBinding<'_>,
    activated_at_unix_ms: u64,
) -> Result<ServerWorkspaceRecord, ServerInitializationError> {
    if activated_at_unix_ms == 0 {
        return Err(ServerInitializationError::invalid());
    }
    let verified = verify_server_runtime_binding_in_store(store, license, binding)?;
    let workspace = verified.workspace;

    if workspace.state == ServerWorkspaceState::Active {
        return Ok(workspace);
    }
    match store.activate(&workspace.workspace_id, activated_at_unix_ms) {
        Ok(active) => Ok(active),
        Err(_) => {
            // A second process may have completed the same explicit repair. Only
            // accept that race after re-reading and re-validating the full binding.
            let observed = store.workspace(&workspace.workspace_id).map_err(|_| {
                ServerInitializationError::new(ServerInitializationErrorKind::DatabaseFailed)
            })?;
            let owner = store.owner(&workspace.workspace_id).map_err(|_| {
                ServerInitializationError::new(ServerInitializationErrorKind::DatabaseFailed)
            })?;
            verify_server_runtime_binding(&observed, &owner, license, binding)?;
            if observed.state == ServerWorkspaceState::Active {
                Ok(observed)
            } else {
                Err(ServerInitializationError::new(
                    ServerInitializationErrorKind::DatabaseFailed,
                ))
            }
        }
    }
}

pub fn verify_server_runtime_binding_in_store(
    store: &PostgresServerStore,
    license: &ServerLicense,
    binding: &ServerInitializationRecoveryBinding<'_>,
) -> Result<VerifiedServerRuntimeBinding, ServerInitializationError> {
    let workspace = store.workspace(&license.claims.workspace_id).map_err(|_| {
        ServerInitializationError::new(ServerInitializationErrorKind::DatabaseFailed)
    })?;
    let owner = store.owner(&license.claims.workspace_id).map_err(|_| {
        ServerInitializationError::new(ServerInitializationErrorKind::DatabaseFailed)
    })?;
    verify_server_runtime_binding(&workspace, &owner, license, binding)?;
    Ok(VerifiedServerRuntimeBinding { workspace, owner })
}

/// Read-only verifier shared by snapshots, listener assembly, explicit repair,
/// and local-owner capability access. It binds every durable server identity
/// field to both the signed license and the currently authenticated owner.
pub fn verify_server_runtime_binding(
    workspace: &ServerWorkspaceRecord,
    owner: &ServerOwnerRecord,
    license: &ServerLicense,
    binding: &ServerInitializationRecoveryBinding<'_>,
) -> Result<(), ServerInitializationError> {
    verify_server_database_license_binding(workspace, owner, license)?;
    if owner.person_id != binding.owner_person_id
        || owner.identity_public_key != binding.owner_identity_public_key
        || owner.device_id != binding.owner_device_id
        || owner.device_public_key != binding.owner_device_public_key
    {
        return Err(ServerInitializationError::new(
            ServerInitializationErrorKind::OwnerInvalid,
        ));
    }
    Ok(())
}

/// Verifies the immutable database identity against the signed public license
/// before a caller is allowed to migrate the selected database. This deliberately
/// does not authenticate a local actor; mutation entry points must additionally
/// call [`verify_server_runtime_binding`].
pub fn verify_server_database_license_binding(
    workspace: &ServerWorkspaceRecord,
    owner: &ServerOwnerRecord,
    license: &ServerLicense,
) -> Result<(), ServerInitializationError> {
    verify_license(license)?;
    let claims = &license.claims;
    if workspace.workspace_id != claims.workspace_id
        || workspace.server_id != claims.server_id
        || workspace.display_name != claims.display_name
        || workspace.server_public_key != claims.server_public_key
        || workspace.tls_certificate_sha256 != claims.tls_certificate_sha256
        || workspace.license_expires_at_unix_ms != claims.expires_at_unix_ms
        || workspace.created_at_unix_ms != claims.created_at_unix_ms
    {
        return Err(ServerInitializationError::new(
            ServerInitializationErrorKind::LicenseInvalid,
        ));
    }
    if owner.workspace_id != workspace.workspace_id {
        return Err(ServerInitializationError::new(
            ServerInitializationErrorKind::LicenseInvalid,
        ));
    }
    Ok(())
}

fn create_license(
    signing_key: &SigningKeyHandle,
    tls: &yichen_interconnect::GeneratedTlsIdentity,
    server_id: &str,
    workspace_id: &str,
    request: &ServerInitializationRequest,
) -> Result<ServerLicense, ServerInitializationError> {
    let claims = ServerLicenseClaims {
        schema_version: SERVER_LICENSE_SCHEMA_VERSION,
        server_id: server_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        display_name: request.display_name.clone(),
        server_public_key: hex(signing_key.public_key().as_bytes()),
        tls_server_name: tls.server_name().to_owned(),
        tls_certificate_der_base64: Base64UrlUnpadded::encode_string(tls.certificate_der()),
        tls_certificate_sha256: tls.fingerprint().as_str().to_owned(),
        candidate_addresses: request.candidate_addresses.clone(),
        registration_path: SERVER_REGISTRATION_PATH.to_owned(),
        created_at_unix_ms: request.created_at_unix_ms,
        expires_at_unix_ms: request.license_expires_at_unix_ms,
    };
    claims
        .validate()
        .map_err(|_| ServerInitializationError::invalid())?;
    let claims_bytes =
        serde_json::to_vec(&claims).map_err(|_| ServerInitializationError::invalid())?;
    let domain = SignatureDomain::new(LICENSE_SIGNATURE_DOMAIN)
        .map_err(|_| ServerInitializationError::crypto())?;
    let signature = signing_key.sign(&domain, &claims_bytes);
    let license = ServerLicense {
        claims,
        signature: hex(signature.as_bytes()),
    };
    verify_license(&license)?;
    Ok(license)
}

pub fn reissue_server_license_candidates(
    current: &ServerLicense,
    signing_key: &SigningKeyHandle,
    candidate_addresses: Vec<String>,
) -> Result<ServerLicense, ServerInitializationError> {
    let mut claims = current.claims.clone();
    claims.candidate_addresses = candidate_addresses;
    reissue_server_license(current, signing_key, claims)
}

pub fn reissue_server_license_display_name(
    current: &ServerLicense,
    signing_key: &SigningKeyHandle,
    display_name: String,
) -> Result<ServerLicense, ServerInitializationError> {
    let mut claims = current.claims.clone();
    claims.display_name = display_name;
    reissue_server_license(current, signing_key, claims)
}

fn reissue_server_license(
    current: &ServerLicense,
    signing_key: &SigningKeyHandle,
    claims: ServerLicenseClaims,
) -> Result<ServerLicense, ServerInitializationError> {
    verify_license(current)?;
    if signing_key.public_key().as_bytes()
        != decode_hex::<32>(&current.claims.server_public_key)
            .ok_or_else(ServerInitializationError::invalid)?
            .as_slice()
    {
        return Err(ServerInitializationError::new(
            ServerInitializationErrorKind::LicenseInvalid,
        ));
    }

    claims
        .validate()
        .map_err(|_| ServerInitializationError::invalid())?;
    let claims_bytes =
        serde_json::to_vec(&claims).map_err(|_| ServerInitializationError::invalid())?;
    let domain = SignatureDomain::new(LICENSE_SIGNATURE_DOMAIN)
        .map_err(|_| ServerInitializationError::crypto())?;
    let signature = signing_key.sign(&domain, &claims_bytes);
    let license = ServerLicense {
        claims,
        signature: hex(signature.as_bytes()),
    };
    verify_license(&license)?;
    Ok(license)
}

fn verify_license(license: &ServerLicense) -> Result<(), ServerInitializationError> {
    license
        .validate()
        .map_err(|_| ServerInitializationError::invalid())?;
    let public_key = yichen_identity::PublicSigningKey::from_bytes(
        decode_hex::<32>(&license.claims.server_public_key)
            .ok_or_else(ServerInitializationError::invalid)?,
    )
    .map_err(|_| ServerInitializationError::crypto())?;
    let signature = SignatureBytes::from_bytes(
        decode_hex::<64>(&license.signature).ok_or_else(ServerInitializationError::invalid)?,
    );
    public_key
        .verify(
            &SignatureDomain::new(LICENSE_SIGNATURE_DOMAIN)
                .map_err(|_| ServerInitializationError::crypto())?,
            &serde_json::to_vec(&license.claims)
                .map_err(|_| ServerInitializationError::invalid())?,
            &signature,
        )
        .map_err(|_| ServerInitializationError::new(ServerInitializationErrorKind::LicenseInvalid))
}

fn validate_request(
    request: &ServerInitializationRequest,
) -> Result<(), ServerInitializationError> {
    let placeholder = ServerLicenseClaims {
        schema_version: SERVER_LICENSE_SCHEMA_VERSION,
        server_id: "1".repeat(32),
        workspace_id: "2".repeat(32),
        display_name: request.display_name.clone(),
        server_public_key: "3".repeat(64),
        tls_server_name: format!("{}.yichen.local", "1".repeat(32)),
        tls_certificate_der_base64: "YWJj".into(),
        tls_certificate_sha256: "4".repeat(64),
        candidate_addresses: request.candidate_addresses.clone(),
        registration_path: SERVER_REGISTRATION_PATH.into(),
        created_at_unix_ms: request.created_at_unix_ms,
        expires_at_unix_ms: request.license_expires_at_unix_ms,
    };
    placeholder
        .validate()
        .map_err(|_| ServerInitializationError::invalid())
}

fn validate_target(path: &Path) -> Result<(), ServerInitializationError> {
    if !path.is_absolute()
        || path.exists()
        || path.file_name().is_none()
        || path.parent().is_none_or(|parent| !parent.is_dir())
    {
        return Err(ServerInitializationError::new(
            ServerInitializationErrorKind::TargetExists,
        ));
    }
    Ok(())
}

fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), ServerInitializationError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| ServerInitializationError::io())?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| ServerInitializationError::io())
}

fn cleanup_uncommitted<S: ProtectedSecretStore>(
    runtime_service: &ServerRuntimeCredentialService<'_, S>,
    descriptor_path: &Path,
    root: &Path,
) -> Result<(), ServerInitializationError> {
    // Keep the descriptor and revocation marker if protected-secret retirement fails.
    runtime_service.revoke(descriptor_path).map_err(|error| {
        ServerInitializationError::runtime_credential(
            RuntimeCredentialFailureStage::CleanupRevoke,
            error,
        )
    })?;
    fs::remove_dir_all(root).map_err(|_| ServerInitializationError::io())
}

fn cleanup_precommit_database<S: ProtectedSecretStore>(
    catalog: &PostgresDatabaseCatalog<'_>,
    database_key: &WorkspaceDatabaseKey,
    runtime_service: &ServerRuntimeCredentialService<'_, S>,
    descriptor_path: &Path,
    stage_root: &Path,
) -> Result<(), ServerInitializationError> {
    if catalog
        .drop_uncommitted_workspace_database(database_key)
        .is_err()
    {
        // Preserve the sealed stage descriptor so a later authenticated
        // initialization can identify and clean the orphan database safely.
        return Err(ServerInitializationError::new(
            ServerInitializationErrorKind::DatabaseFailed,
        ));
    }
    cleanup_uncommitted(runtime_service, descriptor_path, stage_root)
}

fn cleanup_stale_initialization_stages<S: ProtectedSecretStore>(
    final_root: &Path,
    catalog: &PostgresDatabaseCatalog<'_>,
    secret_store: &S,
) -> Result<(), ServerInitializationError> {
    let parent = final_root
        .parent()
        .ok_or_else(ServerInitializationError::invalid)?;
    let runtime_service = ServerRuntimeCredentialService::new(secret_store);
    let entries = fs::read_dir(parent).map_err(|_| ServerInitializationError::io())?;
    let mut observed = 0_u8;
    for entry in entries {
        let entry = entry.map_err(|_| ServerInitializationError::io())?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(server_id) = name.strip_prefix(".server-init-") else {
            continue;
        };
        if server_id.len() != 32
            || !server_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            continue;
        }
        observed = observed.saturating_add(1);
        if observed > 8 {
            return Err(ServerInitializationError::new(
                ServerInitializationErrorKind::IoFailed,
            ));
        }
        let stage_root = entry.path();
        let metadata =
            fs::symlink_metadata(&stage_root).map_err(|_| ServerInitializationError::io())?;
        if !metadata.file_type().is_dir() {
            return Err(ServerInitializationError::new(
                ServerInitializationErrorKind::IoFailed,
            ));
        }
        let descriptor_path = stage_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE);
        let active = runtime_service.load_active(&descriptor_path).map_err(|error| {
            ServerInitializationError::runtime_credential(
                RuntimeCredentialFailureStage::StaleStageLoad,
                error,
            )
        })?;
        let database_key = WorkspaceDatabaseKey::new(
            active
                .descriptor()
                .workspace_database_key()
                .as_str()
                .to_owned(),
        )
        .map_err(|_| ServerInitializationError::invalid())?;
        cleanup_precommit_database(
            catalog,
            &database_key,
            &runtime_service,
            &descriptor_path,
            &stage_root,
        )?;
    }
    Ok(())
}

fn random_hex<const N: usize>(
    crypto: &IdentityCrypto,
) -> Result<String, ServerInitializationError> {
    crypto
        .random_identifier::<N>()
        .map(|bytes| hex(&bytes))
        .map_err(|_| ServerInitializationError::crypto())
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
pub enum ServerInitializationErrorKind {
    InvalidInput,
    TargetExists,
    OwnerInvalid,
    RuntimeCredentialFailed,
    CryptoFailed,
    LicenseInvalid,
    DatabaseFailed,
    IoFailed,
}

#[derive(Clone, Copy)]
enum RuntimeCredentialFailureStage {
    Create,
    BuildStageLoad,
    StaleStageLoad,
    CleanupRevoke,
}

impl RuntimeCredentialFailureStage {
    const fn code(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::BuildStageLoad => "build_stage_load",
            Self::StaleStageLoad => "stale_stage_load",
            Self::CleanupRevoke => "cleanup_revoke",
        }
    }
}

fn runtime_credential_failure_diagnostic(
    stage: RuntimeCredentialFailureStage,
    kind: ServerRuntimeCredentialErrorKind,
) -> String {
    let kind = match kind {
        ServerRuntimeCredentialErrorKind::InvalidPath => "invalid_path",
        ServerRuntimeCredentialErrorKind::IoFailure => "io_failure",
        ServerRuntimeCredentialErrorKind::DescriptorMalformed => "descriptor_malformed",
        ServerRuntimeCredentialErrorKind::UnsupportedVersion => "unsupported_version",
        ServerRuntimeCredentialErrorKind::InvalidMetadata => "invalid_metadata",
        ServerRuntimeCredentialErrorKind::SecretAlreadyExists => "secret_already_exists",
        ServerRuntimeCredentialErrorKind::SecretMissing => "secret_missing",
        ServerRuntimeCredentialErrorKind::SecretStoreUnavailable => "secret_store_unavailable",
        ServerRuntimeCredentialErrorKind::SecretIntegrityFailed => "secret_integrity_failed",
        ServerRuntimeCredentialErrorKind::CryptoUnavailable => "crypto_unavailable",
        ServerRuntimeCredentialErrorKind::MaterialAuthenticationFailed => "material_authentication_failed",
        ServerRuntimeCredentialErrorKind::MaterialMalformed => "material_malformed",
        ServerRuntimeCredentialErrorKind::Revoked => "revoked",
    };
    format!("YICHEN-SERVER-INIT-CREDENTIAL-FAILED stage={} kind={kind}", stage.code())
}

pub struct ServerInitializationError {
    kind: ServerInitializationErrorKind,
    runtime_credential_failure: Option<(RuntimeCredentialFailureStage, ServerRuntimeCredentialError)>,
}

impl ServerInitializationError {
    const fn new(kind: ServerInitializationErrorKind) -> Self {
        Self { kind, runtime_credential_failure: None }
    }

    fn runtime_credential(
        stage: RuntimeCredentialFailureStage,
        error: ServerRuntimeCredentialError,
    ) -> Self {
        // The public error remains stable; stderr retains only closed diagnostic labels.
        let _ = writeln!(std::io::stderr().lock(), "{}",
            runtime_credential_failure_diagnostic(stage, error.kind()));
        Self {
            kind: ServerInitializationErrorKind::RuntimeCredentialFailed,
            runtime_credential_failure: Some((stage, error)),
        }
    }

    const fn invalid() -> Self {
        Self::new(ServerInitializationErrorKind::InvalidInput)
    }

    const fn crypto() -> Self {
        Self::new(ServerInitializationErrorKind::CryptoFailed)
    }

    const fn io() -> Self {
        Self::new(ServerInitializationErrorKind::IoFailed)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerInitializationErrorKind {
        self.kind
    }

    #[must_use]
    pub fn runtime_credential_failure_stage(&self) -> Option<&'static str> {
        self.runtime_credential_failure.as_ref().map(|(stage, _)| stage.code())
    }
}

impl fmt::Debug for ServerInitializationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerInitializationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ServerInitializationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "server initialization failed ({:?})", self.kind)
    }
}

impl Error for ServerInitializationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.runtime_credential_failure.as_ref().map(|(_, error)| error as &(dyn Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    use yichen_identity::{
        ProtectedSecretRef, ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes,
        ServerRuntimeCredentialDescriptor,
    };

    use super::*;

    fn temporary_root(name: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "yichen-server-init-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    struct UnavailableSecretStore;

    #[derive(Default)]
    struct MemorySecretStore {
        values: Mutex<BTreeMap<String, SecretBytes>>,
        delete_failure: Mutex<Option<ProtectedSecretStoreErrorKind>>,
        delete_attempts: Mutex<Vec<String>>,
    }

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.values.lock().expect("fixture store lock");
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists));
            }
            values.insert(reference.as_str().to_owned(),
                SecretBytes::from_bytes(secret.expose().to_vec()).expect("fixture secret"));
            Ok(())
        }

        fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.values.lock().expect("fixture store lock");
            let secret = values.get(reference.as_str()).ok_or_else(||
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))?;
            Ok(SecretBytes::from_bytes(secret.expose().to_vec()).expect("fixture secret"))
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.delete_attempts.lock().expect("delete attempts lock")
                .push(reference.as_str().to_owned());
            if let Some(kind) = *self.delete_failure.lock().expect("delete failure lock") {
                return Err(ProtectedSecretStoreError::new(kind));
            }
            self.values.lock().expect("fixture store lock").remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
        }
    }

    fn create_test_runtime(root: &Path, store: &MemorySecretStore) -> ServerRuntimeCredentialDescriptor {
        fs::create_dir_all(root).expect("fixture root");
        ServerRuntimeCredentialService::new(store).create(
            &root.join(SERVER_RUNTIME_DESCRIPTOR_FILE),
            &ServerWorkspaceId::parse("a".repeat(32)).expect("synthetic workspace"),
            &ServerWorkspaceDatabaseKey::parse("b".repeat(32)).expect("synthetic database"),
            1,
        ).expect("create fixture runtime")
    }

    impl ProtectedSecretStore for UnavailableSecretStore {
        fn store_new(&self, _: &yichen_identity::ProtectedSecretRef, _: &yichen_identity::SecretBytes)
            -> Result<(), yichen_identity::ProtectedSecretStoreError> {
            Err(yichen_identity::ProtectedSecretStoreError::new(
                yichen_identity::ProtectedSecretStoreErrorKind::Unavailable))
        }

        fn load(&self, _: &yichen_identity::ProtectedSecretRef)
            -> Result<yichen_identity::SecretBytes, yichen_identity::ProtectedSecretStoreError> {
            Err(yichen_identity::ProtectedSecretStoreError::new(
                yichen_identity::ProtectedSecretStoreErrorKind::Unavailable))
        }

        fn delete(&self, _: &yichen_identity::ProtectedSecretRef)
            -> Result<(), yichen_identity::ProtectedSecretStoreError> {
            panic!("this fixture never creates an OS credential")
        }
    }

    #[test]
    fn credential_failure_stages_preserve_original_source_and_public_classification() {
        let service = ServerRuntimeCredentialService::new(&UnavailableSecretStore);
        let workspace = ServerWorkspaceId::parse("a".repeat(32)).expect("synthetic workspace");
        let database = ServerWorkspaceDatabaseKey::parse("b".repeat(32)).expect("synthetic database");
        for (stage, label) in [
            (RuntimeCredentialFailureStage::Create, "create"),
            (RuntimeCredentialFailureStage::BuildStageLoad, "build_stage_load"),
            (RuntimeCredentialFailureStage::StaleStageLoad, "stale_stage_load"),
            (RuntimeCredentialFailureStage::CleanupRevoke, "cleanup_revoke"),
        ] {
            let cause = service.create(Path::new("private-target-sentinel.json"), &workspace, &database, 1)
                .err().expect("invalid path before store access");
            let error = ServerInitializationError::runtime_credential(stage, cause);
            assert_eq!(error.kind(), ServerInitializationErrorKind::RuntimeCredentialFailed);
            assert_eq!(error.runtime_credential_failure_stage(), Some(label));
            assert_eq!(error.to_string(), "server initialization failed (RuntimeCredentialFailed)");
            assert_eq!(format!("{error:?}"), "ServerInitializationError { kind: RuntimeCredentialFailed }");
            let source = error.source().expect("typed source retained")
                .downcast_ref::<ServerRuntimeCredentialError>().expect("original credential error");
            assert_eq!(source.kind(), ServerRuntimeCredentialErrorKind::InvalidPath);
            assert_eq!(runtime_credential_failure_diagnostic(stage, source.kind()), format!(
                "YICHEN-SERVER-INIT-CREDENTIAL-FAILED stage={label} kind=invalid_path"));
        }
        let unchanged = ServerInitializationError::new(ServerInitializationErrorKind::DatabaseFailed);
        assert!(unchanged.source().is_none());
        assert_eq!(unchanged.runtime_credential_failure_stage(), None);
    }

    #[test]
    fn credential_store_failure_remains_runtime_failure_without_publishing_descriptor() {
        let root = temporary_root("credential-diagnostic");
        fs::create_dir_all(&root).expect("fixture root");
        let descriptor = root.join("server-runtime.json");
        let service = ServerRuntimeCredentialService::new(&UnavailableSecretStore);
        let cause = service.create(&descriptor,
            &ServerWorkspaceId::parse("a".repeat(32)).expect("synthetic workspace"),
            &ServerWorkspaceDatabaseKey::parse("b".repeat(32)).expect("synthetic database"), 1)
            .err().expect("fixture store unavailable");
        assert_eq!(cause.kind(), ServerRuntimeCredentialErrorKind::SecretStoreUnavailable);
        let error = ServerInitializationError::runtime_credential(RuntimeCredentialFailureStage::Create, cause);
        assert_eq!(error.kind(), ServerInitializationErrorKind::RuntimeCredentialFailed);
        assert_eq!(error.source().expect("source").downcast_ref::<ServerRuntimeCredentialError>()
            .expect("credential cause").kind(), ServerRuntimeCredentialErrorKind::SecretStoreUnavailable);
        assert_eq!(runtime_credential_failure_diagnostic(RuntimeCredentialFailureStage::Create,
            ServerRuntimeCredentialErrorKind::SecretStoreUnavailable),
            "YICHEN-SERVER-INIT-CREDENTIAL-FAILED stage=create kind=secret_store_unavailable");
        assert!(!descriptor.exists());
        assert_eq!(fs::read_dir(&root).expect("fixture directory").count(), 0);
        fs::remove_dir(&root).expect("empty fixture cleanup");
    }

    #[test]
    fn uncommitted_cleanup_retires_only_its_original_runtime_before_discarding_stage() {
        let parent = temporary_root("exact-cleanup");
        let stage = parent.join(".server-init-owned");
        let committed = parent.join("primary");
        let store = MemorySecretStore::default();
        let pending = create_test_runtime(&stage, &store);
        let active = create_test_runtime(&committed, &store);
        let active_descriptor = fs::read(committed.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
            .expect("committed descriptor");
        let service = ServerRuntimeCredentialService::new(&store);

        cleanup_uncommitted(&service, &stage.join(SERVER_RUNTIME_DESCRIPTOR_FILE), &stage)
            .expect("retire only pending runtime");

        assert!(!stage.exists());
        assert_eq!(store.load(pending.protected_secret_ref()).err().expect("retired pending secret").kind(),
            ProtectedSecretStoreErrorKind::NotFound);
        assert_eq!(*store.delete_attempts.lock().expect("delete attempts lock"),
            vec![pending.protected_secret_ref().as_str().to_owned()]);
        assert_eq!(fs::read(committed.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
            .expect("committed descriptor remains"), active_descriptor);
        let reopened = service.load_active(&committed.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
            .expect("committed server remains active");
        assert_eq!(reopened.descriptor().credential_id(), active.credential_id());
        fs::remove_dir_all(parent).expect("fixture cleanup");
    }

    #[test]
    fn failed_runtime_retirement_preserves_stage_and_revocation_for_exact_retry() {
        let root = temporary_root("retirement-failure");
        let store = MemorySecretStore::default();
        let descriptor = create_test_runtime(&root, &store);
        let descriptor_path = root.join(SERVER_RUNTIME_DESCRIPTOR_FILE);
        let original = fs::read(&descriptor_path).expect("original descriptor");
        *store.delete_failure.lock().expect("delete failure lock") =
            Some(ProtectedSecretStoreErrorKind::Unavailable);
        let service = ServerRuntimeCredentialService::new(&store);

        let error = cleanup_uncommitted(&service, &descriptor_path, &root)
            .expect_err("protected-secret retirement failed");
        assert_eq!(error.kind(), ServerInitializationErrorKind::RuntimeCredentialFailed);
        assert_eq!(error.runtime_credential_failure_stage(), Some("cleanup_revoke"));
        assert_eq!(error.source().expect("credential cause")
            .downcast_ref::<ServerRuntimeCredentialError>().expect("typed credential cause").kind(),
            ServerRuntimeCredentialErrorKind::SecretStoreUnavailable);
        assert_eq!(fs::read(&descriptor_path).expect("descriptor retained"), original);
        assert!(descriptor_path.with_extension("revoked").is_file());
        store.load(descriptor.protected_secret_ref()).expect("unretired secret remains");
        assert_eq!(service.load_active(&descriptor_path).err().expect("revocation is not undone").kind(),
            ServerRuntimeCredentialErrorKind::Revoked);

        *store.delete_failure.lock().expect("delete failure lock") = None;
        cleanup_uncommitted(&service, &descriptor_path, &root).expect("retry only original retirement");
        assert!(!root.exists());
        assert_eq!(store.load(descriptor.protected_secret_ref()).err().expect("original secret retired").kind(),
            ProtectedSecretStoreErrorKind::NotFound);
        assert_eq!(*store.delete_attempts.lock().expect("delete attempts lock"),
            vec![descriptor.protected_secret_ref().as_str().to_owned(); 2]);
    }

    #[test]
    fn cleanup_preserves_unknown_stage_without_claiming_a_secret() {
        let root = temporary_root("unknown-stage");
        fs::create_dir_all(&root).expect("fixture root");
        let descriptor_path = root.join(SERVER_RUNTIME_DESCRIPTOR_FILE);
        let material = root.join(SERVER_SIGNING_MATERIAL_FILE);
        fs::write(&material, b"unclassified-material").expect("fixture material");
        let store = MemorySecretStore::default();
        let service = ServerRuntimeCredentialService::new(&store);

        for contents in [None, Some(b"unclassified-descriptor".as_slice())] {
            if let Some(contents) = contents {
                fs::write(&descriptor_path, contents).expect("fixture descriptor");
            }
            let error = cleanup_uncommitted(&service, &descriptor_path, &root)
                .expect_err("unknown descriptor cannot authorize cleanup");
            assert_eq!(error.kind(), ServerInitializationErrorKind::RuntimeCredentialFailed);
            assert_eq!(error.runtime_credential_failure_stage(), Some("cleanup_revoke"));
            assert_eq!(fs::read(&material).expect("unknown material retained"), b"unclassified-material");
            if let Some(contents) = contents {
                assert_eq!(fs::read(&descriptor_path).expect("unknown descriptor retained"), contents);
            }
            assert!(store.delete_attempts.lock().expect("delete attempts lock").is_empty());
        }
        fs::remove_dir_all(root).expect("fixture cleanup");
    }

    #[test]
    fn activation_fault_after_root_commit_preserves_recoverable_state() {
        let parent = temporary_root("post-commit-fault");
        let stage = parent.join(".stage");
        let committed = parent.join("primary");
        fs::create_dir_all(&stage).expect("stage root");
        fs::write(stage.join(SERVER_LICENSE_FILE), b"committed-material").expect("stage material");

        let fault = commit_stage_and_activate(&stage, &committed, || {
            Err::<(), _>(ServerInitializationError::new(
                ServerInitializationErrorKind::DatabaseFailed,
            ))
        })
        .expect_err("fault after durable rename");

        assert_eq!(fault.kind(), ServerInitializationErrorKind::DatabaseFailed);
        assert!(!stage.exists());
        assert_eq!(
            fs::read(committed.join(SERVER_LICENSE_FILE)).expect("committed root retained"),
            b"committed-material"
        );
        fs::remove_dir_all(parent).expect("cleanup");
    }

    #[test]
    fn server_license_signature_binds_every_public_claim() {
        let crypto = IdentityCrypto::new();
        let signing = crypto.generate_signing_key().expect("signing key");
        let tls = generate_tls_identity("0123456789abcdef0123456789abcdef").expect("TLS identity");
        let request = ServerInitializationRequest {
            display_name: "Family server".into(),
            candidate_addresses: vec!["https://127.0.0.1:28451".into()],
            created_at_unix_ms: 1_000,
            license_expires_at_unix_ms: None,
        };
        let mut license = create_license(
            &signing,
            &tls,
            "0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210",
            &request,
        )
        .expect("license");
        verify_license(&license).expect("valid signature");
        license.claims.display_name = "Changed server".into();
        assert_eq!(
            verify_license(&license)
                .expect_err("changed claims must fail")
                .kind(),
            ServerInitializationErrorKind::LicenseInvalid
        );
    }

    #[test]
    fn server_license_candidates_can_be_reissued_by_the_same_server_key() {
        let crypto = IdentityCrypto::new();
        let signing = crypto.generate_signing_key().expect("signing key");
        let tls = generate_tls_identity("0123456789abcdef0123456789abcdef").expect("TLS identity");
        let request = ServerInitializationRequest {
            display_name: "Family server".into(),
            candidate_addresses: vec!["https://127.0.0.1:28451".into()],
            created_at_unix_ms: 1_000,
            license_expires_at_unix_ms: None,
        };
        let license = create_license(
            &signing,
            &tls,
            "0123456789abcdef0123456789abcdef",
            "fedcba9876543210fedcba9876543210",
            &request,
        )
        .expect("license");

        let reissued = reissue_server_license_candidates(
            &license,
            &signing,
            vec!["https://127.0.0.1:31451".into()],
        )
        .expect("reissued license");
        verify_license(&reissued).expect("valid reissued signature");
        assert_eq!(
            reissued.claims.candidate_addresses,
            vec!["https://127.0.0.1:31451"]
        );
        assert_ne!(reissued.signature, license.signature);
        let renamed = reissue_server_license_display_name(&license, &signing, "New name".into())
            .expect("renamed license");
        verify_license(&renamed).expect("renamed signature");
        let mut expected = license.claims.clone();
        expected.display_name = "New name".into();
        assert_eq!(
            renamed.claims, expected,
            "name is the only changed signed claim"
        );
        let wrong_key = crypto.generate_signing_key().expect("other signer");
        assert!(
            reissue_server_license_display_name(&license, &wrong_key, "New name".into()).is_err()
        );
    }
}
