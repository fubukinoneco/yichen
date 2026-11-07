use std::time::Duration;

use serde::Deserialize;
use yichen_contracts::{
    REMOTE_PROTOCOL_CURRENT_VERSION, RemoteAuthenticatedSession, RemoteRequestEffect,
    RemoteRequestEnvelope, RemoteRequestScope, RemoteWireResponse, TraceContext,
};

use super::{ClientError, random_hex, session_response};

pub const KEEPALIVE_OPERATION: &str = "workspace.connection.keepalive";
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepaliveAck {
    workspace_id: String,
    member_id: String,
    device_id: String,
    observed_at_unix_ms: u64,
}

pub fn keepalive_request(
    session: &RemoteAuthenticatedSession, now: u64,
) -> Result<RemoteRequestEnvelope<serde_json::Value>, &'static str> {
    let request = RemoteRequestEnvelope {
        protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?)
            .map_err(|_| "desktop.trace_unavailable")?,
        request_id: random_hex::<16>()?,
        workspace_id: session.workspace_id.clone(),
        scope: RemoteRequestScope::Session { session_id: session.session_id.clone() },
        operation: KEEPALIVE_OPERATION.to_owned(),
        effect: RemoteRequestEffect::ReadOnly,
        client_time_unix_ms: now,
        payload: serde_json::json!({}),
        idempotency: None,
    };
    request.validate_wire_size().map_err(|_| "remote.request_invalid")?;
    Ok(request)
}

pub fn keepalive_result(
    request: &RemoteRequestEnvelope<serde_json::Value>,
    response: RemoteWireResponse,
    session: &RemoteAuthenticatedSession,
) -> Result<(), ClientError> {
    let ack: KeepaliveAck = serde_json::from_value(session_response(request, response)?)
        .map_err(|_| "remote.response_invalid")?;
    if ack.workspace_id != session.workspace_id
        || Some(ack.member_id.as_str()) != session.member_id.as_deref()
        || ack.device_id != session.device_id
        || ack.observed_at_unix_ms == 0
    {
        return Err("remote.response_binding_invalid".into());
    }
    Ok(())
}

#[must_use]
pub fn session_requires_authentication(code: &str) -> bool {
    matches!(code, "remote.session_expired" | "server.policy_generation_changed"
        | "server.membership_required")
}
