#![cfg(all(windows, feature = "worker-proof", feature = "read-diagnostics"))]

#[path = "support/worker_a1_authorization.rs"]
mod authorization;
#[path = "support/worker_fixture.rs"]
mod fixture;
#[path = "support/worker_performance.rs"]
mod performance;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use yichen_contracts::*;
use yichen_file_native::ConnectedRoot;
use yichen_local_files::*;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_transfer::{
    PostgresTransferStore, TaskVisibility,
    core::{
        AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, TransferSink,
        TransferSource,
    },
};

fn unique() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).unwrap();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn local_actor(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::LocalOwner {
        owner_id: a.owner_person.clone(),
        personal_workspace_id: "personal-fixture".into(),
        device_id: a.device.clone(),
    }
}
fn member(a: &authorization::RealAuthorization) -> TrustedFileActor {
    TrustedFileActor::ServerMember {
        workspace_id: a.workspace.clone(),
        session_id: "4".repeat(32),
        member_id: a.member.clone(),
        device_id: a.device.clone(),
        connection_epoch: 1,
    }
}
fn until(timeout: Duration, predicate: impl Fn() -> bool) {
    let start = Instant::now();
    while !predicate() {
        assert!(start.elapsed() < timeout, "bounded worker condition");
        thread::sleep(Duration::from_millis(20));
    }
}
fn worker_config() -> FileWorkerConfig {
    let path = std::env::var_os("YICHEN_FILE_WORKER_EXE")
        .map(PathBuf::from)
        .expect("exact prebuilt feature-gated worker executable");
    assert!(path.is_absolute() && path.is_file());
    let mut config = FileWorkerConfig::new(path);
    config.read_timeout = Duration::from_secs(2);
    config
}
fn mutate(operation: &str, parent: &str, name: &str) -> LocalFileMutationRequest {
    LocalFileMutationRequest {
        operation_id: operation.into(),
        mutation: LocalFileMutation::CreateFile {
            parent_ref: parent.into(),
            name: name.into(),
        },
    }
}
struct Guard {
    context: AuthenticatedTransferContext,
    descriptor: UnifiedTransferDescriptor,
}
impl AuthorizationGuard for Guard {
    fn authorize(
        &self,
        c: &AuthenticatedTransferContext,
        d: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if c == &self.context && d == &self.descriptor {
            Ok(())
        } else {
            Err(CoreError::AuthorizationDenied)
        }
    }
}

#[test]
#[ignore = "isolated real A1/PG + strict native-worker domain; only owned .validation fixtures"]
fn worker_domain_real_a1_fifo_receipts_held_bytes_and_comparable_pages() {
    let fixture = fixture::Fixture::new();
    let authorization = fixture.authorization.clone();
    let store = fixture.store();
    let owner = local_actor(&authorization);
    let actor = member(&authorization);
    let manager = Arc::new(
        LocalFileManager::new(store.clone(), authorization.clone(), fixture.binding()).unwrap(),
    );
    *authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let root = manager
        .configure_root(
            &owner,
            "configure",
            "root",
            &fixture.connected(),
            false,
            None,
            false,
        )
        .unwrap();
    let private = manager
        .configure_private_control(&owner, "private", "root")
        .unwrap();
    let root = manager
        .configure_root(
            &owner,
            "publish",
            "root",
            &fixture.connected(),
            true,
            Some(private.security_generation),
            false,
        )
        .unwrap();
    authorization.permit_root(&root);
    let baseline = performance::samples(
        &manager,
        &authorization,
        &actor,
        "inprocess",
        &fixture.files,
    );
    drop(manager);
    let start = Instant::now();
    let manager = Arc::new(
        LocalFileManager::new_with_worker(
            store.clone(),
            authorization.clone(),
            fixture.binding(),
            worker_config(),
        )
        .unwrap(),
    );
    let launch_us = start.elapsed().as_micros();
    *authorization.manager.lock().unwrap() = Arc::downgrade(&manager);
    let worker = manager.proof_native_worker().unwrap();
    let monitor = worker.lifecycle_monitor();
    let projected =
        performance::samples(&manager, &authorization, &actor, "worker", &fixture.files);
    assert_eq!(baseline["objects"], projected["objects"]);
    assert_eq!(baseline["scenes"].as_array().unwrap().len(), 3);
    performance::assert_equivalent_counts(&baseline, &projected);
    fs::write(fixture.root.join("performance-comparison.json"),serde_json::to_vec_pretty(&serde_json::json!({"baseline":baseline,"worker":projected})).unwrap()).unwrap();

    let root_view = manager.enter_root(&actor, "root", 30_000_000).unwrap();
    let request = LocalFileListRequest {
        directory_ref: root_view.entry_ref.clone(),
        cursor: None,
        page_size: 128,
    };
    authorization
        .revoke_after_capture
        .store(true, Ordering::SeqCst);
    let (revoked, counts) = observe_local_file_reads(|| manager.list(&actor, &request, 30_000_001));
    assert_eq!(revoked, Err(FileError::Conflict),"real A1 policy revision changed; original terminal snapshot contract returns Conflict");
    assert_eq!(counts.entry_expiry_sweeps, 0);
    assert_eq!(counts.entry_leases_issued, 0);
    authorization.set_member_policy(
        authorization.grant.lock().unwrap().clone(),
        "restore-permission",
    );
    let view = manager.open_read_view().unwrap();
    let page = manager
        .list_in_view(&actor, &request, 30_000_002, &view)
        .unwrap();
    let entry = page
        .entries
        .iter()
        .find(|e| e.display_name == "body.bin")
        .unwrap();
    let mut source = manager
        .transfer_source(
            &actor,
            &entry.entry_ref,
            &entry.revision,
            FileTransferLimits::default(),
            30_000_003,
        )
        .unwrap();
    let source_object = source.describe().unwrap().object;
    let owner_root = manager.enter_root(&owner, "root", 30_000_004).unwrap();
    let mut sink = manager
        .prepare_download_receiver(
            &owner,
            &owner_root.entry_ref,
            "download-copy.bin",
            None,
            "download-copy",
            4 * 1_048_576,
            FileTransferLimits::default(),
            30_000_005,
        )
        .unwrap();
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: authorization.workspace.clone(),
            transfer_id: "held-native-task".into(),
            idempotency_key: "download-copy".into(),
        },
        direction: TransferDirection::Download,
        source: source_object.clone(),
        sink: sink.sink_object().clone(),
        total_bytes: 4 * 1_048_576,
        chunk_bytes: 1_048_576,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha(&fs::read(fixture.files.join("body.bin")).unwrap())),
    };
    let context = AuthenticatedTransferContext {
        source_id: authorization.workspace.clone(),
        actor: TransferActor::ServerMember {
            member_id: authorization.member.clone(),
            device_id: authorization.device.clone(),
        },
        session_binding: "4".repeat(32),
        connection_epoch: 1,
    };
    let guard = Arc::new(Guard {
        context: context.clone(),
        descriptor: descriptor.clone(),
    });
    sink.bind_download_descriptor(&descriptor, &context, guard.clone())
        .unwrap();
    let stage = sink.staging_id().to_owned();
    let journal = PostgresTransferStore::new(fixture.connect_file());
    let receiver = TransferReceiverIntent {
        preparation_id: "owned-preparation".into(),
        device_id: authorization.device.clone(),
        storage_owner: authorization.owner_person.clone(),
        destination: descriptor.sink.clone(),
    };
    let checkpoint = TransferResumeState {
        descriptor: descriptor.clone(),
        actor: context.actor.clone(),
        staging_id: stage.clone(),
        state: UnifiedTransferState::Queued,
        verified_chunks: vec![],
        verified_sha256: None,
        expires_at_unix_ms: 60_000_000,
    };
    let mut task = journal
        .create_canonical_task(
            &checkpoint,
            &context,
            &sha(b"owned intent"),
            Some(&receiver),
            TaskVisibility::Shared,
            None,
            10,
        )
        .unwrap();
    let (_, ticket) = journal
        .create_task_ticket(&descriptor.identity, &context, 60_000_000, 11)
        .unwrap();
    let mut progress = task.progress.clone();
    progress.state = UnifiedTransferState::Admitted;
    task = journal
        .save_canonical_task(
            &descriptor.identity,
            &progress,
            task.revision,
            0,
            None,
            None,
            12,
        )
        .unwrap();
    progress.state = UnifiedTransferState::Transferring;
    task = journal
        .save_canonical_task(
            &descriptor.identity,
            &progress,
            task.revision,
            descriptor.total_bytes,
            None,
            None,
            13,
        )
        .unwrap();
    view.close();
    assert_eq!(
        manager.list_in_view(&actor, &request, 30_000_006, &view),
        Err(FileError::Unavailable)
    );
    let reopened = manager.open_read_view().unwrap();
    assert!(
        manager
            .list_in_view(&actor, &request, 30_000_007, &reopened)
            .is_ok()
    );
    let start = Instant::now();
    let mut stream = Sha256::new();
    for index in 0..4u64 {
        let offset = index * 1_048_576;
        let bytes = source
            .read_chunk(&source_object, offset, 1_048_576)
            .unwrap();
        stream.update(&bytes);
        sink.write_chunk(&descriptor, &stage, offset, &bytes)
            .unwrap();
        assert_eq!(
            sink.read_chunk(&descriptor, &stage, offset, 1_048_576)
                .unwrap(),
            bytes
        );
    }
    let held_read_write_us = start.elapsed().as_micros();
    let digest = format!("{:x}", stream.finalize());
    assert_eq!(descriptor.expected_sha256.as_deref(), Some(digest.as_str()));
    let claims = TransferReceivedStreamClaims {
        protocol_version: 1,
        descriptor: descriptor.clone(),
        context: context.clone(),
        ticket_id: ticket.ticket_id,
        receiver,
        sha256: digest.clone(),
    };
    let before: i64 = fixture
        .connect_file()
        .query_one("SELECT count(*) FROM yichen_local_files.effects", &[])
        .unwrap()
        .get(0);
    let accepted = source
        .with_download_acceptance(&context, &descriptor, Some(&"6".repeat(64)), || {
            journal
                .accept_receiver_commit(&claims, &context, task.revision, 14)
                .map_err(|_| FileError::EffectUncertain)
        })
        .unwrap();
    assert_eq!(accepted.progress.state, UnifiedTransferState::Committing);
    let after: i64 = fixture
        .connect_file()
        .query_one("SELECT count(*) FROM yichen_local_files.effects", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        before, after,
        "source acceptance retains original A1/domain fence and one canonical CAS; not a second file operation"
    );
    assert_eq!(
        source.with_download_acceptance(&context, &descriptor, Some(&"7".repeat(64)), || Ok(())),
        Err(FileError::Denied)
    );
    authorization.source_live.store(false, Ordering::Release);
    assert_eq!(
        source.read_chunk(&source_object, 0, 4),
        Err(CoreError::AuthorizationDenied)
    );
    assert_eq!(
        source.with_download_acceptance(&context, &descriptor, Some(&"6".repeat(64)), || Ok(())),
        Err(FileError::Denied)
    );
    authorization.source_live.store(true, Ordering::Release);
    let receipt = sink
        .commit(
            CommitRequest {
                descriptor: &descriptor,
                staging_id: &stage,
                sha256: &digest,
            },
            &context,
            guard.as_ref(),
        )
        .unwrap();
    assert_eq!(receipt.storage_owner, authorization.owner_person);
    assert_eq!(
        sha(&fs::read(fixture.files.join("download-copy.bin")).unwrap()),
        digest
    );
    assert_eq!(
        sink.lookup_receipt(&descriptor, &context).unwrap(),
        Some(receipt)
    );

    let parent = manager.enter_root(&actor, "root", 30_000_008).unwrap();
    let applied = mutate("applied-reply-lost", &parent.entry_ref, "applied.bin");
    let applied_receipt = manager.mutate(&actor, &applied, 30_000_009).unwrap();
    let applied_sequence = applied_receipt.accepted_sequence.unwrap();
    drop(applied_receipt);
    let historical = manager
        .lookup_effect(&actor, &applied.operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(historical.state, LocalFileEffectState::Applied);
    assert_eq!(historical.accepted_sequence, Some(applied_sequence));
    assert!(fixture.files.join("applied.bin").is_file());
    worker
        .proof_arm_create_exit(&fixture.connected(), "unknown.bin", 900)
        .unwrap();
    let unknown = mutate(
        "native-applied-reply-lost",
        &parent.entry_ref,
        "unknown.bin",
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let executing = manager.clone();
    let executing_actor = actor.clone();
    let executing_request = unknown.clone();
    let started = Instant::now();
    let join = thread::spawn(move || {
        tx.send(executing.mutate(&executing_actor, &executing_request, 30_000_010))
            .unwrap();
    });
    until(Duration::from_secs(2), || {
        fixture.files.join("unknown.bin").is_file()
    });
    let mut a1_probe = fixture.connect_a1();
    a1_probe.batch_execute("SET lock_timeout='150ms'").unwrap();
    let blocked=a1_probe.query_one("SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR UPDATE",&[&authorization.workspace]).unwrap_err();
    assert_eq!(
        blocked.code(),
        Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE)
    );
    assert!(
        rx.try_recv().is_err(),
        "native effect completed but original actual A1 fence/FIFO still held before child exit"
    );
    assert!(worker.snapshot().process.operating_system_pid.is_some());
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        Err(FileError::EffectUncertain)
    );
    join.join().unwrap();
    let unknown_elapsed_us = started.elapsed().as_micros();
    assert!(started.elapsed() >= Duration::from_millis(850));
    a1_probe.query_one("SELECT workspace_id FROM yichen_server.authorization_state WHERE workspace_id=$1 FOR UPDATE",&[&authorization.workspace]).unwrap();
    worker.wait_running(Duration::from_secs(5)).unwrap();
    let unresolved = manager
        .lookup_effect(&actor, &unknown.operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(unresolved.state, LocalFileEffectState::ReconcileRequired);
    assert_eq!(
        manager.mutate(&actor, &unknown, 30_000_011),
        Err(FileError::EffectUncertain)
    );
    let rejected = mutate("conflict-after-unknown", &parent.entry_ref, "unknown.bin");
    assert_eq!(
        manager.mutate(&actor, &rejected, 30_000_012),
        Err(FileError::Conflict)
    );
    let continued = manager
        .mutate(
            &actor,
            &mutate(
                "continue-after-conflict",
                &parent.entry_ref,
                "continued.bin",
            ),
            30_000_013,
        )
        .unwrap();
    assert!(continued.accepted_sequence.unwrap() > unresolved.accepted_sequence.unwrap());
    assert!(fixture.files.join("continued.bin").is_file());
    assert!(
        source.read_chunk(&source_object, 0, 4).is_err(),
        "stale held native cap never retargets across child generation"
    );
    assert_eq!(
        manager
            .lookup_effect(&actor, &applied.operation_id)
            .unwrap()
            .unwrap()
            .state,
        LocalFileEffectState::Applied
    );

    let private_binding = private.private_control.unwrap();
    use std::os::windows::ffi::OsStringExt;
    fs::rename(
        fixture
            .files
            .join(std::ffi::OsString::from_wide(&private_binding.name_utf16)),
        fixture.files.join("renamed-private-entity"),
    )
    .unwrap();
    let hidden = manager
        .list(
            &owner,
            &LocalFileListRequest {
                directory_ref: owner_root.entry_ref,
                cursor: None,
                page_size: 128,
            },
            30_000_014,
        )
        .unwrap();
    assert!(
        !hidden
            .entries
            .iter()
            .any(|e| e.display_name == "renamed-private-entity")
    );
    drop(source);
    drop(sink);
    drop(manager);
    drop(worker);
    until(Duration::from_secs(3), || monitor.threads_finished());
    assert_eq!(monitor.snapshot().host_io_threads, 0);
    fs::write(fixture.root.join("domain-results.json"),serde_json::to_vec_pretty(&serde_json::json!({"schema":"f3.worker-domain-real-a1.v1",
        "worker_manager_launch_us":launch_us,"native_scene_objects":595,"baseline":baseline,"worker":projected,
        "terminal_real_a1_revoke_issued_refs":0,"a1_transaction_retained_until_actual_exit":true,
        "native_effect_reply_lost_us":unknown_elapsed_us,"unknown_state":"reconcile_required","no_mutation_replay":true,
        "fifo_explicit_conflict_then_continue":true,"renamed_private_entity_hidden":true,
        "held_native_read_write_readback_bytes":4*1_048_576,"held_native_read_write_readback_us":held_read_write_us,
        "one_real_canonical_acceptance_cas":true,"remaining_host_io_threads":0,
        "limits":"real server A1 PostgreSQL port + production LocalFileManager/native executor + real canonical journal CAS; test composition source lease; no real Desktop AppHandle/DPPAPI/device signature/H2 network/renderer/SMB/release gate"})).unwrap()).unwrap();
    drop(store);
}
