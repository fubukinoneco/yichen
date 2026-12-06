use serde_json::json;
use yichen_contracts::*;
use yichen_interconnect::client::{capability_request, ClientError};

use super::*;

fn session() -> RemoteAuthenticatedSession {
    RemoteAuthenticatedSession { schema_version: REMOTE_AUTH_SESSION_SCHEMA_VERSION, session_id: "2".repeat(32),
        kind: RemoteAuthenticatedSessionKind::ServerMember, server_id: Some("3".repeat(32)), workspace_id: "1".repeat(32),
        person_id: "4".repeat(64), device_id: "5".repeat(32), member_id: Some("6".repeat(32)),
        granted_capabilities: vec!["conversation.read".into(), "conversation.write".into(), "forum.write".into()], policy_generation: 1,
        created_at_unix_ms: 1, idle_expires_at_unix_ms: 60_000, expires_at_unix_ms: 60_000 }
}

fn send() -> ConversationMutation {
    ConversationMutation::Send { mutation_id: "7".repeat(32), target: ConversationTarget::PublicRoom {},
        reply_to_message_id: None, body_text: "Synthetic conversation\nexact payload".into() }
}

fn summary() -> ServerConversationThreadSummary {
    ServerConversationThreadSummary { thread_id: "8".repeat(32), kind: ServerConversationThreadKind::PublicRoom,
        display_name: "Public".into(), peer_member_id: None, peer_role_id: None, peer_role_label: None,
        latest_thread_sequence: 2, latest_workspace_event_sequence: 2, last_read_thread_sequence: 0, unread_count: 2,
        last_message_preview: "Synthetic conversation".into(), updated_at_unix_ms: 2 }
}

fn message() -> ServerConversationMessage {
    ServerConversationMessage { message_id: "9".repeat(32), thread_id: "8".repeat(32), author_member_id: "6".repeat(32),
        author_display_name: "Synthetic".into(), author_role_id: "member".into(), author_role_label: "Member".into(),
        author_role_kind: ServerRoleKind::Member, reply_to_message_id: None, body_text: "Synthetic conversation\nexact payload".into(),
        thread_sequence: 2, workspace_event_sequence: 2, created_at_unix_ms: 2 }
}

#[test]
fn strict_conversation_requests_bind_native_session_and_original_mutation_payload() {
    for input in [
        json!({"kind":"send", "mutation_id":"7".repeat(32), "target":{"kind":"public_room", "author_member_id":"6".repeat(32)}, "body_text":"text"}),
        json!({"kind":"send", "mutation_id":"7".repeat(32), "target":{"kind":"public_room"}, "body_text":"text", "session_id":"2".repeat(32)}),
        json!({"kind":"group_manage_dissolve", "thread_id":"8".repeat(32)}),
        json!({"kind":"messages", "thread_id":"8".repeat(32), "effect":"mutation"}),
        json!({"kind":"directory", "path":"private-canary"}),
    ] { assert!(serde_json::from_value::<ConversationMutation>(input.clone()).is_err()
        && serde_json::from_value::<ConversationRead>(input).is_err()); }
    let first = send().invocation(&session(), 1).unwrap();
    assert_eq!(first.idempotency_key.as_deref(), Some("77777777777777777777777777777777"));
    assert_eq!(first.arguments["mutation_id"], first.idempotency_key.as_ref().unwrap().as_str());
    let request = capability_request(&first, &session(), "conversation.write", 1).unwrap();
    let mut later = session(); later.session_id = "a".repeat(32);
    let retry = capability_request(&send().invocation(&later, 2).unwrap(), &later, "conversation.write", 2).unwrap();
    assert_eq!(request.idempotency, retry.idempotency, "new transport authentication does not change the original effect fingerprint");
    later.workspace_id = "b".repeat(32);
    assert!(capability_request(&first, &later, "conversation.write", 2).is_err());
    let mut changed = send(); if let ConversationMutation::Send { body_text, .. } = &mut changed { body_text.push('!'); }
    let changed = capability_request(&changed.invocation(&session(), 2).unwrap(), &session(), "conversation.write", 2).unwrap();
    assert_ne!(request.idempotency.as_ref().unwrap().request_fingerprint, changed.idempotency.as_ref().unwrap().request_fingerprint);
    for read in [ConversationRead::Messages { thread_id: "../outside".into(), before_thread_sequence: None },
        ConversationRead::Messages { thread_id: "8".repeat(32), before_thread_sequence: Some(0) }] {
        assert!(read.invocation(&session(), 1).is_err());
    }
}

#[test]
fn conversation_pages_keep_exact_cursors_scope_and_basic_framework_text() {
    let read = ConversationRead::Messages { thread_id: "8".repeat(32), before_thread_sequence: Some(3) };
    let mut entry = serde_json::to_value(message()).unwrap();
    entry["author_role_id"] = json!("framework"); entry["body_text"] = json!(" ");
    entry["framework_private_canary"] = json!("not_part_of_basic_projection");
    let data = json!({"message_page":{"thread_id":"8".repeat(32), "messages":[entry], "next_before_thread_sequence":2},
        "framework_runs":[{"canary":"not_a_control_port"}]});
    let projected = read.validate_result(&data, &session()).unwrap();
    assert!(!projected.to_string().contains("canary"));
    assert_eq!(projected["message_page"]["messages"][0]["body_text"], " ");
    let mut wrong = data.clone(); wrong["message_page"]["next_before_thread_sequence"] = json!(1);
    assert!(read.validate_result(&wrong, &session()).is_err());
    wrong = data; wrong["message_page"]["thread_id"] = json!("a".repeat(32));
    assert!(read.validate_result(&wrong, &session()).is_err());
    let page = ServerConversationThreadPage { threads: vec![summary()], snapshot_workspace_event_sequence: 2,
        next_before_workspace_event_sequence: Some(2), next_before_thread_id: Some("8".repeat(32)) };
    ConversationRead::Threads { cursor: None }.validate_result(&json!({"thread_page":page}), &session()).unwrap();
    let cursor = ConversationThreadCursor { snapshot_workspace_event_sequence: 3, before_workspace_event_sequence: 3, before_thread_id: "a".repeat(32) };
    assert!(ConversationRead::Threads { cursor: Some(cursor) }.validate_result(&json!({"thread_page":page}), &session()).is_err());
}

#[test]
fn conversation_receipts_reject_wrong_author_target_or_body_and_unknown_is_not_no_effect() {
    let data = json!({"result":ServerConversationMessageSendResult { thread: summary(), message: message() }});
    send().validate_result(&data, &session()).unwrap();
    for (field, value) in [("body_text", json!("other")), ("author_member_id", json!("a".repeat(32)))] {
        let mut wrong = data.clone(); wrong["result"]["message"][field] = value;
        assert!(send().validate_result(&wrong, &session()).is_err());
    }
    let direct = ConversationMutation::Send { mutation_id: "7".repeat(32), target: ConversationTarget::DirectMember { member_id: "a".repeat(32) },
        reply_to_message_id: None, body_text: "Synthetic conversation\nexact payload".into() };
    assert!(direct.validate_result(&data, &session()).is_err());
    let mark = ConversationMutation::Read { mutation_id: "7".repeat(32), thread_id: "8".repeat(32), last_read_thread_sequence: 2 };
    mark.validate_result(&json!({"result":{"thread_id":"8".repeat(32), "last_read_thread_sequence":3}}), &session()).unwrap();
    assert!(mark.validate_result(&json!({"result":{"thread_id":"8".repeat(32), "last_read_thread_sequence":1}}), &session()).is_err());
    for code in ["remote.request_send_failed", "remote.response_invalid", "remote.idempotency_response_invalid", "remote.capability_response_invalid",
        "remote.request_context_changed", "client.state_unavailable"] {
        assert_eq!(crate::capability::mutation_result::<()>(Err(ClientError::from(code))).unwrap_err().code(), "remote.mutation_outcome_unknown");
    }
    assert!(crate::capability::mutation_result(Ok(())).is_ok());
}

#[test]
fn mutation_conflict_requires_verified_remote_never_rejection_not_local_or_network_code() {
    use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability};
    let conflict = ErrorEnvelope::new("remote.idempotency_conflict", ErrorCategory::Conflict,
        "error.remote.idempotency_conflict", Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap();
    let result = crate::capability::mutation_result::<()>(Err(ClientError::Remote(Box::new(conflict.clone()))));
    assert!(matches!(result, Err(ClientError::Remote(error)) if *error == conflict));
    let mut retryable = conflict.clone(); retryable.retryability = Retryability::Manual;
    for error in [ClientError::from("remote.idempotency_conflict"), ClientError::from("remote.request_send_failed"),
        ClientError::from("remote.response_invalid"), ClientError::from("remote.request_context_changed"),
        ClientError::from("client.state_unavailable"), ClientError::Remote(Box::new(retryable))] {
        assert_eq!(crate::capability::mutation_result::<()>(Err(error)).unwrap_err().code(), "remote.mutation_outcome_unknown");
    }
    let other = ErrorEnvelope::new("remote.capability_forbidden", ErrorCategory::Authorization,
        "error.remote.capability_forbidden", Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap();
    assert_eq!(crate::capability::mutation_result::<()>(Err(ClientError::Remote(Box::new(other))))
        .unwrap_err().code(), "remote.mutation_outcome_unknown");
}

#[test]
fn ordinary_forum_mutations_use_original_budget_and_scope_not_owner_or_resources() {
    use crate::ForumMutation;
    for input in [json!({"kind":"delete", "thread_id":"8".repeat(32)}),
        json!({"kind":"reply", "mutation_id":"7".repeat(32), "thread_id":"8".repeat(32), "body_text":"text", "author_member_id":"6".repeat(32)}),
        json!({"kind":"create_thread", "mutation_id":"7".repeat(32), "board_id":"8".repeat(32), "title":"Title", "body_text":"text", "tag_ids":[], "resource_quotes":[]})] {
        assert!(serde_json::from_value::<ForumMutation>(input).is_err());
    }
    let create = ForumMutation::CreateThread { mutation_id: "7".repeat(32), board_id: "8".repeat(32), title: "Title".into(), body_text: "Synthetic post".into(), tag_ids: vec![] };
    let request = create.invocation(&session(), 1).unwrap();
    assert_eq!(request.content_id, "server.forum");
    assert_eq!(request.effect, RemoteRequestEffect::Mutation);
    assert!(request.arguments.get("session").is_none());
    assert!(request.arguments.get("resource_quotes").is_none());
    let too_long = ForumMutation::CreateThread { mutation_id: "7".repeat(32), board_id: "8".repeat(32), title: "x".repeat(SERVER_FORUM_MAX_TITLE_CHARS + 1), body_text: "Synthetic post".into(), tag_ids: vec![] };
    assert!(too_long.invocation(&session(), 1).is_err());
}
