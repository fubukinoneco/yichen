// Deterministically retain the actual native writer, without simulating IO or
// changing the original sink's context, authorization, descriptor or receipts.
use super::*;
use yichen_transfer::CanonicalTaskJournal;

struct LostSaveAckJournal {
    journal: Arc<PostgresTransferStore>,
    transition: UnifiedTransferState,
    lose_next_read: AtomicBool,
}

impl CanonicalTaskJournal for LostSaveAckJournal {
    fn task(&self, identity: &UnifiedTransferIdentity) -> Result<Option<CanonicalTransferTask>, CoreError> {
        if self.lose_next_read.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return Err(CoreError::StorageUnavailable);
        }
        self.journal.task(identity)
    }
    fn resume(&self, identity: &UnifiedTransferIdentity)
        -> Result<Option<(CanonicalTransferTask, TransferResumeState)>, CoreError> {
        self.journal.resume(identity)
    }
    fn create(&self, checkpoint: &TransferResumeState, context: &AuthenticatedTransferContext,
        request_sha256: &str, receiver_intent: Option<&TransferReceiverIntent>, visibility: TaskVisibility,
        name: Option<&str>, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        self.journal.create(checkpoint, context, request_sha256, receiver_intent, visibility, name, now)
    }
    fn save(&self, identity: &UnifiedTransferIdentity, progress: &yichen_transfer::core::TransferSessionProgress,
        revision: u64, sent_bytes: u64, chunk: Option<&VerifiedTransferChunk>,
        receipt: Option<&TransferCommitReceipt>, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        let saved = self.journal.save(identity, progress, revision, sent_bytes, chunk, receipt, now)?;
        if progress.state != self.transition { return Ok(saved); }
        if self.transition == UnifiedTransferState::Cancelled {
            // A broken commit connection may also lose the immediate readback.
            self.lose_next_read.store(true, std::sync::atomic::Ordering::Release);
        }
        Err(CoreError::StorageUnavailable)
    }
    fn renew_lease(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, expiry: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        self.journal.renew_lease(identity, context, revision, expiry, now)
    }
    fn range_succeeded(&self, identity: &UnifiedTransferIdentity, context: &AuthenticatedTransferContext,
        revision: u64, now: u64) -> Result<CanonicalTransferTask, CoreError> {
        self.journal.range_succeeded(identity, context, revision, now)
    }
}

pub(super) fn restoration_journal(runtime: &HostTransferRuntime, identity: &UnifiedTransferIdentity,
    journal: Arc<PostgresTransferStore>) -> Result<Arc<dyn CanonicalTaskJournal>, CoreError> {
    let mut pending = runtime.restore_ack_loss.lock().map_err(|_| CoreError::StorageUnavailable)?;
    if pending.as_ref() == Some(identity) {
        pending.take();
        Ok(Arc::new(LostSaveAckJournal { journal, transition: UnifiedTransferState::Admitted,
            lose_next_read: AtomicBool::new(false) }))
    } else { Ok(journal) }
}

pub(super) fn cancellation_journal(runtime: &HostTransferRuntime, identity: &UnifiedTransferIdentity)
    -> Result<Option<Arc<dyn CanonicalTaskJournal>>, CoreError> {
    let mut pending = runtime.cancel_ack_loss.lock().map_err(|_| CoreError::StorageUnavailable)?;
    if pending.as_ref() != Some(identity) { return Ok(None); }
    pending.take();
    Ok(Some(Arc::new(LostSaveAckJournal { journal: runtime.journal.clone(),
        transition: UnifiedTransferState::Cancelled, lose_next_read: AtomicBool::new(false) })))
}

pub(in super::super) struct RetainedSinkLease {
    inner: Arc<Mutex<Box<dyn TransferSink + Send>>>,
    descriptor: UnifiedTransferDescriptor,
}

impl RetainedSinkLease {
    pub(in super::super) fn storage_owner_for_session(&self, runtime: &HostTransferRuntime,
        session: &ServerSessionEstablished) -> Result<String, CoreError> {
        let context = runtime.transfer_context(session)?;
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .expected_storage_owner(&self.descriptor, &context)
    }
}

struct RetainedSink {
    inner: Arc<Mutex<Box<dyn TransferSink + Send>>>,
}

impl TransferSink for RetainedSink {
    fn expected_storage_owner(&self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext) -> Result<String, CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .expected_storage_owner(descriptor, context)
    }
    fn write_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str,
        offset: u64, bytes: &[u8]) -> Result<(), CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .write_chunk(descriptor, staging, offset, bytes)
    }
    fn read_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str,
        offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .read_chunk(descriptor, staging, offset, length)
    }
    fn read_resume_chunk(&mut self, descriptor: &UnifiedTransferDescriptor, staging: &str,
        offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .read_resume_chunk(descriptor, staging, offset, length)
    }
    fn qualify_resume(&self, descriptor: &UnifiedTransferDescriptor, staging: &str,
        context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .qualify_resume(descriptor, staging, context)
    }
    fn qualify_current_write(&self, descriptor: &UnifiedTransferDescriptor, staging: &str,
        context: &AuthenticatedTransferContext) -> Result<(), CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?.qualify_current_write(descriptor, staging, context)
    }
    fn commit(&mut self, request: CommitRequest<'_>, context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard) -> Result<TransferCommitReceipt, CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .commit(request, context, guard)
    }
    fn lookup_receipt(&mut self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.inner.lock().map_err(|_| CoreError::StorageUnavailable)?
            .lookup_receipt(descriptor, context)
    }
}

impl HostTransferRuntime {
    pub(in super::super) fn check_paused_restore_qualification(&self, identity: &UnifiedTransferIdentity,
        session: &ServerSessionEstablished) -> Result<(), CoreError> {
        let context = self.transfer_context(session)?;
        let task = self.owned_task(identity, &context)?;
        if task.progress.state != UnifiedTransferState::Paused || task.progress.verified_bytes == 0 {
            return Err(CoreError::InvalidState);
        }
        let handle = self.handle(identity)?;
        self.domain_authorize(&context, &task.descriptor, &handle.binding, AuthorizationPoint::Resume)?;
        match self.domain_authorize(&context, &task.descriptor, &handle.binding, AuthorizationPoint::Verify) {
            Err(CoreError::InvalidState) => Ok(()),
            _ => Err(CoreError::Conflict),
        }
    }

    pub(in super::super) fn lose_next_restore_ack(&self, identity: &UnifiedTransferIdentity) -> Result<(), CoreError> {
        let mut pending = self.restore_ack_loss.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if pending.is_some() { return Err(CoreError::Conflict); }
        *pending = Some(identity.clone());
        Ok(())
    }

    pub(in super::super) fn lose_next_cancel_ack(&self, identity: &UnifiedTransferIdentity) -> Result<(), CoreError> {
        let mut pending = self.cancel_ack_loss.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if pending.is_some() { return Err(CoreError::Conflict); }
        *pending = Some(identity.clone());
        Ok(())
    }

    pub(in super::super) fn retain_actual_upload_sink(&self, identity: &UnifiedTransferIdentity)
        -> Result<RetainedSinkLease, CoreError> {
        let handle = self.handle(identity)?;
        let mut hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if hosted.finish_running || hosted.restore_required
            || !matches!(&hosted.io, HostedIo::Upload { sink: HostedUploadSink::Domain(_), .. }) {
            return Err(CoreError::InvalidState);
        }
        let HostedIo::Upload { session, sink } = std::mem::replace(&mut hosted.io, HostedIo::UploadUnavailable)
            else { unreachable!("upload checked under the same task lock"); };
        let descriptor = session.task().descriptor.clone();
        let HostedUploadSink::Domain(sink) = sink else { return Err(CoreError::Conflict); };
        let inner = Arc::new(Mutex::new(sink));
        hosted.io = HostedIo::Upload { session, sink: HostedUploadSink::Domain(Box::new(RetainedSink { inner: inner.clone() })) };
        Ok(RetainedSinkLease { inner, descriptor })
    }

    pub(in super::super) fn hosted_upload_io_ready(&self, identity: &UnifiedTransferIdentity)
        -> Result<bool, CoreError> {
        let handle = self.handle(identity)?;
        let hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
        Ok(!hosted.restore_required && matches!(&hosted.io, HostedIo::Upload { .. }))
    }
}
