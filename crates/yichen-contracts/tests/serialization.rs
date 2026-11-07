use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, EventEnvelope, PageEnvelope, PageRequest, Retryability, SafeValue, TaskEnvelope,
    TaskProgress, TaskState, TraceContext,
};

const ERROR_CATEGORY_FIXTURE: &str = include_str!("../../../tests/contracts/error_categories.json");
const TRACE_ID: &str = "0123456789abcdef0123456789abcdef";
const SPAN_ID: &str = "0123456789abcdef";

fn trace() -> TraceContext {
    TraceContext::root(TRACE_ID, SPAN_ID).expect("valid test trace")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ExamplePayload {
    workspace_id: String,
}

#[test]
fn command_and_response_have_stable_tagged_shapes() {
    let command = CommandEnvelope::new(
        trace(),
        "command-01",
        "workspace.open",
        ExamplePayload {
            workspace_id: "workspace-01".into(),
        },
    )
    .expect("valid command");

    assert_eq!(
        serde_json::to_value(&command).expect("serialize command"),
        json!({
            "protocol_version": {"major": 0, "minor": 1},
            "trace": {"trace_id": TRACE_ID, "span_id": SPAN_ID},
            "command_id": "command-01",
            "command": "workspace.open",
            "payload": {"workspace_id": "workspace-01"}
        })
    );

    let response = CommandResponseEnvelope::succeeded(trace(), "command-01", "opened")
        .expect("valid response");
    assert_eq!(
        serde_json::to_value(&response).expect("serialize response"),
        json!({
            "protocol_version": {"major": 0, "minor": 1},
            "trace": {"trace_id": TRACE_ID, "span_id": SPAN_ID},
            "command_id": "command-01",
            "outcome": {"status": "succeeded", "data": "opened"}
        })
    );

    let decoded: CommandResponseEnvelope<String> = serde_json::from_value(
        serde_json::to_value(response).expect("serialize response for round trip"),
    )
    .expect("deserialize response");
    assert!(matches!(decoded.outcome, CommandOutcome::Succeeded { .. }));
}

#[test]
fn deserialized_envelopes_must_pass_explicit_validation() {
    let command: CommandEnvelope<serde_json::Value> = serde_json::from_value(json!({
        "protocol_version": {"major": 0, "minor": 1},
        "trace": {"trace_id": TRACE_ID, "span_id": SPAN_ID},
        "command_id": "contains whitespace",
        "command": "Workspace.Open",
        "payload": {}
    }))
    .expect("shape can be decoded before boundary validation");

    assert!(command.validate().is_err());
}

#[test]
fn event_and_page_envelopes_are_round_trip_safe() {
    let event = EventEnvelope::new(
        trace(),
        "event-01",
        "workspace.opened",
        7,
        1_782_596_783_000,
        ExamplePayload {
            workspace_id: "workspace-01".into(),
        },
    )
    .expect("valid event");
    let event_json = serde_json::to_string(&event).expect("serialize event");
    let decoded: EventEnvelope<ExamplePayload> =
        serde_json::from_str(&event_json).expect("deserialize event");
    assert_eq!(decoded, event);

    let request = PageRequest::new(Some("cursor-01".into()), 50).expect("valid page request");
    assert_eq!(
        serde_json::to_value(request).expect("serialize request"),
        json!({"cursor": "cursor-01", "limit": 50})
    );

    let page = PageEnvelope::new(vec!["one", "two"], Some("cursor-02".into()));
    assert_eq!(
        serde_json::to_value(page).expect("serialize page"),
        json!({
            "protocol_version": {"major": 0, "minor": 1},
            "items": ["one", "two"],
            "next_cursor": "cursor-02"
        })
    );
}

#[test]
fn error_envelope_only_accepts_structured_safe_parameters() {
    let mut error = ErrorEnvelope::new(
        "workspace.session_expired",
        ErrorCategory::Authentication,
        "error.workspace.session_expired",
        Retryability::Manual,
        ErrorSeverity::Warning,
        TRACE_ID,
    )
    .expect("valid error");
    error.safe_params = BTreeMap::from([
        ("workspace_name".into(), SafeValue::String("Family".into())),
        ("can_retry".into(), SafeValue::Boolean(true)),
    ]);
    error
        .suggested_actions
        .push("session.reauthenticate".into());

    assert_eq!(
        serde_json::to_value(error).expect("serialize error"),
        json!({
            "code": "workspace.session_expired",
            "category": "authentication",
            "message_key": "error.workspace.session_expired",
            "safe_params": {"can_retry": true, "workspace_name": "Family"},
            "retryability": "manual",
            "severity": "warning",
            "trace_id": TRACE_ID,
            "suggested_actions": ["session.reauthenticate"]
        })
    );
}

#[test]
fn task_envelope_requires_terminal_payload_consistency() {
    let mut task = TaskEnvelope::new(trace(), "task-01", "resource.scan", TaskState::Running)
        .expect("valid task");
    task.progress = Some(
        TaskProgress::new(4, Some(10), Some("task.resource.scan.running".into()))
            .expect("valid progress"),
    );
    task.validate().expect("running task is consistent");

    task.state = TaskState::Succeeded;
    task.result = Some("resource-01");
    task.validate().expect("successful task is consistent");

    assert_eq!(
        serde_json::to_value(task).expect("serialize task"),
        json!({
            "protocol_version": {"major": 0, "minor": 1},
            "trace": {"trace_id": TRACE_ID, "span_id": SPAN_ID},
            "task_id": "task-01",
            "task": "resource.scan",
            "state": "succeeded",
            "progress": {
                "completed_units": 4,
                "total_units": 10,
                "message_key": "task.resource.scan.running"
            },
            "result": "resource-01"
        })
    );
}

#[test]
fn cross_language_error_fixture_covers_and_validates_all_categories() {
    let errors: Vec<ErrorEnvelope> =
        serde_json::from_str(ERROR_CATEGORY_FIXTURE).expect("decode shared error fixture");
    let categories = errors
        .iter()
        .map(|error| format!("{:?}", error.category))
        .collect::<std::collections::BTreeSet<_>>();

    assert_eq!(errors.len(), 10);
    assert_eq!(categories.len(), 10);
    for error in errors {
        error.validate().expect("shared error must be valid");
    }
}

#[test]
fn failed_response_rejects_a_different_error_trace() {
    let error = ErrorEnvelope::new(
        "system.internal",
        ErrorCategory::Internal,
        "error.system.internal",
        Retryability::Never,
        ErrorSeverity::Error,
        "fedcba9876543210fedcba9876543210",
    )
    .expect("valid error");

    let response = CommandResponseEnvelope::<String>::failed(trace(), "command-01", error);
    assert!(response.is_err());
}
