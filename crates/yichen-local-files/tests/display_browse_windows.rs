#![cfg(all(windows, feature = "read-diagnostics"))]

use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::{Component, PathBuf, Prefix}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
    time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::{ConnectedRoot, NativeDirectory};
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

fn unique() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("unique owned fixture");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn qualify(manager: &LocalFileManager, owner: &TrustedFileActor, view: &LocalFileViewLease,
    entry: &LocalFileEntryView, now: u64) -> LocalFileEntryView {
    let outcome = manager.qualify_display_entries(owner, view, &LocalFileQualificationRequest {
        selectors: vec![entry.display_selector.clone().expect("display selector")] }, now).unwrap().remove(0);
    match outcome {
        LocalFileQualificationOutcome::Qualified { entry, .. } => entry,
        LocalFileQualificationOutcome::Denied { .. } | LocalFileQualificationOutcome::Changed { .. } => panic!("owned readable fixture child denied or changed"),
    }
}
fn navigate(manager: &LocalFileManager, owner: &TrustedFileActor, mut current: LocalFileViewDirectory,
    name: &str, now: u64) -> LocalFileViewDirectory {
    let mut cursor = None;
    for _ in 0..16 {
        let page = manager.list_in_browse_view(owner, &LocalFileListRequest { directory_ref: current.directory.entry_ref.clone(),
            cursor, page_size: 64 }, &current.view, now).unwrap();
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.display_name == name) {
            let selected = qualify(manager, owner, &current.view, &entry, now);
            return manager.navigate_browse_directory(owner, &current.view, &selected.entry_ref, now).unwrap();
        }
        cursor = page.next_cursor;
        if cursor.is_none() { break; }
    }
    current.directory.allowed_actions.clear();
    panic!("owned directory not in bounded current-level metadata");
}
fn enter(manager: &LocalFileManager, owner: &TrustedFileActor, files: &std::path::Path,
    child: &str, now: u64) -> LocalFileViewDirectory {
    let approved = PathBuf::from("I:\\yichen\\.validation\\r5-20261013\\owned-drive").canonicalize().unwrap();
    assert_eq!(files.parent().unwrap().canonicalize().unwrap(), approved,
        "only a direct fresh fixture below the already-approved owned directory");
    let mut components = files.components();
    assert!(matches!(components.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(b'I') | Prefix::VerbatimDisk(b'I'))));
    assert!(matches!(components.next(), Some(Component::RootDir)));
    let route = components.map(|component| match component {
        Component::Normal(name) => name.to_str().expect("owned ASCII route").to_owned(),
        _ => panic!("no alternate filesystem selector"),
    }).collect::<Vec<_>>();
    assert_eq!(route.len(), 5);
    assert_eq!(&route[..4], &["yichen", ".validation", "r5-20261013", "owned-drive"]);
    let view = manager.open_browse_view(owner, now).unwrap();
    let choice = manager.discover_roots_in_browse_view(owner, &view, now).unwrap().into_iter()
        .find(|choice| choice.label == "I:\\").unwrap();
    let directory = manager.enter_choice_in_browse_view(owner, &choice.root_id, &view, now).unwrap();
    assert!(directory.display_selector.is_some());
    let mut current = LocalFileViewDirectory { view, directory, resolved_root: None };
    for (index, name) in route.iter().enumerate() {
        current = navigate(manager, owner, current, name, now + index as u64 + 1);
    }
    navigate(manager, owner, current, child, now + route.len() as u64 + 1)
}
fn assert_readonly_i_binding(fixture: &fixture::Fixture, manager: &LocalFileManager, owner: &TrustedFileActor) {
    let roots = manager.known_root_views(owner).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].label, "I:\\");
    assert_eq!(roots[0].kind, LocalFileRootKind::LocalVolume);
    // Read back the formal API's isolated catalog; never insert route/ref rows.
    let mut client = fixture.connect_file();
    let rows = client.query("SELECT binding_json FROM yichen_local_files.roots ORDER BY root_id", &[]).unwrap();
    assert_eq!(rows.len(), 1);
    let root: RootBinding = serde_json::from_value(rows[0].get(0)).unwrap();
    assert_eq!(root.source_kind, RootSourceKind::MappedDrive);
    assert_eq!(root.host_path_utf16, "I:\\".encode_utf16().collect::<Vec<_>>());
    assert!(!root.published && root.private_control.is_none());
    let reservations: i64 = client.query_one("SELECT count(*) FROM yichen_local_files.private_control_reservations", &[]).unwrap().get(0);
    assert_eq!(reservations, 0);
    println!("OWNER_DISPLAY source=real_I formal_discovery=true private_control=false private_reservations=0 body_command_requested=false");
}
fn enumerate(manager: &LocalFileManager, owner: &TrustedFileActor, current: &LocalFileViewDirectory,
    now: u64) -> Vec<LocalFileEntryView> {
    let mut entries = Vec::new(); let mut cursor = None;
    for _ in 0..1024 {
        let page = manager.list_in_browse_view(owner, &LocalFileListRequest { directory_ref: current.directory.entry_ref.clone(),
            cursor, page_size: 64 }, &current.view, now).unwrap();
        entries.extend(page.entries); cursor = page.next_cursor;
        if cursor.is_none() { return entries; }
    }
    panic!("finite 20k metadata enumeration did not terminate");
}
fn finish_owned_directory_metadata_frontier(fixture: &fixture::Fixture, extra: &[&str]) {
    let approved = PathBuf::from("I:\\yichen\\.validation\\r5-20261013\\owned-drive").canonicalize().unwrap();
    assert_eq!(fixture.files.parent().unwrap().canonicalize().unwrap(), approved);
    let mut known = vec!["small/child-0000", "small", "large/child-0000", "large", "deep"];
    known.extend_from_slice(extra);
    known.push("");
    // One close of each known owned directory after construction, not a retry,
    // recursive scan, timestamp write or warm-up of the 20K individual files.
    let ((), counts) = yichen_file_native::observe_native_reads(|| {
        for relative in &known {
            assert!(std::path::Path::new(relative).components().all(|part| matches!(part, Component::Normal(_))));
            let directory = NativeDirectory::open_trusted(&fixture.files.join(relative)).unwrap();
            let snapshot = directory.snapshot().unwrap();
            assert!(snapshot.directory && snapshot.creation_time > 0 && snapshot.identity.id128_parts().is_some());
            drop(directory);
        }
    });
    assert_eq!((counts.data_read_requests, counts.enumeration_api_requests, counts.observed_directory_records), (0, 0, 0));
    println!("OWNER_DISPLAY fixture_frontier_known_directories={} one_open_close_each=true metadata_only=true", known.len());
}

#[test]
#[ignore = "exact approved Y: alias; native metadata only, before any PG, worker, control or business setup"]
fn owner_owned_drive_native_alias_readonly_preflight_before_pg_or_worker() {
    let drive_path = PathBuf::from(std::env::var_os("YICHEN_TEST_LOCAL_FILE_DRIVE").expect("explicit admitted Y: source"));
    assert_eq!(drive_path, PathBuf::from("Y:\\"), "no alternate drive or filesystem selector");
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    assert_eq!(workspace, PathBuf::from("I:\\yichen").canonicalize().unwrap(), "exact approved workspace");
    let owned_path = workspace.join(".validation/r5-20261013/owned-drive");
    let ((identity, birth), counts) = yichen_file_native::observe_native_reads(|| {
        let drives = yichen_file_native::discover_logical_drives().expect("readonly logical-drive namespace index");
        let y = yichen_file_native::LogicalDrive::new(b'Y').unwrap();
        let i = yichen_file_native::LogicalDrive::new(b'I').unwrap();
        assert!(drives.contains(&y) && drives.contains(&i), "both exact current logical drives must be discoverable");
        let y_source = yichen_file_native::resolve_logical_drive(y).expect("formal Y: drive source classification");
        let i_source = yichen_file_native::resolve_logical_drive(i).expect("formal I: drive source classification");
        let i_path = PathBuf::from("I:\\");
        for (source, expected) in [(&y_source, &drive_path), (&i_source, &i_path)] {
            assert_eq!(&source.path, expected);
            assert_eq!(source.source.as_os_str(), source.path.as_os_str());
            assert!(!source.network, "only the already-approved same-volume local source");
        }
        let owned = NativeDirectory::open_trusted(&owned_path).expect("strict approved I: owned entity, every component no-reparse");
        let expected = owned.snapshot().expect("strict owned full native identity and birth");
        let (volume, full_id) = expected.identity.id128_parts().expect("never pad an ID64 into local ID128");
        assert!(expected.directory && volume != 0 && full_id != [0; 16] && expected.creation_time > 0);
        let strict_y = NativeDirectory::open_trusted(&drive_path).expect("strict Y: no-reparse root open");
        let connected_y = NativeDirectory::open_connected_with_scheme(&y_source,
            Some(yichen_file_native::WindowsIdentityScheme::WindowsFileId128)).expect("formal discovered Y: strict connected root");
        let browse_y = NativeDirectory::open_browse_connected_with_scheme(&y_source,
            Some(yichen_file_native::WindowsIdentityScheme::WindowsFileId128)).expect("formal readonly scoped Y: connected root");
        assert!(!strict_y.is_browse_read_only() && !connected_y.is_browse_read_only());
        assert!(browse_y.is_browse_read_only());
        for (phase, directory) in [("strict owned", &owned), ("strict Y", &strict_y),
            ("discovered strict Y", &connected_y), ("discovered readonly scoped Y", &browse_y)] {
            let snapshot = directory.snapshot().unwrap_or_else(|error| panic!("{phase} metadata: {error:?}"));
            assert_eq!(snapshot.identity, expected.identity, "{phase}: complete native identity");
            assert_eq!(snapshot.creation_time, expected.creation_time, "{phase}: raw birth");
            assert!(snapshot.directory);
            let continuity = directory.continuity_evidence().unwrap_or_else(|error| panic!("{phase} continuity: {error:?}"));
            assert_eq!(continuity.profile.scheme, yichen_file_native::WindowsIdentityScheme::WindowsFileId128);
            assert_eq!(continuity.profile.provider, yichen_file_native::WindowsSourceProvider::LocalKernelVolume);
            let current = continuity.directories.first().expect("the held current entity must have continuity evidence");
            assert_eq!((current.identity, current.creation_time), (expected.identity, expected.creation_time));
            assert!(continuity.directories.iter().all(|directory| directory.identity.scheme()
                == yichen_file_native::WindowsIdentityScheme::WindowsFileId128
                && directory.identity.volume() == volume && directory.creation_time > 0));
        }
        let i_root = NativeDirectory::open_connected_with_scheme(&i_source,
            Some(yichen_file_native::WindowsIdentityScheme::WindowsFileId128)).expect("formal readonly I: physical volume root");
        let i_snapshot = i_root.snapshot().expect("I: metadata only");
        assert_eq!(i_snapshot.identity.volume(), volume);
        let i_continuity = i_root.continuity_evidence().expect("existing local-volume continuity qualification");
        assert_eq!(i_continuity.profile.provider, yichen_file_native::WindowsSourceProvider::LocalKernelVolume);
        let owned_continuity = owned.continuity_evidence().expect("held component-relative I: owned ancestry");
        let ancestor = owned_continuity.directories.last().expect("strict owned opening retains its physical root");
        assert_eq!((ancestor.identity, ancestor.creation_time), (i_snapshot.identity, i_snapshot.creation_time));
        for directory in [&owned, &strict_y, &connected_y, &browse_y] {
            let current = directory.snapshot().expect("final still-current qualified entity");
            assert_eq!((current.identity, current.creation_time), (expected.identity, expected.creation_time));
        }
        (expected.identity, expected.creation_time)
    });
    assert_eq!(counts.logical_drive_index_requests, 1);
    assert_eq!(counts.drive_type_requests, 2);
    assert_eq!((counts.network_connection_requests, counts.drive_mapping_requests, counts.network_provider_requests), (0, 0, 0));
    assert_eq!((counts.data_read_requests, counts.enumeration_api_requests, counts.observed_directory_records), (0, 0, 0));
    assert!(counts.enumerated_directories.is_empty());
    let (volume, full_id) = identity.id128_parts().unwrap();
    println!("OWNED_DRIVE_READONLY_PREFLIGHT {}", serde_json::json!({
        "drive": "Y:\\", "owned": owned_path, "identity_scheme": "WindowsFileId128", "volume": volume,
        "full_id128": full_id.iter().map(|byte| format!("{byte:02x}")).collect::<String>(), "birth": birth,
        "native_opens": counts.native_open_requests, "metadata_requests": counts.metadata_api_requests,
        "body_reads": counts.data_read_requests, "enumeration_requests": counts.enumeration_api_requests,
        "scope": "readonly native source qualification only; no PG, worker, control, business files or App"
    }));
}

#[test]
#[ignore = "approved readonly physical I: browse to fresh owned fixture, real authorization and normal worker; no physical-root control or ACL writes"]
fn owner_nonempty_directory_qualification_installs_handle_version_and_keeps_view_isolation() {
    let fixture = fixture::Fixture::for_display_browse_readonly_i();
    let parent_path = fixture.files.join("qualification-parent");
    let child_path = parent_path.join("nonempty-child");
    fs::create_dir_all(&child_path).unwrap();
    let suffix = "x".repeat(160);
    for index in 0..512 {
        fs::File::create(child_path.join(format!("owned-{index:03}-{suffix}.bin"))).unwrap();
    }
    fs::write(parent_path.join("regular.bin"), b"owned").unwrap();
    fs::create_dir(parent_path.join("replacement-dir")).unwrap();
    finish_owned_directory_metadata_frontier(&fixture,
        &["qualification-parent/nonempty-child", "qualification-parent/replacement-dir", "qualification-parent"]);
    let ((display_length, actual_length, expected_revision), native_counts) = yichen_file_native::observe_native_reads(|| {
        let parent = NativeDirectory::open_browse_connected_with_scheme(&ConnectedRoot {
            path: parent_path.clone(), source: parent_path.as_os_str().to_owned(), label: "Owned EOF qualification".into(), network: false,
        }, Some(yichen_file_native::WindowsIdentityScheme::WindowsFileId128)).unwrap();
        let observed = parent.open_display_cursor().unwrap().next_page(64).unwrap().0.into_iter()
            .find(|entry| entry.name == "nonempty-child").unwrap().snapshot;
        let actual = parent.metadata(std::ffi::OsStr::new("nonempty-child")).unwrap();
        assert!(observed.directory && actual.directory && actual.length > 0);
        assert_ne!(observed.length, actual.length, "this actual fixture must reach the directory EOF representation defect");
        let mut comparable = actual; comparable.length = observed.length;
        assert_eq!(observed, comparable);
        println!("OWNED_DIRECTORY_QUALIFICATION phase=real_nonempty_eof display={observed:?} metadata={actual:?}");
        (observed.length, actual.length, object_revision(actual.into()))
    });
    assert_eq!(native_counts.data_read_requests, 0);
    let owner = local_actor(&fixture.authorization);
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), fixture.authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").unwrap()))).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let ((), counts) = yichen_file_worker::observe_worker_reads(|| {
        let first = enter(&manager, &owner, &fixture.files, "qualification-parent", 1010);
        let second = enter(&manager, &owner, &fixture.files, "qualification-parent", 1020);
        assert_readonly_i_binding(&fixture, &manager, &owner);
        let first_rows = enumerate(&manager, &owner, &first, 1030);
        let second_rows = enumerate(&manager, &owner, &second, 1031);
        let first_child = first_rows.iter().find(|entry| entry.display_name == "nonempty-child").unwrap();
        let second_child = second_rows.iter().find(|entry| entry.display_name == "nonempty-child").unwrap();
        let second_file = second_rows.iter().find(|entry| entry.display_name == "regular.bin").unwrap();
        let replacement = second_rows.iter().find(|entry| entry.display_name == "replacement-dir").unwrap();
        assert_eq!(manager.qualify_display_entries(&owner, &second.view, &LocalFileQualificationRequest {
            selectors: vec![first_child.display_selector.clone().unwrap()] }, 1032).err(), Some(FileError::StaleReference));
        let qualified = qualify(&manager, &owner, &first.view, first_child, 1033);
        assert_ne!(qualified.entry_ref, first_child.entry_ref);
        assert_ne!(qualified.revision, first_child.revision, "qualification installs the real held directory EOF/version");
        assert_eq!(qualified.revision, expected_revision);
        let entered = manager.navigate_browse_directory(&owner, &first.view, &qualified.entry_ref, 1034).unwrap();
        assert_eq!(entered.directory.revision, qualified.revision);
        let page = manager.list_in_browse_view(&owner, &LocalFileListRequest {
            directory_ref: entered.directory.entry_ref.clone(), cursor: None, page_size: 64 }, &entered.view, 1035).unwrap();
        assert_eq!(page.entries.len(), 64);
        assert!(page.next_cursor.is_some());
        let refreshed = manager.refresh_browse_directory(&owner, &entered.view, 1036).unwrap();
        assert_eq!(refreshed.directory.revision, qualified.revision);
        assert!(manager.list_in_browse_view(&owner, &LocalFileListRequest {
            directory_ref: entered.directory.entry_ref.clone(), cursor: page.next_cursor, page_size: 64 }, &entered.view, 1037).is_err());
        assert_eq!(manager.display_reference_counts(&owner, &refreshed.view, 1037).unwrap().2, 0);
        let refreshed_page = manager.list_in_browse_view(&owner, &LocalFileListRequest {
            directory_ref: refreshed.directory.entry_ref.clone(), cursor: None, page_size: 64 }, &refreshed.view, 1038).unwrap();
        assert_eq!(refreshed_page.entries.len(), 64);
        assert!(manager.validate_browse_view(&owner, &second.view, 1038).is_ok());
        assert!(qualify(&manager, &owner, &second.view, second_child, 1039).allowed_actions.contains(&ServerFileAction::List));
        println!("OWNED_DIRECTORY_QUALIFICATION phase=list_qualify_navigate_refresh_two_views ok=true");

        fs::write(parent_path.join("regular.bin"), b"changed-owned-file-version").unwrap();
        assert_eq!(manager.qualify_display_entries(&owner, &second.view, &LocalFileQualificationRequest {
            selectors: vec![second_file.display_selector.clone().unwrap()] }, 1040).unwrap(),
            vec![LocalFileQualificationOutcome::Changed { display_selector: second_file.display_selector.clone().unwrap() }]);
        fs::File::create(child_path.join("directory-version-change.bin")).unwrap();
        assert_eq!(manager.qualify_display_entries(&owner, &second.view, &LocalFileQualificationRequest {
            selectors: vec![second_child.display_selector.clone().unwrap()] }, 1041).unwrap(),
            vec![LocalFileQualificationOutcome::Changed { display_selector: second_child.display_selector.clone().unwrap() }]);
        assert_eq!(manager.list_in_browse_view(&owner, &LocalFileListRequest {
            directory_ref: refreshed.directory.entry_ref.clone(), cursor: refreshed_page.next_cursor, page_size: 64 },
            &refreshed.view, 1041).err(), Some(FileError::Conflict),
            "same-directory contents invalidation requests refresh, not location fallback");
        fs::rename(parent_path.join("replacement-dir"), parent_path.join("replacement-original-retained")).unwrap();
        fs::create_dir(parent_path.join("replacement-dir")).unwrap();
        assert_eq!(manager.qualify_display_entries(&owner, &second.view, &LocalFileQualificationRequest {
            selectors: vec![replacement.display_selector.clone().unwrap()] }, 1042).unwrap(),
            vec![LocalFileQualificationOutcome::Changed { display_selector: replacement.display_selector.clone().unwrap() }]);
        assert!(manager.validate_browse_view(&owner, &second.view, 1043).is_ok());
        manager.close_browse_view(&owner, &refreshed.view, 1044).unwrap();
        assert!(manager.validate_browse_view(&owner, &second.view, 1044).is_ok());
        manager.close_browse_view(&owner, &second.view, 1045).unwrap();
        println!("OWNED_DIRECTORY_QUALIFICATION phase=changed_file_directory_replacement_and_release ok=true");
    });
    assert_eq!(counts.native.data_read_requests, 0);
    assert_eq!(counts.commands.range_reads, 0);
    let lifecycle = manager.native_lifecycle();
    lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    drop(manager);
    println!("OWNED_DIRECTORY_QUALIFICATION display_length={display_length} handle_length={actual_length} body_reads={} display_opens={} display_pages={} actual_worker_exit={:?}",
        counts.native.data_read_requests, counts.commands.display_cursor_opens, counts.commands.display_page_requests, lifecycle.actual_exit());
}

#[test]
#[ignore = "approved readonly physical I: browse to fresh owned fixture, prepared PG and normal worker; two 20k metadata directories, no root control or body reads"]
fn owner_twenty_thousand_metadata_rows_keep_linear_native_cursor_and_on_demand_current_refs() {
    let fixture = fixture::Fixture::for_display_browse_readonly_i();
    for directory in ["first", "second"] {
        let path = fixture.files.join(directory); fs::create_dir(&path).unwrap();
        for index in 0..19_999 { fs::File::create(path.join(format!("file-{index:05}.bin"))).unwrap(); }
        fs::create_dir(path.join("unentered")).unwrap();
        fs::write(path.join("unentered/body.bin"), b"must never enumerate or read this body").unwrap();
    }
    finish_owned_directory_metadata_frontier(&fixture, &["first/unentered", "first", "second/unentered", "second"]);
    let path = fixture.files.join("first");
    let connected = ConnectedRoot { path: path.clone(), source: path.as_os_str().to_owned(), label: "owned first".into(), network: false };
    let ((native_rows, first_page, independent_page, capture_bytes, first_page_ms), native_counts) = yichen_file_native::observe_native_reads(|| {
        let directory = NativeDirectory::open_browse_connected_with_scheme(&connected, None).unwrap();
        let one_started = Instant::now();
        let mut one = directory.open_display_cursor().unwrap();
        let one_usage = one.diagnostic_snapshot_usage();
        let first = one.next_page(64).unwrap().0;
        let one_ms = one_started.elapsed().as_millis();
        let two_started = Instant::now();
        let mut two = directory.open_display_cursor().unwrap();
        let two_usage = two.diagnostic_snapshot_usage();
        let independent = two.next_page(64).unwrap().0;
        let two_ms = two_started.elapsed().as_millis();
        assert_eq!((one_usage.0, two_usage.0), (20_000, 20_000));
        assert!(one_usage.1 <= yichen_file_native::DISPLAY_SNAPSHOT_BYTE_LIMIT
            && two_usage.1 <= yichen_file_native::DISPLAY_SNAPSHOT_BYTE_LIMIT);
        println!("OWNER_DISPLAY first_capture_one_rows={} first_capture_one_bytes={} first_page_one_ms={one_ms} first_capture_two_rows={} first_capture_two_bytes={} first_page_two_ms={two_ms} cross_cursor_cache=false",
            one_usage.0, one_usage.1, two_usage.0, two_usage.1);
        assert_eq!(first.iter().map(|entry| &entry.name).collect::<Vec<_>>(), independent.iter().map(|entry| &entry.name).collect::<Vec<_>>());
        drop(two);
        let mut names: BTreeSet<_> = first.iter().map(|entry| entry.name.clone()).collect();
        while names.len() < 20_000 {
            let (rows, more) = one.next_page(64).unwrap();
            for row in rows { assert!(names.insert(row.name)); }
            if !more { break; }
        }
        (names, first.len(), independent.len(), [one_usage.1, two_usage.1], [one_ms, two_ms])
    });
    assert_eq!((native_rows.len(), first_page, independent_page), (20_000, 64, 64));
    assert_eq!(native_counts.observed_directory_records, 40_000,
        "two fresh current-layer captures, never a per-page skipped prefix");
    assert!(native_counts.enumeration_api_requests < 512);
    assert_eq!(native_counts.data_read_requests, 0);
    assert_eq!(native_counts.enumerated_directories.len(), 1);

    let owner = local_actor(&fixture.authorization);
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), fixture.authorization.clone(), fixture.binding(),
        FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").unwrap()))).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let first = enter(&manager, &owner, &fixture.files, "first", 1010);
    let second = enter(&manager, &owner, &fixture.files, "second", 1020);
    let independent = enter(&manager, &owner, &fixture.files, "first", 1030);
    assert_readonly_i_binding(&fixture, &manager, &owner);
    let (rows, counts) = yichen_file_worker::observe_worker_reads(|| enumerate(&manager, &owner, &first, 1040));
    assert_eq!(rows.len(), 20_000);
    assert_eq!(rows.iter().map(|entry| &entry.entry_ref).collect::<BTreeSet<_>>().len(), 20_000);
    assert!(rows.iter().all(|entry| entry.display_selector.is_some() && entry.allowed_actions == [ServerFileAction::List]
        && entry.mutation_actions.is_none()));
    assert_eq!((counts.commands.display_cursor_opens, counts.commands.display_page_requests), (1, 313));
    assert_eq!((counts.commands.file_opens, counts.commands.directory_opens, counts.commands.range_reads), (0, 0, 0));
    assert!(manager.display_reference_counts(&owner, &first.view, 1041).unwrap().0 < 64, "20k display metadata is not 20k native authority");
    assert_eq!(enumerate(&manager, &owner, &second, 1042).len(), 20_000);
    assert_eq!(enumerate(&manager, &owner, &independent, 1043).len(), 20_000);

    let selected = rows.iter().find(|entry| entry.kind == LocalFileEntryKind::File).unwrap();
    let late = 1040 + 300_001;
    let qualified = qualify(&manager, &owner, &first.view, selected, late);
    assert_ne!(qualified.entry_ref, selected.entry_ref);
    assert!(qualified.allowed_actions.contains(&ServerFileAction::Download));
    assert!(qualify(&manager, &owner, &first.view, &first.directory, late).allowed_actions.contains(&ServerFileAction::List));
    for batch in rows.iter().filter(|entry| entry.kind == LocalFileEntryKind::File).collect::<Vec<_>>().chunks(64) {
        manager.qualify_display_entries(&owner, &first.view, &LocalFileQualificationRequest {
            selectors: batch.iter().map(|entry| entry.display_selector.clone().unwrap()).collect() }, late + 1).unwrap();
        assert!(manager.display_reference_counts(&owner, &first.view, late + 1).unwrap().1 <= 256);
    }
    let cursor_page = manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: second.directory.entry_ref.clone(),
        cursor: None, page_size: 64 }, &second.view, late + 2).unwrap();
    let old_second = second.view.clone();
    let replacement = manager.refresh_browse_directory(&owner, &second.view, late + 3).unwrap();
    assert!(manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: second.directory.entry_ref.clone(),
        cursor: cursor_page.next_cursor, page_size: 64 }, &old_second, late + 4).is_err());
    assert_eq!(manager.display_reference_counts(&owner, &replacement.view, late + 4).unwrap().2, 0);
    manager.close_browse_view(&owner, &independent.view, late + 5).unwrap();
    assert!(manager.qualify_display_entries(&owner, &independent.view, &LocalFileQualificationRequest {
        selectors: vec![selected.display_selector.clone().unwrap()] }, late + 5).is_err());
    fs::rename(fixture.files.join("first"), fixture.files.join("first-moved")).expect("display cursor/view must not hold a no-delete lease");
    assert_eq!(manager.qualify_display_entries(&owner, &first.view, &LocalFileQualificationRequest {
        selectors: vec![selected.display_selector.clone().unwrap()] }, late + 6).err(), Some(FileError::BrowseLocationChanged));
    let idle = manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: replacement.directory.entry_ref.clone(),
        cursor: None, page_size: 64 }, &replacement.view, late + 8).unwrap();
    assert!(manager.list_in_browse_view(&owner, &LocalFileListRequest { directory_ref: replacement.directory.entry_ref.clone(),
        cursor: idle.next_cursor, page_size: 64 }, &replacement.view, late + 300_009).is_err());
    assert_eq!(manager.display_reference_counts(&owner, &replacement.view, late + 300_009).unwrap().2, 0);
    let lifecycle = manager.native_lifecycle();
    lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(manager.qualify_display_entries(&owner, &replacement.view, &LocalFileQualificationRequest {
        selectors: vec![replacement.directory.display_selector.clone().unwrap()] }, late + 300_010).is_err());
    drop(manager);
    fs::write(fixture.root.join("display-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "protocol_version": yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION, "rows_per_directory": 20000,
        "native_enumeration_api_requests": native_counts.enumeration_api_requests,
        "direct_first_capture_retained_bytes": capture_bytes, "direct_first_page_ms": first_page_ms,
        "fresh_captures_per_pair": 2, "cross_cursor_metadata_cache": false,
        "formal_source": "readonly physical I: discovered root, original per-layer list/qualify/navigate",
        "physical_root_private_control_created": false,
        "native_observed_records": native_counts.observed_directory_records, "native_body_reads": native_counts.data_read_requests,
        "display_cursor_opens": counts.commands.display_cursor_opens, "display_page_requests": counts.commands.display_page_requests,
        "actual_worker_exit": lifecycle.actual_exit(), "qualified_refs_per_view_limit": 256,
        "scope": "native/domain metadata and current qualification, not DOM, GUI, physical second volume or network 20k"
    })).unwrap()).unwrap();
}
