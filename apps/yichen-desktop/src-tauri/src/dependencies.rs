use serde::Deserialize;
use serde_json::Value;
use tauri::{AppHandle, Manager, WebviewWindow};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_maintenance::managed::{ManagedContext, deps};

use crate::{auth::DesktopIdentityState, beichen::DesktopBeichenState, ipc};

pub(crate) fn capture_startup(installation: &std::path::Path, program: &std::path::Path) -> Option<String> {
    // Unpackaged development starts keep the existing bundled-CPU contract.
    if matches!(program.join("yichen-release-manifest.json").try_exists(), Ok(false)) { return None; }
    let result = ManagedContext::open(installation)
        .and_then(|context| deps::startup_snapshot(&context))
        .and_then(|snapshot| serde_json::to_string(&snapshot)
            .map_err(|_| "maintenance.dependencies.snapshot_invalid".to_owned()));
    Some(match result {
        Ok(value) if value.len() <= 16 * 1024 => value,
        // An invalid optional environment must not block the core application or silently fall back.
        _ => r#"{"schema_version":1,"unavailable":"maintenance.dependencies.startup_snapshot_unavailable"}"#.to_owned(),
    })
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DependencyCommand {
    Cache {},
    Check {},
    Launch { family: DependencyFamily },
}

#[derive(Deserialize)]
pub(crate) enum DependencyFamily {
    #[serde(rename = "cpu")]
    Cpu,
    #[serde(rename = "shared-gpu")]
    SharedGpu,
}

#[tauri::command]
pub(crate) async fn desktop_dependencies(
    app: AppHandle, window: WebviewWindow, request: CommandEnvelope<DependencyCommand>,
) -> Result<CommandResponseEnvelope<Value>, String> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "desktop.dependencies" { return Err("desktop.invalid_command_name".into()); }
    crate::standard_tasks::require_local_owner_surface(window.label(), &window.url()
        .map_err(|_| "maintenance.local_surface_unavailable")?)?;
    let person = app.state::<DesktopIdentityState>().authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        if app.state::<DesktopIdentityState>().authenticated_person_id()?.as_deref() != Some(person.as_str()) {
            return Err("identity.authentication_required".into());
        }
        let executable = std::env::current_exe().map_err(|_| "maintenance.program_root_unavailable")?;
        let beichen = app.state::<DesktopBeichenState>();
        let startup = yichen_maintenance::activation::resolve_startup(
            &executable, Some(beichen.data_root().data_root()))?;
        let context = ManagedContext::open(&startup.installation_root)?;
        let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
        let result = match request.payload {
            DependencyCommand::Cache {} => serde_json::to_value(deps::read_cache(&context)?),
            DependencyCommand::Check {} => serde_json::to_value(deps::check_all_and_cache(&context)?),
            DependencyCommand::Launch { family } => serde_json::to_value(deps::launch_update(&context,
                match family { DependencyFamily::Cpu => "cpu", DependencyFamily::SharedGpu => "shared-gpu" })?),
        }.map_err(|_| "maintenance.dependencies.response_invalid")?;
        if app.state::<DesktopIdentityState>().authenticated_person_id()?.as_deref() != Some(person.as_str()) {
            return Err("identity.authentication_required".into());
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable".into())
    }).await.map_err(|_| "maintenance.dependencies.task_interrupted")?
}

#[cfg(test)]
mod tests {
    use super::DependencyCommand;
    use serde_json::json;

    #[test]
    fn commands_are_finite_without_frontend_paths_or_activation() {
        for value in [json!({"operation":"cache"}), json!({"operation":"check"}),
            json!({"operation":"launch","family":"cpu"}), json!({"operation":"launch","family":"shared-gpu"})] {
            assert!(serde_json::from_value::<DependencyCommand>(value).is_ok());
        }
        for value in [json!({"operation":"cache","path":"C:/other"}),
            json!({"operation":"check","profile":"all"}), json!({"operation":"launch","family":"ocr"}),
            json!({"operation":"activate"}), json!({"operation":"launch","family":"cpu","command":"pip"})] {
            assert!(serde_json::from_value::<DependencyCommand>(value.clone()).is_err(), "unexpectedly accepted {value}");
        }
    }
}
