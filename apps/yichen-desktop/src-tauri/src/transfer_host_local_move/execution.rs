use super::*;

impl OwnerLocalCopyRuntime {
    pub(in super::super) fn start_owned_worker(
        self: &Arc<Self>,
        handle: Arc<HostedTaskHandle>,
        lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
        descriptor: UnifiedTransferDescriptor,
        work: RegisteredSourceWork,
    ) -> Result<(), CoreError> {
        if !work.belongs_to(&self.app.state::<DesktopInterconnectState>()) {
            return Err(CoreError::AuthorizationDenied);
        }
        let range = handle.ranges.register()?;
        let runtime = Arc::clone(self);
        let worker_handle = Arc::clone(&handle);
        let worker_lease = Arc::clone(&lease);
        let worker_descriptor = descriptor.clone();
        {
            let mut hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
            if hosted.finish_running
                || hosted.identity != descriptor.identity
                || hosted.context != self.context
                || hosted.binding != DomainBinding::LocalFileMove
            {
                return Err(CoreError::Conflict);
            }
            hosted.finish_running = true;
        }
        let result = self
            .app
            .state::<DesktopInterconnectState>()
            .spawn_owned_source_worker(work.hold_tail((range, Arc::clone(&lease))), move || {
                runtime.run_original(worker_handle, worker_lease, worker_descriptor)
            });
        if result.is_err() {
            let retired = {
                let mut hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
                hosted.finish_running = false;
                hosted.restore_required = true;
                std::mem::replace(&mut hosted.io, HostedIo::LocalFileMoveUnavailable)
            };
            drop(retired);
            self.finish_stopped(
                &descriptor.identity,
                &descriptor,
                &lease,
                Some(CoreError::SourceUnavailable),
                false,
            )?;
        }
        Ok(())
    }

    pub(in super::super) fn run_original(
        self: Arc<Self>,
        handle: Arc<HostedTaskHandle>,
        lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
        descriptor: UnifiedTransferDescriptor,
    ) {
        let taken = (|| {
            let mut hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
            if hosted.context != self.context
                || hosted.binding != DomainBinding::LocalFileMove
                || hosted.identity != descriptor.identity
            {
                return Err(CoreError::Conflict);
            }
            if hosted.restore_required && matches!(hosted.io, HostedIo::LocalFileMoveUnavailable) {
                return Ok(None);
            }
            if !matches!(hosted.io, HostedIo::LocalFileMove(_)) {
                return Err(CoreError::SourceUnavailable);
            }
            hosted.restore_required = true;
            let HostedIo::LocalFileMove(io) =
                std::mem::replace(&mut hosted.io, HostedIo::LocalFileMoveUnavailable)
            else {
                unreachable!()
            };
            Ok(Some(io))
        })();
        let guard = self.original_guard(&descriptor, &lease);
        let io = guard.and_then(|guard| {
            taken.and_then(|io| match io {
                Some(io) => Ok((io, guard)),
                None => self
                    .restore_original_io(&descriptor.identity, &guard)
                    .map(|io| (io, guard)),
            })
        });
        let park_byte_phase = io.is_ok();
        let result = io.and_then(|(mut io, guard)| {
            if io.session.task().progress.state == UnifiedTransferState::Queued {
                io.session.admit(unix_ms(), &guard)?;
            }
            let mut sink = VerificationSink {
                inner: &mut io.sink,
                lease: Arc::clone(&lease),
                #[cfg(test)]
                commit_barrier: None,
            };
            let result = (|| {
                while io.session.transfer_next(
                    unix_ms(),
                    Instant::now() + Duration::from_secs(30),
                    &handle.release_requested,
                    &guard,
                    &mut io.source,
                    &mut sink,
                )? {}
                io.session
                    .verify_received(unix_ms(), &guard, &io.source, &mut sink)?;
                io.session
                    .commit(unix_ms(), &guard, &io.source, &mut sink)
                    .map(|_| ())
            })();
            drop(sink);
            drop(io);
            result
        });
        // IO closes outside every registry/task lock, before receipt-only
        // reconciliation. The original lease remains through the actual join.
        let _ = self.finish_stopped(
            &descriptor.identity,
            &descriptor,
            &lease,
            result.err(),
            park_byte_phase,
        );
        if let Ok(mut hosted) = handle.lock() {
            hosted.finish_running = false;
        }
        self.maintenance.note_returned_io();
    }

    pub(in super::super) fn restore_original_io(
        &self,
        identity: &UnifiedTransferIdentity,
        guard: &OwnerGuard,
    ) -> Result<OwnerLocalCopyIo, CoreError> {
        let task = self.task(identity)?;
        self.domain
            .manager
            .qualify_cross_volume_file_move_resume(&self.domain.actor, &self.context, &task)
            .map_err(file_error)?;
        let (source, mut sink) = self
            .domain
            .manager
            .resume_cross_volume_file_move(
                &self.domain.actor,
                &task.descriptor,
                &task.staging_id,
                &self.context,
            )
            .map_err(file_error)?;
        let session = PersistedTransferSession::restore(
            self.journal.clone(),
            self.scheduler.clone(),
            identity,
            self.context.clone(),
            unix_ms(),
            CoreLimits::default(),
            guard,
            &source,
            &mut sink,
        )?;
        Ok(OwnerLocalCopyIo {
            session,
            source,
            sink,
        })
    }

    pub(in super::super) fn original_guard(
        self: &Arc<Self>,
        descriptor: &UnifiedTransferDescriptor,
        lease: &Arc<Mutex<CanonicalTransferWorkerLease>>,
    ) -> Result<OwnerGuard, CoreError> {
        lease
            .lock()
            .map_err(|_| CoreError::EffectUncertain)?
            .check_original_identity(&descriptor.identity)?;
        let authorization = self
            .domain
            .manager
            .capture_cross_volume_move_authorization(&self.domain.actor, descriptor, &self.context)
            .map_err(file_error)?;
        Ok(OwnerGuard {
            runtime: Arc::downgrade(self),
            descriptor: descriptor.clone(),
            lease: Arc::clone(lease),
            authorization,
        })
    }

    pub(in super::super) fn finish_stopped(
        &self,
        identity: &UnifiedTransferIdentity,
        descriptor: &UnifiedTransferDescriptor,
        lease: &Arc<Mutex<CanonicalTransferWorkerLease>>,
        error: Option<CoreError>,
        park_byte_phase: bool,
    ) -> Result<(), CoreError> {
        let mut owned = lease.lock().map_err(|_| CoreError::EffectUncertain)?;
        owned.check_original_identity(identity)?;
        let task = self.task(identity)?;
        if park_byte_phase
            && unix_ms() < task.expires_at_unix_ms
            && matches!(
                task.progress.state,
                UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
            )
        {
            match self.domain.manager.qualify_cross_volume_file_move_resume(
                &self.domain.actor,
                &self.context,
                &task,
            ) {
                Ok(()) => return Ok(()),
                Err(FileError::Conflict | FileError::EffectUncertain) => (),
                Err(error) => return Err(file_error(error)),
            }
        }
        let outcome = self
            .domain
            .manager
            .settle_cross_volume_file_move_after_runner_stopped(
                &self.domain.actor,
                descriptor,
                &self.context,
                &mut owned,
                error.map(move_file_error),
            )
            .map_err(file_error)?;
        let task = self.task(identity)?;
        match outcome.effect.state {
            LocalFileEffectState::Applied => {
                let receipt = self
                    .domain
                    .manager
                    .lookup_cross_volume_file_move_receipt(
                        &self.domain.actor,
                        descriptor,
                        &self.context,
                    )
                    .map_err(file_error)?
                    .ok_or(CoreError::EffectUncertain)?;
                if task.receipt.as_ref() == Some(&receipt) {
                    return Ok(());
                }
                if !matches!(
                    task.progress.state,
                    UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
                ) {
                    return Err(CoreError::ReceiptMismatch);
                }
                let mut progress = task.progress.clone();
                progress.state = UnifiedTransferState::Completed;
                self.journal.save_canonical_task(
                    identity,
                    &progress,
                    task.revision,
                    task.sent_bytes,
                    None,
                    Some(&receipt),
                    unix_ms(),
                )?;
            }
            LocalFileEffectState::Partial | LocalFileEffectState::Rejected => {
                self.journal.settle_owner_local_copy_known_failure(
                    &self.context,
                    identity,
                    task.revision,
                    unix_ms(),
                    &mut owned,
                    |original| {
                        self.domain
                            .manager
                            .validate_cross_volume_file_move_known_failure(
                                &self.domain.actor,
                                &self.context,
                                original,
                            )
                            .map_err(file_error)
                    },
                )?;
                let _ = self
                    .domain
                    .manager
                    .retire_cross_volume_move_cache_after_runner_stopped(
                        &self.domain.actor,
                        &self.context,
                        descriptor,
                        &mut owned,
                    );
            }
            _ => return Err(CoreError::EffectUncertain),
        }
        Ok(())
    }
}
