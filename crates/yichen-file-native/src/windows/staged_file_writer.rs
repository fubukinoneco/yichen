use std::{io::Write, os::windows::io::IntoRawHandle};

use super::{CloseHandle, NativeDirectory, NativeFile, NativePrivateDirectory, io_error};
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
        })
    }
    /// Append one bounded chunk without a durability barrier. Any error
    /// invalidates the writer so a partially written chunk cannot be retried.
    pub fn write_chunk(&mut self, bytes: &[u8]) -> Result<(), NativeError> {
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

    fn finish_with_sync(self, durable: bool) -> Result<(), NativeError> {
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
        let NativeFile { file, _parent, .. } = self.file;
        // SAFETY: ownership transfers once from File. The parent is still held.
        if unsafe { CloseHandle(file.into_raw_handle()) } == 0 {
            return Err(io_error(std::io::Error::last_os_error()));
        }
        Ok(())
    }
}
