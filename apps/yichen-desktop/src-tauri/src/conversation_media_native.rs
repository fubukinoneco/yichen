//! Private sidecar-to-native materialization. Local paths stop at this bridge;
//! public content and preview leases contain only immutable references.
use super::*;
use serde::{Deserialize,Serialize};
use serde_json::json;
use yichen_contracts::{
    BeichenConversationAttachment, ConversationAttachmentMetadataV1, ConversationContentPartV1,
    ConversationContentV1, ConversationMediaRefV1, ConversationMediaTransferBindingV1,
};
use yichen_transfer::ConversationAttachmentStore;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use crate::ipc_caller::is_main_renderer;

#[derive(Serialize)]
pub(crate) struct ConversationImagePrepareResult {
    version:u16,
    attachments:Vec<yichen_contracts::ConversationContentAttachmentV1>,
}

#[tauri::command]
pub(crate) async fn beichen_conversation_image_prepare(app:AppHandle,caller:tauri::Webview,
    request:yichen_contracts::CommandEnvelope<yichen_contracts::NativeConversationFilePrepareRequestV1>)
    ->Result<yichen_contracts::CommandResponseEnvelope<ConversationImagePrepareResult>,&'static str> {
    request.validate().map_err(|_|"desktop.invalid_command_envelope")?;
    if request.command!="beichen.conversation_image_prepare" || !is_main_renderer(&caller) {return Err("desktop.invalid_command_name");}
    if request.payload.item_refs.is_empty() || request.payload.item_refs.len()>4 {return Err("conversation.content_invalid");}
    tauri::async_runtime::spawn_blocking(move || {
        let identity=app.state::<DesktopIdentityState>();
        let scope=identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let store=app.state::<ConversationAttachmentStore>();
        let now=ipc::unix_time_ms()?;
        // Same controlled selection/staging owner as normal local Beichen.
        let selected=store.stage_user_files(&scope.native.owner_person_id,&request.payload.item_refs,now).map_err(crate::map_conversation_transfer_error)?;
        let prepared=(|| {
            let mut attachments=Vec::new();
            for attachment in &selected {
                identity.check_interconnect_scope(&scope)?;
                attachments.push(store.prepare_selected_image(&scope.native.owner_person_id,attachment,now).map_err(crate::map_conversation_transfer_error)?);
            }
            Ok::<_,&'static str>(attachments)
        })();
        let attachments=match prepared {Ok(attachments)=>attachments,Err(code)=>{
            // These are fresh, unsubmitted selections, not outbox/Unknown data.
            for attachment in &selected {let _=store.discard(&scope.native.owner_person_id,&attachment.attachment_id,now);}
            return Err(code);
        }};
        identity.check_interconnect_scope(&scope)?;
        let trace=request.trace.child(ipc::random_hex(8)?).map_err(|_|"desktop.trace_unavailable")?;
        yichen_contracts::CommandResponseEnvelope::succeeded(trace,request.command_id,ConversationImagePrepareResult {version:1,attachments})
            .map_err(|_|"desktop.response_envelope_unavailable")
    }).await.map_err(|_|"beichen.attachment_request_invalid")?
}

#[tauri::command]
pub(crate) async fn beichen_conversation_file_preview_open(app:AppHandle,caller:tauri::Webview,
    request:yichen_contracts::CommandEnvelope<yichen_contracts::NativeConversationFileDownloadRequestV1>)
    ->Result<yichen_contracts::CommandResponseEnvelope<yichen_contracts::BeichenConversationAttachmentPreviewOpenResult>,&'static str> {
    request.validate().map_err(|_|"desktop.invalid_command_envelope")?;
    if request.command!="beichen.conversation_file_preview_open" || !is_main_renderer(&caller) {return Err("desktop.invalid_command_name");}
    if !matches!(request.payload.reference,yichen_contracts::ConversationDownloadReferenceV1::File {..}) {return Err("conversation.file_invalid");}
    tauri::async_runtime::spawn_blocking(move || {
        let identity=app.state::<DesktopIdentityState>();
        let scope=identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let _work=app.state::<DesktopInterconnectState>().register_owned_source_work()?;
        let snapshot=super::conversation_files_native::file_snapshot(&app,&scope,&request.payload)?;
        identity.check_interconnect_scope(&scope)?;
        let lease=app.state::<ConversationAttachmentStore>().open_file_snapshot_preview(&scope.native.owner_person_id,snapshot,ipc::unix_time_ms()?)
            .map_err(|error|if error.kind()==yichen_transfer::TransferErrorKind::InvalidRequest {"conversation.file_preview_unsupported"}else{crate::map_conversation_transfer_error(error)})?;
        identity.check_interconnect_scope(&scope)?;
        let trace=request.trace.child(ipc::random_hex(8)?).map_err(|_|"desktop.trace_unavailable")?;
        yichen_contracts::CommandResponseEnvelope::succeeded(trace,request.command_id,yichen_contracts::BeichenConversationAttachmentPreviewOpenResult {
            url:crate::conversation_attachment_preview_url(&lease.preview_id),preview_id:lease.preview_id,mime_type:lease.mime_type,size_bytes:lease.size_bytes})
            .map_err(|_|"desktop.response_envelope_unavailable")
    }).await.map_err(|_|"beichen.attachment_preview_unavailable")?
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PreviewScope {
    Personal,
    Server,
    Framework,
}
impl PreviewScope {
    fn needs_local_framework_profile(self, remote_source: bool) -> bool {
        matches!(self, Self::Framework) && !remote_source
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ConversationMediaPreviewOpenRequest {
    workspace_id: String,
    scope: PreviewScope,
    conversation_id: String,
    message_id: String,
    media_ref: ConversationMediaRefV1,
}
impl ConversationMediaPreviewOpenRequest {
    pub(super) fn for_framework(
        workspace_id: String,
        conversation_id: String,
        message_id: String,
        media_ref: ConversationMediaRefV1,
    ) -> Result<Self, &'static str> {
        let request = Self { workspace_id, scope: PreviewScope::Framework, conversation_id, message_id, media_ref };
        request.validate()?;
        Ok(request)
    }

    fn validate(&self) -> Result<(), &'static str> {
        let scope = yichen_contracts::PdiRelayScopeV1::Personal {
            workspace_id: self.workspace_id.clone(),
        };
        let valid = if matches!(self.scope, PreviewScope::Framework) {
            yichen_contracts::FrameworkConversationMediaDownloadBindingV1 {
                version: 1,
                scope,
                conversation_id: self.conversation_id.clone(),
                message_id: self.message_id.clone(),
                media_ref: self.media_ref.clone(),
            }
            .validate()
        } else {
            yichen_contracts::ConversationMediaDownloadBindingV1 {
                version: 1,
                scope,
                conversation_id: self.conversation_id.clone(),
                message_id: self.message_id.clone(),
                media_ref: self.media_ref.clone(),
            }
            .validate()
        };
        valid.map_err(|_| "conversation.content_invalid")
    }
}

#[tauri::command]
pub(crate) async fn beichen_conversation_media_preview_open(
    app: AppHandle,
    caller: tauri::Webview,
    request: yichen_contracts::CommandEnvelope<ConversationMediaPreviewOpenRequest>,
) -> Result<
    yichen_contracts::CommandResponseEnvelope<
        yichen_contracts::BeichenConversationAttachmentPreviewOpenResult,
    >,
    &'static str,
> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "beichen.conversation_media_preview_open" {
        return Err("desktop.invalid_command_name");
    }
    if !is_main_renderer(&caller) {
        return Err("beichen.attachment_preview_unavailable");
    }
    request.payload.validate()?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let _work = app
            .state::<DesktopInterconnectState>()
            .register_owned_source_work()?;
        let lease = resolve_preview(&app, &scope, &request.payload)?;
        identity.check_interconnect_scope(&scope)?;
        let result = yichen_contracts::BeichenConversationAttachmentPreviewOpenResult {
            url: crate::conversation_attachment_preview_url(&lease.preview_id),
            preview_id: lease.preview_id,
            mime_type: lease.mime_type,
            size_bytes: lease.size_bytes,
        };
        result
            .validate()
            .map_err(|_| "beichen.attachment_preview_unavailable")?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        yichen_contracts::CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "beichen.attachment_preview_unavailable")?
}

fn resolve_preview(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &ConversationMediaPreviewOpenRequest,
) -> Result<yichen_transfer::ConversationAttachmentPreviewLease, &'static str> {
    let connections = WorkspaceConnectionStore::load(&scope.profile)?;
    let known = connections
        .into_iter()
        .find(|entry| entry.workspace_id == request.workspace_id);
    let attachments = app.state::<ConversationAttachmentStore>();
    let now = ipc::unix_time_ms()?;
    if matches!(request.scope, PreviewScope::Framework) {
        let beichen = app.state::<crate::beichen::DesktopBeichenState>();
        let _profile = if request.scope.needs_local_framework_profile(known.is_some()) {
            Some(beichen.try_normal_profile_read(&scope.native.owner_person_id)?)
        } else {
            None
        };
        let attachment_id = if let Some(known) = known {
            if known.kind != WorkspaceEntryKind::TrustedDevice {
                return Err("workspace.source_mismatch");
            }
            let binding = yichen_contracts::FrameworkConversationMediaDownloadBindingV1 {
                version: 1,
                scope: yichen_contracts::PdiRelayScopeV1::Personal {
                    workspace_id: request.workspace_id.clone(),
                },
                conversation_id: request.conversation_id.clone(),
                message_id: request.message_id.clone(),
                media_ref: request.media_ref.clone(),
            };
            let snapshot = super::conversation_media_binary_client::download_framework(
                app, scope, known, binding,
            )?;
            return attachments
                .open_media_snapshot_preview(&scope.native.owner_person_id, snapshot, now)
                .map_err(crate::map_conversation_transfer_error);
        } else {
            super::pdi::conversation_media::native_framework_media_attachment(
                app,
                scope,
                &request.workspace_id,
                &request.conversation_id,
                &request.message_id,
                &request.media_ref,
            )
            .map_err(super::transfer_host_runtime::control_error)?
        };
        // The exact history lookup above is authoritative; a library entry or
        // an old browser attachment is never a substitute for this reference.
        attachments
            .read_archived_media(
                &scope.native.owner_person_id,
                &attachment_id,
                &request.media_ref,
                0,
                1,
                now,
            )
            .map_err(crate::map_conversation_transfer_error)?;
        return attachments
            .open_preview(&scope.native.owner_person_id, &attachment_id, now)
            .map_err(crate::map_conversation_transfer_error);
    }
    let snapshot = if let Some(known) = known {
        match (request.scope, known.kind) {
            (PreviewScope::Server, WorkspaceEntryKind::Server) => {
                let binding = yichen_contracts::ConversationMediaDownloadBindingV1 {
                    version: 1,
                    scope: yichen_contracts::PdiRelayScopeV1::Server {
                        server_id: known.server_id.clone().ok_or("workspace.source_mismatch")?,
                        workspace_id: request.workspace_id.clone(),
                    },
                    conversation_id: request.conversation_id.clone(),
                    message_id: request.message_id.clone(),
                    media_ref: request.media_ref.clone(),
                };
                super::conversation_media_binary_client::download_server(
                    app, scope, known, binding,
                )?
            }
            (PreviewScope::Personal, WorkspaceEntryKind::TrustedDevice)
                if known.personal_link_id.is_none() =>
            {
                let target =
                    super::pdi_client::capture_verified_target(app, scope, &request.workspace_id)?;
                let binding = yichen_contracts::ConversationMediaDownloadBindingV1 {
                    version: 1,
                    scope: yichen_contracts::PdiRelayScopeV1::Personal {
                        workspace_id: request.workspace_id.clone(),
                    },
                    conversation_id: request.conversation_id.clone(),
                    message_id: request.message_id.clone(),
                    media_ref: request.media_ref.clone(),
                };
                super::pdi_client::with_remote_conversation_media_transport(
                    app,
                    scope,
                    &target,
                    |capture, exchange, current| {
                        super::conversation_media_binary_client::download_personal(
                            app, capture, binding, exchange, current,
                        )
                        .map_err(|code| (code, false))
                    },
                )
                .map_err(|(code, _)| code)?
            }
            _ => return Err("workspace.source_mismatch"),
        }
    } else {
        let (service, context, media_scope) = super::pdi::conversation_media::native_human_service(
            app,
            scope,
            &request.workspace_id,
            &request.conversation_id,
        )
        .map_err(super::transfer_host_runtime::control_error)?;
        if !matches!(
            (request.scope, &media_scope),
            (
                PreviewScope::Personal,
                yichen_contracts::PdiRelayScopeV1::Personal { .. }
            ) | (
                PreviewScope::Server,
                yichen_contracts::PdiRelayScopeV1::Server { .. }
            )
        ) {
            return Err("workspace.source_mismatch");
        }
        let binding = ConversationMediaTransferBindingV1::Download {
            binding: yichen_contracts::ConversationMediaDownloadBindingV1 {
                version: 1,
                scope: media_scope,
                conversation_id: request.conversation_id.clone(),
                message_id: request.message_id.clone(),
                media_ref: request.media_ref.clone(),
            },
        };
        service
            .snapshot_for_download(&context, &binding)
            .map_err(super::transfer_host_runtime::control_error)?
    };
    attachments
        .open_media_snapshot_preview(&scope.native.owner_person_id, snapshot, now)
        .map_err(crate::map_conversation_transfer_error)
}

pub(crate) fn read_explicit_human_image(app:&AppHandle,scope:&AuthenticatedInterconnectScope,
    request:&yichen_contracts::NativeConversationFileDownloadRequestV1,media:&ConversationMediaRefV1)
    ->Result<Vec<u8>,&'static str>{
    let preview=resolve_preview(app,scope,&ConversationMediaPreviewOpenRequest {workspace_id:request.workspace_id.clone(),
        scope:match request.scope {yichen_contracts::ConversationFileScopeV1::Personal=>PreviewScope::Personal,
            yichen_contracts::ConversationFileScopeV1::Server=>PreviewScope::Server},
        conversation_id:request.conversation_id.clone(),message_id:request.message_id.clone(),media_ref:media.clone()})?;
    let attachments=app.state::<ConversationAttachmentStore>();
    let result=attachments.read_preview(&preview.preview_id,None,ipc::unix_time_ms()?).map(|content|content.bytes).map_err(crate::map_conversation_transfer_error);
    let _=attachments.release_preview(&scope.native.owner_person_id,&preview.preview_id);
    result
}

pub(super) fn read_explicit_framework_image(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    request: &ConversationMediaPreviewOpenRequest,
) -> Result<Vec<u8>, &'static str> {
    if !matches!(request.scope, PreviewScope::Framework) {
        return Err("conversation.content_invalid");
    }
    // Re-resolve the exact history binding after the picker. A completed remote
    // snapshot may reuse its verified bytes, but an old renderer lease proves no access.
    let lease = resolve_preview(app, scope, request)?;
    let attachments = app.state::<ConversationAttachmentStore>();
    let content = (|| {
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        attachments.read_preview(&lease.preview_id, None, ipc::unix_time_ms()?)
            .map_err(crate::map_conversation_transfer_error)
    })();
    let _ = attachments.release_preview(&scope.native.owner_person_id, &lease.preview_id);
    verified_framework_original(&request.media_ref, content?)
}

fn verified_framework_original(
    media: &ConversationMediaRefV1,
    content: yichen_transfer::ConversationAttachmentPreviewContent,
) -> Result<Vec<u8>, &'static str> {
    if content.mime_type != media.mime_type
        || content.total_size_bytes != media.byte_length
        || content.range_start != 0
        || content.range_end.checked_add(1) != Some(media.byte_length)
        || content.bytes.len() as u64 != media.byte_length
        || yichen_transfer::integrity::sha256(&content.bytes) != media.sha256
    {
        return Err("transfer.integrity");
    }
    Ok(content.bytes)
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocalConversationMediaSource {
    pub(crate) media_ref: ConversationMediaRefV1,
    pub(crate) attachment_id: String,
    #[serde(default)]
    pub(crate) local_path: Option<String>,
    #[serde(default)]
    pub(crate) snapshot_ref: Option<yichen_transfer::ConversationMemeSnapshotRefV2>,
    #[serde(default)]
    pub(crate) generated_chart_ref: Option<yichen_transfer::ConversationGeneratedChartRefV1>,
}

fn meme_snapshot_parent_matches(request: &yichen_transfer::ConversationMemeSnapshotRequestV2, parent: &str) -> bool {
    !parent.is_empty() && (request.producer.is_some() || request.draft_request_id.as_deref() == Some(parent))
}

pub(crate) fn freeze_meme_snapshot_from_sidecar(app: &AppHandle, person: &str, parent_request_id: &str, payload: &Value, existing_only: bool) -> Result<Value, &'static str> {
    let request: yichen_transfer::ConversationMemeSnapshotRequestV2 = serde_json::from_value(payload.clone())
        .map_err(|_| "beichen.memes.snapshot_invalid")?;
    if !meme_snapshot_parent_matches(&request, parent_request_id) {
        return Err("beichen.memes.snapshot_scope_invalid");
    }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    if scope.native.owner_person_id != person { return Err("beichen.memes.snapshot_scope_invalid"); }
    let beichen = app.state::<crate::beichen::DesktopBeichenState>();
    let _profile = beichen.try_normal_profile_read(person)?;
    identity.check_interconnect_scope(&scope)?;
    let store = app.state::<ConversationAttachmentStore>();
    let now = ipc::unix_time_ms()?;
    let result = if existing_only {
        store.resume_meme_snapshot(person, &request, now).map_err(crate::map_conversation_transfer_error)?
            .ok_or("beichen.memes.snapshot_not_found")?
    } else { store.freeze_meme_snapshot(person, &request, now).map_err(crate::map_conversation_transfer_error)? };
    identity.check_interconnect_scope(&scope)?;
    serde_json::to_value(result).map_err(|_| "beichen.memes.snapshot_invalid")
}

pub(crate) fn freeze_generated_chart_from_sidecar(app: &AppHandle, person: &str, parent_request_id: &str, payload: &Value, existing_only: bool) -> Result<Value, &'static str> {
    let request: yichen_transfer::ConversationGeneratedChartRequestV1 = serde_json::from_value(payload.clone())
        .map_err(|_| "beichen.data_chart.generated_invalid")?;
    if parent_request_id.is_empty() { return Err("beichen.data_chart.generated_scope_invalid"); }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    if scope.native.owner_person_id != person { return Err("beichen.data_chart.generated_scope_invalid"); }
    let beichen = app.state::<crate::beichen::DesktopBeichenState>();
    let _profile = beichen.try_normal_profile_read(person)?;
    identity.check_interconnect_scope(&scope)?;
    let store = app.state::<ConversationAttachmentStore>();
    let now = ipc::unix_time_ms()?;
    let result = if existing_only {
        store.resume_generated_chart(person, &request, now).map_err(crate::map_conversation_transfer_error)?
            .ok_or("beichen.data_chart.generated_not_found")?
    } else { store.freeze_generated_chart(person, &request, now).map_err(crate::map_conversation_transfer_error)? };
    identity.check_interconnect_scope(&scope)?;
    serde_json::to_value(result).map_err(|_| "beichen.data_chart.generated_invalid")
}

pub(crate) fn materialize_received_media_for_sidecar(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    snapshot: &yichen_transfer::VerifiedConversationMediaSnapshot,
    attachment: &yichen_contracts::ConversationContentAttachmentV1,
    owner_key:&str,
    now: u64,
) -> Result<yichen_transfer::ConversationAttachmentSidecarPayload, &'static str> {
    attachment
        .validate()
        .map_err(|_| "conversation.content_invalid")?;
    if snapshot.media_ref() != &attachment.media_ref {
        return Err("remote.response_binding_invalid");
    }
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let store = app.state::<ConversationAttachmentStore>();
    let owned = store
        .cache_received_media(
            &scope.native.owner_person_id,
            snapshot,
            &attachment.display_name,
            Some(attachment.metadata.clone()),
            owner_key,
            now,
        )
        .map_err(crate::map_conversation_transfer_error)?;
    identity.check_interconnect_scope(scope)?;
    let mut sources = store
        .materialize_for_sidecar(
            &scope.native.owner_person_id,
            std::slice::from_ref(&owned),
            now,
        )
        .map_err(crate::map_conversation_transfer_error)?;
    sources.pop().ok_or("transfer.source_unavailable")
}

pub(crate) fn ingress_media_owner_key(workspace:&str,conversation:&str,message:&str)->Result<String,&'static str> {
    super::transfer_host_runtime::operation_digest(&("conversation.native-input-cache.v1",workspace,conversation,message))
        .map_err(super::transfer_host_runtime::control_error)
}

pub(crate) fn bind_received_bundle_run(app:&AppHandle,scope:&AuthenticatedInterconnectScope,bundle:Option<&Value>,accepted:&Value)->Result<(),&'static str> {
    let Some(bundle)=bundle else {return Ok(())};
    if accepted.get("accepted")!=Some(&json!(true)) {return Ok(())}
    let run=accepted.get("run_id").and_then(Value::as_str).ok_or("beichen.framework_ingress_rejected")?;
    let values=bundle.get("attachments").and_then(Value::as_array).ok_or("beichen.framework_ingress_rejected")?;
    let store=app.state::<ConversationAttachmentStore>();
    for value in values {
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        let id=value.get("attachment_id").and_then(Value::as_str).ok_or("beichen.framework_ingress_rejected")?;
        store.bind_received_media_run(&scope.native.owner_person_id,id,run).map_err(crate::map_conversation_transfer_error)?;
    }
    Ok(())
}

pub(crate) fn maintain_received_media_cache(app:&AppHandle,scope:&AuthenticatedInterconnectScope,beichen:&crate::beichen::DesktopBeichenState,
    cursor:Option<&str>,now:u64)->Result<Option<String>,&'static str> {
    let store=app.state::<ConversationAttachmentStore>();
    enum Hold { Input(yichen_transfer::ConversationReceivedMediaRunHold), Output(yichen_transfer::ConversationSubmittedMediaRunHold) }
    impl Hold { fn id(&self)->&str {match self {Self::Input(hold)=>&hold.attachment_id,Self::Output(hold)=>&hold.attachment_id}} }
    let mut holds=store.received_media_run_holds(&scope.native.owner_person_id,now).map_err(crate::map_conversation_transfer_error)?
        .into_iter().map(Hold::Input).collect::<Vec<_>>();
    holds.extend(store.submitted_media_run_holds(&scope.native.owner_person_id,now).map_err(crate::map_conversation_transfer_error)?.into_iter().map(Hold::Output));
    holds.sort_by(|left,right|left.id().cmp(right.id()));
    let mut remaining=holds.iter().filter(|hold|cursor.is_none_or(|cursor|hold.id()>cursor)).peekable();
    let mut last=None;
    for hold in remaining.by_ref().take(8) {
        last=Some(hold.id().to_owned());
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        let request=match hold {
            Hold::Input(hold)=>json!({"run_id":hold.run_id,"attachment_id":hold.attachment_id,"sha256":hold.sha256}),
            Hold::Output(hold)=>serde_json::to_value(hold).map_err(|_|"beichen.attachment_payload_invalid")?,
        };
        let read=crate::framework_connector::sidecar(beichen,&scope.native.owner_person_id,"framework.media_retention.read",request.clone());
        let Ok(value)=read else {continue};
        match hold {
            Hold::Input(hold) if received_release_is_authorized(value.clone(),hold)=>{
                app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
                store.release_received_media_run(&scope.native.owner_person_id,hold,now).map_err(crate::map_conversation_transfer_error)?;
            },
            Hold::Output(hold) if submitted_release_is_authorized(value,hold)=>{
                app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
                store.release_submitted_media_run(&scope.native.owner_person_id,hold,now).map_err(crate::map_conversation_transfer_error)?;
            },
            _=>{},
        }
    }
    Ok(if remaining.peek().is_some() {last}else{None})
}

fn submitted_release_is_authorized(value:Value,hold:&yichen_transfer::ConversationSubmittedMediaRunHold)->bool {
    let Value::Object(mut fields)=value else {return false};
    if fields.remove("responses_settled")!=Some(json!(true)) || fields.remove("releasable")!=Some(json!(true))
        || !fields.remove("run_status").and_then(|value|value.as_str().map(str::to_owned))
            .is_some_and(|status|matches!(status.as_str(),"completed"|"failed"|"cancelled"|"timed_out")) {return false;}
    if fields.len() != (if hold.kind.is_some() {8}else{7}) || !fields.contains_key("tool_execution_id") {return false;}
    serde_json::from_value::<yichen_transfer::ConversationSubmittedMediaRunHold>(Value::Object(fields))
        .is_ok_and(|value|value.version==2 && value==*hold)
}

fn received_release_is_authorized(value:Value,hold:&yichen_transfer::ConversationReceivedMediaRunHold)->bool {
    #[derive(Deserialize)] #[serde(deny_unknown_fields)]
    struct Evidence {version:u16,run_id:String,attachment_id:String,sha256:String,run_status:String,responses_settled:bool,releasable:bool}
    let Ok(value)=serde_json::from_value::<Evidence>(value) else {return false};
    value.version==1 && value.run_id==hold.run_id && value.attachment_id==hold.attachment_id && value.sha256==hold.sha256
        && value.responses_settled && value.releasable && matches!(value.run_status.as_str(),"completed"|"failed"|"cancelled"|"timed_out")
}

pub(crate) fn archive_content_sources(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    content: &ConversationContentV1,
    sources: &[LocalConversationMediaSource],
    publication_key:&str,
    now: u64,
) -> Result<(), &'static str> {
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)?;
    let pairs = content_media_sources(content, sources)?;
    let attachments = app.state::<ConversationAttachmentStore>();
    for (attachment, source) in pairs {
        app.state::<DesktopIdentityState>()
            .check_interconnect_scope(scope)?;
        let prepared=if let Some(snapshot) = &source.snapshot_ref {
            if source.local_path.is_some() || source.generated_chart_ref.is_some() || source.attachment_id != snapshot.attachment_id {
                return Err("beichen.framework_response_invalid");
            }
            attachments.hold_meme_snapshot_publication(&scope.native.owner_person_id, snapshot,
                &attachment.media_ref, &attachment.display_name, &attachment.metadata, publication_key, now)
        }else if let Some(chart) = &source.generated_chart_ref {
            if source.local_path.is_some() || source.attachment_id != chart.attachment_id {
                return Err("beichen.framework_response_invalid");
            }
            attachments.hold_generated_chart_publication(&scope.native.owner_person_id, chart,
                &attachment.media_ref, &attachment.display_name, &attachment.metadata, publication_key, now)
        }else if attachment.metadata.meme.is_some() {
            attachments.borrow_sidecar_media(
                &scope.native.owner_person_id,
                std::path::Path::new(source.local_path.as_deref().ok_or("beichen.framework_response_invalid")?),
                &source.attachment_id,
                &attachment.display_name,
                &attachment.media_ref,
                Some(attachment.metadata.clone()),
                now,
            )
        }else {
            attachments.freeze_sidecar_media_source(&scope.native.owner_person_id,std::path::Path::new(source.local_path.as_deref().ok_or("beichen.framework_response_invalid")?),
                &source.attachment_id,&attachment.display_name,&attachment.media_ref,Some(attachment.metadata.clone()),publication_key,now)
        };
        prepared.map_err(crate::map_conversation_transfer_error)?;
    }
    Ok(())
}

pub(crate) fn ai_content_source_key(workspace:&str,conversation:&str,publication:&yichen_contracts::ConversationMediaPublicationV1)->Result<String,&'static str> {
    super::transfer_host_runtime::operation_digest(&("conversation.native-ai-source.v1",workspace,conversation,publication))
        .map_err(super::transfer_host_runtime::control_error)
}
pub(crate) fn complete_ai_content_publication(app:&AppHandle,scope:&AuthenticatedInterconnectScope,content:&ConversationContentV1,key:&str,now:u64) {
    let store=app.state::<ConversationAttachmentStore>();
    for part in &content.parts {
        let yichen_contracts::ConversationContentPartV1::Attachment{attachment,..}=part else {continue};
        let completed=app.state::<DesktopIdentityState>().check_interconnect_scope(scope)
            .and_then(|()|store.complete_media_publication(&scope.native.owner_person_id,&attachment.media_ref,&attachment.metadata,key,now)
                .map_err(crate::map_conversation_transfer_error));
        if let Err(code)=completed {crate::interconnect_debug::record("conversation.ai_source_held",Some(code),0,None,None);}
    }
}

fn content_media_sources<'a>(
    content: &'a ConversationContentV1,
    sources: &'a [LocalConversationMediaSource],
) -> Result<Vec<(&'a yichen_contracts::ConversationContentAttachmentV1, &'a LocalConversationMediaSource)>, &'static str> {
    content
        .validate()
        .map_err(|_| "beichen.framework_response_invalid")?;
    let mut used = std::collections::BTreeSet::new();
    let mut pairs = Vec::new();
    for part in &content.parts {
        let ConversationContentPartV1::Attachment { attachment, .. } = part else {
            continue;
        };
        let matches = sources
            .iter()
            .enumerate()
            .filter(|(_, source)| source.media_ref == attachment.media_ref)
            .collect::<Vec<_>>();
        if matches.len() != 1 || !used.insert(matches[0].0) {
            return Err("beichen.framework_response_invalid");
        }
        let source = matches[0].1;
        if usize::from(source.local_path.is_some()) + usize::from(source.snapshot_ref.is_some())
            + usize::from(source.generated_chart_ref.is_some()) != 1 {
            return Err("beichen.framework_response_invalid");
        }
        pairs.push((attachment, source));
    }
    if used.len() != sources.len() {
        return Err("beichen.framework_response_invalid");
    }
    Ok(pairs)
}

pub(crate) fn archive_sidecar_attachment(
    attachments: &ConversationAttachmentStore,
    person_id: &str,
    value: &Value,
    now: u64,
) -> Result<BeichenConversationAttachment, &'static str> {
    let invalid = "beichen.attachment_payload_invalid";
    if let Some(chart) = value.get("metadata").and_then(|metadata| metadata.get("_native_generated_chart_v1")) {
        let chart: yichen_transfer::ConversationGeneratedChartRefV1 = serde_json::from_value(chart.clone()).map_err(|_| invalid)?;
        let metadata = value.get("metadata").ok_or(invalid)?;
        if metadata.get("_native_snapshot_v2").is_some() || metadata.get("meme").is_some() || metadata.get("sticker").is_some()
            || value.get("attachment_id").and_then(Value::as_str) != Some(chart.attachment_id.as_str())
            || metadata.get("sha256").and_then(Value::as_str) != Some(chart.sha256.as_str())
            || metadata.get("producer").and_then(Value::as_str) != Some("beichen.data_chart")
            || value.get("media_type").and_then(Value::as_str) != Some("image") {
            return Err(invalid);
        }
        let owned = attachments.resolve_generated_chart(person_id, &chart, now).map_err(crate::map_conversation_transfer_error)?;
        let materialized = attachments.materialize_for_sidecar(person_id, std::slice::from_ref(&owned), now)
            .map_err(crate::map_conversation_transfer_error)?;
        let locators = value.get("locators").and_then(Value::as_array).ok_or(invalid)?;
        if locators.len() != 1 || locators[0].get("kind").and_then(Value::as_str) != Some("local_path")
            || locators[0].get("temporary").and_then(Value::as_bool) != Some(true)
            || locators[0].get("value").and_then(Value::as_str) != materialized.first().map(|item| item.local_path.as_str()) {
            return Err(invalid);
        }
        let media = ConversationMediaRefV1 {
            version: 1, media_id: chart.attachment_id.strip_prefix("att_").ok_or(invalid)?.into(), sha256: chart.sha256,
            byte_length: value.get("size_bytes").and_then(Value::as_u64).ok_or(invalid)?,
            mime_type: value.get("mime_type").and_then(Value::as_str).ok_or(invalid)?.into(),
            width: metadata.get("width").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or(invalid)?,
            height: metadata.get("height").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or(invalid)?,
            animated: metadata.get("animated").and_then(Value::as_bool).ok_or(invalid)?,
        };
        if value.get("filename").and_then(Value::as_str) != Some(owned.display_name.as_str())
            || attachments.media_attachment(person_id, &media, &Default::default(), now).map_err(crate::map_conversation_transfer_error)? != owned {
            return Err(invalid);
        }
        return Ok(owned);
    }
    if let Some(snapshot) = value.get("metadata").and_then(|metadata| metadata.get("_native_snapshot_v2")) {
        let snapshot: yichen_transfer::ConversationMemeSnapshotRefV2 = serde_json::from_value(snapshot.clone()).map_err(|_| invalid)?;
        if value.get("attachment_id").and_then(Value::as_str) != Some(snapshot.attachment_id.as_str())
            || value.get("metadata").and_then(|metadata| metadata.get("sha256")).and_then(Value::as_str) != Some(snapshot.sha256.as_str()) {
            return Err(invalid);
        }
        let owned = attachments.resolve_meme_snapshot(person_id, &snapshot, now).map_err(crate::map_conversation_transfer_error)?;
        if value.get("filename").and_then(Value::as_str) != Some(owned.display_name.as_str())
            || value.get("size_bytes").and_then(Value::as_u64) != Some(owned.size_bytes)
            || value.get("mime_type").and_then(Value::as_str) != owned.mime_type.as_deref()
            || value.get("metadata").and_then(|metadata| metadata.get("meme")) != serde_json::to_value(&owned.metadata).ok().as_ref().and_then(|metadata| metadata.get("meme")) {
            return Err(invalid);
        }
        return Ok(owned);
    }
    let id = value
        .get("attachment_id")
        .and_then(Value::as_str)
        .ok_or(invalid)?;
    let name = value
        .get("filename")
        .and_then(Value::as_str)
        .ok_or(invalid)?;
    let metadata = value.get("metadata").ok_or(invalid)?;
    let media_ref = ConversationMediaRefV1 {
        version: 1,
        media_id: id.strip_prefix("att_").ok_or(invalid)?.into(),
        sha256: metadata
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or(invalid)?
            .into(),
        byte_length: value
            .get("size_bytes")
            .and_then(Value::as_u64)
            .ok_or(invalid)?,
        mime_type: value
            .get("mime_type")
            .and_then(Value::as_str)
            .ok_or(invalid)?
            .into(),
        width: metadata
            .get("width")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or(invalid)?,
        height: metadata
            .get("height")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or(invalid)?,
        animated: metadata
            .get("animated")
            .and_then(Value::as_bool)
            .ok_or(invalid)?,
    };
    let public_metadata: ConversationAttachmentMetadataV1 =
        serde_json::from_value(json!({"meme":metadata.get("meme")})).map_err(|_| invalid)?;
    let paths = value
        .get("locators")
        .and_then(Value::as_array)
        .ok_or(invalid)?;
    let paths = paths
        .iter()
        .filter(|locator| locator.get("kind").and_then(Value::as_str) == Some("local_path"))
        .collect::<Vec<_>>();
    if paths.len() != 1 {
        return Err(invalid);
    }
    let path = paths[0]
        .get("value")
        .and_then(Value::as_str)
        .ok_or(invalid)?;
    attachments
        .borrow_sidecar_media(
            person_id,
            std::path::Path::new(path),
            id,
            name,
            &media_ref,
            Some(public_metadata),
            now,
        )
        .map_err(crate::map_conversation_transfer_error)
}

pub(crate) struct ArchivedConversationMediaSource<'a> {
    attachments: &'a ConversationAttachmentStore,
    person_id: String,
    attachment_id: String,
    media: ConversationMediaRefV1,
    object: yichen_contracts::TransferObjectRef,
}
impl<'a> ArchivedConversationMediaSource<'a> {
    pub(crate) fn new(
        attachments: &'a ConversationAttachmentStore,
        person_id: &str,
        attachment_id: &str,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<Self, CoreError> {
        Ok(Self {
            attachments,
            person_id: person_id.into(),
            attachment_id: attachment_id.into(),
            media: binding.media_ref().ok_or(CoreError::InvalidContract)?.clone(),
            object: binding.object().map_err(|_| CoreError::InvalidContract)?,
        })
    }
}
impl TransferSource for ArchivedConversationMediaSource<'_> {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot {
            object: self.object.clone(),
            total_bytes: self.media.byte_length,
        })
    }
    fn read_chunk(
        &mut self,
        object: &yichen_contracts::TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if object != &self.object {
            return Err(CoreError::Conflict);
        }
        self.attachments
            .read_archived_media(
                &self.person_id,
                &self.attachment_id,
                &self.media,
                offset,
                length,
                ipc::unix_time_ms().map_err(|_| CoreError::StorageUnavailable)?,
            )
            .map_err(|_| CoreError::SourceUnavailable)
    }
}

fn owned_sources(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    content: &ConversationContentV1,
    now: u64,
) -> Result<Vec<LocalConversationMediaSource>, (&'static str, bool)> {
    let store = app.state::<ConversationAttachmentStore>();
    let mut sources = Vec::new();
    for part in &content.parts {
        let ConversationContentPartV1::Attachment { attachment, .. } = part else {
            continue;
        };
        let owned = store
            .media_attachment(
                &scope.native.owner_person_id,
                &attachment.media_ref,
                &attachment.metadata,
                now,
            )
            .map_err(|error| (crate::map_conversation_transfer_error(error), false))?;
        if owned.display_name != attachment.display_name {
            return Err(("beichen.attachment_payload_invalid", false));
        }
        let mut private = store
            .materialize_for_sidecar(
                &scope.native.owner_person_id,
                std::slice::from_ref(&owned),
                now,
            )
            .map_err(|error| (crate::map_conversation_transfer_error(error), false))?;
        let private = private
            .pop()
            .ok_or(("transfer.source_unavailable", false))?;
        let snapshot_ref = store.meme_snapshot_reference(&scope.native.owner_person_id, &owned.attachment_id)
            .map_err(|error| (crate::map_conversation_transfer_error(error), false))?;
        let generated_chart_ref = store.generated_chart_reference(&scope.native.owner_person_id, &owned.attachment_id)
            .map_err(|error| (crate::map_conversation_transfer_error(error), false))?;
        sources.push(LocalConversationMediaSource {
            media_ref: attachment.media_ref.clone(),
            attachment_id: owned.attachment_id,
            local_path: if snapshot_ref.is_some() || generated_chart_ref.is_some() {None}else{Some(private.local_path)},
            snapshot_ref,
            generated_chart_ref,
        });
    }
    Ok(sources)
}

pub(crate) fn prepare_human_content_media(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace_id: &str,
    conversation_id: &str,
    mutation_id: &str,
    content: &ConversationContentV1,
) -> Result<(), (&'static str, bool)> {
    content
        .validate_message()
        .map_err(|_| ("conversation.content_invalid", false))?;
    let now = ipc::unix_time_ms().map_err(|code| (code, false))?;
    app.state::<DesktopIdentityState>()
        .check_interconnect_scope(scope)
        .map_err(|code| (code, false))?;
    hold_human_content_publication(app,scope,workspace_id,conversation_id,mutation_id,content,now).map_err(|code|(code,false))?;
    let sources = owned_sources(app, scope, content, now)?;
    if sources.is_empty() {
        return Ok(());
    }
    let connections = crate::workspace_connections::WorkspaceConnectionStore::load(&scope.profile)
        .map_err(|code| (code, false))?;
    if let Some(known) = connections
        .into_iter()
        .find(|entry| entry.workspace_id == workspace_id)
    {
        if known.kind == yichen_contracts::WorkspaceEntryKind::TrustedDevice
            && known.personal_link_id.is_none()
        {
            let target = super::pdi_client::capture_verified_target(app, scope, workspace_id)
                .map_err(|code| (code, false))?;
            return super::pdi_client::upload_remote_conversation_content(
                app,
                scope,
                &target,
                yichen_contracts::PdiRelayScopeV1::Personal {
                    workspace_id: workspace_id.into(),
                },
                conversation_id,
                yichen_contracts::ConversationMediaPublicationV1::Human {
                    mutation_id: mutation_id.into(),
                },
                content,
                &sources,
            );
        }
        if known.kind == yichen_contracts::WorkspaceEntryKind::Server {
            return super::conversation_media_binary_client::upload_server_content(
                app,
                scope,
                known,
                conversation_id,
                mutation_id,
                content,
            );
        }
        return Err(("conversation.media_unsupported", false));
    }
    let (service, context, conversation_scope) =
        super::pdi::conversation_media::native_human_service(
            app,
            scope,
            workspace_id,
            conversation_id,
        )
        .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
    let store = app.state::<ConversationAttachmentStore>();
    for source in sources {
        let binding = ConversationMediaTransferBindingV1::Upload {
            binding: yichen_contracts::ConversationMediaUploadBindingV1 {
                version: 1,
                scope: conversation_scope.clone(),
                conversation_id: conversation_id.into(),
                publication: yichen_contracts::ConversationMediaPublicationV1::Human {
                    mutation_id: mutation_id.into(),
                },
                media_ref: source.media_ref.clone(),
            },
        };
        let request = local_upload_request(&context, &binding)?;
        let mut bytes = ArchivedConversationMediaSource::new(
            &store,
            &scope.native.owner_person_id,
            &source.attachment_id,
            &binding,
        )
        .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
        service
            .upload_local(context.clone(), request, &mut bytes, now)
            .map_err(|error| {
                (
                    super::transfer_host_runtime::control_error(error),
                    error == CoreError::EffectUncertain,
                )
            })?;
    }
    Ok(())
}

fn human_publication_key(workspace:&str,conversation:&str,mutation:&str)->Result<String,&'static str> {
    super::transfer_host_runtime::operation_digest(&("conversation.native-selected-publication.v1",workspace,conversation,mutation))
        .map_err(super::transfer_host_runtime::control_error)
}
fn hold_human_content_publication(app:&AppHandle,scope:&AuthenticatedInterconnectScope,workspace:&str,conversation:&str,mutation:&str,
    content:&ConversationContentV1,now:u64)->Result<(),&'static str> {
    let key=human_publication_key(workspace,conversation,mutation)?;
    let store=app.state::<ConversationAttachmentStore>();
    for part in &content.parts {
        let yichen_contracts::ConversationContentPartV1::Attachment {attachment,..}=part else {continue};
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        store.hold_media_publication(&scope.native.owner_person_id,&attachment.media_ref,&attachment.metadata,&key,now)
            .map_err(crate::map_conversation_transfer_error)?;
    }Ok(())
}
pub(crate) fn complete_human_content_publication(app:&AppHandle,scope:&AuthenticatedInterconnectScope,workspace:&str,conversation:&str,mutation:&str,
    content:&ConversationContentV1,now:u64)->Result<(),&'static str> {
    let key=human_publication_key(workspace,conversation,mutation)?;
    let store=app.state::<ConversationAttachmentStore>();
    for part in &content.parts {
        let yichen_contracts::ConversationContentPartV1::Attachment {attachment,..}=part else {continue};
        app.state::<DesktopIdentityState>().check_interconnect_scope(scope)?;
        store.complete_media_publication(&scope.native.owner_person_id,&attachment.media_ref,&attachment.metadata,&key,now)
            .map_err(crate::map_conversation_transfer_error)?;
    }Ok(())
}

pub(crate) fn prepare_framework_content_media(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    workspace_id: &str,
    conversation_id: &str,
    response_id: &str,
    content: &ConversationContentV1,
    sources: &[LocalConversationMediaSource],
    now: u64,
) -> Result<(), (&'static str, bool)> {
    let key=ai_content_source_key(workspace_id,conversation_id,&yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:response_id.into()}).map_err(|code|(code,false))?;
    archive_content_sources(app, scope, content, sources,&key, now).map_err(|code| (code, false))?;
    if sources.is_empty() {
        return Ok(());
    }
    let (service, context) = super::pdi::conversation_media::native_framework_service(
        app,
        scope,
        workspace_id,
        conversation_id,
        response_id,
    )
    .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
    let server = super::pdi::current_server_owner(app, scope, false)
        .map_err(|code| (code, false))?
        .ok_or(("workspace.business_unavailable", false))?;
    let conversation_scope = server.binding.scope().clone();
    if !matches!(&conversation_scope,yichen_contracts::PdiRelayScopeV1::Server {workspace_id:source,..} if source==workspace_id)
    {
        return Err(("workspace.source_mismatch", false));
    }
    upload_native_reply_media(app, scope, conversation_id, response_id, sources, now,
        (service, context, conversation_scope))
}

pub(crate) fn prepare_personal_ai_content_media(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    conversation_id: &str,
    response_id: &str,
    event_id: &str,
    content: &ConversationContentV1,
    sources: &[LocalConversationMediaSource],
    now: u64,
) -> Result<(), (&'static str, bool)> {
    let key=ai_content_source_key(&scope.native.personal_workspace_id,conversation_id,&yichen_contracts::ConversationMediaPublicationV1::NativeReply {response_id:response_id.into()}).map_err(|code|(code,false))?;
    archive_content_sources(app, scope, content, sources,&key, now).map_err(|code| (code, false))?;
    if sources.is_empty() { return Ok(()); }
    let (service, context) = super::pdi::conversation_media::native_personal_ai_service(
        app, scope, conversation_id, response_id, event_id,
    ).map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
    let conversation_scope = yichen_contracts::PdiRelayScopeV1::Personal {
        workspace_id: scope.native.personal_workspace_id.clone(),
    };
    upload_native_reply_media(app, scope, conversation_id, response_id, sources, now,
        (service, context, conversation_scope))
}

fn upload_native_reply_media(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    conversation_id: &str,
    response_id: &str,
    sources: &[LocalConversationMediaSource],
    now: u64,
    native: (
        std::sync::Arc<super::transfer_host_runtime::ConversationMediaTransferService>,
        yichen_contracts::AuthenticatedTransferContext,
        yichen_contracts::PdiRelayScopeV1,
    ),
) -> Result<(), (&'static str, bool)> {
    let (service, context, conversation_scope) = native;
    let store = app.state::<ConversationAttachmentStore>();
    for source in sources {
        let binding = ConversationMediaTransferBindingV1::Upload {
            binding: yichen_contracts::ConversationMediaUploadBindingV1 {
                version: 1,
                scope: conversation_scope.clone(),
                conversation_id: conversation_id.into(),
                publication: yichen_contracts::ConversationMediaPublicationV1::NativeReply {
                    response_id: response_id.into(),
                },
                media_ref: source.media_ref.clone(),
            },
        };
        let request = local_upload_request(&context, &binding)?;
        let mut bytes = ArchivedConversationMediaSource::new(
            &store,
            &scope.native.owner_person_id,
            &source.attachment_id,
            &binding,
        )
        .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
        service
            .upload_local(context.clone(), request, &mut bytes, now)
            .map_err(|error| {
                (
                    super::transfer_host_runtime::control_error(error),
                    error == CoreError::EffectUncertain,
                )
            })?;
    }
    Ok(())
}

fn local_upload_request(
    context: &yichen_contracts::AuthenticatedTransferContext,
    binding: &ConversationMediaTransferBindingV1,
) -> Result<yichen_contracts::TransferEnqueueRequest, (&'static str, bool)> {
    let operation_id = super::transfer_host_runtime::operation_digest(&(
        "yichen.conversation.media.upload.v1",
        &context.source_id,
        binding,
    ))
    .map_err(|error| (super::transfer_host_runtime::control_error(error), false))?;
    let ConversationMediaTransferBindingV1::Upload { binding: upload } = binding else {
        return Err(("transfer.invalid_request", false));
    };
    Ok(yichen_contracts::TransferEnqueueRequest {
        operation_id,
        resource: yichen_contracts::TransferResourceRequest::ConversationMediaUpload {
            binding: upload.clone(),
            source: binding
                .object()
                .map_err(|_| ("transfer.invalid_request", false))?,
        },
        chunk_bytes: 65_536,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framework_save_rejects_partial_or_modified_preview_bytes() {
        let pixels = b"original";
        let original = yichen_transfer::ConversationAttachmentPreviewContent {
            mime_type: "image/png".into(),
            total_size_bytes: pixels.len() as u64,
            range_start: 0,
            range_end: (pixels.len() - 1) as u64,
            bytes: pixels.to_vec(),
        };
        let media = ConversationMediaRefV1 {
            version: 1,
            media_id: "1".repeat(32),
            sha256: yichen_transfer::integrity::sha256(pixels),
            byte_length: pixels.len() as u64,
            mime_type: original.mime_type.clone(),
            width: 1,
            height: 1,
            animated: false,
        };
        assert_eq!(verified_framework_original(&media, original.clone()).unwrap().as_slice(), pixels);
        for changed in [
            yichen_transfer::ConversationAttachmentPreviewContent { bytes: b"replaced".to_vec(), ..original.clone() },
            yichen_transfer::ConversationAttachmentPreviewContent { range_start: 1, ..original.clone() },
            yichen_transfer::ConversationAttachmentPreviewContent { range_end: 5, ..original.clone() },
            yichen_transfer::ConversationAttachmentPreviewContent { total_size_bytes: 7, ..original.clone() },
            yichen_transfer::ConversationAttachmentPreviewContent { mime_type: "image/webp".into(), ..original },
        ] {
            assert_eq!(verified_framework_original(&media, changed), Err("transfer.integrity"));
        }
    }

    #[test]
    fn received_cache_retirement_requires_exact_current_native_owner_evidence() {
        let hold=yichen_transfer::ConversationReceivedMediaRunHold {run_id:"run-original".into(),attachment_id:format!("att_{}","a".repeat(32)),sha256:"b".repeat(64)};
        let value=json!({"version":1,"run_id":hold.run_id,"attachment_id":hold.attachment_id,"sha256":hold.sha256,
            "run_status":"completed","responses_settled":true,"releasable":true});
        assert!(received_release_is_authorized(value.clone(),&hold));
        for (key,changed) in [("version",json!(2)),("run_id",json!("another-run")),("attachment_id",json!("att_other")),
            ("sha256",json!("f".repeat(64))),("run_status",json!("unknown")),("responses_settled",json!(false)),
            ("releasable",json!(false)),("untrusted_extra",json!(true))] {
            let mut forged=value.clone();forged[key]=changed;
            assert!(!received_release_is_authorized(forged,&hold),"{key} must not authorize deletion");
        }
        assert!(!received_release_is_authorized(Value::Null,&hold));
    }

    #[test]
    fn ai_source_publication_keys_preserve_original_route_workspace_thread_and_actor_ownership() {
        use yichen_contracts::ConversationMediaPublicationV1::{NativeReply,GuestReply};
        let native=NativeReply {response_id:"response-original".into()};
        let key=ai_content_source_key("workspace-original","thread-original",&native).unwrap();
        assert_eq!(key.len(),64);assert_eq!(key,ai_content_source_key("workspace-original","thread-original",&native).unwrap());
        let mut distinct=std::collections::BTreeSet::from([key]);
        for (workspace,thread,publication) in [
            ("other-workspace","thread-original",native.clone()),("workspace-original","other-thread",native.clone()),
            ("workspace-original","thread-original",NativeReply {response_id:"response-other".into()}),
            ("workspace-original","thread-original",GuestReply {source_workspace_id:"source-original".into(),actor_id:"actor-original".into(),publication_id:"response-original".into()}),
            ("workspace-original","thread-original",GuestReply {source_workspace_id:"source-other".into(),actor_id:"actor-original".into(),publication_id:"response-original".into()}),
            ("workspace-original","thread-original",GuestReply {source_workspace_id:"source-original".into(),actor_id:"actor-other".into(),publication_id:"response-original".into()}),
        ] {assert!(distinct.insert(ai_content_source_key(workspace,thread,&publication).unwrap()));}
    }

    #[test]
    fn human_media_previews_do_not_require_a_local_framework_profile() {
        for scope in [PreviewScope::Personal, PreviewScope::Server] {
            assert!(!scope.needs_local_framework_profile(false));
            assert!(!scope.needs_local_framework_profile(true));
        }
        assert!(!PreviewScope::Framework.needs_local_framework_profile(true));
        assert!(PreviewScope::Framework.needs_local_framework_profile(false));
    }

    #[test]
    fn native_reply_sources_match_exact_content_before_archiving() {
        let content: ConversationContentV1 = serde_json::from_value(json!({"version":1,"parts":[
            {"kind":"text","part_id":"before","text":"Before"},
            {"kind":"attachment","part_id":"image","attachment":{
                "display_name":"fixture.png","metadata":{"meme":{
                    "id":"m_1","category":"fixture","tags":["agree"],"variant":"small"}},
                "media_ref":{"version":1,"media_id":"1".repeat(32),"sha256":"2".repeat(64),
                    "byte_length":1,"mime_type":"image/png","width":1,"height":1,"animated":false}}},
            {"kind":"text","part_id":"after","text":"After"}
        ]})).unwrap();
        let ConversationContentPartV1::Attachment { attachment, .. } = &content.parts[1] else { unreachable!(); };
        let source = LocalConversationMediaSource {
            media_ref: attachment.media_ref.clone(), attachment_id: format!("att_{}", "3".repeat(32)),
            local_path: Some("I:/synthetic/fixture.png".into()), snapshot_ref: None, generated_chart_ref: None,
        };
        let sources = [source.clone()];
        let pairs = content_media_sources(&content, &sources).unwrap();
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0.media_ref, pairs[0].1.media_ref);
        assert!(content_media_sources(&content, &[]).is_err());
        assert!(content_media_sources(&content, &[source.clone(), source.clone()]).is_err());
        let mut wrong = source.clone();
        wrong.media_ref.sha256 = "4".repeat(64);
        assert!(content_media_sources(&content, std::slice::from_ref(&wrong)).is_err());
        assert!(content_media_sources(&content, &[source, wrong]).is_err());
    }

    #[test]
    fn submitted_snapshot_release_rejects_unknown_missing_and_mismatched_original_owner_evidence() {
        let hold = yichen_transfer::ConversationSubmittedMediaRunHold { version: 2, run_id: "run-original".into(),
            tool_execution_id: Some("tool-original".into()), request_id: "a".repeat(64), snapshot_id: "b".repeat(32),
            attachment_id: format!("att_{}", "c".repeat(32)), sha256: "d".repeat(64), kind: None };
        let mut good = serde_json::to_value(&hold).unwrap();
        good["run_status"] = json!("completed"); good["responses_settled"] = json!(true); good["releasable"] = json!(true);
        assert!(submitted_release_is_authorized(good.clone(), &hold));
        for (key, value) in [("run_status",json!("unknown")),("responses_settled",json!(false)),("releasable",json!(false)),
            ("run_id",json!("another-run")),("tool_execution_id",json!("another-tool")),("version",json!(1)),
            ("snapshot_id",json!("e".repeat(32))),("attachment_id",json!(format!("att_{}","f".repeat(32))))] {
            let mut invalid = good.clone(); invalid[key] = value;
            assert!(!submitted_release_is_authorized(invalid, &hold), "{key}");
        }
        for key in good.as_object().unwrap().keys() {
            let mut missing = good.clone(); missing.as_object_mut().unwrap().remove(key);
            assert!(!submitted_release_is_authorized(missing, &hold), "missing {key}");
        }
        good["not_found"] = json!(true);
        assert!(!submitted_release_is_authorized(good, &hold));
    }

    #[test]
    fn generated_chart_publication_and_retention_keep_their_independent_typed_kind() {
        let chart: yichen_transfer::ConversationGeneratedChartRefV1 = serde_json::from_value(json!({
            "version":1,"owner":"yichen.conversation.generated-chart.v1","person_id":"1".repeat(64),
            "request_id":"2".repeat(64),"snapshot_id":"3".repeat(32),"attachment_id":format!("att_{}","4".repeat(32)),"sha256":"5".repeat(64)
        })).unwrap();
        let media:ConversationMediaRefV1=serde_json::from_value(json!({"version":1,"media_id":"4".repeat(32),"sha256":"5".repeat(64),
            "byte_length":1,"mime_type":"image/png","width":1,"height":1,"animated":false})).unwrap();
        let content:ConversationContentV1=serde_json::from_value(json!({"version":1,"parts":[{"kind":"attachment","part_id":"chart",
            "attachment":{"display_name":"sales.png","metadata":{},"media_ref":media}}]})).unwrap();
        let mut source=LocalConversationMediaSource {media_ref:media,attachment_id:chart.attachment_id.clone(),
            local_path:None,snapshot_ref:None,generated_chart_ref:Some(chart.clone())};
        assert!(content_media_sources(&content,std::slice::from_ref(&source)).is_ok());
        source.local_path=Some("I:/not-authorized/source.png".into());
        assert!(content_media_sources(&content,&[source]).is_err());
        let hold=yichen_transfer::ConversationSubmittedMediaRunHold {version:2,run_id:"run-original".into(),tool_execution_id:Some("tool-original".into()),
            request_id:chart.request_id,snapshot_id:chart.snapshot_id,attachment_id:chart.attachment_id,sha256:chart.sha256,
            kind:Some(yichen_transfer::ConversationSubmittedMediaKind::GeneratedChart)};
        let mut evidence=serde_json::to_value(&hold).unwrap();
        evidence["run_status"]=json!("completed");evidence["responses_settled"]=json!(true);evidence["releasable"]=json!(true);
        assert!(submitted_release_is_authorized(evidence.clone(),&hold));
        evidence.as_object_mut().unwrap().remove("kind");
        assert!(!submitted_release_is_authorized(evidence.clone(),&hold));
        evidence["kind"]=Value::Null;
        assert!(!submitted_release_is_authorized(evidence,&hold));
    }

    #[test]
    fn native_snapshot_draft_requires_its_original_parent_not_a_body_selected_parent() {
        let request: yichen_transfer::ConversationMemeSnapshotRequestV2 = serde_json::from_value(json!({
            "version":2,"request_id":"a".repeat(64),"attachment_id":format!("att_{}","b".repeat(32)),
            "display_name":"fixture.png","media_ref":{"version":1,"media_id":"b".repeat(32),"sha256":"c".repeat(64),
                "byte_length":1,"mime_type":"image/png","width":1,"height":1,"animated":false},
            "metadata":{"meme":{"id":"m_original","category":"test","tags":[],"variant":"small"}},
            "variant":"small","producer":null,"draft_request_id":"native-original-parent"
        })).unwrap();
        assert!(meme_snapshot_parent_matches(&request,"native-original-parent"));
        assert!(!meme_snapshot_parent_matches(&request,"unrelated-parent"));
        assert!(!meme_snapshot_parent_matches(&request,""));
    }
}
