use super::*;
use yichen_transfer::{CanonicalTransferTask, PersistedTransferSession, TaskVisibility};

/// Trusted original Cancelled row only. This is not a caller-supplied path or a
/// disconnection clock. The adapter must also own the original idle worker lease;
/// the domain rechecks no effect and exclusive physical stage ownership.
pub struct HostCancelledReceiverEvidence {
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
    staging_id: String,
    request_sha256: String,
    revision: u64,
}

impl HostCancelledReceiverEvidence {
    pub fn from_trusted_cancelled_task(task: &CanonicalTransferTask) -> Result<Self, FileError> {
        if task.progress.state != UnifiedTransferState::Cancelled { return Err(FileError::Conflict); }
        Self::original_binding(task)
    }

    fn original_binding(task: &CanonicalTransferTask) -> Result<Self, FileError> {
        task.descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        task.progress.validate(&task.descriptor).map_err(|_| FileError::StorageIntegrity)?;
        task.actor.validate().map_err(|_| FileError::InvalidRequest)?;
        validate_operation(&task.staging_id)?;
        validate_transfer_sha256(&task.request_sha256).map_err(|_| FileError::InvalidRequest)?;
        if task.visibility != TaskVisibility::Private
            || !matches!(task.actor, TransferActor::LocalCaller { .. })
            || !matches!(task.descriptor.direction, TransferDirection::Upload | TransferDirection::Download)
            || task.descriptor.source.domain != "system.local_file_manager" || task.descriptor.sink.domain != "system.local_file_manager"
            || task.receipt.is_some() || task.receiver_acceptance.is_some() || task.receiver_intent.is_some()
            || task.purpose.is_some() || task.userdata_finalization.is_some() || task.terminal_reason.is_some()
            || task.accepted_sequence == 0 || task.revision == 0 {
            return Err(FileError::Conflict);
        }
        Ok(Self { descriptor: task.descriptor.clone(), actor: task.actor.clone(), staging_id: task.staging_id.clone(),
            request_sha256: task.request_sha256.clone(), revision: task.revision })
    }

    pub(super) fn retirement_update(&self, expected: &ReceiverRetirementBinding, owner: &TrustedFileActor,
        retire: bool) -> Result<ConnectionUpdate, FileError> {
        if !retire || self.revision == 0 || expected.original_operation_id != self.descriptor.identity.idempotency_key
            || expected.staging_id != self.staging_id || expected.descriptor.as_ref() != Some(&self.descriptor)
            || !matches!((owner, &self.actor),
                (TrustedFileActor::LocalOwner { owner_id, personal_workspace_id, device_id },
                 TransferActor::LocalCaller { caller_id, device_id: device })
                if owner_id == caller_id && device_id == device && personal_workspace_id == &self.descriptor.identity.source_id) {
            return Err(FileError::Conflict);
        }
        match self.descriptor.direction {
            TransferDirection::Upload => {
                let source = expected.upload_source.as_ref().ok_or(FileError::Conflict)?;
                if expected.download_source.is_some() || source.actor != self.actor || source.request_sha256 != self.request_sha256 {
                    return Err(FileError::Conflict);
                }
                source.check_descriptor(&self.descriptor)?;
            }
            TransferDirection::Download => {
                let source = expected.download_source.as_ref().ok_or(FileError::Conflict)?;
                if expected.upload_source.is_some() || source.actor != self.actor { return Err(FileError::Conflict); }
                source.check_owner(owner)?;
                source.check_object(&self.descriptor)?;
            }
            _ => return Err(FileError::Conflict),
        }
        Ok(ConnectionUpdate::Cancelled)
    }
}

impl LocalFileManager {
    /// Original personal task ownership is sufficient to cancel. A source/root
    /// that changed after acceptance is not a reason to keep receiving bytes.
    /// This metadata qualification does not grant stage deletion or source IO.
    pub fn qualify_personal_receiver_cancellation(&self, owner: &TrustedFileActor, task: &CanonicalTransferTask)
        -> Result<(), FileError> {
        self.check_actor(owner)?;
        let cancelled = task.progress.state == UnifiedTransferState::Cancelled;
        if !cancelled && !PersistedTransferSession::task_can_cancel(task) { return Err(FileError::Conflict); }
        let evidence = HostCancelledReceiverEvidence::original_binding(task)?;
        let record = self.store.receiver_lifecycle(&task.staging_id, &task.descriptor.identity.idempotency_key)?;
        if record.actor_binding != owner.task_owner() || record.completed
            || record.preparation.state != DownloadPreparationState::Bound
                && !(cancelled && record.preparation.state == DownloadPreparationState::Retired) {
            return Err(FileError::Conflict);
        }
        let (expected, _) = decode_receiver(&record)?;
        evidence.retirement_update(&expected, owner, true)?;
        if self.store.load(&record.actor_binding, &record.original_operation)?.is_some() { return Err(FileError::EffectUncertain); }
        self.check_actor(owner)
    }
}

#[cfg(test)]
mod tests;
