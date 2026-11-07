//! Native-only hydration before the original ingress/proof owner accepts an
//! event. Public event identities, routes, hashes and ACKs stay unchanged.
use super::*;
use crate::auth::AuthenticatedInterconnectScope;
use crate::interconnect_runtime::{conversation_media_native, pdi_client, transfer_control_error};
use yichen_contracts::{
    ConversationContentPartV1, ConversationContentV1, ConversationMediaDownloadBindingV1,
    PdiIssuedContentEventSourceV1, PdiRelayEventSourceRequestV3,
};

fn bundle(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    content: ConversationContentV1,
    media: Vec<yichen_server::NativeConversationMediaAuthorization>,
    owner_key:&str,
) -> Result<Option<Value>, &'static str> {
    let images = content
        .parts
        .iter()
        .filter_map(|part| match part {
            ConversationContentPartV1::Attachment { attachment, .. } => Some(attachment),
            _ => None,
        })
        .collect::<Vec<_>>();
    if images.is_empty() {
        return Ok(None);
    }
    if images.len() != media.len() {
        return Err("beichen.framework_ingress_rejected");
    }
    let identity = app.state::<DesktopIdentityState>();
    identity.check_interconnect_scope(scope)?;
    let store = yichen_transfer::ConversationMediaSnapshotStore::new(
        scope
            .profile
            .paths()
            .personal_workspace_directory()
            .join("conversation-media-snapshots"),
    )
    .map_err(transfer_control_error)?;
    let mut attachments = Vec::new();
    for (attachment, authority) in images.into_iter().zip(media) {
        if authority.binding().media_ref() != Some(&attachment.media_ref) {
            return Err("beichen.framework_ingress_rejected");
        }
        let snapshot = store
            .verified_snapshot(authority.scope_id(), &attachment.media_ref)
            .map_err(transfer_control_error)?;
        attachments.push(
            conversation_media_native::materialize_received_media_for_sidecar(
                app,
                scope,
                &snapshot,
                attachment,
                owner_key,
                ipc::unix_time_ms()?,
            )?,
        );
    }
    Ok(Some(
        json!({"version":1,"content":content,"attachments":attachments}),
    ))
}

pub(super) fn server(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    store: &PostgresConversationStore,
    workspace: &str,
    message: &Value,
) -> Result<Option<Value>, &'static str> {
    let field = |key| {
        message
            .get(key)
            .and_then(Value::as_str)
            .ok_or("beichen.framework_ingress_rejected")
    };
    let (content, media) = store
        .framework_content_event_source(
            workspace,
            field("conversation_id")?,
            field("message_id")?,
            field("text")?,
        )
        .map_err(|_| "beichen.framework_store_unavailable")?;
    let owner_key=conversation_media_native::ingress_media_owner_key(workspace,field("conversation_id")?,field("message_id")?)?;
    bundle(app, scope, content, media,&owner_key)
}

pub(super) fn pdi(
    app: &AppHandle,
    scope: &AuthenticatedInterconnectScope,
    target: Option<&pdi_client::VerifiedPdiTarget>,
    message: &Value,
) -> Result<Option<Value>, &'static str> {
    if let Some(target) = target {
        if message.get("route_version").and_then(Value::as_str) != Some("pdi.desktop.v2") {
            return Ok(None);
        }
        if pdi_client::conversation_content_capabilities(app, scope, target)
            .map_err(|(code, _)| code)?
            .is_none()
        {
            return Ok(None);
        }
        let request = PdiRelayEventSourceRequestV3 {
            delivery: serde_json::from_value(
                message
                    .get("delivery")
                    .cloned()
                    .ok_or("beichen.framework_ingress_rejected")?,
            )
            .map_err(|_| "beichen.framework_ingress_rejected")?,
        };
        let read = pdi_client::invoke_remote(
            app,
            scope,
            target,
            "pdi.content_event_source_v1",
            serde_json::to_value(&request).map_err(|_| "beichen.framework_ingress_rejected")?,
            RemoteRequestEffect::ReadOnly,
        )
        .map_err(|(code, _)| code)?;
        let source: PdiIssuedContentEventSourceV1 =
            serde_json::from_value(read).map_err(|_| "remote.response_binding_invalid")?;
        source
            .validate()
            .map_err(|_| "remote.response_binding_invalid")?;
        if source.source.delivery != request.delivery
            || source.source.event.text != message.get("text").and_then(Value::as_str).unwrap_or("")
            || source.source.event.event_id
                != message
                    .get("event_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
        {
            return Err("remote.response_binding_invalid");
        }
        let mut attachments = Vec::new();
        for part in &source.content.parts {
            let ConversationContentPartV1::Attachment { attachment, .. } = part else {
                continue;
            };
            let binding = ConversationMediaDownloadBindingV1 {
                version: 1,
                scope: source.source.delivery.scope.clone(),
                conversation_id: source.source.event.conversation.id.clone(),
                message_id: source.source.event.event_id.clone(),
                media_ref: attachment.media_ref.clone(),
            };
            let snapshot=pdi_client::with_remote_conversation_media_transport(app,scope,target,|capture,exchange,current|
                crate::interconnect_runtime::conversation_media_binary_client::download_personal(app,capture,binding,exchange,current).map_err(|code|(code,false)))
                .map_err(|(code,_)|code)?;
            attachments.push(
                conversation_media_native::materialize_received_media_for_sidecar(
                    app,
                    scope,
                    &snapshot,
                    attachment,
                    &conversation_media_native::ingress_media_owner_key(target.workspace_id(),&source.source.event.conversation.id,&source.source.event.event_id)?,
                    ipc::unix_time_ms()?,
                )?,
            );
        }
        if attachments.is_empty() {
            return Ok(None);
        }
        return Ok(Some(
            json!({"version":1,"content":source.content,"attachments":attachments}),
        ));
    }
    let event = message
        .get("event_id")
        .and_then(Value::as_str)
        .ok_or("beichen.framework_ingress_rejected")?;
    let now = ipc::unix_time_ms()?;
    let (source, content, media) = crate::interconnect_runtime::pdi::with_native_owner(
        app,
        scope,
        |store, principal, admission| {
            store.personal_local_content_event_source(principal, admission, event, now)
        },
    )
    .map_err(|(code, _)| code)?;
    if source.event().text != message.get("text").and_then(Value::as_str).unwrap_or("")
        || source.event().conversation.id
            != message
                .get("conversation_id")
                .and_then(Value::as_str)
                .unwrap_or("")
    {
        return Err("beichen.framework_ingress_rejected");
    }
    let owner_key=conversation_media_native::ingress_media_owner_key(&scope.native.personal_workspace_id,&source.event().conversation.id,event)?;
    bundle(app, scope, content, media,&owner_key)
}
