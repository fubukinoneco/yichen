use serde::Serialize;
use serde_json::Value;
use yichen_contracts::{
    ContractValidationError, ErrorCategory, ErrorEnvelope, PlanningArchiveRequest,
    PlanningCalendarListRequest, PlanningEventCreateRequest, PlanningEventUpdateRequest,
    PlanningInspectRequest, PlanningItemGetRequest, PlanningItemDeleteRequest, PlanningItemsListRequest,
    PlanningLocalTimeResolveRequest, PlanningOperationGetRequest, PlanningRestoreRequest,
    PlanningTaskCompleteRequest, PlanningTaskCreateRequest, PlanningTaskUpdateRequest, PlanningTaskTreeGetRequest,
    Retryability,
};
use yichen_planning::{PlanningScope, PostgresPlanningService};

use super::error;

pub(super) enum Request {
    Extended(super::extended_dispatch::Request),
    Inspect(PlanningInspectRequest),
    CalendarList(PlanningCalendarListRequest),
    ItemsList(PlanningItemsListRequest),
    ItemGet(PlanningItemGetRequest),
    TaskTreeGet(PlanningTaskTreeGetRequest),
    ItemDelete(PlanningItemDeleteRequest),
    OperationGet(PlanningOperationGetRequest),
    EventCreate(PlanningEventCreateRequest),
    EventUpdate(PlanningEventUpdateRequest),
    TaskCreate(PlanningTaskCreateRequest),
    TaskUpdate(PlanningTaskUpdateRequest),
    TaskComplete(PlanningTaskCompleteRequest),
    Archive(PlanningArchiveRequest),
    Restore(PlanningRestoreRequest),
    LocalTime(PlanningLocalTimeResolveRequest),
}

pub(super) struct ResultData {
    pub data: Value,
    pub change_cursor: Option<u64>,
}

impl Request {
    pub fn parse(operation: &str, payload: Value, trace_id: &str) -> Result<Self, ErrorEnvelope> {
        // Host identity is never a caller-selected field, including in TypeScript-enabled builds.
        for field in [
            "owner_id",
            "owner_person_id",
            "workspace_id",
            "actor_id",
            "native_principal_id",
            "actor_external_id",
        ] {
            if payload.get(field).is_some() {
                return Err(error::request_invalid(trace_id, field));
            }
        }
        let task_fields: Option<&[&str]> = match operation {
            "planning.task.create" => Some(&[
                "mutation_id",
                "title",
                "body",
                "notes",
                "parent_task_id",
                "task_date",
            ]),
            "planning.task.update" => Some(&[
                "mutation_id",
                "precondition",
                "title",
                "body",
                "notes",
                "parent_task_id",
                "task_date",
            ]),
            "planning.task.complete" => Some(&["mutation_id", "precondition", "completed"]),
            _ => None,
        };
        if let (Some(allowed), Some(object)) = (task_fields, payload.as_object()) {
            if let Some(field) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
                return Err(error::request_invalid(trace_id, field));
            }
        }
        let request = match operation {
            "planning.inspect" => serde_json::from_value(payload).map(Self::Inspect),
            "planning.calendar.list" => serde_json::from_value(payload).map(Self::CalendarList),
            "planning.items.list" => serde_json::from_value(payload).map(Self::ItemsList),
            "planning.item.get" => serde_json::from_value(payload).map(Self::ItemGet),
            "planning.task.tree.get" => serde_json::from_value(payload).map(Self::TaskTreeGet),
            "planning.item.delete" => serde_json::from_value(payload).map(Self::ItemDelete),
            "planning.operation.get" => serde_json::from_value(payload).map(Self::OperationGet),
            "planning.event.create" => serde_json::from_value(payload).map(Self::EventCreate),
            "planning.event.update" => serde_json::from_value(payload).map(Self::EventUpdate),
            "planning.task.create" => serde_json::from_value(payload).map(Self::TaskCreate),
            "planning.task.update" => serde_json::from_value(payload).map(Self::TaskUpdate),
            "planning.task.complete" => serde_json::from_value(payload).map(Self::TaskComplete),
            "planning.archive" => serde_json::from_value(payload).map(Self::Archive),
            "planning.restore" => serde_json::from_value(payload).map(Self::Restore),
            "planning.local_time.resolve" => serde_json::from_value(payload).map(Self::LocalTime),
            operation if super::COMMAND_OPERATIONS.contains(&operation) => {
                return super::extended_dispatch::Request::parse(operation, payload, trace_id)
                    .and_then(|request| {
                        request
                            .validate()
                            .map_err(|failure| error::domain(trace_id, failure.into()))?;
                        Ok(Self::Extended(request))
                    });
            }
            _ => {
                return Err(error::envelope(
                    trace_id,
                    "ipc.unknown_command",
                    ErrorCategory::Validation,
                    Retryability::Never,
                ));
            }
        }
        .map_err(|_| error::request_invalid(trace_id, "payload"))?;
        request
            .validate()
            .map_err(|failure| error::domain(trace_id, failure.into()))?;
        Ok(request)
    }

    fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Extended(value) => value.validate(),
            Self::Inspect(value) => value.validate(),
            Self::CalendarList(value) => value.validate(),
            Self::ItemsList(value) => value.validate(),
            Self::ItemGet(value) => value.validate(),
            Self::TaskTreeGet(value) => value.validate(),
            Self::ItemDelete(value) => value.validate(),
            Self::OperationGet(value) => value.validate(),
            Self::EventCreate(value) => value.validate(),
            Self::EventUpdate(value) => value.validate(),
            Self::TaskCreate(value) => value.validate(),
            Self::TaskUpdate(value) => value.validate(),
            Self::TaskComplete(value) => value.validate(),
            Self::Archive(value) => value.validate(),
            Self::Restore(value) => value.validate(),
            Self::LocalTime(value) => value.validate(),
        }
    }

    pub fn pure(&self) -> bool {
        matches!(self, Self::LocalTime(_)) || matches!(self, Self::Extended(value) if value.pure())
    }

    pub fn local_time(self, trace_id: &str) -> Result<Value, ErrorEnvelope> {
        if let Self::Extended(value) = self {
            return value.execute_pure(trace_id);
        }
        let Self::LocalTime(request) = self else {
            return Err(error::request_invalid(trace_id, "operation"));
        };
        project(
            yichen_planning::resolve_local_time(request)
                .map_err(|failure| error::domain(trace_id, failure))?,
            trace_id,
        )
    }

    pub fn execute(
        self,
        service: &PostgresPlanningService,
        scope: &PlanningScope,
        trace_id: &str,
    ) -> Result<ResultData, ErrorEnvelope> {
        let mutation = match self {
            Self::Extended(value) => return value.execute(service, scope, trace_id),
            Self::Inspect(value) => return read(service.inspect(scope, value), trace_id),
            Self::CalendarList(value) => {
                return read(service.list_calendar(scope, value), trace_id);
            }
            Self::ItemsList(value) => return read(service.list_items(scope, value), trace_id),
            Self::ItemGet(value) => return read(service.get(scope, value), trace_id),
            Self::TaskTreeGet(value) => return read(service.task_tree_get(scope, value), trace_id),
            Self::OperationGet(value) => return read(service.operation(scope, value), trace_id),
            Self::LocalTime(_) => return Err(error::request_invalid(trace_id, "operation")),
            request => request,
        };
        let now = crate::ipc::unix_time_ms().map_err(|failure| error::host(trace_id, failure))?;
        let result = match mutation {
            Self::EventCreate(value) => service.create_event(scope, now, value),
            Self::EventUpdate(value) => service.update_event(scope, now, value),
            Self::TaskCreate(value) => service.create_task(scope, now, value),
            Self::TaskUpdate(value) => service.update_task(scope, now, value),
            Self::TaskComplete(value) => service.complete_task(scope, now, value),
            Self::Archive(value) => service.archive(scope, now, value),
            Self::Restore(value) => service.restore(scope, now, value),
            Self::ItemDelete(value) => service.delete_item(scope, now, value),
            _ => return Err(error::request_invalid(trace_id, "operation")),
        }
        .map_err(|failure| error::domain(trace_id, failure))?;
        Ok(ResultData {
            change_cursor: Some(result.receipt.change_cursor),
            data: project(result, trace_id)?,
        })
    }
}

pub(super) fn project<T: Serialize>(data: T, trace_id: &str) -> Result<Value, ErrorEnvelope> {
    serde_json::to_value(data).map_err(|_| {
        error::envelope(
            trace_id,
            "planning.storage_integrity",
            ErrorCategory::Integrity,
            Retryability::Never,
        )
    })
}

pub(super) fn read<T: Serialize>(
    result: Result<T, yichen_planning::PlanningError>,
    trace_id: &str,
) -> Result<ResultData, ErrorEnvelope> {
    Ok(ResultData {
        data: project(
            result.map_err(|failure| error::domain(trace_id, failure))?,
            trace_id,
        )?,
        change_cursor: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    const TRACE: &str = "11111111111111111111111111111111";

    #[test]
    fn dispatch_rejects_model_scope_claims_and_preserves_formal_validation() {
        for key in [
            "owner_id",
            "owner_person_id",
            "workspace_id",
            "actor_id",
            "native_principal_id",
            "actor_external_id",
        ] {
            let mut payload = json!({"mutation_id":"m1","title":"task"});
            payload[key] = json!("forged");
            let error = Request::parse("planning.task.create", payload, TRACE)
                .err()
                .expect("caller cannot select scope");
            error.validate().expect("formal validation error");
            assert_eq!(error.field_errors[0].path, key);
        }
        let error = Request::parse(
            "planning.event.create",
            json!({"mutation_id":"m1","title":"event",
            "schedule":{"kind":"all_day","start_date":"2026-10-01","end_date":"2026-10-01"}}),
            TRACE,
        )
        .err()
        .expect("invalid end");
        error.validate().expect("formal validation error");
        assert_eq!(error.field_errors[0].path, "schedule");
    }

    #[test]
    fn shared_dispatch_accepts_all_ipc_operations_and_explicit_nulls() {
        let range =
            json!({"start_date":"2026-10-01","end_date":"2026-10-08","time_zone":"Asia/Hong_Kong"});
        let schedule = json!({"kind":"all_day","start_date":"2026-10-01","end_date":"2026-10-02"});
        let precondition =
            json!({"target_type":"planning.item","target_id":"pln_1","expected_revision":1});
        let cases = [
            ("planning.inspect", json!({"range":range,"limit":10})),
            (
                "planning.calendar.list",
                json!({"range":range,"page":{"limit":20}}),
            ),
            ("planning.items.list", json!({"page":{"limit":20}})),
            ("planning.item.get", json!({"item_id":"pln_1"})),
            ("planning.operation.get", json!({"mutation_id":"m1"})),
            (
                "planning.event.create",
                json!({"mutation_id":"m1","title":"event","schedule":schedule}),
            ),
            (
                "planning.event.update",
                json!({"mutation_id":"m1","precondition":precondition,"title":"event","notes":"","schedule":schedule}),
            ),
            (
                "planning.task.create",
                json!({"mutation_id":"m1","title":"task"}),
            ),
            (
                "planning.task.update",
                json!({"mutation_id":"m1","precondition":precondition,"title":"task","body":"","notes":"",
                "parent_task_id":null,"task_date":null}),
            ),
            (
                "planning.task.complete",
                json!({"mutation_id":"m1","precondition":precondition,"completed":true}),
            ),
            (
                "planning.archive",
                json!({"mutation_id":"m1","precondition":precondition}),
            ),
            (
                "planning.restore",
                json!({"mutation_id":"m1","precondition":precondition}),
            ),
            (
                "planning.local_time.resolve",
                json!({"local_date_time":"2026-10-01T10:00","time_zone":"Asia/Hong_Kong"}),
            ),
        ];
        for (operation, payload) in cases {
            if let Err(error) = Request::parse(operation, payload, TRACE) {
                panic!("{operation} must decode its formal DTO: {error:?}");
            }
        }
        let missing_nulls = json!({"mutation_id":"m1","precondition":precondition,"title":"task","notes":"","task_status":"todo"});
        assert!(Request::parse("planning.task.update", missing_nulls, TRACE).is_err());
    }

    #[test]
    fn retired_plan_task_schedule_and_state_fields_are_rejected() {
        for operation in [
            "planning.plan.create",
            "planning.plan.update",
            "planning.task.schedule",
        ] {
            let error = Request::parse(operation, json!({}), TRACE)
                .err()
                .expect("removed route");
            assert_eq!(error.code, "ipc.unknown_command");
        }
        for field in [
            "schedule",
            "plan_id",
            "deadline_date",
            "estimated_minutes",
            "task_status",
        ] {
            let mut request = json!({"mutation_id":"create", "title":"Task"});
            request[field] = Value::Null;
            assert_eq!(
                Request::parse("planning.task.create", request, TRACE)
                    .err()
                    .expect("removed field")
                    .code,
                "planning.request_invalid"
            );
        }
    }

    #[test]
    fn local_time_resolution_is_a_pure_dispatch_without_storage_or_identity() {
        let value = Request::parse(
            "planning.local_time.resolve",
            json!({"local_date_time":"2026-10-01T10:00",
            "time_zone":"Asia/Hong_Kong"}),
            TRACE,
        )
        .expect("typed request")
        .local_time(TRACE)
        .expect("resolved time");
        assert_eq!(value["status"], "unique");
        let error = Request::parse(
            "planning.local_time.resolve",
            json!({"local_date_time":"2026-10-01T10:00",
            "time_zone":"private SQL/timezone"}),
            TRACE,
        )
        .err()
        .expect("invalid zone shape");
        assert!(
            !serde_json::to_string(&error)
                .unwrap()
                .contains("private SQL")
        );
    }
}
