use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::AppHandle;
use yichen_contracts::{
    CONVERSATION_CONTENT_PREPARE_ACTION, CONVERSATION_CONTENT_RECEIPT_ACTION,
    CONVERSATION_CONTENT_SEND_ACTION, CommandEnvelope, CommandResponseEnvelope,
    ConversationContentV1, ErrorCategory, ErrorEnvelope, ErrorSeverity, RemoteRequestEffect,
    Retryability, SafeValue, ServerConversationContentMessageReceiptV1,
    ServerConversationContentMessageSendResultV1, ServerConversationContentPrepareResultV1,
    ServerConversationMessageSendResult, ServerConversationMessageTarget,
    ServerConversationThreadKind, WorkspaceEntryKind, WorkspaceRemoteCapabilityInvokeRequest,
    WorkspaceRemoteCapabilityInvokeResult, WorkspaceRemoteResourceRequest,
    WorkspaceRemoteResourceResult,
    ConversationSessionAuthorityV1, ConversationSessionCloseRequestV1,
    ConversationSessionCreateRequestV1, ConversationSessionListRequestV1,
    ConversationSessionMutationReceiptV1, ConversationSessionPageV1, ConversationSessionRenameRequestV1,
    ConversationSessionStateV1, ConversationSessionSummaryV1, ConversationSessionTargetV1,
};

use crate::auth::DesktopIdentityState;
use crate::interconnect_runtime::{
    DesktopInterconnectState, KnownServerCapabilityInvocation,
    invoke_known_server_capability_scoped, invoke_known_server_resource_scoped,
};
use crate::ipc;
use crate::workspace_connections::{KnownWorkspaceConnection, WorkspaceConnectionStore};
use crate::workspace_directory::DesktopWorkspaceState;

pub const WORKSPACE_REMOTE_CAPABILITY_INVOKE_COMMAND: &str = "workspace.remote_capability.invoke";
pub const WORKSPACE_REMOTE_RESOURCE_INVOKE_COMMAND: &str = "workspace.remote_resource.invoke";

pub fn invoke(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceRemoteCapabilityInvokeRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != WORKSPACE_REMOTE_CAPABILITY_INVOKE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "remote.capability_request_invalid")?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let (workspace_scope, page) = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.capture_remote_scope(
            profile.personal_workspace_id(),
            &request.payload.workspace_id,
            !matches!(
                request.payload.action.as_str(),
                "component.instance_close" | "component.session_close"
            ),
        )
    })?;
    let page = match page {
        Some(page)
            if page.kind == WorkspaceEntryKind::Server
                || (page.kind == WorkspaceEntryKind::TrustedDevice
                    && (request.payload.content_id == "framework.beichen"
                        || crate::personal_pixel_room::is_room_action(
                            &request.payload.content_id,
                            &request.payload.action,
                        )
                        || crate::personal_pixel_room::is_projection_action(
                            &request.payload.content_id,
                            &request.payload.action,
                        )
                        || (crate::remote_component_instances::is_component_action(
                            &request.payload.action,
                        ) && page.components.iter().any(|component| {
                            component.component_id == request.payload.content_id
                                && component.availability
                                    == yichen_contracts::WorkspacePageAvailability::Available
                                && component.service_mode
                                    == Some(
                                        yichen_contracts::ComponentServiceMode::WorkspaceService,
                                    )
                        })))) =>
        {
            page
        }
        _ => return Err("remote.capability_workspace_mismatch"),
    };
    if page.workspace_id != request.payload.workspace_id {
        return Err("remote.capability_workspace_mismatch");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let known = if page.kind == WorkspaceEntryKind::TrustedDevice {
        WorkspaceConnectionStore::load(profile)?
            .into_iter()
            .find(|connection| {
                connection.workspace_id == request.payload.workspace_id
                    && connection.kind == WorkspaceEntryKind::TrustedDevice
            })
            .ok_or("workspace.remote_projection_unavailable")?
    } else {
        known_server_connection(profile, &request.payload.workspace_id)?
    };
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    let content_send = request.payload.content_id == "server.conversation"
        && request.payload.action == CONVERSATION_CONTENT_SEND_ACTION;
    let file_send=request.payload.content_id=="server.conversation"&&request.payload.action==yichen_contracts::CONVERSATION_FILE_SEND_ACTION;
    let mut send_dispatched = false;
    let mut confirmed_by_receipt = false;
    let retained_publication=request.payload.clone();
    let outcome = if (content_send||file_send) && known.kind == WorkspaceEntryKind::Server {
        let mut projection_update = None;
        let invocation = invoke_attachment_send(
            request.payload,
            &known
                .member_card
                .as_ref()
                .ok_or("workspace.membership_unavailable")?
                .claims
                .member_id,
            |invocation| {
                let outcome = invoke_known_server_capability_scoped(
                    identity, runtime, &known, invocation, &scope,
                )?;
                if outcome.projection_update.is_some() {
                    projection_update = outcome.projection_update;
                }
                outcome.capability_result
            },
            |invocation, args, thread_id| {
                match args {
                    AttachmentSendArguments::Image(args)=>crate::interconnect_runtime::conversation_media_native::prepare_human_content_media(
                        app,&scope,&invocation.workspace_id,thread_id,&args.mutation_id,&args.content),
                    AttachmentSendArguments::File(args)=>crate::interconnect_runtime::conversation_files_native::prepare_human_files(
                        app,&scope,&invocation.workspace_id,thread_id,&args.mutation_id,&args.files),
                }.map_err(|(code,_)|code)
            },
            || {
                identity.check_interconnect_scope(&scope)?;
                workspaces.check_remote_scope(&workspace_scope)
            },
        );
        send_dispatched = invocation.send_dispatched;
        confirmed_by_receipt = invocation.confirmed_by_receipt;
        if let Ok(result)=&invocation.result {
            complete_attachment_send_retention(app,&scope,&retained_publication,result);
        }
        KnownServerCapabilityInvocation {
            capability_result: invocation.result,
            projection_update,
            idempotency: None,
        }
    } else if known.kind == WorkspaceEntryKind::TrustedDevice {
        crate::interconnect_runtime::invoke_known_personal_framework_scoped(
            identity,
            runtime,
            &known,
            request.payload,
            &scope,
        )?
    } else {
        invoke_known_server_capability_scoped(identity, runtime, &known, request.payload, &scope)?
    };
    let idempotency = outcome.idempotency;
    let result = (|| {
        if let Some(update) = outcome.projection_update {
            identity.check_interconnect_scope(&scope)?;
            workspaces.check_remote_scope(&workspace_scope)?;
            crate::interconnect_runtime::commit_authenticated_connection(
                identity,
                runtime,
                &scope,
                Some(&known),
                update.updated_connection,
                update.selected_locator.as_ref(),
            )?;
            identity.with_current_interconnect_scope(&scope, |_| {
                workspaces.refresh_remote_projection_if_current(
                    &workspace_scope,
                    update.entry,
                    update.page,
                )
            })?;
        } else {
            identity.with_current_interconnect_scope(&scope, |_| {
                workspaces.check_remote_scope(&workspace_scope)
            })?;
        }
        outcome.capability_result
    })();
    match result {
        Ok(result) => {
            complete_attachment_receipt_retention(app,&scope,&retained_publication,&result);
            if known.kind == WorkspaceEntryKind::Server {
                crate::interconnect_debug::record_server_conversation_result(
                    false, &retained_publication, &result, confirmed_by_receipt, &trace.trace_id,
                );
            }
            CommandResponseEnvelope::succeeded(trace, request.command_id, result).and_then(|response|
                match idempotency { Some(result) => response.with_idempotency(result), None => Ok(response) })
        },
        Err(code) if content_send||file_send => {
            let error = content_send_error(code, send_dispatched, &trace.trace_id)?;
            CommandResponseEnvelope::failed(trace, request.command_id, error)
        }
        Err(code) => return Err(code),
    }
    .map_err(|_| "desktop.response_envelope_unavailable")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentSendArguments {
    pub(crate) mutation_id: String,
    target: ServerConversationMessageTarget,
    reply_to_message_id: Option<String>,
    body_text: String,
    pub(crate) content: ConversationContentV1,
}

pub(crate) struct ContentSendInvocation {
    pub(crate) result: Result<WorkspaceRemoteCapabilityInvokeResult, &'static str>,
    pub(crate) send_dispatched: bool,
    pub(crate) confirmed_by_receipt: bool,
}

pub(crate) fn complete_attachment_send_retention(app:&tauri::AppHandle,scope:&crate::auth::AuthenticatedInterconnectScope,
    request:&WorkspaceRemoteCapabilityInvokeRequest,result:&WorkspaceRemoteCapabilityInvokeResult) {
    if request.content_id!="server.conversation" {return;}
    let completed=(||->Result<(),&'static str>{
        if request.action==yichen_contracts::CONVERSATION_FILE_SEND_ACTION {
            let args:yichen_contracts::ServerConversationFileSendArgumentsV1=serde_json::from_value(request.arguments.clone()).map_err(|_|"conversation.file_invalid")?;
            let published:yichen_contracts::ServerConversationFileMessageSendResultV1=content_result_data(result,"result")?;
            validate_attachment_result(&serde_json::to_value(&published).map_err(|_|"conversation.file_invalid")?,
                &AttachmentSendArguments::File(args.clone()),&published.message.author_member_id,Some(&published.thread.thread_id))?;
            return crate::interconnect_runtime::conversation_files_native::complete_human_file_publication(app,scope,&request.workspace_id,
                &published.thread.thread_id,&args.mutation_id,&args.files,ipc::unix_time_ms()?);
        }
        if request.action!=CONVERSATION_CONTENT_SEND_ACTION {return Ok(());}
        let mut request=request.clone();let args=content_send_arguments(&mut request)?;
        let published:ServerConversationContentMessageSendResultV1=content_result_data(result,"result")?;
        let member=&published.message.message.author_member_id;
        validate_content_result(&published,&args,member,Some(&published.thread.thread_id))?;
        crate::interconnect_runtime::conversation_media_native::complete_human_content_publication(app,scope,&request.workspace_id,
            &published.thread.thread_id,&args.mutation_id,&args.content,ipc::unix_time_ms()?)
    })();
    if let Err(code)=completed {crate::interconnect_debug::record("conversation.selected_source_held",Some(code),0,None,None);}
}

pub(crate) fn complete_attachment_receipt_retention(app:&tauri::AppHandle,scope:&crate::auth::AuthenticatedInterconnectScope,
    request:&WorkspaceRemoteCapabilityInvokeRequest,result:&WorkspaceRemoteCapabilityInvokeResult) {
    if request.content_id!="server.conversation" || result.content_id!=request.content_id || result.action!=request.action
        || !matches!(request.action.as_str(),CONVERSATION_CONTENT_RECEIPT_ACTION|yichen_contracts::CONVERSATION_FILE_RECEIPT_ACTION) {return;}
    let completed=(||->Result<(),&'static str>{
        let mutation=request.arguments.get("mutation_id").and_then(Value::as_str).ok_or("conversation.content_result_invalid")?;
        let fingerprint=request.arguments.get("request_fingerprint").and_then(Value::as_str).ok_or("conversation.content_result_invalid")?;
        if request.action==CONVERSATION_CONTENT_RECEIPT_ACTION {
            let receipt:ServerConversationContentMessageReceiptV1=content_result_data(result,"receipt")?;
            if receipt.version!=1 || receipt.mutation_id!=mutation || receipt.request_fingerprint!=fingerprint {return Err("conversation.content_result_invalid");}
            if let Some(published)=receipt.result {
                published.message.validate().map_err(|_|"conversation.content_result_invalid")?;
                if published.version!=1 || published.thread.thread_id!=published.message.message.thread_id {return Err("conversation.content_result_invalid");}
                crate::interconnect_runtime::conversation_media_native::complete_human_content_publication(app,scope,&request.workspace_id,
                    &published.thread.thread_id,mutation,&published.message.content,ipc::unix_time_ms()?)?;
            }
        }else if request.action==yichen_contracts::CONVERSATION_FILE_RECEIPT_ACTION {
            let receipt:yichen_contracts::ServerConversationFileMessageReceiptV1=content_result_data(result,"receipt")?;
            if receipt.version!=1 || receipt.mutation_id!=mutation || receipt.request_fingerprint!=fingerprint {return Err("conversation.file_invalid");}
            if let Some(published)=receipt.result {
                ServerConversationMessageSendResult {thread:published.thread.clone(),message:published.message.clone()}.validate().map_err(|_|"conversation.file_invalid")?;
                crate::interconnect_runtime::conversation_files_native::complete_human_file_publication(app,scope,&request.workspace_id,
                    &published.thread.thread_id,mutation,&published.files,ipc::unix_time_ms()?)?;
            }
        }Ok(())
    })();
    if let Err(code)=completed {crate::interconnect_debug::record("conversation.selected_source_held",Some(code),0,None,None);}
}

pub(crate) fn content_send_error(
    code: &str,
    send_dispatched: bool,
    trace_id: &str,
) -> Result<ErrorEnvelope, &'static str> {
    let mut error = ErrorEnvelope::new(
        code,
        ErrorCategory::DependencyUnavailable,
        format!("error.{code}"),
        Retryability::Manual,
        ErrorSeverity::Error,
        trace_id,
    )
    .map_err(|_| "desktop.response_envelope_unavailable")?;
    error.safe_params.insert(
        "send_dispatched".to_owned(),
        SafeValue::Boolean(send_dispatched),
    );
    Ok(error)
}

fn lower_hex_32(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn is_managed_server_session(request: &WorkspaceRemoteCapabilityInvokeRequest) -> bool {
    request.content_id == "server.conversation" && matches!(request.action.as_str(),
        "conversation.session_list" | "conversation.session_create" | "conversation.session_rename" | "conversation.session_close")
}

pub(crate) fn validate_managed_session_result(
    authority: ConversationSessionAuthorityV1,
    source: &str,
    action: &str,
    arguments: &Value,
    data: &Value,
) -> Result<(), &'static str> {
    const INVALID: &str = "remote.capability_response_invalid";
    let summary_matches = |entry: &ConversationSessionSummaryV1, state| {
        let target_matches = match (authority, &entry.target) {
            (ConversationSessionAuthorityV1::Personal, ConversationSessionTargetV1::Actor { actor_id }) => lower_hex_32(actor_id),
            (ConversationSessionAuthorityV1::Server, ConversationSessionTargetV1::Member { member_id }) => lower_hex_32(member_id),
            _ => false,
        };
        let open = state == ConversationSessionStateV1::Open;
        entry.session.validate().is_ok() && entry.session.authority == authority
            && entry.session.source_workspace_id == source && lower_hex_32(&entry.session.conversation_id)
            && target_matches && entry.revision > 0 && entry.created_at_unix_ms > 0
            && entry.updated_at_unix_ms >= entry.created_at_unix_ms && entry.state == state
            && entry.capabilities.send == open && entry.capabilities.rename == open && entry.capabilities.close == open
            && yichen_contracts::validate_conversation_session_title(&entry.title).is_ok_and(|title| title == entry.title)
    };
    if matches!(action, "pdi.session_list" | "conversation.session_list") {
        let args: ConversationSessionListRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
        let page: ConversationSessionPageV1 = serde_json::from_value(data.clone()).map_err(|_| INVALID)?;
        let mut previous = args.cursor.as_deref();
        for entry in &page.sessions {
            let id = entry.session.conversation_id.as_str();
            if !summary_matches(entry, args.state) || previous.is_some_and(|cursor| cursor >= id) {
                return Err(INVALID);
            }
            previous = Some(id);
        }
        return if page.next_cursor.as_ref().is_none_or(|cursor|
            page.sessions.last().is_some_and(|entry| cursor == &entry.session.conversation_id)) {
            Ok(())
        } else {
            Err(INVALID)
        };
    }

    let receipt: ConversationSessionMutationReceiptV1 = serde_json::from_value(data.clone()).map_err(|_| INVALID)?;
    let entry = &receipt.session;
    let matches = match action {
        "pdi.session_create" | "conversation.session_create" => {
            let args: ConversationSessionCreateRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
            summary_matches(entry, ConversationSessionStateV1::Open) && receipt.mutation_id == args.mutation_id
                && entry.target == args.target && entry.revision == 1 && entry.title == args.title.trim()
        }
        "pdi.session_rename" | "conversation.session_rename" => {
            let args: ConversationSessionRenameRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
            summary_matches(entry, ConversationSessionStateV1::Open) && receipt.mutation_id == args.mutation_id
                && entry.session == args.session && Some(entry.revision) == args.expected_revision.checked_add(1)
                && entry.title == args.title.trim()
        }
        "pdi.session_close" | "conversation.session_close" => {
            let args: ConversationSessionCloseRequestV1 = serde_json::from_value(arguments.clone()).map_err(|_| INVALID)?;
            summary_matches(entry, ConversationSessionStateV1::Closed) && receipt.mutation_id == args.mutation_id
                && entry.session == args.session && Some(entry.revision) == args.expected_revision.checked_add(1)
        }
        _ => false,
    };
    if matches { Ok(()) } else { Err(INVALID) }
}

fn content_send_arguments(
    invocation: &mut WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<ContentSendArguments, &'static str> {
    if invocation.content_id != "server.conversation"
        || invocation.action != CONVERSATION_CONTENT_SEND_ACTION
        || invocation.effect != RemoteRequestEffect::Mutation
    {
        return Err("conversation.content_request_invalid");
    }
    let args: ContentSendArguments = serde_json::from_value(invocation.arguments.clone())
        .map_err(|_| "conversation.content_request_invalid")?;
    args.target
        .validate()
        .map_err(|_| "conversation.content_request_invalid")?;
    args.content
        .validate_message()
        .map_err(|_| "conversation.content_request_invalid")?;
    let target =
        serde_json::to_value(&args.target).map_err(|_| "conversation.content_request_invalid")?;
    if !lower_hex_32(&args.mutation_id)
        || invocation.idempotency_key.as_deref() != Some(args.mutation_id.as_str())
        || invocation.arguments["target"] != target
        || args
            .reply_to_message_id
            .as_deref()
            .is_some_and(|id| !lower_hex_32(id))
        || args.body_text != args.content.legacy_body()
    {
        return Err("conversation.content_request_invalid");
    }
    invocation.arguments["body_text"] = Value::String(args.content.legacy_body());
    Ok(args)
}

fn content_request_fingerprint(
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<String, &'static str> {
    // Match client::capability_request: hash the complete generic invocation,
    // before the Host injects its authenticated session and timestamp.
    let payload =
        serde_json::to_value(invocation).map_err(|_| "conversation.content_request_invalid")?;
    let bytes = serde_json::to_vec(&payload).map_err(|_| "conversation.content_request_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn content_prepare_mutation_id(mutation_id: &str) -> String {
    // Thread preparation and final publication must not share a replay key.
    let digest = Sha256::digest(format!("conversation.content_prepare_v1:{mutation_id}"));
    format!("{:x}", digest)[..32].to_owned()
}

fn content_wire(
    wire: &mut impl FnMut(
        WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str>,
    invocation: WorkspaceRemoteCapabilityInvokeRequest,
) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str> {
    let action = invocation.action.clone();
    let result = wire(invocation)?;
    result
        .validate()
        .map_err(|_| "conversation.content_result_invalid")?;
    if result.content_id != "server.conversation" || result.action != action {
        return Err("conversation.content_result_invalid");
    }
    Ok(result)
}

fn content_result_data<T: DeserializeOwned>(
    result: &WorkspaceRemoteCapabilityInvokeResult,
    field: &str,
) -> Result<T, &'static str> {
    serde_json::from_value(
        result
            .data
            .get(field)
            .cloned()
            .ok_or("conversation.content_result_invalid")?,
    )
    .map_err(|_| "conversation.content_result_invalid")
}

fn validate_content_result(
    result: &ServerConversationContentMessageSendResultV1,
    args: &ContentSendArguments,
    member_id: &str,
    thread_id: Option<&str>,
) -> Result<(), &'static str> {
    let invalid = "conversation.content_result_invalid";
    ServerConversationMessageSendResult {
        thread: result.thread.clone(),
        message: result.message.message.clone(),
    }
    .validate()
    .map_err(|_| invalid)?;
    result.message.validate().map_err(|_| invalid)?;
    let target_matches = match &args.target {
        ServerConversationMessageTarget::PublicRoom => {
            result.thread.kind == ServerConversationThreadKind::PublicRoom
        }
        ServerConversationMessageTarget::DirectMember { member_id } => {
            result.thread.kind == ServerConversationThreadKind::Direct
                && result.thread.peer_member_id.as_deref() == Some(member_id.as_str())
        }
        ServerConversationMessageTarget::DirectThread { thread_id } => {
            result.thread.kind == ServerConversationThreadKind::Direct
                && result.thread.thread_id == *thread_id
        }
        ServerConversationMessageTarget::Group { thread_id } => {
            result.thread.kind == ServerConversationThreadKind::Group
                && result.thread.thread_id == *thread_id
        }
    };
    if result.version != 1
        || !target_matches
        || result.message.content != args.content
        || result.message.message.author_member_id != member_id
        || result.message.message.reply_to_message_id != args.reply_to_message_id
        || result.message.message.body_text != args.content.legacy_body()
        || thread_id.is_some_and(|id| id != result.thread.thread_id)
    {
        return Err(invalid);
    }
    Ok(())
}

pub(crate) enum AttachmentSendArguments {
    Image(ContentSendArguments),
    File(yichen_contracts::ServerConversationFileSendArgumentsV1),
}
impl AttachmentSendArguments {
    fn mutation_id(&self)->&str{match self{Self::Image(args)=>&args.mutation_id,Self::File(args)=>&args.mutation_id}}
    fn target(&self)->&ServerConversationMessageTarget{match self{Self::Image(args)=>&args.target,Self::File(args)=>&args.target}}
    fn is_file(&self)->bool{matches!(self,Self::File(_))}
}

fn validate_attachment_result(value:&Value,args:&AttachmentSendArguments,member:&str,thread:Option<&str>)->Result<(),&'static str>{
    match args {
        AttachmentSendArguments::Image(args)=>{
            let result=serde_json::from_value(value.clone()).map_err(|_|"conversation.content_result_invalid")?;
            validate_content_result(&result,args,member,thread)
        }
        AttachmentSendArguments::File(args)=>{
            let result:yichen_contracts::ServerConversationFileMessageSendResultV1=serde_json::from_value(value.clone()).map_err(|_|"conversation.file_invalid")?;
            ServerConversationMessageSendResult {thread:result.thread.clone(),message:result.message.clone()}.validate().map_err(|_|"conversation.file_invalid")?;
            let target_matches=match &args.target {
                ServerConversationMessageTarget::PublicRoom=>result.thread.kind==ServerConversationThreadKind::PublicRoom,
                ServerConversationMessageTarget::DirectMember {member_id}=>result.thread.kind==ServerConversationThreadKind::Direct&&result.thread.peer_member_id.as_deref()==Some(member_id),
                ServerConversationMessageTarget::DirectThread {thread_id}=>result.thread.kind==ServerConversationThreadKind::Direct&&result.thread.thread_id==*thread_id,
                ServerConversationMessageTarget::Group {thread_id}=>result.thread.kind==ServerConversationThreadKind::Group&&result.thread.thread_id==*thread_id,
            };
            if result.version!=1||!target_matches||result.files!=args.files||result.message.author_member_id!=member
                ||result.message.reply_to_message_id!=args.reply_to_message_id
                ||result.message.body_text!=yichen_contracts::conversation_file_legacy_body(&args.text,&args.files).map_err(|_|"conversation.file_invalid")?
                ||thread.is_some_and(|id|id!=result.thread.thread_id){return Err("conversation.file_invalid");}
            Ok(())
        }
    }
}

pub(crate) fn is_explicit_direct_thread(request: &WorkspaceRemoteCapabilityInvokeRequest) -> bool {
    request.content_id == "server.conversation"
        && request.arguments.pointer("/target/kind").and_then(Value::as_str) == Some("direct_thread")
}

pub(crate) fn validate_explicit_direct_thread_result(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    response: &WorkspaceRemoteCapabilityInvokeResult,
    member: &str,
) -> Result<(), &'static str> {
    const INVALID: &str = "remote.capability_response_invalid";
    if !is_explicit_direct_thread(request) { return Ok(()); }
    if response.content_id != request.content_id || response.action != request.action { return Err(INVALID); }
    let target: ServerConversationMessageTarget = serde_json::from_value(request.arguments.get("target").cloned().ok_or(INVALID)?)
        .map_err(|_| INVALID)?;
    let ServerConversationMessageTarget::DirectThread { thread_id } = target else { return Err(INVALID); };
    if !lower_hex_32(&thread_id) { return Err(INVALID); }
    match request.action.as_str() {
        "conversation.message_send" => {
            let result: ServerConversationMessageSendResult = content_result_data(response, "result")?;
            let body = request.arguments.get("body_text").and_then(Value::as_str).ok_or(INVALID)?;
            let reply = request.arguments.get("reply_to_message_id").and_then(Value::as_str);
            if result.validate().is_err() || result.thread.kind != ServerConversationThreadKind::Direct
                || result.thread.thread_id != thread_id || result.message.author_member_id != member
                || result.message.body_text != body || result.message.reply_to_message_id.as_deref() != reply {
                return Err(INVALID);
            }
        }
        CONVERSATION_CONTENT_SEND_ACTION => {
            let args = serde_json::from_value(request.arguments.clone()).map_err(|_| INVALID)?;
            validate_attachment_result(response.data.get("result").ok_or(INVALID)?, &AttachmentSendArguments::Image(args), member, Some(&thread_id))?;
        }
        yichen_contracts::CONVERSATION_FILE_SEND_ACTION => {
            let args = serde_json::from_value(request.arguments.clone()).map_err(|_| INVALID)?;
            validate_attachment_result(response.data.get("result").ok_or(INVALID)?, &AttachmentSendArguments::File(args), member, Some(&thread_id))?;
        }
        CONVERSATION_CONTENT_PREPARE_ACTION => {
            let result: ServerConversationContentPrepareResultV1 = content_result_data(response, "result")?;
            if result.version != 1 || result.thread_id != thread_id { return Err(INVALID); }
        }
        yichen_contracts::CONVERSATION_FILE_PREPARE_ACTION => {
            let result: yichen_contracts::ConversationFilePrepareResultV1 = content_result_data(response, "result")?;
            if result.version != 1 || result.conversation_id != thread_id { return Err(INVALID); }
        }
        _ => return Err(INVALID),
    }
    Ok(())
}

pub(crate) fn invoke_attachment_send(
    mut invocation: WorkspaceRemoteCapabilityInvokeRequest,
    member_id: &str,
    mut wire: impl FnMut(
        WorkspaceRemoteCapabilityInvokeRequest,
    ) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str>,
    mut prepare_media: impl FnMut(
        &WorkspaceRemoteCapabilityInvokeRequest,
        &AttachmentSendArguments,
        &str,
    ) -> Result<(), &'static str>,
    mut check_scope: impl FnMut() -> Result<(), &'static str>,
) -> ContentSendInvocation {
    let mut send_dispatched = false;
    let mut confirmed_by_receipt = false;
    let result = (|| {
        let args=if invocation.action==yichen_contracts::CONVERSATION_FILE_SEND_ACTION {
            let args:yichen_contracts::ServerConversationFileSendArgumentsV1=serde_json::from_value(invocation.arguments.clone()).map_err(|_|"conversation.file_invalid")?;
            if invocation.content_id!="server.conversation"||invocation.effect!=RemoteRequestEffect::Mutation
                ||!lower_hex_32(&args.mutation_id)||invocation.idempotency_key.as_deref()!=Some(args.mutation_id.as_str())
                ||args.reply_to_message_id.as_deref().is_some_and(|id|!lower_hex_32(id)){
                return Err("conversation.file_invalid");
            }
            args.target.validate().map_err(|_|"conversation.file_invalid")?;
            yichen_contracts::conversation_file_legacy_body(&args.text,&args.files).map_err(|_|"conversation.file_invalid")?;
            AttachmentSendArguments::File(args)
        }else{AttachmentSendArguments::Image(content_send_arguments(&mut invocation)?)};
        let mutation=args.mutation_id();
        let fingerprint = content_request_fingerprint(&invocation)?;
        let mut lookup = invocation.clone();
        lookup.action = if args.is_file(){yichen_contracts::CONVERSATION_FILE_RECEIPT_ACTION}else{CONVERSATION_CONTENT_RECEIPT_ACTION}.to_owned();
        lookup.effect = RemoteRequestEffect::ReadOnly;
        lookup.idempotency_key = None;
        lookup.arguments =
            json!({"mutation_id": mutation, "request_fingerprint": fingerprint});
        let receipt_response=content_wire(&mut wire,lookup)?;
        let (version,receipt_mutation,receipt_fingerprint,receipt_result)=if args.is_file(){
            let receipt:yichen_contracts::ServerConversationFileMessageReceiptV1=content_result_data(&receipt_response,"receipt")?;
            (receipt.version,receipt.mutation_id,receipt.request_fingerprint,receipt.result.map(serde_json::to_value).transpose().map_err(|_|"conversation.file_invalid")?)
        }else{
            let receipt:ServerConversationContentMessageReceiptV1=content_result_data(&receipt_response,"receipt")?;
            (receipt.version,receipt.mutation_id,receipt.request_fingerprint,receipt.result.map(serde_json::to_value).transpose().map_err(|_|"conversation.content_result_invalid")?)
        };
        if version != 1
            || receipt_mutation != mutation
            || receipt_fingerprint != fingerprint
        {
            return Err("conversation.content_result_invalid");
        }
        if let Some(result) = receipt_result {
            send_dispatched = true;
            validate_attachment_result(&result, &args, member_id, None)?;
            confirmed_by_receipt = true;
            return Ok(WorkspaceRemoteCapabilityInvokeResult {
                content_id: invocation.content_id,
                action: invocation.action,
                data: json!({"result": result}),
            });
        }
        check_scope()?;
        let prepare_id = if args.is_file(){format!("{:x}",Sha256::digest(format!("conversation.file_prepare_v1:{mutation}")))[..32].to_owned()}
            else{content_prepare_mutation_id(mutation)};
        let mut prepare = invocation.clone();
        prepare.action = if args.is_file(){yichen_contracts::CONVERSATION_FILE_PREPARE_ACTION}else{CONVERSATION_CONTENT_PREPARE_ACTION}.to_owned();
        prepare.idempotency_key = Some(prepare_id.clone());
        prepare.arguments = json!({"mutation_id": prepare_id, "target": args.target()});
        // The files-v1 prepare authority rejects Direct AI targets before any upload.
        let prepared_response=content_wire(&mut wire,prepare)?;
        let (prepared_version,thread_id)=if args.is_file(){
            let result:yichen_contracts::ConversationFilePrepareResultV1=content_result_data(&prepared_response,"result")?;
            (result.version,result.conversation_id)
        }else{
            let result:ServerConversationContentPrepareResultV1=content_result_data(&prepared_response,"result")?;
            (result.version,result.thread_id)
        };
        if prepared_version != 1
            || !lower_hex_32(&thread_id)
            || matches!(args.target(), ServerConversationMessageTarget::Group { thread_id:group } if *group != thread_id)
            || matches!(args.target(), ServerConversationMessageTarget::DirectThread { thread_id:direct } if *direct != thread_id)
        {
            return Err("conversation.content_result_invalid");
        }
        prepare_media(&invocation, &args, &thread_id)?;
        check_scope()?;
        send_dispatched = true;
        let result = content_wire(&mut wire, invocation)?;
        let published: Value =
            content_result_data(&result, "result")?;
        validate_attachment_result(&published, &args, member_id, Some(&thread_id))?;
        Ok(result)
    })();
    ContentSendInvocation {
        result,
        send_dispatched,
        confirmed_by_receipt,
    }
}

fn invoke_content_send(invocation:WorkspaceRemoteCapabilityInvokeRequest,member_id:&str,
    wire:impl FnMut(WorkspaceRemoteCapabilityInvokeRequest)->Result<WorkspaceRemoteCapabilityInvokeResult,&'static str>,
    mut prepare:impl FnMut(&WorkspaceRemoteCapabilityInvokeRequest,&ContentSendArguments,&str)->Result<(),&'static str>,
    check:impl FnMut()->Result<(),&'static str>)->ContentSendInvocation{
    invoke_attachment_send(invocation,member_id,wire,|invocation,args,thread|match args{
        AttachmentSendArguments::Image(args)=>prepare(invocation,args,thread),
        AttachmentSendArguments::File(_)=>Err("conversation.file_invalid"),
    },check)
}

pub fn invoke_resource(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspaceRemoteResourceRequest>,
) -> Result<CommandResponseEnvelope<WorkspaceRemoteResourceResult>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != WORKSPACE_REMOTE_RESOURCE_INVOKE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    request
        .payload
        .validate()
        .map_err(|_| "remote.resource_request_invalid")?;
    let scope = identity
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let profile = &scope.profile;
    let (workspace_scope, page) = identity.with_current_interconnect_scope(&scope, |profile| {
        workspaces.capture_remote_scope(
            profile.personal_workspace_id(),
            &request.payload.workspace_id,
            true,
        )
    })?;
    let page = match page {
        Some(page) if page.kind == WorkspaceEntryKind::Server => page,
        _ => return Err("remote.resource_binding_invalid"),
    };
    if page.workspace_id != request.payload.workspace_id {
        return Err("remote.resource_binding_invalid");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let known = known_server_connection(profile, &request.payload.workspace_id)?;
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    let mut resource = request.payload;
    crate::interconnect_runtime::appearance_transport::prepare_cached_read(profile, &mut resource)?;
    let outcome =
        invoke_known_server_resource_scoped(identity, runtime, &known, resource.clone(), &scope)?;
    if let Some(update) = outcome.projection_update {
        identity.check_interconnect_scope(&scope)?;
        workspaces.check_remote_scope(&workspace_scope)?;
        crate::interconnect_runtime::commit_authenticated_connection(
            identity,
            runtime,
            &scope,
            Some(&known),
            update.updated_connection,
            update.selected_locator.as_ref(),
        )?;
        identity.with_current_interconnect_scope(&scope, |_| {
            workspaces.refresh_remote_projection_if_current(
                &workspace_scope,
                update.entry,
                update.page,
            )
        })?;
    } else {
        identity.with_current_interconnect_scope(&scope, |_| {
            workspaces.check_remote_scope(&workspace_scope)
        })?;
    }
    match outcome.resource_result {
        Ok(mut result) => {
            identity.check_interconnect_scope(&scope)?;
            crate::interconnect_runtime::appearance_transport::finish_cached_read(
                profile,
                &resource,
                &mut result,
            )?;
            identity.check_interconnect_scope(&scope)?;
            CommandResponseEnvelope::succeeded(trace, request.command_id, result)
                .map_err(|_| "desktop.response_envelope_unavailable")
        }
        Err(mut error) => {
            error.trace_id = trace.trace_id.clone();
            CommandResponseEnvelope::failed(trace, request.command_id, error)
                .map_err(|_| "desktop.response_envelope_unavailable")
        }
    }
}

pub(super) fn known_server_connection(
    profile: &yichen_identity::IdentityLocalProfile,
    workspace_id: &str,
) -> Result<KnownWorkspaceConnection, &'static str> {
    WorkspaceConnectionStore::load(profile)?
        .into_iter()
        .find(|connection| {
            connection.workspace_id == workspace_id
                && connection.kind == WorkspaceEntryKind::Server
                && connection.member_card.is_some()
        })
        .ok_or("workspace.remote_projection_unavailable")
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn send() -> WorkspaceRemoteCapabilityInvokeRequest {
        let content: ConversationContentV1 = serde_json::from_value(json!({"version":1,"parts":[
            {"kind":"text","part_id":"before","text":"before"},
            {"kind":"attachment","part_id":"image","attachment":{
                "media_ref":{"version":1,"media_id":"a".repeat(32),"sha256":"b".repeat(64),
                    "byte_length":123,"mime_type":"image/gif","width":120,"height":100,"animated":true},
                "display_name":"happy.gif","metadata":{"meme":{"id":"m_1","category":"happy",
                    "tags":["gentle"],"variant":"small"}}}},
            {"kind":"text","part_id":"after","text":"after"}
        ]})).unwrap();
        WorkspaceRemoteCapabilityInvokeRequest {
            workspace_id: "1".repeat(32),
            content_id: "server.conversation".into(),
            action: CONVERSATION_CONTENT_SEND_ACTION.into(),
            effect: RemoteRequestEffect::Mutation,
            idempotency_key: Some("2".repeat(32)),
            arguments: json!({"mutation_id":"2".repeat(32),"target":{"kind":"public_room"},
                "reply_to_message_id":null,"body_text":content.legacy_body(),"content":content}),
        }
    }

    fn published(
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    ) -> ServerConversationContentMessageSendResultV1 {
        serde_json::from_value(json!({"version":1,
            "thread":{"thread_id":"3".repeat(32),"kind":"public_room","display_name":"Public",
                "peer_member_id":null,"peer_role_id":null,"peer_role_label":null,
                "latest_thread_sequence":1,"latest_workspace_event_sequence":1,
                "last_read_thread_sequence":0,"unread_count":1,"last_message_preview":"image","updated_at_unix_ms":1},
            "message":{"message":{"message_id":"4".repeat(32),"thread_id":"3".repeat(32),
                "author_member_id":"5".repeat(32),"author_display_name":"Human","author_role_id":"member",
                "author_role_label":"Member","author_role_kind":"member","reply_to_message_id":null,
                "body_text":invocation.arguments["body_text"],"thread_sequence":1,"workspace_event_sequence":1,
                "created_at_unix_ms":1},"content":invocation.arguments["content"]}})).unwrap()
    }

    fn response(action: &str, data: Value) -> WorkspaceRemoteCapabilityInvokeResult {
        WorkspaceRemoteCapabilityInvokeResult {
            content_id: "server.conversation".into(),
            action: action.into(),
            data,
        }
    }

    fn receipt(
        invocation: &WorkspaceRemoteCapabilityInvokeRequest,
        result: Option<ServerConversationContentMessageSendResultV1>,
    ) -> WorkspaceRemoteCapabilityInvokeResult {
        response(
            CONVERSATION_CONTENT_RECEIPT_ACTION,
            json!({"receipt":{
            "version":1,"mutation_id":invocation.arguments["mutation_id"],
            "request_fingerprint":content_request_fingerprint(invocation).unwrap(),
            "result":result,"expires_at_unix_ms":null}}),
        )
    }

    #[test]
    fn managed_session_receipt_rejects_wrong_source_target_revision_and_capabilities() {
        let source = "1".repeat(32);
        let target = json!({"kind":"member","member_id":"2".repeat(32)});
        let args = json!({"mutation_id":"3".repeat(32),"target":target,"title":" First "});
        let receipt = json!({"mutation_id":args["mutation_id"],"session":{
            "session":{"authority":"server","source_workspace_id":source,"conversation_id":"4".repeat(32)},
            "target":target,"title":"First","state":"open","revision":1,"created_at_unix_ms":10,
            "updated_at_unix_ms":10,"capabilities":{"send":true,"rename":true,"close":true}
        }});
        let check = |receipt: &Value| validate_managed_session_result(ConversationSessionAuthorityV1::Server,
            &source, "conversation.session_create", &args, receipt);
        assert!(check(&receipt).is_ok());
        for (path, replacement) in [
            ("/session/session/source_workspace_id", json!("5".repeat(32))),
            ("/session/session/conversation_id", json!("native-short-id")),
            ("/session/target/member_id", json!("5".repeat(32))),
            ("/session/revision", json!(2)),
            ("/session/capabilities/send", json!(false)),
            ("/mutation_id", json!("5".repeat(32))),
        ] {
            let mut forged = receipt.clone();
            *forged.pointer_mut(path).unwrap() = replacement;
            assert!(check(&forged).is_err(), "{path}");
        }
    }

    #[test]
    fn managed_session_direct_thread_response_rejects_another_valid_thread() {
        let mut invocation = send();
        invocation.arguments["target"] = json!({"kind":"direct_thread", "thread_id":"3".repeat(32)});
        let mut result = published(&invocation);
        result.thread.kind = ServerConversationThreadKind::Direct;
        result.thread.peer_member_id = Some("7".repeat(32));
        result.thread.peer_role_id = Some("member".into());
        result.thread.peer_role_label = Some("Member".into());
        let member = "5".repeat(32);
        assert!(validate_explicit_direct_thread_result(&invocation,
            &response(&invocation.action, json!({"result":result})), &member).is_ok());
        result.thread.thread_id = "6".repeat(32);
        result.message.message.thread_id = result.thread.thread_id.clone();
        assert!(validate_explicit_direct_thread_result(&invocation,
            &response(&invocation.action, json!({"result":result})), &member).is_err());
        invocation.action = CONVERSATION_CONTENT_PREPARE_ACTION.into();
        assert!(validate_explicit_direct_thread_result(&invocation,
            &response(&invocation.action, json!({"result":{"version":1,"thread_id":"6".repeat(32)}})), &member).is_err());
    }

    #[test]
    fn direct_thread_content_result_must_match_selected_thread() {
        let mut invocation = send();
        invocation.arguments["target"] = json!({"kind":"direct_thread", "thread_id":"3".repeat(32)});
        let args = content_send_arguments(&mut invocation.clone()).unwrap();
        let mut result = published(&invocation);
        result.thread.kind = ServerConversationThreadKind::Direct;
        result.thread.peer_member_id = Some("7".repeat(32));
        result.thread.peer_role_id = Some("member".into());
        result.thread.peer_role_label = Some("Member".into());
        assert!(validate_content_result(&result, &args, &"5".repeat(32), None).is_ok());
        result.thread.thread_id = "6".repeat(32);
        assert!(validate_content_result(&result, &args, &"5".repeat(32), None).is_err());
    }

    #[test]
    fn server_content_send_native_arguments_bind_intent_and_legacy_projection() {
        let valid = send();
        assert!(content_send_arguments(&mut valid.clone()).is_ok());
        for key in [
            "authority",
            "path",
            "data_base64",
            "request_fingerprint",
            "session",
        ] {
            let mut forged = valid.clone();
            forged.arguments[key] = json!("forged");
            assert!(content_send_arguments(&mut forged).is_err(), "{key}");
        }
        let mut forged = valid.clone();
        forged.arguments["body_text"] = json!("different shadow body");
        assert!(content_send_arguments(&mut forged).is_err());
        forged = valid.clone();
        forged.arguments["target"]["path"] = json!("C:/private.png");
        assert!(content_send_arguments(&mut forged).is_err());
        forged = valid.clone();
        forged.idempotency_key = Some("6".repeat(32));
        assert!(content_send_arguments(&mut forged).is_err());
        forged = valid.clone();
        forged.effect = RemoteRequestEffect::ReadOnly;
        assert!(content_send_arguments(&mut forged).is_err());
        forged = valid.clone();
        let oversized = ConversationContentV1::from_legacy_text("human", &"x".repeat(4_001));
        forged.arguments["body_text"] = json!(oversized.legacy_body());
        forged.arguments["content"] = json!(oversized);
        assert!(content_send_arguments(&mut forged).is_err());
    }

    #[test]
    fn server_content_send_fingerprint_matches_original_generic_wire_and_prepare_key_is_separate() {
        let invocation = send();
        let session = yichen_contracts::RemoteAuthenticatedSession {
            schema_version: yichen_contracts::REMOTE_AUTH_SESSION_SCHEMA_VERSION,
            session_id: "session".into(),
            kind: yichen_contracts::RemoteAuthenticatedSessionKind::ServerMember,
            server_id: Some("server".into()),
            workspace_id: invocation.workspace_id.clone(),
            person_id: "person".into(),
            device_id: "device".into(),
            member_id: Some("5".repeat(32)),
            granted_capabilities: vec!["conversation.write".into()],
            policy_generation: 1,
            created_at_unix_ms: 1,
            idle_expires_at_unix_ms: 100,
            expires_at_unix_ms: 100,
        };
        let wire = yichen_interconnect::client::capability_request(
            &invocation,
            &session,
            "conversation.write",
            2,
        )
        .unwrap();
        let fingerprint = content_request_fingerprint(&invocation).unwrap();
        assert_eq!(wire.idempotency.unwrap().request_fingerprint, fingerprint);
        let mut changed = invocation.clone();
        changed.arguments["content"]["parts"][1]["attachment"]["metadata"]["meme"]["tags"] =
            json!(["new"]);
        assert_eq!(
            changed.arguments["body_text"],
            invocation.arguments["body_text"]
        );
        assert_ne!(content_request_fingerprint(&changed).unwrap(), fingerprint);
        changed = invocation.clone();
        changed.workspace_id = "6".repeat(32);
        assert_ne!(content_request_fingerprint(&changed).unwrap(), fingerprint);
        changed = invocation.clone();
        changed.action = "conversation.message_send".into();
        assert_ne!(content_request_fingerprint(&changed).unwrap(), fingerprint);
        let prepare_id = content_prepare_mutation_id(&"2".repeat(32));
        assert!(lower_hex_32(&prepare_id));
        assert_ne!(prepare_id, "2".repeat(32));
        assert_eq!(prepare_id, content_prepare_mutation_id(&"2".repeat(32)));
    }

    #[test]
    fn server_content_send_published_receipt_skips_prepare_upload_and_new_send() {
        let original = send();
        let saved = published(&original);
        let mut calls = 0;
        let outcome = invoke_content_send(
            original.clone(),
            &"5".repeat(32),
            |request| {
                calls += 1;
                assert_eq!(request.action, CONVERSATION_CONTENT_RECEIPT_ACTION);
                assert_eq!(request.effect, RemoteRequestEffect::ReadOnly);
                assert_eq!(request.idempotency_key, None);
                assert_eq!(
                    request.arguments["request_fingerprint"],
                    content_request_fingerprint(&original).unwrap()
                );
                Ok(receipt(&original, Some(saved.clone())))
            },
            |_, _, _| panic!("published receipt must not upload"),
            || panic!("published receipt must not prepare"),
        );
        assert_eq!(calls, 1);
        assert!(outcome.send_dispatched);
        assert!(outcome.confirmed_by_receipt);
        let result = outcome.result.unwrap();
        assert_eq!(result.action, CONVERSATION_CONTENT_SEND_ACTION);
        assert_eq!(
            content_result_data::<ServerConversationContentMessageSendResultV1>(&result, "result")
                .unwrap(),
            saved
        );
    }

    #[test]
    fn server_content_send_uploads_real_thread_before_one_original_dispatch() {
        let original = send();
        let order = RefCell::new(Vec::new());
        let outcome = invoke_content_send(
            original.clone(),
            &"5".repeat(32),
            |request| {
                order.borrow_mut().push(request.action.clone());
                match request.action.as_str() {
                    CONVERSATION_CONTENT_RECEIPT_ACTION => Ok(receipt(&original, None)),
                    CONVERSATION_CONTENT_PREPARE_ACTION => {
                        let prepare_id = content_prepare_mutation_id(&"2".repeat(32));
                        assert_eq!(
                            request.idempotency_key.as_deref(),
                            Some(prepare_id.as_str())
                        );
                        assert_eq!(
                            request.arguments,
                            json!({"mutation_id":prepare_id,"target":original.arguments["target"]})
                        );
                        Ok(response(
                            CONVERSATION_CONTENT_PREPARE_ACTION,
                            json!({"result":{"version":1,"thread_id":"3".repeat(32)}}),
                        ))
                    }
                    CONVERSATION_CONTENT_SEND_ACTION => {
                        assert_eq!(request, original);
                        Ok(response(
                            CONVERSATION_CONTENT_SEND_ACTION,
                            json!({"result":published(&original)}),
                        ))
                    }
                    _ => panic!("unexpected action"),
                }
            },
            |request, args, thread| {
                order.borrow_mut().push("media".into());
                assert_eq!(request, &original);
                assert_eq!(args.mutation_id, "2".repeat(32));
                assert_eq!(thread, "3".repeat(32));
                assert_eq!(json!(args.content), original.arguments["content"]);
                Ok(())
            },
            || {
                order.borrow_mut().push("scope".into());
                Ok(())
            },
        );
        assert!(outcome.result.is_ok());
        assert!(outcome.send_dispatched);
        assert!(!outcome.confirmed_by_receipt);
        assert_eq!(
            *order.borrow(),
            vec![
                CONVERSATION_CONTENT_RECEIPT_ACTION,
                "scope",
                CONVERSATION_CONTENT_PREPARE_ACTION,
                "media",
                "scope",
                CONVERSATION_CONTENT_SEND_ACTION
            ]
        );
    }

    #[test]
    fn server_content_send_prepare_and_transfer_failures_keep_original_send_undispatched() {
        for failure in ["prepare", "thread", "media", "scope"] {
            let original = send();
            let calls = RefCell::new(Vec::new());
            let outcome = invoke_content_send(
                original.clone(),
                &"5".repeat(32),
                |request| {
                    calls.borrow_mut().push(request.action.clone());
                    match request.action.as_str() {
                        CONVERSATION_CONTENT_RECEIPT_ACTION => Ok(receipt(&original, None)),
                        CONVERSATION_CONTENT_PREPARE_ACTION if failure == "prepare" => {
                            Err("remote.unavailable")
                        }
                        CONVERSATION_CONTENT_PREPARE_ACTION => Ok(response(
                            CONVERSATION_CONTENT_PREPARE_ACTION,
                            json!({"result":{"version":1,"thread_id":"3".repeat(if failure == "thread" {64} else {32})}}),
                        )),
                        _ => panic!("preparation failure must not dispatch final message"),
                    }
                },
                |_, _, _| {
                    assert_eq!(failure, "media");
                    Err("transfer.source_unavailable")
                },
                || {
                    if failure == "scope" {
                        Err("identity.context_changed")
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(outcome.result.is_err());
            assert!(!outcome.send_dispatched);
            assert!(
                !calls
                    .borrow()
                    .iter()
                    .any(|action| action == CONVERSATION_CONTENT_SEND_ACTION)
            );
            let error =
                content_send_error(outcome.result.unwrap_err(), false, &"a".repeat(32)).unwrap();
            error.validate().unwrap();
            assert_eq!(
                error.safe_params.get("send_dispatched"),
                Some(&SafeValue::Boolean(false))
            );
            assert_eq!(error.retryability, Retryability::Manual);
        }
    }

    #[test]
    fn server_content_send_unknown_stops_without_retry_or_new_intent() {
        let original = send();
        let calls = RefCell::new(Vec::new());
        let outcome = invoke_content_send(
            original.clone(),
            &"5".repeat(32),
            |request| {
                calls.borrow_mut().push(request.action.clone());
                match request.action.as_str() {
                    CONVERSATION_CONTENT_RECEIPT_ACTION => Ok(receipt(&original, None)),
                    CONVERSATION_CONTENT_PREPARE_ACTION => Ok(response(
                        CONVERSATION_CONTENT_PREPARE_ACTION,
                        json!({"result":{"version":1,"thread_id":"3".repeat(32)}}),
                    )),
                    CONVERSATION_CONTENT_SEND_ACTION => {
                        assert_eq!(request, original);
                        Err("remote.response_unavailable")
                    }
                    _ => panic!("unexpected action"),
                }
            },
            |_, _, _| Ok(()),
            || Ok(()),
        );
        assert_eq!(outcome.result, Err("remote.response_unavailable"));
        assert!(outcome.send_dispatched);
        assert_eq!(
            *calls.borrow(),
            vec![
                CONVERSATION_CONTENT_RECEIPT_ACTION,
                CONVERSATION_CONTENT_PREPARE_ACTION,
                CONVERSATION_CONTENT_SEND_ACTION
            ]
        );
        let error =
            content_send_error("remote.response_unavailable", true, &"a".repeat(32)).unwrap();
        assert_eq!(
            error.safe_params.get("send_dispatched"),
            Some(&SafeValue::Boolean(true))
        );
        assert_eq!(error.retryability, Retryability::Manual);
    }

    #[test]
    fn server_content_send_receipt_requires_exact_fingerprint_author_target_and_full_content() {
        let original = send();
        for mismatch in [
            "fingerprint",
            "mutation",
            "author",
            "target",
            "metadata",
            "reply",
            "version",
        ] {
            let mut proof = receipt(&original, Some(published(&original)));
            match mismatch {
                "fingerprint" => {
                    proof.data["receipt"]["request_fingerprint"] = json!("f".repeat(64))
                }
                "mutation" => proof.data["receipt"]["mutation_id"] = json!("6".repeat(32)),
                "author" => {
                    proof.data["receipt"]["result"]["message"]["message"]["author_member_id"] =
                        json!("6".repeat(32))
                }
                "target" => proof.data["receipt"]["result"]["thread"]["kind"] = json!("group"),
                "metadata" => {
                    proof.data["receipt"]["result"]["message"]["content"]["parts"][1]["attachment"]
                        ["metadata"]["meme"]["tags"] = json!(["changed"])
                }
                "reply" => {
                    proof.data["receipt"]["result"]["message"]["message"]["reply_to_message_id"] =
                        json!("6".repeat(32))
                }
                "version" => proof.data["receipt"]["version"] = json!(2),
                _ => unreachable!(),
            }
            let mut calls = 0;
            let outcome = invoke_content_send(
                original.clone(),
                &"5".repeat(32),
                |request| {
                    calls += 1;
                    assert_eq!(request.action, CONVERSATION_CONTENT_RECEIPT_ACTION);
                    Ok(proof.clone())
                },
                |_, _, _| panic!("mismatched receipt must not upload"),
                || panic!("mismatched receipt must not prepare"),
            );
            assert!(outcome.result.is_err(), "{mismatch}");
            assert_eq!(calls, 1, "{mismatch}");
        }
    }
}
