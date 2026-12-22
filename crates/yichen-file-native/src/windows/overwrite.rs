use super::*;
use sha2::{Digest, Sha256};

const CHUNK: u32 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwritePhase {
    BackupCopy, BackupSync, BackupVerify, Ready, Write, Eof, Sync, Verify,
    Applied, RestoreCopy, RestoreEof, RestoreSync, RestoreVerify, Restored,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteStep {
    BackupCopy, BackupSync, BackupVerify, Write, Eof, Sync, Verify,
    StartRestore, RestoreCopy, RestoreEof, RestoreSync, RestoreVerify,
}
#[derive(Debug, Clone, Copy)]
pub struct OverwriteInfo {
    pub phase: OverwritePhase,
    pub offset: u64,
    pub target: ObjectSnapshot,
    pub backup: Option<ObjectSnapshot>,
    pub write_started: bool,
}

/// An original entity's exclusive default-stream handle and its exact private
/// backup. No method reacquires a target by path and Drop never replays a write.
pub struct NativeOverwrite {
    target: NativeFile,
    original: ObjectSnapshot,
    expected_original: [u8; 32],
    stage: ObjectSnapshot,
    expected_new: [u8; 32],
    private: NativePrivateDirectory,
    backup: Option<NativeFile>,
    verified_backup: Option<ObjectSnapshot>,
    phase: OverwritePhase,
    offset: u64,
    digest: Sha256,
    write_started: bool,
    #[cfg(test)]
    fail_next_write: bool,
}

impl NativePrivateDirectory {
    /// An explicit local Save As may use the authenticated owner's private
    /// storage on another local NTFS volume. Unlike publication by rename, all
    /// three streams are held and only the target's default stream is written.
    pub fn begin_local_save_overwrite(
        &self,
        parent: &NativeDirectory,
        name: &OsStr,
        expected: ObjectSnapshot,
        expected_original: [u8; 32],
        stage: &NativeFile,
        expected_new: [u8; 32],
        backup_name: &str,
        max_bytes: u64,
    ) -> Result<NativeOverwrite, NativeError> {
        parent.require_local_save_volume()?;
        self.0.require_local_save_volume()?;
        if expected.attributes & FILE_ATTRIBUTE_READONLY != 0 {
            return Err(NativeError::AccessDenied);
        }
        let stage_name = stage.private_stage.as_deref().ok_or(NativeError::UnsafeObject)?;
        let snapshot = stage.snapshot()?;
        self.qualify_live_owned_staging(stage_name, stage, snapshot, max_bytes)?;
        self.begin_overwrite_checked(parent, name, expected, expected_original, snapshot,
            expected_new, backup_name, max_bytes, false)
    }

    /// Acquire only after the caller's original effect reaches its FIFO turn.
    /// Backup bytes have a separate durable reservation before this call.
    pub fn begin_overwrite(
        &self,
        parent: &NativeDirectory,
        name: &OsStr,
        expected: ObjectSnapshot,
        expected_original: [u8; 32],
        stage: ObjectSnapshot,
        expected_new: [u8; 32],
        backup_name: &str,
        max_backup_bytes: u64,
    ) -> Result<NativeOverwrite, NativeError> {
        self.begin_overwrite_checked(parent, name, expected, expected_original, stage,
            expected_new, backup_name, max_backup_bytes, true)
    }

    fn begin_overwrite_checked(
        &self,
        parent: &NativeDirectory,
        name: &OsStr,
        expected: ObjectSnapshot,
        expected_original: [u8; 32],
        stage: ObjectSnapshot,
        expected_new: [u8; 32],
        backup_name: &str,
        max_backup_bytes: u64,
        require_shared_volume: bool,
    ) -> Result<NativeOverwrite, NativeError> {
        self.0.require_strict()?;
        parent.require_strict()?;
        if expected.directory || stage.directory || expected.creation_time <= 0
            || expected.length > max_backup_bytes || max_backup_bytes > i64::MAX as u64
            || stage.length > i64::MAX as u64
        { return Err(NativeError::LimitExceeded); }
        // These profiles need additional preservation evidence, not a metadata
        // copy or privilege fallback. Ordinary ADS/EA/security stay on the entity.
        if expected.attributes & (FILE_ATTRIBUTE_ENCRYPTED | FILE_ATTRIBUTE_COMPRESSED
            | FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_OFFLINE) != 0
        { return Err(NativeError::Unavailable); }
        self.control_security()?;
        let private = self.snapshot()?;
        if self.0.0.provider != parent.0.provider
            || private.identity.scheme() != expected.identity.scheme()
            || (require_shared_volume && private.identity.volume() != expected.identity.volume())
            || parent.snapshot()?.identity.volume() != expected.identity.volume()
        { return Err(NativeError::Unavailable); }
        let file = nt_open_with_access(Some(parent.handle()?), &existing_name(name)?,
            FILE_OPEN, false, FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE
                | FILE_READ_DATA | FILE_WRITE_DATA, 0, null_mut())?;
        let target = NativeFile { file, _parent: parent.clone(), movable: false, private_stage: None,
            read_only: false };
        if target.snapshot()? != expected { return Err(NativeError::VersionConflict); }
        let backup = self.create_staging(backup_name).map_err(|_| NativeError::EffectUncertain)?;
        Ok(NativeOverwrite {
            target, original: expected, expected_original, stage, expected_new,
            private: NativePrivateDirectory(self.0.clone()), backup: Some(backup), verified_backup: None,
            phase: if expected.length == 0 { OverwritePhase::BackupSync } else { OverwritePhase::BackupCopy },
            offset: 0, digest: Sha256::new(), write_started: false,
            #[cfg(test)] fail_next_write: false,
        })
    }
}

impl NativeDirectory {
    /// This special write flow never falls back to a remote or unqualified
    /// provider, even when it can provide a file ID of the same width.
    pub fn require_local_save_volume(&self) -> Result<(), NativeError> {
        super::move_file_streams::require_local_ntfs(self)
    }

    /// Pre-consent snapshot only. Unlike an ordinary controlled read this
    /// does not reserve writes, deletes or renames of the unconfirmed file.
    pub fn open_local_save_observation(&self, name: &OsStr) -> Result<NativeFile, NativeError> {
        self.require_local_save_volume()?;
        let file = nt_open_with_access(Some(self.handle()?), &existing_name(name)?, FILE_OPEN,
            false, FILE_READ_ATTRIBUTES | READ_CONTROL | FILE_READ_DATA | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, null_mut())?;
        let file = NativeFile { file, _parent: self.clone(), movable: false, private_stage: None, read_only: true };
        if file.snapshot()?.directory { return Err(NativeError::UnsafeObject); }
        Ok(file)
    }

    /// The strict chain retains each opened directory, not its DOS spelling.
    pub fn has_held_ancestor(&self, identity: ObjectIdentity) -> Result<bool, NativeError> {
        let mut entry = Some(self);
        while let Some(directory) = entry {
            if directory.snapshot()?.identity == identity { return Ok(true); }
            entry = directory.0._parent.as_ref();
        }
        Ok(false)
    }
}

impl NativeOverwrite {
    pub fn info(&self) -> Result<OverwriteInfo, NativeError> {
        Ok(OverwriteInfo { phase: self.phase, offset: self.offset,
            target: self.exact_target()?, backup: self.backup.as_ref().map(NativeFile::snapshot).transpose()?,
            write_started: self.write_started })
    }

    fn exact_target(&self) -> Result<ObjectSnapshot, NativeError> {
        let current = self.target.snapshot()?;
        if current.identity != self.original.identity || current.creation_time != self.original.creation_time
            || current.directory || (current.attributes & !FILE_ATTRIBUTE_ARCHIVE)
                != (self.original.attributes & !FILE_ATTRIBUTE_ARCHIVE)
        { return Err(NativeError::VersionConflict); }
        Ok(current)
    }
    fn expect(&self, phase: OverwritePhase) -> Result<(), NativeError> {
        if self.phase != phase { return Err(NativeError::Conflict); }
        self.exact_target()?;
        self.private.control_security().map(|_| ())
    }
    fn backup(&mut self) -> Result<&mut NativeFile, NativeError> {
        self.backup.as_mut().ok_or(NativeError::Conflict)
    }
    fn count(&self, length: u64) -> Result<u32, NativeError> {
        Ok(u32::try_from(length.checked_sub(self.offset).ok_or(NativeError::Conflict)?.min(u64::from(CHUNK)))
            .map_err(|_| NativeError::LimitExceeded)?)
    }
    fn next(&mut self, phase: OverwritePhase) {
        self.phase = phase; self.offset = 0; self.digest = Sha256::new();
    }
    fn hash_matches(&self, expected: [u8; 32]) -> bool {
        <[u8; 32]>::from(self.digest.clone().finalize()) == expected
    }
    fn write_target(&mut self, offset: u64, bytes: &[u8]) -> Result<(), NativeError> {
        self.write_started = true;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_write) { return Err(NativeError::Unavailable); }
        self.target.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        self.target.file.write_all(bytes).map_err(io_error)?;
        self.exact_target()?;
        Ok(())
    }

    /// Each step copies/verifies at most one MiB, sets EOF, or performs one sync.
    /// This is a byte bound, not an ability to cancel a stalled Windows syscall.
    pub fn step(&mut self, step: OverwriteStep, stage: Option<&mut NativeFile>)
        -> Result<OverwriteInfo, NativeError> {
        self.target._parent.require_strict()?;
        self.private.0.require_strict()?;
        if let Some(stage) = stage.as_ref() {
            stage._parent.require_strict()?;
        }
        if let Some(backup) = &self.backup {
            backup._parent.require_strict()?;
        }
        let result = self.execute(step, stage);
        if result.is_err() && self.write_started && !matches!(self.phase,
            OverwritePhase::Applied | OverwritePhase::Restored | OverwritePhase::RestoreCopy
                | OverwritePhase::RestoreEof | OverwritePhase::RestoreSync | OverwritePhase::RestoreVerify) {
            self.next(OverwritePhase::RestoreCopy);
        }
        result?;
        self.info()
    }

    fn execute(&mut self, step: OverwriteStep, stage: Option<&mut NativeFile>) -> Result<(), NativeError> {
        use OverwritePhase as P;
        use OverwriteStep as S;
        match step {
            S::BackupCopy => {
                self.expect(P::BackupCopy)?;
                let count = self.count(self.original.length)?;
                let bytes = self.target.read_range(self.original, self.offset, count)?;
                let offset = self.offset;
                let backup = self.backup()?;
                backup.file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
                backup.file.write_all(&bytes).map_err(io_error)?;
                self.digest.update(&bytes); self.offset += u64::from(count);
                if self.offset == self.original.length {
                    if !self.hash_matches(self.expected_original) { return Err(NativeError::VersionConflict); }
                    self.next(P::BackupSync);
                }
            }
            S::BackupSync => {
                self.expect(P::BackupSync)?;
                self.backup()?.sync()?;
                let snapshot = self.backup()?.snapshot()?;
                if snapshot.length != self.original.length { return Err(NativeError::VersionConflict); }
                self.verified_backup = Some(snapshot); self.next(P::BackupVerify);
            }
            S::BackupVerify => {
                self.expect(P::BackupVerify)?;
                let expected = self.verified_backup.ok_or(NativeError::Conflict)?;
                let count = self.count(expected.length)?;
                let offset = self.offset;
                let bytes = self.backup()?.read_range(expected, offset, count)?;
                self.digest.update(&bytes); self.offset += u64::from(count);
                if self.offset == expected.length {
                    if !self.hash_matches(self.expected_original) || self.target.snapshot()? != self.original
                    { return Err(NativeError::VersionConflict); }
                    self.next(P::Ready);
                }
            }
            S::Write => {
                if self.phase == P::Ready { self.next(P::Write); }
                self.expect(P::Write)?;
                let count = self.count(self.stage.length)?;
                let bytes = stage.ok_or(NativeError::Conflict)?.read_range(self.stage, self.offset, count)?;
                self.write_target(self.offset, &bytes)?;
                self.offset += u64::from(count);
                if self.offset == self.stage.length { self.next(P::Eof); }
            }
            S::Eof => {
                self.expect(P::Eof)?; self.write_started = true;
                self.target.file.set_len(self.stage.length).map_err(io_error)?;
                self.exact_target()?; self.next(P::Sync);
            }
            S::Sync => {
                self.expect(P::Sync)?; self.target.sync()?; self.next(P::Verify);
            }
            S::Verify => {
                self.expect(P::Verify)?;
                let expected = self.exact_target()?;
                if expected.length != self.stage.length { return Err(NativeError::VersionConflict); }
                let count = self.count(expected.length)?;
                let bytes = self.target.read_range(expected, self.offset, count)?;
                self.digest.update(&bytes); self.offset += u64::from(count);
                if self.offset == expected.length {
                    if !self.hash_matches(self.expected_new) { return Err(NativeError::VersionConflict); }
                    self.next(P::Applied);
                }
            }
            S::StartRestore => {
                if !self.write_started || self.verified_backup.is_none()
                    || matches!(self.phase, P::Applied | P::Restored) { return Err(NativeError::Conflict); }
                self.exact_target()?; self.next(P::RestoreCopy);
            }
            S::RestoreCopy => {
                self.expect(P::RestoreCopy)?;
                let expected = self.verified_backup.ok_or(NativeError::Conflict)?;
                let count = self.count(expected.length)?;
                let offset = self.offset;
                let bytes = self.backup()?.read_range(expected, offset, count)?;
                self.write_target(offset, &bytes)?;
                self.offset += u64::from(count);
                if self.offset == expected.length { self.next(P::RestoreEof); }
            }
            S::RestoreEof => {
                self.expect(P::RestoreEof)?;
                self.target.file.set_len(self.original.length).map_err(io_error)?;
                self.exact_target()?; self.next(P::RestoreSync);
            }
            S::RestoreSync => {
                self.expect(P::RestoreSync)?; self.target.sync()?; self.next(P::RestoreVerify);
            }
            S::RestoreVerify => {
                self.expect(P::RestoreVerify)?;
                let expected = self.exact_target()?;
                if expected.length != self.original.length { return Err(NativeError::VersionConflict); }
                let count = self.count(expected.length)?;
                let bytes = self.target.read_range(expected, self.offset, count)?;
                self.digest.update(&bytes); self.offset += u64::from(count);
                if self.offset == expected.length {
                    if !self.hash_matches(self.expected_original) { return Err(NativeError::VersionConflict); }
                    self.next(P::Restored);
                }
            }
        }
        Ok(())
    }

    /// Internal cleanup only after a known durable terminal outcome. Unknown
    /// callers retain the backup; neither Drop nor a path lookup can remove it.
    pub fn retire_backup(&mut self) -> Result<(), NativeError> {
        self.private.0.require_strict()?;
        if self.write_started && !matches!(self.phase, OverwritePhase::Applied | OverwritePhase::Restored)
        { return Err(NativeError::Conflict); }
        self.private.control_security()?;
        let backup = self.backup()?;
        backup._parent.require_strict()?;
        backup._parent.verify_application_control(&backup.file)?;
        let actual = backup.snapshot()?;
        backup.qualify_private_stage(actual)?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: this owned CREATE_NEW private file retains DELETE and a strict
        // same-handle proof. No target path, security policy, or source is deleted.
        if unsafe { SetFileInformationByHandle(backup.file.as_raw_handle(), FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32) } == 0 {
            return Err(NativeError::EffectUncertain);
        }
        drop(self.backup.take());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
