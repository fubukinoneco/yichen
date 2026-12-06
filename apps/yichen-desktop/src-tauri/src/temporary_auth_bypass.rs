use std::fs;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, IdentityAuthPhase, IdentityAuthStatus,
    IdentityAuthStatusRequest, IdentityBackupConfirmRequest, IdentityCreateRequest,
    IdentityLoginRequest, TraceContext,
};
use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_platform_windows::WindowsProtectedSecretStore;
use yichen_runtime::{DataRootLayout, DataRootLocation};

use crate::auth::{
    DesktopIdentityState, IDENTITY_CONFIRM_BACKUP_COMMAND, IDENTITY_CREATE_COMMAND,
    IDENTITY_LOGIN_COMMAND, IDENTITY_STATUS_COMMAND,
};
use crate::ipc;

const ENABLE_ENV: &str = "YICHEN_LOCAL_TEST_TEMPORARY_AUTH_BYPASS";
const CLEANUP_ENV: &str = "YICHEN_LOCAL_TEST_TEMPORARY_AUTH_CREDENTIAL_CLEANUP";
const CANDIDATE_MANIFEST: &str = "yichen-release-manifest.json";
const LOCAL_TEST_MARKER: &str = "LOCAL-TEST.txt";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

pub(crate) fn local_test_candidate_enabled(data_root: &DataRootLayout) -> bool {
    std::env::var(ENABLE_ENV).ok().as_deref() == Some("1")
        && data_root.data_root() == data_root.program_root().join("data")
        && require_local_test_candidate(data_root).is_ok()
}

#[derive(Deserialize)]
struct CandidateManifest {
    distribution: String,
    #[serde(default)]
    temporary_auth_bypass_capable: bool,
}

pub(crate) enum StartupAction {
    Continue,
    ExitSuccess,
}

pub(crate) fn apply_requested(
    identity: &DesktopIdentityState,
    data_root: &DataRootLayout,
) -> Result<StartupAction, &'static str> {
    let enabled = std::env::var(ENABLE_ENV).ok().as_deref() == Some("1");
    let cleanup = std::env::var(CLEANUP_ENV).ok().as_deref() == Some("1");
    if !enabled && !cleanup {
        return Ok(StartupAction::Continue);
    }
    if enabled && cleanup {
        return Err("identity.temporary_auth_conflicting_operation");
    }
    require_local_test_candidate(data_root)?;

    let scope = local_test_scope(data_root);
    let account_name = format!("local-test-{}", &scope[..16]);
    let secret_reference = local_test_secret_reference(&scope)?;
    let status = identity_status(identity)?;

    if cleanup {
        require_empty_identity_registry_for_cleanup(status.identity_count)?;
        return match WindowsProtectedSecretStore::new().delete(&secret_reference) {
            Ok(()) => Ok(StartupAction::ExitSuccess),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => {
                Ok(StartupAction::ExitSuccess)
            }
            Err(_) => Err("identity.temporary_auth_secret_cleanup_failed"),
        };
    }

    if status.phase == IdentityAuthPhase::Authenticated {
        return Ok(StartupAction::Continue);
    }
    if status.identity_count == 0 {
        let passphrase = load_or_create_passphrase(&secret_reference, true)?;
        create_and_confirm(identity, account_name, passphrase)?;
    } else {
        let matching_identity = status.identity_count == 1
            && status.identities.len() == 1
            && status.identities[0].account_name == account_name;
        if !matching_identity {
            return Err("identity.temporary_auth_existing_identity_refused");
        }
        let passphrase = load_or_create_passphrase(&secret_reference, false)?;
        login_and_confirm_if_required(identity, account_name, passphrase)?;
    }
    Ok(StartupAction::Continue)
}

fn require_local_test_candidate(data_root: &DataRootLayout) -> Result<(), &'static str> {
    if data_root.location() != DataRootLocation::PortableAdjacent
        || !data_root.program_root().join(LOCAL_TEST_MARKER).is_file()
    {
        return Err("identity.temporary_auth_local_candidate_required");
    }
    let manifest_path = data_root.program_root().join(CANDIDATE_MANIFEST);
    let metadata = fs::metadata(&manifest_path)
        .map_err(|_| "identity.temporary_auth_candidate_manifest_missing")?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return Err("identity.temporary_auth_candidate_manifest_invalid");
    }
    let manifest_bytes = fs::read(manifest_path)
        .map_err(|_| "identity.temporary_auth_candidate_manifest_invalid")?;
    let manifest_bytes = manifest_bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&manifest_bytes);
    let manifest: CandidateManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|_| "identity.temporary_auth_candidate_manifest_invalid")?;
    if manifest.distribution != "portable-test-candidate" || !manifest.temporary_auth_bypass_capable
    {
        return Err("identity.temporary_auth_candidate_not_capable");
    }
    Ok(())
}

fn local_test_scope(data_root: &DataRootLayout) -> String {
    let normalized = data_root.data_root().to_string_lossy().to_ascii_lowercase();
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

fn local_test_secret_reference(scope: &str) -> Result<ProtectedSecretRef, &'static str> {
    ProtectedSecretRef::new(format!("localtestauth.{scope}"))
        .map_err(|_| "identity.temporary_auth_reference_invalid")
}

fn require_empty_identity_registry_for_cleanup(identity_count: u32) -> Result<(), &'static str> {
    if identity_count == 0 {
        Ok(())
    } else {
        Err("identity.temporary_auth_cleanup_existing_identity_refused")
    }
}

fn load_or_create_passphrase(
    reference: &ProtectedSecretRef,
    allow_create: bool,
) -> Result<String, &'static str> {
    let store = WindowsProtectedSecretStore::new();
    let secret = match store.load(reference) {
        Ok(secret) => secret,
        Err(error) if allow_create && error.kind() == ProtectedSecretStoreErrorKind::NotFound => {
            let passphrase =
                ipc::random_hex(32).map_err(|_| "identity.temporary_auth_random_unavailable")?;
            let secret = SecretBytes::from_bytes(passphrase.into_bytes())
                .map_err(|_| "identity.temporary_auth_random_unavailable")?;
            match store.store_new(reference, &secret) {
                Ok(()) => secret,
                Err(error) if error.kind() == ProtectedSecretStoreErrorKind::AlreadyExists => store
                    .load(reference)
                    .map_err(|_| "identity.temporary_auth_secret_unavailable")?,
                Err(_) => return Err("identity.temporary_auth_secret_unavailable"),
            }
        }
        Err(_) => return Err("identity.temporary_auth_secret_unavailable"),
    };
    String::from_utf8(secret.expose().to_vec())
        .map_err(|_| "identity.temporary_auth_secret_invalid")
}

fn identity_status(identity: &DesktopIdentityState) -> Result<IdentityAuthStatus, &'static str> {
    let response = identity.handle_status(command(
        "local-test-auth-status",
        IDENTITY_STATUS_COMMAND,
        IdentityAuthStatusRequest {},
    )?)?;
    match response.outcome {
        CommandOutcome::Succeeded { data } => Ok(data),
        CommandOutcome::Failed { .. } => Err("identity.temporary_auth_status_failed"),
    }
}

fn create_and_confirm(
    identity: &DesktopIdentityState,
    account_name: String,
    passphrase: String,
) -> Result<(), &'static str> {
    let preparation = identity.prepare_create(command(
        "local-test-auth-create",
        IDENTITY_CREATE_COMMAND,
        IdentityCreateRequest {
            account_name,
            display_name: "YiChen Local Test".to_owned(),
            device_name: "Local Test Candidate".to_owned(),
            passphrase,
        },
    )?)?;
    let response = crate::publish_fresh_startup_identity(identity, preparation)?;
    match response.outcome {
        CommandOutcome::Succeeded { data }
            if data.status.phase == IdentityAuthPhase::BackupConfirmationRequired =>
        {
            confirm_backup(identity)
        }
        CommandOutcome::Succeeded { data }
            if data.status.phase == IdentityAuthPhase::Authenticated =>
        {
            Ok(())
        }
        CommandOutcome::Succeeded { .. } | CommandOutcome::Failed { .. } => {
            Err("identity.temporary_auth_create_failed")
        }
    }
}

fn login_and_confirm_if_required(
    identity: &DesktopIdentityState,
    account_name: String,
    passphrase: String,
) -> Result<(), &'static str> {
    let preparation = identity.prepare_login(command(
        "local-test-auth-login",
        IDENTITY_LOGIN_COMMAND,
        IdentityLoginRequest {
            account_name,
            passphrase,
        },
    )?)?;
    let response = crate::publish_fresh_startup_identity(identity, preparation)?;
    match response.outcome {
        CommandOutcome::Succeeded { data }
            if data.status.phase == IdentityAuthPhase::Authenticated =>
        {
            Ok(())
        }
        CommandOutcome::Succeeded { data }
            if data.status.phase == IdentityAuthPhase::BackupConfirmationRequired =>
        {
            confirm_backup(identity)
        }
        CommandOutcome::Succeeded { .. } | CommandOutcome::Failed { .. } => {
            Err("identity.temporary_auth_login_failed")
        }
    }
}

fn confirm_backup(identity: &DesktopIdentityState) -> Result<(), &'static str> {
    let response = identity.handle_confirm_backup(command(
        "local-test-auth-confirm",
        IDENTITY_CONFIRM_BACKUP_COMMAND,
        IdentityBackupConfirmRequest {},
    )?)?;
    match response.outcome {
        CommandOutcome::Succeeded { data }
            if data.status.phase == IdentityAuthPhase::Authenticated =>
        {
            Ok(())
        }
        CommandOutcome::Succeeded { .. } | CommandOutcome::Failed { .. } => {
            Err("identity.temporary_auth_confirmation_failed")
        }
    }
}

fn command<T>(
    command_id: &str,
    command_name: &str,
    payload: T,
) -> Result<CommandEnvelope<T>, &'static str> {
    let trace = TraceContext::root(
        ipc::random_hex(16).map_err(|_| "identity.temporary_auth_trace_unavailable")?,
        ipc::random_hex(8).map_err(|_| "identity.temporary_auth_trace_unavailable")?,
    )
    .map_err(|_| "identity.temporary_auth_trace_unavailable")?;
    CommandEnvelope::new(trace, command_id, command_name, payload)
        .map_err(|_| "identity.temporary_auth_request_invalid")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    struct TestCandidate {
        root: std::path::PathBuf,
        executable: std::path::PathBuf,
    }

    impl TestCandidate {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-temporary-auth-{}",
                ipc::random_hex(8).expect("random fixture suffix")
            ));
            fs::create_dir_all(&root).expect("create fixture root");
            let executable = root.join("yichen.exe");
            fs::write(&executable, b"fixture").expect("write executable fixture");
            Self { root, executable }
        }

        fn layout(&self) -> DataRootLayout {
            DataRootLayout::initialize(&self.executable, None).expect("fixture data root")
        }

        fn write_manifest(&self, capable: bool) {
            fs::write(
                self.root.join(CANDIDATE_MANIFEST),
                format!(
                    "{{\"distribution\":\"portable-test-candidate\",\"temporary_auth_bypass_capable\":{capable}}}"
                ),
            )
            .expect("write fixture manifest");
        }
    }

    impl Drop for TestCandidate {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn gate_requires_local_marker_and_capable_manifest() {
        let candidate = TestCandidate::new();
        let layout = candidate.layout();
        candidate.write_manifest(true);
        assert_eq!(
            require_local_test_candidate(&layout),
            Err("identity.temporary_auth_local_candidate_required")
        );

        fs::write(candidate.root.join(LOCAL_TEST_MARKER), b"local test")
            .expect("write local marker");
        assert!(require_local_test_candidate(&layout).is_ok());

        candidate.write_manifest(false);
        assert_eq!(
            require_local_test_candidate(&layout),
            Err("identity.temporary_auth_candidate_not_capable")
        );
    }

    #[test]
    fn gate_accepts_legacy_utf8_bom_manifest() {
        let candidate = TestCandidate::new();
        let layout = candidate.layout();
        fs::write(candidate.root.join(LOCAL_TEST_MARKER), b"local test")
            .expect("write local marker");
        let mut manifest = b"\xef\xbb\xbf".to_vec();
        manifest.extend_from_slice(
            b"{\"distribution\":\"portable-test-candidate\",\"temporary_auth_bypass_capable\":true}",
        );
        fs::write(candidate.root.join(CANDIDATE_MANIFEST), manifest)
            .expect("write legacy manifest");

        assert!(require_local_test_candidate(&layout).is_ok());
    }

    #[test]
    fn gate_rejects_external_data_root() {
        let candidate = TestCandidate::new();
        candidate.write_manifest(true);
        fs::write(candidate.root.join(LOCAL_TEST_MARKER), b"local test")
            .expect("write local marker");
        let external = candidate.root.join("external-data");
        let layout = DataRootLayout::initialize(&candidate.executable, Some(&external))
            .expect("external fixture data root");
        assert_eq!(
            require_local_test_candidate(&layout),
            Err("identity.temporary_auth_local_candidate_required")
        );
    }

    #[test]
    fn scope_is_stable_and_does_not_contain_the_path() {
        let candidate = TestCandidate::new();
        let layout = candidate.layout();
        let first = local_test_scope(&layout);
        assert_eq!(first, local_test_scope(&layout));
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert!(!first.contains(Path::new(layout.data_root()).to_string_lossy().as_ref()));
    }

    #[test]
    fn credential_target_is_bound_to_the_local_root() {
        let first_candidate = TestCandidate::new();
        let second_candidate = TestCandidate::new();
        let first = local_test_secret_reference(&local_test_scope(&first_candidate.layout()))
            .expect("first credential reference");
        let second = local_test_secret_reference(&local_test_scope(&second_candidate.layout()))
            .expect("second credential reference");
        assert_ne!(first.as_str(), second.as_str());
        assert!(first.as_str().starts_with("localtestauth."));
        assert!(second.as_str().starts_with("localtestauth."));
    }

    #[test]
    fn credential_cleanup_refuses_any_existing_identity() {
        assert!(require_empty_identity_registry_for_cleanup(0).is_ok());
        assert_eq!(
            require_empty_identity_registry_for_cleanup(1),
            Err("identity.temporary_auth_cleanup_existing_identity_refused")
        );
        assert_eq!(
            require_empty_identity_registry_for_cleanup(u32::MAX),
            Err("identity.temporary_auth_cleanup_existing_identity_refused")
        );
    }
}
