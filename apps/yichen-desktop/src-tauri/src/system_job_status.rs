use std::collections::HashMap;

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

pub(crate) fn collect_activity(
    observed_at_unix_ms: u64,
    trace: TraceContext,
    beichen: &crate::beichen::DesktopBeichenState,
    workbench: &DesktopLlmWorkbenchState,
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
    let (running, tasks) = workbench.task_activity(trace);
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
