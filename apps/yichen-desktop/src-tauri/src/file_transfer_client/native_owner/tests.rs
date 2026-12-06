use super::*;
use yichen_contracts::{TransferCommitStatus, TransferReceiverIntent, TransferResumeState, VerifiedTransferChunk};
use yichen_transfer::CanonicalTaskJournal;
use yichen_transfer::core::TransferSessionProgress;

#[path = "cancellation_tests.rs"]
mod cancellation_contracts;

fn context() -> AuthenticatedTransferContext {
    AuthenticatedTransferContext { source_id: "personal-source".into(),
        actor: TransferActor::LocalCaller { caller_id: "native-owner".into(), device_id: "native-device".into() },
        session_binding: "original-epoch".into(), connection_epoch: 1 }
}
fn configuration() -> Configuration {
    Configuration { identity: yichen_contracts::canonical_transfer_identity(&context().source_id,
        &context().actor, "original-operation").unwrap(), request_sha256: "a".repeat(64) }
}
fn descriptor(direction: TransferDirection) -> UnifiedTransferDescriptor {
    let object = |id: &str| TransferObjectRef { domain: "system.local_file_manager".into(), object_id: id.into(),
        version: "exact-version".into(), binding_generation: 1 };
    UnifiedTransferDescriptor { identity: configuration().identity, direction, source: object("original-source"),
        sink: object("original-stage"), total_bytes: 7, chunk_bytes: 65_536,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None }
}
fn task(descriptor: UnifiedTransferDescriptor) -> CanonicalTransferTask {
    let now = ipc::unix_time_ms().unwrap();
    CanonicalTransferTask { descriptor, actor: context().actor, request_sha256: configuration().request_sha256,
        purpose: None, receiver_intent: None, receiver_acceptance: None, staging_id: "original-stage".into(),
        expires_at_unix_ms: now + TASK_LIFETIME_MS,
        progress: TransferSessionProgress { state: UnifiedTransferState::Queued, verified_bytes: 0, verified_chunk_count: 0, verified_sha256: None },
        visibility: TaskVisibility::Private, display_name: Some("native.bin".into()), accepted_sequence: 1, revision: 1,
        sent_bytes: 0, receipt: None, userdata_finalization: None, created_at_unix_ms: now, updated_at_unix_ms: now,
        disconnected_at_unix_ms: None, terminal_reason: None, cache_retired_at_unix_ms: None, last_activity_at_unix_ms: now }
}

#[test]
fn personal_producer_requires_real_private_owner_source_device_operation_and_direction() {
    for direction in [TransferDirection::Upload, TransferDirection::Download] {
        let original = task(descriptor(direction));
        let before = original.clone();
        qualify_task(&context(), &configuration(), &original).unwrap();
        assert_eq!(original, before);
        for actor in [
            TransferActor::LocalCaller { caller_id: "other-owner".into(), device_id: "native-device".into() },
            TransferActor::LocalCaller { caller_id: "native-owner".into(), device_id: "other-device".into() },
            TransferActor::ServerMember { member_id: "native-owner".into(), device_id: "native-device".into() },
            TransferActor::TrustedDevice { owner_id: "native-owner".into(), device_id: "native-device".into() },
        ] {
            let mut changed = original.clone(); changed.actor = actor;
            assert_eq!(qualify_task(&context(), &configuration(), &changed), Err(CoreError::Conflict));
        }
        let mut changed = original.clone(); changed.visibility = TaskVisibility::Shared;
        assert!(qualify_task(&context(), &configuration(), &changed).is_err());
        changed = original.clone(); changed.request_sha256 = "b".repeat(64);
        assert!(qualify_task(&context(), &configuration(), &changed).is_err());
        changed = original.clone(); changed.descriptor.identity.idempotency_key = "new-operation".into();
        assert!(qualify_task(&context(), &configuration(), &changed).is_err());
        changed = original.clone(); changed.descriptor.identity.source_id = "another-source".into();
        assert_eq!(qualify_task(&context(), &configuration(), &changed), Err(CoreError::AuthorizationDenied));
        changed = original.clone(); changed.descriptor.direction = TransferDirection::LocalCopy;
        assert!(qualify_task(&context(), &configuration(), &changed).is_err());
        for prepared_only in [0, 1] {
            changed = original.clone();
            if prepared_only == 0 { changed.accepted_sequence = 0; } else { changed.revision = 0; }
            assert!(qualify_task(&context(), &configuration(), &changed).is_err());
        }
    }
}

#[test]
fn native_configuration_cannot_rebind_a_running_original_operation_or_turn_into_a_server_request() {
    let entry = ClientEntry { operation_id: "original-operation".into(), input: None,
        configuration: Mutex::new(None), execution: Mutex::new(Execution::default()), running: AtomicBool::new(false),
        cancelled: Arc::new(AtomicBool::new(false)) };
    submission::bind_entry(&entry, configuration()).unwrap();
    submission::bind_entry(&entry, configuration()).unwrap();
    let mut changed = configuration(); changed.request_sha256 = "b".repeat(64);
    assert_eq!(submission::bind_entry(&entry, changed), Err("transfer.conflict"));
    assert_eq!(entry.configuration.lock().unwrap().as_ref().unwrap().server().err(), Some("transfer.conflict"));
    assert!(!entry.running.load(Ordering::Acquire));
}

#[test]
fn native_phase_preparation_never_authorizes_bytes_and_unknown_effects_are_receipt_only() {
    for point in [AuthorizationPoint::Enqueue, AuthorizationPoint::Resume] {
        assert_eq!(guard::qualify_phase(None, true, point, 1), Ok(()));
        assert_eq!(guard::qualify_phase(None, false, point, 1), Err(CoreError::Conflict));
    }
    for point in [AuthorizationPoint::ReadSource, AuthorizationPoint::WriteStaging,
        AuthorizationPoint::Verify, AuthorizationPoint::Commit, AuthorizationPoint::RecoverReceipt] {
        assert_eq!(guard::qualify_phase(None, true, point, 1), Err(CoreError::Conflict));
    }
    let mut original = task(descriptor(TransferDirection::Download));
    assert_eq!(guard::qualify_phase(Some(&original), true, AuthorizationPoint::WriteStaging, 1), Ok(()));
    for state in [UnifiedTransferState::Committing, UnifiedTransferState::EffectUncertain] {
        original.progress.state = state;
        assert_eq!(guard::qualify_phase(Some(&original), false, AuthorizationPoint::WriteStaging, 1), Err(CoreError::InvalidState));
        assert_eq!(guard::qualify_phase(Some(&original), false, AuthorizationPoint::ReadSource, 1), Err(CoreError::InvalidState));
        assert_eq!(guard::qualify_phase(Some(&original), false, AuthorizationPoint::RecoverReceipt, u64::MAX), Ok(()));
    }
}

#[test]
fn native_worker_failure_releases_the_existing_physical_slot_without_a_second_queue() {
    let clients = FileTransferClients::default();
    let entry = |index: usize| Arc::new(ClientEntry { operation_id: format!("original-{index}"), input: None,
        configuration: Mutex::new(Some(ClientConfiguration::Owner(configuration()))),
        execution: Mutex::new(Execution::default()), running: AtomicBool::new(false), cancelled: Arc::new(AtomicBool::new(false)) });
    let entries: Vec<_> = (0..=CLIENT_WORKER_LIMIT).map(entry).collect();
    let mut leases: Vec<_> = entries[..CLIENT_WORKER_LIMIT].iter()
        .map(|entry| clients.acquire(entry).unwrap()).collect();
    assert_eq!(clients.acquire(entries.last().unwrap()).err(), Some("transfer.limited"));
    assert_eq!(clients.0.running.load(Ordering::Acquire), 8);
    let failed = leases.pop().unwrap();
    *failed.outcome.lock().unwrap() = Some(Ok(TurnOutcome::Terminal));
    drop(failed);
    assert!(!entries[7].running.load(Ordering::Acquire));
    assert!(entries[7].execution.lock().unwrap().terminal);
    let later = clients.acquire(entries.last().unwrap()).unwrap();
    assert_eq!(clients.0.running.load(Ordering::Acquire), 8);
    drop(later); drop(leases);
    assert_eq!(clients.0.running.load(Ordering::Acquire), 0);
}

struct Qualified(AuthenticatedTransferContext);
impl AuthorizationGuard for Qualified {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if context != &self.0 { return Err(CoreError::AuthorizationDenied); }
        qualify_descriptor(context, descriptor)
    }
}

#[derive(Default)]
struct MemoryJournal {
    original: Mutex<Option<(CanonicalTransferTask, Vec<VerifiedTransferChunk>)>>,
    creates: AtomicUsize,
}
impl CanonicalTaskJournal for MemoryJournal {
    fn task(&self, identity: &UnifiedTransferIdentity) -> Result<Option<CanonicalTransferTask>, CoreError> {
        let original = self.original.lock().unwrap();
        if original.as_ref().is_some_and(|(task, _)| &task.descriptor.identity != identity) { return Err(CoreError::Conflict); }
        Ok(original.as_ref().map(|(task, _)| task.clone()))
    }
    fn resume(&self, identity: &UnifiedTransferIdentity) -> Result<Option<(CanonicalTransferTask, TransferResumeState)>, CoreError> {
        let Some(task) = self.task(identity)? else { return Ok(None); };
        let chunks = self.original.lock().unwrap().as_ref().unwrap().1.clone();
        if chunks.len() != task.progress.verified_chunk_count as usize
            || chunks.iter().map(|chunk| u64::from(chunk.length)).sum::<u64>() != task.progress.verified_bytes {
            return Err(CoreError::Conflict);
        }
        let checkpoint = TransferResumeState { descriptor: task.descriptor.clone(), actor: task.actor.clone(),
            staging_id: task.staging_id.clone(), state: task.progress.state, verified_chunks: chunks,
            verified_sha256: task.progress.verified_sha256.clone(), expires_at_unix_ms: task.expires_at_unix_ms };
        checkpoint.validate().map_err(|_| CoreError::InvalidContract)?;
        Ok(Some((task, checkpoint)))
    }
    fn create(&self, checkpoint: &TransferResumeState, context: &AuthenticatedTransferContext, digest: &str,
        receiver: Option<&TransferReceiverIntent>, visibility: TaskVisibility, name: Option<&str>, _: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        assert_eq!(context, &self::context());
        assert_eq!(visibility, TaskVisibility::Private); assert!(receiver.is_none());
        assert!(checkpoint.verified_chunks.is_empty()); assert_eq!(checkpoint.state, UnifiedTransferState::Queued);
        let mut original = self.original.lock().unwrap();
        if original.is_some() { return Err(CoreError::Conflict); }
        let mut task = self::task(checkpoint.descriptor.clone());
        task.staging_id = checkpoint.staging_id.clone(); task.expires_at_unix_ms = checkpoint.expires_at_unix_ms;
        task.request_sha256 = digest.into(); task.display_name = name.map(str::to_owned);
        *original = Some((task.clone(), vec![])); self.creates.fetch_add(1, Ordering::SeqCst);
        Ok(task)
    }
    fn save(&self, identity: &UnifiedTransferIdentity, progress: &TransferSessionProgress, revision: u64,
        sent_bytes: u64, chunk: Option<&VerifiedTransferChunk>, receipt: Option<&TransferCommitReceipt>, _: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        let mut original = self.original.lock().unwrap();
        let (task, chunks) = original.as_mut().ok_or(CoreError::Conflict)?;
        if &task.descriptor.identity != identity || task.revision != revision { return Err(CoreError::Conflict); }
        progress.validate(&task.descriptor)?;
        if receipt.is_some() != (progress.state == UnifiedTransferState::Completed) { return Err(CoreError::ReceiptMismatch); }
        if let Some(chunk) = chunk { chunks.push(chunk.clone()); }
        task.progress = progress.clone(); task.revision += 1; task.sent_bytes = sent_bytes; task.receipt = receipt.cloned();
        Ok(task.clone())
    }
}
struct BytesSource { descriptor: UnifiedTransferDescriptor, bytes: Vec<u8>, reads: usize }
impl TransferSource for BytesSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot { object: self.descriptor.source.clone(), total_bytes: self.bytes.len() as u64 })
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        if object != &self.descriptor.source { return Err(CoreError::Conflict); }
        self.reads += 1;
        self.bytes.get(offset as usize..offset as usize + length as usize).map(<[u8]>::to_vec).ok_or(CoreError::SourceUnavailable)
    }
}
struct BytesSink { bytes: Vec<u8>, writes: usize, commits: usize, receipt: Option<TransferCommitReceipt>, lose_ack: bool, fail_write: bool }
impl TransferSink for BytesSink {
    fn expected_storage_owner(&self, _: &UnifiedTransferDescriptor, _: &AuthenticatedTransferContext) -> Result<String, CoreError> {
        Ok("native-owner".into())
    }
    fn write_chunk(&mut self, _: &UnifiedTransferDescriptor, _: &str, offset: u64, bytes: &[u8]) -> Result<(), CoreError> {
        if self.fail_write { return Err(CoreError::SourceUnavailable); }
        let end = offset as usize + bytes.len(); self.bytes.resize(self.bytes.len().max(end), 0);
        self.bytes[offset as usize..end].copy_from_slice(bytes); self.writes += 1; Ok(())
    }
    fn read_chunk(&mut self, _: &UnifiedTransferDescriptor, _: &str, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.bytes.get(offset as usize..offset as usize + length as usize).map(<[u8]>::to_vec).ok_or(CoreError::Integrity)
    }
    fn qualify_resume(&self, _: &UnifiedTransferDescriptor, _: &str, _: &AuthenticatedTransferContext) -> Result<(), CoreError> { Ok(()) }
    fn commit(&mut self, request: CommitRequest<'_>, context: &AuthenticatedTransferContext, _: &dyn AuthorizationGuard)
        -> Result<TransferCommitReceipt, CoreError> {
        self.commits += 1;
        let receipt = TransferCommitReceipt { identity: request.descriptor.identity.clone(), status: TransferCommitStatus::Committed,
            object: request.descriptor.sink.clone(), storage_owner: "native-owner".into(), actor: context.actor.clone(),
            size_bytes: request.descriptor.total_bytes, sha256: request.sha256.into(), receipt_id: "original-receipt".into() };
        self.receipt = Some(receipt.clone());
        if self.lose_ack { Err(CoreError::EffectUncertain) } else { Ok(receipt) }
    }
    fn lookup_receipt(&mut self, _: &UnifiedTransferDescriptor, _: &AuthenticatedTransferContext) -> Result<Option<TransferCommitReceipt>, CoreError> {
        Ok(self.receipt.clone())
    }
}
fn pipeline(direction: TransferDirection) -> (Arc<MemoryJournal>, PersistedTransferSession, Qualified, BytesSource, BytesSink) {
    let journal = Arc::new(MemoryJournal::default());
    let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
    let descriptor = descriptor(direction);
    let qualified = Qualified(context()); let now = ipc::unix_time_ms().unwrap();
    let session = PersistedTransferSession::enqueue(journal.clone(), scheduler, descriptor.clone(), context(),
        &configuration().request_sha256, None, "original-stage".into(), now + TASK_LIFETIME_MS, now,
        CoreLimits::default(), &qualified, TaskVisibility::Private, Some("native.bin")).unwrap();
    (journal, session, qualified, BytesSource { descriptor, bytes: b"content".to_vec(), reads: 0 },
        BytesSink { bytes: vec![], writes: 0, commits: 0, receipt: None, lose_ack: false, fail_write: false })
}

#[test]
fn personal_directions_run_the_original_canonical_data_engine_and_never_publish_before_verified() {
    for direction in [TransferDirection::Upload, TransferDirection::Download] {
        let (journal, mut session, guard, mut source, mut sink) = pipeline(direction);
        qualify_task(&context(), &configuration(), session.task()).unwrap();
        assert_eq!(session.task().progress.state, UnifiedTransferState::Queued);
        execution::transfer_session(&mut session, &AtomicBool::new(false), &guard, &mut source, &mut sink).unwrap();
        assert_eq!(session.task().progress.state, UnifiedTransferState::Completed);
        assert_eq!(session.task().descriptor.direction, direction);
        assert_eq!(session.task().actor, context().actor);
        assert_eq!(session.task().visibility, TaskVisibility::Private);
        assert_eq!(session.task().progress.verified_bytes, 7);
        assert_eq!(sink.bytes, b"content"); assert_eq!(sink.commits, 1);
        assert_eq!(journal.creates.load(Ordering::SeqCst), 1);
        assert_eq!(session.task().receipt.as_ref().unwrap(), sink.receipt.as_ref().unwrap());
    }
    let (_, mut session, guard, mut source, mut sink) = pipeline(TransferDirection::Upload);
    sink.fail_write = true;
    assert_eq!(execution::transfer_session(&mut session, &AtomicBool::new(false), &guard, &mut source, &mut sink), Err(CoreError::SourceUnavailable));
    assert_eq!(sink.commits, 0); assert!(sink.receipt.is_none());
}

#[test]
fn accepted_native_resume_uses_original_verified_ranges_without_new_enqueue_or_copy() {
    let (journal, mut session, guard, mut source, mut sink) = pipeline(TransferDirection::Download);
    let identity = session.task().descriptor.identity.clone(); let now = ipc::unix_time_ms().unwrap();
    session.admit(now, &guard).unwrap();
    assert!(session.transfer_next(now, Instant::now() + Duration::from_secs(30), &AtomicBool::new(false),
        &guard, &mut source, &mut sink).unwrap());
    drop(session);
    let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
    let mut resumed = PersistedTransferSession::restore(journal.clone(), scheduler, &identity, context(), now,
        CoreLimits::default(), &guard, &source, &mut sink).unwrap();
    execution::transfer_session(&mut resumed, &AtomicBool::new(false), &guard, &mut source, &mut sink).unwrap();
    assert_eq!(source.reads, 1); assert_eq!(sink.writes, 1); assert_eq!(sink.commits, 1);
    assert_eq!(journal.creates.load(Ordering::SeqCst), 1);
    assert_eq!(resumed.task().descriptor.identity, identity);
}

#[test]
fn unknown_native_commit_recovers_the_original_receipt_without_source_or_effect_replay() {
    let (journal, mut session, guard, mut source, mut sink) = pipeline(TransferDirection::Upload);
    sink.lose_ack = true;
    assert_eq!(execution::transfer_session(&mut session, &AtomicBool::new(false), &guard, &mut source, &mut sink), Err(CoreError::EffectUncertain));
    assert_eq!(session.task().progress.state, UnifiedTransferState::EffectUncertain);
    let identity = session.task().descriptor.identity.clone(); let writes = sink.writes;
    drop(session);
    source.bytes.clear();
    let recovered = PersistedTransferSession::recover_persisted_receipt(journal.as_ref(), &identity, &context(),
        ipc::unix_time_ms().unwrap(), &guard, &mut sink).unwrap().unwrap();
    assert_eq!(recovered.progress.state, UnifiedTransferState::Completed);
    assert_eq!(recovered.descriptor.identity, identity); assert_eq!(sink.commits, 1); assert_eq!(sink.writes, writes);
    assert_eq!(journal.creates.load(Ordering::SeqCst), 1);
}
