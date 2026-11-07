//! Userdata uses the original intake, task, byte channel and receipt owners.
//! Display admission ends at capture; completed business dispatch is bound to
//! one control intent in that same canonical task row.
use super::*;
use crate::component_user_data::DesktopComponentUserDataState;
use crate::component_user_data::bulk::{PreparedUserDataBulkReplace, native};
use yichen_components::NetworkComponentInstanceOwner;
use yichen_transfer::{
    ClaimedUserDataFinalization, ComponentUserDataFinalizationIntent,
    ComponentUserDataFinalizationPhase, UserDataFinalizationClaimOutcome,
};

pub(super) fn purpose_binding(
    purpose: &CanonicalTransferPurpose,
) -> Result<&ComponentUserDataBinding, CoreError> {
    match purpose {
        CanonicalTransferPurpose::ComponentUserDataDownload { binding, .. }
        | CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(binding) => Ok(binding),
        _ => Err(CoreError::Conflict),
    }
}

pub(super) fn binding(task: &CanonicalTransferTask) -> Result<DomainBinding, CoreError> {
    let purpose = task.purpose.as_ref().ok_or(CoreError::Conflict)?;
    purpose_binding(purpose)?;
    purpose.validate_task(&task.descriptor, &task.actor)?;
    Ok(DomainBinding::UserData(purpose.clone()))
}

pub(super) fn completed_source_read(
    task: &CanonicalTransferTask,
    binding: &DomainBinding,
    point: AuthorizationPoint,
) -> bool {
    point == AuthorizationPoint::ReadSource
        && task.progress.state == UnifiedTransferState::Completed
        && task.receipt.is_some()
        && matches!((&task.purpose, binding),
            (Some(purpose @ CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_)),
             DomainBinding::UserData(bound)) if purpose == bound)
}

pub(super) fn qualify_source(
    source: &CapturedUserDataBulkSource,
    descriptor: &UnifiedTransferDescriptor,
) -> Result<(), CoreError> {
    if source.describe()?
        != (SourceSnapshot {
            object: descriptor.source.clone(),
            total_bytes: descriptor.total_bytes,
        })
        || descriptor.expected_sha256.as_deref() != Some(source.sha256())
    {
        return Err(CoreError::Conflict);
    }
    Ok(())
}

fn intent(purpose: &CanonicalTransferPurpose) -> Result<UserDataBulkIntent, CoreError> {
    match purpose {
        CanonicalTransferPurpose::ComponentUserDataDownload { operation, .. } => {
            Ok(match operation {
                ComponentUserDataDownloadOperation::Read => UserDataBulkIntent::Read,
                ComponentUserDataDownloadOperation::List => UserDataBulkIntent::List,
            })
        }
        CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_) => {
            Ok(UserDataBulkIntent::AtomicReplace)
        }
        _ => Err(CoreError::Conflict),
    }
}

impl HostTransferRuntime {
    pub(super) fn authorize_userdata_domain(
        &self,
        session: &ServerSessionEstablished,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        purpose: &CanonicalTransferPurpose,
        now: u64,
    ) -> Result<(), CoreError> {
        purpose.validate_task(descriptor, &context.actor)?;
        self.authorize_userdata_use_qualified(session, context, purpose, now)?;
        if self.transfer_context(session)? != *context {
            return Err(CoreError::AuthorizationDenied);
        }
        if let Some(task) = self.journal.canonical_task(&descriptor.identity)?
            && task.purpose.as_ref() != Some(purpose)
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    fn authorize_userdata_use(
        &self,
        context: &AuthenticatedTransferContext,
        purpose: &CanonicalTransferPurpose,
    ) -> Result<(), CoreError> {
        let (session, now) = self.qualify(context)?;
        self.authorize_userdata_use_qualified(&session, context, purpose, now)
    }

    fn authorize_userdata_use_qualified(
        &self,
        session: &ServerSessionEstablished,
        context: &AuthenticatedTransferContext,
        purpose: &CanonicalTransferPurpose,
        now: u64,
    ) -> Result<(), CoreError> {
        purpose.validate_actor(&context.actor)?;
        if self.transfer_context(session)? != *context {
            return Err(CoreError::AuthorizationDenied);
        }
        let captured = purpose_binding(purpose)?;
        if captured.host_owner_person_id != self.scope.native.owner_person_id
            || captured.host_personal_workspace_id != self.scope.native.personal_workspace_id
            || captured.member_id != session.member_id
        {
            return Err(CoreError::AuthorizationDenied);
        }
        let host = self.host()?;
        if !host
            .session_store
            .session_has_capability(&session.session_id, "workspace.read", now)
            .map_err(|_| CoreError::Revoked)?
        {
            return Err(CoreError::AuthorizationDenied);
        }
        let service = host
            .remote_components
            .as_ref()
            .ok_or(CoreError::SourceUnavailable)?;
        let operation = intent(purpose)?;
        crate::remote_component_ports::with_captured_ports_for_session(
            &self.app,
            &self.scope,
            session,
            None,
            |ports| {
                service.check_component_user_data_bulk_tool(
                    ports,
                    &captured.component_id,
                    operation,
                )
            },
        )
        .map_err(|_| CoreError::AuthorizationDenied)?;
        let shared = SharedMemberContext::from_authenticated_session(
            self.source_id.clone(),
            session.session_id.clone(),
        )
        .map_err(auth_error)?;
        let permission = format!("component:{}:use", captured.component_id);
        self.authorization
            .with_shared_effect_if_active(&shared, Some(&permission), now, || {
                Ok::<(), CoreError>(())
            })
            .map_err(effect_error)?;
        self.check_scope()
    }

    pub(super) fn capture_original_userdata_source(
        &self,
        task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
    ) -> Result<CapturedUserDataBulkSource, CoreError> {
        let binding = binding(task)?;
        if task.descriptor.direction != TransferDirection::Download {
            return Err(CoreError::Conflict);
        }
        self.domain_authorize(
            context,
            &task.descriptor,
            &binding,
            AuthorizationPoint::Resume,
        )?;
        let call = CapturedUserDataBulkCall::from_original_task(
            task.purpose.as_ref().ok_or(CoreError::Conflict)?,
            &task.descriptor,
            &task.actor,
            &self.scope.native.personal_workspace_id,
        )
        .map_err(|_| CoreError::Conflict)?;
        let source = self
            .app
            .try_state::<DesktopComponentUserDataState>()
            .ok_or(CoreError::SourceUnavailable)?
            .capture_member_bulk(call)
            .map_err(|_| CoreError::SourceUnavailable)?
            .ok_or(CoreError::SourceUnavailable)?;
        qualify_source(&source, &task.descriptor)?;
        self.domain_authorize(
            context,
            &task.descriptor,
            &binding,
            AuthorizationPoint::Resume,
        )?;
        Ok(source)
    }

    pub(super) fn enqueue_userdata(
        self: &Arc<Self>,
        session: &ServerSessionEstablished,
        context: AuthenticatedTransferContext,
        request: TransferEnqueueRequest,
        identity: UnifiedTransferIdentity,
        request_sha256: String,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        if let Some(task) = self.journal.canonical_task_by_operation(&identity)? {
            if task.actor != context.actor
                || task.request_sha256 != request_sha256
                || task.descriptor.identity != identity
            {
                return Err(CoreError::Conflict);
            }
            let binding = binding(&task)?;
            self.domain_authorize(
                &context,
                &task.descriptor,
                &binding,
                AuthorizationPoint::RecoverReceipt,
            )?;
            // A first preparation ACK can only be recovered while this task
            // still admits bytes. Later native steps query their bound task.
            if task.receiver_acceptance.is_some()
                || terminal(task.progress.state)
                || !matches!(
                    task.progress.state,
                    UnifiedTransferState::Admitted | UnifiedTransferState::Transferring
                )
            {
                return Err(CoreError::EffectUncertain);
            }
            let current = self.current_binding(&task, &context);
            let ticket = if matches!(&current, Ok(current) if current == &context) {
                self.ticket_response(&task, &context, now, true)?
            } else {
                self.rebind_active_task_serialized(session, &context, &task, now)?
            };
            let task = self.owned_task(&identity, &context)?;
            return self.userdata_preparation_response(&task, &context, &request, None, ticket);
        }
        let host = self.host()?;
        let service = host
            .remote_components
            .as_ref()
            .ok_or(CoreError::SourceUnavailable)?;
        crate::remote_component_ports::with_captured_ports_for_session(
            &self.app,
            &self.scope,
            session,
            Some(self),
            |ports| {
                let call = service.prepare_component_user_data_bulk_call(
                    ports, session, &request, &context, &identity, now,
                )?;
                let result = (|| {
                    let purpose = call.call().canonical_purpose();
                    self.authorize_userdata_use(&context, &purpose)?;
                    self.journal.check_canonical_intake_with_purpose(
                        &identity,
                        &context.actor,
                        &request_sha256,
                        Some(&purpose),
                    )?;
                    let expires = now
                        .checked_add(TASK_LIFETIME_MS)
                        .ok_or(CoreError::LimitExceeded)?;
                    let (descriptor, staging, binding, io, receiver, replacement) = match &request
                        .resource
                    {
                        TransferResourceRequest::ComponentUserDataDownload { receiver, .. } => {
                            if receiver.device_id != session.device_id {
                                return Err(CoreError::AuthorizationDenied);
                            }
                            let source = ports
                                .member_data
                                .ok_or(CoreError::SourceUnavailable)?
                                .user_data
                                .capture_member_bulk(call.call().clone())
                                .map_err(|_| CoreError::SourceUnavailable)?;
                            let Some(source) = source else {
                                // No descriptor/intake/task is made for a real missing read.
                                self.authorize_userdata_use(&context, &purpose)?;
                                return Ok(TransferManagementResponse::ComponentUserDataPrepared {
                                    preparation: call
                                        .call()
                                        .missing_response(&request)
                                        .map_err(|_| CoreError::Conflict)?,
                                });
                            };
                            let snapshot = source.describe()?;
                            let descriptor = UnifiedTransferDescriptor {
                                identity: identity.clone(),
                                direction: TransferDirection::Download,
                                source: snapshot.object,
                                sink: receiver.destination.clone(),
                                total_bytes: snapshot.total_bytes,
                                chunk_bytes: request.chunk_bytes,
                                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                                expected_sha256: Some(source.sha256().to_owned()),
                            };
                            let staging = format!("download-{}", identity.transfer_id);
                            self.record_userdata_preparation(
                                &descriptor,
                                &staging,
                                &context,
                                &request_sha256,
                                &purpose,
                            )?;
                            (
                                descriptor,
                                staging,
                                DomainBinding::UserData(purpose.clone()),
                                HostedIo::UserDataDownload(Some(source)),
                                Some(receiver.clone()),
                                None,
                            )
                        }
                        TransferResourceRequest::ComponentUserDataAtomicReplaceUpload {
                            source,
                            total_bytes,
                            sha256,
                            ..
                        } => {
                            let binding = DomainBinding::UserData(purpose.clone());
                            let guard = self.guard(&binding);
                            let previous = self.journal.canonical_intake_preparation(
                                &identity,
                                &context.actor,
                                &request_sha256,
                                &purpose,
                            )?;
                            let (descriptor, prepared) = match previous {
                                Some(facts) => {
                                    let saved =
                                        facts.preparation.ok_or(CoreError::EffectUncertain)?;
                                    if saved.descriptor.source != *source
                                        || saved.descriptor.total_bytes != *total_bytes
                                        || saved.descriptor.chunk_bytes != request.chunk_bytes
                                        || saved.descriptor.expected_sha256.as_ref() != Some(sha256)
                                    {
                                        return Err(CoreError::Conflict);
                                    }
                                    let descriptor = saved.descriptor;
                                    self.domain_authorize(
                                        &context,
                                        &descriptor,
                                        &binding,
                                        AuthorizationPoint::Enqueue,
                                    )?;
                                    let prepared = native::resume_prepared_atomic_replace_receiver(
                                        &self.app,
                                        call.host(),
                                        call.call().clone(),
                                        &descriptor,
                                        &saved.staging_id,
                                        &purpose,
                                        &context,
                                        guard.clone(),
                                    )?;
                                    (descriptor, prepared)
                                }
                                None => {
                                    self.journal.claim_canonical_intake_with_purpose(
                                        &identity,
                                        &context.actor,
                                        &request_sha256,
                                        Some(&purpose),
                                    )?;
                                    self.authorize_userdata_use(&context, &purpose)?;
                                    let prepared = native::prepare_atomic_replace_receiver(
                                        &self.app,
                                        call.host(),
                                        call.call().clone(),
                                        SourceSnapshot {
                                            object: source.clone(),
                                            total_bytes: *total_bytes,
                                        },
                                        sha256.clone(),
                                    )?;
                                    let descriptor = UnifiedTransferDescriptor {
                                        identity: identity.clone(),
                                        direction: TransferDirection::Upload,
                                        source: source.clone(),
                                        sink: prepared.object().clone(),
                                        total_bytes: *total_bytes,
                                        chunk_bytes: request.chunk_bytes,
                                        checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                                        expected_sha256: Some(sha256.clone()),
                                    };
                                    if prepared.purpose() != purpose {
                                        return Err(CoreError::Conflict);
                                    }
                                    self.journal
                                        .record_canonical_intake_preparation(
                                            &identity,
                                            &context.actor,
                                            &request_sha256,
                                            &purpose,
                                            &CanonicalTransferPreparation {
                                                descriptor: descriptor.clone(),
                                                staging_id: prepared.staging_id().to_owned(),
                                            },
                                        )
                                        .map_err(|_| CoreError::EffectUncertain)?;
                                    (descriptor, prepared)
                                }
                            };
                            let staging = prepared.staging_id().to_owned();
                            let (replacement, sink) = prepared.bind(
                                descriptor.clone(),
                                context.clone(),
                                guard.clone(),
                            )?;
                            let mut persisted = PersistedTransferSession::enqueue_with_purpose(
                                self.journal.clone(),
                                self.scheduler.clone(),
                                descriptor.clone(),
                                context.clone(),
                                &request_sha256,
                                None,
                                Some(&purpose),
                                staging.clone(),
                                expires,
                                now,
                                CoreLimits::default(),
                                guard.as_ref(),
                                TaskVisibility::Shared,
                                None,
                            )
                            .map_err(|_| CoreError::EffectUncertain)?;
                            persisted
                                .admit(now, guard.as_ref())
                                .map_err(|_| CoreError::EffectUncertain)?;
                            (
                                descriptor,
                                staging,
                                binding,
                                HostedIo::Upload {
                                    session: persisted,
                                    sink: HostedUploadSink::UserData(sink),
                                },
                                None,
                                Some(replacement),
                            )
                        }
                        _ => return Err(CoreError::InvalidContract),
                    };
                    if descriptor.direction == TransferDirection::Download {
                        let guard = self.guard(&binding);
                        let mut persisted = PersistedTransferSession::enqueue_with_purpose(
                            self.journal.clone(),
                            self.scheduler.clone(),
                            descriptor.clone(),
                            context.clone(),
                            &request_sha256,
                            receiver.as_ref(),
                            Some(&purpose),
                            staging,
                            expires,
                            now,
                            CoreLimits::default(),
                            guard.as_ref(),
                            TaskVisibility::Shared,
                            None,
                        )
                        .map_err(|_| CoreError::EffectUncertain)?;
                        persisted
                            .admit(now, guard.as_ref())
                            .map_err(|_| CoreError::EffectUncertain)?;
                    }
                    self.tasks.insert(
                        identity.transfer_id.clone(),
                        Arc::new(HostedTaskHandle::new(
                            HostedTask {
                                identity: identity.clone(),
                                context: context.clone(),
                                binding,
                                io,
                                restore_required: false,
                                finish_running: false,
                            },
                            &self.maintenance,
                        )),
                    )?;
                    let task = self.owned_task(&identity, &context)?;
                    let current = self
                        .current_binding(&task, &context)
                        .map_err(|_| CoreError::EffectUncertain)?;
                    self.userdata_ready_response(
                        &task,
                        &current,
                        &request,
                        replacement.as_ref(),
                        now,
                    )
                })();
                // The original instance lease is temporary admission only, including
                // Missing and failed capture. Accepted IO has its canonical owner.
                let finished = call.finish(now).map_err(|_| CoreError::EffectUncertain);
                Ok(finished.and(result))
            },
        )
        .map_err(|_| CoreError::AuthorizationDenied)?
    }

    fn record_userdata_preparation(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        context: &AuthenticatedTransferContext,
        request_sha256: &str,
        purpose: &CanonicalTransferPurpose,
    ) -> Result<(), CoreError> {
        self.domain_authorize(
            context,
            descriptor,
            &DomainBinding::UserData(purpose.clone()),
            AuthorizationPoint::Enqueue,
        )?;
        let prepared = CanonicalTransferPreparation {
            descriptor: descriptor.clone(),
            staging_id: staging.to_owned(),
        };
        if let Some(previous) = self.journal.canonical_intake_preparation(
            &descriptor.identity,
            &context.actor,
            request_sha256,
            purpose,
        )? {
            if previous.preparation.as_ref() != Some(&prepared) {
                return Err(CoreError::EffectUncertain);
            }
        } else {
            self.journal.claim_canonical_intake_with_purpose(
                &descriptor.identity,
                &context.actor,
                request_sha256,
                Some(purpose),
            )?;
            self.journal.record_canonical_intake_preparation(
                &descriptor.identity,
                &context.actor,
                request_sha256,
                purpose,
                &prepared,
            )?;
        }
        Ok(())
    }

    fn userdata_ready_response(
        &self,
        task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
        request: &TransferEnqueueRequest,
        replacement: Option<&PreparedUserDataBulkReplace>,
        now: u64,
    ) -> Result<TransferManagementResponse, CoreError> {
        let ticket = self.ticket_response(task, context, now, true)?;
        self.userdata_preparation_response(task, context, request, replacement, ticket)
    }

    fn userdata_preparation_response(
        &self,
        task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
        request: &TransferEnqueueRequest,
        replacement: Option<&PreparedUserDataBulkReplace>,
        response: TransferManagementResponse,
    ) -> Result<TransferManagementResponse, CoreError> {
        let (binding, ticket, status) = match response {
            TransferManagementResponse::Enqueued {
                binding,
                ticket,
                task,
            } => (binding, ticket, task),
            TransferManagementResponse::Ticket { binding, ticket } => {
                (binding, ticket, self.status(task, context)?)
            }
            _ => return Err(CoreError::InvalidState),
        };
        let preparation = match task.purpose.as_ref().ok_or(CoreError::Conflict)? {
            CanonicalTransferPurpose::ComponentUserDataDownload { .. } => {
                let handle = self.handle(&task.descriptor.identity)?;
                let hosted = handle.lock().map_err(|_| CoreError::StorageUnavailable)?;
                let HostedIo::UserDataDownload(Some(source)) = &hosted.io else {
                    return Err(CoreError::SourceUnavailable);
                };
                source
                    .ready_response(request, binding, ticket, status)
                    .map_err(|_| CoreError::Conflict)?
            }
            CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_) => {
                match replacement {
                    Some(replacement) => {
                        replacement.ready_response(request, binding, ticket, status)
                    }
                    None => native::replacement_from_task(&self.scope, task, Some(context))?
                        .ready_response(request, binding, ticket, status),
                }
                .map_err(|_| CoreError::Conflict)?
            }
            _ => return Err(CoreError::Conflict),
        };
        Ok(TransferManagementResponse::ComponentUserDataPrepared { preparation })
    }

    pub(super) fn userdata_renewed_preparation_response(&self, identity: &UnifiedTransferIdentity,
        context: &AuthenticatedTransferContext, response: TransferManagementResponse)
        -> Result<TransferManagementResponse, CoreError> {
        if !matches!(&response, TransferManagementResponse::Ticket { .. }) { return Ok(response); }
        let task = self.owned_task(identity, context)?;
        let Some(purpose @ CanonicalTransferPurpose::ComponentUserDataDownload { .. }) = &task.purpose
            else { return Ok(response); };
        let TransferManagementResponse::Ticket { binding, ticket } = response else { unreachable!() };
        if binding.descriptor != task.descriptor || binding.context != *context
            || task.receiver_acceptance.is_some() || task.receipt.is_some() || terminal(task.progress.state) {
            return Err(CoreError::Conflict);
        }
        self.domain_authorize(context, &task.descriptor, &DomainBinding::UserData(purpose.clone()),
            AuthorizationPoint::ReadSource)?;
        let call = CapturedUserDataBulkCall::from_original_task(purpose, &task.descriptor, &task.actor,
            &self.scope.native.personal_workspace_id).map_err(|_| CoreError::Conflict)?;
        let sha256 = task.descriptor.expected_sha256.as_deref().ok_or(CoreError::Conflict)?;
        let prepared_fingerprint = crate::component_user_data::bulk::download_prepared_fingerprint(
            &call, &task.descriptor.source, task.descriptor.total_bytes, sha256,
        ).map_err(|_| CoreError::Conflict)?;
        yichen_contracts::validate_transfer_sha256(&task.request_sha256).map_err(|_| CoreError::Conflict)?;
        let preparation = yichen_contracts::ComponentUserDataPreparation::Ready {
            binding, ticket, task: self.status(&task, context)?,
            request_fingerprint: task.request_sha256, prepared_fingerprint,
        };
        Ok(TransferManagementResponse::ComponentUserDataPrepared { preparation })
    }

    pub(crate) fn completed_component_user_data_replace_for_owner(
        self: &Arc<Self>,
        scope: &AuthenticatedInterconnectScope,
        established: &ServerSessionEstablished,
        owner: &NetworkComponentInstanceOwner,
        originating_instance_id: &str,
        identity: &UnifiedTransferIdentity,
        relative_path: &str,
    ) -> Result<
        (
            CanonicalTransferTask,
            AuthenticatedTransferContext,
            Arc<dyn AuthorizationGuard + Send + Sync>,
        ),
        CoreError,
    > {
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(scope)
            .map_err(|_| CoreError::Revoked)?;
        if scope.native != self.scope.native
            || scope.epoch != self.scope.epoch
            || owner.workspace_id != self.source_id
            || owner.person_id != established.person_id
            || owner.device_id != established.device_id
            || owner.member_id.as_ref() != Some(&established.member_id)
        {
            return Err(CoreError::AuthorizationDenied);
        }
        owner.validate().map_err(|_| CoreError::InvalidContract)?;
        let context = self.transfer_context(established)?;
        let task = self.owned_task(identity, &context)?;
        binding(&task)?;
        let Some(
            purpose @ CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(captured),
        ) = &task.purpose
        else {
            return Err(CoreError::Conflict);
        };
        if captured.component_id != owner.component_id
            || captured.originating_instance_id != originating_instance_id
            || captured.relative_path != relative_path
            || task.progress.state != UnifiedTransferState::Completed
        {
            return Err(CoreError::Conflict);
        }
        purpose.validate_task(&task.descriptor, &task.actor)?;
        let receipt = task.receipt.as_ref().ok_or(CoreError::ReceiptMismatch)?;
        receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
        if receipt.status != TransferCommitStatus::Committed
            || receipt.identity != *identity
            || receipt.actor != context.actor
            || receipt.object != task.descriptor.sink
            || receipt.storage_owner != self.scope.native.personal_workspace_id
            || receipt.size_bytes != task.descriptor.total_bytes
            || Some(&receipt.sha256) != task.descriptor.expected_sha256.as_ref()
        {
            return Err(CoreError::ReceiptMismatch);
        }
        let guard = self.userdata_finalization_guard(&task)?;
        guard.authorize(
            &context,
            &task.descriptor,
            AuthorizationPoint::RecoverReceipt,
        )?;
        Ok((task, context, guard))
    }

    fn userdata_finalization_guard(self: &Arc<Self>, task: &CanonicalTransferTask) -> Result<Arc<CurrentGuard>, CoreError> {
        let binding = binding(task)?;
        if task.progress.state != UnifiedTransferState::Completed || task.receipt.is_none()
            || !matches!(&binding, DomainBinding::UserData(CanonicalTransferPurpose::ComponentUserDataAtomicReplaceUpload(_))) {
            return Err(CoreError::InvalidState);
        }
        // The fixed component request already renewed its session before its
        // original Use fence. Only its completed continuation is read-only here.
        Ok(Arc::new(CurrentGuard { runtime: Arc::downgrade(self), binding,
            qualification: SessionQualification::CurrentOnly }))
    }

    pub(crate) fn verify_completed_component_user_data_replace(&self, task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext, prepared_fingerprint: &str,
        guard: Arc<dyn AuthorizationGuard + Send + Sync>)
        -> Result<crate::component_user_data::bulk::VerifiedUserDataBulkReplace, &'static str> {
        use crate::component_user_data::bulk::{native, source_error};
        let current = self.owned_task(&task.descriptor.identity, context).map_err(source_error)?;
        if current.descriptor != task.descriptor || current.staging_id != task.staging_id
            || current.actor != task.actor || current.request_sha256 != task.request_sha256
            || current.receipt != task.receipt || current.progress.state != UnifiedTransferState::Completed {
            return Err("component.user_data_bulk_binding_invalid");
        }
        guard.authorize(context, &task.descriptor, AuthorizationPoint::ReadSource).map_err(source_error)?;
        let handle = match self.handle(&task.descriptor.identity) {
            Ok(handle) => Some(handle), Err(CoreError::SourceUnavailable) => None,
            Err(error) => return Err(source_error(error)),
        };
        if let Some(handle) = handle {
            // The existing idle/task boundaries also exclude maintenance and
            // retirement while the original file is read. Query only try-locks.
            let mut idle = handle.ranges.try_idle().map_err(source_error)?
                .ok_or("remote.component_operation_pending")?;
            let mut hosted = match handle.try_lock() {
                Ok(hosted) => hosted,
                Err(std::sync::TryLockError::WouldBlock) => return Err("remote.component_operation_pending"),
                Err(_) => return Err(source_error(CoreError::StorageUnavailable)),
            };
            if hosted.finish_running { return Err("remote.component_operation_pending"); }
            if hosted.identity != task.descriptor.identity {
                return Err("component.user_data_bulk_binding_invalid");
            }
            if let HostedIo::Upload { sink: HostedUploadSink::UserData(sink), .. } = &mut hosted.io {
                let result = native::verify_live_original_committed_replace(&self.scope, &current, context,
                    prepared_fingerprint, guard, sink);
                // Verification owns a bounded copy now, not a new capability.
                // Drop queues release; a later strict open must still prove it.
                lifecycle::release_returned_io(&mut hosted);
                idle.retire();
                handle.release_requested.store(false, std::sync::atomic::Ordering::Release);
                drop(hosted);
                drop(idle);
                self.maintenance.note_returned_io();
                return result;
            }
            if hosted.io.is_held() { return Err("component.user_data_bulk_binding_invalid"); }
            // Keep these original boundaries through the real cold open.
            return native::verify_original_committed_replace(&self.app, &self.scope, &current, context,
                prepared_fingerprint, guard);
        }
        native::verify_original_committed_replace(&self.app, &self.scope, &current, context,
            prepared_fingerprint, guard)
    }

    #[cfg(test)]
    pub(in crate::interconnect_runtime) fn fixture_verify_applied_userdata_cold_source(self: &Arc<Self>,
        session: &ServerSessionEstablished, identity: &UnifiedTransferIdentity) -> Result<(), &'static str> {
        use crate::component_user_data::bulk::{native, source_error};
        let context = self.transfer_context(session).map_err(source_error)?;
        let task = self.owned_task(identity, &context).map_err(source_error)?;
        if task.userdata_finalization.as_ref().map(|fact| fact.phase) != Some(ComponentUserDataFinalizationPhase::Applied) {
            return Err("component.user_data_bulk_binding_invalid");
        }
        let replacement = native::replacement_from_task(&self.scope, &task, Some(&context)).map_err(source_error)?;
        let guard = self.guard(&binding(&task).map_err(source_error)?);
        native::verify_original_committed_replace(&self.app, &self.scope, &task, &context,
            replacement.prepared_fingerprint(), guard).map(|_| ())
    }

    pub(crate) fn observe_component_user_data_finalization(
        self: &Arc<Self>,
        task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
        intent: &ComponentUserDataFinalizationIntent,
    ) -> Result<Option<ComponentUserDataFinalizationPhase>, CoreError> {
        self.userdata_finalization_guard(task)?.authorize(
            context,
            &task.descriptor,
            AuthorizationPoint::RecoverReceipt,
        )?;
        self.journal
            .observe_canonical_user_data_finalization(&task.descriptor.identity, intent)
    }

    pub(crate) fn claim_component_user_data_finalization(
        self: &Arc<Self>,
        task: &CanonicalTransferTask,
        context: &AuthenticatedTransferContext,
        intent: &ComponentUserDataFinalizationIntent,
        now: u64,
    ) -> Result<UserDataFinalizationClaimOutcome, CoreError> {
        self.userdata_finalization_guard(task)?.authorize(
            context,
            &task.descriptor,
            AuthorizationPoint::RecoverReceipt,
        )?;
        self.journal.claim_canonical_user_data_finalization(
            &task.descriptor.identity,
            intent,
            task.revision,
            now,
        )
    }

    pub(crate) fn finish_component_user_data_finalization(
        &self,
        claim: &ClaimedUserDataFinalization,
        phase: ComponentUserDataFinalizationPhase,
        now: u64,
    ) -> Result<(), CoreError> {
        // This records an already-dispatched business result, not a new grant.
        // A later session revocation cannot erase a confirmed Applied fact.
        let task = claim.task();
        let captured = purpose_binding(task.purpose.as_ref().ok_or(CoreError::Conflict)?)?;
        if task.descriptor.identity.source_id != self.source_id
            || captured.host_owner_person_id != self.scope.native.owner_person_id
            || captured.host_personal_workspace_id != self.scope.native.personal_workspace_id
        {
            return Err(CoreError::Conflict);
        }
        self.journal
            .finish_canonical_user_data_finalization(claim, phase, now)
    }
}
