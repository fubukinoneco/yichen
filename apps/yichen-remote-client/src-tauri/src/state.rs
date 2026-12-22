use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, TryLockError};

use serde::{Deserialize, Serialize};
use yichen_identity::{ProtectedSecretStore, RegisteredDevice, UnlockedFormalIdentity};
use yichen_interconnect::{RemoteControlPool, client::{AccountGrantStore, ClientSessionState, random_hex}};
use yichen_platform_credentials::SystemProtectedSecretStore;

use crate::{diagnostics::{Diagnostics, SecretBackend}, metadata::Sources, platform::SystemAccountGrants};

const MAX_NATIVE_REQUESTS: usize = 8;

pub(crate) struct IdentityMaterial {
    pub identity: UnlockedFormalIdentity,
    pub device: RegisteredDevice,
    pub directory: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Scope {
    pub epoch: String,
    pub material: Arc<IdentityMaterial>,
    pub workspace_id: String,
    pub source_revision: String,
}

/// Optional local display cleanup while the exact old native authority is still valid.
pub(crate) type BeforeScopeChange<'a> = &'a dyn Fn(&str, Option<&Scope>);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus { Disconnected, Connecting, Connected, Offline, LoginRequired, Rejected, EffectUnknown }

#[derive(Clone, Serialize)]
pub struct IdentitySummary { pub person_id: String, pub account_name: String, pub display_name: String }

#[derive(Clone, Serialize)]
pub struct SourceSummary {
    pub workspace_id: String,
    pub name: String,
    pub status: ConnectionStatus,
    pub source_revision: String,
    pub forum_available: bool,
    pub conversation_available: bool,
    pub pixel_room_available: bool,
    pub components: Vec<yichen_contracts::WorkspaceComponentSlot>,
    pub logout_fact_status: Option<crate::LogoutFactStatus>,
}

#[derive(Serialize)]
pub struct ClientSnapshot {
    pub scope_epoch: String,
    pub identities: Vec<IdentitySummary>,
    pub identity: Option<IdentitySummary>,
    pub sources: Vec<SourceSummary>,
}

/// A display-race precondition, never an authentication or signing credential.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSelection {
    pub scope_epoch: String,
    pub workspace_id: String,
    pub source_revision: String,
}

pub(crate) struct Inner {
    pub epoch: String,
    pub identity: Option<Arc<IdentityMaterial>>,
    pub sources: Sources,
    pub stopped: bool,
    pub maintenance_started: bool,
}

pub(crate) struct Core {
    pub root: PathBuf,
    pub inner: Mutex<Inner>,
    pub identity_admission: Mutex<()>,
    pub device_store: Arc<dyn ProtectedSecretStore>,
    pub account_store: Arc<dyn AccountGrantStore + Send + Sync>,
    pub sessions: ClientSessionState,
    pub pool: RemoteControlPool,
    pub diagnostics: Diagnostics,
    pub pending: Arc<(Mutex<usize>, Condvar)>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub native_file_owner: crate::native_files::NativeOwner,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub native_file_picker: crate::native_files::FilePicker,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub pixel_cache: crate::received_cache::PixelCacheOwner,
}

pub(crate) struct NativeWork(Arc<(Mutex<usize>, Condvar)>);
impl Drop for NativeWork {
    fn drop(&mut self) {
        let mut count = self.0.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *count = count.saturating_sub(1);
        self.0.1.notify_all();
    }
}

#[cfg(test)]
mod native_work_tests {
    use super::*;
    use yichen_identity::{ProtectedSecretRef, ProtectedSecretStoreError, SecretBytes};

    struct NoSecretAccess;

    impl ProtectedSecretStore for NoSecretAccess {
        fn store_new(&self, _: &ProtectedSecretRef, _: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
            panic!("admission must not write protected secrets");
        }
        fn load(&self, _: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
            panic!("admission must not load protected secrets");
        }
        fn delete(&self, _: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            panic!("admission must not delete protected secrets");
        }
    }

    impl AccountGrantStore for NoSecretAccess {
        fn load(&self, _: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
            panic!("admission must not load account grants");
        }
        fn replace(&self, _: &ProtectedSecretRef, _: &SecretBytes) -> Result<(), &'static str> {
            panic!("admission must not write account grants");
        }
        fn delete(&self, _: &ProtectedSecretRef) -> Result<(), &'static str> {
            panic!("admission must not delete account grants");
        }
    }

    fn client() -> RemoteClient {
        RemoteClient { core: Arc::new(Core {
            root: PathBuf::from("unused-admission-test-root"),
            inner: Mutex::new(Inner { epoch: "1".repeat(32), identity: None,
                sources: Sources::default(), stopped: false, maintenance_started: false }),
            identity_admission: Mutex::new(()),
            device_store: Arc::new(NoSecretAccess), account_store: Arc::new(NoSecretAccess),
            sessions: ClientSessionState::default(), pool: RemoteControlPool::default(),
            diagnostics: Diagnostics::new(SecretBackend::InjectedStore),
            pending: Arc::new((Mutex::new(0), Condvar::new())),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            native_file_owner: crate::native_files::NativeOwner::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            native_file_picker: crate::native_files::FilePicker::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            pixel_cache: crate::received_cache::PixelCacheOwner::default(),
        }) }
    }

    #[test]
    fn native_work_retains_only_the_original_pending_counter_without_core_ownership() {
        let pending = Arc::new((Mutex::new(1), Condvar::new()));
        let observer = Arc::downgrade(&pending);
        let work = NativeWork(pending.clone());
        drop(pending);
        let pending = observer.upgrade().unwrap();
        assert_eq!(*pending.0.lock().unwrap(), 1);
        drop(work);
        assert_eq!(*pending.0.lock().unwrap(), 0);
        drop(pending);
        assert!(observer.upgrade().is_none());
    }

    #[test]
    fn try_admit_yields_to_original_locks_without_waiting_or_consuming_a_slot() {
        let client = client();
        let inner = client.core.inner.lock().unwrap();
        assert_eq!(client.try_admit().err(), Some("remote.control_busy"));
        assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
        drop(inner);
        let pending = client.core.pending.0.lock().unwrap();
        assert_eq!(client.try_admit().err(), Some("remote.control_busy"));
        assert_eq!(*pending, 0);
        drop(pending);
        let work = client.try_admit().unwrap();
        assert_eq!(*client.core.pending.0.lock().unwrap(), 1);
        drop(work);
        assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn workspace_download_rejects_selected_existing_before_admission_and_keeps_create_new_request() {
        use yichen_contracts::{WorkspaceTransferDownloadDestinationChoice as Choice, WorkspaceTransferDownloadRequest};
        let client = client();
        let selection = SourceSelection { scope_epoch: "1".repeat(32), workspace_id: "2".repeat(32), source_revision: "3".repeat(32) };
        let mut request = WorkspaceTransferDownloadRequest { workspace_id: selection.workspace_id.clone(),
            entry_ref: "4".repeat(64), expected_revision: "5".repeat(32), expected_total_bytes: 8,
            destination_item_ref: "6".repeat(32), destination_choice: Some(Choice::OverwriteExisting),
            name: "download.bin".into(), operation_id: "7".repeat(32) };
        request.validate().unwrap();
        let inner = client.core.inner.lock().unwrap();
        assert_eq!(client.begin_workspace_download(&selection, &request).err().unwrap().code(), "transfer.invalid_request");
        assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
        assert!(inner.identity.is_none() && inner.sources.get(&selection.workspace_id).is_none());
        drop(inner);
        for choice in [None, Some(Choice::CreateNew)] {
            request.destination_choice = choice;
            let original_request = serde_json::to_vec(&request).unwrap();
            let inner = client.core.inner.lock().unwrap();
            assert_eq!(client.begin_workspace_download(&selection, &request).err().unwrap().code(), "remote.control_busy");
            assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
            drop(inner);
            assert_eq!(serde_json::to_vec(&request).unwrap(), original_request);
        }
    }

    #[test]
    fn try_admit_shares_original_capacity_and_stopped_fence_without_secret_access() {
        let client = client();
        let mut work = vec![client.admit().unwrap(), client.admit().unwrap()];
        for _ in 2..MAX_NATIVE_REQUESTS { work.push(client.try_admit().unwrap()); }
        assert_eq!(client.try_admit().err(), Some("remote.control_busy"));
        assert_eq!(*client.core.pending.0.lock().unwrap(), MAX_NATIVE_REQUESTS);
        drop(work.pop());
        work.push(client.try_admit().unwrap());
        assert_eq!(*client.core.pending.0.lock().unwrap(), MAX_NATIVE_REQUESTS);
        client.core.inner.lock().unwrap().stopped = true;
        assert_eq!(client.try_admit().err(), Some("client.stopped"));
        drop(work);
        assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
        let guard = client.core.inner.lock().unwrap();
        let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = guard;
            panic!("synthetic admission poison");
        }));
        assert!(poisoned.is_err());
        assert_eq!(client.try_admit().err(), Some("client.state_unavailable"));
        assert_eq!(*client.core.pending.0.lock().unwrap(), 0);
    }
}

#[derive(Clone)]
pub struct RemoteClient { pub(crate) core: Arc<Core> }

impl RemoteClient {
    pub fn open(root: &Path) -> Result<Self, &'static str> {
        Self::with_backend(root, Arc::new(SystemProtectedSecretStore::new()),
            Arc::new(SystemAccountGrants(SystemProtectedSecretStore::new())), SecretBackend::system())
    }

    /// Injection replaces only secret storage; identity/proof/scope checks stay real.
    pub fn with_stores(root: &Path, device_store: Arc<dyn ProtectedSecretStore>,
        account_store: Arc<dyn AccountGrantStore + Send + Sync>) -> Result<Self, &'static str> {
        Self::with_backend(root, device_store, account_store, SecretBackend::InjectedStore)
    }

    fn with_backend(root: &Path, device_store: Arc<dyn ProtectedSecretStore>,
        account_store: Arc<dyn AccountGrantStore + Send + Sync>, backend: SecretBackend) -> Result<Self, &'static str> {
        std::fs::create_dir_all(root).map_err(|_| "client.storage_unavailable")?;
        let root = root.canonicalize().map_err(|_| "client.storage_unavailable")?;
        for child in ["identities", "workspaces"] {
            std::fs::create_dir_all(root.join(child)).map_err(|_| "client.storage_unavailable")?;
        }
        Ok(Self { core: Arc::new(Core {
            root, inner: Mutex::new(Inner { epoch: random_hex::<16>()?, identity: None,
                sources: Sources::default(), stopped: false, maintenance_started: false }), identity_admission: Mutex::new(()),
            device_store, account_store, sessions: ClientSessionState::default(),
            pool: RemoteControlPool::default(), diagnostics: Diagnostics::new(backend),
            pending: Arc::new((Mutex::new(0), Condvar::new())),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            native_file_owner: crate::native_files::NativeOwner::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            native_file_picker: crate::native_files::FilePicker::default(),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            pixel_cache: crate::received_cache::PixelCacheOwner::default(),
        }) })
    }

    pub(crate) fn admit(&self) -> Result<NativeWork, &'static str> {
        let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped { return Err("client.stopped"); }
        let mut count = self.core.pending.0.lock().map_err(|_| "client.state_unavailable")?;
        if *count >= MAX_NATIVE_REQUESTS { return Err("remote.control_busy"); }
        *count += 1;
        Ok(NativeWork(self.core.pending.clone()))
    }

    pub(crate) fn try_admit(&self) -> Result<NativeWork, &'static str> {
        let unavailable = |error| match error {
            TryLockError::WouldBlock => "remote.control_busy",
            TryLockError::Poisoned(_) => "client.state_unavailable",
        };
        let inner = self.core.inner.try_lock().map_err(unavailable)?;
        if inner.stopped { return Err("client.stopped"); }
        let mut count = self.core.pending.0.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "remote.control_busy",
            TryLockError::Poisoned(_) => "client.state_unavailable",
        })?;
        if *count >= MAX_NATIVE_REQUESTS { return Err("remote.control_busy"); }
        *count += 1;
        Ok(NativeWork(self.core.pending.clone()))
    }

    pub fn snapshot(&self) -> Result<ClientSnapshot, &'static str> {
        let started = std::time::Instant::now();
        let registry = yichen_identity::LocalIdentityRegistryService::new(&self.core.root.join("identities"))
            .and_then(|registry| registry.load()).map_err(|error| {
                self.core.diagnostics.registry_error(false, error.kind(), started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
                "client.identity_registry_invalid"
            })?;
        let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Ok(ClientSnapshot {
            scope_epoch: inner.epoch.clone(),
            identities: registry.identities().map(|record| IdentitySummary {
                person_id: record.person_id().into(), account_name: record.account_name().into(),
                display_name: record.display_name().into(),
            }).collect(),
            identity: inner.identity.as_ref().map(|material| {
                let identity = material.identity.identity();
                IdentitySummary { person_id: identity.person_id().as_str().into(),
                    account_name: identity.account_name().into(), display_name: identity.display_name().into() }
            }),
            sources: inner.sources.summaries(),
        })
    }

    pub(crate) fn scope(&self, workspace: &str) -> Result<Scope, &'static str> {
        let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        if inner.stopped { return Err("client.stopped"); }
        let material = inner.identity.clone().ok_or("client.identity_required")?;
        let source = inner.sources.get(workspace).ok_or("client.source_required")?;
        if source.status == ConnectionStatus::Disconnected { return Err("client.source_disconnected"); }
        Ok(Scope { epoch: inner.epoch.clone(), material,
            workspace_id: workspace.into(), source_revision: source.revision.clone() })
    }

    pub(crate) fn selected_scope(&self, selection: &SourceSelection) -> Result<Scope, &'static str> {
        let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        let material = inner.identity.clone().ok_or("client.identity_required")?;
        if inner.stopped || inner.epoch != selection.scope_epoch { return Err("remote.request_context_changed"); }
        let source = inner.sources.get(&selection.workspace_id).ok_or("remote.request_context_changed")?;
        if source.revision != selection.source_revision { return Err("remote.request_context_changed"); }
        Ok(Scope { epoch: inner.epoch.clone(), material, workspace_id: selection.workspace_id.clone(),
            source_revision: source.revision.clone() })
    }

    pub(crate) fn check_locked(inner: &Inner, scope: &Scope) -> Result<(), &'static str> {
        if inner.stopped || inner.epoch != scope.epoch
            || !inner.identity.as_ref().is_some_and(|material| Arc::ptr_eq(material, &scope.material))
            || !inner.sources.get(&scope.workspace_id).is_some_and(|source| source.revision == scope.source_revision)
        { return Err("remote.request_context_changed"); }
        Ok(())
    }

    pub(crate) fn check(&self, scope: &Scope) -> Result<(), &'static str> {
        let inner = self.core.inner.lock().map_err(|_| "client.state_unavailable")?;
        Self::check_locked(&inner, scope)
    }
}
