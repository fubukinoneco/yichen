use super::*;
use yichen_contracts::*;

impl RemoteCapabilityAdapterRegistry {
    pub(super) fn execute_guest_media(
        &self,
        request: &WorkspaceRemoteCapabilityInvokeRequest,
        idempotency: Option<&IdempotencyContext>,
        session: &RemoteCapabilitySession<'_>,
        now: u64,
    ) -> Result<
        Option<(
            WorkspaceRemoteCapabilityInvokeResult,
            Option<IdempotencyResultOrigin>,
        )>,
        &'static str,
    > {
        if request.content_id != SERVER_CONVERSATION_CONTENT_ID
            || windows_conversation_guest_media_operation(&request.action).is_none()
        {
            return Ok(None);
        }
        let spec = windows_conversation_guest_media_operation(&request.action)
            .ok_or("remote.capability_operation_unsupported")?;
        require_effect(request.effect, spec.effect)?;
        let (data, origin) = match request.action.as_str() {
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Empty {}
                let _: Empty = serde_json::from_value(request.arguments.clone())
                    .map_err(|_| "remote.capability_arguments_invalid")?;
                (
                    json!({"capabilities":ConversationGuestMediaCapabilitiesV1::default()}),
                    None,
                )
            }
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION => {
                let args: ConversationGuestMediaSourceRequestV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let source = self
                    .conversation
                    .guest_media_event_source(&conversation_session(session), &args, now)
                    .map_err(map_conversation_error)?;
                (
                    serde_json::to_value(source)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    None,
                )
            }
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION => {
                let args: ConversationGuestMediaPublishRequestV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let idempotency = idempotency.ok_or("remote.idempotency_required")?;
                require_mutation_binding(&args.mutation_id, idempotency)?;
                let (result, origin) = self
                    .conversation
                    .publish_guest_media_idempotent(
                        &conversation_session(session),
                        &args,
                        now,
                        idempotency,
                        now.checked_add(REPLAY_TTL_MS)
                            .ok_or("remote.idempotency_invalid")?,
                    )
                    .map_err(map_conversation_error)?;
                (
                    serde_json::to_value(result)
                        .map_err(|_| "remote.capability_response_invalid")?,
                    Some(origin),
                )
            }
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION => {
                let args: ConversationGuestMediaReceiptRequestV1 =
                    serde_json::from_value(request.arguments.clone())
                        .map_err(|_| "remote.capability_arguments_invalid")?;
                let result = self
                    .conversation
                    .guest_media_publication_receipt(&conversation_session(session), &args, now)
                    .map_err(map_conversation_error)?;
                (json!({"receipt":result}), None)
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
        Ok(Some((result, origin)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_media_is_windows_only_and_never_a_new_authority() {
        for action in [
            CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
            CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
            CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
            CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
        ] {
            let spec = windows_conversation_guest_media_operation(action).unwrap();
            let request = WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: "a".repeat(32),
                content_id: SERVER_CONVERSATION_CONTENT_ID.into(),
                action: action.into(),
                effect: spec.effect,
                arguments: json!({}),
                idempotency_key: None,
            };
            assert_eq!(
                remote_required_capability(&request),
                Ok(spec.required_capability)
            );
            assert!(
                !ServerContentProfile::Mobile
                    .permits_capability(SERVER_CONVERSATION_CONTENT_ID, action)
            );
            assert!(
                ServerContentProfile::Standard
                    .permits_capability(SERVER_CONVERSATION_CONTENT_ID, action)
            );
            assert!(
                authorize_guest_ai_origin(action, ConversationExecutionOrigin::LocalHost).is_err()
            );
            assert!(authorize_guest_ai_origin(action, ConversationExecutionOrigin::Remote).is_ok());
            let wrong_effect = WorkspaceRemoteCapabilityInvokeRequest {
                effect: if spec.effect == RemoteRequestEffect::ReadOnly {
                    RemoteRequestEffect::Mutation
                } else {
                    RemoteRequestEffect::ReadOnly
                },
                ..request
            };
            assert!(remote_required_capability(&wrong_effect).is_err());
        }
    }
}
