mod dispatch;
mod error;
mod extended_dispatch;
pub(crate) mod tools;

use serde_json::Value;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, PlanningChanged,
    Retryability,
};
use yichen_planning::PlanningScope;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::diagnostics::support_log::{PeriodicSchedulerObserver, SchedulerOperation, process_log};
use crate::postgres::DesktopPostgresState;

const CHANGED_CHANNEL: &str = "planning:changed";
static ARCHIVE_MAINTENANCE_RUNNING: AtomicBool = AtomicBool::new(false);
static ARCHIVE_MAINTENANCE_LAST_MS: AtomicU64 = AtomicU64::new(0);
static ARCHIVE_MAINTENANCE_DIAGNOSTICS: Mutex<PeriodicSchedulerObserver<Option<(String, String)>>> =
    Mutex::new(PeriodicSchedulerObserver::new());

pub(crate) fn maintenance_tick(app: &AppHandle) {
    let Ok(now) = crate::ipc::unix_time_ms() else { return; };
    let previous=ARCHIVE_MAINTENANCE_LAST_MS.load(Ordering::Acquire);
    if now.saturating_sub(previous)<60_000 || ARCHIVE_MAINTENANCE_RUNNING.swap(true,Ordering::AcqRel) { return; }
    ARCHIVE_MAINTENANCE_LAST_MS.store(now,Ordering::Release);
    let app=app.clone();
    // Schedule on the established blocking runtime; never hold up PostgreSQL supervision.
    tauri::async_runtime::spawn_blocking(move || {
        struct Flight;
        impl Drop for Flight {
            fn drop(&mut self) { ARCHIVE_MAINTENANCE_RUNNING.store(false,Ordering::Release); }
        }
        let _flight=Flight;
        let started = Instant::now();
        let mut observed_scope = None;
        let result = (|| -> Result<Option<bool>, &'static str> {
            let identity=app.try_state::<DesktopIdentityState>().ok_or("planning.identity_unavailable")?;
            let Some(captured)=identity.authenticated_interconnect_scope()? else { return Ok(None); };
            observed_scope = Some((captured.epoch.clone(), captured.native.personal_workspace_id.clone()));
            identity.check_interconnect_scope(&captured)?;
            let postgres=app.try_state::<DesktopPostgresState>().ok_or("planning.storage_unavailable")?;
            let service=postgres.planning_for_workspace(captured.profile.workspace_database_key())?;
            identity.check_interconnect_scope(&captured)?;
            let scope=PlanningScope::new(captured.native.personal_workspace_id.clone()).map_err(|_|"planning.scope_invalid")?;
            let today=chrono::Local::now().format("%Y-%m-%d").to_string();
            let observation=service.maintain_archives_observed(&scope,now,&today).map_err(|failure| failure.code())?;
            identity.check_interconnect_scope(&captured)?;
            let Some(observation) = observation else { return Ok(None); };
            if let Some(change_cursor)=observation.change_cursor {
                let _=app.emit(CHANGED_CHANNEL,PlanningChanged {workspace_id:captured.native.personal_workspace_id,change_cursor});
                return Ok(Some(true));
            }
            Ok(Some(false))
        })();
        let observation = ARCHIVE_MAINTENANCE_DIAGNOSTICS.lock()
            .unwrap_or_else(|error| error.into_inner())
            .observe(observed_scope, result.transpose(), Instant::now());
        if let Some(observation) = observation {
            if let Some(log) = process_log() {
                log.record_periodic_scheduler(SchedulerOperation::PlanningArchive, started, observation);
            }
            if let Err(code) = result {
                eprintln!("YICHEN-PLANNING-ARCHIVE-MAINTENANCE-FAILED:{code}");
            }
        }
    });
}

const COMMAND_OPERATIONS: &[&str] = &[
    "planning.inspect",
    "planning.calendar.list",
    "planning.items.list",
    "planning.item.get",
    "planning.task.tree.get",
    "planning.item.delete",
    "planning.operation.get",
    "planning.event.create",
    "planning.event.update",
    "planning.task.create",
    "planning.task.update",
    "planning.task.complete",
    "planning.archive",
    "planning.restore",
    "planning.local_time.resolve",
    "planning.recurrence.set",
    "planning.recurrence.state",
    "planning.recurrence.list",
    "planning.recurrence.preview",
    "planning.occurrence.change",
    "planning.schedule.operation.get",
    "planning.finance.settings.get",
    "planning.finance.settings.update",
    "planning.finance.record.create",
    "planning.finance.record.update",
    "planning.finance.records.list",
    "planning.finance.get",
    "planning.finance.archive",
    "planning.finance.restore",
    "planning.finance.budget.create",
    "planning.finance.budget.update",
    "planning.finance.budgets.list",
    "planning.finance.projection",
    "planning.finance.categories",
    "planning.finance.statistics",
    "planning.finance.operation.get",
];

pub(crate) async fn native_command(
    app: AppHandle,
    request: CommandEnvelope<Value>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let operation = native_operation(&request.command)?;
    handle_command(app, request, operation).await
}

fn native_operation(command: &str) -> Result<&'static str, &'static str> {
    COMMAND_OPERATIONS
        .iter()
        .copied()
        .find(|operation| *operation == command)
        .ok_or("desktop.invalid_command_name")
}

pub(crate) fn unavailable_error(trace_id: &str) -> ErrorEnvelope {
    error::host(trace_id, "planning.storage_unavailable")
}

fn check_tool_scope(
    expected: Option<(&str, &str)>,
    owner_id: &str,
    workspace_id: &str,
    trace_id: &str,
) -> Result<(), ErrorEnvelope> {
    if expected.is_some_and(|value| value != (owner_id, workspace_id)) {
        return Err(error::envelope(
            trace_id,
            "planning.scope_mismatch",
            ErrorCategory::Authorization,
            Retryability::Never,
        ));
    }
    Ok(())
}

pub(crate) fn execute(
    app: &AppHandle,
    expected_tool_scope: Option<(&str, &str)>,
    operation: &str,
    payload: Value,
    trace_id: &str,
) -> Result<Value, ErrorEnvelope> {
    let request = dispatch::Request::parse(operation, payload, trace_id)?;
    execute_request(app, expected_tool_scope, request, None, trace_id)
}

fn authenticated_scope(
    app: &AppHandle,
    trace_id: &str,
) -> Result<AuthenticatedInterconnectScope, ErrorEnvelope> {
    app.try_state::<DesktopIdentityState>()
        .ok_or_else(|| unavailable_error(trace_id))?
        .authenticated_interconnect_scope()
        .map_err(|failure| error::host(trace_id, failure))?
        .ok_or_else(|| error::host(trace_id, "identity.authentication_required"))
}

fn execute_request(
    app: &AppHandle,
    expected_tool_scope: Option<(&str, &str)>,
    request: dispatch::Request,
    accepted_scope: Option<AuthenticatedInterconnectScope>,
    trace_id: &str,
) -> Result<Value, ErrorEnvelope> {
    if request.pure() {
        return request.local_time(trace_id);
    }
    let identity = app
        .try_state::<DesktopIdentityState>()
        .ok_or_else(|| unavailable_error(trace_id))?;
    let captured = match accepted_scope {
        Some(scope) => scope,
        None => authenticated_scope(app, trace_id)?,
    };
    identity
        .check_interconnect_scope(&captured)
        .map_err(|failure| error::host(trace_id, failure))?;
    check_tool_scope(
        expected_tool_scope,
        &captured.native.owner_person_id,
        &captured.native.personal_workspace_id,
        trace_id,
    )?;
    let scope = PlanningScope::new(captured.native.personal_workspace_id.clone())
        .map_err(|failure| error::domain(trace_id, failure))?;
    let postgres = app
        .try_state::<DesktopPostgresState>()
        .ok_or_else(|| unavailable_error(trace_id))?;
    let service = postgres.planning_for_workspace(captured.profile.workspace_database_key());
    // Activation waits can invalidate the accepted epoch even when storage acquisition fails.
    identity
        .check_interconnect_scope(&captured)
        .map_err(|failure| error::host(trace_id, failure))?;
    let service = service.map_err(|failure| error::host(trace_id, failure))?;
    // No session/activation guard spans this database call; the accepted owner Arc cannot change.
    let result = request.execute(&service, &scope, trace_id);
    identity
        .check_interconnect_scope(&captured)
        .map_err(|failure| error::host(trace_id, failure))?;
    let result = result?;
    if let Some(change_cursor) = result.change_cursor {
        let _ = app.emit(
            CHANGED_CHANNEL,
            PlanningChanged {
                workspace_id: captured.native.personal_workspace_id.clone(),
                change_cursor,
            },
        );
    }
    identity
        .check_interconnect_scope(&captured)
        .map_err(|failure| error::host(trace_id, failure))?;
    Ok(result.data)
}

async fn handle_command(
    app: AppHandle,
    request: CommandEnvelope<Value>,
    expected: &'static str,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(crate::ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    let trace_id = trace.trace_id.clone();
    // Bind queued IPC to its accepted login epoch before leaving the async entry point.
    let accepted =
        dispatch::Request::parse(expected, request.payload, &trace_id).and_then(|typed| {
            let scope = if typed.pure() {
                None
            } else {
                Some(authenticated_scope(&app, &trace_id)?)
            };
            Ok((typed, scope))
        });
    let result = match accepted {
        Ok((typed, accepted_scope)) => tauri::async_runtime::spawn_blocking(move || {
            execute_request(&app, None, typed, accepted_scope, &trace_id)
        })
        .await
        .unwrap_or_else(|_| Err(unavailable_error(&trace.trace_id))),
        Err(error) => Err(error),
    };
    match result {
        Ok(data) => CommandResponseEnvelope::succeeded(trace, request.command_id, data),
        Err(error) => CommandResponseEnvelope::failed(trace, request.command_id, error),
    }
    .map_err(|_| "desktop.response_envelope_unavailable")
}

macro_rules! command {
    ($name:ident, $operation:literal) => {
        #[tauri::command]
        pub(crate) async fn $name(
            app: AppHandle,
            request: CommandEnvelope<Value>,
        ) -> Result<CommandResponseEnvelope<Value>, &'static str> {
            handle_command(app, request, $operation).await
        }
    };
}

command!(planning_inspect, "planning.inspect");
command!(planning_calendar_list, "planning.calendar.list");
command!(planning_items_list, "planning.items.list");
command!(planning_item_get, "planning.item.get");
command!(planning_task_tree_get, "planning.task.tree.get");
command!(planning_item_delete, "planning.item.delete");
command!(planning_operation_get, "planning.operation.get");
command!(planning_event_create, "planning.event.create");
command!(planning_event_update, "planning.event.update");
command!(planning_task_create, "planning.task.create");
command!(planning_task_update, "planning.task.update");
command!(planning_task_complete, "planning.task.complete");
command!(planning_archive, "planning.archive");
command!(planning_restore, "planning.restore");
command!(planning_local_time_resolve, "planning.local_time.resolve");
command!(planning_recurrence_set, "planning.recurrence.set");
command!(planning_recurrence_state, "planning.recurrence.state");
command!(planning_recurrence_list, "planning.recurrence.list");
command!(planning_recurrence_preview, "planning.recurrence.preview");
command!(planning_occurrence_change, "planning.occurrence.change");
command!(
    planning_schedule_operation_get,
    "planning.schedule.operation.get"
);
command!(
    planning_finance_settings_get,
    "planning.finance.settings.get"
);
command!(
    planning_finance_settings_update,
    "planning.finance.settings.update"
);
command!(
    planning_finance_record_create,
    "planning.finance.record.create"
);
command!(
    planning_finance_record_update,
    "planning.finance.record.update"
);
command!(
    planning_finance_records_list,
    "planning.finance.records.list"
);
command!(planning_finance_get, "planning.finance.get");
command!(planning_finance_archive, "planning.finance.archive");
command!(planning_finance_restore, "planning.finance.restore");
command!(
    planning_finance_budget_create,
    "planning.finance.budget.create"
);
command!(
    planning_finance_budget_update,
    "planning.finance.budget.update"
);
command!(
    planning_finance_budgets_list,
    "planning.finance.budgets.list"
);
command!(planning_finance_projection, "planning.finance.projection");
command!(planning_finance_categories, "planning.finance.categories");
command!(planning_finance_statistics, "planning.finance.statistics");
command!(
    planning_finance_operation_get,
    "planning.finance.operation.get"
);

#[cfg(test)]
mod tests {
    use super::*;
    const TRACE: &str = "11111111111111111111111111111111";

    #[test]
    fn trusted_tool_scope_matches_owner_and_workspace_not_native_principal() {
        assert!(
            check_tool_scope(Some(("person", "workspace")), "person", "workspace", TRACE).is_ok()
        );
        for scope in [
            ("native-principal", "workspace"),
            ("person", "other-workspace"),
        ] {
            let error = check_tool_scope(Some(scope), "person", "workspace", TRACE).unwrap_err();
            error.validate().expect("formal authorization error");
            assert_eq!(error.code, "planning.scope_mismatch");
        }
    }

    #[test]
    fn invalid_payload_and_missing_host_have_formal_errors() {
        let invalid =
            dispatch::Request::parse("planning.task.complete", serde_json::json!({}), TRACE)
                .err()
                .expect("invalid request");
        invalid.validate().expect("formal validation error");
        assert_eq!(invalid.field_errors[0].path, "payload");
        unavailable_error(TRACE)
            .validate()
            .expect("formal host error");
    }

    #[test]
    fn native_entry_accepts_only_unique_canonical_planning_commands() {
        let mut unique = std::collections::BTreeSet::new();
        for operation in COMMAND_OPERATIONS {
            assert!(
                unique.insert(*operation),
                "duplicate native operation: {operation}"
            );
            assert_eq!(native_operation(operation), Ok(*operation));
        }
        for invalid in [
            "identity.login",
            "planning.reminder.create",
            "planning.reminder.update",
            "planning.reminder.list",
            "planning.reminder.dismiss",
            "planning.reminder.snooze",
            "planning.reminder.missed.ack",
            "planning.reminder.claim",
            "planning.finance.sql",
            "planning.finance.purchase.create",
            "planning.finance.purchase.update",
            "planning.finance.purchase.settle",
            "planning.finance.purchases.list",
            "yichen.planning.finance.record.create",
        ] {
            assert_eq!(
                native_operation(invalid),
                Err("desktop.invalid_command_name")
            );
        }
    }
}
