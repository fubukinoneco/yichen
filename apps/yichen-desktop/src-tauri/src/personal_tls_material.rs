use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};
use yichen_identity::{
    IdentityLocalProfile, ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreErrorKind,
    SecretBytes,
};
use yichen_interconnect::{
    GeneratedTlsIdentity, generate_tls_identity, tls_identity_from_material,
};
use yichen_platform_windows::WindowsProtectedSecretStore;

const SCHEMA_VERSION: u16 = 1;
const MATERIAL_DIRECTORY: &str = "interconnect";
const METADATA_FILE: &str = "personal-tls.json";
const MAX_METADATA_BYTES: u64 = 128 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalTlsMetadata {
    schema_version: u16,
    owner_person_id: String,
    device_id: String,
    certificate_der_base64: String,
    protected_secret_ref: String,
}

pub struct PersonalTlsMaterialStore {
    secrets: WindowsProtectedSecretStore,
}

impl Default for PersonalTlsMaterialStore {
    fn default() -> Self {
        Self {
            secrets: WindowsProtectedSecretStore::new(),
        }
    }
}

impl PersonalTlsMaterialStore {
    pub fn load_or_create(
        &self,
        profile: &IdentityLocalProfile,
        device_id: &str,
    ) -> Result<GeneratedTlsIdentity, &'static str> {
        let path = metadata_path(profile)?;
        if path.exists() {
            return self.load(profile, device_id, &path);
        }

        let generated =
            generate_tls_identity(device_id).map_err(|_| "interconnect.tls_generation_failed")?;
        let secret_ref = ProtectedSecretRef::new(format!(
            "interconnecttls.{}",
            generated.fingerprint().as_str()
        ))
        .map_err(|_| "interconnect.tls_material_invalid")?;
        let metadata = PersonalTlsMetadata {
            schema_version: SCHEMA_VERSION,
            owner_person_id: profile.person_id().as_str().to_owned(),
            device_id: device_id.to_owned(),
            certificate_der_base64: Base64UrlUnpadded::encode_string(generated.certificate_der()),
            protected_secret_ref: secret_ref.as_str().to_owned(),
        };
        if let Err(error) = store_new_material(
            &self.secrets,
            &path,
            &metadata,
            &secret_ref,
            generated.private_key_pkcs8_der(),
        ) {
            if error == "interconnect.tls_metadata_unavailable" && path.is_file() {
                return self.load(profile, device_id, &path);
            }
            return Err(error);
        }
        Ok(generated)
    }

    fn load(
        &self,
        profile: &IdentityLocalProfile,
        device_id: &str,
        path: &Path,
    ) -> Result<GeneratedTlsIdentity, &'static str> {
        let metadata = fs::metadata(path).map_err(|_| "interconnect.tls_metadata_unavailable")?;
        if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_METADATA_BYTES {
            return Err("interconnect.tls_metadata_invalid");
        }
        let wire = serde_json::from_slice::<PersonalTlsMetadata>(
            &fs::read(path).map_err(|_| "interconnect.tls_metadata_unavailable")?,
        )
        .map_err(|_| "interconnect.tls_metadata_invalid")?;
        if wire.schema_version != SCHEMA_VERSION
            || wire.owner_person_id != profile.person_id().as_str()
            || wire.device_id != device_id
        {
            return Err("interconnect.tls_metadata_invalid");
        }
        let secret_ref = ProtectedSecretRef::new(wire.protected_secret_ref)
            .map_err(|_| "interconnect.tls_metadata_invalid")?;
        let certificate = Base64UrlUnpadded::decode_vec(&wire.certificate_der_base64)
            .map_err(|_| "interconnect.tls_metadata_invalid")?;
        let private_key = self
            .secrets
            .load(&secret_ref)
            .map_err(|_| "interconnect.tls_secret_unavailable")?;
        let identity = tls_identity_from_material(device_id, certificate, private_key)
            .map_err(|_| "interconnect.tls_material_invalid")?;
        if secret_ref.as_str() != format!("interconnecttls.{}", identity.fingerprint().as_str()) {
            return Err("interconnect.tls_metadata_invalid");
        }
        Ok(identity)
    }
}

fn metadata_path(profile: &IdentityLocalProfile) -> Result<PathBuf, &'static str> {
    let root = profile.paths().identity_directory();
    let path = root.join(MATERIAL_DIRECTORY).join(METADATA_FILE);
    if !path.starts_with(root) {
        return Err("interconnect.tls_metadata_invalid");
    }
    Ok(path)
}

fn store_new_material(
    secrets: &impl ProtectedSecretStore,
    target: &Path,
    metadata: &PersonalTlsMetadata,
    secret_ref: &ProtectedSecretRef,
    private_key: &SecretBytes,
) -> Result<(), &'static str> {
    // Prepare the public ownership reference before creating a protected secret.
    let temporary = stage_new_metadata(target, metadata)?;
    if secrets.store_new(secret_ref, private_key).is_err() {
        let _ = fs::remove_file(&temporary);
        return Err("interconnect.tls_secret_store_unavailable");
    }
    if publish_new_metadata(&temporary, target).is_err() {
        match secrets.delete(secret_ref) {
            Ok(()) => {}
            Err(error) if error.kind() == ProtectedSecretStoreErrorKind::NotFound => {}
            Err(_) => {
                // Keep only the original public metadata, never the private key.
                eprintln!("YICHEN-TLS-RETIREMENT-PENDING stage=metadata_commit");
                return Err("interconnect.tls_secret_store_unavailable");
            }
        }
        let _ = fs::remove_file(&temporary);
        return Err("interconnect.tls_metadata_unavailable");
    }
    Ok(())
}

fn stage_new_metadata(
    target: &Path,
    metadata: &PersonalTlsMetadata,
) -> Result<PathBuf, &'static str> {
    let directory = target.parent().ok_or("interconnect.tls_metadata_invalid")?;
    fs::create_dir_all(directory).map_err(|_| "interconnect.tls_metadata_unavailable")?;
    if target.exists() {
        return Err("interconnect.tls_metadata_unavailable");
    }
    let bytes = serde_json::to_vec(metadata).map_err(|_| "interconnect.tls_metadata_invalid")?;
    if bytes.is_empty() || bytes.len() > MAX_METADATA_BYTES as usize {
        return Err("interconnect.tls_metadata_invalid");
    }
    let temporary = directory.join(format!(
        ".personal-tls-{}.tmp",
        metadata.protected_secret_ref.replace('.', "-")
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| "interconnect.tls_metadata_unavailable")?;
    let write_result = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
        return Err("interconnect.tls_metadata_unavailable");
    }
    Ok(temporary)
}

fn publish_new_metadata(temporary: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        yichen_webview_native::durable_move(temporary, target, false)
    }
    #[cfg(not(windows))]
    {
        let _ = (temporary, target);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "personal TLS publication requires Windows",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use yichen_identity::ProtectedSecretStoreError;

    #[derive(Default)]
    struct MemorySecrets {
        values: Mutex<BTreeMap<String, Vec<u8>>>,
        writes: AtomicUsize,
        deletes: AtomicUsize,
        conflicting_target: Option<PathBuf>,
        delete_fails: bool,
    }

    impl ProtectedSecretStore for MemorySecrets {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            let mut values = self.values.lock().unwrap();
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            if let Some(target) = &self.conflicting_target {
                fs::write(target, b"original winner").unwrap();
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            self.values
                .lock()
                .unwrap()
                .get(reference.as_str())
                .cloned()
                .map(|bytes| SecretBytes::from_bytes(bytes).unwrap())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.deletes.fetch_add(1, Ordering::SeqCst);
            if self.delete_fails {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::Unavailable,
                ));
            }
            self.values.lock().unwrap().remove(reference.as_str());
            Ok(())
        }
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let mut id = [0_u8; 16];
            getrandom::fill(&mut id).unwrap();
            let root =
                std::env::temp_dir().join(format!("yichen-tls-retirement-{}", hex::encode(id)));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn target(&self) -> PathBuf {
            self.0.join(METADATA_FILE)
        }
        fn temporary(&self) -> PathBuf {
            self.0.join(".personal-tls-interconnecttls-reference.tmp")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn metadata() -> PersonalTlsMetadata {
        PersonalTlsMetadata {
            schema_version: SCHEMA_VERSION,
            owner_person_id: "person".into(),
            device_id: "device".into(),
            certificate_der_base64: "certificate".into(),
            protected_secret_ref: "interconnecttls.reference".into(),
        }
    }

    fn store(fixture: &Fixture, secrets: &MemorySecrets) -> Result<(), &'static str> {
        store_new_material(
            secrets,
            &fixture.target(),
            &metadata(),
            &ProtectedSecretRef::new("interconnecttls.reference").unwrap(),
            &SecretBytes::from_bytes(b"synthetic private material".to_vec()).unwrap(),
        )
    }

    #[test]
    fn metadata_has_no_private_key_field() {
        let json = serde_json::to_string(&metadata()).expect("metadata");
        assert!(!json.contains("private_key"));
        assert!(!json.contains("password"));
    }

    #[test]
    fn metadata_failure_creates_no_secret() {
        let fixture = Fixture::new();
        fs::write(fixture.target(), b"existing metadata").unwrap();
        let secrets = MemorySecrets::default();
        assert_eq!(
            store(&fixture, &secrets),
            Err("interconnect.tls_metadata_unavailable")
        );
        assert_eq!(secrets.writes.load(Ordering::SeqCst), 0);
        assert_eq!(secrets.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(fs::read(fixture.target()).unwrap(), b"existing metadata");
        assert!(!fixture.temporary().exists());
    }

    #[test]
    fn existing_secret_is_never_retired_by_failed_creation() {
        let fixture = Fixture::new();
        let secrets = MemorySecrets::default();
        secrets.values.lock().unwrap().insert(
            "interconnecttls.reference".into(),
            b"existing secret".to_vec(),
        );
        assert_eq!(
            store(&fixture, &secrets),
            Err("interconnect.tls_secret_store_unavailable")
        );
        assert_eq!(secrets.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(
            secrets.values.lock().unwrap()["interconnecttls.reference"],
            b"existing secret"
        );
        assert!(!fixture.target().exists());
        assert!(!fixture.temporary().exists());
    }

    #[test]
    #[cfg(windows)]
    fn successful_publication_keeps_one_secret_and_rejects_a_second_creation() {
        let fixture = Fixture::new();
        let secrets = MemorySecrets::default();
        store(&fixture, &secrets).unwrap();
        assert!(!fixture.temporary().exists());
        assert_eq!(
            store(&fixture, &secrets),
            Err("interconnect.tls_metadata_unavailable")
        );
        assert_eq!(secrets.writes.load(Ordering::SeqCst), 1);
        assert_eq!(secrets.deletes.load(Ordering::SeqCst), 0);
        assert_eq!(secrets.values.lock().unwrap().len(), 1);
        let saved: PersonalTlsMetadata =
            serde_json::from_slice(&fs::read(fixture.target()).unwrap()).unwrap();
        assert_eq!(saved.protected_secret_ref, "interconnecttls.reference");
    }

    #[test]
    #[cfg(windows)]
    fn publication_conflict_retires_only_its_own_secret_or_retains_its_public_reference() {
        for delete_fails in [false, true] {
            let fixture = Fixture::new();
            let secrets = MemorySecrets {
                conflicting_target: Some(fixture.target()),
                delete_fails,
                ..Default::default()
            };
            secrets
                .values
                .lock()
                .unwrap()
                .insert("interconnecttls.other".into(), b"other secret".to_vec());
            assert_eq!(
                store(&fixture, &secrets),
                Err(if delete_fails {
                    "interconnect.tls_secret_store_unavailable"
                } else {
                    "interconnect.tls_metadata_unavailable"
                })
            );
            assert_eq!(fs::read(fixture.target()).unwrap(), b"original winner");
            assert_eq!(secrets.deletes.load(Ordering::SeqCst), 1);
            assert_eq!(
                secrets.values.lock().unwrap()["interconnecttls.other"],
                b"other secret"
            );
            assert_eq!(
                secrets
                    .values
                    .lock()
                    .unwrap()
                    .contains_key("interconnecttls.reference"),
                delete_fails
            );
            assert_eq!(fixture.temporary().exists(), delete_fails);
            if delete_fails {
                let bytes = fs::read(fixture.temporary()).unwrap();
                let saved: PersonalTlsMetadata = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(saved.owner_person_id, "person");
                assert_eq!(saved.device_id, "device");
                assert_eq!(saved.protected_secret_ref, "interconnecttls.reference");
                assert!(
                    !String::from_utf8(bytes)
                        .unwrap()
                        .contains("synthetic private material")
                );
            }
        }
    }
}
