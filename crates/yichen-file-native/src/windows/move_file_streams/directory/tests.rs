use super::*;

fn metadata() -> MoveDirectoryMetadata {
    MoveDirectoryMetadata {
        source: ObjectSnapshot {
            identity: ObjectIdentity::WindowsFileId128 {
                volume: 7,
                file_id: [3; 16],
            },
            directory: true,
            length: 0,
            creation_time: 10,
            last_write_time: 11,
            change_time: 12,
            attributes: FILE_ATTRIBUTE_DIRECTORY,
        },
        last_access_time: 13,
        extended_attributes: vec![MoveFileExtendedAttribute {
            flags: 0,
            name: b"YICHEN.DIR".to_vec(),
            value: b"original".to_vec(),
        }],
    }
}

#[test]
fn directory_metadata_keeps_ea_basic_and_original_namespace_version() {
    let original = metadata();
    let digest = original.digest().unwrap();
    let mut changed = original.clone();
    changed.source.identity = ObjectIdentity::WindowsFileId128 {
        volume: 9,
        file_id: [4; 16],
    };
    changed.source.change_time += 1;
    assert!(original.same_copy(&changed));
    assert!(!original.same_source(&changed, true));
    changed = original.clone();
    changed.source.change_time += 1;
    assert!(!original.same_source(&changed, false));
    assert!(original.same_source(&changed, true));
    changed.last_access_time += 1;
    assert!(original.same_copy(&changed));
    assert_ne!(changed.digest().unwrap(), digest);
    changed.extended_attributes[0].value.push(1);
    assert!(!original.same_copy(&changed));
    changed = original.clone();
    changed.source.attributes |= FILE_ATTRIBUTE_HIDDEN;
    assert!(!original.same_copy(&changed));
    changed = original.clone();
    changed.source.attributes |= FILE_ATTRIBUTE_EA;
    assert!(!original.same_copy(&changed));
    for attribute in [
        FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_COMPRESSED,
        FILE_ATTRIBUTE_ENCRYPTED,
        FILE_ATTRIBUTE_OFFLINE,
    ] {
        let mut unsupported = original.clone();
        unsupported.source.attributes |= attribute;
        assert_eq!(
            unsupported.validate(),
            Err(NativeError::UnsupportedIdentityProfile)
        );
    }
}

fn fixture() -> (PathBuf, NativeDirectory, NativePrivateDirectory) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let base = workspace.join(".validation/cross-volume-directory-20261012");
    std::fs::create_dir_all(&base).unwrap();
    let path = base.join(format!(
        "native-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&path).unwrap();
    assert_eq!(path.parent(), Some(base.as_path()));
    let root = NativeDirectory::open_trusted(&path).unwrap();
    let private = root
        .create_private_directory(".yichen-private-directory-test")
        .unwrap();
    (path, root, private)
}

// This is deliberately same-volume primitive composition, not evidence that
// the domain's two-local-volume qualification or real caller has been tested.
#[test]
fn held_directory_publication_and_whole_source_b_restore_or_retain() {
    let (path, root, private) = fixture();
    let source = root.create_directory("source").unwrap();
    let mut file = source.create_file("body.bin").unwrap();
    file.write_range(0, b"verified-original").unwrap();
    let child_ea = MoveFileExtendedAttribute {
        flags: 0x80,
        name: b"YICHEN.CHILD".to_vec(),
        value: b"verified-child-ea\0\x01".to_vec(),
    };
    let file_ea_handle = nt_open_with_access(
        Some(source.handle().unwrap()),
        &"body.bin".encode_utf16().collect::<Vec<_>>(),
        FILE_OPEN,
        false,
        FILE_READ_ATTRIBUTES | FILE_READ_EA | FILE_WRITE_EA | READ_CONTROL | SYNCHRONIZE,
        FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        null_mut(),
    )
    .unwrap();
    metadata::apply_eas(&file_ea_handle, std::slice::from_ref(&child_ea)).unwrap();
    drop(file_ea_handle);
    let expected = file.snapshot().unwrap();
    drop(file);
    let mut original = source
        .open_move_file_source(OsStr::new("body.bin"), expected, 1024)
        .unwrap();
    let file_metadata = original.metadata().unwrap();
    assert_eq!(file_metadata.extended_attributes, vec![child_ea.clone()]);
    let digest = file_metadata.digest().unwrap();
    let body = original
        .read_range(digest, 0, file_metadata.total_bytes as u32)
        .unwrap();
    drop(original);
    let mut source_metadata = source.move_directory_metadata().unwrap();
    source_metadata.extended_attributes = metadata().extended_attributes;
    // EA content does not authorize inventing the internal 0x40000 bit in
    // FileBasicInfo. The following real observation remains authoritative.
    source_metadata.source.attributes |= FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE;
    source_metadata.source.creation_time = 132_537_600_000_000_000;
    source_metadata.source.last_write_time = 132_537_600_000_000_020;
    source_metadata.last_access_time = 132_537_600_000_000_010;
    source
        .apply_move_directory_metadata(source.snapshot().unwrap(), &source_metadata)
        .expect("source directory EA/basic application and exact readback");
    let source_metadata = source.move_directory_metadata().unwrap();
    assert_eq!(
        source_metadata.extended_attributes,
        metadata().extended_attributes
    );
    assert_eq!(
        source_metadata.source.creation_time,
        132_537_600_000_000_000
    );
    assert_eq!(
        source_metadata.source.last_write_time,
        132_537_600_000_000_020
    );
    assert_eq!(
        source_metadata.source.attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE),
        FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE
    );

    let (stage, proof) = private
        .create_move_directory_stage("stage-tree", &root)
        .expect("new hidden tree with ordinary target ACL and private ancestor");
    assert_eq!(
        proof.parent_dacl_sha256,
        new_file_publication::directory_parent_dacl(&root).unwrap()
    );
    let file = private.create_staging("stage-file").unwrap();
    let initial = file.snapshot().unwrap();
    let mut file = private
        .prepare_move_file_stage(
            OsStr::new("stage-file"),
            file,
            initial,
            file_metadata.clone(),
            1024,
        )
        .unwrap();
    file.write_range(digest, 0, &body).unwrap();
    assert_eq!(file.read_range(digest, 0, body.len() as u32).unwrap(), body);
    let publication = file
        .apply_metadata(digest)
        .expect("private file metadata application and exact proof")
        .publish(&stage, "body.bin", digest)
        .expect("private file no-replace publish inside hidden tree");
    assert_eq!(publication.metadata_check, MoveFileMetadataCheck::Matched);
    let child = stage
        .open_move_file_source(
            OsStr::new("body.bin"),
            publication.publication.snapshot,
            1024,
        )
        .unwrap();
    let child_metadata = child.metadata().unwrap();
    assert!(file_metadata.same_destination_metadata(&child_metadata));
    assert_eq!(child_metadata.extended_attributes, vec![child_ea]);
    drop(child);
    let stage_acl = new_file_publication::directory_parent_dacl(&stage).unwrap();
    let expected = stage
        .apply_move_directory_metadata(stage.snapshot().unwrap(), &source_metadata)
        .expect("hidden tree root EA/basic metadata readback");
    assert_eq!(
        stage_acl,
        new_file_publication::directory_parent_dacl(&stage).unwrap()
    );
    drop(stage);
    let published = private
        .publish_move_directory_stage(
            OsStr::new("stage-tree"),
            expected,
            &root,
            "published",
            proof.parent_dacl_sha256,
        )
        .expect("whole hidden tree no-replace publication");
    let destination = root.open_directory(OsStr::new("published")).unwrap();
    assert_eq!(destination.snapshot().unwrap(), published);
    assert!(source_metadata.same_copy(&destination.move_directory_metadata().unwrap()));
    assert_eq!(
        std::fs::read(path.join("published/body.bin")).unwrap(),
        body
    );

    let mut concurrent = source.create_file("concurrent.bin").unwrap();
    concurrent
        .write_range(0, b"never-discard-new-source-content")
        .unwrap();
    drop(concurrent);
    assert!(!source_metadata.same_source(&source.move_directory_metadata().unwrap(), false));
    let source_now = source.snapshot().unwrap();
    drop(source);
    let retired = private
        .receive_directory(&root, OsStr::new("source"), source_now, "whole-source")
        .expect("whole changed source retirement retains every child");
    assert!(!path.join("source").exists());
    assert_eq!(
        std::fs::read(path.join(".yichen-private-directory-test/whole-source/concurrent.bin"))
            .unwrap(),
        b"never-discard-new-source-content"
    );
    private
        .restore_directory(OsStr::new("whole-source"), retired, &root, "source")
        .expect("original source no-replace restoration");
    assert!(path.join("source/body.bin").exists());
    assert!(path.join("source/concurrent.bin").exists());
    assert!(!path.join("published/concurrent.bin").exists());

    let source = root.open_directory(OsStr::new("source")).unwrap();
    let current = source.snapshot().unwrap();
    drop(source);
    let retired = private
        .receive_directory(
            &root,
            OsStr::new("source"),
            current,
            "whole-source-conflict",
        )
        .unwrap();
    let occupied = root.create_directory("source").unwrap();
    let mut foreign = occupied.create_file("foreign.bin").unwrap();
    foreign.write_range(0, b"must-not-overwrite").unwrap();
    drop(foreign);
    assert_eq!(
        private.restore_directory(
            OsStr::new("whole-source-conflict"),
            retired,
            &root,
            "source"
        ),
        Err(NativeError::Conflict)
    );
    assert_eq!(
        std::fs::read(path.join("source/foreign.bin")).unwrap(),
        b"must-not-overwrite"
    );
    assert!(path
        .join(".yichen-private-directory-test/whole-source-conflict/body.bin")
        .exists());
    assert!(path
        .join(".yichen-private-directory-test/whole-source-conflict/concurrent.bin")
        .exists());
    let mut later = root.create_file("later.bin").unwrap();
    later.write_range(0, b"later-legal-effect").unwrap();
}
