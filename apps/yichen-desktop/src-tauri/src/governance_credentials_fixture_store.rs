use super::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::thread::ThreadId;
use yichen_identity::{ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, SecretBytes};

#[derive(Clone, Default)]
pub(crate) struct MemorySecrets(Arc<Mutex<HashMap<String, Vec<u8>>>>);
impl ProtectedSecretStore for MemorySecrets {
    fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        let mut values = self.0.lock().unwrap();
        if values.contains_key(reference.as_str()) {
            return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists));
        }
        values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        self.0.lock().unwrap().get(reference.as_str()).cloned()
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
            .and_then(|bytes| SecretBytes::from_bytes(bytes)
                .map_err(|_| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().remove(reference.as_str());
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ScopeKey {
    person: String, principal: String, device: String, personal_workspace: String, database_workspace: String,
}
impl ScopeKey {
    fn authenticated(scope: &crate::auth::AuthenticatedInterconnectScope) -> Self {
        Self { person: scope.native.owner_person_id.clone(), principal: scope.native.native_principal_id.clone(),
            device: scope.native.device_id.clone(), personal_workspace: scope.native.personal_workspace_id.clone(),
            database_workspace: scope.profile.workspace_database_key().to_owned() }
    }
}
struct ActiveStore { thread: Option<ThreadId>, store: Arc<dyn ProtectedSecretStore> }
enum Slot { Active(ActiveStore), Retired }
static STORES: OnceLock<Mutex<HashMap<ScopeKey, Slot>>> = OnceLock::new();
const UNAVAILABLE: &str = "governance_credential.fixture_store_unavailable";

pub(crate) struct Lease { key: ScopeKey }
impl Lease {
    pub(crate) fn install(scope: &crate::auth::AuthenticatedInterconnectScope, store: Arc<dyn ProtectedSecretStore>) -> Result<Self, String> {
        Self::install_key(ScopeKey::authenticated(scope), store, false)
    }
    pub(crate) fn install_for_app(identity: &DesktopIdentityState, store: Arc<dyn ProtectedSecretStore>) -> Result<Self, String> {
        let scope = identity.authenticated_interconnect_scope().map_err(str::to_owned)?
            .ok_or_else(|| UNAVAILABLE.to_owned())?;
        Self::install_key(ScopeKey::authenticated(&scope), store, true)
    }
    fn install_key(key: ScopeKey, store: Arc<dyn ProtectedSecretStore>, cross_thread: bool) -> Result<Self, String> {
        let mut stores = STORES.get_or_init(Mutex::default).lock().map_err(|_| UNAVAILABLE.to_owned())?;
        if stores.contains_key(&key) { return Err(UNAVAILABLE.to_owned()); }
        stores.insert(key.clone(), Slot::Active(ActiveStore {
            thread: if cross_thread { None } else { Some(std::thread::current().id()) }, store,
        }));
        Ok(Self { key })
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut stores) = STORES.get_or_init(Mutex::default).lock() {
            stores.insert(self.key.clone(), Slot::Retired);
        }
    }
}
fn select(key: &ScopeKey) -> Result<Option<Arc<dyn ProtectedSecretStore>>, String> {
    let stores = STORES.get_or_init(Mutex::default).lock().map_err(|_| UNAVAILABLE.to_owned())?;
    match stores.get(key) {
        None if stores.keys().any(|registered| registered.person == key.person || registered.principal == key.principal
            || registered.device == key.device || registered.personal_workspace == key.personal_workspace
            || registered.database_workspace == key.database_workspace) => Err(UNAVAILABLE.to_owned()),
        None => Ok(None),
        Some(Slot::Active(active)) if active.thread.is_none_or(|thread| thread == std::thread::current().id()) => Ok(Some(Arc::clone(&active.store))),
        Some(_) => Err(UNAVAILABLE.to_owned()),
    }
}
pub(super) fn select_for_identity(identity: &DesktopIdentityState) -> Result<Option<Arc<dyn ProtectedSecretStore>>, String> {
    let scope = identity.authenticated_interconnect_scope().map_err(str::to_owned)?
        .ok_or_else(|| UNAVAILABLE.to_owned())?;
    select(&ScopeKey::authenticated(&scope))
}

#[test]
fn exact_governance_fixture_store_routes_only_live_original_scope() {
    let key = ScopeKey { person:"synthetic-lease-person".into(), principal:"synthetic-lease-principal".into(),
        device:"synthetic-lease-device".into(), personal_workspace:"synthetic-lease-personal".into(), database_workspace:"synthetic-lease-database".into() };
    let store: Arc<dyn ProtectedSecretStore> = Arc::new(MemorySecrets::default());
    let lease = Lease::install_key(key.clone(), Arc::clone(&store), false).unwrap();
    assert!(Arc::ptr_eq(&select(&key).unwrap().unwrap(), &store));
    assert!(Lease::install_key(key.clone(), Arc::clone(&store), false).is_err());
    let other = ScopeKey { database_workspace:"other-database".into(), ..key.clone() };
    assert!(select(&other).is_err());
    let ordinary = ScopeKey { person:"ordinary-person".into(), principal:"ordinary-principal".into(), device:"ordinary-device".into(),
        personal_workspace:"ordinary-personal".into(), database_workspace:"ordinary-database".into() };
    assert!(select(&ordinary).unwrap().is_none());
    let cross_thread = key.clone();
    assert!(std::thread::spawn(move || select(&cross_thread).is_err()).join().unwrap());
    drop(lease);
    assert!(select(&key).is_err());
    assert!(Lease::install_key(key, Arc::clone(&store), true).is_err());
    assert!(select(&other).is_err());
    assert!(select(&ordinary).unwrap().is_none());
    let app_key = ScopeKey { person:"synthetic-app-person".into(), principal:"synthetic-app-principal".into(),
        device:"synthetic-app-device".into(), personal_workspace:"synthetic-app-personal".into(), database_workspace:"synthetic-app-database".into() };
    let app_lease = Lease::install_key(app_key.clone(), Arc::clone(&store), true).unwrap();
    let live = app_key.clone();
    let same_store = Arc::clone(&store);
    assert!(std::thread::spawn(move || Arc::ptr_eq(&select(&live).unwrap().unwrap(), &same_store)).join().unwrap());
    drop(app_lease);
    assert!(std::thread::spawn(move || select(&app_key).is_err()).join().unwrap());
}

