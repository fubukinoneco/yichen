//! The receiver uses the same signed received-stream/receipt exchange as the
//! original transfer client. Only immutable chunk facts live beside staging.
use super::*;
use yichen_transfer::core::{
    AuthorizationGuard, AuthorizationPoint, CommitRequest, SourceSnapshot, TransferSession,
    TransferSink,
};
use yichen_transfer::{
    ConversationMediaSnapshotStore, ConversationMediaUploadStage, VerifiedConversationMediaSnapshot,VerifiedConversationFileSnapshot,
};

enum ReceivedConversationSnapshot {
    Image(VerifiedConversationMediaSnapshot),
    File(VerifiedConversationFileSnapshot),
}
impl ReceivedConversationSnapshot {
    fn image(self)->Result<VerifiedConversationMediaSnapshot,&'static str>{match self{Self::Image(value)=>Ok(value),_=>Err("transfer.invalid_request")}}
    fn file(self)->Result<VerifiedConversationFileSnapshot,&'static str>{match self{Self::File(value)=>Ok(value),_=>Err("transfer.invalid_request")}}
}

pub(crate) fn download_personal(
    app: &AppHandle,
    capture: &NativeConversationMediaClientCapture,
    binding: ConversationMediaDownloadBindingV1,
    exchange: &mut Exchange<'_>,
    current: &dyn Fn() -> Result<(), &'static str>,
) -> Result<VerifiedConversationMediaSnapshot, &'static str> {
    let mut control = PersonalControl {
        capture,
        exchange,
        current,
    };
    receive(
        app,
        &capture.scope,
        capture.context.clone(),
        ConversationMediaTransferBindingV1::Download { binding },
        &mut control,
    ).and_then(ReceivedConversationSnapshot::image)
}

pub(crate) fn download_personal_file(app:&AppHandle,capture:&NativeConversationMediaClientCapture,
    binding:ConversationFileDownloadBindingV1,exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)
    ->Result<VerifiedConversationFileSnapshot,&'static str>{
    let mut control=PersonalControl {capture,exchange,current};
    receive(app,&capture.scope,capture.context.clone(),ConversationMediaTransferBindingV1::FileDownload {binding},&mut control)
        .and_then(ReceivedConversationSnapshot::file)
}

pub(crate) fn download_server(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    binding: ConversationMediaDownloadBindingV1,
) -> Result<VerifiedConversationMediaSnapshot, &'static str> {
    receive_server(app,scope,known,ConversationMediaTransferBindingV1::Download {binding})?.image()
}

pub(crate) fn download_server_file(app:&AppHandle,scope:&AuthenticatedInterconnectScope,known:KnownWorkspaceConnection,
    binding:ConversationFileDownloadBindingV1)->Result<VerifiedConversationFileSnapshot,&'static str>{
    receive_server(app,scope,known,ConversationMediaTransferBindingV1::FileDownload {binding})?.file()
}

fn receive_server(app:&AppHandle,scope:&AuthenticatedInterconnectScope,known:KnownWorkspaceConnection,
    binding:ConversationMediaTransferBindingV1)->Result<ReceivedConversationSnapshot,&'static str>{
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let member = known
        .member_card
        .as_ref()
        .ok_or("server.account_login_required")?;
    let context = AuthenticatedTransferContext {
        source_id: known.workspace_id.clone(),
        actor: TransferActor::ServerMember {
            member_id: member.claims.member_id.clone(),
            device_id: scope.native.device_id.clone(),
        },
        session_binding: "native-server-media-selection".into(),
        connection_epoch: 1,
    };
    let mut control = ServerControl {
        app,
        scope,
        known,
        transport: None,
        context: None,
        certificate_sha256: server_license.claims.tls_certificate_sha256,
    };
    receive(
        app,
        scope,
        context,
        binding,
        &mut control,
    )
}

struct FrameworkControl<'a> {
    app: &'a AppHandle,
    scope: &'a AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    session: RemoteAuthenticatedSession,
    pinned: Arc<PinnedServerCertificate>,
    endpoint: Option<SocketAddr>,
}
impl MediaControl for FrameworkControl<'_> {
    fn current(&self) -> Result<(), &'static str> {
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(self.scope)?;
        let runtime = self.app.state::<DesktopInterconnectState>();
        if runtime.keepalive_stopped.load(Ordering::Acquire) {
            return Err("interconnect.runtime_stopped");
        }
        if WorkspaceConnectionStore::load(&self.scope.profile)?
            .iter()
            .find(|entry| entry.workspace_id == self.known.workspace_id)
            != Some(&self.known)
        {
            return Err("remote.request_context_changed");
        }
        let descriptor = self
            .known
            .personal_workspace_descriptor
            .as_ref()
            .ok_or("personal.link_not_ready")?;
        let current = runtime
            .cached_remote_session(
                &self.known.workspace_id,
                &self.scope.native.owner_person_id,
                &self.scope.native.device_id,
                &descriptor.claims.tls_certificate_sha256,
                ipc::unix_time_ms()?,
            )?
            .ok_or("remote.session_expired")?;
        if current != self.session {
            return Err("remote.request_context_changed");
        }
        Ok(())
    }
    fn action(
        &mut self,
        action: &TransferManagementRequest,
        expected: &ConversationMediaTransferExpectation,
    ) -> Result<TransferManagementResponse, &'static str> {
        self.current()?;
        let identity = self.app.state::<DesktopIdentityState>();
        let runtime = self.app.state::<DesktopInterconnectState>();
        let mut request = yichen_interconnect::client::transfer_request(
            &self.known.workspace_id,
            &self.session.session_id,
            action,
            ipc::unix_time_ms()?,
        )?;
        request.operation = "framework.conversation_media.transfer".into();
        if let Some(id) = &mut request.idempotency {
            id.scope = request.operation.clone();
        }
        request
            .validate_wire_size()
            .map_err(|_| "remote.request_too_large")?;
        let locator = target_locator::resolve_known(&identity, &runtime, self.scope, &self.known)?;
        let client = RemoteTlsClient::new(&self.pinned, RemoteTransportTimeouts::default())
            .map_err(|_| "remote.client_configuration_failed")?;
        let mut connection = target_locator::connect(&client, &locator)?;
        self.endpoint = Some(connection.peer_addr());
        connection.set_cancellation_signal(runtime.keepalive_stopped.clone());
        let effect = request.effect;
        let request_id = request.request_id.clone();
        let trace_id = request.trace.trace_id.clone();
        let idempotency = request.idempotency.as_ref().map(|id| id.key.clone());
        let result = exchange_raw(
            &mut connection,
            RemoteWireRequest::Session {
                request: Box::new(request),
            },
        );
        let _ = connection.shutdown();
        let response = yichen_interconnect::client::transfer_mutation_result(
            result.and_then(|wire| {
                let response = match wire {
                    RemoteWireResponse::Session { response } => response,
                    RemoteWireResponse::Failure { error } => return Err(failure(&error.code)),
                    _ => return Err("remote.response_invalid"),
                };
                response.validate().map_err(|_| "remote.response_invalid")?;
                if response.request_id != request_id
                    || response.trace.trace_id != trace_id
                    || response.idempotency.as_ref().map(|id| id.key.as_str())
                        != idempotency.as_deref()
                {
                    return Err("remote.response_binding_invalid");
                }
                let value = match response.outcome {
                    RemoteResponseOutcome::Succeeded { data } => data,
                    RemoteResponseOutcome::Failed { error } => return Err(failure(&error.code)),
                };
                decode_conversation_media_transfer_response(
                    value,
                    action,
                    expected,
                    ipc::unix_time_ms()?,
                )
            }),
            effect,
        )?;
        self.current().map_err(|code| {
            if effect == RemoteRequestEffect::Mutation {
                "transfer.effect_uncertain"
            } else {
                code
            }
        })?;
        Ok(response)
    }
    fn transport(&self) -> Result<(SocketAddr, Arc<PinnedServerCertificate>), &'static str> {
        Ok((
            self.endpoint.ok_or("remote.request_context_changed")?,
            self.pinned.clone(),
        ))
    }
}

pub(crate) fn download_framework(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    mut known: KnownWorkspaceConnection,
    binding: FrameworkConversationMediaDownloadBindingV1,
) -> Result<VerifiedConversationMediaSnapshot, &'static str> {
    if known.kind != WorkspaceEntryKind::TrustedDevice {
        return Err("workspace.source_mismatch");
    }
    let identity = app.state::<DesktopIdentityState>();
    let runtime = app.state::<DesktopInterconnectState>();
    identity.check_interconnect_scope(scope)?;
    let descriptor = known
        .personal_workspace_descriptor
        .as_ref()
        .ok_or("personal.link_not_ready")?;
    let mut session = runtime.cached_remote_session(
        &known.workspace_id,
        &scope.native.owner_person_id,
        &scope.native.device_id,
        &descriptor.claims.tls_certificate_sha256,
        ipc::unix_time_ms()?,
    )?;
    if session.is_none() {
        let update = authenticate_known_workspace_scoped_with_locator(
            &identity, &runtime, &known, scope, None,
        )?;
        commit_authenticated_connection(
            &identity,
            &runtime,
            scope,
            Some(&known),
            update.updated_connection.clone(),
            update.selected_locator.as_ref(),
        )?;
        known = update.updated_connection;
        let descriptor = known
            .personal_workspace_descriptor
            .as_ref()
            .ok_or("personal.link_not_ready")?;
        session = runtime.cached_remote_session(
            &known.workspace_id,
            &scope.native.owner_person_id,
            &scope.native.device_id,
            &descriptor.claims.tls_certificate_sha256,
            ipc::unix_time_ms()?,
        )?;
    }
    let session = session.ok_or("remote.session_expired")?;
    if session.kind != RemoteAuthenticatedSessionKind::TrustedDevice
        || session.person_id != scope.native.owner_person_id
        || session.device_id != scope.native.device_id
    {
        return Err("remote.authentication_binding_invalid");
    }
    let descriptor = known
        .personal_workspace_descriptor
        .as_ref()
        .ok_or("personal.link_not_ready")?;
    let pinned = Arc::new(pinned_personal_workspace_descriptor(descriptor)?);
    let host = PdiHostSourceRefV1 {
        person_id: descriptor.claims.person_id.clone(),
        device_id: descriptor.claims.owner_device_id.clone(),
        source_workspace_id: known.workspace_id.clone(),
    };
    let source = PdiSoftwareSourceRefV1 {
        person_id: scope.native.owner_person_id.clone(),
        device_id: scope.native.device_id.clone(),
        source_workspace_id: scope.native.personal_workspace_id.clone(),
        software_id: "beichen".into(),
    };
    let binding = ConversationMediaTransferBindingV1::FrameworkDownload { binding };
    let context = AuthenticatedTransferContext {
        source_id: binding
            .source_namespace_for_binding(&host, &source)
            .map_err(|_| "transfer.invalid_request")?,
        actor: TransferActor::TrustedDevice {
            owner_id: scope.native.owner_person_id.clone(),
            device_id: scope.native.device_id.clone(),
        },
        session_binding: session.session_id.clone(),
        connection_epoch: 1,
    };
    let mut control = FrameworkControl {
        app,
        scope,
        known,
        session,
        pinned,
        endpoint: None,
    };
    receive(app, scope, context, binding, &mut control).and_then(ReceivedConversationSnapshot::image)
}

fn failure(code: &str) -> &'static str {
    const CODES: &[&str] = &[
        "transfer.request_not_found",
        "transfer.invalid_request",
        "transfer.denied",
        "transfer.revoked",
        "transfer.expired",
        "transfer.invalid_state",
        "transfer.conflict",
        "transfer.integrity",
        "transfer.limited",
        "transfer.effect_uncertain",
        "transfer.source_unavailable",
        "transfer.storage_unavailable",
    ];
    CODES
        .iter()
        .copied()
        .find(|known| *known == code)
        .unwrap_or_else(|| map_remote_failure(code))
}

struct ReceiverGuard {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
}
impl AuthorizationGuard for ReceiverGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if descriptor != &self.descriptor
            || context.actor != self.actor
            || context.source_id != descriptor.identity.source_id
        {
            return Err(CoreError::Conflict);
        }
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(&self.scope)
            .map_err(|_| CoreError::Revoked)
    }
}
struct DescriptorSource(UnifiedTransferDescriptor);
impl TransferSource for DescriptorSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.0.source.clone(),
            total_bytes: self.0.total_bytes,
        })
    }
    fn read_chunk(&mut self, _: &TransferObjectRef, _: u64, _: u32) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::SourceUnavailable)
    }
}
struct ReceiverSink {
    store: ConversationMediaSnapshotStore,
    stage: ConversationMediaUploadStage,
    descriptor: UnifiedTransferDescriptor,
    scope_id: String,
    storage_owner: String,
    staging_id: String,
    context: AuthenticatedTransferContext,
    media:ReceiverBlob,
}
#[derive(serde::Serialize)]
#[serde(untagged)]
enum ReceiverBlob {Image(ConversationMediaRefV1),File(ConversationFileRefV1)}
impl ReceiverBlob {
    fn from_binding(binding:&ConversationMediaTransferBindingV1)->Self{match binding.blob_ref(){
        ConversationTransferBlobRef::Image(media)=>Self::Image(media.clone()),
        ConversationTransferBlobRef::File(file)=>Self::File(file.clone()),
    }}
    fn blob_ref(&self)->ConversationTransferBlobRef<'_>{match self{
        Self::Image(media)=>ConversationTransferBlobRef::Image(media),Self::File(file)=>ConversationTransferBlobRef::File(file),
    }}
}
impl ReceiverSink {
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
            storage_owner: self.storage_owner.clone(),
            actor: self.context.actor.clone(),
            size_bytes: self.media.blob_ref().byte_length(),
            sha256: self.media.blob_ref().sha256().into(),
            receipt_id: format!(
                "conversation-media-receiver-{}",
                super::super::transfer_host_runtime::operation_digest(&(
                    &self.scope_id,
                    &self.descriptor.identity,
                    &self.media
                ))?
            ),
        };
        receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
        Ok(receipt)
    }
}
impl TransferSink for ReceiverSink {
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        self.check(descriptor, &self.staging_id)?;
        if context != &self.context {
            return Err(CoreError::Revoked);
        }
        Ok(self.storage_owner.clone())
    }
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.check(descriptor, staging)?;
        self.store.write_chunk(&self.stage, offset, bytes)
    }
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.check(descriptor, staging)?;
        self.store.read_chunk(&self.stage, offset, length)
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
        Ok(())
    }
    fn qualify_current_write(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        staging: &str,
        context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        self.qualify_resume(descriptor, staging, context)
    }
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        self.check(request.descriptor, request.staging_id)?;
        guard.authorize(context, request.descriptor, AuthorizationPoint::Commit)?;
        if context != &self.context || request.sha256 != self.media.blob_ref().sha256() {
            return Err(CoreError::Integrity);
        }
        self.store.commit_upload(&self.stage, request.sha256)?;
        self.receipt()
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
        if self.store.is_committed(&self.stage)? {
            self.receipt().map(Some)
        } else {
            Ok(None)
        }
    }
}

fn receive(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    context: AuthenticatedTransferContext,
    binding: ConversationMediaTransferBindingV1,
    control: &mut dyn MediaControl,
) -> Result<ReceivedConversationSnapshot, &'static str> {
    binding.validate().map_err(|_| "transfer.invalid_request")?;
    control.current()?;
    let base_operation_id = super::super::transfer_host_runtime::operation_digest(&(
        "conversation-media-receive.v1",
        &context.source_id,
        &binding,
        &scope.native.personal_workspace_id,
        &scope.native.device_id,
    ))
    .map_err(core_error)?;
    let store=ConversationMediaSnapshotStore::new(scope.profile.paths().personal_workspace_directory().join("conversation-media-receivers"))
        .map_err(core_error)?;
    store.purge_completed_receiver_cache(ipc::unix_time_ms()?).map_err(core_error)?;
    let operation_id=store.receiver_operation_id(&base_operation_id,&binding).map_err(core_error)?;
    receive_operation(app,scope,context,binding,control,&store,&base_operation_id,&operation_id,true)
}

fn receive_operation(app:&AppHandle,scope:&AuthenticatedInterconnectScope,context:AuthenticatedTransferContext,
    binding:ConversationMediaTransferBindingV1,control:&mut dyn MediaControl,store:&ConversationMediaSnapshotStore,
    base_operation_id:&str,operation_id:&str,allow_new_read:bool)->Result<ReceivedConversationSnapshot,&'static str> {
    let staging_id = format!("conversation-media-receive-{operation_id}");
    let receiver = TransferReceiverIntent {
        preparation_id: staging_id.clone(),
        device_id: scope.native.device_id.clone(),
        storage_owner: scope.native.personal_workspace_id.clone(),
        destination: TransferObjectRef {
            domain: "conversation.media".into(),
            object_id: operation_id.into(),
            version: binding.blob_ref().sha256().into(),
            binding_generation: 1,
        },
    };
    let resource = match &binding {
        ConversationMediaTransferBindingV1::Download { binding } => {
            TransferResourceRequest::ConversationMediaDownload {
                binding: binding.clone(),
                receiver: receiver.clone(),
            }
        }
        ConversationMediaTransferBindingV1::FrameworkDownload { binding } => {
            TransferResourceRequest::FrameworkConversationMediaDownload {
                binding: binding.clone(),
                receiver: receiver.clone(),
            }
        }
        ConversationMediaTransferBindingV1::FileDownload {binding}=>TransferResourceRequest::ConversationFileDownload {
            binding:binding.clone(),receiver:receiver.clone()},
        _ => return Err("transfer.invalid_request"),
    };
    let enqueue = TransferEnqueueRequest {
        operation_id:operation_id.into(),
        resource,
        chunk_bytes: 65_536,
    };
    let expected =
        ConversationMediaTransferExpectation::from_enqueue(context, binding.clone(), &enqueue)?;
    let query = TransferManagementRequest::Query {
        identity: expected.descriptor.identity.clone(),
    };
    let mut response = match control.action(&query, &expected) {
        Err("transfer.request_not_found") => control.action(
            &TransferManagementRequest::Enqueue { request: enqueue },
            &expected,
        )?,
        result => result?,
    };
    let scope_id = format!(
        "receiver-{}",
        super::super::transfer_host_runtime::operation_digest(&(
            &scope.native.owner_person_id,
            &expected.descriptor.identity.source_id,
            binding.scope()
        ))
        .map_err(core_error)?
    );
    if let TransferManagementResponse::Task {task,receipt:Some(receipt),..}=&response
        && task.state==UnifiedTransferState::Completed && !store.receiver_blob_available(&scope_id,&binding).map_err(core_error)? {
        if !allow_new_read {return Err("transfer.source_unavailable");}
        // A known Completed download is not replayed. Reopening expired bytes
        // gets one new read intent; the original Unknown identity never rotates.
        let next=store.advance_completed_receiver_intent(base_operation_id,operation_id,&binding,&expected.descriptor,&expected.context.actor,receipt).map_err(core_error)?;
        return receive_operation(app,scope,expected.context.clone(),binding,control,store,base_operation_id,&next,false);
    }
    let mut source_receipt = None;
    let mut fresh_receiver = None;
    let (acceptance, context, expires) = loop {
        match response {
            TransferManagementResponse::Task {
                task,
                acceptance: Some(acceptance),
                receipt,
            } => {
                if !matches!(
                    task.state,
                    UnifiedTransferState::Committing
                        | UnifiedTransferState::EffectUncertain
                        | UnifiedTransferState::Completed
                ) {
                    return Err("remote.response_binding_invalid");
                }
                if acceptance.claims.receiver != receiver
                    || acceptance.claims.descriptor != expected.descriptor
                {
                    return Err("remote.response_binding_invalid");
                }
                if task.state == UnifiedTransferState::Completed {
                    source_receipt = Some(receipt.ok_or("remote.response_binding_invalid")?);
                }
                let context = acceptance.claims.context.clone();
                break (
                    acceptance,
                    context,
                    ipc::unix_time_ms()?.saturating_add(60_000),
                );
            }
            TransferManagementResponse::Task { task, .. } => {
                let action = match task.state {
                    UnifiedTransferState::Paused => return Err("transfer.paused"),
                    UnifiedTransferState::Disconnected => TransferManagementRequest::Resume {
                        identity: task.identity,
                        expected_revision: task.revision,
                    },
                    UnifiedTransferState::Queued
                    | UnifiedTransferState::Admitted
                    | UnifiedTransferState::Transferring
                    | UnifiedTransferState::Verifying => TransferManagementRequest::RenewTicket {
                        identity: task.identity,
                    },
                    _ => return Err("transfer.invalid_state"),
                };
                response = control.action(&action, &expected)?;
            }
            TransferManagementResponse::Enqueued {
                binding: grant,
                ticket,
                ..
            }
            | TransferManagementResponse::Ticket {
                binding: grant,
                ticket,
            } => {
                let context = grant.context.clone();
                let descriptor = grant.descriptor.clone();
                let stage = store
                    .prepare_receiver(
                        &scope_id,
                        &scope.native.owner_person_id,
                        &binding,
                        &descriptor,
                        &staging_id,
                        &context.actor,
                    )
                    .map_err(core_error)?;
                let guard = ReceiverGuard {
                    app: app.clone(),
                    scope: scope.clone(),
                    descriptor: descriptor.clone(),
                    actor: context.actor.clone(),
                };
                let mut sink = ReceiverSink {
                    store: store.clone(),
                    stage,
                    descriptor: descriptor.clone(),
                    scope_id: scope_id.clone(),
                    storage_owner: receiver.storage_owner.clone(),
                    staging_id: staging_id.clone(),
                    context: context.clone(),
                    media:ReceiverBlob::from_binding(&binding),
                };
                let source = DescriptorSource(descriptor.clone());
                let chunks = store.receiver_chunks(&sink.stage).map_err(core_error)?;
                let mut session = TransferSession::restore(
                    TransferResumeState {
                        descriptor: descriptor.clone(),
                        actor: context.actor.clone(),
                        staging_id: staging_id.clone(),
                        state: UnifiedTransferState::Admitted,
                        verified_chunks: chunks,
                        verified_sha256: None,
                        expires_at_unix_ms: grant.expires_at_unix_ms,
                    },
                    descriptor.clone(),
                    context.clone(),
                    ipc::unix_time_ms()?,
                    CoreLimits::default(),
                    &guard,
                    &source,
                    &mut sink,
                )
                .map_err(core_error)?;
                let io = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .max_blocking_threads(2)
                    .enable_all()
                    .build()
                    .map_err(|_| "transfer.storage_unavailable")?;
                control.current()?;
                let (endpoint, pinned) = control.transport()?;
                let mut binary = io
                    .block_on(BinaryDataClient::connect(
                        endpoint,
                        &pinned,
                        BinaryDataLimits::default(),
                    ))
                    .map_err(binary_error)?;
                let scheduler = app
                    .state::<super::super::transfer_host_runtime::DesktopTransferHostState>()
                    .scheduler();
                let runtime = app.state::<DesktopInterconnectState>();
                let scheduled = ScheduledTransfer {
                    transfer_id: super::super::transfer_host_runtime::operation_digest(
                        &descriptor.identity,
                    )
                    .map_err(core_error)?,
                    source_id: descriptor.identity.source_id.clone(),
                    principal_id: scope.native.owner_person_id.clone(),
                    class: TrafficClass::Bulk,
                    quantum_bytes: descriptor.chunk_bytes,
                };
                let transfer = (|| -> Result<String, &'static str> {
                    while let Some(offset) = session.next_missing_offset() {
                        control.current()?;
                        let length = descriptor
                            .chunk_length(offset)
                            .map_err(|_| "transfer.invalid_request")?;
                        let _quantum = scheduler
                            .acquire(
                                scheduled.clone(),
                                Instant::now() + Duration::from_secs(15),
                                &runtime.keepalive_stopped,
                            )
                            .map_err(core_error)?;
                        let chunk = io
                            .block_on(binary.download(
                                ticket.bearer.expose(),
                                &BinaryRangeRequest {
                                    transfer_id: descriptor.identity.transfer_id.clone(),
                                    object: descriptor.source.clone(),
                                    direction: TransferDirection::Download,
                                    offset,
                                    length,
                                },
                            ))
                            .map_err(binary_error)?;
                        control.current()?;
                        session
                            .receive_chunk(
                                &descriptor.source.version,
                                offset,
                                &chunk.bytes,
                                &chunk.sha256,
                                ipc::unix_time_ms()?,
                                &guard,
                                &mut sink,
                            )
                            .map_err(core_error)?;
                        store
                            .record_receiver_chunk(
                                &sink.stage,
                                &VerifiedTransferChunk {
                                    offset,
                                    length,
                                    sha256: chunk.sha256,
                                },
                            )
                            .map_err(core_error)?;
                    }
                    control.current()?;
                    session
                        .verify_received(ipc::unix_time_ms()?, &guard, &source, &mut sink)
                        .map_err(core_error)
                })();
                let close = io
                    .block_on(binary.close_until((Instant::now() + Duration::from_secs(5)).into()))
                    .map_err(binary_error);
                let sha256 = match transfer {
                    Ok(hash) => {
                        close?;
                        hash
                    }
                    Err(code) => {
                        let _ = close;
                        return Err(code);
                    }
                };
                let proof = app
                    .state::<DesktopIdentityState>()
                    .with_current_interconnect_material(scope, |_, device, _| {
                        yichen_interconnect::sign_transfer_received_stream(
                            device,
                            TransferReceivedStreamClaims {
                                protocol_version: 1,
                                descriptor: descriptor.clone(),
                                context: context.clone(),
                                ticket_id: ticket.ticket_id,
                                receiver: receiver.clone(),
                                sha256,
                            },
                        )
                        .map_err(binary_error)
                    })?;
                let result = control.action(
                    &TransferManagementRequest::PrepareReceiverCommit { proof },
                    &expected,
                )?;
                let TransferManagementResponse::ReceiverCommitAccepted { acceptance, .. } = result
                else {
                    return Err("remote.response_binding_invalid");
                };
                fresh_receiver = Some((session, sink, guard, source));
                break (acceptance, context, grant.expires_at_unix_ms);
            }
            _ => return Err("remote.response_binding_invalid"),
        }
    };
    if acceptance.claims.receiver != receiver
        || acceptance.claims.descriptor != expected.descriptor
        || acceptance.claims.sha256 != binding.blob_ref().sha256()
    {
        return Err("remote.response_binding_invalid");
    }
    control.current()?;
    let (receipt, retirement_stage) =
        if let Some((mut session, mut sink, guard, source)) = fresh_receiver {
            let receipt = session
                .commit(ipc::unix_time_ms()?, &guard, &source, &mut sink)
                .map_err(core_error)?;
            (receipt, sink.stage)
        } else {
            let descriptor = expected.descriptor.clone();
            let stage = store
                .prepare_receiver(
                    &scope_id,
                    &scope.native.owner_person_id,
                    &binding,
                    &descriptor,
                    &staging_id,
                    &context.actor,
                )
                .map_err(core_error)?;
            let guard = ReceiverGuard {
                app: app.clone(),
                scope: scope.clone(),
                descriptor: descriptor.clone(),
                actor: context.actor.clone(),
            };
            let mut sink = ReceiverSink {
                store: store.clone(),
                stage,
                descriptor: descriptor.clone(),
                scope_id: scope_id.clone(),
                storage_owner: receiver.storage_owner,
                staging_id: staging_id.clone(),
                context: context.clone(),
                media:ReceiverBlob::from_binding(&binding),
            };
            control.current()?;
            let receipt = if store.is_committed(&sink.stage).map_err(core_error)? {
                sink.receipt().map_err(core_error)?
            } else {
                let source = DescriptorSource(descriptor.clone());
                let chunks = store.receiver_chunks(&sink.stage).map_err(core_error)?;
                let mut session = TransferSession::restore(
                    TransferResumeState {
                        descriptor: descriptor.clone(),
                        actor: context.actor.clone(),
                        staging_id,
                        state: UnifiedTransferState::Admitted,
                        verified_chunks: chunks,
                        verified_sha256: None,
                        expires_at_unix_ms: expires.max(ipc::unix_time_ms()?.saturating_add(1)),
                    },
                    descriptor,
                    context,
                    ipc::unix_time_ms()?,
                    CoreLimits::default(),
                    &guard,
                    &source,
                    &mut sink,
                )
                .map_err(core_error)?;
                session
                    .verify_received(ipc::unix_time_ms()?, &guard, &source, &mut sink)
                    .map_err(core_error)?;
                control.current()?;
                session
                    .commit(ipc::unix_time_ms()?, &guard, &source, &mut sink)
                    .map_err(core_error)?
            };
            (receipt, sink.stage)
        };
    if let Some(received) = source_receipt {
        if received != receipt {
            return Err("remote.response_binding_invalid");
        }
    } else {
        let proof = app
            .state::<DesktopIdentityState>()
            .with_current_interconnect_material(scope, |_, device, _| {
                yichen_interconnect::sign_transfer_receiver_receipt(
                    device,
                    TransferReceiverReceiptClaims {
                        protocol_version: 1,
                        acceptance,
                        receipt: receipt.clone(),
                    },
                )
                .map_err(binary_error)
            })?;
        let final_response = control.action(
            &TransferManagementRequest::ReceiverReceipt { proof },
            &expected,
        )?;
        if !matches!(final_response,TransferManagementResponse::Task {task,receipt:Some(ref actual),..} if task.state==UnifiedTransferState::Completed&&actual==&receipt)
        {
            return Err("transfer.effect_uncertain");
        }
    }
    control.current()?;
    let received=match binding.blob_ref(){
        ConversationTransferBlobRef::Image(_)=>store.completed_receiver_media_snapshot(&retirement_stage,&receipt,&scope.native.personal_workspace_id,ipc::unix_time_ms()?).map(ReceivedConversationSnapshot::Image),
        ConversationTransferBlobRef::File(_)=>store.completed_receiver_file_snapshot(&retirement_stage,&receipt,&scope.native.personal_workspace_id,ipc::unix_time_ms()?).map(ReceivedConversationSnapshot::File),
    }.map_err(core_error)?;
    store
        .retire_receiver_staging(
            &retirement_stage,
            &receipt,
            &scope.native.personal_workspace_id,
        )
        .map_err(core_error)?;
    crate::interconnect_debug::record_server_receiver_confirmation(&binding, &receipt);
    Ok(received)
}
