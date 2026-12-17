use super::*;

#[test]
fn owned_cleanup_refuses_wrong_identity_replaced_child_and_hardlink() {
    let (path, root) = fixture();
    let mut file = root.create_file("owned.bin").unwrap(); file.write_range(0, b"owned").unwrap();
    let original = file.snapshot().unwrap(); drop(file);
    let other = root.create_file("other.bin").unwrap(); let wrong = other.snapshot().unwrap(); drop(other);
    assert_eq!(root.remove_owned_child(OsStr::new("owned.bin"), wrong), Err(NativeError::VersionConflict));
    std::fs::rename(path.join("owned.bin"), path.join("retained.bin")).unwrap();
    std::fs::write(path.join("owned.bin"), b"user replacement").unwrap();
    assert_eq!(root.remove_owned_child(OsStr::new("owned.bin"), original), Err(NativeError::VersionConflict));
    assert_eq!(std::fs::read(path.join("owned.bin")).unwrap(), b"user replacement");
    let current = root.open_file(OsStr::new("owned.bin"), false).unwrap().snapshot().unwrap();
    std::fs::hard_link(path.join("owned.bin"), path.join("alias.bin")).unwrap();
    assert!(root.remove_owned_child(OsStr::new("owned.bin"), current).is_err());
    assert!(path.join("alias.bin").exists());
}

#[test]
fn owned_cleanup_rejects_nonempty_and_reparse_directories_and_uses_current_empty_snapshot() {
    let (path, root) = fixture();
    let directory = root.create_directory("owned").unwrap();
    let file = directory.create_file("child.bin").unwrap(); let child = file.snapshot().unwrap(); drop(file);
    let nonempty = directory.snapshot().unwrap(); drop(directory);
    assert!(root.remove_owned_child(OsStr::new("owned"), nonempty).is_err());
    let directory = root.open_directory(OsStr::new("owned")).unwrap();
    directory.remove_owned_child(OsStr::new("child.bin"), child).unwrap();
    let empty = directory.snapshot().unwrap(); drop(directory);
    root.remove_owned_child(OsStr::new("owned"), empty).unwrap();
    assert!(!path.join("owned").exists());
    drop(root.create_directory("junction").unwrap());
    drop(root.create_directory("outside").unwrap());
    std::fs::write(path.join("outside/keep.txt"), b"outside must survive").unwrap();
    let before = root.open_directory(OsStr::new("junction")).unwrap().snapshot().unwrap();
    set_junction(&path.join("junction"), &path.join("outside")).unwrap();
    assert!(root.remove_owned_child(OsStr::new("junction"), before).is_err());
    assert_eq!(std::fs::read(path.join("outside/keep.txt")).unwrap(), b"outside must survive");
}

#[test]
fn owned_cleanup_diagnostic_preserves_os_error_without_removing_readonly_file() {
    let (path, root) = fixture();
    let path = path.join("protected.bin");
    std::fs::write(&path, b"fixture").unwrap();
    let original = std::fs::metadata(&path).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    std::fs::set_permissions(&path, readonly).unwrap();
    let snapshot = root.open_file(OsStr::new("protected.bin"), false).unwrap().snapshot().unwrap();
    let failure = root.remove_owned_child_diagnostic(OsStr::new("protected.bin"), snapshot);
    let legacy_failure = root.remove_owned_child(OsStr::new("protected.bin"), snapshot);
    std::fs::set_permissions(&path, original).unwrap();
    assert_eq!(failure, Err((NativeError::AccessDenied, Some(ERROR_ACCESS_DENIED as i32))));
    assert_eq!(legacy_failure, Err(NativeError::AccessDenied));
    assert_eq!(std::fs::read(&path).unwrap(), b"fixture");
}

#[test]
fn owned_cleanup_recovery_only_removes_the_current_empty_readonly_directory() {
    let (path, root) = fixture();
    let name = OsStr::new("snapshot");
    let dir = path.join(name);
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("keep.bin"), b"preserve").unwrap();
    let mut permissions = std::fs::metadata(&dir).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&dir, permissions).unwrap();
    let current = || root.open_directory(name).unwrap().snapshot().unwrap();
    let nonempty = current();
    let child = root.open_directory(name).unwrap().open_file(OsStr::new("keep.bin"), false).unwrap()
        .snapshot().unwrap();
    assert_eq!(root.remove_owned_recovery_directory(name, child), Err(NativeError::UnsafeObject));
    assert!(root.remove_owned_recovery_directory(name, nonempty).is_err());
    assert!(std::fs::metadata(&dir).unwrap().permissions().readonly());
    assert_eq!(std::fs::read(dir.join("keep.bin")).unwrap(), b"preserve");
    std::fs::remove_file(dir.join("keep.bin")).unwrap();
    let empty = current();
    let wrong = root.create_directory("other").unwrap().snapshot().unwrap();
    assert_eq!(root.remove_owned_recovery_directory(name, ObjectSnapshot { identity: wrong.identity, ..empty }),
        Err(NativeError::VersionConflict));
    assert_eq!(root.remove_owned_child_diagnostic(name, empty),
        Err((NativeError::AccessDenied, Some(ERROR_ACCESS_DENIED as i32))));
    assert_eq!(current(), empty);
    root.remove_owned_recovery_directory(name, empty).unwrap();
    assert!(!dir.exists());
    root.remove_owned_child(OsStr::new("other"), wrong).unwrap();
    drop(root);
    std::fs::remove_dir(path).unwrap();
}

#[test]
fn file_read_final_version_check_discards_body_for_every_changed_snapshot_field() {
    let expected = ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 8 },
        directory: false, length: 4, creation_time: 10, last_write_time: 11,
        change_time: 12, attributes: FILE_ATTRIBUTE_ARCHIVE,
    };
    assert_eq!(finish_file_read(expected, expected, b"body".to_vec()), Ok(b"body".to_vec()));
    for actual in [
        ObjectSnapshot { identity: ObjectIdentity::WindowsFileIndex64 { volume: 7, file_index: 9 }, ..expected },
        ObjectSnapshot { directory: true, ..expected },
        ObjectSnapshot { length: 5, ..expected },
        ObjectSnapshot { creation_time: 13, ..expected },
        ObjectSnapshot { last_write_time: 13, ..expected },
        ObjectSnapshot { change_time: 13, ..expected },
        ObjectSnapshot { attributes: FILE_ATTRIBUTE_READONLY, ..expected },
    ] {
        let mut issued = 0;
        let result = finish_file_read(expected, actual, b"body".to_vec()).map(|bytes| { issued += bytes.len(); });
        assert_eq!(result, Err(NativeError::VersionConflict));
        assert_eq!(issued, 0, "a post-read version change releases no body");
    }
}

#[test]
fn logical_drive_strings_are_bounded_exact_namespace_labels() {
    let names: Vec<_> = "C:\\\0i:\\\0\0".encode_utf16().collect();
    let drives = parse_logical_drive_strings(&names).unwrap();
    assert_eq!(drives.iter().map(|drive| drive.label()).collect::<Vec<_>>(), ["C:\\", "I:\\"]);
    for invalid in ["", "\0", "I:\\\0", "I:\\\0I:\\\0\0", "I:/\0\0", "1:\\\0\0", "IO:\\\0\0", "I:\\\0\0\0"] {
        assert!(parse_logical_drive_strings(&invalid.encode_utf16().collect::<Vec<_>>()).is_err());
    }
    assert!(LogicalDrive::new(b'i').is_err());
    assert!(LogicalDrive::new(255).is_err());
    assert_eq!(LogicalDrive::from_path(Path::new("I:\\owned\\fixture")).unwrap().letter(), b'I');
    assert!(LogicalDrive::from_path(Path::new("\\\\host\\share\\owned")).is_none());
}

#[cfg(feature = "read-diagnostics")]
#[test]
fn logical_drive_namespace_index_does_not_classify_resolve_or_open_drives() {
    let (drives, counts) = crate::observe_native_reads(discover_logical_drives);
    assert!(!drives.unwrap().is_empty());
    assert_eq!(counts.logical_drive_index_requests, 1);
    assert_eq!(counts.drive_type_requests, 0);
    assert_eq!(counts.network_connection_requests, 0);
    assert_eq!(counts.drive_mapping_requests, 0);
    assert_eq!(counts.network_provider_requests, 0);
    assert_eq!(counts.native_open_requests, 0);
    assert_eq!(counts.snapshot_calls, 0);
    assert_eq!(counts.data_read_requests, 0);
    assert_eq!(counts.enumeration_api_requests, 0);
}

#[path = "windows_sqlite_tests.rs"]
mod sqlite_path_candidate;

#[test]
fn directory_record_bounds_reject_overflow_before_forming_os_slices() {
    assert_eq!(checked_record_end(64, 8, 128), Ok(72));
    assert_eq!(checked_record_end(64, 64, 128), Ok(128));
    assert_eq!(checked_record_end(64, 65, 128), Err(NativeError::Unavailable));
    assert_eq!(
        checked_record_end(usize::MAX - 7, 8, usize::MAX),
        Err(NativeError::Unavailable)
    );
    assert_eq!(
        checked_record_end(128, u32::MAX as usize, 65_536),
        Err(NativeError::Unavailable)
    );
    let tail = checked_record_end(65_520, 8, 65_536).expect("bounded header");
    assert_eq!(checked_record_end(tail, 16, 65_536), Err(NativeError::Unavailable));
}

#[test]
fn held_data_reader_refuses_move_as_conflict_then_releases_actual_entity() {
    let (path, root) = fixture();
    eprintln!("reader conflict fixture: {}", path.display());
    let mut file = root
        .create_file("source.bin")
        .expect("owned synthetic source");
    file.write_range(0, b"local-read-guard").expect("local create remains writable");
    let identity = file.snapshot().expect("original entity").identity;
    drop(file);
    let mut reader = root
        .open_file(OsStr::new("source.bin"), false)
        .expect("real read-data, no-delete-sharing source handle");
    assert!(matches!(
        root.open_file(OsStr::new("source.bin"), true),
        Err(NativeError::Conflict)
    ));
    assert_eq!(
        reader
            .snapshot()
            .expect("refusal never changes source")
            .identity,
        identity
    );
    let version = reader.snapshot().expect("current local readonly version");
    assert_eq!(reader.read_range(version, 0, 16).expect("existing local body read"), b"local-read-guard");
    drop(reader);
    let movable = root
        .open_file(OsStr::new("source.bin"), true)
        .expect("actual reader exit releases the sharing fence");
    let renamed = movable
        .rename_to(&root, "moved.bin")
        .expect("fresh valid effect proceeds");
    assert_eq!(renamed.identity, identity);
}

#[test]
fn connected_device_alias_resolution_preserves_provider_tail_and_rejects_cycles() {
    let original: Vec<u16> = r"\Device\LanmanRedirector\;Z:opaque\server\share"
        .encode_utf16()
        .collect();
    let (resolved, links) = resolve_connected_device_aliases_with(&original, |name| {
        if name
            == r"\Device\LanmanRedirector"
                .encode_utf16()
                .collect::<Vec<_>>()
        {
            Ok(Some(
                r"\Device\Mup\;LanmanRedirector".encode_utf16().collect(),
            ))
        } else {
            Ok(None)
        }
    })
    .expect("actual returned link target, with provider marker preserved");
    assert_eq!(
        resolved,
        r"\Device\Mup\;LanmanRedirector\;Z:opaque\server\share"
            .encode_utf16()
            .collect::<Vec<_>>()
    );
    assert_eq!(links.len(), 1);
    assert_eq!(
        resolve_connected_device_aliases_with(&original, |name| Ok(Some(name.to_vec()))),
        Err(NativeError::UnsafeObject)
    );
    assert_eq!(
        resolve_connected_device_aliases_with(&original, |_| Ok(Some(
            r"\??\unexpected-target".encode_utf16().collect()
        ))),
        Err(NativeError::UnsafeObject)
    );
    let mut index = 0;
    assert_eq!(
        resolve_connected_device_aliases_with(&original, |_| {
            index += 1;
            Ok(Some(
                format!("\\Device\\alias-{index}").encode_utf16().collect(),
            ))
        }),
        Err(NativeError::LimitExceeded)
    );
}

#[test]
#[ignore = "child entry invoked only by the exact native owner lease test"]
fn native_owner_lease_child() {
    use std::io::{Read, Write};
    let key = std::env::var("YICHEN_NATIVE_LEASE_FIXTURE_KEY").expect("fixture key");
    let lease = std::thread::spawn(move || {
        NativeDomainOwnerLease::acquire(&key).expect("child native owner")
    })
    .join()
    .expect("constructing thread exited without releasing lifetime lease");
    println!("fixture-native-owner-alive");
    std::io::stdout().flush().expect("child handshake");
    let mut byte = [0];
    std::io::stdin()
        .read_exact(&mut byte)
        .expect("fixture lifetime input");
    drop(lease);
}

#[test]
fn native_owner_lease_excludes_second_process_until_actual_exit() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    let mut random = [0u8; 32];
    getrandom::fill(&mut random).expect("isolated native owner key");
    let key: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let mut child = Command::new(std::env::current_exe().expect("fixture test executable"))
        .args([
            "--exact",
            "windows::tests::native_owner_lease_child",
            "--ignored",
            "--nocapture",
        ])
        .env("YICHEN_NATIVE_LEASE_FIXTURE_KEY", &key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("only our new fixture child");
    let mut output = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            output.read_line(&mut line).expect("fixture handshake") > 0,
            "child failed before native owner handshake"
        );
        if line.contains("fixture-native-owner-alive") {
            break;
        }
    }
    let second = NativeDomainOwnerLease::acquire(&key);
    child
        .kill()
        .expect("terminate only held fixture child handle");
    child.wait().expect("native fixture really exited");
    assert!(
        matches!(second, Err(NativeError::Conflict)),
        "live native owner cannot be taken over"
    );
    let _next =
        NativeDomainOwnerLease::acquire(&key).expect("new owner only after actual process exit");
}
use std::time::{SystemTime, UNIX_EPOCH};
use windows_sys::{
    Wdk::Storage::FileSystem::{REPARSE_DATA_BUFFER, REPARSE_DATA_BUFFER_0_1},
    Win32::System::{
        IO::DeviceIoControl, Ioctl::FSCTL_SET_REPARSE_POINT,
        SystemServices::IO_REPARSE_TAG_MOUNT_POINT,
    },
};

pub(super) fn fixture() -> (PathBuf, NativeDirectory) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .to_path_buf();
    let root = NativeDirectory::open_trusted(&workspace).expect("trusted workspace");
    let validation = root
        .create_directory(".validation")
        .or_else(|_| root.open_directory(OsStr::new(".validation")))
        .expect("validation");
    let batch = validation
        .create_directory("local-file-management-20261005")
        .or_else(|_| validation.open_directory(OsStr::new("local-file-management-20261005")))
        .expect("batch");
    let name = format!(
        "reparse-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    );
    let directory = batch.create_directory(&name).expect("fixture");
    let path = workspace
        .join(".validation/local-file-management-20261005")
        .join(name);
    (path, directory)
}

fn set_junction(source: &Path, target: &Path) -> Result<(), u32> {
    let raw: Vec<_> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: test-only synthetic fixture path, no privileges or ACL changes.
    let handle = unsafe {
        CreateFileW(
            raw.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(unsafe { GetLastError() });
    }
    let handle = OwnedHandle(handle);
    let mut substitute: Vec<_> = "\\??\\".encode_utf16().collect();
    substitute.extend(target.as_os_str().encode_wide());
    let data_length = 8 + (substitute.len() + 2) * 2;
    let length = 8 + data_length;
    let mut buffer = vec![0u64; length.div_ceil(8)];
    // SAFETY: aligned typed reparse header plus terminated UTF-16 target, only
    // tagging an empty synthetic directory whose control proof is under test.
    unsafe {
        let reparse = buffer.as_mut_ptr().cast::<REPARSE_DATA_BUFFER>();
        (*reparse).ReparseTag = IO_REPARSE_TAG_MOUNT_POINT;
        (*reparse).ReparseDataLength = data_length as u16;
        (*reparse).Anonymous.MountPointReparseBuffer = REPARSE_DATA_BUFFER_0_1 {
            SubstituteNameOffset: 0,
            SubstituteNameLength: (substitute.len() * 2) as u16,
            PrintNameOffset: ((substitute.len() + 1) * 2) as u16,
            PrintNameLength: 0,
            PathBuffer: [0],
        };
        std::ptr::copy_nonoverlapping(
            substitute.as_ptr(),
            buffer.as_mut_ptr().cast::<u8>().add(16).cast::<u16>(),
            substitute.len(),
        );
        let mut returned = 0;
        if DeviceIoControl(
            handle.0,
            FSCTL_SET_REPARSE_POINT,
            buffer.as_ptr().cast(),
            length as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        ) == 0
        {
            return Err(GetLastError());
        }
    }
    Ok(())
}

#[test]
fn changing_live_parent_to_junction_cannot_redirect_relative_create() {
    let (path, directory) = fixture();
    drop(directory.create_directory("outside").expect("outside"));
    drop(directory.create_directory("baseline").expect("baseline"));
    set_junction(&path.join("baseline"), &path.join("outside"))
        .expect("attack works without pin or elevation");
    let pinned = directory.create_directory("pinned").expect("pinned");
    let before = pinned.snapshot().expect("fixed directory identity");
    let attack = set_junction(&path.join("pinned"), &path.join("outside"));
    eprintln!("live_parent FSCTL result: {attack:?}");
    if attack.is_ok() {
        // Bypass prior snapshot checks to test the actual relative-parent parse.
        let create = nt_open(
            Some(pinned.handle().unwrap()),
            &"must-not-escape.txt".encode_utf16().collect::<Vec<_>>(),
            FILE_CREATE,
            false,
            true,
            true,
            null_mut(),
        );
        assert!(create.is_err(), "tagged live parent must fail closed");
        assert!(!path.join("outside/must-not-escape.txt").exists());
        assert!(matches!(pinned.snapshot(), Err(NativeError::UnsafeObject)));
    } else {
        assert_eq!(
            attack,
            Err(ERROR_SHARING_VIOLATION),
            "must prove the pin rather than unrelated permission failure"
        );
        assert_eq!(
            pinned.snapshot().expect("same directory").identity,
            before.identity
        );
    }
}

#[test]
fn changing_live_destination_to_junction_cannot_redirect_handle_rename() {
    let (path, directory) = fixture();
    drop(directory.create_directory("outside").expect("outside"));
    let destination = directory
        .create_directory("destination")
        .expect("destination");
    let source = directory.create_file("source.txt").expect("source");
    let _checked = destination.snapshot().expect("before final effect");
    set_junction(&path.join("destination"), &path.join("outside"))
        .expect("actual change after check");
    let name: Vec<_> = "must-not-escape.txt".encode_utf16().collect();
    let length = size_of::<FILE_RENAME_INFORMATION>() + name.len() * 2;
    let mut buffer = vec![0u64; length.div_ceil(8)];
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: same audited typed buffer and API as production; prior checks are
    // intentionally bypassed to inject the exact check/effect race.
    let status = unsafe {
        let rename = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        (*rename).RootDirectory = destination.handle().unwrap();
        (*rename).FileNameLength = (name.len() * 2) as u32;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            buffer
                .as_mut_ptr()
                .cast::<u8>()
                .add(offset_of!(FILE_RENAME_INFORMATION, FileName))
                .cast::<u16>(),
            name.len(),
        );
        NtSetInformationFile(
            source.file.as_raw_handle(),
            &mut io,
            buffer.as_ptr().cast(),
            length as u32,
            FileRenameInformation,
        )
    };
    eprintln!("live_destination rename NTSTATUS: {status:#x}");
    assert!(
        status < 0,
        "rename must not resolve a changed destination tag"
    );
    assert!(!path.join("outside/must-not-escape.txt").exists());
    assert!(path.join("source.txt").exists());
}

#[test]
#[ignore = "requires exact user-approved Z: mapping metadata and root-only read access"]
fn exact_approved_smb_root_strict_read_only_binding() {
    let (root, mapping) = exact_approved_mapped_fixture_root();
    let identity = root
        .snapshot()
        .expect("exact approved root identity")
        .identity;
    mapping
        .unchanged()
        .expect("mapping unchanged after root metadata");
    eprintln!("SMB strict root-only identity: {identity:?}");
}

fn exact_approved_mapped_fixture_root() -> (NativeDirectory, ConnectedDriveMapping) {
    // Only local mapping metadata and the exact approved final root. Never
    // open the drive/share/database parent; all no-reparse flags remain.
    let mapping = ConnectedDriveMapping::query(b'Z').expect("existing authorized Z: mapping");
    for (name, target) in &mapping.device_links {
        eprintln!(
            "SMB current local device alias: {:?} -> {:?}",
            OsString::from_wide(name),
            OsString::from_wide(target)
        );
    }
    let mut raw = mapping.native_route.clone();
    raw.extend(r"\database\codex测试用".encode_utf16());
    let root = NativeDirectory::from_file(
        nt_open(None, &raw, FILE_OPEN, true, false, false, null_mut())
            .expect("exact root through current opaque Windows device route, no fallback"),
        None,
    )
    .expect("exact approved directory");
    mapping
        .unchanged()
        .expect("mapping unchanged across exact root open");
    (root, mapping)
}

#[test]
#[ignore = "requires precise user authorization and escalation for the exact SMB fixture root"]
fn exact_approved_smb_fixture_reports_per_action_capabilities() {
    // Fixture preparation only: no drive discovery, parent opens/listing, or
    // production ancestor-chain proof. The exact root is never deleted.
    let approved = PathBuf::from(r"Z:\database\codex测试用");
    assert_eq!(approved, PathBuf::from(r"Z:\database\codex测试用"));
    let (root, mapping) = exact_approved_mapped_fixture_root();
    let root_identity = root.snapshot().expect("exact handle metadata").identity;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).expect("fresh fixture UUID");
    random[6] = (random[6] & 0x0f) | 0x40;
    random[8] = (random[8] & 0x3f) | 0x80;
    let hex: String = random.iter().map(|value| format!("{value:02x}")).collect();
    let name = format!(
        "f1-{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    let fixture = root
        .create_directory(&name)
        .expect("CREATE_NEW fixture inside approved root");
    mapping
        .unchanged()
        .expect("current source binding before fixture effects");
    eprintln!("SMB fixture retained: {}\\{}", approved.display(), name);
    let mut file = fixture.create_file("bytes.bin").expect("formal CREATE_NEW");
    let bytes = b"small synthetic SMB capability evidence";
    file.write_range(0, bytes).expect("formal bounded write");
    let checked = file.snapshot().expect("formal identity snapshot");
    assert_eq!(
        file.read_range(checked, 0, bytes.len() as u32)
            .expect("formal bounded read"),
        bytes
    );
    assert!(
        matches!(fixture.create_file("bytes.bin"), Err(NativeError::Conflict)),
        "existing object must never truncate"
    );
    assert_eq!(
        file.snapshot().expect("still same bytes").identity,
        checked.identity
    );
    let rename = file.rename_to(&fixture, "renamed.bin");
    eprintln!("SMB formal nonoverwrite rename capability: {rename:?}");
    if let Ok(actual) = rename {
        assert_eq!(actual.identity, checked.identity)
    }
    let private = fixture.create_private_directory("private-control");
    match private {
        Ok(private) => {
            let staged = private.create_staging("owned-stage.bin");
            eprintln!(
                "SMB formal owner-only CREATE_NEW staging capability: {}",
                if staged.is_ok() {
                    "available"
                } else {
                    "unavailable"
                }
            );
            let recycle = private.receive(&file, "recycled-object");
            eprintln!("SMB formal handle recycle capability: {recycle:?}");
            if let Ok(actual) = recycle {
                assert_eq!(actual.identity, checked.identity)
            }
        }
        Err(error) => eprintln!("SMB new private-control capability: {error:?}"),
    }
    assert_eq!(
        root.snapshot().expect("approved root retained").identity,
        root_identity
    );
    mapping
        .unchanged()
        .expect("source binding unchanged through fixture effects");
    // No recursive cleanup, Drop cleanup, deletion, credentials or global edits.
}
