use super::*;

pub(super) struct Guard {
    owner: Arc<Owner>,
    configuration: Configuration,
    descriptor: UnifiedTransferDescriptor,
    lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    continuation: SourceWorkContinuation,
    source: Option<SharedSource>,
    admitting: bool,
}
impl Guard {
    pub(super) fn new(owner: Arc<Owner>, configuration: Configuration, descriptor: UnifiedTransferDescriptor,
        lease: Arc<Mutex<CanonicalTransferWorkerLease>>, continuation: SourceWorkContinuation,
        source: Option<SharedSource>, admitting: bool) -> Arc<Self> {
        Arc::new(Self { owner, configuration, descriptor, lease, continuation, source, admitting })
    }
}
impl AuthorizationGuard for Guard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        self.owner.check_current()?;
        if context != &self.owner.context || descriptor != &self.descriptor
            || descriptor.identity != self.configuration.identity {
            return Err(CoreError::AuthorizationDenied);
        }
        qualify_descriptor(context, descriptor)?;
        self.lease.lock().map_err(|_| CoreError::EffectUncertain)?
            .check_original_identity(&descriptor.identity)?;
        self.continuation.validate(&self.owner.app.state::<DesktopInterconnectState>(), &self.owner.scope,
            &Action::Query { identity: descriptor.identity.clone() }).map_err(|_| CoreError::Revoked)?;
        let task = self.owner.journal.canonical_task(&descriptor.identity)?;
        if let Some(task) = &task {
            qualify_task(context, &self.configuration, task)?;
            if task.descriptor != *descriptor { return Err(CoreError::Conflict); }
        }
        qualify_phase(task.as_ref(), self.admitting, point,
            ipc::unix_time_ms().map_err(|_| CoreError::StorageUnavailable)?)?;
        if task.is_none() {
            self.owner.journal.check_canonical_intake(&descriptor.identity, &context.actor, &self.configuration.request_sha256)?;
        }
        // Receipt recovery deliberately does not reopen a source/stage: the
        // original effect may have consumed or changed them after publication.
        if point != AuthorizationPoint::RecoverReceipt {
            self.source.as_ref().ok_or(CoreError::SourceUnavailable)?.qualify(&descriptor.source)?;
        }
        self.owner.check_current()
    }
}

pub(super) fn qualify_phase(task: Option<&CanonicalTransferTask>, admitting: bool,
    point: AuthorizationPoint, now: u64) -> Result<(), CoreError> {
    let Some(task) = task else {
        return if admitting && matches!(point, AuthorizationPoint::Enqueue | AuthorizationPoint::Resume) {
            Ok(())
        } else { Err(CoreError::Conflict) };
    };
    if point == AuthorizationPoint::RecoverReceipt { return Ok(()); }
    if now >= task.expires_at_unix_ms { return Err(CoreError::Expired); }
    if terminal(task.progress.state) || task.progress.state == UnifiedTransferState::EffectUncertain
        || matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
            && point != AuthorizationPoint::Resume
        || task.progress.state == UnifiedTransferState::Committing && point != AuthorizationPoint::Commit {
        return Err(CoreError::InvalidState);
    }
    Ok(())
}

pub(super) struct ReceiptPort {
    pub(super) owner: Arc<Owner>,
    pub(super) task: CanonicalTransferTask,
    pub(super) guard: Arc<Guard>,
}
impl TransferSink for ReceiptPort {
    fn expected_storage_owner(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<String, CoreError> {
        self.guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        Ok(self.owner.scope.native.owner_person_id.clone())
    }
    fn write_chunk(&mut self, _: &UnifiedTransferDescriptor, _: &str, _: u64, _: &[u8]) -> Result<(), CoreError> {
        Err(CoreError::InvalidState)
    }
    fn read_chunk(&mut self, _: &UnifiedTransferDescriptor, _: &str, _: u64, _: u32) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::InvalidState)
    }
    fn commit(&mut self, _: CommitRequest<'_>, _: &AuthenticatedTransferContext, _: &dyn AuthorizationGuard)
        -> Result<TransferCommitReceipt, CoreError> { Err(CoreError::InvalidState) }
    fn lookup_receipt(&mut self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext)
        -> Result<Option<TransferCommitReceipt>, CoreError> {
        if descriptor != &self.task.descriptor || context != &self.owner.context { return Err(CoreError::Conflict); }
        self.guard.authorize(context, descriptor, AuthorizationPoint::RecoverReceipt)?;
        match descriptor.direction {
            TransferDirection::Upload => self.owner.domain.manager.lookup_transfer_receipt(
                &self.owner.domain.actor, descriptor, context),
            TransferDirection::Download => self.owner.domain.manager.lookup_download_receipt(
                &self.owner.domain.actor, &self.task.staging_id, descriptor, context, self.guard.as_ref()),
            _ => return Err(CoreError::AuthorizationDenied),
        }.map_err(native_file_error)
    }
}
