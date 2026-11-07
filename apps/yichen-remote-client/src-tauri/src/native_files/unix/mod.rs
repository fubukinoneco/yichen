//! macOS/Linux client-local fd owner; not a Unix server filesystem or worker.
mod handles;
mod owner;

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rustix::fs::{self, FlockOperation, Mode, OFlags};
use sha2::{Digest, Sha256};
use yichen_file_native::NativeError;

use super::{
    journal::{MAX_RECORD_BYTES, RecordError, RecordStorage},
    maintenance::{STATE_BYTES, SlotStorage},
};
use handles::{Domain, map_errno, private_snapshot, snapshot_fd};
pub(crate) use handles::{
    Entity, ObjectSnapshot, RemoteDirectory, RemoteFile, RemoteOwnedStaging, RemotePrivateDirectory,
};
pub(crate) use owner::{BulkPermit, NativeOwner};

const RECORD_DIRECTORY: &str = "file-receiver-unix-v1";
const OWNER_LOCK: &str = ".yichen-thin-file-owner.lock";

/// Unix uses in-process bounded native work, not a dummy worker executable.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NativeFileConfig;

pub(crate) struct NativeFiles {
    domain: Arc<Domain>,
    records: RemotePrivateDirectory,
    root: RemoteDirectory,
    root_path: PathBuf,
    operations: Arc<Mutex<BTreeSet<String>>>,
}

pub(super) struct OperationLease {
    operations: Arc<Mutex<BTreeSet<String>>>,
    id: String,
}
impl Drop for OperationLease {
    fn drop(&mut self) {
        self.operations
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.id);
    }
}

impl NativeFiles {
    pub(super) fn launch(root: &Path, _config: NativeFileConfig) -> Result<Self, NativeError> {
        if !root.is_absolute() {
            return Err(NativeError::InvalidName);
        }
        let root_fd = fs::open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        let root_snapshot = snapshot_fd(&root_fd)?;
        if !root_snapshot.directory
            || root_snapshot.owner != rustix::process::geteuid().as_raw()
            || root_snapshot.attributes & 0o022 != 0
        {
            return Err(NativeError::AccessDenied);
        }
        let lock = fs::openat(
            &root_fd,
            OWNER_LOCK,
            OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(map_errno)?;
        let snapshot = snapshot_fd(&lock)?;
        private_snapshot(snapshot)?;
        fs::flock(&lock, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
            if error == rustix::io::Errno::AGAIN {
                NativeError::Conflict
            } else {
                map_errno(error)
            }
        })?;
        let named_lock = fs::openat(
            &root_fd,
            OWNER_LOCK,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(map_errno)?;
        if snapshot_fd(&named_lock)?.identity != snapshot.identity {
            return Err(NativeError::VersionConflict);
        }
        fs::fsync(&root_fd).map_err(|_| NativeError::EffectUncertain)?;
        let domain = Domain::new(lock);
        let held_root = RemoteDirectory::from_fd(root_fd, domain.clone(), false)?;
        let records = match held_root.open_directory(OsStr::new(RECORD_DIRECTORY)) {
            Ok(existing) => held_root.open_private_directory(
                OsStr::new(RECORD_DIRECTORY),
                existing.snapshot()?.identity,
            )?,
            Err(NativeError::NotFound) => held_root.create_private_directory(RECORD_DIRECTORY)?,
            Err(error) => return Err(error),
        };
        Ok(Self {
            domain,
            records,
            root: held_root,
            root_path: root.to_owned(),
            operations: Arc::default(),
        })
    }

    pub(super) fn available(&self) -> bool {
        self.domain.available()
    }
    pub(super) fn retire(&self) {
        self.domain.close();
    }
    pub(super) fn io_idle(&self) -> bool {
        self.domain.idle()
    }

    pub(super) fn admit_operation(&self, id: &str) -> Result<OperationLease, NativeError> {
        record_name(id)?;
        if !self.available() {
            return Err(NativeError::Unavailable);
        }
        let mut operations = self
            .operations
            .lock()
            .map_err(|_| NativeError::Unavailable)?;
        if operations.contains(id) {
            return Err(NativeError::Conflict);
        }
        if operations.len() >= 8 {
            return Err(NativeError::LimitExceeded);
        }
        operations.insert(id.into());
        Ok(OperationLease {
            operations: self.operations.clone(),
            id: id.into(),
        })
    }

    pub(super) fn cache_parent(
        &self,
        storage_owner: &str,
        create: bool,
    ) -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        self.cache_parent_mode(storage_owner, create, false)
    }
    pub(super) fn create_cache_parent(
        &self,
        storage_owner: &str,
    ) -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        self.cache_parent_mode(storage_owner, true, true)
    }

    pub(super) fn userdata_parent(
        &self,
        storage_owner: &str,
        create: bool,
    ) -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        if storage_owner.is_empty() || storage_owner.len() > 256 {
            return Err(NativeError::InvalidName);
        }
        let encoded =
            serde_json::to_vec(&("yichen.remote-client.userdata-result.v1", storage_owner))
                .map_err(|_| NativeError::InvalidName)?;
        let name = format!("userdata-result-{:x}", Sha256::digest(encoded));
        self.private_parent_mode(&name, create, false)
    }
    fn cache_parent_mode(
        &self,
        storage_owner: &str,
        create: bool,
        exclusive: bool,
    ) -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        if storage_owner.is_empty() || storage_owner.len() > 256 {
            return Err(NativeError::InvalidName);
        }
        let encoded =
            serde_json::to_vec(&("yichen.remote-client.appearance-cache.v1", storage_owner))
                .map_err(|_| NativeError::InvalidName)?;
        let name = format!("appearance-cache-{:x}", Sha256::digest(encoded));
        self.private_parent_mode(&name, create, exclusive)
    }

    fn private_parent_mode(
        &self,
        name: &str,
        create: bool,
        exclusive: bool,
    ) -> Result<(RemoteDirectory, RemotePrivateDirectory, PathBuf), NativeError> {
        let private = match self.root.open_directory(OsStr::new(name)) {
            Ok(directory) => {
                if exclusive {
                    return Err(NativeError::Conflict);
                }
                self.root
                    .open_private_directory(OsStr::new(name), directory.snapshot()?.identity)?
            }
            Err(NativeError::NotFound) if create => self.root.create_private_directory(name)?,
            Err(error) => return Err(error),
        };
        let directory = self.root.open_directory(OsStr::new(name))?;
        if entity(directory.snapshot()?)? != entity(private.snapshot()?)? {
            return Err(NativeError::VersionConflict);
        }
        Ok((directory, private, self.root_path.join(name)))
    }

    pub(super) fn cache_anchor(&self, id: &str, create: bool) -> Result<WorkerRecord, NativeError> {
        record_name(id)?;
        let name = format!("{id}.cache-owner");
        WorkerRecord::new(if create {
            self.records.create_staging(&name)?
        } else {
            self.records.open_staging(OsStr::new(&name))?
        })
    }
    pub(super) fn create_record(&self, id: &str) -> Result<WorkerRecord, NativeError> {
        WorkerRecord::new(self.records.create_staging(&record_name(id)?)?)
    }

    pub(super) fn upload_source_record(&self, id: &str, create: bool) -> Result<WorkerRecord, NativeError> {
        record_name(id)?;
        let name = format!("{id}.upload-source");
        WorkerRecord::new(if create { self.records.create_staging(&name)? }
            else { self.records.open_staging(OsStr::new(&name))? })
    }
    pub(super) fn reopen_record(&self, id: &str) -> Result<WorkerRecord, NativeError> {
        WorkerRecord::new(self.records.open_staging(OsStr::new(&record_name(id)?))?)
    }
    pub(super) fn read_completed_record(&self, id: &str) -> Result<WorkerRecord, NativeError> {
        let name = record_name(id)?;
        let directory = self.root.open_directory(OsStr::new(RECORD_DIRECTORY))?;
        let expected = entity(self.records.snapshot()?)?;
        if entity(directory.snapshot()?)? != expected { return Err(NativeError::VersionConflict); }
        let record = WorkerRecord::completed_read(directory.open_file(OsStr::new(&name), false)?)?;
        if entity(directory.snapshot()?)? != expected || entity(self.records.snapshot()?)? != expected {
            return Err(NativeError::VersionConflict);
        }
        Ok(record)
    }
    pub(super) fn create_state(&self, id: &str) -> Result<WorkerRecord, NativeError> {
        WorkerRecord::new(
            self.records
                .create_staging(&format!("{}.state", record_name(id)?))?,
        )
    }
    pub(super) fn reopen_state(&self, id: &str) -> Result<WorkerRecord, NativeError> {
        WorkerRecord::new(
            self.records
                .open_staging(OsStr::new(&format!("{}.state", record_name(id)?)))?,
        )
    }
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
    pub(crate) fn open_selected_directory(
        &self,
        selected: &Path,
    ) -> Result<RemoteDirectory, NativeError> {
        RemoteDirectory::selected(selected, self.domain.clone())
    }
    pub(crate) fn open_selected_file(&self, selected: &Path) -> Result<RemoteFile, NativeError> {
        RemoteFile::selected(selected, self.domain.clone())
    }
}

fn record_name(id: &str) -> Result<String, NativeError> {
    if id.len() != 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(NativeError::InvalidName);
    }
    Ok(format!("{id}.record"))
}

pub(super) fn entity(snapshot: ObjectSnapshot) -> Result<Entity, NativeError> {
    snapshot.identity.validate()?;
    Ok(snapshot.identity)
}

pub(super) struct WorkerRecord {
    file: RemoteFile,
    entity: Entity,
    completed_snapshot: Option<ObjectSnapshot>,
}
impl WorkerRecord {
    pub(super) fn entity(&self) -> &Entity {
        &self.entity
    }
    fn new(file: RemoteFile) -> Result<Self, NativeError> {
        let snapshot = file.snapshot()?;
        if snapshot.directory || snapshot.length > MAX_RECORD_BYTES {
            return Err(NativeError::UnsafeObject);
        }
        Ok(Self {
            entity: entity(snapshot)?,
            file,
            completed_snapshot: None,
        })
    }
    fn completed_read(file: RemoteFile) -> Result<Self, NativeError> {
        let snapshot = file.snapshot()?;
        if snapshot.directory || snapshot.length > MAX_RECORD_BYTES { return Err(NativeError::UnsafeObject); }
        Ok(Self { entity: entity(snapshot)?, file, completed_snapshot: Some(snapshot) })
    }
    fn snapshot(&self) -> Result<ObjectSnapshot, RecordError> {
        let snapshot = self.file.snapshot().map_err(|_| RecordError::Unavailable)?;
        if snapshot.directory
            || snapshot.length > MAX_RECORD_BYTES
            || snapshot.identity != self.entity
            || self.completed_snapshot.is_some_and(|expected| snapshot != expected)
        {
            return Err(RecordError::Quarantined);
        }
        Ok(snapshot)
    }
}

impl RecordStorage for WorkerRecord {
    fn length(&self) -> Result<u64, RecordError> {
        Ok(self.snapshot()?.length)
    }
    fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        let snapshot = self.snapshot()?;
        self.file
            .read_range(snapshot, offset, length)
            .map_err(|_| RecordError::Unavailable)
    }
    fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        if self.completed_snapshot.is_some() || self.snapshot()?.length != offset
            || offset
                .checked_add(bytes.len() as u64)
                .is_none_or(|end| end > MAX_RECORD_BYTES)
        {
            return Err(RecordError::Quarantined);
        }
        self.file
            .write_range(offset, bytes)
            .map_err(|_| RecordError::Unavailable)
    }
}

impl SlotStorage for WorkerRecord {
    fn length(&self) -> Result<u64, RecordError> {
        Ok(self.snapshot()?.length)
    }
    fn read(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError> {
        RecordStorage::read_exact(self, offset, length)
    }
    fn write_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError> {
        if self.completed_snapshot.is_some() { return Err(RecordError::Quarantined); }
        let length = self.snapshot()?.length;
        if !matches!(length, 0 | STATE_BYTES)
            || offset
                .checked_add(bytes.len() as u64)
                .is_none_or(|end| end > STATE_BYTES)
        {
            return Err(RecordError::Quarantined);
        }
        self.file
            .write_range(offset, bytes)
            .map_err(|_| RecordError::Unavailable)
    }
}

/// Exact no-replace syscall adapter. A captured Save As target must separately
/// retain its parent/entity; absolute paths are not renderer capabilities.
pub(crate) fn move_no_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    let source_name = source
        .file_name()
        .ok_or_else(|| std::io::Error::other("native source name missing"))?;
    let target_name = target
        .file_name()
        .ok_or_else(|| std::io::Error::other("native target name missing"))?;
    handles::one_name(source_name).map_err(std::io::Error::other)?;
    handles::one_name(target_name).map_err(std::io::Error::other)?;
    let source_parent = source
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| std::io::Error::other("native source parent missing"))?;
    let target_parent = target
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| std::io::Error::other("native target parent missing"))?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let source_fd = fs::open(source_parent, flags, Mode::empty())?;
    let target_fd = fs::open(target_parent, flags, Mode::empty())?;
    fs::renameat_with(
        &source_fd,
        source_name,
        &target_fd,
        target_name,
        fs::RenameFlags::NOREPLACE,
    )?;
    fs::fsync(&source_fd)?;
    fs::fsync(&target_fd)?;
    Ok(())
}

#[cfg(test)]
mod tests;
