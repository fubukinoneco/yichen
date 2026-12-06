use std::path::Path;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope};
use yichen_maintenance::{activation::StartupContext, managed::{ManagedContext, deps}, manifest};

use crate::{auth::DesktopIdentityState, beichen::DesktopBeichenState, ipc};

#[path = "dependency_startup.rs"]
mod startup_capture;
pub(crate) use startup_capture::StartupDependencyCapture;

pub(crate) fn begin_capture_startup(startup: &StartupContext) -> StartupDependencyCapture {
    let startup = startup.clone();
    StartupDependencyCapture::start(move || capture_startup(&startup))
}

pub(crate) fn capture_startup(startup: &StartupContext) -> Option<String> {
    // Only a genuinely unsealed tree may use the development CPU fallback.
    let result = match settings_context(startup) {
        Ok(None) => return None,
        Ok(Some(context)) => Ok(context),
        Err(error) => Err(error),
    }
        .and_then(|context| deps::startup_snapshot(&context))
        .and_then(|snapshot| serde_json::to_string(&snapshot)
            .map_err(|_| "maintenance.dependencies.snapshot_invalid".to_owned()));
    Some(match result {
        Ok(value) if value.len() <= 16 * 1024 => value,
        // An invalid optional environment must not block the core application or silently fall back.
        _ => startup_capture::UNAVAILABLE.to_owned(),
    })
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DependencyCommand {
    Cache {},
    Check {},
    Start {},
    Job {},
    HiyoriStatus {},
    InstallHiyori { terms_accepted: bool },
}

#[derive(Default)]
pub(crate) struct DesktopDependencyJobs {
    updates: Mutex<UpdateState>,
    development_check: Mutex<Option<DevelopmentCheck>>,
}

#[derive(Default)]
struct UpdateState {
    job: Option<(String, deps::UpdateJob)>,
    frozen: bool,
    model_download: bool,
}

struct ModelDownload<'a>(&'a DesktopDependencyJobs);
impl Drop for ModelDownload<'_> {
    fn drop(&mut self) {
        if let Ok(mut updates) = self.0.updates.lock() { updates.model_download = false; }
    }
}

impl DesktopDependencyJobs {
    pub(crate) fn begin_upgrade<T>(&self, launch: impl FnOnce() -> Result<T, &'static str>) -> Result<T, &'static str> {
        let mut updates = self.updates.lock().map_err(|_| "maintenance.dependencies.job_state_unavailable")?;
        if updates.frozen || updates.model_download || updates.job.as_ref().is_some_and(|(_, job)| job.running()) {
            return Err("maintenance.update.dependency_job_running");
        }
        let result = launch()?;
        updates.frozen = true;
        Ok(result)
    }

    fn start(&self, person: &str, context: &ManagedContext) -> Result<deps::UpdateJobView, String> {
        let mut updates = self.updates.lock().map_err(|_| "maintenance.dependencies.job_state_unavailable")?;
        if updates.frozen { return Err("maintenance.dependencies.program_update_in_progress".into()); }
        if updates.model_download { return Err("maintenance.dependencies.install_busy".into()); }
        if let Some((owner, job)) = updates.job.as_ref() {
            if job.running() {
                return if owner == person { job.view() } else { Err("maintenance.dependencies.install_busy".into()) };
            }
            if job.retry_blocked()? {
                return Err(deps::INSTALL_SHUTDOWN_UNCONFIRMED.into());
            }
        }
        let job = deps::UpdateJob::start(context)?;
        let view = job.view()?;
        updates.job = Some((person.to_owned(), job));
        Ok(view)
    }

    fn job(&self, person: &str) -> Result<Option<deps::UpdateJobView>, String> {
        let updates = self.updates.lock().map_err(|_| "maintenance.dependencies.job_state_unavailable")?;
        updates.job.as_ref().filter(|(owner, _)| owner == person).map(|(_, job)| job.view()).transpose()
    }

    fn model_download(&self) -> Result<ModelDownload<'_>, String> {
        let mut state = self.updates.lock().map_err(|_| "maintenance.dependencies.job_state_unavailable")?;
        if state.frozen || state.model_download || state.job.as_ref().is_some_and(|(_, j)| j.running()) {
            return Err("maintenance.dependencies.install_busy".into());
        }
        if let Some((_, job)) = &state.job {
            if job.retry_blocked()? { return Err(deps::INSTALL_SHUTDOWN_UNCONFIRMED.into()); }
        }
        state.model_download = true;
        Ok(ModelDownload(self))
    }

    fn development_view(&self, root: &Path, check: bool) -> Result<Value, String> {
        let mut record = self.development_check.lock().map_err(|_| "maintenance.dependencies.check_state_unavailable")?;
        if check { *record = Some(development_check(root)?); }
        Ok(json!({ "mode": "unsealed", "last_check": *record }))
    }
}

fn settings_context(startup: &StartupContext) -> Result<Option<ManagedContext>, String> {
    let root = &startup.resource_root;
    match std::fs::symlink_metadata(root.join(manifest::RELEASE_MANIFEST)) {
        Ok(_) => {
            let context = ManagedContext::open(&startup.installation_root)?;
            if context.resource_root != *root { return Err("maintenance.managed.active_build_changed".into()); }
            Ok(Some(context))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A damaged release must not be mistaken for an unsealed development build.
            for file in [manifest::HELPER_PATH, "dependency-catalog.json"] {
                match std::fs::symlink_metadata(root.join(file)) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                    _ => return Err("maintenance.dependencies.release_manifest_missing".into()),
                }
            }
            Ok(None)
        }
        Err(_) => Err("maintenance.manifest_unreadable".into()),
    }
}

#[derive(Serialize)]
struct DevelopmentCheck {
    checked_at_ms: u64,
    artifacts: Vec<DevelopmentArtifact>,
}

#[derive(Serialize)]
struct DevelopmentArtifact {
    id: &'static str,
    state: &'static str,
}

fn development_check(root: &Path) -> Result<DevelopmentCheck, String> {
    const MARKERS: &[(&str, &[&str])] = &[
        ("desktop-runtime", &["yichen.exe", "runtime/file-worker/yichen-file-worker.exe"]),
        ("beichen-runtime", &["runtime/beichen-sidecar/beichen-sidecar.exe"]),
        ("workbench-runtime", &["runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe"]),
        ("postgresql-runtime", &["runtime/postgresql/bin/postgres.exe"]),
        ("webview2-runtime", &["runtime/webview2/msedgewebview2.exe", "runtime/webview2/msedge.dll"]),
        ("data-chart-runtime", &["runtime/data-chart/yichen-data-chart-renderer.exe", "runtime/data-chart/node/node.exe"]),
        ("ocr-runtime", &["runtime/ocr-runtime/python-runtime/paddle/__init__.py"]),
        ("sovits-weights", &["runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/official-base/GPT.ckpt",
            "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/official-base/SoVITS.pth"]),
    ];
    let mut artifacts = Vec::with_capacity(MARKERS.len());
    for &(id, paths) in MARKERS {
        let mut state = "present_unverified";
        for relative in paths {
            match std::fs::symlink_metadata(root.join(relative)) {
                Ok(item) if item.is_file() && item.len() != 0 => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => { state = "missing"; break; }
                _ => { state = "unknown"; break; }
            }
        }
        artifacts.push(DevelopmentArtifact { id, state });
    }
    Ok(DevelopmentCheck { checked_at_ms: ipc::unix_time_ms()?, artifacts })
}

#[tauri::command]
pub(crate) async fn desktop_dependencies(
    app: AppHandle, webview: Webview, request: CommandEnvelope<DependencyCommand>,
) -> Result<CommandResponseEnvelope<Value>, String> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "desktop.dependencies" { return Err("desktop.invalid_command_name".into()); }
    crate::standard_tasks::require_local_owner_webview(&webview, "maintenance.local_surface_unavailable")?;
    let person = app.state::<DesktopIdentityState>().authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        if app.state::<DesktopIdentityState>().authenticated_person_id()?.as_deref() != Some(person.as_str()) {
            return Err("identity.authentication_required".into());
        }
        let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
        let jobs = app.state::<DesktopDependencyJobs>();
        let result = if matches!(request.payload, DependencyCommand::Job {}) {
            serde_json::to_value(jobs.job(&person)?).map_err(|_| "maintenance.dependencies.response_invalid")?
        } else {
            let executable = std::env::current_exe().map_err(|_| "maintenance.program_root_unavailable")?;
            let beichen = app.state::<DesktopBeichenState>();
            let startup = yichen_maintenance::activation::resolve_startup(&executable, Some(beichen.data_root().data_root()))?;
            let context = settings_context(&startup)?;
            match (request.payload, context.as_ref()) {
                (DependencyCommand::HiyoriStatus {}, Some(context)) => {
                    yichen_maintenance::optional_avatar_model::require_source_catalog(&context.resource_root)?;
                    Ok(json!({"state": crate::ai_avatar_model_library::optional_dependency::status(&app)?}))
                }
                (DependencyCommand::InstallHiyori { terms_accepted: true }, Some(context)) => {
                    yichen_maintenance::optional_avatar_model::require_source_catalog(&context.resource_root)?;
                    let _permit = jobs.model_download()?;
                    let state = crate::ai_avatar_model_library::optional_dependency::install(&app, || {
                        if app.state::<crate::lifecycle::DesktopLifecycleState>().exit_approved() {
                            return Err("maintenance.dependencies.program_exit_in_progress".into());
                        }
                        if app.state::<DesktopIdentityState>().authenticated_person_id()?.as_deref() != Some(person.as_str()) {
                            return Err("identity.authentication_required".into());
                        }
                        Ok(())
                    })?;
                    Ok(json!({"state": state}))
                }
                (DependencyCommand::InstallHiyori { terms_accepted: false }, _) =>
                    return Err("maintenance.models.terms_required".into()),
                (DependencyCommand::HiyoriStatus {} | DependencyCommand::InstallHiyori { .. }, None) =>
                    return Err("maintenance.dependencies.unsealed_installation".into()),
                (DependencyCommand::Cache {}, Some(context)) => serde_json::to_value(deps::read_cache(context)?),
                (DependencyCommand::Check {}, Some(context)) => serde_json::to_value(deps::check_all_and_cache(context)?),
                (DependencyCommand::Start {}, Some(context)) => {
                    if app.state::<crate::lifecycle::DesktopLifecycleState>().exit_approved() {
                        return Err("maintenance.dependencies.program_exit_in_progress".into());
                    }
                    serde_json::to_value(jobs.start(&person, context)?)
                }
                (DependencyCommand::Cache {}, None) => Ok(jobs.development_view(&startup.resource_root, false)?),
                (DependencyCommand::Check {}, None) => Ok(jobs.development_view(&startup.resource_root, true)?),
                (DependencyCommand::Start {}, None) => return Err("maintenance.dependencies.unsealed_installation".into()),
                (DependencyCommand::Job {}, _) => unreachable!(),
            }.map_err(|_| "maintenance.dependencies.response_invalid")?
        };
        if app.state::<DesktopIdentityState>().authenticated_person_id()?.as_deref() != Some(person.as_str()) {
            return Err("identity.authentication_required".into());
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable".into())
    }).await.map_err(|_| "maintenance.dependencies.task_interrupted")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commands_are_finite_without_frontend_paths_or_activation() {
        for value in [json!({"operation":"cache"}), json!({"operation":"check"}),
            json!({"operation":"start"}), json!({"operation":"job"}), json!({"operation":"hiyori_status"}),
            json!({"operation":"install_hiyori","terms_accepted":true})] {
            assert!(serde_json::from_value::<DependencyCommand>(value).is_ok());
        }
        for value in [json!({"operation":"cache","path":"C:/other"}),
            json!({"operation":"check","profile":"all"}), json!({"operation":"start","family":"ocr"}),
            json!({"operation":"activate"}), json!({"operation":"start","command":"pip"}),
            json!({"operation":"install_hiyori"}), json!({"operation":"install_hiyori","terms_accepted":true,"url":"untrusted"})] {
            assert!(serde_json::from_value::<DependencyCommand>(value.clone()).is_err(), "unexpectedly accepted {value}");
        }
    }

    #[test]
    fn upgrade_fence_is_committed_only_after_success() {
        let jobs = DesktopDependencyJobs::default();
        let download = jobs.model_download().unwrap();
        assert!(jobs.model_download().is_err());
        assert!(jobs.begin_upgrade(|| Ok(42)).is_err());
        drop(download);
        assert_eq!(jobs.begin_upgrade(|| Err::<(), _>("fixture")), Err("fixture"));
        assert_eq!(jobs.begin_upgrade(|| Ok(42)), Ok(42));
        assert_eq!(jobs.begin_upgrade(|| panic!("already fenced")), Err::<(), _>("maintenance.update.dependency_job_running"));
    }

    #[test]
    fn unsealed_staging_reports_only_marker_presence_and_cannot_mask_a_damaged_release() {
        let root = std::env::temp_dir().join(format!("yc-dependency-check-{}", ipc::random_hex(8).unwrap()));
        std::fs::create_dir(&root).unwrap();
        let executable = root.join("startup-fixture.exe");
        std::fs::write(&executable, b"inert fixture").unwrap();
        let setup = yichen_maintenance::activation::resolve_startup(&executable, None).unwrap();
        std::fs::remove_file(executable).unwrap();
        assert!(settings_context(&setup).unwrap().is_none());
        assert!(capture_startup(&setup).is_none());
        let jobs = DesktopDependencyJobs::default();
        assert_eq!(jobs.development_view(&root, false).unwrap()["last_check"], Value::Null);
        let sidecar = root.join("runtime/beichen-sidecar");
        std::fs::create_dir_all(&sidecar).unwrap();
        std::fs::write(sidecar.join("beichen-sidecar.exe"), b"inert fixture").unwrap();
        let checked = jobs.development_view(&root, true).unwrap();
        let artifacts = checked["last_check"]["artifacts"].as_array().unwrap();
        let state = |id| artifacts.iter().find(|artifact| artifact["id"] == id).unwrap()["state"].as_str();
        assert_eq!(state("beichen-runtime"), Some("present_unverified"));
        assert_eq!(state("desktop-runtime"), Some("missing"));
        assert_eq!(jobs.development_view(&root, false).unwrap(), checked);
        let catalog = root.join("dependency-catalog.json");
        std::fs::write(&catalog, b"{}").unwrap();
        assert_eq!(settings_context(&setup).unwrap_err(), "maintenance.dependencies.release_manifest_missing");
        let snapshot: Value = serde_json::from_str(&capture_startup(&setup).unwrap()).unwrap();
        assert_eq!(snapshot["unavailable"], "maintenance.dependencies.startup_snapshot_unavailable");
        std::fs::remove_file(catalog).unwrap();
        std::fs::remove_file(sidecar.join("beichen-sidecar.exe")).unwrap();
        std::fs::remove_dir(sidecar).unwrap();
        std::fs::remove_dir(root.join("runtime")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
