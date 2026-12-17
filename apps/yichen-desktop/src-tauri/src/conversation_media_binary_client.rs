//! Client bytes stay on the original pinned H2 channel and UploadCursor. The
//! caller owns the frozen publication/intent and all Unknown recovery policy.
use super::*;
use yichen_contracts::*;
use yichen_interconnect::PinnedServerCertificate;
use yichen_interconnect::binary_data::{BinaryDataClient, BinaryDataLimits, BinaryRangeRequest};
use yichen_interconnect::client::{
    ConversationMediaTransferExpectation, decode_conversation_media_transfer_response,
    personal_conversation_media_transfer_request,
};
use yichen_transfer::core::{CoreError, CoreLimits, TransferSource};
use yichen_transfer::scheduler::{ScheduledTransfer, TrafficClass};

#[path = "conversation_media_download_client.rs"]
mod download;
pub(crate) use download::{download_framework, download_personal, download_server,download_personal_file,download_server_file};

pub(crate) struct NativeConversationMediaClientCapture {
    pub(crate) scope: AuthenticatedInterconnectScope,
    pub(crate) host: PdiHostSourceRefV1,
    pub(crate) session: RemoteAuthenticatedSession,
    pub(crate) endpoint: SocketAddr,
    pub(crate) pinned: Arc<PinnedServerCertificate>,
    pub(crate) context: AuthenticatedTransferContext,
}
impl NativeConversationMediaClientCapture {
    pub(crate) fn from_native(
        scope: AuthenticatedInterconnectScope,
        host: PdiHostSourceRefV1,
        session: RemoteAuthenticatedSession,
        endpoint: SocketAddr,
        pinned: Arc<PinnedServerCertificate>,
    ) -> Result<Self, &'static str> {
        let own = PdiSoftwareSourceRefV1 {
            person_id: scope.native.owner_person_id.clone(),
            device_id: scope.native.device_id.clone(),
            source_workspace_id: scope.native.personal_workspace_id.clone(),
            software_id: "beichen".into(),
        };
        let context = ConversationMediaTransferBindingV1::context_from_session(
            &host,
            &own,
            &session,
            ipc::unix_time_ms()?,
        )
        .map_err(|_| "remote.request_context_changed")?;
        if session.person_id != scope.native.owner_person_id
            || session.device_id != scope.native.device_id
        {
            return Err("remote.request_context_changed");
        }
        Ok(Self {
            scope,
            host,
            session,
            endpoint,
            pinned,
            context,
        })
    }
}

type Exchange<'a> =
    dyn FnMut(&RemoteRequestEnvelope<Value>) -> Result<Value, (&'static str, bool)> + 'a;

trait MediaControl {
    fn action(
        &mut self,
        action: &TransferManagementRequest,
        expected: &ConversationMediaTransferExpectation,
    ) -> Result<TransferManagementResponse, &'static str>;
    fn current(&self) -> Result<(), &'static str>;
    fn transport(&self) -> Result<(SocketAddr, Arc<PinnedServerCertificate>), &'static str>;
}
struct PersonalControl<'a, 'b> {
    capture: &'a NativeConversationMediaClientCapture,
    exchange: &'a mut Exchange<'b>,
    current: &'a dyn Fn() -> Result<(), &'static str>,
}
impl MediaControl for PersonalControl<'_, '_> {
    fn action(
        &mut self,
        request: &TransferManagementRequest,
        expected: &ConversationMediaTransferExpectation,
    ) -> Result<TransferManagementResponse, &'static str> {
        action(self.capture, request, expected, self.exchange, self.current)
    }
    fn current(&self) -> Result<(), &'static str> {
        (self.current)()
    }
    fn transport(&self) -> Result<(SocketAddr, Arc<PinnedServerCertificate>), &'static str> {
        Ok((self.capture.endpoint, self.capture.pinned.clone()))
    }
}

struct ServerControl<'a> {
    app: &'a AppHandle,
    scope: &'a AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    transport: Option<(SocketAddr, Arc<PinnedServerCertificate>)>,
    context: Option<AuthenticatedTransferContext>,
    certificate_sha256: String,
}
impl MediaControl for ServerControl<'_> {
    fn action(
        &mut self,
        action: &TransferManagementRequest,
        expected: &ConversationMediaTransferExpectation,
    ) -> Result<TransferManagementResponse, &'static str> {
        self.current()?;
        let identity = self.app.state::<DesktopIdentityState>();
        let runtime = self.app.state::<DesktopInterconnectState>();
        let result = super::transfer_client_runtime::manage_conversation_media(
            &identity,
            &runtime,
            &self.known,
            self.scope,
            action,
            expected,
            self.context.as_ref(),
        )?;
        super::transfer_client_runtime::apply_update(
            &identity,
            &runtime,
            self.scope,
            &mut self.known,
            result.projection_update,
        )?;
        let response = result.response?;
        if let TransferManagementResponse::Enqueued { binding, .. }
        | TransferManagementResponse::Ticket { binding, .. } = &response
        {
            self.context = Some(binding.context.clone());
        }
        self.transport = Some((result.endpoint, Arc::new(result.pinned)));
        self.current()?;
        Ok(response)
    }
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
        if let Some(context) = &self.context {
            let session = runtime
                .cached_remote_session(
                    &self.known.workspace_id,
                    &self.scope.native.owner_person_id,
                    &self.scope.native.device_id,
                    &self.certificate_sha256,
                    ipc::unix_time_ms()?,
                )?
                .ok_or("remote.request_context_changed")?;
            if session.session_id != context.session_binding
                || !matches!(&context.actor,TransferActor::ServerMember {member_id,device_id} if Some(member_id)==session.member_id.as_ref()&&device_id==&session.device_id)
            {
                return Err("remote.request_context_changed");
            }
        }
        Ok(())
    }
    fn transport(&self) -> Result<(SocketAddr, Arc<PinnedServerCertificate>), &'static str> {
        self.transport
            .clone()
            .ok_or("remote.request_context_changed")
    }
}

pub(crate) fn upload_server_content(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    conversation_id: &str,
    mutation_id: &str,
    content: &ConversationContentV1,
) -> Result<(), (&'static str, bool)> {
    upload_server_publication_content(app,scope,known,conversation_id,
        ConversationMediaPublicationV1::Human {mutation_id:mutation_id.into()},content)
}

pub(crate) fn upload_guest_content(
    app:&AppHandle,scope:&AuthenticatedInterconnectScope,known:KnownWorkspaceConnection,conversation_id:&str,
    source_workspace_id:&str,actor_id:&str,publication_id:&str,content:&ConversationContentV1,
) -> Result<(),(&'static str,bool)> {
    upload_server_publication_content(app,scope,known,conversation_id,
        ConversationMediaPublicationV1::GuestReply {source_workspace_id:source_workspace_id.into(),actor_id:actor_id.into(),publication_id:publication_id.into()},content)
}

fn upload_server_publication_content(
    app:&AppHandle,scope:&AuthenticatedInterconnectScope,known:KnownWorkspaceConnection,conversation_id:&str,
    publication:ConversationMediaPublicationV1,content:&ConversationContentV1,
) -> Result<(),(&'static str,bool)> {
    let run = || -> Result<(), &'static str> {
        content
            .validate_message()
            .map_err(|_| "conversation.content_invalid")?;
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
            known: known.clone(),
            transport: None,
            context: None,
            certificate_sha256: server_license.claims.tls_certificate_sha256.clone(),
        };
        let store = app.state::<yichen_transfer::ConversationAttachmentStore>();
        for part in &content.parts {
            let ConversationContentPartV1::Attachment { attachment, .. } = part else {
                continue;
            };
            let owned = store
                .media_attachment(
                    &scope.native.owner_person_id,
                    &attachment.media_ref,
                    &attachment.metadata,
                    ipc::unix_time_ms()?,
                )
                .map_err(crate::map_conversation_transfer_error)?;
            if owned.display_name != attachment.display_name {
                return Err("beichen.attachment_payload_invalid");
            }
            let binding = ConversationMediaTransferBindingV1::Upload {
                binding: ConversationMediaUploadBindingV1 {
                    version: 1,
                    scope: PdiRelayScopeV1::Server {
                        server_id: server_license.claims.server_id.clone(),
                        workspace_id: known.workspace_id.clone(),
                    },
                    conversation_id: conversation_id.into(),
                    publication: publication.clone(),
                    media_ref: attachment.media_ref.clone(),
                },
            };
            let operation_id = super::transfer_host_runtime::operation_digest(&(
                "yichen.conversation.media.upload.v1",
                &context.source_id,
                &binding,
            ))
            .map_err(core_error)?;
            let enqueue = upload_request(operation_id, &binding)?;
            let expected = ConversationMediaTransferExpectation::from_enqueue(
                context.clone(),
                binding.clone(),
                &enqueue,
            )?;
            let mut source =
                super::conversation_media_native::ArchivedConversationMediaSource::new(
                    &store,
                    &scope.native.owner_person_id,
                    &owned.attachment_id,
                    &binding,
                )
                .map_err(core_error)?;
            let receipt = upload_task(
                app,
                scope,
                &binding,
                enqueue,
                &expected,
                &mut source,
                &mut control,
            )?;
            crate::interconnect_debug::record_server_upload_confirmation(&binding, &receipt);
        }
        Ok(())
    };
    run().map_err(|code| {
        (
            code,
            matches!(
                code,
                "transfer.effect_uncertain" | "remote.mutation_effect_uncertain"
            ),
        )
    })
}

pub(crate) fn upload_personal(
    app: &AppHandle,
    capture: &NativeConversationMediaClientCapture,
    binding: ConversationMediaUploadBindingV1,
    source: &mut dyn TransferSource,
    exchange: &mut Exchange<'_>,
    current: &dyn Fn() -> Result<(), &'static str>,
) -> Result<TransferCommitReceipt, (&'static str, bool)> {
    upload(app, capture, binding, source, exchange, current).map_err(|code| {
        (
            code,
            matches!(
                code,
                "transfer.effect_uncertain" | "remote.mutation_effect_uncertain"
            ),
        )
    })
}
pub(crate) fn upload_personal_file(
    app:&AppHandle,capture:&NativeConversationMediaClientCapture,binding:ConversationFileUploadBindingV1,
    source:&mut dyn TransferSource,exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>,
) ->Result<TransferCommitReceipt,(&'static str,bool)>{
    upload_binding(app,capture,ConversationMediaTransferBindingV1::FileUpload {binding},source,exchange,current)
        .map_err(|code|(code,matches!(code,"transfer.effect_uncertain"|"remote.mutation_effect_uncertain")))
}

pub(crate) fn upload_server_files(app:&AppHandle,scope:&AuthenticatedInterconnectScope,known:KnownWorkspaceConnection,
    conversation:&str,mutation:&str,files:&[ConversationFileAttachmentV1])->Result<(),(&'static str,bool)>{
    let run=||->Result<(),&'static str>{
        let WorkspaceInvitation::Server {server_license}=decode_invitation_code(&known.invitation_code).map_err(|_|"workspace.invitation_invalid")?
            else{return Err("workspace.invitation_target_mismatch");};
        let member=known.member_card.as_ref().ok_or("server.account_login_required")?;
        let context=AuthenticatedTransferContext {source_id:known.workspace_id.clone(),actor:TransferActor::ServerMember {
            member_id:member.claims.member_id.clone(),device_id:scope.native.device_id.clone()},session_binding:"native-server-file-selection".into(),connection_epoch:1};
        let mut control=ServerControl {app,scope,known:known.clone(),transport:None,context:None,
            certificate_sha256:server_license.claims.tls_certificate_sha256.clone()};
        for file in files {
            let binding=ConversationMediaTransferBindingV1::FileUpload {binding:ConversationFileUploadBindingV1 {
                version:1,scope:PdiRelayScopeV1::Server {server_id:server_license.claims.server_id.clone(),workspace_id:known.workspace_id.clone()},
                conversation_id:conversation.into(),publication:ConversationMediaPublicationV1::Human {mutation_id:mutation.into()},file_ref:file.file_ref.clone()}};
            let operation=super::transfer_host_runtime::operation_digest(&("yichen.conversation.file.upload.v1",&context.source_id,&binding)).map_err(core_error)?;
            let enqueue=upload_request(operation,&binding)?;
            let expected=ConversationMediaTransferExpectation::from_enqueue(context.clone(),binding.clone(),&enqueue)?;
            let mut source=super::conversation_files_native::PreparedConversationFileSource::new(app,scope,file,&binding).map_err(core_error)?;
            let receipt = upload_task(app,scope,&binding,enqueue,&expected,&mut source,&mut control)?;
            crate::interconnect_debug::record_server_upload_confirmation(&binding, &receipt);
        }
        Ok(())
    };
    run().map_err(|code|(code,matches!(code,"transfer.effect_uncertain"|"remote.mutation_effect_uncertain")))
}

fn upload(
    app: &AppHandle,
    capture: &NativeConversationMediaClientCapture,
    binding: ConversationMediaUploadBindingV1,
    source: &mut dyn TransferSource,
    exchange: &mut Exchange<'_>,
    current: &dyn Fn() -> Result<(), &'static str>,
) -> Result<TransferCommitReceipt, &'static str> {
    let binding = ConversationMediaTransferBindingV1::Upload { binding };
    upload_binding(app,capture,binding,source,exchange,current)
}

fn upload_binding(app:&AppHandle,capture:&NativeConversationMediaClientCapture,binding:ConversationMediaTransferBindingV1,
    source:&mut dyn TransferSource,exchange:&mut Exchange<'_>,current:&dyn Fn()->Result<(),&'static str>)
    ->Result<TransferCommitReceipt,&'static str>{
    let operation_id = super::transfer_host_runtime::operation_digest(&(
        "yichen.conversation.media.upload.v1",
        &capture.host,
        &binding,
    ))
    .map_err(core_error)?;
    let enqueue = upload_request(operation_id, &binding)?;
    let expected = ConversationMediaTransferExpectation::from_enqueue(
        capture.context.clone(),
        binding.clone(),
        &enqueue,
    )?;
    let mut control = PersonalControl {
        capture,
        exchange,
        current,
    };
    upload_task(
        app,
        &capture.scope,
        &binding,
        enqueue,
        &expected,
        source,
        &mut control,
    )
}
fn upload_request(
    operation_id: String,
    binding: &ConversationMediaTransferBindingV1,
) -> Result<TransferEnqueueRequest, &'static str> {
    let resource=match binding {
        ConversationMediaTransferBindingV1::Upload {binding:upload}=>TransferResourceRequest::ConversationMediaUpload {
            source:binding.object().map_err(|_|"transfer.invalid_request")?,binding:upload.clone()},
        ConversationMediaTransferBindingV1::FileUpload {binding:upload}=>TransferResourceRequest::ConversationFileUpload {
            source:binding.object().map_err(|_|"transfer.invalid_request")?,binding:upload.clone()},
        _=>return Err("transfer.invalid_request"),
    };
    Ok(TransferEnqueueRequest {
        operation_id,
        resource,
        chunk_bytes: 65_536,
    })
}
fn upload_task(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    binding: &ConversationMediaTransferBindingV1,
    enqueue: TransferEnqueueRequest,
    expected: &ConversationMediaTransferExpectation,
    source: &mut dyn TransferSource,
    control: &mut dyn MediaControl,
) -> Result<TransferCommitReceipt, &'static str> {
    let query = TransferManagementRequest::Query {
        identity: expected.descriptor.identity.clone(),
    };
    let first = match control.action(&query, expected) {
        Ok(response) => response,
        Err("transfer.request_not_found") => control.action(
            &TransferManagementRequest::Enqueue { request: enqueue },
            expected,
        )?,
        Err(code) => return Err(code),
    };
    let first = match first {
        TransferManagementResponse::Task { task, receipt, .. } => {
            if task.state == UnifiedTransferState::Completed {
                return receipt.ok_or("transfer.effect_uncertain");
            }
            if matches!(
                task.state,
                UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
            ) {
                return Err("transfer.effect_uncertain");
            }
            if task.state == UnifiedTransferState::Verifying {
                control.action(
                    &TransferManagementRequest::FinishUpload {
                        identity: task.identity.clone(),
                        expected_revision: task.revision,
                    },
                    expected,
                )?;
                return receipt_query(expected, control);
            }
            let next = match task.state {
                UnifiedTransferState::Queued
                | UnifiedTransferState::Admitted
                | UnifiedTransferState::Transferring => TransferManagementRequest::RenewTicket {
                    identity: task.identity,
                },
                UnifiedTransferState::Disconnected => TransferManagementRequest::Resume {
                    identity: task.identity,
                    expected_revision: task.revision,
                },
                UnifiedTransferState::Paused => return Err("transfer.paused"),
                _ => return Err("transfer.state_invalid"),
            };
            control.action(&next, expected)?
        }
        other => other,
    };
    let (ticket, descriptor) = match first {
        TransferManagementResponse::Enqueued {
            binding, ticket, ..
        }
        | TransferManagementResponse::Ticket { binding, ticket } => (ticket, binding.descriptor),
        _ => return Err("remote.response_binding_invalid"),
    };
    let queried = control.action(&query, expected)?;
    let TransferManagementResponse::Task { task, .. } = queried else {
        return Err("remote.response_binding_invalid");
    };
    let mut cursor = yichen_transfer::client::UploadCursor::from_verified_pages(
        &descriptor,
        task.revision,
        CoreLimits::default(),
        |after| match control
            .action(
                &TransferManagementRequest::VerifiedRanges {
                    identity: descriptor.identity.clone(),
                    expected_revision: task.revision,
                    after_offset: after,
                    limit: 256,
                },
                expected,
            )
            .map_err(|_| CoreError::SourceUnavailable)?
        {
            TransferManagementResponse::VerifiedRanges { page } => Ok(page),
            _ => Err(CoreError::InvalidContract),
        },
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
    let runtime = app.state::<DesktopInterconnectState>();
    let scheduler = app
        .state::<super::transfer_host_runtime::DesktopTransferHostState>()
        .scheduler();
    let scheduled = ScheduledTransfer {
        transfer_id: yichen_transfer::integrity::sha256(
            &serde_json::to_vec(&descriptor.identity).map_err(|_| "transfer.invalid_request")?,
        ),
        source_id: descriptor.identity.source_id.clone(),
        principal_id: scope.native.owner_person_id.clone(),
        class: TrafficClass::Bulk,
        quantum_bytes: descriptor.chunk_bytes,
    };
    let result = (|| {
        loop {
            control.current()?;
            let chunk = {
                let _quantum = scheduler
                    .acquire(
                        scheduled.clone(),
                        Instant::now() + Duration::from_secs(15),
                        &runtime.keepalive_stopped,
                    )
                    .map_err(core_error)?;
                cursor.read_next(source).map_err(core_error)?
            };
            let Some(chunk) = chunk else { break };
            control.current()?;
            if !chunk.already_verified {
                let range = BinaryRangeRequest {
                    transfer_id: descriptor.identity.transfer_id.clone(),
                    object: descriptor.sink.clone(),
                    direction: TransferDirection::Upload,
                    offset: chunk.offset,
                    length: chunk.bytes.len() as u32,
                };
                let digest = io
                    .block_on(binary.upload(
                        ticket.bearer.expose(),
                        &range,
                        &chunk.bytes,
                        &chunk.sha256,
                    ))
                    .map_err(binary_error)?;
                if digest != chunk.sha256 {
                    return Err("transfer.integrity_failed");
                }
            }
        }
        if cursor.completed_sha256().map_err(core_error)? != binding.blob_ref().sha256() {
            return Err("transfer.integrity_failed");
        }
        let TransferManagementResponse::Task { task, .. } = control.action(&query, expected)?
        else {
            return Err("remote.response_binding_invalid");
        };
        control.action(
            &TransferManagementRequest::FinishUpload {
                identity: task.identity,
                expected_revision: task.revision,
            },
            expected,
        )?;
        receipt_query(expected, control)
    })();
    let close = io
        .block_on(binary.close_until((Instant::now() + Duration::from_secs(5)).into()))
        .map_err(binary_error);
    match result {
        Ok(receipt) => {
            close?;
            Ok(receipt)
        }
        Err(code) => {
            let _ = close;
            Err(code)
        }
    }
}
fn receipt_query(
    expected: &ConversationMediaTransferExpectation,
    control: &mut dyn MediaControl,
) -> Result<TransferCommitReceipt, &'static str> {
    match control.action(
        &TransferManagementRequest::Query {
            identity: expected.descriptor.identity.clone(),
        },
        expected,
    )? {
        TransferManagementResponse::Task {
            task,
            receipt: Some(receipt),
            ..
        } if task.state == UnifiedTransferState::Completed => Ok(receipt),
        _ => Err("transfer.effect_uncertain"),
    }
}
fn action(
    capture: &NativeConversationMediaClientCapture,
    action: &TransferManagementRequest,
    expected: &ConversationMediaTransferExpectation,
    exchange: &mut Exchange<'_>,
    current: &dyn Fn() -> Result<(), &'static str>,
) -> Result<TransferManagementResponse, &'static str> {
    current()?;
    let request = personal_conversation_media_transfer_request(
        &capture.host.source_workspace_id,
        &capture.session.session_id,
        action,
        ipc::unix_time_ms()?,
    )?;
    let result = exchange(&request).map_err(|(code, uncertain)| {
        if uncertain {
            "transfer.effect_uncertain"
        } else {
            code
        }
    })?;
    current().map_err(|code| {
        if request.effect == RemoteRequestEffect::Mutation {
            "transfer.effect_uncertain"
        } else {
            code
        }
    })?;
    yichen_interconnect::client::transfer_mutation_result(
        decode_conversation_media_transfer_response(result, action, expected, ipc::unix_time_ms()?),
        request.effect,
    )
}
fn core_error(error: CoreError) -> &'static str {
    super::transfer_host_runtime::control_error(error)
}
fn binary_error(error: yichen_interconnect::binary_data::BinaryDataError) -> &'static str {
    match error {
        yichen_interconnect::binary_data::BinaryDataError::Unauthorized
        | yichen_interconnect::binary_data::BinaryDataError::Revoked => "transfer.revoked",
        yichen_interconnect::binary_data::BinaryDataError::Integrity => "transfer.integrity_failed",
        _ => "transfer.source_unavailable",
    }
}
