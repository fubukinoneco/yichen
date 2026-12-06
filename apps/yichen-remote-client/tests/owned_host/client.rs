use super::*;
use yichen_identity::{DeviceRegistrationService, PersonIdentity, ProtectedSecretRef, ProtectedSecretStore,
    ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes, SecretInput};
use yichen_interconnect::client::AccountGrantStore;
use yichen_remote_client::{ClientMaintenance, ConnectionStatus, RemoteClient, SourceSelection};

#[derive(Default)]
struct OwnedSecrets(Mutex<BTreeMap<String, Vec<u8>>>);

impl ProtectedSecretStore for OwnedSecrets {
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
            .ok_or(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
            .and_then(|bytes| SecretBytes::from_bytes(bytes)
                .map_err(|_| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().remove(reference.as_str());
        Ok(())
    }
}

impl AccountGrantStore for OwnedSecrets {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        self.0.lock().unwrap().get(reference.as_str()).cloned()
            .map(SecretBytes::from_bytes).transpose().map_err(|_| "server.account_credential_invalid")
    }
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        self.0.lock().unwrap().insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        self.0.lock().unwrap().remove(reference.as_str());
        Ok(())
    }
}

pub(in super::super) struct OwnedClient {
    pub client: RemoteClient,
    pub person: String,
    pub device: String,
    root: PathBuf,
    secrets: Arc<OwnedSecrets>,
    maintenance: Option<ClientMaintenance>,
    stopped: bool,
}

impl OwnedClient {
    pub fn import(root: &Path, selected: &Path, account: &str, password: &str, identity: &PersonIdentity) -> Self {
        let secrets = Arc::new(OwnedSecrets::default());
        let client = RemoteClient::with_stores(root, secrets.clone(), secrets.clone()).unwrap();
        let expected = client.snapshot().unwrap().scope_epoch;
        client.import_identity(&expected, selected, account, SecretInput::from_utf8(password.to_owned()).unwrap(),
            "Synthetic thin device").expect("fixed native broker imports a generated package");
        let person = client.snapshot().unwrap().identity.unwrap().person_id;
        assert_eq!(person, identity.person_id().as_str());
        let device = DeviceRegistrationService::new(secrets.as_ref()).load_registered_device(
            &root.join("identities").join(&person).join("current.ydevice"), identity)
            .expect("observe the original actual device registration, not a supplied actor");
        Self { client, person, device: device.license().device_id().as_str().into(), root: root.into(),
            secrets, maintenance: None, stopped: false }
    }

    pub fn selected(&self, workspace: &str) -> SourceSelection {
        let snapshot = self.client.snapshot().unwrap();
        let source = snapshot.sources.iter().find(|source| source.workspace_id == workspace).unwrap();
        SourceSelection { scope_epoch: snapshot.scope_epoch, workspace_id: workspace.into(),
            source_revision: source.source_revision.clone() }
    }

    pub fn login(&self, invitation: &str, authentication: ServerAccountAuthentication) -> String {
        let expected = self.client.snapshot().unwrap().scope_epoch;
        let workspace = self.client.add_source(&expected, invitation).unwrap();
        let ServerAccountAuthentication::Password { account_name, password } = authentication
            else { panic!("a new device explicitly uses the original password login"); };
        client_success(self.client.login(&self.selected(&workspace), account_name, password), "password_login");
        let source = self.client.snapshot().unwrap().sources.into_iter().find(|source| source.workspace_id == workspace).unwrap();
        assert!(source.status == ConnectionStatus::Connected && source.forum_available);
        workspace
    }

    pub fn start_maintenance(&mut self) {
        assert!(self.maintenance.is_none());
        self.maintenance = Some(self.client.start_maintenance_without_receiver_bootstrap_for_fixture().unwrap());
    }

    pub fn restart(&mut self, password: &str, workspace: &str) {
        self.finish();
        self.client = RemoteClient::with_stores(&self.root, self.secrets.clone(), self.secrets.clone()).unwrap();
        self.stopped = false;
        let expected = self.client.snapshot().unwrap().scope_epoch;
        self.client.unlock_identity(&expected, &self.person, SecretInput::from_utf8(password.to_owned()).unwrap()).unwrap();
        client_success(self.client.connect(&self.selected(workspace)), "restart_grant_refresh");
    }

    pub fn finish(&mut self) {
        if self.stopped { return; }
        if let Some(maintenance) = self.maintenance.take() { maintenance.stop(); }
        self.client.shutdown().expect("actual native work has returned before fixture release");
        self.stopped = true;
    }
}

impl Drop for OwnedClient {
    fn drop(&mut self) {
        if !self.stopped {
            if let Some(maintenance) = self.maintenance.take() { maintenance.stop(); }
            assert!(self.client.shutdown().is_ok(), "owned thin work must drain before the Host is dropped");
        }
    }
}
