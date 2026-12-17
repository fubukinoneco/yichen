use super::*;
use yichen_contracts::{ConversationContentV1,ServerConversationContentMessageSendRequestV1,
    ServerConversationContentPrepareRequestV1,ServerConversationMessageReceiptRequest,
    CONVERSATION_CONTENT_CAPABILITIES_ACTION,CONVERSATION_CONTENT_MESSAGES_ACTION,CONVERSATION_CONTENT_SEND_ACTION,
    CONVERSATION_CONTENT_RECEIPT_ACTION,CONVERSATION_CONTENT_PREPARE_ACTION};

#[derive(Deserialize)] #[serde(deny_unknown_fields)]
struct ContentSendArguments {
    mutation_id:String,
    target:ServerConversationMessageTarget,
    reply_to_message_id:Option<String>,
    body_text:String,
    content:ConversationContentV1,
}
#[derive(Deserialize)] #[serde(deny_unknown_fields)]
struct ContentPrepareArguments {mutation_id:String,target:ServerConversationMessageTarget}
#[derive(Deserialize)] #[serde(deny_unknown_fields)]
struct ContentReceiptArguments {mutation_id:String,request_fingerprint:String}

pub(super) fn content_messages_result(
    request: &WorkspaceRemoteCapabilityInvokeRequest,
    args: ConversationMessagesListArguments,
    session: &RemoteCapabilitySession<'_>,
    mut page: ServerConversationContentMessagePageV1,
    committed: yichen_server::ConversationMessageParts,
    framework: Option<&FrameworkOperation>,
) -> Result<WorkspaceRemoteCapabilityInvokeResult, &'static str> {
    let request_ids = args.run_request_ids.unwrap_or_else(|| {
        page.messages
            .iter()
            .map(|row| row.message.message_id.clone())
            .collect()
    });
    let reserve = page
        .messages
        .last()
        .and_then(|row| serde_json::to_vec(row).ok())
        .map_or(0, |bytes| bytes.len());
    if args.run_cursor.is_some() {
        page.messages.clear();
        page.next_before_thread_sequence = None;
    }
    let observed = if let Some(operation) = framework {
        operation(
            "framework.runs.observe",
            json!({
                "workspace_id": session.workspace_id(), "account_id": session.member_id(),
                "conversation_id": args.thread_id, "transport": "server",
                "include_runs": args.before_thread_sequence.is_none(),
                "request_ids": request_ids, "run_cursor": args.run_cursor, "reserve_bytes": reserve,
                "message_ids": page.messages.iter().map(|row| &row.message.message_id).collect::<Vec<_>>(),
            }),
        )
        .unwrap_or_else(|code| json!({"framework_state_error": code}))
    } else {
        json!({"framework_state_error": "remote.capability_operation_unsupported"})
    };
    bounded_framework_conversation_message_result(
        request,
        FrameworkMessagePage::ContentV1(page, committed),
        observed,
    )
}

impl RemoteCapabilityAdapterRegistry {
    pub(super) fn execute_content(&self,request:&WorkspaceRemoteCapabilityInvokeRequest,idempotency:Option<&IdempotencyContext>,
        session:&RemoteCapabilitySession<'_>,now:u64,execution_origin:ConversationExecutionOrigin)
        ->Result<Option<(WorkspaceRemoteCapabilityInvokeResult,Option<IdempotencyResultOrigin>)>,&'static str> {
        if request.content_id!=SERVER_CONVERSATION_CONTENT_ID || yichen_contracts::mobile_conversation_content_operation(&request.action).is_none() {
            return Ok(None);
        }
        let (data,origin)=match request.action.as_str() {
            CONVERSATION_CONTENT_CAPABILITIES_ACTION=>{
                #[derive(Deserialize)] #[serde(deny_unknown_fields)] struct Empty {}
                let _:Empty=serde_json::from_value(request.arguments.clone()).map_err(|_|"remote.capability_arguments_invalid")?;
                require_effect(request.effect,RemoteRequestEffect::ReadOnly)?;
                (json!({"capabilities":yichen_contracts::ConversationContentCapabilitiesV1::default()}),None)
            }
            CONVERSATION_CONTENT_MESSAGES_ACTION=>{
                require_effect(request.effect,RemoteRequestEffect::ReadOnly)?;
                let args:ConversationMessagesListArguments=serde_json::from_value(request.arguments.clone()).map_err(|_|"remote.capability_arguments_invalid")?;
                let (page,committed)=self.conversation.content_messages_with_parts(&ServerConversationMessagesRequest {session:conversation_session(session),thread_id:args.thread_id.clone(),
                    before_thread_sequence:args.before_thread_sequence,limit:if args.run_cursor.is_some(){1}else{args.limit},now_unix_ms:now}).map_err(map_conversation_error)?;
                return Ok(Some((
                    content_messages_result(request, args, session, page, committed, self.framework.as_ref())?,
                    None,
                )));
            }
            CONVERSATION_CONTENT_SEND_ACTION=>{
                require_effect(request.effect,RemoteRequestEffect::Mutation)?;
                let args:ContentSendArguments=serde_json::from_value(request.arguments.clone()).map_err(|_|"remote.capability_arguments_invalid")?;
                let idempotency=idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&args.mutation_id,idempotency)?;
                let send=ServerConversationContentMessageSendRequestV1 {version:1,request:ServerConversationMessageSendRequest {session:conversation_session(session),mutation_id:args.mutation_id,
                    target:args.target,reply_to_message_id:args.reply_to_message_id,body_text:args.body_text,created_at_unix_ms:now},content:args.content};
                let expires=now.checked_add(REPLAY_TTL_MS).ok_or("remote.idempotency_invalid")?;
                let (result,origin)=if execution_origin==ConversationExecutionOrigin::LocalHost && let Some(send_native)=&self.native_server_content_send {
                    send_native(&self.conversation,&send,idempotency,expires)
                } else {self.conversation.send_content_idempotent(&send,idempotency,expires)}.map_err(map_conversation_error)?;
                (json!({"result":result}),Some(origin))
            }
            CONVERSATION_CONTENT_RECEIPT_ACTION=>{
                require_effect(request.effect,RemoteRequestEffect::ReadOnly)?;
                let args:ContentReceiptArguments=serde_json::from_value(request.arguments.clone()).map_err(|_|"remote.capability_arguments_invalid")?;
                let result=self.conversation.content_message_receipt(&ServerConversationMessageReceiptRequest {session:conversation_session(session),mutation_id:args.mutation_id,
                    request_fingerprint:args.request_fingerprint,now_unix_ms:now}).map_err(map_conversation_error)?;
                (json!({"receipt":result}),None)
            }
            CONVERSATION_CONTENT_PREPARE_ACTION=>{
                require_effect(request.effect,RemoteRequestEffect::Mutation)?;
                let args:ContentPrepareArguments=serde_json::from_value(request.arguments.clone()).map_err(|_|"remote.capability_arguments_invalid")?;
                let idempotency=idempotency.ok_or("remote.idempotency_required")?;require_mutation_binding(&args.mutation_id,idempotency)?;
                let result=self.conversation.prepare_server_content_thread(&ServerConversationContentPrepareRequestV1 {version:1,session:conversation_session(session),mutation_id:args.mutation_id,
                    target:args.target,now_unix_ms:now}).map_err(map_conversation_error)?;
                (json!({"result":result}),Some(IdempotencyResultOrigin::Executed))
            }
            _=>return Err("remote.capability_operation_unsupported"),
        };
        let result=WorkspaceRemoteCapabilityInvokeResult {content_id:request.content_id.clone(),action:request.action.clone(),data};
        result.validate().map_err(|_|"remote.capability_response_invalid")?;
        Ok(Some((result,origin)))
    }
}
