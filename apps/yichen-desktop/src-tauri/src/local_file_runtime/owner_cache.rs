use super::{
    AuthenticatedInterconnectScope, CapturedLocalFileDomain, DesktopFileAuthorization,
    DesktopPostgresState, FileError, LocalFileHostBinding, LocalFileManager,
    PostgresLocalFileStore, check_scope, owner_key, runtime_error,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::Instant,
};
use tauri::{AppHandle, Manager};
use yichen_local_files::{FileWorkerConfig, LocalFileNativeLifecycle};

const OWNER_CACHE_LIMIT: usize = 8;

struct CachedOwner {
    scope: AuthenticatedInterconnectScope,
    manager: Arc<LocalFileManager>,
    authorization: Arc<DesktopFileAuthorization>,
}
impl CachedOwner {
    fn captured(&self) -> CapturedLocalFileDomain {
        CapturedLocalFileDomain {
            manager: self.manager.clone(),
            actor: self.authorization.local_actor(),
            authorization: self.authorization.clone(),
        }
    }
}
#[derive(Clone)]
struct RetiredOwner {
    token: u64,
    manager: Weak<LocalFileManager>,
    lifecycle: LocalFileNativeLifecycle,
}
struct CreatingOwner {
    token: u64,
    lifecycle: Option<LocalFileNativeLifecycle>,
}
#[derive(Default)]
struct OwnerCache {
    owners: BTreeMap<String, CachedOwner>,
    retired: BTreeMap<String, RetiredOwner>,
    creating: BTreeMap<String, CreatingOwner>,
}
enum TrustedBackend {
    Worker(PathBuf),
    #[cfg(test)]
    FixtureInProcess(AuthenticatedInterconnectScope),
}
pub(crate) struct DesktopLocalFilesState {
    cache: Mutex<OwnerCache>,
    backend: TrustedBackend,
    terminal: Arc<AtomicBool>,
    next_creation: AtomicU64,
    #[cfg(test)]
    creation_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// Keeps the reservation until startup has finished or its unpublished child
/// is handed to the existing retired set. No database/native work holds cache.
struct Creation<'a> {
    state: &'a DesktopLocalFilesState,
    key: String,
    token: u64,
}
impl Creation<'_> {
    fn observe(&self, lifecycle: LocalFileNativeLifecycle) -> Result<(), FileError> {
        let mut cache = self.state.cache.lock().map_err(|_| FileError::Unavailable)?;
        let creating = cache.creating.get_mut(&self.key)
            .filter(|creating| creating.token == self.token).ok_or(FileError::Unavailable)?;
        creating.lifecycle = Some(lifecycle);
        Ok(())
    }
    fn retire(&self, owner: &CachedOwner) -> Result<(), FileError> {
        let mut cache = self.state.cache.lock().map_err(|_| FileError::Unavailable)?;
        cache.retired.insert(self.key.clone(), RetiredOwner {
            token: self.token,
            manager: Arc::downgrade(&owner.manager),
            lifecycle: owner.manager.native_lifecycle(),
        });
        Ok(())
    }
}
impl Drop for Creation<'_> {
    fn drop(&mut self) {
        let mut cache = self.state.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.creating.get(&self.key).is_some_and(|creating| creating.token == self.token) {
            let creating = cache.creating.remove(&self.key).expect("matched creating owner");
            if let Some(lifecycle) = creating.lifecycle {
                cache.retired.entry(self.key.clone()).or_insert(RetiredOwner {
                    token: self.token, manager: Weak::new(), lifecycle,
                });
            }
        }
    }
}

impl DesktopLocalFilesState {
    pub(crate) fn new(program_root: PathBuf) -> Self {
        Self::with_backend(TrustedBackend::Worker(program_root))
    }
    #[cfg(test)]
    pub(crate) fn fixture_lifecycle_token_count(&self) -> u64 {
        // Includes retirement tokens; cold 0 -> first creation 1 is exact.
        self.next_creation.load(Ordering::Relaxed).saturating_sub(1)
    }
    fn with_backend(backend: TrustedBackend) -> Self {
        Self { cache: Mutex::default(), backend, terminal: Arc::new(AtomicBool::new(false)),
            next_creation: AtomicU64::new(1),
            #[cfg(test)]
            creation_hook: Mutex::new(None) }
    }
    #[cfg(test)]
    pub(crate) fn fixture_inprocess(scope: &AuthenticatedInterconnectScope, owned_root: &Path) -> Result<Self, FileError> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3)
            .ok_or(FileError::InvalidRequest)?;
        let validation = workspace.join(".validation").canonicalize().map_err(|_| FileError::Denied)?;
        let root = owned_root.canonicalize().map_err(|_| FileError::Denied)?;
        if root == validation || !root.starts_with(&validation) { return Err(FileError::Denied); }
        for path in [scope.profile.paths().identity_directory(), scope.profile.paths().personal_workspace_directory()] {
            if !path.canonicalize().map_err(|_| FileError::Denied)?.starts_with(&root) {
                return Err(FileError::Denied);
            }
        }
        Ok(Self::with_backend(TrustedBackend::FixtureInProcess(scope.clone())))
    }
    fn validate(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> Result<(), FileError> {
        if self.terminal.load(Ordering::Acquire) { return Err(FileError::Unavailable); }
        #[cfg(test)]
        if let TrustedBackend::FixtureInProcess(captured) = &self.backend {
            if captured.epoch != scope.epoch || captured.profile != scope.profile || captured.native != scope.native
                || captured.identity_public_key != scope.identity_public_key || captured.device_public_key != scope.device_public_key {
                return Err(FileError::Denied);
            }
        }
        check_scope(app, scope)
    }
    fn prune_retired(&self) -> Result<(), FileError> {
        let retired: Vec<_> = self.cache.lock().map_err(|_| FileError::Unavailable)?
            .retired.iter().map(|(key, owner)| (key.clone(), owner.clone())).collect();
        for (key, owner) in retired {
            if owner.manager.strong_count() == 0 && owner.lifecycle.actual_exit() {
                let mut cache = self.cache.lock().map_err(|_| FileError::Unavailable)?;
                if cache.retired.get(&key).is_some_and(|current| current.token == owner.token) {
                    cache.retired.remove(&key);
                }
            }
        }
        Ok(())
    }
    /// View lifecycle calls must never construct a database/native owner just
    /// to release or refresh the metadata of an already-created file window.
    pub(crate) fn existing_for_scope(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope)
        -> Result<Option<CapturedLocalFileDomain>, FileError> {
        self.validate(app, scope)?;
        let captured = {
            let cache = self.cache.lock().map_err(|_| FileError::Unavailable)?;
            cache.owners.get(&owner_key(scope)).filter(|owner|
                owner.scope.epoch == scope.epoch && owner.scope.profile == scope.profile
                    && owner.authorization.storage_generation.is_current()).map(CachedOwner::captured)
        };
        self.validate(app, scope)?;
        Ok(captured)
    }
    pub(crate) fn expire_file_windows(&self, now: u64) -> Result<(), FileError> {
        let managers: Vec<_> = {
            let cache = self.cache.lock().map_err(|_| FileError::Unavailable)?;
            cache.owners.values().map(|owner| owner.manager.clone())
                .chain(cache.retired.values().filter_map(|owner| owner.manager.upgrade())).collect()
        };
        for manager in managers { manager.expire_file_windows(now)?; }
        Ok(())
    }
    pub(crate) fn release_detached_owner_file_windows(&self, current: Option<&AuthenticatedInterconnectScope>) -> Result<(), FileError> {
        let managers: Vec<_> = {
            let cache = self.cache.lock().map_err(|_| FileError::Unavailable)?;
            cache.owners.values().filter(|owner| current.is_none_or(|scope|
                owner.scope.epoch != scope.epoch || owner.scope.profile != scope.profile))
                .map(|owner| owner.manager.clone()).chain(cache.retired.values().filter_map(|owner| owner.manager.upgrade())).collect()
        };
        for manager in managers { manager.release_owner_file_windows()?; }
        Ok(())
    }
    pub(super) fn for_scope(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> Result<CapturedLocalFileDomain, FileError> {
        self.validate(app, scope)?;
        self.release_detached_owner_file_windows(Some(scope))?;
        self.prune_retired()?;
        let key = owner_key(scope);
        let mut removed = Vec::new();
        let result = {
            let mut cache = self.cache.lock().map_err(|_| FileError::Unavailable)?;
            let stale: Vec<_> = cache.owners.iter().filter(|(candidate, owner)| {
                !owner.authorization.storage_generation.is_current()
                    || (**candidate == key && (owner.scope.epoch != scope.epoch || owner.scope.profile != scope.profile))
                    || (**candidate != key && owner.scope.epoch != scope.epoch && Arc::strong_count(&owner.manager) == 1)
            }).map(|(key, _)| key.clone()).collect();
            for key in stale {
                let owner = cache.owners.remove(&key).expect("listed cached owner");
                cache.retired.insert(key, RetiredOwner { token: self.next_creation.fetch_add(1, Ordering::Relaxed),
                    manager: Arc::downgrade(&owner.manager), lifecycle: owner.manager.native_lifecycle() });
                removed.push(owner);
            }
            if self.terminal.load(Ordering::Acquire) { Err(FileError::Unavailable) }
            else if cache.retired.contains_key(&key) || cache.creating.contains_key(&key) { Err(FileError::Conflict) }
            else if let Some(owner) = cache.owners.get(&key) { Ok((Some(owner.captured()), 0)) }
            else if cache.owners.len() + cache.retired.len() + cache.creating.len() >= OWNER_CACHE_LIMIT { Err(FileError::LimitExceeded) }
            else {
                let token = self.next_creation.fetch_add(1, Ordering::Relaxed);
                cache.creating.insert(key.clone(), CreatingOwner { token, lifecycle: None });
                Ok((None, token))
            }
        };
        for owner in &removed {
            if !owner.authorization.storage_generation.is_current() {
                owner.manager.native_lifecycle().request_stop();
            }
        }
        drop(removed);
        let (captured, token) = result?;
        if let Some(captured) = captured {
            captured.validate_current_scope()?;
            return Ok(captured);
        }
        let creating = Creation { state: self, key: key.clone(), token };
        #[cfg(test)]
        {
            let hook = self.creation_hook.lock().map_err(|_| FileError::Unavailable)?.clone();
            if let Some(hook) = hook { hook(); }
        }
        let owner = self.create_owner(app, scope, &creating)?;
        if let Err(error) = owner.authorization.validate_scope() {
            creating.retire(&owner)?;
            return Err(error);
        }
        let captured = owner.captured();
        let mut cache = self.cache.lock().map_err(|_| FileError::Unavailable)?;
        if self.terminal.load(Ordering::Acquire)
            || !cache.creating.get(&key).is_some_and(|current| current.token == token)
        {
            drop(cache);
            creating.retire(&owner)?;
            return Err(FileError::Unavailable);
        }
        cache.creating.remove(&key);
        cache.owners.insert(key, owner);
        drop(cache);
        captured.validate_current_scope()?;
        Ok(captured)
    }
    fn create_owner(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope, creating: &Creation<'_>) -> Result<CachedOwner, FileError> {
        // Resolve only the fixed program-root path, before starting PG or child.
        let config = match &self.backend {
            TrustedBackend::Worker(root) => Some(FileWorkerConfig::production(trusted_worker_executable(root)?)),
            #[cfg(test)]
            TrustedBackend::FixtureInProcess(_) => None,
        };
        self.validate(app, scope)?;
        let (intent, effect, storage_generation) = app.state::<DesktopPostgresState>()
            .connect_bound_local_file_owner_clients_for_scope(scope).map_err(runtime_error)?;
        self.validate(app, scope)?;
        let authorization = Arc::new(DesktopFileAuthorization { app: app.clone(), scope: scope.clone(),
            storage_generation, manager: Mutex::new(Weak::new()), terminal: self.terminal.clone() });
        let store = Arc::new(PostgresLocalFileStore::new(intent, effect));
        let host = LocalFileHostBinding { owner_person_id: scope.native.owner_person_id.clone(),
            personal_workspace_id: scope.native.personal_workspace_id.clone(), shared_server_workspace_id: None };
        let manager = match config {
            Some(config) => LocalFileManager::new_with_worker_observed(store, authorization.clone(), host, config,
                |lifecycle| creating.observe(lifecycle))?,
            #[cfg(test)]
            None => LocalFileManager::new(store, authorization.clone(), host)?,
            #[cfg(not(test))]
            None => return Err(FileError::Unavailable),
        };
        let manager = Arc::new(manager);
        *authorization.manager.lock().map_err(|_| FileError::Unavailable)? = Arc::downgrade(&manager);
        Ok(CachedOwner { scope: scope.clone(), manager, authorization })
    }
    /// Terminal is irreversible. Only already-created owners are stopped;
    /// Pending retains cache/PG and never lazily constructs or restarts an owner.
    pub(crate) fn try_terminal(&self, deadline: Instant) -> Result<(), &'static str> {
        self.terminal.store(true, Ordering::Release);
        let (lifecycles, creating) = {
            let cache = self.cache.try_lock().map_err(terminal_lock_error)?;
            let lifecycles: Vec<_> = cache.owners.values().map(|owner| owner.manager.native_lifecycle())
                .chain(cache.retired.values().map(|owner| owner.lifecycle.clone()))
                .chain(cache.creating.values().filter_map(|owner| owner.lifecycle.clone())).collect();
            (lifecycles, !cache.creating.is_empty())
        };
        for lifecycle in &lifecycles { lifecycle.request_stop(); }
        let terminal = lifecycles.iter().all(|lifecycle| lifecycle.wait_until_terminal(deadline));
        if creating || !terminal { return Err("local_files.native_exit_pending"); }
        let retired = {
            let mut cache = self.cache.try_lock().map_err(terminal_lock_error)?;
            if !cache.creating.is_empty() { return Err("local_files.native_exit_pending"); }
            (std::mem::take(&mut cache.owners), std::mem::take(&mut cache.retired))
        };
        // Release the cached AppHandle/store cycle only after native exit and
        // the current ordered receipt tail. External held work keeps its lease.
        drop(retired);
        Ok(())
    }
}

fn terminal_lock_error<T>(error: std::sync::TryLockError<T>) -> &'static str {
    match error {
        std::sync::TryLockError::WouldBlock => "local_files.native_exit_pending",
        std::sync::TryLockError::Poisoned(_) => "local_files.owner_cache_unavailable",
    }
}

fn trusted_worker_executable(program_root: &Path) -> Result<PathBuf, FileError> {
    FileWorkerConfig::production_from_program_root(program_root)
        .map(|configuration| configuration.executable).map_err(|_| FileError::Unavailable)
}

#[cfg(test)]
mod tests;
