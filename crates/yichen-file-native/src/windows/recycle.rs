use super::*;

impl NativePrivateDirectory {
    pub fn restore_file(&self, recycle_name: &OsStr, expected: ObjectSnapshot,
        parent: &NativeDirectory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        self.0.require_strict()?;
        parent.require_strict()?;
        self.control_security()?;
        if expected.directory || expected.creation_time <= 0 { return Err(NativeError::UnsafeObject); }
        let file = self.0.open_file(recycle_name, true)?;
        if file.snapshot()? != expected { return Err(NativeError::VersionConflict); }
        file.rename_to(parent, new_name)
    }

    pub fn receive_directory(&self, source_parent: &NativeDirectory, name: &OsStr,
        expected: ObjectSnapshot, recycle_name: &str) -> Result<ObjectSnapshot, NativeError> {
        self.0.require_strict()?;
        source_parent.require_strict()?;
        self.control_security()?;
        source_parent.move_child_directory(name, expected, &self.0, recycle_name)
    }

    /// Restore the proved recycled directory itself, never a replacement at its
    /// old public name. The original descriptor stays on the existing entity.
    pub fn restore_directory(&self, recycle_name: &OsStr, expected: ObjectSnapshot,
        parent: &NativeDirectory, new_name: &str) -> Result<ObjectSnapshot, NativeError> {
        self.0.require_strict()?;
        parent.require_strict()?;
        self.control_security()?;
        self.0.move_child_directory(recycle_name, expected, parent, new_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_file_restore_and_purge_keep_original_entity_and_refuse_collision_and_readonly() {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let base = workspace.join(".validation/file-recycle-native-20261011");
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("native-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        assert_eq!(path.parent(), Some(base.as_path())); std::fs::create_dir(&path).unwrap();
        let root = NativeDirectory::open_trusted(&path).unwrap();
        let private = root.create_private_directory(".yichen-private-file-recycle-test").unwrap();
        let mut file = root.create_file("source.bin").unwrap(); file.write_range(0, b"owned-file-body").unwrap();
        let original = file.snapshot().unwrap();
        let recycled = private.receive(&file, "receipt-file").unwrap(); drop(file);
        assert_eq!(recycled.identity, original.identity); assert_eq!(recycled.creation_time, original.creation_time);
        let mut collision = root.create_file("source.bin").unwrap(); collision.write_range(0, b"unrelated-target").unwrap(); drop(collision);
        assert_eq!(private.restore_file(OsStr::new("receipt-file"), recycled, &root, "source.bin"), Err(NativeError::Conflict));
        assert_eq!(std::fs::read(path.join("source.bin")).unwrap(), b"unrelated-target");
        let mut wrong = recycled; wrong.creation_time += 1;
        assert_eq!(private.restore_file(OsStr::new("receipt-file"), wrong, &root, "wrong.bin"), Err(NativeError::VersionConflict));
        let restored = private.restore_file(OsStr::new("receipt-file"), recycled, &root, "returned.bin").unwrap();
        assert_eq!(restored.identity, original.identity); assert_eq!(restored.creation_time, original.creation_time);
        assert_eq!(std::fs::read(path.join("returned.bin")).unwrap(), b"owned-file-body");
        let file = root.open_file(OsStr::new("returned.bin"), true).unwrap();
        let recycled = private.receive(&file, "receipt-purge").unwrap(); drop(file);
        assert_eq!(private.purge_recycle_entry(OsStr::new("receipt-purge"), recycled, &[]),
            Ok(NativePurgeRemoval::Removed { remaining_root: None }));
        assert!(!path.join(".yichen-private-file-recycle-test/receipt-purge").exists());
        let file = root.create_file("readonly.bin").unwrap();
        let recycled = private.receive(&file, "receipt-readonly").unwrap(); drop(file);
        let readonly = path.join(".yichen-private-file-recycle-test/receipt-readonly");
        let mut attributes = std::fs::metadata(&readonly).unwrap().permissions(); attributes.set_readonly(true);
        std::fs::set_permissions(&readonly, attributes).unwrap();
        let selected = private.recycle_purge_snapshot(OsStr::new("receipt-readonly"), recycled).unwrap();
        assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-readonly"), selected, &[]),
            Ok(NativePurgeRemoval::Refused { reason: NativePurgeRefusal::ReadOnly, .. })));
        assert!(std::fs::metadata(readonly).unwrap().permissions().readonly());
    }

    #[test]
    fn directory_recycle_and_restore_keep_nonempty_entity_and_refuse_replacement() {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
        let base = workspace.join(".validation/directory-recycle-20261009");
        std::fs::create_dir_all(&base).unwrap();
        let path = base.join(format!("native-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&path).unwrap();
        assert_eq!(path.parent(), Some(base.as_path()));
        let root = NativeDirectory::open_trusted(&path).unwrap();
        let source = root.create_directory("source").unwrap();
        let nested = source.create_directory("nested").unwrap();
        let mut file = nested.create_file("body.bin").unwrap();
        file.write_range(0, b"original-body").unwrap();
        drop(file); drop(nested);
        let expected = source.snapshot().unwrap(); drop(source);
        let private = root.create_private_directory(".yichen-private-recycle-test").unwrap();
        let recycled = private.receive_directory(&root, OsStr::new("source"), expected, "receipt-1").unwrap();
        assert_eq!(recycled.identity, expected.identity); assert_eq!(recycled.creation_time, expected.creation_time);
        assert!(!path.join("source").exists());
        let destination = root.create_directory("destination").unwrap();
        drop(destination.create_directory("collision").unwrap());
        assert_eq!(private.restore_directory(OsStr::new("receipt-1"), recycled, &destination, "collision"), Err(NativeError::Conflict));
        let mut wrong = recycled; wrong.creation_time += 1;
        assert_eq!(private.restore_directory(OsStr::new("receipt-1"), wrong, &destination, "wrong"), Err(NativeError::VersionConflict));
        let restored = private.restore_directory(OsStr::new("receipt-1"), recycled, &destination, "restored").unwrap();
        assert_eq!(restored.identity, expected.identity); assert_eq!(restored.creation_time, expected.creation_time);
        assert_eq!(std::fs::read(path.join("destination/restored/nested/body.bin")).unwrap(), b"original-body");
        assert!(!path.join(".yichen-private-recycle-test/receipt-1").exists());
    }
}
