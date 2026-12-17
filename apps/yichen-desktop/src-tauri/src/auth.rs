use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};

use sha2::{Digest, Sha256};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    IdentityAuthPhase, IdentityAuthResult, IdentityAuthSessionKind, IdentityAuthStatus,
    IdentityAuthStatusRequest, IdentityBackupConfirmRequest, IdentityCreateRequest,
    IdentityDefaultReference, IdentityImportRequest, IdentityLoginRequest, IdentityLogoutRequest,
    IdentitySetupState, Retryability, TraceContext,
};
use yichen_identity::{
    DeviceRegistrationErrorKind, DeviceRegistrationService, DeviceType,
    FormalIdentityPackageService, IdentityLocalProfile, IdentityPackageErrorKind,
    IdentityProfileErrorKind, IdentityProfileService, LocalIdentityRecord, LocalIdentityRegistry,
    LocalIdentityRegistryErrorKind, LocalIdentityRegistryService, PersonIdentity,
    ProtectedSecretStore, ProvisionedFormalIdentityPackage, ProvisionedIdentityProfile,
    ProvisionedRegisteredDevice, RegisteredDevice, SecretInput, UnlockedFormalIdentity,
};
use yichen_platform_windows::{WindowsProtectedSecretStore, current_hardware_fingerprint};
use yichen_postgres_runtime::WorkspaceDatabaseKey;
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::ipc::{self, random_hex, unix_time_ms};

pub const IDENTITY_STATUS_COMMAND: &str = "identity.auth_status";
pub const IDENTITY_CREATE_COMMAND: &str = "identity.create";
pub const IDENTITY_IMPORT_COMMAND: &str = "identity.import";
pub const IDENTITY_LOGIN_COMMAND: &str = "identity.login";
pub const IDENTITY_CONFIRM_BACKUP_COMMAND: &str = "identity.confirm_backup";
pub const IDENTITY_LOGOUT_COMMAND: &str = "identity.logout";

const FORMAL_IDENTITY_PACKAGE_FILE: &str = "formal.yid";

struct PendingIdentityPackage {
    path: PathBuf,
    active: bool,
}

impl PendingIdentityPackage {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn rollback(&mut self) -> Result<(), &'static str> {
        if !self.active {
            return Ok(());
        }
        match fs::remove_file(&self.path) {
            Ok(()) => self.active = false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.active = false,
            Err(_) => return Err("identity.provisioning_rollback_failed"),
        }
        Ok(())
    }

    fn transferred(mut self) {
        self.active = false;
    }
}

impl Drop for PendingIdentityPackage {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct IdentityProvisioningGuard<'a> {
    pending_package: Option<PendingIdentityPackage>,
    profile: Option<ProvisionedIdentityProfile>,
    package: Option<ProvisionedFormalIdentityPackage>,
    device: Option<ProvisionedRegisteredDevice<'a>>,
}

impl<'a> IdentityProvisioningGuard<'a> {
    const fn new() -> Self {
        Self {
            pending_package: None,
            profile: None,
            package: None,
            device: None,
        }
    }

    fn rollback(&mut self) -> Result<(), &'static str> {
        let mut failed = false;
        if let Some(device) = self.device.take()
            && device.rollback().is_err()
        {
            failed = true;
        }
        if let Some(package) = self.package.take()
            && package.rollback().is_err()
        {
            failed = true;
        }
        if let Some(profile) = self.profile.take()
            && profile.rollback().is_err()
        {
            failed = true;
        }
        if let Some(mut pending) = self.pending_package.take()
            && pending.rollback().is_err()
        {
            failed = true;
        }
        if failed {
            Err("identity.provisioning_rollback_failed")
        } else {
            Ok(())
        }
    }

    fn commit(&mut self) -> (RegisteredDevice, IdentityLocalProfile, PathBuf, bool) {
        debug_assert!(self.pending_package.is_none());
        let device = self.device.take().expect("provisioning device is present");
        let device_created = device.was_created();
        let device = device.commit();
        let profile = self
            .profile
            .take()
            .expect("provisioning profile is present")
            .commit();
        let package_path = self
            .package
            .take()
            .expect("provisioning package is present")
            .commit();
        (device, profile, package_path, device_created)
    }
}

impl Drop for IdentityProvisioningGuard<'_> {
    fn drop(&mut self) {
        let _ = self.rollback();
    }
}

struct FormalSession {
    epoch: String,
    // Kept only for the authenticated process lifetime so interconnect requests can be rooted in
    // the formal person identity. Dropping the session drops the signing key material.
    root_identity: UnlockedFormalIdentity,
    formal_package_fingerprint: [u8; 32],
    identity: PersonIdentity,
    device: RegisteredDevice,
    profile: IdentityLocalProfile,
    backup_confirmation_required: bool,
    // Kept only inside the protected Rust identity host until the first
    // installation-root credential verifier is durably registered. SecretInput
    // zeroizes its bytes on drop and is never projected through IPC or logs.
    pending_governance_passphrase: Arc<Mutex<Option<SecretInput>>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedBrowserContext {
    pub person_id: String,
    pub device_id: String,
    pub identity_directory: PathBuf,
}

pub(crate) enum IdentityAuthPreparation {
    Rejected(CommandResponseEnvelope<IdentityAuthResult>),
    Prepared(PreparedIdentityAuth),
}

// A process-local candidate owns keys, not a second identity or a rollback of durable provisioning.
pub(crate) struct PreparedIdentityAuth {
    owner: Arc<()>,
    session: FormalSession,
    response: CommandResponseEnvelope<IdentityAuthResult>,
}

pub(crate) struct IdentityPublicationGuard<'a> {
    session: MutexGuard<'a, Option<FormalSession>>,
    _admission: RwLockWriteGuard<'a, ()>,
    _operation: MutexGuard<'a, ()>,
    epoch: String,
    response: Option<CommandResponseEnvelope<IdentityAuthResult>>,
    committed: bool,
}

impl IdentityPublicationGuard<'_> {
    pub(crate) fn finish(
        mut self,
        transition_result: Result<(), &'static str>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        transition_result?;
        let response = self.response.take().expect("prepared response is present");
        self.committed = true;
        Ok(response)
    }
}

impl Drop for IdentityPublicationGuard<'_> {
    fn drop(&mut self) {
        if !self.committed
            && self
                .session
                .as_ref()
                .is_some_and(|session| session.epoch == self.epoch)
        {
            *self.session = None;
        }
    }
}

pub(crate) struct IdentityLogoutAttempt {
    pub(crate) trace_id: String,
    pub(crate) previous_person: Option<String>,
    pub(crate) response: Result<CommandResponseEnvelope<IdentityAuthStatus>, &'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthenticatedNativeIdentityContext {
    pub owner_person_id: String,
    pub native_principal_id: String,
    pub device_id: String,
    pub account_name: String,
    pub display_name: String,
    pub personal_workspace_id: String,
}

#[derive(Clone)]
pub(crate) struct AuthenticatedInterconnectScope {
    pub epoch: String,
    pub native: AuthenticatedNativeIdentityContext,
    pub profile: IdentityLocalProfile,
    pub identity_public_key: String,
    pub device_public_key: String,
}

/// A bounded native-owner transaction may finish before logout revokes its
/// captured identity. It never retains the identity session or signing keys.
pub(crate) struct NativeInterconnectCommitGuard<'a> {
    _admission: RwLockReadGuard<'a, ()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeLoginReauthPurpose {
    MemoryMaintenance,
    BusinessSave,
    NotebookSave,
    WorkModeSwitch,
    RepairMaintenance,
    RepairRestore,
    RepairMemoryRestore,
    RepairStructure,
}

const NATIVE_LOGIN_REAUTH_TTL_MS: u64 = 5 * 60 * 1_000;

/// Process-local evidence, not a browser DTO or a second authenticated session.
/// Only the fixed-package unlock below can construct it.
pub(crate) struct NativeLoginReauthProof {
    owner: Arc<()>,
    scope: AuthenticatedInterconnectScope,
    purpose: NativeLoginReauthPurpose,
    proposal_id: String,
    candidate_sha256: String,
    receipt_id: String,
    issued_at_unix_ms: u64,
    expires_at_unix_ms: u64,
}

impl NativeLoginReauthProof {
    pub(crate) fn scope(&self) -> &AuthenticatedInterconnectScope { &self.scope }
    pub(crate) fn receipt_id(&self) -> &str { &self.receipt_id }
    pub(crate) fn issued_at_unix_ms(&self) -> u64 { self.issued_at_unix_ms }
    pub(crate) fn expires_at_unix_ms(&self) -> u64 { self.expires_at_unix_ms }

    pub(crate) fn validate_for(
        &self,
        identity: &DesktopIdentityState,
        purpose: NativeLoginReauthPurpose,
        proposal_id: &str,
        candidate_sha256: &str,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        if !Arc::ptr_eq(&self.owner, &identity.publication_owner)
            || self.purpose != purpose || self.proposal_id != proposal_id
            || self.candidate_sha256 != candidate_sha256
            || now_ms < self.issued_at_unix_ms || now_ms >= self.expires_at_unix_ms
        {
            return Err("identity.reauth_context_changed");
        }
        identity.check_native_reauth_scope(&self.scope)
    }
}

pub struct DesktopIdentityState {
    data_root: DataRootLayout,
    secret_store: Box<dyn ProtectedSecretStore>,
    // Initial device metadata only; login and reuse rely on the signed license and device key.
    hardware_fingerprint: Option<String>,
    publication_owner: Arc<()>,
    operation_lock: Mutex<()>,
    interconnect_commit_admission: RwLock<()>,
    session: Mutex<Option<FormalSession>>,
}

impl DesktopIdentityState {
    pub fn new(data_root: DataRootLayout) -> Self {
        Self::new_with_secret_store(data_root, Box::new(WindowsProtectedSecretStore::new()))
    }

    fn new_with_secret_store(
        data_root: DataRootLayout,
        secret_store: Box<dyn ProtectedSecretStore>,
    ) -> Self {
        Self {
            data_root,
            secret_store,
            hardware_fingerprint: current_hardware_fingerprint().map_or_else(
                |_| {
                    eprintln!("YICHEN-IDENTITY-HARDWARE-FINGERPRINT-UNAVAILABLE");
                    None
                },
                Some,
            ),
            publication_owner: Arc::new(()),
            operation_lock: Mutex::new(()),
            interconnect_commit_admission: RwLock::new(()),
            session: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        data_root: DataRootLayout,
        hardware_fingerprint: impl Into<String>,
    ) -> Self {
        let mut state = Self::new(data_root);
        state.hardware_fingerprint = Some(hardware_fingerprint.into());
        state
    }

    #[cfg(test)]
    pub(crate) fn new_with_secret_store_for_test(
        data_root: DataRootLayout,
        hardware_fingerprint: impl Into<String>,
        secret_store: Box<dyn ProtectedSecretStore>,
    ) -> Self {
        let mut state = Self::new_with_secret_store(data_root, secret_store);
        state.hardware_fingerprint = Some(hardware_fingerprint.into());
        state
    }

    pub fn authenticated_layout_directory(&self) -> Result<Option<PathBuf>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| session.profile.paths().layout_directory().to_path_buf()))
    }

    pub fn authenticated_workspace_database_context(
        &self,
    ) -> Result<Option<(String, String)>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| {
                (
                    session.identity.person_id().as_str().to_owned(),
                    session.profile.workspace_database_key().to_owned(),
                )
            }))
    }

    pub fn authenticated_component_context(
        &self,
    ) -> Result<Option<(String, String)>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| {
                (
                    session.identity.person_id().as_str().to_owned(),
                    session.profile.personal_workspace_id().to_owned(),
                )
            }))
    }

    pub fn authenticated_browser_context(
        &self,
    ) -> Result<Option<AuthenticatedBrowserContext>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| AuthenticatedBrowserContext {
                person_id: session.identity.person_id().as_str().to_owned(),
                device_id: session.device.license().device_id().as_str().to_owned(),
                identity_directory: session.profile.paths().identity_directory().to_path_buf(),
            }))
    }

    pub(crate) fn authenticated_native_identity_context(
        &self,
    ) -> Result<Option<AuthenticatedNativeIdentityContext>, &'static str> {
        self.session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| {
                let owner_person_id = session.identity.person_id().as_str().to_owned();
                let device_id = session.device.license().device_id().as_str().to_owned();
                Ok(AuthenticatedNativeIdentityContext {
                    native_principal_id: native_device_principal_id(&owner_person_id, &device_id)?,
                    owner_person_id,
                    device_id,
                    account_name: session.identity.account_name().to_owned(),
                    display_name: session.identity.display_name().to_owned(),
                    personal_workspace_id: session.profile.personal_workspace_id().to_owned(),
                })
            })
            .transpose()
    }

    pub(crate) fn with_pending_governance_passphrase<T>(
        &self,
        expected_native_principal_id: &str,
        operation: impl FnOnce(&SecretInput) -> Result<T, &'static str>,
    ) -> Result<Option<T>, &'static str> {
        // Keep logout ordered after the durable bootstrap, without retaining
        // the session mutex that an unrelated PDI commit must briefly inspect.
        let _admission = self.interconnect_commit_admission.read()
            .map_err(|_| "identity.commit_admission_unavailable")?;
        let pending = {
            let session = self.session()?;
            let Some(active) = session.as_ref() else {
                return Ok(None);
            };
            if active.backup_confirmation_required {
                return Ok(None);
            }
            let owner_person_id = active.identity.person_id().as_str();
            let device_id = active.device.license().device_id().as_str();
            if native_device_principal_id(owner_person_id, device_id)? != expected_native_principal_id {
                return Err("identity.native_principal_mismatch");
            }
            Arc::clone(&active.pending_governance_passphrase)
        };
        let mut pending = pending.lock().map_err(|_| "identity.session_unavailable")?;
        let Some(passphrase) = pending.as_ref() else {
            return Ok(None);
        };
        let result = operation(passphrase)?;
        *pending = None;
        Ok(Some(result))
    }

    pub(crate) fn discard_pending_governance_passphrase(
        &self,
        expected_native_principal_id: &str,
    ) -> Result<(), &'static str> {
        let _admission = self.interconnect_commit_admission.read()
            .map_err(|_| "identity.commit_admission_unavailable")?;
        let pending = {
            let session = self.session()?;
            let Some(active) = session.as_ref() else {
                return Ok(());
            };
            let owner_person_id = active.identity.person_id().as_str();
            let device_id = active.device.license().device_id().as_str();
            if native_device_principal_id(owner_person_id, device_id)? != expected_native_principal_id {
                return Err("identity.native_principal_mismatch");
            }
            Arc::clone(&active.pending_governance_passphrase)
        };
        *pending.lock().map_err(|_| "identity.session_unavailable")? = None;
        Ok(())
    }

    pub fn authenticated_interconnect_profile(
        &self,
    ) -> Result<Option<IdentityLocalProfile>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| session.profile.clone()))
    }

    pub(crate) fn authenticated_interconnect_scope(
        &self,
    ) -> Result<Option<AuthenticatedInterconnectScope>, &'static str> {
        let session = self.session()?;
        Self::interconnect_scope(&session)
    }

    // Low-priority native callbacks must never wait on identity publication
    // or logout while the managed sidecar pipe is borrowed.
    pub(crate) fn try_authenticated_interconnect_scope(
        &self,
    ) -> Result<Option<AuthenticatedInterconnectScope>, &'static str> {
        let session = self.session.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "identity.session_busy",
            TryLockError::Poisoned(_) => "identity.session_unavailable",
        })?;
        Self::interconnect_scope(&session)
    }

    fn interconnect_scope(session: &Option<FormalSession>)
        -> Result<Option<AuthenticatedInterconnectScope>, &'static str>
    {
        session
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| {
                let owner_person_id = session.identity.person_id().as_str().to_owned();
                let device_id = session.device.license().device_id().as_str().to_owned();
                Ok(AuthenticatedInterconnectScope {
                    epoch: session.epoch.clone(),
                    native: AuthenticatedNativeIdentityContext {
                        native_principal_id: native_device_principal_id(
                            &owner_person_id,
                            &device_id,
                        )?,
                        owner_person_id,
                        device_id,
                        account_name: session.identity.account_name().to_owned(),
                        display_name: session.identity.display_name().to_owned(),
                        personal_workspace_id: session.profile.personal_workspace_id().to_owned(),
                    },
                    profile: session.profile.clone(),
                    identity_public_key: hex::encode(
                        session
                            .root_identity
                            .identity()
                            .identity_public_key()
                            .as_bytes(),
                    ),
                    device_public_key: hex::encode(
                        session.device.license().device_public_key().as_bytes(),
                    ),
                })
            })
            .transpose()
    }

    pub(crate) fn authenticated_governance_retirement_scope(
        &self,
    ) -> Result<Option<(AuthenticatedInterconnectScope, PathBuf)>, &'static str> {
        Ok(self.authenticated_interconnect_scope()?.map(|scope| {
            let root = self.data_root.directory(DataDirectory::BeichenSidecar)
                .join(&scope.native.owner_person_id)
                .join("runtime_state/beichen_hub/governance/credential-retirements")
                .join(&scope.native.device_id);
            (scope, root)
        }))
    }

    pub(crate) fn check_interconnect_scope(
        &self,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        self.with_current_interconnect_scope(scope, |_| Ok(()))
    }

    pub(crate) fn read_formal_identity_export(
        &self,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<Vec<u8>, &'static str> {
        let (source, fingerprint) = {
            let session = self.session()?;
            let active = session
                .as_ref()
                .filter(|active| session_matches_interconnect_scope(active, scope))
                .ok_or("remote.request_context_changed")?;
            (
                active
                    .profile
                    .paths()
                    .identity_directory()
                    .join(FORMAL_IDENTITY_PACKAGE_FILE),
                active.formal_package_fingerprint,
            )
        };
        let metadata =
            fs::symlink_metadata(&source).map_err(|_| "identity.package_storage_unavailable")?;
        if !metadata.is_file() || !source.canonicalize().is_ok_and(|resolved| resolved == source) {
            return Err("identity.package_invalid");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err("identity.package_invalid");
            }
        }
        FormalIdentityPackageService::new()
            .read_verified_copy(&source, &fingerprint)
            .map_err(|error| map_package_error(error.kind()).code)
    }

    pub(crate) fn check_native_reauth_scope(
        &self,
        expected: &AuthenticatedInterconnectScope,
    ) -> Result<(), &'static str> {
        let current = self.authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if current.epoch != expected.epoch || current.native != expected.native
            || current.profile != expected.profile
            || current.identity_public_key != expected.identity_public_key
            || current.device_public_key != expected.device_public_key
        {
            return Err("identity.reauth_context_changed");
        }
        Ok(())
    }

    pub(crate) fn reauthenticate_native_login(
        &self,
        scope: &AuthenticatedInterconnectScope,
        purpose: NativeLoginReauthPurpose,
        proposal_id: &str,
        candidate_sha256: &str,
        password: &SecretInput,
        issued_at_unix_ms: u64,
    ) -> Result<NativeLoginReauthProof, &'static str> {
        self.check_native_reauth_scope(scope)?;
        let now = unix_time_ms()?;
        let expires = issued_at_unix_ms.checked_add(NATIVE_LOGIN_REAUTH_TTL_MS)
            .ok_or("identity.reauth_context_changed")?;
        if proposal_id.is_empty() || proposal_id.len() > 160
            || proposal_id.chars().any(char::is_control)
            || candidate_sha256.len() != 64
            || !candidate_sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || issued_at_unix_ms == 0 || now < issued_at_unix_ms || now >= expires
        {
            return Err("identity.reauth_context_changed");
        }
        // Registry, package and device I/O deliberately happen without a
        // session guard. A concurrent logout invalidates the final scope check.
        let registry = self.registry_service().map_err(|failure| failure.code)?
            .load().map_err(|error| map_registry_error(error.kind()).code)?;
        let record = registry.identity(&scope.native.owner_person_id)
            .filter(|record| record.account_name() == scope.native.account_name && record.backup_confirmed())
            .ok_or("identity.local_registration_required")?;
        let directory = self.data_root.directory(DataDirectory::Identities)
            .join(&scope.native.owner_person_id).canonicalize()
            .map_err(|_| "identity.storage_unavailable")?;
        let fixed_package = directory.join(FORMAL_IDENTITY_PACKAGE_FILE);
        if record.package_path() != fixed_package.as_path() || scope.profile.paths().identity_directory() != directory.as_path() {
            return Err("identity.reauth_context_changed");
        }
        let unlocked = FormalIdentityPackageService::new()
            .unlock_path(&fixed_package, &scope.native.account_name, password)
            .map_err(|error| map_package_error(error.kind()).code)?;
        let person = unlocked.identity();
        if person.person_id().as_str() != scope.native.owner_person_id
            || person.account_name() != scope.native.account_name
            || hex::encode(person.identity_public_key().as_bytes()) != scope.identity_public_key
        {
            return Err("identity.package_authentication_failed");
        }
        let device = DeviceRegistrationService::new(self.secret_store.as_ref())
            .load_registered_device(&directory.join("current.ydevice"), person)
            .map_err(|error| map_device_error(error.kind()).code)?;
        if device.license().device_id().as_str() != scope.native.device_id
            || hex::encode(device.license().device_public_key().as_bytes()) != scope.device_public_key
        {
            return Err("identity.device_integrity_failed");
        }
        let proof = NativeLoginReauthProof {
            owner: Arc::clone(&self.publication_owner), scope: scope.clone(), purpose,
            proposal_id: proposal_id.to_owned(), candidate_sha256: candidate_sha256.to_owned(),
            receipt_id: format!("native-reauth-{}", random_hex(16)?),
            issued_at_unix_ms, expires_at_unix_ms: expires,
        };
        proof.validate_for(self, purpose, proposal_id, candidate_sha256, unix_time_ms()?)?;
        Ok(proof)
    }

    /// The callback may only commit bounded in-memory state. Never wait for
    /// network, sidecar, database or file I/O while holding this session guard.
    pub(crate) fn with_current_interconnect_scope<R>(
        &self,
        scope: &AuthenticatedInterconnectScope,
        action: impl FnOnce(&IdentityLocalProfile) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        let session = self.session()?;
        let active = session
            .as_ref()
            .filter(|active| session_matches_interconnect_scope(active, scope))
            .ok_or("remote.request_context_changed")?;
        action(&active.profile)
    }

    /// Acquire only after the owner connection/transaction and its absolute
    /// timeout are established. No activation, network/model work or polling
    /// is allowed while this guard is held. The PDI owner bounds commit to 5s.
    pub(crate) fn enter_interconnect_commit(
        &self,
        scope: &AuthenticatedInterconnectScope,
    ) -> Result<NativeInterconnectCommitGuard<'_>, &'static str> {
        let admission = self.interconnect_commit_admission.try_read().map_err(|error| {
            let code = match error {
                TryLockError::WouldBlock => "identity.commit_admission_busy",
                TryLockError::Poisoned(_) => "identity.commit_admission_unavailable",
            };
            crate::interconnect_debug::record("identity.commit_admission.fence", Some(code), 0, None, None);
            code
        })?;
        let session = self.session.try_lock().map_err(|error| {
            let code = match error {
                TryLockError::WouldBlock => "identity.commit_admission_busy",
                TryLockError::Poisoned(_) => "identity.session_unavailable",
            };
            crate::interconnect_debug::record("identity.commit_admission.session", Some(code), 0, None, None);
            code
        })?;
        let active = session.as_ref().filter(|active| session_matches_interconnect_scope(active, scope))
            .ok_or_else(|| {
                crate::interconnect_debug::record("identity.commit_admission.scope", Some("remote.request_context_changed"), 0, None, None);
                "remote.request_context_changed"
            })?;
        if active.profile != scope.profile
            || hex::encode(active.root_identity.identity().identity_public_key().as_bytes()) != scope.identity_public_key
            || hex::encode(active.device.license().device_public_key().as_bytes()) != scope.device_public_key {
            crate::interconnect_debug::record("identity.commit_admission.scope", Some("remote.request_context_changed"), 0, None, None);
            return Err("remote.request_context_changed");
        }
        Ok(NativeInterconnectCommitGuard { _admission: admission })
    }

    /// Like the scope commit, this callback must not perform I/O. It is used
    /// only to construct signed request material for the exact captured session.
    pub(crate) fn with_current_interconnect_material<R>(
        &self,
        scope: &AuthenticatedInterconnectScope,
        action: impl FnOnce(
            &UnlockedFormalIdentity,
            &RegisteredDevice,
            &IdentityLocalProfile,
        ) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        let session = self.session()?;
        let active = session
            .as_ref()
            .filter(|active| session_matches_interconnect_scope(active, scope))
            .ok_or("remote.request_context_changed")?;
        action(&active.root_identity, &active.device, &active.profile)
    }

    pub fn with_authenticated_owner_initialization_material<R>(
        &self,
        action: impl FnOnce(&PersonIdentity, &RegisteredDevice) -> R,
    ) -> Result<Option<R>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| action(&session.identity, &session.device)))
    }

    pub fn with_authenticated_interconnect_material<R>(
        &self,
        action: impl FnOnce(&UnlockedFormalIdentity, &RegisteredDevice, &IdentityLocalProfile) -> R,
    ) -> Result<Option<R>, &'static str> {
        Ok(self
            .session()?
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| action(&session.root_identity, &session.device, &session.profile)))
    }

    pub fn handle_status(
        &self,
        request: CommandEnvelope<IdentityAuthStatusRequest>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthStatus>, &'static str> {
        let trace = validate_request(&request, IDENTITY_STATUS_COMMAND)?;
        let _operation = self.operation();
        let status = self.status()?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, status)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub(crate) fn prepare_create(
        &self,
        request: CommandEnvelope<IdentityCreateRequest>,
    ) -> Result<IdentityAuthPreparation, &'static str> {
        let mut candidate = None;
        let response = self.prepare_create_response(request, &mut candidate)?;
        Ok(self.auth_preparation(response, candidate))
    }

    pub(crate) fn prepare_import(
        &self,
        request: CommandEnvelope<IdentityImportRequest>,
    ) -> Result<IdentityAuthPreparation, &'static str> {
        let mut candidate = None;
        let response = self.prepare_import_response(request, &mut candidate)?;
        Ok(self.auth_preparation(response, candidate))
    }

    pub(crate) fn prepare_login(
        &self,
        request: CommandEnvelope<IdentityLoginRequest>,
    ) -> Result<IdentityAuthPreparation, &'static str> {
        let mut candidate = None;
        let response = self.prepare_login_response(request, &mut candidate)?;
        Ok(self.auth_preparation(response, candidate))
    }

    fn auth_preparation(
        &self,
        response: CommandResponseEnvelope<IdentityAuthResult>,
        candidate: Option<FormalSession>,
    ) -> IdentityAuthPreparation {
        match candidate {
            Some(session) => IdentityAuthPreparation::Prepared(PreparedIdentityAuth {
                owner: Arc::clone(&self.publication_owner),
                session,
                response,
            }),
            None => IdentityAuthPreparation::Rejected(response),
        }
    }

    // Hold this guard only around synchronous transition completion, never runtime cleanup.
    pub(crate) fn begin_publication(
        &self,
        candidate: PreparedIdentityAuth,
    ) -> Result<IdentityPublicationGuard<'_>, &'static str> {
        if !Arc::ptr_eq(&self.publication_owner, &candidate.owner) {
            return Err("identity.prepared_state_mismatch");
        }
        let operation = self.operation();
        let admission = self.interconnect_commit_admission.write()
            .map_err(|_| "identity.commit_admission_unavailable")?;
        let mut session = self.session()?;
        if session.is_some() {
            return Err("identity.already_authenticated");
        }
        let epoch = candidate.session.epoch.clone();
        *session = Some(candidate.session);
        Ok(IdentityPublicationGuard {
            _operation: operation,
            _admission: admission,
            session,
            epoch,
            response: Some(candidate.response),
            committed: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn handle_create(
        &self,
        request: CommandEnvelope<IdentityCreateRequest>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        self.publish_test_preparation(self.prepare_create(request)?)
    }

    #[cfg(test)]
    pub(crate) fn handle_import(
        &self,
        request: CommandEnvelope<IdentityImportRequest>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        self.publish_test_preparation(self.prepare_import(request)?)
    }

    #[cfg(test)]
    pub(crate) fn handle_login(
        &self,
        request: CommandEnvelope<IdentityLoginRequest>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        self.publish_test_preparation(self.prepare_login(request)?)
    }

    #[cfg(test)]
    fn publish_test_preparation(
        &self,
        preparation: IdentityAuthPreparation,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        match preparation {
            IdentityAuthPreparation::Rejected(response) => Ok(response),
            IdentityAuthPreparation::Prepared(candidate) => {
                self.begin_publication(candidate)?.finish(Ok(()))
            }
        }
    }

    fn prepare_create_response(
        &self,
        request: CommandEnvelope<IdentityCreateRequest>,
        candidate: &mut Option<FormalSession>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        let trace = validate_request(&request, IDENTITY_CREATE_COMMAND)?;
        let command_id = request.command_id.clone();
        let _operation = self.operation();
        let session = self.session()?;
        if session.is_some() {
            return failed_response(
                trace,
                command_id,
                AuthFailure::conflict("identity.already_authenticated"),
            );
        }
        let epoch = ipc::random_hex(16)?;
        let payload = request.payload;
        let passphrase = match SecretInput::from_utf8(payload.passphrase) {
            Ok(passphrase) => passphrase,
            Err(_) => {
                return failed_response(
                    trace,
                    command_id,
                    AuthFailure::validation("identity.passphrase_invalid"),
                );
            }
        };
        let pending_path = match self.pending_package_path() {
            Ok(path) => path,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        let identity_created_at = unix_time_ms()?;
        let mut creation = match FormalIdentityPackageService::new().create_at_path(
            &pending_path,
            &payload.account_name,
            &payload.display_name,
            &passphrase,
            identity_created_at,
        ) {
            Ok(creation) => creation,
            Err(error) => {
                eprintln!("YICHEN-IDENTITY-PACKAGE-FAILED stage=create kind={:?}", error.kind());
                return failed_response(trace, command_id, map_package_error(error.kind()));
            }
        };
        let mut provisioning = IdentityProvisioningGuard::new();
        provisioning.pending_package = Some(PendingIdentityPackage::new(pending_path.clone()));
        let formal_package_fingerprint = *creation.package_fingerprint();
        creation.confirm_backup();
        let root_identity = match creation.into_unlocked() {
            Ok(identity) => identity,
            Err(_) => {
                return rollback_failed_response(
                    &mut provisioning,
                    trace,
                    command_id,
                    AuthFailure::integrity("identity.creation_state_invalid"),
                );
            }
        };
        let identity = root_identity.identity().clone();
        let hardware_fingerprint = self.hardware_fingerprint.as_deref();
        let identity_directory = self
            .data_root
            .directory(DataDirectory::Identities)
            .join(identity.person_id().as_str());
        let registration_path = identity_directory.join("current.ydevice");
        let fixed_package_path = identity_directory.join(FORMAL_IDENTITY_PACKAGE_FILE);
        let device_name = payload.device_name;
        let record = match LocalIdentityRecord::new(
            identity.person_id().as_str().to_owned(),
            identity.account_name().to_owned(),
            identity.display_name().to_owned(),
            fixed_package_path.clone(),
            device_name.clone(),
            false,
        ) {
            Ok(record) => record,
            Err(error) => {
                return rollback_failed_response(
                    &mut provisioning,
                    trace,
                    command_id,
                    map_registry_error(error.kind()),
                );
            }
        };
        let registry_service = match self.registry_service() {
            Ok(service) => service,
            Err(failure) => {
                return rollback_failed_response(&mut provisioning, trace, command_id, failure);
            }
        };
        let mut prepared_registry = match registry_service.prepare_register(record) {
            Ok(prepared) => prepared,
            Err(error) => {
                return rollback_failed_response(
                    &mut provisioning,
                    trace,
                    command_id,
                    map_registry_error(error.kind()),
                );
            }
        };
        let device_created_at = match unix_time_ms() {
            Ok(timestamp) => timestamp,
            Err(error) => {
                provisioning.rollback()?;
                return Err(error);
            }
        };
        let profile = match self.provision_profile(&identity) {
            Ok(profile) => profile,
            Err(failure) => {
                return rollback_failed_response(&mut provisioning, trace, command_id, failure);
            }
        };
        if WorkspaceDatabaseKey::new(profile.profile().workspace_database_key().to_owned()).is_err()
        {
            provisioning.profile = Some(profile);
            return rollback_failed_response(
                &mut provisioning,
                trace,
                command_id,
                AuthFailure::integrity("identity.profile_integrity_failed"),
            );
        }
        provisioning.profile = Some(profile);
        let package = match FormalIdentityPackageService::new()
            .install_created_path(&pending_path, &fixed_package_path)
        {
            Ok(package) => package,
            Err(error) => {
                eprintln!("YICHEN-IDENTITY-PACKAGE-FAILED stage=install_created kind={:?}", error.kind());
                return rollback_failed_response(
                    &mut provisioning,
                    trace,
                    command_id,
                    map_package_error(error.kind()),
                );
            }
        };
        provisioning
            .pending_package
            .take()
            .expect("pending package is active")
            .transferred();
        provisioning.package = Some(package);
        let device = match DeviceRegistrationService::new(self.secret_store.as_ref())
            .provision_current_device_with_hardware(
                &registration_path,
                &root_identity,
                &device_name,
                DeviceType::Desktop,
                hardware_fingerprint,
                device_created_at,
            ) {
            Ok(device) => device,
            Err(error) => {
                return rollback_failed_response(
                    &mut provisioning,
                    trace,
                    command_id,
                    map_device_error(error.kind()),
                );
            }
        };
        provisioning.device = Some(device);
        let status = session_status(
            &identity,
            provisioning
                .device
                .as_ref()
                .expect("provisioning device")
                .device(),
            provisioning
                .profile
                .as_ref()
                .expect("provisioning profile")
                .profile(),
            true,
            prepared_registry.registry(),
        );
        let response = match CommandResponseEnvelope::succeeded(
            trace.clone(),
            command_id.clone(),
            IdentityAuthResult {
                status,
                device_created: true,
                package_location: Some(fixed_package_path.to_string_lossy().into_owned()),
            },
        ) {
            Ok(response) => response,
            Err(_) => {
                if provisioning.rollback().is_err() {
                    return failed_response(
                        trace,
                        command_id,
                        AuthFailure::integrity("identity.provisioning_rollback_failed"),
                    );
                }
                return Err("desktop.response_envelope_unavailable");
            }
        };
        if let Err(error) = registry_service.commit_prepared(&mut prepared_registry) {
            return rollback_failed_response(
                &mut provisioning,
                trace,
                command_id,
                map_registry_error(error.kind()),
            );
        }
        let (device, profile, _package_path, _device_created) = provisioning.commit();
        *candidate = Some(FormalSession {
            epoch,
            root_identity,
            formal_package_fingerprint,
            identity,
            device,
            profile,
            backup_confirmation_required: true,
            pending_governance_passphrase: Arc::new(Mutex::new(Some(passphrase))),
        });
        Ok(response)
    }

    fn prepare_import_response(
        &self,
        request: CommandEnvelope<IdentityImportRequest>,
        candidate: &mut Option<FormalSession>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        let trace = validate_request(&request, IDENTITY_IMPORT_COMMAND)?;
        let command_id = request.command_id.clone();
        let _operation = self.operation();
        let session = self.session()?;
        if session.is_some() {
            return failed_response(
                trace,
                command_id,
                AuthFailure::conflict("identity.already_authenticated"),
            );
        }
        let epoch = ipc::random_hex(16)?;
        let payload = request.payload;
        let passphrase = match SecretInput::from_utf8(payload.passphrase) {
            Ok(passphrase) => passphrase,
            Err(_) => {
                return failed_response(
                    trace,
                    command_id,
                    AuthFailure::validation("identity.passphrase_invalid"),
                );
            }
        };
        let source_package_path = PathBuf::from(payload.source_package_path);
        let root_identity = match FormalIdentityPackageService::new().unlock_path(
            &source_package_path,
            &payload.account_name,
            &passphrase,
        ) {
            Ok(identity) => identity,
            Err(error) => {
                return failed_response(trace, command_id, map_package_error(error.kind()));
            }
        };
        let identity = root_identity.identity().clone();
        let hardware_fingerprint = self.hardware_fingerprint.as_deref();
        let identity_directory = self
            .data_root
            .directory(DataDirectory::Identities)
            .join(identity.person_id().as_str());
        let registration_path = identity_directory.join("current.ydevice");
        let fixed_package_path = identity_directory.join(FORMAL_IDENTITY_PACKAGE_FILE);
        let device_name = payload.device_name;
        let record = match LocalIdentityRecord::new(
            identity.person_id().as_str().to_owned(),
            identity.account_name().to_owned(),
            identity.display_name().to_owned(),
            fixed_package_path.clone(),
            device_name.clone(),
            true,
        ) {
            Ok(record) => record,
            Err(error) => {
                return failed_response(trace, command_id, map_registry_error(error.kind()));
            }
        };
        let registry_service = match self.registry_service() {
            Ok(service) => service,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        let mut prepared_registry = match registry_service.prepare_register(record) {
            Ok(prepared) => prepared,
            Err(error) => {
                return failed_response(trace, command_id, map_registry_error(error.kind()));
            }
        };
        let device_created_at = unix_time_ms()?;
        let mut provisioning = IdentityProvisioningGuard::new();
        let profile = match self.provision_profile(&identity) {
            Ok(profile) => profile,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        if WorkspaceDatabaseKey::new(profile.profile().workspace_database_key().to_owned()).is_err()
        {
            provisioning.profile = Some(profile);
            return rollback_failed_response(
                &mut provisioning,
                trace,
                command_id,
                AuthFailure::integrity("identity.profile_integrity_failed"),
            );
        }
        provisioning.profile = Some(profile);
        let (package, formal_package_fingerprint) = match FormalIdentityPackageService::new()
            .install_imported_path_with_fingerprint(
                &source_package_path,
                &fixed_package_path,
                &payload.account_name,
                &passphrase,
                &identity,
            ) {
            Ok(package) => package,
            Err(error) => {
                return rollback_failed_response(
                    &mut provisioning,
                    trace,
                    command_id,
                    map_package_error(error.kind()),
                );
            }
        };
        provisioning.package = Some(package);
        let device_service = DeviceRegistrationService::new(self.secret_store.as_ref());
        let device = if registration_path.exists() {
            match device_service.load_provisioned_device(&registration_path, &identity) {
                Ok(device) => device,
                Err(error) => {
                    return rollback_failed_response(
                        &mut provisioning,
                        trace,
                        command_id,
                        map_device_error(error.kind()),
                    );
                }
            }
        } else {
            match device_service.provision_current_device_with_hardware(
                &registration_path,
                &root_identity,
                &device_name,
                DeviceType::Desktop,
                hardware_fingerprint,
                device_created_at,
            ) {
                Ok(device) => device,
                Err(error) => {
                    return rollback_failed_response(
                        &mut provisioning,
                        trace,
                        command_id,
                        map_device_error(error.kind()),
                    );
                }
            }
        };
        let device_created = device.was_created();
        provisioning.device = Some(device);
        let status = session_status(
            &identity,
            provisioning
                .device
                .as_ref()
                .expect("provisioning device")
                .device(),
            provisioning
                .profile
                .as_ref()
                .expect("provisioning profile")
                .profile(),
            false,
            prepared_registry.registry(),
        );
        let response = match CommandResponseEnvelope::succeeded(
            trace.clone(),
            command_id.clone(),
            IdentityAuthResult {
                status,
                device_created,
                package_location: None,
            },
        ) {
            Ok(response) => response,
            Err(_) => {
                if provisioning.rollback().is_err() {
                    return failed_response(
                        trace,
                        command_id,
                        AuthFailure::integrity("identity.provisioning_rollback_failed"),
                    );
                }
                return Err("desktop.response_envelope_unavailable");
            }
        };
        if let Err(error) = registry_service.commit_prepared(&mut prepared_registry) {
            return rollback_failed_response(
                &mut provisioning,
                trace,
                command_id,
                map_registry_error(error.kind()),
            );
        }
        let (device, profile, _package_path, _device_created) = provisioning.commit();
        *candidate = Some(FormalSession {
            epoch,
            root_identity,
            formal_package_fingerprint,
            identity,
            device,
            profile,
            backup_confirmation_required: false,
            pending_governance_passphrase: Arc::new(Mutex::new(Some(passphrase))),
        });
        Ok(response)
    }

    fn prepare_login_response(
        &self,
        request: CommandEnvelope<IdentityLoginRequest>,
        candidate: &mut Option<FormalSession>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        let trace = validate_request(&request, IDENTITY_LOGIN_COMMAND)?;
        let command_id = request.command_id.clone();
        let _operation = self.operation();
        let session = self.session()?;
        if session.is_some() {
            return failed_response(
                trace,
                command_id,
                AuthFailure::conflict("identity.already_authenticated"),
            );
        }
        let epoch = ipc::random_hex(16)?;
        let payload = request.payload;
        let registry_service = match self.registry_service() {
            Ok(service) => service,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        let mut prepared_registry =
            match registry_service.prepare_login_by_account(&payload.account_name) {
                Ok(prepared) => prepared,
                Err(error) if error.kind() == LocalIdentityRegistryErrorKind::IdentityNotFound => {
                    return failed_response(
                        trace,
                        command_id,
                        AuthFailure::validation("identity.local_registration_required"),
                    );
                }
                Err(error) => {
                    return failed_response(trace, command_id, map_registry_error(error.kind()));
                }
            };
        let registry = prepared_registry.registry();
        let selected_identity = registry
            .identity_by_account(&payload.account_name)
            .expect("prepared login retains selected identity");
        let package_path = selected_identity.package_path().to_path_buf();
        let passphrase = match SecretInput::from_utf8(payload.passphrase) {
            Ok(passphrase) => passphrase,
            Err(_) => {
                return failed_response(
                    trace,
                    command_id,
                    AuthFailure::validation("identity.passphrase_invalid"),
                );
            }
        };
        let root_identity = match FormalIdentityPackageService::new().unlock_path(
            &package_path,
            &payload.account_name,
            &passphrase,
        ) {
            Ok(identity) => identity,
            Err(error) => {
                return failed_response(trace, command_id, map_package_error(error.kind()));
            }
        };
        let identity = root_identity.identity().clone();
        let Some(record) = registry.identity(identity.person_id().as_str()) else {
            return failed_response(
                trace,
                command_id,
                AuthFailure::authentication("identity.local_registration_required"),
            );
        };
        if record.account_name() != payload.account_name {
            return failed_response(
                trace,
                command_id,
                AuthFailure::authentication("identity.package_authentication_failed"),
            );
        }
        let backup_confirmation_required = !record.backup_confirmed();
        let registration_path = match self.existing_registration_path(&identity) {
            Ok(path) => path,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        let device_service = DeviceRegistrationService::new(self.secret_store.as_ref());
        let device = match device_service.load_registered_device(&registration_path, &identity) {
            Ok(device) => device,
            Err(error) => {
                return failed_response(trace, command_id, map_device_error(error.kind()));
            }
        };
        let profile = match self.provision_profile(&identity) {
            Ok(profile) => profile,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        if WorkspaceDatabaseKey::new(profile.profile().workspace_database_key().to_owned()).is_err()
        {
            if profile.rollback().is_err() {
                return failed_response(
                    trace,
                    command_id,
                    AuthFailure::integrity("identity.provisioning_rollback_failed"),
                );
            }
            return failed_response(
                trace,
                command_id,
                AuthFailure::integrity("identity.profile_integrity_failed"),
            );
        }
        let status = session_status(
            &identity,
            &device,
            profile.profile(),
            backup_confirmation_required,
            prepared_registry.registry(),
        );
        let response = match CommandResponseEnvelope::succeeded(
            trace.clone(),
            command_id.clone(),
            IdentityAuthResult {
                status,
                device_created: false,
                package_location: None,
            },
        ) {
            Ok(response) => response,
            Err(_) => {
                if profile.rollback().is_err() {
                    return failed_response(
                        trace,
                        command_id,
                        AuthFailure::integrity("identity.provisioning_rollback_failed"),
                    );
                }
                return Err("desktop.response_envelope_unavailable");
            }
        };
        if let Err(error) = registry_service.commit_prepared(&mut prepared_registry) {
            if profile.rollback().is_err() {
                return failed_response(
                    trace,
                    command_id,
                    AuthFailure::integrity("identity.provisioning_rollback_failed"),
                );
            }
            return failed_response(trace, command_id, map_registry_error(error.kind()));
        }
        let profile = profile.commit();
        *candidate = Some(FormalSession {
            epoch,
            formal_package_fingerprint: *root_identity.package_fingerprint(),
            root_identity,
            identity,
            device,
            profile,
            backup_confirmation_required,
            pending_governance_passphrase: Arc::new(Mutex::new(Some(passphrase))),
        });
        Ok(response)
    }

    pub fn handle_confirm_backup(
        &self,
        request: CommandEnvelope<IdentityBackupConfirmRequest>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthResult>, &'static str> {
        let trace = validate_request(&request, IDENTITY_CONFIRM_BACKUP_COMMAND)?;
        let command_id = request.command_id.clone();
        let _operation = self.operation();
        let mut session = self.session()?;
        let Some(active) = session.as_ref() else {
            return failed_response(
                trace,
                command_id,
                AuthFailure::authentication("identity.authentication_required"),
            );
        };
        let registry_service = match self.registry_service() {
            Ok(service) => service,
            Err(failure) => return failed_response(trace, command_id, failure),
        };
        let mut prepared_registry =
            match registry_service.prepare_confirm_backup(active.identity.person_id().as_str()) {
                Ok(prepared) => prepared,
                Err(error) => {
                    return failed_response(trace, command_id, map_registry_error(error.kind()));
                }
            };
        let status = session_status(
            &active.identity,
            &active.device,
            &active.profile,
            false,
            prepared_registry.registry(),
        );
        let response = CommandResponseEnvelope::succeeded(
            trace.clone(),
            command_id.clone(),
            IdentityAuthResult {
                status,
                device_created: false,
                package_location: None,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")?;
        if let Err(error) = registry_service.commit_prepared(&mut prepared_registry) {
            return failed_response(trace, command_id, map_registry_error(error.kind()));
        }
        session
            .as_mut()
            .expect("authenticated session remains present")
            .backup_confirmation_required = false;
        Ok(response)
    }

    // An outer error precedes revocation; registry/status errors are returned inside the attempt.
    pub(crate) fn revoke_for_logout(
        &self,
        request: CommandEnvelope<IdentityLogoutRequest>,
    ) -> Result<IdentityLogoutAttempt, &'static str> {
        let trace = validate_request(&request, IDENTITY_LOGOUT_COMMAND)?;
        let _operation = self.operation();
        let _admission = self.interconnect_commit_admission.write()
            .map_err(|_| "identity.commit_admission_unavailable")?;
        let mut session = self.session()?;
        let previous_person = session
            .take()
            .map(|session| session.identity.person_id().as_str().to_owned());
        let trace_id = trace.trace_id.clone();
        let response = (|| {
            let registry = self
                .registry_service()
                .and_then(|service| {
                    service
                        .load()
                        .map_err(|error| map_registry_error(error.kind()))
                })
                .map_err(|_| "identity.registry_unavailable")?;
            CommandResponseEnvelope::succeeded(trace, request.command_id, locked_status(&registry))
                .map_err(|_| "desktop.response_envelope_unavailable")
        })();
        Ok(IdentityLogoutAttempt {
            trace_id,
            previous_person,
            response,
        })
    }

    #[cfg(test)]
    pub(crate) fn handle_logout(
        &self,
        request: CommandEnvelope<IdentityLogoutRequest>,
    ) -> Result<CommandResponseEnvelope<IdentityAuthStatus>, &'static str> {
        self.revoke_for_logout(request)?.response
    }

    pub fn is_authenticated(&self) -> Result<bool, &'static str> {
        self.session().map(|session| {
            session
                .as_ref()
                .is_some_and(|session| !session.backup_confirmation_required)
        })
    }

    pub fn authenticated_person_id(&self) -> Result<Option<String>, &'static str> {
        self.session().map(|session| {
            session
                .as_ref()
                .filter(|session| !session.backup_confirmation_required)
                .map(|session| session.identity.person_id().as_str().to_owned())
        })
    }

    #[allow(
        dead_code,
        reason = "Retained identity compatibility accessor; no current production entrypoint consumes it."
    )]
    pub fn authenticated_display_name(&self) -> Result<Option<String>, &'static str> {
        self.session().map(|session| {
            session
                .as_ref()
                .filter(|session| !session.backup_confirmation_required)
                .map(|session| session.identity.display_name().to_owned())
        })
    }

    pub(crate) fn try_authenticated_scope(&self) -> Result<Option<(String, String)>, &'static str> {
        let session = self.session.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "system_job_status.identity_busy",
            TryLockError::Poisoned(_) => "identity.session_unavailable",
        })?;
        Ok(session
            .as_ref()
            .filter(|session| !session.backup_confirmation_required)
            .map(|session| {
                (
                    session.identity.person_id().as_str().to_owned(),
                    session.profile.personal_workspace_id().to_owned(),
                )
            }))
    }

    pub fn authenticated_workspace_id(&self) -> Result<Option<String>, &'static str> {
        self.session().map(|session| {
            session
                .as_ref()
                .filter(|session| !session.backup_confirmation_required)
                .map(|session| session.profile.personal_workspace_id().to_owned())
        })
    }

    fn pending_package_path(&self) -> Result<PathBuf, AuthFailure> {
        let identity_root = self.data_root.directory(DataDirectory::Identities);
        if !identity_root.is_dir() {
            return Err(AuthFailure::dependency("identity.storage_unavailable"));
        }
        let suffix =
            random_hex(12).map_err(|_| AuthFailure::dependency("identity.random_unavailable"))?;
        Ok(identity_root.join(format!(".formal-{suffix}.pending.yid")))
    }

    fn existing_registration_path(
        &self,
        identity: &PersonIdentity,
    ) -> Result<PathBuf, AuthFailure> {
        let directory = self
            .data_root
            .directory(DataDirectory::Identities)
            .join(identity.person_id().as_str());
        if !directory.is_dir() {
            return Err(AuthFailure::authentication(
                "identity.local_registration_required",
            ));
        }
        directory
            .canonicalize()
            .map(|directory| directory.join("current.ydevice"))
            .map_err(|_| AuthFailure::dependency("identity.storage_unavailable"))
    }

    fn registry_service(&self) -> Result<LocalIdentityRegistryService, AuthFailure> {
        LocalIdentityRegistryService::new(&self.data_root.directory(DataDirectory::Identities))
            .map_err(|error| map_registry_error(error.kind()))
    }

    fn status(&self) -> Result<IdentityAuthStatus, &'static str> {
        let registry = self
            .registry_service()
            .and_then(|service| {
                service
                    .load()
                    .map_err(|error| map_registry_error(error.kind()))
            })
            .map_err(|_| "identity.registry_unavailable")?;
        let session = self.session()?;
        Ok(session.as_ref().map_or_else(
            || locked_status(&registry),
            |session| {
                session_status(
                    &session.identity,
                    &session.device,
                    &session.profile,
                    session.backup_confirmation_required,
                    &registry,
                )
            },
        ))
    }

    fn provision_profile(
        &self,
        identity: &PersonIdentity,
    ) -> Result<ProvisionedIdentityProfile, AuthFailure> {
        IdentityProfileService::new()
            .open_or_create_provisioned(
                &self.data_root.directory(DataDirectory::Identities),
                &self.data_root.directory(DataDirectory::Workspaces),
                identity.person_id(),
            )
            .map_err(|error| map_profile_error(error.kind()))
    }

    fn session(&self) -> Result<std::sync::MutexGuard<'_, Option<FormalSession>>, &'static str> {
        Ok(self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn operation(&self) -> std::sync::MutexGuard<'_, ()> {
        self.operation_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(crate) fn native_device_principal_id(
    formal_person_id: &str,
    device_id: &str,
) -> Result<String, &'static str> {
    if formal_person_id.is_empty()
        || device_id.is_empty()
        || formal_person_id.chars().any(char::is_control)
        || device_id.chars().any(char::is_control)
    {
        return Err("identity.native_principal_invalid");
    }
    let mut digest = Sha256::new();
    digest.update(b"yichen.native-device-principal.v1\0");
    digest.update(formal_person_id.as_bytes());
    digest.update(b"\0");
    digest.update(device_id.as_bytes());
    Ok(format!("{:x}", digest.finalize()))
}

fn session_matches_interconnect_scope(
    active: &FormalSession,
    scope: &AuthenticatedInterconnectScope,
) -> bool {
    !active.backup_confirmation_required
        && active.epoch == scope.epoch
        && active.identity.person_id().as_str() == scope.native.owner_person_id
        && active.device.license().device_id().as_str() == scope.native.device_id
        && active.profile.personal_workspace_id() == scope.native.personal_workspace_id
}

fn session_status(
    identity: &PersonIdentity,
    device: &RegisteredDevice,
    profile: &IdentityLocalProfile,
    backup_confirmation_required: bool,
    registry: &LocalIdentityRegistry,
) -> IdentityAuthStatus {
    IdentityAuthStatus {
        phase: if backup_confirmation_required {
            IdentityAuthPhase::BackupConfirmationRequired
        } else {
            IdentityAuthPhase::Authenticated
        },
        setup_state: setup_state(registry),
        identity_count: u32::try_from(registry.len()).unwrap_or(u32::MAX),
        default_identity: registry.default_identity().map(default_reference),
        identities: registry.identities().map(default_reference).collect(),
        session_kind: Some(IdentityAuthSessionKind::FormalDevice),
        person_id: Some(identity.person_id().as_str().to_owned()),
        display_name: Some(identity.display_name().to_owned()),
        device_id: Some(device.license().device_id().as_str().to_owned()),
        personal_workspace_id: Some(profile.personal_workspace_id().to_owned()),
    }
}

fn locked_status(registry: &LocalIdentityRegistry) -> IdentityAuthStatus {
    let mut status = IdentityAuthStatus::locked(
        setup_state(registry),
        u32::try_from(registry.len()).unwrap_or(u32::MAX),
        registry.default_identity().map(default_reference),
    );
    status.identities = registry.identities().map(default_reference).collect();
    status
}

fn setup_state(registry: &LocalIdentityRegistry) -> IdentitySetupState {
    if registry.is_empty() {
        IdentitySetupState::FirstRegistrationRequired
    } else {
        IdentitySetupState::Ready
    }
}

fn default_reference(record: &LocalIdentityRecord) -> IdentityDefaultReference {
    IdentityDefaultReference {
        person_id: record.person_id().to_owned(),
        account_name: record.account_name().to_owned(),
        display_name: record.display_name().to_owned(),
        package_path: record.package_path().to_string_lossy().into_owned(),
        device_name: record.device_name().to_owned(),
    }
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    validate_identity_request(request, expected_command)?;
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

pub(crate) fn validate_identity_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    Ok(())
}

fn failed_response<T>(
    trace: TraceContext,
    command_id: String,
    failure: AuthFailure,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let error = ErrorEnvelope::new(
        failure.code,
        failure.category,
        format!("error.{}", failure.code),
        failure.retryability,
        failure.severity,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn rollback_failed_response<T>(
    provisioning: &mut IdentityProvisioningGuard<'_>,
    trace: TraceContext,
    command_id: String,
    failure: AuthFailure,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    if provisioning.rollback().is_err() {
        failed_response(
            trace,
            command_id,
            AuthFailure::integrity("identity.provisioning_rollback_failed"),
        )
    } else {
        failed_response(trace, command_id, failure)
    }
}

struct AuthFailure {
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
    severity: ErrorSeverity,
}

impl AuthFailure {
    const fn validation(code: &'static str) -> Self {
        Self::new(code, ErrorCategory::Validation, Retryability::Never)
    }

    const fn conflict(code: &'static str) -> Self {
        Self::new(code, ErrorCategory::Conflict, Retryability::AfterCondition)
    }

    const fn authentication(code: &'static str) -> Self {
        Self::new(
            code,
            ErrorCategory::Authentication,
            Retryability::AfterCondition,
        )
    }

    const fn dependency(code: &'static str) -> Self {
        Self::new(
            code,
            ErrorCategory::DependencyUnavailable,
            Retryability::Manual,
        )
    }

    const fn integrity(code: &'static str) -> Self {
        Self::new(code, ErrorCategory::Integrity, Retryability::Never)
    }

    const fn new(code: &'static str, category: ErrorCategory, retryability: Retryability) -> Self {
        Self {
            code,
            category,
            retryability,
            severity: ErrorSeverity::Warning,
        }
    }
}

fn map_package_error(kind: IdentityPackageErrorKind) -> AuthFailure {
    match kind {
        IdentityPackageErrorKind::PackageAuthenticationFailed => {
            AuthFailure::authentication("identity.package_authentication_failed")
        }
        IdentityPackageErrorKind::TargetExists => {
            AuthFailure::conflict("identity.package_target_exists")
        }
        IdentityPackageErrorKind::IdentityMismatch => {
            AuthFailure::integrity("identity.package_identity_mismatch")
        }
        IdentityPackageErrorKind::RollbackFailed => {
            AuthFailure::integrity("identity.provisioning_rollback_failed")
        }
        IdentityPackageErrorKind::IoFailure | IdentityPackageErrorKind::CryptoUnavailable => {
            AuthFailure::dependency("identity.package_storage_unavailable")
        }
        IdentityPackageErrorKind::BackupConfirmationRequired => {
            AuthFailure::validation("identity.backup_confirmation_required")
        }
        IdentityPackageErrorKind::InvalidPath
        | IdentityPackageErrorKind::PackageTooLarge
        | IdentityPackageErrorKind::MalformedPackage
        | IdentityPackageErrorKind::UnsupportedVersion
        | IdentityPackageErrorKind::UnsupportedAlgorithm
        | IdentityPackageErrorKind::InvalidMetadata => {
            AuthFailure::validation("identity.package_invalid")
        }
    }
}

fn map_device_error(kind: DeviceRegistrationErrorKind) -> AuthFailure {
    match kind {
        DeviceRegistrationErrorKind::SecretStoreResourceExhausted => {
            AuthFailure::dependency("identity.device_secret_store_resource_exhausted")
        }
        DeviceRegistrationErrorKind::AlreadyRegistered => {
            AuthFailure::conflict("identity.device_already_registered")
        }
        DeviceRegistrationErrorKind::SecretMissing => {
            AuthFailure::authentication("identity.device_secret_missing")
        }
        DeviceRegistrationErrorKind::IoFailure => {
            AuthFailure::dependency("identity.device_registration_unreadable")
        }
        DeviceRegistrationErrorKind::SecretStoreUnavailable => {
            AuthFailure::dependency("identity.device_storage_unavailable")
        }
        DeviceRegistrationErrorKind::IdentityMismatch
        | DeviceRegistrationErrorKind::SignatureInvalid
        | DeviceRegistrationErrorKind::SecretInvalid => {
            AuthFailure::integrity("identity.device_integrity_failed")
        }
        DeviceRegistrationErrorKind::RollbackFailed => {
            AuthFailure::integrity("identity.provisioning_rollback_failed")
        }
        DeviceRegistrationErrorKind::InvalidPath
        | DeviceRegistrationErrorKind::InvalidMetadata
        | DeviceRegistrationErrorKind::RegistrationMalformed
        | DeviceRegistrationErrorKind::LicenseMalformed => {
            AuthFailure::validation("identity.device_registration_invalid")
        }
        DeviceRegistrationErrorKind::CryptoUnavailable => {
            AuthFailure::dependency("identity.crypto_unavailable")
        }
    }
}

fn map_profile_error(kind: IdentityProfileErrorKind) -> AuthFailure {
    match kind {
        IdentityProfileErrorKind::InvalidRoot
        | IdentityProfileErrorKind::IoFailure
        | IdentityProfileErrorKind::RandomUnavailable => {
            AuthFailure::dependency("identity.profile_unavailable")
        }
        IdentityProfileErrorKind::ProfileAlreadyExists => {
            AuthFailure::conflict("identity.profile_creation_conflict")
        }
        IdentityProfileErrorKind::MalformedProfile
        | IdentityProfileErrorKind::UnsupportedVersion
        | IdentityProfileErrorKind::IdentityMismatch => {
            AuthFailure::integrity("identity.profile_integrity_failed")
        }
        IdentityProfileErrorKind::RollbackFailed => {
            AuthFailure::integrity("identity.provisioning_rollback_failed")
        }
    }
}

fn map_registry_error(kind: LocalIdentityRegistryErrorKind) -> AuthFailure {
    match kind {
        LocalIdentityRegistryErrorKind::AccountConflict => {
            AuthFailure::conflict("identity.account_name_conflict")
        }
        LocalIdentityRegistryErrorKind::IdentityMismatch => {
            AuthFailure::integrity("identity.local_registry_identity_mismatch")
        }
        LocalIdentityRegistryErrorKind::IdentityNotFound => {
            AuthFailure::authentication("identity.local_registration_required")
        }
        LocalIdentityRegistryErrorKind::CapacityExceeded => {
            AuthFailure::conflict("identity.local_registry_capacity_exceeded")
        }
        LocalIdentityRegistryErrorKind::ConcurrentModification => {
            AuthFailure::conflict("identity.local_registry_concurrent_modification")
        }
        LocalIdentityRegistryErrorKind::InvalidRoot | LocalIdentityRegistryErrorKind::IoFailure => {
            AuthFailure::dependency("identity.local_registry_unavailable")
        }
        LocalIdentityRegistryErrorKind::MalformedRegistry
        | LocalIdentityRegistryErrorKind::UnsupportedVersion
        | LocalIdentityRegistryErrorKind::PreparedMutationMismatch
        | LocalIdentityRegistryErrorKind::RecoveryFailed => {
            AuthFailure::integrity("identity.local_registry_invalid")
        }
    }
}

/// Explicit, local-only test convenience. The launcher passes only a one-shot
/// credential-file path; YiChen reads and removes that file before any sidecar
/// starts. Production launchers do not set this gate.
pub(crate) fn read_and_remove_dev_passphrase_file(
    passphrase_file: &std::path::Path,
) -> Result<String, &'static str> {
    use std::io::{Read, Seek, Write};

    const MAX_DEV_PASSPHRASE_BYTES: u64 = 4096;
    let metadata = std::fs::symlink_metadata(passphrase_file).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "identity.dev_auto_login_passphrase_file_missing"
        } else {
            "identity.dev_auto_login_passphrase_file_read_failed"
        }
    })?;
    #[cfg(windows)]
    let is_reparse = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let is_reparse = metadata.file_type().is_symlink();
    if !metadata.is_file() || is_reparse || metadata.len() > MAX_DEV_PASSPHRASE_BYTES {
        return Err("identity.dev_auto_login_passphrase_file_read_failed");
    }

    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let mut file = options.open(passphrase_file).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "identity.dev_auto_login_passphrase_file_missing"
        } else {
            "identity.dev_auto_login_passphrase_file_read_failed"
        }
    })?;
    let mut passphrase_bytes = Vec::with_capacity(metadata.len() as usize);
    let result = (|| {
        file.read_to_end(&mut passphrase_bytes)
            .map_err(|_| "identity.dev_auto_login_passphrase_file_read_failed")?;
        if passphrase_bytes.len() as u64 != metadata.len() {
            return Err("identity.dev_auto_login_passphrase_file_read_failed");
        }
        file.seek(std::io::SeekFrom::Start(0))
            .map_err(|_| "identity.dev_auto_login_passphrase_file_zero_failed")?;
        let zeroes = vec![0_u8; passphrase_bytes.len()];
        file.write_all(&zeroes)
            .map_err(|_| "identity.dev_auto_login_passphrase_file_zero_failed")?;
        file.flush()
            .map_err(|_| "identity.dev_auto_login_passphrase_file_zero_failed")?;
        file.sync_all()
            .map_err(|_| "identity.dev_auto_login_passphrase_file_zero_failed")?;
        drop(file);
        std::fs::remove_file(passphrase_file)
            .map_err(|_| "identity.dev_auto_login_passphrase_file_remove_failed")?;
        std::str::from_utf8(&passphrase_bytes)
            .map(str::to_owned)
            .map_err(|_| "identity.dev_auto_login_passphrase_file_read_failed")
    })();
    passphrase_bytes.fill(0);
    result
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use yichen_contracts::{CommandEnvelope, CommandOutcome};
    use yichen_identity::{
        FormalIdentityPackageService, KdfParameters, ProtectedSecretRef, ProtectedSecretStore,
        ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes, SecretInput,
    };

    use super::*;
    use crate::ipc::fresh_trace;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[derive(Default)]
    struct MemorySecretStore {
        values: Mutex<HashMap<String, SecretBytes>>,
    }

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let secret = SecretBytes::from_bytes(secret.expose().to_vec()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })?;
            let mut values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret);
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            let secret = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(secret.expose().to_vec()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.values
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    struct FailingSecretStore {
        panic_on_store: bool,
    }

    struct PanicOnceSecretStore {
        panic_pending: AtomicBool,
        inner: MemorySecretStore,
    }

    impl PanicOnceSecretStore {
        fn new() -> Self {
            Self {
                panic_pending: AtomicBool::new(true),
                inner: MemorySecretStore::default(),
            }
        }
    }

    impl ProtectedSecretStore for PanicOnceSecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            assert!(
                !self.panic_pending.swap(false, Ordering::SeqCst),
                "injected one-time protected-store panic"
            );
            self.inner.store_new(reference, secret)
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            self.inner.load(reference)
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.inner.delete(reference)
        }
    }

    impl ProtectedSecretStore for FailingSecretStore {
        fn store_new(
            &self,
            _reference: &ProtectedSecretRef,
            _secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            assert!(!self.panic_on_store, "injected protected-store panic");
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::Unavailable,
            ))
        }

        fn load(
            &self,
            _reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ))
        }

        fn delete(&self, _reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ))
        }
    }

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-desktop-auth-{}-{}",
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

    fn state(root: &TestRoot) -> DesktopIdentityState {
        state_with_store(root, Box::<MemorySecretStore>::default())
    }

    fn native_reauth_fixture(state: &DesktopIdentityState) -> AuthenticatedInterconnectScope {
        let response = state.handle_create(create_request("native-reauth-create")).unwrap();
        assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
        let response = state.handle_confirm_backup(CommandEnvelope::new(fresh_trace().unwrap(),
            "native-reauth-backup", IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {}).unwrap()).unwrap();
        assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
        state.authenticated_interconnect_scope().unwrap().unwrap()
    }

    #[test]
    fn schedule_poll_scope_is_fresh_and_never_falls_back_when_identity_is_busy() {
        let root = TestRoot::new();
        let state = state(&root);
        assert!(state.try_authenticated_interconnect_scope().unwrap().is_none());
        let expected = native_reauth_fixture(&state);
        let observed = state.try_authenticated_interconnect_scope().unwrap().unwrap();
        assert_eq!(observed.epoch, expected.epoch);
        assert_eq!(observed.native, expected.native);
        assert!(observed.profile == expected.profile);
        assert_eq!(observed.identity_public_key, expected.identity_public_key);
        assert_eq!(observed.device_public_key, expected.device_public_key);
        let session = state.session().unwrap();
        assert_eq!(state.try_authenticated_interconnect_scope().err(), Some("identity.session_busy"));
        drop(session);
        state.handle_logout(test_request("schedule-logout", IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {})).unwrap();
        assert!(state.try_authenticated_interconnect_scope().unwrap().is_none());
        let login = state.handle_login(login_request("schedule-relogin")).unwrap();
        assert!(matches!(login.outcome, CommandOutcome::Succeeded { .. }));
        assert_ne!(state.try_authenticated_interconnect_scope().unwrap().unwrap().epoch, expected.epoch);
    }

    #[test]
    fn native_beichen_sidebar_scope_stays_stale_after_same_device_login() {
        use crate::browser_service::{ConversationBrowserScope, ConversationBrowserViewer};

        let root = TestRoot::new();
        let state = state(&root);
        let admitted = native_reauth_fixture(&state);
        let session_id = "261113134256";
        let old = ConversationBrowserScope::from_native_beichen(&admitted, session_id, 7).unwrap();
        old.check_live(&state).unwrap();

        state.handle_logout(test_request("sidebar-logout", IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {})).unwrap();
        assert!(old.check_live(&state).is_err());
        let login = state.handle_login(login_request("sidebar-relogin")).unwrap();
        assert!(matches!(login.outcome, CommandOutcome::Succeeded { .. }));
        let renewed = state.authenticated_interconnect_scope().unwrap().unwrap();
        assert_eq!(admitted.native, renewed.native);
        assert_ne!(admitted.epoch, renewed.epoch);
        assert_eq!(state.check_interconnect_scope(&admitted), Err("remote.request_context_changed"));
        assert!(old.check_live(&state).is_err());
        assert!(!old.visible_to(&ConversationBrowserViewer::for_native_session(&renewed, session_id)));
        ConversationBrowserScope::from_native_beichen(&renewed, session_id, 8).unwrap().check_live(&state).unwrap();
    }

    #[test]
    fn pdi_commit_admission_releases_session_mutex_and_orders_logout_after_commit() {
        use std::sync::mpsc;
        use std::time::Duration;
        let root = TestRoot::new();
        let state = Arc::new(state(&root));
        let scope = native_reauth_fixture(&state);
        let admission = state.enter_interconnect_commit(&scope).unwrap();
        assert!(state.session.try_lock().is_ok(), "DB commit must not own the identity session mutex");
        let (started_tx, started_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let worker_state = state.clone();
        let logout = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = worker_state.revoke_for_logout(test_request(
                "pdi-ordered-logout", IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {},
            ));
            finished_tx.send(result.is_ok()).unwrap();
        });
        started_rx.recv().unwrap();
        let revoked_before_commit = finished_rx.recv_timeout(Duration::from_millis(50)).is_ok();
        drop(admission);
        let revoked_after_commit = if revoked_before_commit { true }
            else { finished_rx.recv_timeout(Duration::from_secs(10)).unwrap() };
        logout.join().unwrap();
        assert!(!revoked_before_commit);
        assert!(revoked_after_commit);
        assert!(state.enter_interconnect_commit(&scope).is_err());
    }

    #[test]
    fn governance_bootstrap_releases_session_for_pdi_and_orders_logout_after_persistence() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = TestRoot::new();
        let state = Arc::new(state(&root));
        let scope = native_reauth_fixture(&state);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let bootstrap_state = state.clone();
        let principal = scope.native.native_principal_id.clone();
        let bootstrap = std::thread::spawn(move || {
            bootstrap_state.with_pending_governance_passphrase(&principal, |_| {
                assert!(bootstrap_state.session.try_lock().is_ok());
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        });
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        // This is the same final native admission used by a directory SQL commit.
        let pdi = state.enter_interconnect_commit(&scope).unwrap();
        drop(pdi);
        let (logout_started_tx, logout_started_rx) = mpsc::channel();
        let (logout_finished_tx, logout_finished_rx) = mpsc::channel();
        let logout_state = state.clone();
        let logout = std::thread::spawn(move || {
            logout_started_tx.send(()).unwrap();
            let result = logout_state.revoke_for_logout(test_request(
                "governance-ordered-logout", IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {},
            ));
            logout_finished_tx.send(result.is_ok()).unwrap();
        });
        logout_started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let revoked_early = logout_finished_rx.recv_timeout(Duration::from_millis(50)).is_ok();
        release_tx.send(()).unwrap();
        assert_eq!(bootstrap.join().unwrap(), Ok(Some(())));
        let revoked_after = if revoked_early { true }
            else { logout_finished_rx.recv_timeout(Duration::from_secs(10)).unwrap() };
        logout.join().unwrap();
        assert!(!revoked_early, "logout must not overtake an accepted credential persistence");
        assert!(revoked_after);
        assert_eq!(state.enter_interconnect_commit(&scope).err(), Some("remote.request_context_changed"));
        assert_eq!(state.with_pending_governance_passphrase(&scope.native.native_principal_id,
            |_| panic!("logged-out session must not expose its secret")), Ok(None::<()>));
    }

    #[test]
    fn governance_bootstrap_preserves_failure_and_serializes_single_successful_consumption() {
        use std::sync::mpsc;
        use std::time::Duration;

        let root = TestRoot::new();
        let state = Arc::new(state(&root));
        let scope = native_reauth_fixture(&state);
        let principal = scope.native.native_principal_id.clone();
        assert_eq!(state.with_pending_governance_passphrase("wrong-principal", |_| Ok(())),
            Err("identity.native_principal_mismatch"));
        assert_eq!(state.with_pending_governance_passphrase(&principal, |_| Err::<(), _>("synthetic.persistence_failed")),
            Err("synthetic.persistence_failed"));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let first_state = state.clone();
        let first_principal = principal.clone();
        let first_calls = calls.clone();
        let first = std::thread::spawn(move || first_state.with_pending_governance_passphrase(&first_principal, |_| {
            first_calls.fetch_add(1, Ordering::SeqCst);
            entered_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(())
        }));
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let duplicate_state = state.clone();
        let duplicate_principal = principal.clone();
        let duplicate_calls = calls.clone();
        let duplicate = std::thread::spawn(move || duplicate_state.with_pending_governance_passphrase(&duplicate_principal, |_| {
            duplicate_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        release_tx.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Ok(Some(())));
        assert_eq!(duplicate.join().unwrap(), Ok(None));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.with_pending_governance_passphrase(&principal, |_| Ok(())), Ok(None));
    }

    #[test]
    fn pdi_admission_diagnostics_distinguish_busy_fence_session_and_changed_scope() {
        let root = TestRoot::new();
        let state = state(&root);
        let scope = native_reauth_fixture(&state);
        let (_, output) = crate::interconnect_debug::capture_records(|| {
            let fence = state.interconnect_commit_admission.write().unwrap();
            assert_eq!(state.enter_interconnect_commit(&scope).err(), Some("identity.commit_admission_busy"));
            drop(fence);
            let session = state.session().unwrap();
            assert_eq!(state.enter_interconnect_commit(&scope).err(), Some("identity.commit_admission_busy"));
            drop(session);
            assert!(state.enter_interconnect_commit(&scope).is_ok(), "released contention does not revoke authorization");
            let mut stale = scope.clone();
            stale.epoch.push('x');
            assert_eq!(state.enter_interconnect_commit(&stale).err(), Some("remote.request_context_changed"));
        });
        let records: serde_json::Value = serde_json::from_str(&output).unwrap();
        let records = records["records"].as_array().unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0]["stage"], "identity.commit_admission.fence");
        assert_eq!(records[1]["stage"], "identity.commit_admission.session");
        assert_eq!(records[2]["stage"], "identity.commit_admission.scope");
        assert_eq!(records[0]["code"], "identity.commit_admission_busy");
        assert_eq!(records[1]["code"], "identity.commit_admission_busy");
        assert_eq!(records[2]["code"], "remote.request_context_changed");
        assert!(!output.contains(&scope.native.native_principal_id));
    }

    #[test]
    fn native_login_reauth_checks_real_password_candidate_scope_and_freshness_without_mutation() {
        let root = TestRoot::new();
        let state = state(&root);
        let scope = native_reauth_fixture(&state);
        let directory = scope.profile.paths().identity_directory();
        let files = [directory.join(FORMAL_IDENTITY_PACKAGE_FILE), directory.join("current.ydevice"),
            directory.parent().unwrap().join("catalog.json")];
        let original: Vec<_> = files.iter().map(|path| fs::read(path).unwrap()).collect();
        let hash = "a".repeat(64);
        let now = unix_time_ms().unwrap();
        assert!(SecretInput::from_utf8(String::new()).is_err());
        assert!(state.reauthenticate_native_login(&scope, NativeLoginReauthPurpose::RepairRestore,
            "repair-original", &hash, &SecretInput::from_utf8("incorrect passphrase".to_owned()).unwrap(), now).is_err());
        let proof = state.reauthenticate_native_login(&scope, NativeLoginReauthPurpose::RepairRestore,
            "repair-original", &hash, &SecretInput::from_utf8("test identity passphrase".to_owned()).unwrap(), now).unwrap();
        proof.validate_for(&state, NativeLoginReauthPurpose::RepairRestore, "repair-original", &hash, unix_time_ms().unwrap()).unwrap();
        for (purpose, proposal, candidate) in [
            (NativeLoginReauthPurpose::RepairStructure, "repair-original", hash.clone()),
            (NativeLoginReauthPurpose::RepairRestore, "repair-other", hash.clone()),
            (NativeLoginReauthPurpose::RepairRestore, "repair-original", "b".repeat(64)),
        ] {
            assert!(proof.validate_for(&state, purpose, proposal, &candidate, unix_time_ms().unwrap()).is_err());
        }
        assert!(proof.validate_for(&state, NativeLoginReauthPurpose::RepairRestore, "repair-original", &hash,
            proof.expires_at_unix_ms()).is_err());
        let foreign_root = TestRoot::new();
        let foreign = state_with_store(&foreign_root, Box::<MemorySecretStore>::default());
        assert!(proof.validate_for(&foreign, NativeLoginReauthPurpose::RepairRestore, "repair-original", &hash, unix_time_ms().unwrap()).is_err());
        let mut altered = scope.clone();
        altered.identity_public_key = "b".repeat(64);
        assert!(state.reauthenticate_native_login(&altered, NativeLoginReauthPurpose::RepairRestore,
            "repair-original", &hash, &SecretInput::from_utf8("test identity passphrase".to_owned()).unwrap(), now).is_err());
        for (path, bytes) in files.iter().zip(original) { assert_eq!(fs::read(path).unwrap(), bytes); }
        assert_eq!(state.authenticated_interconnect_scope().unwrap().unwrap().epoch, scope.epoch);
    }

    #[test]
    fn native_login_reauth_rejects_replaced_person_and_independently_registered_device() {
        let root = TestRoot::new();
        let state = state(&root);
        let scope = native_reauth_fixture(&state);
        let foreign_root = TestRoot::new();
        let foreign = state_with_store(&foreign_root, Box::<MemorySecretStore>::default());
        let foreign_scope = native_reauth_fixture(&foreign);
        let package = scope.profile.paths().identity_directory().join(FORMAL_IDENTITY_PACKAGE_FILE);
        let original = fs::read(&package).unwrap();
        fs::copy(foreign_scope.profile.paths().identity_directory().join(FORMAL_IDENTITY_PACKAGE_FILE), &package).unwrap();
        let password = SecretInput::from_utf8("test identity passphrase".to_owned()).unwrap();
        assert!(state.reauthenticate_native_login(&scope, NativeLoginReauthPurpose::RepairRestore,
            "repair-replaced-person", &"a".repeat(64), &password, unix_time_ms().unwrap()).is_err());
        fs::write(&package, original).unwrap();
        let unlocked = FormalIdentityPackageService::new().unlock_path(&package, &scope.native.account_name, &password).unwrap();
        let other_path = scope.profile.paths().identity_directory().join("other-device.ydevice");
        let second = DeviceRegistrationService::new(state.secret_store.as_ref()).provision_current_device_with_hardware(
            &other_path, &unlocked, "Independent synthetic device", DeviceType::Desktop, None, unix_time_ms().unwrap()).unwrap().commit();
        assert_ne!(second.license().device_id().as_str(), scope.native.device_id);
        fs::copy(other_path, scope.profile.paths().identity_directory().join("current.ydevice")).unwrap();
        assert!(state.reauthenticate_native_login(&scope, NativeLoginReauthPurpose::RepairRestore,
            "repair-replaced-device", &"a".repeat(64), &password, unix_time_ms().unwrap()).is_err());
    }

    #[test]
    fn native_login_reauth_releases_session_during_io_and_rejects_changed_epoch() {
        use std::sync::Barrier;
        struct BlockingStore {
            inner: MemorySecretStore, armed: Arc<AtomicBool>, entered: Arc<Barrier>, release: Arc<Barrier>,
        }
        impl ProtectedSecretStore for BlockingStore {
            fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
                self.inner.store_new(reference, secret)
            }
            fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
                if self.armed.swap(false, Ordering::SeqCst) { self.entered.wait(); self.release.wait(); }
                self.inner.load(reference)
            }
            fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> { self.inner.delete(reference) }
        }
        let root = TestRoot::new();
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let state = Arc::new(state_with_store(&root, Box::new(BlockingStore { inner: MemorySecretStore::default(),
            armed: armed.clone(), entered: entered.clone(), release: release.clone() })));
        let scope = native_reauth_fixture(&state);
        armed.store(true, Ordering::SeqCst);
        let worker = state.clone();
        let operation = std::thread::spawn(move || worker.reauthenticate_native_login(&scope,
            NativeLoginReauthPurpose::RepairRestore, "repair-epoch", &"a".repeat(64),
            &SecretInput::from_utf8("test identity passphrase".to_owned()).unwrap(), unix_time_ms().unwrap()));
        entered.wait();
        let changed = if let Ok(mut session) = state.session.try_lock() {
            session.as_mut().unwrap().epoch = random_hex(16).unwrap(); true
        } else { false };
        release.wait();
        assert!(operation.join().unwrap().is_err());
        assert!(changed, "reauthentication must not hold the session guard during device I/O");
    }

    #[test]
    fn status_observation_does_not_wait_for_identity_changes() {
        let root = TestRoot::new();
        let state = state(&root);
        assert_eq!(state.try_authenticated_scope().expect("scope"), None);
        let _changing_identity = state.session.lock().expect("session lock");
        assert_eq!(
            state.try_authenticated_scope(),
            Err("system_job_status.identity_busy")
        );
    }

    fn state_with_store(
        root: &TestRoot,
        secret_store: Box<dyn ProtectedSecretStore>,
    ) -> DesktopIdentityState {
        let data_root = root.0.join("data");
        let layout = DataRootLayout::initialize(
            &std::env::current_exe().expect("current test executable"),
            Some(&data_root),
        )
        .expect("data root");
        DesktopIdentityState::new_with_secret_store_for_test(layout, "1".repeat(64), secret_store)
    }

    fn create_request(command_id: &str) -> CommandEnvelope<IdentityCreateRequest> {
        CommandEnvelope::new(
            fresh_trace().expect("trace"),
            command_id,
            IDENTITY_CREATE_COMMAND,
            IdentityCreateRequest {
                account_name: "test-account".to_owned(),
                display_name: "Test Person".to_owned(),
                device_name: "Test Device".to_owned(),
                passphrase: "test identity passphrase".to_owned(),
            },
        )
        .expect("create request")
    }

    fn candidate(preparation: IdentityAuthPreparation) -> PreparedIdentityAuth {
        match preparation {
            IdentityAuthPreparation::Prepared(candidate) => candidate,
            IdentityAuthPreparation::Rejected(_) => panic!("identity preparation must succeed"),
        }
    }

    fn login_request(command_id: &str) -> CommandEnvelope<IdentityLoginRequest> {
        test_request(
            command_id,
            IDENTITY_LOGIN_COMMAND,
            IdentityLoginRequest {
                account_name: "test-account".to_owned(),
                passphrase: "test identity passphrase".to_owned(),
            },
        )
    }

    fn assert_no_authenticated_admission(state: &DesktopIdentityState) {
        assert!(!state.is_authenticated().expect("authentication"));
        assert!(state.authenticated_person_id().expect("person").is_none());
        assert!(state.authenticated_workspace_id().expect("workspace").is_none());
        assert!(state.authenticated_layout_directory().expect("layout").is_none());
        assert!(state.authenticated_component_context().expect("component").is_none());
        assert!(state.authenticated_browser_context().expect("browser").is_none());
        assert!(state.authenticated_workspace_database_context().expect("database").is_none());
        assert!(state.authenticated_native_identity_context().expect("native context").is_none());
        assert!(state.authenticated_interconnect_scope().expect("interconnect").is_none());
        assert!(state.with_authenticated_interconnect_material(|_, _, _| ()).expect("root material").is_none());
    }

    #[test]
    fn prepared_create_cleanup_failure_keeps_durable_identity_locked_and_login_can_recover() {
        let root = TestRoot::new();
        let state = state(&root);
        let prepared = candidate(state.prepare_create(create_request("prepare-create")).expect("prepare"));
        let person_id = prepared.session.identity.person_id().as_str().to_owned();
        let registration_path = state
            .existing_registration_path(&prepared.session.identity)
            .unwrap_or_else(|_| panic!("prepared registration is present"));
        let package_path = state.data_root.directory(DataDirectory::Identities).join(&person_id).join(FORMAL_IDENTITY_PACKAGE_FILE);
        let profile_path = state.data_root.directory(DataDirectory::Identities).join(&person_id).join("profile.json");
        let registry_path = state.data_root.directory(DataDirectory::Identities).join("catalog.json");
        let original_files = [&registration_path, &package_path, &profile_path, &registry_path]
            .map(|path| fs::read(path).expect("durable file"));
        assert_no_authenticated_admission(&state);
        let status = state.status().expect("locked durable registration");
        assert_eq!(status.phase, IdentityAuthPhase::Locked);
        assert_eq!(status.setup_state, IdentitySetupState::Ready);
        assert_eq!(status.identity_count, 1);
        assert_eq!(status.identities[0].account_name, "test-account");

        let coordinator = crate::DesktopAuthenticatedRuntimeWarmupState::default();
        assert_eq!(coordinator.cleanup_identity_scopes(|old_person| {
            assert_eq!(old_person, None);
            assert_no_authenticated_admission(&state);
            Err("synthetic.cleanup_failed")
        }), Err("synthetic.cleanup_failed"));
        drop(prepared);
        assert_no_authenticated_admission(&state);
        for (path, bytes) in [&registration_path, &package_path, &profile_path, &registry_path].into_iter().zip(original_files) {
            assert_eq!(fs::read(path).expect("retained file"), bytes);
        }

        let retry = candidate(state.prepare_login(login_request("prepare-retry")).expect("retry"));
        assert_eq!(retry.session.identity.person_id().as_str(), person_id);
        assert_eq!(coordinator.cleanup_identity_scopes(|old_person| {
            assert_eq!(old_person, None);
            assert_no_authenticated_admission(&state);
            Ok(())
        }), Ok(()));
        let response = state.begin_publication(retry).expect("publication").finish(Ok(())).expect("finish");
        let CommandOutcome::Succeeded { data } = response.outcome else { panic!("retry response"); };
        assert_eq!(data.status.phase, IdentityAuthPhase::BackupConfirmationRequired);
        state.handle_confirm_backup(test_request("retry-backup", IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {})).expect("confirm");
        assert_eq!(state.authenticated_person_id().expect("person"), Some(person_id));
    }

    #[test]
    fn publication_failure_drop_and_foreign_candidate_never_expose_a_session() {
        let root = TestRoot::new();
        let other_root = TestRoot::new();
        let other = state(&other_root);
        let state = state(&root);
        let prepared = candidate(state.prepare_create(create_request("publication-create")).expect("prepare"));
        let publication = state.begin_publication(prepared).expect("publication");
        assert_eq!(state.try_authenticated_scope(), Err("system_job_status.identity_busy"));
        assert!(matches!(publication.finish(Err("synthetic.transition_failed")), Err("synthetic.transition_failed")));
        assert_no_authenticated_admission(&state);
        assert_eq!(state.status().expect("status").identity_count, 1);

        let retry = candidate(state.prepare_login(login_request("publication-drop")).expect("prepare"));
        drop(state.begin_publication(retry).expect("publication"));
        assert_no_authenticated_admission(&state);
        let foreign = candidate(state.prepare_login(login_request("publication-foreign")).expect("prepare"));
        assert!(matches!(other.begin_publication(foreign), Err("identity.prepared_state_mismatch")));
        assert_no_authenticated_admission(&state);
        assert_no_authenticated_admission(&other);
        let retry = candidate(state.prepare_login(login_request("publication-retry")).expect("prepare"));
        state.begin_publication(retry).expect("publication").finish(Ok(())).expect("successful finish");
        assert!(state.session().expect("session").is_some());
        assert_eq!(other.status().expect("other status").identity_count, 0);
    }

    #[test]
    fn prepared_import_cannot_mix_old_scope_and_both_durable_accounts_remain_usable() {
        let root = TestRoot::new();
        let source_root = TestRoot::new();
        let state = state(&root);
        state.handle_create(create_request("scope-original-create")).expect("create original");
        state.handle_confirm_backup(test_request("scope-original-confirm", IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {})).expect("confirm original");
        let old_scope = state.authenticated_interconnect_scope().expect("scope").expect("old scope");
        let old_package = state.data_root.directory(DataDirectory::Identities).join(&old_scope.native.owner_person_id).join(FORMAL_IDENTITY_PACKAGE_FILE);
        let old_bytes = fs::read(&old_package).expect("old package");
        let attempt = state.revoke_for_logout(test_request("scope-original-logout", IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {})).expect("revoke original");
        let coordinator = crate::DesktopAuthenticatedRuntimeWarmupState::default();
        coordinator.remember_cleanup_person(attempt.previous_person.as_deref());

        let source_path = source_root.0.join("next.yid");
        let password = SecretInput::from_utf8("next identity passphrase".to_owned())
            .expect("source password");
        let mut creation = FormalIdentityPackageService::new().create_at_path(
            &source_path, "next-account", "Next Person", &password, 1_750_000_000_000,
        ).expect("source package");
        creation.confirm_backup();
        drop(creation.into_unlocked().expect("confirmed source"));
        let prepared = candidate(state.prepare_import(test_request("scope-prepare-import", IDENTITY_IMPORT_COMMAND, IdentityImportRequest {
            source_package_path: source_path.to_string_lossy().into_owned(),
            account_name: "next-account".to_owned(),
            device_name: "Next Device".to_owned(),
            passphrase: "next identity passphrase".to_owned(),
        })).expect("prepare import"));
        let next_person = prepared.session.identity.person_id().as_str().to_owned();
        assert_ne!(next_person, old_scope.native.owner_person_id);
        assert_eq!(coordinator.cleanup_identity_scopes(|person_id| {
            assert_eq!(person_id, Some(old_scope.native.owner_person_id.as_str()));
            assert_no_authenticated_admission(&state);
            Err("synthetic.cleanup_failed")
        }), Err("synthetic.cleanup_failed"));
        drop(prepared);
        assert_eq!(state.status().expect("both durable accounts").identity_count, 2);
        assert_no_authenticated_admission(&state);
        let old_retry = candidate(state.prepare_login(login_request("scope-old-account-proof")).expect("old account still unlocks"));
        assert_eq!(old_retry.session.identity.person_id().as_str(), old_scope.native.owner_person_id);
        drop(old_retry);
        let next_retry = candidate(state.prepare_login(test_request("scope-next-account-retry", IDENTITY_LOGIN_COMMAND, IdentityLoginRequest {
            account_name: "next-account".to_owned(),
            passphrase: "next identity passphrase".to_owned(),
        })).expect("next account retry"));
        coordinator.cleanup_identity_scopes(|person_id| {
            assert_eq!(person_id, Some(old_scope.native.owner_person_id.as_str()));
            assert_no_authenticated_admission(&state);
            Ok(())
        }).expect("old scope settled");
        state.begin_publication(next_retry).expect("publication").finish(Ok(())).expect("finish");
        assert_eq!(state.authenticated_person_id().expect("new owner"), Some(next_person));
        assert_eq!(state.check_interconnect_scope(&old_scope), Err("remote.request_context_changed"));
        assert_eq!(fs::read(old_package).expect("old data retained"), old_bytes);
    }

    #[test]
    fn invalid_auth_requests_do_not_revoke_session_or_change_durable_registration() {
        let root = TestRoot::new();
        let state = state(&root);
        state.handle_create(create_request("invalid-request-create")).expect("create");
        state.handle_confirm_backup(test_request("invalid-request-confirm", IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {})).expect("confirm");
        let original_scope = state.authenticated_interconnect_scope().expect("scope").expect("authenticated scope");
        let registry_path = state.data_root.directory(DataDirectory::Identities).join("catalog.json");
        let registry_bytes = fs::read(&registry_path).expect("registry");
        let mut create = create_request("invalid-create");
        create.command = IDENTITY_STATUS_COMMAND.to_owned();
        assert!(matches!(state.prepare_create(create), Err("desktop.invalid_command_name")));
        let mut login = login_request("invalid-login");
        login.command = IDENTITY_STATUS_COMMAND.to_owned();
        assert!(matches!(state.prepare_login(login), Err("desktop.invalid_command_name")));
        let import = test_request("invalid-import", IDENTITY_STATUS_COMMAND, IdentityImportRequest {
            source_package_path: "not-read.yid".to_owned(),
            account_name: "test-account".to_owned(),
            device_name: "unused".to_owned(),
            passphrase: "test identity passphrase".to_owned(),
        });
        assert!(matches!(state.prepare_import(import), Err("desktop.invalid_command_name")));
        let logout = test_request("invalid-logout", IDENTITY_STATUS_COMMAND, IdentityLogoutRequest {});
        assert!(matches!(state.revoke_for_logout(logout), Err("desktop.invalid_command_name")));
        assert!(state.is_authenticated().expect("session unchanged"));
        state.check_interconnect_scope(&original_scope).expect("same scope");
        assert_eq!(fs::read(registry_path).expect("same registry"), registry_bytes);
    }

    fn test_request<T>(
        command_id: impl Into<String>,
        command: &str,
        payload: T,
    ) -> CommandEnvelope<T> {
        CommandEnvelope::new(fresh_trace().expect("trace"), command_id, command, payload)
            .expect("test request")
    }

    fn assert_authenticated_private_native_reads(
        identity: &DesktopIdentityState,
        expected: &IdentityAuthStatus,
        suffix: &str,
    ) {
        let profile = identity
            .authenticated_interconnect_profile()
            .expect("authenticated profile read")
            .expect("authenticated profile");
        assert_eq!(
            Some(profile.personal_workspace_id()),
            expected.personal_workspace_id.as_deref()
        );
        assert!(
            profile
                .paths()
                .identity_directory()
                .starts_with(identity.data_root.directory(DataDirectory::Identities))
        );

        let mode =
            crate::mode::DesktopModeState::new(&identity.data_root).expect("isolated runtime mode");
        let response = mode
            .handle_status(
                test_request(
                    format!("portable-mode-{suffix}"),
                    crate::mode::RUNTIME_MODE_STATUS_COMMAND,
                    yichen_contracts::RuntimeModeStatusRequest {},
                ),
                identity.is_authenticated().unwrap(),
            )
            .expect("native mode read");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("mode must be readable after identity login");
        };
        assert_eq!(data.mode, yichen_contracts::RuntimeMode::Personal);

        let runtime = crate::interconnect_runtime::DesktopInterconnectState::default();
        let workspaces = crate::workspace_directory::DesktopWorkspaceState::default();
        let response = crate::interconnect_commands::workspace_snapshot(
            identity,
            &mode,
            &runtime,
            &workspaces,
            test_request(
                format!("portable-workspaces-{suffix}"),
                crate::interconnect_commands::WORKSPACE_INTERCONNECT_SNAPSHOT_COMMAND,
                yichen_contracts::WorkspaceInterconnectSnapshotRequest {},
            ),
        )
        .expect("native workspace snapshot read");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("workspace snapshot must be readable after identity login");
        };
        assert_eq!(data.workspaces.entries.len(), 1);
        assert_eq!(
            data.workspaces.active_workspace_id.as_deref(),
            Some(profile.personal_workspace_id())
        );

        let components =
            crate::component_host::DesktopComponentState::new().expect("native component catalog");
        let response = crate::workspace_page::handle_page(
            identity,
            &components,
            &workspaces,
            test_request(
                format!("portable-page-{suffix}"),
                crate::workspace_page::WORKSPACE_PAGE_COMMAND,
                yichen_contracts::WorkspacePageRequest {
                    workspace_id: profile.personal_workspace_id().to_owned(),
                },
            ),
        )
        .expect("native current workspace page read");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("workspace page must be readable after identity login");
        };
        assert_eq!(data.workspace_id, profile.personal_workspace_id());
        assert_eq!(data.kind, yichen_contracts::WorkspaceEntryKind::LocalPersonal);

        let layout_directory = identity
            .authenticated_layout_directory()
            .expect("authenticated layout directory read")
            .expect("authenticated layout directory");
        assert_eq!(layout_directory.as_path(), profile.paths().layout_directory());
        let response = crate::layout::DesktopLayoutState::default()
            .handle_load(
                test_request(
                    format!("portable-layout-{suffix}"),
                    crate::layout::DESKTOP_LAYOUT_LOAD_COMMAND,
                    yichen_contracts::DesktopLayoutLoadRequest {
                        desktop_id: "desktop.personal".to_owned(),
                    },
                ),
                Some(&layout_directory),
            )
            .expect("native local layout read");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("layout must be readable after identity login");
        };
        assert_eq!(data.desktop_id, "desktop.personal");
        data.validate().expect("valid local layout");
    }

    /// Prepares a real, isolated identity for the separate Desktop acceptance
    /// process. The process itself must still use the normal dev-auto-login
    /// path; this fixture neither starts Beichen nor bypasses authentication.
    #[test]
    #[ignore = "creates an explicit real-acceptance identity under YICHEN_REAL_ACCEPTANCE_RUN_ROOT"]
    fn seed_real_acceptance_identity_for_dev_auto_login() {
        const RUN_ROOT_ENV: &str = "YICHEN_REAL_ACCEPTANCE_RUN_ROOT";
        const ACCOUNT_NAME: &str = "beichen-real-acceptance";

        let requested_root = std::env::var_os(RUN_ROOT_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("{RUN_ROOT_ENV} must name the prepared isolated run root"));
        assert!(requested_root.is_absolute(), "run root must be absolute");
        let metadata = fs::symlink_metadata(&requested_root).expect("run root must exist");
        assert!(metadata.is_dir(), "run root must be a directory");
        assert!(
            !metadata.file_type().is_symlink(),
            "run root must not be a symbolic link"
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            assert_eq!(
                metadata.file_attributes() & 0x400,
                0,
                "run root must not be a reparse point"
            );
        }
        let run_root = requested_root.canonicalize().expect("canonical run root");
        let data_root = run_root.join("data");
        let passphrase_file = run_root.join("dev-passphrase.txt");
        let receipt_file = run_root.join("identity-seed.json");
        assert!(
            !passphrase_file.exists() && !receipt_file.exists(),
            "fixture output already exists; use a new isolated run root"
        );
        let identities = data_root.join(DataDirectory::Identities.relative_path());
        if identities.exists() {
            assert!(
                fs::read_dir(&identities)
                    .expect("read existing identities root")
                    .next()
                    .is_none(),
                "fixture refuses an existing identity registry"
            );
        }

        let layout = DataRootLayout::initialize(
            &std::env::current_exe().expect("current test executable"),
            Some(&data_root),
        )
        .expect("initialize isolated data root");
        let state = DesktopIdentityState::new(layout);
        let passphrase = random_hex(32).expect("generate one-time passphrase");
        let created = state
            .handle_create(
                CommandEnvelope::new(
                    fresh_trace().expect("create trace"),
                    "real-acceptance-identity-create",
                    IDENTITY_CREATE_COMMAND,
                    IdentityCreateRequest {
                        account_name: ACCOUNT_NAME.to_owned(),
                        display_name: "Beichen Real Acceptance".to_owned(),
                        device_name: "Beichen Acceptance Desktop".to_owned(),
                        passphrase: passphrase.clone(),
                    },
                )
                .expect("create command"),
            )
            .expect("create response");
        let created = match created.outcome {
            CommandOutcome::Succeeded { data } => data,
            CommandOutcome::Failed { error } => {
                panic!("real acceptance identity creation failed: {}", error.code)
            }
        };
        assert_eq!(
            created.status.phase,
            IdentityAuthPhase::BackupConfirmationRequired
        );
        let person_id = created.status.person_id.expect("created person id");

        let confirmed = state
            .handle_confirm_backup(
                CommandEnvelope::new(
                    fresh_trace().expect("confirmation trace"),
                    "real-acceptance-identity-confirm",
                    IDENTITY_CONFIRM_BACKUP_COMMAND,
                    IdentityBackupConfirmRequest {},
                )
                .expect("confirmation command"),
            )
            .expect("confirmation response");
        let confirmed = match confirmed.outcome {
            CommandOutcome::Succeeded { data } => data,
            CommandOutcome::Failed { error } => {
                panic!(
                    "real acceptance identity backup confirmation failed: {}",
                    error.code
                )
            }
        };
        assert_eq!(confirmed.status.phase, IdentityAuthPhase::Authenticated);
        drop(state);

        let mut passphrase_output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&passphrase_file)
            .expect("create one-time passphrase file");
        use std::io::Write;
        passphrase_output
            .write_all(passphrase.as_bytes())
            .expect("write one-time passphrase");
        passphrase_output
            .sync_all()
            .expect("sync one-time passphrase");
        drop(passphrase_output);

        let receipt = serde_json::json!({
            "schema_version": 1,
            "account_name": ACCOUNT_NAME,
            "person_id": person_id,
        });
        let receipt_bytes = serde_json::to_vec(&receipt).expect("encode identity seed receipt");
        let mut receipt_output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&receipt_file)
            .expect("create identity seed receipt");
        receipt_output
            .write_all(&receipt_bytes)
            .expect("write identity seed receipt");
        receipt_output
            .sync_all()
            .expect("sync identity seed receipt");
    }

    #[test]
    fn locked_bootstrap_loads_no_identity_and_create_establishes_session() {
        let root = TestRoot::new();
        let state = state(&root);
        let identities = state.data_root.directory(DataDirectory::Identities);
        let identity_root_has_no_identity_directories = || {
            fs::read_dir(&identities)
                .expect("identity root")
                .filter_map(Result::ok)
                .all(|entry| !entry.path().is_dir())
        };
        assert!(identity_root_has_no_identity_directories());

        let status_request = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "status-01",
            IDENTITY_STATUS_COMMAND,
            IdentityAuthStatusRequest {},
        )
        .expect("status request");
        let status = state
            .handle_status(status_request)
            .expect("status response");
        let CommandOutcome::Succeeded { data: status } = status.outcome else {
            panic!("status must succeed");
        };
        assert_eq!(status.phase, IdentityAuthPhase::Locked);
        assert_eq!(
            status.setup_state,
            IdentitySetupState::FirstRegistrationRequired
        );
        assert_eq!(status.identity_count, 0);
        assert!(identity_root_has_no_identity_directories());

        let create = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "create-01",
            IDENTITY_CREATE_COMMAND,
            IdentityCreateRequest {
                account_name: "test-account".to_owned(),
                display_name: "Test Person".to_owned(),
                device_name: "Test Device".to_owned(),
                passphrase: "test identity passphrase".to_owned(),
            },
        )
        .expect("create request");
        let created = state.handle_create(create).expect("create response");
        let created = match created.outcome {
            CommandOutcome::Succeeded { data } => data,
            CommandOutcome::Failed { error } => {
                panic!("create must succeed, got {error:?}")
            }
        };
        assert_eq!(
            created.status.phase,
            IdentityAuthPhase::BackupConfirmationRequired
        );
        assert_eq!(created.status.setup_state, IdentitySetupState::Ready);
        assert_eq!(created.status.identity_count, 1);
        let package_path = PathBuf::from(
            created
                .package_location
                .as_ref()
                .expect("fixed package location"),
        );
        assert!(created.device_created);
        assert!(!state.is_authenticated().expect("pending auth state"));
        assert!(package_path.exists());
        assert!(identities.join("catalog.json").is_file());

        let person_id = created.status.person_id.expect("person id");
        let device_id = created.status.device_id.expect("device id");
        let workspace_id = created
            .status
            .personal_workspace_id
            .expect("personal workspace id");
        let identity_directory = identities.join(&person_id);
        assert!(identity_directory.join("profile.json").is_file());
        assert!(!identity_directory.join("browser-profile").exists());
        assert!(!identity_directory.join("browser-module-v2").exists());
        for name in ["browser-profile", "browser-service", "browser-module-v2"] {
            fs::write(identity_directory.join(name), b"browser-state-unavailable")
                .expect("blocked browser path");
        }
        assert!(identity_directory.join("layouts").is_dir());
        assert!(
            state
                .data_root
                .directory(DataDirectory::Workspaces)
                .join(&workspace_id)
                .is_dir()
        );

        let confirm = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "confirm-01",
            IDENTITY_CONFIRM_BACKUP_COMMAND,
            IdentityBackupConfirmRequest {},
        )
        .expect("confirm request");
        let confirmed = state
            .handle_confirm_backup(confirm)
            .expect("confirm response");
        let CommandOutcome::Succeeded { data: confirmed } = confirmed.outcome else {
            panic!("backup confirmation must succeed");
        };
        assert_eq!(confirmed.status.phase, IdentityAuthPhase::Authenticated);
        assert!(state.is_authenticated().expect("authenticated state"));
        let original_scope = state.authenticated_interconnect_scope().unwrap().unwrap();
        state.check_interconnect_scope(&original_scope).unwrap();
        assert_eq!(
            state
                .authenticated_browser_context()
                .expect("browser context lookup"),
            Some(AuthenticatedBrowserContext {
                person_id: person_id.clone(),
                device_id: device_id.clone(),
                identity_directory: fs::canonicalize(&identity_directory).expect("identity root"),
            })
        );

        let logout = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "logout-01",
            IDENTITY_LOGOUT_COMMAND,
            IdentityLogoutRequest {},
        )
        .expect("logout request");
        let logged_out = state.handle_logout(logout).expect("logout response");
        let CommandOutcome::Succeeded { data: logged_out } = logged_out.outcome else {
            panic!("logout must succeed");
        };
        assert_eq!(logged_out.phase, IdentityAuthPhase::Locked);
        assert!(identity_directory.join("profile.json").is_file());
        assert_eq!(
            state
                .authenticated_browser_context()
                .expect("logged-out browser context lookup"),
            None
        );

        let login = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "login-01",
            IDENTITY_LOGIN_COMMAND,
            IdentityLoginRequest {
                account_name: "test-account".to_owned(),
                passphrase: "test identity passphrase".to_owned(),
            },
        )
        .expect("login request");
        let logged_in = state.handle_login(login).expect("login response");
        let CommandOutcome::Succeeded { data: logged_in } = logged_in.outcome else {
            panic!("login must succeed");
        };
        assert!(!logged_in.device_created);
        for name in ["browser-profile", "browser-service", "browser-module-v2"] {
            assert_eq!(
                fs::read(identity_directory.join(name)).expect("untouched browser path"),
                b"browser-state-unavailable"
            );
        }
        let renewed_scope = state.authenticated_interconnect_scope().unwrap().unwrap();
        assert_eq!(
            original_scope.native.owner_person_id,
            renewed_scope.native.owner_person_id
        );
        assert_eq!(
            original_scope.native.device_id,
            renewed_scope.native.device_id
        );
        assert_ne!(original_scope.epoch, renewed_scope.epoch);
        assert_eq!(
            state.check_interconnect_scope(&original_scope),
            Err("remote.request_context_changed")
        );
        let mut old_material_used = false;
        assert_eq!(
            state.with_current_interconnect_material(&original_scope, |_, _, _| {
                old_material_used = true;
                Ok(())
            }),
            Err("remote.request_context_changed")
        );
        assert!(!old_material_used);
        state.check_interconnect_scope(&renewed_scope).unwrap();
        assert_eq!(
            logged_in.status.personal_workspace_id.as_deref(),
            Some(workspace_id.as_str())
        );

        let reference =
            ProtectedSecretRef::new(format!("device.{device_id}")).expect("secret reference");
        state
            .secret_store
            .delete(&reference)
            .expect("clean credential manager test entry");
    }

    #[test]
    fn package_and_device_errors_map_to_safe_stable_codes() {
        assert_eq!(
            map_device_error(DeviceRegistrationErrorKind::SecretMissing).code,
            "identity.device_secret_missing"
        );
        assert_eq!(
            map_device_error(DeviceRegistrationErrorKind::IoFailure).code,
            "identity.device_registration_unreadable"
        );
        assert_eq!(
            map_device_error(DeviceRegistrationErrorKind::SecretStoreResourceExhausted).code,
            "identity.device_secret_store_resource_exhausted"
        );
        assert_eq!(
            map_package_error(IdentityPackageErrorKind::PackageAuthenticationFailed).code,
            "identity.package_authentication_failed"
        );
        assert_eq!(
            map_device_error(DeviceRegistrationErrorKind::SecretInvalid).code,
            "identity.device_integrity_failed"
        );
    }

    #[test]
    fn existing_package_registration_creates_local_device_and_default_identity() {
        let root = TestRoot::new();
        let package_path = root.0.join("existing.yid");
        let password =
            SecretInput::from_utf8("existing identity passphrase".to_owned()).expect("password");
        let package_service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package service");
        let mut creation = package_service
            .create_at_path(
                &package_path,
                "existing-account",
                "Existing Person",
                &password,
                1_750_000_000_000,
            )
            .expect("package");
        creation.confirm_backup();
        drop(creation.into_unlocked().expect("confirmed package"));

        let state = state(&root);
        let request = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "import-01",
            IDENTITY_IMPORT_COMMAND,
            IdentityImportRequest {
                source_package_path: package_path.to_string_lossy().into_owned(),
                account_name: "existing-account".to_owned(),
                device_name: "Imported Device".to_owned(),
                passphrase: "existing identity passphrase".to_owned(),
            },
        )
        .expect("request");
        let imported = state.handle_import(request).expect("response");
        let imported = match imported.outcome {
            CommandOutcome::Succeeded { data } => data,
            CommandOutcome::Failed { error } => {
                panic!("import must succeed, got {error:?}")
            }
        };
        assert_eq!(imported.status.phase, IdentityAuthPhase::Authenticated);
        assert!(imported.device_created);
        let default = imported
            .status
            .default_identity
            .as_ref()
            .expect("default identity");
        assert_eq!(default.account_name, "existing-account");
        assert_eq!(
            PathBuf::from(&default.package_path),
            state
                .data_root
                .directory(DataDirectory::Identities)
                .join(&default.person_id)
                .join(FORMAL_IDENTITY_PACKAGE_FILE)
        );
        assert_ne!(PathBuf::from(&default.package_path), package_path);

        let device_id = imported.status.device_id.expect("device id");
        let reference =
            ProtectedSecretRef::new(format!("device.{device_id}")).expect("secret reference");
        state
            .secret_store
            .delete(&reference)
            .expect("clean credential manager test entry");
    }

    #[test]
    fn portable_identity_adds_independent_devices_and_both_can_log_in_again() {
        let package_root = TestRoot::new();
        let package_path = package_root.0.join("portable.yid");
        let password =
            SecretInput::from_utf8("portable identity passphrase".to_owned()).expect("password");
        let package_service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package service");
        let mut creation = package_service
            .create_at_path(
                &package_path,
                "portable-account",
                "Portable Person",
                &password,
                1_750_000_000_000,
            )
            .expect("package");
        creation.confirm_backup();
        drop(creation.into_unlocked().expect("confirmed package"));
        let original_package_bytes = fs::read(&package_path).expect("source package");

        let first_root = TestRoot::new();
        let second_root = TestRoot::new();
        let copied_package_path = second_root.0.join("renamed-identity-copy.yid");
        fs::copy(&package_path, &copied_package_path).expect("copy only the portable credential");
        let mut first_state = state(&first_root);
        let mut second_state = state(&second_root);
        second_state.hardware_fingerprint = Some("2".repeat(64));
        let import = |state: &DesktopIdentityState,
                      source_path: &PathBuf,
                      command_id: &str,
                      device_name: &str| {
            let request = CommandEnvelope::new(
                fresh_trace().expect("trace"),
                command_id,
                IDENTITY_IMPORT_COMMAND,
                IdentityImportRequest {
                    source_package_path: source_path.to_string_lossy().into_owned(),
                    account_name: "portable-account".to_owned(),
                    device_name: device_name.to_owned(),
                    passphrase: "portable identity passphrase".to_owned(),
                },
            )
            .expect("request");
            let response = state.handle_import(request).expect("response");
            let data = match response.outcome {
                CommandOutcome::Succeeded { data } => data,
                CommandOutcome::Failed { error } => {
                    panic!("import must succeed, got {error:?}")
                }
            };
            data
        };

        let first = import(
            &first_state,
            &package_path,
            "portable-import-01",
            "Portable Device A",
        );
        let second = import(
            &second_state,
            &copied_package_path,
            "portable-import-02",
            "Portable Device B",
        );
        assert!(first.device_created);
        assert!(second.device_created);
        let first = first.status;
        let second = second.status;
        assert_eq!(first.phase, IdentityAuthPhase::Authenticated);
        assert_eq!(second.phase, IdentityAuthPhase::Authenticated);
        assert_eq!(first.person_id, second.person_id);
        assert_ne!(first.device_id, second.device_id);
        assert_ne!(first.personal_workspace_id, second.personal_workspace_id);

        let first_scope = first_state
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        let second_scope = second_state
            .authenticated_interconnect_scope()
            .unwrap()
            .unwrap();
        assert_eq!(
            first_scope.identity_public_key,
            second_scope.identity_public_key
        );
        assert_ne!(first_scope.device_public_key, second_scope.device_public_key);
        let local_snapshots = [&first_scope, &second_scope]
            .into_iter()
            .flat_map(|scope| {
                let directory = scope.profile.paths().identity_directory();
                [
                    directory.join("profile.json"),
                    directory.join("current.ydevice"),
                ]
            })
            .map(|path| {
                let bytes = fs::read(&path).expect("registered local identity material");
                (path, bytes)
            })
            .collect::<Vec<_>>();
        let first_marker = first_scope
            .profile
            .paths()
            .personal_workspace_directory()
            .join("first-device-data.txt");
        fs::write(&first_marker, b"first device data stays local").expect("local data");
        first_state.hardware_fingerprint = Some("3".repeat(64));
        second_state.hardware_fingerprint = Some("4".repeat(64));
        for (state, imported, source_path, suffix) in [
            (&first_state, &first, &package_path, "a"),
            (&second_state, &second, &copied_package_path, "b"),
        ] {
            state
                .handle_logout(
                    CommandEnvelope::new(
                        fresh_trace().unwrap(),
                        format!("portable-logout-{suffix}"),
                        IDENTITY_LOGOUT_COMMAND,
                        IdentityLogoutRequest {},
                    )
                    .unwrap(),
                )
                .unwrap();
            let response = state
                .handle_login(
                    CommandEnvelope::new(
                        fresh_trace().unwrap(),
                        format!("portable-login-{suffix}"),
                        IDENTITY_LOGIN_COMMAND,
                        IdentityLoginRequest {
                            account_name: "portable-account".to_owned(),
                            passphrase: "portable identity passphrase".to_owned(),
                        },
                    )
                    .unwrap(),
                )
                .unwrap();
            let CommandOutcome::Succeeded { data } = response.outcome else {
                panic!("each independently registered device must log in");
            };
            assert!(!data.device_created);
            assert_eq!(data.status.phase, IdentityAuthPhase::Authenticated);
            assert_eq!(data.status.person_id, imported.person_id);
            assert_eq!(data.status.device_id, imported.device_id);
            assert_eq!(
                data.status.personal_workspace_id,
                imported.personal_workspace_id
            );
            assert_authenticated_private_native_reads(state, &data.status, suffix);

            state
                .handle_logout(test_request(
                    format!("portable-reimport-logout-{suffix}"),
                    IDENTITY_LOGOUT_COMMAND,
                    IdentityLogoutRequest {},
                ))
                .unwrap();
            let reused = import(
                state,
                source_path,
                &format!("portable-reimport-{suffix}"),
                "Renamed Device Metadata",
            );
            assert!(!reused.device_created);
            assert_eq!(reused.status.phase, IdentityAuthPhase::Authenticated);
            assert_eq!(reused.status.person_id, imported.person_id);
            assert_eq!(reused.status.device_id, imported.device_id);
            assert_eq!(
                reused.status.personal_workspace_id,
                imported.personal_workspace_id
            );
        }
        assert!(first_state.is_authenticated().unwrap());
        assert!(second_state.is_authenticated().unwrap());
        for (path, bytes) in local_snapshots {
            assert_eq!(fs::read(path).unwrap(), bytes);
        }
        assert_eq!(fs::read(&package_path).unwrap(), original_package_bytes);
        assert_eq!(fs::read(&copied_package_path).unwrap(), original_package_bytes);
        assert_eq!(
            fs::read(first_marker).unwrap(),
            b"first device data stays local"
        );

        for (state, device_id) in [
            (&first_state, first.device_id.expect("first device id")),
            (&second_state, second.device_id.expect("second device id")),
        ] {
            let reference =
                ProtectedSecretRef::new(format!("device.{device_id}")).expect("secret reference");
            state
                .secret_store
                .delete(&reference)
                .expect("clean credential manager test entry");
        }
    }

    #[test]
    fn unavailable_hardware_and_changed_device_name_do_not_replace_device_identity() {
        let root = TestRoot::new();
        let mut state = state(&root);
        state.hardware_fingerprint = None;
        let response = state
            .handle_create(create_request("optional-hardware-create"))
            .unwrap();
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("system protected device key is sufficient to register");
        };
        let device_id = data.status.device_id.clone();
        let package_path = data.package_location.unwrap();
        state
            .handle_logout(
                CommandEnvelope::new(
                    fresh_trace().unwrap(),
                    "optional-hardware-logout",
                    IDENTITY_LOGOUT_COMMAND,
                    IdentityLogoutRequest {},
                )
                .unwrap(),
            )
            .unwrap();
        let response = state
            .handle_import(
                CommandEnvelope::new(
                    fresh_trace().unwrap(),
                    "optional-hardware-reimport",
                    IDENTITY_IMPORT_COMMAND,
                    IdentityImportRequest {
                        source_package_path: package_path,
                        account_name: "test-account".to_owned(),
                        device_name: "Renamed Display Device".to_owned(),
                        passphrase: "test identity passphrase".to_owned(),
                    },
                )
                .unwrap(),
            )
            .unwrap();
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("a device display name is not key ownership");
        };
        assert!(!data.device_created);
        assert_eq!(data.status.device_id, device_id);
        assert_eq!(
            data.status.default_identity.unwrap().device_name,
            "Renamed Display Device"
        );
        let scope = state.authenticated_interconnect_scope().unwrap().unwrap();
        state
            .with_current_interconnect_material(&scope, |_, device, _| {
                assert_eq!(device.license().hardware_fingerprint(), None);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn missing_local_device_secret_and_corrupt_profile_are_distinct_and_non_destructive() {
        let root = TestRoot::new();
        let mut original = state(&root);
        let response = original
            .handle_create(create_request("recovery-create"))
            .unwrap();
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("create");
        };
        let package_path = data.package_location.unwrap();
        let person_id = data.status.person_id.unwrap();
        let identity_directory = original
            .data_root
            .directory(DataDirectory::Identities)
            .join(person_id);
        let registration = identity_directory.join("current.ydevice");
        let profile = identity_directory.join("profile.json");
        let registration_bytes = fs::read(&registration).unwrap();
        let profile_bytes = fs::read(&profile).unwrap();
        let mut missing_secret_state = state(&root);
        missing_secret_state.hardware_fingerprint = Some("2".repeat(64));
        let authenticate = |state: &DesktopIdentityState, command_id: &str, importing: bool| {
            if importing {
                state
                    .handle_import(test_request(
                        command_id,
                        IDENTITY_IMPORT_COMMAND,
                        IdentityImportRequest {
                            source_package_path: package_path.clone(),
                            account_name: "test-account".to_owned(),
                            device_name: "Copied Device Display Name".to_owned(),
                            passphrase: "test identity passphrase".to_owned(),
                        },
                    ))
                    .unwrap()
            } else {
                state
                    .handle_login(test_request(
                        command_id,
                        IDENTITY_LOGIN_COMMAND,
                        IdentityLoginRequest {
                            account_name: "test-account".to_owned(),
                            passphrase: "test identity passphrase".to_owned(),
                        },
                    ))
                    .unwrap()
            }
        };
        for (command_id, importing) in [
            ("missing-secret-login", false),
            ("missing-secret-import", true),
        ] {
            let CommandOutcome::Failed { error } =
                authenticate(&missing_secret_state, command_id, importing).outcome
            else {
                panic!("a copied registration must never inherit the old device key");
            };
            assert_eq!(error.code, "identity.device_secret_missing");
            assert!(!missing_secret_state.is_authenticated().unwrap());
        }
        assert_eq!(fs::read(&registration).unwrap(), registration_bytes);
        assert_eq!(fs::read(&profile).unwrap(), profile_bytes);
        assert!(!missing_secret_state.is_authenticated().unwrap());
        original
            .handle_logout(
                CommandEnvelope::new(
                    fresh_trace().unwrap(),
                    "corrupt-profile-logout",
                    IDENTITY_LOGOUT_COMMAND,
                    IdentityLogoutRequest {},
                )
                .unwrap(),
            )
            .unwrap();
        original.hardware_fingerprint = Some("3".repeat(64));
        fs::write(&profile, b"broken old local profile").unwrap();
        for (command_id, importing) in [
            ("corrupt-profile-login", false),
            ("corrupt-profile-import", true),
        ] {
            let CommandOutcome::Failed { error } =
                authenticate(&original, command_id, importing).outcome
            else {
                panic!("a corrupt old profile must not be silently replaced");
            };
            assert_eq!(error.code, "identity.profile_integrity_failed");
            assert!(!original.is_authenticated().unwrap());
        }
        assert_eq!(fs::read(&profile).unwrap(), b"broken old local profile");
        assert_eq!(fs::read(&registration).unwrap(), registration_bytes);
    }

    #[test]
    fn changed_hardware_never_bypasses_local_device_root_or_key_proof() {
        let root = TestRoot::new();
        let mut original = state(&root);
        let response = original
            .handle_create(create_request("proof-original-create"))
            .unwrap();
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("create original identity");
        };
        let package_path = data.package_location.unwrap();
        let directory = original
            .data_root
            .directory(DataDirectory::Identities)
            .join(data.status.person_id.unwrap());
        let registration = directory.join("current.ydevice");
        let registration_bytes = fs::read(&registration).unwrap();
        let profile = directory.join("profile.json");
        let profile_bytes = fs::read(&profile).unwrap();
        let package_bytes = fs::read(&package_path).unwrap();
        let reference =
            ProtectedSecretRef::new(format!("device.{}", data.status.device_id.unwrap())).unwrap();
        original
            .handle_logout(test_request(
                "proof-original-logout",
                IDENTITY_LOGOUT_COMMAND,
                IdentityLogoutRequest {},
            ))
            .unwrap();
        original.hardware_fingerprint = Some("2".repeat(64));

        let other_root = TestRoot::new();
        let other = state(&other_root);
        let response = other
            .handle_create(create_request("proof-other-create"))
            .unwrap();
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("create independent root identity");
        };
        let other_registration = other
            .data_root
            .directory(DataDirectory::Identities)
            .join(data.status.person_id.unwrap())
            .join("current.ydevice");
        let other_registration_bytes = fs::read(other_registration).unwrap();
        fs::write(&registration, &other_registration_bytes).unwrap();

        let assert_rejected = |prefix: &str| {
            let login = original
                .handle_login(test_request(
                    format!("{prefix}-login"),
                    IDENTITY_LOGIN_COMMAND,
                    IdentityLoginRequest {
                        account_name: "test-account".to_owned(),
                        passphrase: "test identity passphrase".to_owned(),
                    },
                ))
                .unwrap();
            let import = original
                .handle_import(test_request(
                    format!("{prefix}-import"),
                    IDENTITY_IMPORT_COMMAND,
                    IdentityImportRequest {
                        source_package_path: package_path.clone(),
                        account_name: "test-account".to_owned(),
                        device_name: "Untrusted Display Metadata".to_owned(),
                        passphrase: "test identity passphrase".to_owned(),
                    },
                ))
                .unwrap();
            for response in [login, import] {
                let CommandOutcome::Failed { error } = response.outcome else {
                    panic!("changed hardware must not bypass root or private key proof");
                };
                assert_eq!(error.code, "identity.device_integrity_failed");
            }
            assert!(!original.is_authenticated().unwrap());
            assert_eq!(fs::read(&profile).unwrap(), profile_bytes);
            assert_eq!(fs::read(&package_path).unwrap(), package_bytes);
        };
        assert_rejected("wrong-root");
        assert_eq!(fs::read(&registration).unwrap(), other_registration_bytes);

        fs::write(&registration, &registration_bytes).unwrap();
        original.secret_store.delete(&reference).unwrap();
        original
            .secret_store
            .store_new(&reference, &SecretBytes::from_bytes(vec![9_u8; 32]).unwrap())
            .unwrap();
        assert_rejected("wrong-key");
        assert_eq!(fs::read(&registration).unwrap(), registration_bytes);
        assert_eq!(
            original.secret_store.load(&reference).unwrap().expose(),
            &[9_u8; 32]
        );
    }

    #[test]
    fn failed_create_rolls_back_owned_assets_and_retry_is_not_poisoned() {
        let root = TestRoot::new();
        let failing = state_with_store(
            &root,
            Box::new(FailingSecretStore {
                panic_on_store: false,
            }),
        );
        let response = failing
            .handle_create(create_request("create-failure"))
            .expect("failure envelope");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("failing secret store must reject create");
        };
        assert_eq!(error.code, "identity.device_storage_unavailable");
        let identities = failing.data_root.directory(DataDirectory::Identities);
        assert!(!identities.join("catalog.json").exists());
        assert!(
            fs::read_dir(&identities)
                .expect("identity root")
                .filter_map(Result::ok)
                .all(|entry| !entry.path().is_dir())
        );

        let retry = state(&root);
        let response = retry
            .handle_create(create_request("create-retry"))
            .expect("retry response");
        assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
    }

    #[test]
    fn provisioning_guard_drop_rolls_back_in_reverse_order_during_unwind() {
        let root = TestRoot::new();
        let state = state_with_store(&root, Box::new(PanicOnceSecretStore::new()));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = state.handle_create(create_request("create-panic"));
        }));
        assert!(result.is_err());
        let identities = state.data_root.directory(DataDirectory::Identities);
        assert!(!identities.join("catalog.json").exists());
        assert!(
            fs::read_dir(&identities)
                .expect("identity root")
                .filter_map(Result::ok)
                .all(|entry| !entry.path().is_dir())
        );
        let retry = state
            .handle_create(create_request("create-after-panic"))
            .expect("same-state retry response");
        let CommandOutcome::Succeeded { data } = retry.outcome else {
            panic!("poison recovery must allow same-state retry");
        };
        assert_eq!(data.status.identity_count, 1);
        assert!(state.session().expect("session").is_some());
        assert!(identities.join("catalog.json").is_file());
    }

    #[test]
    fn logout_clears_the_session_even_when_registry_status_is_unavailable() {
        let root = TestRoot::new();
        let state = state(&root);
        let created = state
            .handle_create(create_request("create-before-logout-failure"))
            .expect("create response");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("create must succeed");
        };
        let person_id = data.status.person_id.expect("created owner");
        let registry = state
            .data_root
            .directory(DataDirectory::Identities)
            .join("catalog.json");
        let registry_bytes = fs::read(&registry).expect("original registry");
        fs::write(&registry, b"invalid-registry").expect("corrupt registry");
        let logout = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "logout-registry-failure",
            IDENTITY_LOGOUT_COMMAND,
            IdentityLogoutRequest {},
        )
        .expect("logout request");

        let attempt = state.revoke_for_logout(logout).expect("valid logout revoked session");
        assert_eq!(attempt.previous_person, Some(person_id.clone()));
        let Err(error) = attempt.response else {
            panic!("registry status failure must be reported");
        };
        assert_eq!(error, "identity.registry_unavailable");
        assert!(!state.is_authenticated().expect("cleared session"));
        assert!(state.session().expect("session state").is_none());
        let coordinator = crate::DesktopAuthenticatedRuntimeWarmupState::default();
        coordinator.remember_cleanup_person(attempt.previous_person.as_deref());
        assert_eq!(coordinator.cleanup_identity_scopes(|old_person| {
            assert_eq!(old_person, Some(person_id.as_str()));
            Err("synthetic.cleanup_failed")
        }), Err("synthetic.cleanup_failed"));
        fs::write(&registry, registry_bytes).expect("restore synthetic registry");
        let retry = candidate(state.prepare_login(login_request("logout-registry-retry")).expect("prepare retry"));
        coordinator.cleanup_identity_scopes(|old_person| {
            assert_eq!(old_person, Some(person_id.as_str()));
            assert_no_authenticated_admission(&state);
            Ok(())
        }).expect("retry old cleanup scope");
        state.begin_publication(retry).expect("publication").finish(Ok(())).expect("retry finish");
    }

    #[test]
    fn native_principal_is_stable_per_formal_person_and_device_but_not_portable() {
        let first =
            native_device_principal_id("formal-person", "device-one").expect("native principal");
        assert_eq!(
            first,
            native_device_principal_id("formal-person", "device-one")
                .expect("stable native principal")
        );
        assert_ne!(
            first,
            native_device_principal_id("formal-person", "device-two")
                .expect("second-device native principal")
        );
        assert_ne!(
            first,
            native_device_principal_id("other-person", "device-one")
                .expect("other-person native principal")
        );
        assert_eq!(first.len(), 64);
        assert!(
            first
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
    }
}
