use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{IdempotencyContext, RemoteAuthenticatedSession, RemoteRequestEffect,
    RemoteRequestEnvelope, RemoteRequestScope, RemoteWireResponse, ServerAccountManagementRequest,
    ServerAccountManagementResult, TraceContext, REMOTE_PROTOCOL_CURRENT_VERSION,
    SERVER_ACCOUNT_MANAGE_ACTION};

use super::{ClientError, random_hex, session_response};

pub fn account_management_request(
    action: &ServerAccountManagementRequest, session: &RemoteAuthenticatedSession, now: u64,
) -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    action.validate().map_err(|_| "server.account.request_invalid")?;
    let payload = serde_json::to_value(action).map_err(|_| "server.account.request_invalid")?;
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&payload)
        .map_err(|_| "remote.idempotency_unavailable")?));
    let request = RemoteRequestEnvelope {
        request_id: random_hex::<16>()?,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?)
            .map_err(|_| "desktop.trace_unavailable")?,
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION, operation: SERVER_ACCOUNT_MANAGE_ACTION.into(),
        effect: RemoteRequestEffect::Mutation,
        idempotency: Some(IdempotencyContext::new(random_hex::<16>()?, fingerprint, SERVER_ACCOUNT_MANAGE_ACTION)
            .map_err(|_| "remote.idempotency_unavailable")?),
        workspace_id: session.workspace_id.clone(),
        scope: RemoteRequestScope::Session { session_id: session.session_id.clone() },
        client_time_unix_ms: now, payload,
    };
    request.validate().map_err(|_| "server.account.request_invalid")?;
    request.validate_wire_size().map_err(|_| "remote.request_too_large")?;
    Ok(request)
}

pub fn account_management_result(request: &RemoteRequestEnvelope<Value>, expected_member_id: &str, response: RemoteWireResponse)
    -> Result<ServerAccountManagementResult, ClientError> {
    let result: ServerAccountManagementResult = serde_json::from_value(session_response(request, response)?)
        .map_err(|_| "remote.response_invalid")?;
    if expected_member_id != result.member_id || !result.login_required {
        return Err("remote.response_binding_invalid".into());
    }
    Ok(result)
}
