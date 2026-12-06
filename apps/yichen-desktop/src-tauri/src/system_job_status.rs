use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    BeichenLlmRoleStatus, BeichenLlmRoleStatusRequest, CommandEnvelope, CommandResponseEnvelope,
    LlmWorkbenchDefaultRouteAvailability, LlmWorkbenchDefaultRouteSnapshot,
    LlmWorkbenchDefaultRouteSnapshotRequest, LlmWorkbenchRoleSnapshot, SystemActivityReadError,
    SystemActivitySnapshot, SystemActivitySnapshotRequest, SystemActivitySource, TraceContext,
};

use crate::auth::DesktopIdentityState;
use crate::ipc;
use crate::llm_workbench::DesktopLlmWorkbenchState;

const WORKBENCH_DEFAULT_ROUTE_COMMAND: &str = "system_job_status.workbench_default_route";
const ACTIVITY_SNAPSHOT_COMMAND: &str = "system_job_status.activity_snapshot";
const BEICHEN_STATUS_COMMAND: &str = "system_job_status.beichen";
const V2_ROUTE_NAMESPACE: &str = "workbench-v2";
const EXIT_ACTIVITY_RETRY: [Duration; 6] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(350),
    Duration::from_millis(550),
    Duration::from_millis(800),
    Duration::from_millis(1200),
];

pub(crate) fn collect_activity(
    observed_at_unix_ms: u64,
    trace: TraceContext,
    beichen: &crate::beichen::DesktopBeichenState,
    workbench: &DesktopLlmWorkbenchState,
) -> SystemActivitySnapshot {
    collect_activity_with_retry(observed_at_unix_ms, trace, beichen, workbench, &[])
}

pub(crate) fn collect_exit_activity(
    observed_at_unix_ms: u64,
    trace: TraceContext,
    beichen: &crate::beichen::DesktopBeichenState,
    workbench: &DesktopLlmWorkbenchState,
) -> SystemActivitySnapshot {
    collect_activity_with_retry(
        observed_at_unix_ms, trace, beichen, workbench, &EXIT_ACTIVITY_RETRY,
    )
}

fn observe_workbench_activity<T>(
    mut observe: impl FnMut() -> (Option<bool>, Result<T, &'static str>),
    retry: &[Duration],
    mut wait: impl FnMut(Duration),
) -> (Option<bool>, Result<T, &'static str>) {
    let mut observation = observe();
    for &delay in retry {
        if observation.1.as_ref().err() != Some(&"system_activity.workbench_busy") {
            break;
        }
        wait(delay);
        observation = observe();
    }
    observation
}

fn collect_activity_with_retry(
    observed_at_unix_ms: u64,
    trace: TraceContext,
    beichen: &crate::beichen::DesktopBeichenState,
    workbench: &DesktopLlmWorkbenchState,
    retry: &[Duration],
) -> SystemActivitySnapshot {
    let mut snapshot = SystemActivitySnapshot::idle(observed_at_unix_ms);
    snapshot.beichen_running = beichen.activity_service_running();
    match beichen.conversation_activity() {
        Ok(activity) => {
            snapshot.beichen_active_requests = Some(activity.active_requests);
            snapshot.beichen_pending_requests = Some(activity.pending_requests);
        }
        Err(code) => {
            snapshot.beichen_active_requests = None;
            snapshot.beichen_pending_requests = None;
            snapshot.errors.push(SystemActivityReadError {
                source: SystemActivitySource::Beichen,
                code: code.to_owned(),
            });
        }
    }
    let (running, tasks) = observe_workbench_activity(
        || workbench.task_activity(trace.clone()),
        retry,
        std::thread::sleep,
    );
    snapshot.workbench_running = running;
    match tasks {
        Ok((counts, has_more)) => {
            snapshot.workbench_tasks = Some(counts);
            snapshot.workbench_tasks_has_more = has_more;
        }
        Err(code) => {
            snapshot.workbench_tasks = None;
            snapshot.errors.push(SystemActivityReadError {
                source: SystemActivitySource::LlmWorkbench,
                code: code.to_owned(),
            });
        }
    }
    snapshot
}

#[tauri::command]
pub async fn system_job_status_activity_snapshot(
    app: AppHandle,
    request: CommandEnvelope<SystemActivitySnapshotRequest>,
) -> Result<CommandResponseEnvelope<SystemActivitySnapshot>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != ACTIVITY_SNAPSHOT_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = authenticated_scope(&app)?;
        let snapshot = collect_activity(
            ipc::unix_time_ms()?,
            trace.clone(),
            &app.state::<crate::beichen::DesktopBeichenState>(),
            &app.state::<DesktopLlmWorkbenchState>(),
        );
        ensure_scope_current(&app, &scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "system_activity.worker_failed")?
}

#[derive(Debug, Deserialize)]
struct WorkbenchControlSnapshot {
    schema_version: String,
    operation: String,
    model_settings: Option<WorkbenchModelSettings>,
    model_options: Option<WorkbenchModelOptions>,
}

#[derive(Debug, Deserialize)]
struct WorkbenchModelSettings {
    default_main_model_ref: Option<String>,
    role_default_model_refs: HashMap<String, Option<String>>,
}

#[derive(Debug, Deserialize)]
struct WorkbenchModelOptions {
    options: Vec<WorkbenchModelOption>,
}

#[derive(Debug, Deserialize)]
struct WorkbenchModelOption {
    model_option_ref: String,
    selectable: bool,
}

#[tauri::command]
pub async fn system_job_status_workbench_default_route(
    app: AppHandle,
    request: CommandEnvelope<LlmWorkbenchDefaultRouteSnapshotRequest>,
) -> Result<CommandResponseEnvelope<LlmWorkbenchDefaultRouteSnapshot>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != WORKBENCH_DEFAULT_ROUTE_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = authenticated_scope(&app)?;
        let value = app
            .state::<DesktopLlmWorkbenchState>()
            .observe_control_snapshot(&scope.0, trace.clone())?;
        let snapshot = decode_default_route_snapshot(value)?;
        ensure_scope_current(&app, &scope)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "system_job_status.workbench_worker_failed")?
}

fn authenticated_scope(app: &AppHandle) -> Result<(String, String), &'static str> {
    app.state::<DesktopIdentityState>()
        .try_authenticated_scope()?
        .ok_or("identity.authentication_required")
}

fn ensure_scope_current(app: &AppHandle, scope: &(String, String)) -> Result<(), &'static str> {
    if authenticated_scope(app)? != *scope {
        return Err("system_job_status.identity_changed");
    }
    Ok(())
}

#[tauri::command]
pub async fn system_job_status_observe_beichen(
    app: AppHandle,
    request: CommandEnvelope<BeichenLlmRoleStatusRequest>,
) -> Result<CommandResponseEnvelope<BeichenLlmRoleStatus>, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != BEICHEN_STATUS_COMMAND {
        return Err("desktop.invalid_command_name");
    }
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    tauri::async_runtime::spawn_blocking(move || {
        let scope = authenticated_scope(&app)?;
        ensure_personal_beichen_available(&app)?;
        let result = app
            .state::<crate::beichen::DesktopBeichenState>()
            .llm_role_status_observation(&scope.0, &trace)?;
        ensure_scope_current(&app, &scope)?;
        ensure_personal_beichen_available(&app)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
    .await
    .map_err(|_| "system_job_status.beichen_worker_failed")?
}

fn ensure_personal_beichen_available(app: &AppHandle) -> Result<(), &'static str> {
    if app
        .state::<crate::mode::DesktopModeState>()
        .try_personal_beichen_available()?
    {
        Ok(())
    } else {
        Err("beichen.personal_mode_required")
    }
}

fn decode_default_route_snapshot(
    value: serde_json::Value,
) -> Result<LlmWorkbenchDefaultRouteSnapshot, &'static str> {
    let invalid = "system_job_status.workbench_route_unavailable";
    let object = value.as_object().ok_or(invalid)?;
    if !object.contains_key("model_settings") || !object.contains_key("model_options") {
        return Err(invalid);
    }
    let payload: WorkbenchControlSnapshot = serde_json::from_value(value).map_err(|_| invalid)?;
    if payload.schema_version != "2.0" || payload.operation != "llm.control.snapshot.result" {
        return Err(invalid);
    }
    let snapshot = default_route_snapshot(payload);
    snapshot.validate().map_err(|_| invalid)?;
    Ok(snapshot)
}

fn default_route_snapshot(payload: WorkbenchControlSnapshot) -> LlmWorkbenchDefaultRouteSnapshot {
    let selectable = payload
        .model_options
        .map(|catalog| {
            catalog
                .options
                .into_iter()
                .map(|option| (option.model_option_ref, option.selectable))
                .collect::<HashMap<_, _>>()
        })
        .unwrap_or_default();
    let Some(settings) = payload.model_settings else {
        return LlmWorkbenchDefaultRouteSnapshot {
            channel_id: None,
            model_id: None,
            availability: LlmWorkbenchDefaultRouteAvailability::Unconfigured,
            roles: Vec::new(),
        };
    };
    let configured = settings.default_main_model_ref;
    let availability = match configured.as_deref() {
        None => LlmWorkbenchDefaultRouteAvailability::Unconfigured,
        Some(model_ref) if selectable.get(model_ref) == Some(&true) => {
            LlmWorkbenchDefaultRouteAvailability::Ready
        }
        Some(_) => LlmWorkbenchDefaultRouteAvailability::Unavailable,
    };
    let mut roles = Vec::with_capacity(settings.role_default_model_refs.len());
    for (role, operation) in [
        ("chat", "chat"),
        ("vision", "chat"),
        ("embedding", "embedding"),
        ("rerank", "rerank"),
    ] {
        let Some(configured) = settings
            .role_default_model_refs
            .get(role)
            .cloned()
            .flatten()
        else {
            continue;
        };
        let availability = match selectable.get(&configured) {
            Some(true) => LlmWorkbenchDefaultRouteAvailability::Ready,
            _ => LlmWorkbenchDefaultRouteAvailability::Unavailable,
        };
        roles.push(LlmWorkbenchRoleSnapshot {
            role: role.to_owned(),
            operation: operation.to_owned(),
            channel_id: Some(V2_ROUTE_NAMESPACE.to_owned()),
            model_id: Some(configured),
            availability,
        });
    }
    LlmWorkbenchDefaultRouteSnapshot {
        channel_id: configured.as_ref().map(|_| V2_ROUTE_NAMESPACE.to_owned()),
        model_id: configured,
        availability,
        roles,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_observation_waits_for_busy_workbench_then_uses_the_actual_activity() {
        let mut calls = 0;
        let mut waits = Vec::new();
        let actual = observe_workbench_activity(
            || {
                calls += 1;
                if calls <= 2 {
                    (None, Err("system_activity.workbench_busy"))
                } else {
                    (Some(true), Ok(7))
                }
            },
            &EXIT_ACTIVITY_RETRY,
            |delay| waits.push(delay),
        );
        assert_eq!(actual, (Some(true), Ok(7)));
        assert_eq!(waits, EXIT_ACTIVITY_RETRY[..2]);
        assert_eq!(calls, 3);
    }

    #[test]
    fn exit_observation_does_not_infer_idle_from_busy_or_unavailable() {
        for (retry, error, expected_waits) in [
            (&EXIT_ACTIVITY_RETRY[..], "system_activity.workbench_busy", EXIT_ACTIVITY_RETRY.len()),
            (&EXIT_ACTIVITY_RETRY[..], "system_activity.workbench_disconnected", 0),
            (&[][..], "system_activity.workbench_busy", 0),
        ] {
            let mut waits = 0;
            let actual = observe_workbench_activity::<()>(
                || (None, Err(error)),
                retry,
                |_| waits += 1,
            );
            assert_eq!(waits, expected_waits);
            assert_eq!(actual, (None, Err(error)));
        }
    }

    #[test]
    fn projects_ready_and_configured_unavailable_routes_without_secrets() {
        let ready = default_route_snapshot(WorkbenchControlSnapshot {
            schema_version: "2.0".to_owned(),
            operation: "llm.control.snapshot.result".to_owned(),
            model_settings: Some(WorkbenchModelSettings {
                default_main_model_ref: Some("model:primary".to_owned()),
                role_default_model_refs: HashMap::new(),
            }),
            model_options: Some(WorkbenchModelOptions {
                options: vec![WorkbenchModelOption {
                    model_option_ref: "model:primary".to_owned(),
                    selectable: true,
                }],
            }),
        });
        assert_eq!(
            ready.availability,
            LlmWorkbenchDefaultRouteAvailability::Ready
        );

        let unavailable = default_route_snapshot(WorkbenchControlSnapshot {
            schema_version: "2.0".to_owned(),
            operation: "llm.control.snapshot.result".to_owned(),
            model_settings: Some(WorkbenchModelSettings {
                default_main_model_ref: ready.model_id,
                role_default_model_refs: HashMap::new(),
            }),
            model_options: Some(WorkbenchModelOptions { options: vec![] }),
        });
        assert_eq!(
            unavailable.availability,
            LlmWorkbenchDefaultRouteAvailability::Unavailable
        );
    }

    #[test]
    fn default_route_observation_rejects_wrong_protocol_or_absent_model_projection() {
        let valid = serde_json::json!({
            "schema_version": "2.0",
            "operation": "llm.control.snapshot.result",
            "model_settings": null,
            "model_options": null,
        });
        assert_eq!(
            decode_default_route_snapshot(valid.clone())
                .expect("explicit unconfigured projection")
                .availability,
            LlmWorkbenchDefaultRouteAvailability::Unconfigured,
        );
        for invalid in [
            serde_json::json!({}),
            serde_json::json!({"schema_version": "2.0", "operation": "llm.control.snapshot.result"}),
            serde_json::json!({"schema_version": "1.0", "operation": "llm.control.snapshot.result", "model_settings": null, "model_options": null}),
            serde_json::json!({"schema_version": "2.0", "operation": "llm.task.submit.result", "model_settings": null, "model_options": null}),
        ] {
            assert_eq!(
                decode_default_route_snapshot(invalid),
                Err("system_job_status.workbench_route_unavailable")
            );
        }
    }
}
