use super::*;

impl OwnerLocalCopyRuntime {
    pub(crate) fn submit(
        self: &Arc<Self>,
        request: &LocalFileMutationRequest,
        now: u64,
    ) -> Result<LocalFileMutationSubmission, CoreError> {
        let accepted = self.enqueue_move(request, now)?;
        let effect = self
            .domain
            .manager
            .lookup_effect(&self.domain.actor, &request.operation_id)
            .map_err(file_error)?
            .ok_or(CoreError::EffectUncertain)?;
        let task = match accepted {
            Some(TransferManagementResponse::Task { task, .. })
                if task.identity.idempotency_key == effect.operation_id
                    && task.accepted_sequence > 0 =>
            {
                Some(task)
            }
            None if matches!(
                effect.state,
                LocalFileEffectState::Rejected | LocalFileEffectState::Partial
            ) =>
            {
                None
            }
            _ => return Err(CoreError::ReceiptMismatch),
        };
        Ok(LocalFileMutationSubmission {
            effect,
            accepted_transfer: task,
        })
    }

    pub(crate) fn lookup_accepted(
        &self,
        operation: &str,
        now: u64,
    ) -> Result<Option<TransferTaskStatus>, CoreError> {
        self.check_scope()?;
        let identity =
            canonical_transfer_identity(&self.context.source_id, &self.context.actor, operation)
                .map_err(|_| CoreError::InvalidContract)?;
        let Some(task) = self.journal.canonical_task_by_operation(&identity)? else {
            return Ok(None);
        };
        if task.actor != self.context.actor || task.visibility != self.visibility() {
            return Err(CoreError::AuthorizationDenied);
        }
        self.domain
            .manager
            .validate_cross_volume_file_move_task(&self.domain.actor, &self.context, &task)
            .map_err(file_error)?;
        let TransferManagementResponse::Task { task, .. } =
            self.query_original(&task.descriptor.identity, now)?
        else {
            return Err(CoreError::InvalidState);
        };
        Ok(Some(task))
    }

    pub(in super::super) fn outcome(
        &self,
        task: &CanonicalTransferTask,
    ) -> Result<LocalFileMoveResult, CoreError> {
        self.domain
            .manager
            .lookup_cross_volume_file_move_result(
                &self.domain.actor,
                &task.descriptor,
                &self.context,
            )
            .map_err(file_error)
    }

    pub(in super::super) fn response(
        &self,
        task: &CanonicalTransferTask,
    ) -> Result<TransferManagementResponse, CoreError> {
        self.check_scope()?;
        let outcome = self.outcome(task)?;
        let error = move_outcome_error(&outcome)?;
        let status = TransferTaskStatus {
            identity: task.descriptor.identity.clone(),
            category: TransferTaskCategory::File,
            direction: task.descriptor.direction,
            state: task.progress.state,
            total_bytes: task.descriptor.total_bytes,
            verified_bytes: task.progress.verified_bytes,
            sent_bytes: task.sent_bytes,
            accepted_sequence: task.accepted_sequence,
            revision: task.revision,
            display_name: task.display_name.clone(),
            owner: None,
            can_cancel: false,
            error,
        };
        self.check_scope()?;
        Ok(TransferManagementResponse::Task {
            task: status,
            acceptance: None,
            receipt: task.receipt.clone(),
        })
    }
}
