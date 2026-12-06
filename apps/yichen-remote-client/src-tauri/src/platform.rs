use yichen_identity::{ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind, SecretBytes};
use yichen_interconnect::client::AccountGrantStore;
use yichen_platform_credentials::SystemProtectedSecretStore;

pub struct SystemAccountGrants(pub SystemProtectedSecretStore);

impl AccountGrantStore for SystemAccountGrants {
    fn load(&self, reference: &ProtectedSecretRef) -> Result<Option<SecretBytes>, &'static str> {
        match self.0.load(reference) {
            Ok(secret) => Ok(Some(secret)),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(None),
            Err(_) => Err("server.account_credential_store_unavailable"),
        }
    }
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), &'static str> {
        self.0.store_replace(reference, secret).map_err(|_| "server.account_credential_store_unavailable")
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), &'static str> {
        match self.0.delete(reference) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => Ok(()),
            Err(_) => Err("server.account_credential_store_unavailable"),
        }
    }
}
