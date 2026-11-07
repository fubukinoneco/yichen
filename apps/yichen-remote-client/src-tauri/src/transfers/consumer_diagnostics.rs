//! Finite metadata for the owned consumer fixture, never a payload or authority.
use serde_json::{Value, json};
use yichen_contracts::*;

pub(super) struct WireBinding {
    kind: &'static str,
    request_matches: Option<bool>,
    trace_matches: Option<bool>,
    protocol_matches: Option<bool>,
    idempotency_matches: Option<bool>,
}

pub(super) fn wire_binding(request: &RemoteRequestEnvelope<Value>, response: &RemoteWireResponse) -> WireBinding {
    match response {
        RemoteWireResponse::Session { response } => WireBinding {
            kind: "session",
            request_matches: Some(response.request_id == request.request_id),
            trace_matches: Some(response.trace.trace_id == request.trace.trace_id),
            protocol_matches: Some(response.protocol_version == request.protocol_version),
            idempotency_matches: Some(match (&request.idempotency, &response.idempotency) {
                (None, None) => true,
                (Some(expected), Some(actual)) => expected.key == actual.key,
                (Some(_), None) => matches!(response.outcome, RemoteResponseOutcome::Failed { .. }),
                _ => false,
            }),
        },
        RemoteWireResponse::Failure { .. } => WireBinding { kind: "failure", request_matches: None,
            trace_matches: None, protocol_matches: None, idempotency_matches: None },
        _ => WireBinding { kind: "other", request_matches: None,
            trace_matches: None, protocol_matches: None, idempotency_matches: None },
    }
}

pub(super) fn exchange_failure(action: &TransferManagementRequest, code: &str) {
    emit(json!({"layer": "exchange", "action": action_name(action), "code": code}));
}

pub(super) fn failure_wire(action: &TransferManagementRequest, code: &str, trace_matches: bool) {
    emit(json!({"layer": "failure_wire", "action": action_name(action), "code": code, "trace_matches": trace_matches}));
}

pub(super) fn session_failure(action: &TransferManagementRequest, binding: &WireBinding, code: &str) {
    emit(json!({"layer": "session", "action": action_name(action), "code": code, "wire_kind": binding.kind,
        "request_matches": binding.request_matches, "trace_matches": binding.trace_matches,
        "protocol_matches": binding.protocol_matches, "idempotency_matches": binding.idempotency_matches}));
}

pub(super) fn decode_failure(data: &Value, action: &TransferManagementRequest, session: &RemoteAuthenticatedSession,
    local_device_id: &str, now: u64, code: &str) {
    let Ok(response) = serde_json::from_value::<TransferManagementResponse>(data.clone()) else {
        emit(json!({"layer": "transfer_decode", "action": action_name(action), "code": code, "response_parsed": false}));
        return;
    };
    let expected = match action {
        TransferManagementRequest::Query { identity } | TransferManagementRequest::RenewTicket { identity }
        | TransferManagementRequest::Pause { identity, .. } | TransferManagementRequest::Resume { identity, .. }
        | TransferManagementRequest::Cancel { identity, .. } | TransferManagementRequest::FinishUpload { identity, .. }
        | TransferManagementRequest::VerifiedRanges { identity, .. } => Some(identity),
        TransferManagementRequest::PrepareReceiverCommit { proof } => Some(&proof.claims.descriptor.identity),
        TransferManagementRequest::ReceiverReceipt { proof } => Some(&proof.claims.receipt.identity),
        _ => None,
    };
    let identity_matches = |actual: &UnifiedTransferIdentity| {
        actual.source_id == session.workspace_id && expected.is_none_or(|expected| expected == actual)
            && match action { TransferManagementRequest::Enqueue { request } => actual.idempotency_key == request.operation_id, _ => true }
    };
    let actor_matches = |actor: &TransferActor| matches!(actor, TransferActor::ServerMember { member_id, device_id }
        if Some(member_id.as_str()) == session.member_id.as_deref() && device_id == local_device_id);
    let mut fields = json!({"layer": "transfer_decode", "action": action_name(action), "code": code,
        "response_parsed": true, "response_kind": response_name(&response),
        "session_device_matches": session.device_id == local_device_id});
    match &response {
        TransferManagementResponse::Task { task, receipt, acceptance } => {
            fields["task_identity_matches"] = json!(identity_matches(&task.identity));
            fields["task_direction"] = json!(task.direction);
            fields["task_state"] = json!(task.state);
            fields["receipt_present"] = json!(receipt.is_some());
            fields["receipt_actor_matches"] = json!(receipt.as_ref().map(|receipt| actor_matches(&receipt.actor)));
            fields["receipt_identity_matches"] = json!(receipt.as_ref().map(|receipt| receipt.identity == task.identity));
            fields["acceptance_present"] = json!(acceptance.is_some());
            fields["acceptance_actor_matches"] = json!(acceptance.as_ref().map(|acceptance| actor_matches(&acceptance.claims.context.actor)));
            fields["acceptance_identity_matches"] = json!(acceptance.as_ref().map(|acceptance| acceptance.claims.descriptor.identity == task.identity));
        }
        TransferManagementResponse::VerifiedRanges { page } => {
            fields["page_identity_matches"] = json!(identity_matches(&page.identity));
            if let TransferManagementRequest::VerifiedRanges { expected_revision, after_offset, limit, .. } = action {
                fields["page_revision_matches"] = json!(page.revision == *expected_revision);
                fields["page_count_within_limit"] = json!(page.chunks.len() <= *limit as usize);
                fields["page_offsets_after_cursor"] = json!(page.chunks.iter().all(|chunk| after_offset.is_none_or(|after| chunk.offset > after)));
                fields["page_next_matches_count"] = json!(page.next_after_offset.is_none() || page.chunks.len() == *limit as usize);
            }
        }
        TransferManagementResponse::ComponentUserDataPrepared { preparation } => {
            fields["preparation_matches_request"] = json!(match action {
                TransferManagementRequest::Enqueue { request } => preparation.validate_for(request).is_ok(), _ => false,
            });
            if let ComponentUserDataPreparation::Ready { binding, ticket, task, .. } = preparation {
                fields["binding_identity_matches"] = json!(identity_matches(&binding.descriptor.identity));
                fields["binding_actor_matches"] = json!(actor_matches(&binding.context.actor));
                fields["binding_source_matches"] = json!(binding.context.source_id == session.workspace_id);
                fields["binding_session_matches"] = json!(binding.context.session_binding == session.session_id);
                fields["ticket_within_binding"] = json!(ticket.expires_at_unix_ms <= binding.expires_at_unix_ms);
                fields["ticket_not_expired"] = json!(ticket.expires_at_unix_ms > now);
                fields["task_identity_matches"] = json!(identity_matches(&task.identity));
            }
        }
        TransferManagementResponse::Enqueued { binding, ticket, .. } | TransferManagementResponse::Ticket { binding, ticket } => {
            fields["binding_identity_matches"] = json!(identity_matches(&binding.descriptor.identity));
            fields["binding_actor_matches"] = json!(actor_matches(&binding.context.actor));
            fields["binding_source_matches"] = json!(binding.context.source_id == session.workspace_id);
            fields["ticket_within_binding"] = json!(ticket.expires_at_unix_ms <= binding.expires_at_unix_ms);
            fields["ticket_not_expired"] = json!(ticket.expires_at_unix_ms > now);
        }
        _ => {}
    }
    emit(fields);
}

pub(crate) fn upload_action(action: &TransferManagementRequest, response: &TransferManagementResponse) {
    let mut fields = json!({"layer": "upload_action", "action": action_name(action), "response_kind": response_name(response)});
    if let TransferManagementResponse::Task { task, receipt, acceptance } = response {
        fields["task_direction"] = json!(task.direction);
        fields["task_state"] = json!(task.state);
        fields["receipt_present"] = json!(receipt.is_some());
        fields["acceptance_present"] = json!(acceptance.is_some());
    }
    emit(fields);
}

pub(crate) fn upload_failure(layer: &'static str, code: &str) {
    emit(json!({"layer": layer, "code": code}));
}

fn emit(fields: Value) { eprintln!("owned consumer transfer diagnostic: {fields}"); }

fn action_name(action: &TransferManagementRequest) -> &'static str {
    match action {
        TransferManagementRequest::Enqueue { .. } => "enqueue", TransferManagementRequest::Query { .. } => "query",
        TransferManagementRequest::RenewTicket { .. } => "renew_ticket", TransferManagementRequest::Pause { .. } => "pause",
        TransferManagementRequest::Resume { .. } => "resume", TransferManagementRequest::Cancel { .. } => "cancel",
        TransferManagementRequest::FinishUpload { .. } => "finish_upload", TransferManagementRequest::Queue { .. } => "queue",
        TransferManagementRequest::VerifiedRanges { .. } => "verified_ranges",
        TransferManagementRequest::PrepareReceiverCommit { .. } => "prepare_receiver_commit",
        TransferManagementRequest::ReceiverReceipt { .. } => "receiver_receipt",
    }
}

fn response_name(response: &TransferManagementResponse) -> &'static str {
    match response {
        TransferManagementResponse::ComponentUserDataPrepared { .. } => "userdata_prepared",
        TransferManagementResponse::Enqueued { .. } => "enqueued", TransferManagementResponse::Ticket { .. } => "ticket",
        TransferManagementResponse::Task { .. } => "task", TransferManagementResponse::ReceiverCommitAccepted { .. } => "receiver_commit_accepted",
        TransferManagementResponse::Queue { .. } => "queue", TransferManagementResponse::VerifiedRanges { .. } => "verified_ranges",
    }
}
