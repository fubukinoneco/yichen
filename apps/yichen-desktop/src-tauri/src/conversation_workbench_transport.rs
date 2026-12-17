use super::*;

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use yichen_managed_sidecar::ManagedSidecarLibraryRequest;

#[path = "conversation_workbench_task_control.rs"]
mod headless_task;

const SCHEDULE_AUTHORIZE: &str = "conversation.framework.schedule.authorize";
const SCHEDULE_EFFECT_ROUTE: &str = "conversation-framework-schedule-effect";
const SCHEDULE_EFFECT_CURRENT: &str = "conversation.framework.schedule.effect.current";
const SCHEDULE_POLL_BUDGET: Duration = Duration::from_secs(6);
const SCHEDULE_SCOPE_DENIED: &str = "conversation.framework.schedule_poll_unavailable";
pub(crate) const BEICHEN_CONTROL_GATEWAY: &str = "beichen.workbench.control";
const CONTROL_CURRENT: &str = "conversation.framework.beichen_control.current";
const CONTROL_DENIED: &str = "conversation.framework.beichen_control_denied";
const CONTROL_APPROVAL_REQUIRED: &str = "conversation.framework.beichen_control_core_approval_required";
const CONTROL_BUSY: &str = "conversation.framework.beichen_control_busy";
const CONTROL_UNKNOWN: &str = "conversation.framework.beichen_control_result_unknown";
const RELOAD_OWNER_CHANGED: &str = "conversation.framework.beichen_reload_owner_changed";
const RELOAD_GENERATION_LOST: &str = "conversation.framework.beichen_reload_generation_lost";
const SEQUENCE_CONTROL_ACCESS: &str = "conversation.framework.sequence_control.access";
const CONTROL_BUDGET: Duration = Duration::from_secs(5);
const MAX_RELOAD_RECEIPTS: usize = 32;

fn read_control_availability(
    deadline: Instant,
    retry_deadline: Instant,
    mut read: impl FnMut(Duration) -> Result<serde_json::Value, yichen_managed_sidecar::ManagedSidecarSequenceError>,
) -> Result<serde_json::Value, yichen_managed_sidecar::ManagedSidecarSequenceError> {
    use yichen_managed_sidecar::ManagedSidecarSequenceError::Busy;
    let mut backoff = Duration::from_millis(4);
    let mut retrying = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || (retrying && Instant::now() >= retry_deadline) { return Err(Busy); }
        match read(remaining) {
            // Only a proven pre-admission refusal may be retried.
            Err(Busy) => {
                retrying = true;
                let retry_remaining = retry_deadline.saturating_duration_since(Instant::now());
                if retry_remaining.is_zero() { return Err(Busy); }
                std::thread::sleep(backoff.min(retry_remaining));
                backoff = (backoff * 2).min(Duration::from_millis(32));
            }
            other => return other,
        }
    }
}

pub(super) fn read_sequence_catalog(
    app: &AppHandle, person_id: &str, resource: &'static str, gateway_id: &str,
    budget: Duration, payload: serde_json::Value, current: impl Fn() -> bool,
) -> Result<serde_json::Value, yichen_managed_sidecar::ManagedSidecarSequenceError> {
    use yichen_managed_sidecar::ManagedSidecarSequenceError as Error;
    let started = Instant::now();
    let deadline = started + budget;
    let retry_deadline = started + budget.min(Duration::from_millis(650));
    let beichen = app.state::<crate::beichen::DesktopBeichenState>();
    let mut port = None;
    let mut resolve_busy = 0u32;
    let mut mailbox_busy = 0u32;
    let mut phase = "scope";
    let result = read_control_availability(deadline, retry_deadline, |_| {
        phase = "scope";
        if !current() { return Err(Error::Unavailable); }
        phase = "resolve";
        if port.is_none() {
            match beichen.workbench_catalog_sequence_port(person_id) {
                Ok(value) => port = Some(value),
                Err(error) => {
                    if error == Error::Busy { resolve_busy = resolve_busy.saturating_add(1); }
                    return Err(error);
                }
            }
        }
        let bound = port.as_ref().ok_or(Error::Unavailable)?;
        phase = "worker";
        if !current() || !bound.is_current() { return Err(Error::Unavailable); }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { return Err(Error::Unavailable); }
        phase = "mailbox";
        let reply = bound.request_catalog_read(payload.clone(), remaining);
        if reply == Err(Error::Busy) { mailbox_busy = mailbox_busy.saturating_add(1); }
        reply
    }).and_then(|reply| {
        phase = "return";
        if !current() || !port.as_ref().is_some_and(|value| value.is_current()) || Instant::now() >= deadline {
            return Err(Error::Unavailable);
        }
        Ok(reply)
    });
    app.state::<crate::diagnostics::DesktopDiagnosticsState>().workbench_support_log()
        .record_catalog_read(resource, gateway_id, phase, resolve_busy, mailbox_busy, started.elapsed(), &result);
    result
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct BeichenControlCommand {
    action: BeichenControlAction,
    arguments: serde_json::Map<String, serde_json::Value>,
    operation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval: Option<BeichenControlApproval>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenControlApproval { BeichenCore, HumanCore }

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum BeichenControlAction {
    Targets, Projects, Create, Status, History, Agents, Send, Queue, Steer, ResumeQueue, Stop, Receipt,
    Cards, Decide, Answer, Progress, QueueList, QueueUpdate, QueueRemove, QueueReorder,
    Delete, Reload, ReloadReceipt,
    SidebarShow, SidebarHide, SidebarPreview, PresentationReceipt,
    DraftRead, DraftEdit, DraftPatch, DraftClear, DraftSend,
    TaskList, TaskGet, TaskCancel, TaskLogs,
    ScheduleList, ScheduleGet, ScheduleCreate, ScheduleUpdate, ScheduleSetEnabled, ScheduleRemove, ScheduleReceipt,
}

#[derive(Clone)]
enum BeichenControlOrigin {
    CurrentDesktop { host_command_operator: bool },
    Autonomous(crate::beichen::AutonomousToolInvocation),
}

impl BeichenControlOrigin {
    fn admits(&self, command: &BeichenControlCommand) -> Result<(), &'static str> {
        match self {
            Self::CurrentDesktop { host_command_operator } => command.require_local_operator(*host_command_operator),
            Self::Autonomous(_) if command.admits_autonomous() => Ok(()),
            Self::Autonomous(_) => Err(CONTROL_DENIED),
        }
    }

    fn can_manage_cards(&self) -> bool {
        !matches!(self, Self::CurrentDesktop { host_command_operator: false })
    }

    fn transport_is_current(&self) -> bool {
        match self {
            Self::CurrentDesktop { .. } => true,
            Self::Autonomous(invocation) => invocation.transport_is_current(),
        }
    }

    fn effect_is_current(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> bool {
        match self {
            Self::CurrentDesktop { .. } => true,
            Self::Autonomous(invocation) => invocation.effect_is_current(scope) && local_control_owner_is_current(app, scope),
        }
    }
}

impl BeichenControlAction {
    fn requires_approval(self) -> bool {
        matches!(self, Self::Delete | Self::Reload | Self::TaskCancel)
    }

    fn card_authority(self, can_manage_cards: bool,
        authorize: impl FnOnce(BeichenControlApproval, bool) -> bool) -> (Option<bool>, Option<BeichenControlApproval>)
    {
        let write_access = matches!(self, Self::Cards).then_some(can_manage_cards);
        let proof = BeichenControlApproval::BeichenCore;
        let approval = (can_manage_cards && matches!(self, Self::Cards | Self::Decide) && authorize(proof, false))
            .then_some(proof);
        (write_access, approval)
    }

    fn headless_task(self) -> Option<headless_task::Action> {
        Some(match self {
            Self::TaskList => headless_task::Action::List,
            Self::TaskGet => headless_task::Action::Get,
            Self::TaskCancel => headless_task::Action::Cancel,
            Self::TaskLogs => headless_task::Action::Logs,
            _ => return None,
        })
    }
}

impl BeichenControlCommand {
    fn admits_autonomous(&self) -> bool {
        use BeichenControlAction::*;
        self.approval.is_none() && matches!(self.action,
            Targets | Projects | Create | Status | History | Agents | Send | Queue | Steer | ResumeQueue | Stop | Receipt
            | Cards | Decide | Answer | Progress | QueueList | QueueUpdate | QueueRemove | QueueReorder)
    }

    fn require_local_operator(&self, host_command_operator: bool) -> Result<(), &'static str> {
        let restricted_write = match self.action {
            BeichenControlAction::Decide | BeichenControlAction::Answer | BeichenControlAction::QueueUpdate
            | BeichenControlAction::QueueRemove | BeichenControlAction::QueueReorder => true,
            BeichenControlAction::Send | BeichenControlAction::Queue => self.arguments.contains_key("attachment_ids"),
            BeichenControlAction::ResumeQueue => self.arguments.contains_key("expected_turn_id")
                || self.arguments.contains_key("expected_turn_epoch"),
            _ => false,
        };
        if restricted_write && !host_command_operator { return Err(CONTROL_DENIED); }
        Ok(())
    }
}

fn operation_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn control_effect_approval_is_current(proof: Option<BeichenControlApproval>,
    authorize: impl FnOnce(BeichenControlApproval, bool) -> bool) -> bool
{
    proof.is_none_or(|proof| authorize(proof, false))
}

fn parse_control_command(payload: serde_json::Value) -> Result<BeichenControlCommand, &'static str> {
    let command: BeichenControlCommand = serde_json::from_value(payload).map_err(|_| CONTROL_DENIED)?;
    if !operation_id(&command.operation_id)
        || serde_json::to_vec(&command.arguments).map_err(|_| CONTROL_DENIED)?.len() > 64 * 1024
        || matches!(command.action, BeichenControlAction::Reload) && !command.arguments.is_empty()
        || matches!(command.action, BeichenControlAction::ReloadReceipt) && (command.arguments.len() != 1
            || !command.arguments.get("operation_id").and_then(serde_json::Value::as_str).is_some_and(operation_id))
        || command.approval.is_some() && !command.action.requires_approval()
        || command.arguments.contains_key("card_approval") || command.arguments.contains_key("card_write_access")
    {
        return Err(CONTROL_DENIED);
    }
    Ok(command)
}

fn local_control_owner_is_current(app: &AppHandle, scope: &AuthenticatedInterconnectScope) -> bool {
    crate::ensure_personal_beichen_available(&app.state::<crate::mode::DesktopModeState>()).is_ok()
        && app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope().ok().flatten()
            .is_some_and(|observed| scope_matches(scope, &observed))
}

#[derive(Clone)]
enum ReloadState {
    Pending,
    Observing(ManagedSidecarRuntimeWitness),
    Ready,
    Rejected(&'static str),
    Failed(&'static str),
}

impl ReloadState {
    fn unsettled(&self) -> bool { matches!(self, Self::Pending | Self::Observing(_)) }

    fn json(&self) -> serde_json::Value {
        match self {
            Self::Pending | Self::Observing(_) => serde_json::json!({"state":"pending"}),
            Self::Ready => serde_json::json!({"state":"ready"}),
            Self::Rejected(code) => serde_json::json!({"state":"rejected", "code":code}),
            Self::Failed(code) => serde_json::json!({"state":"failed", "code":code}),
        }
    }
}

pub(super) struct BeichenWorkbenchReload {
    scope: AuthenticatedInterconnectScope,
    session: String,
    operation_id: String,
    state: ReloadState,
}

impl BeichenWorkbenchReload {
    fn matches(&self, scope: &AuthenticatedInterconnectScope, session: &str, operation_id: &str) -> bool {
        self.operation_id == operation_id && self.session == session && scope_matches(&self.scope, scope)
    }

    fn observe(&mut self, ready_generation: Option<u64>) {
        if let ReloadState::Observing(witness) = &self.state {
            if !witness.is_current() {
                self.state = ReloadState::Failed(RELOAD_GENERATION_LOST);
            } else if ready_generation == Some(witness.worker_generation()) {
                self.state = ReloadState::Ready;
            }
        }
    }

    fn reply(&self) -> serde_json::Value {
        let mut reload = self.state.json();
        reload["operation_id"] = serde_json::json!(&self.operation_id);
        serde_json::json!({"status":"observed", "reload":reload})
    }
}

fn ready_reload_generation(inner: &LlmWorkbenchDesktopInner, scope: &AuthenticatedInterconnectScope) -> Option<u64> {
    inner.active.as_ref().filter(|active| active.person_id == scope.native.owner_person_id
        && active.manager.snapshot().phase == ProcessPhase::Running && active.fixed_routes_ready() && inner.diagnostic_code.is_none())
        .map(|active| active.manager.worker_generation())
}

enum ReloadReservation {
    Replay(serde_json::Value),
    Start,
}

fn reserve_reload(records: &mut VecDeque<BeichenWorkbenchReload>, scope: &AuthenticatedInterconnectScope,
    session: &str, operation: &str, can_start: Result<(), &'static str>) -> Result<ReloadReservation, &'static str>
{
    if let Some(record) = records.iter().find(|record| record.matches(scope, session, operation)) {
        return Ok(ReloadReservation::Replay(record.reply()));
    }
    can_start?;
    if records.iter().any(|record| scope_matches(&record.scope, scope) && record.state.unsettled()) {
        return Err(CONTROL_BUSY);
    }
    if records.len() == MAX_RELOAD_RECEIPTS {
        let settled = records.iter().position(|record| !record.state.unsettled()).ok_or(CONTROL_BUSY)?;
        records.remove(settled);
    }
    records.push_back(BeichenWorkbenchReload {
        scope: scope.clone(), session: session.to_owned(), operation_id: operation.to_owned(), state: ReloadState::Pending,
    });
    Ok(ReloadReservation::Start)
}

#[derive(Clone)]
struct ScheduleWorkerScope {
    scope: AuthenticatedInterconnectScope,
    witness: ManagedSidecarRuntimeWitness,
}

impl ScheduleWorkerScope {
    fn current(&self, app: &AppHandle) -> bool {
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        if !self.witness.is_current() || workbench.is_shutting_down() {
            return false;
        }
        let identity = app.state::<DesktopIdentityState>();
        identity.try_authenticated_interconnect_scope().is_ok_and(|scope| {
            scope.as_ref().is_some_and(|scope| scope_matches(&self.scope, scope))
        }) && self.witness.is_current() && !workbench.is_shutting_down()
    }
}

fn scope_matches(expected: &AuthenticatedInterconnectScope, observed: &AuthenticatedInterconnectScope) -> bool {
    expected.epoch == observed.epoch && expected.native == observed.native
        && expected.profile == observed.profile
        && expected.identity_public_key == observed.identity_public_key
        && expected.device_public_key == observed.device_public_key
}

fn exact_callback(request: &SidecarHostRequest, parent: &str, operation: &str) -> bool {
    request.parent_request_id == parent && request.operation == operation
        && request.payload.as_object().is_some_and(|payload| payload.is_empty())
}

struct PendingScheduleGate {
    worker: ScheduleWorkerScope,
    deadline: Instant,
    closed: AtomicBool,
}

impl PendingScheduleGate {
    fn authorize(&self, app: &AppHandle, parent: &str, request: &SidecarHostRequest)
        -> Result<serde_json::Value, String>
    {
        if exact_callback(request, parent, SCHEDULE_AUTHORIZE)
            && !self.closed.load(Ordering::Acquire) && Instant::now() < self.deadline
            && self.worker.current(app)
            && !self.closed.load(Ordering::Acquire) && Instant::now() < self.deadline
        {
            Ok(serde_json::json!({"current": true}))
        } else {
            Err(SCHEDULE_SCOPE_DENIED.into())
        }
    }
}

pub(super) struct PendingSchedulePoll {
    request: ManagedSidecarLibraryRequest,
    parent: String,
    gate: Arc<PendingScheduleGate>,
    cancel_sent: bool,
}

impl Drop for PendingSchedulePoll {
    fn drop(&mut self) {
        self.gate.closed.store(true, Ordering::Release);
    }
}

pub(super) struct ScheduleEffectRoute {
    worker: ScheduleWorkerScope,
    open: Arc<AtomicBool>,
}

pub(super) struct PendingBeichenControl {
    request: ManagedSidecarLibraryRequest,
    parent: String,
    open: Arc<AtomicBool>,
    deadline: Instant,
    waiting: bool,
}

impl Drop for PendingBeichenControl {
    fn drop(&mut self) {
        self.open.store(false, Ordering::Release);
    }
}

impl Drop for ScheduleEffectRoute {
    fn drop(&mut self) {
        self.open.store(false, Ordering::Release);
    }
}

impl DesktopLlmWorkbenchState {
    pub(crate) fn beichen_project_skill_read(
        &self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        origin: &ManagedSidecarRuntimeWitness, cancelled: &Arc<AtomicBool>, packet: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        const DENIED: &str = "project_skill.denied";
        if !packet.as_object().is_some_and(|v| v.len() == 4 && v.contains_key("registration")
                && v.contains_key("arguments")) || packet["owner_person_id"] != scope.native.owner_person_id
            || packet["workspace_id"] != scope.native.personal_workspace_id
            || !matches!(packet["arguments"]["action"].as_str(), Some("roots" | "list" | "read"))
            || serde_json::to_vec(&packet).map_err(|_| DENIED)?.len() > 8192 { return Err(DENIED); }
        // Never wait behind a foreground exchange that can itself be waiting on Beichen.
        let mut inner = self.inner.try_lock().map_err(|_| DENIED)?;
        let active = inner.active.as_mut().filter(|row| row.person_id == scope.native.owner_person_id
            && row.manager.snapshot().phase == ProcessPhase::Running).ok_or(DENIED)?;
        let worker = active.manager.worker_generation_witness();
        let deadline = Instant::now() + Duration::from_secs(3);
        let current = || Instant::now() < deadline && origin.is_current() && worker.is_current()
            && !cancelled.load(Ordering::Acquire) && !self.is_shutting_down()
            && app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope().ok().flatten()
                .is_some_and(|live| scope_matches(scope, &live));
        if !current() { return Err(DENIED); }
        let frame = crate::conversation_workbench::identity_payload(scope,
            "conversation.framework.project.plugin.skill_files", packet);
        let read = active.manager.submit_project_skill_read(crate::ipc::fresh_trace()?, frame).map_err(|_| DENIED)?;
        let parent = active.manager.library_request_parent(&read).map_err(|_| DENIED)?.to_owned();
        let gate_parent = parent.clone();
        let gate_app = app.clone();
        let gate_origin = origin.clone();
        let gate_worker = worker.clone();
        let gate_cancelled = Arc::clone(cancelled);
        let gate_scope = scope.clone();
        let installed = active.manager.register_background_host_request_handler(parent.clone(), move |request| {
            if exact_callback(request, &gate_parent, "conversation.framework.project_skill.current")
                && Instant::now() < deadline && gate_origin.is_current() && gate_worker.is_current()
                && !gate_cancelled.load(Ordering::Acquire)
                && gate_app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope().ok().flatten()
                    .is_some_and(|live| scope_matches(&gate_scope, &live)) {
                Ok(serde_json::json!({"current":true}))
            } else { Err(DENIED.to_owned()) }
        }).is_ok();
        let result = loop {
            if !installed || !current() { break Err(DENIED); }
            match active.manager.poll_library_request(&read) {
                Ok(Some(value)) => break Ok(value),
                Ok(None) => continue,
                Err(_) => break Err(DENIED),
            }
        };
        if installed { active.manager.unregister_background_host_request_handler(&parent); }
        active.manager.retire_library_request(read);
        if !current() { return Err(DENIED); }
        result
    }

    pub(crate) fn beichen_conversation_control(
        &self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        beichen_worker: &ManagedSidecarRuntimeWitness, cancelled: Arc<AtomicBool>,
        beichen_session: &str, host_command_operator: bool, delivery_path: &std::path::Path, payload: serde_json::Value,
        core_authorizer: impl Fn(BeichenControlApproval, bool) -> bool + Send + Sync + 'static,
    ) -> Result<serde_json::Value, &'static str> {
        self.invoke_beichen_conversation_control(app, scope, beichen_worker, cancelled, beichen_session,
            BeichenControlOrigin::CurrentDesktop { host_command_operator }, Some(delivery_path), payload, core_authorizer)
    }

    pub(crate) fn beichen_autonomous_conversation_control(
        &self, app: &AppHandle, scope: &AuthenticatedInterconnectScope, beichen_worker: &ManagedSidecarRuntimeWitness,
        invocation: crate::beichen::AutonomousToolInvocation, beichen_session: &str, payload: serde_json::Value,
        software_core_is_current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<serde_json::Value, &'static str> {
        self.invoke_beichen_conversation_control(app, scope, beichen_worker, Arc::new(AtomicBool::new(false)),
            beichen_session, BeichenControlOrigin::Autonomous(invocation), None, payload, move |proof, reload| {
                proof == BeichenControlApproval::BeichenCore && !reload && software_core_is_current()
            })
    }

    fn invoke_beichen_conversation_control(
        &self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        beichen_worker: &ManagedSidecarRuntimeWitness, cancelled: Arc<AtomicBool>,
        beichen_session: &str, origin: BeichenControlOrigin, delivery_path: Option<&std::path::Path>,
        payload: serde_json::Value, core_authorizer: impl Fn(BeichenControlApproval, bool) -> bool + Send + Sync + 'static,
    ) -> Result<serde_json::Value, &'static str> {
        let mut command = parse_control_command(payload)?;
        origin.admits(&command)?;
        let person = &scope.native.owner_person_id;
        let current = || {
            !cancelled.load(Ordering::Acquire) && beichen_worker.is_current() && !self.is_shutting_down()
                && origin.transport_is_current() && local_control_owner_is_current(app, scope)
        };
        if !current() {
            return Err(CONTROL_DENIED);
        }
        let approval = command.approval.take();
        if matches!(command.action, BeichenControlAction::ReloadReceipt) {
            let target = command.arguments["operation_id"].as_str().expect("validated operation id");
            return self.beichen_reload_receipt(scope, beichen_session, target);
        }
        if command.action.requires_approval() {
            let Some(approval) = approval else { return Err(CONTROL_APPROVAL_REQUIRED); };
            let reload = matches!(command.action, BeichenControlAction::Reload);
            if !core_authorizer(approval, reload) || !current() {
                return Err(CONTROL_APPROVAL_REQUIRED);
            }
            if reload {
                return self.schedule_beichen_reload(app, scope, beichen_worker, cancelled, beichen_session,
                    command.operation_id, move || core_authorizer(approval, true));
            }
        }
        let (card_write_access, card_approval) = command.action.card_authority(origin.can_manage_cards(), &core_authorizer);
        let headless = command.action.headless_task().map(|action| {
            let path = delivery_path.ok_or(CONTROL_DENIED)?;
            headless_task::Request::build(action, &command.arguments, &command.operation_id,
                Some(&headless_task::LocalDelegations {
                    path, person, workspace: &scope.native.personal_workspace_id,
                    principal: &scope.native.native_principal_id, session: beichen_session,
                }))
        }).transpose();
        if !current() { return Err(CONTROL_DENIED); }
        let headless = headless?;
        // A reverse callback cannot wait on a Workbench exchange that might be
        // waiting on Beichen. Report contention without retiring either worker.
        let mut inner = self.inner.try_lock().map_err(|_| CONTROL_BUSY)?;
        let active = inner.active.as_mut().filter(|row| row.person_id == *person &&
            row.manager.snapshot().phase == ProcessPhase::Running).ok_or(CONTROL_DENIED)?;
        drain_beichen_control(active);
        if active.beichen_control.is_some() {
            return Err(CONTROL_BUSY);
        }
        let witness = active.manager.worker_generation_witness();
        if !current() || !witness.is_current() {
            return Err(CONTROL_DENIED);
        }
        let trace = crate::ipc::fresh_trace()?;
        let deadline = Instant::now() + CONTROL_BUDGET;
        let request = if let Some(task) = &headless {
            // This submits to the existing owner port, so recheck before the
            // pipe write; no management grant is passed to the Beichen caller.
            if !control_effect_approval_is_current(approval, &core_authorizer) {
                return Err(CONTROL_APPROVAL_REQUIRED);
            }
            if !current() || !witness.is_current() { return Err(CONTROL_DENIED); }
            if !task.matches_runtime(&active.task_runtime_instance_ref()) { return Err(headless_task::RESTARTED); }
            active.manager.submit_beichen_workbench_task_control(task.operation, trace, task.payload.clone())
                .map_err(|_| CONTROL_UNKNOWN)?
        } else {
            let mut input = serde_json::json!({
                "owner_person_id": person, "subject_id": scope.native.native_principal_id,
                "workspace_id": scope.native.personal_workspace_id, "identity_epoch": scope.epoch,
                "beichen_session": beichen_session, "command": command, "local_owner_access": true,
            });
            if let Some(approval) = approval {
                input["delete_approval"] = serde_json::json!(approval);
            }
            if let Some(approval) = card_approval {
                input["card_approval"] = serde_json::json!(approval);
            }
            if let Some(write_access) = card_write_access {
                input["card_write_access"] = serde_json::json!(write_access);
            }
            active.manager.submit_beichen_conversation_control(trace, input).map_err(|_| CONTROL_DENIED)?
        };
        let parent = active.manager.library_request_parent(&request)
            .map_err(|_| if headless.is_some() { CONTROL_UNKNOWN } else { CONTROL_DENIED })?.to_owned();
        let mut pending = PendingBeichenControl {
            request, parent, open: Arc::new(AtomicBool::new(true)), deadline, waiting: true,
        };
        let open = Arc::clone(&pending.open);
        let gate_parent = pending.parent.clone();
        let gate_app = app.clone();
        let gate_scope = scope.clone();
        let gate_witness = witness.clone();
        let gate_origin = beichen_worker.clone();
        let gate_authority = origin.clone();
        let gate_cancelled = Arc::clone(&cancelled);
        let current_approval = approval.or(card_approval);
        let registered = headless.is_some() || active.manager.register_background_host_request_handler(pending.parent.clone(), move |request| {
                if exact_callback(request, &gate_parent, CONTROL_CURRENT) && open.load(Ordering::Acquire)
                    && !gate_cancelled.load(Ordering::Acquire) && Instant::now() < deadline
                    && gate_origin.is_current() && gate_witness.is_current()
                    && local_control_owner_is_current(&gate_app, &gate_scope)
                    && gate_authority.effect_is_current(&gate_app, &gate_scope)
                    && control_effect_approval_is_current(current_approval, &core_authorizer)
                    && open.load(Ordering::Acquire) && Instant::now() < deadline
                {
                    Ok(serde_json::json!({"current":true}))
                } else {
                    Err(CONTROL_DENIED.to_owned())
                }
            }).is_ok();
        if !registered {
            seal_beichen_control(active, &pending);
            pending.waiting = false;
        }
        let parent = pending.parent.clone();
        let caller_open = Arc::clone(&pending.open);
        active.beichen_control = Some(pending);
        drop(inner);
        while registered && Instant::now() < deadline && current() && witness.is_current() {
            if let Ok(mut inner) = self.inner.try_observe_lock() {
                let Some(active) = inner.active.as_mut().filter(|row| row.person_id == *person) else { break; };
                let is_this = active.beichen_control.as_ref().is_some_and(|value| value.parent == parent);
                if !is_this || !witness.is_current() {
                    break;
                }
                let mut pending = active.beichen_control.take().expect("checked pending control");
                match active.manager.poll_library_request(&pending.request) {
                    Ok(Some(result)) if current() && witness.is_current() => {
                        active.manager.unregister_background_host_request_handler(&pending.parent);
                        return match &headless {
                            Some(task) => task.project(&result).ok_or(CONTROL_UNKNOWN),
                            None => Ok(result),
                        };
                    }
                    Ok(None) => active.beichen_control = Some(pending),
                    Err(error) if headless.is_some() && error.failure_code() == Some("llm.workbench.request_invalid")
                        && current() && witness.is_current() => return Err(headless_task::INVALID),
                    _ => {
                        seal_beichen_control(active, &pending);
                        pending.waiting = false;
                        if active.manager.library_request_parent(&pending.request).is_ok() {
                            active.beichen_control = Some(pending);
                        }
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        caller_open.store(false, Ordering::Release);
        Err(CONTROL_UNKNOWN)
    }

    fn beichen_reload_receipt(&self, scope: &AuthenticatedInterconnectScope, session: &str, operation: &str)
        -> Result<serde_json::Value, &'static str>
    {
        // Never wait behind the restart that this operation is observing.
        let inner = self.inner.try_observe_lock().ok();
        let mut records = self.beichen_reloads.lock().map_err(|_| CONTROL_DENIED)?;
        let Some(record) = records.iter_mut().find(|record| record.matches(scope, session, operation)) else {
            return Ok(serde_json::json!({"status":"observed", "reload":null}));
        };
        record.observe(inner.as_deref().and_then(|inner| ready_reload_generation(inner, scope)));
        Ok(record.reply())
    }

    fn schedule_beichen_reload(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        origin: &ManagedSidecarRuntimeWitness, cancelled: Arc<AtomicBool>, session: &str, operation: String,
        core_current: impl Fn() -> bool + Send + 'static,
    ) -> Result<serde_json::Value, &'static str> {
        let inner = self.inner.try_lock();
        let mut records = self.beichen_reloads.lock().map_err(|_| CONTROL_DENIED)?;
        for record in records.iter_mut() {
            let generation = inner.as_deref().ok().and_then(|inner| ready_reload_generation(inner, &record.scope));
            record.observe(generation);
        }
        let previous = inner.as_deref().map_err(|_| CONTROL_BUSY).and_then(|inner| inner.active.as_ref()
            .filter(|active| active.person_id == scope.native.owner_person_id && active.manager.snapshot().phase == ProcessPhase::Running)
            .map(|active| active.manager.worker_generation_witness()).filter(ManagedSidecarRuntimeWitness::is_current)
            .ok_or(CONTROL_DENIED));
        if let ReloadReservation::Replay(reply) = reserve_reload(&mut records, scope, session, &operation,
                previous.as_ref().map(|_| ()).map_err(|code| *code))? {
            return Ok(reply);
        }
        let previous = previous?;
        drop(inner);
        let (worker_app, worker_scope, origin, worker_session, worker_operation) = (
            app.clone(), scope.clone(), origin.clone(), session.to_owned(), operation.clone());
        // Workbench can call back into the Beichen manager during startup.
        // Do not stop/start or wait in the Beichen host request handler.
        let start = std::thread::Builder::new().name("beichen-workbench-reload".into()).spawn(move || {
            let state = worker_app.state::<DesktopLlmWorkbenchState>();
            let result = state.restart_beichen_workbench(&worker_app, &worker_scope, &previous,
                || origin.is_current() && !cancelled.load(Ordering::Acquire) && core_current());
            if let Ok(mut records) = state.beichen_reloads.lock()
                && let Some(record) = records.iter_mut().find(|record|
                    record.matches(&worker_scope, &worker_session, &worker_operation))
            {
                record.state = result;
            }
        });
        if start.is_err() {
            records.pop_back();
            return Err(CONTROL_DENIED);
        }
        Ok(serde_json::json!({"status":"observed", "reload":{"state":"pending", "operation_id":operation}}))
    }

    fn restart_beichen_workbench(&self, app: &AppHandle, scope: &AuthenticatedInterconnectScope,
        previous: &ManagedSidecarRuntimeWitness, before_stop: impl FnOnce() -> bool,
    ) -> ReloadState {
        let Ok(mut inner) = self.inner.lock() else { return ReloadState::Rejected(CONTROL_DENIED); };
        let owner_current = || !self.is_shutting_down() && local_control_owner_is_current(app, scope);
        if !owner_current() { return ReloadState::Rejected(RELOAD_OWNER_CHANGED); }
        let Some(active) = inner.active.as_mut().filter(|active| active.person_id == scope.native.owner_person_id
                && active.manager.snapshot().phase == ProcessPhase::Running
                && active.manager.worker_generation() == previous.worker_generation() && previous.is_current()) else {
            return ReloadState::Rejected(RELOAD_GENERATION_LOST);
        };
        if !before_stop() { return ReloadState::Rejected(CONTROL_APPROVAL_REQUIRED); }
        if !owner_current() { return ReloadState::Rejected(RELOAD_OWNER_CHANGED); }
        if !previous.is_current() { return ReloadState::Rejected(RELOAD_GENERATION_LOST); }
        close_schedule_authority(active);
        interrupt_all_job_exchanges(&self.active_job_exchanges);
        interrupt_all_run_exchanges(&self.active_run_exchanges);
        self.release_browser_service_owners();
        self.publish_readiness(None);
        let result = active.manager.stop(StopReason::UserRequest).map_err(|error| map_error(&error))
            .and_then(|_| if active.manager.snapshot().phase == ProcessPhase::Stopped { Ok(()) }
                else { Err("llm.workbench.shutdown_failed") })
            .and_then(|_| if owner_current() { Ok(()) } else { Err(RELOAD_OWNER_CHANGED) })
            .and_then(|_| active.manager.start().map_err(|error| map_error(&error)))
            .and_then(|_| self.bind_worker_services(active));
        let outcome = match result {
            Ok(()) if active.manager.snapshot().phase == ProcessPhase::Running => ReloadState::Ready,
            Ok(()) => ReloadState::Observing(active.manager.worker_generation_witness()),
            Err(code) => ReloadState::Failed(code),
        };
        inner.diagnostic_code = result.err();
        self.publish_readiness(inner.active.as_ref());
        outcome
    }

    pub(crate) fn native_conversation_request(
        &self, person_id: &str, trace: TraceContext, payload: serde_json::Value,
    ) -> Result<serde_json::Value, &'static str> {
        self.standard_request(person_id, "host.conversation.invoke", trace, payload)
    }

    pub(super) fn register_conversation_route(
        &self, routes: &mut FixedHostRoutes<'_>, person_id: &str,
    ) -> Result<(), &'static str> {
        let app = self.browser_service_app.lock()
            .map_err(|_| "conversation.framework.host_unavailable")?
            .clone().ok_or("conversation.framework.host_unavailable")?;
        let owner = person_id.to_owned();
        let witness = routes.manager.worker_generation_witness();
        let availability_owner = owner.clone();
        let availability_app = app.clone();
        let availability_witness = witness.clone();
        routes.ordinary(SEQUENCE_CONTROL_ACCESS, move |request| {
            if request.parent_request_id != SEQUENCE_CONTROL_ACCESS || request.operation != SEQUENCE_CONTROL_ACCESS {
                return Err(CONTROL_DENIED.to_owned());
            }
            let value = request.payload.as_object().ok_or(CONTROL_DENIED)?;
            let resource = value.get("resource").and_then(serde_json::Value::as_str).ok_or(CONTROL_DENIED)?;
            let conversation: crate::browser_service::ConversationBrowserScope = serde_json::from_value(
                value.get("scope").ok_or(CONTROL_DENIED)?.clone(),
            ).map_err(|_| CONTROL_DENIED)?;
            if value.len() != 2 || !matches!(resource, "schedule" | "guide" | "conversation")
                || conversation.owner_person_id() != availability_owner || !availability_witness.is_current() {
                return Err(CONTROL_DENIED.to_owned());
            }
            let identity = availability_app.state::<DesktopIdentityState>();
            conversation.check_live(&identity)?;
            let mut scope = value["scope"].as_object().cloned().ok_or(CONTROL_DENIED)?;
            scope.insert("workbench_worker".to_owned(), serde_json::json!(
                format!("{}:{}", availability_owner, availability_witness.worker_generation())));
            let payload = serde_json::json!({"workbench_control":{"scope":scope, "resource":resource}});
            let resource_label = match resource {
                "schedule" => "control.schedule", "guide" => "control.guide",
                "conversation" => "control.conversation", _ => return Err(CONTROL_DENIED.to_owned()),
            };
            read_sequence_catalog(&availability_app, &availability_owner, resource_label, &request.gateway_request_id,
                Duration::from_millis(650), payload, || conversation.check_live(&identity).is_ok()
                    && availability_witness.is_current()).map_err(|_| CONTROL_DENIED.to_owned())
        }).map_err(|_| CONTROL_DENIED)?;
        for route in [
            crate::conversation_workbench::PROJECT_ARCHIVE_DIALOG_ROUTE,
            crate::conversation_workbench::ATTACHMENT_PICKER_ROUTE,
            crate::conversation_workbench::NATIVE_DIALOG_ROUTE,
        ] {
            let app = app.clone();
            let owner = owner.clone();
            let witness = witness.clone();
            routes.conversation(route, move |request| {
                crate::conversation_workbench::dispatch_native_callback(&app, &owner, &witness, request)
            }).map_err(|_| "conversation.framework.host_unavailable")?;
        }
        routes.ordinary(
            crate::conversation_workbench::NATIVE_ROUTE,
            move |request| crate::conversation_workbench::dispatch_native_callback(&app, &owner, &witness, request),
        ).map_err(|_| "conversation.framework.host_unavailable")
    }

    /// Server-side transport only. Never called by a renderer command, and
    /// never waits behind a foreground Workbench request.
    pub(crate) fn poll_conversation_schedules(&self, app: &AppHandle) {
        let scope = app.state::<DesktopIdentityState>().try_authenticated_interconnect_scope().ok().flatten();
        let Ok(mut inner) = self.inner.try_observe_lock() else { return; };
        let Some(active) = inner.active.as_mut() else { return; };
        drain_beichen_control(active);
        let current_scope = scope.filter(|scope| scope.native.owner_person_id == active.person_id
            && !self.is_shutting_down());
        let witness = active.manager.worker_generation_witness();
        let running = witness.is_current() && active.manager.snapshot().phase == ProcessPhase::Running;

        if let Some(mut pending) = active.schedule_poll.take() {
            let same_worker = pending.gate.worker.witness.is_current();
            let current = current_scope.as_ref().is_some_and(|scope| scope_matches(&pending.gate.worker.scope, scope));
            if !same_worker || !running || !current || Instant::now() >= pending.gate.deadline {
                seal_schedule_poll(active, &mut pending);
            }
            if same_worker {
                service_schedule_poll(active, pending);
                // Yield the rest of this tick to foreground work after a wait.
                return;
            }
        }

        if !running || current_scope.is_none() {
            close_schedule_effect_route(active);
            return;
        }
        let Some(scope) = current_scope else { return; };
        let worker = ScheduleWorkerScope { scope, witness };
        if !worker.current(app) || register_schedule_effect_route(active, app, &worker).is_err() {
            return;
        }
        let Ok(trace) = crate::ipc::random_hex(16).and_then(|id| {
            TraceContext::root(id, crate::ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")
        }) else { return; };

        let gate = Arc::new(PendingScheduleGate {
            worker, deadline: Instant::now() + SCHEDULE_POLL_BUDGET, closed: AtomicBool::new(false),
        });
        let scope = &gate.worker.scope;
        let Ok(request) = active.manager.submit_conversation_schedule_poll(trace,
            &scope.native.owner_person_id, &scope.native.native_principal_id,
            &scope.native.personal_workspace_id, &scope.epoch,
        ) else { return; };
        let Ok(parent) = active.manager.library_request_parent(&request).map(str::to_owned) else { return; };
        let mut pending = PendingSchedulePoll { request, parent, gate, cancel_sent: false };
        let challenge = Arc::clone(&pending.gate);
        let challenge_app = app.clone();
        let challenge_parent = pending.parent.clone();
        if active.manager.register_background_host_request_handler(pending.parent.clone(),
            move |request| challenge.authorize(&challenge_app, &challenge_parent, request),
        ).is_err() {
            seal_schedule_poll(active, &mut pending);
        }
        service_schedule_poll(active, pending);
    }
}

fn seal_beichen_control(active: &mut ActiveLlmWorkbench, pending: &PendingBeichenControl) {
    pending.open.store(false, Ordering::Release);
    active.manager.unregister_background_host_request_handler(&pending.parent);
    let _ = active.manager.cancel_beichen_conversation_control(&pending.request);
}

fn drain_beichen_control(active: &mut ActiveLlmWorkbench) {
    let Some(mut pending) = active.beichen_control.take() else { return; };
    if pending.waiting && pending.open.load(Ordering::Acquire) && Instant::now() < pending.deadline {
        active.beichen_control = Some(pending);
        return;
    }
    if pending.waiting {
        seal_beichen_control(active, &pending);
        pending.waiting = false;
    }
    if active.manager.library_request_parent(&pending.request).is_ok() {
        let _ = active.manager.poll_library_request(&pending.request);
        if active.manager.library_request_parent(&pending.request).is_ok() {
            active.beichen_control = Some(pending);
        }
    }
}

fn seal_schedule_poll(active: &mut ActiveLlmWorkbench, pending: &mut PendingSchedulePoll) {
    pending.gate.closed.store(true, Ordering::Release);
    active.manager.unregister_background_host_request_handler(&pending.parent);
    if pending.gate.worker.witness.is_current() && !pending.cancel_sent {
        let _ = active.manager.cancel_conversation_schedule_poll(&pending.request);
        pending.cancel_sent = true;
    }
}

fn service_schedule_poll(active: &mut ActiveLlmWorkbench, mut pending: PendingSchedulePoll) {
    let result = active.manager.poll_library_request(&pending.request);
    // A timeout/API error does not release the slot. Only the original
    // terminal reply or retirement of the worker's protocol can do that.
    if active.manager.library_request_parent(&pending.request).is_ok() {
        if result.is_err() {
            seal_schedule_poll(active, &mut pending);
        }
        active.schedule_poll = Some(pending);
    } else {
        active.manager.unregister_background_host_request_handler(&pending.parent);
    }
}

fn close_schedule_effect_route(active: &mut ActiveLlmWorkbench) {
    if active.schedule_effect_route.take().is_some() {
        active.manager.unregister_background_host_request_handler(SCHEDULE_EFFECT_ROUTE);
    }
}

fn register_schedule_effect_route(
    active: &mut ActiveLlmWorkbench, app: &AppHandle, worker: &ScheduleWorkerScope,
) -> Result<(), ManagedSidecarError> {
    if active.schedule_effect_route.as_ref().is_some_and(|route| {
        route.worker.witness.is_current() && scope_matches(&route.worker.scope, &worker.scope)
    }) {
        return Ok(());
    }
    close_schedule_effect_route(active);
    let route = ScheduleEffectRoute { worker: worker.clone(), open: Arc::new(AtomicBool::new(true)) };
    let current = route.worker.clone();
    let open = Arc::clone(&route.open);
    let effect_app = app.clone();
    active.manager.register_background_host_request_handler(SCHEDULE_EFFECT_ROUTE, move |request| {
        if exact_callback(request, SCHEDULE_EFFECT_ROUTE, SCHEDULE_EFFECT_CURRENT)
            && open.load(Ordering::Acquire) && current.current(&effect_app)
            && open.load(Ordering::Acquire)
        {
            Ok(serde_json::json!({"current": true}))
        } else {
            Err(SCHEDULE_SCOPE_DENIED.into())
        }
    })?;
    active.schedule_effect_route = Some(route);
    Ok(())
}

pub(super) fn close_schedule_authority(active: &mut ActiveLlmWorkbench) {
    if let Some(mut pending) = active.beichen_control.take() {
        if pending.waiting {
            seal_beichen_control(active, &pending);
            pending.waiting = false;
        }
        active.beichen_control = Some(pending);
    }
    if let Some(mut pending) = active.schedule_poll.take() {
        seal_schedule_poll(active, &mut pending);
        active.schedule_poll = Some(pending);
    }
    close_schedule_effect_route(active);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_availability_waits_only_for_unadmitted_busy_reads() {
        use yichen_managed_sidecar::ManagedSidecarSequenceError::*;
        let budget = Duration::from_secs(1);
        for terminal in [Ok(serde_json::json!({"state":"current","revision":7})),
                         Ok(serde_json::json!({"state":"unavailable"})),
                         Err(OutcomeUnknown), Err(Unavailable), Err(InvalidRequest)] {
            let mut budgets = Vec::new();
            let deadline = Instant::now() + budget;
            let observed = read_control_availability(deadline, deadline, |remaining| {
                budgets.push(remaining);
                if budgets.len() == 1 { Err(Busy) } else {
                    assert_eq!(budgets.len(), 2);
                    terminal.clone()
                }
            });
            assert_eq!(observed, terminal);
            assert!(budgets[1] < budgets[0] && budgets[0] <= budget);
        }
        let expired = Instant::now();
        assert_eq!(read_control_availability(expired, expired, |_| panic!("expired read")), Err(Busy));
        let started = Instant::now();
        let mut attempts = 0;
        assert_eq!(read_control_availability(started + budget, started, |_| {
            attempts += 1;
            Err(Busy)
        }), Err(Busy));
        assert_eq!(attempts, 1, "the full first read budget does not extend pre-admission retries");
    }

    #[test]
    fn beichen_control_accepts_only_fixed_actions_and_has_no_identity_input() {
        let mut command = serde_json::json!({"action":"status", "arguments":{}, "operation_id":"a".repeat(32)});
        assert!(parse_control_command(command.clone()).is_ok());
        command["owner_person_id"] = serde_json::json!("other");
        assert!(parse_control_command(command.clone()).is_err());
        command.as_object_mut().unwrap().remove("owner_person_id");
        command["local_owner_access"] = serde_json::json!(true);
        assert!(parse_control_command(command.clone()).is_err());
        command.as_object_mut().unwrap().remove("local_owner_access");
        command["approval"] = serde_json::json!("beichen_core");
        assert!(parse_control_command(command.clone()).is_err());
        command.as_object_mut().unwrap().remove("approval");
        command["action"] = serde_json::json!("llm.control.apply");
        assert!(parse_control_command(command).is_err());
        for operation in [BEICHEN_CONTROL_GATEWAY, CONTROL_CURRENT, SEQUENCE_CONTROL_ACCESS] {
            yichen_contracts::SidecarOutboundFrame::HostRequest(SidecarHostRequest {
                protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
                parent_request_id: "beichen-control-fixture".into(), gateway_request_id: "control-fixture".into(),
                operation: operation.into(), payload: serde_json::json!({}),
            }).validate().unwrap();
        }
    }

    #[test]
    fn beichen_enhanced_control_preserves_owner_reads_and_requires_local_operator_for_new_writes() {
        use serde_json::json;
        for (action, arguments, requires_operator) in [
            ("cards", json!({}), false),
            ("progress", json!({}), false),
            ("queue_list", json!({}), false),
            ("receipt", json!({"action":"answer", "operation_id":"b".repeat(32)}), false),
            ("decide", json!({"decision":"approve"}), true),
            ("answer", json!({"option_id":"a"}), true),
            ("queue_update", json!({"text":"change"}), true),
            ("queue_remove", json!({}), true),
            ("queue_reorder", json!({}), true),
            ("send", json!({"text":"old call"}), false),
            ("queue", json!({"text":"old call"}), false),
            ("resume_queue", json!({"expected_revision":1}), false),
            ("send", json!({"attachment_ids":["b".repeat(32)]}), true),
            ("queue", json!({"attachment_ids":["b".repeat(32)]}), true),
            ("resume_queue", json!({"expected_turn_id":"b".repeat(32), "expected_turn_epoch":"c".repeat(32)}), true),
        ] {
            let wire = json!({"action":action, "arguments":arguments, "operation_id":"a".repeat(32)});
            let command = parse_control_command(wire.clone()).expect("fixed private Beichen verb");
            assert_eq!(serde_json::to_value(&command).unwrap(), wire, "{action}");
            assert_eq!(command.require_local_operator(false),
                if requires_operator { Err(CONTROL_DENIED) } else { Ok(()) }, "{action}");
            assert!(command.require_local_operator(true).is_ok(), "{action}");
            assert!(command.action.headless_task().is_none(), "{action}");
            assert!(!command.action.requires_approval(), "{action}");
        }
    }

    #[test]
    fn beichen_card_authority_is_native_software_only_and_rechecks_revocation() {
        use serde_json::json;
        use BeichenControlAction::*;
        use BeichenControlApproval::*;

        let core_enabled = AtomicBool::new(true);
        let authorize = |role, reload: bool| {
            assert_eq!(role, BeichenCore);
            assert!(!reload);
            core_enabled.load(Ordering::Acquire)
        };
        let unused = |_, _| panic!("a non-operator or unrelated action has no card elevation");
        assert_eq!(Cards.card_authority(false, unused), (Some(false), None));
        assert_eq!(Decide.card_authority(false, unused), (None, None));
        assert_eq!(Answer.card_authority(true, unused), (None, None));
        assert_eq!(Delete.card_authority(true, unused), (None, None));
        assert_eq!(Cards.card_authority(true, &authorize), (Some(true), Some(BeichenCore)));
        let (_, proof) = Decide.card_authority(true, &authorize);
        assert_eq!(proof, Some(BeichenCore));
        assert!(control_effect_approval_is_current(proof, &authorize));
        core_enabled.store(false, Ordering::Release);
        assert!(!control_effect_approval_is_current(proof, &authorize));
        assert_eq!(Cards.card_authority(true, &authorize), (Some(true), None));
        assert_eq!(Decide.card_authority(true, &authorize), (None, None));
        assert!(control_effect_approval_is_current(None, unused));

        for (key, value) in [("card_approval", json!("beichen_core")), ("card_write_access", json!(true))] {
            let mut wire = json!({"action":"cards", "arguments":{}, "operation_id":"a".repeat(32)});
            wire[key] = value.clone();
            assert!(parse_control_command(wire.clone()).is_err());
            wire.as_object_mut().unwrap().remove(key);
            wire["arguments"][key] = value;
            assert!(parse_control_command(wire).is_err());
        }
        let mut wire = json!({"action":"decide", "arguments":{}, "operation_id":"a".repeat(32), "approval":"human_core"});
        assert!(parse_control_command(wire.clone()).is_err());
        wire["action"] = json!("delete");
        assert_eq!(parse_control_command(wire).unwrap().approval, Some(HumanCore));
    }

    #[test]
    fn beichen_autonomous_control_only_admits_active_conversation_actions() {
        use serde_json::json;

        let make = |action, arguments| parse_control_command(json!({
            "action": action, "arguments": arguments, "operation_id": "a".repeat(32),
        })).unwrap();
        for action in ["targets", "projects", "create", "status", "history", "agents", "send", "queue",
            "steer", "resume_queue", "stop", "receipt", "cards", "decide", "answer", "progress", "queue_list",
            "queue_update", "queue_remove", "queue_reorder"]
        {
            assert!(make(action, json!({})).admits_autonomous(), "{action}");
        }
        for action in ["delete", "reload", "sidebar_show", "sidebar_hide", "sidebar_preview", "presentation_receipt",
            "draft_read", "draft_edit", "draft_patch", "draft_clear", "draft_send", "task_list", "task_get", "task_cancel",
            "task_logs", "schedule_list", "schedule_get", "schedule_create", "schedule_update", "schedule_set_enabled",
            "schedule_remove", "schedule_receipt"]
        {
            assert!(!make(action, json!({})).admits_autonomous(), "{action}");
        }
        assert!(!make("reload_receipt", json!({"operation_id":"a".repeat(32)})).admits_autonomous());
        assert!(make("send", json!({"attachment_ids":["a".repeat(32)]})).admits_autonomous());
        assert!(make("resume_queue", json!({"expected_turn_id":"a".repeat(32),
            "expected_turn_epoch":"b".repeat(32)})).admits_autonomous());
    }

    #[test]
    fn beichen_reload_observation_requires_the_original_exact_id() {
        let mut command = serde_json::json!({"action":"reload_receipt", "arguments":{"operation_id":"a".repeat(32)},
            "operation_id":"b".repeat(32)});
        assert!(parse_control_command(command.clone()).is_ok());
        command["arguments"]["operation_id"] = serde_json::json!("recent");
        assert!(parse_control_command(command.clone()).is_err());
        command["action"] = serde_json::json!("reload");
        assert!(parse_control_command(command.clone()).is_err());
        command["arguments"] = serde_json::json!({});
        command["approval"] = serde_json::json!("human_core");
        assert!(parse_control_command(command.clone()).is_ok());
        command["approval"] = serde_json::json!(true);
        assert!(parse_control_command(command).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn beichen_reload_replays_busy_and_tracks_exact_managed_successor() {
        use crate::auth::AuthenticatedNativeIdentityContext;
        use crate::llm_workbench::NativeSessionFixture;
        use yichen_identity::{IdentityProfileService, PersonId};

        let boundary = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.validation/native-session-fixtures");
        let fixture_root = boundary.join(crate::ipc::random_hex(12).unwrap());
        let identities = fixture_root.join("identities");
        let workspaces = fixture_root.join("workspaces");
        let person = PersonId::parse("a".repeat(64)).unwrap();
        let identity = identities.join(person.as_str());
        std::fs::create_dir_all(&identity).unwrap();
        std::fs::create_dir(&workspaces).unwrap();
        // A disposable profile shape lets this fixture exercise the receipt scope
        // without provisioning an account or requiring a filesystem hard link.
        let fixture_profile = identity.join("profile.json");
        let shape = serde_json::json!({"schema_version": 1, "person_id": person.as_str(),
            "personal_workspace_id": "b".repeat(32), "workspace_database_key": "c".repeat(32)});
        std::fs::write(&fixture_profile, serde_json::to_vec(&shape).unwrap()).unwrap();
        let profile = IdentityProfileService::new().open_or_create_provisioned(&identities, &workspaces, &person).unwrap();
        let scope = AuthenticatedInterconnectScope {
            epoch: "fixture-login".into(),
            native: AuthenticatedNativeIdentityContext {
                owner_person_id: person.as_str().into(), native_principal_id: "fixture-principal".into(),
                device_id: "fixture-device".into(), account_name: "fixture-account".into(), display_name: "Fixture".into(),
                personal_workspace_id: profile.profile().personal_workspace_id().into(),
            },
            profile: profile.profile().clone(), identity_public_key: String::new(), device_public_key: String::new(),
        };
        profile.rollback().unwrap();
        std::fs::remove_file(fixture_profile).unwrap();
        std::fs::remove_dir(identity).unwrap();
        std::fs::remove_dir(identities).unwrap();
        std::fs::remove_dir(workspaces).unwrap();
        std::fs::remove_dir(fixture_root).unwrap();

        let session = "fixture-beichen-session";
        let operation = "a".repeat(32);
        let other_operation = "b".repeat(32);
        let mut worker = NativeSessionFixture::start(&scope);
        let mut records = VecDeque::new();
        let old = worker.running_worker();
        assert!(matches!(reserve_reload(&mut records, &scope, session, &operation, Ok(())), Ok(ReloadReservation::Start)));
        assert!(matches!(reserve_reload(&mut records, &scope, session, &other_operation, Ok(())), Err(CONTROL_BUSY)));
        assert!(matches!(reserve_reload(&mut records, &scope, session, &operation, Err(CONTROL_BUSY)),
            Ok(ReloadReservation::Replay(reply)) if reply["reload"]["state"] == "pending"));
        assert_eq!(records.len(), 1);

        worker.restart();
        let successor = worker.running_worker();
        assert!(!old.is_current());
        assert!(successor.is_current());
        let record = records.front_mut().unwrap();
        record.state = ReloadState::Observing(successor.clone());
        record.observe(Some(old.worker_generation()));
        assert_eq!(record.reply()["reload"]["state"], "pending");
        record.observe(Some(successor.worker_generation()));
        assert_eq!(record.reply()["reload"]["state"], "ready");
        assert!(matches!(reserve_reload(&mut records, &scope, session, &operation, Ok(())),
            Ok(ReloadReservation::Replay(reply)) if reply["reload"]["state"] == "ready"));
        assert_eq!(worker.running_worker().worker_generation(), successor.worker_generation());

        let mut replaced = scope.clone();
        replaced.epoch = "replacement-login".into();
        assert!(!records[0].matches(&replaced, session, &operation));
        assert!(!records[0].matches(&scope, "unrelated-beichen-session", &operation));
        assert!(matches!(reserve_reload(&mut records, &scope, session, &other_operation, Ok(())), Ok(ReloadReservation::Start)));
        let record = records.back_mut().unwrap();
        record.state = ReloadState::Observing(successor.clone());
        worker.stop();
        record.observe(None);
        assert_eq!(record.reply()["reload"]["state"], "failed");
        assert_eq!(record.reply()["reload"]["code"], RELOAD_GENERATION_LOST);
    }

    #[test]
    fn schedule_callback_accepts_only_empty_payload_for_original_parent() {
        let mut frame = SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "schedule-poll-test".to_owned(),
            gateway_request_id: "gateway-test".to_owned(),
            operation: SCHEDULE_AUTHORIZE.to_owned(),
            payload: serde_json::json!({}),
        };
        assert!(exact_callback(&frame, "schedule-poll-test", SCHEDULE_AUTHORIZE));
        assert!(!exact_callback(&frame, "another-request", SCHEDULE_AUTHORIZE));
        assert!(!exact_callback(&frame, SCHEDULE_EFFECT_ROUTE, SCHEDULE_EFFECT_CURRENT));
        frame.payload = serde_json::json!({"parent_request_id": "schedule-poll-test"});
        assert!(!exact_callback(&frame, "schedule-poll-test", SCHEDULE_AUTHORIZE));
        frame.payload = serde_json::Value::Null;
        assert!(!exact_callback(&frame, "schedule-poll-test", SCHEDULE_AUTHORIZE));
    }
}
