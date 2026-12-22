//! Local, visible Computer Use owned by a live native Beichen conversation.
//! Long-term observation, loopback diagnostics and the managed browser are not input authorities.

use std::cell::RefCell;
use std::sync::Arc;
#[cfg(not(windows))]
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::AppHandle;
use yichen_contracts::{
    BeichenConversationInteraction, BeichenConversationInteractionKind,
    BeichenConversationInteractionResponse, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    Retryability, SafeValue, YichenToolCallStatus, YichenToolIdentityKind, YichenToolWorkspaceScope,
};
use yichen_managed_sidecar::ManagedSidecarRuntimeWitness;
use yichen_tool_executor::{YichenToolExecutionContext, YichenToolHandlerOutcome};
use yichen_tool_registry::{YichenToolCallerPrincipal, YichenToolVisibilityContext};

use crate::auth::AuthenticatedInterconnectScope;

pub(crate) const SESSION_PERMISSION: &str = "computer_use.native_conversation";
pub(crate) const INPUT_ENTRY_PERMISSION: &str = "computer_use.native_input_entry";
pub(crate) const PROVIDER: &str = "module.computer_use";
pub(crate) const PREFIX: &str = "yichen.computer_use.";
pub(crate) const NATIVE_APPROVAL_AVAILABLE: bool = cfg!(windows);
const DENIED: &str = "computer_use.native_conversation_required";
const UNQUALIFIED: &str = "vision_control.input_native_qualification_required";
const INVALID: &str = "computer_use.invalid_arguments";

pub(crate) enum NativeRunOrigin {
    Direct,
    InputAnswer(BeichenConversationInteractionResponse),
}

impl NativeRunOrigin {
    pub(crate) fn from_local_conversation(payload: &Value, live_main_renderer: bool) -> Option<Self> {
        if !live_main_renderer
            || !payload.pointer("/activity_context/projection/surface/surface_id")
                .and_then(Value::as_str)
                .is_some_and(|surface| !matches!(surface, "system:vision_control:active_poll" | "desktop:agent-bridge"))
        {
            return None;
        }
        match payload.get("interaction_response").filter(|response| !response.is_null()) {
            None => payload.get("text").and_then(Value::as_str)
                .is_some_and(|text| !text.trim().is_empty()).then_some(Self::Direct),
            Some(response) => {
                let response: BeichenConversationInteractionResponse = serde_json::from_value(response.clone()).ok()?;
                (response.kind == BeichenConversationInteractionKind::Input
                    && response.decision.is_none()
                    && response.validate().is_ok()).then_some(Self::InputAnswer(response))
            }
        }
    }
}

#[cfg(any(windows, test))]
fn is_window_read_only_call(method: &str, arguments: &Value) -> bool {
    matches!(method, "status" | "stop") || matches!(method, "capture" | "request_access")
        && arguments.pointer("/target/kind").and_then(Value::as_str) == Some("window")
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DesktopCaptureTargetSelection {
    Window { application: String },
    Display { display: String },
}

impl DesktopCaptureTargetSelection {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Window { .. } => "window",
            Self::Display { .. } => "display",
        }
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let valid = match self {
            Self::Window { application } => valid_application(application),
            Self::Display { display } => {
                display == "primary"
                    || ((!display.starts_with('0'))
                        && (1..=5).contains(&display.len())
                        && display.bytes().all(|byte| byte.is_ascii_digit()))
            }
        };
        valid.then_some(()).ok_or(INVALID)
    }
}

fn valid_application(value: &str) -> bool {
    (5..=120).contains(&value.len())
        && value.as_bytes()[value.len() - 4..].eq_ignore_ascii_case(b".exe")
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b' '))
}

#[cfg(windows)]
pub(crate) const NATIVE_DRIVER_QUALIFIED: bool =
    yichen_webview_native::computer_use::windows_dispatch_qualified();
#[cfg(not(windows))]
pub(crate) const NATIVE_DRIVER_QUALIFIED: bool = false;

#[derive(Clone, Default)]
pub(crate) struct ComputerUseCoordinator {
    #[cfg(windows)]
    inner: Arc<std::sync::Mutex<win::Coordinator>>,
    #[cfg(windows)]
    revocation_epoch: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(windows)]
    observation_epoch: Arc<std::sync::atomic::AtomicU64>,
}

impl std::fmt::Debug for ComputerUseCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputerUseCoordinator")
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
pub(crate) use win::{
    BoundComputerUseCaptureTarget, NativeRun, RunLease, RunRetirement,
    resolve_computer_use_capture_target,
};

#[cfg(not(windows))]
pub(crate) struct NativeRun;
#[cfg(not(windows))]
pub(crate) struct RunRetirement;
#[cfg(not(windows))]
impl RunRetirement {
    pub(crate) fn complete(&mut self) {}
    pub(crate) fn park_for_input(&mut self, _: BeichenConversationInteraction) {}
}
#[cfg(not(windows))]
impl NativeRun {
    pub(crate) fn bind(
        _: AppHandle,
        _: AuthenticatedInterconnectScope,
        _: &str,
        _: u64,
        _: &str,
        _: ManagedSidecarRuntimeWitness,
        _: Arc<AtomicBool>,
        origin: NativeRunOrigin,
    ) -> Option<(Arc<Self>, RunRetirement)> {
        if let NativeRunOrigin::InputAnswer(response) = origin {
            drop(response);
        }
        None
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<NativeRun>>> = const { RefCell::new(None) };
}

pub(crate) fn with_native_run<T>(run: Option<&Arc<NativeRun>>, callback: impl FnOnce() -> T) -> T {
    struct Reset(Option<Arc<NativeRun>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            CURRENT.with(|slot| slot.replace(self.0.take()));
        }
    }
    // The standard executor calls the registered tool synchronously.
    let _reset = Reset(CURRENT.with(|slot| slot.replace(run.cloned())));
    callback()
}

pub(crate) fn available_to_native_conversation(visibility: &YichenToolVisibilityContext) -> bool {
    NATIVE_APPROVAL_AVAILABLE
        && visibility.workspace_scope == YichenToolWorkspaceScope::Personal
        && visibility.identity_kind == YichenToolIdentityKind::FormalDevice
        && visibility.caller_principal.module_id() == "module.beichen.local"
        && visibility
            .visible_provider_modules
            .as_ref()
            .is_none_or(|modules| modules.contains(PROVIDER))
}

pub(crate) fn preparation_principal(
    visibility: &YichenToolVisibilityContext,
) -> Result<Option<YichenToolCallerPrincipal>, &'static str> {
    if !available_to_native_conversation(visibility) {
        return Ok(None);
    }
    #[cfg(windows)]
    return CURRENT.with(|slot| {
        let slot = slot.borrow();
        let Some(run) = slot.as_ref() else {
            return Ok(None);
        };
        if !run.matches_caller(&visibility.actor_id, &visibility.workspace_id) {
            return Err(DENIED);
        }
        run.check_current()?;
        run.principal().map(Some)
    });
    #[cfg(not(windows))]
    Ok(None)
}

pub(crate) fn apply_visibility(visibility: &mut YichenToolVisibilityContext) {
    use crate::agent_bridge::VISION_INPUT_PERMISSION;
    visibility.granted_permissions.retain(|p| {
        !matches!(
            p.as_str(),
            SESSION_PERMISSION
                | INPUT_ENTRY_PERMISSION
                | VISION_INPUT_PERMISSION
                | "computer_use.capture"
                | "vision_control.session.capture"
        ) && !p.starts_with("computer_use.binding.")
            && !p.starts_with("vision_control.binding.")
    });
    if !preparation_principal(visibility).is_ok_and(|principal| principal.is_some()) {
        return;
    }
    #[cfg(windows)]
    CURRENT.with(|slot| {
        if let Some(run) = slot.borrow().as_ref() {
            visibility
                .granted_permissions
                .insert(SESSION_PERMISSION.to_owned());
            visibility
                .granted_permissions
                .insert(format!("computer_use.binding.s{}", run.run_id()));
            if !run.is_read_only_resume() {
                visibility.granted_permissions.insert(INPUT_ENTRY_PERMISSION.to_owned());
            }
            if run.input_active() {
                visibility
                    .granted_permissions
                    .insert(VISION_INPUT_PERMISSION.to_owned());
            }
        }
    });
}

pub(crate) fn check_preparation(tool_id: &str, arguments: &Value) -> Result<(), &'static str> {
    let method = tool_id.strip_prefix(PREFIX).ok_or(DENIED)?;
    #[cfg(windows)]
    return CURRENT.with(|slot| {
        slot.borrow().as_ref().ok_or(DENIED)?.check_call_scope(method, arguments)
    });
    #[cfg(not(windows))]
    {
        let _ = (method, arguments);
        Err(DENIED)
    }
}

pub(crate) fn dispatch(
    method: &'static str,
    context: &YichenToolExecutionContext,
    arguments: &Value,
) -> YichenToolHandlerOutcome {
    let read_only_capture = method == "capture" && arguments.get("target").is_some();
    let result = if !NATIVE_DRIVER_QUALIFIED
        && !read_only_capture
        && !matches!(method, "request_access" | "status" | "stop")
    {
        Err(UNQUALIFIED)
    } else {
        #[cfg(windows)]
        {
            let run = CURRENT.with(|slot| slot.borrow().clone());
            run.ok_or(DENIED)
                .and_then(|run| run.call(method, context, arguments))
        }
        #[cfg(not(windows))]
        {
            let _ = (method, arguments);
            Err(DENIED)
        }
    };
    let code = match result {
        Ok(output) => return YichenToolHandlerOutcome::Succeeded(output),
        Err(code) => code,
    };
    let uncertain = code == "computer_use.input_outcome_unknown";
    let mut error = ErrorEnvelope::new(
        code,
        ErrorCategory::Authorization,
        format!("error.{code}"),
        Retryability::Never,
        ErrorSeverity::Error,
        context.trace_id.clone(),
    )
    .expect("bounded native Computer Use error");
    if uncertain {
        error.safe_params.insert(
            "call_id".to_owned(),
            SafeValue::String(context.call_id.clone()),
        );
        error
            .safe_params
            .insert("outcome_known".to_owned(), SafeValue::Boolean(false));
    }
    YichenToolHandlerOutcome::Failed {
        status: if uncertain {
            YichenToolCallStatus::Uncertain
        } else {
            YichenToolCallStatus::Failed
        },
        error,
    }
}

#[cfg(not(windows))]
impl ComputerUseCoordinator {
    pub(crate) fn invalidate(&self, _: &'static str) {}
    pub(crate) fn invalidate_observation(&self, _: &'static str) {}
    pub(crate) fn observation_status(&self, _: &str) -> (bool, Option<&'static str>) {
        (false, None)
    }
    pub(crate) fn stop_observation(&self, _: &str) {}
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::collections::{BTreeSet, VecDeque};
    use std::ffi::OsString;
    use std::sync::{
        Mutex, MutexGuard, OnceLock, Weak,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};

    use sha2::{Digest, Sha256};
    use tauri::{Emitter, Manager};
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
    use yichen_webview_native::computer_use::{
        PhysicalScreenPoint, VisibleControlGuard, VisibleDispatchReceipt, VisibleEntryError,
        VisibleInput, VisibleInputError, VisibleInputFrame, VisibleMouseButton,
        VisiblePointerCoordinates, VisibleStopReason, VisibleWindowTarget,
    };
    use yichen_webview_native::{VisionDisplayCaptureIdentity, bind_vision_display_capture_target};

    use crate::agent_bridge::{
        COMPUTER_USE_GRANT_TTL, DesktopVisionControlState, ObservedComputerUseGrant,
        VisionCaptureBinding, VisionCaptureSnapshot, VisionCaptureSource,
        capture_selected_vision_frame, valid_vision_frame_ref,
    };
    use crate::auth::DesktopIdentityState;
    use crate::beichen::DesktopBeichenState;
    use crate::computer_use_preview::{self, ComputerUsePreviewRow, ComputerUsePreviewScope};
    use crate::mode::DesktopModeState;

    const STATE: &str = "computer_use.state_unavailable";
    const RETIRED: &str = "computer_use.run_ended";
    const EXPIRED: &str = "computer_use.authorization_expired";
    const NOT_APPROVED: &str = "computer_use.authorization_required";
    const APPROVAL_PENDING: &str = "computer_use.manual_approval_pending";
    const APPROVAL_EXPIRED: &str = "computer_use.manual_approval_expired";
    const NOT_ACTIVE: &str = "computer_use.enter_required";
    const REVOKED: &str = "computer_use.revoked";
    const DEADLINE: &str = "computer_use.deadline_elapsed";
    const STALE_FRAME: &str = "computer_use.frame_stale";
    const RECORDED: &str = "computer_use.call_already_recorded";
    const RECEIPTS_FULL: &str = "computer_use.receipts_full";
    const UNKNOWN: &str = "computer_use.input_outcome_unknown";
    const PREVIOUS_UNKNOWN: &str = "computer_use.previous_input_outcome_unknown";
    const TARGET_CHANGED: &str = "computer_use.target_changed";
    const TARGET_UNAVAILABLE: &str = "computer_use.capture_target_unavailable";
    const TARGET_MISMATCH: &str = "computer_use.target_change_requires_new_run";
    const READ_TARGET_RESELECT: &str = "computer_use.new_read_only_target_requires_access";
    const MANUAL_TTL: Duration = Duration::from_secs(90);
    const MAX_RECEIPTS: usize = 128;
    const MAX_RENEWAL_POINTS: usize = 128;
    const MAX_PARKED_INPUTS: usize = 32;

    #[derive(Deserialize)]
    struct CaptureTargetCatalog {
        windows: Vec<CaptureCatalogEntry>,
        displays: Vec<CaptureCatalogEntry>,
    }

    #[derive(Deserialize)]
    struct CaptureCatalogEntry {
        kind: String,
        target_id: String,
        primary: Option<bool>,
    }

    enum BoundCaptureNative {
        Window(Arc<VisibleWindowTarget>),
        Display {
            target_id: String,
            identity: VisionDisplayCaptureIdentity,
        },
    }

    pub(crate) struct BoundComputerUseCaptureTarget {
        selection: DesktopCaptureTargetSelection,
        native: BoundCaptureNative,
    }

    impl BoundComputerUseCaptureTarget {
        pub(crate) fn kind(&self) -> &'static str {
            self.selection.kind()
        }

        pub(crate) fn matches_selection(&self, selection: &DesktopCaptureTargetSelection) -> bool {
            self.selection == *selection
        }

        pub(crate) fn target_id(&self) -> &str {
            match &self.native {
                BoundCaptureNative::Window(window) => window.target_id(),
                BoundCaptureNative::Display { target_id, .. } => target_id,
            }
        }

        pub(crate) fn check(&self) -> Result<(), &'static str> {
            let current = match &self.native {
                BoundCaptureNative::Window(window) => window.still_bound(window.target_id()),
                BoundCaptureNative::Display {
                    target_id,
                    identity,
                } => bind_vision_display_capture_target(target_id)
                    .is_ok_and(|current| current == *identity),
            };
            current.then_some(()).ok_or(TARGET_CHANGED)
        }

        pub(crate) fn verify_snapshot(
            &self,
            snapshot: &VisionCaptureSnapshot,
        ) -> Result<(), &'static str> {
            match &self.native {
                BoundCaptureNative::Window(window) => snapshot.visible_frame(window).map(|_| ()),
                BoundCaptureNative::Display { identity, .. } => {
                    snapshot.verify_display_identity(identity)
                }
            }
        }

        fn matches_approval(&self, next: &Self) -> bool {
            if !self.matches_selection(&next.selection) {
                return false;
            }
            match (&self.native, &next.native) {
                (BoundCaptureNative::Window(previous), BoundCaptureNative::Window(next)) => {
                    previous.still_bound(next.target_id())
                }
                (
                    BoundCaptureNative::Display {
                        target_id,
                        identity,
                    },
                    BoundCaptureNative::Display {
                        target_id: next_id,
                        identity: next_identity,
                    },
                ) => target_id == next_id && identity == next_identity && self.check().is_ok(),
                _ => false,
            }
        }

        fn approval_label(&self) -> String {
            match (&self.selection, &self.native) {
                (_, BoundCaptureNative::Window(window)) => window.approval_label().to_owned(),
                (DesktopCaptureTargetSelection::Display { display }, _) if display == "primary" => {
                    "主显示器".to_owned()
                }
                (DesktopCaptureTargetSelection::Display { display }, _) => {
                    format!("显示器 {display}")
                }
                _ => unreachable!("resolved target preserves selection kind"),
            }
        }
    }

    fn unique_capture_target<T>(
        mut candidates: impl Iterator<Item = T>,
    ) -> Result<T, &'static str> {
        let first = candidates.next().ok_or(TARGET_UNAVAILABLE)?;
        if candidates.next().is_some() {
            return Err("computer_use.capture_target_ambiguous");
        }
        Ok(first)
    }

    fn selected_display<'a>(
        displays: &'a [CaptureCatalogEntry],
        display: &str,
    ) -> Result<&'a str, &'static str> {
        let target_id = format!(r"display:\\.\DISPLAY{display}");
        unique_capture_target(
            displays
                .iter()
                .filter(|entry| {
                    entry.kind == "display"
                        && if display == "primary" {
                            entry.primary == Some(true)
                        } else {
                            entry.target_id == target_id
                        }
                })
                .map(|entry| entry.target_id.as_str()),
        )
    }

    pub(crate) fn resolve_computer_use_capture_target(
        beichen: &DesktopBeichenState,
        person_id: &str,
        selection: &DesktopCaptureTargetSelection,
        check_current: impl Fn() -> Result<(), &'static str>,
    ) -> Result<BoundComputerUseCaptureTarget, &'static str> {
        selection.validate()?;
        check_current()?;
        let _profile = beichen.try_normal_profile_read(person_id)?;
        let output = crate::vision_utility::run_guarded(
            beichen,
            "quick-capture",
            [OsString::from("--list-targets")],
            Duration::from_secs(8),
            crate::VISION_CONTROL_TARGETS_MAX_OUTPUT_BYTES as u64,
            &|| check_current().is_ok(),
        )
        .map_err(|_| check_current().err().unwrap_or(TARGET_UNAVAILABLE))?;
        check_current()?;
        if !output.status.success() {
            return Err(TARGET_UNAVAILABLE);
        }
        let catalog: CaptureTargetCatalog =
            serde_json::from_slice(&output.stdout).map_err(|_| TARGET_UNAVAILABLE)?;
        let native = match selection {
            DesktopCaptureTargetSelection::Window { application } => {
                let mut matched = None;
                for entry in catalog
                    .windows
                    .iter()
                    .filter(|entry| entry.kind == "window")
                {
                    check_current()?;
                    let Ok(window) = VisibleWindowTarget::bind(&entry.target_id) else {
                        continue;
                    };
                    if window.matches_application_name(application)
                        && matched.replace(window).is_some()
                    {
                        return Err("computer_use.capture_target_ambiguous");
                    }
                }
                BoundCaptureNative::Window(matched.ok_or(TARGET_UNAVAILABLE)?)
            }
            DesktopCaptureTargetSelection::Display { display } => {
                let target_id = selected_display(&catalog.displays, display)?;
                let identity = bind_vision_display_capture_target(target_id)
                    .map_err(|_| TARGET_UNAVAILABLE)?;
                if display == "primary" && !identity.is_primary() {
                    return Err(TARGET_CHANGED);
                }
                BoundCaptureNative::Display {
                    target_id: target_id.to_owned(),
                    identity,
                }
            }
        };
        let target = BoundComputerUseCaptureTarget {
            selection: selection.clone(),
            native,
        };
        check_current()?;
        target.check()?;
        Ok(target)
    }

    enum LeaseTarget {
        Input(Arc<VisibleWindowTarget>),
        ReadOnly(BoundComputerUseCaptureTarget),
    }

    impl LeaseTarget {
        fn check(&self) -> Result<(), &'static str> {
            match self {
                Self::Input(target) => target
                    .still_bound(target.target_id())
                    .then_some(())
                    .ok_or(TARGET_CHANGED),
                Self::ReadOnly(bound) => bound.check(),
            }
        }

        fn matches_approval(&self, next: &Self) -> bool {
            match (self, next) {
                (Self::Input(previous), Self::Input(next)) => {
                    previous.still_bound(next.target_id())
                }
                (Self::ReadOnly(bound), Self::ReadOnly(next)) => bound.matches_approval(next),
                _ => false,
            }
        }

        fn input(&self) -> Result<&Arc<VisibleWindowTarget>, &'static str> {
            match self {
                Self::Input(target) => Ok(target),
                Self::ReadOnly(_) => Err("computer_use.read_only_target"),
            }
        }

        fn scope(&self) -> &'static str {
            match self {
                Self::Input(_) => "input",
                Self::ReadOnly(_) => "read_only",
            }
        }
    }

    pub(super) struct Coordinator {
        current: Weak<RunLease>,
        conversation: Option<String>,
        retention_allowed: bool,
        confirmed: Option<CachedApproval>,
        parked_inputs: VecDeque<ReadOnlyInputWait>,
        receipts: VecDeque<Receipt>,
    }

    impl Default for Coordinator {
        fn default() -> Self {
            Self {
                current: Weak::new(),
                conversation: None,
                retention_allowed: false,
                confirmed: None,
                parked_inputs: VecDeque::new(),
                receipts: VecDeque::new(),
            }
        }
    }

    impl ComputerUseCoordinator {
        pub(crate) fn claim(&self, run: &Arc<RunLease>) -> Result<(), &'static str> {
            self.claim_at(run, Instant::now())
        }

        fn claim_at(&self, run: &Arc<RunLease>, now: Instant) -> Result<(), &'static str> {
            self.claim_for_scope(run, now, true)
        }

        pub(crate) fn claim_input_after_read(
            &self,
            run: &Arc<RunLease>,
        ) -> Result<(), &'static str> {
            let mut state = self.inner.lock().map_err(|_| STATE)?;
            if state.current.as_ptr() != Arc::as_ptr(run) || !run.write_fence_current(self) {
                return Err(REVOKED);
            }
            run.claim_epoch
                .get()
                .ok_or(REVOKED)?
                .observation
                .set(self.observation_epoch.load(Ordering::Acquire))
                .map_err(|_| TARGET_MISMATCH)?;
            if state
                .confirmed
                .as_ref()
                .is_some_and(|approval| approval.conversation == run.conversation)
            {
                state.confirmed = None;
            }
            Ok(())
        }

        fn claim_for_scope(
            &self,
            run: &Arc<RunLease>,
            now: Instant,
            binds_observation: bool,
        ) -> Result<(), &'static str> {
            let mut state = self.inner.lock().map_err(|_| STATE)?;
            if let Some(current) = state.current.upgrade() {
                if Arc::ptr_eq(&current, run) {
                    return (run
                        .claim_epoch
                        .get()
                        .is_some_and(|epoch| epoch.observation.get().is_some())
                        == binds_observation)
                        .then_some(())
                        .ok_or(TARGET_MISMATCH);
                }
                // An expired native dialog can remain visible, but cannot own input admission.
                let abandoned = current.retired.load(Ordering::Acquire)
                    && current.data.try_lock().is_ok_and(|mut data| {
                        data.reconcile(now);
                        data.stopped.is_some()
                    });
                if !abandoned {
                    return Err("computer_use.busy");
                }
            }
            if run.retired.load(Ordering::Acquire) || run.writes_revoked.load(Ordering::Acquire) {
                return Err(RETIRED);
            }
            let observation = if binds_observation {
                OnceLock::from(self.observation_epoch.load(Ordering::Acquire))
            } else {
                OnceLock::new()
            };
            run.claim_epoch
                .set(ClaimEpoch {
                    global: self.revocation_epoch.load(Ordering::Acquire),
                    observation,
                })
                .map_err(|_| "computer_use.authorization_changed")?;
            state.current = Arc::downgrade(run);
            state.conversation = Some(run.conversation.clone());
            state.retention_allowed = true;
            Ok(())
        }

        fn release(&self, run: &Arc<RunLease>, confirmed: Option<CachedApproval>) {
            if let Ok(mut state) = self.inner.lock() {
                if state.current.as_ptr() == Arc::as_ptr(run) {
                    state.current = Weak::new();
                    state.conversation = None;
                    if state.retention_allowed && confirmed.is_some() {
                        state.confirmed = confirmed;
                    }
                    state.retention_allowed = false;
                }
            }
        }

        fn park_read_only_input(&self, run: &Arc<RunLease>, wait: ReadOnlyInputWait) {
            let Ok(now) = crate::ipc::unix_time_ms() else { return; };
            let Ok(mut state) = self.inner.lock() else { return; };
            let epoch = self.revocation_epoch.load(Ordering::Acquire);
            let at = Instant::now();
            if !wait.live_at(epoch, now, at)
                || state.current.as_ptr() == Arc::as_ptr(run) && !state.retention_allowed
            {
                return;
            }
            state.parked_inputs.retain(|entry| entry.live_at(epoch, now, at)
                && (entry.conversation != wait.conversation || entry.run_id != wait.run_id));
            if state.parked_inputs.len() == MAX_PARKED_INPUTS {
                state.parked_inputs.pop_front();
            }
            state.parked_inputs.push_back(wait);
        }

        fn take_read_only_input(
            &self,
            conversation: &str,
            answer: &BeichenConversationInteractionResponse,
        ) -> Option<ReadOnlyInputWait> {
            let now = crate::ipc::unix_time_ms().ok()?;
            self.take_read_only_input_at(conversation, answer, now, Instant::now())
        }

        fn take_read_only_input_at(
            &self,
            conversation: &str,
            answer: &BeichenConversationInteractionResponse,
            now: u64,
            at: Instant,
        ) -> Option<ReadOnlyInputWait> {
            if answer.kind != BeichenConversationInteractionKind::Input || answer.decision.is_some() {
                return None;
            }
            let mut state = self.inner.lock().ok()?;
            let epoch = self.revocation_epoch.load(Ordering::Acquire);
            state.parked_inputs.retain(|wait| wait.live_at(epoch, now, at));
            let index = state.parked_inputs.iter().position(|wait| {
                wait.conversation == conversation
                    && wait.run_id == answer.run_id
                    && wait.interaction_id == answer.interaction_id
            })?;
            state.parked_inputs.remove(index)
        }

        fn current(&self) -> Option<Arc<RunLease>> {
            self.inner.lock().ok()?.current.upgrade()
        }

        fn pending_for(&self, conversation: &str) -> bool {
            let Some(run) = self
                .current()
                .filter(|run| run.conversation == conversation)
            else {
                return false;
            };
            run.lock().is_ok_and(|mut data| {
                data.reconcile(Instant::now());
                data.stopped.is_none() && data.target.is_some() && data.grant.is_none()
            })
        }

        // A status hint is not a lease. Only take_confirmed can transfer it
        // after the requested OS target has been resolved again.
        fn cached_read_only_remaining(
            &self,
            conversation: &str,
            selection: Option<&DesktopCaptureTargetSelection>,
        ) -> Option<Duration> {
            let state = self.inner.lock().ok()?;
            let approval = state.confirmed.as_ref()?;
            let LeaseTarget::ReadOnly(bound) = approval.target.as_ref() else {
                return None;
            };
            if approval.conversation != conversation
                || selection.is_some_and(|selection| !bound.matches_selection(selection))
            {
                return None;
            }
            let remaining = approval.grant.remaining_at(Instant::now());
            (!remaining.is_zero()).then_some(remaining)
        }

        pub(crate) fn invalidate(&self, reason: &'static str) {
            self.publish_revocation();
            if let Ok(mut state) = self.inner.lock() {
                state.confirmed = None;
                state.parked_inputs.clear();
                state.retention_allowed = false;
                let run = state.current.upgrade();
                drop(state);
                if let Some(run) = run {
                    run.stop(reason);
                }
            }
        }

        pub(crate) fn invalidate_observation(&self, reason: &'static str) {
            self.observation_epoch.fetch_add(1, Ordering::AcqRel);
            if let Ok(mut state) = self.inner.lock() {
                if state.confirmed.as_ref().is_some_and(|approval| {
                    matches!(approval.target.as_ref(), LeaseTarget::Input(_))
                }) {
                    state.confirmed = None;
                }
                let current = state.current.upgrade().filter(|run| {
                    run.claim_epoch
                        .get()
                        .is_some_and(|epoch| epoch.observation.get().is_some())
                });
                if let Some(run) = current {
                    state.retention_allowed = false;
                    drop(state);
                    run.stop(reason);
                }
            }
        }

        fn publish_revocation(&self) {
            self.revocation_epoch.fetch_add(1, Ordering::AcqRel);
        }

        fn stop_conversation(&self, conversation: &str) {
            if let Ok(mut state) = self.inner.lock() {
                state.parked_inputs.retain(|wait| wait.conversation != conversation);
                if state
                    .confirmed
                    .as_ref()
                    .is_some_and(|grant| grant.conversation == conversation)
                {
                    state.confirmed = None;
                }
                if state.conversation.as_deref() == Some(conversation) {
                    state.retention_allowed = false;
                    let run = state.current.upgrade();
                    if let Some(run) = &run {
                        run.revoke_writes();
                    }
                    drop(state);
                    if let Some(run) = run {
                        run.stop("computer_use.stopped_by_agent");
                    }
                }
            }
        }

        fn take_confirmed(
            &self,
            run: &Arc<RunLease>,
            target: &LeaseTarget,
        ) -> Result<Option<Grant>, &'static str> {
            let mut state = self.inner.lock().map_err(|_| STATE)?;
            if state.current.as_ptr() != Arc::as_ptr(run) || !state.retention_allowed {
                return Err("computer_use.authorization_changed");
            }
            if state
                .confirmed
                .as_ref()
                .is_some_and(|approval| approval.grant.remaining_at(Instant::now()).is_zero())
            {
                state.confirmed = None;
            }
            if state.confirmed.as_ref().is_some_and(|previous| {
                previous.conversation == run.conversation
                    && previous.target.matches_approval(target)
            }) {
                return Ok(state.confirmed.take().map(|previous| previous.grant));
            }
            Ok(None)
        }

        pub(crate) fn observation_status(&self, observation: &str) -> (bool, Option<&'static str>) {
            let Some(run) = self.current() else {
                return (false, None);
            };
            let Ok(mut data) = run.lock() else {
                return (false, None);
            };
            if !data.observation_matches(observation) {
                return (false, None);
            }
            data.reconcile(Instant::now());
            (data.guard.is_some(), data.stopped)
        }

        pub(crate) fn stop_observation(&self, observation: &str) {
            if let Some(run) = self.current() {
                if let Ok(mut data) = run.lock() {
                    if data.observation_matches(observation) {
                        run.revoke_writes();
                        data.stop("computer_use.stopped_by_user");
                    }
                }
            }
        }

        fn read_receipt(
            &self,
            conversation: &str,
            call_id: Option<&str>,
        ) -> Result<Option<Value>, &'static str> {
            let state = self.inner.lock().map_err(|_| STATE)?;
            Ok(state
                .receipts
                .iter()
                .rev()
                .find(|receipt| {
                    receipt.conversation == conversation
                        && call_id.is_none_or(|id| receipt.call_id == id)
                })
                .map(Receipt::project))
        }

        fn reserve_receipt(
            &self,
            run: &Arc<RunLease>,
            call_id: &str,
            method: &'static str,
            input_frame_ref: &str,
        ) -> Result<(), &'static str> {
            let mut state = self.inner.lock().map_err(|_| STATE)?;
            if state.current.as_ptr() != Arc::as_ptr(run) || !run.write_fence_current(self) {
                return Err(REVOKED);
            }
            if state
                .receipts
                .iter()
                .any(|r| r.uses_call_id(&run.conversation, call_id))
            {
                return Err(RECORDED);
            }
            if state.receipts.len() == MAX_RECEIPTS {
                // Evict history, not this Run's replay protection.
                let index = state
                    .receipts
                    .iter()
                    .position(|receipt| !receipt.belongs_to(run))
                    .ok_or(RECEIPTS_FULL)?;
                state.receipts.remove(index);
            }
            state.receipts.push_back(Receipt {
                conversation: run.conversation.clone(),
                run: Arc::downgrade(run),
                call_id: call_id.to_owned(),
                method,
                input_frame_ref: input_frame_ref.to_owned(),
                disposition: None,
                renewed: false,
                readback: None,
            });
            Ok(())
        }

        fn settle_receipt(
            &self,
            run: &Arc<RunLease>,
            call_id: &str,
            disposition: InputDisposition,
            renewed: bool,
        ) -> Result<Value, &'static str> {
            let mut state = self.inner.lock().map_err(|_| UNKNOWN)?;
            let receipt = state
                .receipts
                .iter_mut()
                .find(|r| r.belongs_to(run) && r.call_id == call_id && r.disposition.is_none())
                .ok_or(UNKNOWN)?;
            receipt.disposition = Some(disposition);
            receipt.renewed = disposition == InputDisposition::VerifiedPointerMove && renewed;
            Ok(receipt.project())
        }

        fn attach_readback(
            &self,
            run: &Arc<RunLease>,
            capture_call_id: &str,
            frame_ref: &str,
            check_capture: impl FnOnce() -> Result<(), &'static str>,
        ) -> Result<Option<Value>, &'static str> {
            let mut state = self.inner.lock().map_err(|_| STATE)?;
            if state.current.as_ptr() != Arc::as_ptr(run) {
                return Err(REVOKED);
            }
            check_capture()?;
            if !run.write_fence_current(self) {
                return Err(REVOKED);
            }
            if state
                .receipts
                .iter()
                .any(|r| r.uses_call_id(&run.conversation, capture_call_id))
            {
                return Err(RECORDED);
            }
            let Some(receipt) = state.receipts.iter_mut().rev().find(|r| r.belongs_to(run)) else {
                return Ok(None);
            };
            match receipt.disposition {
                None | Some(InputDisposition::Unknown) => return Err(PREVIOUS_UNKNOWN),
                Some(InputDisposition::NotInserted) => return Ok(None),
                Some(InputDisposition::Inserted | InputDisposition::VerifiedPointerMove) => {}
            }
            if receipt.readback.is_some() {
                return Ok(None);
            }
            if receipt.input_frame_ref == frame_ref {
                return Err(STALE_FRAME);
            }
            receipt.readback = Some(Readback {
                capture_call_id: capture_call_id.to_owned(),
                frame_ref: frame_ref.to_owned(),
            });
            Ok(receipt.project_readback(true))
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum InputDisposition {
        NotInserted,
        Inserted,
        VerifiedPointerMove,
        Unknown,
    }

    impl InputDisposition {
        fn label(self) -> &'static str {
            match self {
                Self::NotInserted => "not_inserted",
                Self::Inserted => "input_inserted",
                Self::VerifiedPointerMove => "effect_verified",
                Self::Unknown => "outcome_unknown",
            }
        }
    }

    struct Readback {
        capture_call_id: String,
        frame_ref: String,
    }

    struct Receipt {
        conversation: String,
        run: Weak<RunLease>,
        call_id: String,
        method: &'static str,
        input_frame_ref: String,
        disposition: Option<InputDisposition>,
        renewed: bool,
        readback: Option<Readback>,
    }

    impl Receipt {
        fn belongs_to(&self, run: &Arc<RunLease>) -> bool {
            self.run.as_ptr() == Arc::as_ptr(run)
        }

        fn uses_call_id(&self, conversation: &str, call_id: &str) -> bool {
            self.conversation == conversation
                && (self.call_id == call_id
                    || self
                        .readback
                        .as_ref()
                        .is_some_and(|r| r.capture_call_id == call_id))
        }

        fn project_readback(&self, include_frame_ref: bool) -> Option<Value> {
            self.readback.as_ref().map(|readback| {
                let mut output = json!({"input_call_id": self.call_id, "input_frame_ref": self.input_frame_ref,
                    "capture_call_id": readback.capture_call_id, "application_effect_verified": false});
                if include_frame_ref {
                    output["frame_ref"] = json!(readback.frame_ref);
                }
                output
            })
        }

        fn project(&self) -> Value {
            let pointer_verified = self.disposition == Some(InputDisposition::VerifiedPointerMove);
            let mut output = json!({"call_id": self.call_id, "operation": self.method,
                "input_frame_ref": self.input_frame_ref,
                "status": self.disposition.unwrap_or(InputDisposition::Unknown).label(),
                "retryable": false, "lease_renewed": self.renewed,
                "effect_verified": pointer_verified,
                "effect_scope": pointer_verified.then_some("os_pointer_position"),
                "application_effect_verified": false});
            // Status identifies the observation without issuing its action token.
            if let Some(readback) = self.project_readback(false) {
                output["readback"] = readback;
            }
            output
        }
    }

    struct InputAttempt<'a> {
        coordinator: &'a ComputerUseCoordinator,
        run: &'a Arc<RunLease>,
        call_id: &'a str,
        settled: bool,
    }

    impl InputAttempt<'_> {
        fn settle(
            mut self,
            disposition: InputDisposition,
            renewed: bool,
        ) -> Result<Value, &'static str> {
            if disposition == InputDisposition::Unknown {
                self.run.stop(UNKNOWN);
            }
            let receipt =
                self.coordinator
                    .settle_receipt(self.run, self.call_id, disposition, renewed)?;
            self.settled = true;
            Ok(receipt)
        }
    }

    impl Drop for InputAttempt<'_> {
        fn drop(&mut self) {
            // A reserved attempt with no trustworthy settlement is never a retry.
            if !self.settled {
                self.run.stop(UNKNOWN);
            }
        }
    }

    #[derive(Debug, Clone)]
    enum Authority {
        Observed(ObservedComputerUseGrant),
        BeichenCore(u64),
        BeichenReadOnlyCore(u64),
        NativeManual(u64),
    }

    impl Authority {
        fn source(&self) -> &'static str {
            match self {
                Self::Observed(_) => "observation_checkbox",
                Self::BeichenCore(_) | Self::BeichenReadOnlyCore(_) => "beichen_core",
                Self::NativeManual(_) => "native_manual",
            }
        }
    }

    #[derive(Clone)]
    struct Grant {
        authority: Authority,
        last_effect_at: Instant,
        renewal_points: BTreeSet<(i32, i32)>,
    }

    impl Grant {
        fn new(authority: Authority, at: Instant) -> Self {
            Self {
                authority,
                last_effect_at: at,
                renewal_points: BTreeSet::new(),
            }
        }

        fn remaining_at(&self, now: Instant) -> Duration {
            COMPUTER_USE_GRANT_TTL
                .saturating_sub(now.saturating_duration_since(self.last_effect_at))
        }
    }

    #[derive(Clone)]
    struct CachedApproval {
        conversation: String,
        target: Arc<LeaseTarget>,
        grant: Grant,
    }

    struct ReadOnlyInputWait {
        conversation: String,
        run_id: String,
        interaction_id: String,
        expires_at_unix_ms: u64,
        revocation_epoch: u64,
        approval: Option<CachedApproval>,
    }

    impl ReadOnlyInputWait {
        fn live_at(&self, epoch: u64, now: u64, at: Instant) -> bool {
            self.revocation_epoch == epoch && now < self.expires_at_unix_ms
                && self.approval.as_ref().is_none_or(|approval| !approval.grant.remaining_at(at).is_zero())
        }
    }

    #[derive(Clone, Copy)]
    struct FrameLifetime {
        captured_at: u64,
        expires_at: u64,
    }

    impl FrameLifetime {
        fn from_receipt(receipt: &Value) -> Result<Self, &'static str> {
            let artifact = &receipt["artifact"];
            let captured_at = artifact["captured_at_unix_ms"].as_u64().ok_or(STATE)?;
            let expires_at = artifact["expires_at_unix_ms"].as_u64().ok_or(STATE)?;
            Ok(Self {
                captured_at,
                expires_at,
            })
        }

        fn valid_at(self, now_unix_ms: u64) -> bool {
            0 < self.captured_at && self.captured_at <= now_unix_ms && now_unix_ms < self.expires_at
        }
    }

    struct CaptureFrame<T> {
        reference: String,
        lifetime: FrameLifetime,
        native: T,
    }

    impl<T> CaptureFrame<T> {
        fn consume(
            slot: &mut Option<Self>,
            reference: &str,
            now_unix_ms: u64,
            reserve_receipt: impl FnOnce() -> Result<(), &'static str>,
        ) -> Result<Self, &'static str> {
            let frame = slot.as_ref().ok_or("computer_use.capture_required")?;
            if frame.reference != reference {
                return Err(STALE_FRAME);
            }
            if !frame.lifetime.valid_at(now_unix_ms) {
                *slot = None;
                return Err(STALE_FRAME);
            }
            reserve_receipt()?;
            slot.take().ok_or(STATE)
        }
    }

    #[derive(Default)]
    struct LeaseData {
        target: Option<Arc<LeaseTarget>>,
        observation_id: Option<String>,
        approval_requested_at: Option<Instant>,
        approval_may_outlive_turn: bool,
        grant: Option<Grant>,
        guard: Option<Arc<VisibleControlGuard>>,
        frame: Option<CaptureFrame<VisibleInputFrame>>,
        stopped: Option<&'static str>,
    }

    impl LeaseData {
        fn observation_matches(&self, expected: &str) -> bool {
            self.observation_id.as_deref() == Some(expected)
        }

        fn stop(&mut self, code: &'static str) {
            if let Some(guard) = self.guard.take() {
                guard.revoke();
            }
            self.frame = None;
            self.grant = None;
            self.target = None;
            self.approval_may_outlive_turn = false;
            self.stopped.get_or_insert(code);
        }

        fn reconcile(&mut self, now: Instant) {
            if let Some(Err(reason)) = self.guard.as_ref().map(|guard| guard.check()) {
                self.stop(stop_code(reason));
            } else if self
                .grant
                .as_ref()
                .is_some_and(|grant| grant.remaining_at(now).is_zero())
            {
                self.stop(EXPIRED);
            } else if self.grant.is_none()
                && self
                    .approval_requested_at
                    .is_some_and(|start| now.saturating_duration_since(start) >= MANUAL_TTL)
            {
                self.stop(APPROVAL_EXPIRED);
            }
        }

        fn check_open(&mut self) -> Result<(), &'static str> {
            self.reconcile(Instant::now());
            self.stopped
                .map_or(Ok(()), |reason| Err(blocked_call(reason)))
        }

        fn check_guard(&mut self, expected: &Arc<VisibleControlGuard>) -> Result<(), &'static str> {
            self.check_open()?;
            self.guard
                .as_ref()
                .is_some_and(|guard| Arc::ptr_eq(guard, expected))
                .then_some(())
                .ok_or(NOT_ACTIVE)
        }

        fn renew(
            &mut self,
            expected: &Arc<VisibleControlGuard>,
            at: Instant,
            point: PhysicalScreenPoint,
        ) -> bool {
            if self.stopped.is_some()
                || !self
                    .guard
                    .as_ref()
                    .is_some_and(|guard| Arc::ptr_eq(guard, expected))
            {
                return false;
            }
            let point = (point.x, point.y);
            let Some(grant) = self
                .grant
                .as_mut()
                .filter(|grant| !grant.remaining_at(at).is_zero())
            else {
                return false;
            };
            if grant.renewal_points.len() >= MAX_RENEWAL_POINTS
                || grant.renewal_points.contains(&point)
            {
                return false;
            }
            if expected
                .set_lease_remaining(COMPUTER_USE_GRANT_TTL.saturating_sub(at.elapsed()))
                .is_err()
            {
                return false;
            }
            grant.last_effect_at = at;
            grant.renewal_points.insert(point);
            true
        }
    }

    struct ClaimEpoch {
        global: u64,
        observation: OnceLock<u64>,
    }

    pub(crate) struct RunLease {
        conversation: String,
        data: Mutex<LeaseData>,
        retired: AtomicBool,
        writes_revoked: AtomicBool,
        claim_epoch: OnceLock<ClaimEpoch>,
    }

    impl RunLease {
        fn new(conversation: String) -> Self {
            Self {
                conversation,
                data: Mutex::new(LeaseData::default()),
                retired: AtomicBool::new(false),
                writes_revoked: AtomicBool::new(false),
                claim_epoch: OnceLock::new(),
            }
        }

        fn lock(&self) -> Result<MutexGuard<'_, LeaseData>, &'static str> {
            self.data.lock().map_err(|_| STATE)
        }

        fn write_fence_current(&self, coordinator: &ComputerUseCoordinator) -> bool {
            !self.retired.load(Ordering::Acquire)
                && !self.writes_revoked.load(Ordering::Acquire)
                && self.claim_epoch.get().is_some_and(|epoch| {
                    epoch.global == coordinator.revocation_epoch.load(Ordering::Acquire)
                        && epoch.observation.get().is_none_or(|observed| {
                            *observed == coordinator.observation_epoch.load(Ordering::Acquire)
                        })
                })
        }

        fn revoke_writes(&self) {
            self.writes_revoked.store(true, Ordering::Release);
        }

        fn stop(&self, reason: &'static str) {
            self.revoke_writes();
            if let Ok(mut data) = self.lock() {
                if reason == UNKNOWN {
                    data.reconcile(Instant::now());
                }
                data.stop(reason);
            }
        }
    }

    pub(crate) struct NativeRun {
        app: AppHandle,
        identity: AuthenticatedInterconnectScope,
        generation: u64,
        worker: ManagedSidecarRuntimeWitness,
        cancelled: Arc<AtomicBool>,
        id: String,
        conversation: String,
        session_id: String,
        request_id: String,
        coordinator: ComputerUseCoordinator,
        lease: Arc<RunLease>,
        source_epoch: u64,
        read_only_resume: Option<ReadOnlyInputWait>,
    }

    enum RunEnd {
        Interrupted,
        Completed,
        WaitingForInput(BeichenConversationInteraction),
    }

    pub(crate) struct RunRetirement(Arc<NativeRun>, RunEnd);
    impl RunRetirement {
        pub(crate) fn complete(&mut self) {
            self.1 = RunEnd::Completed;
        }

        pub(crate) fn park_for_input(&mut self, interaction: BeichenConversationInteraction) {
            if interaction.kind == BeichenConversationInteractionKind::Input {
                self.1 = RunEnd::WaitingForInput(interaction);
            }
        }
    }
    impl Drop for RunRetirement {
        fn drop(&mut self) {
            let live = !matches!(self.1, RunEnd::Interrupted) && self.0.check_current().is_ok();
            // An input answer can lead to a real window prompt. Finishing the
            // acknowledgment must not cancel it or restart its original clock.
            let normal = live && matches!(self.1, RunEnd::Completed);
            self.0.lease.revoke_writes();
            let Ok(mut data) = self.0.lease.lock() else {
                self.0.lease.retired.store(true, Ordering::Release);
                self.0.coordinator.release(&self.0.lease, None);
                return;
            };
            self.0.lease.retired.store(true, Ordering::Release);
            data.reconcile(Instant::now());
            if normal
                && data.stopped.is_none()
                && data.grant.is_none()
                && data.approval_requested_at.is_some()
                && data.guard.is_none()
            {
                // A native dialog may outlive the assistant's acknowledgment.
                // It can only settle the original request; this Run stays retired.
                data.approval_may_outlive_turn = true;
                return;
            }
            let retained = if normal && data.stopped.is_none() {
                data.target
                    .clone()
                    .zip(data.grant.clone())
                    .and_then(|(target, grant)| {
                        (!matches!(grant.authority, Authority::Observed(_))).then_some(
                            CachedApproval {
                                conversation: self.0.conversation.clone(),
                                target,
                                grant,
                            },
                        )
                    })
            } else {
                None
            };
            let parked_input = if live && data.stopped.is_none()
                && let RunEnd::WaitingForInput(input) = &self.1
                && let Some(expires_at_unix_ms) = input.expires_at_unix_ms
            {
                let approval = data.target.as_ref().zip(data.grant.as_ref())
                    .filter(|(target, _)| matches!(target.as_ref(), LeaseTarget::ReadOnly(bound) if bound.kind() == "window"))
                    .map(|(target, grant)| CachedApproval {
                        conversation: self.0.conversation.clone(), target: Arc::clone(target), grant: grant.clone(),
                    }).or_else(|| self.0.read_only_resume.as_ref().and_then(|wait| wait.approval.clone()));
                Some(ReadOnlyInputWait {
                    conversation: self.0.conversation.clone(), run_id: input.run_id.clone(),
                    interaction_id: input.interaction_id.clone(), expires_at_unix_ms,
                    revocation_epoch: self.0.source_epoch, approval,
                })
            } else {
                None
            };
            // Stop foreground occupancy even when the separate approval survives.
            data.stop(RETIRED);
            drop(data);
            if let Some(wait) = parked_input {
                self.0.coordinator.park_read_only_input(&self.0.lease, wait);
            }
            self.0.coordinator.release(&self.0.lease, retained);
        }
    }

    impl NativeRun {
        pub(crate) fn bind(
            app: AppHandle,
            identity: AuthenticatedInterconnectScope,
            session: &str,
            generation: u64,
            request_id: &str,
            worker: ManagedSidecarRuntimeWitness,
            cancelled: Arc<AtomicBool>,
            origin: NativeRunOrigin,
        ) -> Option<(Arc<Self>, RunRetirement)> {
            if !worker.is_current() || cancelled.load(Ordering::Acquire) {
                return None;
            }
            let coordinator = app
                .state::<DesktopVisionControlState>()
                .computer_use
                .clone();
            let conversation = format!(
                "{:x}",
                Sha256::digest(
                    json!([
                        &identity.native.owner_person_id,
                        &identity.native.personal_workspace_id,
                        &identity.native.native_principal_id,
                        &identity.epoch,
                        generation,
                        session,
                    ])
                    .to_string()
                    .as_bytes()
                )
            );
            let source_epoch = coordinator.revocation_epoch.load(Ordering::Acquire);
            let read_only_resume = match origin {
                NativeRunOrigin::Direct => None,
                NativeRunOrigin::InputAnswer(answer) => Some(coordinator.take_read_only_input(&conversation, &answer)?),
            };
            let id = format!(
                "{:x}",
                Sha256::digest(json!([&conversation, request_id]).to_string().as_bytes())
            );
            let lease = Arc::new(RunLease::new(conversation.clone()));
            let run = Arc::new(Self {
                app,
                identity,
                generation,
                worker,
                cancelled,
                id,
                conversation,
                session_id: session.to_owned(),
                request_id: request_id.to_owned(),
                coordinator,
                lease,
                source_epoch,
                read_only_resume,
            });
            if let Some(wait) = &run.read_only_resume {
                run.check_current().ok()?;
                // An answer neither acquires nor revives its previous permission.
                if let Some(approval) = &wait.approval {
                    approval.target.check().ok()?;
                    run.check_authority(&approval.grant.authority).ok()?;
                }
            }
            Some((Arc::clone(&run), RunRetirement(run, RunEnd::Interrupted)))
        }

        pub(super) fn run_id(&self) -> &str {
            &self.id
        }

        pub(super) fn is_read_only_resume(&self) -> bool {
            self.read_only_resume.is_some()
        }

        pub(super) fn check_call_scope(&self, method: &str, arguments: &Value) -> Result<(), &'static str> {
            (!self.is_read_only_resume() || is_window_read_only_call(method, arguments))
                .then_some(()).ok_or(DENIED)
        }

        pub(super) fn matches_caller(&self, actor: &str, workspace: &str) -> bool {
            actor == self.identity.native.owner_person_id
                && workspace == self.identity.native.personal_workspace_id
        }

        pub(super) fn principal(&self) -> Result<YichenToolCallerPrincipal, &'static str> {
            YichenToolCallerPrincipal::module(
                "module.beichen.local",
                format!("computer-use-{}", self.id),
            )
            .map_err(|_| DENIED)
        }

        pub(super) fn check_current(&self) -> Result<(), &'static str> {
            if self.lease.retired.load(Ordering::Acquire) {
                return Err(RETIRED);
            }
            self.check_live_scope()
        }

        fn check_live_scope(&self) -> Result<(), &'static str> {
            if self.cancelled.load(Ordering::Acquire) || !self.worker.is_current() {
                return Err(RETIRED);
            }
            if let Some(wait) = &self.read_only_resume
                && wait.revocation_epoch != self.coordinator.revocation_epoch.load(Ordering::Acquire)
            {
                return Err(REVOKED);
            }
            self.app
                .state::<DesktopIdentityState>()
                .check_interconnect_scope(&self.identity)?;
            let beichen = self.app.state::<DesktopBeichenState>();
            if !beichen.computer_use_runtime_is_current(
                &self.identity.native.owner_person_id,
                self.generation,
            )? || !self
                .app
                .state::<DesktopModeState>()
                .personal_beichen_available()?
            {
                return Err(RETIRED);
            }
            Ok(())
        }

        fn check_claim_fence(&self) -> Result<(), &'static str> {
            if self.cancelled.load(Ordering::Acquire)
                || !self.worker.is_current()
                || self.lease.retired.load(Ordering::Acquire)
            {
                return Err(RETIRED);
            }
            self.lease
                .write_fence_current(&self.coordinator)
                .then_some(())
                .ok_or(REVOKED)
        }

        // Called immediately around every native batch. Keep this limited to
        // atomic and try-lock reads; the authoritative DB checks bracket dispatch.
        fn may_dispatch(
            &self,
            grant: &Grant,
            context: &YichenToolExecutionContext,
            lifetime: FrameLifetime,
        ) -> bool {
            if self.check_claim_fence().is_err()
                || grant.remaining_at(Instant::now()).is_zero()
                || !crate::ipc::unix_time_ms()
                    .is_ok_and(|now| now < context.deadline_unix_ms && lifetime.valid_at(now))
            {
                return false;
            }
            let exact_identity = self
                .app
                .state::<DesktopIdentityState>()
                .try_authenticated_interconnect_scope()
                .is_ok_and(|scope| {
                    scope.is_some_and(|current| {
                        current.epoch == self.identity.epoch
                            && current.native == self.identity.native
                            && current.profile == self.identity.profile
                            && current.identity_public_key == self.identity.identity_public_key
                            && current.device_public_key == self.identity.device_public_key
                    })
                });
            exact_identity
                && self
                    .app
                    .state::<DesktopBeichenState>()
                    .computer_use_runtime_is_current(
                        &self.identity.native.owner_person_id,
                        self.generation,
                    )
                    == Ok(true)
                && self
                    .app
                    .state::<DesktopModeState>()
                    .try_personal_beichen_available()
                    == Ok(true)
                && !self.cancelled.load(Ordering::Acquire)
                && self.lease.write_fence_current(&self.coordinator)
        }

        pub(super) fn input_active(&self) -> bool {
            !self.is_read_only_resume() && self.lease.lock().is_ok_and(|mut data| {
                data.reconcile(Instant::now());
                data.guard.is_some() && self.check_claim_fence().is_ok()
            })
        }

        pub(super) fn call(
            self: &Arc<Self>,
            method: &'static str,
            context: &YichenToolExecutionContext,
            arguments: &Value,
        ) -> Result<Value, &'static str> {
            self.check_current()?;
            if !self.matches_caller(&context.actor_id, &context.workspace_id)
                || context.caller_principal != self.principal()?
            {
                return Err(DENIED);
            }
            self.check_call_scope(method, arguments)?;
            if method == "status" {
                let query: StatusArguments = parse(arguments)?;
                return self.status(query.call_id.as_deref());
            }
            if method == "stop" {
                empty(arguments)?;
                if !self.is_read_only_resume() {
                    self.coordinator.stop_conversation(&self.conversation);
                }
                self.lease.stop("computer_use.stopped_by_agent");
                return self.status(None);
            }
            check_deadline(context)?;
            let view = self.app.state::<DesktopVisionControlState>();
            let _serial = view.try_operation()?;
            match method {
                "request_access" if arguments.get("target").is_some() => {
                    let CaptureArguments { target } = parse(arguments)?;
                    self.request_read_only_access(target, context, true)?;
                    self.status(None)
                }
                "request_access" => self.request_input_access(&view, parse(arguments)?),
                "enter" => {
                    empty(arguments)?;
                    self.enter()
                }
                "capture" => {
                    if empty(arguments).is_ok() {
                        self.capture(context)
                    } else {
                        let CaptureArguments { target } = parse(arguments)?;
                        self.capture_read_only(target, context)
                    }
                }
                "pointer_move" | "pointer_click" | "scroll" | "text_input" | "hotkey" => {
                    self.input(&view, method, context, arguments)
                }
                _ => Err(INVALID),
            }
        }

        fn status(&self, call_id: Option<&str>) -> Result<Value, &'static str> {
            if call_id.is_some_and(|id| {
                id.is_empty() || id.len() > 192 || id.chars().any(char::is_control)
            }) {
                return Err(INVALID);
            }
            let (phase, stop, grant, scope, now) = {
                let mut data = self.lease.lock()?;
                let now = Instant::now();
                data.reconcile(now);
                let phase = match (data.stopped, &data.guard, &data.grant, &data.target) {
                    (Some(_), _, _, _) => "stopped",
                    (_, Some(_), _, _) => "active",
                    (_, _, Some(_), _) => "authorized",
                    (_, _, _, Some(_)) => "approval_pending",
                    _ => "idle",
                };
                (
                    phase,
                    data.stopped,
                    data.grant.clone(),
                    data.target.as_deref().map(LeaseTarget::scope),
                    now,
                )
            };
            let continued_approval = self.read_only_resume.as_ref().and_then(|wait| wait.approval.as_ref());
            let (phase, remaining) = match phase {
                "idle" if self.is_read_only_resume() => match continued_approval
                    .map(|approval| approval.grant.remaining_at(now)).filter(|duration| !duration.is_zero())
                {
                    Some(remaining) => ("read_only_cached", Some(remaining)),
                    None => ("idle", None),
                },
                "idle" if self.coordinator.pending_for(&self.conversation) => ("approval_pending", None),
                "idle" => match self.coordinator.cached_read_only_remaining(&self.conversation, None) {
                    Some(remaining) => ("read_only_cached", Some(remaining)),
                    None => ("idle", None),
                },
                _ => (phase, grant.as_ref().map(|g| g.remaining_at(now))),
            };
            Ok(
                json!({"session_state": phase, "stop_reason": stop,
                "native_input_qualified": NATIVE_DRIVER_QUALIFIED && !self.is_read_only_resume(),
                "access_scope": scope,
                "authorization_source": grant.as_ref().map(|g| g.authority.source()),
                "remaining_ms": remaining.map(|duration| duration.as_millis() as u64),
                "receipt": if self.is_read_only_resume() { None } else { self.coordinator.read_receipt(&self.conversation, call_id)? }}),
            )
        }

        fn request_input_access(
            self: &Arc<Self>,
            view: &DesktopVisionControlState,
            arguments: AccessArguments,
        ) -> Result<Value, &'static str> {
            if !valid_application(&arguments.application) {
                return Err(INVALID);
            }
            let replacing_read_only = {
                let mut data = self.lease.lock()?;
                data.check_open()?;
                match data.target.as_deref() {
                    Some(LeaseTarget::Input(target)) => {
                        if target.matches_application_name(&arguments.application) {
                            drop(data);
                            return self.status(None);
                        }
                        return Err(TARGET_MISMATCH);
                    }
                    Some(LeaseTarget::ReadOnly(_)) if data.grant.is_some() => true,
                    Some(LeaseTarget::ReadOnly(_)) => return Err(APPROVAL_PENDING),
                    None => false,
                }
            };
            let target = VisibleWindowTarget::bind_foreground().map_err(entry_code)?;
            if !target.matches_application_name(&arguments.application) {
                return Err("computer_use.foreground_application_mismatch");
            }
            self.check_current()?;
            let observed =
                view.claim_computer_use(&self.identity, &target, &self.lease, replacing_read_only)?;
            if replacing_read_only {
                // An explicit application request is a new input admission, not
                // a reinterpretation of the read-only approval or its pixels.
                let mut data = self.lease.lock()?;
                data.check_open()?;
                self.check_claim_fence()?;
                data.target = None;
                data.grant = None;
                data.approval_requested_at = None;
            }
            let approval_label = target.approval_label().to_owned();
            let target = Arc::new(LeaseTarget::Input(target));
            let beichen = self.app.state::<DesktopBeichenState>();
            let cached = if replacing_read_only {
                None
            } else {
                self.coordinator.take_confirmed(&self.lease, &target)?
            };
            let (grant, human_revision, observation_id) = if let Some(observed) = observed {
                if beichen.computer_use_native_core_authority(&self.identity)?
                    != observed.governance_revision
                {
                    return Err("computer_use.authorization_changed");
                }
                let id = observed.observation_id.clone();
                let started = observed.granted_at;
                (
                    Some(Grant::new(Authority::Observed(observed), started)),
                    None,
                    Some(id),
                )
            } else if let Some(grant) =
                cached.filter(|cached| self.check_authority(&cached.authority).is_ok())
            {
                (Some(grant), None, None)
            } else if let Some(revision) =
                beichen.computer_use_beichen_core_authority(&self.identity)?
            {
                (
                    Some(Grant::new(Authority::BeichenCore(revision), Instant::now())),
                    None,
                    None,
                )
            } else {
                (
                    None,
                    Some(beichen.computer_use_native_core_authority(&self.identity)?),
                    None,
                )
            };
            self.install_access(target, grant, human_revision.map(|revision| (revision, format!(
                "允许北辰中枢（AI）在本次对话中查看并操作以下目标吗？仅在原窗口位于前台时可用： {approval_label}\n\n许可最长十分钟，可由已核实的操作效果续期。未通过平台资格时仍不能输入。点击允许后请手动回到原窗口，按 Esc 可停止运行中的操作；观测权限不会变化。"
            ))), observation_id)?;
            self.status(None)
        }

        fn request_read_only_access(
            self: &Arc<Self>,
            selection: DesktopCaptureTargetSelection,
            context: &YichenToolExecutionContext,
            allow_manual_dialog: bool,
        ) -> Result<(), &'static str> {
            selection.validate()?;
            {
                let mut data = self.lease.lock()?;
                data.check_open()?;
                match data.target.as_deref() {
                    Some(LeaseTarget::ReadOnly(bound)) if bound.matches_selection(&selection) => {
                        return Ok(());
                    }
                    Some(_) if self.is_read_only_resume() => return Err(TARGET_MISMATCH),
                    Some(LeaseTarget::ReadOnly(_))
                        if allow_manual_dialog && data.grant.is_none() =>
                    {
                        return Err(APPROVAL_PENDING);
                    }
                    Some(LeaseTarget::ReadOnly(_)) if allow_manual_dialog => {}
                    Some(LeaseTarget::ReadOnly(_)) => return Err(READ_TARGET_RESELECT),
                    Some(_) => return Err(TARGET_MISMATCH),
                    None => {}
                }
            }
            let beichen = self.app.state::<DesktopBeichenState>();
            if let Some(approval) = self.read_only_resume.as_ref().and_then(|wait| wait.approval.as_ref()) {
                if !matches!(approval.target.as_ref(), LeaseTarget::ReadOnly(bound) if bound.matches_selection(&selection)) {
                    return Err(TARGET_MISMATCH);
                }
                if approval.grant.remaining_at(Instant::now()).is_zero() {
                    return Err(EXPIRED);
                }
                self.verify_authority(&approval.grant)?;
                self.coordinator.claim_for_scope(&self.lease, Instant::now(), false)?;
                return self.install_access(Arc::clone(&approval.target), Some(approval.grant.clone()), None, None);
            }
            // The resumed task may ask for a fresh window permission, but its
            // answer is not a permit and it cannot borrow another task's cache.
            let automatic = if self.is_read_only_resume() {
                if !allow_manual_dialog { return Err(NOT_APPROVED); }
                None
            } else {
                beichen.computer_use_beichen_capture_authority(&self.identity)?
            };
            // We only resolve private OS targets for an authenticated approval route.
            let human_revision = if automatic.is_none() {
                Some(beichen.computer_use_native_core_authority(&self.identity)?)
            } else {
                None
            };
            if !allow_manual_dialog
                && automatic.is_none()
                && self
                    .coordinator
                    .cached_read_only_remaining(&self.conversation, Some(&selection))
                    .is_none()
            {
                return Err(NOT_APPROVED);
            }
            let check = || {
                self.check_current()?;
                check_deadline(context)
            };
            let bound = resolve_computer_use_capture_target(
                &beichen,
                &self.identity.native.owner_person_id,
                &selection,
                check,
            )?;
            self.coordinator
                .claim_for_scope(&self.lease, Instant::now(), false)?;
            let label = bound.approval_label();
            let target = Arc::new(LeaseTarget::ReadOnly(bound));
            let cached = if self.is_read_only_resume() {
                None
            } else {
                self.coordinator.take_confirmed(&self.lease, &target)?
                    .filter(|grant| self.check_authority(&grant.authority).is_ok())
            };
            let grant = cached.or_else(|| {
                automatic.map(|revision| {
                    Grant::new(Authority::BeichenReadOnlyCore(revision), Instant::now())
                })
            });
            let approval = match (grant.as_ref(), human_revision, allow_manual_dialog) {
                (Some(grant), _, _) => {
                    self.verify_authority(grant)?;
                    None
                }
                (None, Some(revision), true) => Some((
                    revision,
                    format!(
                        "允许北辰中枢（AI）在本次对话中对 {label} 截图吗？仅允许查看。\n\n请在 {} 秒内确认，超时后点击允许无效。若本轮已结束，确认后请在原对话继续。\n\n只限当前绑定目标，许可最长十分钟，截图不续期。图片只供本次对话查看，不授予键盘或鼠标权限，也不改变后台观测。",
                        MANUAL_TTL.as_secs()
                    ),
                )),
                _ => return Err(NOT_APPROVED),
            };
            check()?;
            self.install_access(target, grant, approval, None)
        }

        fn install_access(
            self: &Arc<Self>,
            target: Arc<LeaseTarget>,
            grant: Option<Grant>,
            approval: Option<(u64, String)>,
            observation_id: Option<String>,
        ) -> Result<(), &'static str> {
            self.check_current()?;
            target.check()?;
            {
                let mut data = self.lease.lock()?;
                data.check_open()?;
                self.check_claim_fence()?;
                data.grant = grant;
                data.target = Some(Arc::clone(&target));
                data.observation_id = observation_id;
                data.approval_requested_at = approval.as_ref().map(|_| Instant::now());
            }
            if let Some((revision, message)) = approval {
                let Ok(main) = crate::lifecycle::main_window(&self.app) else {
                    self.lease.stop("computer_use.approval_window_unavailable");
                    return Err("computer_use.approval_window_unavailable");
                };
                let run = Arc::clone(self);
                self.app
                    .dialog()
                    .message(message)
                    .title("Computer Use 本机授权")
                    .parent(&main)
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "允许".to_owned(),
                        "取消".to_owned(),
                    ))
                    .show(move |approved| {
                        if !approved {
                            run.stop_manual("computer_use.manual_approval_declined");
                            return;
                        }
                        tauri::async_runtime::spawn_blocking(move || {
                            if let Err(reason) = run.complete_manual(&target, revision) {
                                run.stop_manual("computer_use.manual_approval_stale");
                                if matches!(target.as_ref(), LeaseTarget::ReadOnly(_))
                                    && run.check_live_scope().is_ok()
                                {
                                    let _ = run.app.emit_to("main", "computer-use:read-only-not-granted", json!({
                                        "workspace_id": run.identity.native.personal_workspace_id,
                                        "session_id": run.session_id,
                                        "request_id": run.request_id,
                                        "expired": reason == APPROVAL_EXPIRED,
                                    }));
                                }
                            }
                        });
                    });
            }
            Ok(())
        }

        fn complete_manual(
            &self,
            target: &Arc<LeaseTarget>,
            revision: u64,
        ) -> Result<(), &'static str> {
            self.check_live_scope()?;
            let authority = Authority::NativeManual(revision);
            self.check_authority(&authority)?;
            target.check()?;
            let mut data = self.lease.lock()?;
            data.check_open()?;
            let retired = self.lease.retired.load(Ordering::Acquire);
            if retired && !data.approval_may_outlive_turn {
                return Err(RETIRED);
            }
            if data.approval_requested_at.is_none()
                || data.grant.is_some()
                || !data
                    .target
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, target))
            {
                return Err("computer_use.manual_approval_stale");
            }
            let grant = Grant::new(authority, Instant::now());
            if retired {
                let cached = CachedApproval {
                    conversation: self.conversation.clone(),
                    target: Arc::clone(target),
                    grant,
                };
                data.stop(RETIRED);
                drop(data);
                self.coordinator.release(&self.lease, Some(cached));
            } else {
                data.grant = Some(grant);
            }
            Ok(())
        }

        fn stop_manual(&self, reason: &'static str) {
            self.lease.stop(reason);
            if self.lease.retired.load(Ordering::Acquire) {
                self.coordinator.release(&self.lease, None);
            }
        }

        fn check_authority(&self, authority: &Authority) -> Result<(), &'static str> {
            let beichen = self.app.state::<DesktopBeichenState>();
            let authorized = match authority {
                Authority::BeichenCore(revision) => {
                    beichen.computer_use_beichen_core_authority(&self.identity)? == Some(*revision)
                }
                Authority::BeichenReadOnlyCore(revision) => {
                    beichen.computer_use_beichen_capture_authority(&self.identity)?
                        == Some(*revision)
                }
                Authority::NativeManual(revision) => {
                    beichen.computer_use_native_core_authority(&self.identity)? == *revision
                }
                Authority::Observed(approval) => {
                    beichen.computer_use_native_core_authority(&self.identity)?
                        == approval.governance_revision
                }
            };
            if !authorized {
                return Err("computer_use.authorization_changed");
            }
            Ok(())
        }

        fn verify_authority(&self, grant: &Grant) -> Result<(), &'static str> {
            self.check_authority(&grant.authority).map_err(|code| {
                self.lease.stop("computer_use.authorization_changed");
                code
            })
        }

        fn enter(self: &Arc<Self>) -> Result<Value, &'static str> {
            let (target, grant) = {
                let mut data = self.lease.lock()?;
                data.check_open()?;
                if data.guard.is_some() {
                    drop(data);
                    return self.status(None);
                }
                (
                    Arc::clone(data.target.as_deref().ok_or(NOT_APPROVED)?.input()?),
                    data.grant.clone().ok_or(NOT_APPROVED)?,
                )
            };
            self.verify_authority(&grant)?;
            self.check_current()?;
            self.check_claim_fence()?;
            let guard = Arc::new(VisibleControlGuard::enter(target).map_err(entry_code)?);
            guard
                .set_lease_remaining(grant.remaining_at(Instant::now()))
                .map_err(|reason| blocked_call(stop_code(reason)))?;
            self.check_current()?;
            {
                let mut data = self.lease.lock()?;
                data.check_open()?;
                guard
                    .check()
                    .map_err(|reason| blocked_call(stop_code(reason)))?;
                self.check_claim_fence()?;
                data.guard = Some(guard);
            }
            let run = Arc::downgrade(self);
            if std::thread::Builder::new()
                .name("yichen-cu-run-cancellation".into())
                .spawn(move || {
                    while let Some(run) = run.upgrade() {
                        if run.cancelled.load(Ordering::Acquire) || !run.worker.is_current() {
                            run.lease.stop(RETIRED);
                            break;
                        }
                        if !run.input_active() {
                            break;
                        }
                        drop(run);
                        std::thread::sleep(Duration::from_millis(50));
                    }
                })
                .is_err()
            {
                self.lease
                    .stop("computer_use.cancellation_monitor_unavailable");
                return Err("computer_use.cancellation_monitor_unavailable");
            }
            self.status(None)
        }

        fn active(
            &self,
        ) -> Result<(Arc<VisibleWindowTarget>, Grant, Arc<VisibleControlGuard>), &'static str>
        {
            let mut data = self.lease.lock()?;
            data.check_open()?;
            let active = (
                Arc::clone(data.target.as_deref().ok_or(NOT_APPROVED)?.input()?),
                data.grant.clone().ok_or(NOT_APPROVED)?,
                data.guard.clone().ok_or(NOT_ACTIVE)?,
            );
            self.check_claim_fence()?;
            Ok(active)
        }

        fn capture(&self, context: &YichenToolExecutionContext) -> Result<Value, &'static str> {
            let (target, grant, guard) = self.active()?;
            self.verify_authority(&grant)?;
            {
                let mut data = self.lease.lock()?;
                data.check_guard(&guard)?;
                self.check_claim_fence()?;
                data.frame = None;
            }
            let ticket = guard.begin_frame_capture().map_err(input_code)?;
            let frame_ref = format!("frame:{}", crate::ipc::random_hex(16)?);
            let check = || {
                self.check_current()?;
                self.check_claim_fence()?;
                check_deadline(context)?;
                guard
                    .check()
                    .map_err(|reason| blocked_call(stop_code(reason)))
            };
            let (snapshot, mut receipt, png) = capture_selected_vision_frame(
                &self.app,
                &VisionCaptureBinding {
                    person_id: &self.identity.native.owner_person_id,
                    workspace_id: &self.identity.native.personal_workspace_id,
                    generation: self.generation,
                    target_kind: "window",
                    target_id: target.target_id(),
                    resolution: "1080p",
                    session_id: &self.id[..32],
                    source: VisionCaptureSource::ComputerUseFrame(&frame_ref),
                },
                check,
            )?;
            let frame = guard
                .bind_delivered_frame(ticket, snapshot.visible_frame(&target)?)
                .map_err(input_code)?;
            let lifetime = FrameLifetime::from_receipt(&receipt)?;
            self.verify_authority(&grant)?;
            check()?;
            let mut data = self.lease.lock()?;
            data.check_guard(&guard)?;
            // Only the first successfully bound capture for the same entry can
            // observe the last input; the pixels prove no application effect.
            let readback = self.coordinator.attach_readback(
                &self.lease,
                &context.call_id,
                &frame_ref,
                || {
                    guard
                        .check()
                        .map_err(|reason| blocked_call(stop_code(reason)))?;
                    self.check_claim_fence()?;
                    let now = crate::ipc::unix_time_ms()?;
                    check_deadline_at(context, now)?;
                    lifetime.valid_at(now).then_some(()).ok_or(STALE_FRAME)
                },
            )?;
            data.frame = Some(CaptureFrame {
                reference: frame_ref,
                lifetime,
                native: frame,
            });
            if let Some(readback) = readback {
                receipt["readback"] = readback;
            }
            drop(data);
            self.publish_preview(&receipt, png);
            Ok(receipt)
        }

        fn capture_read_only(
            self: &Arc<Self>,
            selection: DesktopCaptureTargetSelection,
            context: &YichenToolExecutionContext,
        ) -> Result<Value, &'static str> {
            self.request_read_only_access(selection.clone(), context, false)?;
            let (target, grant) = {
                let mut data = self.lease.lock()?;
                data.check_open()?;
                (
                    data.target.clone().ok_or(NOT_APPROVED)?,
                    data.grant.clone().ok_or(NOT_APPROVED)?,
                )
            };
            let LeaseTarget::ReadOnly(bound) = target.as_ref() else {
                return Err(TARGET_MISMATCH);
            };
            if !bound.matches_selection(&selection) {
                return Err(TARGET_MISMATCH);
            }
            let check = || {
                self.check_current()?;
                self.check_claim_fence()?;
                check_deadline(context)?;
                if grant.remaining_at(Instant::now()).is_zero() {
                    return Err(EXPIRED);
                }
                if let Err(error) = bound.check() {
                    self.lease.stop(error);
                    return Err(error);
                }
                Ok(())
            };
            self.verify_authority(&grant)?;
            let (_, receipt, png) = capture_selected_vision_frame(
                &self.app,
                &VisionCaptureBinding {
                    person_id: &self.identity.native.owner_person_id,
                    workspace_id: &self.identity.native.personal_workspace_id,
                    generation: self.generation,
                    target_kind: bound.kind(),
                    target_id: bound.target_id(),
                    resolution: "1080p",
                    session_id: &self.id[..32],
                    source: VisionCaptureSource::ComputerUseReadOnly {
                        selection: &selection,
                        target: bound,
                    },
                },
                check,
            )?;
            self.verify_authority(&grant)?;
            check()?;
            self.publish_preview(&receipt, png);
            Ok(receipt)
        }

        fn publish_preview(&self, receipt: &Value, png: Vec<u8>) {
            let artifact = &receipt["artifact"];
            let Some(captured_at) = artifact["captured_at_unix_ms"].as_u64() else { return; };
            // Bind the preview to the same bytes the existing model receipt identifies.
            let digest = format!("{:x}", Sha256::digest(&png));
            if artifact["content_digest"].as_str() != Some(digest.as_str()) {
                return;
            }
            computer_use_preview::record(&self.app, &self.identity, &self.worker,
                ComputerUsePreviewScope::Beichen {
                    workspace_id: self.identity.native.personal_workspace_id.clone(), session_id: self.session_id.clone(),
                }, ComputerUsePreviewRow::Beichen { request_id: self.request_id.clone() }, captured_at, png);
        }

        fn input(
            &self,
            view: &DesktopVisionControlState,
            method: &'static str,
            context: &YichenToolExecutionContext,
            arguments: &Value,
        ) -> Result<Value, &'static str> {
            let (_, grant, guard) = self.active()?;
            let frame_ref = arguments
                .get("frame_ref")
                .and_then(Value::as_str)
                .filter(|frame| valid_vision_frame_ref(frame))
                .ok_or(INVALID)?;
            let parsed = ParsedInput::from_arguments(method, arguments)?;
            let keys = parsed.key_refs();
            let input = parsed.native(&keys);
            self.verify_authority(&grant)?;
            self.check_current()?;
            let mut frame = {
                let mut data = self.lease.lock()?;
                data.check_guard(&guard)?;
                self.check_claim_fence()?;
                let now = crate::ipc::unix_time_ms()?;
                check_deadline_at(context, now)?;
                let frame = CaptureFrame::consume(&mut data.frame, frame_ref, now, || {
                    self.coordinator.reserve_receipt(
                        &self.lease,
                        &context.call_id,
                        method,
                        frame_ref,
                    )
                });
                if matches!(frame, Err(RECEIPTS_FULL)) {
                    self.lease.revoke_writes();
                    data.stop(RECEIPTS_FULL);
                }
                frame?
            };
            let attempt = InputAttempt {
                coordinator: &self.coordinator,
                run: &self.lease,
                call_id: &context.call_id,
                settled: false,
            };
            let lifetime = frame.lifetime;
            let fence = || self.may_dispatch(&grant, context, lifetime);
            let mut result = guard.dispatch_input_fenced(&mut frame.native, input, &fence);
            let at = Instant::now();
            if matches!(
                result,
                Ok(VisibleDispatchReceipt::Inserted
                    | VisibleDispatchReceipt::VerifiedPointerMove(_))
            ) && (self.verify_authority(&grant).is_err() || !fence())
            {
                result = Ok(VisibleDispatchReceipt::ResultUnknown);
            }
            let (disposition, renewal) = match result {
                Ok(VisibleDispatchReceipt::NotInserted) => (InputDisposition::NotInserted, false),
                Ok(VisibleDispatchReceipt::Inserted) => (InputDisposition::Inserted, false),
                Ok(VisibleDispatchReceipt::VerifiedPointerMove(point)) => {
                    let renew = || {
                        self.lease.lock().is_ok_and(|mut data| {
                            self.check_claim_fence().is_ok() && data.renew(&guard, at, point)
                        })
                    };
                    let renewed = fence()
                        && match &grant.authority {
                            Authority::Observed(observed) => {
                                view.renew_observed_computer_use(observed, at, renew)
                            }
                            _ => renew(),
                        };
                    (InputDisposition::VerifiedPointerMove, renewed)
                }
                Ok(VisibleDispatchReceipt::ResultUnknown) => (InputDisposition::Unknown, false),
                Err(error) => {
                    if let VisibleInputError::GuardStopped(reason) = error {
                        self.lease.stop(stop_code(reason));
                    }
                    attempt.settle(InputDisposition::NotInserted, false)?;
                    return Err(input_code(error));
                }
            };
            let receipt = attempt.settle(disposition, renewal)?;
            if disposition == InputDisposition::Unknown {
                return Err(UNKNOWN);
            }
            Ok(receipt)
        }
    }

    fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, &'static str> {
        serde_json::from_value(value.clone()).map_err(|_| INVALID)
    }

    fn empty(value: &Value) -> Result<(), &'static str> {
        value
            .as_object()
            .filter(|v| v.is_empty())
            .map(|_| ())
            .ok_or(INVALID)
    }

    fn check_deadline(context: &YichenToolExecutionContext) -> Result<(), &'static str> {
        check_deadline_at(context, crate::ipc::unix_time_ms()?)
    }

    fn check_deadline_at(
        context: &YichenToolExecutionContext,
        now: u64,
    ) -> Result<(), &'static str> {
        (now < context.deadline_unix_ms)
            .then_some(())
            .ok_or(DEADLINE)
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct AccessArguments {
        application: String,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CaptureArguments {
        target: DesktopCaptureTargetSelection,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StatusArguments {
        call_id: Option<String>,
    }

    enum ParsedInput {
        Move(VisiblePointerCoordinates),
        Click(VisiblePointerCoordinates, VisibleMouseButton, u8),
        Scroll(VisiblePointerCoordinates, i32),
        Text(String),
        Hotkey(Vec<String>),
    }

    impl ParsedInput {
        // The gateway has already enforced the disclosed schema. Use checked
        // conversions again when crossing into the native dispatcher.
        fn from_arguments(method: &str, value: &Value) -> Result<Self, &'static str> {
            let n = |key| {
                value
                    .get(key)
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(INVALID)
            };
            let coords = || -> Result<VisiblePointerCoordinates, &'static str> {
                let (x, y, width, height) =
                    (n("x")?, n("y")?, n("frame_width")?, n("frame_height")?);
                Ok(if (width, height) == (1000, 1000) {
                    VisiblePointerCoordinates::PerMille { x, y }
                } else {
                    VisiblePointerCoordinates::DeliveredPixels {
                        x,
                        y,
                        width,
                        height,
                    }
                })
            };
            match method {
                "pointer_move" => Ok(Self::Move(coords()?)),
                "pointer_click" => {
                    let button = match value.get("button").map(Value::as_str) {
                        None | Some(Some("left")) => VisibleMouseButton::Left,
                        Some(Some("right")) => VisibleMouseButton::Right,
                        Some(Some("middle")) => VisibleMouseButton::Middle,
                        _ => return Err(INVALID),
                    };
                    let count = if value.get("clicks").is_some() {
                        u8::try_from(n("clicks")?).map_err(|_| INVALID)?
                    } else {
                        1
                    };
                    Ok(Self::Click(coords()?, button, count))
                }
                "scroll" => Ok(Self::Scroll(
                    coords()?,
                    value
                        .get("delta")
                        .and_then(Value::as_i64)
                        .and_then(|n| i32::try_from(n).ok())
                        .ok_or(INVALID)?,
                )),
                "text_input" => Ok(Self::Text(
                    value
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or(INVALID)?
                        .to_owned(),
                )),
                "hotkey" => Ok(Self::Hotkey(parse(value.get("keys").ok_or(INVALID)?)?)),
                _ => Err(INVALID),
            }
        }

        fn key_refs(&self) -> Vec<&str> {
            match self {
                Self::Hotkey(keys) => keys.iter().map(String::as_str).collect(),
                _ => Vec::new(),
            }
        }

        fn native<'a>(&'a self, keys: &'a [&'a str]) -> VisibleInput<'a> {
            match self {
                Self::Move(at) => VisibleInput::Move(*at),
                Self::Click(at, button, count) => VisibleInput::Click {
                    at: *at,
                    button: *button,
                    count: *count,
                },
                Self::Scroll(at, delta) => VisibleInput::Scroll {
                    at: *at,
                    delta: *delta,
                },
                Self::Text(text) => VisibleInput::Text(text),
                Self::Hotkey(_) => VisibleInput::Hotkey(keys),
            }
        }
    }

    fn entry_code(error: VisibleEntryError) -> &'static str {
        match error {
            VisibleEntryError::NotAnExternalWindow => "computer_use.external_window_required",
            VisibleEntryError::TargetNotForeground => "computer_use.target_not_foreground",
            _ => "computer_use.native_entry_unavailable",
        }
    }

    fn stop_code(reason: VisibleStopReason) -> &'static str {
        match reason {
            VisibleStopReason::TakenOver => "computer_use.user_takeover",
            VisibleStopReason::FocusLost => "computer_use.focus_lost",
            VisibleStopReason::DesktopUnavailable => "computer_use.desktop_unavailable",
            VisibleStopReason::TargetChanged => "computer_use.target_changed",
            VisibleStopReason::Revoked => REVOKED,
            VisibleStopReason::Expired => EXPIRED,
            VisibleStopReason::DispatchUncertain => UNKNOWN,
            _ => "computer_use.listener_unavailable",
        }
    }

    fn blocked_call(reason: &'static str) -> &'static str {
        if reason == UNKNOWN {
            PREVIOUS_UNKNOWN
        } else {
            reason
        }
    }

    fn input_code(error: VisibleInputError) -> &'static str {
        match error {
            VisibleInputError::GuardStopped(reason) => blocked_call(stop_code(reason)),
            VisibleInputError::InvalidFrame | VisibleInputError::GeometryChanged => {
                "computer_use.frame_geometry_changed"
            }
            VisibleInputError::FrameSuperseded
            | VisibleInputError::FrameUsed
            | VisibleInputError::WrongEntry => STALE_FRAME,
            VisibleInputError::CoordinateSpaceMismatch
            | VisibleInputError::PointOutsideFrame
            | VisibleInputError::PointerOutsideClient => "computer_use.invalid_frame_point",
            VisibleInputError::InputNotRoutedToTarget | VisibleInputError::OsRoutingUnavailable => {
                "computer_use.target_route_changed"
            }
            VisibleInputError::ReservedKey | VisibleInputError::InvalidAction => INVALID,
            VisibleInputError::UserInputInProgress => "computer_use.user_input_in_progress",
            _ => "computer_use.input_unavailable",
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn computer_use_input_answer_consumes_only_the_exact_live_wait() {
            use yichen_contracts::BeichenConversationInteractionDecision;

            let coordinator = ComputerUseCoordinator::default();
            let original = lease("local-session-a");
            let now = crate::ipc::unix_time_ms().unwrap();
            let at = Instant::now();
            let wait = || ReadOnlyInputWait {
                conversation: original.conversation.clone(), run_id: "root-run".to_owned(),
                interaction_id: "opening-window".to_owned(), expires_at_unix_ms: now + 60_000,
                revocation_epoch: coordinator.revocation_epoch.load(Ordering::Acquire), approval: None,
            };
            let mut answer = BeichenConversationInteractionResponse {
                run_id: "root-run".to_owned(), interaction_id: "opening-window".to_owned(),
                kind: BeichenConversationInteractionKind::Input, decision: None, decision_feedback: None,
            };
            coordinator.park_read_only_input(&original, wait());

            assert!(coordinator.take_read_only_input_at("other-source", &answer, now, at).is_none());
            let mut wrong_run = answer.clone();
            wrong_run.run_id = "other-run".to_owned();
            assert!(coordinator.take_read_only_input_at("local-session-a", &wrong_run, now, at).is_none());
            let mut wrong_input = answer.clone();
            wrong_input.interaction_id = "other-question".to_owned();
            assert!(coordinator.take_read_only_input_at("local-session-a", &wrong_input, now, at).is_none());
            answer.decision = Some(BeichenConversationInteractionDecision::Cancelled);
            assert!(coordinator.take_read_only_input_at("local-session-a", &answer, now, at).is_none());
            answer.decision = None;
            assert!(coordinator.take_read_only_input_at("local-session-a", &answer, now, at).is_some());
            assert!(coordinator.take_read_only_input_at("local-session-a", &answer, now, at).is_none());

            coordinator.park_read_only_input(&original, wait());
            assert!(coordinator.take_read_only_input_at("local-session-a", &answer, now + 60_000, at).is_none());
            let old_epoch = wait();
            coordinator.park_read_only_input(&original, wait());
            coordinator.invalidate("computer_use.provider_hidden");
            coordinator.park_read_only_input(&original, old_epoch);
            assert!(coordinator.take_read_only_input_at("local-session-a", &answer, now, at).is_none());
            coordinator.park_read_only_input(&original, wait());
            coordinator.stop_conversation("local-session-a");
            assert!(coordinator.take_read_only_input_at("local-session-a", &answer, now, at).is_none());
        }

        #[test]
        fn explicit_display_selection_has_no_automatic_fallback_and_refuses_ambiguity() {
            let display = |id: &str, primary: bool| CaptureCatalogEntry {
                kind: "display".to_owned(),
                target_id: id.to_owned(),
                primary: Some(primary),
            };
            let first = r"display:\\.\DISPLAY1";
            let second = r"display:\\.\DISPLAY2";
            let mut candidates = vec![display(first, false), display(second, true)];
            assert_eq!(selected_display(&candidates, "primary"), Ok(second));
            assert_eq!(selected_display(&candidates, "1"), Ok(first));
            assert_eq!(selected_display(&candidates, "3"), Err(TARGET_UNAVAILABLE));
            candidates.push(display(second, true));
            assert_eq!(
                selected_display(&candidates, "primary"),
                Err("computer_use.capture_target_ambiguous")
            );
            assert_eq!(
                selected_display(&candidates, "2"),
                Err("computer_use.capture_target_ambiguous")
            );
            assert_eq!(
                selected_display(&[display(first, false)], "primary"),
                Err(TARGET_UNAVAILABLE)
            );
        }

        #[test]
        fn observation_revocation_does_not_approve_or_revoke_explicit_read_only() {
            let coordinator = ComputerUseCoordinator::default();
            let read_only = lease("reader");
            let input = lease("writer");
            coordinator
                .claim_for_scope(&read_only, Instant::now(), false)
                .unwrap();
            assert_eq!(coordinator.claim(&read_only), Err(TARGET_MISMATCH));
            assert_eq!(coordinator.claim(&input), Err("computer_use.busy"));
            coordinator.invalidate_observation("computer_use.observation_changed");
            assert!(read_only.write_fence_current(&coordinator));
            assert!(read_only.lock().unwrap().check_open().is_ok());
            coordinator.invalidate("computer_use.identity_changed");
            assert!(!read_only.write_fence_current(&coordinator));
            coordinator.release(&read_only, None);
            coordinator.claim(&input).unwrap();
            assert!(input.write_fence_current(&coordinator));
            coordinator.invalidate_observation("computer_use.observation_changed");
            assert!(!input.write_fence_current(&coordinator));
            assert_eq!(
                input.lock().unwrap().check_open(),
                Err("computer_use.observation_changed")
            );
        }

        #[test]
        fn explicit_transition_reattaches_input_fence_but_does_not_create_a_grant() {
            let coordinator = ComputerUseCoordinator::default();
            let run = lease("reader");
            let other = lease("other");
            coordinator
                .claim_for_scope(&run, Instant::now(), false)
                .unwrap();
            assert_eq!(coordinator.claim_input_after_read(&other), Err(REVOKED));
            coordinator.claim_input_after_read(&run).unwrap();
            assert!(coordinator.claim(&run).is_ok());
            assert_eq!(
                coordinator.claim_for_scope(&run, Instant::now(), false),
                Err(TARGET_MISMATCH)
            );
            assert!(run.lock().unwrap().grant.is_none());
            coordinator.invalidate_observation("computer_use.observation_changed");
            assert!(!run.write_fence_current(&coordinator));
        }

        fn lease(conversation: &str) -> Arc<RunLease> {
            Arc::new(RunLease::new(conversation.to_owned()))
        }

        fn captured_frame(reference: &str) -> CaptureFrame<()> {
            CaptureFrame {
                reference: reference.to_owned(),
                lifetime: FrameLifetime::from_receipt(&json!({
                    "artifact": { "captured_at_unix_ms": 100, "expires_at_unix_ms": 200 }
                }))
                .unwrap(),
                native: (),
            }
        }

        fn attempt<'a>(
            coordinator: &'a ComputerUseCoordinator,
            run: &'a Arc<RunLease>,
            call_id: &'a str,
        ) -> InputAttempt<'a> {
            InputAttempt {
                coordinator,
                run,
                call_id,
                settled: false,
            }
        }

        #[test]
        fn revocation_blocks_the_input_fence_before_lock_based_cleanup() {
            let coordinator = ComputerUseCoordinator::default();
            let owner = lease("conversation-a");
            coordinator.claim(&owner).unwrap();
            let state = coordinator.inner.lock().unwrap();
            let data = owner.lock().unwrap();
            assert!(owner.write_fence_current(&coordinator));
            coordinator.publish_revocation();
            assert!(!owner.write_fence_current(&coordinator));
            drop(data);
            drop(state);
            coordinator.release(&owner, None);
            assert!(coordinator.claim(&owner).is_err());
            let next = lease("conversation-a");
            coordinator.claim(&next).unwrap();
            assert!(next.write_fence_current(&coordinator));
            next.revoke_writes();
            assert!(!next.write_fence_current(&coordinator));
        }

        #[test]
        fn expired_retired_dialog_cannot_block_or_clear_the_successor() {
            let coordinator = ComputerUseCoordinator::default();
            let old = lease("conversation-a");
            let next = lease("conversation-b");
            let now = Instant::now();
            coordinator.claim_at(&old, now).unwrap();
            old.retired.store(true, Ordering::Release);
            old.lock().unwrap().approval_requested_at = Some(now);
            assert_eq!(coordinator.claim_at(&next, now), Err("computer_use.busy"));
            let expired = now + MANUAL_TTL;
            let held = old.lock().unwrap();
            assert_eq!(
                coordinator.claim_at(&next, expired),
                Err("computer_use.busy")
            );
            drop(held);
            coordinator.claim_at(&next, expired).unwrap();
            assert_eq!(
                old.lock().unwrap().check_open(),
                Err("computer_use.manual_approval_expired")
            );
            coordinator.release(&old, None);
            assert!(Arc::ptr_eq(&coordinator.current().unwrap(), &next));
        }

        #[test]
        fn stop_is_terminal_for_one_run_and_does_not_affect_other_conversations() {
            let coordinator = ComputerUseCoordinator::default();
            let owner = lease("conversation-a");
            let other = lease("conversation-b");
            coordinator.claim(&owner).expect("original owner");
            assert_eq!(coordinator.claim(&other), Err("computer_use.busy"));
            coordinator.stop_conversation("conversation-b");
            assert!(owner.lock().unwrap().check_open().is_ok());
            coordinator.stop_conversation("conversation-a");
            coordinator.invalidate("computer_use.observation_changed");
            assert_eq!(
                owner.lock().unwrap().check_open(),
                Err("computer_use.stopped_by_agent")
            );
            assert!(other.lock().unwrap().check_open().is_ok());
            coordinator.release(&owner, None);
            coordinator.claim(&other).expect("separate new run");
            assert_eq!(
                owner.lock().unwrap().check_open(),
                Err("computer_use.stopped_by_agent")
            );
        }

        #[test]
        fn read_only_confirmation_deadline_does_not_slide_with_status_checks() {
            let requested = Instant::now();
            let mut data = LeaseData {
                approval_requested_at: Some(requested),
                approval_may_outlive_turn: true,
                ..LeaseData::default()
            };
            data.reconcile(requested + Duration::from_millis(89_999));
            assert_eq!(data.stopped, None);
            data.reconcile(requested + Duration::from_secs(90));
            assert_eq!(data.check_open(), Err(APPROVAL_EXPIRED));
            assert!(data.grant.is_none());
            assert!(!data.approval_may_outlive_turn);
        }

        #[test]
        fn approval_and_status_do_not_resurrect_expired_grants() {
            let start = Instant::now();
            let grant = Grant::new(Authority::NativeManual(23), start);
            assert_eq!(
                grant.remaining_at(start + Duration::from_secs(70)),
                Duration::from_secs(530)
            );
            assert!(grant.remaining_at(start + COMPUTER_USE_GRANT_TTL).is_zero());
            let mut data = LeaseData {
                grant: Some(grant),
                ..LeaseData::default()
            };
            data.reconcile(start + COMPUTER_USE_GRANT_TTL);
            assert_eq!(data.stopped, Some(EXPIRED));
            assert!(data.grant.is_none());
            assert!(!data.approval_may_outlive_turn);
        }

        #[test]
        fn receipts_are_bounded_scoped_and_never_treat_insertion_as_success() {
            let coordinator = ComputerUseCoordinator::default();
            let old = lease("a");
            coordinator.claim(&old).unwrap();
            coordinator
                .reserve_receipt(&old, "call-1", "text_input", "frame-a")
                .unwrap();
            assert_eq!(
                coordinator.reserve_receipt(&old, "call-1", "text_input", "frame-b"),
                Err(RECORDED)
            );
            assert!(
                coordinator
                    .read_receipt("b", Some("call-1"))
                    .unwrap()
                    .is_none()
            );
            let unknown = coordinator
                .read_receipt("a", Some("call-1"))
                .unwrap()
                .unwrap();
            assert_eq!(unknown["status"], "outcome_unknown");
            assert_eq!(unknown["retryable"], false);
            let inserted = coordinator
                .settle_receipt(&old, "call-1", InputDisposition::Inserted, true)
                .unwrap();
            assert_eq!(inserted["effect_verified"], false);
            assert_eq!(inserted["application_effect_verified"], false);
            assert_eq!(inserted["lease_renewed"], false);
            assert!(!inserted.to_string().contains("native_handle"));
            coordinator.release(&old, None);
            let current = lease("b");
            coordinator.claim(&current).unwrap();
            for i in 0..MAX_RECEIPTS {
                let call_id = format!("b-{i}");
                coordinator
                    .reserve_receipt(&current, &call_id, "pointer_move", "frame-a")
                    .unwrap();
                coordinator
                    .settle_receipt(&current, &call_id, InputDisposition::NotInserted, false)
                    .unwrap();
            }
            assert_eq!(
                coordinator.inner.lock().unwrap().receipts.len(),
                MAX_RECEIPTS
            );
            assert!(
                coordinator
                    .read_receipt("a", Some("call-1"))
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                coordinator.reserve_receipt(&current, "b-0", "pointer_move", "frame-b"),
                Err(RECORDED)
            );
            assert_eq!(
                coordinator.reserve_receipt(&current, "b-new", "pointer_move", "frame-b"),
                Err(RECEIPTS_FULL)
            );
        }

        #[test]
        fn two_sequential_steps_use_each_capture_once_and_status_does_not_issue_a_frame() {
            let coordinator = ComputerUseCoordinator::default();
            let run = lease("conversation");
            coordinator.claim(&run).unwrap();
            let a = format!("frame:{}", "a".repeat(32));
            let b = format!("frame:{}", "b".repeat(32));
            let c = format!("frame:{}", "c".repeat(32));
            assert_eq!(
                coordinator.attach_readback(&run, "capture-a", &a, || Ok(())),
                Ok(None)
            );
            let mut slot = Some(captured_frame(&a));
            CaptureFrame::consume(&mut slot, &a, 100, || {
                coordinator.reserve_receipt(&run, "input-a", "scroll", &a)
            })
            .unwrap();
            assert!(matches!(
                CaptureFrame::consume(&mut slot, &a, 101, || panic!("replay")),
                Err("computer_use.capture_required")
            ));
            let used = attempt(&coordinator, &run, "input-a")
                .settle(InputDisposition::Inserted, false)
                .unwrap();
            assert_eq!(used["input_frame_ref"], a);
            assert!(used.get("readback").is_none());
            assert_eq!(used["effect_verified"], false);

            let readback = coordinator
                .attach_readback(&run, "capture-b", &b, || Ok(()))
                .unwrap()
                .unwrap();
            assert_eq!(
                readback,
                json!({"input_call_id": "input-a", "input_frame_ref": a,
                "capture_call_id": "capture-b", "frame_ref": b, "application_effect_verified": false})
            );
            let status = coordinator
                .read_receipt("conversation", Some("input-a"))
                .unwrap()
                .unwrap();
            assert_eq!(
                status["readback"],
                json!({"input_call_id": "input-a", "input_frame_ref": a,
                "capture_call_id": "capture-b", "application_effect_verified": false})
            );
            assert!(!status.to_string().contains(&b));
            assert_eq!(status["application_effect_verified"], false);
            assert_eq!(status["lease_renewed"], false);

            slot = Some(captured_frame(&b));
            assert!(matches!(
                CaptureFrame::consume(&mut slot, &a, 101, || panic!("old frame")),
                Err(STALE_FRAME)
            ));
            assert!(matches!(
                CaptureFrame::consume(&mut slot, &b, 101, || {
                    coordinator.reserve_receipt(&run, "input-a", "scroll", &b)
                }),
                Err(RECORDED)
            ));
            CaptureFrame::consume(&mut slot, &b, 101, || {
                coordinator.reserve_receipt(&run, "input-b", "pointer_move", &b)
            })
            .unwrap();
            let moved = attempt(&coordinator, &run, "input-b")
                .settle(InputDisposition::VerifiedPointerMove, true)
                .unwrap();
            assert_eq!(moved["effect_scope"], "os_pointer_position");
            assert_eq!(moved["effect_verified"], true);
            assert_eq!(moved["lease_renewed"], true);
            assert_eq!(moved["application_effect_verified"], false);
            let readback = coordinator
                .attach_readback(&run, "capture-c", &c, || Ok(()))
                .unwrap()
                .unwrap();
            assert_eq!(
                readback,
                json!({"input_call_id": "input-b", "input_frame_ref": b,
                "capture_call_id": "capture-c", "frame_ref": c, "application_effect_verified": false})
            );
            slot = Some(captured_frame(&c));
            assert!(matches!(
                CaptureFrame::consume(&mut slot, &b, 103, || panic!("replay")),
                Err(STALE_FRAME)
            ));
        }

        #[test]
        fn only_the_first_fresh_successor_capture_observes_an_inserted_step() {
            let coordinator = ComputerUseCoordinator::default();
            let run = lease("conversation");
            coordinator.claim(&run).unwrap();
            coordinator
                .reserve_receipt(&run, "input-a", "text_input", "frame-a")
                .unwrap();
            attempt(&coordinator, &run, "input-a")
                .settle(InputDisposition::Inserted, false)
                .unwrap();
            assert_eq!(
                coordinator.attach_readback(&run, "input-a", "frame-b", || Ok(())),
                Err(RECORDED)
            );
            assert_eq!(
                coordinator.attach_readback(&run, "capture-failed", "frame-b", || Err(DEADLINE)),
                Err(DEADLINE)
            );
            assert_eq!(
                coordinator.attach_readback(&run, "wrong-frame", "frame-a", || Ok(())),
                Err(STALE_FRAME)
            );
            let before = coordinator
                .read_receipt("conversation", Some("input-a"))
                .unwrap()
                .unwrap();
            assert!(before.get("readback").is_none());
            let readback = coordinator
                .attach_readback(&run, "capture-b", "frame-b", || Ok(()))
                .unwrap()
                .unwrap();
            assert_eq!(readback["capture_call_id"], "capture-b");
            assert_eq!(
                coordinator.attach_readback(&run, "capture-b", "frame-c", || Ok(())),
                Err(RECORDED)
            );
            assert_eq!(
                coordinator.attach_readback(&run, "capture-c", "frame-c", || Ok(())),
                Ok(None)
            );
            let after = coordinator
                .read_receipt("conversation", Some("input-a"))
                .unwrap()
                .unwrap();
            assert_eq!(after["readback"]["capture_call_id"], "capture-b");
        }

        #[test]
        fn a_later_run_in_the_same_conversation_cannot_bind_the_prior_target_receipt() {
            let coordinator = ComputerUseCoordinator::default();
            let old = lease("conversation");
            let successor = lease("conversation");
            coordinator.claim(&old).unwrap();
            coordinator
                .reserve_receipt(&old, "input-a", "text_input", "frame-a")
                .unwrap();
            attempt(&coordinator, &old, "input-a")
                .settle(InputDisposition::Inserted, false)
                .unwrap();
            assert_eq!(coordinator.claim(&successor), Err("computer_use.busy"));
            assert_eq!(
                coordinator
                    .attach_readback(&successor, "capture-b", "frame-b", || panic!("wrong owner")),
                Err(REVOKED)
            );
            coordinator.release(&old, None);
            coordinator.claim(&successor).unwrap();
            assert_eq!(
                coordinator.attach_readback(&old, "late", "frame-b", || panic!("retired owner")),
                Err(REVOKED)
            );
            assert_eq!(
                coordinator.attach_readback(&successor, "capture-b", "frame-b", || Ok(())),
                Ok(None)
            );
            let old_receipt = coordinator
                .read_receipt("conversation", Some("input-a"))
                .unwrap()
                .unwrap();
            assert_eq!(old_receipt["status"], "input_inserted");
            assert!(old_receipt.get("readback").is_none());
        }

        #[test]
        fn stop_and_revocation_during_capture_do_not_publish_late_readback() {
            let coordinator = ComputerUseCoordinator::default();
            let run = lease("conversation");
            coordinator.claim(&run).unwrap();
            coordinator
                .reserve_receipt(&run, "input-a", "scroll", "frame-a")
                .unwrap();
            attempt(&coordinator, &run, "input-a")
                .settle(InputDisposition::Inserted, false)
                .unwrap();
            let focus_lost = stop_code(VisibleStopReason::FocusLost);
            assert_eq!(
                coordinator.attach_readback(&run, "focus-lost", "frame-b", || Err(focus_lost)),
                Err(focus_lost)
            );
            assert_eq!(
                coordinator.attach_readback(&run, "revoked", "frame-b", || {
                    coordinator.publish_revocation();
                    Ok(())
                }),
                Err(REVOKED)
            );
            run.stop(focus_lost);
            assert_eq!(run.lock().unwrap().check_open(), Err(focus_lost));
            assert_eq!(
                coordinator.attach_readback(&run, "late", "frame-b", || Ok(())),
                Err(REVOKED)
            );
            let original = coordinator
                .read_receipt("conversation", Some("input-a"))
                .unwrap()
                .unwrap();
            assert_eq!(original["status"], "input_inserted");
            assert!(original.get("readback").is_none());
        }

        #[test]
        fn no_insertion_and_abandoned_receipts_are_not_observed_effects_or_retryable() {
            let coordinator = ComputerUseCoordinator::default();
            let run = lease("conversation");
            coordinator.claim(&run).unwrap();
            coordinator
                .reserve_receipt(&run, "no-insertion", "text_input", "frame-a")
                .unwrap();
            let rejected = attempt(&coordinator, &run, "no-insertion")
                .settle(InputDisposition::NotInserted, true)
                .unwrap();
            assert_eq!(rejected["status"], "not_inserted");
            assert_eq!(rejected["lease_renewed"], false);
            assert_eq!(
                coordinator.attach_readback(&run, "capture-b", "frame-b", || Ok(())),
                Ok(None)
            );

            coordinator
                .reserve_receipt(&run, "abandoned", "text_input", "frame-b")
                .unwrap();
            assert_eq!(
                coordinator.attach_readback(&run, "capture-c", "frame-c", || Ok(())),
                Err(PREVIOUS_UNKNOWN)
            );
            drop(attempt(&coordinator, &run, "abandoned"));
            let mut data = run.lock().unwrap();
            assert_eq!(data.stopped, Some(UNKNOWN));
            assert_eq!(data.check_open(), Err(PREVIOUS_UNKNOWN));
            drop(data);
            assert_eq!(
                coordinator.reserve_receipt(&run, "abandoned", "text_input", "frame-c"),
                Err(REVOKED)
            );
            assert_eq!(
                coordinator.attach_readback(&run, "capture-c", "frame-c", || Ok(())),
                Err(REVOKED)
            );
            let receipt = coordinator
                .read_receipt("conversation", Some("abandoned"))
                .unwrap()
                .unwrap();
            assert_eq!(receipt["status"], "outcome_unknown");
            assert_eq!(receipt["retryable"], false);
            assert!(receipt.get("readback").is_none());
        }

        #[test]
        fn expired_capture_cannot_reserve_an_action_even_with_the_exact_reference() {
            let mut slot = Some(captured_frame("frame-a"));
            assert!(matches!(
                CaptureFrame::consume(&mut slot, "frame-a", 200, || panic!("expired frame")),
                Err(STALE_FRAME)
            ));
            assert!(slot.is_none());
            assert!(matches!(
                CaptureFrame::consume(&mut slot, "frame-a", 200, || panic!("missing frame")),
                Err("computer_use.capture_required")
            ));
            assert_eq!(
                FrameLifetime::from_receipt(&json!({"artifact": {"captured_at_unix_ms": 100}}))
                    .err(),
                Some(STATE)
            );
        }

        #[test]
        fn input_schemas_map_only_the_five_named_methods_and_typed_coordinates() {
            let point = json!({"x": 700, "y": 200, "frame_width": 1000, "frame_height": 1000});
            let parsed = ParsedInput::from_arguments("pointer_move", &point).unwrap();
            assert!(matches!(
                parsed.native(&[]),
                VisibleInput::Move(VisiblePointerCoordinates::PerMille { x: 700, y: 200 })
            ));
            let parsed = ParsedInput::from_arguments("pointer_click", &point).unwrap();
            assert!(matches!(
                parsed.native(&[]),
                VisibleInput::Click {
                    button: VisibleMouseButton::Left,
                    count: 1,
                    ..
                }
            ));
            let mut scroll = point.clone();
            scroll["delta"] = json!(-2);
            let parsed = ParsedInput::from_arguments("scroll", &scroll).unwrap();
            assert!(matches!(
                parsed.native(&[]),
                VisibleInput::Scroll { delta: -2, .. }
            ));
            let parsed =
                ParsedInput::from_arguments("text_input", &json!({"text":"test"})).unwrap();
            assert!(matches!(parsed.native(&[]), VisibleInput::Text("test")));
            let parsed =
                ParsedInput::from_arguments("hotkey", &json!({"keys":["shift", "a"]})).unwrap();
            assert!(matches!(
                parsed.native(&parsed.key_refs()),
                VisibleInput::Hotkey(&["shift", "a"])
            ));
            assert!(ParsedInput::from_arguments("legacy", &point).is_err());
            assert!(valid_application("Own-Probe_1.EXE"));
            assert!(!valid_application("C:\\Own-Probe_1.exe"));
            assert!(!valid_application("系统.exe"));
            assert!(valid_vision_frame_ref(&format!("frame:{}", "a".repeat(32))));
            assert!(!valid_vision_frame_ref("frame:wrong"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_bridge::VISION_INPUT_PERMISSION;

    #[test]
    fn computer_use_input_answer_origin_excludes_other_ingress_and_other_decisions() {
        let mut payload = json!({
            "text":"Window is open", "interaction_response":{"kind":"input", "run_id":"run-original", "interaction_id":"input-original"},
            "activity_context":{"projection":{"surface":{"surface_id":"desktop:beichen"}}},
        });
        assert!(matches!(NativeRunOrigin::from_local_conversation(&payload, true),
            Some(NativeRunOrigin::InputAnswer(response)) if response.run_id == "run-original"
                && response.interaction_id == "input-original"));
        assert!(NativeRunOrigin::from_local_conversation(&payload, false).is_none());
        for surface in ["desktop:agent-bridge", "system:vision_control:active_poll"] {
            payload["activity_context"]["projection"]["surface"]["surface_id"] = json!(surface);
            assert!(NativeRunOrigin::from_local_conversation(&payload, true).is_none());
        }
        payload["activity_context"]["projection"]["surface"]["surface_id"] = json!("desktop:beichen");
        payload["interaction_response"]["decision"] = json!("cancelled");
        assert!(NativeRunOrigin::from_local_conversation(&payload, true).is_none());
        payload["interaction_response"]["kind"] = json!("confirmation");
        payload["interaction_response"]["decision"] = json!("accepted");
        assert!(NativeRunOrigin::from_local_conversation(&payload, true).is_none());
        payload["interaction_response"] = Value::Null;
        assert!(matches!(NativeRunOrigin::from_local_conversation(&payload, true), Some(NativeRunOrigin::Direct)));
        payload["text"] = json!("   ");
        assert!(NativeRunOrigin::from_local_conversation(&payload, true).is_none());
    }

    #[test]
    fn computer_use_input_answer_never_prepares_or_dispatches_input_or_display() {
        let window = json!({"target":{"kind":"window","application":"Probe.exe"}});
        let display = json!({"target":{"kind":"display","display":"primary"}});
        for method in ["capture", "request_access"] {
            assert!(is_window_read_only_call(method, &window));
            assert!(!is_window_read_only_call(method, &display));
            assert!(!is_window_read_only_call(method, &json!({})));
            assert!(!is_window_read_only_call(method, &json!({"application":"Probe.exe"})));
        }
        for method in ["enter", "pointer_move", "pointer_click", "scroll", "hotkey", "text_input"] {
            assert!(!is_window_read_only_call(method, &window));
        }
    }

    #[test]
    fn computer_use_selector_is_exact_typed_and_round_trips_without_paths() {
        for selector in [
            json!({"kind":"window","application":"Exact.EXE"}),
            json!({"kind":"display","display":"primary"}),
            json!({"kind":"display","display":"2"}),
        ] {
            let parsed: DesktopCaptureTargetSelection =
                serde_json::from_value(selector.clone()).unwrap();
            assert!(parsed.validate().is_ok());
            assert_eq!(json!(parsed), selector);
        }
        for selector in [
            json!({"kind":"window","application":"Exact.EXE","target_id":"window:123"}),
            json!({"kind":"window","application":"C:/Exact.EXE"}),
            json!({"kind":"display","display":"00"}),
            json!({"kind":"display","display":"PRIMARY"}),
            json!({"kind":"display","display":"999999"}),
            json!({"kind":"display","display":2}),
        ] {
            assert!(
                !serde_json::from_value::<DesktopCaptureTargetSelection>(selector)
                    .is_ok_and(|selection| selection.validate().is_ok())
            );
        }
    }

    #[test]
    fn computer_use_requires_a_private_native_run_even_with_ambient_grants() {
        let mut visibility = YichenToolVisibilityContext {
            actor_id: "person-fixture".to_owned(),
            workspace_id: "workspace-fixture".to_owned(),
            caller_principal: YichenToolCallerPrincipal::module(
                "module.beichen.local",
                "workspace-fixture",
            )
            .unwrap(),
            workspace_scope: YichenToolWorkspaceScope::Personal,
            identity_kind: YichenToolIdentityKind::FormalDevice,
            visible_provider_modules: None,
            granted_permissions: [
                SESSION_PERMISSION,
                INPUT_ENTRY_PERMISSION,
                "computer_use.capture",
                "vision_control.session.capture",
                VISION_INPUT_PERMISSION,
                "computer_use.binding.sfixture",
                "vision_control.binding.sfixture",
                "unrelated.permission",
            ]
            .map(str::to_owned)
            .into(),
        };
        apply_visibility(&mut visibility);
        assert_eq!(
            visibility.granted_permissions,
            ["unrelated.permission".to_owned()].into()
        );
        assert!(preparation_principal(&visibility).unwrap().is_none());
        let context = YichenToolExecutionContext {
            actor_id: visibility.actor_id,
            workspace_id: visibility.workspace_id,
            caller_principal: visibility.caller_principal,
            call_id: "test-call".to_owned(),
            trace_id: "1".repeat(32),
            deadline_unix_ms: u64::MAX,
        };
        for method in [
            "request_access",
            "enter",
            "status",
            "stop",
            "capture",
            "pointer_move",
            "pointer_click",
            "scroll",
            "text_input",
            "hotkey",
        ] {
            assert!(matches!(
                dispatch(method, &context, &json!({})),
                YichenToolHandlerOutcome::Failed {
                    status: YichenToolCallStatus::Failed,
                    ..
                }
            ));
        }
        let read_only = json!({"target":{"kind":"display","display":"primary"}});
        for method in ["request_access", "capture"] {
            assert!(matches!(
                dispatch(method, &context, &read_only),
                YichenToolHandlerOutcome::Failed { error, .. } if error.code == DENIED
            ));
        }
    }
}
