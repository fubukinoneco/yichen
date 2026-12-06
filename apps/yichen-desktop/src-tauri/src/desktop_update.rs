use std::{sync::Mutex, time::{Duration, Instant}};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, Webview};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, ConfirmationBinding, DesktopExitConfirmRequest, DesktopExitConfirmResult, TraceContext};
use yichen_maintenance::{managed::ManagedContext, updates::github};

use crate::{auth::DesktopIdentityState, beichen::DesktopBeichenState, ipc};

#[cfg(any(windows, test))]
mod activity;

#[derive(Default)]
pub(crate) struct DesktopUpdateState {
    offer: Mutex<Option<Offer>>,
    authorization: Mutex<Option<Authorization>>,
}

struct Offer { person: String, source: String, target: String, version: String, id: String, repair: bool, checked: Instant }
struct Authorization { person: String, device_code: Option<String> }

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum UpdateOperation { Check {}, CheckRepair {}, Authorize {}, AuthorizationStatus {}, OpenAuthorizationPage {} }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateExitRequest { pub confirmation: ConfirmationBinding, pub build_id: String, pub offer_id: String }

pub(crate) struct ExitForUpdate { person: String, target: String, offer_id: String }

fn person(app: &AppHandle) -> Result<String, &'static str> {
    app.state::<DesktopIdentityState>().authenticated_person_id()?
        .ok_or("identity.authentication_required")
}

fn exact_context(app: &AppHandle) -> Result<ManagedContext, String> {
    let executable = std::env::current_exe().map_err(|_| "maintenance.program_root_unavailable")?;
    let beichen = app.state::<DesktopBeichenState>();
    let data = beichen.data_root().data_root();
    let startup = yichen_maintenance::activation::resolve_startup(&executable, Some(data))?;
    if !startup.resource_root.join("yichen-release-manifest.json").try_exists()
        .map_err(|_| "maintenance.program_root_unavailable")? {
        return Err("maintenance.update.sealed_installation_required".into());
    }
    let context = ManagedContext::open(&startup.installation_root)?;
    let canonical = |path: &std::path::Path| path.canonicalize().map_err(|_| "maintenance.update.scope_mismatch");
    if canonical(&context.resource_root)? != canonical(&startup.resource_root)? || canonical(&context.data_root)? != canonical(data)? {
        return Err("maintenance.update.scope_mismatch".into());
    }
    Ok(context)
}

fn verify_caller(webview: &Webview) -> Result<(), &'static str> {
    crate::standard_tasks::require_local_owner_webview(webview, "maintenance.local_surface_unavailable")
}

#[tauri::command]
pub(crate) async fn desktop_update(app: AppHandle, webview: Webview, request: CommandEnvelope<UpdateOperation>)
    -> Result<CommandResponseEnvelope<Value>, String> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "desktop.update" { return Err("desktop.invalid_command_name".into()); }
    verify_caller(&webview)?;
    let owner = person(&app)?;
    tauri::async_runtime::spawn_blocking(move || {
        if person(&app)? != owner { return Err("identity.authentication_required".into()); }
        let state = app.state::<DesktopUpdateState>();
        let result = match request.payload {
            UpdateOperation::AuthorizationStatus {} => {
                let auth = state.authorization.lock().map_err(|_| "maintenance.update.state_unavailable")?;
                let auth = auth.as_ref().filter(|auth| auth.person == owner);
                json!({"active": auth.is_some(), "device_code": auth.and_then(|auth| auth.device_code.as_deref())})
            }
            UpdateOperation::OpenAuthorizationPage {} => {
                let auth = state.authorization.lock().map_err(|_| "maintenance.update.state_unavailable")?;
                if !auth.as_ref().is_some_and(|auth| auth.person == owner && auth.device_code.is_some()) {
                    return Err("maintenance.github.authorization_required".into());
                }
                open_authorization_page()?;
                json!({})
            }
            operation @ (UpdateOperation::Check {} | UpdateOperation::CheckRepair {}) => {
                let mut offer = state.offer.try_lock().map_err(|_| "maintenance.managed.operation_busy")?;
                *offer = None;
                let context = exact_context(&app)?;
                let repair = matches!(operation, UpdateOperation::CheckRepair {});
                let checked = if repair {
                    github::check_exact_repair(&context)?
                } else {
                    github::check_latest(&context)?
                };
                if person(&app)? != owner { return Err("identity.authentication_required".into()); }
                if let github::UpdateCheck::Available { version, build_id, offer_id, .. } = &checked {
                    *offer = Some(Offer { person: owner.clone(), source: context.build_id, target: build_id.clone(),
                        version: version.clone(), id: offer_id.clone(), repair, checked: Instant::now() });
                }
                json!({"installed_version": context.version, "release": checked})
            }
            UpdateOperation::Authorize {} => {
                let context = exact_context(&app)?;
                {
                    let mut auth = state.authorization.lock().map_err(|_| "maintenance.update.state_unavailable")?;
                    if auth.is_some() { return Err("maintenance.managed.operation_busy".into()); }
                    *auth = Some(Authorization { person: owner.clone(), device_code: None });
                }
                let result = github::authorize_with_code(&context, |code| {
                    if let Ok(mut auth) = state.authorization.lock() {
                        if let Some(auth) = auth.as_mut() { auth.device_code = Some(code.to_owned()); }
                    }
                });
                *state.authorization.lock().map_err(|_| "maintenance.update.state_unavailable")? = None;
                result?;
                json!({})
            }
        };
        if person(&app)? != owner { return Err("identity.authentication_required".into()); }
        let trace = request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result).map_err(|_| "desktop.response_envelope_unavailable".into())
    }).await.map_err(|_| "maintenance.update.task_interrupted")?
}

fn open_authorization_page() -> Result<(), &'static str> {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").ok_or("maintenance.github.browser_unavailable")?;
        std::process::Command::new(std::path::Path::new(&root).join("explorer.exe"))
            .arg("https://github.com/login/device").spawn().map_err(|_| "maintenance.github.browser_unavailable")?;
        Ok(())
    }
    #[cfg(not(windows))]
    Err("maintenance.github.browser_unavailable")
}

#[tauri::command]
pub(crate) async fn desktop_update_exit_confirm(app: AppHandle, webview: Webview, request: CommandEnvelope<UpdateExitRequest>)
    -> Result<CommandResponseEnvelope<DesktopExitConfirmResult>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != "desktop.update_exit_confirm" { return Err("desktop.invalid_command_name"); }
    verify_caller(&webview)?;
    let update = ExitForUpdate { person: person(&app)?, target: request.payload.build_id, offer_id: request.payload.offer_id };
    let request = CommandEnvelope::new(request.trace, request.command_id, crate::lifecycle::EXIT_CONFIRM_COMMAND,
        DesktopExitConfirmRequest { confirmation: request.payload.confirmation }).map_err(|_| "desktop.invalid_command_envelope")?;
    crate::desktop_exit_confirm_for(app, request, Some(update)).await
}

pub(crate) fn launch_from_confirmed_exit(app: &AppHandle, update: ExitForUpdate, trace: TraceContext, prepare: impl FnOnce() -> Result<(), &'static str>) -> Result<(), &'static str> {
    #[cfg(windows)]
    {
        let state = app.state::<DesktopUpdateState>();
        let mut latest = state.offer.try_lock().map_err(|_| "maintenance.managed.operation_busy")?;
        let context = exact_context(app).map_err(|_| "maintenance.update.scope_mismatch")?;
        let offer = require_offer(latest.as_ref(), &update, &context.build_id, person(app)?.as_str())?;
        let staged = if offer.repair {
            yichen_maintenance::updates::stage_desktop_repair(&context, &update.target, &offer.id)
        } else {
            yichen_maintenance::updates::stage_desktop_update(&context, &offer.version, &update.target, &offer.id)
        }.map_err(|error| if error == "maintenance.repair.use_same_build_installer" {
            "maintenance.repair.use_same_build_installer"
        } else { "maintenance.update.independent_helper_stage_failed" })?;
        let waiting = staged.launch().map_err(|_| "maintenance.update.independent_helper_not_ready")?;
        let source = exact_context(app).map_err(|_| "maintenance.update.scope_mismatch")?.build_id;
        // This is a last observation, not a fence on Beichen or Workbench admission.
        let snapshot = crate::system_job_status::collect_exit_activity(
            ipc::unix_time_ms()?, trace, &app.state::<DesktopBeichenState>(),
            &app.state::<crate::llm_workbench::DesktopLlmWorkbenchState>(),
        );
        activity::require_idle(&snapshot)?;
        require_offer(latest.as_ref(), &update, &source, person(app)?.as_str())?;
        prepare()?;
        let current_person = person(app)?;
        if current_person != update.person { return Err("identity.authentication_required"); }
        require_offer(latest.as_ref(), &update, &source, &current_person)?;
        waiting.allow().map_err(|_| "maintenance.update.independent_helper_not_ready")?;
        *latest = None;
        Ok(())
    }
    #[cfg(not(windows))]
    { let _ = (app, update, trace, prepare); Err("maintenance.update.platform_unavailable") }
}

fn require_offer<'a>(offer: Option<&'a Offer>, update: &ExitForUpdate, source: &str, current_person: &str) -> Result<&'a Offer, &'static str> {
    offer.filter(|offer| current_person == update.person && offer.person == current_person && offer.source == source
        && offer.target == update.target && offer.id == update.offer_id && offer.repair == (offer.source == offer.target)
        && offer.checked.elapsed() <= Duration::from_secs(600)).ok_or("maintenance.update.offer_changed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_management_checks_do_not_accept_a_caller_selected_target() {
        for operation in ["check", "check_repair"] {
            assert!(serde_json::from_value::<UpdateOperation>(json!({"operation": operation})).is_ok());
            assert!(serde_json::from_value::<UpdateOperation>(json!({"operation": operation, "build_id": "arbitrary"})).is_err());
        }
    }

    #[test]
    fn offer_is_bound_to_current_person_source_and_exact_target() {
        let offer = Offer { person: "owner".into(), source: "source".into(), target: "target".into(), version: "0.3.0".into(), id: "signed".into(), repair: false, checked: Instant::now() };
        let update = ExitForUpdate { person: "owner".into(), target: "target".into(), offer_id: "signed".into() };
        assert_eq!(require_offer(Some(&offer), &update, "source", "owner").unwrap().version, "0.3.0");
        assert!(require_offer(Some(&offer), &update, "source", "other").is_err());
        assert!(require_offer(Some(&offer), &update, "changed", "owner").is_err());
        assert!(require_offer(None, &update, "source", "owner").is_err());
        let other = ExitForUpdate { target: "other".into(), ..update };
        assert!(require_offer(Some(&offer), &other, "source", "owner").is_err());
        let replay = ExitForUpdate { target: "target".into(), offer_id: "different".into(), ..other };
        assert!(require_offer(Some(&offer), &replay, "source", "owner").is_err());
    }
}
