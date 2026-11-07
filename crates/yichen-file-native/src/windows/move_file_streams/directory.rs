use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveDirectoryMetadata {
    pub source: ObjectSnapshot,
    pub last_access_time: i64,
    pub extended_attributes: Vec<MoveFileExtendedAttribute>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveDirectoryStageProof {
    pub snapshot: ObjectSnapshot,
    pub parent_dacl_sha256: [u8; 32],
}

impl MoveDirectoryMetadata {
    pub fn digest(&self) -> Result<[u8; 32], NativeError> {
        self.validate()?;
        let mut digest = Sha256::new();
        digest.update(b"yichen.move-directory-metadata.v1\0");
        let (volume, file_id) = self
            .source
            .identity
            .id128_parts()
            .ok_or(NativeError::UnsafeObject)?;
        digest.update(volume.to_le_bytes());
        digest.update(file_id);
        for value in [
            self.source.creation_time,
            self.source.last_write_time,
            self.source.change_time,
            self.last_access_time,
        ] {
            digest.update(value.to_le_bytes());
        }
        digest.update(self.source.attributes.to_le_bytes());
        for ea in &self.extended_attributes {
            digest.update([ea.flags, ea.name.len() as u8]);
            digest.update((ea.value.len() as u16).to_le_bytes());
            digest.update(&ea.name);
            digest.update(&ea.value);
        }
        Ok(digest.finalize().into())
    }

    pub fn validate(&self) -> Result<(), NativeError> {
        const ORDINARY: u32 = FILE_ATTRIBUTE_DIRECTORY
            | FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_SYSTEM
            | FILE_ATTRIBUTE_ARCHIVE
            | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED
            | FILE_ATTRIBUTE_TEMPORARY
            | FILE_ATTRIBUTE_EA;
        if !self.source.directory
            || self.source.identity.id128_parts().is_none()
            || self.source.creation_time <= 0
            || self.source.last_write_time <= 0
            || self.source.change_time <= 0
            || self.last_access_time <= 0
            || self.source.attributes & FILE_ATTRIBUTE_DIRECTORY == 0
            || self.source.attributes & !ORDINARY != 0
        {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        // Reuse the existing finite EA codec and validation, not a second format.
        let metadata = MoveFileMetadata {
            source: ObjectSnapshot {
                directory: false,
                attributes: FILE_ATTRIBUTE_NORMAL,
                length: 0,
                ..self.source
            },
            last_access_time: self.last_access_time,
            streams: vec![MoveFileStream {
                name_utf16: Vec::new(),
                offset: 0,
                length: 0,
            }],
            extended_attributes: self.extended_attributes.clone(),
            total_bytes: 0,
        };
        metadata.digest()?;
        Ok(())
    }

    pub fn same_source(&self, current: &Self, renamed: bool) -> bool {
        self.source.identity == current.source.identity
            && self.same_copy(current)
            && (renamed || self.source.change_time == current.source.change_time)
    }

    pub fn same_copy(&self, current: &Self) -> bool {
        self.source.directory == current.source.directory
            && self.source.creation_time == current.source.creation_time
            && self.source.last_write_time == current.source.last_write_time
            && self.source.attributes == current.source.attributes
            && self.extended_attributes == current.extended_attributes
    }
}

impl NativeDirectory {
    pub fn move_directory_metadata(&self) -> Result<MoveDirectoryMetadata, NativeError> {
        self.require_strict()?;
        require_local_ntfs(self)?;
        let source = self.snapshot()?;
        let file = metadata_handle(self, false)?;
        let basic = metadata::read_basic(&file)?;
        let streams = metadata::read_directory_streams(&file)?;
        if streams
            .iter()
            .any(|stream| !stream.name_utf16.is_empty() || stream.length != 0)
        {
            // Directory ADS are not copied by the regular-file byte port.
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        let mut eas = metadata::read_eas(&file)?;
        eas.sort_by(|left, right| left.name.cmp(&right.name));
        if self.snapshot()? != source {
            return Err(NativeError::VersionConflict);
        }
        let result = MoveDirectoryMetadata {
            source,
            last_access_time: basic.LastAccessTime,
            extended_attributes: eas,
        };
        result.validate()?;
        Ok(result)
    }

    pub fn apply_move_directory_metadata(
        &self,
        expected: ObjectSnapshot,
        metadata: &MoveDirectoryMetadata,
    ) -> Result<ObjectSnapshot, NativeError> {
        self.require_strict()?;
        require_local_ntfs(self)?;
        metadata.validate()?;
        if self.snapshot()? != expected {
            return Err(NativeError::VersionConflict);
        }
        let file = metadata_handle(self, true)?;
        if snapshot_with_scheme(&file, self.0.scheme)? != expected {
            return Err(NativeError::VersionConflict);
        }
        metadata::apply_eas(&file, &metadata.extended_attributes).map_err(|error| {
            #[cfg(test)]
            eprintln!("directory apply EA failed: {error:?}");
            let _ = error;
            NativeError::EffectUncertain
        })?;
        let basic = FILE_BASIC_INFO {
            CreationTime: metadata.source.creation_time,
            LastAccessTime: metadata.last_access_time,
            LastWriteTime: metadata.source.last_write_time,
            ChangeTime: 0,
            FileAttributes: metadata.source.attributes & !FILE_ATTRIBUTE_EA,
        };
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileBasicInfo,
                (&basic as *const FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            )
        } == 0
        {
            #[cfg(test)]
            eprintln!("directory apply basic failed: Win32={:#x}", unsafe {
                GetLastError()
            });
            return Err(NativeError::EffectUncertain);
        }
        let current = self.move_directory_metadata().map_err(|error| {
            #[cfg(test)]
            eprintln!("directory apply metadata readback failed: {error:?}");
            let _ = error;
            NativeError::EffectUncertain
        })?;
        if current.source.identity != expected.identity || !metadata.same_copy(&current) {
            #[cfg(test)]
            eprintln!(
                "directory apply readback mismatch: same_id={}, attributes={:#x}/{:#x}, creation={}/{}, write={}/{}, same_EA={}",
                current.source.identity == expected.identity,
                metadata.source.attributes,
                current.source.attributes,
                metadata.source.creation_time,
                current.source.creation_time,
                metadata.source.last_write_time,
                current.source.last_write_time,
                metadata.extended_attributes == current.extended_attributes
            );
            return Err(NativeError::EffectUncertain);
        }
        Ok(current.source)
    }
}

fn metadata_handle(directory: &NativeDirectory, write: bool) -> Result<File, NativeError> {
    let access = FILE_READ_ATTRIBUTES
        | FILE_READ_EA
        | READ_CONTROL
        | SYNCHRONIZE
        | if write {
            FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA
        } else {
            0
        };
    // The original directory is an NtCreateFile handle. An empty relative
    // name reopens that held entity without a DOS path or backup intent.
    nt_open_with_access(
        Some(directory.handle()?),
        &[],
        FILE_OPEN,
        true,
        access,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        null_mut(),
    )
}

impl NativePrivateDirectory {
    pub fn create_move_directory_stage(
        &self,
        name: &str,
        parent: &NativeDirectory,
    ) -> Result<(NativeDirectory, MoveDirectoryStageProof), NativeError> {
        require_local_ntfs(&self.0)?;
        require_local_ntfs(parent)?;
        let (directory, parent_dacl_sha256) =
            new_file_publication::create_move_directory(&self.0, parent, name)?;
        let snapshot = directory
            .snapshot()
            .map_err(|_| NativeError::EffectUncertain)?;
        Ok((
            directory,
            MoveDirectoryStageProof {
                snapshot,
                parent_dacl_sha256,
            },
        ))
    }

    pub fn open_move_directory(
        &self,
        name: &OsStr,
        expected: ObjectSnapshot,
    ) -> Result<NativeDirectory, NativeError> {
        self.0.require_strict()?;
        require_local_ntfs(&self.0)?;
        verify_private(self.0.strict_file()?)?;
        if !expected.directory || expected.creation_time <= 0 {
            return Err(NativeError::UnsafeObject);
        }
        let directory = self.0.open_directory(name)?;
        let actual = directory.snapshot()?;
        if actual.identity != expected.identity || actual.creation_time != expected.creation_time {
            return Err(NativeError::VersionConflict);
        }
        Ok(directory)
    }

    pub fn publish_move_directory_stage(
        &self,
        stage_name: &OsStr,
        expected: ObjectSnapshot,
        parent: &NativeDirectory,
        name: &str,
        parent_dacl_sha256: [u8; 32],
    ) -> Result<ObjectSnapshot, NativeError> {
        require_local_ntfs(&self.0)?;
        require_local_ntfs(parent)?;
        verify_private(self.0.strict_file()?)?;
        if new_file_publication::directory_parent_dacl(parent)? != parent_dacl_sha256 {
            return Err(NativeError::VersionConflict);
        }
        let actual = self.restore_directory(stage_name, expected, parent, name)?;
        if new_file_publication::directory_parent_dacl(parent)
            .map_err(|_| NativeError::EffectUncertain)?
            != parent_dacl_sha256
        {
            return Err(NativeError::EffectUncertain);
        }
        Ok(actual)
    }
}

#[cfg(test)]
mod tests;
