use super::{NativeDirectory, NativeFile, NativePrivateDirectory, existing_name, io_error,
    nt_open_with_access, snapshot_with_provider};
use crate::{NativeError, ObjectIdentity, ObjectSnapshot};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Seek, SeekFrom, Write},
    mem::size_of,
    os::windows::io::AsRawHandle,
    ptr::null_mut,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_DISPOSITION_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, READ_CONTROL, SYNCHRONIZE, FileDispositionInfo, SetFileInformationByHandle,
};

const IO_CHUNK_BYTES: usize = 1_048_576;

/// Exact, exclusively held application staging entity. Opening this capability
/// is read-only; its one deletion consumes that handle, never a recovered path.
pub struct NativeOwnedStaging {
    file: Option<PrivateStagingFile>,
    parent: NativeDirectory,
    name: OsString,
    birth: i64,
}
impl NativePrivateDirectory {
    pub fn open_private_child_directory(&self, name: &OsStr) -> Result<Self, NativeError> {
        self.control_security()?;
        let child = self.0.metadata(name)?;
        self.0.open_private_directory(name, child.identity)
    }

    /// Cold recovery reads data under the same local owner ACL, without
    /// reopening a staged file for data writes or DELETE.
    pub fn open_local_recovery_file(&self, name: &OsStr) -> Result<NativeFile, NativeError> {
        if self.control_security()? != super::NativePrivateControlSecurity::LocalOwnerOnly {
            return Err(NativeError::AccessDenied);
        }
        let file = self.0.open_file(name, false)?;
        self.0.verify_application_control(&file.file)?;
        Ok(file)
    }

    /// Qualify an already-held private staging file. This never grants DELETE
    /// access, reopens its data handle, or follows a recovered filesystem path.
    pub fn qualify_live_owned_staging(&self, name: &OsStr, file: &NativeFile,
        expected: ObjectSnapshot, max_bytes: u64) -> Result<(), NativeError> {
        self.0.require_strict()?;
        file._parent.require_strict()?;
        if file.private_stage.as_deref() != Some(name) || !file.movable { return Err(NativeError::AccessDenied); }
        if expected.directory || expected.creation_time <= 0 || expected.length > max_bytes
            || max_bytes > i64::MAX as u64 { return Err(NativeError::LimitExceeded); }
        if self.0.0.provider != file._parent.0.provider {
            return Err(NativeError::VersionConflict);
        }
        self.control_security()?;
        file._parent.verify_application_control(file._parent.strict_file()?)?;
        file._parent.verify_application_control(&file.file)?;
        let parent = self.snapshot()?;
        let original_parent = file._parent.snapshot()?;
        if original_parent.identity != parent.identity || original_parent.creation_time != parent.creation_time {
            return Err(NativeError::VersionConflict);
        }
        if file.snapshot()? != expected || parent.identity.scheme() != expected.identity.scheme()
            || parent.identity.volume() != expected.identity.volume() { return Err(NativeError::VersionConflict); }
        // The original DELETE-capable file stays live and blocks replacement.
        // This separate relative metadata handle requests no data/write/delete
        // access and shares the original handle's already-granted access.
        let named = nt_open_with_access(Some(self.0.handle()?), &existing_name(name)?,
            super::FILE_OPEN, false, FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())?;
        self.0.verify_application_control(&named)?;
        if snapshot_with_provider(&named, self.0.0.scheme, &self.0.0.provider)? != expected || file.snapshot()? != expected
            || self.snapshot()?.identity != parent.identity { return Err(NativeError::VersionConflict); }
        self.control_security()?;
        Ok(())
    }

    /// Consume the same native handle after its original File authority has
    /// been exclusively invalidated by the worker's capability store.
    pub fn consume_live_owned_staging(&self, name: &OsStr, file: NativeFile,
        expected: ObjectSnapshot, max_bytes: u64) -> Result<NativeOwnedStaging, NativeError> {
        self.qualify_live_owned_staging(name, &file, expected, max_bytes)?;
        let file = PrivateStagingFile::from_owned_library(file, expected, max_bytes)?;
        Ok(NativeOwnedStaging { file: Some(file), parent: self.0.clone(),
            name: name.to_owned(), birth: expected.creation_time })
    }

    pub fn open_owned_staging(&self, name: &OsStr, expected: ObjectIdentity,
        birth: i64, max_bytes: u64) -> Result<NativeOwnedStaging, NativeError> {
        if birth <= 0 || max_bytes > i64::MAX as u64 {
            return Err(NativeError::LimitExceeded);
        }
        let file = self.open_staging(name)?;
        file._parent.verify_application_control(&file.file)?;
        let actual = file.snapshot()?;
        if actual.identity != expected || actual.creation_time != birth {
            return Err(NativeError::VersionConflict);
        }
        let file = PrivateStagingFile::from_owned_library(file, actual, max_bytes)?;
        Ok(NativeOwnedStaging { file: Some(file), parent: self.0.clone(),
            name: name.to_owned(), birth })
    }
}
impl NativeOwnedStaging {
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        let actual = self.file.as_ref().ok_or(NativeError::EffectUncertain)?.snapshot()?;
        if actual.creation_time != self.birth { return Err(NativeError::VersionConflict); }
        Ok(actual)
    }
    pub fn remove_owned(&mut self) -> Result<(), NativeError> {
        self.parent.require_strict()?;
        self.snapshot()?;
        // Taking the capability also prevents a retry after delete/close or its
        // final proof failed. Its original operation must resolve that unknown.
        self.file.take().ok_or(NativeError::EffectUncertain)?.remove_owned()?;
        self.parent.verify_application_control(self.parent.strict_file()?).map_err(|_| NativeError::EffectUncertain)?;
        let parent = NativePrivateDirectory(self.parent.clone());
        match parent.open_staging(&self.name) {
            Err(NativeError::NotFound) => Ok(()),
            _ => Err(NativeError::EffectUncertain),
        }
    }
}

/// Unpublished, newly owned private work storage, not a public file IO adapter.
/// Small writes are buffered by the OS; flush/sync is the durability boundary.
pub struct PrivateStagingFile {
    file: NativeFile,
    original_identity: ObjectIdentity,
    max_bytes: u64,
    position: u64,
}
impl PrivateStagingFile {
    pub fn original_identity(&self) -> ObjectIdentity {
        self.original_identity
    }

    pub(super) fn new(file: NativeFile, max_bytes: u64) -> Result<Self, NativeError> {
        file._parent.require_strict()?;
        let snapshot = file.snapshot()?;
        if snapshot.directory || snapshot.length != 0 {
            return Err(NativeError::UnsafeObject);
        }
        Ok(Self {
            file,
            original_identity: snapshot.identity,
            max_bytes,
            position: 0,
        })
    }
    pub(super) fn from_owned_library(
        file: NativeFile,
        original: ObjectSnapshot,
        max_bytes: u64,
    ) -> Result<Self, NativeError> {
        file._parent.require_strict()?;
        let actual = file.snapshot()?;
        if actual.identity != original.identity || actual.creation_time != original.creation_time {
            return Err(NativeError::VersionConflict);
        }
        if actual.directory || actual.length > max_bytes {
            return Err(NativeError::LimitExceeded);
        }
        Ok(Self {
            file,
            original_identity: original.identity,
            max_bytes,
            position: 0,
        })
    }
    pub fn snapshot(&self) -> Result<ObjectSnapshot, NativeError> {
        let snapshot = self.file.snapshot()?;
        if snapshot.identity != self.original_identity {
            return Err(NativeError::VersionConflict);
        }
        if snapshot.directory || snapshot.length > self.max_bytes {
            return Err(NativeError::LimitExceeded);
        }
        Ok(snapshot)
    }
    pub fn sync(&self) -> Result<(), NativeError> {
        self.snapshot()?;
        self.file.sync()
    }
    /// Never accepts a path or deletes a directory. Only this FILE_CREATE
    /// handle's exact original entity can be retired; unknown remnants remain.
    pub fn remove_owned(mut self) -> Result<(), NativeError> {
        self.try_remove_owned()
    }
    /// A failed retirement retains this exact handle so its owner can quarantine
    /// and retry cleanup without recovering authority from a pathname.
    pub fn try_remove_owned(&mut self) -> Result<(), NativeError> {
        self.file._parent.require_strict()?;
        let actual = self.snapshot()?;
        self.file.qualify_private_stage(actual)?;
        self.file._parent.verify_application_control(self.file._parent.strict_file()?)?;
        self.file._parent.verify_application_control(&self.file.file)?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: live exclusively held FILE_CREATE handle has DELETE access;
        // this correctly sized initialized structure marks only that entity.
        if unsafe {
            SetFileInformationByHandle(
                self.file.file.as_raw_handle(),
                FileDispositionInfo,
                (&disposition as *const FILE_DISPOSITION_INFO).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(NativeError::EffectUncertain);
        }
        Ok(())
    }
}
impl Read for PrivateStagingFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let snapshot = self.snapshot().map_err(as_io_error)?;
        let count = snapshot
            .length
            .saturating_sub(self.position)
            .min(buffer.len() as u64)
            .min(IO_CHUNK_BYTES as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        self.file
            .file
            .seek(SeekFrom::Start(self.position))
            .map_err(|error| as_io_error(io_error(error)))?;
        if let Err(error) = self.file.file.read_exact(&mut buffer[..count]) {
            buffer[..count].fill(0);
            return Err(as_io_error(io_error(error)));
        }
        match self.snapshot() {
            Ok(after) if after == snapshot => {}
            result => {
                buffer[..count].fill(0);
                return Err(as_io_error(
                    result.err().unwrap_or(NativeError::VersionConflict),
                ));
            }
        }
        self.position += count as u64;
        Ok(count)
    }
}
impl Write for PrivateStagingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.file._parent.require_strict().map_err(as_io_error)?;
        if self
            .position
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.max_bytes)
        {
            return Err(as_io_error(NativeError::LimitExceeded));
        }
        let count = buffer.len().min(IO_CHUNK_BYTES);
        if count == 0 {
            return Ok(0);
        }
        self.file
            .file
            .seek(SeekFrom::Start(self.position))
            .map_err(|error| as_io_error(io_error(error)))?;
        let count = self
            .file
            .file
            .write(&buffer[..count])
            .map_err(|error| as_io_error(io_error(error)))?;
        self.position += count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sync().map_err(as_io_error)
    }
}
impl Seek for PrivateStagingFile {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let base_and_offset = match from {
            SeekFrom::Start(position) => (position, 0),
            SeekFrom::Current(offset) => (self.position, offset),
            SeekFrom::End(offset) => (self.snapshot().map_err(as_io_error)?.length, offset),
        };
        let position = bounded_position(base_and_offset.0, base_and_offset.1, self.max_bytes)
            .map_err(as_io_error)?;
        self.position = position;
        Ok(position)
    }
}
fn bounded_position(base: u64, offset: i64, maximum: u64) -> Result<u64, NativeError> {
    let position = if offset >= 0 {
        base.checked_add(offset as u64)
    } else {
        base.checked_sub(offset.unsigned_abs())
    };
    position
        .filter(|position| *position <= maximum)
        .ok_or(NativeError::LimitExceeded)
}
fn as_io_error(error: NativeError) -> io::Error {
    let kind = match error {
        NativeError::LimitExceeded | NativeError::InvalidName => io::ErrorKind::InvalidInput,
        NativeError::AccessDenied => io::ErrorKind::PermissionDenied,
        NativeError::NotFound => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn positions_are_bounded_including_signed_minimum_and_overflow() {
        assert_eq!(bounded_position(10, -10, 100), Ok(0));
        assert_eq!(bounded_position(10, 90, 100), Ok(100));
        for (base, offset) in [(0, -1), (10, i64::MIN), (100, 1), (u64::MAX, 1)] {
            assert_eq!(
                bounded_position(base, offset, 100),
                Err(NativeError::LimitExceeded)
            );
        }
    }
}
