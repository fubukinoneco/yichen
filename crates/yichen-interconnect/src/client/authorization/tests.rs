use super::*;
use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, IdempotencyResult, IdempotencyResultOrigin,
    RemoteResponseEnvelope, Retryability, ServerAuthorizationSnapshot, ServerAuthorizationWriteRequest,
    ServerAuthorizationMutation, ServerAuthorizationWriteReceipt, REMOTE_AUTH_SESSION_SCHEMA_VERSION};

fn session() -> RemoteAuthenticatedSession {
    let session = RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION, session_id: "1".repeat(32),
        kind: RemoteAuthenticatedSessionKind::ServerMember, server_id: Some("2".repeat(32)), workspace_id: "3".repeat(32),
        person_id: "4".repeat(64), device_id: "5".repeat(32), member_id: Some("6".repeat(32)), granted_capabilities: vec!["workspace.read".into()],
        policy_generation: 1, created_at_unix_ms: 1, idle_expires_at_unix_ms: 60_000, expires_at_unix_ms: 60_000 };
    session.validate().unwrap();
    session
}

fn write() -> Action {
    Action::Write { request: ServerAuthorizationWriteRequest { operation_id: "7".repeat(32), trace_id: "8".repeat(32),
        mutation: ServerAuthorizationMutation::RenameGroup { group_id: "member".into(), expected_revision: 3, display_name: "Synthetic group".into() } } }
}

fn request(action: &Action) -> RemoteRequestEnvelope<Value> {
    let session = session();
    authorization_request(&session.workspace_id, &session, action, 10).unwrap()
}

fn success(request: &RemoteRequestEnvelope<Value>, body: &ResultBody) -> RemoteResponseEnvelope<Value> {
    RemoteResponseEnvelope { protocol_version: request.protocol_version, trace: request.trace.clone(),
        request_id: request.request_id.clone(), server_time_unix_ms: 20,
        outcome: RemoteResponseOutcome::Succeeded { data: serde_json::to_value(body).unwrap() }, idempotency: None }
}

fn receipt(operation_id: &str) -> ResultBody {
    ResultBody::Receipt { receipt: ServerAuthorizationWriteReceipt { operation_id: operation_id.into(), changed: true,
        members: vec![], group: None } }
}

fn response(response: RemoteResponseEnvelope<Value>) -> RemoteWireResponse {
    RemoteWireResponse::Session { response: Box::new(response) }
}

#[test]
fn fixed_authorization_surface_retains_original_effects_keys_and_payload_fingerprint() {
    let first = session();
    for action in [Action::Snapshot, Action::OperationReceipt { operation_id: "7".repeat(32) }] {
        let request = request(&action);
        assert_eq!(request.effect, RemoteRequestEffect::ReadOnly);
        assert!(request.idempotency.is_none());
    }
    for action in [write(), Action::PreviewOverwrite { group_id: "member".into(), preview_id: "7".repeat(32) },
        Action::SetMemberStatus { member_id: "6".repeat(32), expected_revision: 3,
            expected_status: yichen_contracts::ServerMemberStatus::Active, status: yichen_contracts::ServerMemberStatus::Removed,
            operation_id: "7".repeat(32), trace_id: "8".repeat(32) },
        Action::RevokeMemberDevice { member_id: "6".repeat(32), device_id: "5".repeat(32), expected_revision: 3,
            operation_id: "7".repeat(32), trace_id: "8".repeat(32) }] {
        let request = request(&action);
        assert_eq!(request.operation, SERVER_AUTHORIZATION_MANAGE_OPERATION);
        assert_eq!(request.workspace_id, first.workspace_id);
        assert_eq!(request.effect, RemoteRequestEffect::Mutation);
        let idempotency = request.idempotency.unwrap();
        assert_eq!(idempotency.key, "7".repeat(32));
        assert_eq!(idempotency.scope, SERVER_AUTHORIZATION_MANAGE_OPERATION);
        assert_eq!(idempotency.request_fingerprint, fingerprint(&serde_json::to_value(action).unwrap()).unwrap());
    }
    for action in [Action::Initialize { operation_id: "7".repeat(32), trace_id: "8".repeat(32) },
        Action::MigrationDryRun { mappings: vec![] }, Action::ActivateMigration { operation_id: "7".repeat(32),
            trace_id: "8".repeat(32), plan: yichen_contracts::ServerAuthorizationMigrationPlan {
                groups: vec![], members: vec![], legacy_member_ids: vec![], forum_exposure: vec![] } }] {
        assert_eq!(authorization_request(&first.workspace_id, &first, &action, 10).err(), Some("server.owner_required"));
    }
    assert_eq!(authorization_request(&"9".repeat(32), &first, &write(), 10).err(), Some("remote.request_context_changed"));
    let mut different = first; different.kind = RemoteAuthenticatedSessionKind::TrustedDevice;
    different.server_id = None; different.member_id = None;
    different.validate().unwrap();
    assert_eq!(authorization_request(&different.workspace_id, &different, &write(), 10).err(), Some("remote.request_context_changed"));
}

#[test]
fn original_body_receipt_is_bound_without_weakening_generic_successful_mutation_ack() {
    let request = request(&write());
    let body = receipt(&"7".repeat(32));
    let valid = success(&request, &body);
    assert_eq!(authorization_result(&request, response(valid.clone())).unwrap(), body);
    assert_eq!(super::super::session_response(&request, response(valid.clone())).unwrap_err().code(), "remote.idempotency_response_invalid");
    let mut with_ack = valid.clone();
    with_ack.idempotency = Some(IdempotencyResult::new("7".repeat(32), IdempotencyResultOrigin::Executed).unwrap());
    assert!(authorization_result(&request, response(with_ack.clone())).is_ok());
    with_ack.idempotency.as_mut().unwrap().key = "9".repeat(32);
    assert_eq!(authorization_result(&request, response(with_ack)).unwrap_err().code(), "remote.idempotency_response_invalid");
    for field in ["request", "trace", "protocol", "receipt", "kind"] {
        let mut wrong = valid.clone();
        match field {
            "request" => wrong.request_id = "9".repeat(32),
            "trace" => wrong.trace.trace_id = "9".repeat(32),
            "protocol" => wrong.protocol_version.minor += 1,
            "receipt" => wrong.outcome = RemoteResponseOutcome::Succeeded { data: serde_json::to_value(receipt(&"9".repeat(32))).unwrap() },
            "kind" => wrong.outcome = RemoteResponseOutcome::Succeeded { data: serde_json::to_value(ResultBody::OperationReceipt {
                operation_id: "7".repeat(32), receipt: None }).unwrap() },
            _ => unreachable!(),
        }
        assert!(authorization_result(&request, response(wrong)).is_err(), "{field}");
    }
    let mut unrelated = request.clone(); unrelated.operation = "workspace.capability.invoke".into();
    assert!(authorization_result(&unrelated, response(valid.clone())).is_err());
    let mut changed = request.clone(); changed.payload["request"]["mutation"]["display_name"] = "changed".into();
    assert!(authorization_result(&changed, response(valid)).is_err());
}

#[test]
fn fixed_authorization_read_and_preview_results_cannot_cross_workspace_or_operation() {
    let read = request(&Action::Snapshot);
    let snapshot = yichen_contracts::ServerAuthorizationManagementSnapshot { schema_version: 1,
        workspace_id: read.workspace_id.clone(), initialized: true, active: true, local_owner: false,
        groups: vec![], members: vec![], permissions: vec![] };
    let body = ResultBody::Snapshot { snapshot: snapshot.clone() };
    assert!(authorization_result(&read, response(success(&read, &body))).is_ok());
    for field in ["workspace", "local_owner", "schema"] {
        let mut wrong = snapshot.clone();
        match field { "workspace" => wrong.workspace_id = "9".repeat(32), "local_owner" => wrong.local_owner = true,
            "schema" => wrong.schema_version += 1, _ => unreachable!() }
        assert!(authorization_result(&read, response(success(&read, &ResultBody::Snapshot { snapshot: wrong }))).is_err());
    }
    let lookup = request(&Action::OperationReceipt { operation_id: "7".repeat(32) });
    let found = ResultBody::OperationReceipt { operation_id: "7".repeat(32), receipt: None };
    assert_eq!(authorization_result(&lookup, response(success(&lookup, &found))).unwrap(), found);
    let wrong = ResultBody::OperationReceipt { operation_id: "7".repeat(32), receipt: Some(ServerAuthorizationWriteReceipt {
        operation_id: "9".repeat(32), changed: true, members: vec![], group: None }) };
    assert!(authorization_result(&lookup, response(success(&lookup, &wrong))).is_err());
    let preview_request = request(&Action::PreviewOverwrite { group_id: "member".into(), preview_id: "7".repeat(32) });
    let preview = yichen_contracts::ServerAuthorizationOverwritePreview { preview_id: "7".repeat(32), group_id: "member".into(),
        group_revision: 3, template_revision: 2, template: ServerAuthorizationSnapshot::default(), members: vec![] };
    let body = ResultBody::OverwritePreview { preview: preview.clone() };
    assert_eq!(authorization_result(&preview_request, response(success(&preview_request, &body))).unwrap(), body);
    for field in ["group", "preview"] {
        let mut wrong = preview.clone();
        if field == "group" { wrong.group_id = "wrong".into(); } else { wrong.preview_id = "9".repeat(32); }
        assert!(authorization_result(&preview_request, response(success(&preview_request, &ResultBody::OverwritePreview { preview: wrong }))).is_err());
    }
}

#[test]
fn only_bound_original_rejections_are_specific_after_an_authorization_send() {
    let request = request(&write());
    let mut failure = ErrorEnvelope::new("server.authorization_denied", ErrorCategory::Authorization,
        "error.server.authorization_denied", Retryability::Never, ErrorSeverity::Error, request.trace.trace_id.clone()).unwrap();
    let bound = authorization_result(&request, RemoteWireResponse::Failure { error: Box::new(failure.clone()) });
    assert_eq!(authorization_mutation_result(bound).unwrap_err().code(), "server.authorization_denied");
    failure.trace_id = "9".repeat(32);
    let unbound = authorization_result(&request, RemoteWireResponse::Failure { error: Box::new(failure) });
    assert_eq!(authorization_mutation_result(unbound).unwrap_err().code(), "remote.mutation_effect_uncertain");
    for code in ["server.authorization_denied", "remote.request_send_failed", "remote.response_receive_failed",
        "remote.response_invalid", "remote.request_context_changed", "client.storage_unavailable"] {
        assert_eq!(authorization_mutation_result::<()>(Err(code.into())).unwrap_err().code(), "remote.mutation_effect_uncertain");
    }
}
