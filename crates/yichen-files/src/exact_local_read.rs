//! Read-only evidence for a host-selected local file, not a directory grant.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{FileError, FileErrorKind};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactLocalFileRead {
    path: PathBuf,
    volume: u64,
    file_id: [u8; 16],
    length: u64,
    creation_time: i64,
    last_write_time: i64,
    change_time: i64,
    attributes: u32,
}

impl ExactLocalFileRead {
    /// The caller verifies native selection scope before recording this proof.
    pub fn capture_selected(path: &Path) -> Result<Self, FileError> {
        #[cfg(windows)]
        {
            let (_, snapshot) = open(path)?;
            return Self::seal(path, snapshot);
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err(unavailable())
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    pub fn verify(&self) -> Result<(), FileError> {
        #[cfg(windows)]
        {
            let _ = self.open_verified()?;
            return Ok(());
        }
        #[cfg(not(windows))]
        Err(unavailable())
    }

    /// Hold the verified regular file open while dispatching a path-based OS action.
    pub fn with_verified_path<T>(&self, action: impl FnOnce(&Path) -> T) -> Result<T, FileError> {
        #[cfg(windows)]
        {
            let (_file, _) = self.open_verified()?;
            Ok(action(&self.path))
        }
        #[cfg(not(windows))]
        {
            let _ = action;
            Err(unavailable())
        }
    }

    /// No path-based fallback: both identity checks and the data read use the
    /// same native handle, opened through the strict no-reparse chain.
    pub fn read_range(&self, offset: u64, length: u32) -> Result<Vec<u8>, FileError> {
        #[cfg(windows)]
        {
            let (mut file, snapshot) = self.open_verified()?;
            return file
                .read_range(snapshot, offset, length)
                .map_err(|_| unavailable());
        }
        #[cfg(not(windows))]
        {
            let _ = (offset, length);
            Err(unavailable())
        }
    }

    #[cfg(windows)]
    fn open_verified(
        &self,
    ) -> Result<
        (
            yichen_file_native::NativeFile,
            yichen_file_native::ObjectSnapshot,
        ),
        FileError,
    > {
        let (file, snapshot) = open(&self.path)?;
        if Self::seal(&self.path, snapshot)? != *self {
            return Err(unavailable());
        }
        Ok((file, snapshot))
    }

    #[cfg(windows)]
    fn seal(path: &Path, snapshot: yichen_file_native::ObjectSnapshot) -> Result<Self, FileError> {
        let (volume, file_id) = snapshot.identity.id128_parts().ok_or_else(unavailable)?;
        Ok(Self {
            path: path.to_path_buf(),
            volume,
            file_id,
            length: snapshot.length,
            creation_time: snapshot.creation_time,
            last_write_time: snapshot.last_write_time,
            change_time: snapshot.change_time,
            attributes: snapshot.attributes,
        })
    }
}

fn unavailable() -> FileError {
    FileError::new(FileErrorKind::AccessDenied)
}

#[cfg(windows)]
fn open(
    path: &Path,
) -> Result<
    (
        yichen_file_native::NativeFile,
        yichen_file_native::ObjectSnapshot,
    ),
    FileError,
> {
    use std::path::{Component, Prefix};
    use yichen_file_native::NativeDirectory;

    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
        || path.to_str().is_none()
    {
        return Err(unavailable());
    }
    let parent = NativeDirectory::open_trusted(path.parent().ok_or_else(unavailable)?)
        .map_err(|_| unavailable())?;
    let file = parent
        .open_file(path.file_name().ok_or_else(unavailable)?, false)
        .map_err(|_| unavailable())?;
    let snapshot = file.snapshot().map_err(|_| unavailable())?;
    Ok((file, snapshot))
}
