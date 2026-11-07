#![cfg(all(windows, feature = "read-diagnostics"))]

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
#[path = "support/cross_volume_directory_member_runtime.rs"]
mod support;

use sha2::{Digest, Sha256};
use std::{ffi::OsString, fs, io::Write, os::windows::ffi::OsStringExt,
    path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_server::*;
use yichen_transfer::{CanonicalTransferWorkerLease, PersistedTransferSession, PostgresTransferStore,
    SharedTransferScheduler, TaskVisibility};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    CoreLimits, TransferSink, TransferSource};
use support::*;

const ROOT_BODY: &[u8] = b"synthetic-root-body";
const CHILD_BODY: &[u8] = b"synthetic-protected-body";
const DENIED_OPERATION: &str = "dual.move.denied.child";
const ALLOWED_OPERATION: &str = "dual.move.original.allowed";

fn unique() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
fn now() -> u64 { u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap() }
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner { owner_id: a.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(), device_id: a.device.clone() }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember { workspace_id: a.workspace.clone(), session_id: "4".repeat(32),
        member_id: a.member.clone(), device_id: a.device.clone(), connection_epoch: 1 }
}
fn context(a: &authorization::RealAuthorization) -> AuthenticatedTransferContext {
    AuthenticatedTransferContext { source_id: a.workspace.clone(),
        actor: TransferActor::ServerMember { member_id: a.member.clone(), device_id: a.device.clone() },
        session_binding: "4".repeat(32), connection_epoch: 1 }
}
fn snapshot(path: &Path) -> StoredSnapshot {
    yichen_file_native::NativeDirectory::open_trusted(path).unwrap().snapshot().unwrap().into()
}
fn write_new(path: &Path, bytes: &[u8]) {
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
}
fn write_evidence(root: &Path, name: &str, value: &serde_json::Value) {
    write_new(&root.join(name), &serde_json::to_vec_pretty(value).unwrap());
}
fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView,
    name: &str) -> LocalFileEntryView {
    let mut cursor = None;
    for _ in 0..64 {
        let page = manager.list(actor, &LocalFileListRequest {
            directory_ref: parent.entry_ref.clone(), cursor, page_size: 64 }, now()).unwrap();
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.display_name == name) {
            return entry;
        }
        cursor = page.next_cursor;
        if cursor.is_none() { break; }
    }
    panic!("exact newly owned route was absent from the bounded public listing: {name}");
}
fn bind(manager: &LocalFileManager, owner: &TrustedFileActor, entry: &LocalFileEntryView,
    operation: &str) -> LocalFileDirectoryTarget {
    let receipt = manager.register_directory_binding(owner, &LocalFileDirectoryBindingRequest {
        operation_id: operation.into(), directory_ref: entry.entry_ref.clone(),
        expected_revision: entry.revision.clone(), display_name: operation.into() }, now()).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    receipt.target.unwrap()
}
fn rule(id: &str, target: &LocalFileDirectoryTarget, allow: Vec<ServerFileAction>,
    deny: Vec<ServerFileAction>) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(),
        root_security_generation: target.root_security_generation, definition_version: target.definition_version,
        directory_anchor: target.directory_anchor.clone(), include_descendants: true, allow, deny }
}
fn request(operation: &str, source: &LocalFileEntryView, parent: &LocalFileEntryView,
    name: &str) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: operation.into(), mutation: LocalFileMutation::MoveRename {
        source_ref: source.entry_ref.clone(), expected_revision: source.revision.clone(),
        parent_ref: parent.entry_ref.clone(), name: name.into() } }
}
fn anchors(fixture: &fixture::Fixture) -> Vec<serde_json::Value> {
    fixture.connect_file().query("SELECT to_jsonb(a) FROM yichen_local_files.entity_anchors a ORDER BY anchor_id", &[])
        .unwrap().into_iter().map(|row| row.get(0)).collect()
}
fn canonical_intakes(fixture: &fixture::Fixture) -> Vec<serde_json::Value> {
    fixture.connect_file().query(
        "SELECT to_jsonb(i) FROM yichen_transfer.canonical_intakes i ORDER BY source_id,idempotency_key", &[])
        .unwrap().into_iter().map(|row| row.get(0)).collect()
}
fn enter_physical_drive(manager: &LocalFileManager, owner: &TrustedFileActor, letter: u8,
    expected: StoredSnapshot, fixture: &fixture::Fixture, retained: &mut RetainedResources)
    -> (RootBinding, LocalFileEntryView) {
    let drive = yichen_file_native::LogicalDrive::new(letter).unwrap();
    let choice = manager.discover_root_views(owner, now()).unwrap().into_iter()
        .find(|choice| choice.label == drive.label()).expect("literal I:/D: logical discovery");
    manager.enter_discovered_root(owner, &choice.root_id, now()).unwrap();
    let root_id = manager.known_root_views(owner).unwrap().into_iter().find(|root|
        root.label == drive.label() && root.kind == LocalFileRootKind::LocalVolume).unwrap().root_id;
    retained.bound_root(&root_id, &PathBuf::from(drive.label()));
    let operation = format!("dual.private.{}", char::from(letter));
    let configured = manager.configure_private_control(owner, &operation, &root_id);
    // The native API independently persists its random reservation before
    // create. Preserve even a refused/unknown original reservation, never retry.
    retained.reservations(fixture);
    let root = configured.expect("fresh private control required; no ACL repair or alternate path");
    assert_eq!(root.source_kind, RootSourceKind::MappedDrive);
    assert!(!root.network && root.continuity.is_some());
    assert_eq!(root.identity, expected.identity);
    assert_eq!(root.host_path_utf16, drive.label().encode_utf16().collect::<Vec<_>>());
    assert_eq!(root.trusted_source_utf16, root.host_path_utf16);
    let private = root.private_control.as_ref().unwrap();
    let private_path = PathBuf::from(drive.label()).join(OsString::from_wide(&private.name_utf16));
    let actual = snapshot(&private_path);
    assert_eq!(actual.identity, private.identity);
    retained.created(&format!("{}_private_control", char::from(letter)), &private_path, actual);
    let entered = manager.enter_root(owner, &root_id, now()).unwrap();
    (root, entered)
}
fn stop(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u128) {
    let lifecycle = manager.native_lifecycle();
    lifecycle.request_stop();
    let started = Instant::now();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit());
    let elapsed = started.elapsed().as_micros();
    drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|state|
        state.host_io_threads != 0 || state.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "this actual's normal worker host tail did not join");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifecycle, elapsed)
}

#[test]
#[ignore = "separately supervised exact Ready bootstrap; no business, PG server, worker, or external drive create"]
fn prepare_cross_volume_directory_member_owned_ready_fixture() {
    assert!(!cfg!(debug_assertions), "match the admitted release worker before initdb");
    fixture::Fixture::prepare_directory_move_dual();
}

#[test]
#[ignore = "explicitly approved real I:/D: new synthetic roots/private controls; dedicated Ready PG and matching normal release A03 worker"]
fn member_cross_volume_directory_move_denies_registered_child_and_completes_without_reentry() {
    assert!(!cfg!(debug_assertions), "the admitted A03 child is release; do not relax build matching");
    let preflight = physical_volume_preflight();
    let executable = PathBuf::from(std::env::var_os("YICHEN_FILE_WORKER_EXE").expect("exact normal release A03 worker"));
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(
        executable.parent().unwrap().join("file-worker-manifest.json")).unwrap()).unwrap();
    let build: yichen_file_worker::FileWorkerBuildInfo = serde_json::from_value(manifest["build"].clone()).unwrap();
    assert!(build.matches_host(true), "same version/architecture/profile, normal production child only");
    assert_eq!(build.profile, "release");
    assert!(!build.worker_proof && !build.read_diagnostics);
    let fixture = fixture::Fixture::for_directory_move_dual();
    let started = Instant::now();
    let owner = local_actor(&fixture.authorization);
    let actor = member(&fixture.authorization);
    let context = context(&fixture.authorization);
    context.validate().unwrap();
    let journal = Arc::new(PostgresTransferStore::new(fixture.connect_file()));
    let _archive = OriginalReceiptArchive { fixture: &fixture, journal: journal.clone(), context: context.clone() };
    let nonce = unique();
    let source_owned = PathBuf::from(format!("I:\\yichen-r9-directory-move-{nonce}"));
    let destination_owned = PathBuf::from(format!("D:\\yichen-r9-directory-move-{nonce}"));
    let payload_bytes = (ROOT_BODY.len() + CHILD_BODY.len()) as u64;
    let conservative_payload_budget = payload_bytes * 3 + 1024;
    assert!(conservative_payload_budget <= 16 * 1024 * 1024,
        "source, copies/staging, and the admitted tiny fixture seed must fit before create");
    let file_limits = FileTransferLimits { max_object_bytes: payload_bytes,
        ..FileTransferLimits::default() };
    let mut retained = RetainedResources::new(&fixture, &preflight, &source_owned, &destination_owned);
    fs::create_dir(&source_owned).expect("fresh physical I: owned synthetic root only");
    let created_source = snapshot(&source_owned);
    assert_eq!(created_source.identity.volume(), preflight.source.identity.volume());
    retained.created("source_synthetic_root", &source_owned, created_source);
    fs::create_dir(&destination_owned).expect("fresh physical D: owned synthetic root only");
    let created_destination = snapshot(&destination_owned);
    assert_eq!(created_destination.identity.volume(), preflight.destination.identity.volume());
    retained.created("destination_synthetic_root", &destination_owned, created_destination);
    let source_path = source_owned.join("source");
    let protected_path = source_path.join("protected");
    let destination_path = destination_owned.join("destination");
    fs::create_dir(&source_path).unwrap();
    fs::create_dir(&protected_path).unwrap();
    fs::create_dir(&destination_path).unwrap();
    write_new(&source_path.join("body.bin"), ROOT_BODY);
    write_new(&protected_path.join("secret.bin"), CHILD_BODY);
    let authorization = Arc::new(MoveAuthorization::new(fixture.authorization.clone()));
    let mut host = fixture.binding();
    // A fresh host with no supplied server source is persisted as None/v0.
    // Only the subsequent real owner/A1 attach establishes the shared source.
    host.shared_server_workspace_id = None;
    let manager = Arc::new(LocalFileManager::new_with_worker(fixture.store(), authorization.clone(),
        host, FileWorkerConfig::production(executable.clone())).unwrap());
    *fixture.authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let unattached = manager.shared_source_binding().unwrap();
    assert!(unattached.workspace_id.is_none(), "fresh fixture, no old source identity");
    assert_eq!(unattached.version, 0);
    let attached = manager.attach_shared_source(&owner, "dual.attach.source",
        &fixture.authorization.workspace, unattached.version).unwrap();
    assert_eq!(attached.workspace_id.as_deref(), Some(fixture.authorization.workspace.as_str()));
    assert_eq!(attached.version, 1);
    let (source_root, source_drive) = enter_physical_drive(&manager, &owner, b'I', preflight.source,
        &fixture, &mut retained);
    let (destination_root, destination_drive) = enter_physical_drive(&manager, &owner, b'D', preflight.destination,
        &fixture, &mut retained);
    assert_ne!(source_root.identity.volume(), destination_root.identity.volume());
    let source_container = child(&manager, &owner, &source_drive, source_owned.file_name().unwrap().to_str().unwrap());
    let source = child(&manager, &owner, &source_container, "source");
    let protected = child(&manager, &owner, &source, "protected");
    let destination_container = child(&manager, &owner, &destination_drive,
        destination_owned.file_name().unwrap().to_str().unwrap());
    let destination = child(&manager, &owner, &destination_container, "destination");
    let source_target = bind(&manager, &owner, &source, "dual.bind.source");
    let protected_target = bind(&manager, &owner, &protected, "dual.bind.protected");
    let destination_target = bind(&manager, &owner, &destination, "dual.bind.destination");
    assert_eq!(source_target.root_id, source_root.root_id);
    assert_eq!(protected_target.root_id, source_root.root_id);
    assert_eq!(destination_target.root_id, destination_root.root_id);
    let endpoint_actions = vec![ServerFileAction::List, ServerFileAction::MoveRename];
    let allow = ServerAuthorizationSnapshot { schema_version: 1, grants: vec![], file_rules: vec![
        rule("source-inherited-move", &source_target, endpoint_actions.clone(), vec![]),
        rule("destination-move", &destination_target, endpoint_actions, vec![]),
    ] };
    let mut denied_policy = allow.clone();
    denied_policy.file_rules.push(rule("registered-hidden-child-deny", &protected_target, vec![],
        vec![ServerFileAction::List, ServerFileAction::MoveRename]));
    fixture.authorization.set_member_policy(denied_policy, "dual.policy.deny-child");
    let remote_source = manager.enter_published_directory(&actor, &source_target.directory_anchor, now()).unwrap();
    let remote_destination = manager.enter_published_directory(&actor, &destination_target.directory_anchor, now()).unwrap();
    for entry in [&remote_source, &remote_destination] {
        assert_eq!(entry.allowed_actions.len(), 2, "endpoint permissions are not the child denial");
        assert!(entry.allowed_actions.contains(&ServerFileAction::List));
        assert!(entry.allowed_actions.contains(&ServerFileAction::MoveRename));
    }
    let denied_request = request(DENIED_OPERATION, &remote_source, &remote_destination, "denied-moved");
    assert!(manager.is_cross_volume_move_request(&actor, &denied_request, now()).unwrap());
    let denied_identity = canonical_transfer_identity(&context.source_id, &context.actor, DENIED_OPERATION).unwrap();
    let denied_digest = sha(&serde_json::to_vec(&denied_request).unwrap());
    journal.check_canonical_intake(&denied_identity, &context.actor, &denied_digest).unwrap();
    let denied_lease = Arc::new(Mutex::new(CanonicalTransferWorkerLease::try_acquire(
        fixture.connect_file(), &denied_identity).unwrap().unwrap()));
    let before_anchors = anchors(&fixture);
    let before_source = snapshot(&source_path);
    let before_destination = snapshot(&destination_path);
    let denied_claims = AtomicUsize::new(0);
    let (refusal, denied_work) = yichen_file_worker::observe_worker_reads(||
        manager.prepare_cross_volume_move_receipted(&actor, &denied_request, &context,
            file_limits, now(), |descriptor| {
                denied_claims.fetch_add(1, Ordering::SeqCst);
                assert_eq!(descriptor.identity, denied_identity);
                denied_lease.lock().unwrap().check_original_identity(&denied_identity)
                    .map_err(|_| FileError::EffectUncertain)?;
                journal.claim_canonical_intake(&denied_identity, &context.actor, &denied_digest)
                    .map_err(|_| FileError::IntakeUncertain)
            }));
    let LocalFileMoveAdmission::Refused(refusal) = refusal.unwrap() else {
        panic!("a registered child Move deny must refuse the original request");
    };
    assert_eq!(refusal.state, LocalFileEffectState::Rejected);
    assert_eq!(refusal.failure, Some(LocalFileEffectFailure::Denied));
    assert_eq!(denied_claims.load(Ordering::SeqCst), 0);
    assert_eq!(denied_work.ipc_requests, 0, "registered metadata denial precedes every native command");
    assert_eq!(denied_work.commands.list_requests, 0, "no recursive inventory of the denied subtree");
    assert_eq!(denied_work.commands.range_reads, 0);
    assert_eq!(anchors(&fixture), before_anchors);
    assert_eq!(snapshot(&source_path), before_source);
    assert_eq!(snapshot(&destination_path), before_destination);
    assert!(matches!(fs::symlink_metadata(destination_path.join("denied-moved")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound));
    assert!(journal.canonical_task_by_operation(&denied_identity).unwrap().is_none());
    let denied_row = fixture.connect_file().query_one(
        "SELECT NOT EXISTS(SELECT 1 FROM yichen_local_files.directory_effects WHERE operation_id=$1),NOT EXISTS(SELECT 1 FROM yichen_local_files.staging WHERE operation_id=$1) FROM yichen_local_files.effects WHERE operation_id=$1",
        &[&DENIED_OPERATION]).unwrap();
    assert!(denied_row.get::<_, bool>(0) && denied_row.get::<_, bool>(1));
    write_evidence(&fixture.root, "cross-volume-directory-denial.json", &serde_json::json!({
        "refusal": refusal, "native_ipc_requests": denied_work.ipc_requests,
        "commands": denied_work.commands, "canonical_claims": 0,
        "registered_child_deny": true, "source_and_destination_unchanged": true,
    }));
    drop(denied_lease);
    fixture.phase("dual-registered-child-refusal-complete");

    fixture.authorization.set_member_policy(allow.clone(), "dual.policy.all-allow");
    let remote_source = manager.enter_published_directory(&actor, &source_target.directory_anchor, now()).unwrap();
    let remote_destination = manager.enter_published_directory(&actor, &destination_target.directory_anchor, now()).unwrap();
    for entry in [&remote_source, &remote_destination] {
        assert_eq!(entry.allowed_actions.len(), 2);
        assert!(entry.allowed_actions.contains(&ServerFileAction::List));
        assert!(entry.allowed_actions.contains(&ServerFileAction::MoveRename));
    }
    let allowed_request = request(ALLOWED_OPERATION, &remote_source, &remote_destination, "moved");
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, ALLOWED_OPERATION).unwrap();
    let digest = sha(&serde_json::to_vec(&allowed_request).unwrap());
    journal.check_canonical_intake(&identity, &context.actor, &digest).unwrap();
    let current_authorization = fixture.authorization.store.load_member_authorization(
        &ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap();
    write_evidence(&fixture.root, "cross-volume-directory-preparation-inputs.json", &serde_json::json!({
        "diagnostic_only": true, "original_request": allowed_request,
        "original_context": context, "canonical_identity": identity,
        "request_sha256": digest,
        "file_limits": {"max_object_bytes": file_limits.max_object_bytes,
            "max_chunk_bytes": file_limits.max_chunk_bytes},
        "expected_payload_bytes": payload_bytes,
        "actual_member_revision": current_authorization.revision,
        "actual_member_policy": current_authorization.snapshot,
        "public_endpoints": {"source": remote_source, "destination": remote_destination},
        "registered_targets": {"source": source_target, "protected": protected_target,
            "destination": destination_target},
        "current_entity_anchors": anchors(&fixture),
        "canonical_intakes": canonical_intakes(&fixture),
    }));
    assert_eq!(current_authorization.snapshot, allow,
        "the original prepare must see the exact real A1 all-allow policy, not a cached or wider grant");
    let lease = Arc::new(Mutex::new(CanonicalTransferWorkerLease::try_acquire(
        fixture.connect_file(), &identity).unwrap().unwrap()));
    let claims = AtomicUsize::new(0);
    let captures_before = fixture.authorization.captures.load(Ordering::SeqCst);
    let fences_before = authorization.move_fences.load(Ordering::SeqCst);
    let worker_before = format!("{:?}", manager.native_worker_snapshot());
    let ((prepared, preparation_work), domain_work) = observe_local_file_reads(||
        yichen_file_worker::observe_worker_reads(||
        manager.prepare_cross_volume_move_receipted(&actor, &allowed_request, &context,
            file_limits, now(), |descriptor| {
                assert_eq!(descriptor.identity, identity);
                lease.lock().unwrap().check_original_identity(&identity)
                    .map_err(|_| FileError::EffectUncertain)?;
                claims.fetch_add(1, Ordering::SeqCst);
                journal.claim_canonical_intake(&identity, &context.actor, &digest)
                    .map_err(|error| if error == CoreError::Conflict { FileError::Conflict }
                        else { FileError::IntakeUncertain })
            })));
    let admission = match &prepared {
        Ok(LocalFileMoveAdmission::Prepared(value)) => serde_json::json!({
            "kind": "prepared", "effect": value.effect, "descriptor": value.descriptor,
            "staging_id": value.staging_id,
            "source_is_directory": matches!(&value.source, LocalFileMoveTransferSource::Directory(_)),
            "sink_is_directory": matches!(&value.sink, LocalFileMoveTransferSink::Directory(_)),
        }),
        Ok(LocalFileMoveAdmission::Refused(receipt)) => serde_json::json!({
            "kind": "refused", "receipt": receipt,
        }),
        Err(error) => serde_json::json!({"kind": "error", "error": format!("{error:?}")}),
    };
    println!("dual original preparation: admission={} claims={} native_ipc={} host_commands={:?}",
        admission, claims.load(Ordering::SeqCst), preparation_work.ipc_requests, preparation_work.commands);
    write_evidence(&fixture.root, "cross-volume-directory-preparation-result.json", &serde_json::json!({
        "diagnostic_only": true, "original_operation": ALLOWED_OPERATION,
        "admission": admission, "canonical_claim_calls": claims.load(Ordering::SeqCst),
        "native_ipc_requests": preparation_work.ipc_requests,
        "completed_host_commands": preparation_work.commands,
        "child_os_telemetry_available": false,
        "authorization_captures_before": captures_before,
        "authorization_captures_after": fixture.authorization.captures.load(Ordering::SeqCst),
        "move_fences_before": fences_before,
        "move_fences_after": authorization.move_fences.load(Ordering::SeqCst),
        "a1_callback_reentries": authorization.reentries.load(Ordering::SeqCst),
        "worker_snapshot_before": worker_before,
        "worker_snapshot_after": format!("{:?}", manager.native_worker_snapshot()),
        "domain_queries": {"roots": domain_work.root_catalog_queries,
            "private_reservations": domain_work.private_reservation_queries,
            "entity_quarantines": domain_work.entity_quarantine_queries,
            "shared_source": domain_work.shared_source_queries,
            "directory_facts": domain_work.directory_fact_queries,
            "directory_sources": domain_work.directory_source_queries},
    }));
    let prepared = match prepared {
        Ok(LocalFileMoveAdmission::Prepared(value)) => value,
        Ok(LocalFileMoveAdmission::Refused(receipt)) => panic!(
            "the original all-allow real directory move must reach canonical preparation; refused={receipt:?}, claims={}, native_ipc={}, host_commands={:?}",
            claims.load(Ordering::SeqCst), preparation_work.ipc_requests, preparation_work.commands),
        Err(error) => panic!(
            "the original all-allow real directory move must reach canonical preparation; error={error:?}, claims={}, native_ipc={}, host_commands={:?}",
            claims.load(Ordering::SeqCst), preparation_work.ipc_requests, preparation_work.commands),
    };
    assert_eq!(claims.load(Ordering::SeqCst), 1);
    assert_eq!(prepared.effect.state, LocalFileEffectState::Prepared);
    assert!(prepared.effect.accepted_sequence.is_some());
    assert!(matches!(&prepared.source, LocalFileMoveTransferSource::Directory(_)));
    assert!(matches!(&prepared.sink, LocalFileMoveTransferSink::Directory(_)));
    assert_eq!(prepared.descriptor.identity, identity);
    assert_eq!(prepared.descriptor.direction, TransferDirection::LocalCopy);
    assert_eq!(prepared.descriptor.total_bytes, payload_bytes);
    assert!(preparation_work.commands.list_requests > 0, "the allowed tree uses the real inventory");
    let descriptor = prepared.descriptor.clone();
    let staging_id = prepared.staging_id.clone();
    let bound = manager.capture_cross_volume_move_authorization(&actor, &descriptor, &context).unwrap();
    let guard = OriginalMoveGuard { manager: manager.clone(), actor: actor.clone(), context: context.clone(),
        descriptor: descriptor.clone(), journal: journal.clone(), lease: lease.clone(), authorization: bound };
    let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
    let mut session = PersistedTransferSession::enqueue(journal.clone(), scheduler,
        descriptor.clone(), context.clone(), &digest, None, staging_id.clone(), now() + 120_000,
        now(), CoreLimits::default(), &guard, TaskVisibility::Shared, Some("moved")).unwrap();
    let original_sequence = session.task().accepted_sequence;
    assert!(original_sequence > 0);
    manager.validate_cross_volume_file_move_task(&actor, &context, session.task()).unwrap();
    session.admit(now(), &guard).unwrap();
    let mut source = prepared.source;
    let mut sink = prepared.sink;
    let ((verified_sha, receipt), transfer_work) = yichen_file_worker::observe_worker_reads(|| {
        let mut leased_sink = LeasedSink { inner: &mut sink, lease: lease.clone() };
        while session.transfer_next(now(), Instant::now() + Duration::from_secs(10),
            &AtomicBool::new(false), &guard, &mut source, &mut leased_sink).unwrap() {}
        let verified = session.verify_received(now(), &guard, &source, &mut leased_sink).unwrap();
        let receipt = session.commit(now(), &guard, &source, &mut leased_sink).unwrap();
        (verified, receipt)
    });
    assert_eq!(session.task().progress.state, UnifiedTransferState::Completed);
    assert_eq!(session.task().descriptor, descriptor);
    assert_eq!(session.task().staging_id, staging_id);
    assert_eq!(session.task().accepted_sequence, original_sequence);
    assert_eq!(session.task().request_sha256, digest);
    assert_eq!(session.task().actor, context.actor);
    assert_eq!(session.task().visibility, TaskVisibility::Shared);
    assert!(session.task().purpose.is_none() && session.task().receiver_intent.is_none()
        && session.task().receiver_acceptance.is_none());
    assert_eq!(session.task().progress.verified_bytes, payload_bytes);
    assert_eq!(receipt.identity, identity);
    assert_eq!(receipt.actor, context.actor);
    assert_eq!(receipt.storage_owner, fixture.authorization.owner_person);
    assert_eq!(receipt.receipt_id, ALLOWED_OPERATION);
    assert_eq!(receipt.sha256, verified_sha);
    assert_eq!(receipt.size_bytes, payload_bytes);
    assert_eq!(journal.canonical_task(&identity).unwrap().unwrap().receipt, Some(receipt.clone()));
    let final_task = task_evidence(session.task());
    drop(session);
    drop(source);
    drop(sink);
    drop(guard);
    let (outcome, receipt_only_work) = yichen_file_worker::observe_worker_reads(|| {
        let outcome = manager.lookup_cross_volume_file_move_result(&actor, &descriptor, &context).unwrap();
        assert_eq!(manager.lookup_cross_volume_file_move_receipt(&actor, &descriptor, &context).unwrap(),
            Some(receipt.clone()));
        outcome
    });
    assert_eq!(receipt_only_work.ipc_requests, 0);
    assert_eq!(outcome.effect.state, LocalFileEffectState::Applied);
    assert!(outcome.destination_applied && outcome.source_recycled && outcome.source_restorable);
    assert!(outcome.effect.entry.is_none() && outcome.effect.recycle_id.is_none());
    assert_eq!(manager.lookup_effect(&actor, ALLOWED_OPERATION).unwrap(), Some(outcome.effect.clone()));
    assert!(matches!(fs::symlink_metadata(&source_path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound));
    let moved = destination_path.join("moved");
    assert_eq!(fs::read(moved.join("body.bin")).unwrap(), ROOT_BODY);
    assert_eq!(fs::read(moved.join("protected/secret.bin")).unwrap(), CHILD_BODY);

    let stored = fixture.connect_file().query_one(
        "SELECT actor_binding,manifest_json,manifest_digest,phase FROM yichen_local_files.directory_effects WHERE operation_id=$1",
        &[&ALLOWED_OPERATION]).unwrap();
    let actor_binding: String = stored.get(0);
    let plan: serde_json::Value = stored.get(1);
    assert_eq!(stored.get::<_, String>(3), "applied");
    assert_eq!(plan["kind"], "cross_volume_directory_move");
    assert_eq!(plan["operation_id"], ALLOWED_OPERATION);
    assert_eq!(plan["actor_binding"], actor_binding);
    assert_eq!(plan["descriptor"], serde_json::json!(descriptor));
    assert_eq!(plan["staging_id"], staging_id);
    assert_eq!(plan["request_digest"], digest);
    let owner_binding: String = fixture.connect_file().query_one(
        "SELECT actor_binding FROM yichen_local_files.effects WHERE operation_id='dual.bind.source'", &[]).unwrap().get(0);
    assert_ne!(actor_binding, owner_binding, "local-owner setup is not the original member Move actor");
    let phase_rows = fixture.connect_file().query(
        "SELECT to_jsonb(i),e.state,e.receipt_json,q.sequence,e.actor_binding FROM yichen_local_files.directory_effect_items i LEFT JOIN yichen_local_files.effects e ON e.actor_binding=i.actor_binding AND e.operation_id=i.phase_operation_id LEFT JOIN yichen_local_files.effect_queue q ON q.actor_binding=i.actor_binding AND q.operation_id=i.phase_operation_id WHERE i.actor_binding=$1 AND i.operation_id=$2 ORDER BY i.ordinal",
        &[&actor_binding, &ALLOWED_OPERATION]).unwrap();
    let phases = plan["phases"].as_array().unwrap();
    assert_eq!(phase_rows.len(), phases.len());
    let mut phase_evidence = Vec::new();
    let mut executed_phases = 0usize;
    let mut source_receipt_operation = None;
    for (ordinal, row) in phase_rows.iter().enumerate() {
        let item: serde_json::Value = row.get(0);
        let role = phases[ordinal]["role"].as_str().unwrap();
        assert_eq!(item["ordinal"], ordinal);
        assert_eq!(item["phase_operation_id"], phases[ordinal]["operation"]);
        assert_eq!(item["item_json"]["role"], role);
        assert_eq!(item["actor_binding"], actor_binding);
        if role == "restore" {
            assert_eq!(item["phase"], "planned");
            assert!(item["accepted_sequence"].is_null());
            assert!(row.get::<_, Option<String>>(1).is_none());
        } else {
            executed_phases += 1;
            assert_eq!(item["phase"], "destination_applied");
            assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("applied"));
            assert_eq!(row.get::<_, Option<String>>(4).as_deref(), Some(actor_binding.as_str()));
            let sequence = row.get::<_, Option<i64>>(3).unwrap();
            assert!(sequence > 0);
            assert_eq!(item["accepted_sequence"], sequence);
            let original_receipt: serde_json::Value = row.get::<_, Option<serde_json::Value>>(2).unwrap();
            assert_eq!(original_receipt["operation_id"], phases[ordinal]["operation"]);
            assert_eq!(original_receipt["accepted_sequence"], sequence);
            if role == "source" { source_receipt_operation = Some(phases[ordinal]["operation"].clone()); }
            if role == "post_manifest" {
                assert_eq!(item["evidence_json"]["matched"], true);
                assert_eq!(item["evidence_json"]["source_matched"], true);
                assert_eq!(item["evidence_json"]["destination_matched"], true);
            }
        }
        phase_evidence.push(item);
    }
    let post = phase_evidence.iter().find(|item| item["item_json"]["role"] == "post_manifest").unwrap();
    assert_eq!(post["evidence_json"]["source_receipt_operation"], source_receipt_operation.unwrap());
    let source_phase = phase_evidence.iter().find(|item| item["item_json"]["role"] == "source").unwrap();
    let recycle = source_phase["evidence_json"]["recycle_id"].as_str().unwrap();
    assert_eq!(plan["recycle_id"], recycle);
    let recycled_path = PathBuf::from(OsString::from_wide(&source_root.host_path_utf16))
        .join(OsString::from_wide(&source_root.private_control.as_ref().unwrap().name_utf16)).join(recycle);
    let recycled = snapshot(&recycled_path);
    let original_source: StoredSnapshot = serde_json::from_value(plan["source"]["snapshot"].clone()).unwrap();
    assert_eq!(recycled.identity, original_source.identity);
    assert_eq!(recycled.creation_time, original_source.creation_time);
    assert_eq!(source_phase["evidence_json"]["actual"], serde_json::json!(recycled));
    retained.created("original_source_recycled_whole", &recycled_path, recycled);
    retained.created("applied_destination_directory", &moved, snapshot(&moved));
    assert_eq!(authorization.reentries.load(Ordering::SeqCst), 0);
    assert!(authorization.move_fences.load(Ordering::SeqCst) >= executed_phases - 1,
        "every non-compensation native phase crosses the real current A1 Move fence");
    let current_policy = fixture.authorization.store.load_member_authorization(
        &ServerAuthorizationActor::LocalOwner(fixture.authorization.owner.clone()),
        &fixture.authorization.member, 100).unwrap();
    assert_eq!(current_policy.snapshot, allow, "completion does not copy or owner-wash member policy");
    fixture.phase("dual-original-all-allow-complete");
    drop(lease);
    let (lifecycle, exit_us) = stop(manager);
    write_evidence(&fixture.root, "cross-volume-directory-results.json", &serde_json::json!({
        "test": "member_cross_volume_directory_move_denies_registered_child_and_completes_without_reentry",
        "preflight": preflight.evidence, "worker": {"path": executable, "build": build},
        "original_request": allowed_request, "original_context": context, "descriptor": descriptor,
        "canonical_task": final_task, "transfer_receipt": receipt, "move_outcome": outcome,
        "phases": phase_evidence, "manifest_digest": stored.get::<_, String>(2),
        "canonical_claims": claims.load(Ordering::SeqCst),
        "move_fences": authorization.move_fences.load(Ordering::SeqCst),
        "a1_callback_reentries": authorization.reentries.load(Ordering::SeqCst),
        "preparation_commands": preparation_work.commands, "transfer_commands": transfer_work.commands,
        "receipt_only_ipc": receipt_only_work.ipc_requests,
        "synthetic_payload_bytes": payload_bytes,
        "conservative_payload_upper_bound_bytes": conservative_payload_budget,
        "worker_actual_exit": lifecycle.actual_exit(), "worker_exit_us": exit_us,
        "host_threads": lifecycle.snapshot().map(|state| (state.host_io_threads, state.host_supervisor_threads)),
        "elapsed_ms": started.elapsed().as_millis(), "cleanup_performed": false,
    }));
}
