#![cfg(all(windows, feature = "read-diagnostics"))]

use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::{Component, Path, PathBuf, Prefix}, sync::{Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::NativeDirectory;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_server::*;
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

const NOW: u64 = 8_000_000;
fn unique() -> String {
    let mut bytes = [0u8; 16]; getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(), personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn require_release_host() {
    let host = yichen_file_worker::FileWorkerBuildInfo::current();
    assert_eq!(host.profile, "release", "the admitted normal child requires its matching release host before fixture creation");
    assert!(!cfg!(debug_assertions));
    println!("DISPLAY_NAVIGATION_HOST_BUILD {}", serde_json::to_string(&host).unwrap());
}
fn rows(manager: &LocalFileManager, owner: &TrustedFileActor, current: &LocalFileViewDirectory) -> Vec<LocalFileEntryView> {
    let mut result = Vec::new(); let mut cursor = None;
    for _ in 0..16 {
        let page = manager.list_in_browse_view(owner, &LocalFileListRequest {
            directory_ref: current.directory.entry_ref.clone(), cursor, page_size: 64 }, &current.view, NOW).unwrap();
        result.extend(page.entries); cursor = page.next_cursor;
        if cursor.is_none() { return result; }
    }
    panic!("bounded exact current-level route exceeded 16 pages; no alternate source");
}
fn child(manager: &LocalFileManager, owner: &TrustedFileActor, current: &LocalFileViewDirectory, name: &str) -> LocalFileEntryView {
    rows(manager, owner, current).into_iter().find(|entry| entry.display_name == name).expect("fresh owned child on this exact page")
}
fn enter_owned(manager: &LocalFileManager, owner: &TrustedFileActor, files: &Path) -> LocalFileViewDirectory {
    let base = PathBuf::from("I:\\yichen\\.validation\\display-navigation-20261016").canonicalize().unwrap();
    assert_eq!(files.file_name().unwrap(), "files");
    assert_eq!(files.parent().unwrap().parent().unwrap().canonicalize().unwrap(), base);
    let mut components = files.components();
    assert!(matches!(components.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(b'I') | Prefix::VerbatimDisk(b'I'))));
    assert!(matches!(components.next(), Some(Component::RootDir)));
    let route: Vec<_> = components.map(|part| match part {
        Component::Normal(name) => name.to_str().unwrap().to_owned(), _ => panic!("no alternate route"),
    }).collect();
    assert_eq!(route.len(), 5);
    assert_eq!(&route[..3], &["yichen", ".validation", "display-navigation-20261016"]);
    let view = manager.open_browse_view(owner, NOW).unwrap();
    let choice = manager.discover_roots_in_browse_view(owner, &view, NOW).unwrap().into_iter()
        .find(|root| root.label == "I:\\").expect("real physical I discovery");
    let directory = manager.enter_choice_in_browse_view(owner, &choice.root_id, &view, NOW).unwrap();
    let mut current = LocalFileViewDirectory { view, directory, resolved_root: None };
    for name in route {
        let selected = child(manager, owner, &current, &name);
        current = manager.navigate_display_directory(owner, &current.view, selected.display_selector.as_deref().unwrap(), NOW).unwrap();
    }
    current
}
fn effects(fixture: &fixture::Fixture) -> i64 {
    fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effects", &[]).unwrap().get(0)
}
fn reject_without_ipc(manager: &LocalFileManager, expected: FileError,
    call: impl FnOnce() -> Result<LocalFileViewDirectory, FileError>) {
    let generation = manager.native_worker_snapshot().unwrap().generation;
    let (result, work) = yichen_file_worker::observe_worker_reads(call);
    assert_eq!(result.err(), Some(expected));
    assert_eq!(work.ipc_requests, 0);
    assert_eq!(serde_json::to_value(work.commands).unwrap(),
        serde_json::to_value(yichen_file_worker::WorkerCommandObservation::default()).unwrap());
    assert_eq!(manager.native_worker_snapshot().unwrap().generation, generation);
}

#[test]
#[ignore = "separate supervised fresh initdb only, raw/PID/nonce/Ready guards, no PG business or worker"]
fn prepare_display_navigation_owned_ready_fixture() {
    require_release_host();
    fixture::Fixture::prepare_display_navigation();
}

#[test]
#[ignore = "exact supervised new Ready fixture, real A1 and normal release worker; I metadata route and fresh repository-owned empty files only, no ACL/root control/cleanup"]
fn owner_signed_display_navigation_reads_current_entity_and_keeps_strict_qualification() {
    require_release_host();
    let fixture = fixture::Fixture::for_display_navigation_readonly_i();
    let parent_path = fixture.files.join("navigation-parent");
    let selected_path = parent_path.join("changed-child");
    let replacement_path = parent_path.join("replacement");
    fs::create_dir(&parent_path).unwrap();
    fs::create_dir(&selected_path).unwrap();
    fs::create_dir(&replacement_path).unwrap();
    fs::OpenOptions::new().write(true).create_new(true).open(parent_path.join("file.bin")).unwrap();
    fs::OpenOptions::new().write(true).create_new(true).open(parent_path.join("busy.bin")).unwrap();
    fs::OpenOptions::new().write(true).create_new(true).open(parent_path.join("missing.bin")).unwrap();
    let original: StoredSnapshot = NativeDirectory::open_trusted(&selected_path).unwrap().snapshot().unwrap().into();
    let owner = local_actor(&fixture.authorization);
    let config = FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").unwrap()));
    assert!(config.require_production_build);
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), fixture.authorization.clone(), fixture.binding(), config).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let files = enter_owned(&manager, &owner, &fixture.files);
    let parent_entry = child(&manager, &owner, &files, "navigation-parent");
    let parent = manager.navigate_display_directory(&owner, &files.view, parent_entry.display_selector.as_deref().unwrap(), NOW).unwrap();
    let selected = child(&manager, &owner, &parent, "changed-child");
    let stable_file = child(&manager, &owner, &parent, "file.bin");
    let busy_file = child(&manager, &owner, &parent, "busy.bin");
    let missing_file = child(&manager, &owner, &parent, "missing.bin");
    let stable_selector = stable_file.display_selector.as_deref().unwrap();
    let busy_selector = busy_file.display_selector.as_deref().unwrap();
    let missing_selector = missing_file.display_selector.as_deref().unwrap();
    let selector = selected.display_selector.as_deref().unwrap();
    let qualification = manager.qualify_display_entries(&owner, &parent.view, &LocalFileQualificationRequest {
        selectors: vec![selector.into()] }, NOW).unwrap().remove(0);
    let LocalFileQualificationOutcome::Qualified { entry: strict, .. } = qualification else { panic!("fresh owned child must qualify"); };
    assert!(matches!(manager.qualify_display_entries(&owner, &parent.view, &LocalFileQualificationRequest {
        selectors: vec![stable_selector.into()] }, NOW).unwrap()[0], LocalFileQualificationOutcome::Qualified { .. }));
    fs::OpenOptions::new().write(true).create_new(true).open(selected_path.join("fresh-empty.bin")).unwrap();
    let fresh: StoredSnapshot = NativeDirectory::open_trusted(&selected_path).unwrap().snapshot().unwrap().into();
    assert_eq!((fresh.identity, fresh.creation_time), (original.identity, original.creation_time));
    assert!(fresh.last_write_time != original.last_write_time || fresh.change_time != original.change_time,
        "the fresh owned input must actually change a strict directory version");
    let strict_operation = "b1.strict.old.rename";
    let strict_request = LocalFileMutationRequest { operation_id: strict_operation.into(),
        mutation: LocalFileMutation::MoveRename { source_ref: strict.entry_ref, expected_revision: strict.revision,
            parent_ref: parent.directory.entry_ref.clone(), name: "must-not-rename".into() } };
    let (strict_attempt, strict_work) = yichen_file_worker::observe_worker_reads(||
        manager.mutate_receipted(&owner, &strict_request, NOW));
    println!("B1 strict old-ref rename: result={:?} completed_host_replies={} completed_host_commands={:?}",
        strict_attempt.as_ref().err(), strict_work.ipc_requests, strict_work.commands);
    // The directory Move guard rejects a stale whole snapshot before native
    // dispatch. Ordered refusal remains Err; query its original terminal receipt.
    assert_eq!(strict_attempt.err(), Some(FileError::StaleReference));
    assert_eq!(strict_work.commands.metadata_batches, 1, "the real source metadata CAS guard must be reached");
    let strict_receipt = manager.lookup_effect(&owner, strict_operation).unwrap().expect("original strict rename refusal receipt");
    assert_eq!(strict_receipt.operation_id, strict_operation);
    assert!(strict_receipt.accepted_sequence.is_some());
    assert_eq!(strict_receipt.state, LocalFileEffectState::Rejected);
    assert_eq!(strict_receipt.failure, Some(LocalFileEffectFailure::StaleReference));
    assert!(strict_receipt.entry.is_none());
    assert!(selected_path.is_dir() && !parent_path.join("must-not-rename").exists());
    use std::os::windows::fs::OpenOptionsExt;
    // Normal writers coexist with readonly enumeration but conflict with the
    // intentionally strict operation handle. This must affect only busy.bin.
    let busy_writer = fs::OpenOptions::new().write(true).share_mode(7)
        .open(parent_path.join("busy.bin")).unwrap();
    fs::remove_file(parent_path.join("missing.bin")).unwrap();
    let mut qualification_checkpoints = Vec::new();
    let qualification = manager.qualify_display_entries_traced(&owner, &parent.view, &LocalFileQualificationRequest {
        selectors: vec![selector.into(), stable_selector.into(), busy_selector.into(), missing_selector.into()] },
        NOW, |_, _| {}, |point| qualification_checkpoints.push(point)).unwrap();
    println!("B1 strict display qualification: changed_child checkpoints={qualification_checkpoints:?}");
    assert_eq!(qualification[0], LocalFileQualificationOutcome::Changed { display_selector: selector.into() });
    assert!(matches!(&qualification[1], LocalFileQualificationOutcome::Qualified { entry, .. }
        if entry.display_selector.as_deref() == Some(stable_selector) && entry.allowed_actions.contains(&ServerFileAction::Download)),
        "a changed child cannot revoke its healthy sibling's operation authority");
    assert_eq!(qualification[2], LocalFileQualificationOutcome::Changed { display_selector: busy_selector.into() });
    assert_eq!(qualification[3], LocalFileQualificationOutcome::Changed { display_selector: missing_selector.into() });
    drop(busy_writer);
    assert!(matches!(manager.qualify_display_entries(&owner, &parent.view, &LocalFileQualificationRequest {
        selectors: vec![busy_selector.into()] }, NOW).unwrap()[0], LocalFileQualificationOutcome::Qualified { .. }),
        "the same unchanged selector can qualify after the external writer releases its normal handle");
    assert!(qualification_checkpoints.iter().any(|point| matches!(*point, "version_last_write" | "version_change")),
        "strict qualification identifies the version category, not private values");
    let before = effects(&fixture);
    let mut checkpoints = Vec::new();
    let (entered, navigation_work) = yichen_file_worker::observe_worker_reads(|| manager.navigate_display_directory_traced(
        &owner, &parent.view, selector, NOW, |point| checkpoints.push(point)));
    println!("B1 signed navigation: result={:?} checkpoints={checkpoints:?} completed_host_replies={} completed_host_commands={:?}",
        entered.as_ref().err(), navigation_work.ipc_requests, navigation_work.commands);
    let entered = entered.unwrap();
    assert_eq!(entered.view.view_ref, parent.view.view_ref);
    assert_eq!(entered.view.page_generation, parent.view.page_generation + 1);
    assert_eq!(entered.directory.revision, object_revision(fresh));
    assert_eq!(checkpoints.last(), Some(&"installed"));
    assert!(navigation_work.ipc_requests > 0);
    assert_eq!(navigation_work.commands.range_reads, 0);
    assert_eq!(effects(&fixture), before, "signed read navigation creates no mutation intent/receipt");
    assert!(rows(&manager, &owner, &entered).iter().any(|row| row.display_name == "fresh-empty.bin"));
    reject_without_ipc(&manager, FileError::StaleReference, || manager.navigate_display_directory(&owner, &parent.view, selector, NOW));
    let parent = manager.parent_browse_directory(&owner, &entered.view, NOW).unwrap();
    let listed = rows(&manager, &owner, &parent);
    let replacement = listed.iter().find(|row| row.display_name == "replacement").unwrap();
    let file = listed.iter().find(|row| row.display_name == "file.bin").unwrap();
    reject_without_ipc(&manager, FileError::Denied, || manager.navigate_display_directory(&owner, &parent.view, file.display_selector.as_deref().unwrap(), NOW));
    reject_without_ipc(&manager, FileError::InvalidRequest, || manager.navigate_display_directory(&owner, &parent.view, parent.directory.display_selector.as_deref().unwrap(), NOW));
    let other_view = manager.open_browse_view(&owner, NOW).unwrap();
    reject_without_ipc(&manager, FileError::StaleReference, || manager.navigate_display_directory(&owner, &other_view, replacement.display_selector.as_deref().unwrap(), NOW));
    let member = TrustedFileActor::ServerMember { workspace_id: fixture.authorization.workspace.clone(), session_id: "4".repeat(32),
        member_id: fixture.authorization.member.clone(), device_id: fixture.authorization.device.clone(), connection_epoch: 1 };
    reject_without_ipc(&manager, FileError::Denied, || manager.navigate_display_directory(&member, &parent.view, replacement.display_selector.as_deref().unwrap(), NOW));
    let mut forged = replacement.display_selector.clone().unwrap().into_bytes();
    forged[0] = if forged[0] == b'0' { b'1' } else { b'0' };
    reject_without_ipc(&manager, FileError::Denied, || manager.navigate_display_directory(&owner, &parent.view, std::str::from_utf8(&forged).unwrap(), NOW));
    fs::rename(&replacement_path, parent_path.join("replacement-original-retained")).unwrap();
    fs::create_dir(&replacement_path).unwrap();
    assert_eq!(manager.navigate_display_directory(&owner, &parent.view, replacement.display_selector.as_deref().unwrap(), NOW).err(), Some(FileError::StaleReference));
    assert!(manager.validate_browse_view(&owner, &parent.view, NOW).is_ok());
    let fork = manager.fork_owner_browse_directory(&owner, &parent.view, NOW).unwrap();
    let selected = child(&manager, &owner, &fork, "changed-child");
    let mut replaced_view = None;
    let mut replacement_checkpoints = Vec::new();
    let mut replacements = 0;
    let replacement_attempt = manager.navigate_display_directory_traced(&owner, &fork.view, selected.display_selector.as_deref().unwrap(), NOW, |point| {
        replacement_checkpoints.push(point);
        if point == "page_cas" {
            replacements += 1;
            replaced_view = Some(manager.replace_browse_page(&owner, &fork.view, NOW).unwrap());
        }
    });
    println!("B1 concurrent page replacement: result={:?} checkpoints={replacement_checkpoints:?}", replacement_attempt.as_ref().err());
    // Public replacement closes the original native read view. Its old lineage
    // cannot be rebound, even before the later registry page-CAS check.
    assert_eq!(replacement_attempt.err(), Some(FileError::Unavailable));
    assert_eq!(replacements, 1);
    assert_eq!(replacement_checkpoints.last(), Some(&"page_cas"));
    assert!(!replacement_checkpoints.contains(&"installed"));
    let replaced_view = replaced_view.unwrap();
    assert_eq!(replaced_view.view_ref, fork.view.view_ref);
    assert_eq!(replaced_view.page_generation, fork.view.page_generation + 1);
    assert_eq!(manager.validate_browse_view(&owner, &fork.view, NOW), Err(FileError::StaleReference));
    assert!(manager.validate_browse_view(&owner, &replaced_view, NOW).is_ok());
    let refreshed = manager.refresh_browse_directory(&owner, &replaced_view, NOW).unwrap();
    assert_eq!(refreshed.directory.display_name, parent.directory.display_name, "lost page CAS cannot install the selected child");
    let close = manager.fork_owner_browse_directory(&owner, &parent.view, NOW).unwrap();
    let selected = child(&manager, &owner, &close, "changed-child");
    let mut close_checkpoints = Vec::new();
    let mut closes = 0;
    let close_attempt = manager.navigate_display_directory_traced(&owner, &close.view, selected.display_selector.as_deref().unwrap(), NOW, |point| {
        close_checkpoints.push(point);
        if point == "child_identity" {
            closes += 1;
            manager.close_browse_view(&owner, &close.view, NOW).unwrap();
        }
    });
    println!("B1 concurrent close: result={:?} checkpoints={close_checkpoints:?}", close_attempt.as_ref().err());
    assert_eq!(close_attempt.err(), Some(FileError::StaleReference));
    assert_eq!(closes, 1);
    assert_eq!(close_checkpoints.last(), Some(&"parent_lineage_after"));
    assert!(!close_checkpoints.contains(&"installed"));
    assert_eq!(manager.validate_browse_view(&owner, &close.view, NOW), Err(FileError::StaleReference));
    assert_eq!(effects(&fixture), before);
    let roots = manager.known_root_views(&owner).unwrap();
    assert_eq!(roots.len(), 1); assert_eq!(roots[0].label, "I:\\");
    let mut sql = fixture.connect_file();
    let root: RootBinding = serde_json::from_value(sql.query_one("SELECT binding_json FROM yichen_local_files.roots", &[]).unwrap().get(0)).unwrap();
    assert_eq!(root.host_path_utf16, "I:\\".encode_utf16().collect::<Vec<_>>());
    assert_eq!(root.source_kind, RootSourceKind::MappedDrive);
    assert!(!root.network && root.private_control.is_none());
    let reservations: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.private_control_reservations", &[]).unwrap().get(0);
    assert_eq!(reservations, 0);
    for view in [&parent.view, &refreshed.view, &other_view] { manager.close_browse_view(&owner, view, NOW).unwrap(); }
    let lifecycle = manager.native_lifecycle(); lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    drop(manager);
    assert!(lifecycle.actual_exit());
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|state| state.host_io_threads != 0 || state.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "the owned normal-worker host tail did not join");
        std::thread::sleep(Duration::from_millis(10));
    }
    let value = serde_json::json!({"fixture": fixture.root, "owned_files": fixture.files, "original_child": original,
        "fresh_child": fresh, "strict_rename_refusal": strict_receipt, "strict_rename_completed_host_commands": strict_work.commands,
        "checkpoints": checkpoints, "replacement_checkpoints": replacement_checkpoints, "close_checkpoints": close_checkpoints,
        "qualification_checkpoints": qualification_checkpoints, "completed_host_commands": navigation_work.commands,
        "host_ipc_replies": navigation_work.ipc_requests, "child_os_telemetry_available": false,
        "no_navigation_effects": true, "worker_actual_exit": lifecycle.actual_exit(), "cleanup_performed": false,
        "busy_and_missing_children_isolated": true, "busy_child_recovers_after_writer_closes": true,
        "limits": "empty owned files; no ACL, root private control, alias, body read or natural idle claim",
        "gaps": ["actual reparse/ACL or owner authorization revocation", "worker generation restart", "normal GUI and natural idle", "all write/effect families"]});
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(fixture.root.join("display-navigation-results.json")).unwrap();
    file.write_all(&serde_json::to_vec_pretty(&value).unwrap()).unwrap(); file.sync_all().unwrap();
}
