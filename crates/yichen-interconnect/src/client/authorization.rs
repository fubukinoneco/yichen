//! The existing fixed A1 endpoint uses an original body receipt, not a generic mutation ACK.
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{IdempotencyContext, RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind,
    RemoteRequestEffect, RemoteRequestEnvelope, RemoteRequestScope, RemoteResponseOutcome, RemoteWireResponse,
    ServerAuthorizationManagementRequest as Action, ServerAuthorizationManagementResponse as ResultBody,
    TraceContext, WorkspaceServerAuthorizationManageRequest, REMOTE_PROTOCOL_CURRENT_VERSION,
    SERVER_AUTHORIZATION_MANAGE_OPERATION, SERVER_AUTHORIZATION_SCHEMA_VERSION};

use super::{ClientError, random_hex};

pub fn authorization_effect_and_key(action: &Action) -> Result<(RemoteRequestEffect, Option<&str>), &'static str> {
    match action {
        Action::Snapshot | Action::OperationReceipt { .. } => Ok((RemoteRequestEffect::ReadOnly, None)),
        Action::Write { request } => Ok((RemoteRequestEffect::Mutation, Some(&request.operation_id))),
        Action::PreviewOverwrite { preview_id, .. } => Ok((RemoteRequestEffect::Mutation, Some(preview_id))),
        Action::SetMemberStatus { operation_id, .. } | Action::RevokeMemberDevice { operation_id, .. } =>
            Ok((RemoteRequestEffect::Mutation, Some(operation_id))),
        Action::Initialize { .. } | Action::MigrationDryRun { .. } | Action::ActivateMigration { .. } => Err("server.owner_required"),
    }
}

pub fn authorization_request(workspace_id: &str, session: &RemoteAuthenticatedSession, action: &Action,
    now: u64) -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    let (effect, key) = authorization_effect_and_key(action)?;
    WorkspaceServerAuthorizationManageRequest { workspace_id: workspace_id.into(), request: action.clone() }
        .validate().map_err(|_| "server.authorization_invalid")?;
    session.validate().map_err(|_| "remote.session_invalid")?;
    if session.kind != RemoteAuthenticatedSessionKind::ServerMember || session.workspace_id != workspace_id {
        return Err("remote.request_context_changed");
    }
    let payload = serde_json::to_value(action).map_err(|_| "server.authorization_invalid")?;
    let idempotency = key.map(|key| IdempotencyContext::new(key, fingerprint(&payload)?, SERVER_AUTHORIZATION_MANAGE_OPERATION)
        .map_err(|_| "remote.idempotency_invalid")).transpose()?;
    let request = RemoteRequestEnvelope { protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION,
        trace: TraceContext::root(random_hex::<16>()?, random_hex::<8>()?).map_err(|_| "remote.trace_unavailable")?,
        request_id: random_hex::<16>()?, workspace_id: workspace_id.into(),
        scope: RemoteRequestScope::Session { session_id: session.session_id.clone() },
        operation: SERVER_AUTHORIZATION_MANAGE_OPERATION.into(), effect, client_time_unix_ms: now, payload, idempotency };
    request.validate().map_err(|_| "server.authorization_invalid")?;
    request.validate_wire_size().map_err(|_| "remote.request_too_large")?;
    Ok(request)
}

fn fingerprint(payload: &Value) -> Result<String, &'static str> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(payload).map_err(|_| "server.authorization_invalid")?)))
}

pub fn authorization_result(request: &RemoteRequestEnvelope<Value>, response: RemoteWireResponse)
    -> Result<ResultBody, ClientError> {
    request.validate().map_err(|_| "remote.request_invalid")?;
    if request.operation != SERVER_AUTHORIZATION_MANAGE_OPERATION || !matches!(&request.scope, RemoteRequestScope::Session { .. }) {
        return Err("remote.request_invalid".into());
    }
    let action: Action = serde_json::from_value(request.payload.clone()).map_err(|_| "remote.request_invalid")?;
    let (effect, key) = authorization_effect_and_key(&action)?;
    if request.effect != effect || request.idempotency.as_ref().map(|value| value.key.as_str()) != key
        || request.idempotency.as_ref().is_some_and(|value| value.scope != SERVER_AUTHORIZATION_MANAGE_OPERATION)
        || request.idempotency.as_ref().is_some_and(|value| fingerprint(&request.payload).ok().as_ref() != Some(&value.request_fingerprint)) {
        return Err("remote.request_invalid".into());
    }
    let response = match response {
        RemoteWireResponse::Session { response } => response,
        RemoteWireResponse::Failure { error } => {
            error.validate().map_err(|_| "remote.response_invalid")?;
            if error.trace_id != request.trace.trace_id { return Err("remote.response_binding_invalid".into()); }
            return Err(ClientError::Remote(error));
        }
        _ => return Err("remote.response_invalid".into()),
    };
    response.validate().map_err(|_| "remote.response_invalid")?;
    if response.request_id != request.request_id || response.trace.trace_id != request.trace.trace_id
        || response.protocol_version != request.protocol_version {
        return Err("remote.response_binding_invalid".into());
    }
    match (&request.idempotency, &response.idempotency) {
        (None, None) | (Some(_), None) => {},
        (Some(expected), Some(actual)) if actual.key == expected.key => {},
        _ => return Err("remote.idempotency_response_invalid".into()),
    }
    let data = match response.outcome {
        RemoteResponseOutcome::Succeeded { data } => data,
        RemoteResponseOutcome::Failed { error } => return Err(ClientError::Remote(error)),
    };
    let body: ResultBody = serde_json::from_value(data).map_err(|_| "remote.response_invalid")?;
    let bound = match (&action, &body) {
        (Action::Snapshot, ResultBody::Snapshot { snapshot }) => snapshot.workspace_id == request.workspace_id
            && !snapshot.local_owner && snapshot.schema_version == SERVER_AUTHORIZATION_SCHEMA_VERSION,
        (Action::OperationReceipt { operation_id }, ResultBody::OperationReceipt { operation_id: actual, receipt }) =>
            actual == operation_id && receipt.as_ref().is_none_or(|receipt| receipt.operation_id == *operation_id),
        (Action::Write { request }, ResultBody::Receipt { receipt }) => receipt.operation_id == request.operation_id,
        (Action::SetMemberStatus { operation_id, .. } | Action::RevokeMemberDevice { operation_id, .. }, ResultBody::Receipt { receipt }) =>
            receipt.operation_id == *operation_id,
        (Action::PreviewOverwrite { group_id, preview_id }, ResultBody::OverwritePreview { preview }) =>
            preview.group_id == *group_id && preview.preview_id == *preview_id,
        _ => false,
    };
    if !bound { return Err("remote.response_binding_invalid".into()); }
    match &body {
        ResultBody::Snapshot { snapshot } => {
            for group in &snapshot.groups { group.template.validate().map_err(|_| "remote.response_invalid")?; }
            for member in &snapshot.members {
                if let Some(authorization) = &member.authorization {
                    if authorization.member_id != member.member_id { return Err("remote.response_binding_invalid".into()); }
                    authorization.snapshot.validate().map_err(|_| "remote.response_invalid")?;
                }
            }
        }
        ResultBody::OverwritePreview { preview } => { preview.template.validate().map_err(|_| "remote.response_invalid")?; }
        ResultBody::Receipt { receipt } | ResultBody::OperationReceipt { receipt: Some(receipt), .. } => {
            if let Some(group) = &receipt.group { group.template.validate().map_err(|_| "remote.response_invalid")?; }
        }
        _ => {},
    }
    Ok(body)
}

/// Call only after a physical send. An unverified failure is not an original A1 rejection fact.
pub fn authorization_mutation_result<T>(result: Result<T, ClientError>) -> Result<T, ClientError> {
    result.map_err(|error| match &error {
        ClientError::Remote(failure) if failure.validate().is_ok() && matches!(failure.code.as_str(),
            "server.owner_required" | "server.authorization_conflict" | "server.authorization_denied"
            | "server.authorization_not_active" | "server.authorization_invalid" | "server.authorization_not_found"
            | "server.authorization_group_not_empty" | "server.authorization_limit"
            | "server.authorization_effect_uncertain" | "remote.session_required" | "remote.session_expired"
            | "server.account_login_required" | "server.membership_required" | "remote.capability_forbidden") => error,
        _ => "remote.mutation_effect_uncertain".into(),
    })
}

#[cfg(test)]
mod tests;
