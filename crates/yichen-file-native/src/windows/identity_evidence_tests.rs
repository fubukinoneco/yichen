use super::*;
use std::process::{Command, Stdio};

#[test]
fn remote_protocol_sdk_layout_and_initialized_request_are_exact_without_io() {
    assert_eq!(size_of::<FILE_REMOTE_PROTOCOL_INFO>(), 116);
    assert_eq!(std::mem::align_of::<FILE_REMOTE_PROTOCOL_INFO>(), 4);
    assert_eq!(offset_of!(FILE_REMOTE_PROTOCOL_INFO, Protocol), 4);
    assert_eq!(offset_of!(FILE_REMOTE_PROTOCOL_INFO, Flags), 16);
    assert_eq!(offset_of!(FILE_REMOTE_PROTOCOL_INFO, GenericReserved), 20);
    assert_eq!(offset_of!(FILE_REMOTE_PROTOCOL_INFO, ProtocolSpecific), 52);
    let buffer = remote_protocol_buffer();
    assert_eq!(buffer.StructureVersion, 2);
    assert_eq!(usize::from(buffer.StructureSize), size_of::<FILE_REMOTE_PROTOCOL_INFO>());
    assert_eq!(buffer.Reserved, 0);
    assert_eq!(buffer.GenericReserved.Reserved, [0; 8]);
    // SAFETY: this constructor initializes the union's complete zeroed storage.
    assert_eq!(unsafe { buffer.ProtocolSpecific.Reserved }, [0; 16]);
}

#[test]
fn only_explicit_network_query_errors_are_source_unavailable_without_io() {
    for error in [ERROR_BAD_NETPATH, ERROR_NETNAME_DELETED, ERROR_BAD_NET_NAME,
        ERROR_CONNECTION_UNAVAIL, ERROR_NETWORK_UNREACHABLE, ERROR_NOT_CONNECTED] {
        assert_eq!(query_error(error), NativeError::SourceUnavailable);
    }
    assert_eq!(query_error(ERROR_ACCESS_DENIED), NativeError::AccessDenied);
    for error in [ERROR_NOACCESS, ERROR_INVALID_PARAMETER, ERROR_SEM_TIMEOUT] {
        assert_eq!(query_error(error), NativeError::Unavailable);
    }
}

fn index64(evidence: &WindowsHandleIdentityEvidence) -> WindowsFileIdentity {
    match evidence.file_index_64 {
        WindowsApiEvidence::Available(
            identity @ WindowsFileIdentity::WindowsFileIndex64 { file_index, .. },
        ) if file_index != 0 => identity,
        ref unsupported => panic!("a real nonzero 64-bit index is required: {unsupported:?}"),
    }
}

fn approved_root(
    expected_mapping: Option<(&OsStr, &OsStr)>,
) -> NativeConnectedRootIdentityEvidence {
    let mapping = ConnectedDriveMapping::query(b'Z').expect("existing user-approved mapping only");
    if let Some((remote, route)) = expected_mapping {
        assert_eq!(
            mapping.remote, remote,
            "same parent-observed Windows source"
        );
        assert_eq!(
            OsString::from_wide(&mapping.native_route),
            route,
            "same parent-observed opaque Windows route before root open"
        );
    }
    let source = ConnectedRoot {
        path: PathBuf::from(r"Z:\database\codex测试用"),
        source: mapping.remote,
        label: String::new(),
        network: true,
    };
    let root = NativeConnectedRootIdentityEvidence::open_exact_connected(&source)
        .expect("exact approved root, strict flags, no parent open or fallback");
    if let Some((remote, route)) = expected_mapping {
        assert_eq!(root.mapping.remote, remote);
        assert_eq!(OsString::from_wide(&root.mapping.native_route), route);
    }
    assert_eq!(
        root.route_kind(),
        WindowsRouteKind::ObservedLanmanRedirector
    );
    root
}

fn fixture_name() -> String {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).expect("fresh fixture UUID");
    random[6] = (random[6] & 0x0f) | 0x40;
    random[8] = (random[8] & 0x3f) | 0x80;
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "f2-{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

fn owned_fixture_name(name: &str) -> bool {
    name.len() == 39
        && name.starts_with("f2-")
        && name[3..].bytes().enumerate().all(|(index, value)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                value == b'-'
            } else {
                value.is_ascii_hexdigit()
            }
        })
}

fn relative_open(
    parent: &File,
    name: &str,
    disposition: u32,
    directory: bool,
    movable: bool,
    writable: bool,
    security: *mut c_void,
) -> Result<File, NativeError> {
    validate_new_name(name)?;
    let before = handle_evidence(parent)?;
    if !before.metadata.directory {
        return Err(NativeError::UnsafeObject);
    }
    let file = nt_open_fixed_handle(
        Some(parent.as_raw_handle()),
        &name.encode_utf16().collect::<Vec<_>>(),
        disposition,
        directory,
        movable,
        writable,
        security,
    )?;
    let after = handle_evidence(parent)?;
    if index64(&before) != index64(&after)
        || before.metadata.creation_time != after.metadata.creation_time
    {
        return Err(NativeError::VersionConflict);
    }
    let child = handle_evidence(&file)?;
    if child.metadata.directory != directory {
        return Err(NativeError::UnsafeObject);
    }
    Ok(file)
}

fn rename_owned(file: &File, parent: &File, name: &str) -> Result<(), NativeError> {
    validate_new_name(name)?;
    let before = handle_evidence(file)?;
    let destination = handle_evidence(parent)?;
    if !destination.metadata.directory {
        return Err(NativeError::UnsafeObject);
    }
    let (source_volume, target_volume) = match (index64(&before), index64(&destination)) {
        (
            WindowsFileIdentity::WindowsFileIndex64 { volume: source, .. },
            WindowsFileIdentity::WindowsFileIndex64 { volume: target, .. },
        ) => (source, target),
        _ => return Err(NativeError::Unavailable),
    };
    if source_volume != target_volume {
        return Err(NativeError::Unavailable);
    }
    let name: Vec<_> = name.encode_utf16().collect();
    let length = size_of::<FILE_RENAME_INFORMATION>() + name.len() * 2;
    let mut buffer = vec![0u64; length.div_ceil(8)];
    let mut io = IO_STATUS_BLOCK::default();
    // SAFETY: sized/aligned initialized header with one UTF-16 filename tail;
    // destination is the same held fixture parent, ReplaceIfExists stays false.
    let status = unsafe {
        let rename = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        (*rename).RootDirectory = parent.as_raw_handle();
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
            file.as_raw_handle(),
            &mut io,
            buffer.as_ptr().cast(),
            length as u32,
            FileRenameInformation,
        )
    };
    eprintln!("SMB64 nonoverwrite rename status={status:#x}");
    // SAFETY: the synchronous call initialized this union's NTSTATUS member.
    let io_status = unsafe { io.Anonymous.Status };
    if status == STATUS_PENDING || (status >= 0 && io_status < 0) {
        return Err(NativeError::EffectUncertain);
    }
    if status == STATUS_OBJECT_NAME_COLLISION {
        return Err(NativeError::Conflict);
    }
    if status < 0 {
        return Err(NativeError::Unavailable);
    }
    let after = handle_evidence(file).map_err(|_| NativeError::EffectUncertain)?;
    if index64(&after) != index64(&before) {
        return Err(NativeError::EffectUncertain);
    }
    Ok(())
}

fn write_current(
    file: &mut File,
    expected: &WindowsHandleIdentityEvidence,
    bytes: &[u8],
) -> Result<WindowsHandleIdentityEvidence, NativeError> {
    if bytes.len() > 1_048_576 {
        return Err(NativeError::LimitExceeded);
    }
    if handle_evidence(file)? != *expected {
        return Err(NativeError::VersionConflict);
    }
    file.seek(SeekFrom::Start(0)).map_err(io_error)?;
    file.write_all(bytes)
        .map_err(|_| NativeError::EffectUncertain)?;
    file.sync_all().map_err(|_| NativeError::EffectUncertain)?;
    let after = handle_evidence(file).map_err(|_| NativeError::EffectUncertain)?;
    if index64(&after) != index64(expected) || after.metadata.length != bytes.len() as u64 {
        return Err(NativeError::EffectUncertain);
    }
    Ok(after)
}

#[test]
fn exact_local_handle_reports_tagged_widths_without_changing_domain_identity() {
    let (path, root) = super::super::tests::fixture();
    eprintln!("local identity evidence fixture: {}", path.display());
    let normal = root.snapshot().expect("existing 128-bit native contract");
    let evidence = root.identity_evidence().expect("same held object evidence");
    assert_eq!(
        evidence.file_id_128,
        WindowsApiEvidence::Available(WindowsFileIdentity::WindowsFileId128 {
            volume: normal.identity.id128_parts().expect("ordinary ID128").0,
            file_id: normal.identity.id128_parts().expect("ordinary ID128").1,
        })
    );
    let id64 = index64(&evidence);
    let id128 = match evidence.file_id_128 {
        WindowsApiEvidence::Available(identity) => identity,
        _ => panic!("normal native fixture requires ID128"),
    };
    assert_ne!(
        id64, id128,
        "equal integer prefixes never erase the width tag"
    );
}

#[test]
#[ignore = "exact child invoked only by the user-approved UUID SMB fixture test"]
fn exact_owned_smb_fixture_read_only_child() {
    let name = std::env::var("YICHEN_OWNED_SMB_UUID").expect("parent generated exact UUID");
    assert!(owned_fixture_name(&name));
    let expected = std::env::var("YICHEN_OWNED_SMB_IDENTITY").expect("parent actual entity");
    let remote = std::env::var_os("YICHEN_OWNED_SMB_REMOTE").expect("parent actual Windows source");
    let route =
        std::env::var_os("YICHEN_OWNED_SMB_NATIVE_ROUTE").expect("parent actual Windows route");
    let root = approved_root(Some((&remote, &route)));
    let root_evidence = root.snapshot().expect("current root evidence");
    assert_eq!(
        format!("{:?}", index64(&root_evidence)),
        std::env::var("YICHEN_OWNED_SMB_ROOT_IDENTITY").expect("parent root entity")
    );
    let directory = relative_open(&root.file, &name, FILE_OPEN, true, false, false, null_mut())
        .expect("only the exact new owned UUID child");
    let mut file = relative_open(
        &directory,
        "renamed.bin",
        FILE_OPEN,
        false,
        false,
        false,
        null_mut(),
    )
    .expect("only own fixed synthetic file");
    let evidence = handle_evidence(&file).expect("new process actual held entity");
    assert_eq!(format!("{:?}", index64(&evidence)), expected);
    assert_eq!(
        evidence.metadata.creation_time.to_string(),
        std::env::var("YICHEN_OWNED_SMB_FILE_BIRTH").expect("parent actual file creation time")
    );
    let mut bytes = [0u8; b"small synthetic SMB64 identity evidence".len()];
    file.read_exact(&mut bytes)
        .expect("fixed synthetic bytes only");
    assert_eq!(&bytes, b"small synthetic SMB64 identity evidence");
    root.snapshot().expect("mapping unchanged after child read");
    eprintln!("SMB64 child-process identity: {:?}", index64(&evidence));
}

#[test]
#[ignore = "requires escalation for only the approved root plus one new UUID child"]
fn exact_approved_smb64_uuid_capabilities_and_new_handles() {
    let root = approved_root(None);
    let root_before = root.snapshot().expect("actual strict root-only evidence");
    eprintln!("SMB64 root-only evidence: {root_before:?}");
    let name = fixture_name();
    assert!(owned_fixture_name(&name));
    eprintln!(r"SMB64 new fixture retained: Z:\database\codex测试用\{name}");
    root.mapping
        .unchanged()
        .expect("current mapping before first write");
    let directory = relative_open(
        &root.file,
        &name,
        FILE_CREATE,
        true,
        false,
        false,
        null_mut(),
    )
    .expect("one fresh CREATE_NEW UUID directory, approved root never removed");
    let directory_before = handle_evidence(&directory).expect("new directory evidence");
    root.mapping
        .unchanged()
        .expect("same Windows route after create");
    let mut file = relative_open(
        &directory,
        "bytes.bin",
        FILE_CREATE,
        false,
        true,
        true,
        null_mut(),
    )
    .expect("strict relative CREATE_NEW synthetic file");
    let before = handle_evidence(&file).expect("exact new-file version");
    let bytes = b"small synthetic SMB64 identity evidence";
    root.mapping
        .unchanged()
        .expect("same mapping before bytes effect");
    let written =
        write_current(&mut file, &before, bytes).expect("bounded CAS/sync synthetic write");
    assert_eq!(
        write_current(&mut file, &before, b"must never replace newer bytes"),
        Err(NativeError::VersionConflict)
    );
    file.seek(SeekFrom::Start(0))
        .expect("bounded synthetic read offset");
    let mut read = vec![0u8; bytes.len()];
    file.read_exact(&mut read)
        .expect("only our synthetic bytes");
    assert_eq!(read, bytes);
    assert!(matches!(
        relative_open(
            &directory,
            "bytes.bin",
            FILE_CREATE,
            false,
            true,
            true,
            null_mut()
        ),
        Err(NativeError::Conflict)
    ));
    assert_eq!(
        handle_evidence(&file).expect("CREATE_NEW leaves original unchanged"),
        written
    );
    root.mapping
        .unchanged()
        .expect("same mapping before collision fixture");
    let collision = relative_open(
        &directory,
        "collision.bin",
        FILE_CREATE,
        false,
        true,
        true,
        null_mut(),
    )
    .expect("our explicit rename collision target");
    let collision_id = index64(&handle_evidence(&collision).expect("exact collision entity"));
    drop(collision);
    root.mapping
        .unchanged()
        .expect("same mapping before rename effects");
    assert_eq!(
        rename_owned(&file, &directory, "collision.bin"),
        Err(NativeError::Conflict)
    );
    rename_owned(&file, &directory, "renamed.bin").expect("same-parent handle nonoverwrite rename");
    let committed_id = index64(&handle_evidence(&file).expect("actual same entity after rename"));
    assert_eq!(committed_id, index64(&before));
    drop(file);
    let first = relative_open(
        &directory,
        "renamed.bin",
        FILE_OPEN,
        false,
        false,
        false,
        null_mut(),
    )
    .expect("first new read-only handle");
    let second = relative_open(
        &directory,
        "renamed.bin",
        FILE_OPEN,
        false,
        false,
        false,
        null_mut(),
    )
    .expect("second new read-only handle");
    for current in [&first, &second] {
        assert_eq!(
            index64(&handle_evidence(current).expect("new handle identity")),
            committed_id
        );
    }
    let collision = relative_open(
        &directory,
        "collision.bin",
        FILE_OPEN,
        false,
        false,
        false,
        null_mut(),
    )
    .expect("exact unchanged collision target");
    assert_eq!(
        index64(&handle_evidence(&collision).expect("collision preserved")),
        collision_id
    );
    drop((first, second, collision));

    let descriptor = owner_only_descriptor().expect("existing owner-only native descriptor");
    root.mapping
        .unchanged()
        .expect("same mapping before private fixture");
    match relative_open(
        &directory,
        "private-control",
        FILE_CREATE,
        true,
        false,
        false,
        descriptor.0,
    ) {
        Ok(private) => eprintln!(
            "SMB64 owner-only ACL verification: {:?}",
            verify_private(&private)
        ),
        Err(error) => eprintln!("SMB64 owner-only directory create unavailable: {error:?}"),
    }
    let mut child = Command::new(std::env::current_exe().expect("exact fixture executable"))
        .args([
            "--exact",
            "windows::identity_evidence::tests::exact_owned_smb_fixture_read_only_child",
            "--ignored",
            "--nocapture",
        ])
        .env("YICHEN_OWNED_SMB_UUID", &name)
        .env("YICHEN_OWNED_SMB_IDENTITY", format!("{committed_id:?}"))
        .env("YICHEN_OWNED_SMB_REMOTE", &root.mapping.remote)
        .env(
            "YICHEN_OWNED_SMB_NATIVE_ROUTE",
            OsString::from_wide(&root.mapping.native_route),
        )
        .env(
            "YICHEN_OWNED_SMB_ROOT_IDENTITY",
            format!("{:?}", index64(&root_before)),
        )
        .env(
            "YICHEN_OWNED_SMB_FILE_BIRTH",
            written.metadata.creation_time.to_string(),
        )
        .stdin(Stdio::null())
        .spawn()
        .expect("our read-only child process only");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("only our child status") {
            assert!(
                status.success(),
                "new-process evidence, not perpetual identity proof"
            );
            break;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().expect("stop only the owned read-only child");
            child.wait().expect("owned child actually exits");
            panic!("read-only SMB child timed out; no writes or cleanup dispatched by it");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let root_after = root
        .snapshot()
        .expect("same route and actual root after fixture");
    assert_eq!(index64(&root_before), index64(&root_after));
    assert_eq!(
        index64(&directory_before),
        index64(&handle_evidence(&directory).expect("own directory retained"))
    );
    // No directory enumeration, parent opens, user data, recursive cleanup,
    // credential changes, authorized-root deletion or production 64-bit grants.
}
