mod beichen_controlled;
pub(crate) mod chat_scoped;
pub(crate) mod local_document;
pub(crate) mod open_diagnostics;
pub(crate) mod profile_attestation;
pub(crate) mod storage;
#[cfg(test)]
mod beichen_controlled_tests;

pub(crate) use beichen_controlled::{BEICHEN_BROWSER_INSTANCE_PREFIX, MAX_BEICHEN_BROWSER_INSTANCES, is_beichen_browser_instance_id};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tauri::webview::{Color, DownloadEvent, NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl};
use yichen_contracts::{
    BROWSER_MAX_BLOCKED_POPUPS, BROWSER_MODULE_SCHEMA_VERSION,
    BROWSER_POPUP_BLOCKED_MESSAGE, BrowserBlockedPopupNotice, BrowserCloseRequest,
    BrowserCreateRequest, BrowserExecutionReconcileEntry, BrowserExecutionReconcileRequest,
    BrowserExecutionReconcileResult, BrowserExecutionState, BrowserInstanceSnapshot,
    BrowserNavigateRequest, BrowserNavigationState, BrowserPopupBlockedRequest,
    BrowserRefreshRequest, BrowserRestoreRequest, BrowserRuntimeScope, BrowserRuntimeSnapshot,
    BrowserSnapshotRequest, BrowserSurfaceActionResult, BrowserSurfaceBounds, BrowserSurfaceRegion,
    BrowserSurfaceReleaseRequest, BrowserSurfaceSyncRequest, BrowserSurfaceUnloadRequest,
    CommandEnvelope, CommandResponseEnvelope, validate_browser_url,
};
use yichen_webview_native::SuspendCompletion;
#[cfg(windows)]
use yichen_webview_native::{
    ClipRect, ClipRegion, apply_clip_region, request_suspend, resume_if_suspended,
    set_child_surface_visible,
};

use crate::auth::DesktopIdentityState;
pub use crate::auth::AuthenticatedBrowserContext as BrowserContext;
use crate::browser_financial_policy::{
    document_guard_script, require_nonfinancial_destination, require_nonfinancial_url,
};
use crate::ipc;
use chat_scoped::{
    ChatBrowserPool, is_chat_browser_instance_id, is_controlled_chat_browser_instance_id,
    require_legacy_instance,
};
use open_diagnostics::{BrowserOpenCaller, BrowserOpenCause, BrowserOpenDiagnostics, BrowserOpenStage};

pub const BROWSER_SNAPSHOT_COMMAND: &str = "browser.snapshot";
pub const BROWSER_CREATE_COMMAND: &str = "browser.create";
pub const BROWSER_RESTORE_COMMAND: &str = "browser.restore";
pub const BROWSER_NAVIGATE_COMMAND: &str = "browser.navigate";
pub const BROWSER_REFRESH_COMMAND: &str = "browser.refresh";
pub const BROWSER_CLOSE_COMMAND: &str = "browser.close";
pub const BROWSER_END_CONTROLLED_INSTANCE_COMMAND: &str = "browser.end_controlled_instance";
pub const BROWSER_POPUP_BLOCKED_COMMAND: &str = "browser.popup_blocked";
pub const BROWSER_SURFACE_SYNC_COMMAND: &str = "browser.surface_sync";
pub const BROWSER_SURFACE_RELEASE_COMMAND: &str = "browser.surface_release";
pub const BROWSER_SURFACE_UNLOAD_COMMAND: &str = "browser.surface_unload";
pub const BROWSER_EXECUTION_RECONCILE_COMMAND: &str = "browser.execution_reconcile";
pub const BROWSER_RUNTIME_CHANGED_CHANNEL: &str = "browser:runtime-changed";
pub const BROWSER_SURFACE_FOCUSED_CHANNEL: &str = "browser:surface-focused";
pub const BROWSER_WINDOW_OPEN_REQUEST_CHANNEL: &str = "browser:window-open-request";

const MAIN_WEBVIEW_LABEL: &str = "main";
const BROWSER_SURFACE_LABEL_PREFIX: &str = "browser-surface-";
const BROWSER_SURFACE_FOCUS_HOST: &str = "browser-surface-focus.yichen.invalid";
static NEXT_SURFACE_PRESENTATION_TOKEN: AtomicU64 = AtomicU64::new(0);

pub fn authenticated_browser_context(
    identity: &DesktopIdentityState,
) -> Result<Option<BrowserContext>, &'static str> {
    identity.authenticated_browser_context()
}

pub struct DesktopBrowserState {
    inner: Mutex<BrowserRuntimeState>,
    surface_creation_gates: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    chat_operation_gate: Mutex<()>,
    ui_thread: std::thread::ThreadId,
}

impl Default for DesktopBrowserState {
    fn default() -> Self {
        Self {
            inner: Mutex::default(),
            surface_creation_gates: Mutex::default(),
            chat_operation_gate: Mutex::default(),
            ui_thread: std::thread::current().id(),
        }
    }
}

#[derive(Default)]
struct BrowserRuntimeState {
    owner: Option<BrowserContext>,
    next_sequence: u64,
    instances: BTreeMap<String, BrowserInstanceSnapshot>,
    chat: ChatBrowserPool,
    document_offers: local_document::DocumentOffers,
    surface_sessions: BTreeMap<String, String>,
    surface_presentations: BTreeMap<String, BrowserSurfacePresentation>,
    execution_controls: BTreeMap<String, BrowserExecutionControl>,
    blocked_popups: VecDeque<BrowserBlockedPopupNotice>,
    controlled_navigation_grants: BTreeMap<String, Arc<Mutex<crate::browser_service::network::BrowserNavigationGrant>>>,
}

enum BrowserRuntimeChange {
    Legacy(BrowserRuntimeSnapshot),
    Chat,
}

#[derive(Debug, Clone)]
struct BrowserSurfacePresentation {
    token: u64,
    bounds: BrowserSurfaceBounds,
    opacity_percent: u8,
    visible: bool,
    visible_regions: Vec<BrowserSurfaceRegion>,
}

struct BrowserSurfaceSyncInput<'a> {
    current_url: Option<String>,
    owner: &'a BrowserContext,
    trace_id: &'a str,
    bounds: BrowserSurfaceBounds,
    opacity_percent: u8,
    visible: bool,
    visible_regions: Vec<BrowserSurfaceRegion>,
    presentation_token: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceClipDisposition {
    Stale,
    Show,
    Hide,
}

#[derive(Debug, Clone, Copy)]
struct BrowserExecutionControl {
    generation: u64,
    desired_running: bool,
}

enum BrowserExecutionAction {
    Restore {
        browser_instance_id: String,
        generation: u64,
    },
    Suspend {
        browser_instance_id: String,
        generation: u64,
    },
    Resume {
        browser_instance_id: String,
        generation: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SuspendTransition {
    state: BrowserExecutionState,
    schedule_resume: bool,
    restore_surface: bool,
}

fn suspend_transition(completion: SuspendCompletion, desired_running: bool) -> SuspendTransition {
    match (completion, desired_running) {
        (SuspendCompletion::Suspended, true) => SuspendTransition {
            state: BrowserExecutionState::SuspendPending,
            schedule_resume: true,
            restore_surface: false,
        },
        (SuspendCompletion::Suspended, false) => SuspendTransition {
            state: BrowserExecutionState::Suspended,
            schedule_resume: false,
            restore_surface: false,
        },
        (SuspendCompletion::Deferred | SuspendCompletion::Failed, true) => SuspendTransition {
            state: BrowserExecutionState::Running,
            schedule_resume: false,
            restore_surface: true,
        },
        (SuspendCompletion::Deferred | SuspendCompletion::Failed, false) => SuspendTransition {
            state: BrowserExecutionState::SuspendDeferred,
            schedule_resume: false,
            restore_surface: false,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceExecutionDecision {
    desired_running: bool,
    schedule_resume: bool,
}

fn surface_execution_decision(
    current: BrowserExecutionState,
    existing_desired_running: Option<bool>,
    visible: bool,
) -> SurfaceExecutionDecision {
    let desired_running = existing_desired_running.unwrap_or(true);
    SurfaceExecutionDecision {
        desired_running,
        schedule_resume: visible && desired_running && current == BrowserExecutionState::Suspended,
    }
}

fn should_restore_loaded_surface(
    current: BrowserExecutionState,
    became_desired_running: bool,
    has_visible_presentation: bool,
) -> bool {
    has_visible_presentation
        && (current == BrowserExecutionState::SuspendDeferred
            || (current == BrowserExecutionState::Running && became_desired_running))
}

fn next_surface_presentation_token() -> Result<u64, &'static str> {
    NEXT_SURFACE_PRESENTATION_TOKEN
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .map_err(|_| "browser.surface_token_exhausted")?
        .checked_add(1)
        .ok_or("browser.surface_token_exhausted")
}

impl DesktopBrowserState {
    pub fn clear(&self) -> Result<(), &'static str> {
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        state.chat.require_drained()?;
        *state = BrowserRuntimeState::default();
        Ok(())
    }

    pub fn handle_snapshot(
        &self,
        request: CommandEnvelope<BrowserSnapshotRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        validate_request(&request, BROWSER_SNAPSHOT_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let snapshot = self.with_scope(context, |state| state.snapshot())?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_create(
        &self,
        request: CommandEnvelope<BrowserCreateRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        validate_request(&request, BROWSER_CREATE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let now = ipc::unix_time_ms()?;
        let initial_url = request.payload.initial_url;
        if let Some(url) = &initial_url {
            require_manual_destination(url)?;
        }
        let snapshot = self.with_scope(context, |state| {
            state.require_personal_capacity()?;
            let browser_instance_id = loop {
                state.next_sequence = state
                    .next_sequence
                    .checked_add(1)
                    .ok_or("browser.instance_limit_reached")?;
                let candidate = format!("browser-{:016x}", state.next_sequence);
                if !state.instances.contains_key(&candidate) {
                    break candidate;
                }
            };
            let navigation_state = if initial_url.is_some() {
                BrowserNavigationState::Ready
            } else {
                BrowserNavigationState::Empty
            };
            let title = initial_url
                .as_deref()
                .map_or_else(|| "空白页".to_owned(), title_from_url);
            state.instances.insert(
                browser_instance_id.clone(),
                BrowserInstanceSnapshot {
                    browser_instance_id,
                    beichen_controlled: None,
                    title,
                    current_url: initial_url.clone(),
                    last_successful_url: None,
                    navigation_state,
                    execution_state: BrowserExecutionState::Unloaded,
                    created_at_unix_ms: now,
                    last_used_at_unix_ms: now,
                },
            );
            Ok::<BrowserRuntimeSnapshot, &'static str>(state.snapshot())
        })??;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_restore(
        &self,
        request: CommandEnvelope<BrowserRestoreRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        validate_request(&request, BROWSER_RESTORE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let now = ipc::unix_time_ms()?;
        let BrowserRestoreRequest {
            browser_instance_id,
            initial_url,
        } = request.payload;
        require_legacy_instance(&browser_instance_id)?;
        if let Some(url) = &initial_url {
            require_manual_destination(url)?;
        }
        let snapshot = self.with_scope(context, |state| {
            if !state.instances.contains_key(&browser_instance_id) {
                if is_beichen_browser_instance_id(&browser_instance_id) {
                    return Err("browser.controlled_instance_expired");
                }
                state.require_personal_capacity()?;
            }
            state
                .instances
                .entry(browser_instance_id.clone())
                .or_insert_with(|| BrowserInstanceSnapshot {
                    browser_instance_id,
                    beichen_controlled: None,
                    title: initial_url
                        .as_deref()
                        .map_or_else(|| "空白页".to_owned(), title_from_url),
                    current_url: initial_url.clone(),
                    last_successful_url: initial_url.clone(),
                    navigation_state: if initial_url.is_some() {
                        BrowserNavigationState::Ready
                    } else {
                        BrowserNavigationState::Empty
                    },
                    execution_state: BrowserExecutionState::Unloaded,
                    created_at_unix_ms: now,
                    last_used_at_unix_ms: now,
                });
            Ok::<BrowserRuntimeSnapshot, &'static str>(state.snapshot())
        })??;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_navigate(
        &self,
        request: CommandEnvelope<BrowserNavigateRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        validate_request(&request, BROWSER_NAVIGATE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let now = ipc::unix_time_ms()?;
        let BrowserNavigateRequest {
            browser_instance_id,
            url,
        } = request.payload;
        require_legacy_instance(&browser_instance_id)?;
        require_manual_destination(&url)?;
        self.require_controlled_destination(&browser_instance_id, &url)?;
        let snapshot = self.with_scope(context, |state| {
            let instance = state
                .instances
                .get_mut(&browser_instance_id)
                .ok_or("browser.instance_not_found")?;
            instance.title = title_from_url(&url);
            instance.current_url = Some(url);
            instance.navigation_state = BrowserNavigationState::Ready;
            instance.last_used_at_unix_ms = now;
            Ok::<BrowserRuntimeSnapshot, &'static str>(state.snapshot())
        })??;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_close(
        &self,
        request: CommandEnvelope<BrowserCloseRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        validate_request(&request, BROWSER_CLOSE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let browser_instance_id = request.payload.browser_instance_id;
        require_legacy_instance(&browser_instance_id)?;
        if is_beichen_browser_instance_id(&browser_instance_id) {
            return Err("browser.controlled_instance_requires_service_close");
        }
        let snapshot = self.with_scope(context, |state| {
            state.instances.remove(&browser_instance_id);
            state.surface_sessions.remove(&browser_instance_id);
            state.surface_presentations.remove(&browser_instance_id);
            state.execution_controls.remove(&browser_instance_id);
            state
                .blocked_popups
                .retain(|notice| notice.browser_instance_id != browser_instance_id);
            state.snapshot()
        })?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn validate_close_request(
        &self,
        request: &CommandEnvelope<BrowserCloseRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<(), &'static str> {
        validate_request(request, BROWSER_CLOSE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let _ = authenticated_context(context, personal_browser_available)?;
        require_legacy_instance(&request.payload.browser_instance_id)?;
        if is_beichen_browser_instance_id(&request.payload.browser_instance_id) {
            return Err("browser.controlled_instance_requires_service_close");
        }
        Ok(())
    }

    pub fn handle_refresh(
        &self,
        request: CommandEnvelope<BrowserRefreshRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserRuntimeSnapshot>, &'static str> {
        validate_request(&request, BROWSER_REFRESH_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let now = ipc::unix_time_ms()?;
        let browser_instance_id = request.payload.browser_instance_id;
        require_legacy_instance(&browser_instance_id)?;
        let snapshot = self.with_scope(context, |state| {
            let instance = state
                .instances
                .get_mut(&browser_instance_id)
                .ok_or("browser.instance_not_found")?;
            instance.last_used_at_unix_ms = now;
            Ok::<BrowserRuntimeSnapshot, &'static str>(state.snapshot())
        })??;
        CommandResponseEnvelope::succeeded(trace, request.command_id, snapshot)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_execution_reconcile(
        &self,
        app: &AppHandle,
        request: CommandEnvelope<BrowserExecutionReconcileRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserExecutionReconcileResult>, &'static str> {
        validate_request(&request, BROWSER_EXECUTION_RECONCILE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let running = request
            .payload
            .running_browser_instance_ids
            .into_iter()
            .collect::<BTreeSet<_>>();
        for id in &running {
            require_legacy_instance(id)?;
        }

        let actions = self.with_scope(context.clone(), |state| {
            if running
                .iter()
                .any(|browser_instance_id| !state.instances.contains_key(browser_instance_id))
            {
                return Err("browser.instance_not_found");
            }

            let browser_instance_ids = state.instances.keys()
                .filter(|id| !is_chat_browser_instance_id(id)).cloned().collect::<Vec<_>>();
            let mut actions = Vec::new();
            for browser_instance_id in browser_instance_ids {
                let desired_running = is_beichen_browser_instance_id(&browser_instance_id)
                    || running.contains(&browser_instance_id);
                let loaded = app
                    .get_webview(&surface_label(&browser_instance_id))
                    .is_some();
                let current = state
                    .instances
                    .get(&browser_instance_id)
                    .map(|instance| instance.execution_state)
                    .ok_or("browser.instance_not_found")?;
                let has_visible_presentation = state
                    .surface_presentations
                    .get(&browser_instance_id)
                    .is_some_and(|presentation| presentation.visible)
                    && state.surface_sessions.contains_key(&browser_instance_id);
                let control = state
                    .execution_controls
                    .entry(browser_instance_id.clone())
                    .or_insert(BrowserExecutionControl {
                        generation: 0,
                        desired_running,
                    });
                let became_desired_running = desired_running && !control.desired_running;
                control.desired_running = desired_running;

                let next = if !loaded {
                    control.generation = control.generation.saturating_add(1);
                    BrowserExecutionState::Unloaded
                } else if desired_running {
                    match current {
                        BrowserExecutionState::Suspended => {
                            control.generation = control.generation.saturating_add(1);
                            actions.push(BrowserExecutionAction::Resume {
                                browser_instance_id: browser_instance_id.clone(),
                                generation: control.generation,
                            });
                            BrowserExecutionState::SuspendPending
                        }
                        BrowserExecutionState::SuspendPending => {
                            BrowserExecutionState::SuspendPending
                        }
                        _ => {
                            if should_restore_loaded_surface(
                                current,
                                became_desired_running,
                                has_visible_presentation,
                            ) {
                                control.generation = control.generation.saturating_add(1);
                                actions.push(BrowserExecutionAction::Restore {
                                    browser_instance_id: browser_instance_id.clone(),
                                    generation: control.generation,
                                });
                                current
                            } else {
                                BrowserExecutionState::Running
                            }
                        }
                    }
                } else {
                    match current {
                        BrowserExecutionState::Suspended => BrowserExecutionState::Suspended,
                        BrowserExecutionState::SuspendPending => {
                            BrowserExecutionState::SuspendPending
                        }
                        _ => {
                            control.generation = control.generation.saturating_add(1);
                            actions.push(BrowserExecutionAction::Suspend {
                                browser_instance_id: browser_instance_id.clone(),
                                generation: control.generation,
                            });
                            BrowserExecutionState::SuspendPending
                        }
                    }
                };
                if let Some(instance) = state.instances.get_mut(&browser_instance_id) {
                    instance.execution_state = next;
                }
            }
            Ok::<Vec<BrowserExecutionAction>, &'static str>(actions)
        })??;

        for action in actions {
            let (browser_instance_id, generation, scheduled) = match action {
                BrowserExecutionAction::Restore {
                    browser_instance_id,
                    generation,
                } => {
                    let scheduled = self.restore_surface_for_execution(
                        app,
                        &context,
                        &browser_instance_id,
                        generation,
                    );
                    (browser_instance_id, generation, scheduled)
                }
                BrowserExecutionAction::Suspend {
                    browser_instance_id,
                    generation,
                } => {
                    let scheduled = self.schedule_suspend(
                        app,
                        context.clone(),
                        browser_instance_id.clone(),
                        generation,
                    );
                    (browser_instance_id, generation, scheduled)
                }
                BrowserExecutionAction::Resume {
                    browser_instance_id,
                    generation,
                } => {
                    let scheduled = self.schedule_resume(
                        app,
                        context.clone(),
                        browser_instance_id.clone(),
                        generation,
                    );
                    (browser_instance_id, generation, scheduled)
                }
            };
            if scheduled.is_err() {
                self.defer_execution_action(app, &context, &browser_instance_id, generation)?;
            }
        }

        let (result, snapshot) = self.with_scope(context, |state| {
            (state.execution_result(), state.snapshot())
        })?;
        emit_runtime_snapshot(app, snapshot);
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_surface_sync(
        &self,
        app: &AppHandle,
        request: CommandEnvelope<BrowserSurfaceSyncRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserSurfaceActionResult>, &'static str> {
        validate_request(&request, BROWSER_SURFACE_SYNC_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = self.sync_surface_for_owner(app, request.payload, context, None, &trace.trace_id)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn sync_surface_for_owner(
        &self,
        app: &AppHandle,
        payload: BrowserSurfaceSyncRequest,
        context: BrowserContext,
        chat_page: Option<&str>,
        trace_id: &str,
    ) -> Result<BrowserSurfaceActionResult, &'static str> {
        let BrowserSurfaceSyncRequest {
            browser_instance_id,
            surface_session_id,
            bounds,
            opacity_percent,
            visible,
            visible_regions,
        } = payload;
        let (
            current_url,
            should_sync,
            presentation_token,
            execution_state,
            execution_desired,
            resume_generation,
        ) = self.with_scope(context.clone(), |state| {
            state.chat.require_access(chat_page, &browser_instance_id)?;
            let (current_url, current_execution_state) = state
                .instances
                .get(&browser_instance_id)
                .map(|instance| (instance.current_url.clone(), instance.execution_state))
                .ok_or("browser.instance_not_found")?;
            let current_session = state.surface_sessions.get(&browser_instance_id);
            let controlled_chat = is_controlled_chat_browser_instance_id(&browser_instance_id);
            let same_chat_view = !controlled_chat || state.chat.conversation_presentations
                .get(&browser_instance_id).map(String::as_str) == chat_page;
            let should_sync = visible
                || current_session.is_none()
                || (same_chat_view && current_session == Some(&surface_session_id));
            if visible || current_session.is_none() {
                state
                    .surface_sessions
                    .insert(browser_instance_id.clone(), surface_session_id);
                if controlled_chat && let Some(page) = chat_page {
                    state.chat.conversation_presentations.insert(browser_instance_id.clone(), page.to_owned());
                }
            }
            let presentation_token = if should_sync {
                let token = next_surface_presentation_token()?;
                state.surface_presentations.insert(
                    browser_instance_id.clone(),
                    BrowserSurfacePresentation {
                        token,
                        bounds,
                        opacity_percent,
                        visible,
                        visible_regions: visible_regions.clone(),
                    },
                );
                Some(token)
            } else {
                None
            };

            let mut execution_state = current_execution_state;
            let mut execution_desired = true;
            let mut resume_generation = None;
            if visible {
                let decision = surface_execution_decision(
                    current_execution_state,
                    state
                        .execution_controls
                        .get(&browser_instance_id)
                        .map(|control| control.desired_running),
                    visible,
                );
                let control = state
                    .execution_controls
                    .entry(browser_instance_id.clone())
                    .or_insert(BrowserExecutionControl {
                        generation: 0,
                        desired_running: true,
                    });
                execution_desired = decision.desired_running;
                if decision.schedule_resume {
                    control.generation = control.generation.saturating_add(1);
                    resume_generation = Some(control.generation);
                    execution_state = BrowserExecutionState::SuspendPending;
                    if let Some(instance) = state.instances.get_mut(&browser_instance_id) {
                        instance.execution_state = execution_state;
                    }
                }
            }
            Ok::<
                (
                    Option<String>,
                    bool,
                    Option<u64>,
                    BrowserExecutionState,
                    bool,
                    Option<u64>,
                ),
                &'static str,
            >((
                current_url,
                should_sync,
                presentation_token,
                execution_state,
                execution_desired,
                resume_generation,
            ))
        })??;
        if !should_sync {
            let result = BrowserSurfaceActionResult {
                browser_instance_id,
                attached: false,
                visible: false,
                execution_state,
            };
            return Ok(result);
        }
        let presentation_token = presentation_token.ok_or("browser.surface_token_unavailable")?;

        if local_document::is_document(&browser_instance_id) {
            return self.sync_document_surface(app, &browser_instance_id, presentation_token);
        }

        if visible && !execution_desired {
            self.hide_surface(app, &browser_instance_id)?;
            let attached = app
                .get_webview(&surface_label(&browser_instance_id))
                .is_some();
            let result = BrowserSurfaceActionResult {
                browser_instance_id,
                attached,
                visible: false,
                execution_state,
            };
            return Ok(result);
        }

        if let Some(generation) = resume_generation {
            let mut resume_state = BrowserExecutionState::SuspendPending;
            if self
                .schedule_resume(
                    app,
                    context.clone(),
                    browser_instance_id.clone(),
                    generation,
                )
                .is_err()
            {
                self.defer_execution_action(app, &context, &browser_instance_id, generation)?;
                resume_state = self.with_scope(context.clone(), |state| {
                    state
                        .instances
                        .get(&browser_instance_id)
                        .map(|instance| instance.execution_state)
                        .unwrap_or(BrowserExecutionState::Unloaded)
                })?;
            }
            let attached = app
                .get_webview(&surface_label(&browser_instance_id))
                .is_some();
            let result = BrowserSurfaceActionResult {
                browser_instance_id,
                attached,
                visible: false,
                execution_state: resume_state,
            };
            return Ok(result);
        }
        if visible && execution_state == BrowserExecutionState::SuspendPending {
            let attached = app
                .get_webview(&surface_label(&browser_instance_id))
                .is_some();
            let result = BrowserSurfaceActionResult {
                browser_instance_id,
                attached,
                visible: false,
                execution_state,
            };
            return Ok(result);
        }

        let result = self.sync_surface(
            app,
            &browser_instance_id,
            BrowserSurfaceSyncInput {
                current_url,
                owner: &context,
                trace_id,
                bounds,
                opacity_percent,
                visible,
                visible_regions,
                presentation_token,
            },
        )?;
        let actual_execution_state = if result.attached {
            self.complete_surface_attachment(app, &context, &browser_instance_id)?
        } else {
            execution_state
        };
        Ok(BrowserSurfaceActionResult {
            execution_state: actual_execution_state,
            ..result
        })
    }

    pub fn handle_surface_release(
        &self,
        app: &AppHandle,
        request: CommandEnvelope<BrowserSurfaceReleaseRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserSurfaceActionResult>, &'static str> {
        validate_request(&request, BROWSER_SURFACE_RELEASE_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let result = self.release_surface_for_owner(app, request.payload, context, None)?;
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn release_surface_for_owner(
        &self,
        app: &AppHandle,
        payload: BrowserSurfaceReleaseRequest,
        context: BrowserContext,
        chat_page: Option<&str>,
    ) -> Result<BrowserSurfaceActionResult, &'static str> {
        let browser_instance_id = payload.browser_instance_id;
        let surface_session_id = payload.surface_session_id;
        let (should_release, execution_state) = self.with_scope(context, |state| {
            state.chat.require_access(chat_page, &browser_instance_id)?;
            let same_chat_view = !is_controlled_chat_browser_instance_id(&browser_instance_id)
                || state.chat.conversation_presentations
                    .get(&browser_instance_id).map(String::as_str) == chat_page;
            let should_release = same_chat_view
                && state.release_surface_session(&browser_instance_id, &surface_session_id);
            if should_release {
                state.surface_presentations.remove(&browser_instance_id);
                state.chat.conversation_presentations.remove(&browser_instance_id);
            }
            let execution_state = state
                .instances
                .get(&browser_instance_id)
                .map(|instance| instance.execution_state)
                .unwrap_or(BrowserExecutionState::Unloaded);
            Ok::<_, &'static str>((should_release, execution_state))
        })??;
        if should_release {
            self.hide_surface(app, &browser_instance_id)?;
        }
        Ok(BrowserSurfaceActionResult {
            browser_instance_id,
            attached: false,
            visible: false,
            execution_state,
        })
    }

    pub fn handle_surface_unload(
        &self,
        app: &AppHandle,
        request: CommandEnvelope<BrowserSurfaceUnloadRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserSurfaceActionResult>, &'static str> {
        validate_request(&request, BROWSER_SURFACE_UNLOAD_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let browser_instance_id = request.payload.browser_instance_id;
        require_legacy_instance(&browser_instance_id)?;
        let controlled = self.with_scope(context, |state| {
            if state.detach_controlled_view(&browser_instance_id) {
                return true;
            }
            state.surface_sessions.remove(&browser_instance_id);
            state.surface_presentations.remove(&browser_instance_id);
            let control = state
                .execution_controls
                .entry(browser_instance_id.clone())
                .or_insert(BrowserExecutionControl {
                    generation: 0,
                    desired_running: false,
                });
            control.generation = control.generation.saturating_add(1);
            control.desired_running = false;
            if let Some(instance) = state.instances.get_mut(&browser_instance_id) {
                instance.execution_state = BrowserExecutionState::Unloaded;
            }
            false
        })?;
        if controlled {
            self.hide_surface(app, &browser_instance_id)?;
        } else {
            self.release_surface(app, &browser_instance_id)?;
        }
        let result = BrowserSurfaceActionResult {
            browser_instance_id,
            attached: false,
            visible: false,
            execution_state: if controlled { BrowserExecutionState::Running } else { BrowserExecutionState::Unloaded },
        };
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn navigate_surface(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        url: &str,
    ) -> Result<(), &'static str> {
        require_manual_destination(url)?;
        self.require_controlled_destination(browser_instance_id, url)?;
        let Some(webview) = app.get_webview(&surface_label(browser_instance_id)) else {
            return Ok(());
        };
        let url = url
            .parse::<Url>()
            .map_err(|_| "browser.navigation_failed")?;
        webview
            .navigate(url)
            .map_err(|_| "browser.navigation_failed")
    }

    pub fn refresh_surface(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
    ) -> Result<(), &'static str> {
        let Some(webview) = app.get_webview(&surface_label(browser_instance_id)) else {
            return Err("browser.surface_unavailable");
        };
        let url = webview.url().map_err(|_| "browser.refresh_failed")?;
        if url.as_str() != "about:blank" {
            require_manual_destination(url.as_str())?;
        }
        webview.reload().map_err(|_| "browser.refresh_failed")
    }

    pub fn release_surface(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
    ) -> Result<(), &'static str> {
        require_legacy_instance(browser_instance_id)?;
        if is_beichen_browser_instance_id(browser_instance_id) {
            return Err("browser.controlled_instance_requires_service_close");
        }
        if let Some(webview) = app.get_webview(&surface_label(browser_instance_id)) {
            webview
                .close()
                .map_err(|_| "browser.surface_close_failed")?;
        }
        Ok(())
    }

    fn hide_surface(&self, app: &AppHandle, browser_instance_id: &str) -> Result<(), &'static str> {
        if local_document::is_document(browser_instance_id) {
            return self.hide_document_surface(app, browser_instance_id);
        }
        if let Some(webview) = app.get_webview(&surface_label(browser_instance_id)) {
            webview.hide().map_err(|_| "browser.surface_hide_failed")?;
        }
        Ok(())
    }

    pub fn release_all_surfaces(&self, app: &AppHandle) -> Result<(), &'static str> {
        // Account/mode teardown, not ordinary instance deletion or window close.
        let chat = self.release_chat_owner(app);
        let personal = self.release_all_surfaces_with(|id| self.release_surface(app, id));
        chat.and(personal)
    }

    pub(crate) fn cleanup_owned_surface(
        &self,
        app: &AppHandle,
        person_id: &str,
        browser_instance_id: &str,
    ) -> Result<(), &'static str> {
        self.cleanup_owned_surface_with(person_id, browser_instance_id, || {
            self.release_surface(app, browser_instance_id)
        })
    }

    fn cleanup_owned_surface_with(
        &self,
        person_id: &str,
        browser_instance_id: &str,
        release: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        require_legacy_instance(browser_instance_id)?;
        if is_beichen_browser_instance_id(browser_instance_id) {
            return Err("browser.controlled_instance_requires_service_close");
        }
        let gate = self.surface_creation_gate(browser_instance_id)?;
        let result = (|| {
            let _creation = gate.lock().map_err(|_| "browser.surface_creation_unavailable")?;
            let owner = {
                let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
                if !state.instances.contains_key(browser_instance_id) { return Ok(()); }
                state.owner.as_ref().filter(|owner| owner.person_id == person_id)
                    .cloned().ok_or("browser.scope_changed")?
            };
            // Cleanup is confined to the retained owner, not a fresh login.
            // Keep the original record when closing the native surface fails.
            release()?;
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(&owner) { return Err("browser.scope_changed"); }
            state.instances.remove(browser_instance_id);
            state.surface_sessions.remove(browser_instance_id);
            state.surface_presentations.remove(browser_instance_id);
            state.execution_controls.remove(browser_instance_id);
            state.blocked_popups.retain(|notice| notice.browser_instance_id != browser_instance_id);
            Ok(())
        })();
        self.retire_surface_creation_gate(browser_instance_id, &gate);
        result
    }

    fn release_all_surfaces_with(
        &self,
        mut release: impl FnMut(&str) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let browser_instance_ids = {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            state.instances.keys()
                .filter(|id| !is_beichen_browser_instance_id(id) && !is_chat_browser_instance_id(id))
                .cloned().collect::<Vec<_>>()
        };
        let mut first_error = None;
        for browser_instance_id in browser_instance_ids {
            if let Err(code) = release(&browser_instance_id) {
                first_error.get_or_insert(code);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    #[cfg(all(feature = "browser-service-real-e2e", windows))]
    pub(crate) fn real_e2e_navigation_finished(
        &self,
        context: &BrowserContext,
        browser_instance_id: &str,
        expected_url: &str,
    ) -> Result<bool, &'static str> {
        let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        Ok(state.owner.as_ref() == Some(context)
            && state
                .instances
                .get(browser_instance_id)
                .is_some_and(|instance| {
                    instance.last_successful_url.as_deref() == Some(expected_url)
                }))
    }

    pub fn handle_popup_blocked(
        &self,
        request: CommandEnvelope<BrowserPopupBlockedRequest>,
        context: Option<BrowserContext>,
        personal_browser_available: bool,
    ) -> Result<CommandResponseEnvelope<BrowserBlockedPopupNotice>, &'static str> {
        validate_request(&request, BROWSER_POPUP_BLOCKED_COMMAND)?;
        request
            .payload
            .validate()
            .map_err(|_| "browser.request_invalid")?;
        let context = authenticated_context(context, personal_browser_available)?;
        let trace = request
            .trace
            .child(ipc::random_hex(8)?)
            .map_err(|_| "desktop.trace_unavailable")?;
        let now = ipc::unix_time_ms()?;
        let BrowserPopupBlockedRequest {
            browser_instance_id,
            requested_url,
        } = request.payload;
        require_legacy_instance(&browser_instance_id)?;
        let notice = self.with_scope(context, |state| {
            let instance = state
                .instances
                .get_mut(&browser_instance_id)
                .ok_or("browser.instance_not_found")?;
            instance.navigation_state = BrowserNavigationState::PopupBlocked;
            instance.last_used_at_unix_ms = now;
            let notice = BrowserBlockedPopupNotice {
                browser_instance_id,
                requested_url,
                message: BROWSER_POPUP_BLOCKED_MESSAGE.to_owned(),
                blocked_at_unix_ms: now,
            };
            state.blocked_popups.push_front(notice.clone());
            while state.blocked_popups.len() > BROWSER_MAX_BLOCKED_POPUPS {
                let _ = state.blocked_popups.pop_back();
            }
            Ok::<BrowserBlockedPopupNotice, &'static str>(notice)
        })??;
        CommandResponseEnvelope::succeeded(trace, request.command_id, notice)
            .map_err(|_| "desktop.response_envelope_unavailable")
    }

    fn restore_surface_for_execution(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        browser_instance_id: &str,
        generation: u64,
    ) -> Result<(), &'static str> {
        let restore = {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context) {
                return Ok(());
            }
            let Some(control) = state.execution_controls.get(browser_instance_id) else {
                return Ok(());
            };
            if control.generation != generation || !control.desired_running {
                return Ok(());
            }
            if !state.surface_sessions.contains_key(browser_instance_id) {
                return Ok(());
            }
            let Some(presentation) = state
                .surface_presentations
                .get(browser_instance_id)
                .filter(|presentation| presentation.visible)
                .cloned()
            else {
                return Ok(());
            };
            Some(presentation)
        };
        let Some(presentation) = restore else {
            return Ok(());
        };
        let result = self.sync_attached_surface(app, browser_instance_id, &presentation)?;
        if result.is_none() {
            return Ok(());
        }
        let _ = self.complete_surface_attachment(app, context, browser_instance_id)?;
        Ok(())
    }

    fn schedule_suspend(
        &self,
        app: &AppHandle,
        context: BrowserContext,
        browser_instance_id: String,
        generation: u64,
    ) -> Result<(), &'static str> {
        let webview = app
            .get_webview(&surface_label(&browser_instance_id))
            .ok_or("browser.surface_unavailable")?;
        webview.hide().map_err(|_| "browser.surface_hide_failed")?;

        #[cfg(windows)]
        {
            let app = app.clone();
            webview
                .with_webview(move |platform_webview| {
                    let complete = move |completion| {
                        queue_browser_execution_completion(move || {
                            app.state::<DesktopBrowserState>().complete_suspend(
                                &app,
                                &context,
                                &browser_instance_id,
                                generation,
                                completion,
                            );
                        });
                    };
                    if request_suspend(&platform_webview.controller(), complete.clone()).is_err() {
                        complete(SuspendCompletion::Failed);
                    }
                })
                .map_err(|_| "browser.execution_schedule_failed")?;
            Ok(())
        }

        #[cfg(not(windows))]
        {
            let _ = (context, browser_instance_id, generation);
            Err("browser.execution_unsupported")
        }
    }

    fn schedule_resume(
        &self,
        app: &AppHandle,
        context: BrowserContext,
        browser_instance_id: String,
        generation: u64,
    ) -> Result<(), &'static str> {
        let webview = app
            .get_webview(&surface_label(&browser_instance_id))
            .ok_or("browser.surface_unavailable")?;

        #[cfg(windows)]
        {
            let app = app.clone();
            webview
                .with_webview(move |platform_webview| {
                    let resumed = resume_if_suspended(&platform_webview.controller()).is_ok();
                    queue_browser_execution_completion(move || {
                        app.state::<DesktopBrowserState>().complete_resume(
                            &app,
                            &context,
                            &browser_instance_id,
                            generation,
                            resumed,
                        );
                    });
                })
                .map_err(|_| "browser.execution_schedule_failed")?;
            Ok(())
        }

        #[cfg(not(windows))]
        {
            let _ = (app, context, browser_instance_id, generation);
            Err("browser.execution_unsupported")
        }
    }

    fn complete_suspend(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        browser_instance_id: &str,
        generation: u64,
        completion: SuspendCompletion,
    ) {
        let (snapshot, schedule_resume, restore_surface) = {
            let Ok(mut state) = self.inner.lock() else {
                return;
            };
            if state.owner.as_ref() != Some(context) {
                return;
            }
            let Some(control) = state.execution_controls.get(browser_instance_id).copied() else {
                return;
            };
            if control.generation != generation {
                return;
            }

            let transition = suspend_transition(completion, control.desired_running);
            if let Some(instance) = state.instances.get_mut(browser_instance_id) {
                instance.execution_state = transition.state;
            } else {
                return;
            }
            (
                state.snapshot(),
                transition.schedule_resume,
                transition.restore_surface,
            )
        };
        emit_runtime_snapshot(app, snapshot);

        if schedule_resume
            && self
                .schedule_resume(
                    app,
                    context.clone(),
                    browser_instance_id.to_owned(),
                    generation,
                )
                .is_err()
        {
            let _ = self.defer_execution_action(app, context, browser_instance_id, generation);
        } else if restore_surface {
            let _ = self.restore_surface_presentation(app, context, browser_instance_id, generation);
        }
    }

    fn complete_resume(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        browser_instance_id: &str,
        generation: u64,
        resumed: bool,
    ) {
        let mut schedule_suspend = None;
        let mut restore_surface = false;
        let snapshot = {
            let Ok(mut state) = self.inner.lock() else {
                return;
            };
            if state.owner.as_ref() != Some(context) {
                return;
            }
            let Some(control) = state.execution_controls.get_mut(browser_instance_id) else {
                return;
            };
            if control.generation != generation {
                return;
            }
            let desired_running = control.desired_running;
            let next = if !resumed {
                BrowserExecutionState::Suspended
            } else if desired_running {
                restore_surface = true;
                BrowserExecutionState::Running
            } else {
                control.generation = control.generation.saturating_add(1);
                schedule_suspend = Some(control.generation);
                BrowserExecutionState::SuspendPending
            };
            if let Some(instance) = state.instances.get_mut(browser_instance_id) {
                instance.execution_state = next;
            } else {
                return;
            }
            state.snapshot()
        };
        emit_runtime_snapshot(app, snapshot);

        if let Some(next_generation) = schedule_suspend {
            if self
                .schedule_suspend(
                    app,
                    context.clone(),
                    browser_instance_id.to_owned(),
                    next_generation,
                )
                .is_err()
            {
                let _ =
                    self.defer_execution_action(app, context, browser_instance_id, next_generation);
            }
        } else if restore_surface {
            let _ = self.restore_surface_presentation(app, context, browser_instance_id, generation);
        }
    }

    fn defer_execution_action(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        browser_instance_id: &str,
        generation: u64,
    ) -> Result<(), &'static str> {
        let loaded = app
            .get_webview(&surface_label(browser_instance_id))
            .is_some();
        let snapshot = {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context) {
                return Ok(());
            }
            let Some(control) = state.execution_controls.get(browser_instance_id) else {
                return Ok(());
            };
            if control.generation != generation {
                return Ok(());
            }
            let next = if !loaded {
                BrowserExecutionState::Unloaded
            } else if control.desired_running {
                BrowserExecutionState::Suspended
            } else {
                BrowserExecutionState::SuspendDeferred
            };
            if let Some(instance) = state.instances.get_mut(browser_instance_id) {
                instance.execution_state = next;
            }
            state.snapshot()
        };
        emit_runtime_snapshot(app, snapshot);
        Ok(())
    }

    fn complete_surface_attachment(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        browser_instance_id: &str,
    ) -> Result<BrowserExecutionState, &'static str> {
        let (next, suspend_generation, change) = {
            let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context) {
                return Err("browser.context_changed");
            }
            if !state.instances.contains_key(browser_instance_id) {
                return Err("browser.instance_not_found");
            }
            let control = state
                .execution_controls
                .entry(browser_instance_id.to_owned())
                .or_insert(BrowserExecutionControl {
                    generation: 0,
                    desired_running: true,
                });
            let suspend_generation = if control.desired_running {
                None
            } else {
                control.generation = control.generation.saturating_add(1);
                Some(control.generation)
            };
            let next = if suspend_generation.is_some() {
                BrowserExecutionState::SuspendPending
            } else {
                BrowserExecutionState::Running
            };
            let changed = if let Some(instance) = state.instances.get_mut(browser_instance_id) {
                let changed = instance.execution_state != next;
                instance.execution_state = next;
                changed
            } else {
                false
            };
            let change = (changed || !is_chat_browser_instance_id(browser_instance_id))
                .then(|| state.runtime_change_for(browser_instance_id));
            (next, suspend_generation, change)
        };
        if let Some(change) = change {
            emit_browser_runtime_change(app, change);
        }

        if let Some(generation) = suspend_generation
            && self
                .schedule_suspend(
                    app,
                    context.clone(),
                    browser_instance_id.to_owned(),
                    generation,
                )
                .is_err()
        {
            self.defer_execution_action(app, context, browser_instance_id, generation)?;
            return self.current_execution_state(context, browser_instance_id);
        }
        Ok(next)
    }

    fn current_execution_state(
        &self,
        context: &BrowserContext,
        browser_instance_id: &str,
    ) -> Result<BrowserExecutionState, &'static str> {
        let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        if state.owner.as_ref() != Some(context) {
            return Err("browser.context_changed");
        }
        state
            .instances
            .get(browser_instance_id)
            .map(|instance| instance.execution_state)
            .ok_or("browser.instance_not_found")
    }

    fn surface_creation_gate(
        &self,
        browser_instance_id: &str,
    ) -> Result<Arc<Mutex<()>>, &'static str> {
        let mut gates = self
            .surface_creation_gates
            .lock()
            .map_err(|_| "browser.surface_creation_unavailable")?;
        Ok(gates
            .entry(browser_instance_id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone())
    }

    fn retire_surface_creation_gate(
        &self,
        browser_instance_id: &str,
        completed_gate: &Arc<Mutex<()>>,
    ) {
        let Ok(mut gates) = self.surface_creation_gates.lock() else {
            return;
        };
        let can_remove = gates.get(browser_instance_id).is_some_and(|registered| {
            Arc::ptr_eq(registered, completed_gate) && Arc::strong_count(registered) == 2
        });
        if can_remove {
            gates.remove(browser_instance_id);
        }
    }

    fn surface_clip_disposition(
        &self,
        browser_instance_id: &str,
        presentation_token: u64,
    ) -> SurfaceClipDisposition {
        let Ok(state) = self.inner.lock() else {
            return SurfaceClipDisposition::Stale;
        };
        state.surface_clip_disposition(browser_instance_id, presentation_token)
    }

    fn restore_surface_presentation(
        &self,
        app: &AppHandle,
        context: &BrowserContext,
        browser_instance_id: &str,
        generation: u64,
    ) -> Result<(), &'static str> {
        let presentation = {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.owner.as_ref() != Some(context)
                || !state.execution_controls.get(browser_instance_id).is_some_and(|control| {
                    control.generation == generation && control.desired_running
                })
                || !state.surface_sessions.contains_key(browser_instance_id)
            {
                return Ok(());
            }
            state
                .surface_presentations
                .get(browser_instance_id)
                .cloned()
        };
        let Some(presentation) = presentation else {
            return Ok(());
        };
        if !presentation.visible {
            return self.hide_surface(app, browser_instance_id);
        }
        let _ = self.sync_attached_surface(app, browser_instance_id, &presentation)?;
        Ok(())
    }

    fn apply_surface_clip(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        bounds: BrowserSurfaceBounds,
        visible_regions: &[BrowserSurfaceRegion],
        presentation_token: u64,
    ) -> Result<(), &'static str> {
        let webview = app
            .get_webview(&surface_label(browser_instance_id))
            .ok_or("browser.surface_unavailable")?;
        {
            let state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
            if state.surface_clip_disposition(browser_instance_id, presentation_token)
                == SurfaceClipDisposition::Stale
            {
                return Ok(());
            }
            webview.hide().map_err(|_| "browser.surface_hide_failed")?;
        }

        #[cfg(windows)]
        {
            let clip = ClipRegion::new(
                bounds.width,
                bounds.height,
                visible_regions
                    .iter()
                    .map(|region| ClipRect {
                        x: region.x,
                        y: region.y,
                        width: region.width,
                        height: region.height,
                    })
                    .collect(),
            )
            .map_err(|_| "browser.surface_clip_invalid")?;
            let clip_app = app.clone();
            let clip_label = surface_label(browser_instance_id);
            let clip_instance_id = browser_instance_id.to_owned();
            webview
                .with_webview(move |platform_webview| {
                    if clip_app.get_webview(&clip_label).is_none() {
                        return;
                    }
                    let state = clip_app.state::<DesktopBrowserState>();
                    if state.surface_clip_disposition(&clip_instance_id, presentation_token)
                        == SurfaceClipDisposition::Stale
                    {
                        return;
                    }
                    let controller = platform_webview.controller();
                    let applied = apply_clip_region(&controller, &clip).is_ok();
                    let visible = match state.surface_clip_disposition(&clip_instance_id, presentation_token) {
                        SurfaceClipDisposition::Stale => return,
                        SurfaceClipDisposition::Show => applied,
                        SurfaceClipDisposition::Hide => false,
                    };
                    // The inline Wry callback may already hold this webview's
                    // dispatcher lock. Do not reenter it via show() or hide().
                    let _ = set_child_surface_visible(&controller, visible);
                })
                .map_err(|_| "browser.surface_clip_failed")?;
            Ok(())
        }

        #[cfg(not(windows))]
        {
            let is_full = visible_regions
                == [BrowserSurfaceRegion {
                    x: 0,
                    y: 0,
                    width: bounds.width,
                    height: bounds.height,
                }];
            if is_full {
                match self.surface_clip_disposition(browser_instance_id, presentation_token) {
                    SurfaceClipDisposition::Stale => Ok(()),
                    SurfaceClipDisposition::Show => {
                        webview.show().map_err(|_| "browser.surface_show_failed")
                    }
                    SurfaceClipDisposition::Hide => {
                        webview.hide().map_err(|_| "browser.surface_hide_failed")
                    }
                }
            } else {
                Err("browser.surface_clip_unsupported")
            }
        }
    }

    fn sync_attached_surface(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        presentation: &BrowserSurfacePresentation,
    ) -> Result<Option<BrowserSurfaceActionResult>, &'static str> {
        let Some(webview) = app.get_webview(&surface_label(browser_instance_id)) else {
            return Ok(None);
        };
        let bounds = presentation.bounds;
        webview
            .set_position(LogicalPosition::new(
                f64::from(bounds.x),
                f64::from(bounds.y),
            ))
            .and_then(|()| {
                webview.set_size(LogicalSize::new(
                    f64::from(bounds.width),
                    f64::from(bounds.height),
                ))
            })
            .map_err(|_| "browser.surface_bounds_failed")?;
        apply_browser_surface_opacity(&webview, presentation.opacity_percent)?;
        if presentation.visible {
            self.apply_surface_clip(
                app,
                browser_instance_id,
                bounds,
                &presentation.visible_regions,
                presentation.token,
            )?;
        } else {
            webview.hide().map_err(|_| "browser.surface_hide_failed")?;
        }
        Ok(Some(BrowserSurfaceActionResult {
            browser_instance_id: browser_instance_id.to_owned(),
            attached: true,
            visible: presentation.visible,
            execution_state: BrowserExecutionState::Running,
        }))
    }

    fn sync_surface(
        &self,
        app: &AppHandle,
        browser_instance_id: &str,
        input: BrowserSurfaceSyncInput<'_>,
    ) -> Result<BrowserSurfaceActionResult, &'static str> {
        let BrowserSurfaceSyncInput {
            current_url,
            owner,
            trace_id,
            bounds,
            opacity_percent,
            visible,
            visible_regions,
            presentation_token,
        } = input;
        if let Some(url) = &current_url {
            require_manual_destination(url)?;
        }
        let presentation = BrowserSurfacePresentation {
            token: presentation_token,
            bounds,
            opacity_percent,
            visible,
            visible_regions,
        };
        if let Some(result) = self.sync_attached_surface(app, browser_instance_id, &presentation)? {
            return Ok(result);
        }
        if is_beichen_browser_instance_id(browser_instance_id)
            || is_controlled_chat_browser_instance_id(browser_instance_id)
        {
            return Err("browser.controlled_instance_expired");
        }

        if !presentation.visible {
            return Ok(BrowserSurfaceActionResult {
                browser_instance_id: browser_instance_id.to_owned(),
                attached: false,
                visible: false,
                execution_state: BrowserExecutionState::Unloaded,
            });
        }

        let creation_gate = self.surface_creation_gate(browser_instance_id)?;
        let diagnostic = BrowserOpenDiagnostics {
            app: Some(app),
            caller: BrowserOpenCaller::Personal,
            trace_id: Some(trace_id),
        };
        let result = match creation_gate.lock() {
            Ok(_creation_guard) => (|| {
                // Another surface_sync may have completed while this caller was
                // waiting. Reuse that child instead of creating the same label twice.
                if let Some(result) =
                    self.sync_attached_surface(app, browser_instance_id, &presentation)?
                {
                    return Ok(result);
                }

                let initial_url = current_url
                    .as_deref()
                    .unwrap_or("about:blank")
                    .parse::<Url>()
                    .map_err(|_| "browser.navigation_failed")?;
                let parent = app
                    .get_window(MAIN_WEBVIEW_LABEL)
                    .ok_or_else(|| diagnostic.fail(BrowserOpenStage::NativeCreate, "browser.parent_window_unavailable"))?;
                let profile = storage::open_profile(owner)
                    .map_err(|error| diagnostic.fail(BrowserOpenStage::ProfileStorage, error))?;
                profile_attestation::check_profile_preflight(app, &profile)
                    .map_err(|error| diagnostic.fail(BrowserOpenStage::ProfilePreflight, error))?;
                let loader_path = profile.webview_loader_path()
                    .map_err(|error| diagnostic.fail(BrowserOpenStage::ProfilePreflight, error))?;
                let webview = parent
                    .add_child(
                        browser_webview_builder(
                            app,
                            browser_instance_id,
                            loader_path,
                            presentation.opacity_percent,
                            None,
                        ),
                        LogicalPosition::new(
                            f64::from(presentation.bounds.x),
                            f64::from(presentation.bounds.y),
                        ),
                        LogicalSize::new(
                            f64::from(presentation.bounds.width),
                            f64::from(presentation.bounds.height),
                        ),
                    )
                    .map_err(|error| diagnostic.fail(
                        BrowserOpenStage::NativeCreate,
                        BrowserOpenCause::tauri("browser.surface_create_failed", &error),
                    ))?;
                if let Err(error) = profile_attestation::check_created_browser(&webview, &profile) {
                    let _ = webview.close();
                    return Err(diagnostic.fail(BrowserOpenStage::ControllerAttestation, error));
                }
                // Never allow the initial network load before the native fence
                // is installed. A failed fence leaves no unguarded child behind.
                if let Err(error) = install_manual_request_guard(&webview) {
                    let _ = webview.close();
                    return Err(diagnostic.fail(BrowserOpenStage::RequestGuard, error));
                }
                if initial_url.as_str() != "about:blank"
                    && let Err(error) = webview.navigate(initial_url)
                {
                    let _ = webview.close();
                    return Err(diagnostic.fail(
                        BrowserOpenStage::InitialNavigation,
                        BrowserOpenCause::tauri("browser.navigation_failed", &error),
                    ));
                }
                webview.hide().map_err(|_| "browser.surface_hide_failed")?;
                apply_browser_surface_opacity(&webview, presentation.opacity_percent)?;
                self.apply_surface_clip(
                    app,
                    browser_instance_id,
                    presentation.bounds,
                    &presentation.visible_regions,
                    presentation.token,
                )?;
                Ok(BrowserSurfaceActionResult {
                    browser_instance_id: browser_instance_id.to_owned(),
                    attached: true,
                    visible: true,
                    execution_state: BrowserExecutionState::Running,
                })
            })(),
            Err(_) => Err("browser.surface_creation_unavailable"),
        };
        self.retire_surface_creation_gate(browser_instance_id, &creation_gate);
        result
    }

    fn record_navigation_started(
        &self,
        browser_instance_id: &str,
        url: &str,
    ) -> Result<Option<BrowserRuntimeChange>, &'static str> {
        let now = ipc::unix_time_ms()?;
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        let Some(instance) = state.instances.get_mut(browser_instance_id) else {
            return Ok(None);
        };
        instance.current_url = Some(url.to_owned());
        instance.navigation_state = BrowserNavigationState::Ready;
        instance.last_used_at_unix_ms = now;
        Ok(Some(state.runtime_change_for(browser_instance_id)))
    }

    fn record_navigation_finished(
        &self,
        browser_instance_id: &str,
        url: &str,
    ) -> Result<Option<BrowserRuntimeChange>, &'static str> {
        let now = ipc::unix_time_ms()?;
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        let Some(instance) = state.instances.get_mut(browser_instance_id) else {
            return Ok(None);
        };
        instance.current_url = Some(url.to_owned());
        instance.last_successful_url = Some(url.to_owned());
        instance.navigation_state = BrowserNavigationState::Ready;
        instance.last_used_at_unix_ms = now;
        Ok(Some(state.runtime_change_for(browser_instance_id)))
    }

    fn record_navigation_failed(
        &self,
        browser_instance_id: &str,
    ) -> Result<Option<BrowserRuntimeChange>, &'static str> {
        let now = ipc::unix_time_ms()?;
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        let Some(instance) = state.instances.get_mut(browser_instance_id) else {
            return Ok(None);
        };
        instance.navigation_state = BrowserNavigationState::Failed;
        instance.last_used_at_unix_ms = now;
        Ok(Some(state.runtime_change_for(browser_instance_id)))
    }

    fn record_document_title(
        &self,
        browser_instance_id: &str,
        title: &str,
    ) -> Result<Option<BrowserRuntimeChange>, &'static str> {
        let title = sanitized_title(title);
        if title.is_empty() {
            return Ok(None);
        }
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        let Some(instance) = state.instances.get_mut(browser_instance_id) else {
            return Ok(None);
        };
        instance.title = title;
        Ok(Some(state.runtime_change_for(browser_instance_id)))
    }

    fn record_popup_blocked(
        &self,
        browser_instance_id: &str,
        requested_url: Option<String>,
    ) -> Result<Option<BrowserRuntimeChange>, &'static str> {
        let now = ipc::unix_time_ms()?;
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        let Some(instance) = state.instances.get_mut(browser_instance_id) else {
            return Ok(None);
        };
        instance.navigation_state = BrowserNavigationState::PopupBlocked;
        instance.last_used_at_unix_ms = now;
        let notices = if is_chat_browser_instance_id(browser_instance_id) {
            &mut state.chat.blocked_popups
        } else {
            &mut state.blocked_popups
        };
        notices.push_front(BrowserBlockedPopupNotice {
            browser_instance_id: browser_instance_id.to_owned(),
            requested_url,
            message: BROWSER_POPUP_BLOCKED_MESSAGE.to_owned(),
            blocked_at_unix_ms: now,
        });
        while notices.len() > BROWSER_MAX_BLOCKED_POPUPS {
            let _ = notices.pop_back();
        }
        Ok(Some(state.runtime_change_for(browser_instance_id)))
    }

    fn with_scope<T>(
        &self,
        context: BrowserContext,
        operation: impl FnOnce(&mut BrowserRuntimeState) -> T,
    ) -> Result<T, &'static str> {
        let mut state = self.inner.lock().map_err(|_| "browser.state_unavailable")?;
        if state.owner.as_ref() != Some(&context) {
            state.chat.require_drained()?;
            *state = BrowserRuntimeState {
                owner: Some(context),
                ..BrowserRuntimeState::default()
            };
        }
        Ok(operation(&mut state))
    }
}

impl BrowserRuntimeState {
    fn surface_clip_disposition(
        &self,
        browser_instance_id: &str,
        presentation_token: u64,
    ) -> SurfaceClipDisposition {
        let Some(presentation) = self.surface_presentations.get(browser_instance_id) else {
            return SurfaceClipDisposition::Stale;
        };
        if presentation.token != presentation_token
            || !self.instances.contains_key(browser_instance_id)
            || !self.surface_sessions.contains_key(browser_instance_id)
        {
            return SurfaceClipDisposition::Stale;
        }
        if presentation.visible
            && self
                .execution_controls
                .get(browser_instance_id)
                .is_none_or(|control| control.desired_running)
        {
            SurfaceClipDisposition::Show
        } else {
            SurfaceClipDisposition::Hide
        }
    }

    fn release_surface_session(
        &mut self,
        browser_instance_id: &str,
        surface_session_id: &str,
    ) -> bool {
        if !self.instances.contains_key(browser_instance_id)
            || self
                .surface_sessions
                .get(browser_instance_id)
                .map(String::as_str)
                != Some(surface_session_id)
        {
            return false;
        }
        self.surface_sessions.remove(browser_instance_id);
        true
    }

    fn snapshot(&self) -> BrowserRuntimeSnapshot {
        let mut instances: Vec<_> = self.instances.values()
            .filter(|instance| !is_chat_browser_instance_id(&instance.browser_instance_id))
            .cloned().collect();
        instances.sort_by_key(|left| left.created_at_unix_ms);
        BrowserRuntimeSnapshot {
            schema_version: BROWSER_MODULE_SCHEMA_VERSION,
            scope: BrowserRuntimeScope::LocalPersonal,
            instances,
            blocked_popups: self.blocked_popups.iter().cloned().collect(),
        }
    }

    fn runtime_change_for(&self, id: &str) -> BrowserRuntimeChange {
        if is_chat_browser_instance_id(id) {
            BrowserRuntimeChange::Chat
        } else {
            BrowserRuntimeChange::Legacy(self.snapshot())
        }
    }

    fn execution_result(&self) -> BrowserExecutionReconcileResult {
        let mut instances = self
            .instances
            .values()
            .filter(|instance| !is_chat_browser_instance_id(&instance.browser_instance_id))
            .map(|instance| BrowserExecutionReconcileEntry {
                browser_instance_id: instance.browser_instance_id.clone(),
                execution_state: instance.execution_state,
            })
            .collect::<Vec<_>>();
        instances.sort_by(|left, right| left.browser_instance_id.cmp(&right.browser_instance_id));
        BrowserExecutionReconcileResult { instances }
    }
}

#[cfg(any(windows, test))]
fn queue_browser_execution_completion(complete: impl FnOnce() + Send + 'static) {
    // A native callback can still hold Wry's WebView dispatcher lock. Let
    // the callback return without waiting for the worker to dispatch again.
    drop(tauri::async_runtime::spawn_blocking(complete));
}

fn main_renderer_origin(app: &AppHandle) -> Option<String> {
    app.get_webview(MAIN_WEBVIEW_LABEL)
        .and_then(|webview| webview.url().ok())
        .map(|url| url.origin().ascii_serialization())
}

pub(crate) fn browser_webview_builder(
    app: &AppHandle,
    browser_instance_id: &str,
    profile_directory: PathBuf,
    opacity_percent: u8,
    controlled_grant: Option<Arc<Mutex<crate::browser_service::network::BrowserNavigationGrant>>>,
) -> WebviewBuilder<tauri::Wry> {
    let main_origin = main_renderer_origin(app);

    let navigation_app = app.clone();
    let navigation_instance_id = browser_instance_id.to_owned();
    let failed_app = app.clone();
    let failed_instance_id = browser_instance_id.to_owned();
    let load_app = app.clone();
    let load_instance_id = browser_instance_id.to_owned();
    let title_app = app.clone();
    let title_instance_id = browser_instance_id.to_owned();
    let popup_app = app.clone();
    let popup_instance_id = browser_instance_id.to_owned();
    let focus_probe_url = format!("https://{BROWSER_SURFACE_FOCUS_HOST}/{browser_instance_id}",);
    let focus_probe_script = format!(
        r#"(()=>{{const notify=window.open.bind(window);window.addEventListener("pointerdown",()=>{{notify({focus_probe_url:?},"_blank","noopener")}},{{capture:true}})}})();"#,
    );

    let builder = WebviewBuilder::new(
        surface_label(browser_instance_id),
        WebviewUrl::External(Url::parse("about:blank").expect("valid static URL")),
    )
    .data_directory(profile_directory)
    .background_color(Color(0, 0, 0, 0))
    .disable_drag_drop_handler()
    .initialization_script(format!(
        "{}{focus_probe_script}{}{}",
        document_guard_script(),
        browser_surface_link_navigation_script(),
        browser_surface_opacity_script(opacity_percent)
    ))
    .zoom_hotkeys_enabled(true);
    let builder = if controlled_grant.is_some() {
        builder.focused(false)
    } else {
        builder
    };
    builder.on_navigation(move |url| {
        if !browser_navigation_allowed(url, main_origin.as_deref())
            || (url.as_str() != "about:blank" && controlled_grant.as_ref().is_some_and(|grant| !grant.lock().is_ok_and(|grant| grant.permits(url))))
        {
            let state = failed_app.state::<DesktopBrowserState>();
            if let Ok(Some(change)) = state.record_navigation_failed(&failed_instance_id) {
                emit_browser_runtime_change(&failed_app, change);
            }
            return false;
        }
        if is_http_url(url) {
            let state = navigation_app.state::<DesktopBrowserState>();
            if let Ok(Some(change)) =
                state.record_navigation_started(&navigation_instance_id, url.as_str())
            {
                emit_browser_runtime_change(&navigation_app, change);
            }
        }
        true
    })
    .on_page_load(move |_webview, payload| {
        if payload.event() != PageLoadEvent::Finished
            || !is_http_url(payload.url())
            || require_nonfinancial_destination(payload.url()).is_err()
        {
            return;
        }
        let state = load_app.state::<DesktopBrowserState>();
        if let Ok(Some(change)) =
            state.record_navigation_finished(&load_instance_id, payload.url().as_str())
        {
            emit_browser_runtime_change(&load_app, change);
        }
    })
    .on_document_title_changed(move |webview, title| {
        if !webview
            .url()
            .is_ok_and(|url| require_nonfinancial_destination(&url).is_ok())
        {
            return;
        }
        let state = title_app.state::<DesktopBrowserState>();
        if let Ok(Some(change)) = state.record_document_title(&title_instance_id, &title) {
            emit_browser_runtime_change(&title_app, change);
        }
    })
    .on_new_window(move |url, _features| {
        if is_surface_focus_probe(&url, &popup_instance_id) {
            let _ = popup_app.emit_to(
                MAIN_WEBVIEW_LABEL,
                if is_chat_browser_instance_id(&popup_instance_id) {
                    chat_scoped::CHAT_BROWSER_SURFACE_FOCUSED_CHANNEL
                } else {
                    BROWSER_SURFACE_FOCUSED_CHANNEL
                },
                popup_instance_id.clone(),
            );
            return NewWindowResponse::Deny;
        }
        let state = popup_app.state::<DesktopBrowserState>();
        let requested_url = url.to_string();
        let requested_url = validate_browser_url("requested_url", &requested_url)
            .is_ok()
            .then_some(requested_url);
        if let Ok(Some(change)) = state.record_popup_blocked(&popup_instance_id, requested_url) {
            emit_browser_runtime_change(&popup_app, change);
        }
        NewWindowResponse::Deny
    })
    .on_download(|_webview, event| matches!(event, DownloadEvent::Finished { .. }))
}

fn apply_browser_surface_opacity(
    webview: &tauri::Webview<tauri::Wry>,
    opacity_percent: u8,
) -> Result<(), &'static str> {
    webview
        .set_background_color(Some(Color(0, 0, 0, 0)))
        .and_then(|()| webview.eval(browser_surface_opacity_script(opacity_percent)))
        .map_err(|_| "browser.surface_opacity_failed")
}

fn browser_surface_opacity_script(opacity_percent: u8) -> String {
    let opacity = f64::from(opacity_percent.clamp(20, 100)) / 100.0;
    format!(
        r#"(()=>{{const value={opacity:.2};const apply=()=>{{const root=document.documentElement;if(root){{root.style.setProperty('opacity',String(value),'important');}}}};apply();if(document.readyState==='loading'){{document.addEventListener('DOMContentLoaded',apply,{{once:true}});}}}})();"#
    )
}

fn browser_surface_link_navigation_script() -> &'static str {
    r#"(()=>{window.addEventListener("click",(event)=>{if(event.button!==0||event.ctrlKey||event.metaKey||event.shiftKey||event.altKey){return;}const path=typeof event.composedPath==="function"?event.composedPath():[event.target];const link=path.find((node)=>node instanceof Element&&node.matches("a[href],area[href]"));if(!link||link.hasAttribute("download")){return;}const ownTarget=link.getAttribute("target");const baseTarget=document.querySelector("base[target]")?.getAttribute("target");const target=(ownTarget??baseTarget??"").trim().toLowerCase();if(target==="_blank"){link.setAttribute("target","_self");}},{capture:true});})();"#
}

fn is_surface_focus_probe(url: &Url, browser_instance_id: &str) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(BROWSER_SURFACE_FOCUS_HOST)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == format!("/{browser_instance_id}")
        && url.query().is_none()
        && url.fragment().is_none()
}

fn browser_navigation_allowed(url: &Url, main_origin: Option<&str>) -> bool {
    if url.as_str() == "about:blank" {
        return true;
    }
    if !is_http_url(url) || require_nonfinancial_destination(url).is_err() {
        return false;
    }
    if matches!(
        url.host_str(),
        Some("ipc.localhost" | "tauri.localhost" | "asset.localhost")
    ) {
        return false;
    }
    main_origin.is_none_or(|origin| url.origin().ascii_serialization() != origin)
}

fn require_manual_destination(url: &str) -> Result<(), &'static str> {
    require_nonfinancial_url(url).map_err(|_| "browser.financial_policy_denied")
}

// Called from the async command's worker, never from a main-thread callback.
fn install_manual_request_guard(webview: &tauri::Webview<tauri::Wry>) -> Result<(), &'static str> {
    #[cfg(not(windows))]
    {
        let _ = webview;
        Err("browser.request_guard_unsupported")
    }
    #[cfg(windows)]
    {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        webview
            .with_webview(move |platform| {
                let result = yichen_webview_native::install_web_resource_request_guard(
                    &platform.controller(),
                    &platform.environment(),
                    |uri| require_nonfinancial_url(uri).is_ok(),
                    |uri| require_nonfinancial_url(uri).is_ok(),
                );
                let _ = sender.send(result.is_ok());
            })
            .map_err(|_| "browser.request_guard_install_failed")?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .map_err(|_| "browser.request_guard_install_timeout")?
            .then_some(())
            .ok_or("browser.request_guard_runtime_unsupported_or_failed")
    }
}

fn is_http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

pub(crate) fn surface_label(browser_instance_id: &str) -> String {
    format!("{BROWSER_SURFACE_LABEL_PREFIX}{browser_instance_id}")
}

fn sanitized_title(title: &str) -> String {
    title
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(128)
        .collect()
}

fn emit_runtime_snapshot(app: &AppHandle, snapshot: BrowserRuntimeSnapshot) {
    let _ = app.emit_to(
        MAIN_WEBVIEW_LABEL,
        BROWSER_RUNTIME_CHANGED_CHANNEL,
        snapshot,
    );
}

fn emit_browser_runtime_change(app: &AppHandle, change: BrowserRuntimeChange) {
    match change {
        BrowserRuntimeChange::Legacy(snapshot) => emit_runtime_snapshot(app, snapshot),
        BrowserRuntimeChange::Chat => chat_scoped::emit_chat_browser_changed(app),
    }
}

fn authenticated_context(
    context: Option<BrowserContext>,
    personal_browser_available: bool,
) -> Result<BrowserContext, &'static str> {
    if !personal_browser_available {
        return Err("browser.personal_mode_required");
    }
    context.ok_or("identity.authentication_required")
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<(), &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    Ok(())
}

fn title_from_url(url: &str) -> String {
    url.trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .filter(|value| !value.is_empty())
        .unwrap_or("网页")
        .chars()
        .take(96)
        .collect()
}

#[cfg(test)]
mod characterization;

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        BrowserCreateRequest, BrowserRestoreRequest, BrowserSnapshotRequest, CommandOutcome,
    };

    use super::*;
    use crate::ipc::fresh_trace;

    fn context(person: &str) -> BrowserContext {
        BrowserContext {
            person_id: person.to_owned(),
            device_id: "device-01".to_owned(),
            identity_directory: PathBuf::from(format!("person/{person}")),
        }
    }

    fn cleanup_fixture() -> (DesktopBrowserState, Vec<String>) {
        let state = DesktopBrowserState::default();
        for index in 0..3 {
            state.handle_create(CommandEnvelope::new(fresh_trace().unwrap(),
                format!("cleanup-create-{index}"), BROWSER_CREATE_COMMAND,
                BrowserCreateRequest { initial_url: None }).unwrap(),
                Some(context("person-a")), true).unwrap();
        }
        let ids = state.inner.lock().unwrap().instances.keys().cloned().collect();
        (state, ids)
    }

    #[test]
    fn cleanup_failure_preserves_surface_ids_and_attempts_other_surfaces() {
        let (state, ids) = cleanup_fixture();
        let mut attempted = Vec::new();
        let result = state.release_all_surfaces_with(|id| {
            attempted.push(id.to_owned());
            if id == ids[0] { Err("browser.surface_close_failed") } else { Ok(()) }
        }).and_then(|()| state.clear());
        assert_eq!(result, Err("browser.surface_close_failed"));
        assert_eq!(attempted, ids);
        assert_eq!(state.inner.lock().unwrap().instances.len(), 3);
        state.release_all_surfaces_with(|_| Ok(())).and_then(|()| state.clear()).unwrap();
        assert!(state.inner.lock().unwrap().instances.is_empty());
    }

    #[test]
    fn retained_owner_cleanup_needs_no_live_identity_and_retries_failed_close() {
        let (state, ids) = cleanup_fixture();
        assert_eq!(state.cleanup_owned_surface_with("person-b", &ids[0], || panic!("wrong owner must not close")), Err("browser.scope_changed"));
        assert_eq!(state.cleanup_owned_surface_with("person-a", &ids[0], || Err("browser.surface_close_failed")), Err("browser.surface_close_failed"));
        assert!(state.inner.lock().unwrap().instances.contains_key(&ids[0]));
        state.cleanup_owned_surface_with("person-a", &ids[0], || Ok(())).unwrap();
        assert!(!state.inner.lock().unwrap().instances.contains_key(&ids[0]));
        state.cleanup_owned_surface_with("person-a", &ids[0], || panic!("already closed")).unwrap();
    }

    #[test]
    fn retained_owner_cleanup_cannot_remove_a_rebound_surface_record() {
        let (state, ids) = cleanup_fixture();
        let result = state.cleanup_owned_surface_with("person-a", &ids[0], || {
            state.inner.lock().unwrap().owner = Some(context("person-b"));
            Ok(())
        });
        assert_eq!(result, Err("browser.scope_changed"));
        assert!(state.inner.lock().unwrap().instances.contains_key(&ids[0]));
    }

    #[test]
    fn manual_browser_financial_gate_preserves_identity_and_allows_products() {
        let state = DesktopBrowserState::default();
        let request = || {
            CommandEnvelope::new(
                fresh_trace().unwrap(),
                "browser-financial-create",
                BROWSER_CREATE_COMMAND,
                BrowserCreateRequest {
                    initial_url: Some("https://open.alipay.com/".to_owned()),
                },
            )
            .unwrap()
        };
        assert_eq!(
            state.handle_create(request(), None, true).unwrap_err(),
            "identity.authentication_required"
        );
        assert_eq!(
            state
                .handle_create(request(), Some(context("person-a")), true)
                .unwrap_err(),
            "browser.financial_policy_denied"
        );
        for url in [
            "https://open.alipay.com/",
            "https://mall.example/checkout",
            "https://mall.example/#/wallet",
        ] {
            assert!(!browser_navigation_allowed(&Url::parse(url).unwrap(), None));
        }
        assert!(browser_navigation_allowed(
            &Url::parse("https://mall.example/products").unwrap(),
            None
        ));
    }

    #[test]
    fn surface_focus_probe_is_exact_and_cannot_become_navigation() {
        let instance_id = "browser-0000000000000001";
        let valid = Url::parse(&format!(
            "https://{BROWSER_SURFACE_FOCUS_HOST}/{instance_id}"
        ))
        .expect("valid probe");
        assert!(is_surface_focus_probe(&valid, instance_id));
        assert!(!is_surface_focus_probe(&valid, "browser-other"));
        assert!(!is_surface_focus_probe(
            &Url::parse("https://example.com/browser-0000000000000001").expect("ordinary url"),
            instance_id,
        ));
        assert!(!is_surface_focus_probe(
            &Url::parse(&format!(
                "https://{BROWSER_SURFACE_FOCUS_HOST}/{instance_id}?extra=true"
            ))
            .expect("probe with query"),
            instance_id,
        ));
        assert!(!is_surface_focus_probe(
            &Url::parse(&format!(
                "https://{BROWSER_SURFACE_FOCUS_HOST}//{instance_id}"
            ))
            .expect("probe with extra path separator"),
            instance_id,
        ));
    }

    #[test]
    fn browser_instances_are_local_to_authenticated_personal_scope() {
        let state = DesktopBrowserState::default();
        let locked = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-locked",
            BROWSER_SNAPSHOT_COMMAND,
            BrowserSnapshotRequest {},
        )
        .expect("locked request");
        assert_eq!(
            state
                .handle_snapshot(locked, None, true)
                .expect_err("locked must fail"),
            "identity.authentication_required"
        );

        let create = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-create",
            BROWSER_CREATE_COMMAND,
            BrowserCreateRequest {
                initial_url: Some("https://example.com".to_owned()),
            },
        )
        .expect("create request");
        let created = state
            .handle_create(create, Some(context("person-a")), true)
            .expect("created");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("create must succeed");
        };
        assert_eq!(data.instances.len(), 1);

        let other = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-other",
            BROWSER_SNAPSHOT_COMMAND,
            BrowserSnapshotRequest {},
        )
        .expect("other request");
        let other = state
            .handle_snapshot(other, Some(context("person-b")), true)
            .expect("other snapshot");
        let CommandOutcome::Succeeded { data } = other.outcome else {
            panic!("snapshot must succeed");
        };
        assert!(data.instances.is_empty());

        let server_mode = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-server-mode",
            BROWSER_SNAPSHOT_COMMAND,
            BrowserSnapshotRequest {},
        )
        .expect("server-mode request");
        assert_eq!(
            state
                .handle_snapshot(server_mode, Some(context("person-b")), false)
                .expect_err("server mode must fail"),
            "browser.personal_mode_required"
        );
    }

    #[test]
    fn saved_layout_instance_can_be_restored_before_its_webview_is_created() {
        let state = DesktopBrowserState::default();
        let restore = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-restore",
            BROWSER_RESTORE_COMMAND,
            BrowserRestoreRequest {
                browser_instance_id: "browser-0000000000000001".to_owned(),
                initial_url: Some("https://example.com/last".to_owned()),
            },
        )
        .expect("restore request");
        let restored = state
            .handle_restore(restore, Some(context("person-a")), true)
            .expect("restored");
        let CommandOutcome::Succeeded { data } = restored.outcome else {
            panic!("restore must succeed");
        };
        assert_eq!(data.instances.len(), 1);
        assert_eq!(
            data.instances[0].current_url.as_deref(),
            Some("https://example.com/last")
        );

        let create = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-create-after-restore",
            BROWSER_CREATE_COMMAND,
            BrowserCreateRequest { initial_url: None },
        )
        .expect("create request");
        let created = state
            .handle_create(create, Some(context("person-a")), true)
            .expect("created");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("create must succeed");
        };
        assert_eq!(data.instances.len(), 2);
        assert_ne!(
            data.instances[0].browser_instance_id,
            data.instances[1].browser_instance_id
        );
    }

    #[test]
    fn stale_surface_release_cannot_detach_the_current_projection() {
        let state = DesktopBrowserState::default();
        let create = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-create-session",
            BROWSER_CREATE_COMMAND,
            BrowserCreateRequest { initial_url: None },
        )
        .expect("create request");
        let created = state
            .handle_create(create, Some(context("person-a")), true)
            .expect("created");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("create must succeed");
        };
        let browser_instance_id = data.instances[0].browser_instance_id.clone();
        let mut runtime = state.inner.lock().expect("browser state");
        runtime
            .surface_sessions
            .insert(browser_instance_id.clone(), "surface-new".to_owned());

        assert!(!runtime.release_surface_session(&browser_instance_id, "surface-old"));
        assert_eq!(
            runtime
                .surface_sessions
                .get(&browser_instance_id)
                .map(String::as_str),
            Some("surface-new")
        );
        assert!(runtime.release_surface_session(&browser_instance_id, "surface-new"));
        assert!(!runtime.surface_sessions.contains_key(&browser_instance_id));
    }

    #[test]
    fn browser_execution_completion_leaves_native_dispatcher_lock_stack() {
        let dispatcher = Arc::new(Mutex::new(()));
        let native_guard = dispatcher.lock().expect("native dispatcher lock");
        let native_thread = std::thread::current().id();
        let completion_dispatcher = Arc::clone(&dispatcher);
        let (send, receive) = std::sync::mpsc::sync_channel(1);

        queue_browser_execution_completion(move || {
            let on_worker = std::thread::current().id() != native_thread;
            let acquired = if on_worker {
                completion_dispatcher.lock().is_ok()
            } else {
                // An accidental inline completion must fail instead of
                // deadlocking this test on its own guard.
                completion_dispatcher.try_lock().is_ok()
            };
            let _ = send.send((on_worker, acquired));
        });
        drop(native_guard);

        assert_eq!(
            receive.recv_timeout(std::time::Duration::from_secs(5)),
            Ok((true, true))
        );
    }

    #[test]
    fn late_suspend_completion_resumes_when_the_instance_became_desired_again() {
        assert_eq!(
            suspend_transition(SuspendCompletion::Suspended, true),
            SuspendTransition {
                state: BrowserExecutionState::SuspendPending,
                schedule_resume: true,
                restore_surface: false,
            }
        );
        assert_eq!(
            suspend_transition(SuspendCompletion::Deferred, false).state,
            BrowserExecutionState::SuspendDeferred
        );
        assert_eq!(
            suspend_transition(SuspendCompletion::Failed, true),
            SuspendTransition {
                state: BrowserExecutionState::Running,
                schedule_resume: false,
                restore_surface: true,
            }
        );
    }

    #[test]
    fn late_visible_surface_sync_cannot_override_reconcile_stop() {
        for state in [
            BrowserExecutionState::SuspendPending,
            BrowserExecutionState::Suspended,
            BrowserExecutionState::SuspendDeferred,
        ] {
            assert_eq!(
                surface_execution_decision(state, Some(false), true),
                SurfaceExecutionDecision {
                    desired_running: false,
                    schedule_resume: false,
                }
            );
        }
    }

    #[test]
    fn unloaded_surface_attachment_remains_owned_by_surface_sync() {
        assert!(
            !surface_execution_decision(BrowserExecutionState::Unloaded, Some(false), true,)
                .desired_running
        );
        assert!(!should_restore_loaded_surface(
            BrowserExecutionState::Unloaded,
            true,
            true,
        ));
    }

    #[test]
    fn concurrent_surface_creation_uses_one_per_instance_gate() {
        let state = DesktopBrowserState::default();
        let first = state
            .surface_creation_gate("browser-0000000000000001")
            .expect("first creation gate");
        let second = state
            .surface_creation_gate("browser-0000000000000001")
            .expect("second creation gate");
        assert!(Arc::ptr_eq(&first, &second));

        state.retire_surface_creation_gate("browser-0000000000000001", &first);
        drop(first);
        state.retire_surface_creation_gate("browser-0000000000000001", &second);

        let replacement = state
            .surface_creation_gate("browser-0000000000000001")
            .expect("replacement creation gate");
        assert!(!Arc::ptr_eq(&second, &replacement));
    }

    #[test]
    fn reconcile_running_restores_a_loaded_but_hidden_presentation() {
        assert!(should_restore_loaded_surface(
            BrowserExecutionState::SuspendDeferred,
            false,
            true,
        ));
        assert!(should_restore_loaded_surface(
            BrowserExecutionState::Running,
            true,
            true,
        ));
        assert!(!should_restore_loaded_surface(
            BrowserExecutionState::Running,
            false,
            true,
        ));
        assert!(!should_restore_loaded_surface(
            BrowserExecutionState::SuspendDeferred,
            true,
            false,
        ));
    }

    #[test]
    fn stale_clip_token_cannot_apply_or_hide_the_current_presentation() {
        let state = DesktopBrowserState::default();
        let request = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "browser-create-token-test",
            BROWSER_CREATE_COMMAND,
            BrowserCreateRequest { initial_url: None },
        )
        .expect("create request");
        let created = state
            .handle_create(request, Some(context("person-a")), true)
            .expect("created");
        let CommandOutcome::Succeeded { data } = created.outcome else {
            panic!("create must succeed");
        };
        let browser_instance_id = data.instances[0].browser_instance_id.clone();
        let mut runtime = state.inner.lock().expect("browser state");
        runtime
            .surface_sessions
            .insert(browser_instance_id.clone(), "surface-current".to_owned());
        runtime.surface_presentations.insert(
            browser_instance_id.clone(),
            BrowserSurfacePresentation {
                token: 42,
                bounds: BrowserSurfaceBounds {
                    x: 10,
                    y: 20,
                    width: 800,
                    height: 600,
                },
                opacity_percent: 100,
                visible: true,
                visible_regions: vec![BrowserSurfaceRegion {
                    x: 0,
                    y: 0,
                    width: 800,
                    height: 600,
                }],
            },
        );

        assert_eq!(
            runtime.surface_clip_disposition(&browser_instance_id, 41),
            SurfaceClipDisposition::Stale
        );
        assert_eq!(
            runtime.surface_clip_disposition(&browser_instance_id, 42),
            SurfaceClipDisposition::Show
        );
        runtime
            .surface_presentations
            .get_mut(&browser_instance_id)
            .expect("presentation")
            .token = 43;
        assert_eq!(
            runtime.surface_clip_disposition(&browser_instance_id, 42),
            SurfaceClipDisposition::Stale
        );
        runtime.execution_controls.insert(
            browser_instance_id.clone(),
            BrowserExecutionControl {
                generation: 1,
                desired_running: false,
            },
        );
        assert_eq!(
            runtime.surface_clip_disposition(&browser_instance_id, 43),
            SurfaceClipDisposition::Hide
        );
    }

    #[test]
    fn browser_surface_opacity_script_uses_bounded_fraction() {
        let translucent = browser_surface_opacity_script(55);
        assert!(translucent.contains("const value=0.55"));
        assert!(translucent.contains("document.documentElement"));
        assert!(translucent.contains("'opacity'"));

        assert!(browser_surface_opacity_script(0).contains("const value=0.20"));
        assert!(browser_surface_opacity_script(255).contains("const value=1.00"));
    }

    #[test]
    fn primary_link_clicks_reuse_the_browser_surface_without_relaxing_popup_policy() {
        let script = browser_surface_link_navigation_script();
        assert!(script.contains("a[href],area[href]"));
        assert!(script.contains("base[target]"));
        assert!(script.contains("target===\"_blank\""));
        assert!(script.contains("link.setAttribute(\"target\",\"_self\")"));
        assert!(script.contains("link.hasAttribute(\"download\")"));
        assert!(script.contains("event.button!==0"));
        assert!(script.contains("event.ctrlKey"));
        assert!(script.contains("event.metaKey"));
        assert!(script.contains("event.shiftKey"));
        assert!(script.contains("event.altKey"));
        assert!(!script.contains("window.open="));
    }

    #[test]
    fn execution_result_is_stable_and_exposes_every_instance_state() {
        let state = DesktopBrowserState::default();
        for command_id in ["browser-create-one", "browser-create-two"] {
            let request = CommandEnvelope::new(
                fresh_trace().expect("trace"),
                command_id,
                BROWSER_CREATE_COMMAND,
                BrowserCreateRequest { initial_url: None },
            )
            .expect("create request");
            state
                .handle_create(request, Some(context("person-a")), true)
                .expect("created");
        }
        let mut runtime = state.inner.lock().expect("browser state");
        let second_id = runtime
            .instances
            .keys()
            .nth(1)
            .cloned()
            .expect("second instance");
        runtime
            .instances
            .get_mut(&second_id)
            .expect("second instance")
            .execution_state = BrowserExecutionState::Suspended;
        let result = runtime.execution_result();
        assert_eq!(result.instances.len(), 2);
        assert_eq!(
            result.instances[1].execution_state,
            BrowserExecutionState::Suspended
        );
    }

    #[test]
    fn child_webview_navigation_rejects_internal_and_privileged_origins() {
        let main_origin = "http://127.0.0.1:1420";
        assert!(browser_navigation_allowed(
            &"https://example.com/path".parse().expect("url"),
            Some(main_origin),
        ));
        assert!(browser_navigation_allowed(
            &"about:blank".parse().expect("url"),
            Some(main_origin),
        ));
        for forbidden in [
            "file:///C:/secret.txt",
            "tauri://localhost",
            "http://ipc.localhost",
            "http://127.0.0.1:1420/settings",
        ] {
            assert!(!browser_navigation_allowed(
                &forbidden.parse().expect("url"),
                Some(main_origin),
            ));
        }
    }
}
