//! Isolated ledger evidence only. Real native/H2/domain composition is tested
//! by the desktop owner; these synthetic receipts do not claim OS publication.
use std::fs;
use std::path::PathBuf;

use yichen_contracts::{
    AuthenticatedTransferContext, RemoteDownloadRequest, TransferActor, TransferChecksumAlgorithm,
    TransferCommitReceipt, TransferCommitStatus, TransferDirection, TransferObjectRef,
    TransferReceivedStreamClaims, TransferReceiverIntent, TransferResumeState,
    UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    VerifiedTransferChunk,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_transfer::core::CoreError;
use yichen_transfer::integrity::sha256;
use yichen_transfer::{
    CanonicalTransferWorkerLease, PostgresTransferStore, RemoteDownloadCheckpoint, RemoteSourceFingerprint, TaskVisibility,
    DISCONNECTION_RETENTION_MS, CanonicalTransferTerminalReason, transfer_migration_set,
};

mod userdata_finalization {
    include!("canonical_postgres/userdata_finalization.rs");
}

mod personal_appearance {
    include!("canonical_postgres/personal_appearance.rs");
}

#[test]
#[ignore = "requires isolated PostgreSQL runtime"]
fn canonical_worker_lease_excludes_another_connection_and_releases_original_slot() {
    let fixture = Fixture::new();
    let identity = UnifiedTransferIdentity { protocol_version: 1, source_id: "worker-source".into(),
        transfer_id: "original-worker-task".into(), idempotency_key: "original-worker-operation".into() };
    let mut first = CanonicalTransferWorkerLease::try_acquire(fixture.connect(), &identity).unwrap().unwrap();
    first.check_connection().unwrap();
    assert!(CanonicalTransferWorkerLease::try_acquire(fixture.connect(), &identity).unwrap().is_none());
    let mut other = identity.clone();
    other.transfer_id = "independent-task".into();
    assert!(CanonicalTransferWorkerLease::try_acquire(fixture.connect(), &other).unwrap().is_some());
    drop(first);
    let mut recovered = CanonicalTransferWorkerLease::try_acquire(fixture.connect(), &identity).unwrap().unwrap();
    recovered.check_connection().unwrap();
    let mut diagnostic = fixture.connect();
    let pid: i32 = diagnostic.query_one("SELECT pid FROM pg_locks WHERE locktype='advisory' AND granted AND database=(SELECT oid FROM pg_database WHERE datname=current_database())", &[]).unwrap().get(0);
    let stopped: bool = diagnostic.query_one("SELECT pg_terminate_backend($1)", &[&pid]).unwrap().get(0);
    assert!(stopped);
    assert_eq!(recovered.check_connection(), Err(CoreError::EffectUncertain));
    assert!(CanonicalTransferWorkerLease::try_acquire(fixture.connect(), &identity).unwrap().is_some());
    assert_eq!(recovered.check_connection(), Err(CoreError::EffectUncertain), "old worker cannot replace its lost lease connection");
}

struct Fixture {
    manager: PostgresProcessManager,
    target: DatabaseTarget,
}
impl Fixture {
    fn new() -> Self {
        let runtime =
            PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("isolated runtime"))
                .canonicalize()
                .unwrap();
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let base = workspace.join(".validation/transfer-host-20261006");
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let root = base.join(format!("canonical-{suffix}"));
        fs::create_dir(&root).unwrap();
        assert!(root.canonicalize().unwrap().starts_with(&base));
        let cluster = root.join("cluster");
        let credential = BootstrapCredential::from_secret("t".repeat(64)).unwrap();
        PostgresClusterInitializer::new(&runtime, &cluster)
            .unwrap()
            .initialize(&credential)
            .unwrap();
        let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
        manager.start().unwrap();
        let key = WorkspaceDatabaseKey::new("e".repeat(32)).unwrap();
        let target = DatabaseTarget::workspace(&key);
        let catalog = manager.database_catalog().unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        catalog
            .apply_migrations(&target, &transfer_migration_set().unwrap())
            .unwrap();
        eprintln!("retained isolated transfer fixture: {}", root.display());
        Self { manager, target }
    }
    fn connect(&self) -> postgres::Client {
        self.manager
            .database_catalog()
            .unwrap()
            .connect(&self.target)
            .unwrap()
    }
    fn finish(&mut self) {
        self.manager.stop(StopReason::ApplicationShutdown).expect("explicit owned PostgreSQL shutdown");
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if self.manager.stop(StopReason::ApplicationShutdown).is_err() {
            eprintln!("isolated transfer cluster cleanup failed");
        }
    }
}

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime"]
fn immutable_intake_survives_unknown_ack_and_preserves_original_terminal_task() {
    let mut fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let second = PostgresTransferStore::new(fixture.connect());
    let (mut checkpoint, context, receiver) = binding("original-preparation", 2);
    checkpoint.expires_at_unix_ms = 24 * 60 * 60 * 1_000;
    let identity = &checkpoint.descriptor.identity;
    let digest = sha256(b"exact original resource and destination");
    // The claim commit happened, but the caller never received its ACK. No
    // canonical queue/progress row or domain stage is implied by this fact.
    let lost_ack = store.claim_canonical_intake(identity, &context.actor, &digest)
        .and_then(|_| Err::<(), _>(CoreError::EffectUncertain));
    assert_eq!(lost_ack, Err(CoreError::EffectUncertain));
    assert!(store.canonical_task_by_operation(identity).unwrap().is_none());
    second.check_canonical_intake(identity, &context.actor, &digest).unwrap();
    second.claim_canonical_intake(identity, &context.actor, &digest).unwrap();
    let other_actor = TransferActor::ServerMember { member_id: "other-member".into(), device_id: "other-device".into() };
    assert_eq!(second.claim_canonical_intake(identity, &other_actor, &digest), Err(CoreError::Conflict));
    assert_eq!(second.claim_canonical_intake(identity, &context.actor, &sha256(b"another domain")), Err(CoreError::Conflict));
    let queued = store.create_canonical_task(&checkpoint, &context, &digest, Some(&receiver),
        TaskVisibility::Shared, None, 1).unwrap();
    let mut progress = queued.progress.clone(); progress.state = UnifiedTransferState::Admitted;
    let admitted = store.save_canonical_task(identity, &progress, queued.revision, 0, None, None, 2).unwrap();
    let disconnected = store.disconnect_canonical_task(identity, &context.actor, admitted.revision, 10, 10).unwrap();
    let expired = second.expire_disconnected_canonical_task(identity, &context.actor,
        disconnected.revision, 10 + DISCONNECTION_RETENTION_MS).unwrap();
    assert!(store.canonical_connection_candidates(&context.source_id, 0, 8).unwrap()
        .iter().any(|task| task == &expired), "terminal cache cleanup remains due, not an active transfer");
    let retained = store.mark_canonical_cache_retired(identity, expired.revision, 10 + DISCONNECTION_RETENTION_MS + 1).unwrap();
    assert!(store.canonical_connection_candidates(&context.source_id, 0, 8).unwrap().is_empty());
    let beyond_initial_lease = 25 * 60 * 60 * 1_000;
    checkpoint.expires_at_unix_ms = beyond_initial_lease + 24 * 60 * 60 * 1_000;
    assert_eq!(store.create_canonical_task(&checkpoint, &context, &digest, Some(&receiver),
        TaskVisibility::Shared, None, beyond_initial_lease).unwrap(), retained);
    assert_eq!(second.canonical_task_by_operation(&checkpoint.descriptor.identity).unwrap(), Some(retained.clone()));
    second.claim_canonical_intake(&checkpoint.descriptor.identity, &context.actor, &digest).unwrap();
    assert_eq!(second.claim_canonical_intake(&checkpoint.descriptor.identity, &other_actor, &digest), Err(CoreError::Conflict));

    // Two different actors/resource digests compete before either owns a task.
    // Only this original journal transaction is the winner, not a RAM gate.
    let (racing, _, _) = binding("cross-domain-claim-race", 2);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let outcomes = std::thread::scope(|scope| {
        let first = PostgresTransferStore::new(fixture.connect());
        let second = PostgresTransferStore::new(fixture.connect());
        let barrier1 = barrier.clone();
        let race_identity = &racing.descriptor.identity;
        let race_actor = &context.actor;
        let a = scope.spawn(move || { barrier1.wait(); first.claim_canonical_intake(race_identity, race_actor, &sha256(b"file")) });
        let b = scope.spawn(move || { barrier.wait(); second.claim_canonical_intake(race_identity, &other_actor, &sha256(b"appearance")) });
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(outcomes.iter().filter(|result| **result == Err(CoreError::Conflict)).count(), 1);
    assert!(store.canonical_task_by_operation(&racing.descriptor.identity).unwrap().is_none());
    fixture.finish();
}

#[test]
#[ignore = "requires explicitly prepared isolated PostgreSQL runtime"]
fn continuous_disconnect_expiry_retains_original_operation_and_resume_cas_cannot_erase_clock() {
    let mut fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let second = PostgresTransferStore::new(fixture.connect());
    let create = |id: &str, bytes: u64| {
        let (mut checkpoint, context, receiver) = binding(id, bytes);
        checkpoint.expires_at_unix_ms = 24 * 60 * 60 * 1_000;
        let request = sha256(id.as_bytes());
        let queued = store.create_canonical_task(&checkpoint, &context, &request, Some(&receiver),
            TaskVisibility::Shared, None, 1).unwrap();
        let mut progress = queued.progress.clone(); progress.state = UnifiedTransferState::Admitted;
        let admitted = store.save_canonical_task(&checkpoint.descriptor.identity, &progress, queued.revision,
            0, None, None, 2).unwrap();
        (checkpoint, context, receiver, request, admitted)
    };
    let (checkpoint, context, receiver, request, task) = create("interrupted", 2);
    let identity = &checkpoint.descriptor.identity;
    let (old_ticket, _) = store.create_task_ticket(identity, &context, 300, 3).unwrap();
    let lost = store.disconnect_canonical_task(identity, &context.actor, task.revision, 10, 10).unwrap();
    assert_eq!(lost.disconnected_at_unix_ms, Some(10));
    assert_eq!(store.task_ticket(&old_ticket, 11).err(), Some(CoreError::AuthorizationDenied));
    let boundary = 10 + DISCONNECTION_RETENTION_MS;
    assert!(store.interrupted_canonical_tasks(&context.source_id, boundary - 1, 8).unwrap().is_empty());
    let renewed = store.renew_canonical_task_lease(identity, &context, lost.revision,
        boundary + 24 * 60 * 60 * 1_000, boundary - 2).unwrap();
    assert_eq!(renewed.disconnected_at_unix_ms, Some(10));
    assert_eq!(renewed.last_activity_at_unix_ms, lost.last_activity_at_unix_ms);
    assert_eq!(store.resume_canonical_task(identity).unwrap().unwrap().1.expires_at_unix_ms, renewed.expires_at_unix_ms);
    let repeated = store.create_canonical_task(&checkpoint, &context, &request, Some(&receiver),
        TaskVisibility::Shared, None, 4).unwrap();
    assert_eq!(repeated, renewed, "the old Enqueue fingerprint survives a changed technical lease");
    let mut progress = renewed.progress.clone(); progress.state = UnifiedTransferState::Admitted;
    let recovered = second.save_canonical_task(identity, &progress, renewed.revision, 0, None, None, boundary - 1).unwrap();
    assert_eq!(recovered.disconnected_at_unix_ms, Some(10));
    assert_eq!(store.expire_disconnected_canonical_task(identity, &context.actor, renewed.revision, boundary).err(), Some(CoreError::Conflict));
    assert_eq!(store.interrupted_canonical_tasks(&context.source_id, boundary, 8).unwrap(), vec![recovered.clone()]);
    let expired = store.expire_disconnected_canonical_task(identity, &context.actor, recovered.revision, boundary).unwrap();
    assert_eq!(expired.progress.state, UnifiedTransferState::Failed);
    assert_eq!(expired.terminal_reason, Some(CanonicalTransferTerminalReason::DisconnectedExpired));
    assert_eq!(expired.accepted_sequence, task.accepted_sequence);
    assert_eq!(store.renew_canonical_task_lease(identity, &context, expired.revision, expired.expires_at_unix_ms + 1, boundary).err(), Some(CoreError::InvalidState));
    assert_eq!(store.create_canonical_task(&checkpoint, &context, &request, Some(&receiver),
        TaskVisibility::Shared, None, boundary).unwrap(), expired, "a late Enqueue resolves the historical failure, not a new task");
    let mut late = expired.progress.clone(); late.state = UnifiedTransferState::Admitted;
    assert!(store.save_canonical_task(identity, &late, expired.revision, 0, None, None, boundary + 1).is_err());
    let retired = store.mark_canonical_cache_retired(identity, expired.revision, boundary + 1).unwrap();
    assert_eq!(store.mark_canonical_cache_retired(identity, retired.revision, boundary + 2).unwrap(), retired);

    let (_, healthy_context, _, _, healthy) = create("independent-healthy", 1);
    let (ticket, _) = store.create_task_ticket(&healthy.descriptor.identity, &healthy_context, boundary + 100, boundary).unwrap();
    assert_eq!(store.task_ticket(&ticket, boundary + 1).unwrap().task.descriptor.identity, healthy.descriptor.identity);
    let (checkpoint, context, _, _, task) = create("progress-after-recovery", 1);
    let lost = store.disconnect_canonical_task(&checkpoint.descriptor.identity, &context.actor, task.revision, 10, 10).unwrap();
    let mut resumed = lost.progress.clone(); resumed.state = UnifiedTransferState::Admitted;
    let resumed = store.save_canonical_task(&checkpoint.descriptor.identity, &resumed, lost.revision, 0, None, None, 20).unwrap();
    let actual = store.record_canonical_range_success(&checkpoint.descriptor.identity, &context, resumed.revision, 21).unwrap();
    assert_eq!(actual.disconnected_at_unix_ms, None);
    assert_eq!(actual.progress.verified_bytes, 0, "normal network activity is not receiver coverage");
    assert_eq!(actual.last_activity_at_unix_ms, 21);
    let mut manual = actual.progress.clone(); manual.state = UnifiedTransferState::Paused;
    let manual = store.save_canonical_task(&checkpoint.descriptor.identity, &manual, actual.revision, 0, None, None, 22).unwrap();
    assert_eq!(store.disconnect_canonical_task(&checkpoint.descriptor.identity, &context.actor, manual.revision, 30, 30).err(), Some(CoreError::InvalidState));

    let (checkpoint, context, _, _, task) = create("workspace-success-before-expiry", 2);
    let identity = &checkpoint.descriptor.identity;
    let mut progress = task.progress.clone(); progress.state = UnifiedTransferState::Transferring;
    let sending = store.save_canonical_task(identity, &progress, task.revision, 1, None, None, 3).unwrap();
    let lost = store.disconnect_canonical_task(identity, &context.actor, sending.revision, 10, 10).unwrap();
    assert_eq!(second.record_canonical_connection_success(identity, &context.actor, lost.revision, 9, boundary).unwrap(), lost,
        "an old genuine success is not a reconnect after this interruption");
    let reconnected = second.record_canonical_connection_success(identity, &context.actor, lost.revision, boundary - 1, boundary).unwrap();
    assert_eq!(reconnected.disconnected_at_unix_ms, None);
    assert_eq!(reconnected.progress, lost.progress, "workspace success does not resume or certify received bytes");
    assert_eq!(reconnected.sent_bytes, lost.sent_bytes);
    assert_eq!(reconnected.last_activity_at_unix_ms, lost.last_activity_at_unix_ms);
    assert_eq!(reconnected.descriptor, lost.descriptor);
    assert_eq!(reconnected.accepted_sequence, lost.accepted_sequence);
    assert_eq!(store.expire_disconnected_canonical_task(identity, &context.actor, lost.revision, boundary).err(), Some(CoreError::Conflict));
    assert_eq!(store.expire_disconnected_canonical_task(identity, &context.actor, reconnected.revision, boundary).err(), Some(CoreError::InvalidState));
    assert_eq!(store.canonical_task(identity).unwrap(), Some(reconnected));

    let (checkpoint, context, _, _, task) = create("workspace-success-after-expiry", 1);
    let identity = &checkpoint.descriptor.identity;
    let lost = store.disconnect_canonical_task(identity, &context.actor, task.revision, 10, 10).unwrap();
    let expired = store.expire_disconnected_canonical_task(identity, &context.actor, lost.revision, boundary).unwrap();
    assert_eq!(second.record_canonical_connection_success(identity, &context.actor, lost.revision, boundary + 1, boundary + 1).err(), Some(CoreError::Conflict));
    assert_eq!(second.record_canonical_connection_success(identity, &context.actor, expired.revision, boundary + 1, boundary + 1).err(), Some(CoreError::InvalidState));
    assert_eq!(store.canonical_task(identity).unwrap(), Some(expired.clone()), "later connection success does not revive durable expiry");
    assert_eq!(expired.cache_retired_at_unix_ms, None, "task expiry is not fabricated physical cleanup evidence");

    let (checkpoint, context, _, _, task) = create("unknown-effect", 0);
    let lost = store.disconnect_canonical_task(&checkpoint.descriptor.identity, &context.actor, task.revision, 10, 10).unwrap();
    let mut ready = lost.progress.clone(); ready.state = UnifiedTransferState::Admitted;
    let ready = store.save_canonical_task(&checkpoint.descriptor.identity, &ready, lost.revision, 0, None, None, 20).unwrap();
    let mut verifying = ready.progress.clone(); verifying.state = UnifiedTransferState::Verifying;
    verifying.verified_sha256 = Some(sha256(&[]));
    let verifying = store.save_canonical_task(&checkpoint.descriptor.identity, &verifying, ready.revision, 0, None, None, 21).unwrap();
    let mut committing = verifying.progress.clone(); committing.state = UnifiedTransferState::Committing;
    let committing = store.save_canonical_task(&checkpoint.descriptor.identity, &committing, verifying.revision, 0, None, None, 22).unwrap();
    assert_eq!(store.expire_disconnected_canonical_task(&checkpoint.descriptor.identity, &context.actor, committing.revision, boundary).err(), Some(CoreError::InvalidState));
    assert!(store.interrupted_canonical_tasks(&context.source_id, boundary, 8).unwrap().is_empty());
    drop(second); drop(store);
    fixture.finish();
}
fn binding(
    id: &str,
    total_bytes: u64,
) -> (
    TransferResumeState,
    AuthenticatedTransferContext,
    TransferReceiverIntent,
) {
    let context = AuthenticatedTransferContext {
        source_id: "shared-source".into(),
        actor: TransferActor::ServerMember {
            member_id: "one-account".into(),
            device_id: "device-a".into(),
        },
        session_binding: "authenticated-session".into(),
        connection_epoch: 1,
    };
    let sink = TransferObjectRef {
        domain: "system.local_file_manager".into(),
        object_id: format!("target-{id}"),
        version: "prepared".into(),
        binding_generation: 7,
    };
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: context.source_id.clone(),
            transfer_id: id.into(),
            idempotency_key: format!("op-{id}"),
        },
        direction: TransferDirection::Download,
        source: TransferObjectRef {
            domain: "pixel.appearance".into(),
            object_id: "asset".into(),
            version: "original-version".into(),
            binding_generation: 3,
        },
        sink: sink.clone(),
        total_bytes,
        chunk_bytes: 1,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: Some(sha256(&vec![7; total_bytes as usize])),
    };
    let receiver = TransferReceiverIntent {
        preparation_id: format!("prepare-{id}"),
        device_id: "device-a".into(),
        storage_owner: "true-native-receiver".into(),
        destination: sink,
    };
    (
        TransferResumeState {
            descriptor,
            actor: context.actor.clone(),
            staging_id: format!("stage-{id}"),
            state: UnifiedTransferState::Queued,
            verified_chunks: Vec::new(),
            verified_sha256: None,
            expires_at_unix_ms: 1000,
        },
        context,
        receiver,
    )
}

#[test]
#[ignore = "requires prepared isolated PostgreSQL runtime"]
fn receiver_proof_not_sent_bytes_accepts_original_download_and_cancel_cas_wins_before_acceptance() {
    let fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let second = PostgresTransferStore::new(fixture.connect());
    for (id, bytes, cancel_first) in [
        ("received-proof", 3, false),
        ("cancel-first", 3, true),
        ("empty-proof", 0, false),
    ] {
        let (checkpoint, context, receiver) = binding(id, bytes);
        let identity = &checkpoint.descriptor.identity;
        let mut task = store
            .create_canonical_task(
                &checkpoint,
                &context,
                &sha256(id.as_bytes()),
                Some(&receiver),
                TaskVisibility::Shared,
                None,
                10,
            )
            .unwrap();
        let (_, ticket) = store
            .create_task_ticket(identity, &context, 100, 11)
            .unwrap();
        let mut progress = task.progress.clone();
        progress.state = UnifiedTransferState::Admitted;
        task = store
            .save_canonical_task(identity, &progress, task.revision, 0, None, None, 12)
            .unwrap();
        if bytes != 0 {
            progress.state = UnifiedTransferState::Transferring;
            task = store
                .save_canonical_task(identity, &progress, task.revision, bytes, None, None, 13)
                .unwrap();
        }
        assert_eq!(task.sent_bytes, bytes);
        assert_eq!(
            task.progress.verified_bytes, 0,
            "sending is not receiver verification"
        );
        let proof_claims = TransferReceivedStreamClaims {
            protocol_version: 1,
            descriptor: checkpoint.descriptor.clone(),
            context: context.clone(),
            ticket_id: ticket.ticket_id,
            receiver,
            sha256: sha256(&vec![7; bytes as usize]),
        };
        let stale_revision = task.revision;
        if cancel_first {
            progress.state = UnifiedTransferState::Cancelled;
            let cancelled = second
                .save_canonical_task(identity, &progress, task.revision, bytes, None, None, 14)
                .unwrap();
            assert_eq!(
                store.accept_receiver_commit(&proof_claims, &context, stale_revision, 15),
                Err(CoreError::Conflict)
            );
            assert_eq!(
                store.accept_receiver_commit(&proof_claims, &context, cancelled.revision, 15),
                Err(CoreError::InvalidState)
            );
            assert!(
                store
                    .canonical_task(identity)
                    .unwrap()
                    .unwrap()
                    .receiver_acceptance
                    .is_none()
            );
            continue;
        }
        let mut wrong_digest = proof_claims.clone();
        wrong_digest.sha256 = sha256(b"not the source content");
        assert_eq!(
            store.accept_receiver_commit(&wrong_digest, &context, task.revision, 14),
            Err(CoreError::InvalidContract)
        );
        task = store
            .accept_receiver_commit(&proof_claims, &context, task.revision, 15)
            .unwrap();
        assert_eq!(task.progress.state, UnifiedTransferState::Committing);
        assert_eq!(task.progress.verified_bytes, bytes);
        assert_eq!(task.progress.verified_chunk_count, bytes as u32);
        assert_eq!(
            task.progress.verified_sha256.as_ref(),
            Some(&proof_claims.sha256)
        );
        assert!(
            task.receipt.is_none(),
            "received-stream proof is not physical save proof"
        );
        assert_eq!(
            store.resume_canonical_task(identity),
            Err(CoreError::InvalidState)
        );
        let mut cancel = task.progress.clone();
        cancel.state = UnifiedTransferState::Cancelled;
        assert_eq!(
            second.save_canonical_task(identity, &cancel, task.revision, bytes, None, None, 16),
            Err(CoreError::Conflict)
        );
        cancel.state = UnifiedTransferState::Revoked;
        assert_eq!(
            second.save_canonical_task(identity, &cancel, task.revision, bytes, None, None, 16),
            Err(CoreError::Conflict)
        );
        let mut renewed = context.clone();
        renewed.session_binding = "new-session".into();
        renewed.connection_epoch = 2;
        assert_eq!(
            store
                .accept_receiver_commit(&proof_claims, &renewed, stale_revision, 1001)
                .unwrap(),
            task,
            "lost acceptance ACK resolves the original fact after ticket/task expiry"
        );
        let mut changed_source = proof_claims.clone();
        changed_source.descriptor.source.version = "later-source".into();
        assert_eq!(
            store.accept_receiver_commit(&changed_source, &renewed, task.revision, 1001),
            Err(CoreError::Conflict)
        );
        assert_eq!(store.canonical_task(identity).unwrap().unwrap(), task);
    }
}

#[test]
#[ignore = "requires prepared isolated PostgreSQL runtime"]
fn canonical_incremental_chunks_acceptance_and_historical_recovery_use_one_real_ledger() {
    let fixture = Fixture::new();
    let store = PostgresTransferStore::new(fixture.connect());
    let second = PostgresTransferStore::new(fixture.connect());
    let mut inspect = fixture.connect();
    let (checkpoint, context, receiver) = binding("one", 64);
    let fingerprint = sha256(b"one exact enqueue request");
    let identity = &checkpoint.descriptor.identity;
    let mut task = store
        .create_canonical_task(
            &checkpoint,
            &context,
            &fingerprint,
            Some(&receiver),
            TaskVisibility::Shared,
            Some("not automatically public"),
            10,
        )
        .unwrap();
    assert_eq!(task.revision, 1);
    assert_eq!(
        store
            .create_canonical_task(
                &checkpoint,
                &context,
                &fingerprint,
                Some(&receiver),
                TaskVisibility::Shared,
                Some("not automatically public"),
                11
            )
            .unwrap(),
        task
    );
    assert_eq!(
        store.create_canonical_task(
            &checkpoint,
            &context,
            &sha256(b"different body"),
            Some(&receiver),
            TaskVisibility::Shared,
            Some("not automatically public"),
            11
        ),
        Err(CoreError::Conflict)
    );
    let (token, ticket) = store
        .create_task_ticket(identity, &context, 100, 12)
        .unwrap();
    let resolved = store.task_ticket(&token, 13).unwrap();
    assert_eq!(resolved.expires_at_unix_ms, 100);
    assert_eq!(resolved.task.expires_at_unix_ms, 1000);
    let mut progress = task.progress.clone();
    progress.state = UnifiedTransferState::Admitted;
    task = store
        .save_canonical_task(identity, &progress, task.revision, 0, None, None, 14)
        .unwrap();
    let stale_revision = task.revision;
    for offset in 0..64 {
        let chunk = VerifiedTransferChunk {
            offset,
            length: 1,
            sha256: sha256(&[7]),
        };
        progress.state = UnifiedTransferState::Transferring;
        progress.verified_bytes += 1;
        progress.verified_chunk_count += 1;
        task = store
            .save_canonical_task(
                identity,
                &progress,
                task.revision,
                offset + 1,
                Some(&chunk),
                None,
                15 + offset,
            )
            .unwrap();
        let row = inspect.query_one("SELECT octet_length(progress_json::text),progress_json ? 'verified_chunks' FROM yichen_transfer.canonical_tasks WHERE source_id=$1 AND transfer_id=$2", &[&identity.source_id,&identity.transfer_id]).unwrap();
        assert!(row.get::<_, i32>(0) < 256);
        assert!(!row.get::<_, bool>(1));
    }
    assert_eq!(
        second.save_canonical_task(identity, &progress, stale_revision, 64, None, None, 79),
        Err(CoreError::Conflict)
    );
    let changed = VerifiedTransferChunk {
        offset: 0,
        length: 1,
        sha256: sha256(&[8]),
    };
    assert_eq!(
        store.save_canonical_task(
            identity,
            &progress,
            task.revision,
            64,
            Some(&changed),
            None,
            79
        ),
        Err(CoreError::Conflict)
    );
    let (restored, resume) = store.resume_canonical_task(identity).unwrap().unwrap();
    assert_eq!(restored, task);
    assert_eq!(resume.verified_chunks.len(), 64);
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_transfer.canonical_verified_chunks",
                &[]
            )
            .unwrap()
            .get::<_, i64>(0),
        64
    );

    let claims = TransferReceivedStreamClaims {
        protocol_version: 1,
        descriptor: checkpoint.descriptor.clone(),
        context: context.clone(),
        ticket_id: ticket.ticket_id,
        receiver: receiver.clone(),
        sha256: sha256(&[7; 64]),
    };
    task = store
        .accept_receiver_commit(&claims, &context, task.revision, 80)
        .unwrap();
    assert_eq!(task.progress.state, UnifiedTransferState::Committing);
    let accepted = task.receiver_acceptance.clone().unwrap();
    assert_eq!(
        store.task_ticket(&token, 81),
        Err(CoreError::AuthorizationDenied)
    );
    assert_eq!(
        store.create_task_ticket(identity, &context, 90, 81),
        Err(CoreError::Expired)
    );
    let mut renewed = context.clone();
    renewed.session_binding = "new-current-session".into();
    renewed.connection_epoch = 2;
    // Current session qualification is the composition owner's obligation;
    // old ticket/task expiry cannot erase this accepted historical fact.
    assert_eq!(
        store
            .accept_receiver_commit(&claims, &renewed, 1, 1500)
            .unwrap(),
        task
    );
    let mut other_device = renewed.clone();
    other_device.actor = TransferActor::ServerMember {
        member_id: "one-account".into(),
        device_id: "device-b".into(),
    };
    assert_eq!(
        store.accept_receiver_commit(&claims, &other_device, task.revision, 1500),
        Err(CoreError::Conflict)
    );
    let mut changed_claim = claims.clone();
    changed_claim.receiver.storage_owner = "other-native-host".into();
    assert!(
        store
            .accept_receiver_commit(&changed_claim, &renewed, task.revision, 1500)
            .is_err()
    );
    let mut receipt = TransferCommitReceipt {
        identity: identity.clone(),
        status: TransferCommitStatus::Committed,
        object: checkpoint.descriptor.sink.clone(),
        storage_owner: receiver.storage_owner.clone(),
        actor: context.actor.clone(),
        size_bytes: 64,
        sha256: claims.sha256.clone(),
        receipt_id: "real-domain-id-in-composition".into(),
    };
    receipt.object.version = "actual-published-version".into();
    let mut completed = task.progress.clone();
    completed.state = UnifiedTransferState::Completed;
    let mut wrong = receipt.clone();
    wrong.storage_owner = "wrong-host".into();
    assert_eq!(
        store.save_canonical_task(
            identity,
            &completed,
            task.revision,
            64,
            None,
            Some(&wrong),
            1501
        ),
        Err(CoreError::ReceiptMismatch)
    );
    task = store
        .save_canonical_task(
            identity,
            &completed,
            task.revision,
            64,
            None,
            Some(&receipt),
            1501,
        )
        .unwrap();
    assert_eq!(task.receiver_acceptance.as_ref(), Some(&accepted));
    assert_eq!(
        store
            .accept_receiver_commit(&claims, &renewed, 1, 1502)
            .unwrap(),
        task
    );

    let (private, private_context, _) = binding("private", 0);
    store
        .create_canonical_task(
            &private,
            &private_context,
            &sha256(b"private"),
            None,
            TaskVisibility::Private,
            Some("private name"),
            10,
        )
        .unwrap();
    assert_eq!(
        store
            .shared_canonical_tasks(&context.source_id, 0, 128)
            .unwrap(),
        vec![task.clone()]
    );
    let legacy = RemoteDownloadRequest {
        transfer_id: "legacy".into(),
        source_workspace_id: "legacy-source".into(),
        source_object_id: "old".into(),
        target_reference_id: "old-local-ref".into(),
    };
    store
        .create_remote_download("legacy-job", "legacy-step", legacy.clone())
        .unwrap();
    store
        .save_remote_checkpoint(
            "legacy",
            &RemoteDownloadCheckpoint {
                fingerprint: RemoteSourceFingerprint {
                    size_bytes: 64,
                    modified_at_unix_ms: 1,
                    version_id: "unverified-old".into(),
                },
                completed_bytes: 32,
                temporary_id: "a".repeat(32),
            },
            None,
            10,
        )
        .unwrap();
    store.bind_legacy_task(true, "legacy", identity).unwrap();
    assert_eq!(
        store
            .load_remote_download("legacy-job", "legacy-step")
            .unwrap(),
        legacy
    );
    assert_eq!(inspect.query_one("SELECT verification_basis FROM yichen_transfer.remote_checkpoints WHERE transfer_id='legacy'", &[]).unwrap().get::<_, String>(0), "unverified_legacy");
    assert_eq!(store.canonical_task(identity).unwrap().unwrap(), task);
    drop(inspect);
    drop(second);
    drop(store);
}
