use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::IdentityCrypto;
use crate::encoding::hex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtomicFileErrorKind {
    InvalidPath,
    TargetExists,
    TooLarge,
    IoFailure,
    RandomUnavailable,
    RollbackFailed,
}

#[derive(Clone, Copy)]
pub(crate) enum AtomicFileFailureStage {
    RandomIdentifier,
    TemporaryOpen,
    WriteAndSync,
    CommitLink,
    RemoveCommittedTemporary,
    RemoveRollbackTarget,
    CleanupTemporary,
}

pub(crate) fn failure_diagnostic(
    stage: AtomicFileFailureStage,
    kind: AtomicFileErrorKind,
    os_code: Option<i32>,
) -> String {
    let stage = match stage {
        AtomicFileFailureStage::RandomIdentifier => "random_identifier",
        AtomicFileFailureStage::TemporaryOpen => "temporary_open",
        AtomicFileFailureStage::WriteAndSync => "write_and_sync",
        AtomicFileFailureStage::CommitLink => "commit_link",
        AtomicFileFailureStage::RemoveCommittedTemporary => "remove_committed_temporary",
        AtomicFileFailureStage::RemoveRollbackTarget => "remove_rollback_target",
        AtomicFileFailureStage::CleanupTemporary => "cleanup_temporary",
    };
    let os_code = os_code.map_or_else(|| "none".to_owned(), |code| code.to_string());
    format!("YICHEN-IDENTITY-FILE-FAILED stage={stage} kind={kind:?} os_code={os_code}")
}

fn report_failure(stage: AtomicFileFailureStage, kind: AtomicFileErrorKind, os_code: Option<i32>) {
    eprintln!("{}", failure_diagnostic(stage, kind, os_code));
}

pub(crate) fn validate_new_target(
    target: &Path,
    expected_extension: &str,
) -> Result<(), AtomicFileErrorKind> {
    if !target.is_absolute()
        || target
            .extension()
            .and_then(|extension| extension.to_str())
            .is_none_or(|extension| !extension.eq_ignore_ascii_case(expected_extension))
        || target.file_name().is_none()
        || target.parent().is_none_or(|parent| !parent.is_dir())
    {
        return Err(AtomicFileErrorKind::InvalidPath);
    }
    if target.exists() {
        return Err(AtomicFileErrorKind::TargetExists);
    }
    Ok(())
}

pub(crate) fn write_new_atomically(
    target: &Path,
    expected_extension: &str,
    max_bytes: u64,
    bytes: &[u8],
    crypto: &IdentityCrypto,
) -> Result<(), AtomicFileErrorKind> {
    stage_new_file(target, expected_extension, max_bytes, bytes, crypto)?.commit()
}

pub(crate) struct StagedNewFile {
    temporary_path: PathBuf,
    target: PathBuf,
    committed: bool,
}

impl StagedNewFile {
    pub(crate) fn commit(mut self) -> Result<(), AtomicFileErrorKind> {
        if let Err(commit_error) = self.try_commit() {
            return match self.abort() {
                Ok(()) => Err(commit_error),
                Err(error) => Err(error),
            };
        }
        Ok(())
    }

    pub(crate) fn try_commit(&mut self) -> Result<(), AtomicFileErrorKind> {
        commit_new_file_no_replace(&self.temporary_path, &self.target)?;
        self.committed = true;
        Ok(())
    }

    pub(crate) fn preserve_for_retirement(mut self) {
        // A live protected secret still needs this public ownership reference.
        // Suppress temporary cleanup without claiming that publication succeeded.
        self.committed = true;
    }

    pub(crate) fn abort(mut self) -> Result<(), AtomicFileErrorKind> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<(), AtomicFileErrorKind> {
        match fs::remove_file(&self.temporary_path) {
            Ok(()) => self.committed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.committed = true,
            Err(error) => {
                report_failure(AtomicFileFailureStage::CleanupTemporary,
                    AtomicFileErrorKind::RollbackFailed, error.raw_os_error());
                return Err(AtomicFileErrorKind::RollbackFailed);
            }
        }
        Ok(())
    }
}

pub(crate) fn commit_new_file_no_replace(
    temporary_path: &Path,
    target: &Path,
) -> Result<(), AtomicFileErrorKind> {
    if let Err(error) = fs::hard_link(temporary_path, target) {
        let kind = if target.exists() {
            AtomicFileErrorKind::TargetExists
        } else {
            AtomicFileErrorKind::IoFailure
        };
        report_failure(AtomicFileFailureStage::CommitLink, kind, error.raw_os_error());
        return Err(kind);
    }
    if let Err(error) = fs::remove_file(temporary_path) {
        report_failure(AtomicFileFailureStage::RemoveCommittedTemporary,
            AtomicFileErrorKind::RollbackFailed, error.raw_os_error());
        fs::remove_file(target).map_err(|error| {
            report_failure(AtomicFileFailureStage::RemoveRollbackTarget,
                AtomicFileErrorKind::RollbackFailed, error.raw_os_error());
            AtomicFileErrorKind::RollbackFailed
        })?;
        return Err(AtomicFileErrorKind::RollbackFailed);
    }
    Ok(())
}

impl Drop for StagedNewFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.temporary_path);
        }
    }
}

pub(crate) fn stage_new_file(
    target: &Path,
    expected_extension: &str,
    max_bytes: u64,
    bytes: &[u8],
    crypto: &IdentityCrypto,
) -> Result<StagedNewFile, AtomicFileErrorKind> {
    validate_new_target(target, expected_extension)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(AtomicFileErrorKind::TooLarge);
    }
    let random = crypto
        .random_identifier::<16>()
        .map_err(|_| {
            report_failure(AtomicFileFailureStage::RandomIdentifier,
                AtomicFileErrorKind::RandomUnavailable, None);
            AtomicFileErrorKind::RandomUnavailable
        })?;
    let mut temporary_name = OsString::from(".");
    temporary_name.push(target.file_name().ok_or(AtomicFileErrorKind::InvalidPath)?);
    temporary_name.push(".");
    temporary_name.push(hex(&random));
    temporary_name.push(".tmp");
    let temporary_path = target
        .parent()
        .ok_or(AtomicFileErrorKind::InvalidPath)?
        .join(temporary_name);
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary_path)
    {
        Ok(file) => file,
        Err(error) => {
            report_failure(AtomicFileFailureStage::TemporaryOpen,
                AtomicFileErrorKind::IoFailure, error.raw_os_error());
            return Err(AtomicFileErrorKind::IoFailure);
        }
    };
    if let Err(error) = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
    {
        report_failure(AtomicFileFailureStage::WriteAndSync,
            AtomicFileErrorKind::IoFailure, error.raw_os_error());
        drop(file);
        return match fs::remove_file(&temporary_path) {
            Ok(()) => Err(AtomicFileErrorKind::IoFailure),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(AtomicFileErrorKind::IoFailure)
            }
            Err(error) => {
                report_failure(AtomicFileFailureStage::CleanupTemporary,
                    AtomicFileErrorKind::RollbackFailed, error.raw_os_error());
                Err(AtomicFileErrorKind::RollbackFailed)
            }
        };
    }
    Ok(StagedNewFile {
        temporary_path,
        target: target.to_path_buf(),
        committed: false,
    })
}
