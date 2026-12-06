use std::{
    ffi::{OsStr, OsString},
    sync::Arc,
};
use yichen_file_native::{
    ConnectedRoot, LogicalDrive, NativeEntry, NativeError, ObjectIdentity, ObjectSnapshot, WindowsIdentityScheme,
    WindowsRootContinuityEvidence,
};
use yichen_file_worker::{
    NativeWorker, ReadView, RemoteDirectory, RemoteFile, RemotePrivateDirectory,
};
pub(crate) use yichen_file_worker::RemoteMemberNameSnapshot as MemberNameSnapshot;

mod recycle_purge;
pub(crate) mod move_file_streams;
mod move_directory;

#[derive(Clone)]
pub(crate) enum NativeBackend {
    InProcess,
    Worker(Arc<NativeWorker>),
}
#[derive(Clone)]
pub(crate) enum Directory {
    InProcess(yichen_file_native::NativeDirectory),
    Worker(RemoteDirectory),
}
pub(crate) enum DisplayCursor {
    InProcess(yichen_file_native::NativeDisplayCursor),
    Worker(yichen_file_worker::RemoteDisplayCursor),
}
impl DisplayCursor {
    pub fn next_page(&mut self, limit: usize) -> Result<(Vec<NativeEntry>, bool), NativeError> {
        match self { Self::InProcess(value) => value.next_page(limit), Self::Worker(value) => value.next_page(limit) }
    }
}
pub(crate) enum File {
    InProcess(yichen_file_native::NativeFile),
    Worker(RemoteFile),
}
pub(crate) enum PrivateDirectory {
    InProcess(yichen_file_native::NativePrivateDirectory),
    Worker(RemotePrivateDirectory),
}
pub(crate) enum Overwrite {
    InProcess(yichen_file_native::NativeOverwrite),
    Worker(yichen_file_worker::RemoteOverwrite),
}
pub(crate) enum OwnedStaging {
    InProcess(yichen_file_native::NativeOwnedStaging),
    Worker(yichen_file_worker::RemoteOwnedStaging),
}

impl NativeBackend {
    pub fn logical_drives(&self) -> Result<Vec<LogicalDrive>, NativeError> {
        match self {
            Self::InProcess => yichen_file_native::discover_logical_drives(),
            Self::Worker(worker) => worker.logical_drives(None),
        }
    }
    pub fn resolve_drive(&self, drive: LogicalDrive, view: Option<&ReadView>) -> Result<ConnectedRoot, NativeError> {
        match self {
            Self::InProcess if view.is_none() => yichen_file_native::resolve_logical_drive(drive),
            Self::InProcess => Err(NativeError::Unavailable),
            Self::Worker(worker) => worker.resolve_drive(drive, view),
        }
    }
    pub fn discover(&self) -> Result<Vec<ConnectedRoot>, NativeError> {
        match self {
            Self::InProcess => yichen_file_native::discover_connected_roots(),
            Self::Worker(v) => v.discover(),
        }
    }
    pub fn discover_in_view(
        &self,
        view: Option<&ReadView>,
    ) -> Result<Vec<ConnectedRoot>, NativeError> {
        match self {
            Self::InProcess if view.is_none() => yichen_file_native::discover_connected_roots(),
            Self::InProcess => Err(NativeError::Unavailable),
            Self::Worker(v) => v.discover_in_view(view),
        }
    }
    pub fn open_connected(
        &self,
        root: &ConnectedRoot,
        scheme: Option<WindowsIdentityScheme>,
        view: Option<&ReadView>,
    ) -> Result<Directory, NativeError> {
        match self {
            Self::InProcess if view.is_none() => Ok(Directory::InProcess(
                yichen_file_native::NativeDirectory::open_connected_with_scheme(root, scheme)?,
            )),
            Self::InProcess => Err(NativeError::Unavailable),
            Self::Worker(v) => Ok(Directory::Worker(v.open_connected(root, scheme, view)?)),
        }
    }
}
impl Directory {
    pub fn capture_member_names(&self, start: usize) -> Result<MemberNameSnapshot, NativeError> {
        match self {
            Self::Worker(value) => value.capture_member_names(start),
            Self::InProcess(_) => Err(NativeError::UnsupportedIdentityProfile),
        }
    }
    pub fn member_names_page(&self, snapshot: &MemberNameSnapshot, offset: usize, limit: usize)
        -> Result<Option<(Vec<OsString>, bool)>, NativeError> {
        match self {
            Self::Worker(value) => value.member_names_page(snapshot, offset, limit),
            Self::InProcess(_) => Err(NativeError::AccessDenied),
        }
    }
    pub fn open_display_cursor(&self) -> Result<DisplayCursor, NativeError> {
        match self {
            Self::InProcess(value) => Ok(DisplayCursor::InProcess(value.open_display_cursor()?)),
            Self::Worker(value) => Ok(DisplayCursor::Worker(value.open_display_cursor()?)),
        }
    }
    pub fn with_read_view(&self, next: Option<&ReadView>) -> Result<Self, NativeError> {
        match (self, next) {
            (Self::InProcess(value), None) => Ok(Self::InProcess(value.clone())),
            (Self::Worker(value), Some(next)) => Ok(Self::Worker(value.with_read_view(next)?)),
            _ => Err(NativeError::Unavailable),
        }
    }
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        match self {
            Self::InProcess(v) => v.snapshot(),
            Self::Worker(v) => v.snapshot(),
        }
    }
    pub fn continuity_evidence(&self) -> Result<WindowsRootContinuityEvidence, NativeError> {
        match self {
            Self::InProcess(v) => v.continuity_evidence(),
            Self::Worker(v) => v.continuity_evidence(),
        }
    }
    pub fn open_directory(&self, name: &OsStr) -> Result<Self, NativeError> {
        match self {
            Self::InProcess(v) => Ok(Self::InProcess(v.open_directory(name)?)),
            Self::Worker(v) => Ok(Self::Worker(v.open_directory(name)?)),
        }
    }
    pub fn open_file(&self, name: &OsStr, movable: bool) -> Result<File, NativeError> {
        match self {
            Self::InProcess(v) => Ok(File::InProcess(v.open_file(name, movable)?)),
            Self::Worker(v) => Ok(File::Worker(v.open_file(name, movable)?)),
        }
    }
    pub fn rename_child_directory(&self, name: &OsStr, expected: ObjectSnapshot,
        new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        match self {
            Self::InProcess(value) => value.rename_child_directory(name, expected, new_name),
            Self::Worker(value) => value.rename_child_directory(name, expected, new_name),
        }
    }
    pub fn move_child_directory(&self, name: &OsStr, expected: ObjectSnapshot,
        parent: &Self, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        match (self, parent) {
            (Self::InProcess(source), Self::InProcess(parent)) => source.move_child_directory(name, expected, parent, new_name),
            (Self::Worker(source), Self::Worker(parent)) => source.move_child_directory(name, expected, parent, new_name),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn list_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<OsString>, bool), NativeError> {
        match self {
            Self::InProcess(v) => v.list_page(skip, limit),
            Self::Worker(v) => v.list_page(skip, limit),
        }
    }
    pub fn list_observed_page(
        &self,
        skip: usize,
        limit: usize,
    ) -> Result<(Vec<NativeEntry>, bool), NativeError> {
        match self {
            Self::InProcess(v) => v.list_observed_page(skip, limit),
            Self::Worker(v) => v.list_observed_page(skip, limit),
        }
    }
    pub fn metadata_batch(
        &self,
        names: &[OsString],
    ) -> Result<Vec<Result<ObjectSnapshot, NativeError>>, NativeError> {
        match self {
            Self::InProcess(v) => v.metadata_batch(names),
            Self::Worker(v) => v.metadata_batch(names),
        }
    }
    pub fn create_file(&self, name: &str) -> Result<File, NativeError> {
        match self {
            Self::InProcess(v) => Ok(File::InProcess(v.create_file(name)?)),
            Self::Worker(v) => Ok(File::Worker(v.create_file(name)?)),
        }
    }
    pub fn create_directory(&self, name: &str) -> Result<Self, NativeError> {
        match self {
            Self::InProcess(v) => Ok(Self::InProcess(v.create_directory(name)?)),
            Self::Worker(v) => Ok(Self::Worker(v.create_directory(name)?)),
        }
    }
    pub fn create_private_directory(&self, name: &str) -> Result<PrivateDirectory, NativeError> {
        match self {
            Self::InProcess(v) => Ok(PrivateDirectory::InProcess(
                v.create_private_directory(name)?,
            )),
            Self::Worker(v) => Ok(PrivateDirectory::Worker(v.create_private_directory(name)?)),
        }
    }
    pub fn open_private_directory(
        &self,
        name: &OsStr,
        expected: ObjectIdentity,
    ) -> Result<PrivateDirectory, NativeError> {
        match self {
            Self::InProcess(v) => Ok(PrivateDirectory::InProcess(
                v.open_private_directory(name, expected)?,
            )),
            Self::Worker(v) => Ok(PrivateDirectory::Worker(
                v.open_private_directory(name, expected)?,
            )),
        }
    }
}
impl PrivateDirectory {
    pub fn restore_file(&self, recycle_name: &OsStr, expected: ObjectSnapshot,
        parent: &Directory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        match (self, parent) {
            (Self::InProcess(private), Directory::InProcess(parent)) => private.restore_file(recycle_name, expected, parent, new_name),
            (Self::Worker(private), Directory::Worker(parent)) => private.restore_file(recycle_name, expected, parent, new_name),
            _ => Err(NativeError::AccessDenied),
        }
    }

    pub fn open_owned_staging(&self, name: &OsStr, expected: ObjectIdentity,
        birth: i64, max_bytes: u64) -> Result<OwnedStaging, NativeError> {
        match self {
            Self::InProcess(value) => Ok(OwnedStaging::InProcess(value.open_owned_staging(name, expected, birth, max_bytes)?)),
            Self::Worker(value) => Ok(OwnedStaging::Worker(value.open_owned_staging(name, expected, birth, max_bytes)?)),
        }
    }
    pub fn begin_overwrite(&self, parent: &Directory, stage: &File, name: &OsStr,
        expected: ObjectSnapshot, expected_original: [u8; 32], expected_stage: ObjectSnapshot,
        expected_new: [u8; 32], backup_name: &str, max_backup_bytes: u64)
        -> Result<Overwrite, NativeError> {
        match (self, parent, stage) {
            (Self::InProcess(private), Directory::InProcess(parent), File::InProcess(_)) =>
                Ok(Overwrite::InProcess(private.begin_overwrite(parent, name, expected,
                    expected_original, expected_stage, expected_new, backup_name, max_backup_bytes)?)),
            (Self::Worker(private), Directory::Worker(parent), File::Worker(stage)) =>
                Ok(Overwrite::Worker(private.begin_overwrite(parent, stage, name, expected,
                    expected_original, expected_stage, expected_new, backup_name, max_backup_bytes)?)),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        match self {
            Self::InProcess(v) => v.snapshot(),
            Self::Worker(v) => v.snapshot(),
        }
    }
    pub fn create_staging(&self, name: &str) -> Result<File, NativeError> {
        match self {
            Self::InProcess(v) => Ok(File::InProcess(v.create_staging(name)?)),
            Self::Worker(v) => Ok(File::Worker(v.create_staging(name)?)),
        }
    }
    pub fn open_staging(&self, name: &OsStr) -> Result<File, NativeError> {
        match self {
            Self::InProcess(v) => Ok(File::InProcess(v.open_staging(name)?)),
            Self::Worker(v) => Ok(File::Worker(v.open_staging(name)?)),
        }
    }
    pub fn receive(&self, file: &File, name: &str) -> Result<ObjectSnapshot, NativeError> {
        match (self, file) {
            (Self::InProcess(v), File::InProcess(file)) => v.receive(file, name),
            (Self::Worker(v), File::Worker(file)) => v.receive(file, name),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn receive_directory(&self, parent: &Directory, name: &OsStr,
        expected: ObjectSnapshot, recycle_name: &str) -> Result<ObjectSnapshot, NativeError> {
        match (self, parent) {
            (Self::InProcess(private), Directory::InProcess(parent)) =>
                private.receive_directory(parent, name, expected, recycle_name),
            (Self::Worker(private), Directory::Worker(parent)) =>
                private.receive_directory(parent, name, expected, recycle_name),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn restore_directory(&self, recycle_name: &OsStr, expected: ObjectSnapshot,
        parent: &Directory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        match (self, parent) {
            (Self::InProcess(private), Directory::InProcess(parent)) =>
                private.restore_directory(recycle_name, expected, parent, new_name),
            (Self::Worker(private), Directory::Worker(parent)) =>
                private.restore_directory(recycle_name, expected, parent, new_name),
            _ => Err(NativeError::AccessDenied),
        }
    }
}
impl OwnedStaging {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        match self { Self::InProcess(value) => value.snapshot(), Self::Worker(value) => value.snapshot() }
    }
    pub fn remove_owned(&mut self) -> Result<(), NativeError> {
        match self { Self::InProcess(value) => value.remove_owned(), Self::Worker(value) => value.remove_owned() }
    }
}
impl Overwrite {
    pub fn info(&self) -> Result<yichen_file_native::OverwriteInfo, NativeError> {
        match self { Self::InProcess(value) => value.info(), Self::Worker(value) => value.info() }
    }
    pub fn step(&mut self, step: yichen_file_native::OverwriteStep, stage: &mut File)
        -> Result<yichen_file_native::OverwriteInfo, NativeError> {
        match (self, stage) {
            (Self::InProcess(value), File::InProcess(stage)) => value.step(step, Some(stage)),
            (Self::Worker(value), File::Worker(_)) => value.step(step),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn retire_backup(&mut self) -> Result<(), NativeError> {
        match self { Self::InProcess(value) => value.retire_backup(), Self::Worker(value) => value.retire_backup() }
    }
}
impl File {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        match self {
            Self::InProcess(v) => v.snapshot(),
            Self::Worker(v) => v.snapshot(),
        }
    }
    pub fn read_range(
        &mut self,
        expected: ObjectSnapshot,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, NativeError> {
        match self {
            Self::InProcess(v) => v.read_range(expected, offset, length),
            Self::Worker(v) => v.read_range(expected, offset, length),
        }
    }
    pub fn write_range(&mut self, offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        match self {
            Self::InProcess(v) => v.write_range(offset, bytes),
            Self::Worker(v) => v.write_range(offset, bytes),
        }
    }
    pub fn sync(&self) -> Result<(), NativeError> {
        match self {
            Self::InProcess(v) => v.sync(),
            Self::Worker(v) => v.sync(),
        }
    }
    pub fn rename_to(&self, parent: &Directory, name: &str) -> Result<ObjectSnapshot, NativeError> {
        match (self, parent) {
            (Self::InProcess(v), Directory::InProcess(parent)) => v.rename_to(parent, name),
            (Self::Worker(v), Directory::Worker(parent)) => v.rename_to(parent, name),
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn publish_new_file(
        &self,
        parent: &Directory,
        name: &str,
        expected_stage: ObjectSnapshot,
    ) -> Result<yichen_file_native::NewFilePublication, NativeError> {
        match (self, parent) {
            (Self::InProcess(file), Directory::InProcess(parent)) => {
                file.publish_new_file(parent, name, expected_stage)
            }
            (Self::Worker(file), Directory::Worker(parent)) => {
                file.publish_new_file(parent, name, expected_stage)
            }
            _ => Err(NativeError::AccessDenied),
        }
    }
    pub fn preserve_replacement_security(&self, source: &File) -> Result<(), NativeError> {
        match (self, source) {
            (Self::InProcess(v), Self::InProcess(source)) => {
                v.preserve_replacement_security(source)
            }
            (Self::Worker(v), Self::Worker(source)) => v.preserve_replacement_security(source),
            _ => Err(NativeError::AccessDenied),
        }
    }
}
