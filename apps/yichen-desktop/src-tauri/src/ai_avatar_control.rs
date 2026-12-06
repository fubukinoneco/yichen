//! Beichen's avatar switch commits through the authenticated settings owner.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, State, Webview};
use yichen_contracts::{
    ConfirmationRisk, ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability,
    YichenToolCallStatus, YichenToolConfirmationPolicy, YichenToolDefinition,
    YichenToolExecutionLimits, YichenToolExecutionMode, YichenToolIdentityKind, YichenToolPackage,
    YichenToolSideEffect, YichenToolWorkspaceScope,
};
use yichen_tool_executor::{
    YichenToolExecutionContext, YichenToolHandler, YichenToolHandlerOutcome,
};
use yichen_tool_registry::YichenToolVisibilityContext;
use yichen_xingshi_runtime::HardPermission;

use crate::auth::DesktopIdentityState;
use crate::ipc_caller::is_main_renderer;
use crate::postgres::DesktopPostgresState;

pub(crate) const PACKAGE_ID: &str = "yichen.ai_avatar";
pub(crate) const PROVIDER_MODULE: &str = "module.ai_avatar";
pub(crate) const ENABLE_TOOL_ID: &str = "yichen.ai_avatar.enable";
pub(crate) const DISABLE_TOOL_ID: &str = "yichen.ai_avatar.disable";
const ENABLE_PERMISSION: &str = "ai_avatar.enable";
const DISABLE_PERMISSION: &str = "ai_avatar.disable";
const REQUEST_EVENT: &str = "yichen://ai-avatar-control-request";
const CANCEL_EVENT: &str = "yichen://ai-avatar-control-cancel";
const TIMEOUT_MS: u64 = 15_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAvatarControlSnapshot {
    enabled: bool,
    selected_mode: String,
    effective_mode: String,
    runtime_phase: String,
    control_profile: String,
}

impl AiAvatarControlSnapshot {
    fn validate(&self) -> Result<(), &'static str> {
        if !matches!(
            self.selected_mode.as_str(),
            "live2d" | "vrm3d" | "desktop_pet"
        ) || !matches!(
            self.effective_mode.as_str(),
            "off" | "live2d" | "vrm3d" | "desktop_pet"
        ) || !matches!(
            self.runtime_phase.as_str(),
            "inactive" | "transitioning" | "active" | "cleanup_failed"
        ) || !matches!(
            self.control_profile.as_str(),
            "off"
                | "live2d.hiyori"
                | "live2d.none"
                | "vrm3d.standard"
                | "vrm3d.none"
                | "desktop_pet.codex_v2"
                | "desktop_pet.none"
        ) || (self.effective_mode == "off" && self.control_profile != "off")
            || (self.effective_mode != "off"
                && (!self.enabled
                    || self.runtime_phase != "active"
                    || self.selected_mode != self.effective_mode
                    || !self
                        .control_profile
                        .starts_with(format!("{}.", self.effective_mode).as_str())))
        {
            return Err("ai_avatar.control.snapshot_invalid");
        }
        Ok(())
    }
}

#[derive(Clone)]
struct ScopedSnapshot {
    owner_person_id: String,
    workspace_id: String,
    revision: u64,
    snapshot: AiAvatarControlSnapshot,
}

#[derive(Clone, Debug, Serialize)]
struct ControlRequest {
    request_id: String,
    authority_token: String,
    owner_person_id: String,
    workspace_id: String,
    enabled: bool,
    expected_snapshot_revision: u64,
    deadline_unix_ms: u64,
}

struct PendingControl {
    request: ControlRequest,
    expires_at: Instant,
    claimed: bool,
    cancellation: Option<Weak<AtomicBool>>,
    result: Option<Result<Value, &'static str>>,
}

impl PendingControl {
    fn is_current(&self, now: u64) -> bool {
        self.result.is_none()
            && now < self.request.deadline_unix_ms
            && Instant::now() < self.expires_at
            && self.cancellation.as_ref().is_none_or(|token| {
                token
                    .upgrade()
                    .is_some_and(|token| !token.load(Ordering::Acquire))
            })
    }
}

#[derive(Default)]
struct ControlInner {
    snapshot: Option<ScopedSnapshot>,
    next_revision: u64,
    pending: Option<PendingControl>,
    run_cancellations: HashMap<String, Weak<AtomicBool>>,
}

#[derive(Clone, Default)]
pub(crate) struct AiAvatarControlState {
    inner: Arc<(Mutex<ControlInner>, Condvar)>,
}

pub(crate) struct AiAvatarRunLease {
    state: AiAvatarControlState,
    trace_id: String,
}

impl Drop for AiAvatarRunLease {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.state.inner.0.lock() {
            inner.run_cancellations.remove(&self.trace_id);
        }
    }
}

impl AiAvatarControlState {
    pub(crate) fn bind_run(
        &self,
        trace_id: &str,
        cancellation: &Arc<AtomicBool>,
    ) -> Result<AiAvatarRunLease, &'static str> {
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        inner
            .run_cancellations
            .retain(|_, token| token.strong_count() > 0);
        inner
            .run_cancellations
            .insert(trace_id.to_owned(), Arc::downgrade(cancellation));
        Ok(AiAvatarRunLease {
            state: self.clone(),
            trace_id: trace_id.to_owned(),
        })
    }

    pub(crate) fn notify_cancellation(&self) {
        if let Ok(_inner) = self.inner.0.lock() {
            self.inner.1.notify_all();
        }
    }

    pub(crate) fn cancel_pending(&self) {
        if let Ok(mut inner) = self.inner.0.lock() {
            if let Some(pending) = inner.pending.as_mut() {
                if pending.result.is_none() {
                    pending.result = Some(Err("ai_avatar.control.cancelled"));
                }
            }
            self.inner.1.notify_all();
        }
    }

    pub(crate) fn clear(&self) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        inner.snapshot = None;
        inner.run_cancellations.clear();
        if let Some(pending) = inner.pending.as_mut() {
            pending.result = Some(Err("ai_avatar.control.cancelled"));
        }
        self.inner.1.notify_all();
        Ok(())
    }

    fn report(
        &self,
        owner: &str,
        workspace: &str,
        snapshot: AiAvatarControlSnapshot,
    ) -> Result<u64, &'static str> {
        snapshot.validate()?;
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        Self::store_snapshot(&mut inner, owner, workspace, snapshot)
    }

    fn store_snapshot(
        inner: &mut ControlInner,
        owner: &str,
        workspace: &str,
        snapshot: AiAvatarControlSnapshot,
    ) -> Result<u64, &'static str> {
        if let Some(current) = &inner.snapshot
            && current.owner_person_id == owner
            && current.workspace_id == workspace
            && current.snapshot == snapshot
        {
            return Ok(current.revision);
        }
        inner.next_revision = inner
            .next_revision
            .checked_add(1)
            .ok_or("ai_avatar.control.unavailable")?;
        let revision = inner.next_revision;
        inner.snapshot = Some(ScopedSnapshot {
            owner_person_id: owner.to_owned(),
            workspace_id: workspace.to_owned(),
            revision,
            snapshot,
        });
        Ok(revision)
    }

    pub(crate) fn projection(&self, owner: &str, workspace: &str) -> Result<Value, &'static str> {
        let inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        let current = Self::scoped_snapshot(&inner, owner, workspace)?;
        Ok(Self::project(current))
    }

    fn project(current: &ScopedSnapshot) -> Value {
        let mut value =
            serde_json::to_value(&current.snapshot).expect("avatar snapshot is serializable");
        let object = value.as_object_mut().expect("avatar snapshot is an object");
        object.insert("available".to_owned(), json!(true));
        object.insert("source".to_owned(), json!("desktop_host"));
        object.insert("snapshot_revision".to_owned(), json!(current.revision));
        value
    }

    fn scoped_snapshot<'a>(
        inner: &'a ControlInner,
        owner: &str,
        workspace: &str,
    ) -> Result<&'a ScopedSnapshot, &'static str> {
        inner
            .snapshot
            .as_ref()
            .filter(|current| current.owner_person_id == owner && current.workspace_id == workspace)
            .ok_or("ai_avatar.control.snapshot_unavailable")
    }

    pub(crate) fn apply_visibility(&self, visibility: &mut YichenToolVisibilityContext) {
        visibility.granted_permissions.remove(ENABLE_PERMISSION);
        visibility.granted_permissions.remove(DISABLE_PERMISSION);
        if let Ok(inner) = self.inner.0.lock()
            && let Ok(current) =
                Self::scoped_snapshot(&inner, &visibility.actor_id, &visibility.workspace_id)
        {
            if current.snapshot.enabled || current.snapshot.runtime_phase == "cleanup_failed" {
                visibility
                    .granted_permissions
                    .insert(DISABLE_PERMISSION.to_owned());
            } else {
                visibility
                    .granted_permissions
                    .insert(ENABLE_PERMISSION.to_owned());
            }
        }
    }

    fn issue(
        &self,
        context: &YichenToolExecutionContext,
        enabled: bool,
    ) -> Result<ControlRequest, &'static str> {
        let now = unix_time_ms()?;
        let deadline_unix_ms = now
            .checked_add(TIMEOUT_MS)
            .ok_or("ai_avatar.control.unavailable")?
            .min(context.deadline_unix_ms);
        if deadline_unix_ms <= now {
            return Err("ai_avatar.control.timed_out");
        }
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        if inner.pending.is_some() {
            return Err("ai_avatar.control.busy");
        }
        let current = Self::scoped_snapshot(&inner, &context.actor_id, &context.workspace_id)?;
        if enabled && current.snapshot.runtime_phase == "cleanup_failed" {
            return Err("ai_avatar.control.cleanup_required");
        }
        let request = ControlRequest {
            request_id: format!("avatar_{}", random_token()?),
            authority_token: random_token()?,
            owner_person_id: context.actor_id.clone(),
            workspace_id: context.workspace_id.clone(),
            enabled,
            expected_snapshot_revision: current.revision,
            deadline_unix_ms,
        };
        let cancellation = inner.run_cancellations.get(&context.trace_id).cloned();
        let pending = PendingControl {
            request: request.clone(),
            expires_at: Instant::now()
                .checked_add(Duration::from_millis(deadline_unix_ms - now))
                .ok_or("ai_avatar.control.unavailable")?,
            claimed: false,
            cancellation,
            result: None,
        };
        if !pending.is_current(now) {
            return Err("ai_avatar.control.cancelled");
        }
        inner.pending = Some(pending);
        Ok(request)
    }

    fn validate_authority<'a>(
        inner: &'a mut ControlInner,
        request: &AiAvatarControlAuthorityRequest,
        now: u64,
    ) -> Result<&'a mut PendingControl, &'static str> {
        let pending = inner
            .pending
            .as_mut()
            .ok_or("ai_avatar.control.request_unavailable")?;
        if pending.request.request_id != request.request_id
            || pending.request.authority_token != request.authority_token
            || pending.request.owner_person_id != request.owner_person_id
            || pending.request.workspace_id != request.workspace_id
        {
            return Err("ai_avatar.control.scope_mismatch");
        }
        if !pending.is_current(now) {
            return Err("ai_avatar.control.request_expired");
        }
        Ok(pending)
    }

    fn authorize(
        &self,
        request: &AiAvatarControlAuthorizeRequest,
        check_permission: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<u64, &'static str> {
        let authority = request.authority();
        {
            let mut inner = self
                .inner
                .0
                .lock()
                .map_err(|_| "ai_avatar.control.unavailable")?;
            Self::validate_claim(&mut inner, &authority, request.expected_snapshot_revision)?;
        }
        // Query the current Beichen principal, never the human's administration status.
        check_permission()?;
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        Self::validate_claim(&mut inner, &authority, request.expected_snapshot_revision)?;
        let pending = Self::validate_authority(&mut inner, &authority, unix_time_ms()?)?;
        pending.claimed = true;
        Ok(pending.request.deadline_unix_ms)
    }

    fn validate_claim(
        inner: &mut ControlInner,
        authority: &AiAvatarControlAuthorityRequest,
        revision: u64,
    ) -> Result<(), &'static str> {
        let current =
            Self::scoped_snapshot(inner, &authority.owner_person_id, &authority.workspace_id)?;
        if current.revision != revision {
            return Err("ai_avatar.control.snapshot_changed");
        }
        let cleanup_required = current.snapshot.runtime_phase == "cleanup_failed";
        let pending = Self::validate_authority(inner, authority, unix_time_ms()?)?;
        if pending.claimed || pending.request.expected_snapshot_revision != revision {
            return Err("ai_avatar.control.authority_invalid");
        }
        if pending.request.enabled && cleanup_required {
            return Err("ai_avatar.control.cleanup_required");
        }
        Ok(())
    }

    fn acknowledge(&self, request: AiAvatarControlAckRequest) -> Result<(), &'static str> {
        let authority = request.authority();
        if let Some(snapshot) = &request.snapshot {
            snapshot.validate()?;
        }
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        let pending = Self::validate_authority(&mut inner, &authority, unix_time_ms()?)?;
        if request.ok && !pending.claimed {
            return Err("ai_avatar.control.authority_invalid");
        }
        let enabled = pending.request.enabled;
        let result = if request.ok {
            if request.error_code.is_some() {
                return Err("ai_avatar.control.ack_invalid");
            }
            let snapshot = request.snapshot.ok_or("ai_avatar.control.ack_invalid")?;
            if snapshot.enabled != enabled {
                return Err("ai_avatar.control.ack_invalid");
            }
            Self::store_snapshot(
                &mut inner,
                &authority.owner_person_id,
                &authority.workspace_id,
                snapshot,
            )?;
            let current =
                Self::scoped_snapshot(&inner, &authority.owner_person_id, &authority.workspace_id)?;
            Ok(
                json!({"configured_enabled": enabled, "completion_semantics": "committed_configuration", "ai_avatar_control": Self::project(current)}),
            )
        } else {
            if request.snapshot.is_some() {
                return Err("ai_avatar.control.ack_invalid");
            }
            Err("ai_avatar.control.commit_failed")
        };
        inner
            .pending
            .as_mut()
            .ok_or("ai_avatar.control.request_unavailable")?
            .result = Some(result);
        self.inner.1.notify_all();
        Ok(())
    }

    fn wait(&self, request: &ControlRequest) -> Result<Value, &'static str> {
        let mut inner = self
            .inner
            .0
            .lock()
            .map_err(|_| "ai_avatar.control.unavailable")?;
        loop {
            let pending = inner
                .pending
                .as_ref()
                .filter(|pending| pending.request.request_id == request.request_id)
                .ok_or("ai_avatar.control.request_unavailable")?;
            if let Some(result) = &pending.result {
                let result = result.clone();
                inner.pending = None;
                return result;
            }
            let now = unix_time_ms()?;
            if !pending.is_current(now) {
                let timed_out =
                    now >= request.deadline_unix_ms || Instant::now() >= pending.expires_at;
                inner.pending = None;
                return Err(if timed_out {
                    "ai_avatar.control.timed_out"
                } else {
                    "ai_avatar.control.cancelled"
                });
            }
            // Condvar releases the state mutex; renderer IPC never depends on the tool gateway lock.
            let duration = pending
                .expires_at
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(request.deadline_unix_ms - now));
            (inner, _) = self
                .inner
                .1
                .wait_timeout(inner, duration)
                .map_err(|_| "ai_avatar.control.unavailable")?;
        }
    }

    fn abandon(&self, request: &ControlRequest) {
        if let Ok(mut inner) = self.inner.0.lock()
            && inner
                .pending
                .as_ref()
                .is_some_and(|pending| pending.request.request_id == request.request_id)
        {
            inner.pending = None;
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAvatarControlSnapshotReportRequest {
    owner_person_id: String,
    workspace_id: String,
    snapshot: AiAvatarControlSnapshot,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAvatarControlReleaseRequest {
    owner_person_id: String,
    workspace_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAvatarControlAuthorityRequest {
    request_id: String,
    authority_token: String,
    owner_person_id: String,
    workspace_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAvatarControlAuthorizeRequest {
    request_id: String,
    authority_token: String,
    owner_person_id: String,
    workspace_id: String,
    expected_snapshot_revision: u64,
}

impl AiAvatarControlAuthorizeRequest {
    fn authority(&self) -> AiAvatarControlAuthorityRequest {
        AiAvatarControlAuthorityRequest {
            request_id: self.request_id.clone(),
            authority_token: self.authority_token.clone(),
            owner_person_id: self.owner_person_id.clone(),
            workspace_id: self.workspace_id.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AiAvatarControlAckRequest {
    request_id: String,
    authority_token: String,
    owner_person_id: String,
    workspace_id: String,
    ok: bool,
    snapshot: Option<AiAvatarControlSnapshot>,
    error_code: Option<String>,
}

impl AiAvatarControlAckRequest {
    fn authority(&self) -> AiAvatarControlAuthorityRequest {
        AiAvatarControlAuthorityRequest {
            request_id: self.request_id.clone(),
            authority_token: self.authority_token.clone(),
            owner_person_id: self.owner_person_id.clone(),
            workspace_id: self.workspace_id.clone(),
        }
    }
}

fn require_scope(
    identity: &DesktopIdentityState,
    owner: &str,
    workspace: &str,
) -> Result<(), &'static str> {
    let native = identity
        .authenticated_native_identity_context()?
        .ok_or("identity.authentication_required")?;
    if native.owner_person_id != owner || native.personal_workspace_id != workspace {
        return Err("ai_avatar.control.scope_mismatch");
    }
    Ok(())
}

fn require_owner_window(caller: &Webview) -> Result<(), &'static str> {
    if !is_main_renderer(caller) {
        return Err("ai_avatar.control.owner_window_required");
    }
    Ok(())
}

fn require_effect_permission(app: &AppHandle) -> Result<(), &'static str> {
    let postgres = app.state::<DesktopPostgresState>();
    let governance = postgres.governance()?;
    let decision = governance
        .authorize_beichen_effect(HardPermission::SystemSettings)
        .map_err(|_| "ai_avatar.control.governance_unavailable")?;
    if !decision.allowed {
        return Err("ai_avatar.control.core_forbidden");
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn ai_avatar_control_snapshot_report(
    caller: Webview,
    request: AiAvatarControlSnapshotReportRequest,
    identity: State<'_, DesktopIdentityState>,
    control: State<'_, AiAvatarControlState>,
) -> Result<Value, &'static str> {
    require_owner_window(&caller)?;
    require_scope(&identity, &request.owner_person_id, &request.workspace_id)?;
    let revision = control.report(
        &request.owner_person_id,
        &request.workspace_id,
        request.snapshot,
    )?;
    Ok(json!({"snapshot_revision": revision}))
}

#[tauri::command]
pub(crate) fn ai_avatar_control_release(
    caller: Webview,
    request: AiAvatarControlReleaseRequest,
    identity: State<'_, DesktopIdentityState>,
    control: State<'_, AiAvatarControlState>,
) -> Result<Value, &'static str> {
    require_owner_window(&caller)?;
    require_scope(&identity, &request.owner_person_id, &request.workspace_id)?;
    control.clear()?;
    Ok(json!({"released": true}))
}

#[tauri::command]
pub(crate) fn ai_avatar_control_authorize(
    app: AppHandle,
    caller: Webview,
    request: AiAvatarControlAuthorizeRequest,
    identity: State<'_, DesktopIdentityState>,
    control: State<'_, AiAvatarControlState>,
) -> Result<Value, &'static str> {
    require_owner_window(&caller)?;
    require_scope(&identity, &request.owner_person_id, &request.workspace_id)?;
    let deadline = control.authorize(&request, || require_effect_permission(&app))?;
    Ok(json!({"authorized": true, "deadline_unix_ms": deadline}))
}

#[tauri::command]
pub(crate) fn ai_avatar_control_ack(
    caller: Webview,
    request: AiAvatarControlAckRequest,
    identity: State<'_, DesktopIdentityState>,
    control: State<'_, AiAvatarControlState>,
) -> Result<Value, &'static str> {
    require_owner_window(&caller)?;
    require_scope(&identity, &request.owner_person_id, &request.workspace_id)?;
    control.acknowledge(request)?;
    Ok(json!({"acknowledged": true}))
}

fn unix_time_ms() -> Result<u64, &'static str> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .ok_or("ai_avatar.control.unavailable")
}

fn random_token() -> Result<String, &'static str> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "ai_avatar.control.unavailable")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub(crate) fn tool_package() -> YichenToolPackage {
    let mut tools = [
        (DISABLE_TOOL_ID, "Disable AI avatar", "Commit the current owner's avatar enabled=false. Requires current Beichen system.settings hard authorization; closing is not permission escalation.", false),
        (ENABLE_TOOL_ID, "Enable AI avatar", "Commit the configured avatar enabled=true without changing its selected mode or model. Requires current Beichen system.settings hard authorization. A commit receipt is not renderer readiness or a performance certification.", true),
    ].into_iter().map(|(tool_id, display_name, summary, enabled)| YichenToolDefinition {
        tool_id: tool_id.to_owned(), package_id: PACKAGE_ID.to_owned(), version: "1.0.0".to_owned(), display_name: display_name.to_owned(), summary: summary.to_owned(),
        input_schema: json!({"type":"object","additionalProperties":false}), output_schema: json!({"type":"object"}), execution_mode: YichenToolExecutionMode::Immediate,
        side_effect: YichenToolSideEffect::Write, risk: ConfirmationRisk::Consequential,
        confirmation_policy: YichenToolConfirmationPolicy::NotRequired, workspace_scopes: vec![YichenToolWorkspaceScope::Personal], identity_kinds: vec![YichenToolIdentityKind::FormalDevice],
        required_permissions: vec![if enabled { ENABLE_PERMISSION } else { DISABLE_PERMISSION }.to_owned()],
        execution_limits: Some(YichenToolExecutionLimits { timeout_ms: TIMEOUT_MS as u32, max_result_bytes: 8192, max_concurrency: 1 }), manual_ref: "manual.ai_avatar".to_owned(), provider_module: PROVIDER_MODULE.to_owned(),
    }).collect::<Vec<_>>();
    tools.sort_by(|left, right| left.tool_id.cmp(&right.tool_id));
    YichenToolPackage {
        package_id: PACKAGE_ID.to_owned(),
        version: "1.0.0".to_owned(),
        display_name: "AI Avatar".to_owned(),
        summary: "Core-gated avatar configuration switch through the native settings owner."
            .to_owned(),
        manual_ref: "manual.ai_avatar".to_owned(),
        provider_module: PROVIDER_MODULE.to_owned(),
        tools,
    }
}

struct AvatarToolHandler {
    app: Arc<Mutex<Option<AppHandle>>>,
    state: AiAvatarControlState,
    enabled: bool,
}

impl AvatarToolHandler {
    fn run(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> Result<Value, &'static str> {
        if !arguments
            .as_object()
            .is_some_and(|arguments| arguments.is_empty())
        {
            return Err("ai_avatar.control.arguments_invalid");
        }
        if context.caller_principal.module_id() != "module.beichen.local" {
            return Err("ai_avatar.control.caller_forbidden");
        }
        let app = self
            .app
            .lock()
            .map_err(|_| "ai_avatar.control.owner_unavailable")?
            .clone()
            .ok_or("ai_avatar.control.owner_unavailable")?;
        require_scope(
            &app.state::<DesktopIdentityState>(),
            &context.actor_id,
            &context.workspace_id,
        )?;
        if app.get_webview("main").filter(is_main_renderer).is_none() {
            return Err("ai_avatar.control.owner_unavailable");
        }
        require_effect_permission(&app)?;
        let request = self.state.issue(context, self.enabled)?;
        if app.emit_to("main", REQUEST_EVENT, &request).is_err() {
            self.state.abandon(&request);
            return Err("ai_avatar.control.owner_unavailable");
        }
        let result = self.state.wait(&request);
        if result.is_err() {
            self.state.abandon(&request);
            let _ = app.emit_to("main", CANCEL_EVENT, json!({"request_id": request.request_id, "authority_token": request.authority_token, "owner_person_id": request.owner_person_id, "workspace_id": request.workspace_id}));
        }
        result
    }
}

impl YichenToolHandler for AvatarToolHandler {
    fn execute(
        &self,
        context: &YichenToolExecutionContext,
        arguments: &Value,
    ) -> YichenToolHandlerOutcome {
        match self.run(context, arguments) {
            Ok(value) => YichenToolHandlerOutcome::Succeeded(value),
            Err(code) => YichenToolHandlerOutcome::Failed {
                status: YichenToolCallStatus::Failed,
                error: ErrorEnvelope::new(
                    code,
                    ErrorCategory::DependencyUnavailable,
                    format!("error.{code}"),
                    Retryability::Never,
                    ErrorSeverity::Error,
                    context.trace_id.clone(),
                )
                .expect("static avatar tool error is valid"),
            },
        }
    }
}

pub(crate) fn tool_handlers(
    app: Arc<Mutex<Option<AppHandle>>>,
    state: AiAvatarControlState,
) -> Vec<(&'static str, Box<dyn YichenToolHandler>)> {
    [(DISABLE_TOOL_ID, false), (ENABLE_TOOL_ID, true)]
        .into_iter()
        .map(|(tool_id, enabled)| {
            (
                tool_id,
                Box::new(AvatarToolHandler {
                    app: Arc::clone(&app),
                    state: state.clone(),
                    enabled,
                }) as Box<dyn YichenToolHandler>,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_tool_registry::YichenToolCallerPrincipal;

    fn snapshot(enabled: bool) -> AiAvatarControlSnapshot {
        AiAvatarControlSnapshot {
            enabled,
            selected_mode: "live2d".to_owned(),
            effective_mode: "off".to_owned(),
            runtime_phase: "inactive".to_owned(),
            control_profile: "off".to_owned(),
        }
    }

    fn context() -> YichenToolExecutionContext {
        YichenToolExecutionContext {
            actor_id: "person-1".to_owned(),
            workspace_id: "personal-1".to_owned(),
            caller_principal: YichenToolCallerPrincipal::module(
                "module.beichen.local",
                "personal-1",
            )
            .expect("principal"),
            call_id: "a".repeat(32),
            trace_id: "b".repeat(32),
            deadline_unix_ms: u64::MAX,
        }
    }

    #[test]
    fn deferred_host_preserves_handlers_and_fails_closed_until_bound() {
        let app = Arc::new(Mutex::new(None::<AppHandle>));
        let state = AiAvatarControlState::default();
        let handlers = tool_handlers(Arc::clone(&app), state.clone());
        assert_eq!(handlers.len(), 2);
        assert_eq!(handlers[0].0, DISABLE_TOOL_ID);
        assert_eq!(handlers[1].0, ENABLE_TOOL_ID);
        let handler = AvatarToolHandler {
            app,
            state,
            enabled: true,
        };
        assert_eq!(
            handler.run(&context(), &json!({})),
            Err("ai_avatar.control.owner_unavailable")
        );
    }

    fn authorize(request: &ControlRequest) -> AiAvatarControlAuthorizeRequest {
        AiAvatarControlAuthorizeRequest {
            request_id: request.request_id.clone(),
            authority_token: request.authority_token.clone(),
            owner_person_id: request.owner_person_id.clone(),
            workspace_id: request.workspace_id.clone(),
            expected_snapshot_revision: request.expected_snapshot_revision,
        }
    }

    fn ack(request: &ControlRequest, value: AiAvatarControlSnapshot) -> AiAvatarControlAckRequest {
        AiAvatarControlAckRequest {
            request_id: request.request_id.clone(),
            authority_token: request.authority_token.clone(),
            owner_person_id: request.owner_person_id.clone(),
            workspace_id: request.workspace_id.clone(),
            ok: true,
            snapshot: Some(value),
            error_code: None,
        }
    }

    #[test]
    fn reported_state_is_scoped_revisioned_and_not_a_renderer_success_claim() {
        let state = AiAvatarControlState::default();
        let first = state
            .report("person-1", "personal-1", snapshot(false))
            .expect("report");
        assert_eq!(
            state.report("person-1", "personal-1", snapshot(false)),
            Ok(first)
        );
        assert!(state.projection("person-2", "personal-1").is_err());
        assert!(state.projection("person-1", "personal-2").is_err());
        let request = state.issue(&context(), true).expect("issue");
        assert_eq!(
            state.acknowledge(ack(&request, snapshot(true))),
            Err("ai_avatar.control.authority_invalid")
        );
        state
            .authorize(&authorize(&request), || Ok(()))
            .expect("current gate");
        assert_eq!(
            state.authorize(&authorize(&request), || Ok(())),
            Err("ai_avatar.control.authority_invalid")
        );
        state
            .acknowledge(ack(&request, snapshot(true)))
            .expect("ack");
        let result = state.wait(&request).expect("formal configuration receipt");
        assert_eq!(result["configured_enabled"], true);
        assert_eq!(result["ai_avatar_control"]["effective_mode"], "off");
        assert_eq!(result["ai_avatar_control"]["runtime_phase"], "inactive");
        assert_eq!(result["completion_semantics"], "committed_configuration");
    }

    #[test]
    fn permission_revocation_scope_changes_and_stale_snapshot_fail_closed() {
        let state = AiAvatarControlState::default();
        state
            .report("person-1", "personal-1", snapshot(false))
            .expect("report");
        let request = state.issue(&context(), true).expect("issue");
        let mut wrong_scope = authorize(&request);
        wrong_scope.workspace_id = "personal-2".to_owned();
        assert!(
            state
                .authorize(&wrong_scope, || panic!("wrong scope must not reach gate"))
                .is_err()
        );
        assert_eq!(
            state.authorize(&authorize(&request), || Err(
                "ai_avatar.control.core_forbidden"
            )),
            Err("ai_avatar.control.core_forbidden")
        );
        assert_eq!(
            state.acknowledge(ack(&request, snapshot(true))),
            Err("ai_avatar.control.authority_invalid")
        );
        state
            .report("person-1", "personal-1", snapshot(true))
            .expect("manual setting change");
        assert_eq!(
            state.authorize(&authorize(&request), || panic!(
                "stale revision must not reach gate"
            )),
            Err("ai_avatar.control.snapshot_changed")
        );
        state.abandon(&request);
        let request = state.issue(&context(), false).expect("new close request");
        assert!(
            state
                .authorize(&authorize(&request), || {
                    state.clear()?;
                    Ok(())
                })
                .is_err()
        );
        assert!(state.acknowledge(ack(&request, snapshot(false))).is_err());
        assert!(state.wait(&request).is_err());
    }

    #[test]
    fn cancelled_and_expired_tickets_cannot_commit_or_ack_success() {
        let state = AiAvatarControlState::default();
        state
            .report("person-1", "personal-1", snapshot(false))
            .expect("report");
        let cancellation = Arc::new(AtomicBool::new(false));
        let _run = state
            .bind_run(&context().trace_id, &cancellation)
            .expect("run");
        let request = state.issue(&context(), true).expect("issue");
        cancellation.store(true, Ordering::Release);
        state.notify_cancellation();
        assert_eq!(
            state.authorize(&authorize(&request), || panic!(
                "cancelled request must not reach gate"
            )),
            Err("ai_avatar.control.request_expired")
        );
        assert!(state.acknowledge(ack(&request, snapshot(true))).is_err());
        assert_eq!(state.wait(&request), Err("ai_avatar.control.cancelled"));
        cancellation.store(false, Ordering::Release);
        let request = state.issue(&context(), true).expect("issue");
        state
            .inner
            .0
            .lock()
            .expect("state")
            .pending
            .as_mut()
            .expect("pending")
            .request
            .deadline_unix_ms = 0;
        assert!(
            state
                .authorize(&authorize(&request), || panic!(
                    "expired request must not reach gate"
                ))
                .is_err()
        );
        assert!(state.acknowledge(ack(&request, snapshot(true))).is_err());
        assert!(state.wait(&request).is_err());
        let request = state
            .issue(&context(), true)
            .expect("issue after expired request");
        state.cancel_pending();
        assert!(
            state
                .authorize(&authorize(&request), || panic!(
                    "generation-cancelled request must not reach gate"
                ))
                .is_err()
        );
        assert_eq!(state.wait(&request), Err("ai_avatar.control.cancelled"));
    }

    #[test]
    fn visibility_uses_configured_enabled_and_cleanup_failure_keeps_close_retry() {
        let state = AiAvatarControlState::default();
        let mut visibility = YichenToolVisibilityContext {
            actor_id: context().actor_id,
            workspace_id: context().workspace_id,
            caller_principal: context().caller_principal,
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: Default::default(),
        };
        state.apply_visibility(&mut visibility);
        assert!(!visibility.granted_permissions.contains(ENABLE_PERMISSION));
        state
            .report("person-1", "personal-1", snapshot(false))
            .expect("report");
        state.apply_visibility(&mut visibility);
        assert!(visibility.granted_permissions.contains(ENABLE_PERMISSION));
        assert!(!visibility.granted_permissions.contains(DISABLE_PERMISSION));
        state
            .report("person-1", "personal-1", snapshot(true))
            .expect("report");
        state.apply_visibility(&mut visibility);
        assert!(!visibility.granted_permissions.contains(ENABLE_PERMISSION));
        assert!(visibility.granted_permissions.contains(DISABLE_PERMISSION));
        let mut failed = snapshot(false);
        failed.runtime_phase = "cleanup_failed".to_owned();
        state
            .report("person-1", "personal-1", failed)
            .expect("cleanup failure");
        state.apply_visibility(&mut visibility);
        assert!(!visibility.granted_permissions.contains(ENABLE_PERMISSION));
        assert!(visibility.granted_permissions.contains(DISABLE_PERMISSION));
        assert_eq!(
            state.issue(&context(), true).err(),
            Some("ai_avatar.control.cleanup_required")
        );
        let request = state
            .issue(&context(), false)
            .expect("closing retry remains allowed");
        state.abandon(&request);
    }

    #[test]
    fn bounded_wait_releases_state_mutex_for_correlated_ack() {
        let state = AiAvatarControlState::default();
        state
            .report("person-1", "personal-1", snapshot(false))
            .expect("report");
        let request = state.issue(&context(), true).expect("issue");
        let waiter_state = state.clone();
        let waiter_request = request.clone();
        let waiter = std::thread::spawn(move || waiter_state.wait(&waiter_request));
        state
            .authorize(&authorize(&request), || Ok(()))
            .expect("current gate");
        state
            .acknowledge(ack(&request, snapshot(true)))
            .expect("ack while waiting");
        assert!(waiter.join().expect("waiter").is_ok());
    }

    #[test]
    fn active_projection_requires_matching_configuration_and_activation() {
        let mut active = snapshot(true);
        active.effective_mode = "live2d".to_owned();
        active.runtime_phase = "active".to_owned();
        active.control_profile = "live2d.hiyori".to_owned();
        assert!(active.validate().is_ok());
        let mut invalid = active.clone();
        invalid.enabled = false;
        assert!(invalid.validate().is_err());
        let mut invalid = active.clone();
        invalid.runtime_phase = "transitioning".to_owned();
        assert!(invalid.validate().is_err());
        let mut invalid = active;
        invalid.selected_mode = "vrm3d".to_owned();
        assert!(invalid.validate().is_err());
        let mut closing = snapshot(false);
        closing.runtime_phase = "active".to_owned();
        assert!(closing.validate().is_ok());
    }

    #[test]
    fn package_is_bounded_and_exposes_only_settings_owner_switches() {
        let package = tool_package();
        package.validate().expect("valid package");
        assert_eq!(package.provider_module, PROVIDER_MODULE);
        assert_eq!(package.tools.len(), 2);
        for tool in &package.tools {
            assert_eq!(tool.execution_mode, YichenToolExecutionMode::Immediate);
            assert_eq!(
                tool.execution_limits.as_ref().expect("bounded").timeout_ms,
                TIMEOUT_MS as u32
            );
            assert_eq!(tool.input_schema["additionalProperties"], false);
        }
    }
}
