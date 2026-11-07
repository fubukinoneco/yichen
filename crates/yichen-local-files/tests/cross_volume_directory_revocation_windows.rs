#![cfg(all(windows, feature = "read-diagnostics"))]

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
#[path = "support/cross_volume_directory_member_runtime.rs"]
mod baseline;
#[path = "support/cross_volume_directory_revocation_runtime.rs"]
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
use baseline::*;
use support::*;

const ROOT_BODY: &[u8] = b"synthetic-root-body";
const CHILD_BODY: &[u8] = b"synthetic-protected-body";
const DENIED_OPERATION: &str = "dual.revoke.no-second-operation";
const ALLOWED_OPERATION: &str = "dual.revoke.original";
const PREDECESSOR_OPERATION: &str = "dual.revoke.real-predecessor";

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
    file.write_all(bytes).unwrap(); file.sync_all().unwrap();
}
fn write_evidence(root: &Path, name: &str, value: &serde_json::Value) {
    write_new(&root.join(name), &serde_json::to_vec_pretty(value).unwrap());
}
fn child(manager: &LocalFileManager, actor: &TrustedFileActor, parent: &LocalFileEntryView,
    name: &str) -> LocalFileEntryView {
    let mut cursor = None;
    for _ in 0..64 {
        let page = manager.list(actor, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(),
            cursor, page_size: 64 }, now()).unwrap();
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.display_name == name) { return entry; }
        cursor = page.next_cursor;
        if cursor.is_none() { break; }
    }
    panic!("the exact new synthetic route was absent from the bounded public listing: {name}");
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
fn rule(id: &str, target: &LocalFileDirectoryTarget) -> ServerFileAuthorizationRule {
    ServerFileAuthorizationRule { rule_id: id.into(), root_id: target.root_id.clone(),
        root_security_generation: target.root_security_generation, definition_version: target.definition_version,
        directory_anchor: target.directory_anchor.clone(), include_descendants: true,
        allow: vec![ServerFileAction::List, ServerFileAction::MoveRename], deny: vec![] }
}
fn request(source: &LocalFileEntryView, parent: &LocalFileEntryView) -> LocalFileMutationRequest {
    LocalFileMutationRequest { operation_id: ALLOWED_OPERATION.into(), mutation: LocalFileMutation::MoveRename {
        source_ref: source.entry_ref.clone(), expected_revision: source.revision.clone(),
        parent_ref: parent.entry_ref.clone(), name: "moved".into() } }
}
fn enter_physical_drive(manager: &LocalFileManager, owner: &TrustedFileActor, letter: u8,
    expected: StoredSnapshot, fixture: &fixture::Fixture, retained: &mut RetainedResources)
    -> (RootBinding, LocalFileEntryView) {
    let drive = yichen_file_native::LogicalDrive::new(letter).unwrap();
    let choice = manager.discover_root_views(owner, now()).unwrap().into_iter()
        .find(|choice| choice.label == drive.label()).unwrap();
    manager.enter_discovered_root(owner, &choice.root_id, now()).unwrap();
    let root_id = manager.known_root_views(owner).unwrap().into_iter().find(|root|
        root.label == drive.label() && root.kind == LocalFileRootKind::LocalVolume).unwrap().root_id;
    retained.bound_root(&root_id, &PathBuf::from(drive.label()));
    let configured = manager.configure_private_control(owner, &format!("dual.revoke.private.{}", char::from(letter)), &root_id);
    retained.reservations(fixture);
    let root = configured.expect("only a fresh normal private control; no ACL repair, retry, or alternate path");
    assert_eq!(root.source_kind, RootSourceKind::MappedDrive);
    assert!(!root.network && root.continuity.is_some());
    assert_eq!(root.identity, expected.identity);
    assert_eq!(root.host_path_utf16, drive.label().encode_utf16().collect::<Vec<_>>());
    assert_eq!(root.trusted_source_utf16, root.host_path_utf16);
    let private = root.private_control.as_ref().unwrap();
    let path = PathBuf::from(drive.label()).join(OsString::from_wide(&private.name_utf16));
    let actual = snapshot(&path); assert_eq!(actual.identity, private.identity);
    retained.created(&format!("{}_private_control", char::from(letter)), &path, actual);
    let entered = manager.enter_root(owner, &root_id, now()).unwrap();
    (root, entered)
}
fn stop(manager: Arc<LocalFileManager>) -> (LocalFileNativeLifecycle, u128) {
    let lifecycle = manager.native_lifecycle(); let started = Instant::now(); lifecycle.request_stop();
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    assert!(lifecycle.actual_exit()); drop(manager);
    let deadline = Instant::now() + Duration::from_secs(3);
    while lifecycle.snapshot().is_some_and(|state| state.host_io_threads != 0 || state.host_supervisor_threads != 0) {
        assert!(Instant::now() < deadline, "this fixture's normal worker host tail did not join");
        std::thread::sleep(Duration::from_millis(10));
    }
    (lifecycle, started.elapsed().as_micros())
}

#[test]
#[ignore = "separately supervised new Ready nonce; no business, PG server, worker, or external drive create"]
fn prepare_cross_volume_directory_revocation_owned_ready_fixture() {
    assert!(!cfg!(debug_assertions));
    fixture::Fixture::prepare_directory_move_dual();
}

#[test]
#[ignore = "approved fresh I:/D: synthetic roots and private controls; true A1 EditMember between real 8-byte quanta"]
fn member_directory_move_revocation_between_real_small_chunks() {
    let scenario = Scenario::new("between-small-chunks");
    let archive = scenario.archive();
    let mut transfer = scenario.prepare_transfer();
    let descriptor = transfer.descriptor.clone();
    let original_sequence = transfer.session.task().accepted_sequence;
    let (first, first_work) = yichen_file_worker::observe_worker_reads(|| transfer.next());
    let source_reads = transfer.source.reads.clone();
    let verified_chunks = scenario.verified_chunks();
    write_evidence(&scenario.fixture.root, "directory-revocation-first-quantum.json", &serde_json::json!({
        "version":1,"actual_first_result":format!("{first:?}"),
        "original_task":task_evidence(transfer.session.task()),"source_read_forwarding":source_reads,
        "canonical_verified_chunks":verified_chunks,"host_ipc_requests":first_work.ipc_requests,
        "completed_host_commands":first_work.commands,
        "observation_gap":"ordinary range_reads does not classify ReadMoveFileSource",
        "bounded_quantum_calls":1,"child_os_telemetry_available":false,
    }));
    assert_eq!(first.unwrap(), true);
    assert!(first_work.ipc_requests > 0);
    assert_eq!(transfer.session.task().progress.verified_bytes, 8);
    assert_eq!(transfer.session.task().progress.state, UnifiedTransferState::Transferring);
    assert_eq!(source_reads.len(), 1);
    assert_eq!(source_reads[0]["object"], serde_json::json!(descriptor.source));
    assert_eq!(source_reads[0]["offset"], 0);
    assert_eq!(source_reads[0]["requested_length"], 8);
    assert_eq!(source_reads[0]["returned_length"], 8);
    assert_eq!(source_reads[0]["sha256"], sha(&ROOT_BODY[..8]));
    assert_eq!(verified_chunks, vec![serde_json::json!({"offset":0,"length":8,"sha256":sha(&ROOT_BODY[..8])})]);
    let before = task_evidence(transfer.session.task());
    let original_phases = scenario.phases();
    let revocation = scenario.revoke_move("dual.revoke.between-chunks");
    let (denied, denied_work) = yichen_file_worker::observe_worker_reads(|| transfer.next());
    assert_eq!(denied, Err(CoreError::AuthorizationDenied));
    assert_eq!(denied_work.ipc_requests, 0, "outer current-A1 refusal precedes source/sink/native work");
    assert_eq!(task_evidence(transfer.session.task()), before,
        "outer guard refusal must not manufacture a Revoked canonical checkpoint");
    assert_eq!(transfer.source.reads, source_reads, "no real source range may be entered after the denied outer guard");
    assert_eq!(scenario.verified_chunks(), verified_chunks);
    assert_eq!(scenario.phases(), original_phases);
    let denied_observations = transfer.guard.denied_observations();
    assert!(!denied_observations.is_empty());
    assert!(denied_observations.iter().all(|observation| observation["ipc_requests"] == 0));
    let lease = transfer.lease.clone();
    // The synchronous byte runner has returned; discard every runner/source/sink
    // before original-lease settlement. No native commit or transfer replay follows.
    drop(transfer);
    let (settled, settlement_work) = yichen_file_worker::observe_worker_reads(||
        scenario.manager.settle_cross_volume_file_move_after_runner_stopped(&scenario.actor,
            &descriptor, &scenario.context, &mut lease.lock().unwrap(), Some(FileError::Denied)).unwrap());
    assert_eq!(settlement_work.ipc_requests, 0);
    assert_eq!(settled.effect.state, LocalFileEffectState::Rejected);
    assert_eq!(settled.effect.failure, Some(LocalFileEffectFailure::Denied));
    let old = scenario.journal.canonical_task_by_operation(&descriptor.identity).unwrap().unwrap();
    assert_eq!(old.progress.state, UnifiedTransferState::Transferring);
    let (failed, failure_work) = yichen_file_worker::observe_worker_reads(||
        scenario.journal.settle_owner_local_copy_known_failure(&scenario.context, &descriptor.identity,
            old.revision, now(), &mut lease.lock().unwrap(), |original|
                scenario.manager.validate_cross_volume_file_move_known_failure(&scenario.actor,
                    &scenario.context, original).map_err(core_file_error)).unwrap());
    assert_eq!(failure_work.ipc_requests, 0);
    assert_eq!(failed.progress.state, UnifiedTransferState::Failed);
    assert_eq!(failed.progress.verified_bytes, 8);
    assert_eq!(failed.accepted_sequence, original_sequence);
    assert!(failed.receipt.is_none());
    scenario.assert_no_publication(&settled);
    write_evidence(&scenario.fixture.root, "directory-revocation-between-chunks.json", &serde_json::json!({
        "version": 1, "scenario": scenario.name, "descriptor": descriptor, "request": scenario.request,
        "context": scenario.context, "revocation": revocation, "first_chunk_bytes": 8,
        "first_chunk_ipc": first_work.ipc_requests, "first_chunk_commands": first_work.commands,
        "first_actual_source_read":source_reads,"original_verified_chunks":verified_chunks,
        "denied": "AuthorizationDenied", "denied_window_ipc": denied_work.ipc_requests,
        "original_before_denial": before, "denied_observations": denied_observations,
        "original_after_known_failure": task_evidence(&failed), "domain_result": settled,
        "settlement_ipc": settlement_work.ipc_requests, "known_failure_ipc": failure_work.ipc_requests,
        "no_canonical_revoked_fabrication": true, "child_os_telemetry_available": false,
    }));
    drop(lease); drop(archive); scenario.finish();
}

#[test]
#[ignore = "fresh independent Ready/I:/D: roots; owner public registration inside the actual canonical claim callback"]
fn member_directory_move_registered_set_changes_in_public_pre_reserve_claim() {
    let scenario = Scenario::new("registered-set-pre-reserve");
    let archive = scenario.archive();
    let lease = scenario.acquire_lease();
    let anchors_before = scenario.anchors();
    let fences_before = scenario.authority.current.move_fences.load(Ordering::SeqCst);
    let mut registered = None;
    let mut claims = 0;
    let (result, work) = yichen_file_worker::observe_worker_reads(||
        scenario.manager.prepare_cross_volume_move_receipted(&scenario.actor, &scenario.request,
            &scenario.context, scenario.limits, now(), |descriptor| {
                scenario.claim(descriptor, &lease)?; claims += 1;
                let target = bind(&scenario.manager, &scenario.owner, &scenario.unregistered_child,
                    "dual.revoke.register-inside-claim");
                registered = Some(target);
                Ok(())
            }));
    let admission = match &result {
        Ok(LocalFileMoveAdmission::Refused(receipt)) => serde_json::json!({"kind":"refused","receipt":receipt}),
        Ok(LocalFileMoveAdmission::Prepared(value)) => serde_json::json!({"kind":"unexpected_prepared","effect":value.effect}),
        Err(error) => serde_json::json!({"kind":"error","error":format!("{error:?}")}),
    };
    write_evidence(&scenario.fixture.root, "directory-revocation-registered-set-admission.json", &serde_json::json!({
        "version":1,"request":scenario.request,"context":scenario.context,"admission":admission,
        "real_claim_calls":claims,"registered_target":registered,"anchors_before":anchors_before,
        "anchors_after":scenario.anchors(),"phases":scenario.phases(),"original_rows":scenario.original_rows(),
        "total_preparation_ipc_includes_manifest_and_registration":work.ipc_requests,
        "completed_host_commands":work.commands,"child_os_telemetry_available":false,
    }));
    assert_eq!(claims, 1);
    let LocalFileMoveAdmission::Refused(refused) = result.unwrap() else {
        panic!("the actual registered-set change must reject the original captured scope before native phase0");
    };
    assert_eq!(refused.state, LocalFileEffectState::Rejected);
    assert_eq!(refused.failure, Some(LocalFileEffectFailure::Conflict));
    assert!(refused.accepted_sequence.is_some());
    let original = scenario.original_rows();
    assert_eq!(original["effect"]["state"], "rejected");
    assert_eq!(original["queue"]["state"], "finished");
    assert_eq!(original["queue"]["sequence"], refused.accepted_sequence.unwrap());
    let registered = registered.unwrap();
    let original_binding = scenario.manager.lookup_directory_binding(&scenario.owner,
        "dual.revoke.register-inside-claim").unwrap().unwrap();
    assert_eq!(original_binding.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    assert_eq!(original_binding.target.as_ref(), Some(&registered));
    assert!(scenario.anchors().len() > anchors_before.len());
    assert_eq!(scenario.authority.current.move_fences.load(Ordering::SeqCst), fences_before,
        "new catalog/registered-set facts reject before the original native effect fence");
    let phases = scenario.phases();
    assert!(!phases.is_empty());
    for phase in &phases {
        assert!(phase["evidence_json"].is_null(), "no native stage or child phase evidence: {phase}");
        assert_eq!(phase["phase"], "planned");
        assert!(phase["accepted_sequence"].is_null());
    }
    assert!(scenario.journal.canonical_task_by_operation(&scenario.identity).unwrap().is_none(),
        "retained original canonical claim is not permission to manufacture a task");
    let intakes = scenario.intakes();
    assert_eq!(intakes.len(), 1);
    assert_eq!(intakes[0]["request_sha256"], scenario.digest);
    assert_eq!(intakes[0]["transfer_id"], scenario.identity.transfer_id);
    let settled = scenario.manager.lookup_cross_volume_file_move_result(&scenario.actor,
        &scenario.descriptor_from_rows(), &scenario.context).unwrap();
    scenario.assert_no_publication(&settled);
    drop(lease); drop(archive); scenario.finish();
}

#[test]
#[ignore = "fresh independent Ready/I:/D: roots; real accepted FIFO predecessor before real A1 fence, then owner EditMember"]
fn member_directory_move_revoked_while_real_phase_waits_for_fifo_predecessor() {
    let scenario = Scenario::new("fifo-predecessor-revocation");
    let archive = scenario.archive();
    let mut transfer = scenario.prepare_transfer();
    while transfer.next().unwrap() {}
    let verified = transfer.verify();
    let source_reads_before_commit = transfer.source.reads.clone();
    assert_eq!(source_reads_before_commit.len(), scenario.payload_bytes.div_ceil(8) as usize);
    assert_eq!(transfer.session.task().progress.state, UnifiedTransferState::Verifying);
    assert_eq!(transfer.session.task().progress.verified_bytes, scenario.payload_bytes);
    let original_before_commit = task_evidence(transfer.session.task());
    let entered = scenario.authority.block.arm();
    let release = ReleaseOnDrop(scenario.authority.block.clone());
    let predecessor_manager = scenario.manager.clone();
    let predecessor_actor = scenario.actor.clone();
    let predecessor = LocalFileMutationRequest { operation_id: PREDECESSOR_OPERATION.into(),
        mutation: LocalFileMutation::MoveRename { source_ref: scenario.predecessor_entry.entry_ref.clone(),
            expected_revision: scenario.predecessor_entry.revision.clone(),
            parent_ref: scenario.destination.entry_ref.clone(), name: "predecessor-finished.bin".into() } };
    let predecessor_thread = OwnedThread::new(std::thread::spawn(move ||
        predecessor_manager.mutate_authenticated_member_receipted(&predecessor_actor, &predecessor, now())),
        scenario.authority.block.clone());
    entered.recv_timeout(Duration::from_secs(5)).expect("accepted real FIFO predecessor is paused before A1 entry");
    let predecessor_row = scenario.operation_row(PREDECESSOR_OPERATION);
    assert_eq!(predecessor_row["queue"]["state"], "running");
    assert_eq!(predecessor_row["effect"]["state"], "prepared");
    let predecessor_sequence = predecessor_row["queue"]["sequence"].as_u64().unwrap();
    let commit_thread = OwnedThread::new(std::thread::spawn(move || {
        let (result, work) = yichen_file_worker::observe_worker_reads(|| transfer.commit());
        (transfer, result, work)
    }), scenario.authority.block.clone());
    // The decision comes from the durable original queue, not a sleep or a
    // replacement fence. Bounded polls merely wait for that real observation.
    let queued = scenario.wait_for_real_queued_phase(predecessor_sequence);
    let fences_before = scenario.authority.current.move_fences.load(Ordering::SeqCst);
    let revocation = scenario.revoke_move("dual.revoke.real-fifo");
    scenario.authority.block.release(); drop(release);
    let predecessor_result = predecessor_thread.join().unwrap().unwrap();
    assert_eq!(predecessor_result.state, LocalFileEffectState::Rejected);
    assert_eq!(predecessor_result.failure, Some(LocalFileEffectFailure::Conflict),
        "the real predecessor's captured revision loses to EditMember's actual revision CAS");
    assert_eq!(predecessor_result.accepted_sequence, Some(predecessor_sequence));
    let predecessor_finished = scenario.operation_row(PREDECESSOR_OPERATION);
    assert_eq!(predecessor_finished["queue"]["state"], "finished");
    assert_eq!(predecessor_finished["queue"]["sequence"], predecessor_sequence);
    assert!(predecessor_finished["effect"]["evidence_json"].is_null());
    let (transfer, denied, commit_work) = commit_thread.join().unwrap();
    assert_eq!(denied, Err(CoreError::AuthorizationDenied));
    assert_eq!(transfer.source.reads, source_reads_before_commit,
        "commit qualification and the denied queued phase must not replay source byte quanta");
    assert_eq!(scenario.authority.current.move_fences.load(Ordering::SeqCst), fences_before);
    let denied_observations = transfer.guard.denied_observations();
    assert!(!denied_observations.is_empty());
    assert!(denied_observations.iter().all(|observation| observation["ipc_requests"] == 0));
    let final_task = transfer.session.task().clone();
    assert_eq!(final_task.progress.state, UnifiedTransferState::Revoked,
        "this refusal is inside the actual sink commit, after persisted Committing");
    assert_eq!(final_task.progress.verified_bytes, scenario.payload_bytes);
    assert_eq!(final_task.progress.verified_sha256.as_deref(), Some(verified.as_str()));
    assert_eq!(final_task.accepted_sequence, original_before_commit["accepted_sequence"].as_u64().unwrap());
    assert!(final_task.receipt.is_none());
    let queued_operation = queued["effect"]["operation_id"].as_str().unwrap();
    let finished = scenario.operation_row(queued_operation);
    assert_eq!(finished["queue"]["state"], "finished");
    assert_eq!(finished["queue"]["sequence"], queued["queue"]["sequence"]);
    assert_eq!(finished["effect"]["state"], "rejected");
    assert!(finished["effect"]["evidence_json"].is_null());
    let settled = scenario.manager.lookup_cross_volume_file_move_result(&scenario.actor,
        &transfer.descriptor, &scenario.context).unwrap();
    assert_eq!(settled.effect.state, LocalFileEffectState::Rejected);
    assert_eq!(settled.effect.failure, Some(LocalFileEffectFailure::Denied));
    scenario.assert_no_publication(&settled);
    write_evidence(&scenario.fixture.root, "directory-revocation-fifo.json", &serde_json::json!({
        "version":1,"request":scenario.request,"context":scenario.context,"revocation":revocation,
        "original_before_commit":original_before_commit,"predecessor_before_release":predecessor_row,
        "real_queued_move_phase":queued,"predecessor_receipt":predecessor_result,
        "predecessor_after_release":predecessor_finished,
        "original_move_phase_after_release":finished,"denied_observations":denied_observations,
        "source_ranges_before_commit":source_reads_before_commit,
        "original_task_after_commit":task_evidence(&final_task),"domain_result":settled,
        "outer_commit_ipc_excludes_nested_guard_windows":commit_work.ipc_requests,
        "outer_commit_commands":commit_work.commands,"a1_shared_lease_held_by_barrier":false,
        "child_os_telemetry_available":false,
    }));
    drop(transfer); drop(archive); scenario.finish();
}
