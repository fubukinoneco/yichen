//! Client-local native handle port. The Windows server boundary is not extended.
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(crate) use yichen_file_native::NativeError;
#[cfg(windows)]
pub(crate) use yichen_file_native::validate_new_name;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn validate_new_name(name: &str) -> Result<(), NativeError> {
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || name.bytes().any(|byte| matches!(byte, 0 | b'/'))
    {
        return Err(NativeError::InvalidName);
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) use super::owner::{BulkPermit, NativeOwner};
#[cfg(windows)]
pub(crate) use super::windows::NativeFiles;
#[cfg(windows)]
pub(super) use super::windows::{OperationLease, WorkerRecord, entity};
#[cfg(windows)]
pub(crate) use yichen_file_native::ObjectSnapshot;
#[cfg(windows)]
pub(crate) use yichen_file_worker::FileWorkerConfig as NativeFileConfig;
#[cfg(windows)]
pub(crate) use yichen_file_worker::{
    RemoteDirectory, RemoteFile, RemoteOwnedStaging, RemotePrivateDirectory,
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use super::unix::{BulkPermit, NativeFileConfig, NativeOwner};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use super::unix::{
    NativeFiles, ObjectSnapshot, RemoteDirectory, RemoteFile, RemoteOwnedStaging,
    RemotePrivateDirectory,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use super::unix::{OperationLease, WorkerRecord, entity};

use super::recovery::Entity;
pub(super) use super::recovery::NativePathLocator;

pub(crate) fn open_selected_file(
    native: &NativeFiles,
    selected: &Path,
) -> Result<RemoteFile, NativeError> {
    #[cfg(windows)]
    {
        let parent = selected.parent().ok_or(NativeError::InvalidName)?;
        let name = selected.file_name().ok_or(NativeError::InvalidName)?;
        native
            .open_selected_directory(parent)?
            .open_file(name, false)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        native.open_selected_file(selected)
    }
}

pub(super) fn encode_path(path: &Path) -> Result<NativePathLocator, NativeError> {
    if !path.is_absolute() {
        return Err(NativeError::InvalidName);
    }
    #[cfg(windows)]
    let units = {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str().encode_wide().collect::<Vec<_>>()
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let units = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    validate_path(&units)?;
    Ok(units)
}

pub(super) fn validate_path(units: &NativePathLocator) -> Result<(), NativeError> {
    if units.len() > 32767 {
        return Err(NativeError::LimitExceeded);
    }
    if units.is_empty() || units.contains(&0) {
        return Err(NativeError::InvalidName);
    }
    Ok(())
}

pub(super) fn decode_path(units: &NativePathLocator) -> Result<PathBuf, NativeError> {
    validate_path(units)?;
    #[cfg(windows)]
    let path = {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        PathBuf::from(OsString::from_wide(units))
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let path = {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        PathBuf::from(OsString::from_vec(units.clone()))
    };
    if !path.is_absolute() {
        return Err(NativeError::InvalidName);
    }
    Ok(path)
}

pub(super) fn open_private(
    parent: &RemoteDirectory,
    name: &OsStr,
    expected: &Entity,
    cold: bool,
) -> Result<RemotePrivateDirectory, NativeError> {
    #[cfg(windows)]
    {
        let _ = cold;
        let directory = parent.open_private_directory(
            name,
            yichen_file_native::ObjectIdentity::WindowsFileId128 {
                volume: expected.volume,
                file_id: expected.id,
            },
        )?;
        if entity(directory.snapshot()?)? != *expected {
            return Err(NativeError::VersionConflict);
        }
        Ok(directory)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if cold {
            expected.require_cold_reopen()?;
        }
        parent.open_private_directory(name, *expected)
    }
}

pub(super) fn require_cold_entity(expected: &Entity) -> Result<(), NativeError> {
    #[cfg(windows)]
    {
        let _ = expected;
        Ok(())
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        expected.require_cold_reopen()
    }
}

pub(super) fn open_owned(
    parent: &RemotePrivateDirectory,
    name: &OsStr,
    expected: &Entity,
    max_bytes: u64,
) -> Result<RemoteOwnedStaging, NativeError> {
    #[cfg(windows)]
    {
        parent.open_owned_staging(
            name,
            yichen_file_native::ObjectIdentity::WindowsFileId128 {
                volume: expected.volume,
                file_id: expected.id,
            },
            expected.birth,
            max_bytes,
        )
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        expected.require_cold_reopen()?;
        parent.open_owned_staging(name, *expected, max_bytes)
    }
}

/// The live private-stage capability is consumed, never closed and reopened
/// from a recovery locator. Only the finite OwnedStaging port can delete it.
pub(crate) fn consume_live_owned(
    parent: &RemotePrivateDirectory,
    name: &OsStr,
    file: RemoteFile,
    expected: ObjectSnapshot,
    max_bytes: u64,
) -> Result<RemoteOwnedStaging, NativeError> {
    parent.consume_live_owned_staging(name, file, expected, max_bytes)
}

pub(crate) fn entity_key(snapshot: ObjectSnapshot) -> Result<Vec<u8>, NativeError> {
    serde_json::to_vec(&entity(snapshot)?).map_err(|_| NativeError::Unavailable)
}

pub(crate) fn move_no_replace(source: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        yichen_webview_native::durable_move(source, target, false)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        super::unix::move_no_replace(source, target)
    }
}

/// Unix Save remains closed until the shared transaction retains its parent.
pub(crate) const fn local_save_ready() -> bool {
    cfg!(windows)
}
