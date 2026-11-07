use super::*;

impl OwnerLocalCopyRuntime {
    pub(crate) fn manage(
        self: &Arc<Self>,
        action: TransferManagementRequest,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        action.validate().map_err(|_| CoreError::InvalidContract)?;
        match action {
            TransferManagementRequest::Query { identity } => self.query_original(&identity, now),
            TransferManagementRequest::Pause {
                identity,
                expected_revision,
            } => self.pause_original(&identity, expected_revision, now),
            TransferManagementRequest::Cancel {
                identity,
                expected_revision,
            } => self.cancel_original(&identity, expected_revision, now),
            TransferManagementRequest::Resume {
                identity,
                expected_revision,
            } => self.resume_original(&identity, expected_revision, now),
            TransferManagementRequest::Queue {
                after_sequence,
                limit,
            } => self.private_queue(after_sequence, limit),
            _ => Err(CoreError::InvalidState),
        }
    }

    pub(in super::super) fn query_original(
        &self,
        identity: &UnifiedTransferIdentity,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        let mut task = self.task(identity)?;
        if !self.original_running(identity)?
            && let Some(lease) = self.worker_lease(identity)?
        {
            let lease = Arc::new(Mutex::new(lease));
            self.close_idle_io(identity)?;
            let outcome = self.outcome(&task)?;
            if matches!(
                outcome.effect.state,
                LocalFileEffectState::Applied
                    | LocalFileEffectState::Partial
                    | LocalFileEffectState::Rejected
            ) || matches!(
                task.progress.state,
                UnifiedTransferState::Committing
                    | UnifiedTransferState::EffectUncertain
                    | UnifiedTransferState::Cancelled
                    | UnifiedTransferState::Revoked
                    | UnifiedTransferState::Failed
            ) || now >= task.expires_at_unix_ms
            {
                match self.finish_stopped(
                    identity,
                    &task.descriptor,
                    &lease,
                    Some(CoreError::EffectUncertain),
                    false,
                ) {
                    Ok(()) | Err(CoreError::EffectUncertain) => (),
                    Err(error) => return Err(error),
                }
            } else if idle_disconnect_state(task.progress.state) {
                self.domain
                    .manager
                    .qualify_cross_volume_file_move_resume(&self.domain.actor, &self.context, &task)
                    .map_err(file_error)?;
                // A missing original runner is a real technical disconnect,
                // not permission to replay publication. Explicit Resume uses
                // only this original, never-committing checkpoint.
                let mut progress = task.progress.clone();
                progress.state = UnifiedTransferState::Disconnected;
                match self.journal.save_canonical_task(
                    identity,
                    &progress,
                    task.revision,
                    task.sent_bytes,
                    None,
                    None,
                    now,
                ) {
                    Ok(_) | Err(CoreError::EffectUncertain) => (),
                    Err(error) => return Err(error),
                }
            }
            task = self.task(identity)?;
        }
        self.reap_terminal_handles()?;
        self.response(&task)
    }

    pub(in super::super) fn original_running(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<bool, CoreError> {
        let handle = match self.tasks.get(&identity.transfer_id) {
            Ok(handle) => handle,
            Err(CoreError::SourceUnavailable) => return Ok(false),
            Err(error) => return Err(error),
        };
        let Some(_idle) = handle.ranges.try_idle()? else {
            return Ok(true);
        };
        let hosted = match handle.try_lock() {
            Ok(hosted) => hosted,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(true),
            Err(_) => return Err(CoreError::StorageUnavailable),
        };
        if hosted.identity != *identity
            || hosted.context != self.context
            || hosted.binding != DomainBinding::LocalFileMove
        {
            return Err(CoreError::Conflict);
        }
        Ok(hosted.finish_running)
    }

    /// The caller owns the original canonical lease, so no other worker can
    /// acquire/reopen IO while these short RAM guards release old handles.
    pub(in super::super) fn close_idle_io(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<(), CoreError> {
        let handle = match self.tasks.get(&identity.transfer_id) {
            Ok(handle) => handle,
            Err(CoreError::SourceUnavailable) => return Ok(()),
            Err(error) => return Err(error),
        };
        let retired = {
            let Some(_idle) = handle.ranges.try_idle()? else {
                return Err(CoreError::SourceUnavailable);
            };
            let mut hosted = handle
                .try_lock()
                .map_err(|_| CoreError::SourceUnavailable)?;
            if hosted.identity != *identity
                || hosted.context != self.context
                || hosted.binding != DomainBinding::LocalFileMove
                || hosted.finish_running
            {
                return Err(CoreError::Conflict);
            }
            hosted.restore_required = true;
            std::mem::replace(&mut hosted.io, HostedIo::LocalFileMoveUnavailable)
        };
        drop(retired);
        Ok(())
    }

    pub(in super::super) fn cancel_original(
        &self,
        identity: &UnifiedTransferIdentity,
        expected_revision: u64,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        let task = self.task(identity)?;
        if task.progress.state == UnifiedTransferState::Cancelled {
            return self.query_original(identity, now);
        }
        if task.revision != expected_revision || !cancellable(&task) {
            return Err(CoreError::Conflict);
        }
        let mut progress = task.progress.clone();
        progress.state = UnifiedTransferState::Cancelled;
        self.journal.save_canonical_task(
            identity,
            &progress,
            expected_revision,
            task.sent_bytes,
            None,
            None,
            now,
        )?;
        if let Ok(handle) = self.tasks.get(&identity.transfer_id) {
            // This is the original terminal IO-release signal. The journal
            // CAS, not this RAM hint, remains cancellation authority.
            handle
                .release_requested
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.query_original(identity, now)
    }

    pub(in super::super) fn pause_original(
        &self,
        identity: &UnifiedTransferIdentity,
        expected_revision: u64,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        let task = self.task(identity)?;
        if task.revision != expected_revision || !idle_disconnect_state(task.progress.state) {
            return Err(CoreError::Conflict);
        }
        let mut progress = task.progress.clone();
        progress.state = UnifiedTransferState::Paused;
        self.journal.save_canonical_task(
            identity,
            &progress,
            task.revision,
            task.sent_bytes,
            None,
            None,
            now,
        )?;
        if let Ok(handle) = self.tasks.get(&identity.transfer_id) {
            handle
                .release_requested
                .store(true, std::sync::atomic::Ordering::Release);
        }
        self.query_original(identity, now)
    }

    pub(in super::super) fn private_queue(
        &self,
        after_sequence: u64,
        limit: u32,
    ) -> Result<TransferManagementResponse, CoreError> {
        self.check_scope()?;
        let rows = if self.domain.actor.is_local_owner() {
            self.journal.local_caller_private_canonical_tasks(
                &self.context,
                after_sequence,
                limit,
            )?
        } else {
            self.journal
                .shared_canonical_tasks(&self.context.source_id, after_sequence, limit)?
        };
        let next_sequence = (rows.len() == limit as usize).then(|| {
            rows.last()
                .expect("bounded nonempty page")
                .accepted_sequence
        });
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            if row.actor != self.context.actor
                || row.descriptor.direction != TransferDirection::LocalCopy
                || row.descriptor.source.domain != "system.local_file_manager"
                || row.descriptor.sink.domain != "system.local_file_manager"
            {
                continue;
            }
            if !self
                .domain
                .manager
                .is_cross_volume_file_move_task(&self.domain.actor, &self.context, &row)
                .map_err(file_error)?
            {
                continue;
            }
            let TransferManagementResponse::Task { task, .. } = self.response(&row)? else {
                unreachable!()
            };
            tasks.push(task);
        }
        self.check_scope()?;
        self.reap_terminal_handles()?;
        Ok(TransferManagementResponse::Queue {
            tasks,
            next_sequence,
        })
    }
}
