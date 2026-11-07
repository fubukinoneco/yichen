use super::*;

pub(super) fn run(owner: Arc<Owner>, configuration: &Configuration, lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    guard: Arc<guard::Guard>, cancelled: &AtomicBool, mut io: Io) -> Result<TurnOutcome, RunError> {
    let result = transfer_session(&mut io.session, cancelled, guard.as_ref(), &mut io.source, &mut io.sink);
    // Close body handles outside all task/registry locks. Only the real
    // canonical lease remains held by the registered worker's actual join.
    drop(io);
    finish(&owner, configuration, &lease, result)
}

pub(super) fn transfer_session(session: &mut PersistedTransferSession, cancelled: &AtomicBool, guard: &dyn AuthorizationGuard,
    source: &mut dyn TransferSource, sink: &mut dyn TransferSink) -> Result<(), CoreError> {
        if matches!(session.task().progress.state, UnifiedTransferState::Queued
            | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected) {
            session.admit(now()?, guard)?;
        }
        loop {
            if cancelled.load(Ordering::Acquire) { return Err(CoreError::InvalidState); }
            let deadline = Instant::now() + Duration::from_secs(30);
            let next = session.transfer_next(now()?, deadline, cancelled, guard, source, sink);
            if matches!(next, Err(CoreError::SourceUnavailable)) && Instant::now() >= deadline {
                return Err(CoreError::StorageUnavailable);
            }
            if !next? { break; }
            if session.task().expires_at_unix_ms.saturating_sub(now()?) <= TASK_LIFETIME_MS / 2 {
                session.renew_technical_lease(now()?.saturating_add(TASK_LIFETIME_MS), now()?, guard)?;
            }
        }
        if cancelled.load(Ordering::Acquire) { return Err(CoreError::InvalidState); }
        session.verify_received(now()?, guard, source, sink)?;
        if cancelled.load(Ordering::Acquire) { return Err(CoreError::InvalidState); }
        session.commit(now()?, guard, source, sink)?;
        Ok(())
}

pub(in super::super) fn resume(app: &AppHandle, configuration: &Configuration, continuation: SourceWorkContinuation,
    tail: &WorkerTail, cancelled: &AtomicBool)
    -> Result<TurnOutcome, RunError> {
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let owner = Owner::for_scope(app, scope)?;
    let task = owner.task(configuration).map_err(RunError::core)?;
    if terminal(task.progress.state) && task.progress.state != UnifiedTransferState::Cancelled { return Ok(TurnOutcome::Terminal); }
    if task.progress.state == UnifiedTransferState::Paused { return Err("transfer.paused".into()); }
    let lease = Arc::new(Mutex::new(owner.worker_lease(&configuration.identity).map_err(RunError::core)?));
    let mut retained = tail.0.lock().map_err(|_| "transfer.storage_unavailable")?;
    if retained.is_some() { return Err("transfer.conflict".into()); }
    *retained = Some(lease.clone());
    drop(retained);
    continuation.bind(&owner.scope, &configuration.identity)?;
    let original = owner.task(configuration).map_err(RunError::core)?;
    if original.progress.state == UnifiedTransferState::Cancelled {
        return cancellation::retire(&owner, configuration, &original, &lease);
    }
    if terminal(original.progress.state) { return Ok(TurnOutcome::Terminal); }
    if receipt_only(&original) {
        let guard = guard::Guard::new(owner.clone(), configuration.clone(), original.descriptor.clone(),
            lease.clone(), continuation, None, false);
        return recover(&owner, original, guard).map_err(RunError::core);
    }
    let result = restore(&owner, configuration, lease.clone(), continuation);
    match result {
        Ok((guard, io)) => run(owner, configuration, lease, guard, cancelled, io),
        Err(error) => finish(&owner, configuration, &lease, Err(error)),
    }
}

fn restore(owner: &Arc<Owner>, configuration: &Configuration, lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    continuation: SourceWorkContinuation) -> Result<(Arc<guard::Guard>, Io), CoreError> {
    let task = owner.task(configuration)?;
    if now()? >= task.expires_at_unix_ms { return Err(CoreError::Expired); }
    if receipt_only(&task) { return Err(CoreError::EffectUncertain); }
    qualify_preparation(owner, &task).map_err(native_file_error)?;
    let source = match task.descriptor.direction {
        TransferDirection::Upload => owner.domain.manager.reopen_selected_file_source(&owner.domain.actor,
            &configuration.identity.idempotency_key, FileTransferLimits::default(), now()?),
        TransferDirection::Download => {
            let checkpoint = owner.domain.manager.lookup_published_source_checkpoint(&owner.domain.actor, &owner.context,
                &task.descriptor, &task.request_sha256).map_err(native_file_error)?;
            owner.domain.manager.reopen_published_file_source(&owner.domain.actor, &owner.context,
                &checkpoint, FileTransferLimits::default(), now()?)
        }
        _ => return Err(CoreError::AuthorizationDenied),
    }.map_err(native_file_error)?;
    source.qualify_native_owner_read(&task.descriptor.source).map_err(native_file_error)?;
    let source = SharedSource::new(source);
    let guard = guard::Guard::new(owner.clone(), configuration.clone(), task.descriptor.clone(), lease,
        continuation, Some(source.clone()), false);
    let mut sink = match task.descriptor.direction {
        TransferDirection::Upload => owner.domain.manager.resume_transfer_sink(&owner.domain.actor, &task.staging_id, &task.descriptor),
        TransferDirection::Download => owner.domain.manager.resume_download_receiver(&owner.domain.actor, &task.staging_id,
            &task.descriptor, &owner.context, guard.clone()),
        _ => return Err(CoreError::AuthorizationDenied),
    }.map_err(native_file_error)?;
    let session = PersistedTransferSession::restore(owner.journal.clone(), owner.scheduler.clone(), &configuration.identity,
        owner.context.clone(), now()?, CoreLimits::default(), guard.as_ref(), &source, &mut sink)?;
    Ok((guard, Io { session, source, sink }))
}

// Discovery admits only our original durable preparations, not every private
// file-looking task created by a different personal producer.
pub(super) fn qualify_preparation(owner: &Owner, task: &CanonicalTransferTask) -> Result<(), FileError> {
    let operation = &task.descriptor.identity.idempotency_key;
    match task.descriptor.direction {
        TransferDirection::Upload => {
            let preparation = owner.domain.manager.lookup_upload_preparation(&owner.domain.actor, operation)?;
            let selected = owner.domain.manager.lookup_selected_file_source_preparation(&owner.domain.actor, operation)?;
            if preparation.source.identity != task.descriptor.identity || preparation.source.actor != task.actor
                || preparation.source.request_sha256 != task.request_sha256 || preparation.staging_id != task.staging_id
                || preparation.descriptor.as_ref() != Some(&task.descriptor)
                || selected.object != task.descriptor.source || selected.total_bytes != task.descriptor.total_bytes {
                return Err(FileError::Conflict);
            }
        }
        TransferDirection::Download => {
            let preparation = owner.domain.manager.lookup_download_preparation(&owner.domain.actor, operation)?;
            if preparation.source.source_id != task.descriptor.identity.source_id || preparation.source.actor != task.actor
                || preparation.source.entry_ref != task.descriptor.source.object_id
                || preparation.source.expected_revision != task.descriptor.source.version
                || preparation.source.total_bytes != task.descriptor.total_bytes || preparation.staging_id != task.staging_id
                || preparation.descriptor.as_ref() != Some(&task.descriptor) {
                return Err(FileError::Conflict);
            }
            owner.domain.manager.lookup_published_source_checkpoint(&owner.domain.actor, &owner.context,
                &task.descriptor, &task.request_sha256)?;
        }
        _ => return Err(FileError::Denied),
    }
    Ok(())
}

pub(super) fn qualify_discovery(owner: &Owner, task: &CanonicalTransferTask) -> Result<(), FileError> {
    match task.descriptor.direction {
        TransferDirection::Upload => {
            let selected = owner.domain.manager.lookup_selected_file_source_preparation(&owner.domain.actor,
                &task.descriptor.identity.idempotency_key)?;
            if selected.object != task.descriptor.source || selected.total_bytes != task.descriptor.total_bytes {
                return Err(FileError::Conflict);
            }
        }
        TransferDirection::Download => {
            owner.domain.manager.lookup_published_source_checkpoint_facts(&owner.domain.actor, &owner.context,
                &task.descriptor, &task.request_sha256)?;
        }
        _ => return Err(FileError::Denied),
    }
    Ok(())
}

fn finish(owner: &Arc<Owner>, configuration: &Configuration, lease: &Arc<Mutex<CanonicalTransferWorkerLease>>,
    result: Result<(), CoreError>) -> Result<TurnOutcome, RunError> {
    let mut owned = lease.lock().map_err(|_| RunError::core(CoreError::EffectUncertain))?;
    owned.check_original_identity(&configuration.identity).map_err(RunError::core)?;
    drop(owned);
    let task = owner.task(configuration).map_err(RunError::core)?;
    if task.progress.state == UnifiedTransferState::Cancelled {
        return cancellation::retire(owner, configuration, &task, lease);
    }
    if terminal(task.progress.state) { return Ok(TurnOutcome::Terminal); }
    if receipt_only(&task) { return Err(RunError::core(CoreError::EffectUncertain)); }
    let error = result.err().unwrap_or(CoreError::Conflict);
    // A journal/lease ACK or scheduler interruption is not evidence of a
    // failed file effect. Resume the same original task/proven ranges instead.
    if matches!(error, CoreError::StorageUnavailable | CoreError::EffectUncertain) { return Ok(TurnOutcome::Again); }
    if owner.domain.manager.transfer_has_effect_intent(&owner.domain.actor, &task.descriptor, &owner.context)
        .map_err(|error| RunError::from(file_error(error)))? { return Err(RunError::core(CoreError::EffectUncertain)); }
    let mut progress = task.progress.clone();
    progress.state = if matches!(error, CoreError::Revoked | CoreError::AuthorizationDenied) {
        UnifiedTransferState::Revoked
    } else { UnifiedTransferState::Failed };
    owner.journal.save_canonical_task(&configuration.identity, &progress, task.revision, task.sent_bytes,
        None, None, now().map_err(RunError::core)?).map_err(RunError::core)?;
    Ok(TurnOutcome::Terminal)
}

fn receipt_only(task: &CanonicalTransferTask) -> bool {
    matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain)
}

fn recover(owner: &Arc<Owner>, task: CanonicalTransferTask, guard: Arc<guard::Guard>) -> Result<TurnOutcome, CoreError> {
    let mut receipt = guard::ReceiptPort { owner: owner.clone(), task: task.clone(), guard: guard.clone() };
    let recovered = PersistedTransferSession::recover_persisted_receipt(owner.journal.as_ref(), &task.descriptor.identity,
        &owner.context, now()?, guard.as_ref(), &mut receipt)?;
    if recovered.is_some() { Ok(TurnOutcome::Terminal) } else { Err(CoreError::EffectUncertain) }
}

fn now() -> Result<u64, CoreError> { ipc::unix_time_ms().map_err(|_| CoreError::StorageUnavailable) }
