//! Conversation bytes use the original canonical tasks, tickets and scheduler.
//! Native ports retain session/trust/membership and conversation authority.
use super::*;
use yichen_identity::PublicSigningKey;
use yichen_interconnect::binary_data::{
    ConversationMediaSourceAuthority, NativePersonalAppearanceSourceGrant,
    NativePersonalConversationMediaSourceGrant, PersonalAppearanceSourceAuthority,
};
use yichen_transfer::{ConversationMediaSnapshotStore, ConversationMediaUploadStage};
#[path = "conversation_media_lifecycle.rs"]
mod media_lifecycle;

pub(crate) trait ConversationMediaNativeHost: Send + Sync {
    fn capture_for_task(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Arc<dyn ConversationMediaNativeAuthority>, CoreError>;
}

pub(crate) trait ConversationMediaNativeAuthority: Send + Sync {
    fn expires_at_unix_ms(&self) -> u64;
    fn with_current(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
        point: AuthorizationPoint,
        effect: &mut dyn FnMut(&str, &str) -> Result<(), CoreError>,
    ) -> Result<(), CoreError>;
    /// Recapture current native/conversation authority, run the immutable byte
    /// effect and register its completed snapshot while that fence is held.
    fn with_commit(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        binding: &ConversationMediaTransferBindingV1,
        receipt: &TransferCommitReceipt,
        effect: &mut dyn FnMut(&str, &str) -> Result<(), CoreError>,
    ) -> Result<(), CoreError>;
    fn current_device_key(
        &self,
        context: &AuthenticatedTransferContext,
    ) -> Result<PublicSigningKey, CoreError>;
    fn personal_source(&self) -> Option<(PdiHostSourceRefV1, PdiSoftwareSourceRefV1)> {
        None
    }
    fn read_framework_source(
        &self,
        _context: &AuthenticatedTransferContext,
        _binding: &ConversationMediaTransferBindingV1,
        _offset: u64,
        _length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::SourceUnavailable)
    }
}

pub(crate) struct ConversationMediaTransferService {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    journal: Arc<PostgresTransferStore>,
    storage_generation: WorkspaceStorageGeneration,
    scheduler: SharedTransferScheduler,
    store: std::sync::OnceLock<ConversationMediaSnapshotStore>,
    native: Mutex<Arc<dyn ConversationMediaNativeHost>>,
    weak_self: Weak<ConversationMediaTransferService>,
    live_uploads: Mutex<BTreeMap<String, (PersistedTransferSession, MediaSink)>>,
    lifecycle: Arc<media_lifecycle::MediaLifecycle>,
}

impl DesktopTransferHostState {
    pub(crate) fn media_content_capability(
        &self,
        key: &str,
    ) -> Result<Option<Option<ConversationContentCapabilitiesV1>>, CoreError> {
        Ok(self
            .conversation_media_capabilities
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .get(key)
            .cloned())
    }
    pub(crate) fn remember_media_content_capability(
        &self,
        key: String,
        supported: Option<ConversationContentCapabilitiesV1>,
    ) -> Result<(), CoreError> {
        let mut cache = self
            .conversation_media_capabilities
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        if cache.len() >= 128
            && !cache.contains_key(&key)
            && let Some(first) = cache.keys().next().cloned()
        {
            cache.remove(&first);
        }
        cache.insert(key, supported);
        Ok(())
    }
    pub(crate) fn for_conversation_media(
        &self,
        app: &AppHandle,
        scope: &AuthenticatedInterconnectScope,
        key: &str,
        native: Arc<dyn ConversationMediaNativeHost>,
    ) -> Result<Arc<ConversationMediaTransferService>, CoreError> {
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(scope)
            .map_err(|_| CoreError::Revoked)?;
        let (journal, storage_generation) = app.state::<DesktopPostgresState>()
            .transfer_storage_for_workspace(scope.profile.workspace_database_key())
            .map_err(|_| CoreError::StorageUnavailable)?;
        let key = fingerprint(&(&scope.epoch, scope.profile.workspace_database_key(), key, storage_generation.id()))?;
        let mut services = self
            .conversation_media_hosts
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(service) = services.get(&key) {
            service.check_scope()?;
            *service
                .native
                .lock()
                .map_err(|_| CoreError::StorageUnavailable)? = native;
            return Ok(service.clone());
        }
        let lifecycle = services
            .values()
            .find(|service| {
                service.storage_generation.id() == storage_generation.id()
                    && service.scope.epoch == scope.epoch
                    && service.scope.profile.workspace_database_key()
                        == scope.profile.workspace_database_key()
            })
            .map(|service| service.lifecycle.clone())
            .unwrap_or_else(|| Arc::new(media_lifecycle::MediaLifecycle::default()));
        services.retain(|_, service| Arc::strong_count(service) > 1);
        if services.len() >= TASK_LIMIT {
            return Err(CoreError::LimitExceeded);
        }
        let service = Arc::new_cyclic(|weak_self| ConversationMediaTransferService {
            app: app.clone(),
            scope: scope.clone(),
            journal,
            storage_generation,
            scheduler: self.scheduler.clone(),
            store: std::sync::OnceLock::new(),
            native: Mutex::new(native),
            weak_self: weak_self.clone(),
            live_uploads: Mutex::new(BTreeMap::new()),
            lifecycle,
        });
        service.check_scope()?;
        services.insert(key, service.clone());
        Ok(service)
    }
}

struct MediaGuard {
    service: Arc<ConversationMediaTransferService>,
    binding: ConversationMediaTransferBindingV1,
    authority: Arc<dyn ConversationMediaNativeAuthority>,
}
impl AuthorizationGuard for MediaGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        self.service.check_scope()?;
        self.binding
            .validate_task(descriptor, &context.actor)
            .map_err(|_| CoreError::Conflict)?;
        if context.source_id != descriptor.identity.source_id
            || unix_ms() >= self.authority.expires_at_unix_ms()
        {
            return Err(CoreError::Revoked);
        }
        if let Some(task) = self.service.journal.canonical_task(&descriptor.identity)? {
            if task.actor != context.actor
                || task.descriptor != *descriptor
                || task.purpose
                    != Some(CanonicalTransferPurpose::ConversationMedia(
                        self.binding.clone(),
                    ))
            {
                return Err(CoreError::Conflict);
            }
            if point != AuthorizationPoint::RecoverReceipt
                && (terminal(task.progress.state)
                    || task.interruption_expired_at(unix_ms())
                    || unix_ms() >= task.expires_at_unix_ms && point != AuthorizationPoint::Resume
                    || matches!(
                        task.progress.state,
                        UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
                    ) && point != AuthorizationPoint::Resume)
            {
                return Err(CoreError::InvalidState);
            }
        } else if point != AuthorizationPoint::Enqueue {
            return Err(CoreError::Conflict);
        }
        self.authority
            .with_current(context, &self.binding, point, &mut |_, _| Ok(()))
    }
}

struct MediaSink {
    store: ConversationMediaSnapshotStore,
    stage: ConversationMediaUploadStage,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    binding: ConversationMediaTransferBindingV1,
    staging_id: String,
    scope_id: String,
    actor_id: String,
    authority: Arc<dyn ConversationMediaNativeAuthority>,
}
impl MediaSink {
    fn current(
        &self,
        point: AuthorizationPoint,
        effect: &mut dyn FnMut() -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        self.authority
            .with_current(&self.context, &self.binding, point, &mut |scope, actor| {
                if scope != self.scope_id || actor != self.actor_id {
                    return Err(CoreError::Revoked);
                }
                effect()
            })
    }
    fn check(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
    ) -> Result<(), CoreError> {
        if descriptor != &self.descriptor || staging != self.staging_id {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
    fn receipt(&self) -> Result<TransferCommitReceipt, CoreError> {
        let receipt = TransferCommitReceipt {
            identity: self.descriptor.identity.clone(),
            status: TransferCommitStatus::Committed,
            object: self.descriptor.sink.clone(),
            storage_owner: self.scope_id.clone(),
            actor: self.context.actor.clone(),
            size_bytes: self.descriptor.total_bytes,
            sha256: self.binding.blob_ref().sha256().to_owned(),
            receipt_id: format!(
                "conversation-media-{}",
                fingerprint(&(
                    &self.descriptor.identity,
                    &self.binding,
                    &self.scope_id,
                    &self.actor_id
                ))?
            ),
        };
        receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
        Ok(receipt)
    }
}
impl TransferSink for MediaSink {
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        self.check(descriptor, &self.staging_id)?;
        if context != &self.context {
            return Err(CoreError::Revoked);
        }
        self.current(AuthorizationPoint::RecoverReceipt, &mut || Ok(()))?;
        Ok(self.scope_id.clone())
    }
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.check(descriptor, staging)?;
        self.current(AuthorizationPoint::WriteStaging, &mut || {
            self.store.write_chunk(&self.stage, offset, bytes)
        })
    }
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_at(
            descriptor,
            staging,
            offset,
            length,
            AuthorizationPoint::Verify,
        )
    }
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_at(
            descriptor,
            staging,
            offset,
            length,
            AuthorizationPoint::Resume,
        )
    }
    fn qualify_resume(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.check(descriptor, staging)?;
        if context != &self.context {
            return Err(CoreError::Revoked);
        }
        self.current(AuthorizationPoint::Resume, &mut || Ok(()))
    }
    fn qualify_current_write(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.check(descriptor, staging)?;
        if context != &self.context {
            return Err(CoreError::Revoked);
        }
        self.current(AuthorizationPoint::WriteStaging, &mut || Ok(()))
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.check(request.descriptor, request.staging_id)?;
        if context != &self.context || request.sha256 != self.binding.blob_ref().sha256() {
            return Err(CoreError::Conflict);
        }
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        let receipt = self.receipt()?;
        let mut physical_done = false;
        self.authority
            .with_commit(
                context,
                request.descriptor,
                &self.binding,
                &receipt,
                &mut |scope, actor| {
                    if scope != self.scope_id || actor != self.actor_id {
                        return Err(CoreError::Revoked);
                    }
                    self.store.commit_upload(&self.stage, request.sha256)?;
                    physical_done = true;
                    Ok(())
                },
            )
            .map_err(|error| {
                if physical_done {
                    CoreError::EffectUncertain
                } else {
                    error
                }
            })?;
        Ok(receipt)
    }
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        self.check(descriptor, &self.staging_id)?;
        if context != &self.context {
            return Err(CoreError::Revoked);
        }
        let mut committed = false;
        self.current(AuthorizationPoint::RecoverReceipt, &mut || {
            committed = self.store.is_committed(&self.stage)?;
            Ok(())
        })?;
        if !committed {
            return Ok(None);
        }
        let receipt = self.receipt()?;
        self.authority
            .with_commit(
                context,
                descriptor,
                &self.binding,
                &receipt,
                &mut |scope, actor| {
                    if scope != self.scope_id || actor != self.actor_id {
                        return Err(CoreError::Revoked);
                    }
                    self.store.check_committed(&self.stage)
                },
            )
            .map_err(|_| CoreError::EffectUncertain)?;
        Ok(Some(receipt))
    }
}
impl MediaSink {
    fn read_at(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
        point: AuthorizationPoint,
    ) -> Result<Vec<u8>, CoreError> {
        self.check(descriptor, staging)?;
        let mut output = None;
        self.current(point, &mut || {
            output = Some(self.store.read_chunk(&self.stage, offset, length)?);
            Ok(())
        })?;
        output.ok_or(CoreError::SourceUnavailable)
    }
}

impl ConversationMediaTransferService {
    // The listener also owns ordinary files and appearance. A missing or
    // unavailable chat cache must not prevent those domains from starting.
    fn snapshots(&self) -> Result<&ConversationMediaSnapshotStore, CoreError> {
        if let Some(store) = self.store.get() {
            return Ok(store);
        }
        let root = self.scope.profile.paths().personal_workspace_directory();
        let store = ConversationMediaSnapshotStore::new(root.join("conversation-media-snapshots"))?;
        Ok(self.store.get_or_init(|| store))
    }

    pub(crate) fn snapshot_for_download(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<yichen_transfer::VerifiedConversationMediaSnapshot, CoreError> {
        if !matches!(binding, ConversationMediaTransferBindingV1::Download { .. }) {
            return Err(CoreError::InvalidContract);
        }
        let authority = self.authority(context, binding)?;
        let mut result = None;
        authority.with_current(
            context,
            binding,
            AuthorizationPoint::ReadSource,
            &mut |scope, _| {
                result = Some(self.snapshots()?.verified_snapshot(
                    scope,
                    binding.media_ref().ok_or(CoreError::InvalidContract)?,
                )?);
                Ok(())
            },
        )?;
        result.ok_or(CoreError::SourceUnavailable)
    }
    pub(crate) fn file_snapshot_for_download(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Option<yichen_transfer::VerifiedConversationFileSnapshot>, CoreError> {
        if !matches!(binding, ConversationMediaTransferBindingV1::FileDownload { .. }) {
            return Err(CoreError::InvalidContract);
        }
        let authority = self.authority(context, binding)?;
        let mut result = None;
        authority.with_current(
            context,
            binding,
            AuthorizationPoint::ReadSource,
            &mut |scope, _| {
                let file = binding.file_ref().ok_or(CoreError::InvalidContract)?;
                let store = self.snapshots()?;
                result = Some(if store.file_snapshot_available(scope, file)? {
                    Some(store.verified_file_snapshot(scope, file)?)
                } else {
                    None
                });
                Ok(())
            },
        )?;
        result.ok_or(CoreError::SourceUnavailable)
    }
    fn file_source_available(
        &self,
        context: &AuthenticatedTransferContext,
        guard: &MediaGuard,
    ) -> Result<bool, CoreError> {
        let ConversationMediaTransferBindingV1::FileDownload { binding } = &guard.binding else {
            return Ok(true);
        };
        let mut available = None;
        guard.authority.with_current(
            context,
            &guard.binding,
            AuthorizationPoint::ReadSource,
            &mut |scope, _| {
                available = Some(self.snapshots()?.file_snapshot_available(scope, &binding.file_ref)?);
                Ok(())
            },
        )?;
        available.ok_or(CoreError::SourceUnavailable)
    }
    pub(crate) fn has_task(
        &self,
        context: &AuthenticatedTransferContext,
        identity: &UnifiedTransferIdentity,
    ) -> Result<bool, CoreError> {
        self.check_scope()?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        identity
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        if identity.source_id != context.source_id {
            return Err(CoreError::AuthorizationDenied);
        }
        let Some(task) = self.journal.canonical_task(identity)? else {
            return Ok(false);
        };
        if task.actor != context.actor {
            return Err(CoreError::AuthorizationDenied);
        }
        self.binding(&task)?;
        Ok(true)
    }
    /// The trusted local bridge uses the same original canonical upload. This
    /// never publishes a message and never substitutes a new recovery intent.
    pub(crate) fn upload_local(
        self: &Arc<Self>,
        context: AuthenticatedTransferContext,
        request: TransferEnqueueRequest,
        source: &mut dyn TransferSource,
        now: u64,
    ) -> Result<TransferCommitReceipt, CoreError> {
        if !matches!(
            request.resource,
            TransferResourceRequest::ConversationMediaUpload { .. }
                | TransferResourceRequest::ConversationFileUpload { .. }
        ) {
            return Err(CoreError::InvalidContract);
        }
        let identity =
            canonical_transfer_identity(&context.source_id, &context.actor, &request.operation_id)
                .map_err(|_| CoreError::InvalidContract)?;
        self.manage(
            context.clone(),
            TransferManagementRequest::Enqueue { request },
            now,
        )?
        .ok_or(CoreError::SourceUnavailable)?;
        let _lease = self.lease(&identity)?;
        let task = self.owned(&context, &identity)?;
        if terminal(task.progress.state)
            || matches!(
                task.progress.state,
                UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
            )
        {
            let response = self.query(&context, task, now)?;
            if let TransferManagementResponse::Task {
                task,
                receipt: Some(receipt),
                ..
            } = response
                && task.state == UnifiedTransferState::Completed
            {
                return Ok(receipt);
            }
            return Err(CoreError::EffectUncertain);
        }
        if source.describe()?
            != (SourceSnapshot {
                object: task.descriptor.source.clone(),
                total_bytes: task.descriptor.total_bytes,
            })
        {
            return Err(CoreError::Conflict);
        }
        self.bind_activity(&task, &context)?;
        let _range = self.activity(&identity)?.ranges.register()?;
        let (mut session, mut sink, guard) = self.upload(&context, &task, now)?;
        let (_, checkpoint) = self
            .journal
            .resume_canonical_task(&identity)?
            .ok_or(CoreError::Conflict)?;
        let verified = checkpoint
            .verified_chunks
            .into_iter()
            .map(|chunk| (chunk.offset, chunk))
            .collect::<BTreeMap<_, _>>();
        let mut offset = 0;
        let runtime = self.app.state::<DesktopInterconnectState>();
        while offset < task.descriptor.total_bytes {
            guard.authorize(&context, &task.descriptor, AuthorizationPoint::ReadSource)?;
            let length = task
                .descriptor
                .chunk_length(offset)
                .map_err(|_| CoreError::InvalidContract)?;
            if !verified.contains_key(&offset) {
                let bytes = source.read_chunk(&task.descriptor.source, offset, length)?;
                let digest = yichen_transfer::integrity::sha256(&bytes);
                session.receive_chunk(
                    &task.descriptor.source.version,
                    offset,
                    &bytes,
                    &digest,
                    now,
                    Instant::now() + Duration::from_secs(2),
                    &runtime.keepalive_stopped,
                    guard.as_ref(),
                    &mut sink,
                )?;
            }
            offset += u64::from(length);
        }
        session.verify_received(now, guard.as_ref(), source, &mut sink)?;
        session.commit(now, guard.as_ref(), source, &mut sink)?;
        self.journal.revoke_task_tickets(&identity)?;
        self.release_activity(&identity);
        session
            .task()
            .receipt
            .clone()
            .ok_or(CoreError::EffectUncertain)
    }
    fn check_scope(&self) -> Result<(), CoreError> {
        if !self.storage_generation.is_current() { return Err(CoreError::StorageUnavailable); }
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(&self.scope)
            .map_err(|_| CoreError::Revoked)
    }
    fn authority(
        &self,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Arc<dyn ConversationMediaNativeAuthority>, CoreError> {
        self.check_scope()?;
        let host = self
            .native
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .clone();
        let authority = host.capture_for_task(context, binding)?;
        if unix_ms() >= authority.expires_at_unix_ms() {
            return Err(CoreError::Revoked);
        }
        Ok(authority)
    }
    fn guard(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Arc<MediaGuard>, CoreError> {
        Ok(Arc::new(MediaGuard {
            service: self.clone(),
            binding: binding.clone(),
            authority: self.authority(context, binding)?,
        }))
    }
    fn binding<'a>(
        &self,
        task: &'a CanonicalTransferTask,
    ) -> Result<&'a ConversationMediaTransferBindingV1, CoreError> {
        match &task.purpose {
            Some(CanonicalTransferPurpose::ConversationMedia(binding)) => Ok(binding),
            _ => Err(CoreError::AuthorizationDenied),
        }
    }
    fn owned(
        &self,
        context: &AuthenticatedTransferContext,
        identity: &UnifiedTransferIdentity,
    ) -> Result<CanonicalTransferTask, CoreError> {
        let task = self
            .journal
            .canonical_task(identity)?
            .ok_or(CoreError::Conflict)?;
        if identity.source_id != context.source_id
            || task.actor != context.actor
            || task.visibility != TaskVisibility::Shared
        {
            return Err(CoreError::AuthorizationDenied);
        }
        self.binding(&task)?
            .validate_task(&task.descriptor, &context.actor)
            .map_err(|_| CoreError::Conflict)?;
        self.authority(context, self.binding(&task)?)?
            .with_current(
                context,
                self.binding(&task)?,
                AuthorizationPoint::RecoverReceipt,
                &mut |_, _| Ok(()),
            )?;
        Ok(task)
    }
    fn lease(
        &self,
        identity: &UnifiedTransferIdentity,
    ) -> Result<CanonicalTransferWorkerLease, CoreError> {
        let client = self
            .app
            .state::<DesktopPostgresState>()
            .connect_local_conversation_owner_for_scope(&self.scope)
            .map_err(|_| CoreError::StorageUnavailable)?;
        CanonicalTransferWorkerLease::try_acquire(client, identity)?.ok_or(CoreError::Conflict)
    }
    fn status(task: &CanonicalTransferTask) -> TransferTaskStatus {
        TransferTaskStatus {
            identity: task.descriptor.identity.clone(),
            category: TransferTaskCategory::File,
            direction: task.descriptor.direction,
            state: task.progress.state,
            total_bytes: task.descriptor.total_bytes,
            verified_bytes: task.progress.verified_bytes,
            sent_bytes: task.sent_bytes,
            accepted_sequence: task.accepted_sequence,
            revision: task.revision,
            display_name: None,
            owner: None,
            can_cancel: cancellable(task),
            error: None,
        }
    }
    fn response(&self, task: &CanonicalTransferTask) -> TransferManagementResponse {
        if terminal(task.progress.state)
            || matches!(
                task.progress.state,
                UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
            )
        {
            self.release_activity(&task.descriptor.identity);
        }
        TransferManagementResponse::Task {
            task: Self::status(task),
            acceptance: task.receiver_acceptance.clone(),
            receipt: task.receipt.clone(),
        }
    }
    fn sink(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        binding: &ConversationMediaTransferBindingV1,
        staging_id: &str,
        prepare: bool,
    ) -> Result<MediaSink, CoreError> {
        let authority = self.authority(context, binding)?;
        let mut captured = None;
        authority.with_current(
            context,
            binding,
            if prepare {
                AuthorizationPoint::Enqueue
            } else {
                AuthorizationPoint::RecoverReceipt
            },
            &mut |scope, actor| {
                let stage = if prepare {
                    self.snapshots()?.prepare_upload(
                        scope,
                        actor,
                        binding,
                        descriptor,
                        staging_id,
                        &context.actor,
                    )?
                } else {
                    self.snapshots()?.bind_upload(
                        scope,
                        actor,
                        binding,
                        descriptor,
                        staging_id,
                        &context.actor,
                    )?
                };
                captured = Some((scope.to_owned(), actor.to_owned(), stage));
                Ok(())
            },
        )?;
        let (scope_id, actor_id, stage) = captured.ok_or(CoreError::SourceUnavailable)?;
        Ok(MediaSink {
            store: self.snapshots()?.clone(),
            stage,
            descriptor: descriptor.clone(),
            context: context.clone(),
            binding: binding.clone(),
            staging_id: staging_id.into(),
            scope_id,
            actor_id,
            authority,
        })
    }
    fn ticket(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        task: &CanonicalTransferTask,
        now: u64,
        enqueue: bool,
    ) -> Result<TransferManagementResponse, CoreError> {
        let guard = self.guard(context, self.binding(task)?)?;
        guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
        self.bind_activity(task, context)?;
        let expiry = now
            .saturating_add(TICKET_LIFETIME_MS)
            .min(task.expires_at_unix_ms)
            .min(guard.authority.expires_at_unix_ms());
        let (token, ticket) =
            self.journal
                .create_task_ticket(&task.descriptor.identity, context, expiry, now)?;
        let binding = TransferTaskBinding {
            descriptor: task.descriptor.clone(),
            context: context.clone(),
            expires_at_unix_ms: task.expires_at_unix_ms,
        };
        let ticket = TransferTaskTicket {
            ticket_id: ticket.ticket_id,
            bearer: RemoteRegistrationSecret::new(token)
                .map_err(|_| CoreError::StorageUnavailable)?,
            expires_at_unix_ms: ticket.expires_at_unix_ms,
        };
        Ok(if enqueue {
            TransferManagementResponse::Enqueued {
                binding,
                ticket,
                task: Self::status(task),
            }
        } else {
            TransferManagementResponse::Ticket { binding, ticket }
        })
    }
    /// None is an authorized ordinary-file source whose owned snapshot is missing.
    pub(crate) fn manage(
        self: &Arc<Self>,
        context: AuthenticatedTransferContext,
        action: TransferManagementRequest,
        now: u64,
    ) -> Result<Option<TransferManagementResponse>, CoreError> {
        self.check_scope()?;
        action.validate().map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        let _work = self
            .app
            .state::<DesktopInterconnectState>()
            .register_owned_source_work()
            .map_err(|_| CoreError::Revoked)?;
        let _wake = self.lifecycle.maintenance.wake_after_intake();
        match action {
            TransferManagementRequest::Enqueue { request } => self.enqueue(context, request, now),
            TransferManagementRequest::Queue {
                after_sequence,
                limit,
            } => {
                let rows = self.journal.shared_canonical_tasks(
                    &context.source_id,
                    after_sequence,
                    limit,
                )?;
                let next_sequence =
                    (rows.len() == limit as usize).then(|| rows.last().unwrap().accepted_sequence);
                let tasks = rows
                    .iter()
                    .filter(|task| self.owned(&context, &task.descriptor.identity).is_ok())
                    .map(Self::status)
                    .collect();
                Ok(Some(TransferManagementResponse::Queue {
                    tasks,
                    next_sequence,
                }))
            }
            TransferManagementRequest::PrepareReceiverCommit { proof } => {
                self.accept_receiver(&context, proof, now).map(Some)
            }
            TransferManagementRequest::ReceiverReceipt { proof } => {
                self.receiver_receipt(&context, proof, now).map(Some)
            }
            other => {
                let identity = match &other {
                    TransferManagementRequest::Query { identity }
                    | TransferManagementRequest::RenewTicket { identity }
                    | TransferManagementRequest::Pause { identity, .. }
                    | TransferManagementRequest::Resume { identity, .. }
                    | TransferManagementRequest::Cancel { identity, .. }
                    | TransferManagementRequest::FinishUpload { identity, .. }
                    | TransferManagementRequest::VerifiedRanges { identity, .. } => identity,
                    _ => return Err(CoreError::InvalidContract),
                };
                let _lease = self.lease(identity)?;
                let task = self.owned(&context, identity)?;
                let binding = self.binding(&task)?.clone();
                let guard = self.guard(&context, &binding)?;
                match other {
                    TransferManagementRequest::Query { .. } => {
                        self.query(&context, task, now).map(Some)
                    }
                    TransferManagementRequest::FinishUpload {
                        expected_revision, ..
                    } => self.finish(&context, task, expected_revision, now).map(Some),
                    TransferManagementRequest::VerifiedRanges {
                        expected_revision,
                        after_offset,
                        limit,
                        ..
                    } => {
                        if task.descriptor.direction != TransferDirection::Upload {
                            return Err(CoreError::InvalidState);
                        }
                        guard.authorize(&context, &task.descriptor, AuthorizationPoint::Resume)?;
                        let page = self
                            .journal
                            .verified_canonical_chunks_page(
                                &task.descriptor.identity,
                                &task.actor,
                                expected_revision,
                                after_offset,
                                limit,
                            )?
                            .ok_or(CoreError::Conflict)?;
                        Ok(Some(TransferManagementResponse::VerifiedRanges { page }))
                    }
                    TransferManagementRequest::RenewTicket { .. }
                    | TransferManagementRequest::Resume { .. } => {
                        if !matches!(
                            task.progress.state,
                            UnifiedTransferState::Queued
                                | UnifiedTransferState::Admitted
                                | UnifiedTransferState::Transferring
                                | UnifiedTransferState::Paused
                                | UnifiedTransferState::Disconnected
                        ) {
                            return Err(CoreError::InvalidState);
                        }
                        if let TransferManagementRequest::Resume {
                            expected_revision, ..
                        } = other
                            && expected_revision != task.revision
                        {
                            return Err(CoreError::Conflict);
                        }
                        guard.authorize(&context, &task.descriptor, AuthorizationPoint::Resume)?;
                        if !self.qualify_resume(&context, &task, now, guard.as_ref())? {
                            return Ok(None);
                        }
                        let renewed = self.journal.renew_canonical_task_lease(
                            &task.descriptor.identity,
                            &context,
                            task.revision,
                            task.expires_at_unix_ms
                                .max(now.saturating_add(TASK_LIFETIME_MS)),
                            now,
                        )?;
                        let renewed = if matches!(
                            renewed.progress.state,
                            UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
                        ) {
                            let mut progress = renewed.progress.clone();
                            progress.state = UnifiedTransferState::Admitted;
                            self.journal.save_canonical_task(
                                &renewed.descriptor.identity,
                                &progress,
                                renewed.revision,
                                renewed.sent_bytes,
                                None,
                                None,
                                now,
                            )?
                        } else {
                            renewed
                        };
                        self.ticket(&context, &renewed, now, false).map(Some)
                    }
                    TransferManagementRequest::Pause {
                        expected_revision, ..
                    }
                    | TransferManagementRequest::Cancel {
                        expected_revision, ..
                    } => {
                        if task.revision != expected_revision || !cancellable(&task) {
                            return Err(CoreError::Conflict);
                        }
                        let mut progress = task.progress.clone();
                        progress.state =
                            if matches!(other, TransferManagementRequest::Cancel { .. }) {
                                UnifiedTransferState::Cancelled
                            } else {
                                UnifiedTransferState::Paused
                            };
                        let mut changed = None;
                        guard.authority.with_current(
                            &context,
                            &binding,
                            AuthorizationPoint::RecoverReceipt,
                            &mut |_, _| {
                                changed = Some(self.journal.save_canonical_task(
                                    &task.descriptor.identity,
                                    &progress,
                                    task.revision,
                                    task.sent_bytes,
                                    None,
                                    None,
                                    now,
                                )?);
                                Ok(())
                            },
                        )?;
                        self.journal
                            .revoke_task_tickets(&task.descriptor.identity)?;
                        Ok(Some(self.response(&changed.ok_or(CoreError::EffectUncertain)?)))
                    }
                    _ => Err(CoreError::InvalidContract),
                }
            }
        }
    }
    fn enqueue(
        self: &Arc<Self>,
        context: AuthenticatedTransferContext,
        request: TransferEnqueueRequest,
        now: u64,
    ) -> Result<Option<TransferManagementResponse>, CoreError> {
        let (binding, source, receiver) = match &request.resource {
            TransferResourceRequest::ConversationMediaUpload { binding, source } => (
                ConversationMediaTransferBindingV1::Upload {
                    binding: binding.clone(),
                },
                Some(source.clone()),
                None,
            ),
            TransferResourceRequest::ConversationMediaDownload { binding, receiver } => (
                ConversationMediaTransferBindingV1::Download {
                    binding: binding.clone(),
                },
                None,
                Some(receiver.clone()),
            ),
            TransferResourceRequest::FrameworkConversationMediaDownload { binding, receiver } => (
                ConversationMediaTransferBindingV1::FrameworkDownload {
                    binding: binding.clone(),
                },
                None,
                Some(receiver.clone()),
            ),
            TransferResourceRequest::ConversationFileUpload { binding, source } => (
                ConversationMediaTransferBindingV1::FileUpload { binding: binding.clone() },
                Some(source.clone()),
                None,
            ),
            TransferResourceRequest::ConversationFileDownload { binding, receiver } => (
                ConversationMediaTransferBindingV1::FileDownload { binding: binding.clone() },
                None,
                Some(receiver.clone()),
            ),
            _ => return Err(CoreError::AuthorizationDenied),
        };
        let identity =
            canonical_transfer_identity(&context.source_id, &context.actor, &request.operation_id)
                .map_err(|_| CoreError::InvalidContract)?;
        let request_sha256 = request
            .fingerprint()
            .map_err(|_| CoreError::InvalidContract)?;
        let _lease = self.lease(&identity)?;
        if let Some(task) = self.journal.canonical_task_by_operation(&identity)? {
            let task = self.owned(&context, &task.descriptor.identity)?;
            if task.request_sha256 != request_sha256 || self.binding(&task)? != &binding {
                return Err(CoreError::Conflict);
            }
            return if terminal(task.progress.state)
                || task.receiver_acceptance.is_some()
                || matches!(
                    task.progress.state,
                    UnifiedTransferState::Verifying
                        | UnifiedTransferState::Committing
                        | UnifiedTransferState::EffectUncertain
                        | UnifiedTransferState::Paused
                        | UnifiedTransferState::Disconnected
                ) {
                self.query(&context, task, now).map(Some)
            } else {
                if matches!(binding, ConversationMediaTransferBindingV1::FileDownload { .. }) {
                    let guard = self.guard(&context, &binding)?;
                    guard.authorize(&context, &task.descriptor, AuthorizationPoint::Resume)?;
                    if !self.file_source_available(&context, guard.as_ref())? {
                        return Ok(None);
                    }
                }
                self.ticket(&context, &task, now, true).map(Some)
            };
        }
        let object = binding.object().map_err(|_| CoreError::InvalidContract)?;
        let descriptor = UnifiedTransferDescriptor {
            identity,
            direction: if source.is_some() {
                TransferDirection::Upload
            } else {
                TransferDirection::Download
            },
            source: source.unwrap_or_else(|| object.clone()),
            sink: receiver
                .as_ref()
                .map_or_else(|| object.clone(), |receiver| receiver.destination.clone()),
            total_bytes: binding.blob_ref().byte_length(),
            chunk_bytes: request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256,
            expected_sha256: Some(binding.blob_ref().sha256().to_owned()),
        };
        binding
            .validate_task(&descriptor, &context.actor)
            .map_err(|_| CoreError::InvalidContract)?;
        if receiver
            .as_ref()
            .is_some_and(|receiver| match &context.actor {
                TransferActor::TrustedDevice { device_id, .. }
                | TransferActor::ServerMember { device_id, .. } => device_id != &receiver.device_id,
                _ => true,
            })
        {
            return Err(CoreError::AuthorizationDenied);
        }
        let guard = self.guard(&context, &binding)?;
        guard.authorize(&context, &descriptor, AuthorizationPoint::Enqueue)?;
        if !self.file_source_available(&context, guard.as_ref())? {
            return Ok(None);
        }
        let purpose = CanonicalTransferPurpose::ConversationMedia(binding.clone());
        self.journal.claim_canonical_intake_with_purpose(
            &descriptor.identity,
            &context.actor,
            &request_sha256,
            Some(&purpose),
        )?;
        let staging_id = format!("conversation-media-{}", descriptor.identity.transfer_id);
        if descriptor.direction == TransferDirection::Upload {
            self.sink(&context, &descriptor, &binding, &staging_id, true)?;
        }
        self.journal.record_canonical_intake_preparation(
            &descriptor.identity,
            &context.actor,
            &request_sha256,
            &purpose,
            &CanonicalTransferPreparation {
                descriptor: descriptor.clone(),
                staging_id: staging_id.clone(),
            },
        )?;
        let mut session = PersistedTransferSession::enqueue_with_purpose(
            self.journal.clone(),
            self.scheduler.clone(),
            descriptor,
            context.clone(),
            &request_sha256,
            receiver.as_ref(),
            Some(&purpose),
            staging_id,
            now.saturating_add(TASK_LIFETIME_MS),
            now,
            CoreLimits::default(),
            guard.as_ref(),
            TaskVisibility::Shared,
            None,
        )?;
        session.admit(now, guard.as_ref())?;
        self.ticket(&context, session.task(), now, true).map(Some)
    }
    fn qualify_resume(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        task: &CanonicalTransferTask,
        now: u64,
        guard: &dyn AuthorizationGuard,
    ) -> Result<bool, CoreError> {
        guard.authorize(context, &task.descriptor, AuthorizationPoint::Resume)?;
        if task.descriptor.direction == TransferDirection::Download {
            let authority = self.authority(context, self.binding(task)?)?;
            let mut available = true;
            authority.with_current(
                context,
                self.binding(task)?,
                AuthorizationPoint::Resume,
                &mut |scope, _| {
                    if let ConversationMediaTransferBindingV1::FileDownload { binding } =
                        self.binding(task)?
                    {
                        available = self.snapshots()?.file_snapshot_available(scope, &binding.file_ref)?;
                    } else if !matches!(
                        self.binding(task)?,
                        ConversationMediaTransferBindingV1::FrameworkDownload { .. }
                    ) {
                        self.snapshots()?
                            .verify_blob_snapshot(scope, self.binding(task)?.blob_ref())?;
                    }
                    Ok(())
                },
            )?;
            return Ok(available);
        } else {
            let mut sink = self.sink(
                context,
                &task.descriptor,
                self.binding(task)?,
                &task.staging_id,
                false,
            )?;
            let (current, mut checkpoint) = self
                .journal
                .resume_canonical_task(&task.descriptor.identity)?
                .ok_or(CoreError::Conflict)?;
            if current.revision != task.revision {
                return Err(CoreError::Conflict);
            }
            checkpoint.expires_at_unix_ms = checkpoint
                .expires_at_unix_ms
                .max(now.saturating_add(TASK_LIFETIME_MS));
            let source = DeclaredUploadSource(SourceSnapshot {
                object: task.descriptor.source.clone(),
                total_bytes: task.descriptor.total_bytes,
            });
            yichen_transfer::core::TransferSession::restore(
                checkpoint,
                task.descriptor.clone(),
                context.clone(),
                now,
                CoreLimits::default(),
                guard,
                &source,
                &mut sink,
            )?;
        }
        Ok(true)
    }
    fn upload(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        task: &CanonicalTransferTask,
        now: u64,
    ) -> Result<(PersistedTransferSession, MediaSink, Arc<MediaGuard>), CoreError> {
        if task.descriptor.direction != TransferDirection::Upload {
            return Err(CoreError::InvalidState);
        }
        let binding = self.binding(task)?;
        let guard = self.guard(context, binding)?;
        let cache_key = fingerprint(&(&task.descriptor.identity, context))?;
        if let Some((session, mut sink)) = self
            .live_uploads
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?
            .remove(&cache_key)
            && session.task().revision == task.revision
            && session.task().descriptor == task.descriptor
            && sink.context == *context
            && sink.binding == *binding
        {
            sink.authority = guard.authority.clone();
            return Ok((session, sink, guard));
        }
        let mut sink = self.sink(context, &task.descriptor, binding, &task.staging_id, false)?;
        let source = DeclaredUploadSource(SourceSnapshot {
            object: task.descriptor.source.clone(),
            total_bytes: task.descriptor.total_bytes,
        });
        let session = PersistedTransferSession::restore(
            self.journal.clone(),
            self.scheduler.clone(),
            &task.descriptor.identity,
            context.clone(),
            now,
            CoreLimits::default(),
            guard.as_ref(),
            &source,
            &mut sink,
        )?;
        Ok((session, sink, guard))
    }
    fn query(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        task: CanonicalTransferTask,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        if task.descriptor.direction == TransferDirection::Upload
            && matches!(
                task.progress.state,
                UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
            )
        {
            let guard = self.guard(context, self.binding(&task)?)?;
            let mut sink = self.sink(
                context,
                &task.descriptor,
                self.binding(&task)?,
                &task.staging_id,
                false,
            )?;
            if let Some(done) = PersistedTransferSession::recover_persisted_receipt(
                self.journal.as_ref(),
                &task.descriptor.identity,
                context,
                now,
                guard.as_ref(),
                &mut sink,
            )? {
                return Ok(self.response(&done));
            }
        }
        Ok(self.response(&task))
    }
    fn finish(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        task: CanonicalTransferTask,
        revision: u64,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        if task.descriptor.direction != TransferDirection::Upload {
            return Err(CoreError::InvalidState);
        }
        if terminal(task.progress.state)
            || matches!(
                task.progress.state,
                UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
            )
        {
            return self.query(context, task, now);
        }
        if task.revision != revision {
            return Err(CoreError::Conflict);
        }
        let (mut session, mut sink, guard) = self.upload(context, &task, now)?;
        let source = DeclaredUploadSource(SourceSnapshot {
            object: task.descriptor.source.clone(),
            total_bytes: task.descriptor.total_bytes,
        });
        session.verify_received(now, guard.as_ref(), &source, &mut sink)?;
        session.commit(now, guard.as_ref(), &source, &mut sink)?;
        self.journal
            .revoke_task_tickets(&task.descriptor.identity)?;
        Ok(self.response(session.task()))
    }
    fn accept_receiver(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        proof: TransferReceivedStreamProof,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        let _lease = self.lease(&proof.claims.descriptor.identity)?;
        let task = self.owned(context, &proof.claims.descriptor.identity)?;
        if proof.claims.context != *context {
            return Err(CoreError::AuthorizationDenied);
        }
        let authority = self.authority(context, self.binding(&task)?)?;
        let key = authority.current_device_key(context)?;
        verify_transfer_received_stream(&proof, &task.descriptor, &task.actor, &key)
            .map_err(|_| CoreError::Integrity)?;
        let mut accepted = None;
        authority.with_current(
            context,
            self.binding(&task)?,
            AuthorizationPoint::Commit,
            &mut |_, _| {
                accepted = Some(self.journal.accept_receiver_commit(
                    &proof.claims,
                    context,
                    task.revision,
                    now,
                )?);
                Ok(())
            },
        )?;
        let accepted = accepted.ok_or(CoreError::EffectUncertain)?;
        Ok(TransferManagementResponse::ReceiverCommitAccepted {
            acceptance: accepted
                .receiver_acceptance
                .clone()
                .ok_or(CoreError::EffectUncertain)?,
            task: Self::status(&accepted),
        })
    }
    fn receiver_receipt(
        self: &Arc<Self>,
        context: &AuthenticatedTransferContext,
        proof: TransferSignedReceiverReceipt,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        let _lease = self.lease(&proof.claims.receipt.identity)?;
        let task = self.owned(context, &proof.claims.receipt.identity)?;
        if task.receiver_acceptance.as_ref() != Some(&proof.claims.acceptance) {
            return Err(CoreError::Conflict);
        }
        let authority = self.authority(context, self.binding(&task)?)?;
        let key = authority.current_device_key(context)?;
        verify_transfer_receiver_receipt(&proof, &task.descriptor, &task.actor, &key)
            .map_err(|_| CoreError::Integrity)?;
        if let Some(receipt) = &task.receipt {
            if receipt != &proof.claims.receipt {
                return Err(CoreError::Conflict);
            }
            return Ok(self.response(&task));
        }
        let mut progress = task.progress.clone();
        progress.state = UnifiedTransferState::Completed;
        let mut done = None;
        authority.with_current(
            context,
            self.binding(&task)?,
            AuthorizationPoint::RecoverReceipt,
            &mut |_, _| {
                done = Some(self.journal.save_canonical_task(
                    &task.descriptor.identity,
                    &progress,
                    task.revision,
                    task.sent_bytes,
                    None,
                    Some(&proof.claims.receipt),
                    now,
                )?);
                Ok(())
            },
        )?;
        self.journal
            .revoke_task_tickets(&task.descriptor.identity)?;
        Ok(self.response(&done.ok_or(CoreError::EffectUncertain)?))
    }
}

impl BinaryTransferAuthority for ConversationMediaTransferService {
    fn begin_range(&self) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        self.app
            .state::<DesktopInterconnectState>()
            .register_owned_source_work()
            .map(|work| Some(Arc::new(work) as Arc<dyn BinaryRangeActivity>))
            .map_err(|_| BinaryDataError::Unauthorized)
    }
    fn begin_task_range(
        &self,
        request: &BinaryRangeRequest,
    ) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        let work = self
            .app
            .state::<DesktopInterconnectState>()
            .register_owned_source_work()
            .map_err(|_| BinaryDataError::Unauthorized)?;
        let activity = self
            .activity_by_id(&request.transfer_id)
            .map_err(binary_error)?;
        let range = activity.ranges.register().map_err(binary_error)?;
        Ok(Some(Arc::new((work, range))))
    }
    fn transport_observer(
        &self,
        grant: &AuthorizedBinaryTransfer,
        _: &BinaryRangeRequest,
    ) -> Result<
        Option<Arc<dyn yichen_interconnect::binary_data::BinaryRangeTransportObserver>>,
        BinaryDataError,
    > {
        let entry = self
            .activity(&grant.descriptor.identity)
            .map_err(binary_error)?;
        let stopped = Arc::clone(
            &self
                .app
                .state::<DesktopInterconnectState>()
                .keepalive_stopped,
        );
        Ok(Some(Arc::new(
            activity::QualifiedRangeObserver::new(entry.ranges.clone(), grant, stopped)
                .map_err(binary_error)?,
        )))
    }
    fn authorize(
        &self,
        ticket: &str,
        request: &BinaryRangeRequest,
    ) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        self.check_scope().map_err(binary_error)?;
        let now = unix_ms();
        let ticket = self
            .journal
            .task_ticket(ticket, now)
            .map_err(binary_error)?;
        self.owned(&ticket.context, &ticket.task.descriptor.identity)
            .map_err(binary_error)?;
        let grant = AuthorizedBinaryTransfer {
            context: ticket.context,
            descriptor: ticket.task.descriptor,
            ticket_binding: ticket.ticket_id,
            expires_at: SystemTime::now()
                + Duration::from_millis(ticket.expires_at_unix_ms.saturating_sub(now)),
        };
        self.reauthorize(&grant, request)?;
        Ok(grant)
    }
    fn reauthorize(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        self.check_scope().map_err(binary_error)?;
        let ticket = self
            .journal
            .task_ticket_binding(&grant.ticket_binding, unix_ms())
            .map_err(binary_error)?;
        if terminal(ticket.task.progress.state)
            || matches!(
                ticket.task.progress.state,
                UnifiedTransferState::Paused | UnifiedTransferState::Disconnected
            )
            || ticket.task.interruption_expired_at(unix_ms())
            || unix_ms() >= ticket.task.expires_at_unix_ms
            || ticket.task.receiver_acceptance.is_some()
        {
            return Err(BinaryDataError::Revoked);
        }
        if ticket.context != grant.context
            || ticket.task.descriptor != grant.descriptor
            || request.transfer_id != grant.descriptor.identity.transfer_id
            || request.direction != grant.descriptor.direction
            || request.object
                != if request.direction == TransferDirection::Download {
                    grant.descriptor.source.clone()
                } else {
                    grant.descriptor.sink.clone()
                }
            || grant.descriptor.chunk_length(request.offset).ok() != Some(request.length)
        {
            return Err(BinaryDataError::Unauthorized);
        }
        self.owned(&grant.context, &grant.descriptor.identity)
            .map_err(binary_error)?;
        let binding = self.binding(&ticket.task).map_err(binary_error)?;
        self.authority(&grant.context, binding)
            .map_err(binary_error)?
            .with_current(
                &grant.context,
                binding,
                if request.direction == TransferDirection::Download {
                    AuthorizationPoint::ReadSource
                } else {
                    AuthorizationPoint::WriteStaging
                },
                &mut |_, _| Ok(()),
            )
            .map_err(binary_error)
    }
}
impl ConversationMediaSourceAuthority for ConversationMediaTransferService {
    fn authorize_conversation_media_source(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<NativePersonalConversationMediaSourceGrant, BinaryDataError> {
        self.reauthorize(grant, request)?;
        let task = self
            .owned(&grant.context, &grant.descriptor.identity)
            .map_err(binary_error)?;
        let binding = self.binding(&task).map_err(binary_error)?;
        let authority = self
            .authority(&grant.context, binding)
            .map_err(binary_error)?;
        let (host, source) = authority
            .personal_source()
            .ok_or(BinaryDataError::Unauthorized)?;
        NativePersonalConversationMediaSourceGrant::capture_from_native_task(
            host,
            source,
            binding.clone(),
            grant.context.clone(),
            grant.descriptor.clone(),
        )
    }
}
impl BinaryTransferDomain for ConversationMediaTransferService {
    fn read_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError> {
        self.reauthorize(grant, request)?;
        let _lease = self
            .lease(&grant.descriptor.identity)
            .map_err(binary_error)?;
        let task = self
            .owned(&grant.context, &grant.descriptor.identity)
            .map_err(binary_error)?;
        let binding = self.binding(&task).map_err(binary_error)?;
        let authority = self
            .authority(&grant.context, binding)
            .map_err(binary_error)?;
        let scheduled = ScheduledTransfer {
            transfer_id: fingerprint(&task.descriptor.identity).map_err(binary_error)?,
            source_id: grant.context.source_id.clone(),
            principal_id: actor_key(&grant.context.actor),
            class: TrafficClass::Bulk,
            quantum_bytes: task.descriptor.chunk_bytes,
        };
        let runtime = self.app.state::<DesktopInterconnectState>();
        let _quantum = self
            .scheduler
            .acquire(
                scheduled,
                Instant::now() + Duration::from_secs(2),
                &runtime.keepalive_stopped,
            )
            .map_err(binary_error)?;
        if matches!(
            binding,
            ConversationMediaTransferBindingV1::FrameworkDownload { .. }
        ) {
            return authority
                .read_framework_source(&grant.context, binding, request.offset, request.length)
                .map_err(binary_error);
        }
        let mut output = None;
        authority
            .with_current(
                &grant.context,
                binding,
                AuthorizationPoint::ReadSource,
                &mut |scope, _| {
                    output = Some(self.snapshots()?.read_blob_snapshot(
                        scope,
                        binding.blob_ref(),
                        request.offset,
                        request.length,
                    )?);
                    Ok(())
                },
            )
            .map_err(binary_error)?;
        output.ok_or(BinaryDataError::Unavailable)
    }
    fn stage_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
        bytes: &[u8],
        sha256: &str,
        authority: &dyn BinaryTransferAuthority,
    ) -> Result<(), BinaryDataError> {
        authority.reauthorize(grant, request)?;
        let _lease = self
            .lease(&grant.descriptor.identity)
            .map_err(binary_error)?;
        let service = self
            .weak_self
            .upgrade()
            .ok_or(BinaryDataError::Unavailable)?;
        let task = self
            .owned(&grant.context, &grant.descriptor.identity)
            .map_err(binary_error)?;
        let now = unix_ms();
        let (mut session, mut sink, guard) = service
            .upload(&grant.context, &task, now)
            .map_err(binary_error)?;
        let runtime = self.app.state::<DesktopInterconnectState>();
        session
            .receive_chunk(
                &grant.descriptor.source.version,
                request.offset,
                bytes,
                sha256,
                now,
                Instant::now() + Duration::from_secs(2),
                &runtime.keepalive_stopped,
                guard.as_ref(),
                &mut sink,
            )
            .map_err(binary_error)?;
        authority.reauthorize(grant, request)?;
        let key =
            fingerprint(&(&grant.descriptor.identity, &grant.context)).map_err(binary_error)?;
        let mut cache = self
            .live_uploads
            .lock()
            .map_err(|_| BinaryDataError::Unavailable)?;
        if cache.len() >= TASK_LIMIT
            && !cache.contains_key(&key)
            && let Some(old) = cache.keys().next().cloned()
        {
            cache.remove(&old);
        }
        cache.insert(key, (session, sink));
        self.activity(&grant.descriptor.identity)
            .map_err(binary_error)?
            .ranges
            .note_success(&grant.context)
            .map_err(binary_error)
    }
    fn observe_sent(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        self.reauthorize(grant, request)?;
        let _lease = self
            .lease(&grant.descriptor.identity)
            .map_err(binary_error)?;
        let task = self
            .owned(&grant.context, &grant.descriptor.identity)
            .map_err(binary_error)?;
        self.journal
            .save_canonical_task(
                &task.descriptor.identity,
                &task.progress,
                task.revision,
                task.sent_bytes
                    .max(request.offset + u64::from(request.length)),
                None,
                None,
                unix_ms(),
            )
            .map_err(binary_error)?;
        let task = self
            .journal
            .canonical_task(&task.descriptor.identity)
            .map_err(binary_error)?
            .ok_or(BinaryDataError::Conflict)?;
        self.journal
            .record_canonical_range_success(
                &grant.descriptor.identity,
                &grant.context,
                task.revision,
                unix_ms(),
            )
            .map_err(binary_error)?;
        self.activity(&grant.descriptor.identity)
            .map_err(binary_error)?
            .ranges
            .note_success(&grant.context)
            .map_err(binary_error)
    }
}

fn actor_key(actor: &TransferActor) -> String {
    match actor {
        TransferActor::LocalCaller { caller_id, .. } => caller_id.clone(),
        TransferActor::ServerMember { member_id, .. } => member_id.clone(),
        TransferActor::TrustedDevice { owner_id, .. } => owner_id.clone(),
    }
}

/// Same listener and original range admission, with finite domain dispatch.
pub(crate) struct ConversationMediaBinaryComposition {
    media: Arc<ConversationMediaTransferService>,
    original_authority: Arc<dyn BinaryTransferAuthority>,
    original_domain: Arc<dyn BinaryTransferDomain>,
    original_personal: Option<Arc<dyn PersonalAppearanceSourceAuthority>>,
}
impl ConversationMediaBinaryComposition {
    pub(crate) fn new(
        media: Arc<ConversationMediaTransferService>,
        original_authority: Arc<dyn BinaryTransferAuthority>,
        original_domain: Arc<dyn BinaryTransferDomain>,
        original_personal: Option<Arc<dyn PersonalAppearanceSourceAuthority>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            media,
            original_authority,
            original_domain,
            original_personal,
        })
    }
    fn media(request: &BinaryRangeRequest) -> bool {
        request.object.domain == "conversation.media"
    }
}
impl BinaryTransferAuthority for ConversationMediaBinaryComposition {
    fn begin_range(&self) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        self.original_authority.begin_range()
    }
    fn begin_task_range(
        &self,
        request: &BinaryRangeRequest,
    ) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        if Self::media(request) {
            self.media.begin_task_range(request)
        } else {
            self.original_authority.begin_task_range(request)
        }
    }
    fn authorize(
        &self,
        ticket: &str,
        request: &BinaryRangeRequest,
    ) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        if Self::media(request) {
            self.media.authorize(ticket, request)
        } else {
            self.original_authority.authorize(ticket, request)
        }
    }
    fn reauthorize(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        if Self::media(request) {
            self.media.reauthorize(grant, request)
        } else {
            self.original_authority.reauthorize(grant, request)
        }
    }
    fn transport_observer(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<Option<Arc<dyn BinaryRangeTransportObserver>>, BinaryDataError> {
        if Self::media(request) {
            self.media.transport_observer(grant, request)
        } else {
            self.original_authority.transport_observer(grant, request)
        }
    }
}
impl BinaryTransferDomain for ConversationMediaBinaryComposition {
    fn read_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<Vec<u8>, BinaryDataError> {
        if Self::media(request) {
            self.media.read_chunk(grant, request)
        } else {
            self.original_domain.read_chunk(grant, request)
        }
    }
    fn stage_chunk(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
        bytes: &[u8],
        sha256: &str,
        authority: &dyn BinaryTransferAuthority,
    ) -> Result<(), BinaryDataError> {
        if Self::media(request) {
            self.media
                .stage_chunk(grant, request, bytes, sha256, authority)
        } else {
            self.original_domain
                .stage_chunk(grant, request, bytes, sha256, authority)
        }
    }
    fn observe_sent(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<(), BinaryDataError> {
        if Self::media(request) {
            self.media.observe_sent(grant, request)
        } else {
            self.original_domain.observe_sent(grant, request)
        }
    }
}
impl PersonalAppearanceSourceAuthority for ConversationMediaBinaryComposition {
    fn authorize_personal_source(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<NativePersonalAppearanceSourceGrant, BinaryDataError> {
        if Self::media(request) {
            return Err(BinaryDataError::Unauthorized);
        }
        self.original_personal
            .as_ref()
            .ok_or(BinaryDataError::Unauthorized)?
            .authorize_personal_source(grant, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::transfer_client_runtime::{ControlResponseContract, finish_control_response};
    use yichen_contracts::{TransferManagementRequest as Action, TransferManagementResponse as Response};
    use yichen_interconnect::client::ConversationMediaTransferExpectation;

    fn server_upload(file: bool) -> (RemoteAuthenticatedSession, ConversationMediaTransferExpectation, Action, Response) {
        let session = RemoteAuthenticatedSession {
            schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "server-session".into(),
            kind: RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("d".repeat(32)), workspace_id: "a".repeat(32),
            member_id: Some("b".repeat(32)), device_id: "c".repeat(32), person_id: "e".repeat(64),
            granted_capabilities: vec!["workspace.read".into()], policy_generation: 3,
            created_at_unix_ms: 1, idle_expires_at_unix_ms: 1_000, expires_at_unix_ms: 1_000,
        };
        let context = AuthenticatedTransferContext {
            source_id: session.workspace_id.clone(),
            actor: TransferActor::ServerMember { member_id: session.member_id.clone().unwrap(), device_id: session.device_id.clone() },
            session_binding: session.session_id.clone(), connection_epoch: 99,
        };
        let scope = PdiRelayScopeV1::Server {
            server_id: session.server_id.clone().unwrap(), workspace_id: session.workspace_id.clone(),
        };
        let publication = ConversationMediaPublicationV1::Human { mutation_id: "1".repeat(32) };
        let conversation_id = "e".repeat(32);
        let binding = if file {
            ConversationMediaTransferBindingV1::FileUpload { binding: ConversationFileUploadBindingV1 {
                version: 1, scope, conversation_id, publication,
                file_ref: ConversationFileRefV1 { version: 1, file_id: "2".repeat(32), sha256: "3".repeat(64),
                    byte_length: 72, mime_type: "application/octet-stream".into() },
            } }
        } else {
            ConversationMediaTransferBindingV1::Upload { binding: ConversationMediaUploadBindingV1 {
                version: 1, scope, conversation_id, publication,
                media_ref: ConversationMediaRefV1 { version: 1, media_id: "2".repeat(32), sha256: "3".repeat(64),
                    byte_length: 65_537, mime_type: "image/png".into(), width: 2, height: 3, animated: false },
            } }
        };
        let source = binding.object().unwrap();
        let resource = match &binding {
            ConversationMediaTransferBindingV1::FileUpload { binding } =>
                TransferResourceRequest::ConversationFileUpload { binding: binding.clone(), source },
            ConversationMediaTransferBindingV1::Upload { binding } =>
                TransferResourceRequest::ConversationMediaUpload { binding: binding.clone(), source },
            _ => unreachable!(),
        };
        let request = TransferEnqueueRequest {
            operation_id: "4".repeat(64), chunk_bytes: 65_536, resource,
        };
        let expected = ConversationMediaTransferExpectation::from_enqueue(
            AuthenticatedTransferContext {
                session_binding: "native-server-selection".into(), connection_epoch: 1, ..context.clone()
            },
            binding.clone(), &request,
        ).unwrap();
        let task = CanonicalTransferTask {
            descriptor: expected.descriptor.clone(), actor: context.actor.clone(), request_sha256: request.fingerprint().unwrap(),
            purpose: Some(CanonicalTransferPurpose::ConversationMedia(binding)), receiver_intent: None, receiver_acceptance: None,
            staging_id: "media-stage".into(), expires_at_unix_ms: 1_000,
            progress: yichen_transfer::core::TransferSessionProgress { state: UnifiedTransferState::Admitted,
                verified_bytes: 0, verified_chunk_count: 0, verified_sha256: None },
            visibility: TaskVisibility::Shared, display_name: None, accepted_sequence: 1, revision: 1, sent_bytes: 0,
            receipt: None, userdata_finalization: None, created_at_unix_ms: 1, updated_at_unix_ms: 1,
            disconnected_at_unix_ms: None, terminal_reason: None, cache_retired_at_unix_ms: None, last_activity_at_unix_ms: 1,
        };
        let status = ConversationMediaTransferService::status(&task);
        assert!(status.can_cancel);
        let response = Response::Enqueued {
            binding: TransferTaskBinding { descriptor: task.descriptor.clone(), context, expires_at_unix_ms: task.expires_at_unix_ms },
            ticket: TransferTaskTicket { ticket_id: "native-ticket".into(), bearer: RemoteRegistrationSecret::new("5".repeat(64)).unwrap(),
                expires_at_unix_ms: 500 }, task: status,
        };
        (session, expected, Action::Enqueue { request }, response)
    }

    fn server_control_response(session: &RemoteAuthenticatedSession, action: &Action,
        contract: ControlResponseContract<'_>, data: impl serde::Serialize,
        edit_wire: impl FnOnce(&mut RemoteResponseEnvelope<serde_json::Value>),
    ) -> Result<Response, &'static str> {
        use super::super::super::{successful_remote_response, transfer_wire_binding};
        contract.qualify_request(action, session, &session.device_id)?;
        let request = yichen_interconnect::client::transfer_request(&session.workspace_id, &session.session_id, action, 10).unwrap();
        transfer_wire_binding::validate_request(&request, action).unwrap();
        let mut response = successful_remote_response(&request, serde_json::to_value(data).unwrap(), 11);
        if let Some(binding) = &request.idempotency {
            response.idempotency = Some(IdempotencyResult::new(binding.key.clone(), IdempotencyResultOrigin::Executed).unwrap());
        }
        edit_wire(&mut response);
        let bytes = serde_json::to_vec(&RemoteWireResponse::Session { response: Box::new(response) }).unwrap();
        let wire: RemoteWireResponse = serde_json::from_slice(&bytes).unwrap();
        wire.validate().unwrap();
        finish_control_response(Ok(wire), (&request.request_id, request.idempotency.as_ref().map(|binding| binding.key.as_str())),
            action, session, &session.device_id, contract, || Ok(12))
    }

    #[test]
    fn conversation_media_server_control_accepts_cancellable_upload_and_its_queries() {
        for file in [false, true] {
            let (session, expected, enqueue, enqueued) = server_upload(file);
            let first = ControlResponseContract::ConversationMedia { expected: &expected, bound_context: None };
            let accepted = server_control_response(&session, &enqueue, first, &enqueued, |_| {}).unwrap();
            assert_eq!(accepted, enqueued);
            let Response::Enqueued { binding, ticket, task } = accepted else { unreachable!() };
            let query = Action::Query { identity: task.identity.clone() };
            let renewed = Action::RenewTicket { identity: task.identity.clone() };
            let task_response = Response::Task { task, acceptance: None, receipt: None };
            let subsequent = ControlResponseContract::ConversationMedia {
                expected: &expected, bound_context: Some(&binding.context),
            };
            // A query can also start a new view of the same previously admitted task.
            for contract in [first, subsequent] {
                assert_eq!(server_control_response(&session, &query, contract, &task_response, |_| {}).unwrap(), task_response);
            }
            let ticket = Response::Ticket { binding: binding.clone(), ticket };
            assert_eq!(server_control_response(&session, &renewed, subsequent, &ticket, |_| {}).unwrap(), ticket);
        }
    }

    #[test]
    fn conversation_media_server_control_rejects_crossed_intents_and_forged_responses() {
        let (session, expected, enqueue, enqueued) = server_upload(true);
        let initial = ControlResponseContract::ConversationMedia { expected: &expected, bound_context: None };
        for (field, value) in [
            ("/binding/context/source_id", serde_json::json!("9".repeat(32))),
            ("/binding/context/actor/member_id", serde_json::json!("9".repeat(32))),
            ("/binding/context/actor/device_id", serde_json::json!("9".repeat(32))),
            ("/binding/context/session_binding", serde_json::json!("wrong-session")),
            ("/binding/context/connection_epoch", serde_json::json!(0)),
            ("/binding/descriptor/sink/object_id", serde_json::json!("9".repeat(32))),
            ("/task/identity/transfer_id", serde_json::json!("9".repeat(64))),
            ("/ticket/expires_at_unix_ms", serde_json::json!(12)),
        ] {
            let mut data = serde_json::to_value(&enqueued).unwrap();
            *data.pointer_mut(field).unwrap() = value;
            assert_eq!(server_control_response(&session, &enqueue, initial, data, |_| {}),
                Err("remote.mutation_effect_uncertain"), "{field}");
        }
        assert_eq!(server_control_response(&session, &enqueue, initial, &enqueued, |wire| {
            wire.request_id = "9".repeat(32);
        }), Err("remote.mutation_effect_uncertain"));
        assert_eq!(server_control_response(&session, &enqueue, initial, &enqueued, |wire| {
            wire.idempotency = Some(IdempotencyResult::new("9".repeat(32), IdempotencyResultOrigin::Executed).unwrap());
        }), Err("remote.mutation_effect_uncertain"));
        let Response::Enqueued { mut binding, ticket, task } = enqueued else { unreachable!() };
        let query = Action::Query { identity: task.identity.clone() };
        let renewed = Action::RenewTicket { identity: task.identity.clone() };
        let bound = binding.context.clone();
        let subsequent = ControlResponseContract::ConversationMedia { expected: &expected, bound_context: Some(&bound) };
        binding.context.connection_epoch += 1;
        assert_eq!(server_control_response(&session, &renewed, subsequent, Response::Ticket { binding, ticket }, |_| {}),
            Err("remote.mutation_effect_uncertain"));

        let mut other = expected.clone();
        other.descriptor.identity = canonical_transfer_identity(&other.context.source_id, &other.context.actor, &"9".repeat(64)).unwrap();
        let crossed = ControlResponseContract::ConversationMedia { expected: &other, bound_context: Some(&bound) };
        assert_eq!(crossed.qualify_request(&query, &session, &session.device_id), Err("transfer.invalid_request"));
        assert_eq!(subsequent.qualify_request(&query, &session, &"9".repeat(32)), Err("remote.request_context_changed"));
        let mut foreign_session = session.clone();
        foreign_session.session_id = "other-session".into();
        assert_eq!(subsequent.qualify_request(&query, &foreign_session, &foreign_session.device_id), Err("remote.request_context_changed"));
        let mut wrong_task = task;
        wrong_task.identity = other.descriptor.identity;
        assert_eq!(server_control_response(&session, &query, subsequent,
            Response::Task { task: wrong_task, acceptance: None, receipt: None }, |_| {}),
            Err("remote.response_binding_invalid"));
    }

    #[test]
    fn conversation_media_server_control_leaves_standard_upload_cancellation_refused() {
        let (session, expected, _, enqueued) = server_upload(true);
        let Response::Enqueued { mut binding, ticket, mut task } = enqueued else { unreachable!() };
        binding.descriptor.source.domain = "native.file_selection".into();
        binding.descriptor.sink.domain = "workspace.file".into();
        let action = Action::Enqueue { request: TransferEnqueueRequest {
            operation_id: task.identity.idempotency_key.clone(), chunk_bytes: binding.descriptor.chunk_bytes,
            resource: TransferResourceRequest::FileUpload { parent_ref: "7".repeat(64), name: "fixture.bin".into(),
                overwrite: None, total_bytes: task.total_bytes, source: binding.descriptor.source.clone() },
        } };
        let media = ControlResponseContract::ConversationMedia { expected: &expected, bound_context: None };
        assert_eq!(media.qualify_request(&action, &session, &session.device_id), Err("transfer.invalid_request"));
        let standard = ControlResponseContract::Standard;
        let denied = Response::Enqueued { binding: binding.clone(), ticket: ticket.clone(), task: task.clone() };
        assert_eq!(server_control_response(&session, &action, standard, denied, |_| {}), Err("remote.mutation_effect_uncertain"));
        let query = Action::Query { identity: task.identity.clone() };
        assert_eq!(server_control_response(&session, &query, standard,
            Response::Task { task: task.clone(), acceptance: None, receipt: None }, |_| {}), Err("remote.response_invalid"));
        task.can_cancel = false;
        let valid = Response::Enqueued { binding, ticket, task };
        assert_eq!(server_control_response(&session, &action, standard, &valid, |_| {}).unwrap(), valid);
    }
}
impl ConversationMediaSourceAuthority for ConversationMediaBinaryComposition {
    fn authorize_conversation_media_source(
        &self,
        grant: &AuthorizedBinaryTransfer,
        request: &BinaryRangeRequest,
    ) -> Result<NativePersonalConversationMediaSourceGrant, BinaryDataError> {
        if !Self::media(request) {
            return Err(BinaryDataError::Unauthorized);
        }
        self.media
            .authorize_conversation_media_source(grant, request)
    }
}
