//! Native-only projection of the existing Workbench Task owner operations.

use std::path::Path;
use std::time::Duration;

use crate::beichen_workbench_delivery::{DeliveryStore, local_task_id_for_call};
use crate::workbench_tools::{BEICHEN_TASK_INSTANCE_ID, delegated_task_cancel_request};
use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(super) const INVALID: &str = "conversation.framework.beichen_headless_task_request_invalid";
const BINDING_NOT_FOUND: &str = "beichen.workbench.binding_not_found";
const BINDING_UNAVAILABLE: &str = "beichen.workbench.delivery_storage_unavailable";
const NOT_ADMITTED: &str = "beichen.workbench.task_not_admitted";
pub(super) const RESTARTED: &str = "llm.workbench.task_interrupted_by_restart";
const DELEGATED_CANCEL: &str = "beichen.llm_workbench.task.cancel";
const PAGE_LIMIT: u8 = 12;
const LIFECYCLES: &[&str] = &[
    "queued",
    "active",
    "waiting_for_beichen",
    "cancelling",
    "finalizing",
    "terminal",
];
const LOOKUP_DISPOSITIONS: &[&str] = &["active", "final", "not_found"];

#[derive(Clone, Copy)]
pub(super) enum Action {
    List,
    Get,
    Cancel,
    Logs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    cursor: Option<String>,
    #[serde(default = "default_limit")]
    limit: u8,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    execution_ref: Option<String>,
    local_task_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    execution_ref: Option<String>,
    local_task_id: Option<String>,
    reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Logs {
    execution_ref: Option<String>,
    local_task_id: Option<String>,
    cursor: Option<String>,
    #[serde(default = "default_limit")]
    limit: u8,
}

fn default_limit() -> u8 {
    8
}

fn hash_ref(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn task_ref(value: &str) -> bool {
    value.strip_prefix("task:").is_some_and(hash_ref)
}

fn cursor(value: &str) -> bool {
    value
        .strip_prefix("cursor:")
        .and_then(|suffix| suffix.split_once(':'))
        .is_some_and(|(scope, position)| hash_ref(scope) && hash_ref(position))
}

fn page_args(limit: u8, page_cursor: Option<&str>) -> bool {
    (1..=PAGE_LIMIT).contains(&limit) && page_cursor.is_none_or(cursor)
}

pub(super) struct LocalDelegations<'a> {
    pub(super) path: &'a Path,
    pub(super) person: &'a str,
    pub(super) workspace: &'a str,
    pub(super) principal: &'a str,
    pub(super) session: &'a str,
}

struct DelegatedCancel {
    call_id: String,
    runtime_instance_ref: String,
}

struct ResolvedTarget {
    execution_ref: String,
    local_task_id: Option<String>,
    delegated_cancel: Option<DelegatedCancel>,
}

impl LocalDelegations<'_> {
    fn resolve(&self, local_task_id: String, cancel: bool) -> Result<ResolvedTarget, &'static str> {
        let stored = |code| {
            if code == BINDING_NOT_FOUND {
                BINDING_NOT_FOUND
            } else {
                BINDING_UNAVAILABLE
            }
        };
        let store =
            DeliveryStore::open_read_only_with_timeout(self.path, Duration::from_millis(120))
                .map_err(stored)?;
        let (binding, execution_ref) = store
            .get_binding_execution(self.person, self.workspace, &local_task_id)
            .map_err(stored)?;
        let context = &binding.trusted_context;
        // A shortcut receipt selects only its original desktop conversation; it is not a grant.
        if binding.person_id != self.person
            || binding.workspace_id != self.workspace
            || binding.local_task_id != local_task_id
            || local_task_id_for_call(&binding.request.call_id).as_deref()
                != Ok(local_task_id.as_str())
            || context["source_adapter"] != "native.interaction.main"
            || context["source_instance_id"] != "native-default"
            || context["actor_external_id"] != self.principal
            || context["session_id"] != self.session
        {
            return Err(BINDING_NOT_FOUND);
        }
        let execution_ref = execution_ref.ok_or(NOT_ADMITTED)?;
        if !task_ref(&execution_ref) {
            return Err(BINDING_UNAVAILABLE);
        }
        let delegated_cancel = if cancel {
            let prepared = store
                .get_prepared_submission(self.person, self.workspace, &local_task_id)
                .map_err(stored)?;
            let runtime_instance_ref = prepared
                .and_then(|submission| submission.runtime_instance_ref)
                .filter(|reference| !reference.is_empty())
                .ok_or(RESTARTED)?;
            Some(DelegatedCancel {
                call_id: binding.request.call_id,
                runtime_instance_ref,
            })
        } else {
            None
        };
        Ok(ResolvedTarget {
            execution_ref,
            local_task_id: Some(local_task_id),
            delegated_cancel,
        })
    }
}

pub(super) struct Request {
    action: Action,
    pub(super) operation: &'static str,
    pub(super) payload: Value,
    target: Option<ResolvedTarget>,
}

impl Request {
    pub(super) fn build(
        action: Action,
        arguments: &Map<String, Value>,
        operation_id: &str,
        delegations: Option<&LocalDelegations<'_>>,
    ) -> Result<Self, &'static str> {
        fn parse<T: for<'de> Deserialize<'de>>(
            arguments: &Map<String, Value>,
        ) -> Result<T, &'static str> {
            serde_json::from_value(Value::Object(arguments.clone())).map_err(|_| INVALID)
        }

        if ["execution_ref", "local_task_id"]
            .iter()
            .any(|key| arguments.get(*key).is_some_and(Value::is_null))
        {
            return Err(INVALID);
        }
        let resolve_target = |execution_ref: Option<String>, local_task_id: Option<String>| match (
            execution_ref,
            local_task_id,
        ) {
            (Some(execution_ref), None) if task_ref(&execution_ref) => Ok(ResolvedTarget {
                execution_ref,
                local_task_id: None,
                delegated_cancel: None,
            }),
            (None, Some(local_task_id)) => {
                let suffix = local_task_id
                    .strip_prefix("batk_")
                    .filter(|suffix| suffix.len() == 32)
                    .ok_or(INVALID)?;
                local_task_id_for_call(&format!("call_{suffix}")).map_err(|_| INVALID)?;
                delegations
                    .ok_or(BINDING_NOT_FOUND)?
                    .resolve(local_task_id, matches!(action, Action::Cancel))
            }
            _ => Err(INVALID),
        };
        let (operation, mut payload, target) = match action {
            Action::List => {
                let Page { cursor, limit } = parse(arguments)?;
                if !page_args(limit, cursor.as_deref()) {
                    return Err(INVALID);
                }
                (
                    "llm.observation.task.list",
                    json!({"cursor":cursor, "limit":limit}),
                    None,
                )
            }
            Action::Get => {
                let Target {
                    execution_ref,
                    local_task_id,
                } = parse(arguments)?;
                let target = resolve_target(execution_ref, local_task_id)?;
                (
                    "llm.observation.task.get",
                    json!({"execution_ref":target.execution_ref}),
                    Some(target),
                )
            }
            Action::Cancel => {
                let Cancel {
                    execution_ref,
                    local_task_id,
                    reason,
                } = parse(arguments)?;
                if !(1..=2048).contains(&reason.chars().count())
                    || reason.trim() != reason
                    || reason.chars().any(char::is_control)
                {
                    return Err(INVALID);
                }
                let target = resolve_target(execution_ref, local_task_id)?;
                if let Some(cancel) = &target.delegated_cancel {
                    let scope = delegations.ok_or(BINDING_NOT_FOUND)?;
                    (
                        DELEGATED_CANCEL,
                        json!({"caller_scope":{"person_id":scope.person,"workspace_id":scope.workspace,
                            "instance_id":BEICHEN_TASK_INSTANCE_ID},
                            "task":delegated_task_cancel_request(&target.execution_ref, &cancel.call_id, &reason)}),
                        Some(target),
                    )
                } else {
                    (
                        "llm.control.task.cancel",
                        json!({"execution_ref":target.execution_ref, "reason":reason,
                        "caller_idempotency_key":format!("beichen-workbench-task-cancel:{operation_id}")}),
                        Some(target),
                    )
                }
            }
            Action::Logs => {
                let Logs {
                    execution_ref,
                    local_task_id,
                    cursor,
                    limit,
                } = parse(arguments)?;
                if !page_args(limit, cursor.as_deref()) {
                    return Err(INVALID);
                }
                let target = resolve_target(execution_ref, local_task_id)?;
                (
                    "llm.observation.task.transcript",
                    json!({"execution_ref":target.execution_ref, "cursor":cursor, "limit":limit}),
                    Some(target),
                )
            }
        };
        if operation != DELEGATED_CANCEL {
            payload["schema_version"] = json!("2.0");
            payload["operation"] = json!(operation);
        }
        Ok(Self {
            action,
            operation,
            payload,
            target,
        })
    }

    pub(super) fn matches_runtime(&self, active_ref: &str) -> bool {
        self.target
            .as_ref()
            .and_then(|target| target.delegated_cancel.as_ref())
            .is_none_or(|cancel| cancel.runtime_instance_ref == active_ref)
    }

    pub(super) fn project(&self, result: &Value) -> Option<Value> {
        let operation = match self.action {
            Action::List => "llm.control.observation.task.list.result",
            Action::Get => "llm.control.observation.task.get.result",
            Action::Cancel if self.operation == DELEGATED_CANCEL => "llm.task.cancel.result",
            Action::Cancel => "llm.control.task.cancel.result",
            Action::Logs => "llm.control.observation.task.transcript.result",
        };
        if result["schema_version"] != "2.0" || result["operation"] != operation {
            return None;
        }
        let execution_ref = self
            .target
            .as_ref()
            .map(|target| target.execution_ref.as_str());
        if execution_ref.is_some() && result["execution_ref"].as_str() != execution_ref {
            return None;
        }
        if self.operation == DELEGATED_CANCEL
            && result["caller_idempotency_key"] != self.payload["task"]["caller_idempotency_key"]
        {
            return None;
        }
        let limit = || self.payload["limit"].as_u64().unwrap_or(0) as usize;
        let mut projected = match self.action {
            Action::List => {
                let tasks = result["tasks"]
                    .as_array()
                    .filter(|rows| rows.len() <= limit())?
                    .iter()
                    .map(task_row)
                    .collect::<Option<Vec<_>>>()?;
                json!({"status":"observed", "tasks":tasks, "next_cursor":next_cursor(result)?})
            }
            Action::Get => {
                let disposition = one_of(&result["disposition"], LOOKUP_DISPOSITIONS)?;
                let task = if disposition == "not_found" {
                    if !result["task"].is_null() || !result["observation"].is_null() {
                        return None;
                    }
                    Value::Null
                } else {
                    if result["task"]["execution_ref"].as_str() != execution_ref {
                        return None;
                    }
                    task_row(&result["task"])?
                };
                let observation = &result["observation"];
                let child_state = if observation.is_null() {
                    Value::Null
                } else {
                    if observation["execution_ref"].as_str() != execution_ref {
                        return None;
                    }
                    json!({"child_assignments":observation["child_assignments"].as_u64()?,
                        "child_results":observation["child_results"].as_u64()?,
                        "cancel_requested":nullable(&observation["cancel_requested"], Value::as_bool)?})
                };
                json!({"status":"observed", "execution_ref":execution_ref, "disposition":disposition,
                    "task":task, "observation":child_state})
            }
            Action::Cancel => {
                let disposition = one_of(
                    &result["disposition"],
                    &[
                        "cancelling",
                        "already_cancelling",
                        "already_terminal",
                        "not_found",
                        "rejected",
                    ],
                )?;
                if self.operation == DELEGATED_CANCEL && disposition == "rejected" {
                    return None;
                }
                json!({"status":"observed", "execution_ref":execution_ref, "disposition":disposition,
                    "lifecycle_state":nullable(&result["lifecycle_state"], |value| one_of(value, LIFECYCLES))?,
                    "replayed":nullable(&result["receipt"], |receipt| receipt["replayed"].as_bool())?})
            }
            Action::Logs => {
                let disposition = one_of(&result["disposition"], LOOKUP_DISPOSITIONS)?;
                let history_state = one_of(
                    &result["history_state"],
                    &["live", "cleaned", "unavailable"],
                )?;
                let rows = result["events"]
                    .as_array()
                    .filter(|rows| rows.len() <= limit())?;
                if (disposition == "not_found" || history_state == "unavailable")
                    && !rows.is_empty()
                {
                    return None;
                }
                let events = rows.iter().map(|event| Some(json!({
                    "sequence":event["sequence"].as_u64()?, "occurred_at_unix_ms":event["occurred_at_unix_ms"].as_u64()?,
                    "kind":one_of(&event["kind"], &["lifecycle", "assistant", "provider", "tool", "child", "error", "terminal", "history"])?,
                    "status":event["status"].as_str().filter(|value| status_tag(value))?,
                }))).collect::<Option<Vec<_>>>()?;
                json!({"status":"observed", "execution_ref":execution_ref, "disposition":disposition,
                    "history_state":history_state, "events":events, "next_cursor":next_cursor(result)?,
                    "reset_required":result["reset_required"].as_bool()?})
            }
        };
        if let Some(local_task_id) = self
            .target
            .as_ref()
            .and_then(|target| target.local_task_id.as_ref())
        {
            projected["local_task_id"] = json!(local_task_id);
        }
        Some(projected)
    }
}

fn nullable<'a, T>(
    value: &'a Value,
    parse: impl FnOnce(&'a Value) -> Option<T>,
) -> Option<Option<T>> {
    if value.is_null() {
        Some(None)
    } else {
        parse(value).map(Some)
    }
}

fn one_of<'a>(value: &'a Value, allowed: &[&str]) -> Option<&'a str> {
    value.as_str().filter(|value| allowed.contains(value))
}

fn next_cursor(result: &Value) -> Option<Option<&str>> {
    nullable(&result["next_cursor"], |value| {
        value.as_str().filter(|value| cursor(value))
    })
}

fn status_tag(value: &str) -> bool {
    value.len() <= 64
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-".contains(&c))
}

fn task_row(task: &Value) -> Option<Value> {
    let name = task["display"]["display_name"].as_str().filter(|value| {
        (1..=160).contains(&value.chars().count()) && !value.chars().any(char::is_control)
    })?;
    Some(json!({
        "execution_ref":task["execution_ref"].as_str().filter(|value| task_ref(value))?,
        "agent_name":name,
        "origin_kind":one_of(&task["origin_kind"], &["workbench_user", "beichen", "module", "component", "legacy_adapter"])?,
        "lifecycle_state":one_of(&task["lifecycle_state"], LIFECYCLES)?,
        "phase":nullable(&task["phase"], |value| one_of(value, &["initializing", "planning", "executing", "reviewing", "reconciling"]))?,
        "terminal_disposition":nullable(&task["terminal_disposition"], |value| one_of(value, &["completed", "failed", "blocked", "cancelled"]))?,
        "created_at_unix_ms":task["created_at_unix_ms"].as_u64()?, "updated_at_unix_ms":task["updated_at_unix_ms"].as_u64()?,
        "finalized_at_unix_ms":nullable(&task["finalized_at_unix_ms"], Value::as_u64)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::beichen_workbench_delivery::{BindingRequest, PreparedSubmission};

    fn reference(hex_digit: &str) -> String {
        format!("task:{}", hex_digit.repeat(64))
    }

    fn request(action: Action, arguments: Value) -> Result<Request, &'static str> {
        Request::build(
            action,
            arguments.as_object().unwrap(),
            &"a".repeat(32),
            None,
        )
    }

    #[test]
    fn accepts_only_task_refs_and_bounded_pages() {
        for bad in [
            json!({"local_task_id":"local-1"}),
            json!({"execution_ref":reference("a"), "local_task_id":format!("batk_{}", "1".repeat(32))}),
            json!({"execution_ref":reference("a"), "local_task_id":null}),
            json!({"execution_ref":"a".repeat(32)}),
            json!({"execution_ref":reference("a"), "owner_id":"somebody"}),
        ] {
            assert!(request(Action::Get, bad).is_err());
        }
        for bad in [
            json!({"limit":0}),
            json!({"limit":13}),
            json!({"cursor":"other-source"}),
        ] {
            assert!(request(Action::List, bad).is_err());
        }
        let list = request(Action::List, json!({})).unwrap();
        assert_eq!(
            list.payload,
            json!({"schema_version":"2.0", "operation":"llm.observation.task.list",
            "limit":8, "cursor":null})
        );
        let cancel = request(
            Action::Cancel,
            json!({"execution_ref":reference("a"), "reason":"Exact reason"}),
        )
        .unwrap();
        assert_eq!(
            cancel.payload["caller_idempotency_key"],
            format!("beichen-workbench-task-cancel:{}", "a".repeat(32))
        );
        assert!(
            request(
                Action::Cancel,
                json!({"execution_ref":reference("a"), "reason":" \n "})
            )
            .is_err()
        );
    }

    #[test]
    fn projects_exact_task_state_without_business_content() {
        let target = reference("a");
        let task = json!({"execution_ref":target, "display":{"display_name":"Atlas", "display_title":"private goal"},
            "origin_kind":"beichen", "lifecycle_state":"active", "phase":"executing", "terminal_disposition":null,
            "created_at_unix_ms":12, "updated_at_unix_ms":15, "finalized_at_unix_ms":null,
            "artifacts":["private artifact"], "task_port_ref":"private port"});
        let list = request(Action::List, json!({"limit":1})).unwrap();
        let mut raw = json!({"schema_version":"2.0", "operation":"llm.control.observation.task.list.result",
            "tasks":[task], "next_cursor":null});
        let safe = list.project(&raw).unwrap();
        assert_eq!(safe["tasks"][0]["agent_name"], "Atlas");
        assert_eq!(safe["tasks"][0]["origin_kind"], "beichen");
        assert!(!safe.to_string().contains("private"));
        raw["tasks"] = json!([task, task]);
        assert!(list.project(&raw).is_none());

        let query = request(Action::Get, json!({"execution_ref":target})).unwrap();
        let mut detail = json!({"schema_version":"2.0", "operation":"llm.control.observation.task.get.result",
            "execution_ref":target, "disposition":"active", "task":task,
            "observation":{"execution_ref":target, "child_assignments":3, "child_results":1,
                           "cancel_requested":false, "budget":"private budget"}});
        let safe = query.project(&detail).unwrap();
        assert_eq!(
            safe["observation"],
            json!({"child_assignments":3, "child_results":1, "cancel_requested":false})
        );
        assert_eq!(safe["task"]["execution_ref"], target);
        assert!(!safe.to_string().contains("private"));
        detail["observation"]["execution_ref"] = json!(reference("b"));
        assert!(query.project(&detail).is_none());
    }

    #[test]
    fn task_logs_return_only_bounded_events_for_the_exact_task() {
        let target = reference("a");
        let logs = request(Action::Logs, json!({"execution_ref":target, "limit":1})).unwrap();
        let cursor = format!("cursor:{}:{}", "a".repeat(64), "b".repeat(64));
        let event = json!({"sequence":3, "occurred_at_unix_ms":100, "kind":"tool", "status":"tool_result",
            "summary":"SECRET original inputs", "facts":[{"key":"path", "value":"SECRET file"}],
            "agent_name":"SECRET other agent"});
        let mut raw = json!({"schema_version":"2.0", "operation":"llm.control.observation.task.transcript.result",
            "execution_ref":target, "disposition":"active", "history_state":"live", "reset_required":false,
            "events":[event], "next_cursor":cursor, "read_failure":{"message":"SECRET raw error"}});
        let safe = logs.project(&raw).unwrap();
        assert_eq!(
            safe["events"],
            json!([{"sequence":3, "occurred_at_unix_ms":100, "kind":"tool", "status":"tool_result"}])
        );
        assert_eq!(safe["next_cursor"], cursor);
        assert!(!safe.to_string().contains("SECRET"));
        raw["history_state"] = json!("unavailable");
        assert!(logs.project(&raw).is_none());
        raw["events"] = json!([]);
        raw["next_cursor"] = Value::Null;
        assert_eq!(logs.project(&raw).unwrap()["history_state"], "unavailable");
        raw["execution_ref"] = json!(reference("b"));
        assert!(logs.project(&raw).is_none());
    }

    #[test]
    fn cancellation_preserves_original_disposition_not_a_fabricated_terminal() {
        let target = reference("a");
        let cancel = request(
            Action::Cancel,
            json!({"execution_ref":target, "reason":"Requested by owner"}),
        )
        .unwrap();
        let mut raw = json!({"schema_version":"2.0", "operation":"llm.control.task.cancel.result",
            "execution_ref":target, "disposition":"cancelling", "lifecycle_state":"cancelling",
            "receipt":{"replayed":true, "domain_receipt_ref":"private receipt"}, "error":null});
        let safe = cancel.project(&raw).unwrap();
        assert_eq!(
            safe,
            json!({"status":"observed", "execution_ref":target,
            "disposition":"cancelling", "lifecycle_state":"cancelling", "replayed":true})
        );
        raw["disposition"] = json!("cancelled");
        assert!(cancel.project(&raw).is_none());
    }

    #[test]
    fn shortcut_receipt_resolves_to_the_exact_observed_task_and_original_cancel_owner() {
        let path = std::env::temp_dir().join(format!(
            "yichen-headless-delivery-{}-{}.sqlite3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut store = DeliveryStore::open(&path).unwrap();
        let scope = LocalDelegations {
            path: &path,
            person: "person",
            workspace: "workspace",
            principal: "native-principal",
            session: "desktop-session",
        };
        let bind = |store: &mut DeliveryStore, digit: &str, source: &str| {
            store.bind(scope.person, scope.workspace, BindingRequest {
                call_id: format!("call_{}", digit.repeat(32)), owner_run_id: "original-run".into(),
                logical_work_thread_ref: json!({"logical_work_thread_id":"original-thread"}),
                task_summary: "Private prompt".into(), display_name: None, business_target_ref: None,
            }, json!({"source_adapter":source, "source_instance_id":"native-default",
                "actor_external_id":scope.principal, "session_id":scope.session})).unwrap()
        };
        let binding = bind(&mut store, "1", "native.interaction.main");
        let foreign = bind(&mut store, "2", "remote-connector");
        let local_task_id = &binding.local_task_id;
        let for_scope = |action, args: Value, scope: &LocalDelegations| {
            Request::build(
                action,
                args.as_object().unwrap(),
                &"f".repeat(32),
                Some(scope),
            )
        };
        let lookup = || json!({"local_task_id":local_task_id});
        assert_eq!(
            for_scope(Action::Get, lookup(), &scope).err(),
            Some(NOT_ADMITTED)
        );
        let original_runtime = "manager:1";
        let prepared = PreparedSubmission {
            runtime_instance_ref: Some(original_runtime.into()),
            sequence_skill_identity: None,
            business_request: json!({}),
            task: json!({}),
            inputs: vec![],
        };
        store
            .save_prepared_submission(scope.person, scope.workspace, local_task_id, &prepared)
            .unwrap();
        let execution_ref = reference("d");
        store
            .record_admission(
                scope.person,
                scope.workspace,
                local_task_id,
                Some(original_runtime),
                &json!({"admitted":true, "execution_ref":execution_ref,
                "caller_idempotency_key":binding.caller_idempotency_key}),
            )
            .unwrap();

        let get = for_scope(Action::Get, lookup(), &scope).unwrap();
        assert_eq!(get.operation, "llm.observation.task.get");
        assert_eq!(get.payload["execution_ref"], execution_ref);
        let logs = for_scope(
            Action::Logs,
            json!({"local_task_id":local_task_id, "limit":1}),
            &scope,
        )
        .unwrap();
        assert_eq!(logs.operation, "llm.observation.task.transcript");
        assert_eq!(logs.payload["execution_ref"], execution_ref);
        assert!(logs.matches_runtime("replacement:1"));
        let logs_result = json!({"schema_version":"2.0", "operation":"llm.control.observation.task.transcript.result",
            "execution_ref":execution_ref, "disposition":"active", "history_state":"live", "reset_required":false,
            "events":[{"sequence":1,"occurred_at_unix_ms":1,"kind":"lifecycle","status":"active"}], "next_cursor":null});
        assert_eq!(
            logs.project(&logs_result).unwrap()["local_task_id"],
            *local_task_id
        );

        let cancel = for_scope(
            Action::Cancel,
            json!({"local_task_id":local_task_id, "reason":"Exact request"}),
            &scope,
        )
        .unwrap();
        assert!(cancel.matches_runtime(original_runtime));
        assert!(!cancel.matches_runtime("manager:2"));
        assert_eq!(cancel.operation, DELEGATED_CANCEL);
        assert_eq!(
            cancel.payload,
            json!({"caller_scope":{"person_id":scope.person,
            "workspace_id":scope.workspace,"instance_id":BEICHEN_TASK_INSTANCE_ID},"task":{
            "schema_version":"2.0","operation":"llm.task.cancel","execution_ref":execution_ref,
            "caller_idempotency_key":format!("beichen-cancel-{}", binding.request.call_id), "reason":"Exact request"}})
        );
        let mut cancelled = json!({"schema_version":"2.0", "operation":"llm.task.cancel.result",
            "caller_idempotency_key":cancel.payload["task"]["caller_idempotency_key"], "execution_ref":execution_ref,
            "disposition":"cancelling", "lifecycle_state":"cancelling", "error":null});
        assert_eq!(
            cancel.project(&cancelled).unwrap(),
            json!({"status":"observed", "local_task_id":local_task_id,
            "execution_ref":execution_ref, "disposition":"cancelling", "lifecycle_state":"cancelling", "replayed":null})
        );
        cancelled["caller_idempotency_key"] = json!("not-original");
        assert!(cancel.project(&cancelled).is_none());

        for other in [
            LocalDelegations {
                session: "different-session",
                ..scope
            },
            LocalDelegations {
                principal: "different-principal",
                ..scope
            },
            LocalDelegations {
                workspace: "different-workspace",
                ..scope
            },
            LocalDelegations {
                person: "different-person",
                ..scope
            },
        ] {
            assert_eq!(
                for_scope(
                    Action::Cancel,
                    json!({"local_task_id":local_task_id, "reason":"Exact request"}),
                    &other
                )
                .err(),
                Some(BINDING_NOT_FOUND)
            );
        }
        assert_eq!(
            for_scope(
                Action::Get,
                json!({"local_task_id":foreign.local_task_id}),
                &scope
            )
            .err(),
            Some(BINDING_NOT_FOUND)
        );
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
}
