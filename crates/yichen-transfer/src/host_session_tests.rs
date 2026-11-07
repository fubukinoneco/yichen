use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use yichen_contracts::{
    TransferActor, TransferChecksumAlgorithm, TransferCommitStatus, TransferDirection,
    TransferObjectRef,
};

use super::*;
use crate::core::SourceSnapshot;
use crate::integrity::sha256;
use crate::scheduler::SchedulerLimits;

#[derive(Default)]
struct MemoryJournal {
    task: Mutex<Option<CanonicalTransferTask>>,
    chunks: Mutex<BTreeMap<u64, VerifiedTransferChunk>>,
    metadata_bytes: AtomicU64,
    full_restore_reads: AtomicU64,
    lose_completed_ack: AtomicBool,
    reject_completed_write: AtomicBool,
    lose_intent_ack: AtomicBool,
    lose_restore_ack: AtomicBool,
    lose_lease_ack: AtomicBool,
    lose_cancel_ack: AtomicBool,
}

impl CanonicalTaskJournal for MemoryJournal {
    fn task(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<CanonicalTransferTask>, CoreError> {
        let task = self.task.lock().unwrap().clone();
        if task
            .as_ref()
            .is_some_and(|task| task.descriptor.identity != *identity)
        {
            return Err(CoreError::Conflict);
        }
        Ok(task)
    }
    fn resume(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<Option<(CanonicalTransferTask, TransferResumeState)>, CoreError> {
        self.full_restore_reads.fetch_add(1, Ordering::Relaxed);
        self.task(identity)?
            .map(|task| {
                let checkpoint =
                    task.resume_state(self.chunks.lock().unwrap().values().cloned().collect())?;
                Ok((task, checkpoint))
            })
            .transpose()
    }
    fn create(
        &self,
        checkpoint: &TransferResumeState,
        _: &AuthenticatedTransferContext,
        request_sha256: &str,
        receiver_intent: Option<&TransferReceiverIntent>,
        visibility: TaskVisibility,
        display_name: Option<&str>,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        let mut current = self.task.lock().unwrap();
        assert!(current.is_none());
        let task = CanonicalTransferTask {
            descriptor: checkpoint.descriptor.clone(),
            actor: checkpoint.actor.clone(),
            request_sha256: request_sha256.into(),
            purpose: None,
            receiver_intent: receiver_intent.cloned(),
            receiver_acceptance: None,
            staging_id: checkpoint.staging_id.clone(),
            expires_at_unix_ms: checkpoint.expires_at_unix_ms,
            progress: TransferSessionProgress {
                state: checkpoint.state,
                verified_bytes: 0,
                verified_chunk_count: 0,
                verified_sha256: None,
            },
            visibility,
            display_name: display_name.map(str::to_owned),
            accepted_sequence: 1,
            revision: 1,
            sent_bytes: 0,
            receipt: None,
            userdata_finalization: None,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            disconnected_at_unix_ms: None,
            terminal_reason: None,
            cache_retired_at_unix_ms: None,
            last_activity_at_unix_ms: now,
        };
        *current = Some(task.clone());
        Ok(task)
    }
    fn save(
        &self,
        identity: &UnifiedTransferIdentity,
        progress: &TransferSessionProgress,
        revision: u64,
        sent_bytes: u64,
        chunk: Option<&VerifiedTransferChunk>,
        receipt: Option<&TransferCommitReceipt>,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        let mut current = self.task.lock().unwrap();
        let old = current.as_ref().ok_or(CoreError::Conflict)?;
        if old.descriptor.identity != *identity || old.revision != revision {
            return Err(CoreError::Conflict);
        }
        let mut chunks = self.chunks.lock().unwrap();
        let added = chunk.filter(|chunk| !chunks.contains_key(&chunk.offset));
        if let Some(chunk) = chunk {
            if chunks.get(&chunk.offset).is_some_and(|old| old != chunk) {
                return Err(CoreError::Conflict);
            }
        }
        super::super::task_store::validate_update(old, progress, sent_bytes, added, receipt)?;
        if progress.state == UnifiedTransferState::Completed
            && self.reject_completed_write.swap(false, Ordering::AcqRel)
        {
            return Err(CoreError::StorageUnavailable);
        }
        self.metadata_bytes.fetch_add(
            serde_json::to_vec(progress).unwrap().len() as u64
                + chunk.map_or(0, |chunk| serde_json::to_vec(chunk).unwrap().len() as u64),
            Ordering::Relaxed,
        );
        if let Some(chunk) = added {
            chunks.insert(chunk.offset, chunk.clone());
        }
        let mut next = old.clone();
        next.progress = progress.clone();
        next.revision += 1;
        next.sent_bytes = sent_bytes;
        next.receipt = receipt.cloned();
        next.updated_at_unix_ms = now;
        next.disconnected_at_unix_ms = super::super::task_store::interruption_after_progress(old, progress, added, receipt, now);
        if added.is_some() || receipt.is_some() { next.last_activity_at_unix_ms = old.last_activity_at_unix_ms.max(now); }
        *current = Some(next.clone());
        if (progress.state == UnifiedTransferState::Completed
            && self.lose_completed_ack.swap(false, Ordering::AcqRel))
            || (progress.state == UnifiedTransferState::Committing
                && self.lose_intent_ack.swap(false, Ordering::AcqRel))
            || (progress.state == UnifiedTransferState::Admitted
                && self.lose_restore_ack.swap(false, Ordering::AcqRel))
            || (progress.state == UnifiedTransferState::Cancelled
                && self.lose_cancel_ack.swap(false, Ordering::AcqRel))
        {
            return Err(CoreError::StorageUnavailable);
        }
        Ok(next)
    }
    fn renew_lease(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, expiry: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        let mut current = self.task.lock().unwrap();
        let task = current.as_mut().ok_or(CoreError::Conflict)?;
        if task.descriptor.identity != *identity || task.actor != context.actor || task.revision != revision {
            return Err(CoreError::Conflict);
        }
        if expiry <= now || expiry < task.expires_at_unix_ms { return Err(CoreError::InvalidContract); }
        if expiry != task.expires_at_unix_ms {
            task.expires_at_unix_ms = expiry;
            task.revision += 1;
            task.updated_at_unix_ms = now;
        }
        if self.lose_lease_ack.swap(false, Ordering::AcqRel) { return Err(CoreError::StorageUnavailable); }
        Ok(task.clone())
    }
    fn range_succeeded(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        let mut current = self.task.lock().unwrap();
        let task = current.as_mut().ok_or(CoreError::Conflict)?;
        if task.descriptor.identity != *identity || task.actor != context.actor || task.revision != revision {
            return Err(CoreError::Conflict);
        }
        task.disconnected_at_unix_ms = None;
        task.last_activity_at_unix_ms = task.last_activity_at_unix_ms.max(now);
        task.revision += 1;
        task.updated_at_unix_ms = now;
        Ok(task.clone())
    }
}

struct Guard(AtomicU64);
impl AuthorizationGuard for Guard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        _: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if context.connection_epoch != self.0.load(Ordering::Acquire) {
            Err(CoreError::Revoked)
        } else {
            Ok(())
        }
    }
}
struct Source {
    descriptor: UnifiedTransferDescriptor,
}
impl TransferSource for Source {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.descriptor.source.clone(),
            total_bytes: self.descriptor.total_bytes,
        })
    }
    fn read_chunk(
        &mut self,
        _: &TransferObjectRef,
        _: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        Ok(vec![7; length as usize])
    }
}
#[derive(Default)]
struct Sink {
    staging: BTreeMap<u64, Vec<u8>>,
    receipt: Option<TransferCommitReceipt>,
    effects: u32,
    staging_reads: u32,
    lookup_reads: u32,
    revoke_on_restore_read: Option<Arc<AtomicBool>>,
}
impl TransferSink for Sink {
    fn expected_storage_owner(
        &self,
        _: &UnifiedTransferDescriptor,
        _: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        Ok("real-receiver".into())
    }
    fn write_chunk(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        if self.receipt.is_some() {
            return Err(CoreError::InvalidState);
        }
        self.staging.insert(offset, bytes.into());
        Ok(())
    }
    fn read_chunk(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &str,
        offset: u64,
        _: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.staging_reads += 1;
        self.staging
            .get(&offset)
            .cloned()
            .ok_or(CoreError::StorageUnavailable)
    }
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        let bytes = self.read_chunk(descriptor, staging, offset, length)?;
        if let Some(revoked) = self.revoke_on_restore_read.take() {
            revoked.store(true, Ordering::Release);
        }
        Ok(bytes)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        if self.receipt.is_some() {
            return Err(CoreError::InvalidState);
        }
        let bytes: Vec<u8> = self.staging.values().flatten().copied().collect();
        if bytes.len() as u64 != request.descriptor.total_bytes || sha256(&bytes) != request.sha256
        {
            return Err(CoreError::Integrity);
        }
        self.effects += 1;
        let mut object = request.descriptor.sink.clone();
        object.version = "published".into();
        let receipt = TransferCommitReceipt {
            identity: request.descriptor.identity.clone(),
            status: TransferCommitStatus::Committed,
            object,
            storage_owner: "real-receiver".into(),
            actor: context.actor.clone(),
            size_bytes: bytes.len() as u64,
            sha256: request.sha256.into(),
            receipt_id: "domain-receipt".into(),
        };
        self.receipt = Some(receipt.clone());
        self.staging.clear();
        Ok(receipt)
    }
    fn lookup_receipt(
        &mut self,
        _: &UnifiedTransferDescriptor,
        _: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.lookup_reads += 1;
        Ok(self.receipt.clone())
    }
}
fn fixture(
    total: u64,
) -> (
    UnifiedTransferDescriptor,
    AuthenticatedTransferContext,
    Guard,
    SharedTransferScheduler,
) {
    let descriptor = UnifiedTransferDescriptor {
        identity: UnifiedTransferIdentity {
            protocol_version: 1,
            source_id: "source".into(),
            transfer_id: "task".into(),
            idempotency_key: "original-op".into(),
        },
        direction: TransferDirection::Download,
        source: TransferObjectRef {
            domain: "pixel.appearance".into(),
            object_id: "asset".into(),
            version: "original".into(),
            binding_generation: 1,
        },
        sink: TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: "actual-destination".into(),
            version: "prepared".into(),
            binding_generation: 1,
        },
        total_bytes: total,
        chunk_bytes: 1,
        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
        expected_sha256: None,
    };
    let context = AuthenticatedTransferContext {
        source_id: "source".into(),
        actor: TransferActor::ServerMember {
            member_id: "account".into(),
            device_id: "native-device".into(),
        },
        session_binding: "session".into(),
        connection_epoch: 1,
    };
    (
        descriptor,
        context,
        Guard(AtomicU64::new(1)),
        SharedTransferScheduler::new(SchedulerLimits::default()).unwrap(),
    )
}
fn session(
    journal: Arc<MemoryJournal>,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    guard: &Guard,
    scheduler: SharedTransferScheduler,
) -> PersistedTransferSession {
    let mut session = PersistedTransferSession::enqueue(
        journal,
        scheduler,
        descriptor,
        context,
        &sha256(b"original-native-request"),
        None,
        "stage".into(),
        100,
        1,
        CoreLimits::default(),
        guard,
        TaskVisibility::Shared,
        Some("visible only after domain filtering"),
    )
    .unwrap();
    session.admit(2, guard).unwrap();
    session
}
fn feed(
    session: &mut PersistedTransferSession,
    source: &mut Source,
    sink: &mut Sink,
    guard: &Guard,
) {
    while session
        .transfer_next(
            3,
            Instant::now() + Duration::from_secs(1),
            &AtomicBool::new(false),
            guard,
            source,
            sink,
        )
        .unwrap()
    {}
}

struct JournalPhaseGuard<'a> {
    current: &'a Guard,
    journal: Arc<MemoryJournal>,
    revoked: Arc<AtomicBool>,
}

#[test]
fn active_rebind_retains_progress_and_paused_restore_keeps_its_existing_phase() {
    for state in [UnifiedTransferState::Transferring, UnifiedTransferState::Paused, UnifiedTransferState::Disconnected] {
        let (descriptor, context, current, scheduler) = fixture(2);
        let journal = Arc::new(MemoryJournal::default());
        let mut original = session(journal.clone(), descriptor.clone(), context.clone(), &current, scheduler.clone());
        let mut sink = Sink::default();
        original.receive_chunk("original", 0, &[7], &sha256(&[7]), 3,
            Instant::now() + Duration::from_secs(1), &AtomicBool::new(false), &current, &mut sink).unwrap();
        if state != UnifiedTransferState::Transferring { original.pause(state == UnifiedTransferState::Disconnected, 4).unwrap(); }
        let before = original.task().clone();
        let scheduling = scheduler.snapshot().unwrap();
        let stale = context.clone();
        let mut fresh = context;
        fresh.session_binding = "new-same-device-session".into();
        fresh.connection_epoch += 1;
        current.0.store(fresh.connection_epoch, Ordering::Release);
        let guard = JournalPhaseGuard { current: &current, journal: journal.clone(), revoked: Arc::new(AtomicBool::new(false)) };
        assert_eq!(guard.authorize(&stale, &descriptor, AuthorizationPoint::Resume), Err(CoreError::Revoked));
        let restored = PersistedTransferSession::restore(journal.clone(), scheduler.clone(), &descriptor.identity,
            fresh, 5, CoreLimits::default(), &guard, &Source { descriptor: descriptor.clone() }, &mut sink).unwrap();
        assert_eq!(restored.task().progress.state, if state == UnifiedTransferState::Transferring { state } else { UnifiedTransferState::Admitted });
        assert_eq!(restored.task().progress.verified_bytes, before.progress.verified_bytes);
        assert_eq!(restored.checkpoint().verified_chunks.len(), 1);
        assert_eq!(restored.task().descriptor, before.descriptor);
        assert_eq!(restored.task().request_sha256, before.request_sha256);
        assert_eq!(restored.task().accepted_sequence, before.accepted_sequence);
        assert_eq!(restored.task().disconnected_at_unix_ms, before.disconnected_at_unix_ms);
        assert_eq!(restored.task().last_activity_at_unix_ms, before.last_activity_at_unix_ms);
        assert_eq!(sink.staging_reads, 1);
        assert_eq!((sink.effects, sink.lookup_reads), (0, 0));
        assert_eq!(scheduler.snapshot().unwrap(), scheduling, "rebind never admits a new scheduler task");
    }
}

#[test]
fn technical_lease_keeps_live_checkpoint_and_original_request_consistent_without_clearing_loss() {
    let (descriptor, context, guard, scheduler) = fixture(2);
    let journal = Arc::new(MemoryJournal::default());
    let mut original = session(journal.clone(), descriptor.clone(), context.clone(), &guard, scheduler.clone());
    original.pause(true, 4).unwrap();
    let first_loss = original.task().disconnected_at_unix_ms;
    let request = original.task().request_sha256.clone();
    let old_ticket_expiry = 90;
    original.renew_technical_lease(300, 101, &guard).unwrap();
    assert_eq!(original.task().expires_at_unix_ms, 300);
    assert_eq!(original.checkpoint().expires_at_unix_ms, 300);
    assert_eq!(journal.resume(&descriptor.identity).unwrap().unwrap().1.expires_at_unix_ms, 300);
    assert_eq!(original.task().descriptor, descriptor);
    assert_eq!(original.task().request_sha256, request);
    assert_eq!(original.task().disconnected_at_unix_ms, first_loss);
    assert!(old_ticket_expiry < 101, "renewal does not alter an already issued ticket");
    let phase = JournalPhaseGuard { current: &guard, journal: journal.clone(), revoked: Arc::new(AtomicBool::new(false)) };
    assert_eq!(phase.authorize(&context, &descriptor, AuthorizationPoint::ReadSource), Err(CoreError::InvalidState));
    let mut sink = Sink::default();
    let restored = PersistedTransferSession::restore(journal.clone(), scheduler, &descriptor.identity,
        context, 102, CoreLimits::default(), &phase, &Source { descriptor: descriptor.clone() }, &mut sink).unwrap();
    assert_eq!(restored.task().expires_at_unix_ms, 300);
    assert_eq!(restored.task().disconnected_at_unix_ms, first_loss, "fresh Resume acceptance is not progress");
    assert_eq!(restored.task().last_activity_at_unix_ms, 1);
    guard.0.store(2, Ordering::Release);
    let mut restored = restored;
    assert_eq!(restored.renew_technical_lease(400, 103, &guard), Err(CoreError::Revoked));
    assert_eq!(restored.task().expires_at_unix_ms, 300);
    guard.0.store(1, Ordering::Release);
    journal.lose_lease_ack.store(true, Ordering::Release);
    assert_eq!(restored.renew_technical_lease(400, 104, &guard), Err(CoreError::StorageUnavailable));
    assert_eq!(journal.task(&descriptor.identity).unwrap().unwrap().expires_at_unix_ms, 400);
    assert_eq!(restored.checkpoint().expires_at_unix_ms, 400);
    assert_eq!(restored.receive_chunk("original", 0, &[7], &sha256(&[7]), 105,
        Instant::now() + Duration::from_secs(1), &AtomicBool::new(false), &guard, &mut sink), Err(CoreError::Conflict));
    assert!(sink.staging.is_empty(), "unknown lease ACK requires original journal recovery before IO");
}
impl AuthorizationGuard for JournalPhaseGuard<'_> {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        self.current.authorize(context, descriptor, point)?;
        if self.revoked.load(Ordering::Acquire) { return Err(CoreError::Revoked); }
        let task = self.journal.task(&descriptor.identity)?.ok_or(CoreError::Conflict)?;
        if task.actor != context.actor || task.descriptor != *descriptor { return Err(CoreError::Conflict); }
        if matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
            && point != AuthorizationPoint::Resume {
            return Err(CoreError::InvalidState);
        }
        Ok(())
    }
}

#[test]
fn paused_restore_rechecks_only_saved_ranges_and_denies_revocation_during_read() {
    for failure in [None, Some(CoreError::Revoked), Some(CoreError::Integrity)] {
        let (mut descriptor, context, current, scheduler) = fixture(2);
        descriptor.direction = TransferDirection::Upload;
        let identity = descriptor.identity.clone();
        let journal = Arc::new(MemoryJournal::default());
        let mut original = session(journal.clone(), descriptor.clone(), context.clone(), &current, scheduler.clone());
        let mut sink = Sink::default();
        original.receive_chunk("original", 0, &[7], &sha256(&[7]), 3,
            Instant::now() + Duration::from_secs(1), &AtomicBool::new(false), &current, &mut sink).unwrap();
        let mut progress = original.task().progress.clone();
        progress.state = UnifiedTransferState::Paused;
        let paused = journal.save(&identity, &progress, original.task().revision, 0, None, None, 4).unwrap();
        let guard = JournalPhaseGuard { current: &current, journal: journal.clone(), revoked: Arc::new(AtomicBool::new(false)) };
        for point in [AuthorizationPoint::Verify, AuthorizationPoint::ReadSource, AuthorizationPoint::WriteStaging, AuthorizationPoint::Commit] {
            assert_eq!(guard.authorize(&context, &descriptor, point), Err(CoreError::InvalidState));
        }
        if failure == Some(CoreError::Revoked) { sink.revoke_on_restore_read = Some(guard.revoked.clone()); }
        if failure == Some(CoreError::Integrity) { sink.staging.insert(0, vec![8]); }
        let metadata = journal.metadata_bytes.load(Ordering::Relaxed);
        let scheduling = scheduler.snapshot().unwrap();
        let result = PersistedTransferSession::restore(journal.clone(), scheduler.clone(), &identity,
            context.clone(), 5, CoreLimits::default(), &guard, &Source { descriptor }, &mut sink);
        if let Some(error) = failure {
            assert!(matches!(result, Err(actual) if actual == error));
            assert_eq!(journal.task(&identity).unwrap().unwrap(), paused, "failed recovery does not advance the original task");
            assert_eq!(journal.metadata_bytes.load(Ordering::Relaxed), metadata, "no save before range authorization and hash");
        } else {
            let restored = result.unwrap();
            assert_eq!(restored.task().progress.state, UnifiedTransferState::Admitted);
            assert_eq!(restored.task().revision, paused.revision + 1);
            assert_eq!(restored.task().progress.verified_bytes, 1);
            assert_eq!(restored.task().descriptor, paused.descriptor);
            assert_eq!(restored.task().accepted_sequence, paused.accepted_sequence);
            assert!(restored.task().receipt.is_none());
        }
        assert_eq!(sink.staging_reads, 1, "only the one saved chunk, not the missing range, is read");
        assert_eq!((sink.effects, sink.lookup_reads), (0, 0));
        assert_eq!(scheduler.snapshot().unwrap(), scheduling);
    }
}

#[test]
fn admitted_restore_ack_loss_rechecks_original_ranges_without_effect_or_reservation() {
    let (mut descriptor, context, guard, scheduler) = fixture(2);
    descriptor.direction = TransferDirection::Upload;
    let identity = descriptor.identity.clone();
    let journal = Arc::new(MemoryJournal::default());
    let mut original = session(journal.clone(), descriptor.clone(), context.clone(), &guard, scheduler.clone());
    let mut sink = Sink::default();
    original.receive_chunk("original", 0, &[7], &sha256(&[7]), 3,
        Instant::now() + Duration::from_secs(1), &AtomicBool::new(false), &guard, &mut sink).unwrap();
    let mut paused = original.task().progress.clone();
    paused.state = UnifiedTransferState::Paused;
    let paused = journal.save(&identity, &paused, original.task().revision, 0, None, None, 4).unwrap();
    let source = Source { descriptor };
    let before_scheduler = scheduler.snapshot().unwrap();
    let phase = JournalPhaseGuard { current: &guard, journal: journal.clone(), revoked: Arc::new(AtomicBool::new(false)) };
    journal.lose_restore_ack.store(true, Ordering::Release);
    assert!(matches!(PersistedTransferSession::restore(journal.clone(), scheduler.clone(), &identity,
        context.clone(), 5, CoreLimits::default(), &phase, &source, &mut sink), Err(CoreError::StorageUnavailable)));
    let accepted = journal.task(&identity).unwrap().unwrap();
    assert_eq!(accepted.progress.state, UnifiedTransferState::Admitted);
    assert_eq!(accepted.revision, paused.revision + 1);
    assert!(original.task().revision < accepted.revision, "unknown ACK must not imply the old cache was rebuilt");
    let restored = PersistedTransferSession::restore(journal.clone(), scheduler.clone(), &identity,
        context.clone(), 6, CoreLimits::default(), &phase, &source, &mut sink).unwrap();
    assert_eq!(restored.task().descriptor, accepted.descriptor);
    assert_eq!(restored.task().accepted_sequence, accepted.accepted_sequence);
    assert_eq!(restored.task().progress, accepted.progress);
    assert_eq!(restored.task().staging_id, accepted.staging_id);
    assert!(restored.task().receipt.is_none());
    assert_eq!(sink.staging_reads, 2, "both attempts check the original saved range");
    assert_eq!(sink.effects, 0);
    assert_eq!(sink.lookup_reads, 0);
    assert_eq!(scheduler.snapshot().unwrap(), before_scheduler);
    let current = journal.task(&identity).unwrap().unwrap();
    guard.0.store(2, Ordering::Release);
    assert!(matches!(PersistedTransferSession::restore(journal.clone(), scheduler, &identity,
        context, 7, CoreLimits::default(), &phase, &source, &mut sink), Err(CoreError::Revoked)));
    assert_eq!(journal.task(&identity).unwrap().unwrap(), current, "current authorization still fences restoration");
    assert_eq!(sink.staging_reads, 2);
}

#[test]
fn chunk_journal_bytes_grow_linearly_without_full_checkpoint_reads() {
    let run = |count| {
        let (descriptor, context, guard, scheduler) = fixture(count);
        let journal = Arc::new(MemoryJournal::default());
        let mut source = Source {
            descriptor: descriptor.clone(),
        };
        let mut sink = Sink::default();
        let mut session = session(journal.clone(), descriptor, context, &guard, scheduler);
        feed(&mut session, &mut source, &mut sink, &guard);
        assert_eq!(journal.full_restore_reads.load(Ordering::Relaxed), 0);
        assert_eq!(journal.chunks.lock().unwrap().len(), count as usize);
        assert_eq!(session.task.progress.verified_bytes, count);
        let before = journal.metadata_bytes.load(Ordering::Relaxed);
        assert_eq!(
            session
                .receive_chunk(
                    "original",
                    0,
                    &[7],
                    &sha256(&[7]),
                    3,
                    Instant::now() + Duration::from_secs(1),
                    &AtomicBool::new(false),
                    &guard,
                    &mut sink
                )
                .unwrap(),
            ChunkAcceptance::Duplicate
        );
        assert_eq!(journal.metadata_bytes.load(Ordering::Relaxed), before);
        before
    };
    let n = run(1024);
    let doubled = run(2048);
    assert!(
        doubled > n * 19 / 10 && doubled < n * 21 / 10,
        "{n} -> {doubled}"
    );
}

#[test]
fn completion_ack_loss_queries_original_receipt_after_staging_disappears_and_expiry() {
    for lose_after_write in [false, true] {
        let (descriptor, context, guard, scheduler) = fixture(8);
        let identity = descriptor.identity.clone();
        let journal = Arc::new(MemoryJournal::default());
        let mut source = Source {
            descriptor: descriptor.clone(),
        };
        let mut sink = Sink::default();
        let mut session = session(
            journal.clone(),
            descriptor,
            context.clone(),
            &guard,
            scheduler,
        );
        feed(&mut session, &mut source, &mut sink, &guard);
        session
            .verify(&sha256(&[7; 8]), 4, &guard, &source, &mut sink)
            .unwrap();
        if lose_after_write {
            journal.lose_completed_ack.store(true, Ordering::Release);
        } else {
            journal
                .reject_completed_write
                .store(true, Ordering::Release);
        }
        assert_eq!(
            session.commit(5, &guard, &source, &mut sink),
            Err(CoreError::EffectUncertain)
        );
        assert!(sink.staging.is_empty());
        assert_eq!(sink.effects, 1);
        // A real effect receipt remains historical even if the source now changes.
        source.descriptor.source.version = "changed-after-acceptance".into();
        let before_reads = sink.staging_reads;
        let restored = PersistedTransferSession::recover_persisted_receipt(
            journal.as_ref(),
            &identity,
            &context,
            1000,
            &guard,
            &mut sink,
        )
        .unwrap()
        .unwrap();
        assert_eq!(restored.progress.state, UnifiedTransferState::Completed);
        assert_eq!(sink.staging_reads, before_reads);
        assert_eq!(sink.effects, 1);
        assert_eq!(journal.full_restore_reads.load(Ordering::Relaxed), 0);
        assert_eq!(sink.lookup_reads, u32::from(!lose_after_write));
    }
}

#[test]
fn lost_commit_intent_ack_never_enters_domain_and_missing_receipt_never_replays() {
    let (descriptor, context, guard, scheduler) = fixture(4);
    let identity = descriptor.identity.clone();
    let journal = Arc::new(MemoryJournal::default());
    let mut source = Source {
        descriptor: descriptor.clone(),
    };
    let mut sink = Sink::default();
    let mut session = session(
        journal.clone(),
        descriptor,
        context.clone(),
        &guard,
        scheduler,
    );
    feed(&mut session, &mut source, &mut sink, &guard);
    session
        .verify(&sha256(&[7; 4]), 4, &guard, &source, &mut sink)
        .unwrap();
    journal.lose_intent_ack.store(true, Ordering::Release);
    assert_eq!(
        session.commit(5, &guard, &source, &mut sink),
        Err(CoreError::EffectUncertain)
    );
    assert_eq!(sink.effects, 0);
    assert_eq!(
        journal.task(&identity).unwrap().unwrap().progress.state,
        UnifiedTransferState::Committing
    );
    assert!(
        PersistedTransferSession::recover_persisted_receipt(
            journal.as_ref(),
            &identity,
            &context,
            1000,
            &guard,
            &mut sink
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(sink.effects, 0);
    assert_eq!(sink.lookup_reads, 1);
    assert_eq!(
        session.commit(6, &guard, &source, &mut sink),
        Err(CoreError::Conflict)
    );
}

#[test]
fn cancellation_and_epoch_change_fence_stale_verifying_worker_before_effect() {
    for change_epoch in [false, true] {
        let (descriptor, context, guard, scheduler) = fixture(4);
        let identity = descriptor.identity.clone();
        let journal = Arc::new(MemoryJournal::default());
        let mut source = Source {
            descriptor: descriptor.clone(),
        };
        let mut sink = Sink::default();
        let mut session = session(journal.clone(), descriptor, context, &guard, scheduler);
        feed(&mut session, &mut source, &mut sink, &guard);
        session
            .verify(&sha256(&[7; 4]), 4, &guard, &source, &mut sink)
            .unwrap();
        let expected = if change_epoch {
            guard.0.store(2, Ordering::Release);
            CoreError::Revoked
        } else {
            let task = journal.task(&identity).unwrap().unwrap();
            PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &task, &session.context, 5).unwrap();
            CoreError::Conflict
        };
        assert_eq!(session.commit(6, &guard, &source, &mut sink), Err(expected));
        assert_eq!(sink.effects, 0);
    }
}

#[path = "host_session_cancellation_tests.rs"]
mod cancellation_tests;

#[test]
fn original_verifying_restore_rechecks_staging_and_never_dispatches_a_committing_intent() {
    let (mut descriptor, context, guard, scheduler) = fixture(4);
    descriptor.direction = TransferDirection::Upload;
    let identity = descriptor.identity.clone();
    let journal = Arc::new(MemoryJournal::default());
    let mut source = Source { descriptor: descriptor.clone() };
    let mut sink = Sink::default();
    let mut original = session(journal.clone(), descriptor.clone(), context.clone(), &guard, scheduler.clone());
    feed(&mut original, &mut source, &mut sink, &guard);
    original.verify_received(4, &guard, &source, &mut sink).unwrap();
    assert_eq!(journal.task(&identity).unwrap().unwrap().progress.state, UnifiedTransferState::Verifying);
    drop(original);
    sink.staging_reads = 0;
    let mut recovered = PersistedTransferSession::restore(journal.clone(), scheduler.clone(), &identity,
        context.clone(), 5, CoreLimits::default(), &guard, &source, &mut sink).unwrap();
    assert_eq!(sink.staging_reads, 4, "restore checks original durable chunks");
    recovered.verify_received(6, &guard, &source, &mut sink).unwrap();
    assert_eq!(sink.staging_reads, 8, "final verification reads actual staging once again");
    assert_eq!(sink.effects, 0);
    let task = journal.task(&identity).unwrap().unwrap();
    let mut intent = task.progress.clone();
    intent.state = UnifiedTransferState::Committing;
    journal.save(&identity, &intent, task.revision, task.sent_bytes, None, None, 7).unwrap();
    assert_eq!(recovered.commit(8, &guard, &source, &mut sink), Err(CoreError::Conflict));
    assert_eq!(sink.effects, 0);
    let mut unknown = PersistedTransferSession::restore(journal, scheduler, &identity,
        context, 8, CoreLimits::default(), &guard, &source, &mut sink).unwrap();
    assert_eq!(unknown.task().progress.state, UnifiedTransferState::EffectUncertain);
    assert_eq!(unknown.verify_received(9, &guard, &source, &mut sink), Err(CoreError::InvalidState));
    assert_eq!(sink.effects, 0);
}

#[test]
fn two_rehydrated_workers_compete_on_one_commit_revision() {
    let (descriptor, context, guard, scheduler) = fixture(4);
    let identity = descriptor.identity.clone();
    let journal = Arc::new(MemoryJournal::default());
    let mut source = Source {
        descriptor: descriptor.clone(),
    };
    let mut sink = Sink::default();
    let mut original = session(
        journal.clone(),
        descriptor.clone(),
        context.clone(),
        &guard,
        scheduler.clone(),
    );
    feed(&mut original, &mut source, &mut sink, &guard);
    original
        .verify(&sha256(&[7; 4]), 4, &guard, &source, &mut sink)
        .unwrap();
    let (task, checkpoint) = journal.resume(&identity).unwrap().unwrap();
    let mut core = TransferSession::restore(
        checkpoint,
        descriptor,
        context.clone(),
        5,
        CoreLimits::default(),
        &guard,
        &source,
        &mut sink,
    )
    .unwrap();
    core.verify(&sha256(&[7; 4]), 5, &guard, &source, &mut sink)
        .unwrap();
    let mut other = PersistedTransferSession {
        core,
        task,
        journal: journal.clone(),
        scheduler,
        context,
        stale: false,
    };
    original.commit(6, &guard, &source, &mut sink).unwrap();
    assert_eq!(
        other.commit(6, &guard, &source, &mut sink),
        Err(CoreError::Conflict)
    );
    assert_eq!(sink.effects, 1);
}
