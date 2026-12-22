use std::{io::Write, os::windows::io::IntoRawHandle};

use super::{CloseHandle, FILE_DISPOSITION_INFO, FileDispositionInfo, NativeDirectory, NativeFile,
    NativePrivateDirectory, SetFileInformationByHandle, io_error};
use crate::{NativeError, ObjectSnapshot};

const MAX_CHUNK_BYTES: usize = 1_048_576;

/// Sequential, OS-buffered writes to a new candidate file. The caller must
/// keep the candidate unpublished until finish succeeds. Dropping the writer
/// can leave an incomplete file; it does not publish, delete, or sync it.
pub struct NativeStagedFileWriter {
    file: NativeFile,
    original: ObjectSnapshot,
    expected_bytes: u64,
    written: Option<u64>,
    adjacent_ready: Option<ObjectSnapshot>,
}

impl NativeDirectory {
    /// Use the same create-new, handle-relative open and inherited security as
    /// create_file. Never grants buffered writes to an existing file.
    pub fn create_staged_file_writer(
        &self,
        name: &str,
        expected_bytes: u64,
    ) -> Result<NativeStagedFileWriter, NativeError> {
        if expected_bytes > i64::MAX as u64 {
            return Err(NativeError::LimitExceeded);
        }
        let (file, original) = self.create_file_with_snapshot(name)?;
        NativeStagedFileWriter::new(file, original, expected_bytes)
    }
}

impl NativePrivateDirectory {
    pub fn create_private_directory(&self, name: &str) -> Result<Self, NativeError> {
        self.control_security()?;
        self.0.create_private_directory(name)
    }

    /// Create a new work file with the same explicit ACL as other private staging.
    pub fn create_staged_file_writer(
        &self,
        name: &str,
        expected_bytes: u64,
    ) -> Result<NativeStagedFileWriter, NativeError> {
        if expected_bytes > i64::MAX as u64 {
            return Err(NativeError::LimitExceeded);
        }
        let file = self.create_staging(name)?;
        let original = file.snapshot()?;
        NativeStagedFileWriter::new(file, original, expected_bytes)
    }
}

impl NativeStagedFileWriter {
    fn new(file: NativeFile, original: ObjectSnapshot, expected_bytes: u64) -> Result<Self, NativeError> {
        if original.length != 0 {
            return Err(NativeError::EffectUncertain);
        }
        Ok(NativeStagedFileWriter {
            file,
            original,
            expected_bytes,
            written: Some(0),
            adjacent_ready: None,
        })
    }
    /// Append one bounded chunk without a durability barrier. Any error
    /// invalidates the writer so a partially written chunk cannot be retried.
    pub fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError> {
        self.adjacent_ready = None;
        let written = self.written.take().ok_or(NativeError::EffectUncertain)?;
        self.file._parent.require_strict()?;
        let next = written
            .checked_add(bytes.len() as u64)
            .filter(|end| bytes.len() <= MAX_CHUNK_BYTES && *end <= self.expected_bytes)
            .ok_or(NativeError::LimitExceeded)?;
        self.file.file.write_all(bytes).map_err(io_error)?;
        self.written = Some(next);
        Ok(())
    }

    /// Require the exact length and one durable sync on the original handle.
    /// A successful close is part of completion; no path is reopened.
    pub fn finish(self) -> Result<(), NativeError> {
        self.finish_with_sync(true)
    }

    /// Check exact length/identity and close, but leave durability to the OS.
    /// Only suitable for replaceable content with an independent recovery source.
    pub fn finish_buffered(self) -> Result<(), NativeError> {
        self.finish_with_sync(false)
    }

    fn verified_snapshot(&self, durable: bool) -> Result<ObjectSnapshot, NativeError> {
        if self.written.ok_or(NativeError::EffectUncertain)? != self.expected_bytes {
            return Err(NativeError::LimitExceeded);
        }
        if durable { self.file.sync()?; }
        let actual = self.file.snapshot()?;
        if actual.directory
            || actual.identity != self.original.identity
            || actual.creation_time != self.original.creation_time
            || actual.length != self.expected_bytes
        {
            return Err(NativeError::VersionConflict);
        }
        Ok(actual)
    }

    /// Prepare an ordinary stage without releasing its file or parent handle.
    pub fn sync_for_adjacent_publication(&mut self) -> Result<(), NativeError> {
        self.require_adjacent_stage()?;
        self.adjacent_ready = None;
        self.adjacent_ready = Some(self.verified_snapshot(true)?);
        Ok(())
    }

    /// Publish under a vacant name in the same parent; keep the result live
    /// so the caller can register the published entity.
    pub fn publish_adjacent(self, name: &str) -> Result<NativeFile, NativeError> {
        self.require_adjacent_stage()?;
        if self.adjacent_ready.is_none() || self.file.snapshot().ok() != self.adjacent_ready {
            let _ = self.discard_adjacent();
            return Err(NativeError::VersionConflict);
        }
        match self.file.rename_to(&self.file._parent, name) {
            Ok(_) => Ok(self.file),
            Err(error @ (NativeError::Conflict | NativeError::InvalidName)) => {
                let _ = self.discard_adjacent();
                Err(error)
            }
            Err(_) => Err(NativeError::EffectUncertain),
        }
    }

    /// Dispose of only the exact, undispatched entity this writer created.
    pub fn discard_adjacent(self) -> Result<(), NativeError> {
        self.require_adjacent_stage()?;
        let current = self.file.snapshot()?;
        if current.identity != self.original.identity || current.creation_time != self.original.creation_time {
            return Err(NativeError::VersionConflict);
        }
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        use std::os::windows::io::AsRawHandle;
        // SAFETY: the original create-new DELETE handle and exact buffer stay live.
        let result = unsafe { SetFileInformationByHandle(self.file.file.as_raw_handle(), FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(), std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32) };
        if result == 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        Ok(())
    }

    fn require_adjacent_stage(&self) -> Result<(), NativeError> {
        if self.file.private_stage.is_some() {
            return Err(NativeError::AccessDenied);
        }
        self.file._parent.require_strict()
    }

    fn finish_with_sync(self, durable: bool) -> Result<(), NativeError> {
        self.verified_snapshot(durable)?;
        let NativeFile { file, _parent, .. } = self.file;
        // SAFETY: ownership transfers once from File. The parent is still held.
        if unsafe { CloseHandle(file.into_raw_handle()) } == 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}
