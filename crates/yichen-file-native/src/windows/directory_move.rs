use super::*;

impl NativeDirectory {
    /// Same-volume, no-replace publication of one proved NTFS member. The
    /// DELETE handle requests write-through for the rename metadata effect.
    pub fn move_child_write_through(&self, name: &OsStr, expected: ObjectSnapshot,
        parent: &NativeDirectory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        self.require_strict()?;
        parent.require_strict()?;
        validate_new_name(new_name)?;
        let evidence = self.continuity_evidence()?;
        if evidence.profile.scheme != WindowsIdentityScheme::WindowsFileId128
            || !matches!(evidence.profile.provider, WindowsSourceProvider::LocalKernelVolume)
            || !matches!(&evidence.profile.volume, WindowsApiEvidence::Available(volume)
                if volume.filesystem_name.to_string_lossy().eq_ignore_ascii_case("NTFS"))
            || self.0.provider != parent.0.provider || expected.creation_time <= 0 {
            return Err(NativeError::UnsupportedIdentityProfile);
        }
        let source_parent = self.snapshot()?;
        let destination = parent.snapshot()?;
        if source_parent.identity.volume() != expected.identity.volume()
            || destination.identity.volume() != expected.identity.volume()
            || destination.identity.scheme() != expected.identity.scheme() {
            return Err(NativeError::Unavailable);
        }
        let access = FILE_READ_ATTRIBUTES | SYNCHRONIZE | READ_CONTROL | DELETE;
        let access = access | if expected.directory { FILE_LIST_DIRECTORY | FILE_TRAVERSE } else { FILE_READ_DATA };
        let sharing = if expected.directory { FILE_SHARE_READ | FILE_SHARE_WRITE } else { FILE_SHARE_READ };
        let raw = existing_name(name)?;
        let file = nt_open_with_access_options(Some(self.handle()?), &raw, FILE_OPEN, expected.directory,
            access, sharing, null_mut(), FILE_WRITE_THROUGH)?;
        let before = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)?;
        if before != expected { return Err(NativeError::VersionConflict); }
        rename_file_handle(&file, parent, new_name)?;
        let after = snapshot_with_provider(&file, self.0.scheme, &self.0.provider).map_err(|_| NativeError::EffectUncertain)?;
        if after.identity != before.identity || after.directory != before.directory || after.creation_time != before.creation_time {
            return Err(NativeError::EffectUncertain);
        }
        Ok(after)
    }

    /// Move one proved directory through its original DELETE handle. Contents
    /// are not enumerated; this is a same-volume owner metadata operation.
    pub fn move_child_directory(
        &self,
        name: &OsStr,
        expected: ObjectSnapshot,
        parent: &NativeDirectory,
        new_name: &str,
    ) -> Result<ObjectSnapshot, NativeError> {
        self.require_strict()?;
        parent.require_strict()?;
        validate_new_name(new_name)?;
        if !expected.directory || expected.creation_time <= 0 {
            return Err(NativeError::UnsafeObject);
        }
        let source_parent = self.snapshot()?;
        let destination_parent = parent.snapshot()?;
        if self.0.provider != parent.0.provider
            || expected.identity.scheme() != source_parent.identity.scheme()
            || expected.identity.volume() != source_parent.identity.volume()
            || expected.identity.scheme() != destination_parent.identity.scheme()
            || expected.identity.volume() != destination_parent.identity.volume()
        {
            return Err(NativeError::Unavailable);
        }
        let raw = existing_name(name)?;
        let file = nt_open_provider_bound(&self.0.provider, self.0.scheme, Some(self.handle()?), &raw,
            FILE_OPEN, true, true, false, null_mut())?;
        let before = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)?;
        if before != expected {
            return Err(NativeError::VersionConflict);
        }
        rename_file_handle(&file, parent, new_name)?;
        let after = snapshot_with_provider(&file, self.0.scheme, &self.0.provider)
            .map_err(|_| NativeError::EffectUncertain)?;
        if !after.directory || after.identity != before.identity
            || after.creation_time != before.creation_time
        {
            return Err(NativeError::EffectUncertain);
        }
        Ok(after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (PathBuf, NativeDirectory) {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let base = workspace.join(".validation/directory-move-20261009");
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("native-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&path).unwrap();
        assert_eq!(path.parent(), Some(base.as_path()));
        let native = NativeDirectory::open_trusted(&path).unwrap();
        (path, native)
    }

    #[test]
    fn cross_parent_directory_move_preserves_the_entity_and_nonempty_contents() {
        let (path, root) = fixture();
        let source = root.create_directory("source").unwrap();
        let nested = source.create_directory("nested").unwrap();
        let mut file = nested.create_file("body.bin").unwrap();
        file.write_range(0, b"abcdefgh").unwrap();
        drop(file);
        drop(nested);
        let before = source.snapshot().unwrap();
        drop(source);
        let destination = root.create_directory("destination").unwrap();
        let after = root.move_child_directory(OsStr::new("source"), before, &destination, "moved").unwrap();
        assert_eq!(after.identity, before.identity);
        assert_eq!(after.creation_time, before.creation_time);
        assert!(!path.join("source").exists());
        assert_eq!(std::fs::read(path.join("destination/moved/nested/body.bin")).unwrap(), b"abcdefgh");
    }

    #[test]
    fn cross_parent_directory_move_refuses_changed_entity_collision_and_live_descendant() {
        let (path, root) = fixture();
        let source = root.create_directory("source").unwrap();
        let nested = source.create_directory("nested").unwrap();
        let before = source.snapshot().unwrap();
        drop(source);
        let destination = root.create_directory("destination").unwrap();
        let held = root.move_child_directory(OsStr::new("source"), before, &destination, "held");
        assert_eq!(held, Err(NativeError::Conflict));
        drop(nested);
        let mut changed = before;
        changed.creation_time += 1;
        assert_eq!(root.move_child_directory(OsStr::new("source"), changed, &destination, "wrong"),
            Err(NativeError::VersionConflict));
        drop(destination.create_directory("collision").unwrap());
        assert_eq!(root.move_child_directory(OsStr::new("source"), before, &destination, "collision"),
            Err(NativeError::Conflict));
        assert!(path.join("source/nested").is_dir());
        assert!(path.join("destination/collision").is_dir());
        assert!(!path.join("destination/wrong").exists());
        assert!(!path.join("destination/held").exists());
    }
}
