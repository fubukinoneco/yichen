#![cfg(all(windows, feature = "read-diagnostics"))]

use sha2::{Digest, Sha256};
use std::{fs, path::{Component, Path, PathBuf, Prefix}, sync::{Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use yichen_contracts::*;
use yichen_file_native::{NativeDirectory, NativeReadObservation};
use yichen_file_worker::WorkerReadObservation;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_server::*;
#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;

const NOW: u64 = 7_000_000;

fn require_release_host() {
    let host = yichen_file_worker::FileWorkerBuildInfo::current();
    assert_eq!(host.profile, "release",
        "this gate pins the admitted A03 normal release child; compile this target with --release before any fixture/initdb");
    println!("AUTH_ORDER_HOST_BUILD {}", serde_json::to_string(&host).unwrap());
}
fn unique() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("fresh owned fixture nonce");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn qualify(manager: &LocalFileManager, owner: &TrustedFileActor, view: &LocalFileViewLease,
    entry: &LocalFileEntryView) -> LocalFileEntryView {
    match manager.qualify_display_entries(owner, view, &LocalFileQualificationRequest {
        selectors: vec![entry.display_selector.clone().expect("real owner display selector")] }, NOW)
        .unwrap().remove(0) {
        LocalFileQualificationOutcome::Qualified { entry, .. } => entry,
        LocalFileQualificationOutcome::Denied { .. } | LocalFileQualificationOutcome::Changed { .. } => panic!("owned directory qualification denied or changed"),
    }
}
fn bind(manager: &LocalFileManager, owner: &TrustedFileActor, directory: &LocalFileEntryView,
    operation: &str) -> LocalFileDirectoryTarget {
    let receipt = manager.register_directory_binding(owner, &LocalFileDirectoryBindingRequest {
        operation_id: operation.into(), directory_ref: directory.entry_ref.clone(),
        expected_revision: directory.revision.clone(), display_name: operation.into() }, NOW).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    receipt.target.expect("public owner API confirmed a genuine current loc")
}
fn navigate_owner(manager: &LocalFileManager, owner: &TrustedFileActor,
    current: LocalFileViewDirectory, name: &str) -> LocalFileViewDirectory {
    let mut cursor = None;
    for _ in 0..16 {
        let page = manager.list_in_browse_view(owner, &LocalFileListRequest {
            directory_ref: current.directory.entry_ref.clone(), cursor, page_size: 64 },
            &current.view, NOW).unwrap();
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.display_name == name) {
            let selected = qualify(manager, owner, &current.view, &entry);
            return manager.navigate_browse_directory(owner, &current.view, &selected.entry_ref, NOW).unwrap();
        }
        cursor = page.next_cursor;
        if cursor.is_none() { break; }
    }
    panic!("exact owned route unavailable within 16 current-level metadata pages; no source fallback");
}
fn enter_owned_files(manager: &LocalFileManager, owner: &TrustedFileActor, files: &Path)
    -> LocalFileViewDirectory {
    let base = PathBuf::from("I:\\yichen\\.validation\\authorization-order-20261015")
        .canonicalize().unwrap();
    assert_eq!(files.file_name().unwrap(), "files");
    let domain = files.parent().unwrap();
    assert_eq!(domain.parent().unwrap().canonicalize().unwrap(), base);
    let nonce = domain.file_name().unwrap().to_str().unwrap().strip_prefix("domain-").unwrap();
    assert!(nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    let mut components = files.components();
    assert!(matches!(components.next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), Prefix::Disk(b'I') | Prefix::VerbatimDisk(b'I'))));
    assert!(matches!(components.next(), Some(Component::RootDir)));
    let route: Vec<_> = components.map(|component| match component {
        Component::Normal(name) => name.to_str().expect("ASCII owned route").to_owned(),
        _ => panic!("no alternate source selector"),
    }).collect();
    assert_eq!(route.len(), 5);
    assert_eq!(&route[..3], &["yichen", ".validation", "authorization-order-20261015"]);
    let view = manager.open_browse_view(owner, NOW).unwrap();
    let choice = manager.discover_roots_in_browse_view(owner, &view, NOW).unwrap().into_iter()
        .find(|choice| choice.label == "I:\\").expect("actual logical I: discovery only");
    let directory = manager.enter_choice_in_browse_view(owner, &choice.root_id, &view, NOW).unwrap();
    let mut current = LocalFileViewDirectory { view, directory, resolved_root: None };
    for name in route { current = navigate_owner(manager, owner, current, &name); }
    current
}
fn list_rule(id: &str, target: &LocalFileDirectoryTarget, allow: bool, deny: bool) -> ServerFileAuthorizationRule {
    assert!(target.directory_anchor.starts_with("loc:"));
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(),
        root_security_generation: target.root_security_generation, definition_version: target.definition_version,
        directory_anchor: target.directory_anchor.clone(), include_descendants: true,
        allow: if allow { vec![ServerFileAction::List] } else { vec![] },
        deny: if deny { vec![ServerFileAction::List] } else { vec![] } }
}
fn policy(rules: Vec<ServerFileAuthorizationRule>) -> ServerAuthorizationSnapshot {
    ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: rules }
}
fn live_revision(fixture: &fixture::Fixture) -> u64 {
    let a = &fixture.authorization;
    let context = SharedMemberContext::from_authenticated_session(a.workspace.clone(), "4".repeat(32)).unwrap();
    // This first-party read still validates the original member/device/session.
    a.store.file_authorization_snapshot(&context, &a.member, &a.device, 100).unwrap().0.revision
}
fn set_policy(fixture: &fixture::Fixture, rules: Vec<ServerFileAuthorizationRule>, operation: &str) {
    fixture.authorization.set_member_policy(policy(rules), operation);
    println!("AUTH_ORDER_POLICY operation={operation} active_session=true revision={}", live_revision(fixture));
}
fn native_json(counts: &NativeReadObservation) -> serde_json::Value {
    serde_json::json!({ "logical_drive_index": counts.logical_drive_index_requests,
        "drive_type": counts.drive_type_requests, "network_connection": counts.network_connection_requests,
        "drive_mapping": counts.drive_mapping_requests, "network_provider": counts.network_provider_requests,
        "opens": counts.native_open_requests, "snapshots": counts.snapshot_calls,
        "metadata": counts.metadata_api_requests, "enumeration": counts.enumeration_api_requests,
        "enumeration_bytes": counts.enumeration_buffer_capacity_bytes, "records": counts.observed_directory_records,
        "body_reads": counts.data_read_requests, "enumerated_directories": counts.enumerated_directories.len() })
}
fn measured<T>(case: &str, evidence: &mut Vec<serde_json::Value>,
    call: impl FnOnce() -> Result<T, FileError>) -> (Result<T, FileError>, WorkerReadObservation, NativeReadObservation) {
    let ((result, worker), direct) = yichen_file_native::observe_native_reads(||
        yichen_file_worker::observe_worker_reads(call));
    let row = serde_json::json!({ "case": case, "error": format!("{:?}", result.as_ref().err()),
        "host_ipc_replies": worker.ipc_requests, "completed_host_commands": &worker.commands,
        "direct_native": native_json(&direct), "normal_child_native_diagnostics": false,
        "child_native_counters_are_not_os_evidence": true });
    println!("AUTH_ORDER_OBSERVATION {row}");
    evidence.push(row);
    (result, worker, direct)
}
fn assert_direct_zero(counts: &NativeReadObservation) {
    assert_eq!(native_json(counts), native_json(&NativeReadObservation::default()),
        "no instrumented direct-native work on the measured calling thread");
}
fn reject_without_work<T>(manager: &LocalFileManager, fixture: &fixture::Fixture, case: &str,
    expected: FileError, evidence: &mut Vec<serde_json::Value>, call: impl FnOnce() -> Result<T, FileError>) {
    let before = manager.native_worker_snapshot().unwrap();
    let captures = fixture.authorization.captures.load(Ordering::SeqCst);
    let revision = live_revision(fixture);
    let (result, worker, direct) = measured(case, evidence, call);
    assert_eq!(result.err(), Some(expected));
    assert_eq!(worker.ipc_requests, 0, "denial cannot dispatch a worker command and wait for its reply");
    assert_eq!(serde_json::to_value(&worker.commands).unwrap(),
        serde_json::to_value(yichen_file_worker::WorkerCommandObservation::default()).unwrap());
    assert_direct_zero(&direct);
    let after = manager.native_worker_snapshot().unwrap();
    assert_eq!(after.generation, before.generation, "denial cannot restart or replace the worker");
    assert_eq!((before.active_reads, before.active_write, before.queued_reads, before.queued_writes), (0, false, 0, 0));
    assert_eq!((after.active_reads, after.active_write, after.queued_reads, after.queued_writes), (0, false, 0, 0));
    assert_eq!(live_revision(fixture), revision, "the exact original A1 member/session remains live and unchanged");
    if expected == FileError::Denied {
        assert!(fixture.authorization.captures.load(Ordering::SeqCst) > captures,
            "software action denial must use the original real A1 authorization adapter");
    }
}
fn allow_with_work<T>(case: &str, evidence: &mut Vec<serde_json::Value>,
    call: impl FnOnce() -> Result<T, FileError>) -> T {
    let (result, worker, direct) = measured(case, evidence, call);
    let result = result.unwrap();
    assert!(worker.ipc_requests > 0, "same-target Allow must prove a non-vacuous native qualification path");
    assert!(worker.commands.root_opens + worker.commands.directory_opens > 0);
    assert!(worker.commands.directory_snapshots > 0);
    assert_eq!((worker.commands.file_opens, worker.commands.range_reads, direct.data_read_requests), (0, 0, 0));
    result
}
fn assert_list_only(entry: &LocalFileEntryView) {
    assert_eq!(entry.allowed_actions, vec![ServerFileAction::List]);
    assert_eq!(entry.kind, LocalFileEntryKind::Directory);
    assert!(entry.byte_length.is_none());
}
fn assert_formal_i_source(fixture: &fixture::Fixture, manager: &LocalFileManager, owner: &TrustedFileActor,
    target: &LocalFileDirectoryTarget) {
    let roots = manager.known_root_views(owner).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].label, "I:\\");
    assert_eq!(roots[0].root_id, target.root_id);
    assert_eq!(roots[0].kind, LocalFileRootKind::LocalVolume);
    let mut sql = fixture.connect_file();
    let rows = sql.query("SELECT binding_json FROM yichen_local_files.roots", &[]).unwrap();
    assert_eq!(rows.len(), 1);
    let root: RootBinding = serde_json::from_value(rows[0].get(0)).unwrap();
    assert_eq!(root.source_kind, RootSourceKind::MappedDrive);
    assert_eq!(root.host_path_utf16, "I:\\".encode_utf16().collect::<Vec<_>>());
    assert!(!root.network && !root.published && root.private_control.is_none());
    let reservations: i64 = sql.query_one("SELECT count(*) FROM yichen_local_files.private_control_reservations", &[]).unwrap().get(0);
    assert_eq!(reservations, 0);
}

#[test]
#[ignore = "fresh initdb only; original PID/raw/nonce supervised setup, no PG start, worker or file business"]
fn prepare_authorization_order_owned_postgres_only() {
    require_release_host();
    fixture::Fixture::prepare_authorization_order();
}

#[test]
#[ignore = "exact supervised Ready PG, actual A1 and matching normal worker; genuine I: metadata route to new owned directory only, no root control or body access"]
fn known_target_list_denials_precede_actual_worker_qualification() {
    require_release_host();
    let fixture = fixture::Fixture::for_authorization_order_readonly_i();
    // Freeze only these known owned directories after construction, without enumeration.
    for relative in ["small/child-0000", "small", "large/child-0000", "large", "deep", ""] {
        let directory = NativeDirectory::open_trusted(&fixture.files.join(relative)).unwrap();
        let snapshot = directory.snapshot().unwrap();
        assert!(snapshot.directory && snapshot.creation_time > 0 && snapshot.identity.id128_parts().is_some());
    }
    let owner = local_actor(&fixture.authorization);
    let actor = member(&fixture.authorization);
    let config = FileWorkerConfig::production(PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE")
        .expect("matching protocol/profile, normal diagnostics=false worker")));
    assert!(config.require_production_build);
    let mut host = fixture.binding();
    host.shared_server_workspace_id = None;
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), fixture.authorization.clone(),
        host, config).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let original_source = manager.shared_source_binding().unwrap();
    assert_eq!(original_source, LocalFileSharedSourceBinding { workspace_id: None, version: 0 });
    let source = manager.attach_shared_source(&owner, "auth-order.attach-source",
        &fixture.authorization.workspace, original_source.version).unwrap();
    assert_eq!(source, LocalFileSharedSourceBinding {
        workspace_id: Some(fixture.authorization.workspace.clone()), version: 1 });
    assert_eq!(manager.shared_source_binding().unwrap(), source);
    let files = enter_owned_files(&manager, &owner, &fixture.files);
    let files_target = bind(&manager, &owner, &qualify(&manager, &owner, &files.view, &files.directory), "auth-order.bind.files");
    let small = navigate_owner(&manager, &owner, files, "small");
    let small_target = bind(&manager, &owner, &qualify(&manager, &owner, &small.view, &small.directory), "auth-order.bind.small");
    let child = navigate_owner(&manager, &owner, small, "child-0000");
    let child_target = bind(&manager, &owner, &qualify(&manager, &owner, &child.view, &child.directory), "auth-order.bind.child");
    assert_formal_i_source(&fixture, &manager, &owner, &child_target);
    assert_eq!(files_target.root_id, child_target.root_id);
    assert_eq!(small_target.root_id, child_target.root_id);
    manager.close_browse_view(&owner, &child.view, NOW).unwrap();
    fixture.phase("authorization-order-genuine-i-route-and-public-bindings");

    let mut evidence = Vec::new();
    let directory_selector = LocalFilePublishedEntrySelector::Directory { directory_anchor: child_target.directory_anchor.clone() };
    let directory_view = manager.open_browse_view(&actor, NOW).unwrap();
    set_policy(&fixture, vec![list_rule("deep-list-only", &child_target, true, false)], "auth-order.deep-allow-no-ancestor-grants");
    let directory = allow_with_work("directory-selector-deep-allow-no-ancestor-list", &mut evidence, ||
        manager.enter_published_entry_in_browse_view(&actor, &directory_selector, &directory_view, NOW));
    assert_list_only(&directory);
    let direct = allow_with_work("direct-published-directory-same-target-allow", &mut evidence, ||
        manager.enter_published_directory(&actor, &child_target.directory_anchor, NOW));
    assert_list_only(&direct);
    set_policy(&fixture, vec![], "auth-order.deep-revoke-action-only");
    reject_without_work(&manager, &fixture, "directory-selector-revoked-live-session", FileError::Denied, &mut evidence, ||
        manager.enter_published_entry_in_browse_view(&actor, &directory_selector, &directory_view, NOW));
    reject_without_work(&manager, &fixture, "direct-published-directory-no-grant", FileError::Denied, &mut evidence, ||
        manager.enter_published_directory(&actor, &child_target.directory_anchor, NOW));
    manager.validate_browse_view(&actor, &directory_view, NOW).unwrap();
    set_policy(&fixture, vec![list_rule("deep-deny", &child_target, false, true)], "auth-order.deep-explicit-deny");
    reject_without_work(&manager, &fixture, "directory-selector-explicit-deny", FileError::Denied, &mut evidence, ||
        manager.enter_published_entry_in_browse_view(&actor, &directory_selector, &directory_view, NOW));
    set_policy(&fixture, vec![list_rule("ancestor-deny", &small_target, false, true),
        list_rule("deep-allow", &child_target, true, false)], "auth-order.deep-ancestor-deny");
    reject_without_work(&manager, &fixture, "directory-selector-ancestor-deny", FileError::Denied, &mut evidence, ||
        manager.enter_published_entry_in_browse_view(&actor, &directory_selector, &directory_view, NOW));
    manager.close_browse_view(&actor, &directory_view, NOW).unwrap();
    fixture.phase("authorization-order-published-directory");

    set_policy(&fixture, vec![list_rule("small", &small_target, true, false),
        list_rule("child", &child_target, true, false)], "auth-order.member-route-allow");
    let view = manager.open_browse_view(&actor, NOW).unwrap();
    let small_selector = LocalFilePublishedEntrySelector::Directory { directory_anchor: small_target.directory_anchor.clone() };
    let directory = manager.enter_published_entry_in_browse_view(&actor, &small_selector, &view, NOW).unwrap();
    let page = manager.list_in_browse_view(&actor, &LocalFileListRequest { directory_ref: directory.entry_ref,
        cursor: None, page_size: 64 }, &view, NOW).unwrap();
    assert!(page.next_cursor.is_none());
    assert_eq!(page.entries.len(), 1);
    let child_ref = page.entries.into_iter().find(|entry| entry.display_name == "child-0000").unwrap();
    assert_list_only(&child_ref);
    set_policy(&fixture, vec![list_rule("small", &small_target, true, false),
        list_rule("child-deny", &child_target, false, true)], "auth-order.navigate-deny-child-under-allowed-parent");
    reject_without_work(&manager, &fixture, "navigate-known-ref-revoked-live-view", FileError::Denied, &mut evidence, ||
        manager.navigate_browse_directory(&actor, &view, &child_ref.entry_ref, NOW));
    manager.validate_browse_view(&actor, &view, NOW).unwrap();
    set_policy(&fixture, vec![list_rule("small", &small_target, true, false),
        list_rule("child", &child_target, true, false)], "auth-order.navigate-restore-same-ref");
    let navigated = allow_with_work("navigate-same-known-ref-allow", &mut evidence, ||
        manager.navigate_browse_directory(&actor, &view, &child_ref.entry_ref, NOW));
    assert_eq!(navigated.view.page_generation, view.page_generation + 1);
    assert_list_only(&navigated.directory);
    set_policy(&fixture, vec![list_rule("small", &small_target, true, false),
        list_rule("child-deny", &child_target, false, true)], "auth-order.refresh-deny-child-under-allowed-parent");
    reject_without_work(&manager, &fixture, "refresh-known-bookmark-revoked-live-view", FileError::Denied, &mut evidence, ||
        manager.refresh_browse_directory(&actor, &navigated.view, NOW));
    manager.validate_browse_view(&actor, &navigated.view, NOW).unwrap();
    set_policy(&fixture, vec![list_rule("child", &child_target, true, false)], "auth-order.refresh-deep-allow-only");
    let refreshed = allow_with_work("refresh-same-bookmark-allow", &mut evidence, ||
        manager.refresh_browse_directory(&actor, &navigated.view, NOW));
    assert_eq!(refreshed.view.page_generation, navigated.view.page_generation + 1);
    reject_without_work(&manager, &fixture, "true-parent-no-grant-child-still-allowed", FileError::Denied, &mut evidence, ||
        manager.parent_browse_directory(&actor, &refreshed.view, NOW));
    manager.validate_browse_view(&actor, &refreshed.view, NOW).unwrap();
    set_policy(&fixture, vec![list_rule("small", &small_target, true, false),
        list_rule("child", &child_target, true, false)], "auth-order.true-parent-allow");
    let parent = allow_with_work("true-parent-same-route-allow", &mut evidence, ||
        manager.parent_browse_directory(&actor, &refreshed.view, NOW));
    assert_eq!(parent.directory.display_name, "small");
    assert_eq!(parent.view.page_generation, refreshed.view.page_generation + 1);
    assert_list_only(&parent.directory);
    manager.close_browse_view(&actor, &parent.view, NOW).unwrap();
    fixture.phase("authorization-order-member-navigation-refresh-parent");

    set_policy(&fixture, vec![list_rule("child", &child_target, true, false)], "auth-order.late-revoke-allow");
    fixture.authorization.revoke_after_capture.store(true, Ordering::SeqCst);
    let (late, worker, direct) = measured("qualification-time-revoke-rejects-after-nonzero-work", &mut evidence, ||
        manager.enter_published_directory(&actor, &child_target.directory_anchor, NOW));
    assert_eq!(late.err(), Some(FileError::Conflict));
    assert!(worker.ipc_requests > 0 && worker.commands.directory_opens > 0,
        "revocation after capture is not a zero-work denial and must not be reported as one");
    assert_eq!((worker.commands.file_opens, worker.commands.range_reads, direct.data_read_requests), (0, 0, 0));
    assert!(live_revision(&fixture) > 0);
    assert_formal_i_source(&fixture, &manager, &owner, &child_target);
    let lifecycle = manager.native_lifecycle();
    lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit());
    drop(manager);
    fixture.phase("authorization-order-native-terminal");
    let results = serde_json::json!({ "version": 1, "scope": "full manager + actual isolated A1 + normal matching worker; known-target List ordering only",
        "source": "real logical I: discover/enter and bounded per-level owner list/qualify/navigate to exact fresh owned files directory",
        "physical_root_loc_registered": false, "physical_root_loc_granted": false,
        "owned_loc_rules_inherit_descendants": true, "root_private_control": false, "root_acl_changed": false,
        "member_root_enumeration": false, "file_body_commands": false, "production_child_native_diagnostics": false,
        "claim": "zero observed host worker command/reply and zero instrumented same-thread direct-native work within each pre-revoked denied call; not global OS telemetry",
        "gaps": ["published Root selector/root generation", "create/overwrite upload sink continuation", "resume_sink", "effect FIFO/Unknown receipts", "arbitrary concurrent OS activity"],
        "actual_worker_exit": lifecycle.actual_exit(), "observations": evidence });
    fs::write(fixture.root.join("authorization-order-results.json"), serde_json::to_vec_pretty(&results).unwrap()).unwrap();
    println!("AUTH_ORDER_RESULTS {}", fixture.root.join("authorization-order-results.json").display());
}
