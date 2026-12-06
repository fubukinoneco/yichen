use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{IdempotencyContext, RemoteRequestEffect, RemoteRequestEnvelope,
    RemoteRequestScope, TraceContext, TransferManagementRequest as Action,
    REMOTE_PROTOCOL_CURRENT_VERSION, TRANSFER_MANAGEMENT_OPERATION, transfer_operation_wire_key};

use super::super::random_hex;

pub fn transfer_effect_and_key(action: &Action) -> (RemoteRequestEffect, Option<&str>) {
    let key = match action {
        Action::Query { .. } | Action::Queue { .. } | Action::VerifiedRanges { .. } =>
            return (RemoteRequestEffect::ReadOnly, None),
        Action::Enqueue { request } => &request.operation_id,
        Action::RenewTicket { identity } | Action::Pause { identity, .. }
            | Action::Resume { identity, .. } | Action::Cancel { identity, .. }
            | Action::FinishUpload { identity, .. } => &identity.idempotency_key,
        Action::PrepareReceiverCommit { proof } => &proof.claims.descriptor.identity.idempotency_key,
        Action::ReceiverReceipt { proof } => &proof.claims.receipt.identity.idempotency_key,
    };
    (RemoteRequestEffect::Mutation, Some(key))
}

pub fn transfer_request(workspace_id: &str, session_id: &str, action: &Action, now: u64)
    -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    action.validate().map_err(|_| "transfer.invalid_request")?;
    let (effect, key) = transfer_effect_and_key(action);
    let payload = serde_json::to_value(action).map_err(|_| "transfer.invalid_request")?;
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&payload)
        .map_err(|_| "transfer.invalid_request")?));
    let request = RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?)
            .map_err(|_| "remote.trace_unavailable")?,
        request_id: random_hex::<16>()?, workspace_id: workspace_id.into(),
        scope: RemoteRequestScope::Session { session_id: session_id.into() },
        operation: TRANSFER_MANAGEMENT_OPERATION.into(), effect, client_time_unix_ms: now,
        payload, idempotency: key.map(|key| transfer_operation_wire_key(key)
            .and_then(|key| IdempotencyContext::new(key, fingerprint, TRANSFER_MANAGEMENT_OPERATION)))
            .transpose().map_err(|_| "remote.idempotency_invalid")?,
    };
    request.validate().map_err(|_| "transfer.invalid_request")?;
    request.validate_wire_size().map_err(|_| "remote.request_too_large")?;
    Ok(request)
}

/// Same original envelope/effect/idempotency mapping, carried by the native PDI
/// v3 session instead of a Server session. Actor/source authority stays native.
pub fn personal_appearance_transfer_request(workspace_id: &str, session_id: &str, action: &Action, now: u64)
    -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    let mut request = transfer_request(workspace_id, session_id, action, now)?;
    request.operation = "pdi.appearance.transfer".into();
    if let Some(idempotency) = &mut request.idempotency { idempotency.scope = request.operation.clone(); }
    request.validate().map_err(|_| "transfer.invalid_request")?;
    request.validate_wire_size().map_err(|_| "remote.request_too_large")?;
    Ok(request)
}

pub fn personal_conversation_media_transfer_request(workspace_id: &str, session_id: &str, action: &Action, now: u64)
    -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    let mut request=transfer_request(workspace_id,session_id,action,now)?;
    request.operation="pdi.conversation_media.transfer".into();
    if let Some(idempotency)=&mut request.idempotency {idempotency.scope=request.operation.clone();}
    request.validate().map_err(|_|"transfer.invalid_request")?;
    request.validate_wire_size().map_err(|_|"remote.request_too_large")?;
    Ok(request)
}
