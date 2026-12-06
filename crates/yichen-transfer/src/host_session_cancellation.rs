use super::*;

impl PersistedTransferSession {
    /// The caller must qualify the original producer and prove no domain effect
    /// intent. The same journal CAS arbitrates cancellation against Committing;
    /// this does not stop native IO or release a running worker's lease.
    pub fn cancel_persisted_task(
        journal: &dyn CanonicalTaskJournal,
        expected: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
        now: u64,
    ) -> Result<CanonicalTransferTask, CoreError> {
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        expected.descriptor.validate().map_err(|_| CoreError::InvalidContract)?;
        expected.progress.validate(&expected.descriptor)?;
        if expected.actor != context.actor || expected.descriptor.identity.source_id != context.source_id {
            return Err(CoreError::AuthorizationDenied);
        }
        if expected.revision == 0 || expected.accepted_sequence == 0 {
            return Err(CoreError::Conflict);
        }
        expected.revision.checked_add(1).ok_or(CoreError::LimitExceeded)?;
        if !Self::task_can_cancel(expected) { return Err(CoreError::InvalidState); }
        let current = journal.task(&expected.descriptor.identity)?.ok_or(CoreError::Conflict)?;
        if current != *expected { return Err(CoreError::Conflict); }
        let mut progress = expected.progress.clone();
        progress.state = UnifiedTransferState::Cancelled;
        let task = match journal.save(&expected.descriptor.identity, &progress, expected.revision,
            expected.sent_bytes, None, None, now) {
            Ok(task) => task,
            Err(CoreError::StorageUnavailable) => return Err(CoreError::EffectUncertain),
            Err(error) => return Err(error),
        };
        if !Self::is_persisted_cancellation_of(&task, expected) {
            return Err(CoreError::EffectUncertain);
        }
        Ok(task)
    }

    /// Compare exact readback after a lost CAS acknowledgement. This permits
    /// cleanup of the original row only; it is not another cancellation.
    pub fn is_persisted_cancellation_of(task: &CanonicalTransferTask, expected: &CanonicalTransferTask) -> bool {
        let mut progress = expected.progress.clone();
        progress.state = UnifiedTransferState::Cancelled;
        Self::task_can_cancel(expected) && same_task_binding(task, expected) && task.progress == progress
            && expected.revision.checked_add(1) == Some(task.revision) && task.purpose == expected.purpose
            && task.userdata_finalization == expected.userdata_finalization
            && task.sent_bytes == expected.sent_bytes && task.expires_at_unix_ms == expected.expires_at_unix_ms
            && task.disconnected_at_unix_ms == expected.disconnected_at_unix_ms
            && task.last_activity_at_unix_ms == expected.last_activity_at_unix_ms
    }

    /// Only a pre-effect progress phase is eligible. Producer/actor/current
    /// authority and no-effect checks still belong to the trusted composition.
    pub fn task_can_cancel(task: &CanonicalTransferTask) -> bool {
        task.receipt.is_none() && task.receiver_acceptance.is_none() && task.terminal_reason.is_none()
            && matches!(task.progress.state, UnifiedTransferState::Queued | UnifiedTransferState::Admitted
                | UnifiedTransferState::Transferring | UnifiedTransferState::Verifying
                | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
    }
}
