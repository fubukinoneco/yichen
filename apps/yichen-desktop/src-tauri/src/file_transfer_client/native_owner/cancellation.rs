use super::*;
use yichen_contracts::{LocalFileEffectState, WorkspaceTransferCancelDownloadRequest};
use yichen_local_files::{HostCancelledReceiverEvidence, ReceiverRetirementBinding, ReceiverRetirementEvidence,
    UnfinishedReceiverRetirementAuthority};

pub(in super::super) fn can_cancel(context: &AuthenticatedTransferContext, task: &CanonicalTransferTask) -> bool {
    let configuration = Configuration { identity: task.descriptor.identity.clone(), request_sha256: task.request_sha256.clone() };
    qualify_task(context, &configuration, task).is_ok() && task.receipt.is_none()
        && task.userdata_finalization.is_none() && task.cache_retired_at_unix_ms.is_none()
        && PersistedTransferSession::task_can_cancel(task)
}

fn qualify_original(owner: &Owner, task: &CanonicalTransferTask) -> Result<(), CoreError> {
    owner.domain.manager.qualify_personal_receiver_cancellation(&owner.domain.actor, task).map_err(native_file_error)?;
    match task.descriptor.direction {
        TransferDirection::Upload => {
            let source = owner.domain.manager.lookup_selected_file_source_preparation(&owner.domain.actor,
                &task.descriptor.identity.idempotency_key).map_err(native_file_error)?;
            if source.object != task.descriptor.source || source.total_bytes != task.descriptor.total_bytes {
                return Err(CoreError::Conflict);
            }
        }
        TransferDirection::Download => {
            owner.domain.manager.lookup_published_source_checkpoint_facts(&owner.domain.actor, &owner.context,
                &task.descriptor, &task.request_sha256).map_err(native_file_error)?;
        }
        _ => return Err(CoreError::AuthorizationDenied),
    }
    owner.check_current()
}

pub(in super::super) fn retain_cancel_controls(app: &AppHandle, scope: &AuthenticatedInterconnectScope,
    context: &AuthenticatedTransferContext, rows: &[CanonicalTransferTask], views: &mut [WorkspaceTransferTaskView])
    -> Result<(), &'static str> {
    if rows.len() != views.len() { return Err("transfer.conflict"); }
    if !views.iter().any(|view| view.task.can_cancel) { return Ok(()); }
    let owner = Owner::for_scope(app, scope.clone())?;
    if &owner.context != context { return Err("transfer.denied"); }
    for (task, view) in rows.iter().zip(views) {
        view.task.can_cancel &= can_cancel(context, task) && qualify_original(&owner, task).is_ok();
    }
    owner.check_current().map_err(control_error)
}

pub(in super::super) fn cancel(owner: Arc<Owner>, request: &WorkspaceTransferCancelDownloadRequest)
    -> Result<WorkspaceTransferTaskView, &'static str> {
    let task = owner.journal.canonical_task(&request.identity).map_err(control_error)?.ok_or("transfer.conflict")?;
    let configuration = Configuration { identity: request.identity.clone(), request_sha256: task.request_sha256.clone() };
    qualify_task(&owner.context, &configuration, &task).map_err(control_error)?;
    if task.revision != request.expected_revision { return Err("transfer.conflict"); }
    if !can_cancel(&owner.context, &task) { return Err("transfer.denied"); }
    qualify_original(&owner, &task).map_err(control_error)?;
    let runtime = owner.app.state::<DesktopInterconnectState>();
    let entry = runtime.file_transfers.reserve_original(&owner.scope, &owner.context.source_id,
        &configuration.identity.idempotency_key, None)?;
    submission::bind_entry(&entry, configuration.clone())?;
    match PersistedTransferSession::cancel_persisted_task(owner.journal.as_ref(), &task, &owner.context, ipc::unix_time_ms()?) {
        Ok(_) => {}
        Err(CoreError::EffectUncertain) => {
            // ACK loss is still unknown to the caller. A verified original
            // Cancelled row can stop a waiting quantum without replaying a CAS.
            if let Ok(Some(actual)) = owner.journal.canonical_task(&request.identity) {
                if qualify_task(&owner.context, &configuration, &actual).is_ok() && actual.descriptor == task.descriptor
                    && actual.progress.state == UnifiedTransferState::Cancelled && actual.receipt.is_none()
                    && owner.check_current().is_ok() { let _ = signal(&entry); }
            }
            return Err("transfer.effect_uncertain");
        }
        Err(error) => return Err(control_error(error)),
    }
    // Only a durable Cancelled fact can signal this original worker. The signal
    // interrupts scheduler waits/future chunks, never an IO call already entered.
    signal(&entry).map_err(|_| "transfer.effect_uncertain")?;
    owner.check_current().map_err(|_| "transfer.effect_uncertain")?;
    owner.view(&request.identity).map_err(|_| "transfer.effect_uncertain")
}

pub(super) fn signal(entry: &ClientEntry) -> Result<(), &'static str> {
    entry.cancelled.store(true, Ordering::Release);
    let mut execution = entry.execution.lock().map_err(|_| "transfer.storage_unavailable")?;
    execution.enabled = true;
    execution.terminal = false;
    execution.due = Instant::now();
    Ok(())
}

pub(super) fn cleanup_due(owner: &Owner, task: &CanonicalTransferTask) -> Result<bool, CoreError> {
    qualify_original(owner, task)?;
    let retirement = owner.domain.manager.lookup_receiver_retirement(&owner.domain.actor,
        &task.descriptor.identity.idempotency_key, &task.staging_id).map_err(native_file_error)?;
    Ok(retirement.state != DownloadPreparationState::Retired
        || retirement.receipt.is_none_or(|receipt| receipt.state != LocalFileEffectState::Applied))
}

pub(super) fn retire(owner: &Arc<Owner>, configuration: &Configuration, task: &CanonicalTransferTask,
    lease: &Arc<Mutex<CanonicalTransferWorkerLease>>) -> Result<TurnOutcome, RunError> {
    let _ = HostCancelledReceiverEvidence::from_trusted_cancelled_task(task).map_err(|error| RunError::from(file_error(error)))?;
    qualify_original(owner, task).map_err(RunError::core)?;
    if owner.task(configuration).map_err(RunError::core)? != *task { return Err(RunError::core(CoreError::Conflict)); }
    lease.lock().map_err(|_| RunError::core(CoreError::EffectUncertain))?
        .check_original_identity(&configuration.identity).map_err(RunError::core)?;
    let authority = CancelledReceiverAuthority { owner: owner.clone(), configuration: configuration.clone(),
        original: task.clone(), lease: lease.clone() };
    // Body handles have already gone. Native exact-stage exclusive admission
    // still refuses an asynchronously retiring or otherwise live writer.
    let result = owner.domain.manager.retire_unfinished_receiver(&owner.domain.actor,
        &configuration.identity.idempotency_key, &task.staging_id, &authority,
        ipc::unix_time_ms()?).map_err(|error| RunError::from(file_error(error)))?;
    if result.state != DownloadPreparationState::Retired
        || result.receipt.is_none_or(|receipt| receipt.state != LocalFileEffectState::Applied) {
        return Err(RunError::core(CoreError::EffectUncertain));
    }
    owner.check_current().map_err(RunError::core)?;
    Ok(TurnOutcome::Terminal)
}

struct CancelledReceiverAuthority {
    owner: Arc<Owner>,
    configuration: Configuration,
    original: CanonicalTransferTask,
    lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
}
impl UnfinishedReceiverRetirementAuthority for CancelledReceiverAuthority {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        self.owner.check_current().map_err(|_| FileError::Denied)?;
        self.lease.lock().map_err(|_| FileError::EffectUncertain)?
            .check_original_identity(&self.configuration.identity).map_err(|_| FileError::Denied)?;
        let task = self.owner.task(&self.configuration).map_err(|_| FileError::Denied)?;
        if task != self.original || task.progress.state != UnifiedTransferState::Cancelled
            || expected.original_operation_id != self.configuration.identity.idempotency_key
            || expected.staging_id != task.staging_id || expected.descriptor.as_ref() != Some(&task.descriptor) {
            return Err(FileError::Conflict);
        }
        if self.owner.domain.manager.transfer_has_effect_intent(&self.owner.domain.actor, &task.descriptor, &self.owner.context)? {
            return Err(FileError::Conflict);
        }
        let evidence = HostCancelledReceiverEvidence::from_trusted_cancelled_task(&task)?;
        decision(&ReceiverRetirementEvidence::Cancelled(evidence))
    }
}
