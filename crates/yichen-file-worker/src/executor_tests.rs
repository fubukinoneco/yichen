use super::*;
use crate::caps::TestObject;
use std::sync::Condvar;
use std::time::Duration;
use yichen_file_native::{ObjectIdentity, ObjectSnapshot, WindowsIdentityScheme};

// No OS handles or SMB calls: barriers exercise the real execution lanes and
// last-Arc ownership, not a claim that Windows CloseHandle was made to stall.
fn store() -> Arc<CapStore> {
    Arc::new(CapStore::new("a".repeat(64), "b".repeat(64)))
}
fn snapshot(id: u8) -> ObjectSnapshot {
    ObjectSnapshot {
        identity: ObjectIdentity::WindowsFileId128 { volume: 1, file_id: [id; 16] },
        directory: false, length: 8, creation_time: 1, last_write_time: 2,
        change_time: 3, attributes: 0,
    }
}
fn probe(
    store: &CapStore, root: &str, slow: bool, kind: Kind, parent: Option<Arc<Record>>,
    on_drop: Option<Box<dyn FnOnce() + Send + Sync>>,
) -> Cap {
    store.insert(store.reserve().unwrap(), Object::Test(TestObject {
        kind, snapshot: Some(snapshot(1)), on_drop,
    }), parent, root.into(), slow, WindowsIdentityScheme::WindowsFileId128).unwrap()
}
fn known_file(store: &CapStore, root: &str, id: u8, slow: bool) -> Cap {
    let cap = probe(store, root, slow, Kind::File, None, None);
    store.get(&cap).unwrap().remember_file_snapshot(snapshot(id));
    cap
}
fn read(store: &CapStore, id: u64, cap: &Cap, expected: ObjectSnapshot) -> Work {
    request_work(store, RequestWork { id, view: None, bytes: Vec::new(), command: Command::Read {
        cap: cap.clone(), expected: expected.into(), offset: 0, length: 4,
    }}).unwrap()
}
fn inspect_lanes() -> (Vec<mpsc::SyncSender<Work>>, Vec<mpsc::Receiver<Work>>) {
    (0..3).map(|_| mpsc::sync_channel(1)).unzip()
}
fn vacant() -> Vec<Option<Active>> {
    (0..3).map(|_| None).collect()
}

#[test]
fn display_idle_maintenance_dispatches_without_requests_and_never_uses_the_write_lane() {
    let (lanes, receivers) = inspect_lanes();
    let mut active = vacant();
    let mut due = Some(Instant::now());
    dispatch_display_reap(&lanes, &mut active, &mut due).unwrap();
    assert!(due.is_none());
    assert_eq!(active[0].as_ref().unwrap().id, 0);
    assert!(active[2].is_none());
    assert!(matches!(receivers[0].try_recv().unwrap().operation, WorkOperation::ReapDisplay));
    assert!(receivers[2].try_recv().is_err());
    let mut due = Some(Instant::now());
    dispatch_display_reap(&lanes, &mut active, &mut due).unwrap();
    assert!(due.is_some(), "one maintenance/garbage lane runs at a time");
    active[0] = None;
    dispatch_display_reap(&lanes, &mut active, &mut due).unwrap();
    assert!(due.is_none());
}

#[cfg(feature = "read-diagnostics")]
fn owned_display_cap(store: &CapStore, label: &str) -> (std::path::PathBuf, Cap, Cap) {
    use std::{fs, path::PathBuf, time::{SystemTime, UNIX_EPOCH}};
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let approved = workspace.join(".validation/r5-20261013/owned-drive");
    let anchor = NativeDirectory::open_trusted(&approved).unwrap();
    assert!(anchor.snapshot().unwrap().identity.id128_parts().is_some());
    drop(anchor);
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let fixture = approved.join(format!("worker-display-{label}-{}-{stamp}", std::process::id()));
    fs::create_dir(&fixture).unwrap();
    assert_eq!(fixture.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
    for index in 0..8 { fs::File::create(fixture.join(format!("owned-{index}.bin"))).unwrap(); }
    println!("WORKER_DISPLAY_LIFECYCLE owned fixture retained: {}", fixture.display());
    let directory = NativeDirectory::open_browse_connected_with_scheme(&yichen_file_native::ConnectedRoot {
        path: fixture.clone(), source: fixture.as_os_str().to_owned(), label: "Owned cursor lifecycle".into(), network: false,
    }, Some(WindowsIdentityScheme::WindowsFileId128)).unwrap();
    let cursor = directory.open_display_cursor().unwrap();
    let root = store.insert(store.reserve().unwrap(), Object::Directory(directory), None,
        "c".repeat(64), false, WindowsIdentityScheme::WindowsFileId128).unwrap();
    let parent = store.get(&root).unwrap();
    let cap = store.insert(store.reserve().unwrap(), Object::DisplayCursor(Mutex::new(cursor)), Some(parent),
        root.root.clone(), false, WindowsIdentityScheme::WindowsFileId128).unwrap();
    (fixture, root, cap)
}

#[cfg(feature = "read-diagnostics")]
#[test]
#[ignore = "fresh owned I: native metadata; controlled monotonic idle deadline and real cap retirement, no PG/App/GUI"]
fn owned_display_expiry_releases_payload_without_old_cursor_access_and_disposes_only_last_arc() {
    let store = store();
    let (_fixture, root, cap) = owned_display_cap(&store, "expiry");
    let unrelated = probe(&store, &root.root, false, Kind::PrivateDirectory, None, None);
    store.release(&unrelated);
    let record = store.get(&cap).unwrap();
    let weak = Arc::downgrade(&record);
    let Object::DisplayCursor(cursor) = &record.object else { panic!("real display cap"); };
    let before = cursor.lock().unwrap().diagnostic_snapshot_usage();
    assert_eq!(before.0, 8); assert!(before.2);
    let guard = cursor.lock().unwrap();
    assert_eq!(store.reap_display_cursors(Instant::now() + Duration::from_secs(301)), 0);
    assert!(store.get(&cap).is_ok(), "active cursor guard is not interrupted");
    drop(guard);
    assert_eq!(store.reap_display_cursors(Instant::now() + Duration::from_secs(301)), 0,
        "an outstanding Arc keeps the fixed cursor container, not the expired payload");
    assert_eq!(store.get(&cap).err(), Some(NativeError::Unavailable));
    assert!(!cursor.lock().unwrap().diagnostic_snapshot_usage().2);
    assert_eq!(store.used(), 3);
    drop(record);
    assert_eq!(store.reap_display_cursors(Instant::now()), 1);
    assert!(weak.upgrade().is_none());
    assert_eq!(store.used(), 2, "root and unrelated private garbage retain their original quota");
    assert_eq!(store.garbage_candidate(false).unwrap().id, unrelated.id);
    assert!(store.get(&root).is_ok());
    println!("WORKER_DISPLAY_LIFECYCLE expired_payload_released=true cursor_disposed_after_last_arc=true unrelated_private_untouched=true");
}

#[cfg(feature = "read-diagnostics")]
#[test]
#[ignore = "fresh owned I: cursor and fixed cap-limit admission; metadata only, no PG/App/GUI"]
fn owned_display_admission_reclaims_released_cursor_before_cap_quota_without_generic_gc() {
    let store = store();
    let (_fixture, root, released) = owned_display_cap(&store, "admission");
    for _ in 0..CAP_LIMIT - 2 { probe(&store, &root.root, false, Kind::File, None, None); }
    store.release(&released);
    assert_eq!(store.used(), CAP_LIMIT);
    assert_eq!(store.reserve().err(), Some(NativeError::LimitExceeded));
    let view = ViewKey { id: 1, epoch: 1 };
    let (value, _) = execute(&store, Command::OpenDisplayCursor { cap: root.clone() }, &[], Some(&view)).unwrap();
    assert_eq!(value.opened().unwrap().kind, Kind::DisplayCursor);
    assert_eq!(store.used(), CAP_LIMIT);
    assert!(store.get(&released).is_err());
    store.release(value.opened().unwrap());
    assert_eq!(store.reap_display_cursors(Instant::now()), 1);
    assert_eq!(store.used(), CAP_LIMIT - 1, "unrelated file caps were not reclaimed to obtain admission");
    println!("WORKER_DISPLAY_LIFECYCLE released_cursor_reclaimed_before_new_admission=true generic_file_caps_preserved=true");
}

#[cfg(feature = "read-diagnostics")]
#[test]
#[ignore = "fresh synthetic I: metadata, normal executor, no PG/SMB/App/GUI"]
fn owned_member_names_bind_the_fresh_directory_scope_and_retire_idle_payload() {
    let store = store();
    let (fixture, viewed, old_display) = owned_display_cap(&store, "member-names");
    store.release(&old_display);
    let strict = store.insert(store.reserve().unwrap(), Object::Directory(NativeDirectory::open_trusted(&fixture).unwrap()),
        None, viewed.root.clone(), false, WindowsIdentityScheme::WindowsFileId128).unwrap();
    let view = ViewKey { id: 1, epoch: 1 };
    let nonce = ViewKey { id: 2, epoch: 1 };
    let capture = |directory: &Cap, scope: Option<&ViewKey>| execute(&store,
        Command::CaptureMemberNames { cap: directory.clone(), start: 1 }, &[], scope);
    assert_eq!(capture(&strict, None).err(), Some(NativeError::AccessDenied));
    let strict_names = capture(&strict, Some(&nonce)).unwrap().0.opened().unwrap().clone();
    let viewed_names = capture(&viewed, Some(&view)).unwrap().0.opened().unwrap().clone();
    let read = |snapshot: &Cap, directory: &Cap, scope: Option<&ViewKey>| execute(&store,
        Command::ReadMemberNames { cap: snapshot.clone(), directory: directory.clone(), offset: 1, limit: 2 }, &[], scope);
    for (snapshot, directory, scope) in [(&strict_names, &strict, &nonce), (&viewed_names, &viewed, &view)] {
        for _ in 0..2 {
            let (value, _) = read(snapshot, directory, Some(scope)).unwrap();
            assert!(matches!(value, Value::Names { names, more: true } if names.len() == 2));
        }
        assert_eq!(read(snapshot, directory, None).err(), Some(NativeError::AccessDenied));
    }
    assert_eq!(read(&strict_names, &strict, Some(&view)).err(), Some(NativeError::AccessDenied));
    assert_eq!(read(&strict_names, &viewed, Some(&nonce)).err(), Some(NativeError::AccessDenied));
    assert_eq!(read(&viewed_names, &strict, Some(&view)).err(), Some(NativeError::AccessDenied));
    assert_eq!(store.reap_display_cursors(Instant::now() + Duration::from_secs(31)), 2);
    assert_eq!(read(&strict_names, &strict, Some(&nonce)).err(), Some(NativeError::Unavailable));
    assert!(matches!(execute(&store, Command::List { cap: strict, skip: 1, limit: 2 }, &[], None).unwrap().0,
        Value::Names { names, more: true } if names.len() == 2));
}

#[test]
fn read_keys_require_actual_observation_and_root_fallback_overlaps_files() {
    let store = store();
    let root = "c".repeat(64);
    let unknown = probe(&store, &root, false, Kind::File, None, None);
    assert_eq!(read(&store, 1, &unknown, snapshot(1)).key, ReadKey::Root(root.clone()));
    let a = known_file(&store, &root, 1, false);
    let alias = known_file(&store, &root, 1, false);
    let other_root_alias = known_file(&store, &"d".repeat(64), 1, false);
    let b = known_file(&store, &root, 2, false);
    let a_key = read(&store, 2, &a, snapshot(1)).key;
    let alias_key = read(&store, 3, &alias, snapshot(1)).key;
    let b_key = read(&store, 4, &b, snapshot(2)).key;
    assert!(a_key.conflicts(&alias_key), "different caps cannot disguise the same entity");
    assert!(a_key.conflicts(&read(&store, 10, &other_root_alias, snapshot(1)).key),
        "an internal root alias cannot disguise the same file ID/birth");
    assert!(!a_key.conflicts(&b_key));
    let fallback = ReadKey::Root(root.clone());
    assert!(fallback.conflicts(&a_key) && a_key.conflicts(&fallback));
    assert!(!ReadKey::Root("d".repeat(64)).conflicts(&a_key));
    assert!(!ReadKey::Garbage.conflicts(&fallback) && !ReadKey::Garbage.conflicts(&a_key));
    let mut changed = snapshot(1);
    changed.creation_time += 1;
    assert_eq!(read(&store, 5, &a, changed).key, fallback);
    let metadata = request_work(&store, RequestWork { id: 6, view: None, bytes: Vec::new(),
        command: Command::Snapshot { cap: a.clone() } }).unwrap();
    assert_eq!(metadata.key, ReadKey::Root(root.clone()));

    let (lanes, receivers) = inspect_lanes();
    let mut active = vacant();
    let mut reads = VecDeque::from([read(&store, 7, &a, snapshot(1)), read(&store, 8, &b, snapshot(2))]);
    let mut writes = VecDeque::new();
    let mut streak = 0;
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(active[..READ_SLOTS].iter().flatten().count(), 2);
    assert_eq!(receivers[0].try_recv().unwrap().id, 7);
    assert_eq!(receivers[1].try_recv().unwrap().id, 8);
    active[1] = None;
    reads.push_back(metadata);
    reads.push_back(read(&store, 9, &b, snapshot(2)));
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert!(active[1].is_none(), "a later file cannot starve/bypass an earlier root fallback");
    assert_eq!(reads.len(), 2);
    active[0] = None;
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(active[0].as_ref().unwrap().id, 6);
    assert!(active[1].is_none(), "root fallback excludes all same-root file keys");
}

#[test]
fn secondary_or_tertiary_rejection_has_one_reply_and_zero_dispatch() {
    let store = store();
    let root = "c".repeat(64);
    let other = "d".repeat(64);
    let file = probe(&store, &root, false, Kind::File, None, None);
    let parent = probe(&store, &root, false, Kind::Directory, None, None);
    let private = probe(&store, &root, false, Kind::PrivateDirectory, None, None);
    let outside = probe(&store, &other, false, Kind::File, None, None);
    let mut old_generation = parent.clone();
    old_generation.generation = "e".repeat(64);
    let mut wrong_source = file.clone();
    wrong_source.source = "f".repeat(64);
    let mut old_file = file.clone();
    old_file.generation = "e".repeat(64);
    let mut move_old_generation = parent.clone();
    move_old_generation.generation = "e".repeat(64);
    let mut move_wrong_source = parent.clone();
    move_wrong_source.source = "f".repeat(64);
    let commands = [
        Command::ConsumeLiveOwnedStaging { cap: private.clone(), file: outside.clone(),
            name: "result.body".encode_utf16().collect(), expected: snapshot(1).into(), max_bytes: 8 },
        Command::ConsumeLiveOwnedStaging { cap: private.clone(), file: old_file,
            name: "result.body".encode_utf16().collect(), expected: snapshot(1).into(), max_bytes: 8 },
        Command::ConsumeLiveOwnedStaging { cap: private.clone(), file: wrong_source.clone(),
            name: "result.body".encode_utf16().collect(), expected: snapshot(1).into(), max_bytes: 8 },
        Command::ReceiveDirectory { cap: private.clone(), parent: outside.clone(),
            name: "source".encode_utf16().collect(), expected: snapshot(1).into(), recycle_name: "recycled".into() },
        Command::ReceiveDirectory { cap: private.clone(), parent: move_old_generation.clone(),
            name: "source".encode_utf16().collect(), expected: snapshot(1).into(), recycle_name: "recycled".into() },
        Command::ReceiveDirectory { cap: private.clone(), parent: move_wrong_source.clone(),
            name: "source".encode_utf16().collect(), expected: snapshot(1).into(), recycle_name: "recycled".into() },
        Command::RestoreDirectory { cap: private.clone(), parent: outside.clone(),
            recycle_name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "restored".into() },
        Command::RestoreDirectory { cap: private.clone(), parent: move_old_generation.clone(),
            recycle_name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "restored".into() },
        Command::RestoreDirectory { cap: private.clone(), parent: move_wrong_source.clone(),
            recycle_name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "restored".into() },
        Command::RestoreFile { cap: private.clone(), parent: outside.clone(),
            recycle_name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "restored.bin".into() },
        Command::RestoreFile { cap: private.clone(), parent: move_old_generation.clone(),
            recycle_name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "restored.bin".into() },
        Command::RestoreFile { cap: private.clone(), parent: move_wrong_source.clone(),
            recycle_name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "restored.bin".into() },
        Command::PublishNewFile { cap: file.clone(), parent: outside.clone(),
            name: "published.bin".into(), expected_stage: snapshot(1).into() },
        Command::PublishNewFile { cap: file.clone(), parent: move_old_generation.clone(),
            name: "published.bin".into(), expected_stage: snapshot(1).into() },
        Command::PublishNewFile { cap: file.clone(), parent: move_wrong_source.clone(),
            name: "published.bin".into(), expected_stage: snapshot(1).into() },
        Command::MoveDirectory { cap: parent.clone(), parent: outside.clone(),
            name: "source".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "moved".into() },
        Command::MoveDirectory { cap: parent.clone(), parent: move_old_generation,
            name: "source".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "moved".into() },
        Command::MoveDirectory { cap: parent.clone(), parent: move_wrong_source,
            name: "source".encode_utf16().collect(), expected: snapshot(1).into(), new_name: "moved".into() },
        Command::Rename { cap: file.clone(), parent: outside.clone(), name: "new.bin".into() },
        Command::Rename { cap: file.clone(), parent: old_generation, name: "new.bin".into() },
        Command::PreserveSecurity { cap: file.clone(), source_file: wrong_source },
        Command::BeginOverwrite { cap: private, parent, stage: outside,
            name: "body.bin".encode_utf16().collect(), expected: snapshot(1).into(),
            expected_original: [0; 32], expected_stage: snapshot(1).into(), expected_new: [0; 32],
            backup_name: "backup.bin".into(), max_backup_bytes: 8 },
    ];
    let (output, replies) = mpsc::sync_channel(8);
    let (lanes, receivers) = inspect_lanes();
    let mut active = vacant();
    let mut reads = VecDeque::new();
    let mut writes = VecDeque::new();
    let mut streak = 0;
    for (index, command) in commands.into_iter().enumerate() {
        let id = index as u64 + 1;
        admit_request(&output, &"a".repeat(64), &"b".repeat(64), &store, &mut reads, &mut writes,
            RequestWork { id, view: None, command, bytes: Vec::new() }).unwrap();
        match replies.try_recv().unwrap().header {
            Header::Reply { id: reply_id, result: Err(error), .. } => {
                assert_eq!(reply_id, id);
                assert_eq!(NativeError::from(error), NativeError::AccessDenied);
            }
            _ => panic!("exactly one rejected reply expected"),
        }
        assert!(matches!(replies.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(reads.is_empty() && writes.is_empty());
        dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
        assert!(active.iter().all(Option::is_none));
        assert!(receivers.iter().all(|rx| matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty))),
            "zero work reaches either data or effect execution lane");
    }
}

#[test]
fn purge_commands_keep_finite_read_and_effect_lanes_and_reject_spoofed_caps() {
    let store = store(); let root = "c".repeat(64);
    let private = probe(&store, &root, false, Kind::PrivateDirectory, None, None);
    let cursor = probe(&store, &root, false, Kind::PurgeCursor, None, None);
    let commands = [
        Command::PurgeSnapshot { cap: private.clone(), name: "recycled".encode_utf16().collect(), expected: snapshot(1).into() },
        Command::OpenPurgeCursor { cap: private.clone(), name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), relative: vec![] },
        Command::NextPurgePage { cap: cursor.clone(), limit: 64 },
        Command::PurgeEntry { cap: private, name: "recycled".encode_utf16().collect(), expected: snapshot(1).into(), relative: vec![] },
    ];
    for (index, command) in commands.into_iter().enumerate() {
        assert_eq!(command.effect(), index == 3); assert_eq!(command.allocates(), index == 1);
        assert!(command.secondary().is_none() && command.tertiary().is_none());
        assert_eq!(command.scope(), root);
        let mut work = request_work(&store, RequestWork { id: index as u64 + 1, view: None, command: command.clone(), bytes: vec![] }).unwrap();
        assert_eq!(work.key, ReadKey::Root(root.clone()));
        if let WorkOperation::Request { command, .. } = &mut work.operation { assert_eq!(command.effect(), index == 3); }
        let wrong_kind = probe(&store, &root, false, Kind::File, None, None);
        let mut wrong = command.clone();
        match &mut wrong {
            Command::PurgeSnapshot { cap, .. } | Command::OpenPurgeCursor { cap, .. }
            | Command::NextPurgePage { cap, .. } | Command::PurgeEntry { cap, .. } => *cap = wrong_kind.clone(),
            _ => unreachable!(),
        }
        let before = store.used();
        assert!(matches!(execute(&store, wrong, &[], None), Err(NativeError::AccessDenied)));
        assert_eq!(store.used(), before, "a refused allocating command releases its reserved slot");
        store.release(&wrong_kind);
        let garbage = store.garbage_candidate(false).unwrap(); store.reclaim(garbage.id);
        for field in 0..3 {
            let mut bad = command.clone();
            let cap = match &mut bad {
                Command::PurgeSnapshot { cap, .. } | Command::OpenPurgeCursor { cap, .. }
                | Command::NextPurgePage { cap, .. } | Command::PurgeEntry { cap, .. } => cap,
                _ => unreachable!(),
            };
            match field { 0 => cap.root = "d".repeat(64), 1 => cap.generation = "e".repeat(64), _ => cap.source = "f".repeat(64) }
            let (output, replies) = mpsc::sync_channel(1); let mut reads = VecDeque::new(); let mut writes = VecDeque::new();
            admit_request(&output, &"a".repeat(64), &"b".repeat(64), &store, &mut reads, &mut writes,
                RequestWork { id: 90, view: None, command: bad, bytes: vec![] }).unwrap();
            assert!(reads.is_empty() && writes.is_empty());
            assert!(matches!(replies.try_recv().unwrap().header, Header::Reply { id: 90, result: Err(_), .. }));
            assert!(matches!(replies.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
    }
    let value = Value::PurgeOpened { cap: cursor.clone(), scheme: wire::Scheme::Id128,
        root_snapshot: snapshot(1).into(), directory_snapshot: snapshot(1).into() };
    assert_eq!(value.opened().unwrap().id, cursor.id, "unclaimed/cancelled replies must release the allocated cursor");
    let before = store.used(); store.release(value.opened().unwrap());
    let garbage = store.garbage_candidate(false).unwrap(); store.reclaim(garbage.id);
    assert_eq!(store.used(), before - 1, "custom opened value follows the same release and original GC contract");
}

#[test]
fn live_owned_transfer_is_an_allocating_effect_and_rejects_active_borrows_before_consumption() {
    let store = store();
    let root = "c".repeat(64);
    let private = probe(&store, &root, false, Kind::PrivateDirectory, None, None);
    let parent = store.get(&private).unwrap();
    let file = probe(&store, &root, false, Kind::File, Some(parent), None);
    let command = Command::ConsumeLiveOwnedStaging { cap: private.clone(), file: file.clone(),
        name: "result.body".encode_utf16().collect(), expected: snapshot(1).into(), max_bytes: 8 };
    assert!(command.effect() && command.allocates());
    assert_eq!(command.primary().unwrap().id, private.id);
    assert_eq!(command.secondary().unwrap().id, file.id);
    let (output, replies) = mpsc::sync_channel(1);
    let mut reads = VecDeque::new();
    let mut writes = VecDeque::new();
    admit_request(&output, &"a".repeat(64), &"b".repeat(64), &store, &mut reads, &mut writes,
        RequestWork { id: 1, view: None, command, bytes: Vec::new() }).unwrap();
    assert!(reads.is_empty() && writes.len() == 1 && replies.try_recv().is_err());

    // These probes prove only the cap-table exclusion, not native DELETE access.
    let active = store.get(&file).unwrap();
    assert!(matches!(store.consume_file(&file, store.get(&file).unwrap()), Err(NativeError::Conflict)));
    assert!(store.get(&file).is_ok());
    drop(active);
    let original = store.get(&file).unwrap();
    let weak = Arc::downgrade(&original);
    assert!(matches!(store.consume_file(&file, original), Err(NativeError::Conflict)));
    assert!(store.get(&file).is_ok());
    drop(weak);

    let ordinary = probe(&store, &root, false, Kind::File, None, None);
    assert!(matches!(store.consume_file(&ordinary, store.get(&ordinary).unwrap()), Err(NativeError::AccessDenied)));
    assert!(store.get(&ordinary).is_ok());
    assert!(store.garbage_candidate(true).is_none(), "rejection cannot defer a consumed handle to GC");
}

#[test]
fn new_file_publication_is_one_original_effect_without_new_cap() {
    let store = store();
    let root = "c".repeat(64);
    let file = probe(&store, &root, false, Kind::File, None, None);
    let parent = probe(&store, &root, false, Kind::Directory, None, None);
    let command = Command::PublishNewFile { cap: file, parent, name: "published.bin".into(),
        expected_stage: snapshot(1).into() };
    assert!(command.effect());
    assert!(!command.allocates());
    assert_eq!(command.scope(), root);
    assert_eq!(command.secondary().unwrap().kind, Kind::Directory);
    let (output, replies) = mpsc::sync_channel(1);
    let mut reads = VecDeque::new();
    let mut writes = VecDeque::new();
    admit_request(&output, &"a".repeat(64), &"b".repeat(64), &store, &mut reads, &mut writes,
        RequestWork { id: 1, view: None, command, bytes: Vec::new() }).unwrap();
    assert!(reads.is_empty());
    assert_eq!(writes.len(), 1);
    assert!(replies.try_recv().is_err());
}

#[test]
fn known_files_keep_network_slow_one_and_effect_fifo() {
    let store = store();
    let root = "c".repeat(64);
    let network_a = known_file(&store, &root, 1, true);
    let network_b = known_file(&store, &"d".repeat(64), 2, true);
    let local = known_file(&store, &"e".repeat(64), 3, false);
    let (lanes, receivers) = inspect_lanes();
    let mut active = vacant();
    let mut reads = VecDeque::from([
        read(&store, 1, &network_a, snapshot(1)), read(&store, 2, &network_b, snapshot(2)),
        read(&store, 3, &local, snapshot(3)),
    ]);
    let mut writes = VecDeque::new();
    for (id, cap) in [(4, network_a.clone()), (5, local.clone())] {
        writes.push_back(request_work(&store, RequestWork { id, view: None, bytes: Vec::new(),
            command: Command::Write { cap, offset: 0 } }).unwrap());
    }
    let mut streak = 0;
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(active[..READ_SLOTS].iter().flatten().count(), 2);
    assert_eq!(active[..READ_SLOTS].iter().flatten().filter(|work| work.slow).count(), 1);
    assert_eq!(receivers[0].try_recv().unwrap().id, 1);
    assert_eq!(receivers[1].try_recv().unwrap().id, 3);
    assert_eq!(receivers[2].try_recv().unwrap().id, 4);
    assert_eq!(reads.front().unwrap().id, 2);
    assert_eq!(writes.front().unwrap().id, 5);
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(writes.front().unwrap().id, 5, "later effects cannot bypass the active write");
    active[2] = None;
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(receivers[2].try_recv().unwrap().id, 5);
    assert_eq!(reads.front().unwrap().id, 2, "a display timeout is not modeled as OS completion");
    let network_garbage = probe(&store, &"f".repeat(64), true, Kind::File, None, None);
    store.release(&network_garbage);
    active[1] = None;
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert!(active[1].is_none(), "slow garbage cannot overlap a live network read");
    active[0] = None;
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(receivers[0].try_recv().unwrap().id, 2);
    assert!(active[1].is_none());
    active[0] = None;
    reads.push_back(read(&store, 6, &local, snapshot(3)));
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert_eq!(receivers[0].try_recv().unwrap().id, 6);
    assert!(matches!(receivers[1].try_recv().unwrap().operation,
        WorkOperation::Reclaim { id } if id == network_garbage.id));
    assert_eq!(active[..READ_SLOTS].iter().flatten().filter(|work| work.slow).count(), 1);
}

#[test]
fn garbage_is_bounded_and_not_starved_by_known_reads() {
    let store = store();
    let root = "c".repeat(64);
    let a = known_file(&store, &root, 1, false);
    let b = known_file(&store, &root, 2, false);
    let garbage = probe(&store, &root, false, Kind::File, None, None);
    store.release(&garbage);
    let (lanes, receivers) = inspect_lanes();
    let mut active = vacant();
    let mut reads = VecDeque::new();
    let mut writes = VecDeque::new();
    let mut streak = 0;
    for batch in 0..READS_BEFORE_GC / READ_SLOTS {
        reads.push_back(read(&store, (batch * 2 + 1) as u64, &a, snapshot(1)));
        reads.push_back(read(&store, (batch * 2 + 2) as u64, &b, snapshot(2)));
        dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
        for lane in 0..READ_SLOTS {
            assert!(matches!(receivers[lane].try_recv().unwrap().operation, WorkOperation::Request { .. }));
            active[lane] = None;
        }
    }
    reads.push_back(read(&store, 20, &a, snapshot(1)));
    dispatch(&lanes, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert!(matches!(receivers[0].try_recv().unwrap().operation, WorkOperation::Reclaim { id } if id == garbage.id));
    assert_eq!(receivers[1].try_recv().unwrap().id, 20);
    assert_eq!(streak, 1);
    assert_eq!(store.used(), 3, "dispatch alone never claims that the handle has closed");
}

struct Gate { open: Mutex<bool>, changed: Condvar }
impl Gate {
    fn release(&self) {
        *self.open.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.changed.notify_all();
    }
    fn wait(&self) {
        let flag = self.open.lock().unwrap_or_else(|p| p.into_inner());
        let (flag, _) = self.changed.wait_timeout_while(flag, Duration::from_secs(5), |open| !*open)
            .unwrap_or_else(|p| p.into_inner());
        assert!(*flag, "controlled GC barrier deadline");
    }
}
struct ReleaseOnDrop(Arc<Gate>);
impl Drop for ReleaseOnDrop { fn drop(&mut self) { self.0.release(); } }
struct OwnedLanes {
    senders: Vec<mpsc::SyncSender<Work>>,
    workers: Vec<thread::JoinHandle<()>>,
}
impl Drop for OwnedLanes {
    fn drop(&mut self) {
        self.senders.clear();
        for worker in self.workers.drain(..) { let _ = worker.join(); }
    }
}
fn done(receiver: &mpsc::Receiver<Event>, active: &mut [Option<Active>]) -> Frame<Header> {
    let Event::Done(done) = receiver.recv_timeout(Duration::from_secs(5)).unwrap() else {
        panic!("execution completion expected");
    };
    active[done.lane].take().unwrap();
    done.frame
}

#[test]
fn garbage_waits_for_real_arc_tail_and_closes_only_on_owned_execution_lane() {
    let store = store();
    let root = "c".repeat(64);
    let (parent_closed, parent_close) = mpsc::channel();
    let parent = probe(&store, &root, false, Kind::Directory, None, Some(Box::new(move || {
        let _ = parent_closed.send(thread::current().id());
    })));
    let gate = Arc::new(Gate { open: Mutex::new(false), changed: Condvar::new() });
    let held_gate = gate.clone();
    let (close_entered, entered) = mpsc::channel();
    let child = probe(&store, &root, true, Kind::File, Some(store.get(&parent).unwrap()),
        Some(Box::new(move || {
            let _ = close_entered.send(thread::current().id());
            held_gate.wait();
        })));
    let healthy = probe(&store, &root, false, Kind::File, None, None);
    let held_tail = store.get(&child).unwrap();
    let (finish_tail, finishing) = mpsc::channel();
    let tail = thread::spawn(move || {
        finishing.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(held_tail);
        thread::current().id()
    });
    store.release(&child);
    store.release(&parent);
    assert!(store.garbage_candidate(true).is_none());
    assert_eq!(store.used(), 3);
    finish_tail.send(()).unwrap();
    let business_thread = tail.join().unwrap();
    assert!(matches!(entered.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the business tail cannot perform the final native destruction");
    assert_eq!(store.garbage_candidate(true).unwrap().id, child.id);

    let (completion, completed) = mpsc::sync_channel(16);
    let (senders, workers) = spawn_lanes(&store, &"a".repeat(64), &"b".repeat(64), completion);
    let lanes = OwnedLanes { senders, workers };
    let _release = ReleaseOnDrop(gate.clone());
    let mut active = vacant();
    let mut reads = VecDeque::new();
    let mut writes = VecDeque::new();
    let mut streak = 0;
    dispatch(&lanes.senders, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    let gc_thread = entered.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_ne!(gc_thread, business_thread);
    assert_ne!(gc_thread, thread::current().id());
    assert_eq!(store.used(), 3, "a blocked last-Arc destruction still owns quota");
    assert!(matches!(parent_close.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let another = probe(&store, &root, false, Kind::File, None, None);
    store.release(&another);
    let (output, replies) = mpsc::sync_channel(1);
    admit_request(&output, &"a".repeat(64), &"b".repeat(64), &store,
        &mut reads, &mut writes, RequestWork { id: 7, view: None, bytes: Vec::new(),
            command: Command::Snapshot { cap: healthy.clone() } }).unwrap();
    assert!(matches!(replies.try_recv(), Err(mpsc::TryRecvError::Empty)));
    dispatch(&lanes.senders, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert!(active[0].as_ref().unwrap().slow);
    let response = done(&completed, &mut active);
    assert!(matches!(response.header, Header::Reply { id: 7, result: Ok(Value::Snapshot { .. }), .. }));
    assert_eq!(store.get(&healthy).unwrap().root, root, "the cap/control table is not held by close");
    assert_eq!(store.used(), 4);
    dispatch(&lanes.senders, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
    assert!(active[1].is_none(), "no second GC worker can consume the healthy read position");
    gate.release();
    assert!(matches!(done(&completed, &mut active).header, Header::Reply { id: 0, .. }));
    assert_eq!(store.used(), 3);
    store.release(&healthy);
    for _ in 0..3 {
        dispatch(&lanes.senders, &mut active, &mut reads, &mut writes, &store, &mut streak).unwrap();
        assert!(matches!(done(&completed, &mut active).header, Header::Reply { id: 0, .. }));
    }
    assert_eq!(store.used(), 0);
    assert_ne!(parent_close.recv_timeout(Duration::from_secs(5)).unwrap(), business_thread);
}
