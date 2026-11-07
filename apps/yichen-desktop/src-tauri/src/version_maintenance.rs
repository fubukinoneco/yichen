use std::path::PathBuf;
use std::sync::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_maintenance::{MaintenanceRequest, OwnerValidation, inspect_request, launch_helper,
    new_session_id, read_pending, record_validation};
use yichen_maintenance::manifest::PortableRelease;
use yichen_xingshi_runtime::FormalRuntimeHealth;
use crate::{auth::DesktopIdentityState, beichen::DesktopBeichenState, ipc, postgres::DesktopPostgresState};

pub(crate) fn startup_context(executable: &std::path::Path) -> Result<yichen_maintenance::activation::StartupContext, String> {
    let explicit = std::env::var_os("YICHEN_DATA_ROOT").map(PathBuf::from);
    yichen_maintenance::activation::resolve_startup(executable, explicit.as_deref())
}

pub(crate) fn forward_to_active(context: &yichen_maintenance::activation::StartupContext) -> Result<(), String> {
    std::process::Command::new(context.resource_root.join("yichen.exe"))
        .args(std::env::args_os().skip(1)).current_dir(&context.resource_root)
        .env("YICHEN_DATA_ROOT", &context.data_root).spawn()
        .map_err(|_| "maintenance.active_app_launch_failed")?;
    Ok(())
}

#[derive(Default)]
pub(crate) struct DesktopMaintenanceState(Mutex<Selection>);
#[derive(Default)]
struct Selection { person_id: String, candidate: Option<PathBuf>, backup: Option<PathBuf>, launched: bool }

fn release_projection(release: &PortableRelease) -> Value {
    json!({ "schema_version": release.schema_version, "version": release.version,
        "build_id": release.build_id, "built_at_utc": release.built_at_utc,
        "model_assets": release.model_assets,
        "activation": release.activation,
        "postgres_major_version": release.maintenance.as_ref().map(|support| support.postgres_major_version) })
}

fn validate_formal_owner_read(workspace: &str, health: &FormalRuntimeHealth) -> Result<(), String> {
    if health.workspace_id != workspace {
        return Err("maintenance.owner_scope_mismatch".into());
    }
    if !health.settings_revision.is_some_and(|revision| revision >= 1) {
        return Err("maintenance.xingshi_owner_read_incomplete".into());
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MaintenanceCommand { operation: MaintenanceOperation }

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MaintenanceOperation { Status, SelectPackage, SelectBackup, Prepare, Validate, Rollback }

#[tauri::command]
pub(crate) fn desktop_version_maintenance(
    app: AppHandle, window: WebviewWindow,
    identity: State<'_, DesktopIdentityState>, state: State<'_, DesktopMaintenanceState>,
    request: CommandEnvelope<MaintenanceCommand>,
) -> Result<CommandResponseEnvelope<Value>, String> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "desktop.version_maintenance" { return Err("desktop.invalid_command_name".into()); }
    crate::standard_tasks::require_local_owner_surface(window.label(), &window.url()
        .map_err(|_| "maintenance.local_surface_unavailable")?)?;
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
    let executable = std::env::current_exe().map_err(|_| "maintenance.program_root_unavailable")?;
    let program = executable.parent().ok_or("maintenance.program_root_unavailable")?.to_path_buf();
    let beichen = app.state::<DesktopBeichenState>();
    let data = beichen.data_root().data_root();
    let startup = yichen_maintenance::activation::resolve_startup(&executable, Some(data))?;
    let installation = startup.installation_root;
    let mut selection = state.0.lock().map_err(|_| "maintenance.selection_unavailable")?;
    if selection.person_id != person_id {
        *selection = Selection { person_id: person_id.clone(), ..Selection::default() };
    }
    let result = match request.payload.operation {
        MaintenanceOperation::Status => json!({ "release": PortableRelease::read(&program).ok().as_ref().map(release_projection),
            "program_root": program, "data_root": data, "candidate_root": selection.candidate,
            "backup_root": selection.backup, "installation_root": installation,
            "update_scope": "whole_release_program_only_no_data_migration",
            "pending": read_pending(&installation, data)? }),
        MaintenanceOperation::SelectPackage => {
            if selection.launched { return Err("maintenance.helper_already_prepared".into()); }
            if let Some(folder) = app.dialog().file().set_title("选择安装器准备的完整本地发行载荷").blocking_pick_folder() {
                let path = folder.into_path().map_err(|_| "maintenance.package_path_invalid")?;
                let release = PortableRelease::read(&path)?; release.validate_update_package()?;
                selection.candidate = Some(path.clone()); json!({ "path": path, "release": release_projection(&release) })
            } else { json!({ "cancelled": true }) }
        }
        MaintenanceOperation::SelectBackup => {
            if selection.launched { return Err("maintenance.helper_already_prepared".into()); }
            if let Some(folder) = app.dialog().file().set_title("选择程序与数据冷备份的存放目录").blocking_pick_folder() {
                let path = folder.into_path().map_err(|_| "maintenance.backup_path_invalid")?;
                selection.backup = Some(path.clone()); json!({ "path": path })
            } else { json!({ "cancelled": true }) }
        }
        MaintenanceOperation::Prepare => {
            if selection.launched { return Err("maintenance.helper_already_prepared".into()); }
            let candidate = selection.candidate.clone().ok_or("maintenance.package_required")?;
            let release = PortableRelease::read(&candidate)?;
            let update = MaintenanceRequest { program_root: program, data_root: data.to_path_buf(), candidate_root: candidate,
                installation_root: Some(installation.clone()),
                backup_root: selection.backup.clone().ok_or("maintenance.backup_required")?, session_id: new_session_id(),
                expected_build_id: release.build_id.ok_or("maintenance.package_support_declaration_missing")? };
            let preview = inspect_request(&update)?;
            if preview.pending.is_some() { return Err("maintenance.previous_update_unresolved".into()); }
            let launched = launch_helper(&preview.request, false)?;
            selection.launched = true;
            json!({ "waiting_for_controlled_exit": true, "helper": launched })
        }
        MaintenanceOperation::Validate => {
            if read_pending(&installation, data)?.is_none() { return Err("maintenance.no_pending_update".into()); }
            let postgres = app.state::<DesktopPostgresState>();
            if postgres.active_workspace_database_key()?.as_deref() != Some(workspace.as_str()) || !postgres.is_healthy() {
                return Err("maintenance.postgres_owner_not_ready".into());
            }
            let now = ipc::unix_time_ms()?;
            let formal = postgres.xingshi_formal_if_initialized()?;
            let health = formal.runtime_health(&workspace, now).map_err(|_| "maintenance.xingshi_owner_read_failed")?;
            validate_formal_owner_read(&workspace, &health)?;
            beichen.ensure_person_ready(&person_id)?;
            let notebook = beichen.settings_operation(&person_id, "settings.notebook.read", json!({}), &trace)
                .map_err(|_| "maintenance.beichen_owner_read_failed")?;
            if !notebook["rows"].as_array().is_some_and(|rows| rows.len() == 6)
                || notebook["total"] != 6 { return Err("maintenance.beichen_owner_read_incomplete".into()); }
            // Recheck authentication after owner reads; no content or credential is journaled.
            if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
                || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace {
                return Err("maintenance.owner_scope_mismatch".into());
            }
            json!({ "journal": record_validation(&program, data, OwnerValidation { person_id,
                workspace_database_key: workspace, postgres_read_ok: true, xingshi_formal_read_ok: true,
                beichen_notebook_read_ok: true, checked_at_ms: now })? })
        }
        MaintenanceOperation::Rollback => {
            let journal = read_pending(&installation, data)?.ok_or("maintenance.no_pending_update")?;
            json!({ "waiting_for_controlled_exit": true, "helper": launch_helper(&journal.request, true)? })
        }
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable".into())
}

#[cfg(test)]
mod tests {
    use super::{MaintenanceCommand, validate_formal_owner_read};
    use serde_json::json;
    use yichen_xingshi_runtime::FormalRuntimeHealth;

    #[test]
    fn maintenance_facade_accepts_only_finite_operations_without_frontend_paths() {
        for operation in ["status", "select_package", "select_backup", "prepare", "validate", "rollback"] {
            assert!(serde_json::from_value::<MaintenanceCommand>(json!({"operation":operation})).is_ok());
            assert!(serde_json::from_value::<MaintenanceCommand>(json!({"operation":operation, "data_root":"C:/arbitrary"})).is_err());
        }
        assert!(serde_json::from_value::<MaintenanceCommand>(json!({"operation":"download"})).is_err());
    }

    #[test]
    fn maintenance_validation_requires_initialized_settings_from_the_authenticated_owner_read() {
        let mut health = FormalRuntimeHealth {
            workspace_id: "owner-workspace".into(), settings_revision: None,
            pending_runs: 0, running_runs: 0, blocked_runs: 0, failed_runs: 0,
            oldest_active_updated_at_unix_ms: None, observed_at_unix_ms: 1,
        };
        assert_eq!(validate_formal_owner_read("owner-workspace", &health),
            Err("maintenance.xingshi_owner_read_incomplete".into()));
        health.settings_revision = Some(0);
        assert!(validate_formal_owner_read("owner-workspace", &health).is_err());
        health.settings_revision = Some(1);
        assert!(validate_formal_owner_read("owner-workspace", &health).is_ok());
        assert_eq!(validate_formal_owner_read("other-workspace", &health),
            Err("maintenance.owner_scope_mismatch".into()));
    }
}
