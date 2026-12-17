use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use base64ct::{Base64UrlUnpadded, Encoding};
use yichen_contracts::ServerLicense;
use yichen_identity::{
    SecretBytes, ServerRuntimeCredentialService, ServerRuntimeCredentialStatus,
    ServerRuntimeMaterialKind, ServerRuntimeSealedMaterial, SigningKeyHandle,
};
use yichen_interconnect::{build_server_config, verify_server_license};
use yichen_platform_windows::WindowsProtectedSecretStore;
use yichen_server::{
    SERVER_LICENSE_FILE, SERVER_RUNTIME_DESCRIPTOR_FILE, SERVER_SIGNING_MATERIAL_FILE,
    TLS_PRIVATE_MATERIAL_FILE, reissue_server_license_candidates,
    reissue_server_license_display_name,
};

use crate::server_runtime_binding::VerifiedServerOwnerBinding;

pub struct DesktopServerRuntimeMaterial {
    pub license: ServerLicense,
    pub signing_key: SigningKeyHandle,
    pub tls_certificate_der: Vec<u8>,
    pub tls_private_key: SecretBytes,
    pub(crate) license_source: DesktopServerLicenseSource,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DesktopServerLicenseSource {
    Current,
    Previous,
}

#[derive(Clone)]
pub struct DesktopServerPublicMaterial {
    pub license: ServerLicense,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopServerRootCondition {
    Missing,
    Incomplete,
    Invalid,
    Ready,
}

pub struct DesktopServerRootInspection {
    pub condition: DesktopServerRootCondition,
    pub public_material: Option<DesktopServerPublicMaterial>,
}

impl DesktopServerRuntimeMaterial {
    pub(crate) fn set_profile_authorized(
        server_root: &Path,
        now: u64,
        authorization: &VerifiedServerOwnerBinding,
        mut client: postgres::Client,
        request: &yichen_contracts::ServerProfileSetRequest,
    ) -> Result<(), &'static str> {
        request.validate().map_err(|_| "server.profile_invalid")?;
        let material = Self::load(server_root, now)?;
        authorization.verify_license(&material.license)?;
        let license = reissue_server_license_display_name(
            &material.license,
            &material.signing_key,
            request.display_name.clone(),
        )
        .map_err(|_| "server.profile_update_failed")?;
        let mut transaction = client
            .transaction()
            .map_err(|_| "server.profile_update_failed")?;
        let changed = transaction
            .execute(
                "UPDATE yichen_server.workspaces SET display_name = $2, public_description = $3
             WHERE workspace_id = $1 AND display_name = $4 AND state = 'active'",
                &[
                    &license.claims.workspace_id,
                    &request.display_name,
                    &request.public_description,
                    &material.license.claims.display_name,
                ],
            )
            .map_err(|_| "server.profile_update_failed")?;
        if changed != 1 {
            return Err("server.runtime_binding_invalid");
        }
        if request.display_name == material.license.claims.display_name {
            return transaction
                .commit()
                .map_err(|_| "server.profile_update_failed");
        }
        commit_profile_license_update(server_root, &material.license, &license, || {
            transaction.commit().map_err(|error| {
                // Constraint/rollback errors confirm abort; FATAL disconnects do not.
                if error.as_db_error().is_some_and(|error| {
                    let code = error.code().code();
                    code.starts_with("23") || code.starts_with("40")
                }) {
                    ProfileCommitError::Rejected
                } else {
                    ProfileCommitError::Unknown
                }
            })
        })
    }

    /// Inspects committed server material without recovering swap files, opening protected
    /// private material, or changing anything on disk.
    pub fn inspect_root_read_only(
        server_root: &Path,
        now_unix_ms: u64,
    ) -> Result<DesktopServerRootInspection, &'static str> {
        if !server_root.is_absolute() || now_unix_ms == 0 {
            return Err("server.runtime_material_path_invalid");
        }
        let metadata = match fs::metadata(server_root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(DesktopServerRootInspection {
                    condition: DesktopServerRootCondition::Missing,
                    public_material: None,
                });
            }
            Err(_) => return Err("server.runtime_material_unavailable"),
        };
        if !metadata.is_dir() {
            return Ok(DesktopServerRootInspection {
                condition: DesktopServerRootCondition::Invalid,
                public_material: None,
            });
        }

        let license = inspect_public_license(server_root, now_unix_ms).ok();
        let required_paths = [
            server_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE),
            server_root.join(SERVER_LICENSE_FILE),
            server_root.join(SERVER_SIGNING_MATERIAL_FILE),
            server_root.join(TLS_PRIVATE_MATERIAL_FILE),
        ];
        if required_paths.iter().any(|path| !path.exists()) {
            return Ok(DesktopServerRootInspection {
                condition: DesktopServerRootCondition::Incomplete,
                public_material: license.map(|license| DesktopServerPublicMaterial { license }),
            });
        }

        let secret_store = WindowsProtectedSecretStore::new();
        let descriptor = match ServerRuntimeCredentialService::new(&secret_store)
            .inspect(&server_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
        {
            Ok(descriptor) if descriptor.status() == ServerRuntimeCredentialStatus::Active => {
                descriptor
            }
            _ => {
                return Ok(DesktopServerRootInspection {
                    condition: DesktopServerRootCondition::Invalid,
                    public_material: license.map(|license| DesktopServerPublicMaterial { license }),
                });
            }
        };
        let Some(license) = license else {
            return Ok(DesktopServerRootInspection {
                condition: DesktopServerRootCondition::Invalid,
                public_material: None,
            });
        };
        if descriptor.workspace_id().as_str() != license.claims.workspace_id
            || read_sealed(
                &server_root.join(SERVER_SIGNING_MATERIAL_FILE),
                ServerRuntimeMaterialKind::ServerSigningKey,
            )
            .is_err()
            || read_sealed(
                &server_root.join(TLS_PRIVATE_MATERIAL_FILE),
                ServerRuntimeMaterialKind::TlsPrivateKey,
            )
            .is_err()
        {
            return Ok(DesktopServerRootInspection {
                condition: DesktopServerRootCondition::Invalid,
                public_material: Some(DesktopServerPublicMaterial { license }),
            });
        }
        Ok(DesktopServerRootInspection {
            condition: DesktopServerRootCondition::Ready,
            public_material: Some(DesktopServerPublicMaterial { license }),
        })
    }

    pub fn load(server_root: &Path, now_unix_ms: u64) -> Result<Self, &'static str> {
        if !server_root.is_absolute() || !server_root.is_dir() || now_unix_ms == 0 {
            return Err("server.runtime_material_path_invalid");
        }
        Self::load_from_license_path(
            server_root,
            &server_root.join(SERVER_LICENSE_FILE),
            now_unix_ms,
        )
    }

    /// Loads the last committed material candidate without changing swap files.
    /// Only the authenticated explicit-repair command may use this fallback.
    pub fn load_explicit_repair_candidates_read_only(
        server_root: &Path,
        now_unix_ms: u64,
    ) -> Result<Vec<Self>, &'static str> {
        if !server_root.is_absolute() || !server_root.is_dir() || now_unix_ms == 0 {
            return Err("server.runtime_material_path_invalid");
        }
        load_explicit_repair_candidates_with(server_root, |license_path| {
            Self::load_from_license_path(server_root, license_path, now_unix_ms)
        })
    }

    fn load_from_license_path(
        server_root: &Path,
        license_path: &Path,
        now_unix_ms: u64,
    ) -> Result<Self, &'static str> {
        let secret_store = WindowsProtectedSecretStore::new();
        let active = ServerRuntimeCredentialService::new(&secret_store)
            .load_active(&server_root.join(SERVER_RUNTIME_DESCRIPTOR_FILE))
            .map_err(|_| "server.runtime_credential_unavailable")?;
        let signing_sealed = read_sealed(
            &server_root.join(SERVER_SIGNING_MATERIAL_FILE),
            ServerRuntimeMaterialKind::ServerSigningKey,
        )?;
        let tls_sealed = read_sealed(
            &server_root.join(TLS_PRIVATE_MATERIAL_FILE),
            ServerRuntimeMaterialKind::TlsPrivateKey,
        )?;
        let signing_secret = active
            .unseal_material(&signing_sealed)
            .map_err(|_| "server.signing_material_unavailable")?;
        let tls_private_key = active
            .unseal_material(&tls_sealed)
            .map_err(|_| "server.tls_material_unavailable")?;
        let signing_key = SigningKeyHandle::from_secret_bytes(signing_secret)
            .map_err(|_| "server.signing_material_invalid")?;
        let license_bytes = bounded_read(license_path, 512 * 1024)?;
        let license = serde_json::from_slice::<ServerLicense>(&license_bytes)
            .map_err(|_| "server.license_invalid")?;
        let pinned =
            verify_server_license(&license, now_unix_ms).map_err(|_| "server.license_invalid")?;
        if !workspace_ids_match(
            active.descriptor().workspace_id().as_str(),
            &license.claims.workspace_id,
        ) {
            return Err("server.runtime_binding_invalid");
        }
        if signing_key.public_key().as_bytes()
            != decode_hex::<32>(&license.claims.server_public_key)
                .ok_or("server.license_invalid")?
                .as_slice()
        {
            return Err("server.signing_material_invalid");
        }
        let tls_certificate_der =
            Base64UrlUnpadded::decode_vec(&license.claims.tls_certificate_der_base64)
                .map_err(|_| "server.license_invalid")?;
        if pinned.fingerprint().as_str() != license.claims.tls_certificate_sha256 {
            return Err("server.license_invalid");
        }
        build_server_config(&tls_certificate_der, &tls_private_key)
            .map_err(|_| "server.tls_material_invalid")?;
        Ok(Self {
            license,
            signing_key,
            tls_certificate_der,
            tls_private_key,
            license_source: if license_path
                == server_root.join(format!("{SERVER_LICENSE_FILE}.previous"))
            {
                DesktopServerLicenseSource::Previous
            } else {
                DesktopServerLicenseSource::Current
            },
        })
    }

    /// After the caller has authenticated the owner and verified the database
    /// binding, converge an interrupted swap and the signed candidates to the
    /// durable network port. Repeating the operation is safe.
    pub(crate) fn repair_selected_candidate_for_port_authorized(
        server_root: &Path,
        port: u16,
        now_unix_ms: u64,
        authorization: &VerifiedServerOwnerBinding,
        candidate: &Self,
        candidate_override: Option<Vec<String>>,
    ) -> Result<ServerLicense, &'static str> {
        if port == 0 {
            return Err("server.license_port_invalid");
        }
        authorization.verify_license(&candidate.license)?;
        commit_selected_license_candidate(
            server_root,
            candidate.license_source,
            &candidate.license,
        )?;
        let material = Self::load(server_root, now_unix_ms)?;
        authorization.verify_license(&material.license)?;
        if candidate_override.as_ref().map_or_else(
            || crate::network_addresses::https_candidates_use_port(&material.license.claims.candidate_addresses, port),
            |addresses| addresses == &material.license.claims.candidate_addresses,
        ) {
            return Ok(material.license);
        }
        Self::persist_listener_candidates(server_root, port, now_unix_ms, material, candidate_override)
    }

    pub(crate) fn reissue_for_port_authorized(
        server_root: &Path,
        port: u16,
        now_unix_ms: u64,
        authorization: &VerifiedServerOwnerBinding,
        candidate_override: Option<Vec<String>>,
    ) -> Result<ServerLicense, &'static str> {
        if port == 0 {
            return Err("server.license_port_invalid");
        }
        let material = Self::load(server_root, now_unix_ms)?;
        authorization.verify_license(&material.license)?;
        Self::persist_listener_candidates(server_root, port, now_unix_ms, material, candidate_override)
    }

    fn persist_listener_candidates(
        server_root: &Path,
        port: u16,
        now_unix_ms: u64,
        material: Self,
        candidate_override: Option<Vec<String>>,
    ) -> Result<ServerLicense, &'static str> {
        let candidates = candidate_override.or_else(|| {
            crate::network_addresses::rebind_https_candidates(&material.license.claims.candidate_addresses, port)
        }).filter(|addresses| crate::network_addresses::https_candidates_use_port(addresses, port))
            .ok_or("server.license_candidate_update_failed")?;
        if material.license.claims.candidate_addresses == candidates {
            return Ok(material.license);
        }
        let license =
            reissue_server_license_candidates(&material.license, &material.signing_key, candidates)
                .map_err(|_| "server.license_candidate_update_failed")?;
        let bytes =
            serde_json::to_vec(&license).map_err(|_| "server.license_candidate_update_failed")?;
        replace_license_file(server_root, &bytes)?;
        let verified = Self::load(server_root, now_unix_ms)?;
        Ok(verified.license)
    }
}

#[cfg(test)]
fn load_explicit_repair_candidate_with<T>(
    server_root: &Path,
    mut load: impl FnMut(&Path) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let candidates = [
        server_root.join(format!("{SERVER_LICENSE_FILE}.previous")),
        server_root.join(SERVER_LICENSE_FILE),
    ];
    let mut last_error = "server.runtime_material_unavailable";
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        match load(&candidate) {
            Ok(material) => return Ok(material),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn load_explicit_repair_candidates_with<T>(
    server_root: &Path,
    mut load: impl FnMut(&Path) -> Result<T, &'static str>,
) -> Result<Vec<T>, &'static str> {
    let candidates = [
        server_root.join(format!("{SERVER_LICENSE_FILE}.previous")),
        server_root.join(SERVER_LICENSE_FILE),
    ];
    let mut loaded = Vec::new();
    let mut last_error = "server.runtime_material_unavailable";
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        match load(&candidate) {
            Ok(material) => loaded.push(material),
            Err(error) => last_error = error,
        }
    }
    if loaded.is_empty() {
        Err(last_error)
    } else {
        Ok(loaded)
    }
}

pub(crate) fn select_first_bound_repair_candidate<T, B>(
    candidates: Vec<T>,
    mut bind: impl FnMut(&T) -> Result<B, &'static str>,
) -> Result<(T, B), (Option<T>, &'static str)> {
    let mut last_failure = None;
    for candidate in candidates {
        match bind(&candidate) {
            Ok(binding) => return Ok((candidate, binding)),
            Err(error) => last_failure = Some((candidate, error)),
        }
    }
    match last_failure {
        Some((candidate, error)) => Err((Some(candidate), error)),
        None => Err((None, "server.runtime_material_unavailable")),
    }
}

fn inspect_public_license(
    server_root: &Path,
    now_unix_ms: u64,
) -> Result<ServerLicense, &'static str> {
    let license_bytes = bounded_read(&server_root.join(SERVER_LICENSE_FILE), 512 * 1024)?;
    let license = serde_json::from_slice::<ServerLicense>(&license_bytes)
        .map_err(|_| "server.license_invalid")?;
    let pinned =
        verify_server_license(&license, now_unix_ms).map_err(|_| "server.license_invalid")?;
    if pinned.fingerprint().as_str() != license.claims.tls_certificate_sha256 {
        return Err("server.license_invalid");
    }
    Ok(license)
}

fn replace_license_file(server_root: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    replace_license_file_with_backup(server_root, bytes, false)
}

enum ProfileCommitError {
    Rejected,
    Unknown,
}

fn commit_profile_license_update(
    server_root: &Path,
    previous: &ServerLicense,
    next: &ServerLicense,
    commit: impl FnOnce() -> Result<(), ProfileCommitError>,
) -> Result<(), &'static str> {
    let bytes = serde_json::to_vec(next).map_err(|_| "server.profile_update_failed")?;
    // Keep both signed candidates until the DB outcome is known. Explicit repair
    // selects a candidate only after the existing strict DB/license binding check.
    replace_license_file_with_backup(server_root, &bytes, true)?;
    match commit() {
        Ok(()) => {
            let _ = fs::remove_file(server_root.join(format!("{SERVER_LICENSE_FILE}.previous")));
            Ok(())
        }
        Err(ProfileCommitError::Rejected) => {
            commit_selected_license_candidate(
                server_root,
                DesktopServerLicenseSource::Previous,
                previous,
            )
            .map_err(|_| "server.profile_update_recovery_required")?;
            Err("server.profile_update_failed")
        }
        Err(ProfileCommitError::Unknown) => Err("server.profile_update_recovery_required"),
    }
}

fn replace_license_file_with_backup(
    server_root: &Path,
    bytes: &[u8],
    keep_previous: bool,
) -> Result<(), &'static str> {
    let current = server_root.join(SERVER_LICENSE_FILE);
    let next = server_root.join(format!("{SERVER_LICENSE_FILE}.next"));
    let previous = server_root.join(format!("{SERVER_LICENSE_FILE}.previous"));
    if !current.is_file() || bytes.is_empty() || bytes.len() > 512 * 1024 {
        return Err("server.license_candidate_update_failed");
    }
    match fs::remove_file(&next) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("server.license_candidate_update_failed"),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&next)
        .map_err(|_| "server.license_candidate_update_failed")?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "server.license_candidate_update_failed")?;
    drop(file);
    match fs::remove_file(&previous) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("server.license_candidate_update_failed"),
    }
    fs::rename(&current, &previous).map_err(|_| "server.license_candidate_update_failed")?;
    if fs::rename(&next, &current).is_err() {
        let _ = fs::rename(&previous, &current);
        return Err("server.license_candidate_update_failed");
    }
    // The new license is already active. A stale backup is harmless and will be
    // cleaned during the next load, so cleanup must not turn a successful swap
    // into a reported failure that would desynchronize the network rollback.
    if !keep_previous {
        let _ = fs::remove_file(previous);
    }
    Ok(())
}

fn commit_selected_license_candidate(
    server_root: &Path,
    source: DesktopServerLicenseSource,
    selected: &ServerLicense,
) -> Result<(), &'static str> {
    let current = server_root.join(SERVER_LICENSE_FILE);
    let next = server_root.join(format!("{SERVER_LICENSE_FILE}.next"));
    let previous = server_root.join(format!("{SERVER_LICENSE_FILE}.previous"));
    match source {
        DesktopServerLicenseSource::Previous => {
            if previous.is_file() {
                if !license_file_matches(&previous, selected) {
                    return Err("server.runtime_binding_invalid");
                }
                if current.exists() {
                    fs::remove_file(&current).map_err(|_| "server.runtime_material_unavailable")?;
                }
                fs::rename(&previous, &current)
                    .map_err(|_| "server.runtime_material_unavailable")?;
            } else if !license_file_matches(&current, selected) {
                // Idempotent retry is allowed only when another authenticated
                // recovery already committed this exact signed generation.
                return Err("server.runtime_material_unavailable");
            }
        }
        DesktopServerLicenseSource::Current => {
            if !license_file_matches(&current, selected) {
                return Err("server.runtime_binding_invalid");
            }
            if previous.exists() {
                fs::remove_file(&previous).map_err(|_| "server.runtime_material_unavailable")?;
            }
        }
    }
    match fs::remove_file(next) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("server.runtime_material_unavailable"),
    }
    Ok(())
}

fn license_file_matches(path: &Path, selected: &ServerLicense) -> bool {
    bounded_read(path, 512 * 1024)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ServerLicense>(&bytes).ok())
        .is_some_and(|observed| observed == *selected)
}

fn read_sealed(
    path: &Path,
    expected_kind: ServerRuntimeMaterialKind,
) -> Result<ServerRuntimeSealedMaterial, &'static str> {
    let bytes = bounded_read(path, 64 * 1024)?;
    let sealed = ServerRuntimeSealedMaterial::from_bytes(&bytes)
        .map_err(|_| "server.runtime_material_invalid")?;
    if sealed.kind() != expected_kind {
        return Err("server.runtime_material_invalid");
    }
    Ok(sealed)
}

fn bounded_read(path: &Path, max_bytes: u64) -> Result<Vec<u8>, &'static str> {
    let metadata = fs::metadata(path).map_err(|_| "server.runtime_material_unavailable")?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > max_bytes {
        return Err("server.runtime_material_invalid");
    }
    fs::read(path).map_err(|_| "server.runtime_material_unavailable")
}

fn decode_hex<const N: usize>(value: &str) -> Option<[u8; N]> {
    if value.len() != N * 2 {
        return None;
    }
    let mut result = [0_u8; N];
    for (index, pair) in value.as_bytes().chunks_exact(2).enumerate() {
        result[index] = decode_nibble(pair[0])? << 4 | decode_nibble(pair[1])?;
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

fn workspace_ids_match(descriptor_workspace_id: &str, license_workspace_id: &str) -> bool {
    descriptor_workspace_id.len() == 32
        && descriptor_workspace_id == license_workspace_id
        && descriptor_workspace_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temporary_server_root(name: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "yichen-server-material-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn test_license(display_name: &str) -> ServerLicense {
        ServerLicense {
            claims: yichen_contracts::ServerLicenseClaims {
                schema_version: yichen_contracts::SERVER_LICENSE_SCHEMA_VERSION,
                server_id: "1".repeat(32),
                workspace_id: "2".repeat(32),
                display_name: display_name.to_owned(),
                server_public_key: "3".repeat(64),
                tls_server_name: "server.test".to_owned(),
                tls_certificate_der_base64: "AA".to_owned(),
                tls_certificate_sha256: "4".repeat(64),
                candidate_addresses: vec!["https://127.0.0.1:39002".to_owned()],
                registration_path: "/v1/registration".to_owned(),
                created_at_unix_ms: 1,
                expires_at_unix_ms: None,
            },
            signature: "5".repeat(128),
        }
    }

    fn write_license(path: &Path, license: &ServerLicense) {
        fs::write(
            path,
            serde_json::to_vec(license).expect("serialize license"),
        )
        .expect("write license");
    }

    #[test]
    fn read_only_inspection_never_recovers_an_interrupted_license_swap() {
        let root = temporary_server_root("read-only");
        fs::create_dir(&root).expect("server root");
        let current = root.join(SERVER_LICENSE_FILE);
        let previous = root.join(format!("{SERVER_LICENSE_FILE}.previous"));
        fs::write(&previous, b"previous-license").expect("previous license");

        let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(&root, 1)
            .expect("read-only inspection");
        assert_eq!(inspection.condition, DesktopServerRootCondition::Incomplete);
        assert!(!current.exists());
        assert!(previous.is_file());

        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn profile_commit_failure_preserves_a_reloadable_db_bound_candidate() {
        for (label, error) in [
            ("rejected", ProfileCommitError::Rejected),
            ("unknown", ProfileCommitError::Unknown),
        ] {
            let root = temporary_server_root(label);
            fs::create_dir(&root).expect("test root");
            let old = test_license("Old name");
            let new = test_license("New name");
            let current = root.join(SERVER_LICENSE_FILE);
            write_license(&current, &old);
            let unknown = matches!(error, ProfileCommitError::Unknown);
            assert_eq!(
                commit_profile_license_update(&root, &old, &new, || Err(error)),
                Err(if unknown {
                    "server.profile_update_recovery_required"
                } else {
                    "server.profile_update_failed"
                })
            );
            if unknown {
                assert!(license_file_matches(&current, &new));
                assert!(license_file_matches(
                    &root.join(format!("{SERVER_LICENSE_FILE}.previous")),
                    &old
                ));
                let selected = load_explicit_repair_candidate_with(&root, |path| {
                    license_file_matches(path, &old)
                        .then(|| path.to_path_buf())
                        .ok_or("server.runtime_binding_invalid")
                })
                .expect("old DB binding remains recoverable");
                assert!(selected.ends_with(format!("{SERVER_LICENSE_FILE}.previous")));
            } else {
                assert!(license_file_matches(&current, &old));
            }
            fs::remove_dir_all(root).expect("cleanup");
        }
    }

    #[test]
    fn profile_success_reloads_new_name_without_leaving_previous_candidate() {
        let root = temporary_server_root("profile-success");
        fs::create_dir(&root).expect("test root");
        let old = test_license("Old name");
        let new = test_license("New name");
        write_license(&root.join(SERVER_LICENSE_FILE), &old);
        commit_profile_license_update(&root, &old, &new, || Ok(())).expect("commit");
        assert!(license_file_matches(&root.join(SERVER_LICENSE_FILE), &new));
        assert!(
            !root
                .join(format!("{SERVER_LICENSE_FILE}.previous"))
                .exists()
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn absent_primary_root_is_distinct_from_incomplete_material() {
        let root = temporary_server_root("missing");
        let inspection = DesktopServerRuntimeMaterial::inspect_root_read_only(&root, 1)
            .expect("missing inspection");
        assert_eq!(inspection.condition, DesktopServerRootCondition::Missing);
    }

    #[test]
    fn operational_material_rejects_descriptor_license_workspace_mismatch() {
        assert!(workspace_ids_match(&"a".repeat(32), &"a".repeat(32)));
        assert!(!workspace_ids_match(&"a".repeat(32), &"b".repeat(32)));
        assert!(!workspace_ids_match(&"A".repeat(32), &"A".repeat(32)));
    }

    #[test]
    fn explicit_material_recovery_restores_an_interrupted_license_swap() {
        let root = temporary_server_root("explicit-recovery");
        fs::create_dir(&root).expect("server root");
        let current = root.join(SERVER_LICENSE_FILE);
        let next = root.join(format!("{SERVER_LICENSE_FILE}.next"));
        let previous = root.join(format!("{SERVER_LICENSE_FILE}.previous"));
        let committed = test_license("committed-license");
        write_license(&previous, &committed);
        fs::write(&next, b"incomplete-license").expect("next license");

        commit_selected_license_candidate(&root, DesktopServerLicenseSource::Previous, &committed)
            .expect("explicit recovery");
        commit_selected_license_candidate(&root, DesktopServerLicenseSource::Previous, &committed)
            .expect("journal and explicit repair may commit the same generation twice");

        assert!(license_file_matches(&current, &committed));
        assert!(!previous.exists());
        assert!(!next.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn explicit_repair_candidate_selects_previous_without_mutating_swap() {
        let root = temporary_server_root("candidate-read-only");
        fs::create_dir(&root).expect("server root");
        let next = root.join(format!("{SERVER_LICENSE_FILE}.next"));
        let previous = root.join(format!("{SERVER_LICENSE_FILE}.previous"));
        fs::write(&previous, b"last-committed").expect("previous license");
        fs::write(&next, b"uncommitted-next").expect("next license");

        let selected = load_explicit_repair_candidate_with(&root, |path| {
            (fs::read(path).ok().as_deref() == Some(b"last-committed"))
                .then(|| path.to_path_buf())
                .ok_or("invalid")
        })
        .expect("valid previous candidate");
        assert_eq!(selected, previous);
        assert_eq!(
            fs::read(&previous).expect("previous retained"),
            b"last-committed"
        );
        assert_eq!(fs::read(&next).expect("next retained"), b"uncommitted-next");
        assert!(!root.join(SERVER_LICENSE_FILE).exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn explicit_recovery_replaces_corrupt_current_with_valid_previous_candidate() {
        let root = temporary_server_root("corrupt-current");
        fs::create_dir(&root).expect("server root");
        let current = root.join(SERVER_LICENSE_FILE);
        let previous = root.join(format!("{SERVER_LICENSE_FILE}.previous"));
        fs::write(&current, b"corrupt-current").expect("current license");
        let committed = test_license("last-committed");
        write_license(&previous, &committed);

        let selected = load_explicit_repair_candidate_with(&root, |path| {
            license_file_matches(path, &committed)
                .then(|| path.to_path_buf())
                .ok_or("invalid")
        })
        .expect("valid previous candidate");
        assert_eq!(selected, previous);
        commit_selected_license_candidate(&root, DesktopServerLicenseSource::Previous, &committed)
            .expect("recover previous");
        assert!(license_file_matches(&current, &committed));
        assert!(!previous.exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn invalid_previous_falls_back_and_commit_preserves_valid_current() {
        let root = temporary_server_root("candidate-fallback");
        fs::create_dir(&root).expect("server root");
        let current = root.join(SERVER_LICENSE_FILE);
        let previous = root.join(format!("{SERVER_LICENSE_FILE}.previous"));
        fs::write(&previous, b"corrupt-previous").expect("previous license");
        let committed = test_license("valid-current");
        write_license(&current, &committed);

        let selected = load_explicit_repair_candidate_with(&root, |path| {
            license_file_matches(path, &committed)
                .then(|| path.to_path_buf())
                .ok_or("invalid")
        })
        .expect("current fallback");
        assert_eq!(selected, current);
        commit_selected_license_candidate(&root, DesktopServerLicenseSource::Current, &committed)
            .expect("commit verified current");
        assert!(!previous.exists());
        assert!(license_file_matches(&current, &committed));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn invalid_previous_and_current_fail_without_mutating_swap() {
        let root = temporary_server_root("candidate-both-invalid");
        fs::create_dir(&root).expect("server root");
        let current = root.join(SERVER_LICENSE_FILE);
        let previous = root.join(format!("{SERVER_LICENSE_FILE}.previous"));
        fs::write(&previous, b"bad-previous").expect("previous license");
        fs::write(&current, b"bad-current").expect("current license");

        assert_eq!(
            load_explicit_repair_candidate_with::<()>(&root, |_| Err("invalid")),
            Err("invalid")
        );
        assert_eq!(
            fs::read(previous).expect("previous retained"),
            b"bad-previous"
        );
        assert_eq!(fs::read(current).expect("current retained"), b"bad-current");
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn database_binding_rejection_falls_through_from_previous_to_current() {
        let candidates = vec!["previous", "current"];
        let (selected, binding) = select_first_bound_repair_candidate(candidates, |candidate| {
            if *candidate == "current" {
                Ok("owner-bound")
            } else {
                Err("server.runtime_binding_invalid")
            }
        })
        .expect("current database binding");
        assert_eq!(selected, "current");
        assert_eq!(binding, "owner-bound");
    }

    #[test]
    fn valid_previous_database_binding_remains_first_choice() {
        let candidates = vec!["previous", "current"];
        let (selected, _) = select_first_bound_repair_candidate(candidates, |_| Ok("owner-bound"))
            .expect("previous database binding");
        assert_eq!(selected, "previous");
    }

    #[test]
    fn post_journal_current_generation_must_be_reloaded_before_outer_repair() {
        let root = temporary_server_root("post-journal-current");
        fs::create_dir(&root).expect("server root");
        let current = root.join(SERVER_LICENSE_FILE);
        let before_journal = test_license("before-journal");
        let after_journal = test_license("after-journal-reissue");
        write_license(&current, &after_journal);

        assert_eq!(
            commit_selected_license_candidate(
                &root,
                DesktopServerLicenseSource::Current,
                &before_journal,
            ),
            Err("server.runtime_binding_invalid")
        );
        commit_selected_license_candidate(
            &root,
            DesktopServerLicenseSource::Current,
            &after_journal,
        )
        .expect("reloaded current generation commits");
        assert!(license_file_matches(&current, &after_journal));
        fs::remove_dir_all(root).expect("cleanup");
    }
}
