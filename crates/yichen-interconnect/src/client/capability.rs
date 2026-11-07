use sha2::{Digest, Sha256};
use yichen_contracts::{
    IdempotencyContext, REMOTE_PROTOCOL_CURRENT_VERSION, RemoteAuthenticatedSession,
    RemoteAuthenticatedSessionKind, RemoteRequestEffect, RemoteRequestEnvelope, RemoteRequestScope,
    RemoteWireResponse, ServerMemberCard, TraceContext, WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult,
};

use super::request::hex;
use super::{ClientError, random_hex, session_response};

#[must_use]
pub fn session_matches_member_card(
    workspace_id: &str,
    member_card: Option<&ServerMemberCard>,
    session: &RemoteAuthenticatedSession,
) -> bool {
    member_card.is_some_and(|card| {
        session.kind == RemoteAuthenticatedSessionKind::ServerMember
            && session.workspace_id == workspace_id
            && session.member_id.as_deref() == Some(card.claims.member_id.as_str())
            && session.person_id == card.claims.person_id
            && session.policy_generation == card.claims.policy_generation
    })
}

pub fn capability_request(
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    session: &RemoteAuthenticatedSession,
    required_capability: &str,
    now: u64,
) -> Result<RemoteRequestEnvelope<serde_json::Value>, &'static str> {
    invocation.validate().map_err(|_| "remote.capability_request_invalid")?;
    if invocation.workspace_id != session.workspace_id {
        return Err("remote.capability_workspace_mismatch");
    }
    if session.granted_capabilities.binary_search_by(|value|
        value.as_str().cmp(required_capability)).is_err()
    {
        return Err("remote.capability_forbidden");
    }
    let payload = serde_json::to_value(invocation)
        .map_err(|_| "remote.capability_request_invalid")?;
    let fingerprint = hex(&Sha256::digest(
        serde_json::to_vec(&payload).map_err(|_| "remote.capability_request_invalid")?,
    ));
    let idempotency = if invocation.effect == RemoteRequestEffect::Mutation {
        Some(IdempotencyContext::new(
            invocation.idempotency_key.clone().ok_or("remote.idempotency_required")?,
            fingerprint,
            WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION,
        ).map_err(|_| "remote.idempotency_invalid")?)
    } else { None };
    let request = RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?)
            .map_err(|_| "desktop.trace_unavailable")?,
        request_id: random_hex::<16>()?,
        workspace_id: invocation.workspace_id.clone(),
        scope: RemoteRequestScope::Session { session_id: session.session_id.clone() },
        operation: WORKSPACE_REMOTE_CAPABILITY_INVOKE_OPERATION.to_owned(),
        effect: invocation.effect,
        client_time_unix_ms: now,
        payload,
        idempotency,
    };
    request.validate_wire_size().map_err(|_| "remote.capability_request_invalid")?;
    Ok(request)
}

pub fn capability_result(
    request: &RemoteRequestEnvelope<serde_json::Value>,
    invocation: &WorkspaceRemoteCapabilityInvokeRequest,
    response: RemoteWireResponse,
) -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
    let result: WorkspaceRemoteCapabilityInvokeResult =
        serde_json::from_value(session_response(request, response)?)
            .map_err(|_| "remote.capability_response_invalid")?;
    result.validate().map_err(|_| "remote.capability_response_invalid")?;
    if result.content_id != invocation.content_id || result.action != invocation.action {
        return Err("remote.capability_response_binding_invalid".into());
    }
    Ok(result)
}
