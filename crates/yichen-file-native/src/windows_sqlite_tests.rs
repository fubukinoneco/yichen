use super::super::*;
use super::{fixture, set_junction};

#[test]
fn private_library_target_requires_actual_close_before_finish_into_owned_staging() {
    use std::io::Read;

    let (path, root) = fixture();
    let private = root
        .create_private_directory("library-target")
        .expect("new private library area");
    let mut target = private
        .create_private_library_target("snapshot.sqlite", 262_144)
        .expect("new library target");
    let original = target.snapshot().expect("pending original metadata");
    let mut live_connection = None;
    target.with_library_writer(|generated| {
        assert!(generated.as_os_str().to_string_lossy().starts_with(r"\\?\GLOBALROOT\Device\HarddiskVolume"));
        let connection = rusqlite::Connection::open_with_flags(generated,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE).expect("real SQLite opens generated target");
        connection.execute_batch("PRAGMA journal_mode=MEMORY; PRAGMA temp_store=MEMORY; PRAGMA max_page_count=64; CREATE TABLE snapshot (body TEXT NOT NULL); INSERT INTO snapshot VALUES ('synthetic-live-snapshot');")
            .expect("fixed target-only SQLite work");
        live_connection = Some(connection);
        Ok(())
    }).expect("worker reports success while a real connection intentionally stays live");

    assert!(
        matches!(target.try_finish_into_staging(), Err(NativeError::Conflict)),
        "a worker close report cannot seal through a live SQLite connection"
    );
    assert_eq!(
        target
            .snapshot()
            .expect("unresolved retains original witness")
            .identity,
        original.identity
    );
    assert_eq!(
        target.with_library_writer(|_| panic!("worker must never run twice")),
        Err(NativeError::Conflict)
    );
    live_connection
        .take()
        .expect("live fixture connection")
        .close()
        .expect("actually close SQLite");

    let mut stage = target
        .try_finish_into_staging()
        .expect("original operation can reclaim after actual close");
    assert_eq!(
        stage.snapshot().expect("finished stage").identity,
        original.identity
    );
    assert_eq!(target.snapshot(), Err(NativeError::Conflict));
    let mut header = [0; 16];
    stage
        .read_exact(&mut header)
        .expect("bounded held staging read");
    assert_eq!(&header, b"SQLite format 3\0");
    stage
        .try_remove_owned()
        .expect("delete only this exact owned staging entity");
    drop(stage);
    assert!(!path.join("library-target").join("snapshot.sqlite").exists());
}

#[test]
fn private_library_target_failed_worker_budget_and_replacement_never_publish_or_delete_other_entity()
 {
    let (path, root) = fixture();
    let private = root
        .create_private_directory("library-failure")
        .expect("new private library area");
    let mut oversized = private
        .create_private_library_target("oversized.bin", 8)
        .expect("new bounded target");
    assert_eq!(
        oversized.with_library_writer(|generated| {
            std::fs::write(generated, b"more-than-eight")
                .expect("synthetic oversized library output");
            Ok(())
        }),
        Err(NativeError::LimitExceeded)
    );
    assert!(matches!(
        oversized.try_finish_into_staging(),
        Err(NativeError::EffectUncertain)
    ));
    assert_eq!(
        oversized.with_library_writer(|_| panic!("oversized target is not fresh")),
        Err(NativeError::Conflict)
    );
    oversized
        .try_remove_owned()
        .expect("budget failure still allows exact entity retirement without export");
    assert!(!path.join("library-failure").join("oversized.bin").exists());

    let mut failed = private
        .create_private_library_target("failed.bin", 64)
        .expect("new failing target");
    let original = failed
        .snapshot()
        .expect("register original entity before worker");
    let mut owned_path_and_permissions = None;
    assert_eq!(
        failed.with_library_writer(|generated| {
            std::fs::write(generated, b"partial").expect("synthetic partial output");
            let permissions = std::fs::metadata(generated)
                .expect("own fixture metadata")
                .permissions();
            let mut readonly = permissions.clone();
            readonly.set_readonly(true);
            std::fs::set_permissions(generated, readonly)
                .expect("inject exact entity deletion refusal");
            owned_path_and_permissions = Some((generated.to_owned(), permissions));
            Err(NativeError::Unavailable)
        }),
        Err(NativeError::Unavailable)
    );
    assert!(matches!(
        failed.try_finish_into_staging(),
        Err(NativeError::EffectUncertain)
    ));
    assert!(matches!(
        failed.try_remove_owned(),
        Err(NativeError::EffectUncertain | NativeError::AccessDenied)
    ));
    assert_eq!(
        failed
            .snapshot()
            .expect("failed cleanup retains metadata handle")
            .identity,
        original.identity
    );
    let (generated, permissions) =
        owned_path_and_permissions.expect("only a test-local fixture path");
    std::fs::set_permissions(&generated, permissions)
        .expect("undo only own injected readonly attribute");
    let moved = path.join("library-failure").join("retained-original.bin");
    std::fs::rename(&generated, &moved).expect("simulate external move after writer release");
    let replacement = private
        .create_staging("failed.bin")
        .expect("synthetic same-name replacement");
    let replacement_identity = replacement
        .snapshot()
        .expect("replacement metadata")
        .identity;
    assert_ne!(replacement_identity, original.identity);
    drop(replacement);
    assert_eq!(failed.try_remove_owned(), Err(NativeError::VersionConflict));
    assert_eq!(failed.original_identity(), original.identity);
    assert_eq!(
        failed.with_library_writer(|_| panic!("failed target is not fresh")),
        Err(NativeError::Conflict)
    );
    let replacement = private
        .0
        .open_file(OsStr::new("failed.bin"), false)
        .expect("strict read of own replacement");
    assert_eq!(
        replacement
            .snapshot()
            .expect("replacement must remain untouched")
            .identity,
        replacement_identity
    );
    assert!(
        moved.exists(),
        "original unresolved entity stays preserved for owner recovery"
    );
    assert!(path.join("library-failure").join("failed.bin").exists());
}

fn open_library_candidate(parent: &NativeDirectory, name: &str, create: bool, data: bool) -> File {
    validate_new_name(name).expect("one fixture segment");
    let mut raw: Vec<_> = name.encode_utf16().collect();
    let mut unicode = UNICODE_STRING {
        Length: (raw.len() * 2) as u16,
        MaximumLength: (raw.len() * 2) as u16,
        Buffer: raw.as_mut_ptr(),
    };
    let descriptor = create.then(|| owner_only_descriptor().expect("private fixture DACL"));
    let attrs = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.handle().unwrap(),
        ObjectName: &mut unicode,
        Attributes: OBJ_DONT_REPARSE,
        SecurityDescriptor: descriptor.as_ref().map_or(null(), |value| value.0.cast()),
        SecurityQualityOfService: null_mut(),
    };
    let mut handle = null_mut();
    let mut io = IO_STATUS_BLOCK::default();
    let access = FILE_READ_ATTRIBUTES
        | READ_CONTROL
        | SYNCHRONIZE
        | if data {
            FILE_READ_DATA | FILE_WRITE_DATA
        } else {
            0
        };
    // SAFETY: test-only one-component FILE_CREATE/FILE_OPEN under a held native
    // parent, no DELETE access, privileges, inheritance, or no-follow downgrade.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access,
            &attrs,
            &mut io,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            if create { FILE_CREATE } else { FILE_OPEN },
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            null(),
            0,
        )
    };
    assert_eq!(status, 0, "exact candidate create/open status");
    assert_eq!(
        unsafe { io.Anonymous.Status },
        0,
        "completed synchronous candidate"
    );
    assert!(!handle.is_null() && handle != INVALID_HANDLE_VALUE);
    // SAFETY: successful NtCreateFile returned this unique owned live handle.
    let file = unsafe { File::from_raw_handle(handle) };
    assert!(
        !snapshot(&file)
            .expect("native candidate identity")
            .directory
    );
    verify_private(&file).expect("actual protected owner-only file DACL");
    file
}

fn delete_expected_candidate(
    parent: &NativePrivateDirectory,
    name: &str,
    expected: ObjectIdentity,
) -> Result<(), NativeError> {
    let file = parent.open_staging(OsStr::new(name))?;
    if file.snapshot()?.identity != expected {
        return Err(NativeError::VersionConflict);
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: strict native fixed handle has DELETE; expected identity was
    // checked before this same-entity effect, without acting on a pathname.
    if unsafe {
        SetFileInformationByHandle(
            file.file.as_raw_handle(),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    } == 0
    {
        return Err(NativeError::EffectUncertain);
    }
    Ok(())
}

#[test]
fn data_rw_library_witness_keeps_sqlite_path_and_exact_cleanup_bound() {
    let (path, root) = fixture();
    let path: PathBuf = path.components().collect();
    eprintln!("SQLite data-witness fixture retained: {}", path.display());
    let ancestor = root
        .create_directory("library-ancestor")
        .expect("new held ancestor");
    let private = ancestor
        .create_private_directory("owned-db")
        .expect("private target owner");
    let ancestor_identity = ancestor.snapshot().unwrap().identity;
    let private_identity = private.identity().unwrap();
    let outside = root
        .create_directory("synthetic-outside")
        .expect("new alternate only");
    drop(
        outside
            .create_file("capture.sqlite")
            .expect("unrelated synthetic file"),
    );
    let writer = open_library_candidate(&private.0, "capture.sqlite", true, true);
    let original = snapshot(&writer).expect("exact created library entity");
    let metadata = open_library_candidate(&private.0, "capture.sqlite", false, false);
    let library_path = path.join("library-ancestor/owned-db/capture.sqlite");
    let conn = rusqlite::Connection::open_with_flags(
        &library_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .expect("actual bundled SQLite compatible with data-RW/no-delete writer");
    conn.execute_batch(
        "PRAGMA journal_mode=MEMORY; PRAGMA temp_store=MEMORY; PRAGMA synchronous=FULL; \
         PRAGMA page_size=4096; PRAGMA max_page_count=64; \
         CREATE TABLE native_probe(id INTEGER PRIMARY KEY, body BLOB NOT NULL); \
         INSERT INTO native_probe VALUES(1,x'73796e7468657469632d6f6e6c79');",
    )
    .expect("fixed bounded synthetic SQLite write only");
    let body: Vec<u8> = conn
        .query_row("SELECT body FROM native_probe WHERE id=1", [], |row| {
            row.get(0)
        })
        .expect("actual SQLite contents");
    assert_eq!(body, b"synthetic-only");
    assert_eq!(snapshot(&writer).unwrap().identity, original.identity);
    assert!(snapshot(&writer).unwrap().length > 0);
    assert!(!library_path.with_extension("sqlite-journal").exists());
    assert!(!library_path.with_extension("sqlite-wal").exists());
    assert!(std::fs::rename(&library_path, path.join("replaced.sqlite")).is_err());
    assert!(
        set_junction(
            &path.join("library-ancestor/owned-db"),
            &path.join("synthetic-outside")
        )
        .is_err(),
        "held nonempty private parent cannot redirect"
    );
    assert!(
        set_junction(
            &path.join("library-ancestor"),
            &path.join("synthetic-outside")
        )
        .is_err(),
        "held nonempty ancestor cannot redirect"
    );
    assert_eq!(private.identity().unwrap(), private_identity);
    assert_eq!(ancestor.snapshot().unwrap().identity, ancestor_identity);
    assert!(
        matches!(
            private.open_staging(OsStr::new("capture.sqlite")),
            Err(NativeError::Conflict)
        ),
        "cleanup cannot acquire DELETE while the data witness is alive"
    );
    conn.close()
        .expect("actual SQLite connection closed before witness handoff");
    assert!(
        std::fs::rename(&library_path, path.join("replaced.sqlite")).is_err(),
        "SQLite close does not release the real data witness"
    );
    drop(writer);
    assert_eq!(snapshot(&metadata).unwrap().identity, original.identity);
    delete_expected_candidate(&private, "capture.sqlite", original.identity)
        .expect("exact expected entity cleanup after data witness handoff");
    drop(metadata);
    assert!(!library_path.exists());

    let writer = open_library_candidate(&private.0, "race.sqlite", true, true);
    let expected = snapshot(&writer).unwrap().identity;
    let retained = open_library_candidate(&private.0, "race.sqlite", false, false);
    drop(writer);
    std::fs::rename(
        path.join("library-ancestor/owned-db/race.sqlite"),
        path.join("library-ancestor/owned-db/held-original.sqlite"),
    )
    .expect("synthetic replacement after data witness release");
    let replacement = private
        .create_staging("race.sqlite")
        .expect("new unrelated replacement");
    let replacement_identity = replacement.snapshot().unwrap().identity;
    drop(replacement);
    assert_eq!(
        delete_expected_candidate(&private, "race.sqlite", expected),
        Err(NativeError::VersionConflict),
        "handoff mismatch must not delete replacement"
    );
    assert_eq!(
        snapshot(&retained).unwrap().identity,
        expected,
        "failed exact cleanup retains actual original ownership witness"
    );
    assert_eq!(
        private
            .open_staging(OsStr::new("race.sqlite"))
            .unwrap()
            .snapshot()
            .unwrap()
            .identity,
        replacement_identity
    );
    assert!(
        path.join("library-ancestor/owned-db/held-original.sqlite")
            .exists()
    );
    assert!(path.join("synthetic-outside/capture.sqlite").exists());
}

#[test]
fn sqlite_path_candidate_retains_identity_but_does_not_freeze_ancestor_reparse() {
    let (path, root) = fixture();
    // NT reparse substitute names do not accept the DOS API's forward-slash
    // spelling; rebuilding components uses Windows separators without IO.
    let path: PathBuf = path.components().collect();
    eprintln!("SQLite candidate fixture: {}", path.display());
    let source = root
        .create_directory("sqlite-parent")
        .expect("owned candidate parent");
    let outside = root
        .create_directory("synthetic-outside")
        .expect("owned alternate only");
    let target = source
        .create_file("capture.sqlite")
        .expect("new synthetic capture");
    let original = target.snapshot().expect("exact initial entity");
    drop(target);
    let alternate = outside
        .create_file("capture.sqlite")
        .expect("synthetic alternate");
    let alternate_identity = alternate.snapshot().expect("alternate entity").identity;
    drop(alternate);

    let raw: Vec<_> = path
        .join("sqlite-parent/capture.sqlite")
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: test-only owned synthetic target. This models a metadata witness,
    // not a production library adapter and never expands ordinary native sharing.
    let handle = unsafe {
        CreateFileW(
            raw.as_ptr(),
            FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    assert_ne!(handle, INVALID_HANDLE_VALUE, "metadata witness opens");
    // SAFETY: CreateFileW returned a valid, uniquely owned handle; File assumes
    // ownership here and is the only object that will close it.
    let witness = unsafe { File::from_raw_handle(handle) };
    assert_eq!(
        snapshot(&witness).expect("held exact target").identity,
        original.identity
    );
    let library_path = path.join("sqlite-parent/capture.sqlite");
    let writer = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&library_path)
        .expect("standard read/write sharing is actually compatible");
    assert_eq!(
        snapshot(&writer)
            .expect("actual library-style open")
            .identity,
        original.identity
    );
    drop(writer);
    let moved_path = path.join("held-original.sqlite");
    let rename = std::fs::rename(&library_path, &moved_path);
    eprintln!("SQLite candidate no-delete witness rename result: {rename:?}");
    if rename.is_ok() {
        let moved = std::fs::File::open(&moved_path).expect("our moved synthetic entity");
        assert_eq!(
            snapshot(&moved).expect("actual moved target").identity,
            original.identity
        );
        drop(moved);
    } else {
        assert_eq!(
            rename.err().and_then(|error| error.raw_os_error()),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
    }

    let changed = set_junction(&path.join("sqlite-parent"), &path.join("synthetic-outside"));
    eprintln!("SQLite candidate parent reparse result: {changed:?}");
    if changed.is_ok() {
        let redirected = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&library_path)
            .expect("actual standard path resolution after parent change");
        assert_eq!(
            snapshot(&redirected)
                .expect("redirected actual entity")
                .identity,
            alternate_identity
        );
        assert_ne!(alternate_identity, original.identity);
        assert_eq!(
            snapshot(&witness)
                .expect("original witness remains stable")
                .identity,
            original.identity
        );
        assert!(matches!(source.snapshot(), Err(NativeError::UnsafeObject)));
        eprintln!(
            "SQLite path callback candidate is not safe: unchanged witness does not prove library target"
        );
    } else {
        eprintln!(
            "SQLite candidate parent was rejected on this fixture; rejection is not a general no-follow proof"
        );
    }
    // Never follow the changed parent to clean anything. All owned fixtures stay
    // for evidence; there is no callback, database query, recursive delete or ACL edit.
}
