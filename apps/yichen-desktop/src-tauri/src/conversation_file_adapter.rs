use super::*;
use yichen_contracts::*;

impl RemoteCapabilityAdapterRegistry {
    pub(super) fn execute_files(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: &RemoteCapabilitySession<'_>,
        now: u64,
        origin: ConversationExecutionOrigin,
    ) -> Result<
        Option<(
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        )>,
        &'static str,
    > {
        if request.content_id != SERVER_CONVERSATION_CONTENT_ID
            || mobile_conversation_file_operation(&request.action).is_none()
        {
            return Ok(None);
        }
        let (data, result_origin) = match request.action.as_str() {
            CONVERSATION_FILE_CAPABILITIES_ACTION => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Empty {}
                let _: Empty = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                (
                    json!({"capabilities":ConversationFilesCapabilitiesV1::default()}),
                    None,
                )
            }
            CONVERSATION_FILE_PREPARE_ACTION => {
                let args: ServerConversationFilePrepareArgumentsV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&args.mutation_id, idempotency)?;
                let result = self
                    .conversation
                    .prepare_server_file_thread(&ServerConversationContentPrepareRequestV1 {
                        version: 1,
                        session: conversation_session(session),
                        mutation_id: args.mutation_id,
                        target: args.target,
                        now_unix_ms: now,
                    })
                    .map_err(map_conversation_error)?;
                (
                    json!({"result":ConversationFilePrepareResultV1 {version:1,conversation_id:result.thread_id}}),
                    Some(IdempotencyResultOrigin::Executed),
                )
            }
            CONVERSATION_FILE_SEND_ACTION => {
                let args: ServerConversationFileSendArgumentsV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&args.mutation_id, idempotency)?;
                let body = conversation_file_legacy_body(&args.text, &args.files)
                    .map_err(|_| "conversation.file_invalid")?;
                let value = ServerConversationFileMessageSendRequestV1 {
                    version: 1,
                    request: ServerConversationMessageSendRequest {
                        session: conversation_session(session),
                        mutation_id: args.mutation_id,
                        target: args.target,
                        reply_to_message_id: args.reply_to_message_id,
                        body_text: body,
                        created_at_unix_ms: now,
                    },
                    files: args.files,
                };
                let expires = now
                    .checked_add(REPLAY_TTL_MS)
                    .ok_or("remote.idempotency_invalid")?;
                let (result, result_origin) = if origin == ConversationExecutionOrigin::LocalHost
                    && let Some(send) = &self.native_server_file_send
                {
                    send(&self.conversation, &value, idempotency, expires)
                } else {
                    self.conversation
                        .send_file_idempotent(&value, idempotency, expires)
                }
                .map_err(map_conversation_error)?;
                (json!({"result":result}), Some(result_origin))
            }
            CONVERSATION_FILE_RECEIPT_ACTION => {
                let args: ConversationFileReceiptArgumentsV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = self
                    .conversation
                    .file_message_receipt(&ServerConversationMessageReceiptRequest {
                        session: conversation_session(session),
                        mutation_id: args.mutation_id,
                        request_fingerprint: args.request_fingerprint,
                        now_unix_ms: now,
                    })
                    .map_err(map_conversation_error)?;
                (json!({"receipt":result}), None)
            }
            CONVERSATION_FILE_METADATA_ACTION => {
                let args: ConversationFileMetadataArgumentsV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = self
                    .conversation
                    .file_metadata(
                        &conversation_session(session),
                        &args.conversation_id,
                        &args.message_ids,
                        now,
                    )
                    .map_err(map_conversation_error)?;
                (json!({"metadata":result}), None)
            }
            _ => return Err("remote.capability_operation_unsupported"),
        };
        let result = WorkspaceRemoteCapabilityInvokeResult {
            content_id: request.content_id.clone(),
            action: request.action.clone(),
            data,
        };
        result
            .validate()
            .map_err(|_| "remote.capability_response_invalid")?;
        Ok(Some((result, result_origin)))
    }
}
