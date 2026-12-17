//! Hydration and publication only. Delivery ownership, leases and Unknown
//! policy remain in the existing guest Framework pump and sidecar outbox.
use super::*;
use crate::interconnect_runtime::{
    conversation_media_binary_client as binary, conversation_media_native as native,
};
use yichen_contracts::*;

pub(super) fn submission_payload(message: Value, native_content: Option<Value>) -> Value {
    let mut payload=json!({"message":message});
    if let Some(content)=native_content {payload["native_content"]=content;}
    payload
}

pub(super) fn submission_operation(negotiated:bool)->&'static str {
    if negotiated {"framework.guest_media.message.submit"}else{"framework.message.submit"}
}

fn publication_text(segment: &FrameworkDeliverySegment) -> Result<String, &'static str> {
    let Some(content) = &segment.content else {
        return Ok(segment.text.clone());
    };
    content
        .validate_message()
        .map_err(|_| "beichen.framework_response_invalid")?;
    let text = content.legacy_body();
    // The original Framework claim deliberately leaves text empty when it
    // supplies frozen content. A second nonempty body must agree exactly.
    if !segment.text.is_empty() && segment.text != text {
        return Err("beichen.framework_response_invalid");
    }
    Ok(text)
}

pub(super) fn supported(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    stopped: &AtomicBool,
) -> Result<bool, &'static str> {
    let value = match invoke(
        identity,
        runtime,
        scope,
        known,
        CONVERSATION_GUEST_MEDIA_CAPABILITIES_ACTION,
        json!({}),
        false,
        stopped,
    ) {
        Ok(value) => value,
        Err("remote.capability_operation_unsupported" | "remote.unsupported_operation") => {
            return Ok(false);
        }
        Err(code) => return Err(code),
    };
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Probe {
        capabilities: ConversationGuestMediaCapabilitiesV1,
    }
    let probe: Probe =
        serde_json::from_value(value).map_err(|_| "remote.response_binding_invalid")?;
    probe
        .capabilities
        .validate()
        .map_err(|_| "remote.response_binding_invalid")?;
    Ok(true)
}

pub(super) fn ingress(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    source: &str,
    actor: &str,
    delivery: &RelayIngress,
    stopped: &AtomicBool,
) -> Result<Option<Value>, &'static str> {
    let request = ConversationGuestMediaSourceRequestV1 {
        version: 1,
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        conversation_id: delivery.message.thread_id.clone(),
        message_id: delivery.message.message_id.clone(),
        workspace_event_sequence: delivery.message.workspace_event_sequence,
    };
    let value = invoke(
        identity,
        runtime,
        scope,
        known,
        CONVERSATION_GUEST_MEDIA_SOURCE_ACTION,
        serde_json::to_value(&request).map_err(|_| "beichen.framework_ingress_rejected")?,
        false,
        stopped,
    )?;
    let result: ConversationGuestMediaSourceV1 =
        serde_json::from_value(value).map_err(|_| "remote.response_binding_invalid")?;
    result
        .validate()
        .map_err(|_| "remote.response_binding_invalid")?;
    if result.request != request || result.content.legacy_body() != delivery.message.body_text {
        return Err("remote.response_binding_invalid");
    }
    let WorkspaceInvitation::Server { server_license } =
        decode_invitation_code(&known.invitation_code)
            .map_err(|_| "workspace.invitation_invalid")?
    else {
        return Err("workspace.invitation_target_mismatch");
    };
    let mut attachments = Vec::new();
    for part in &result.content.parts {
        let ConversationContentPartV1::Attachment { attachment, .. } = part else {
            continue;
        };
        require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
        let snapshot = binary::download_server(
            app,
            scope,
            known.clone(),
            ConversationMediaDownloadBindingV1 {
                version: 1,
                scope: PdiRelayScopeV1::Server {
                    server_id: server_license.claims.server_id.clone(),
                    workspace_id: known.workspace_id.clone(),
                },
                conversation_id: request.conversation_id.clone(),
                message_id: request.message_id.clone(),
                media_ref: attachment.media_ref.clone(),
            },
        )?;
        require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
        attachments.push(native::materialize_received_media_for_sidecar(
            app,
            scope,
            &snapshot,
            attachment,
            &native::ingress_media_owner_key(
                &known.workspace_id,
                &request.conversation_id,
                &request.message_id,
            )?,
            ipc::unix_time_ms()?,
        )?);
    }
    if attachments.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        json!({"version":1,"content":result.content,"attachments":attachments}),
    ))
}

pub(super) fn publish(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    source: &str,
    actor: &str,
    conversation: &str,
    segment: &FrameworkDeliverySegment,
    wire_publication_id: Option<&str>,
    media_supported: bool,
    stopped: &AtomicBool,
) -> Result<ServerConversationGuestAiPublishResult, &'static str> {
    // Once selected in the outbox, even a remaining suffix must never fall
    // back to the legacy ID or to a write without exact receipt recovery.
    if wire_publication_id.is_some() && !media_supported {
        return Err("conversation.guest_media_unsupported");
    }
    let structured_text = if wire_publication_id.is_some() && segment.content.is_none() {
        if !segment.media_sources.is_empty() {
            return Err("beichen.framework_response_invalid");
        }
        Some(ConversationContentV1::from_legacy_text(&segment.publication_id, &segment.text))
    } else {
        None
    };
    let Some(content) = segment.content.as_ref().or(structured_text.as_ref()) else {
        if !segment.media_sources.is_empty() {
            return Err("beichen.framework_response_invalid");
        }
        return legacy_publish(
            identity,
            runtime,
            scope,
            known,
            source,
            actor,
            conversation,
            segment,
            stopped,
        );
    };
    content
        .validate_message()
        .map_err(|_| "beichen.framework_response_invalid")?;
    let text = publication_text(segment)?;
    let has_media = content
        .parts
        .iter()
        .any(|part| matches!(part, ConversationContentPartV1::Attachment { .. }));
    if !media_supported {
        if has_media || !segment.media_sources.is_empty() {
            return Err("conversation.guest_media_unsupported");
        }
        return legacy_publish(
            identity,
            runtime,
            scope,
            known,
            source,
            actor,
            conversation,
            segment,
            stopped,
        );
    }
    let publication_id = wire_publication_id.unwrap_or(&segment.publication_id);
    let receipt_request = ConversationGuestMediaReceiptRequestV1 {
        version: 1,
        source_workspace_id: source.into(),
        actor_id: actor.into(),
        conversation_id: conversation.into(),
        publication_id: publication_id.into(),
        content_sha256: content
            .fingerprint()
            .map_err(|_| "beichen.framework_response_invalid")?,
    };
    let source_key=native::ai_content_source_key(&known.workspace_id,conversation,&ConversationMediaPublicationV1::GuestReply {
        source_workspace_id:source.into(),actor_id:actor.into(),publication_id:publication_id.into()})?;
    if let Some(receipt) = receipt(identity, runtime, scope, known, &receipt_request, stopped)? {
        native::complete_ai_content_publication(app,scope,content,&source_key,ipc::unix_time_ms()?);
        return Ok(receipt);
    }
    native::archive_content_sources(
        app,
        scope,
        content,
        &segment.media_sources,
        &source_key,
        ipc::unix_time_ms()?,
    )?;
    require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
    binary::upload_guest_content(
        app,
        scope,
        known.clone(),
        conversation,
        source,
        actor,
        publication_id,
        content,
    )
    .map_err(|(code, _)| code)?;
    require_active(identity, runtime, scope, &known.workspace_id, stopped)?;
    let published=invoke(identity,runtime,scope,known,CONVERSATION_GUEST_MEDIA_PUBLISH_ACTION,
        json!({"version":1,"source_workspace_id":source,"actor_id":actor,"conversation_id":conversation,
            "publication_id":publication_id,"text":text,"content":content}),true,stopped)
        .and_then(decode_receipt);
    match published {
        Ok(result) => {
            native::complete_ai_content_publication(app,scope,content,&source_key,ipc::unix_time_ms()?);
            Ok(result)
        },
        Err(code) => {
            // Do not retry a mutation after an ambiguous transport result. Only
            // the original immutable receipt can turn that outcome into known.
            if let Ok(Some(receipt)) =
                receipt(identity, runtime, scope, known, &receipt_request, stopped)
            {
                native::complete_ai_content_publication(app,scope,content,&source_key,ipc::unix_time_ms()?);
                return Ok(receipt);
            }
            Err(code)
        }
    }
}

fn receipt(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    request: &ConversationGuestMediaReceiptRequestV1,
    stopped: &AtomicBool,
) -> Result<Option<ServerConversationGuestAiPublishResult>, &'static str> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Readback {
        receipt: Option<ServerConversationGuestAiPublishResult>,
    }
    let result: Readback = serde_json::from_value(invoke(
        identity,
        runtime,
        scope,
        known,
        CONVERSATION_GUEST_MEDIA_RECEIPT_ACTION,
        serde_json::to_value(request).map_err(|_| "beichen.framework_response_invalid")?,
        false,
        stopped,
    )?)
    .map_err(|_| "remote.response_binding_invalid")?;
    if let Some(receipt) = &result.receipt {
        receipt
            .validate()
            .map_err(|_| "remote.response_binding_invalid")?;
    }
    Ok(result.receipt)
}

fn legacy_publish(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    source: &str,
    actor: &str,
    conversation: &str,
    segment: &FrameworkDeliverySegment,
    stopped: &AtomicBool,
) -> Result<ServerConversationGuestAiPublishResult, &'static str> {
    let text = publication_text(segment)?;
    decode_receipt(invoke(
        identity,
        runtime,
        scope,
        known,
        "conversation.guest_ai_publish",
        json!({"source_workspace_id":source,"actor_id":actor,"conversation_id":conversation,
            "publication_id":segment.publication_id,"text":text}),
        true,
        stopped,
    )?)
}

fn decode_receipt(value: Value) -> Result<ServerConversationGuestAiPublishResult, &'static str> {
    let result: ServerConversationGuestAiPublishResult =
        serde_json::from_value(value).map_err(|_| "remote.response_binding_invalid")?;
    result
        .validate()
        .map_err(|_| "remote.response_binding_invalid")?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_hydration_uses_the_original_strict_framework_envelope() {
        let message = json!({"transport":"server","text":"hello"});
        let bundle = json!({"version":1,"content":{},"attachments":[]});
        let payload = submission_payload(message.clone(), Some(bundle.clone()));
        assert_eq!(payload, json!({"message":message,"native_content":bundle}));
        assert!(payload.get("media_v1").is_none());
        assert_eq!(submission_payload(message.clone(),None),json!({"message":message}));
        assert_eq!(submission_operation(false),"framework.message.submit");
        assert_eq!(submission_operation(true),"framework.guest_media.message.submit");
    }

    #[test]
    fn original_content_claim_has_no_duplicate_text_but_preserves_publication_body() {
        let mut segment = FrameworkDeliverySegment {
            publication_id: "response:1".into(),
            ordinal: 0,
            text: String::new(),
            content: Some(ConversationContentV1::from_legacy_text(
                &"a".repeat(32),
                "frozen body",
            )),
            media_sources: Vec::new(),
        };
        assert_eq!(publication_text(&segment), Ok("frozen body".into()));
        segment.text = "frozen body".into();
        assert!(publication_text(&segment).is_ok());
        segment.text = "different body".into();
        assert!(publication_text(&segment).is_err());
    }
}
