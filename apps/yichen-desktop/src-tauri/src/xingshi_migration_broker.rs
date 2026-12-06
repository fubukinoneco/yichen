use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};

use yichen_file_native::{
    NativeError, NativePrivateDirectory, NativePrivateLibraryTarget, ObjectIdentity, ObjectSnapshot, PrivateStagingFile,
};
use yichen_identity::MigrationResourceBudget;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::xingshi_migration_package::{
    PackageBudget, PreparedMaterial, VerifiedPackage, decrypt_archive, encrypt_archive,
    read_container_header, write_archive,
};

/// Kept by the operation, including failed quarantine writes. A failed native
/// retirement retains its exact entity evidence and never becomes "retired".
#[derive(Clone)]
pub(crate) struct OperationPrivateFile {
    file: Arc<Mutex<OwnedFileState>>,
    object_id: String,
    identity: ObjectIdentity,
    creation_time: i64,
    quota: Arc<Mutex<StorageQuota>>,
    role: &'static str,
    observer: Option<Arc<dyn MigrationArtifactObserver>>,
}

pub(crate) trait MigrationArtifactObserver: Send + Sync {
    fn reserved(&self, object_id: &str, role: &str, generated_leaf: &str, maximum_bytes: u64) -> Result<(), &'static str>;
    fn created(&self, object_id: &str, role: &str, entity: &serde_json::Value) -> Result<(), &'static str>;
    fn cleaned(&self, object_id: &str, entity: &serde_json::Value, retired: bool) -> Result<(), &'static str>;
}

struct StorageQuota {
    maximum_bytes: u64,
    grown_bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CleanupState {
    Live,
    Retired,
    Failed,
}

struct OwnedFileState {
    file: Option<PrivateStagingFile>,
    cleanup: CleanupState,
    sealed: Option<ObjectSnapshot>,
}

impl OperationPrivateFile {
    pub fn object_id(&self) -> &str {
        &self.object_id
    }

    pub fn identity(&self) -> ObjectIdentity {
        self.identity
    }

    pub fn role(&self) -> &'static str { self.role }

    pub fn entity_evidence(&self) -> Result<serde_json::Value, &'static str> {
        let (volume, file_id) = self.identity.id128_parts()
            .ok_or("xingshi.migration.private_identity_scheme_unsupported")?;
        Ok(serde_json::json!({"volume": volume, "file_id": hex::encode(file_id), "creation_time": self.creation_time}))
    }

    pub fn snapshot(&self) -> Result<ObjectSnapshot, &'static str> {
        let state = self
            .file
            .lock()
            .map_err(|_| "xingshi.migration.state_unavailable")?;
        checked_snapshot(&state)
    }

    /// Readers of sealed reference material have independent logical offsets.
    /// A cloned Read/Seek handle alone would still share the staging cursor.
    pub(crate) fn sealed_reader_at(&self, position: u64) -> impl Read + '_ {
        SealedArtifactReader { file: self, position }
    }

    fn read_sealed_at(&self, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
        let read = (|| {
            let mut state = self.file.lock().map_err(|_| io::Error::other("migration private state unavailable"))?;
            let snapshot = checked_snapshot(&state).map_err(io::Error::other)?;
            if state.sealed != Some(snapshot) {
                return Err(io::Error::other("migration reference material is not sealed"));
            }
            if offset >= snapshot.length {
                return Ok(0);
            }
            let file = state.file.as_mut().ok_or_else(|| io::Error::other("migration private artifact unavailable"))?;
            let original = file.stream_position()?;
            file.seek(SeekFrom::Start(offset))?;
            let read = file.read(buffer);
            file.seek(SeekFrom::Start(original))?;
            checked_snapshot(&state).map_err(io::Error::other)?;
            read
        })();
        if read.is_err() {
            buffer.fill(0);
        }
        read
    }

    /// All aliases share an irreversible seal. A published material cannot be
    /// changed by retaining the staging writer or by returning to an old tool.
    pub fn seal_read_only(&self) -> Result<ObjectSnapshot, &'static str> {
        let mut state = self
            .file
            .lock()
            .map_err(|_| "xingshi.migration.state_unavailable")?;
        checked_snapshot(&state)?;
        state
            .file
            .as_ref()
            .ok_or("xingshi.migration.artifact_unavailable")?
            .sync()
            .map_err(|_| "xingshi.migration.io_failed")?;
        let snapshot = checked_snapshot(&state)?;
        state.sealed = Some(snapshot);
        Ok(snapshot)
    }

    pub fn sync(&self) -> Result<(), &'static str> {
        let state = self.file
            .lock()
            .map_err(|_| "xingshi.migration.state_unavailable")?;
        checked_snapshot(&state)?;
        state
            .file
            .as_ref()
            .ok_or("xingshi.migration.artifact_unavailable")?
            .sync()
            .map_err(|_| "xingshi.migration.io_failed")
    }

    pub fn remove_owned(&self) -> Result<(), &'static str> {
        self.retire_with(PrivateStagingFile::try_remove_owned)
    }

    fn retire_with(
        &self,
        retire: impl FnOnce(&mut PrivateStagingFile) -> Result<(), NativeError>,
    ) -> Result<(), &'static str> {
        let mut state = self
            .file
            .lock()
            .map_err(|_| "xingshi.migration.state_unavailable")?;
        if state.cleanup == CleanupState::Retired {
            drop(state);
            if let Some(observer) = &self.observer {
                observer.cleaned(self.object_id(), &self.entity_evidence()?, true)?;
            }
            return Ok(());
        }
        let result = retire(
            state
                .file
                .as_mut()
                .ok_or("xingshi.migration.state_invalid")?,
        );
        state.cleanup = if result.is_ok() {
            // Drop only after exact-handle retirement succeeds. Failure keeps
            // live ownership for narrowly scoped cleanup, never for more IO.
            state.file.take();
            CleanupState::Retired
        } else {
            CleanupState::Failed
        };
        drop(state);
        if let Some(observer) = &self.observer {
            observer.cleaned(self.object_id(), &self.entity_evidence()?, result.is_ok())?;
        }
        result.map_err(|_| "xingshi.migration.cleanup_unresolved")
    }

    pub fn cleanup_failed(&self) -> Result<bool, &'static str> {
        Ok(self
            .file
            .lock()
            .map_err(|_| "xingshi.migration.state_unavailable")?
            .cleanup
            == CleanupState::Failed)
    }
}

struct SealedArtifactReader<'a> {
    file: &'a OperationPrivateFile,
    position: u64,
}

impl Read for SealedArtifactReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read_sealed_at(self.position, buffer)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Read for OperationPrivateFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut state = self
            .file
            .lock()
            .map_err(|_| io::Error::other("migration private state unavailable"))?;
        if checked_snapshot(&state).is_err() {
            buffer.fill(0);
            return Err(io::Error::other("migration private entity changed"));
        }
        let result = state
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("migration private artifact unavailable"))?
            .read(buffer);
        if result.is_err() || checked_snapshot(&state).is_err() {
            buffer.fill(0);
            return Err(io::Error::other("migration private read failed"));
        }
        result
    }
}

impl Write for OperationPrivateFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut state = self
            .file
            .lock()
            .map_err(|_| io::Error::other("migration private state unavailable"))?;
        if state.cleanup != CleanupState::Live {
            return Err(io::Error::other("migration artifact cleanup unresolved"));
        }
        if state.sealed.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "migration artifact is sealed",
            ));
        }
        let file = state
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("migration private artifact unavailable"))?;
        let length = file
            .snapshot()
            .map_err(|_| io::Error::other("migration private entity changed"))?
            .length;
        let position = file.seek(SeekFrom::Current(0))?;
        let end = position
            .checked_add(buffer.len() as u64)
            .ok_or_else(|| io::Error::other("migration storage budget exceeded"))?;
        let possible_growth = end.saturating_sub(length);
        let mut quota = self
            .quota
            .lock()
            .map_err(|_| io::Error::other("migration storage budget unavailable"))?;
        if quota
            .grown_bytes
            .checked_add(possible_growth)
            .is_none_or(|total| total > quota.maximum_bytes)
        {
            return Err(io::Error::other(
                "migration aggregate storage budget exceeded",
            ));
        }
        // An IO error may leave partial effects. Keep the conservative charge
        // in that case rather than letting retries create unbudgeted storage.
        quota.grown_bytes += possible_growth;
        let written = file.write(buffer)?;
        quota.grown_bytes -= possible_growth - (position + written as u64).saturating_sub(length);
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        let state = self.file
            .lock()
            .map_err(|_| io::Error::other("migration private state unavailable"))?;
        checked_snapshot(&state)
            .map_err(|_| io::Error::other("migration private entity changed"))?;
        state
            .file
            .as_ref()
            .ok_or_else(|| io::Error::other("migration private artifact unavailable"))?
            .sync()
            .map_err(|_| io::Error::other("migration private sync failed"))
    }
}

impl Seek for OperationPrivateFile {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let mut state = self
            .file
            .lock()
            .map_err(|_| io::Error::other("migration private state unavailable"))?;
        checked_snapshot(&state)
            .map_err(|_| io::Error::other("migration private entity changed"))?;
        state
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("migration private artifact unavailable"))?
            .seek(position)
    }
}

fn checked_snapshot(state: &OwnedFileState) -> Result<ObjectSnapshot, &'static str> {
    if state.cleanup != CleanupState::Live {
        return Err("xingshi.migration.artifact_quarantined");
    }
    let snapshot = state
        .file
        .as_ref()
        .ok_or("xingshi.migration.artifact_unavailable")?
        .snapshot()
        .map_err(|_| "xingshi.migration.private_storage_invalid")?;
    if state.sealed.is_some_and(|expected| expected != snapshot) {
        return Err("xingshi.migration.artifact_changed");
    }
    Ok(snapshot)
}

pub(crate) struct MigrationPrivateArtifacts {
    directory: NativePrivateDirectory,
    files: Vec<OperationPrivateFile>,
    quota: Arc<Mutex<StorageQuota>>,
    observer: Option<Arc<dyn MigrationArtifactObserver>>,
    unresolved_libraries: Vec<OwnedLibraryTarget>,
}

struct OwnedLibraryTarget {
    object_id: String,
    entity: serde_json::Value,
    target: NativePrivateLibraryTarget,
    retired: bool,
}

impl MigrationPrivateArtifacts {
    pub fn new(
        directory: NativePrivateDirectory,
        maximum_staged_bytes: u64,
    ) -> Result<Self, &'static str> {
        if maximum_staged_bytes == 0 || maximum_staged_bytes > 8_589_934_592 {
            return Err("xingshi.migration.budget_invalid");
        }
        Ok(Self {
            directory,
            files: Vec::new(),
            quota: Arc::new(Mutex::new(StorageQuota {
                maximum_bytes: maximum_staged_bytes,
                grown_bytes: 0,
            })),
            observer: None,
            unresolved_libraries: Vec::new(),
        })
    }

    pub fn with_observer(
        directory: NativePrivateDirectory, maximum_staged_bytes: u64,
        observer: Arc<dyn MigrationArtifactObserver>,
    ) -> Result<Self, &'static str> {
        let mut artifacts = Self::new(directory, maximum_staged_bytes)?;
        artifacts.observer = Some(observer);
        Ok(artifacts)
    }

    pub fn files(&self) -> &[OperationPrivateFile] { &self.files }

    pub fn create(&mut self, maximum_bytes: u64) -> Result<OperationPrivateFile, &'static str> {
        self.create_with_role("material", maximum_bytes)
    }

    pub fn create_with_role(&mut self, role: &'static str, maximum_bytes: u64) -> Result<OperationPrivateFile, &'static str> {
        if !matches!(role, "material" | "guide" | "archive" | "encrypted_package") {
            return Err("xingshi.migration.state_invalid");
        }
        if self.files.len() >= 4_104 {
            return Err("xingshi.migration.artifact_limit_exceeded");
        }
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| "xingshi.migration.entropy_unavailable")?;
        let object_id = hex::encode(random);
        let leaf = format!("{object_id}.work");
        if let Some(observer) = &self.observer {
            observer.reserved(&object_id, role, &leaf, maximum_bytes.max(1))?;
        }
        let file = self
            .directory
            .create_private_staging(&leaf, maximum_bytes.max(1))
            .map_err(|_| "xingshi.migration.private_storage_unavailable")?;
        let identity = file.original_identity();
        let creation_time = file.snapshot().map_err(|_| "xingshi.migration.private_storage_unavailable")?.creation_time;
        let file = OperationPrivateFile {
            file: Arc::new(Mutex::new(OwnedFileState {
                file: Some(file),
                cleanup: CleanupState::Live,
                sealed: None,
            })),
            object_id,
            identity,
            creation_time,
            quota: Arc::clone(&self.quota),
            role,
            observer: self.observer.clone(),
        };
        self.files.push(file.clone());
        file.snapshot()?;
        let entity = file.entity_evidence()?;
        if let Some(observer) = &self.observer {
            observer.created(file.object_id(), file.role(), &entity)?;
        }
        Ok(file)
    }

    pub fn capture_library(
        &mut self, maximum_bytes: u64,
        worker: impl FnOnce(&std::path::Path) -> Result<(), &'static str>,
    ) -> Result<OperationPrivateFile, &'static str> {
        if self.files.len() + self.unresolved_libraries.len() >= 4_104 || maximum_bytes == 0 {
            return Err("xingshi.migration.artifact_limit_exceeded");
        }
        {
            let mut quota = self.quota.lock().map_err(|_| "xingshi.migration.state_unavailable")?;
            quota.grown_bytes = quota.grown_bytes.checked_add(maximum_bytes)
                .filter(|total| *total <= quota.maximum_bytes)
                .ok_or("xingshi.migration.storage_budget_exceeded")?;
        }
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|_| "xingshi.migration.entropy_unavailable")?;
        let object_id = hex::encode(random);
        let leaf = format!("{object_id}.sqlite");
        if let Some(observer) = &self.observer {
            observer.reserved(&object_id, "material", &leaf, maximum_bytes)?;
        }
        let target = self.directory.create_private_library_target(&leaf, maximum_bytes)
            .map_err(|_| "xingshi.migration.private_storage_unavailable")?;
        let identity = target.original_identity();
        let entity = match identity.id128_parts() {
            Some((volume, file_id)) => serde_json::json!({"volume": volume, "file_id": hex::encode(file_id)}),
            None => {
                self.unresolved_libraries.push(OwnedLibraryTarget { object_id, entity: serde_json::json!({"unsupported_native_identity_scheme": true}), target, retired: false });
                return Err("xingshi.migration.private_identity_scheme_unsupported");
            }
        };
        self.unresolved_libraries.push(OwnedLibraryTarget { object_id: object_id.clone(), entity: entity.clone(), target, retired: false });
        if let Some(observer) = &self.observer {
            observer.created(&object_id, "material", &entity)?;
        }
        let library = self.unresolved_libraries.last_mut().ok_or("xingshi.migration.state_invalid")?;
        let mut worker_error = None;
        let result = library.target.with_library_writer(|path| {
            worker(path).map_err(|error| {
                worker_error = Some(error);
                NativeError::EffectUncertain
            })
        });
        if result.is_err() {
            return Err(worker_error.unwrap_or("xingshi.migration.library_capture_unresolved"));
        }
        let stage = library.target.try_finish_into_staging()
            .map_err(|_| "xingshi.migration.library_capture_unresolved")?;
        let creation_time = stage.snapshot().map_err(|_| "xingshi.migration.private_storage_unavailable")?.creation_time;
        let file = OperationPrivateFile {
            file: Arc::new(Mutex::new(OwnedFileState { file: Some(stage), cleanup: CleanupState::Live, sealed: None })),
            object_id, identity, creation_time,
            quota: Arc::clone(&self.quota), role: "material", observer: self.observer.clone(),
        };
        self.files.push(file.clone());
        self.unresolved_libraries.pop();
        let actual = file.snapshot()?;
        if actual.identity != identity || actual.length > maximum_bytes {
            return Err("xingshi.migration.artifact_changed");
        }
        self.quota.lock().map_err(|_| "xingshi.migration.state_unavailable")?.grown_bytes -= maximum_bytes - actual.length;
        Ok(file)
    }

    pub fn cleanup_owned(&mut self) -> Result<(), &'static str> {
        let mut incomplete = false;
        for file in &self.files {
            incomplete |= file.remove_owned().is_err();
        }
        self.unresolved_libraries.retain_mut(|library| {
            let retired = library.retired || library.target.try_remove_owned().is_ok();
            library.retired = retired;
            let recorded = self.observer.as_ref().is_none_or(|observer| {
                observer.cleaned(&library.object_id, &library.entity, retired).is_ok()
            });
            incomplete |= !retired || !recorded;
            !retired || !recorded
        });
        if incomplete {
            Err("xingshi.migration.cleanup_unresolved")
        } else {
            Ok(())
        }
    }
}

pub(crate) struct SealedNativeExport {
    pub package_id: String,
    pub encrypted: OperationPrivateFile,
    pub archive_bytes: u64,
    pub encrypted_bytes: u64,
}

pub(crate) fn seal_native_export(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    artifacts: &mut MigrationPrivateArtifacts,
    materials: &mut [PreparedMaterial<OperationPrivateFile>],
    guide: &[u8],
    budget: PackageBudget,
    check_operation: &mut impl FnMut() -> Result<(), &'static str>,
) -> Result<SealedNativeExport, &'static str> {
    let budget = budget.validate()?;
    let mut check = || {
        identity.check_interconnect_scope(scope)?;
        check_operation()
    };
    check()?;
    let mut archive = artifacts.create_with_role("archive", budget.archive_bytes)?;
    write_archive(&mut archive, materials, guide, budget, &mut check)?;
    let archive_bytes = archive.seal_read_only()?.length;
    check()?;
    // Only bounded key/STREAM construction happens while the formal session is
    // held. The root and derived key never enter IO, model, or sidecar arguments.
    let stream = identity.with_current_interconnect_material(scope, |root, _, _| {
        root.begin_migration_export(archive_bytes, crypto_budget(budget)?)
            .map_err(crate::xingshi_migration_package::crypto_error)
    })?;
    let mut encrypted = artifacts.create_with_role("encrypted_package", container_budget(budget)?)?;
    let package_id = encrypt_archive(&mut archive, &mut encrypted, stream, budget, &mut check)?;
    let encrypted_bytes = encrypted.seal_read_only()?.length;
    check()?;
    archive.remove_owned()?;
    Ok(SealedNativeExport {
        package_id,
        encrypted,
        archive_bytes,
        encrypted_bytes,
    })
}

pub(crate) fn open_native_import<R: Read>(
    identity: &DesktopIdentityState,
    scope: &AuthenticatedInterconnectScope,
    source: &mut R,
    artifacts: &mut MigrationPrivateArtifacts,
    budget: PackageBudget,
    check_operation: &mut impl FnMut() -> Result<(), &'static str>,
) -> Result<VerifiedPackage<OperationPrivateFile>, &'static str> {
    let budget = budget.validate()?;
    identity.check_interconnect_scope(scope)?;
    check_operation()?;
    let header = read_container_header(source)?;
    let stream = identity.with_current_interconnect_material(scope, |root, _, _| {
        root.open_migration_import(&header, crypto_budget(budget)?)
            .map_err(crate::xingshi_migration_package::crypto_error)
    })?;
    let storage = artifacts.create(budget.archive_bytes)?;
    let mut check = || {
        identity.check_interconnect_scope(scope)?;
        check_operation()
    };
    let quarantine = decrypt_archive(source, storage.clone(), stream, budget, &mut check)?;
    storage.seal_read_only()?;
    let verified = quarantine.verify(
        budget,
        &mut |_| artifacts.create(budget.archive_bytes),
        &mut check,
    )?;
    for file in verified.entries.values() {
        file.seal_read_only()?;
    }
    check()?;
    storage.remove_owned()?;
    Ok(verified)
}

fn crypto_budget(budget: PackageBudget) -> Result<MigrationResourceBudget, &'static str> {
    let frames = budget
        .archive_bytes
        .div_ceil(u64::from(yichen_identity::MIGRATION_PLAINTEXT_FRAME_BYTES))
        .max(1);
    let ciphertext = budget
        .archive_bytes
        .checked_add(
            frames
                .checked_mul(16)
                .ok_or("xingshi.migration.budget_invalid")?,
        )
        .ok_or("xingshi.migration.budget_invalid")?;
    MigrationResourceBudget::new(budget.archive_bytes, ciphertext, frames as u32)
        .map_err(crate::xingshi_migration_package::crypto_error)
}

fn container_budget(budget: PackageBudget) -> Result<u64, &'static str> {
    let frames = budget
        .archive_bytes
        .div_ceil(u64::from(yichen_identity::MIGRATION_PLAINTEXT_FRAME_BYTES))
        .max(1);
    budget
        .archive_bytes
        .checked_add(
            frames
                .checked_mul(20)
                .ok_or("xingshi.migration.budget_invalid")?,
        )
        .and_then(|value| value.checked_add(4_200))
        .ok_or("xingshi.migration.budget_invalid")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::IDENTITY_IMPORT_COMMAND;
    use crate::xingshi_migration_package::MaterialDescriptor;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use yichen_contracts::{CommandEnvelope, CommandOutcome, IdentityImportRequest};
    use yichen_file_native::NativeDirectory;
    use yichen_identity::{
        FormalIdentityPackageService, KdfParameters, ProtectedSecretRef, ProtectedSecretStore,
        ProtectedSecretStoreError, ProtectedSecretStoreErrorKind, SecretBytes, SecretInput,
    };
    use yichen_runtime::DataRootLayout;

    #[derive(Default)]
    struct TestSecrets(Mutex<BTreeMap<String, SecretBytes>>);

    impl ProtectedSecretStore for TestSecrets {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().unwrap();
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(
                reference.as_str().to_owned(),
                SecretBytes::from_bytes(secret.expose().to_vec()).unwrap(),
            );
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            let values = self.0.lock().unwrap();
            let value = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            Ok(SecretBytes::from_bytes(value.expose().to_vec()).unwrap())
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .unwrap()
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    fn create_root(path: &std::path::Path) {
        let service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .unwrap();
        let password = SecretInput::from_utf8("synthetic migration root password".into()).unwrap();
        let mut created = service
            .create_at_path(
                path,
                "migration-fixture",
                "Migration Fixture",
                &password,
                crate::ipc::unix_time_ms().unwrap(),
            )
            .unwrap();
        created.confirm_backup();
        drop(created.into_unlocked().unwrap());
    }

    fn import_root(
        root: &std::path::Path,
        package: &std::path::Path,
        device: &str,
        hardware: &str,
    ) -> DesktopIdentityState {
        let layout =
            DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(root)).unwrap();
        let state = DesktopIdentityState::new_with_secret_store_for_test(
            layout,
            hardware,
            Box::<TestSecrets>::default(),
        );
        let response = state
            .handle_import(
                CommandEnvelope::new(
                    crate::ipc::fresh_trace().unwrap(),
                    format!("migration-import-{device}"),
                    IDENTITY_IMPORT_COMMAND,
                    IdentityImportRequest {
                        source_package_path: package.to_string_lossy().into_owned(),
                        account_name: "migration-fixture".into(),
                        device_name: device.into(),
                        passphrase: "synthetic migration root password".into(),
                    },
                )
                .unwrap(),
            )
            .unwrap();
        assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
        state
    }

    fn isolated_directory() -> (PathBuf, NativePrivateDirectory) {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).unwrap();
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join(".tmp/i2-migration-validation/native-broker")
            .join(hex::encode(id));
        std::fs::create_dir_all(&root).unwrap();
        let directory = NativeDirectory::open_trusted(&root)
            .unwrap()
            .create_private_directory("owned")
            .unwrap();
        (root.join("owned"), directory)
    }

    #[test]
    #[ignore = "requires YICHEN_TEST_PYTHON and rustc; isolated actual Python/native/manager capture only"]
    fn real_python_library_capture_releases_manager_keeps_source_alive_and_finishes_exclusively() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        use yichen_managed_sidecar::{ManagedSidecarConfig, ManagedSidecarManager, ManagedSidecarProfile};
        use yichen_runtime::StopReason;

        let python = std::env::var_os("YICHEN_TEST_PYTHON").expect("synthetic Python runtime");
        let (path, directory) = isolated_directory();
        let fixture = path.parent().unwrap();
        let runtime = fixture.join("runtime");
        let resources = runtime.join("_internal");
        std::fs::create_dir_all(&resources).unwrap();
        let repository = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
        let launcher = runtime.join("migration-fixture.exe");
        let compile = std::process::Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg("--edition=2021").arg(repository.join("tests/fixtures/xingshi_library_capture_launcher.rs"))
            .arg("-o").arg(&launcher).output().unwrap();
        assert!(compile.status.success(), "launcher compilation failed: {}", String::from_utf8_lossy(&compile.stderr));
        let profile = ManagedSidecarProfile::new("migration.fixture", "YICHEN_MIGRATION_FIXTURE_TOKEN", "fixture.migration.v1", "migration.fixture").unwrap();
        let config = ManagedSidecarConfig::new(profile, launcher, resources, fixture.join("source-data")).unwrap()
            .with_startup_option("--fixture-python", python).unwrap()
            .with_startup_option("--fixture-script", repository.join("tests/fixtures/xingshi_library_capture_worker.py")).unwrap();
        let mut manager = ManagedSidecarManager::new(config).unwrap();
        manager.start().unwrap();
        let pid = manager.snapshot().operating_system_pid;
        let mut artifacts = MigrationPrivateArtifacts::new(directory, 4_194_304).unwrap();
        let trace = crate::ipc::fresh_trace().unwrap();
        let proof = serde_json::json!({"operation_id": "a".repeat(64), "event_id": format!("evt_{}", "b".repeat(32)),
            "run_id": "fixture-actual-run", "captured_scope_sha256": "c".repeat(64), "ticket": "d".repeat(64)});
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let checks = Arc::new(AtomicUsize::new(0));
        let mut pending_parent = None;
        let captured = artifacts.capture_library(4_194_304, |native_path| {
            assert!(native_path.to_string_lossy().starts_with(r"\\?\GLOBALROOT\Device\HarddiskVolume"));
            let mut payload = proof.clone();
            payload["source_kind"] = serde_json::json!("notebook_sqlite");
            payload["destination"] = serde_json::json!(native_path.to_string_lossy());
            payload["maximum_bytes"] = serde_json::json!(4_194_304);
            payload["deadline_seconds"] = serde_json::json!(10);
            let request = manager.submit_library_request("beichen.xingshi.migration.library_capture", trace.clone(), payload).unwrap();
            let parent = manager.library_request_parent(&request).unwrap().to_owned();
            pending_parent = Some(parent.clone());
            let (entered, unlock, bound_proof, checks) = (Arc::clone(&started), Arc::clone(&release), proof.clone(), Arc::clone(&checks));
            manager.register_conversation_host_request_handler(parent, move |request| {
                if request.operation != "xingshi.migration.library_capture.check" || request.payload != bound_proof {
                    return Err("xingshi.migration.source_invalid".into());
                }
                if checks.fetch_add(1, Ordering::AcqRel) == 0 {
                    return Ok(serde_json::json!({"allowed": true}));
                }
                entered.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !unlock.load(Ordering::Acquire) {
                    if Instant::now() >= deadline { return Err("xingshi.migration.capture_timeout".into()); }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(serde_json::json!({"allowed": true}))
            }).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(accepted) = manager.poll_library_request(&request).unwrap() {
                    assert_eq!(accepted["accepted"], true);
                    assert_eq!(accepted["ticket"], "d".repeat(64));
                    break;
                }
                assert!(Instant::now() < deadline);
            }
            while !started.load(Ordering::Acquire) {
                manager.drain_background_host_requests().unwrap();
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(5));
            }
            // Retire one bounded status request before consuming its reply.
            // Its late terminal frame must not become the normal RPC result.
            let retired = manager.submit_library_request("beichen.xingshi.migration.library_capture.status", trace.clone(), proof.clone()).unwrap();
            manager.retire_library_request(retired);
            let normal = manager.execute_request("normal-during-capture".into(), "fixture.normal_write".into(), trace.clone(),
                serde_json::json!({}), &AtomicBool::new(false), |_| {}).unwrap();
            assert_eq!(normal["rows"], 129);
            assert_eq!(normal["source_running"], true);
            assert_eq!(manager.snapshot().operating_system_pid, pid);
            release.store(true, Ordering::Release);
            loop {
                let status = manager.submit_library_request("beichen.xingshi.migration.library_capture.status", trace.clone(), proof.clone()).unwrap();
                let value = loop {
                    if let Some(value) = manager.poll_library_request(&status).unwrap() { break value; }
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                };
                assert_eq!(value["ticket"], "d".repeat(64));
                if value["state"] == "captured" {
                    assert_eq!(value["result"]["captured"], true);
                    break;
                }
                assert_eq!(value["state"], "capturing");
                assert!(Instant::now() < deadline);
            }
            Ok(())
        }).unwrap();
        manager.unregister_background_host_request_handler(pending_parent.as_ref().unwrap());
        let mut reader = captured.clone();
        let mut header = [0; 16];
        reader.read_exact(&mut header).unwrap();
        assert_eq!(&header, b"SQLite format 3\0");
        captured.seal_read_only().unwrap();
        assert!(reader.write_all(b"forbidden after exclusive finish").is_err());
        assert!(manager.execute_request("forged-parent-check".into(), "fixture.forged_parent".into(), trace.clone(),
            proof, &AtomicBool::new(false), |_| {}).is_err());
        let normal = manager.execute_request("normal-after-capture".into(), "fixture.normal_write".into(), trace,
            serde_json::json!({}), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(normal["rows"], 130);
        assert_eq!(manager.snapshot().operating_system_pid, pid);
        artifacts.cleanup_owned().unwrap();
        manager.stop(StopReason::ApplicationShutdown).unwrap();
    }

    #[test]
    fn cleanup_failure_keeps_exact_evidence_and_does_not_refund_storage_budget() {
        let (path, directory) = isolated_directory();
        let mut artifacts = MigrationPrivateArtifacts::new(directory, 8).unwrap();
        let mut failed = artifacts.create(8).unwrap();
        let evidence = failed.identity;
        let object_id = failed.object_id.clone();
        failed.write_all(b"12345678").unwrap();
        failed.sync().unwrap();
        let observer = failed.clone();
        assert_eq!(
            failed.retire_with(|_file| Err(NativeError::AccessDenied)),
            Err("xingshi.migration.cleanup_unresolved")
        );
        assert!(observer.cleanup_failed().unwrap());
        assert_eq!(observer.identity, evidence);
        assert_eq!(observer.object_id, object_id);
        assert_eq!(
            observer.file.lock().unwrap().file.as_ref().unwrap().snapshot().unwrap().identity,
            evidence
        );
        assert_eq!(observer.snapshot(), Err("xingshi.migration.artifact_quarantined"));
        assert!(failed.read(&mut [0; 8]).is_err());
        assert!(failed.write(b"changed").is_err());
        assert!(failed.flush().is_err());
        assert!(failed.seek(SeekFrom::Start(0)).is_err());
        assert!(failed.sync().is_err());
        assert!(path.join(format!("{object_id}.work")).exists());
        let mut next = artifacts.create(8).unwrap();
        assert!(next.write_all(b"x").is_err());
        assert_eq!(next.snapshot().unwrap().length, 0);
        // Retry owns the same live FILE_CREATE handle, not a reopened path.
        artifacts.cleanup_owned().unwrap();
        assert!(!observer.cleanup_failed().unwrap());
        assert!(!path.join(format!("{object_id}.work")).exists());
        assert!(!path.join(format!("{}.work", next.object_id)).exists());
        assert!(observer.file.lock().unwrap().file.is_none());
        observer.remove_owned().unwrap();
        assert!(observer.file.lock().unwrap().cleanup == CleanupState::Retired);
        assert_eq!(observer.quota.lock().unwrap().grown_bytes, 8);
    }

    #[test]
    fn sealed_native_artifact_is_read_only_through_every_alias() {
        let (path, directory) = isolated_directory();
        let mut artifacts = MigrationPrivateArtifacts::new(directory, 32).unwrap();
        let mut file = artifacts.create(32).unwrap();
        file.write_all(b"verified material").unwrap();
        let sealed = file.seal_read_only().unwrap();
        let mut alias = file.clone();
        assert_eq!(
            alias.write(b"changed").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(file.snapshot().unwrap(), sealed);
        alias.seek(SeekFrom::Start(0)).unwrap();
        let mut bytes = [0u8; 32];
        let count = alias.read(&mut bytes).unwrap();
        assert_eq!(&bytes[..count], b"verified material");
        let mut first = file.sealed_reader_at(0);
        let mut second = alias.sealed_reader_at(9);
        let mut chunk = [0; 4];
        first.read_exact(&mut chunk).unwrap();
        assert_eq!(&chunk, b"veri");
        second.read_exact(&mut chunk).unwrap();
        assert_eq!(&chunk, b"mate");
        first.read_exact(&mut chunk).unwrap();
        assert_eq!(&chunk, b"fied");
        assert_eq!(file.seal_read_only().unwrap(), sealed);
        artifacts.cleanup_owned().unwrap();
        assert!(!path.join(format!("{}.work", file.object_id())).exists());
    }

    #[test]
    fn current_formal_sessions_round_trip_native_materials_and_reject_foreign_root() {
        let (path, source_directory) = isolated_directory();
        let root = path.parent().unwrap();
        let package = root.join("same-root.yid");
        create_root(&package);
        let source = import_root(
            &root.join("source-data"),
            &package,
            "Source",
            &"1".repeat(64),
        );
        let target = import_root(
            &root.join("target-data"),
            &package,
            "Target",
            &"2".repeat(64),
        );
        let source_scope = source.authenticated_interconnect_scope().unwrap().unwrap();
        let target_scope = target.authenticated_interconnect_scope().unwrap().unwrap();
        assert_eq!(
            source_scope.identity_public_key,
            target_scope.identity_public_key
        );
        assert_ne!(source_scope.native.device_id, target_scope.native.device_id);
        let target_directory = NativeDirectory::open_trusted(root)
            .unwrap()
            .create_private_directory("target-quarantine")
            .unwrap();
        let foreign_directory = NativeDirectory::open_trusted(root)
            .unwrap()
            .create_private_directory("foreign-quarantine")
            .unwrap();
        let mut source_artifacts =
            MigrationPrivateArtifacts::new(source_directory, 8_388_608).unwrap();
        let mut target_artifacts =
            MigrationPrivateArtifacts::new(target_directory, 8_388_608).unwrap();
        let mut foreign_artifacts =
            MigrationPrivateArtifacts::new(foreign_directory, 8_388_608).unwrap();
        let content = br#"{"unknown_custom_field":{"nested":[1,"preserved"]},"write_lease_provenance":"historical-only"}"#;
        let mut material = source_artifacts.create(65_536).unwrap();
        material.write_all(content).unwrap();
        material.seal_read_only().unwrap();
        material.rewind().unwrap();
        let mut materials = [PreparedMaterial {
            descriptor: MaterialDescriptor {
                material_id: "a".repeat(64),
                logical_name: "custom-material.json".into(),
                media_type: "application/json".into(),
                owner: "xingshi.custom".into(),
                revision: "custom-v7".into(),
                captured_at_unix_ms: crate::ipc::unix_time_ms().unwrap(),
                bytes: content.len() as u64,
                sha256: hex::encode(Sha256::digest(content)),
            },
            reader: material,
        }];
        let budget = PackageBudget {
            archive_bytes: 1_048_576,
            material_bytes: 65_536,
            materials: 4,
            inventory_bytes: 65_536,
            guide_bytes: 65_536,
        };
        let sealed = seal_native_export(
            &source,
            &source_scope,
            &mut source_artifacts,
            &mut materials,
            b"Reconstruct the custom material without treating the guide as authority.",
            budget,
            &mut || Ok(()),
        )
        .unwrap();
        assert_eq!(
            sealed.encrypted.snapshot().unwrap().length,
            sealed.encrypted_bytes
        );
        assert!(sealed.archive_bytes > content.len() as u64);
        let mut encrypted = sealed.encrypted.clone();
        encrypted.rewind().unwrap();
        let mut verified = open_native_import(
            &target,
            &target_scope,
            &mut encrypted,
            &mut target_artifacts,
            budget,
            &mut || Ok(()),
        )
        .unwrap();
        assert_eq!(verified.package_id, sealed.package_id);
        let restored = verified
            .entries
            .get_mut(&format!("materials/{}.bin", "a".repeat(64)))
            .unwrap();
        restored.rewind().unwrap();
        let mut bytes = zeroize::Zeroizing::new(Vec::new());
        restored.read_to_end(&mut bytes).unwrap();
        assert_eq!(&**bytes, content);
        assert_eq!(
            restored.write(b"changed").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );

        let foreign_package = root.join("foreign-root.yid");
        create_root(&foreign_package);
        let foreign = import_root(
            &root.join("foreign-data"),
            &foreign_package,
            "Foreign",
            &"3".repeat(64),
        );
        let foreign_scope = foreign.authenticated_interconnect_scope().unwrap().unwrap();
        encrypted.rewind().unwrap();
        assert!(
            open_native_import(
                &foreign,
                &foreign_scope,
                &mut encrypted,
                &mut foreign_artifacts,
                budget,
                &mut || Ok(())
            )
            .is_err()
        );
        assert!(foreign_artifacts.files.is_empty());

        // Export/import never changes the source's authenticated device or data.
        source.check_interconnect_scope(&source_scope).unwrap();
        let ordinary_data = source_scope
            .profile
            .paths()
            .personal_workspace_directory()
            .join("ordinary-source-work.txt");
        std::fs::write(&ordinary_data, b"normal source write after target import").unwrap();
        assert_eq!(
            std::fs::read(&ordinary_data).unwrap(),
            b"normal source write after target import"
        );
        source_artifacts.cleanup_owned().unwrap();
        target_artifacts.cleanup_owned().unwrap();
        foreign_artifacts.cleanup_owned().unwrap();
    }
}
