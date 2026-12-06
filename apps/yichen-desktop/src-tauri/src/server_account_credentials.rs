use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_platform_windows::WindowsProtectedSecretStore;

/// Account refresh grants never enter the workspace connection JSON files.
pub(crate) struct ServerAccountCredentialStore;

impl ServerAccountCredentialStore {
    pub(crate) fn load(
        person_id: &str,
        device_id: &str,
        workspace_id: &str,
        account_name: &str,
    ) -> Result<Option<SecretBytes>, &'static str> {
        let reference = credential_reference(person_id, device_id, workspace_id, account_name)?;
        AccountGrantStoreAdapter { person_id, device_id }.load_reference(&reference)
    }

    pub(crate) fn set(
        person_id: &str,
        device_id: &str,
        workspace_id: &str,
        account_name: &str,
        grant: &SecretBytes,
    ) -> Result<(), &'static str> {
        let reference = credential_reference(person_id, device_id, workspace_id, account_name)?;
        AccountGrantStoreAdapter { person_id, device_id }.replace_reference(&reference, grant)
    }

    pub(crate) fn delete(
        person_id: &str,
        device_id: &str,
        workspace_id: &str,
        account_name: &str,
    ) -> Result<(), &'static str> {
        let reference = credential_reference(person_id, device_id, workspace_id, account_name)?;
        AccountGrantStoreAdapter { person_id, device_id }.delete_reference(&reference)
    }
}

/// The shared logical grant algorithm still uses this Desktop-owned physical
/// backend and the exact synthetic credential lease in native fixtures.
pub(crate) struct AccountGrantStoreAdapter<'a> {
    pub(crate) person_id: &'a str,
    pub(crate) device_id: &'a str,
}

impl AccountGrantStoreAdapter<'_> {
    fn load_reference(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        with_secret_store(self.person_id, self.device_id, |store| match store.load(reference) {
            Ok(secret) => Ok(Some(secret)),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(None),
            Err(_) => Err("server.account_credential_store_unavailable"),
        })
    }

    fn replace_reference(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        #[cfg(test)]
        if let Some(store) = fixture_store::selected(self.person_id, self.device_id)? {
            return store.replace(reference, secret)
                .map_err(|_| "server.account_credential_store_unavailable");
        }
        WindowsProtectedSecretStore::new().store_replace(reference, secret)
            .map_err(|_| "server.account_credential_store_unavailable")
    }

    fn delete_reference(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        with_secret_store(self.person_id, self.device_id, |store| match store.delete(reference) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(()),
            Err(_) => Err("server.account_credential_store_unavailable"),
        })
    }
}

impl yichen_interconnect::client::AccountGrantStore for AccountGrantStoreAdapter<'_> {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        self.load_reference(reference)
    }
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        self.replace_reference(reference, secret)
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        self.delete_reference(reference)
    }
}

fn with_secret_store<T>(
    _person: &str,
    _device: &str,
    operation: impl FnOnce(&dyn ProtectedSecretStore) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    #[cfg(test)]
    if let Some(store) = fixture_store::selected(_person, _device)? {
        return operation(store.as_ref());
    }
    operation(&WindowsProtectedSecretStore::new())
}

#[cfg(test)]
pub(crate) mod fixture_store {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(crate) trait ReplaceableStore: ProtectedSecretStore {
        fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes)
            -> Result<(), yichen_identity::ProtectedSecretStoreError>;
    }
    struct Slot {
        lease: Weak<()>,
        store: Option<Arc<dyn ReplaceableStore>>,
        calls: Arc<AtomicUsize>,
    }
    type Registry = Mutex<BTreeMap<(String, String), Slot>>;
    fn registry() -> &'static Registry {
        static REGISTRY: OnceLock<Registry> = OnceLock::new();
        REGISTRY.get_or_init(Registry::default)
    }

    pub(crate) struct Lease {
        pair: (String, String),
        token: Arc<()>,
        calls: Arc<AtomicUsize>,
    }
    impl Lease {
        pub(crate) fn install(
            person: &str,
            device: &str,
            store: Arc<dyn ReplaceableStore>,
        ) -> Result<Self, &'static str> {
            credential_reference(person, device, &"0".repeat(32), "fixture")?;
            let pair = (person.to_owned(), device.to_owned());
            let mut registry = registry().lock().map_err(|_| "server.account_credential_store_unavailable")?;
            if registry.contains_key(&pair) { return Err("server.account_fixture_already_registered"); }
            let token = Arc::new(());
            let calls = Arc::new(AtomicUsize::new(0));
            registry.insert(pair.clone(), Slot { lease: Arc::downgrade(&token), store: Some(store), calls: calls.clone() });
            Ok(Self { pair, token, calls })
        }
        pub(crate) fn routed_calls(&self) -> usize { self.calls.load(Ordering::Acquire) }
    }
    impl Drop for Lease {
        fn drop(&mut self) {
            if let Ok(mut registry) = registry().lock()
                && let Some(slot) = registry.get_mut(&self.pair)
                && slot.lease.upgrade().is_some_and(|token| Arc::ptr_eq(&token, &self.token)) {
                // Keep the exact pair closed. A retired fixture must never fall
                // through to a real Windows credential after its lease is gone.
                slot.store = None;
            }
        }
    }
    pub(super) fn selected(person: &str, device: &str) -> Result<Option<Arc<dyn ReplaceableStore>>, &'static str> {
        let registry = registry().lock().map_err(|_| "server.account_credential_store_unavailable")?;
        let Some(slot) = registry.get(&(person.to_owned(), device.to_owned())) else { return Ok(None); };
        if slot.lease.upgrade().is_none() { return Err("server.account_credential_store_unavailable"); }
        let store = slot.store.clone().ok_or("server.account_credential_store_unavailable")?;
        slot.calls.fetch_add(1, Ordering::Release);
        Ok(Some(store))
    }
}

fn credential_reference(
    person_id: &str,
    device_id: &str,
    workspace_id: &str,
    account_name: &str,
) -> Result<ProtectedSecretRef, &'static str> {
    yichen_interconnect::client::credential_reference(person_id, device_id, workspace_id, account_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use yichen_identity::ProtectedSecretStoreError;

    #[derive(Default)]
    struct MemorySecrets(Mutex<BTreeMap<String, Vec<u8>>>);
    impl ProtectedSecretStore for MemorySecrets {
        fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
            let mut store = self.0.lock().unwrap();
            if store.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists));
            }
            store.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }
        fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let bytes = self.0.lock().unwrap().get(reference.as_str()).cloned()
                .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))?;
            SecretBytes::from_bytes(bytes)
                .map_err(|_| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret))
        }
        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0.lock().unwrap().remove(reference.as_str());
            Ok(())
        }
    }
    impl fixture_store::ReplaceableStore for MemorySecrets {
        fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
            self.0.lock().unwrap().insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }
    }

    #[test]
    fn exact_fixture_lease_routes_all_operations_and_closes_without_system_fallback() {
        let person = "f".repeat(64);
        let device = "1".repeat(32);
        let workspace = "2".repeat(32);
        let secrets = Arc::new(MemorySecrets::default());
        let lease = fixture_store::Lease::install(&person, &device, secrets.clone()).unwrap();
        assert!(fixture_store::Lease::install(&person, &device, Arc::new(MemorySecrets::default())).is_err());
        let other_person = "e".repeat(64);
        let other = fixture_store::Lease::install(&other_person, &device, Arc::new(MemorySecrets::default())).unwrap();
        assert!(ServerAccountCredentialStore::load(&person, &device, &workspace, "fixture").unwrap().is_none());
        let original = SecretBytes::from_bytes(vec![7; 32]).unwrap();
        let replacement = SecretBytes::from_bytes(vec![9; 32]).unwrap();
        ServerAccountCredentialStore::set(&person, &device, &workspace, "fixture", &original).unwrap();
        ServerAccountCredentialStore::set(&person, &device, &workspace, "fixture", &replacement).unwrap();
        assert_eq!(ServerAccountCredentialStore::load(&person, &device, &workspace, "fixture").unwrap().unwrap().expose(), replacement.expose());
        assert_eq!(secrets.0.lock().unwrap().len(), 1);
        ServerAccountCredentialStore::delete(&person, &device, &workspace, "fixture").unwrap();
        assert!(ServerAccountCredentialStore::load(&person, &device, &workspace, "fixture").unwrap().is_none());
        assert_eq!(lease.routed_calls(), 6);
        let shared_store = AccountGrantStoreAdapter { person_id: &person, device_id: &device };
        let reference = credential_reference(&person, &device, &workspace, "fixture").unwrap();
        use yichen_interconnect::client::AccountGrantStore;
        shared_store.replace(&reference, &replacement).unwrap();
        assert_eq!(shared_store.load(&reference).unwrap().unwrap().expose(), replacement.expose());
        shared_store.delete(&reference).unwrap();
        assert_eq!(lease.routed_calls(), 9, "shared logical callbacks keep the exact native fixture backend");
        drop(lease);
        assert_eq!(ServerAccountCredentialStore::load(&person, &device, &workspace, "fixture").err(), Some("server.account_credential_store_unavailable"));
        assert_eq!(ServerAccountCredentialStore::set(&person, &device, &workspace, "fixture", &original), Err("server.account_credential_store_unavailable"));
        assert_eq!(ServerAccountCredentialStore::delete(&person, &device, &workspace, "fixture"), Err("server.account_credential_store_unavailable"));
        assert_eq!(shared_store.load(&reference).err(), Some("server.account_credential_store_unavailable"));
        ServerAccountCredentialStore::set(&other_person, &device, &workspace, "fixture", &original).unwrap();
        assert_eq!(other.routed_calls(), 1, "retiring one lease cannot remove another pair");
    }

    #[test]
    fn credential_keys_isolate_identity_device_workspace_and_account() {
        let person = "a".repeat(64);
        let device = "b".repeat(32);
        let workspace = "c".repeat(32);
        let original = credential_reference(&person, &device, &workspace, "alice").unwrap();
        for changed in [
            credential_reference(&"d".repeat(64), &device, &workspace, "alice"),
            credential_reference(&person, &"d".repeat(32), &workspace, "alice"),
            credential_reference(&person, &device, &"d".repeat(32), "alice"),
            credential_reference(&person, &device, &workspace, "bob"),
        ] {
            assert_ne!(original.as_str(), changed.unwrap().as_str());
        }
        assert!(credential_reference("invalid", &device, &workspace, "alice").is_err());
        assert!(credential_reference(&person, &device, &workspace, "a\nb").is_err());
        assert!(original.as_str().starts_with("serveraccount."));
    }
}
