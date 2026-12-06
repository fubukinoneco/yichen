use super::*;
use yichen_transfer::CanonicalTransferTask;
use yichen_transfer::core::TransferSink;

struct CancelGuard(Arc<PersonalPairGuard>);
impl AuthorizationGuard for CancelGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        self.0.authorize(context, descriptor, point)?;
        if point != AuthorizationPoint::RecoverReceipt && self.0.journal.canonical_task(&descriptor.identity)?
            .is_some_and(|task| task.progress.state == UnifiedTransferState::Cancelled) {
            return Err(CoreError::InvalidState);
        }
        Ok(())
    }
}
struct CancelledOriginal {
    guard: Arc<CancelGuard>,
    original: CanonicalTransferTask,
}
impl UnfinishedReceiverRetirementAuthority for CancelledOriginal {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        self.guard.0.lease.lock().unwrap().check_original_identity(&self.original.descriptor.identity)
            .map_err(|_| FileError::Denied)?;
        let task = self.guard.0.journal.canonical_task(&self.original.descriptor.identity).unwrap().ok_or(FileError::NotFound)?;
        if task != self.original || expected.descriptor.as_ref() != Some(&task.descriptor)
            || expected.staging_id != task.staging_id || expected.original_operation_id != task.descriptor.identity.idempotency_key {
            return Err(FileError::Conflict);
        }
        decision(&ReceiverRetirementEvidence::Cancelled(HostCancelledReceiverEvidence::from_trusted_cancelled_task(&task)?))
    }
}

fn stage_path(fixture: &fixture::Fixture, operation: &str, root: &RootBinding) -> PathBuf {
    let row = fixture.connect_file().query_one("SELECT s.staging_json,p.binding_json FROM yichen_local_files.staging s
        LEFT JOIN yichen_local_files.private_control_reservations p ON p.actor_binding=s.private_slot_actor AND p.operation_id=s.private_slot_operation
        WHERE s.operation_id=$1", &[&operation]).unwrap();
    let stage: serde_json::Value = row.get(0);
    let slot: Option<serde_json::Value> = row.get(1);
    let private = if let Some(slot) = slot {
        let parent = if let Some(selected) = slot.get("selected_parent") {
            let path: Vec<u16> = serde_json::from_value(selected["path_utf16"].clone()).unwrap();
            PathBuf::from(std::ffi::OsString::from_wide(&path))
        } else { fixture.files.clone() };
        let name: Vec<u16> = serde_json::from_value(slot["name_utf16"].clone()).unwrap();
        parent.join(std::ffi::OsString::from_wide(&name))
    } else {
        fixture.files.join(std::ffi::OsString::from_wide(&root.private_control.as_ref().unwrap().name_utf16))
    };
    let exact = private.join(stage["stage_name"].as_str().unwrap());
    assert!(exact.starts_with(&fixture.root), "only this new owned fixture can be inspected");
    exact
}

fn cancel_original(fixture: &fixture::Fixture, manager: &Arc<LocalFileManager>, owner: &TrustedFileActor,
    context: &AuthenticatedTransferContext, root: &RootBinding, journal: Arc<PostgresTransferStore>, scheduler: SharedTransferScheduler,
    descriptor: &UnifiedTransferDescriptor, fingerprint: &str, guard: Arc<CancelGuard>,
    mut source: LocalFileTransferSource, mut sink: LocalFileTransferSink) {
    let operation = &descriptor.identity.idempotency_key;
    let staging = sink.staging_id().to_owned();
    let mut session = PersistedTransferSession::enqueue(journal.clone(), scheduler.clone(), descriptor.clone(), context.clone(),
        fingerprint, None, staging.clone(), 100_000, 2000, CoreLimits::default(), guard.as_ref(), TaskVisibility::Private, Some("cancel-owned.bin")).unwrap();
    session.admit(2001, guard.as_ref()).unwrap();
    assert!(session.transfer_next(2002, Instant::now() + Duration::from_secs(5), &AtomicBool::new(false),
        guard.as_ref(), &mut source, &mut sink).unwrap());
    let original = session.task().clone();
    assert_eq!(original.progress.verified_bytes, 65_536);
    let (_, read_count) = yichen_file_worker::observe_worker_reads(|| manager.qualify_personal_receiver_cancellation(owner, &original).unwrap());
    assert_eq!(read_count.ipc_requests, 0, "cancel qualification reads original facts, not native source/stage IO");
    let cancelled = PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, context, 2003).unwrap();
    assert_eq!(cancelled.progress.state, UnifiedTransferState::Cancelled);
    assert_eq!(cancelled.accepted_sequence, original.accepted_sequence);
    assert_eq!(cancelled.descriptor, original.descriptor);
    assert_eq!(cancelled.staging_id, original.staging_id);
    assert_eq!(cancelled.progress.verified_bytes, original.progress.verified_bytes);
    assert!(cancelled.disconnected_at_unix_ms.is_none());
    assert!(cancelled.receipt.is_none());
    assert_eq!(session.transfer_next(2004, Instant::now() + Duration::from_secs(5), &AtomicBool::new(false),
        guard.as_ref(), &mut source, &mut sink), Err(CoreError::InvalidState));
    assert_eq!(session.commit(2005, guard.as_ref(), &source, &mut sink), Err(CoreError::InvalidState));
    let exact_stage = stage_path(fixture, operation, root);
    assert!(exact_stage.is_file());
    let neighbor = exact_stage.parent().unwrap().join(format!("untouched-{operation}.bin"));
    fs::write(&neighbor, b"not this task's stage").unwrap();
    let authority = CancelledOriginal { guard: guard.clone(), original: cancelled.clone() };
    let blocked = manager.retire_unfinished_receiver(owner, operation, &staging, &authority, 2006);
    assert!(matches!(blocked, Err(FileError::Unavailable | FileError::Conflict)), "a still-held native writer refuses exact-stage retirement: {blocked:?}");
    assert!(exact_stage.is_file());
    let pending = manager.lookup_receiver_retirement(owner, operation, &staging).unwrap();
    assert_eq!(pending.state, DownloadPreparationState::Retired);
    assert!(pending.receipt.is_none());
    assert!(pending.first_disconnected_at_unix_ms.is_none());
    assert!(!pending.manually_paused);
    drop(session); drop(source); drop(sink);
    wait_writer_release(&exact_stage);
    let fresh = PostgresTransferStore::new(fixture.connect_file()).canonical_task(&descriptor.identity).unwrap().unwrap();
    assert_eq!(fresh, cancelled, "cold row read does not enqueue, reverify or settle a new operation");
    let retired = manager.retire_unfinished_receiver(owner, operation, &staging, &authority, 2007).unwrap();
    assert_eq!(retired.receipt.as_ref().unwrap().state, LocalFileEffectState::Applied);
    assert_eq!(retired.original_operation_id, *operation);
    assert!(!exact_stage.exists());
    assert_eq!(fs::read(&neighbor).unwrap(), b"not this task's stage");
    let canonical = journal.canonical_task(&descriptor.identity).unwrap().unwrap();
    assert_eq!(canonical, cancelled);
    let original_effects: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effects WHERE operation_id=$1", &[operation]).unwrap().get(0);
    assert_eq!(original_effects, 0, "cancel and cache retirement never dispatch the original publication effect");
    let retired_effects: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effect_queue WHERE operation_id=$1",
        &[&retired.retirement_operation_id]).unwrap().get(0);
    assert_eq!(retired_effects, 1, "only the original exact retirement effect enters FIFO once");
    assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
}

#[test]
#[ignore = "same-version normal worker and fresh owned PG; private cancellation/exclusive-stage retirement, no existing user data"]
fn personal_cancelled_receivers_keep_original_sources_targets_and_neighbor_stages() {
    let fixture = fixture::Fixture::for_source_preparation();
    let manager = new_manager(&fixture);
    let owner = local_actor(&fixture.authorization);
    let context = AuthenticatedTransferContext { source_id: "personal-fixture".into(),
        actor: TransferActor::LocalCaller { caller_id: fixture.authorization.owner_person.clone(), device_id: fixture.authorization.device.clone() },
        session_binding: "personal-cancel-epoch".into(), connection_epoch: 1 };
    let limits = FileTransferLimits::default();
    let bytes: Vec<_> = (0..131_077).map(|index| (index % 251) as u8).collect();
    let selected = fixture.root.join("cancel-picked.bin");
    let download_source_path = fixture.files.join("cancel-download-source.bin");
    let destination = fixture.root.join("cancel-download-target");
    fs::write(&selected, &bytes).unwrap();
    fs::write(&download_source_path, &bytes).unwrap();
    fs::create_dir(&destination).unwrap();
    let existing_target = destination.join("existing-preserved.bin");
    fs::write(&existing_target, b"the original local target").unwrap();
    manager.configure_root(&owner, "cancel.configure", "root", &fixture.connected(), false, None, false).unwrap();
    let root = manager.configure_private_control(&owner, "cancel.private", "root").unwrap();
    let parent = manager.enter_root(&owner, "root", 1000).unwrap();
    let journal = Arc::new(PostgresTransferStore::new(fixture.connect_file()));
    let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
    let operation = "cancel.upload-original";
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(b"owned original private cancellation upload");
    let source = manager.prepare_selected_file_source(&owner, operation, &selected, limits, 1001).unwrap();
    let snapshot = source.describe().unwrap();
    let upload = UploadPreparationSource { identity: identity.clone(), actor: context.actor.clone(), source: snapshot.object,
        total_bytes: snapshot.total_bytes, chunk_bytes: 65_536, expected_sha256: None, request_sha256: fingerprint.clone() };
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let mut sink = manager.prepare_upload_receiver(&owner, &parent.entry_ref, "never-uploaded.bin", None,
        operation, &upload, limits, 1002).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Upload, source: upload.source,
        sink: sink.sink_object().clone(), total_bytes: upload.total_bytes, chunk_bytes: 65_536,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let guard = Arc::new(CancelGuard(Arc::new(PersonalPairGuard { context: context.clone(), descriptor: descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) })));
    sink.bind_descriptor(&descriptor).unwrap();
    cancel_original(&fixture, &manager, &owner, &context, &root, journal.clone(), scheduler.clone(), &descriptor, &fingerprint, guard,
        source, sink);
    assert_eq!(fs::read(&selected).unwrap(), bytes);
    assert!(!fixture.files.join("never-uploaded.bin").exists());
    let entry = manager.list(&owner, &LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None, page_size: 64 }, 3000).unwrap()
        .entries.into_iter().find(|entry| entry.display_name == "cancel-download-source.bin").unwrap();
    let operation = "cancel.download-original";
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(b"owned original private cancellation download");
    let mut source = manager.transfer_source(&owner, &entry.entry_ref, &entry.revision, limits, 1003).unwrap();
    let snapshot = source.describe().unwrap();
    let download = DownloadPreparationSource { source_id: context.source_id.clone(), actor: context.actor.clone(),
        entry_ref: entry.entry_ref, expected_revision: entry.revision, total_bytes: snapshot.total_bytes };
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let mut sink = manager.prepare_selected_existing_download_receiver_durable(&owner, &existing_target, operation, &download, limits, 1004).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Download, source: snapshot.object,
        sink: sink.sink_object().clone(), total_bytes: snapshot.total_bytes, chunk_bytes: 65_536,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    source.register_published_source_checkpoint(&context, &descriptor, &fingerprint, 1005).unwrap();
    let guard = Arc::new(CancelGuard(Arc::new(PersonalPairGuard { context: context.clone(), descriptor: descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) })));
    sink.bind_download_descriptor(&descriptor, &context, guard.clone()).unwrap();
    cancel_original(&fixture, &manager, &owner, &context, &root, journal.clone(), scheduler, &descriptor, &fingerprint, guard, source, sink);
    assert_eq!(fs::read(&download_source_path).unwrap(), bytes);
    assert_eq!(fs::read(&existing_target).unwrap(), b"the original local target");
    // A changed source must not strand the owner's queued task. Cancellation
    // uses immutable producer facts; it neither reads nor restores that source.
    // Native preparation advances durable time by its actual IO duration.
    // Keep every subsequent call on the same monotonic clock.
    let changed_clock = Instant::now();
    let changed_now = || 4000 + u64::try_from(changed_clock.elapsed().as_millis()).unwrap();
    let changed_path = fixture.root.join("changed-picked.bin");
    fs::write(&changed_path, b"original").unwrap();
    let operation = "cancel.changed-source";
    let identity = canonical_transfer_identity(&context.source_id, &context.actor, operation).unwrap();
    let fingerprint = sha(b"owned changed original source cancellation");
    let source = manager.prepare_selected_file_source(&owner, operation, &changed_path, limits, changed_now()).unwrap();
    let snapshot = source.describe().unwrap();
    let upload = UploadPreparationSource { identity: identity.clone(), actor: context.actor.clone(), source: snapshot.object.clone(),
        total_bytes: snapshot.total_bytes, chunk_bytes: 65_536, expected_sha256: None, request_sha256: fingerprint.clone() };
    journal.claim_canonical_intake(&identity, &context.actor, &fingerprint).unwrap();
    let mut sink = manager.prepare_upload_receiver(&owner, &parent.entry_ref, "never-changed-upload.bin", None, operation, &upload, limits, changed_now()).unwrap();
    let descriptor = UnifiedTransferDescriptor { identity: identity.clone(), direction: TransferDirection::Upload, source: snapshot.object,
        sink: sink.sink_object().clone(), total_bytes: snapshot.total_bytes, chunk_bytes: 65_536,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    let guard = Arc::new(CancelGuard(Arc::new(PersonalPairGuard { context: context.clone(), descriptor: descriptor.clone(), journal: journal.clone(),
        lease: Mutex::new(CanonicalTransferWorkerLease::try_acquire(fixture.connect_file(), &identity).unwrap().unwrap()) })));
    sink.bind_descriptor(&descriptor).unwrap();
    let queued = PersistedTransferSession::enqueue(journal.clone(), SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap(),
        descriptor.clone(), context.clone(), &fingerprint, None, sink.staging_id().into(), 100_000, changed_now(),
        CoreLimits::default(), guard.as_ref(), TaskVisibility::Private, Some("changed-source.bin")).unwrap();
    drop(source);
    wait_writer_release(&changed_path);
    fs::write(&changed_path, b"changed source retained after cancellation").unwrap();
    assert!(manager.reopen_selected_file_source(&owner, operation, limits, changed_now()).is_err());
    manager.qualify_personal_receiver_cancellation(&owner, queued.task()).unwrap();
    let cancelled = PersistedTransferSession::cancel_persisted_task(journal.as_ref(), queued.task(), &context, changed_now()).unwrap();
    let staging = sink.staging_id().to_owned();
    let exact_stage = stage_path(&fixture, operation, &root);
    drop(queued); drop(sink);
    wait_writer_release(&exact_stage);
    let authority = CancelledOriginal { guard, original: cancelled };
    let retired = manager.retire_unfinished_receiver(&owner, operation, &staging, &authority, changed_now()).unwrap();
    assert_eq!(retired.receipt.as_ref().unwrap().state, LocalFileEffectState::Applied);
    assert!(retired.receipt.as_ref().unwrap().accepted_sequence.is_some());
    let retired_effects: i64 = fixture.connect_file().query_one("SELECT count(*) FROM yichen_local_files.effect_queue WHERE operation_id=$1",
        &[&retired.retirement_operation_id]).unwrap().get(0);
    assert_eq!(retired_effects, 1);
    assert!(!exact_stage.exists());
    assert!(!fixture.files.join("never-changed-upload.bin").exists());
    assert_eq!(fs::read(&changed_path).unwrap(), b"changed source retained after cancellation");
    drop(authority);
    stop(&manager);
    drop(manager); drop(fixture);
}
