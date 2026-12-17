use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime, Window};
use tauri_plugin_autostart::ManagerExt;
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ConfirmationBinding, DesktopAutostartChangeRequest,
    DesktopAutostartStatus, DesktopAutostartStatusRequest, DesktopCloseBehavior,
    DesktopCloseDecision, DesktopCloseDecisionRequest, DesktopCloseDecisionResult,
    DesktopClosePreference, DesktopClosePreferenceChangeRequest,
    DesktopClosePreferenceStatusRequest, DesktopExitConfirmRequest, DesktopExitConfirmResult,
    DesktopExitPlan, DesktopExitPlanRequest, DesktopExitRequestNotice, DesktopExitRequestSource,
    ErrorCategory, ErrorEnvelope, ErrorSeverity, EventEnvelope, Retryability,
    SystemActivitySnapshot, TraceContext,
};
use yichen_runtime::{DataDirectory, DataRootLayout};

use crate::ipc::{fresh_trace, random_hex, unix_time_ms};

pub const AUTOSTART_STATUS_COMMAND: &str = "desktop.autostart_status";
pub const AUTOSTART_CHANGE_COMMAND: &str = "desktop.autostart_change";
pub const CLOSE_PREFERENCE_STATUS_COMMAND: &str = "desktop.close_preference_status";
pub const CLOSE_PREFERENCE_CHANGE_COMMAND: &str = "desktop.close_preference_change";
pub const CLOSE_DECIDE_COMMAND: &str = "desktop.close_decide";
pub const EXIT_PLAN_COMMAND: &str = "desktop.exit_plan";
pub const EXIT_CONFIRM_COMMAND: &str = "desktop.exit_confirm";
pub const EXIT_REQUESTED_EVENT: &str = "desktop.exit_requested";
pub const EXIT_REQUESTED_CHANNEL: &str = "desktop:exit-requested";
const EXIT_PLAN_LIFETIME_MS: u64 = 60_000;
const EXIT_PLAN_VERSION: u16 = 1;
const EXIT_TARGET_TYPE: &str = "desktop.application";
const EXIT_TARGET_ID: &str = "yichen-desktop";
const TRAY_OPEN_ID: &str = "open";
const TRAY_STATUS_ID: &str = "status";
const TRAY_EXIT_ID: &str = "exit";
const PREFERENCES_SCHEMA_VERSION: u16 = 1;
const PREFERENCES_FILE_NAME: &str = "desktop-lifecycle.json";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedPreferences {
    schema_version: u16,
    close_behavior: DesktopCloseBehavior,
}

pub struct DesktopLifecycleState {
    active_exit_plan: Mutex<Option<DesktopExitPlan>>,
    close_behavior: Mutex<DesktopCloseBehavior>,
    preferences_path: PathBuf,
    exit_approved: AtomicBool,
    exit_preparing: AtomicBool,
    event_sequence: AtomicU64,
}

// Only the caller that consumed the current plan may approve or reset its wait.
pub(crate) struct DesktopExitPreparation<'a> {
    state: &'a DesktopLifecycleState,
    pending: bool,
}

impl DesktopExitPreparation<'_> {
    pub(crate) fn approve(mut self) {
        self.state.exit_approved.store(true, Ordering::Release);
        self.state.exit_preparing.store(false, Ordering::Release);
        self.pending = false;
    }

    pub(crate) fn fail(
        self,
        response: CommandResponseEnvelope<DesktopExitConfirmResult>,
        code: &'static str,
        terminal_shutdown_started: bool,
    ) -> Result<CommandResponseEnvelope<DesktopExitConfirmResult>, &'static str> {
        exit_preparation_failed(response.trace, response.command_id, code, terminal_shutdown_started)
    }
}

pub(crate) fn exit_preparation_failed(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    terminal_shutdown_started: bool,
) -> Result<CommandResponseEnvelope<DesktopExitConfirmResult>, &'static str> {
    let mut response = failed_response(trace, command_id, code,
        ErrorCategory::DependencyUnavailable, Retryability::AfterCondition)?;
    if terminal_shutdown_started
        && let yichen_contracts::CommandOutcome::Failed { error } = &mut response.outcome {
        error.safe_params.insert("terminal_shutdown_started".into(), yichen_contracts::SafeValue::Boolean(true));
    }
    Ok(response)
}

impl Drop for DesktopExitPreparation<'_> {
    fn drop(&mut self) {
        if self.pending {
            self.state.exit_preparing.store(false, Ordering::Release);
        }
    }
}

impl DesktopLifecycleState {
    pub fn new(data_root: &DataRootLayout) -> Result<Self, &'static str> {
        let preferences_path = data_root
            .directory(DataDirectory::System)
            .join(PREFERENCES_FILE_NAME);
        let close_behavior = load_close_behavior(&preferences_path)?;
        Ok(Self {
            active_exit_plan: Mutex::new(None),
            close_behavior: Mutex::new(close_behavior),
            preferences_path,
            exit_approved: AtomicBool::new(false),
            exit_preparing: AtomicBool::new(false),
            event_sequence: AtomicU64::new(0),
        })
    }

    pub fn handle_close_preference_status(
        &self,
        request: CommandEnvelope<DesktopClosePreferenceStatusRequest>,
    ) -> Result<CommandResponseEnvelope<DesktopClosePreference>, &'static str> {
        let trace = validate_request(&request, CLOSE_PREFERENCE_STATUS_COMMAND)?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            DesktopClosePreference {
                behavior: self.close_behavior()?,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_close_preference_change(
        &self,
        request: CommandEnvelope<DesktopClosePreferenceChangeRequest>,
    ) -> Result<CommandResponseEnvelope<DesktopClosePreference>, &'static str> {
        let trace = validate_request(&request, CLOSE_PREFERENCE_CHANGE_COMMAND)?;
        self.persist_close_behavior(request.payload.behavior)?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            DesktopClosePreference {
                behavior: request.payload.behavior,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_close_decision<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        request: CommandEnvelope<DesktopCloseDecisionRequest>,
    ) -> Result<CommandResponseEnvelope<DesktopCloseDecisionResult>, &'static str> {
        let trace = validate_request(&request, CLOSE_DECIDE_COMMAND)?;
        let behavior = if request.payload.remember {
            let behavior = match request.payload.decision {
                DesktopCloseDecision::Background => DesktopCloseBehavior::Background,
                DesktopCloseDecision::Exit => DesktopCloseBehavior::Exit,
            };
            self.persist_close_behavior(behavior)?;
            behavior
        } else {
            self.close_behavior()?
        };
        let response = CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            DesktopCloseDecisionResult {
                accepted: true,
                preference: DesktopClosePreference { behavior },
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")?;
        if request.payload.decision == DesktopCloseDecision::Background {
            hide_main_window(app)?;
        }
        Ok(response)
    }

    pub fn handle_autostart_status(
        &self,
        app: &AppHandle,
        request: CommandEnvelope<DesktopAutostartStatusRequest>,
        authenticated: bool,
    ) -> Result<CommandResponseEnvelope<DesktopAutostartStatus>, &'static str> {
        let trace = validate_request(&request, AUTOSTART_STATUS_COMMAND)?;
        if !authenticated {
            return failed_response(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        }
        let enabled = app
            .autolaunch()
            .is_enabled()
            .map_err(|_| "desktop.autostart_unavailable")?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            DesktopAutostartStatus {
                enabled,
                launches_in_background: true,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_autostart_change(
        &self,
        app: &AppHandle,
        request: CommandEnvelope<DesktopAutostartChangeRequest>,
        authenticated: bool,
    ) -> Result<CommandResponseEnvelope<DesktopAutostartStatus>, &'static str> {
        let trace = validate_request(&request, AUTOSTART_CHANGE_COMMAND)?;
        if !authenticated {
            return failed_response(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
            );
        }
        let manager = app.autolaunch();
        let result = if request.payload.enabled {
            manager.enable()
        } else {
            manager.disable()
        };
        result.map_err(|_| "desktop.autostart_unavailable")?;
        let enabled = manager
            .is_enabled()
            .map_err(|_| "desktop.autostart_unavailable")?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            DesktopAutostartStatus {
                enabled,
                launches_in_background: true,
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_exit_plan<F>(
        &self,
        request: CommandEnvelope<DesktopExitPlanRequest>,
        collect_activity: F,
    ) -> Result<CommandResponseEnvelope<DesktopExitPlan>, &'static str>
    where
        F: FnOnce(u64) -> SystemActivitySnapshot,
    {
        let trace = validate_request(&request, EXIT_PLAN_COMMAND)?;
        let mut active = self
            .active_exit_plan
            .lock()
            .map_err(|_| "desktop.exit_state_unavailable")?;
        if self.exit_preparing.load(Ordering::Acquire) || self.exit_approved() {
            return failed_response(trace, request.command_id, "interconnect.background_shutdown_pending",
                ErrorCategory::Conflict, Retryability::AfterCondition);
        }
        *active = None;
        drop(active);
        let created_at_unix_ms = unix_time_ms()?;
        let activity = collect_activity(created_at_unix_ms);
        if let Some(error) = activity.errors.first() {
            return failed_response(
                trace,
                request.command_id,
                &error.code,
                ErrorCategory::DependencyUnavailable,
                Retryability::AfterCondition,
            );
        }
        let plan = DesktopExitPlan {
            confirmation: ConfirmationBinding {
                plan_id: random_hex(16)?.to_owned(),
                plan_version: EXIT_PLAN_VERSION,
                target_type: EXIT_TARGET_TYPE.to_owned(),
                target_id: EXIT_TARGET_ID.to_owned(),
                expected_revision: None,
            },
            created_at_unix_ms,
            expires_at_unix_ms: created_at_unix_ms.saturating_add(EXIT_PLAN_LIFETIME_MS),
            activity,
        };
        let mut active = self
            .active_exit_plan
            .lock()
            .map_err(|_| "desktop.exit_state_unavailable")?;
        if self.exit_preparing.load(Ordering::Acquire) || self.exit_approved() {
            return failed_response(trace, request.command_id, "interconnect.background_shutdown_pending",
                ErrorCategory::Conflict, Retryability::AfterCondition);
        }
        *active = Some(plan.clone());
        CommandResponseEnvelope::succeeded(trace, request.command_id, plan)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub(crate) fn handle_exit_confirm(
        &self,
        request: CommandEnvelope<DesktopExitConfirmRequest>,
    ) -> Result<(CommandResponseEnvelope<DesktopExitConfirmResult>, Option<DesktopExitPreparation<'_>>), &'static str> {
        let trace = validate_request(&request, EXIT_CONFIRM_COMMAND)?;
        let command_id = request.command_id;
        let now = unix_time_ms()?;
        let mut active = self
            .active_exit_plan
            .lock()
            .map_err(|_| "desktop.exit_state_unavailable")?;
        let Some(plan) = active.as_ref() else {
            return failed_response(
                trace,
                command_id,
                "desktop.exit_plan_required",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            ).map(|response| (response, None));
        };
        if request.payload.confirmation.validate().is_err()
            || plan.confirmation != request.payload.confirmation
            || now > plan.expires_at_unix_ms
        {
            *active = None;
            return failed_response(
                trace,
                command_id,
                "desktop.exit_plan_invalid",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
            ).map(|response| (response, None));
        }
        *active = None;
        self.exit_preparing.store(true, Ordering::Release);
        let preparation = DesktopExitPreparation { state: self, pending: true };
        let response = CommandResponseEnvelope::succeeded(
            trace,
            command_id,
            DesktopExitConfirmResult { accepted: true },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")?;
        Ok((response, Some(preparation)))
    }

    pub fn emit_exit_request(
        &self,
        app: &AppHandle,
        source: DesktopExitRequestSource,
    ) -> Result<(), &'static str> {
        // A native close event can arrive while Windows is already transitioning
        // the window. Restoration is best-effort; it must never suppress delivery
        // of the close-choice event to the frontend.
        let _ = restore_main_window(app);
        let sequence = self.event_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let event = EventEnvelope::new(
            fresh_trace()?,
            format!("event-{}", random_hex(8)?),
            EXIT_REQUESTED_EVENT,
            sequence,
            unix_time_ms()?,
            DesktopExitRequestNotice { source },
        )
        .map_err(|_| "desktop.exit_event_unavailable")?;
        app.emit_to("main", EXIT_REQUESTED_CHANNEL, event)
            .map_err(|_| "desktop.exit_event_delivery_failed")
    }

    #[must_use]
    pub fn exit_approved(&self) -> bool {
        self.exit_approved.load(Ordering::Acquire)
    }

    pub fn close_behavior(&self) -> Result<DesktopCloseBehavior, &'static str> {
        self.close_behavior
            .lock()
            .map(|behavior| *behavior)
            .map_err(|_| "desktop.close_preference_unavailable")
    }

    fn persist_close_behavior(&self, behavior: DesktopCloseBehavior) -> Result<(), &'static str> {
        let document = serde_json::to_vec_pretty(&PersistedPreferences {
            schema_version: PREFERENCES_SCHEMA_VERSION,
            close_behavior: behavior,
        })
        .map_err(|_| "desktop.close_preference_unavailable")?;
        fs::write(&self.preferences_path, document)
            .map_err(|_| "desktop.close_preference_unavailable")?;
        *self
            .close_behavior
            .lock()
            .map_err(|_| "desktop.close_preference_unavailable")? = behavior;
        Ok(())
    }
}

pub(crate) fn main_window<R: Runtime>(app: &AppHandle<R>) -> Result<Window<R>, &'static str> {
    // get_webview_window excludes main when it hosts another Webview, e.g. a browser surface.
    app.get_window("main")
        .ok_or("desktop.main_window_unavailable")
}

pub(crate) fn hide_main_window<R: Runtime>(app: &AppHandle<R>) -> Result<(), &'static str> {
    main_window(app)?
        .hide()
        .map_err(|_| "desktop.main_window_unavailable")
}

pub fn restore_main_window<R: Runtime>(app: &AppHandle<R>) -> Result<(), &'static str> {
    let window = main_window(app)?;
    window
        .unminimize()
        .and_then(|()| window.show())
        .and_then(|()| window.set_focus())
        .map_err(|_| "desktop.main_window_unavailable")
}

pub fn setup_tray(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let open = MenuItem::with_id(app, TRAY_OPEN_ID, "打开易辰", true, None::<&str>)?;
    let status = MenuItem::with_id(app, TRAY_STATUS_ID, "易辰正在运行", false, None::<&str>)?;
    let exit = MenuItem::with_id(app, TRAY_EXIT_ID, "退出易辰", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &status, &exit])?;
    let mut tray = TrayIconBuilder::with_id("yichen-main-tray")
        .tooltip("易辰")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            TRAY_OPEN_ID => {
                let _ = restore_main_window(app);
            }
            TRAY_EXIT_ID => {
                let state = app.state::<DesktopLifecycleState>();
                let _ = state.emit_exit_request(app, DesktopExitRequestSource::TrayMenu);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = restore_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

#[must_use]
pub fn is_background_launch() -> bool {
    std::env::args_os().any(|argument| argument == "--background")
}

fn load_close_behavior(path: &Path) -> Result<DesktopCloseBehavior, &'static str> {
    let document = match fs::read(path) {
        Ok(document) => document,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(DesktopCloseBehavior::Ask);
        }
        Err(_) => return Err("desktop.close_preference_unavailable"),
    };
    let Ok(preferences) = serde_json::from_slice::<PersistedPreferences>(&document) else {
        return Ok(DesktopCloseBehavior::Ask);
    };
    if preferences.schema_version != PREFERENCES_SCHEMA_VERSION {
        return Ok(DesktopCloseBehavior::Ask);
    }
    Ok(preferences.close_behavior)
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn failed_response<T>(
    trace: TraceContext,
    command_id: String,
    code: &str,
    category: ErrorCategory,
    retryability: Retryability,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use yichen_contracts::{CommandOutcome, DesktopExitConfirmRequest, DesktopExitPlanRequest};

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-desktop-lifecycle-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path)
        }

        fn layout(&self) -> DataRootLayout {
            DataRootLayout::initialize(
                &std::env::current_exe().expect("current executable"),
                Some(&self.0.join("data")),
            )
            .expect("data root")
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    #[test]
    fn activity_read_failure_revokes_plan_and_preserves_exact_error() {
        let root = TestRoot::new();
        let state = DesktopLifecycleState::new(&root.layout()).expect("state");
        let request = |id| {
            CommandEnvelope::new(
                fresh_trace().expect("trace"),
                id,
                EXIT_PLAN_COMMAND,
                DesktopExitPlanRequest {},
            )
            .expect("request")
        };
        state
            .handle_exit_plan(request("old-plan"), SystemActivitySnapshot::idle)
            .expect("old plan");
        assert!(state.active_exit_plan.lock().expect("plan").is_some());
        let result = state
            .handle_exit_plan(request("failed-plan"), |now| {
                let mut snapshot = SystemActivitySnapshot::idle(now);
                snapshot.workbench_tasks = None;
                snapshot
                    .errors
                    .push(yichen_contracts::SystemActivityReadError {
                        source: yichen_contracts::SystemActivitySource::LlmWorkbench,
                        code: "system_activity.workbench_timeout".to_owned(),
                    });
                snapshot
            })
            .expect("response");
        let CommandOutcome::Failed { error } = result.outcome else {
            panic!("failure expected")
        };
        assert_eq!(error.code, "system_activity.workbench_timeout");
        assert_eq!(error.category, ErrorCategory::DependencyUnavailable);
        assert_eq!(error.retryability, Retryability::AfterCondition);
        assert!(state.active_exit_plan.lock().expect("plan").is_none());
        assert!(!state.exit_approved());
    }

    #[test]
    fn exit_confirmation_requires_current_single_use_plan() {
        let root = TestRoot::new();
        let state = DesktopLifecycleState::new(&root.layout()).expect("lifecycle state");
        let plan_request = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "exit-plan-01",
            EXIT_PLAN_COMMAND,
            DesktopExitPlanRequest {},
        )
        .expect("plan request");
        let plan = state
            .handle_exit_plan(plan_request, SystemActivitySnapshot::idle)
            .expect("plan response");
        let CommandOutcome::Succeeded { data: plan } = plan.outcome else {
            panic!("plan must succeed");
        };
        assert_eq!(
            plan.activity,
            SystemActivitySnapshot::idle(plan.created_at_unix_ms)
        );
        assert!(!state.exit_approved());

        let confirm = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "exit-confirm-01",
            EXIT_CONFIRM_COMMAND,
            DesktopExitConfirmRequest {
                confirmation: plan.confirmation.clone(),
            },
        )
        .expect("confirm request");
        let (confirmed, preparation) = state
            .handle_exit_confirm(confirm)
            .expect("confirm response");
        let CommandOutcome::Succeeded { data: confirmed } = confirmed.outcome else {
            panic!("confirm must succeed");
        };
        assert!(confirmed.accepted);
        assert!(!state.exit_approved(), "an in-flight preparation cannot bypass OS close handling");
        preparation.expect("this confirmation owns preparation").approve();
        assert!(state.exit_approved());

        let replay = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "exit-confirm-02",
            EXIT_CONFIRM_COMMAND,
            DesktopExitConfirmRequest {
                confirmation: plan.confirmation,
            },
        )
        .expect("replay request");
        let (replay, preparation) = state.handle_exit_confirm(replay).expect("replay response");
        assert!(preparation.is_none());
        let CommandOutcome::Failed { error } = replay.outcome else {
            panic!("replayed confirmation must fail");
        };
        assert_eq!(error.code, "desktop.exit_plan_required");
    }

    #[test]
    fn pending_network_shutdown_consumes_old_plan_and_allows_fresh_exit_retry() {
        pending_owned_shutdown_retry("interconnect.background_shutdown_pending");
        pending_owned_shutdown_retry("local_files.native_exit_pending");
    }

    #[test]
    fn exit_failure_metadata_marks_only_irreversible_terminal_shutdown() {
        for terminal in [false, true] {
            let response = exit_preparation_failed(fresh_trace().unwrap(), "exit-worker-failure".into(),
                "desktop.exit_worker_failed", terminal).unwrap();
            let CommandOutcome::Failed { error } = response.outcome else { panic!("failure response"); };
            assert_eq!(error.code, "desktop.exit_worker_failed");
            assert_eq!(error.safe_params.get("terminal_shutdown_started"),
                terminal.then_some(&yichen_contracts::SafeValue::Boolean(true)));
        }
    }

    fn pending_owned_shutdown_retry(code: &'static str) {
        let root = TestRoot::new();
        let state = DesktopLifecycleState::new(&root.layout()).unwrap();
        let plan_request = || CommandEnvelope::new(fresh_trace().unwrap(), "exit-retry-plan",
            EXIT_PLAN_COMMAND, DesktopExitPlanRequest {}).unwrap();
        let CommandOutcome::Succeeded { data: first } = state.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome
            else { panic!("initial exit plan"); };
        let confirm_request = |confirmation| CommandEnvelope::new(fresh_trace().unwrap(), "exit-retry-confirm",
            EXIT_CONFIRM_COMMAND, DesktopExitConfirmRequest { confirmation }).unwrap();
        let (response, preparation) = state.handle_exit_confirm(confirm_request(first.confirmation.clone())).unwrap();
        assert!(!state.exit_approved());
        assert!(matches!(state.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome,
            CommandOutcome::Failed { .. }), "another caller cannot prepare during the bounded wait");
        let (duplicate, duplicate_preparation) = state.handle_exit_confirm(confirm_request(first.confirmation.clone())).unwrap();
        assert!(matches!(duplicate.outcome, CommandOutcome::Failed { .. }));
        assert!(duplicate_preparation.is_none(), "a duplicate cannot cancel the original preparation");
        assert!(state.exit_preparing.load(Ordering::Acquire));
        let failed = preparation.unwrap().fail(response, code, true).unwrap();
        let CommandOutcome::Failed { error } = failed.outcome else { panic!("pending error"); };
        assert_eq!(error.code, code);
        assert_eq!(error.safe_params.get("terminal_shutdown_started"), Some(&yichen_contracts::SafeValue::Boolean(true)));
        assert!(!state.exit_approved());
        assert!(matches!(state.handle_exit_confirm(confirm_request(first.confirmation.clone())).unwrap().0.outcome,
            CommandOutcome::Failed { .. }), "a pending shutdown never reuses a consumed confirmation");
        let CommandOutcome::Succeeded { data: retry } = state.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome
            else { panic!("a fresh retry is permitted"); };
        assert_ne!(retry.confirmation.plan_id, first.confirmation.plan_id);
        let (_, preparation) = state.handle_exit_confirm(confirm_request(retry.confirmation)).unwrap();
        preparation.unwrap().approve();
        assert!(state.exit_approved());
    }

    #[test]
    fn failed_preparation_owner_drop_allows_a_fresh_plan_without_exit_approval() {
        let root = TestRoot::new();
        let state = DesktopLifecycleState::new(&root.layout()).unwrap();
        let plan_request = || CommandEnvelope::new(fresh_trace().unwrap(), "exit-drop-plan",
            EXIT_PLAN_COMMAND, DesktopExitPlanRequest {}).unwrap();
        let CommandOutcome::Succeeded { data: plan } = state.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome
            else { panic!("exit plan"); };
        let confirm = CommandEnvelope::new(fresh_trace().unwrap(), "exit-drop-confirm", EXIT_CONFIRM_COMMAND,
            DesktopExitConfirmRequest { confirmation: plan.confirmation }).unwrap();
        let (_, preparation) = state.handle_exit_confirm(confirm).unwrap();
        assert!(state.exit_preparing.load(Ordering::Acquire));
        drop(preparation);
        assert!(!state.exit_preparing.load(Ordering::Acquire));
        assert!(!state.exit_approved());
        assert!(matches!(state.handle_exit_plan(plan_request(), SystemActivitySnapshot::idle).unwrap().outcome,
            CommandOutcome::Succeeded { .. }));
    }

    #[test]
    fn wrong_plan_consumes_active_confirmation() {
        let root = TestRoot::new();
        let state = DesktopLifecycleState::new(&root.layout()).expect("lifecycle state");
        let plan = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "exit-plan-02",
            EXIT_PLAN_COMMAND,
            DesktopExitPlanRequest {},
        )
        .expect("plan request");
        let plan = state
            .handle_exit_plan(plan, SystemActivitySnapshot::idle)
            .expect("plan response");
        let CommandOutcome::Succeeded { data: plan } = plan.outcome else {
            panic!("plan must succeed");
        };
        let mut wrong_binding = plan.confirmation;
        wrong_binding.plan_id = "0".repeat(32);

        let wrong = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "exit-confirm-wrong",
            EXIT_CONFIRM_COMMAND,
            DesktopExitConfirmRequest {
                confirmation: wrong_binding,
            },
        )
        .expect("wrong request");
        let (wrong, preparation) = state.handle_exit_confirm(wrong).expect("wrong response");
        assert!(preparation.is_none());
        let CommandOutcome::Failed { error } = wrong.outcome else {
            panic!("wrong plan must fail");
        };
        assert_eq!(error.code, "desktop.exit_plan_invalid");
        assert!(!state.exit_approved());
    }

    #[test]
    fn close_preference_defaults_to_ask_and_persists_changes() {
        let root = TestRoot::new();
        let layout = root.layout();
        let state = DesktopLifecycleState::new(&layout).expect("lifecycle state");
        assert_eq!(
            state.close_behavior().expect("close behavior"),
            DesktopCloseBehavior::Ask
        );

        let request = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "close-preference-change-01",
            CLOSE_PREFERENCE_CHANGE_COMMAND,
            DesktopClosePreferenceChangeRequest {
                behavior: DesktopCloseBehavior::Background,
            },
        )
        .expect("change request");
        let response = state
            .handle_close_preference_change(request)
            .expect("change response");
        let CommandOutcome::Succeeded { data } = response.outcome else {
            panic!("close preference change must succeed");
        };
        assert_eq!(data.behavior, DesktopCloseBehavior::Background);

        let reopened = DesktopLifecycleState::new(&layout).expect("reopen lifecycle state");
        assert_eq!(
            reopened.close_behavior().expect("persisted close behavior"),
            DesktopCloseBehavior::Background
        );
    }

    #[test]
    fn background_close_and_tray_restore_keep_child_webviews_attached() {
        let root = TestRoot::new();
        let layout = root.layout();
        let state = DesktopLifecycleState::new(&layout).expect("lifecycle state");
        let app = tauri::test::mock_app();
        let url = tauri::WebviewUrl::App("index.html".into());
        tauri::WebviewWindowBuilder::new(&app, "main", url.clone())
            .build()
            .expect("main webview window");
        assert!(app.get_webview_window("main").is_some());
        let window = app.get_window("main").expect("main native window");
        let child_labels = ["browser-surface", "browser-automation"];
        for label in child_labels {
            window
                .add_child(
                    tauri::webview::WebviewBuilder::new(label, url.clone()),
                    tauri::LogicalPosition::new(0, 0),
                    tauri::LogicalSize::new(100, 100),
                )
                .expect("attach child webview");
        }
        assert!(
            app.get_webview_window("main").is_none(),
            "the old lookup rejects the same window once child webviews are attached"
        );
        let owner = main_window(app.handle()).expect("native dialog and file association owner");
        assert_eq!(owner.label(), "main");
        assert_eq!(owner.webviews().len(), 1 + child_labels.len());
        assert!(crate::ipc_caller::is_main_renderer(&app.get_webview("main").unwrap()));
        assert!(!crate::ipc_caller::is_main_renderer(&app.get_webview(child_labels[0]).unwrap()));

        for (remember, expected_behavior) in [
            (false, DesktopCloseBehavior::Ask),
            (true, DesktopCloseBehavior::Background),
        ] {
            let request = CommandEnvelope::new(
                fresh_trace().expect("trace"),
                "close-decision-test",
                CLOSE_DECIDE_COMMAND,
                DesktopCloseDecisionRequest {
                    decision: DesktopCloseDecision::Background,
                    remember,
                },
            )
            .expect("request");
            let response = state
                .handle_close_decision(app.handle(), request)
                .expect("background close");
            let CommandOutcome::Succeeded { data } = response.outcome else {
                panic!("close decision must succeed");
            };
            assert!(data.accepted);
            assert_eq!(data.preference.behavior, expected_behavior);
            assert_eq!(state.preferences_path.exists(), remember);
            assert!(!state.exit_approved());
            restore_main_window(app.handle()).expect("tray restore");
            for label in child_labels {
                let child = app.get_webview(label).expect("child remains attached");
                assert_eq!(child.window().label(), "main");
            }
        }
    }
}
