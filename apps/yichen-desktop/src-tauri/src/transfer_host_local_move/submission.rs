use super::*;

impl OwnerLocalCopyRuntime {
    pub(in super::super) fn enqueue_move(
        self: &Arc<Self>,
        request: &LocalFileMutationRequest,
        now: u64,
    ) -> Result<Option<TransferManagementResponse>, CoreError> {
        self.check_scope()?;
        let work = self.register_work()?;
        let request_sha256 = fingerprint(request)?;
        let mut identity = canonical_transfer_identity(
            &self.context.source_id,
            &self.context.actor,
            &request.operation_id,
        )
        .map_err(|_| CoreError::InvalidContract)?;
        if let Some(original) = self.journal.canonical_task_by_operation(&identity)? {
            if original.actor != self.context.actor || original.request_sha256 != request_sha256 {
                return Err(CoreError::Conflict);
            }
            identity = original.descriptor.identity;
        }
        let operation = fingerprint(&(&identity.source_id, &identity.idempotency_key))?;
        let immutable = fingerprint(&(&self.context.actor, &request_sha256))?;
        let reservation = self
            .tasks
            .reserve(&operation, &identity.transfer_id, &immutable)?;
        let _serial = reservation.lock()?;
        if let Some(original) = self.journal.canonical_task_by_operation(&identity)? {
            if original.descriptor.identity != identity
                || original.actor != self.context.actor
                || original.request_sha256 != request_sha256
            {
                return Err(CoreError::Conflict);
            }
            return self.query_original(&identity, now).map(Some);
        }
        self.journal
            .check_canonical_intake(&identity, &self.context.actor, &request_sha256)?;
        let lease = self
            .worker_lease(&identity)?
            .ok_or(CoreError::SourceUnavailable)?;
        let lease = Arc::new(Mutex::new(lease));
        let facts = self
            .domain
            .manager
            .lookup_cross_volume_file_move_preparation(&self.domain.actor, request, &self.context)
            .map_err(file_error)?;
        let (descriptor, staging_id, source, sink) = if let Some(facts) = facts {
            if facts.descriptor.identity != identity {
                return Err(CoreError::Conflict);
            }
            self.journal
                .claim_canonical_intake(&identity, &self.context.actor, &request_sha256)?;
            let (source, sink) = self
                .domain
                .manager
                .resume_cross_volume_file_move(
                    &self.domain.actor,
                    &facts.descriptor,
                    &facts.staging_id,
                    &self.context,
                )
                .map_err(file_error)?;
            (facts.descriptor, facts.staging_id, source, sink)
        } else {
            let prepared = self
                .domain
                .manager
                .prepare_cross_volume_move_receipted(
                    &self.domain.actor,
                    request,
                    &self.context,
                    FileTransferLimits::default(),
                    now,
                    |descriptor| {
                        if descriptor.identity != identity {
                            return Err(FileError::Conflict);
                        }
                        lease
                            .lock()
                            .map_err(|_| FileError::EffectUncertain)?
                            .check_original_identity(&identity)
                            .map_err(|_| FileError::EffectUncertain)?;
                        self.journal
                            .claim_canonical_intake(&identity, &self.context.actor, &request_sha256)
                            .map_err(|error| {
                                if error == CoreError::Conflict {
                                    FileError::Conflict
                                } else {
                                    FileError::IntakeUncertain
                                }
                            })
                    },
                )
                .map_err(file_error)?;
            let LocalFileMoveAdmission::Prepared(prepared) = prepared else {
                // A refused original request has no canonical acceptance. Its
                // exact app-owned cache may still need finite retirement.
                let mut owned = lease.lock().map_err(|_| CoreError::EffectUncertain)?;
                let _ = self
                    .domain
                    .manager
                    .retire_unaccepted_cross_volume_move_cache(
                        &self.domain.actor,
                        request,
                        &self.context,
                        &mut owned,
                    );
                return Ok(None);
            };
            (
                prepared.descriptor,
                prepared.staging_id,
                prepared.source,
                prepared.sink,
            )
        };
        let guard = self.original_guard(&descriptor, &lease)?;
        let expires = now
            .checked_add(TASK_LIFETIME_MS)
            .ok_or(CoreError::LimitExceeded)?;
        let session = PersistedTransferSession::enqueue(
            self.journal.clone(),
            self.scheduler.clone(),
            descriptor.clone(),
            self.context.clone(),
            &request_sha256,
            None,
            staging_id,
            expires,
            now,
            CoreLimits::default(),
            &guard,
            self.visibility(),
            mutation_display_name(request),
        )?;
        let handle = Arc::new(HostedTaskHandle::new(
            HostedTask {
                identity: identity.clone(),
                context: self.context.clone(),
                binding: DomainBinding::LocalFileMove,
                io: HostedIo::LocalFileMove(OwnerLocalCopyIo {
                    session,
                    source,
                    sink,
                }),
                restore_required: false,
                finish_running: false,
            },
            &self.maintenance,
        ));
        self.tasks
            .insert(identity.transfer_id.clone(), Arc::clone(&handle))?;
        self.start_owned_worker(handle, lease, descriptor, work)?;
        // Only a confirmed original journal row is task acceptance. The native
        // phase-0 FIFO sequence alone is never advertised as transfer queued.
        self.response(&self.task(&identity)?).map(Some)
    }

    pub(in super::super) fn resume_original(
        self: &Arc<Self>,
        identity: &UnifiedTransferIdentity,
        expected_revision: u64,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        self.check_scope()?;
        let work = self.register_work()?;
        let task = self.task(identity)?;
        if task.revision != expected_revision {
            return Err(CoreError::Conflict);
        }
        if matches!(
            task.progress.state,
            UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        ) {
            return self.query_original(identity, now);
        }
        if !byte_resume_state(task.progress.state) || now >= task.expires_at_unix_ms {
            return Err(CoreError::InvalidState);
        }
        let operation = fingerprint(&(&identity.source_id, &identity.idempotency_key))?;
        let immutable = fingerprint(&(&self.context.actor, &task.request_sha256))?;
        let reservation = self
            .tasks
            .reserve(&operation, &identity.transfer_id, &immutable)?;
        let _serial = reservation.lock()?;
        let Some(lease) = self.worker_lease(identity)? else {
            return self.response(&self.task(identity)?);
        };
        let lease = Arc::new(Mutex::new(lease));
        let original = self.task(identity)?;
        if original.revision != expected_revision {
            return Err(CoreError::Conflict);
        }
        self.domain
            .manager
            .qualify_cross_volume_file_move_resume(&self.domain.actor, &self.context, &original)
            .map_err(file_error)?;
        self.close_idle_io(identity)?;
        let handle = match self.tasks.get(&identity.transfer_id) {
            Ok(handle) => handle,
            Err(CoreError::SourceUnavailable) => {
                let handle = Arc::new(HostedTaskHandle::new(
                    HostedTask {
                        identity: identity.clone(),
                        context: self.context.clone(),
                        binding: DomainBinding::LocalFileMove,
                        io: HostedIo::LocalFileMoveUnavailable,
                        restore_required: true,
                        finish_running: false,
                    },
                    &self.maintenance,
                ));
                self.tasks
                    .insert(identity.transfer_id.clone(), Arc::clone(&handle))?;
                handle
            }
            Err(error) => return Err(error),
        };
        handle
            .release_requested
            .store(false, std::sync::atomic::Ordering::Release);
        self.start_owned_worker(handle, lease, original.descriptor, work)?;
        self.response(&self.task(identity)?)
    }
}
