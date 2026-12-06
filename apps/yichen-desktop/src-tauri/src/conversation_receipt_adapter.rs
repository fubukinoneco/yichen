use serde::Deserialize;
use serde_json::json;
use yichen_contracts::{RemoteRequestEffect, WorkspaceRemoteCapabilityInvokeRequest};
use super::{RemoteCapabilityAdapterRegistry, RemoteCapabilitySession,
    conversation_session, map_conversation_error, require_effect};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageReceiptArguments {
    mutation_id: String,
    request_fingerprint: String,
}

impl RemoteCapabilityAdapterRegistry {
    pub(super) fn message_receipt(&self, request: &WorkspaceRemoteCapabilityInvokeRequest,
        session: &RemoteCapabilitySession<'_>, now_unix_ms: u64)
        -> Result<serde_json::Value, &'static str> {
        require_effect(request.effect, RemoteRequestEffect::ReadOnly)?;
        if request.idempotency_key.is_some() { return Err("remote.idempotency_unexpected"); }
        let arguments: MessageReceiptArguments = serde_json::from_value(request.arguments.clone())
            .map_err(|_| "remote.capability_arguments_invalid")?;
        let receipt = self.conversation.message_receipt(&yichen_contracts::ServerConversationMessageReceiptRequest {
            session: conversation_session(session), mutation_id: arguments.mutation_id,
            request_fingerprint: arguments.request_fingerprint, now_unix_ms,
        }).map_err(map_conversation_error)?;
        Ok(json!({"receipt": receipt}))
    }
}
