use super::*;
use yichen_transfer::scheduler::{ScheduledTransfer, SchedulerLimits, TrafficClass};

#[test]
fn native_cancel_eligibility_is_original_private_and_pre_effect_for_both_directions() {
    for direction in [TransferDirection::Upload, TransferDirection::Download] {
        let original = task(descriptor(direction));
        for state in [UnifiedTransferState::Queued, UnifiedTransferState::Admitted, UnifiedTransferState::Transferring,
            UnifiedTransferState::Verifying, UnifiedTransferState::Paused, UnifiedTransferState::Disconnected] {
            let mut current = original.clone(); current.progress.state = state;
            assert!(cancellation::can_cancel(&context(), &current));
        }
        for state in [UnifiedTransferState::Committing, UnifiedTransferState::EffectUncertain, UnifiedTransferState::Completed,
            UnifiedTransferState::Cancelled, UnifiedTransferState::Failed, UnifiedTransferState::Revoked] {
            let mut current = original.clone(); current.progress.state = state;
            assert!(!cancellation::can_cancel(&context(), &current));
        }
        let mut changed = original.clone(); changed.visibility = TaskVisibility::Shared;
        assert!(!cancellation::can_cancel(&context(), &changed));
        changed = original.clone(); changed.actor = TransferActor::ServerMember { member_id: "native-owner".into(), device_id: "native-device".into() };
        assert!(!cancellation::can_cancel(&context(), &changed));
        changed = original.clone(); changed.descriptor.direction = TransferDirection::LocalCopy;
        assert!(!cancellation::can_cancel(&context(), &changed));
        changed = original.clone(); changed.descriptor.identity.source_id = "foreign-source".into();
        assert!(!cancellation::can_cancel(&context(), &changed));
        changed = original.clone(); changed.actor = TransferActor::LocalCaller { caller_id: "native-owner".into(), device_id: "foreign-device".into() };
        assert!(!cancellation::can_cancel(&context(), &changed));
        changed = original; changed.progress.state = UnifiedTransferState::Cancelled;
        for point in [AuthorizationPoint::Admit, AuthorizationPoint::ReadSource, AuthorizationPoint::WriteStaging,
            AuthorizationPoint::Resume, AuthorizationPoint::Verify, AuthorizationPoint::Commit] {
            assert_eq!(guard::qualify_phase(Some(&changed), false, point, 1), Err(CoreError::InvalidState));
        }
    }
}

struct CurrentJournalGuard(Arc<MemoryJournal>);
impl AuthorizationGuard for CurrentJournalGuard {
    fn authorize(&self, current: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        if current != &context() { return Err(CoreError::AuthorizationDenied); }
        let original = self.0.task(&descriptor.identity)?.ok_or(CoreError::Conflict)?;
        qualify_task(current, &configuration(), &original)?;
        guard::qualify_phase(Some(&original), false, point, ipc::unix_time_ms().unwrap())
    }
}

#[test]
fn native_cancel_wait_withdraws_only_its_quantum_and_retains_the_actual_worker_tail() {
    let (journal, mut original, _, mut source, mut sink) = pipeline(TransferDirection::Download);
    let guard = CurrentJournalGuard(journal.clone());
    original.admit(ipc::unix_time_ms().unwrap(), &guard).unwrap();
    drop(original);
    let scheduler = SharedTransferScheduler::new(SchedulerLimits::default()).unwrap();
    // Rehydrate the original row. A same-principal active quantum below prevents
    // its next chunk from entering body IO.
    let mut session = PersistedTransferSession::restore(journal.clone(), scheduler.clone(), &configuration().identity,
        context(), ipc::unix_time_ms().unwrap(), CoreLimits::default(), &guard, &source, &mut sink).unwrap();
    let blocker = scheduler.acquire(ScheduledTransfer { transfer_id: "other-original-task".into(), source_id: context().source_id,
        principal_id: "native-owner".into(), class: TrafficClass::Bulk, quantum_bytes: 65_536 },
        Instant::now() + Duration::from_secs(3), &AtomicBool::new(false)).unwrap();
    let clients = FileTransferClients::default();
    let entry = Arc::new(ClientEntry { operation_id: "original-operation".into(), input: None,
        configuration: Mutex::new(Some(ClientConfiguration::Owner(configuration()))), execution: Mutex::new(Execution::default()),
        running: AtomicBool::new(false), cancelled: Arc::new(AtomicBool::new(false)) });
    let tail = clients.acquire(&entry).unwrap();
    let flag = entry.cancelled.clone();
    let worker = std::thread::spawn(move || {
        let result = session.transfer_next(ipc::unix_time_ms().unwrap(), Instant::now() + Duration::from_secs(3),
            &flag, &guard, &mut source, &mut sink);
        (result, source.reads, sink.writes, sink.commits)
    });
    let until = Instant::now() + Duration::from_secs(2);
    while scheduler.snapshot().unwrap().ready_and_active_quanta != 2 {
        assert!(Instant::now() < until, "original waiting quantum did not arrive");
        std::thread::sleep(Duration::from_millis(1));
    }
    let original = journal.task(&configuration().identity).unwrap().unwrap();
    PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, &context(), ipc::unix_time_ms().unwrap()).unwrap();
    cancellation::signal(&entry).unwrap();
    assert!(entry.running.load(Ordering::Acquire));
    assert_eq!(clients.0.running.load(Ordering::Acquire), 1, "a cancel signal cannot drop the original lease");
    let (result, reads, writes, commits) = worker.join().unwrap();
    assert_eq!(result, Err(CoreError::SourceUnavailable));
    assert_eq!((reads, writes, commits), (0, 0, 0));
    assert!(entry.running.load(Ordering::Acquire), "the actual join is followed by the existing tail reaper");
    *tail.outcome.lock().unwrap() = Some(Ok(TurnOutcome::Terminal));
    drop(tail);
    assert!(!entry.running.load(Ordering::Acquire));
    assert_eq!(clients.0.running.load(Ordering::Acquire), 0);
    assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 1, "the unrelated active quantum is not cancelled");
    drop(blocker);
    assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
}

struct CancelDuringRead {
    original: BytesSource,
    journal: Arc<MemoryJournal>,
    signal: Arc<AtomicBool>,
}
impl TransferSource for CancelDuringRead {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> { self.original.describe() }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        let bytes = self.original.read_chunk(object, offset, length)?;
        let task = self.journal.task(&self.original.descriptor.identity)?.ok_or(CoreError::Conflict)?;
        PersistedTransferSession::cancel_persisted_task(self.journal.as_ref(), &task, &context(), ipc::unix_time_ms().unwrap())?;
        self.signal.store(true, Ordering::Release);
        Ok(bytes)
    }
}

#[test]
fn native_cancel_during_entered_source_io_fences_the_next_write_without_claiming_a_hard_stop() {
    let (journal, mut session, _, source, mut sink) = pipeline(TransferDirection::Upload);
    let signal = Arc::new(AtomicBool::new(false));
    let mut source = CancelDuringRead { original: source, journal: journal.clone(), signal: signal.clone() };
    let guard = CurrentJournalGuard(journal.clone());
    assert_eq!(execution::transfer_session(&mut session, &signal, &guard, &mut source, &mut sink), Err(CoreError::InvalidState));
    assert_eq!(source.original.reads, 1, "the already entered read returns normally");
    assert_eq!(sink.writes, 0); assert_eq!(sink.commits, 0);
    let cancelled = journal.task(&configuration().identity).unwrap().unwrap();
    assert_eq!(cancelled.progress.state, UnifiedTransferState::Cancelled);
    assert_eq!(cancelled.progress.verified_bytes, 0);
    assert!(cancelled.receipt.is_none());
}
