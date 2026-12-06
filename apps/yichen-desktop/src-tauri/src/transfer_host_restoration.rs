//! Original-task restoration and technical leases. These ports retain current
//! domain authority and never infer bytes from sent-volume or a session refresh.
use super::*;

impl HostTransferRuntime {
    pub(super) fn prepare_upload_resume_lease(&self, task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext, sink: &dyn TransferSink,
        guard: &dyn AuthorizationGuard, now: u64, allow_renewal: bool)
        -> Result<CanonicalTransferTask, CoreError> {
        let Some(expiry) = allow_renewal.then(|| renewal_expiry(task, now)).flatten() else { return Ok(task.clone()); };
        guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
        sink.qualify_resume(&task.descriptor, &task.staging_id, context)?;
        guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
        // The caller has fenced its old cache under the original task lock.
        // Restore reads this exact CAS before any cached IO becomes usable.
        self.journal.renew_canonical_task_lease(&task.descriptor.identity, context, task.revision, expiry, now)
    }

    pub(super) fn renew_live_upload_after_range(&self, session: &mut PersistedTransferSession,
        context: &AuthenticatedTransferContext, sink: &dyn TransferSink,
        guard: &dyn AuthorizationGuard, now: u64) -> Result<(), CoreError> {
        let Some(expiry) = renewal_expiry(session.task(), now) else { return Ok(()); };
        sink.qualify_resume(&session.task().descriptor, &session.task().staging_id, context)?;
        session.renew_technical_lease(expiry, now, guard)
    }

    /// Called only after actual held/reopened source qualification, never as a
    /// standalone scope-to-file grant or a ticket-only extension.
    pub(super) fn renew_download_resume_lease(&self, task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext, binding: &DomainBinding, now: u64)
        -> Result<CanonicalTransferTask, CoreError> {
        let Some(expiry) = renewal_expiry(task, now) else { return Ok(task.clone()); };
        self.domain_authorize(context, &task.descriptor, binding, AuthorizationPoint::Resume)?;
        self.journal.renew_canonical_task_lease(&task.descriptor.identity, context, task.revision, expiry, now)
    }

    pub(super) fn restorable_download_handle(&self, session: &ServerSessionEstablished,
        context: &AuthenticatedTransferContext, task: &CanonicalTransferTask, now: u64)
        -> Result<Arc<HostedTaskHandle>, CoreError> {
        if let Ok(handle) = self.handle(&task.descriptor.identity) { return Ok(handle); }
        if task.descriptor.direction != TransferDirection::Download { return Err(CoreError::SourceUnavailable); }
        let (binding, io) = match task.descriptor.source.domain.as_str() {
            "system.local_file_manager" => {
                let domain = self.file_domain(session, context)?;
                let checkpoint = domain.manager.lookup_published_source_checkpoint(&domain.actor, context,
                    &task.descriptor, &task.request_sha256).map_err(file_error)?;
                let source = domain.manager.reopen_published_file_source(&domain.actor, context,
                    &checkpoint, FileTransferLimits::default(), now).map_err(file_error)?;
                (DomainBinding::File, HostedIo::FileDownload(HostedFileDownload { source: Some(source), checkpoint }))
            }
            "pixel.appearance" if matches!(&task.purpose,Some(CanonicalTransferPurpose::PersonalAppearance(_)))=>{
                let Some(CanonicalTransferPurpose::PersonalAppearance(expected))=&task.purpose else{return Err(CoreError::Conflict);};
                let host=self.host()?;let remote=RemoteCapabilitySession::from_established(session,&self.source_id,&session.session_id).map_err(|_|CoreError::AuthorizationDenied)?;
                let (source,binding)=host.capability_adapters.transfer_personal_appearance_host(&remote,&expected.source_ref,&expected.content_version,&expected.asset.asset_id,now)
                    .map_err(|_|CoreError::AuthorizationDenied)?;
                if &binding!=expected{return Err(CoreError::Conflict);}
                let source=Arc::new(source);
                let bound=DomainBinding::PersonalAppearance {binding,source};
                let bytes=self.reopen_appearance_source(session,task,&bound,now)?;
                (bound,HostedIo::AppearanceDownload(Some(bytes)))
            }
            "pixel.appearance" => {
                let cache = crate::server_pixel_room_appearance::cache_for_profile(&self.scope.profile)
                    .map_err(|_| CoreError::StorageUnavailable)?;
                let proof = cache.lookup_appearance_source_checkpoint(&task.descriptor, &task.actor, &task.request_sha256,
                    &self.scope.native.device_id, &self.scope.native.personal_workspace_id)?;
                let binding = DomainBinding::Appearance { member: proof.member, version: proof.version,
                    asset: proof.asset.asset_id, owner_member: proof.owner_member };
                let source = self.reopen_appearance_source(session, task, &binding, now)?;
                (binding, HostedIo::AppearanceDownload(Some(source)))
            }
            COMPONENT_USER_DATA_TRANSFER_DOMAIN => {
                let binding = userdata::binding(task)?;
                let source = self.capture_original_userdata_source(task, context)?;
                (binding, HostedIo::UserDataDownload(Some(source)))
            }
            _ => return Err(CoreError::SourceUnavailable),
        };
        let handle = Arc::new(HostedTaskHandle::new(HostedTask {
            identity: task.descriptor.identity.clone(), context: context.clone(), binding, io,
            restore_required: false, finish_running: false,
        }, &self.maintenance));
        handle.release_requested.store(true, std::sync::atomic::Ordering::Release);
        self.tasks.insert(task.descriptor.identity.transfer_id.clone(), handle.clone())?;
        self.maintenance.note_work();
        Ok(handle)
    }

    pub(super) fn restore_hosted_download(&self, hosted: &mut HostedTask,
        session: &ServerSessionEstablished, context: &AuthenticatedTransferContext,
        task: &CanonicalTransferTask, now: u64) -> Result<(), CoreError> {
        hosted.restore_required = true;
        self.domain_authorize(context, &task.descriptor, &hosted.binding, AuthorizationPoint::Resume)?;
        let binding = hosted.binding.clone();
        let expected = SourceSnapshot { object: task.descriptor.source.clone(), total_bytes: task.descriptor.total_bytes };
        match &mut hosted.io {
            HostedIo::FileDownload(download) => {
                let domain = self.file_domain(session, context)?;
                if download.source.is_none() {
                    download.source = Some(domain.manager.reopen_published_file_source(&domain.actor, context,
                        &download.checkpoint, FileTransferLimits::default(), now).map_err(file_error)?);
                }
                let source = download.source.as_mut().ok_or(CoreError::SourceUnavailable)?;
                source.reauthenticate_source(&domain.actor).map_err(file_error)?;
                if source.describe()? != expected { return Err(CoreError::Conflict); }
            }
            HostedIo::AppearanceDownload(source) => {
                if source.is_none() { *source = Some(self.reopen_appearance_source(session, task, &binding, now)?); }
                if source.as_ref().ok_or(CoreError::SourceUnavailable)?.describe()? != expected { return Err(CoreError::Conflict); }
            }
            HostedIo::UserDataDownload(source) => {
                if source.is_none() { *source = Some(self.capture_original_userdata_source(task, context)?); }
                userdata::qualify_source(source.as_ref().ok_or(CoreError::SourceUnavailable)?, &task.descriptor)?;
            }
            HostedIo::Upload { .. } | HostedIo::UploadUnavailable | HostedIo::LocalFileMove(_)
            | HostedIo::LocalFileMoveUnavailable => return Err(CoreError::Conflict),
        }
        let task = self.renew_download_resume_lease(task, context, &binding, now)?;
        let mut progress = task.progress.clone();
        if matches!(progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected) {
            progress.state = UnifiedTransferState::Admitted;
        }
        self.journal.save_canonical_task(&task.descriptor.identity, &progress, task.revision, task.sent_bytes, None, None, now)?;
        hosted.context = context.clone();
        hosted.restore_required = false;
        Ok(())
    }

    pub(super) fn rebind_active_task(self: &Arc<Self>, session: &ServerSessionEstablished,
        context: &AuthenticatedTransferContext, observed: &CanonicalTransferTask, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        let identity = &observed.descriptor.identity;
        let reservation = self.reserve_intake(identity, &observed.actor, &observed.request_sha256)?;
        let _serial = reservation.lock()?;
        self.rebind_active_task_serialized(session, context, observed, now)
    }

    /// The caller already holds the original operation's intake reservation.
    pub(super) fn rebind_active_task_serialized(self: &Arc<Self>, session: &ServerSessionEstablished,
        context: &AuthenticatedTransferContext, observed: &CanonicalTransferTask, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        let identity = &observed.descriptor.identity;
        let task = self.owned_task(identity, context)?;
        if task.revision != observed.revision || task.receiver_acceptance.is_some() || task.receipt.is_some()
            || !matches!(task.progress.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring) {
            return Err(CoreError::Conflict);
        }
        if task.descriptor.direction == TransferDirection::Upload {
            let old = self.handle(identity).ok();
            let mut idle = old.as_ref().map(|handle| handle.ranges.try_idle()?.ok_or(CoreError::Conflict)).transpose()?;
            if let Some(idle) = &idle { idle.require_no_pending_loss()?; }
            if let Some(handle) = &old {
                let mut hosted = handle.try_lock().map_err(|_| CoreError::Conflict)?;
                if hosted.finish_running { return Err(CoreError::Conflict); }
                self.restore_hosted_upload(&mut hosted, session, context, &task, now, None)?;
                idle.as_mut().ok_or(CoreError::Conflict)?.bind_context(context)?;
            } else {
                let restored = self.restore_upload(session, context, &task, None, now, true, None)?;
                self.tasks.insert(identity.transfer_id.clone(), Arc::new(HostedTaskHandle::new(restored, &self.maintenance)))?;
            }
        } else {
            let handle = self.restorable_download_handle(session, context, &task, now)?;
            let mut idle = handle.ranges.try_idle()?.ok_or(CoreError::Conflict)?;
            idle.require_no_pending_loss()?;
            let mut hosted = handle.try_lock().map_err(|_| CoreError::Conflict)?;
            self.restore_hosted_download(&mut hosted, session, context, &task, now)?;
            idle.bind_context(context)?;
            handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
        }
        self.journal.revoke_task_tickets(identity)?;
        let updated = self.owned_task(identity, context)?;
        self.ticket_response(&updated, context, now, false)
    }
}

fn renewal_expiry(task: &CanonicalTransferTask, now: u64) -> Option<u64> {
    (task.expires_at_unix_ms.saturating_sub(now) <= TASK_LIFETIME_MS / 2)
        .then(|| now.saturating_add(TASK_LIFETIME_MS).max(task.expires_at_unix_ms))
}
