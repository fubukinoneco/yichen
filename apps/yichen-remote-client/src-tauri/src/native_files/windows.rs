use std::{collections::BTreeSet, ffi::OsStr, os::windows::ffi::OsStrExt, path::{Path, PathBuf}, sync::{Arc, Mutex}};

use sha2::{Digest, Sha256};
use yichen_file_native::{ConnectedRoot, LogicalDrive, NativeDomainOwnerLease, NativeError, ObjectSnapshot};
use yichen_file_worker::{FileWorkerConfig, NativeWorker, NativeWorkerLifecycle, RemoteDirectory,
    RemoteFile, RemotePrivateDirectory};

use super::{journal::{RecordError, RecordStorage, MAX_RECORD_BYTES}, recovery::Entity};
use super::maintenance::{SlotStorage, STATE_BYTES};

const RECORD_DIRECTORY: &str = "file-receiver-v1";

pub(crate) struct NativeFiles {
    worker: Arc<NativeWorker>,
    records: RemotePrivateDirectory,
    root: RemoteDirectory,
    root_path: PathBuf,
    operations: Arc<Mutex<BTreeSet<String>>>,
}

pub(super) struct OperationLease { operations: Arc<Mutex<BTreeSet<String>>>, id: String }
impl Drop for OperationLease {
    fn drop(&mut self) {
        self.operations.lock().unwrap_or_else(|error| error.into_inner()).remove(&self.id);
    }
}

impl NativeFiles {
    /// Root is the already selected native client data root, never an IPC path.
    /// The original supervisor owns the lease through actual child completion.
    pub(super) fn launch(root: &Path, config: FileWorkerConfig,
        observe: impl FnOnce(NativeWorkerLifecycle) -> Result<(), NativeError>) -> Result<Self, NativeError> {
        if !root.is_absolute() { return Err(NativeError::InvalidName); }
        let mut hash = Sha256::new();
        hash.update(b"yichen.remote-client.file-receiver.v1\0");
        for value in root.as_os_str().encode_wide() { hash.update(value.to_le_bytes()); }
        let digest: String = hash.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
        let lease = Arc::new(NativeDomainOwnerLease::acquire(&digest)?);
        let worker = NativeWorker::launch_observed(config, lease, observe)?;
        let held_root = open_selected(&worker, root)?;
        let records = match held_root.open_directory(OsStr::new(RECORD_DIRECTORY)) {
            Ok(existing) => {
                let snapshot = existing.snapshot()?;
                let directory = held_root.open_private_directory(OsStr::new(RECORD_DIRECTORY), snapshot.identity)?;
                if directory.snapshot()?.creation_time != snapshot.creation_time { return Err(NativeError::VersionConflict); }
                directory
            }
            Err(NativeError::NotFound) => held_root.create_private_directory(RECORD_DIRECTORY)?,
            Err(error) => return Err(error),
        };
        Ok(Self { worker, records, root: held_root, root_path: root.to_owned(), operations: Arc::default() })
    }

    pub(super) fn lifecycle(&self) -> NativeWorkerLifecycle { self.worker.lifecycle() }

    pub(super) fn admit_operation(&self, id: &str) -> Result<OperationLease, NativeError> {
        record_name(id)?;
        let mut operations = self.operations.lock().map_err(|_| NativeError::Unavailable)?;
        if operations.contains(id) { return Err(NativeError::Conflict); }
        if operations.len() >= 8 { return Err(NativeError::LimitExceeded); }
        operations.insert(id.into());
        Ok(OperationLease { operations: self.operations.clone(), id: id.into() })
    }

    /// The namespace is fixed by native startup and the current native owner.
    /// A server object or renderer value never chooses a filesystem root.
    pub(super) fn cache_parent(&self, storage_owner: &str, create: bool)
        -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        self.cache_parent_mode(storage_owner, create, false)
    }

    pub(super) fn create_cache_parent(&self, storage_owner: &str)
        -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        self.cache_parent_mode(storage_owner, true, true)
    }

    pub(super) fn userdata_parent(&self, storage_owner: &str, create: bool)
        -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        if storage_owner.is_empty() || storage_owner.len() > 256 { return Err(NativeError::InvalidName); }
        let encoded = serde_json::to_vec(&("yichen.remote-client.userdata-result.v1", storage_owner))
            .map_err(|_| NativeError::InvalidName)?;
        let name = format!("userdata-result-{:x}", Sha256::digest(encoded));
        self.private_parent_mode(&name, create, false)
    }

    fn cache_parent_mode(&self, storage_owner: &str, create: bool, exclusive: bool)
        -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        if storage_owner.is_empty() || storage_owner.len() > 256 { return Err(NativeError::InvalidName); }
        let encoded = serde_json::to_vec(&("yichen.remote-client.appearance-cache.v1", storage_owner))
            .map_err(|_| NativeError::InvalidName)?;
        let name = format!("appearance-cache-{:x}", Sha256::digest(encoded));
        self.private_parent_mode(&name, create, exclusive)
    }

    fn private_parent_mode(&self, name: &str, create: bool, exclusive: bool)
        -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        let private = match self.root.open_directory(OsStr::new(name)) {
            Ok(directory) => {
                if exclusive { return Err(NativeError::Conflict); }
                let before = directory.snapshot()?;
                let private = self.root.open_private_directory(OsStr::new(name), before.identity)?;
                if entity(private.snapshot()?)? != entity(before)? { return Err(NativeError::VersionConflict); }
                private
            }
            Err(NativeError::NotFound) if create => self.root.create_private_directory(name)?,
            Err(error) => return Err(error),
        };
        let directory = self.root.open_directory(OsStr::new(name))?;
        if entity(directory.snapshot()?)? != entity(private.snapshot()?)? { return Err(NativeError::VersionConflict); }
        Ok((directory, private, self.root_path.join(name)))
    }

    pub(super) fn cache_anchor(&self, id: &str, create: bool) -> Result<WorkerRecord, NativeError> {
        record_name(id)?;
        let name = format!("{id}.cache-owner");
        WorkerRecord::new(if create { self.records.create_staging(&name)? }
            else { self.records.open_staging(OsStr::new(&name))? })
    }

    pub(super) fn upload_source_record(&self, id: &str, create: bool) -> Result<WorkerRecord, NativeError> {
        record_name(id)?;
        let name = format!("{id}.upload-source");
        WorkerRecord::new(if create { self.records.create_staging(&name)? }
            else { self.records.open_staging(OsStr::new(&name))? })
    }

    pub(super) fn create_record(&self, native_record_id: &str) -> Result<WorkerRecord, NativeError> {
        let name = record_name(native_record_id)?;
        WorkerRecord::new(self.records.create_staging(&name)?)
    }

    pub(super) fn reopen_record(&self, native_record_id: &str) -> Result<WorkerRecord, NativeError> {
        let name = record_name(native_record_id)?;
        WorkerRecord::new(self.records.open_staging(OsStr::new(&name))?)
    }

    /// Completed appearance recovery must not reacquire a journal writer.
    pub(super) fn read_completed_record(&self, native_record_id: &str) -> Result<WorkerRecord, NativeError> {
        let name = record_name(native_record_id)?;
        let directory = self.root.open_directory(OsStr::new(RECORD_DIRECTORY))?;
        let expected = entity(self.records.snapshot()?)?;
        if entity(directory.snapshot()?)? != expected { return Err(NativeError::VersionConflict); }
        let record = WorkerRecord::completed_read(directory.open_file(OsStr::new(&name), false)?)?;
        if entity(directory.snapshot()?)? != expected || entity(self.records.snapshot()?)? != expected {
            return Err(NativeError::VersionConflict);
        }
        Ok(record)
    }

    pub(super) fn create_state(&self, native_record_id: &str) -> Result<WorkerRecord, NativeError> {
        let name = format!("{}.state", record_name(native_record_id)?);
        WorkerRecord::new(self.records.create_staging(&name)?)
    }

    pub(super) fn reopen_state(&self, native_record_id: &str) -> Result<WorkerRecord, NativeError> {
        let name = format!("{}.state", record_name(native_record_id)?);
        WorkerRecord::new(self.records.open_staging(OsStr::new(&name))?)
    }

    /// Enumerate only this held private record namespace, never a selected
    /// directory tree. Returned names are locators, not deletion authority.
    pub(super) fn record_page(&self, skip: usize, limit: usize) -> Result<(Vec<(usize, String)>, Option<usize>), NativeError> {
        self.private_record_page(skip, limit, ".record")
    }

    pub(super) fn upload_source_page(&self, skip: usize, limit: usize) -> Result<(Vec<(usize, String)>, Option<usize>), NativeError> {
        self.private_record_page(skip, limit, ".upload-source")
    }

    fn private_record_page(&self, skip: usize, limit: usize, suffix: &str) -> Result<(Vec<(usize, String)>, Option<usize>), NativeError> {
        let directory = self.root.open_directory(OsStr::new(RECORD_DIRECTORY))?;
        if entity(directory.snapshot()?)? != entity(self.records.snapshot()?)? { return Err(NativeError::VersionConflict); }
        let (names, more) = directory.list_page(skip, limit)?;
        let end = skip.checked_add(names.len()).ok_or(NativeError::LimitExceeded)?;
        let next = more.then_some(end);
        let ids = names.into_iter().enumerate().filter_map(|(index, name)| {
            let id = name.to_str()?.strip_suffix(suffix)?;
            record_name(id).ok().map(|_| (skip + index + 1, id.to_owned()))
        }).collect();
        if entity(directory.snapshot()?)? != entity(self.records.snapshot()?)? { return Err(NativeError::VersionConflict); }
        Ok((ids, next))
    }

    pub(crate) fn open_selected_directory(&self, selected: &Path) -> Result<RemoteDirectory, NativeError> {
        open_selected(&self.worker, selected)
    }
}

fn open_selected(worker: &Arc<NativeWorker>, selected: &Path) -> Result<RemoteDirectory, NativeError> {
    if !selected.is_absolute() { return Err(NativeError::InvalidName); }
    let root = if let Some(drive) = LogicalDrive::from_path(selected) {
        let mut root = worker.resolve_drive(drive, None)?;
        root.path = selected.to_owned();
        root
    } else {
        ConnectedRoot { path: selected.to_owned(), source: selected.as_os_str().to_owned(),
            label: String::new(), network: true }
    };
    worker.open_connected(&root, None, None)
}

fn record_name(id: &str) -> Result<String, NativeError> {
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
        return Err(NativeError::InvalidName);
    }
    Ok(format!("{id}.record"))
}

pub(super) fn entity(snapshot: ObjectSnapshot) -> Result<Entity, NativeError> {
    let (volume, id) = snapshot.identity.id128_parts().ok_or(NativeError::UnsupportedIdentityProfile)?;
    if snapshot.creation_time <= 0 { return Err(NativeError::UnsafeObject); }
    Ok(Entity { volume, id, birth: snapshot.creation_time })
}

pub(super) struct WorkerRecord {
    file: RemoteFile,
    entity: Entity,
    completed_snapshot: Option<ObjectSnapshot>,
}

impl WorkerRecord {
    pub(super) fn entity(&self) -> &Entity { &self.entity }

    fn new(file: RemoteFile) -> Result<Self, NativeError> {
        let snapshot = file.snapshot()?;
        if snapshot.directory || snapshot.length > MAX_RECORD_BYTES { return Err(NativeError::UnsafeObject); }
        Ok(Self { entity: entity(snapshot)?, file, completed_snapshot: None })
    }

    fn completed_read(file: RemoteFile) -> Result<Self, NativeError> {
        let snapshot = file.snapshot()?;
        if snapshot.directory || snapshot.length > MAX_RECORD_BYTES { return Err(NativeError::UnsafeObject); }
        Ok(Self { entity: entity(snapshot)?, file, completed_snapshot: Some(snapshot) })
    }

    fn snapshot(&self) -> Result<ObjectSnapshot, RecordError> {
        let snapshot = self.file.snapshot().map_err(|_| RecordError::Unavailable)?;
        if snapshot.directory || snapshot.length > MAX_RECORD_BYTES
            || entity(snapshot).map_err(|_| RecordError::Quarantined)? != self.entity
            || self.completed_snapshot.is_some_and(|expected| snapshot != expected) {
            return Err(RecordError::Quarantined);
        }
        Ok(snapshot)
    }
}

impl RecordStorage for WorkerRecord {
    fn length(&self) -> Result<u64, RecordError> { Ok(self.snapshot()?.length) }

    fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        let snapshot = self.snapshot()?;
        self.file.read_range(snapshot, offset, length).map_err(|_| RecordError::Unavailable)
    }

    fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        if self.completed_snapshot.is_some() || self.snapshot()?.length != offset || offset.checked_add(bytes.len() as u64)
            .is_none_or(|end| end > MAX_RECORD_BYTES) { return Err(RecordError::Quarantined); }
        // Normal-6 Write acknowledges only after the native sync_all succeeds.
        self.file.write_range(offset, bytes).map_err(|_| RecordError::Unavailable)
    }
}

impl SlotStorage for WorkerRecord {
    fn length(&self) -> Result<u64, RecordError> { Ok(self.snapshot()?.length) }
    fn read(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        RecordStorage::read_exact(self, offset, length)
    }
    fn write_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        if self.completed_snapshot.is_some() { return Err(RecordError::Quarantined); }
        let length = self.snapshot()?.length;
        if !matches!(length, 0 | STATE_BYTES) || offset.checked_add(bytes.len() as u64)
            .is_none_or(|end| end > STATE_BYTES) { return Err(RecordError::Quarantined); }
        self.file.write_range(offset, bytes).map_err(|_| RecordError::Unavailable)
    }
}
