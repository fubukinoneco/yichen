use super::*;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use windows_sys::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;

fn fixture() -> PathBuf {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().to_path_buf();
    let base = workspace.join(".validation/directory-purge-native-20261010");
    std::fs::create_dir_all(&base).unwrap();
    let path = base.join(format!("native-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    assert_eq!(path.parent(), Some(base.as_path()));
    std::fs::create_dir(&path).unwrap();
    path
}

fn manifest(private: &NativePrivateDirectory, name: &str, expected: ObjectSnapshot,
    relative: &[NativePurgeEntry]) -> (ObjectSnapshot, Vec<NativePurgeEntry>) {
    eprintln!("fixture purge manifest request: relative_depth={}", relative.len());
    let cursor = private.open_recycle_purge_cursor(OsStr::new(name), expected, relative).unwrap();
    let actual_root = cursor.root_snapshot();
    let mut entries = Vec::new();
    loop {
        let page = cursor.next_page(31).unwrap();
        assert!(page.entries.len() <= 31);
        entries.extend(page.entries);
        if page.complete { break; }
    }
    (actual_root, entries)
}

fn junction(link: &Path, target: &Path) {
    std::fs::create_dir(link).unwrap();
    let display: Vec<_> = target.as_os_str().encode_wide().collect();
    let substitute: Vec<_> = OsString::from(format!("\\??\\{}", target.display())).encode_wide().collect();
    let data_len = 8 + (substitute.len() + display.len() + 2) * 2;
    let mut data = vec![0u8; 8 + data_len];
    data[..4].copy_from_slice(&windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    data[4..6].copy_from_slice(&u16::try_from(data_len).unwrap().to_le_bytes());
    data[10..12].copy_from_slice(&u16::try_from(substitute.len() * 2).unwrap().to_le_bytes());
    data[12..14].copy_from_slice(&u16::try_from((substitute.len() + 1) * 2).unwrap().to_le_bytes());
    data[14..16].copy_from_slice(&u16::try_from(display.len() * 2).unwrap().to_le_bytes());
    let raw = substitute.into_iter().chain([0]).chain(display).chain([0]);
    for (target, value) in data[16..].chunks_exact_mut(2).zip(raw) { target.copy_from_slice(&value.to_le_bytes()); }
    let file = std::fs::OpenOptions::new().write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(link).unwrap();
    let mut returned = 0;
    assert_ne!(unsafe { windows_sys::Win32::System::IO::DeviceIoControl(file.as_raw_handle(),
        FSCTL_SET_REPARSE_POINT, data.as_ptr().cast(), data.len() as u32, null_mut(), 0, &mut returned, null_mut()) }, 0,
        "owned junction setup failed: {}", unsafe { GetLastError() });
}

#[test]
fn purge_manifest_preserves_external_links_new_children_replacements_and_readonly() {
    let path = fixture();
    let root = NativeDirectory::open_trusted(&path).unwrap();
    let source = root.create_directory("source").unwrap();
    let target = root.create_directory("junction-target").unwrap();
    let mut body = target.create_file("body.bin").unwrap(); body.write_range(0, b"outside-junction-body").unwrap();
    drop(body); drop(target);
    let mut outside = root.create_file("outside.bin").unwrap(); outside.write_range(0, b"outside-hardlink-body").unwrap();
    drop(outside);
    std::fs::hard_link(path.join("outside.bin"), path.join("source/hardlink.bin")).unwrap();
    let outside_attributes = std::fs::metadata(path.join("outside.bin")).unwrap().file_attributes();
    junction(&path.join("source/junction"), &path.join("junction-target"));
    let mut file = source.create_file("replacement.bin").unwrap(); file.write_range(0, b"old-body").unwrap(); drop(file);
    let mut readonly = source.create_file("readonly.bin").unwrap(); readonly.write_range(0, b"readonly-body").unwrap(); drop(readonly);
    let mut permissions = std::fs::metadata(path.join("source/readonly.bin")).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(path.join("source/readonly.bin"), permissions).unwrap();
    let expected = source.snapshot().unwrap(); drop(source);
    let private = root.create_private_directory(".yichen-private-purge-test").unwrap();
    let recycled = private.receive_directory(&root, OsStr::new("source"), expected, "receipt-1").unwrap();
    let (expected_root, entries) = manifest(&private, "receipt-1", recycled, &[]);
    assert_eq!(entries.len(), 4);
    assert!(matches!(metadata::open_directory(&private.0.open_directory(OsStr::new("receipt-1")).unwrap(),
        OsStr::new("junction")), Err(NativeError::UnsafeObject)), "a no-recall cursor never follows a directory link");
    let recycled_path = path.join(".yichen-private-purge-test/receipt-1");
    std::fs::rename(recycled_path.join("replacement.bin"), path.join("old-original.bin")).unwrap();
    std::fs::write(recycled_path.join("replacement.bin"), b"new-replacement").unwrap();
    std::fs::write(recycled_path.join("new-child.bin"), b"unmanifested").unwrap();
    let mut removed = 0;
    for entry in entries {
        let result = private.purge_recycle_entry(OsStr::new("receipt-1"), expected_root, &[entry.clone()]);
        match entry.name.to_str().unwrap() {
            "hardlink.bin" | "junction" => {
                assert!(matches!(result, Ok(NativePurgeRemoval::Removed { remaining_root: Some(_) })));
                removed += 1;
            }
            "replacement.bin" => assert!(matches!(result, Ok(NativePurgeRemoval::Refused { reason: NativePurgeRefusal::VersionChanged, .. }))),
            "readonly.bin" => assert!(matches!(result, Ok(NativePurgeRemoval::Refused { reason: NativePurgeRefusal::ReadOnly, .. }))),
            other => panic!("unexpected owned manifest entry: {other}"),
        }
    }
    assert_eq!(removed, 2);
    assert_eq!(std::fs::read(path.join("outside.bin")).unwrap(), b"outside-hardlink-body");
    assert_eq!(std::fs::metadata(path.join("outside.bin")).unwrap().file_attributes(), outside_attributes);
    assert_eq!(std::fs::read(path.join("junction-target/body.bin")).unwrap(), b"outside-junction-body");
    assert_eq!(std::fs::read(path.join("old-original.bin")).unwrap(), b"old-body");
    assert_eq!(std::fs::read(recycled_path.join("replacement.bin")).unwrap(), b"new-replacement");
    assert_eq!(std::fs::read(recycled_path.join("new-child.bin")).unwrap(), b"unmanifested");
    assert!(std::fs::metadata(recycled_path.join("readonly.bin")).unwrap().permissions().readonly());
    assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-1"), expected_root, &[]),
        Ok(NativePurgeRemoval::Refused { reason: NativePurgeRefusal::NotEmpty, .. })));
    assert!(recycled_path.is_dir());
}

#[test]
fn purge_cursor_is_linear_and_final_directory_delete_is_kernel_empty_only() {
    let path = fixture();
    let root = NativeDirectory::open_trusted(&path).unwrap();
    drop(root.create_file("not-a-directory.bin").unwrap());
    assert!(matches!(metadata::open_directory(&root, OsStr::new("not-a-directory.bin")),
        Err(NativeError::UnsafeObject)), "a no-recall cursor qualifies directory type from its returned handle");
    let source = root.create_directory("source").unwrap();
    let nested = source.create_directory("nested").unwrap();
    for index in 0..260 { drop(nested.create_file(&format!("file-{index:04}.bin")).unwrap()); }
    let expected = source.snapshot().unwrap(); drop(nested); drop(source);
    let private = root.create_private_directory(".yichen-private-purge-test").unwrap();
    let recycled = private.receive_directory(&root, OsStr::new("source"), expected, "receipt-2").unwrap();
    #[cfg(feature = "read-diagnostics")]
    let ((expected_root, root_entries), root_observation) = crate::observe_native_reads(|| manifest(&private, "receipt-2", recycled, &[]));
    #[cfg(not(feature = "read-diagnostics"))]
    let (expected_root, root_entries) = manifest(&private, "receipt-2", recycled, &[]);
    let nested = root_entries.into_iter().find(|entry| entry.name == "nested").unwrap();
    #[cfg(feature = "read-diagnostics")]
    {
        assert_eq!(root_observation.native_open_requests, 2);
        assert_eq!(root_observation.observed_directory_records, 1);
        assert_eq!(root_observation.enumerated_directories.len(), 1);
        assert_eq!(root_observation.data_read_requests, 0);
    }
    for snapshot in [ObjectSnapshot { length: nested.snapshot.length + 1, ..nested.snapshot },
        ObjectSnapshot { last_write_time: nested.snapshot.last_write_time + 1, ..nested.snapshot },
        ObjectSnapshot { change_time: nested.snapshot.change_time + 1, ..nested.snapshot },
        ObjectSnapshot { attributes: nested.snapshot.attributes ^ FILE_ATTRIBUTE_HIDDEN, ..nested.snapshot }] {
        let changed = NativePurgeEntry { snapshot, ..nested.clone() };
        assert!(matches!(private.open_recycle_purge_cursor(OsStr::new("receipt-2"), expected_root, &[changed]),
            Err(NativeError::VersionConflict)), "a bound directory keeps its complete held-snapshot CAS");
    }
    #[cfg(feature = "read-diagnostics")]
    let ((_, files), observation) = crate::observe_native_reads(|| manifest(&private, "receipt-2", expected_root, &[nested.clone()]));
    #[cfg(not(feature = "read-diagnostics"))]
    let (_, files) = manifest(&private, "receipt-2", expected_root, &[nested.clone()]);
    assert_eq!(files.len(), 260);
    #[cfg(feature = "read-diagnostics")]
    {
        assert_eq!(observation.observed_directory_records, 260);
        assert_eq!(observation.enumeration_api_requests, 2);
        assert_eq!(observation.enumeration_buffer_capacity_bytes, 2 * BUFFER_BYTES as u64);
        assert_eq!(observation.native_open_requests, 2);
        assert_eq!(observation.data_read_requests, 0);
    }
    let mut wrong_size = files[0].clone();
    wrong_size.snapshot.length += 1;
    assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-2"), expected_root, &[nested.clone(), wrong_size]),
        Ok(NativePurgeRemoval::Refused { reason: NativePurgeRefusal::VersionChanged, .. })),
        "an ordinary file keeps its complete length CAS before removal");
    let private_path = path.join(".yichen-private-purge-test/receipt-2");
    std::fs::write(private_path.join("nested/new-child.bin"), b"not-in-first-manifest").unwrap();
    for file in files {
        assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-2"), expected_root, &[nested.clone(), file]),
            Ok(NativePurgeRemoval::Removed { remaining_root: Some(_) })));
    }
    assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-2"), expected_root, &[nested.clone()]),
        Ok(NativePurgeRemoval::Refused { reason: NativePurgeRefusal::NotEmpty, .. })));
    let mut current_nested = nested;
    current_nested.snapshot = metadata::open_directory(&private.0.open_directory(OsStr::new("receipt-2")).unwrap(),
        OsStr::new("nested")).unwrap().snapshot().unwrap();
    let (_, fresh_files) = manifest(&private, "receipt-2", expected_root, &[current_nested.clone()]);
    assert_eq!(fresh_files.len(), 1);
    assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-2"), expected_root,
        &[current_nested.clone(), fresh_files.into_iter().next().unwrap()]), Ok(NativePurgeRemoval::Removed { .. })));
    assert!(matches!(private.purge_recycle_entry(OsStr::new("receipt-2"), expected_root, &[current_nested]),
        Ok(NativePurgeRemoval::Removed { remaining_root: Some(_) })));
    assert_eq!(private.purge_recycle_entry(OsStr::new("receipt-2"), expected_root, &[]),
        Ok(NativePurgeRemoval::Removed { remaining_root: None }));
    assert!(!private_path.exists());
}
