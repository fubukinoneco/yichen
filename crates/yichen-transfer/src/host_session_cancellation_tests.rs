use super::*;

#[test]
fn persisted_cancel_keeps_the_original_row_ranges_and_continuous_clock() {
    for direction in [TransferDirection::Upload, TransferDirection::Download] {
        let (mut descriptor, context, guard, scheduler) = fixture(4);
        descriptor.direction = direction;
        let journal = Arc::new(MemoryJournal::default());
        let mut source = Source { descriptor: descriptor.clone() };
        let mut sink = Sink::default();
        let mut running = session(journal.clone(), descriptor, context.clone(), &guard, scheduler);
        assert!(running.transfer_next(3, Instant::now() + Duration::from_secs(1), &AtomicBool::new(false),
            &guard, &mut source, &mut sink).unwrap());
        running.pause(true, 4).unwrap();
        let original = running.task().clone();
        let chunks = journal.chunks.lock().unwrap().clone();
        let cancelled = PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, &context, 5).unwrap();
        assert_eq!(cancelled.descriptor, original.descriptor);
        assert_eq!(cancelled.accepted_sequence, original.accepted_sequence);
        assert_eq!(cancelled.staging_id, original.staging_id);
        assert_eq!(cancelled.revision, original.revision + 1);
        assert_eq!(cancelled.progress.state, UnifiedTransferState::Cancelled);
        assert_eq!(cancelled.progress.verified_bytes, original.progress.verified_bytes);
        assert_eq!(cancelled.disconnected_at_unix_ms, Some(4));
        assert_eq!(cancelled.last_activity_at_unix_ms, original.last_activity_at_unix_ms);
        assert_eq!(*journal.chunks.lock().unwrap(), chunks);
        assert_eq!(sink.effects, 0);
        assert_eq!(PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, &context, 6),
            Err(CoreError::Conflict));
    }
}

#[test]
fn persisted_cancel_rejects_foreign_context_and_commit_or_unknown_phases() {
    let (descriptor, context, guard, scheduler) = fixture(4);
    let journal = Arc::new(MemoryJournal::default());
    let _session = session(journal.clone(), descriptor, context.clone(), &guard, scheduler);
    let original = journal.task.lock().unwrap().clone().unwrap();
    let mut foreign = context.clone(); foreign.source_id = "foreign-source".into();
    assert_eq!(PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, &foreign, 2),
        Err(CoreError::AuthorizationDenied));
    foreign = context.clone(); foreign.actor = TransferActor::LocalCaller { caller_id: "other-owner".into(), device_id: "device".into() };
    assert_eq!(PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, &foreign, 2),
        Err(CoreError::AuthorizationDenied));
    for state in [UnifiedTransferState::Committing, UnifiedTransferState::EffectUncertain,
        UnifiedTransferState::Completed, UnifiedTransferState::Failed, UnifiedTransferState::Cancelled, UnifiedTransferState::Revoked] {
        let mut changed = original.clone(); changed.progress.state = state;
        changed.progress.verified_bytes = changed.descriptor.total_bytes;
        changed.progress.verified_chunk_count = 4;
        changed.progress.verified_sha256 = Some(sha256(&[7; 4]));
        *journal.task.lock().unwrap() = Some(changed.clone());
        assert!(!PersistedTransferSession::task_can_cancel(&changed));
        assert_eq!(PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &changed, &context, 2),
            Err(CoreError::InvalidState));
        assert_eq!(journal.task.lock().unwrap().as_ref(), Some(&changed));
    }
}

#[test]
fn lost_cancel_ack_is_unknown_until_an_original_row_read_not_business_success() {
    let (descriptor, context, guard, scheduler) = fixture(4);
    let journal = Arc::new(MemoryJournal::default());
    let original = session(journal.clone(), descriptor, context.clone(), &guard, scheduler).task().clone();
    journal.lose_cancel_ack.store(true, Ordering::Release);
    assert_eq!(PersistedTransferSession::cancel_persisted_task(journal.as_ref(), &original, &context, 2),
        Err(CoreError::EffectUncertain));
    let actual = journal.task(&original.descriptor.identity).unwrap().unwrap();
    assert_eq!(actual.progress.state, UnifiedTransferState::Cancelled);
    assert_eq!(actual.revision, original.revision + 1);
    assert_eq!(actual.descriptor.identity, original.descriptor.identity);
    assert!(actual.receipt.is_none());
    assert!(PersistedTransferSession::is_persisted_cancellation_of(&actual, &original));
    let mut changed = actual;
    changed.revision += 1;
    assert!(!PersistedTransferSession::is_persisted_cancellation_of(&changed, &original));
    changed.revision -= 1;
    changed.staging_id = "unrelated-stage".into();
    assert!(!PersistedTransferSession::is_persisted_cancellation_of(&changed, &original));
}
