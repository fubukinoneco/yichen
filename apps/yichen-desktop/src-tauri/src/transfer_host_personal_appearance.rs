//! Appearance-only Personal composition over the original canonical journal,
//! scheduler and byte cache. Captured session references are not a new queue.
use super::*;
use yichen_identity::PublicSigningKey;
use yichen_interconnect::binary_data::{NativePersonalAppearanceSourceGrant, PersonalAppearanceSourceAuthority};

#[path = "transfer_host_personal_appearance_lifecycle.rs"]
mod personal_lifecycle;
use personal_lifecycle::PersonalTaskActivity;

pub(crate) trait PersonalAppearanceNativeAuthority: Send + Sync {
    fn current(&self, context: &AuthenticatedTransferContext, binding: &PersonalAppearanceTransferBinding,
        point: AuthorizationPoint) -> Result<(), CoreError>;
    fn asset(&self, source: &PdiSoftwareSourceRefV1, content_version: &str, asset_id: &str)
        -> Result<PersonalAppearanceTransferAsset, CoreError>;
    fn source(&self, binding: &PersonalAppearanceTransferBinding) -> Result<Box<dyn TransferSource + Send>, CoreError>;
    fn current_device_key(&self, context: &AuthenticatedTransferContext) -> Result<PublicSigningKey, CoreError>;
    fn with_commit(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        binding: &PersonalAppearanceTransferBinding,
        effect: &mut dyn FnMut() -> Result<TransferCommitReceipt, CoreError>) -> Result<TransferCommitReceipt, CoreError>;
    fn with_task_effect(&self, context: &AuthenticatedTransferContext, binding: &PersonalAppearanceTransferBinding,
        point: AuthorizationPoint, effect: &mut dyn FnMut() -> Result<(), CoreError>) -> Result<(), CoreError>;
    fn worker_lease(&self, identity: &UnifiedTransferIdentity) -> Result<CanonicalTransferWorkerLease, CoreError>;
}
pub(crate) trait PersonalAppearanceNativeHost: Send + Sync {
    fn capture_for_task(&self, context: &AuthenticatedTransferContext, binding: &PersonalAppearanceTransferBinding)
        -> Result<Arc<NativePersonalAppearanceTransferAdmission>, CoreError>;
}

/// Construct only at the original authenticated native PDI capture. Shape
/// validation here never substitutes for that caller's current session proof.
pub(crate) struct NativePersonalAppearanceTransferAdmission {
    context: AuthenticatedTransferContext,
    host: PdiHostSourceRefV1,
    source: PdiSoftwareSourceRefV1,
    expires_at_unix_ms: u64,
    authority: Arc<dyn PersonalAppearanceNativeAuthority>,
}
impl NativePersonalAppearanceTransferAdmission {
    pub(crate) fn from_native(context: AuthenticatedTransferContext, host: PdiHostSourceRefV1,
        source: PdiSoftwareSourceRefV1, expires_at_unix_ms: u64, authority: Arc<dyn PersonalAppearanceNativeAuthority>)
        -> Result<Arc<Self>, CoreError> {
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        let namespace = PersonalAppearanceTransferBinding::source_namespace(&host, &source).map_err(|_| CoreError::InvalidContract)?;
        if expires_at_unix_ms == 0 || context.source_id != namespace
            || !matches!(&context.actor, TransferActor::TrustedDevice { owner_id, .. } if owner_id == &host.person_id) {
            return Err(CoreError::AuthorizationDenied);
        }
        Ok(Arc::new(Self { context, host, source, expires_at_unix_ms, authority }))
    }
}

pub(crate) struct PersonalAppearanceTransferService {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    host: PdiHostSourceRefV1,
    journal: Arc<PostgresTransferStore>,
    storage_generation: WorkspaceStorageGeneration,
    scheduler: SharedTransferScheduler,
    cache: Arc<AppearanceCache>,
    native: Mutex<Arc<dyn PersonalAppearanceNativeHost>>,
    activity: Mutex<BTreeMap<String,Arc<PersonalTaskActivity>>>,
    maintenance: Arc<lifecycle::MaintenanceState>,
    weak_self: Weak<Self>,
}

impl DesktopTransferHostState {
    pub(crate) fn for_personal_appearance(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        host: PdiHostSourceRefV1, cache: Arc<AppearanceCache>, native: Arc<dyn PersonalAppearanceNativeHost>)
        -> Result<Arc<PersonalAppearanceTransferService>, CoreError> {
        host.validate().map_err(|_| CoreError::InvalidContract)?;
        if host.person_id != scope.native.owner_person_id || host.device_id != scope.native.device_id
            || host.source_workspace_id != scope.native.personal_workspace_id { return Err(CoreError::AuthorizationDenied); }
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope).map_err(|_| CoreError::Revoked)?;
        let (journal, storage_generation) = app.state::<DesktopPostgresState>()
            .transfer_storage_for_workspace(scope.profile.workspace_database_key())
            .map_err(|_| CoreError::StorageUnavailable)?;
        let key = fingerprint(&(&scope.epoch, scope.profile.workspace_database_key(), &host, storage_generation.id()))?;
        let mut hosts = self.personal_appearance_hosts.lock().map_err(|_| CoreError::StorageUnavailable)?;
        if let Some(service) = hosts.get(&key) {
            service.check_scope()?;
            *service.native.lock().map_err(|_| CoreError::StorageUnavailable)? = native;
            return Ok(service.clone());
        }
        hosts.retain(|_, service| Arc::strong_count(service) > 1);
        if hosts.len() >= 8 { return Err(CoreError::LimitExceeded); }
        let service = Arc::new_cyclic(|weak_self| PersonalAppearanceTransferService { app: app.clone(), scope: scope.clone(), host,
            journal, storage_generation, scheduler: self.scheduler.clone(), cache, native: Mutex::new(native),
            activity:Mutex::new(BTreeMap::new()),maintenance:Arc::new(lifecycle::MaintenanceState::default()),weak_self: weak_self.clone() });
        service.check_scope()?;
        hosts.insert(key, service.clone());
        Ok(service)
    }
}

struct PersonalGuard {
    service: Weak<PersonalAppearanceTransferService>,
    admission: Arc<NativePersonalAppearanceTransferAdmission>,
    binding: PersonalAppearanceTransferBinding,
}
impl AuthorizationGuard for PersonalGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint) -> Result<(), CoreError> {
        let service = self.service.upgrade().ok_or(CoreError::Revoked)?;
        service.check_scope()?;
        self.binding.validate_task(descriptor, &context.actor).map_err(|_| CoreError::AuthorizationDenied)?;
        if context != &self.admission.context || unix_ms() >= self.admission.expires_at_unix_ms
            || self.binding.host_source_ref != self.admission.host || self.binding.source_ref != self.admission.source {
            return Err(CoreError::Revoked);
        }
        if let Some(task) = service.journal.canonical_task(&descriptor.identity)? {
            if task.actor != context.actor || task.descriptor != *descriptor
                || task.purpose != Some(CanonicalTransferPurpose::PersonalAppearance(self.binding.clone())) { return Err(CoreError::Conflict); }
            if point != AuthorizationPoint::RecoverReceipt && (terminal(task.progress.state)
                || task.interruption_expired_at(unix_ms()) || unix_ms() >= task.expires_at_unix_ms && point != AuthorizationPoint::Resume
                || matches!(task.progress.state, UnifiedTransferState::Paused | UnifiedTransferState::Disconnected)
                    && point != AuthorizationPoint::Resume) { return Err(CoreError::InvalidState); }
        } else if point != AuthorizationPoint::Enqueue { return Err(CoreError::Conflict); }
        self.admission.authority.current(context, &self.binding, point)
    }
}
impl AppearanceCommitFence for PersonalGuard {
    fn with_commit(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        effect: &mut dyn FnMut() -> Result<TransferCommitReceipt, CoreError>) -> Result<TransferCommitReceipt, CoreError> {
        self.authorize(context, descriptor, AuthorizationPoint::Commit)?;
        self.admission.authority.with_commit(context, descriptor, &self.binding, effect)
    }
}

impl PersonalAppearanceTransferService {
    pub(crate) fn source_for_action(&self, action: &TransferManagementRequest, own: &PdiSoftwareSourceRefV1)
        -> Result<PdiSoftwareSourceRefV1, CoreError> {
        let identity = match action {
            TransferManagementRequest::Enqueue { request } => return match &request.resource {
                TransferResourceRequest::PersonalAppearanceDownload { source_ref, .. }
                    | TransferResourceRequest::PersonalAppearanceUpload { source_ref, .. } => Ok(source_ref.clone()),
                _ => Err(CoreError::AuthorizationDenied),
            },
            TransferManagementRequest::Queue { .. } => return Ok(own.clone()),
            TransferManagementRequest::Query { identity } | TransferManagementRequest::RenewTicket { identity }
                | TransferManagementRequest::Pause { identity, .. } | TransferManagementRequest::Resume { identity, .. }
                | TransferManagementRequest::Cancel { identity, .. } | TransferManagementRequest::FinishUpload { identity, .. }
                | TransferManagementRequest::VerifiedRanges { identity, .. } => identity,
            TransferManagementRequest::PrepareReceiverCommit { proof } => &proof.claims.descriptor.identity,
            TransferManagementRequest::ReceiverReceipt { proof } => &proof.claims.receipt.identity,
        };
        let task = self.journal.canonical_task(identity)?.ok_or(CoreError::Conflict)?;
        Ok(self.binding(&task)?.source_ref.clone())
    }
    fn check_scope(&self) -> Result<(), CoreError> {
        if !self.storage_generation.is_current() { return Err(CoreError::StorageUnavailable); }
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope).map_err(|_| CoreError::Revoked)
    }
    fn guard(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, binding: PersonalAppearanceTransferBinding)
        -> Arc<PersonalGuard> { Arc::new(PersonalGuard { service: self.weak_self.clone(), admission, binding }) }
    fn binding<'a>(&self, task: &'a CanonicalTransferTask) -> Result<&'a PersonalAppearanceTransferBinding, CoreError> {
        let Some(CanonicalTransferPurpose::PersonalAppearance(binding)) = &task.purpose else { return Err(CoreError::AuthorizationDenied); };
        binding.validate_task(&task.descriptor, &task.actor).map_err(|_| CoreError::Conflict)?;
        if binding.host_source_ref != self.host || task.visibility != TaskVisibility::Shared { return Err(CoreError::AuthorizationDenied); }
        Ok(binding)
    }
    fn owned(&self, admission: &NativePersonalAppearanceTransferAdmission, identity: &UnifiedTransferIdentity)
        -> Result<CanonicalTransferTask, CoreError> {
        self.check_scope()?;
        let task = self.journal.canonical_task(identity)?.ok_or(CoreError::Conflict)?;
        let binding = self.binding(&task)?;
        if task.actor != admission.context.actor || identity.source_id != admission.context.source_id
            || binding.host_source_ref != admission.host || binding.source_ref != admission.source { return Err(CoreError::AuthorizationDenied); }
        admission.authority.current(&admission.context, binding, AuthorizationPoint::RecoverReceipt)?;
        self.consume_observed_loss(identity,unix_ms())?;
        self.journal.canonical_task(identity)?.ok_or(CoreError::Conflict)
    }
    fn admission(&self, context: &AuthenticatedTransferContext, binding: &PersonalAppearanceTransferBinding)
        -> Result<Arc<NativePersonalAppearanceTransferAdmission>, CoreError> {
        let native = self.native.lock().map_err(|_| CoreError::StorageUnavailable)?.clone();
        let admission = native.capture_for_task(context, binding)?;
        if admission.context != *context || unix_ms() >= admission.expires_at_unix_ms { return Err(CoreError::Revoked); }
        Ok(admission)
    }
    fn status(&self, task: &CanonicalTransferTask) -> TransferTaskStatus {
        TransferTaskStatus { identity: task.descriptor.identity.clone(), category: TransferTaskCategory::Appearance,
            direction: task.descriptor.direction, state: task.progress.state, total_bytes: task.descriptor.total_bytes,
            verified_bytes: task.progress.verified_bytes, sent_bytes: task.sent_bytes, accepted_sequence: task.accepted_sequence,
            revision: task.revision, display_name: task.display_name.clone(), owner: None,
            can_cancel: task.descriptor.direction == TransferDirection::Download && !terminal(task.progress.state), error: None }
    }
    fn response(&self, task: &CanonicalTransferTask) -> TransferManagementResponse {
        TransferManagementResponse::Task { task: self.status(task), acceptance: task.receiver_acceptance.clone(), receipt: task.receipt.clone() }
    }
    fn ticket(&self, admission: &NativePersonalAppearanceTransferAdmission, task: &CanonicalTransferTask, now: u64, enqueue: bool)
        -> Result<TransferManagementResponse, CoreError> {
        let binding = self.binding(task)?;
        admission.authority.current(&admission.context, binding, AuthorizationPoint::Resume)?;
        self.bind_activity(task,&admission.context)?;
        let expiry = now.saturating_add(TICKET_LIFETIME_MS).min(task.expires_at_unix_ms).min(admission.expires_at_unix_ms);
        let (token, ticket) = self.journal.create_task_ticket(&task.descriptor.identity, &admission.context, expiry, now)?;
        let binding = TransferTaskBinding { descriptor: task.descriptor.clone(), context: admission.context.clone(), expires_at_unix_ms: task.expires_at_unix_ms };
        let ticket = TransferTaskTicket { ticket_id: ticket.ticket_id, bearer: RemoteRegistrationSecret::new(token)
            .map_err(|_| CoreError::StorageUnavailable)?, expires_at_unix_ms: ticket.expires_at_unix_ms };
        Ok(if enqueue { TransferManagementResponse::Enqueued { binding, ticket, task: self.status(task) } }
            else { TransferManagementResponse::Ticket { binding, ticket } })
    }

    pub(crate) fn manage(self: &Arc<Self>, admission: Arc<NativePersonalAppearanceTransferAdmission>,
        action: TransferManagementRequest, now: u64) -> Result<TransferManagementResponse, CoreError> {
        self.check_scope()?;
        action.validate().map_err(|_| CoreError::InvalidContract)?;
        if admission.host != self.host || now == 0 || now >= admission.expires_at_unix_ms { return Err(CoreError::Revoked); }
        let _work = self.app.state::<DesktopInterconnectState>().register_owned_source_work().map_err(|_| CoreError::Revoked)?;
        match action {
            TransferManagementRequest::Enqueue { request } => self.enqueue(admission, request, now),
            TransferManagementRequest::Queue { after_sequence, limit } => {
                let rows = self.journal.shared_canonical_tasks(&admission.context.source_id, after_sequence, limit)?;
                let next_sequence = (rows.len() == limit as usize).then(|| rows.last().unwrap().accepted_sequence);
                let mut tasks = Vec::new();
                for task in rows {
                    if self.owned(&admission, &task.descriptor.identity).is_ok() { tasks.push(self.status(&task)); }
                }
                Ok(TransferManagementResponse::Queue { tasks, next_sequence })
            }
            TransferManagementRequest::PrepareReceiverCommit { proof } => self.accept_receiver(admission, proof, now),
            TransferManagementRequest::ReceiverReceipt { proof } => self.receiver_receipt(admission, proof, now),
            other => {
                let identity = match &other {
                    TransferManagementRequest::Query { identity } | TransferManagementRequest::RenewTicket { identity }
                        | TransferManagementRequest::Pause { identity, .. } | TransferManagementRequest::Resume { identity, .. }
                        | TransferManagementRequest::Cancel { identity, .. } | TransferManagementRequest::FinishUpload { identity, .. }
                        | TransferManagementRequest::VerifiedRanges { identity, .. } => identity,
                    _ => return Err(CoreError::InvalidContract),
                };
                let task = self.owned(&admission, identity)?;
                match other {
                    TransferManagementRequest::Query { .. } => self.query(admission, task, now),
                    TransferManagementRequest::RenewTicket { .. } => self.renew(admission, task, now),
                    TransferManagementRequest::VerifiedRanges { expected_revision, after_offset, limit, .. } => {
                        if task.descriptor.direction != TransferDirection::Upload { return Err(CoreError::InvalidState); }
                        let page = self.journal.verified_canonical_chunks_page(&task.descriptor.identity, &task.actor,
                            expected_revision, after_offset, limit)?.ok_or(CoreError::Conflict)?;
                        admission.authority.current(&admission.context, self.binding(&task)?, AuthorizationPoint::Resume)?;
                        Ok(TransferManagementResponse::VerifiedRanges { page })
                    }
                    TransferManagementRequest::FinishUpload { expected_revision, .. } => self.finish(admission, task, expected_revision, now),
                    TransferManagementRequest::Pause { expected_revision, .. }
                    | TransferManagementRequest::Resume { expected_revision, .. }
                    | TransferManagementRequest::Cancel { expected_revision, .. } => {
                        if task.revision != expected_revision || task.receiver_acceptance.is_some()
                            || !matches!(task.progress.state,UnifiedTransferState::Queued|UnifiedTransferState::Admitted
                                |UnifiedTransferState::Transferring|UnifiedTransferState::Paused|UnifiedTransferState::Disconnected) {
                            return Err(CoreError::Conflict);
                        }
                        let _lease = admission.authority.worker_lease(&task.descriptor.identity)?;
                        let resume = matches!(other, TransferManagementRequest::Resume { .. });
                        let mut task=task;
                        if resume {
                            if !matches!(task.progress.state,UnifiedTransferState::Paused|UnifiedTransferState::Disconnected){return Err(CoreError::InvalidState);}
                            self.qualify_resume(admission.clone(),&task,now)?;
                            task=self.journal.renew_canonical_task_lease(&task.descriptor.identity,&admission.context,task.revision,
                                task.expires_at_unix_ms.max(now.saturating_add(TASK_LIFETIME_MS)),now)?;
                        }
                        let mut progress = task.progress.clone();
                        progress.state = if resume { UnifiedTransferState::Admitted }
                            else if matches!(other, TransferManagementRequest::Cancel { .. }) { UnifiedTransferState::Cancelled }
                            else { UnifiedTransferState::Paused };
                        let mut updated=None;
                        admission.authority.with_task_effect(&admission.context,self.binding(&task)?,AuthorizationPoint::RecoverReceipt,&mut ||{
                            updated=Some(self.journal.save_canonical_task(&task.descriptor.identity, &progress, task.revision, task.sent_bytes, None, None, now)?);Ok(())
                        })?;
                        let updated=updated.ok_or(CoreError::EffectUncertain)?;
                        if resume { self.ticket(&admission, &updated, now, false) }
                        else { self.journal.revoke_task_tickets(&task.descriptor.identity)?;
                            if updated.progress.state==UnifiedTransferState::Cancelled{self.release_activity(&task.descriptor.identity);}
                            Ok(self.response(&updated)) }
                    }
                    _ => Err(CoreError::InvalidContract),
                }
            }
        }
    }

    fn qualify_resume(&self,admission:Arc<NativePersonalAppearanceTransferAdmission>,task:&CanonicalTransferTask,now:u64)
        ->Result<(),CoreError>{
        let binding=self.binding(task)?;
        let guard=self.guard(admission.clone(),binding.clone());
        guard.authorize(&admission.context,&task.descriptor,AuthorizationPoint::Resume)?;
        if task.descriptor.direction==TransferDirection::Download{
            self.cache.check_personal_source_checkpoint(&task.descriptor,&admission.context,&task.request_sha256,binding)?;
            let source=admission.authority.source(binding)?;
            if source.describe()? != (SourceSnapshot {object:task.descriptor.source.clone(),total_bytes:task.descriptor.total_bytes}){
                return Err(CoreError::Conflict);
            }
        }else{
            let context=admission.context.clone();
            let mut sink=self.cache.prepare_personal_asset_sink(binding,&task.descriptor,&context,&task.request_sha256,
                &self.scope.native.device_id,&self.scope.native.personal_workspace_id,guard.clone(),guard.clone(),now,AuthorizationPoint::Resume)?;
            let (current,mut checkpoint)=self.journal.resume_canonical_task(&task.descriptor.identity)?.ok_or(CoreError::Conflict)?;
            if current.revision!=task.revision{return Err(CoreError::Conflict);}
            checkpoint.expires_at_unix_ms=checkpoint.expires_at_unix_ms.max(now.saturating_add(TASK_LIFETIME_MS));
            let source=DeclaredPersonalUpload {snapshot:SourceSnapshot {object:task.descriptor.source.clone(),total_bytes:task.descriptor.total_bytes}};
            yichen_transfer::core::TransferSession::restore(checkpoint,task.descriptor.clone(),context,now,
                CoreLimits::default(),guard.as_ref(),&source,&mut sink)?;
        }
        Ok(())
    }

    fn renew(&self,admission:Arc<NativePersonalAppearanceTransferAdmission>,task:CanonicalTransferTask,now:u64)
        ->Result<TransferManagementResponse,CoreError>{
        if !matches!(task.progress.state,UnifiedTransferState::Queued|UnifiedTransferState::Admitted|UnifiedTransferState::Transferring){
            return Err(CoreError::InvalidState);
        }
        let _lease=admission.authority.worker_lease(&task.descriptor.identity)?;
        self.qualify_resume(admission.clone(),&task,now)?;
        let renewed=self.journal.renew_canonical_task_lease(&task.descriptor.identity,&admission.context,task.revision,
            task.expires_at_unix_ms.max(now.saturating_add(TASK_LIFETIME_MS)),now)?;
        self.ticket(&admission,&renewed,now,false)
    }

    fn enqueue(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, request: TransferEnqueueRequest, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        let (source, version, asset_id, receiver, upload_source) = match &request.resource {
            TransferResourceRequest::PersonalAppearanceDownload { source_ref, content_version, asset_id, receiver } =>
                (source_ref,content_version,asset_id,Some(receiver.clone()),None),
            TransferResourceRequest::PersonalAppearanceUpload { source_ref, content_version, asset_id, source } =>
                (source_ref,content_version,asset_id,None,Some(source.clone())),
            _ => return Err(CoreError::AuthorizationDenied),
        };
        if source != &admission.source { return Err(CoreError::AuthorizationDenied); }
        let identity = canonical_transfer_identity(&admission.context.source_id, &admission.context.actor,
            &request.operation_id).map_err(|_| CoreError::InvalidContract)?;
        let request_sha256 = request.fingerprint().map_err(|_| CoreError::InvalidContract)?;
        let _lease = admission.authority.worker_lease(&identity)?;
        if let Some(task) = self.journal.canonical_task_by_operation(&identity)? {
            let task=self.owned(&admission, &task.descriptor.identity)?;
            let binding = self.binding(&task)?;
            if task.request_sha256 != request_sha256 || binding.content_version != *version || binding.asset.asset_id != *asset_id {
                return Err(CoreError::Conflict);
            }
            return if terminal(task.progress.state) || task.receiver_acceptance.is_some()
                || matches!(task.progress.state, UnifiedTransferState::Verifying | UnifiedTransferState::Committing
                    | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected) {
                Ok(self.response(&task))
            } else { self.ticket(&admission, &task, now, true) };
        }
        let asset = admission.authority.asset(source, version, asset_id)?;
        let binding = PersonalAppearanceTransferBinding { host_source_ref: self.host.clone(), source_ref: source.clone(),
            content_version: version.clone(), asset };
        let object = binding.object().map_err(|_| CoreError::InvalidContract)?;
        let descriptor = UnifiedTransferDescriptor {
            identity, direction: if upload_source.is_some() { TransferDirection::Upload } else { TransferDirection::Download },
            source: upload_source.unwrap_or_else(|| object.clone()),
            sink: receiver.as_ref().map_or_else(|| object.clone(), |receiver| receiver.destination.clone()),
            total_bytes: binding.asset.byte_length, chunk_bytes: request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(binding.asset.sha256.clone()),
        };
        binding.validate_task(&descriptor, &admission.context.actor).map_err(|_| CoreError::AuthorizationDenied)?;
        if receiver.as_ref().is_some_and(|receiver| !matches!(&admission.context.actor,
            TransferActor::TrustedDevice { device_id, .. } if device_id == &receiver.device_id)) { return Err(CoreError::AuthorizationDenied); }
        let purpose = CanonicalTransferPurpose::PersonalAppearance(binding.clone());
        let guard = self.guard(admission.clone(), binding.clone());
        guard.authorize(&admission.context, &descriptor, AuthorizationPoint::Enqueue)?;
        self.journal.claim_canonical_intake_with_purpose(&descriptor.identity, &admission.context.actor,
            &request_sha256, Some(&purpose))?;
        let staging_id = if descriptor.direction == TransferDirection::Upload {
            self.cache.prepare_personal_asset_sink(&binding, &descriptor, &admission.context, &request_sha256,
                &self.scope.native.device_id, &self.scope.native.personal_workspace_id, guard.clone(), guard.clone(), now,AuthorizationPoint::Enqueue)?.staging_id
        } else {
            let source = admission.authority.source(&binding)?;
            self.cache.register_personal_source_checkpoint(&descriptor, &admission.context, &request_sha256,
                &binding, source.as_ref(), guard.as_ref(), now)?;
            format!("download-{}", descriptor.identity.transfer_id)
        };
        self.journal.record_canonical_intake_preparation(&descriptor.identity, &admission.context.actor,
            &request_sha256, &purpose, &CanonicalTransferPreparation { descriptor: descriptor.clone(), staging_id: staging_id.clone() })?;
        let mut session = PersistedTransferSession::enqueue_with_purpose(self.journal.clone(), self.scheduler.clone(),
            descriptor, admission.context.clone(), &request_sha256, receiver.as_ref(), Some(&purpose), staging_id,
            now.saturating_add(TASK_LIFETIME_MS), now, CoreLimits::default(), guard.as_ref(), TaskVisibility::Shared, None)?;
        session.admit(now, guard.as_ref())?;
        self.maintenance.note_work();
        self.ticket(&admission, session.task(), now, true)
    }

    fn query(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, task: CanonicalTransferTask, now: u64)
        -> Result<TransferManagementResponse, CoreError> {
        if task.descriptor.direction == TransferDirection::Upload
            && matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
            let _lease = admission.authority.worker_lease(&task.descriptor.identity)?;
            let binding = self.binding(&task)?;
            admission.authority.current(&admission.context, binding, AuthorizationPoint::RecoverReceipt)?;
            if let Some(receipt) = self.cache.lookup_transfer_asset_receipt(&task.descriptor, &admission.context,
                &self.scope.native.personal_workspace_id)? {
                let mut progress = task.progress.clone();
                progress.state = UnifiedTransferState::Completed;
                let recovered = self.journal.save_canonical_task(&task.descriptor.identity, &progress, task.revision,
                    task.sent_bytes, None, Some(&receipt), now)?;
                return Ok(self.response(&recovered));
            }
        }
        Ok(self.response(&task))
    }

    fn upload_session(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, task: &CanonicalTransferTask,
        now: u64) -> Result<(PersistedTransferSession, crate::pixel_ai_appearance_cache::PersonalAppearanceSink<'static>, Arc<PersonalGuard>), CoreError> {
        if task.descriptor.direction != TransferDirection::Upload { return Err(CoreError::InvalidState); }
        let binding = self.binding(task)?.clone();
        let guard = self.guard(admission.clone(), binding.clone());
        let mut sink = self.cache.prepare_personal_asset_sink(&binding, &task.descriptor, &admission.context,
            &task.request_sha256, &self.scope.native.device_id, &self.scope.native.personal_workspace_id,
            guard.clone(), guard.clone(), now,AuthorizationPoint::Resume)?;
        if sink.staging_id != task.staging_id { return Err(CoreError::Conflict); }
        let source = DeclaredPersonalUpload { snapshot: SourceSnapshot {
            object: task.descriptor.source.clone(), total_bytes: task.descriptor.total_bytes } };
        let session = PersistedTransferSession::restore(self.journal.clone(), self.scheduler.clone(),
            &task.descriptor.identity, admission.context.clone(), now, CoreLimits::default(), guard.as_ref(), &source, &mut sink)?;
        Ok((session,sink,guard))
    }

    fn finish(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, task: CanonicalTransferTask,
        expected_revision: u64, now: u64) -> Result<TransferManagementResponse, CoreError> {
        if task.descriptor.direction != TransferDirection::Upload { return Err(CoreError::InvalidState); }
        if terminal(task.progress.state) || matches!(task.progress.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
            return self.query(admission, task, now);
        }
        if task.revision != expected_revision { return Err(CoreError::Conflict); }
        self.bind_activity(&task,&admission.context)?;
        let activity=self.activity(&task.descriptor.identity)?;
        let _task_work=activity.ranges.register()?;
        let lease = Arc::new(Mutex::new(admission.authority.worker_lease(&task.descriptor.identity)?));
        let (mut session, mut sink, current) = self.upload_session(admission.clone(), &task, now)?;
        let verification = VerificationGuard { current, lease: lease.clone() };
        let mut sink = VerificationSink { inner: &mut sink, lease,
            #[cfg(test)] commit_barrier: None };
        let source=DeclaredPersonalUpload {snapshot:SourceSnapshot {object:task.descriptor.source.clone(),total_bytes:task.descriptor.total_bytes}};
        session.verify_received(now, &verification, &source, &mut sink)?;
        session.commit(now, &verification, &source, &mut sink)?;
        self.journal.revoke_task_tickets(&task.descriptor.identity)?;
        self.release_activity(&task.descriptor.identity);
        Ok(self.response(session.task()))
    }

    fn accept_receiver(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, proof: TransferReceivedStreamProof,
        now: u64) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned(&admission, &proof.claims.descriptor.identity)?;
        let binding = self.binding(&task)?;
        if proof.claims.context != admission.context { return Err(CoreError::AuthorizationDenied); }
        admission.authority.current(&admission.context, binding, AuthorizationPoint::Commit)?;
        let key = admission.authority.current_device_key(&admission.context)?;
        verify_transfer_received_stream(&proof, &task.descriptor, &task.actor, &key).map_err(|_| CoreError::Integrity)?;
        self.bind_activity(&task,&admission.context)?;
        let activity=self.activity(&task.descriptor.identity)?;
        let _idle=activity.ranges.try_idle()?.ok_or(CoreError::Conflict)?;
        let mut accepted = None;
        admission.authority.with_task_effect(&admission.context, binding, AuthorizationPoint::Commit, &mut || {
            accepted = Some(self.journal.accept_receiver_commit(&proof.claims, &admission.context, task.revision, now)?);
            Ok(())
        })?;
        let accepted = accepted.ok_or(CoreError::EffectUncertain)?;
        self.release_activity(&task.descriptor.identity);
        Ok(TransferManagementResponse::ReceiverCommitAccepted { acceptance: accepted.receiver_acceptance.clone()
            .ok_or(CoreError::EffectUncertain)?, task: self.status(&accepted) })
    }

    fn receiver_receipt(&self, admission: Arc<NativePersonalAppearanceTransferAdmission>, proof: TransferSignedReceiverReceipt,
        now: u64) -> Result<TransferManagementResponse, CoreError> {
        let task = self.owned(&admission, &proof.claims.receipt.identity)?;
        let binding = self.binding(&task)?;
        if task.receiver_acceptance.as_ref() != Some(&proof.claims.acceptance) { return Err(CoreError::Conflict); }
        admission.authority.current(&admission.context, binding, AuthorizationPoint::RecoverReceipt)?;
        let key = admission.authority.current_device_key(&admission.context)?;
        verify_transfer_receiver_receipt(&proof, &task.descriptor, &task.actor, &key).map_err(|_| CoreError::Integrity)?;
        if let Some(receipt) = &task.receipt {
            if receipt != &proof.claims.receipt { return Err(CoreError::Conflict); }
            return Ok(self.response(&task));
        }
        let mut progress = task.progress.clone();
        progress.state = UnifiedTransferState::Completed;
        let mut completed = None;
        admission.authority.with_task_effect(&admission.context, binding, AuthorizationPoint::RecoverReceipt, &mut || {
            completed = Some(self.journal.save_canonical_task(&task.descriptor.identity, &progress, task.revision,
                task.sent_bytes, None, Some(&proof.claims.receipt), now)?);
            Ok(())
        })?;
        let completed = completed.ok_or(CoreError::EffectUncertain)?;
        self.journal.revoke_task_tickets(&task.descriptor.identity)?;
        self.release_activity(&task.descriptor.identity);
        Ok(self.response(&completed))
    }
}

struct DeclaredPersonalUpload { snapshot: SourceSnapshot }
impl TransferSource for DeclaredPersonalUpload {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> { Ok(self.snapshot.clone()) }
    fn read_chunk(&mut self, _: &TransferObjectRef, _: u64, _: u32) -> Result<Vec<u8>, CoreError> { Err(CoreError::SourceUnavailable) }
}

impl BinaryTransferAuthority for PersonalAppearanceTransferService {
    fn begin_range(&self) -> Result<Option<Arc<dyn BinaryRangeActivity>>, BinaryDataError> {
        self.app.state::<DesktopInterconnectState>().register_owned_source_work()
            .map(|work| Some(Arc::new(work) as Arc<dyn BinaryRangeActivity>)).map_err(|_| BinaryDataError::Unauthorized)
    }
    fn begin_task_range(&self,request:&BinaryRangeRequest)->Result<Option<Arc<dyn BinaryRangeActivity>>,BinaryDataError>{
        let app_work=self.app.state::<DesktopInterconnectState>().register_owned_source_work().map_err(|_|BinaryDataError::Unauthorized)?;
        let activity=self.activity_by_id(&request.transfer_id).map_err(binary_error)?;
        let range_work=activity.ranges.register().map_err(binary_error)?;
        Ok(Some(Arc::new((app_work,range_work))))
    }
    fn authorize(&self, ticket: &str, request: &BinaryRangeRequest) -> Result<AuthorizedBinaryTransfer, BinaryDataError> {
        self.check_scope().map_err(binary_error)?;
        let now = unix_ms();
        let ticket = self.journal.task_ticket(ticket, now).map_err(binary_error)?;
        let binding = self.binding(&ticket.task).map_err(binary_error)?;
        let admission = self.admission(&ticket.context, binding).map_err(binary_error)?;
        let guard = self.guard(admission, binding.clone());
        guard.authorize(&ticket.context, &ticket.task.descriptor, if request.direction == TransferDirection::Download {
            AuthorizationPoint::ReadSource } else { AuthorizationPoint::WriteStaging }).map_err(binary_error)?;
        let grant = AuthorizedBinaryTransfer { context: ticket.context, descriptor: ticket.task.descriptor,
            ticket_binding: ticket.ticket_id, expires_at: SystemTime::now()+Duration::from_millis(ticket.expires_at_unix_ms.saturating_sub(now)) };
        self.reauthorize(&grant, request)?;
        Ok(grant)
    }
    fn reauthorize(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest) -> Result<(), BinaryDataError> {
        self.check_scope().map_err(binary_error)?;
        let ticket = self.journal.task_ticket_binding(&grant.ticket_binding, unix_ms()).map_err(binary_error)?;
        let binding = self.binding(&ticket.task).map_err(binary_error)?;
        let admission = self.admission(&ticket.context, binding).map_err(binary_error)?;
        if ticket.context != grant.context || ticket.task.descriptor != grant.descriptor
            || request.transfer_id != grant.descriptor.identity.transfer_id || request.direction != grant.descriptor.direction
            || request.object != if request.direction == TransferDirection::Download { grant.descriptor.source.clone() } else { grant.descriptor.sink.clone() }
            || grant.descriptor.chunk_length(request.offset).ok() != Some(request.length) { return Err(BinaryDataError::Unauthorized); }
        self.guard(admission, binding.clone()).authorize(&grant.context, &grant.descriptor,
            if request.direction == TransferDirection::Download { AuthorizationPoint::ReadSource } else { AuthorizationPoint::WriteStaging })
            .map_err(binary_error)
    }
    fn transport_observer(&self,grant:&AuthorizedBinaryTransfer,_:&BinaryRangeRequest)
        ->Result<Option<Arc<dyn yichen_interconnect::binary_data::BinaryRangeTransportObserver>>,BinaryDataError>{
        let activity=self.activity(&grant.descriptor.identity).map_err(binary_error)?;
        let stopped=Arc::clone(&self.app.state::<DesktopInterconnectState>().keepalive_stopped);
        Ok(Some(Arc::new(activity::QualifiedRangeObserver::new(activity.ranges.clone(),grant,stopped).map_err(binary_error)?)))
    }
}

impl PersonalAppearanceSourceAuthority for PersonalAppearanceTransferService {
    fn authorize_personal_source(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest)
        -> Result<NativePersonalAppearanceSourceGrant, BinaryDataError> {
        self.reauthorize(grant, request)?;
        let task = self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Unauthorized)?;
        NativePersonalAppearanceSourceGrant::capture_from_native_task(self.binding(&task).map_err(binary_error)?.clone(),
            grant.context.clone(), grant.descriptor.clone())
    }
}

impl BinaryTransferDomain for PersonalAppearanceTransferService {
    fn read_chunk(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest) -> Result<Vec<u8>, BinaryDataError> {
        self.reauthorize(grant, request)?;
        let task = self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Unauthorized)?;
        let binding = self.binding(&task).map_err(binary_error)?;
        let admission = self.admission(&grant.context, binding).map_err(binary_error)?;
        let _lease = admission.authority.worker_lease(&task.descriptor.identity).map_err(binary_error)?;
        self.cache.check_personal_source_checkpoint(&task.descriptor, &grant.context, &task.request_sha256, binding).map_err(binary_error)?;
        let principal = match &grant.context.actor { TransferActor::TrustedDevice { owner_id, .. } => owner_id, _ => return Err(BinaryDataError::Unauthorized) };
        let scheduled = ScheduledTransfer { transfer_id: fingerprint(&task.descriptor.identity).map_err(binary_error)?, source_id: grant.context.source_id.clone(),
            principal_id: principal.clone(), class: TrafficClass::Bulk, quantum_bytes: task.descriptor.chunk_bytes };
        let runtime = self.app.state::<DesktopInterconnectState>();
        let stopped = &runtime.keepalive_stopped;
        let _quantum = self.scheduler.acquire(scheduled, Instant::now()+Duration::from_secs(2), stopped).map_err(binary_error)?;
        let mut source = admission.authority.source(binding).map_err(binary_error)?;
        if source.describe().map_err(binary_error)? != (SourceSnapshot { object: task.descriptor.source.clone(), total_bytes: task.descriptor.total_bytes }) {
            return Err(BinaryDataError::Conflict);
        }
        let bytes = source.read_chunk(&request.object, request.offset, request.length).map_err(binary_error)?;
        self.reauthorize(grant, request)?;
        Ok(bytes)
    }
    fn stage_chunk(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest, bytes: &[u8], sha256: &str,
        authority: &dyn BinaryTransferAuthority) -> Result<(), BinaryDataError> {
        authority.reauthorize(grant, request)?;
        let task = self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Unauthorized)?;
        let binding = self.binding(&task).map_err(binary_error)?;
        let admission = self.admission(&grant.context, binding).map_err(binary_error)?;
        let _lease = admission.authority.worker_lease(&task.descriptor.identity).map_err(binary_error)?;
        let now = unix_ms();
        let (mut session, mut sink, guard) = self.upload_session(admission, &task, now).map_err(binary_error)?;
        let runtime = self.app.state::<DesktopInterconnectState>();
        let stopped = &runtime.keepalive_stopped;
        session.receive_chunk(&grant.descriptor.source.version, request.offset, bytes, sha256, now,
            Instant::now()+Duration::from_secs(2), stopped, guard.as_ref(), &mut sink).map_err(binary_error)?;
        authority.reauthorize(grant, request)?;
        let task=self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Conflict)?;
        self.journal.record_canonical_range_success(&grant.descriptor.identity,&grant.context,task.revision,unix_ms()).map_err(binary_error)?;
        self.activity(&grant.descriptor.identity).map_err(binary_error)?.ranges.note_success(&grant.context).map_err(binary_error)
    }
    fn observe_sent(&self, grant: &AuthorizedBinaryTransfer, request: &BinaryRangeRequest) -> Result<(), BinaryDataError> {
        self.reauthorize(grant, request)?;
        let task = self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Unauthorized)?;
        let binding=self.binding(&task).map_err(binary_error)?;
        let admission=self.admission(&grant.context,binding).map_err(binary_error)?;
        let _lease=admission.authority.worker_lease(&task.descriptor.identity).map_err(binary_error)?;
        let task=self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Unauthorized)?;
        self.journal.save_canonical_task(&task.descriptor.identity, &task.progress, task.revision,
            task.sent_bytes.max(request.offset+u64::from(request.length)), None, None, unix_ms()).map_err(binary_error)?;
        let task=self.journal.canonical_task(&grant.descriptor.identity).map_err(binary_error)?.ok_or(BinaryDataError::Conflict)?;
        self.journal.record_canonical_range_success(&grant.descriptor.identity,&grant.context,task.revision,unix_ms()).map_err(binary_error)?;
        self.activity(&grant.descriptor.identity).map_err(binary_error)?.ranges.note_success(&grant.context).map_err(binary_error)
    }
}
