use serde::Deserialize;
use serde_json::Value;
use yichen_contracts::{
    ContractValidationError, ErrorEnvelope, PlanningBudgetCreateRequest,
    PlanningBudgetUpdateRequest, PlanningBudgetsListRequest, PlanningFinanceArchiveRequest,
    PlanningFinanceGetRequest, PlanningFinanceRecordCreateRequest,
    PlanningFinanceRecordUpdateRequest, PlanningFinanceRecordsListRequest,
    PlanningFinanceRestoreRequest, PlanningFinanceSettingsUpdateRequest,
    PlanningFinanceStatisticsRequest, PlanningOccurrenceChangeRequest, PlanningOperationGetRequest,
    PlanningFinanceProjectionRequest, PlanningFinanceCategoriesRequest,
    PlanningRecurrenceListRequest, PlanningRecurrencePreviewRequest,
    PlanningRecurrenceSetRequest, PlanningRecurrenceStateRequest,
};
use yichen_planning::{PlanningScope, PostgresPlanningService};

use super::{
    dispatch::{ResultData, project, read},
    error,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Empty {}

#[derive(Deserialize)]
#[serde(tag = "operation", content = "payload")]
pub(super) enum Request {
    #[serde(rename = "planning.recurrence.set")]
    RecurrenceSet(PlanningRecurrenceSetRequest),
    #[serde(rename = "planning.recurrence.state")]
    RecurrenceState(PlanningRecurrenceStateRequest),
    #[serde(rename = "planning.recurrence.list")]
    RecurrenceList(PlanningRecurrenceListRequest),
    #[serde(rename = "planning.recurrence.preview")]
    RecurrencePreview(PlanningRecurrencePreviewRequest),
    #[serde(rename = "planning.occurrence.change")]
    OccurrenceChange(PlanningOccurrenceChangeRequest),
    #[serde(rename = "planning.schedule.operation.get")]
    ScheduleOperation(PlanningOperationGetRequest),
    #[serde(rename = "planning.finance.settings.get")]
    SettingsGet(Empty),
    #[serde(rename = "planning.finance.settings.update")]
    SettingsUpdate(PlanningFinanceSettingsUpdateRequest),
    #[serde(rename = "planning.finance.record.create")]
    RecordCreate(PlanningFinanceRecordCreateRequest),
    #[serde(rename = "planning.finance.record.update")]
    RecordUpdate(PlanningFinanceRecordUpdateRequest),
    #[serde(rename = "planning.finance.records.list")]
    RecordsList(PlanningFinanceRecordsListRequest),
    #[serde(rename = "planning.finance.get")]
    FinanceGet(PlanningFinanceGetRequest),
    #[serde(rename = "planning.finance.archive")]
    FinanceArchive(PlanningFinanceArchiveRequest),
    #[serde(rename = "planning.finance.restore")]
    FinanceRestore(PlanningFinanceRestoreRequest),
    #[serde(rename = "planning.finance.budget.create")]
    BudgetCreate(PlanningBudgetCreateRequest),
    #[serde(rename = "planning.finance.budget.update")]
    BudgetUpdate(PlanningBudgetUpdateRequest),
    #[serde(rename = "planning.finance.budgets.list")]
    BudgetsList(PlanningBudgetsListRequest),
    #[serde(rename = "planning.finance.projection")]
    Projection(PlanningFinanceProjectionRequest),
    #[serde(rename = "planning.finance.categories")]
    Categories(PlanningFinanceCategoriesRequest),
    #[serde(rename = "planning.finance.statistics")]
    Statistics(PlanningFinanceStatisticsRequest),
    #[serde(rename = "planning.finance.operation.get")]
    FinanceOperation(PlanningOperationGetRequest),
}

impl Request {
    pub fn parse(operation: &str, payload: Value, trace_id: &str) -> Result<Self, ErrorEnvelope> {
        serde_json::from_value(serde_json::json!({"operation":operation,"payload":payload}))
            .map_err(|_| error::request_invalid(trace_id, "payload"))
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::RecurrenceSet(v) => v.validate(),
            Self::RecurrenceState(v) => v.validate(),
            Self::RecurrenceList(v) => v.validate(),
            Self::RecurrencePreview(v) => v.validate(),
            Self::OccurrenceChange(v) => v.validate(),
            Self::ScheduleOperation(v) => v.validate(),
            Self::SettingsGet(_) => Ok(()),
            Self::SettingsUpdate(v) => v.validate(),
            Self::RecordCreate(v) => v.validate(),
            Self::RecordUpdate(v) => v.validate(),
            Self::RecordsList(v) => v.validate(),
            Self::FinanceGet(v) => v.validate(),
            Self::FinanceArchive(v) => v.validate(),
            Self::FinanceRestore(v) => v.validate(),
            Self::BudgetCreate(v) => v.validate(),
            Self::BudgetUpdate(v) => v.validate(),
            Self::BudgetsList(v) => v.validate(),
            Self::Projection(v) => v.validate(),
            Self::Categories(v) => v.validate(),
            Self::Statistics(v) => v.validate(),
            Self::FinanceOperation(v) => v.validate(),
        }
    }

    pub fn pure(&self) -> bool {
        matches!(self, Self::RecurrencePreview(_))
    }

    pub fn execute_pure(self, trace_id: &str) -> Result<Value, ErrorEnvelope> {
        match self {
            Self::RecurrencePreview(value) => project(
                yichen_planning::preview_recurrence(value)
                    .map_err(|failure| error::domain(trace_id, failure))?,
                trace_id,
            ),
            _ => Err(error::request_invalid(trace_id, "operation")),
        }
    }

    pub fn execute(
        self,
        service: &PostgresPlanningService,
        scope: &PlanningScope,
        trace_id: &str,
    ) -> Result<ResultData, ErrorEnvelope> {
        let now = crate::ipc::unix_time_ms().map_err(|failure| error::host(trace_id, failure))?;
        macro_rules! write {
            ($call:expr) => {{
                let value = $call.map_err(|failure| error::domain(trace_id, failure))?;
                let change_cursor = Some(value.receipt.change_cursor);
                Ok(ResultData {
                    data: project(value, trace_id)?,
                    change_cursor,
                })
            }};
        }
        match self {
            Self::RecurrenceSet(v) => write!(service.set_recurrence(scope, now, v)),
            Self::RecurrenceState(v) => write!(service.change_recurrence_state(scope, now, v)),
            Self::RecurrenceList(v) => read(service.list_recurrences(scope, v), trace_id),
            Self::OccurrenceChange(v) => write!(service.change_occurrence(scope, now, v)),
            Self::ScheduleOperation(v) => read(service.schedule_operation(scope, v), trace_id),
            Self::SettingsGet(_) => read(service.finance_settings_get(scope), trace_id),
            Self::SettingsUpdate(v) => write!(service.finance_settings_update(scope, now, v)),
            Self::RecordCreate(v) => write!(service.finance_record_create(scope, now, v)),
            Self::RecordUpdate(v) => write!(service.finance_record_update(scope, now, v)),
            Self::RecordsList(v) => read(service.finance_records_list(scope, v), trace_id),
            Self::FinanceGet(v) => read(service.finance_get(scope, v), trace_id),
            Self::FinanceArchive(v) => write!(service.finance_archive(scope, now, v)),
            Self::FinanceRestore(v) => write!(service.finance_restore(scope, now, v)),
            Self::BudgetCreate(v) => write!(service.finance_budget_create(scope, now, v)),
            Self::BudgetUpdate(v) => write!(service.finance_budget_update(scope, now, v)),
            Self::BudgetsList(v) => read(service.finance_budgets_list(scope, v), trace_id),
            Self::Projection(v) => read(service.finance_projection(scope, v), trace_id),
            Self::Categories(v) => read(service.finance_categories(scope, v), trace_id),
            Self::Statistics(v) => read(service.finance_statistics(scope, v), trace_id),
            Self::FinanceOperation(v) => read(service.finance_operation_get(scope, v), trace_id),
            Self::RecurrencePreview(_) => Err(error::request_invalid(trace_id, "operation")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TRACE: &str = "11111111111111111111111111111111";

    fn requests() -> Vec<(&'static str, Value)> {
        let range =
            json!({"start_date":"2026-10-01","end_date":"2026-10-08","time_zone":"Asia/Hong_Kong"});
        let schedule = json!({"kind":"all_day","start_date":"2026-10-01","end_date":"2026-10-02"});
        let rule = json!({"kind":"interval","frequency":"daily","interval":1,"count":3});
        let money = json!({"currency":"USD","amount":"1.25"});
        let record = json!({"target_type":"planning.finance.record","target_id":"record1","expected_revision":1});
        let budget = json!({"target_type":"planning.finance.budget","target_id":"budget1","expected_revision":1});
        vec![
            (
                "planning.recurrence.set",
                json!({"mutation_id":"m1","item_id":"item1","expected_series_revision":null,
                "rule":rule,"anchor_schedule":schedule,"time_zone":"Asia/Hong_Kong"}),
            ),
            (
                "planning.recurrence.state",
                json!({"mutation_id":"m1","series_id":"series1","expected_revision":1,"state":"paused"}),
            ),
            (
                "planning.recurrence.list",
                json!({"range":range,"limit":20}),
            ),
            (
                "planning.recurrence.preview",
                json!({"rule":rule,"anchor_schedule":schedule,"time_zone":"Asia/Hong_Kong","range":range,"limit":20}),
            ),
            (
                "planning.occurrence.change",
                json!({"mutation_id":"m1","series_id":"series1","occurrence_id":"occurrence1",
                "expected_revision":0,"action":"skip","original_schedule":schedule,"schedule":null}),
            ),
            (
                "planning.schedule.operation.get",
                json!({"mutation_id":"m1"}),
            ),
            ("planning.finance.settings.get", json!({})),
            (
                "planning.finance.settings.update",
                json!({"mutation_id":"m1","expected_revision":0,"default_currency":"USD"}),
            ),
            (
                "planning.finance.record.create",
                json!({"mutation_id":"m1","amount":"1.25","time_zone":"Asia/Hong_Kong"}),
            ),
            (
                "planning.finance.record.update",
                json!({"mutation_id":"m1","precondition":record,"money":money,"manual_conversion":null,
                "date":"2026-10-01","direction":"expense","title":"","notes":"","category":null}),
            ),
            (
                "planning.finance.records.list",
                json!({"range":range,"page":{"limit":20}}),
            ),
            (
                "planning.finance.get",
                json!({"kind":"record","entity_id":"record1"}),
            ),
            (
                "planning.finance.archive",
                json!({"mutation_id":"m1","kind":"record","precondition":record}),
            ),
            (
                "planning.finance.restore",
                json!({"mutation_id":"m1","kind":"record","precondition":record}),
            ),
            (
                "planning.finance.budget.create",
                json!({"mutation_id":"m1","title":"budget","period_start_date":"2026-10-01","period_end_date":"2026-11-01","limit":money}),
            ),
            (
                "planning.finance.budget.update",
                json!({"mutation_id":"m1","precondition":budget,"title":"budget","period_start_date":"2026-10-01","period_end_date":"2026-11-01","limit":money,"category":null}),
            ),
            (
                "planning.finance.budgets.list",
                json!({"range":range,"page":{"limit":20}}),
            ),
            ("planning.finance.projection",json!({"filter":{"range":range},"records_page":{"limit":20},"budgets_page":{"limit":20}})),
            ("planning.finance.categories",json!({"limit":20})),
            ("planning.finance.statistics", json!({"range":range})),
            (
                "planning.finance.operation.get",
                json!({"mutation_id":"m1"}),
            ),
        ]
    }

    #[test]
    fn every_extended_native_command_decodes_its_public_dto_and_keeps_scope_host_owned() {
        let mut accepted = std::collections::BTreeSet::new();
        for (operation, payload) in requests() {
            let request = super::super::dispatch::Request::parse(operation, payload.clone(), TRACE)
                .unwrap_or_else(|error| {
                    panic!("{operation} must decode its formal DTO: {error:?}")
                });
            assert!(matches!(
                request,
                super::super::dispatch::Request::Extended(_)
            ));
            assert_eq!(request.pure(), operation == "planning.recurrence.preview");
            accepted.insert(operation);
            for field in [
                "owner_id",
                "owner_person_id",
                "workspace_id",
                "actor_id",
                "native_principal_id",
                "actor_external_id",
            ] {
                let mut forged = payload.clone();
                forged[field] = json!("foreign");
                let error = super::super::dispatch::Request::parse(operation, forged, TRACE)
                    .err()
                    .expect("caller scope must be rejected");
                error.validate().expect("formal validation error");
                assert_eq!(error.field_errors[0].path, field);
            }
        }
        for operation in super::super::COMMAND_OPERATIONS.iter().filter(|operation| {
            [
                "planning.recurrence.",
                "planning.occurrence.",
                "planning.schedule.",
                "planning.finance.",
            ]
            .iter()
            .any(|prefix| operation.starts_with(prefix))
        }) {
            assert!(
                accepted.contains(operation),
                "missing adapter case: {operation}"
            );
        }
    }

    #[test]
    fn recurrence_preview_uses_the_domain_engine_without_identity_or_storage() {
        let (_, payload) = requests()
            .into_iter()
            .find(|(operation, _)| *operation == "planning.recurrence.preview")
            .expect("preview fixture");
        let request =
            super::super::dispatch::Request::parse("planning.recurrence.preview", payload, TRACE)
                .expect("validated preview");
        assert!(request.pure());
        let result = request.local_time(TRACE).expect("pure domain preview");
        let schedules = result["schedules"].as_array().expect("preview schedules");
        assert_eq!(schedules.len(), 3);
        assert_eq!(schedules[2]["start_date"], "2026-10-03");
    }

    #[test]
    fn removed_reminder_commands_are_rejected_before_storage_or_authentication() {
        for suffix in [
            "create",
            "update",
            "list",
            "dismiss",
            "snooze",
            "missed.ack",
            "claim",
        ] {
            let operation = format!("planning.reminder.{suffix}");
            let error = super::super::dispatch::Request::parse(&operation, json!({}), TRACE)
                .err()
                .expect("calendar dates do not expose a notification API");
            error.validate().expect("formal invalid request");
        }
    }

    #[test]
    fn clearing_updates_require_explicit_nulls_and_money_stays_decimal_text() {
        for (operation, field) in [
            ("planning.recurrence.set", "expected_series_revision"),
            ("planning.occurrence.change", "schedule"),
            ("planning.finance.record.update", "manual_conversion"),
        ] {
            let (_, mut payload) = requests()
                .into_iter()
                .find(|(candidate, _)| *candidate == operation)
                .expect("update fixture");
            payload.as_object_mut().expect("object").remove(field);
            assert!(super::super::dispatch::Request::parse(operation, payload, TRACE).is_err());
        }
        let error = super::super::dispatch::Request::parse(
            "planning.finance.record.create",
            json!({"mutation_id":"m1","amount":1.25,"time_zone":"Asia/Hong_Kong"}),
            TRACE,
        )
        .err()
        .expect("binary floats cannot become money facts");
        error.validate().expect("formal validation error");
        assert_eq!(error.field_errors[0].path, "payload");
    }
}
