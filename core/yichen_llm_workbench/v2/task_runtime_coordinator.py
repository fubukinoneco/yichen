"""One process-local task loop and one business journal per root task.

The coordinator never reads a journal to decide the next operation. Provider
completion, child delivery, consultation and cancellation wake parked turns;
an idle task holds no ready worker. Only adapters perform physical effects.
"""
from __future__ import annotations

from concurrent.futures import Future
from dataclasses import dataclass, field, replace
from datetime import datetime, timedelta, timezone
from enum import Enum
from threading import Condition, Event, RLock
import json
import time
from typing import TYPE_CHECKING, Any
from uuid import uuid4

from ..contracts import INTERNAL_NATIVE_TOOL_STATE_KEY, JobRequest, Operation
from .agents.scheduler import ReadyTurnScheduler
from .budget import (
    BudgetLimitVector, BudgetMode, BudgetPolicySnapshot, ReservationKind, SettlementDisposition,
)
from .business_journal import BusinessJournal, JournalError, RetentionProtection
from .contracts import (
    AgentExecutionOwner, ArtifactRef, BudgetVector, TaskLifecycleState, TaskPhase,
    TerminalDisposition, canonical_json_bytes, canonical_sha256,
    _thaw_json_containers,
)
from .context_contracts import estimate_provider_neutral_context_tokens_from_size
from .managed_provider_wire import (
    ModelFacingAssistantTurn, ModelFacingChildAllocations, ModelFacingChildAssignment, ModelFacingChildResult,
    ModelFacingConsultationResolution, ModelFacingTaskState, ModelFacingToolResult,
    ManagedProviderWireError,
    build_current_task_wire,
)
from .measurements import MeasuredBudgetVector, FRAMEWORK_BUDGET_DIMENSIONS
from .provider_media import MaterializedProviderInputs, ProviderInputMaterializationError
from .prompting import task_compaction_system_instruction
from .standard_port_contracts import StandardTaskDisplaySnapshot, StandardTaskSubmitRequest, StandardTerminalErrorProjection
from .task_runtime_protocol import CurrentChildResult, accept_current_proposal, current_protocol_feedback
from .task_runtime_provider import current_provider_failure_code
from .task_tool_images import ToolImageFollowup, prepare_tool_image_followup
from .task_runtime_budget import (
    BudgetEffectKind, RuntimeBudgetState,
    ensure_runtime_capacity, dispatch_runtime_budget, reserve_runtime_budget,
    settle_runtime_budget,
    runtime_child_capacity, current_child_tranche_limits,
    current_provider_reservation,
    grant_runtime_child_reply,
)
from .task_runtime_state import (
    RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeAttemptToken, RuntimeDataRef, RuntimeStateConflict, RuntimeTaskOwner,
    RuntimeTaskRegistry, RuntimeTaskStatus, RuntimeTaskUpdate, RuntimeTaskVersion, RuntimeValueRef,
)
from .tools.registry import TaskToolEnvelope
from .timing_diagnostics import timing_span
from .task_runtime_admission import (
    CurrentRootAdmission, CurrentTaskAdmissionUnavailable, read_root_admission,
    root_admission_identity,
)

if TYPE_CHECKING:
    from .agent_runtime.effects import InteractiveEffectPort


class CurrentTaskError(RuntimeError):
    pass


class IdempotencyConflictError(CurrentTaskError):
    pass


class CurrentTaskCancelled(CurrentTaskError):
    pass


class CurrentBudgetExhausted(CurrentTaskError):
    def __init__(self, message: str, *, diagnostic: dict[str, str | list[str]] | None = None):
        super().__init__(message)
        self.diagnostic = diagnostic


class _CurrentProviderFailureStage(str, Enum):
    SUBMIT = "provider_submit"
    WAIT = "provider_wait"
    TERMINAL = "provider_terminal"
    RESPONSE = "provider_response"


class _CurrentProviderFailure(CurrentTaskError):
    def __init__(self, token, stage: _CurrentProviderFailureStage, error=None):
        self.code = current_provider_failure_code(error) or {
            _CurrentProviderFailureStage.SUBMIT: "provider_submit_failed",
            _CurrentProviderFailureStage.WAIT: "provider_wait_failed",
            _CurrentProviderFailureStage.TERMINAL: "provider_failed",
            _CurrentProviderFailureStage.RESPONSE: "provider_response_text_missing",
        }[stage]
        self.stage = stage
        self.tool_arguments_rejected = False
        self.execution_id, self.attempt_id = token.execution_id, token.attempt_id
        super().__init__(f"{self.code}; stage={stage.value}; "
            f"execution_id={self.execution_id}; attempt_id={self.attempt_id}")

    def diagnostic(self):
        return {"code": self.code, "stage": self.stage.value,
            "execution_id": self.execution_id, "attempt_id": self.attempt_id}


@dataclass(frozen=True, slots=True)
class CurrentTaskSpec:
    execution_id: str
    root_execution_id: str
    parent_execution_id: str | None
    caller: Any
    request: StandardTaskSubmitRequest
    display: StandardTaskDisplaySnapshot
    state: ModelFacingTaskState
    route: dict[str, str]
    parameters: dict[str, Any]
    budget_policy: BudgetPolicySnapshot
    envelope: TaskToolEnvelope
    agent_owner: AgentExecutionOwner
    context_limit_tokens: int
    media_asset_ids: tuple[str, ...] = ()
    materialized_inputs: MaterializedProviderInputs | None = None
    maximum_children: int = 0
    child_tranche: BudgetVector | None = None
    tool_attachment_metadata: Any = None
    plugin_plan: Any = field(default=None, repr=False, compare=False)
    installed_sequence_skill: Any = field(default=None, repr=False, compare=False)
    native_tool_images_allowed: bool = False


@dataclass(frozen=True, slots=True)
class CurrentTerminalRequestScope:
    task_port_ref: str
    external_task_ref: str | None
    goal: str


@dataclass(frozen=True, slots=True)
class CurrentTerminalTaskSpec:
    execution_id: str
    root_execution_id: str
    parent_execution_id: str | None
    caller: Any
    request: CurrentTerminalRequestScope
    display: StandardTaskDisplaySnapshot
    agent_owner: AgentExecutionOwner


@dataclass(frozen=True, slots=True)
class _ChildAssignmentView:
    assignment_id: str
    child_name: str
    delegated_objective: str
    disposition: TerminalDisposition | None
    delivered: bool
    released: bool
    summary: str
    artifacts: tuple[ArtifactRef, ...]


@dataclass(eq=False)
class CurrentTaskSession:
    spec: CurrentTaskSpec | CurrentTerminalTaskSpec
    owner: RuntimeTaskOwner
    created_at: datetime
    updated_at: datetime
    lifecycle: TaskLifecycleState = TaskLifecycleState.QUEUED
    phase: TaskPhase | None = TaskPhase.INITIALIZING
    terminal_disposition: TerminalDisposition | None = None
    finalized_at: datetime | None = None
    summary: str = ""
    errors: tuple = ()
    artifacts: tuple = ()
    evidence: tuple = ()
    report: Any = None
    acceptance_coverage_verified: bool = False
    required_evidence_committed: bool = False
    structured_self_review_committed: bool = False
    terminal_business_sha256: str | None = None
    acknowledgements: dict = field(default_factory=dict)
    consultation: Any = None
    consultation_resolution: Any = None
    current_model_token: Any = None
    furnace_delivery_pending: bool = False
    furnace_delivery_abandoned: bool = False
    children: dict = field(default_factory=dict)
    candidate_ref: str | None = None
    child_deliveries: list = field(default_factory=list)
    done: Event = field(default_factory=Event)
    changed: Condition = field(default_factory=lambda: Condition(RLock()))
    parked: Future | None = None
    shutdown_requested: bool = False
    future: Any = None
    sequence: int = 0
    turn_number: int = 0
    journal_bytes: int = 0
    final_usage: MeasuredBudgetVector | None = None
    settled_usage: MeasuredBudgetVector | None = None
    settled_provider_reply_usage: BudgetLimitVector = field(default_factory=BudgetLimitVector.zero)
    parent_attempt: RuntimeAttemptToken | None = None
    unresolved_parent: tuple | None = None
    release_error: str | None = None
    submission_sha256: str | None = None
    parent_delivery_complete: bool = False
    sequence_skill: Any = field(default=None, repr=False)
    browser_sequence_revision: int | None = None
    tool_image_followup: tuple[MaterializedProviderInputs, ToolImageFollowup] | None = field(default=None, repr=False)
    _child_assignment_revision: int = field(default=0, init=False)
    _observed_child_assignments: tuple[_ChildAssignmentView, ...] = field(default=(), init=False, repr=False)

    @property
    def execution_id(self):
        return self.spec.execution_id


@dataclass(frozen=True, slots=True)
class CurrentToolEffect:
    content: Any
    terminal_state: str | None = None
    artifacts: tuple = ()
    unresolved: tuple | None = None
    observed_execution: bool = False
    observed_effect_id: str | None = None
    error_code: str | None = None
    settled_attempt_ref: str | None = None


def _utcnow():
    return datetime.now(timezone.utc)


def _scope(caller):
    origin = caller.origin
    return (origin.owner, origin.origin_kind, origin.caller_ref)


class CurrentTaskCoordinator:
    def __init__(self, *, kernel, registry: RuntimeTaskRegistry, provider, tools,
                 journal: BusinessJournal, spec_factory, child_spec_factory,
                 clock=None, max_active_tasks=4):
        self.kernel, self.registry, self.provider, self.tools = kernel, registry, provider, tools
        self.journal = journal
        self.spec_factory, self.child_spec_factory = spec_factory, child_spec_factory
        self.clock = clock or _utcnow
        from .timing_diagnostics import TaskTimingCaptureOwner
        self.timing_capture = TaskTimingCaptureOwner(wall_clock_ms=lambda: int(self.clock().timestamp() * 1000))
        self._lock = RLock()
        self._sessions = {}
        self._root_members = {}
        self._admissions = {}
        self._writers = {}
        self._closed = False
        self.scheduler = ReadyTurnScheduler()
        def root_key(session):
            interactive_owner = getattr(session, "scheduling_owner_key", None)
            return session.spec.root_execution_id if interactive_owner is None else interactive_owner
        self._main_workers = self.scheduler.lane(maximum_active=max(1, max_active_tasks), owner_key=root_key)
        self._child_workers = self.scheduler.lane(maximum_active=64, owner_key=root_key)

    def interactive_effects(self) -> InteractiveEffectPort:
        from .agent_runtime.effects import InteractiveEffectPort

        return InteractiveEffectPort(self)

    def sessions(self):
        with self._lock:
            return tuple(self._sessions.values())

    def get(self, execution_id):
        with self._lock:
            return self._sessions.get(execution_id)

    def root_members(self, root_execution_id):
        with self._lock:
            return tuple(self._root_members.get(root_execution_id, {}).values())

    def _remember_session(self, session):
        self._sessions[session.execution_id] = session
        self._root_members.setdefault(session.spec.root_execution_id, {})[session.execution_id] = session

    def admit(self, caller, request: StandardTaskSubmitRequest, *, tool_attachment=None, plugin_plan=None,
              beichen_skill_access=None):
        from .task_runtime_attachments import TrustedTaskToolAttachment, task_submission_sha256
        if tool_attachment is not None:
            if type(tool_attachment) is not TrustedTaskToolAttachment:
                raise ValueError("temporary tools require a trusted host attachment")
            tool_attachment.validate_submission(caller, request)
        if plugin_plan is not None:
            from .plugins.task_lifecycle import TrustedTaskPluginPlan
            if (type(plugin_plan) is not TrustedTaskPluginPlan
                    or (tool_attachment is not None and not tool_attachment.native_task_draft_only)):
                raise ValueError("plugin input requires the original component host plan")
            plugin_plan.validate(caller, request)
        if beichen_skill_access is not None:
            from .sequence_skill_transport import BeichenTaskSkillAccess

            if (type(beichen_skill_access) is not BeichenTaskSkillAccess or plugin_plan is not None
                    or (tool_attachment is not None and not tool_attachment.native_task_draft_only)):
                raise ValueError("Skill material requires the original native Beichen Task scope")
            beichen_skill_access.validate_submission(caller, request)
        key = (*_scope(caller), request.task_port_ref, request.caller_idempotency_key)
        request_sha256 = task_submission_sha256(request,
            None if tool_attachment is None else tool_attachment.metadata)
        if plugin_plan is not None:
            request_sha256 = canonical_sha256([request_sha256, [source.effective_configuration
                                                                for source in plugin_plan.original.sources]])
        with self._lock:
            if self._closed:
                raise CurrentTaskError("task_admission_closed")
            prior = self._admissions.get(key)
            if prior is not None:
                if prior.submission_sha256 is not None and prior.submission_sha256 != request_sha256:
                    raise IdempotencyConflictError("task_idempotency_conflict")
                if prior.state != "current":
                    raise CurrentTaskAdmissionUnavailable(prior)
                return prior.session
            historical = read_root_admission(self.journal, caller, task_port_ref=request.task_port_ref,
                caller_idempotency_key=request.caller_idempotency_key)
            if historical is not None:
                self._admissions[key] = historical
                if historical.submission_sha256 is not None and historical.submission_sha256 != request_sha256:
                    raise IdempotencyConflictError("task_idempotency_conflict")
                raise CurrentTaskAdmissionUnavailable(historical)
            execution_id = root_admission_identity(caller, task_port_ref=request.task_port_ref,
                caller_idempotency_key=request.caller_idempotency_key)
            extras = {name: value for name, value in (("tool_attachment", tool_attachment),
                ("plugin_plan", plugin_plan), ("beichen_skill_access", beichen_skill_access)) if value is not None}
            spec = self.spec_factory(caller, request, execution_id, **extras)
            if (type(spec) is not CurrentTaskSpec or spec.execution_id != execution_id
                    or spec.root_execution_id != execution_id or spec.parent_execution_id is not None):
                raise CurrentTaskError("task_spec_authority_mismatch")
            admission = CurrentRootAdmission(execution_id, request_sha256)
            self._admissions[key] = admission
            try:
                writer = self.journal.create_root(execution_id)
                self._writers[execution_id] = writer
                session = self._register(spec, submission_sha256=request_sha256, root_admission=admission)
                # A submit exception may occur after the executor accepted work.
                # Preserve uncertainty rather than resubmitting this key.
                admission.worker_submitted = None
                admission.dispatch_phase = "attempted"
                session.future = self._main_workers.submit(self._run, session)
                admission.state, admission.error_code, admission.worker_submitted = "current", None, True
                admission.dispatch_phase = "submitted"
                return session
            except BaseException as error:
                admission.state, admission.error_code = "unavailable", "task_admission_unavailable"
                if admission.session is None and self.registry.get(execution_id) is None:
                    try:
                        self.kernel.discard_unadmitted_task_spec(execution_id)
                    except Exception:
                        admission.error_code = "task_admission_cleanup_unavailable"
                raise CurrentTaskAdmissionUnavailable(admission) from error

    def admission_status(self, caller, request, *, observed_admission=None):
        key = (*_scope(caller), request.task_port_ref, request.caller_idempotency_key)
        with self._lock:
            return self._admissions.get(key) or observed_admission or read_root_admission(self.journal, caller,
                task_port_ref=request.task_port_ref, caller_idempotency_key=request.caller_idempotency_key)

    def unpublished_admission_page(self, caller, *, task_port_ref, after_execution_id=None, limit=25):
        """Original RAM keys that still lack a proven completed admission append.

        A failed append can nevertheless have written a complete head. The read
        adapter must probe it before returning this RAM record as a missing head.
        """
        with self._lock:
            candidates = sorted((record.execution_id, key[-1], record)
                for key, record in self._admissions.items()
                if key[:3] == _scope(caller) and key[3] == task_port_ref
                and not record.admission_event_persisted
                and (after_execution_id is None or record.execution_id > after_execution_id))
            return tuple(candidates[:limit]), len(candidates) > limit

    def _register(self, spec, *, submission_sha256=None, root_admission=None):
        owner = None
        if root_admission is None:
            owner = self.registry.admit(execution_id=spec.execution_id,
                command_id="admit:" + spec.execution_id, admission=RuntimeValueRef("admission", spec))
        now = self.clock()
        session = CurrentTaskSession(spec, owner, now, now)
        session.submission_sha256 = submission_sha256 or canonical_sha256(spec.request)
        if root_admission is None:
            self._remember_session(session)
        self._append(session, "task_admitted", {
            "request": spec.request.model_dump(mode="json"),
            "display": spec.display.model_dump(mode="json"),
            "origin": spec.caller.origin.model_dump(mode="json"),
            "created_at": now.isoformat(),
            "origin_kind": str(spec.caller.origin.origin_kind), "caller_ref": spec.caller.origin.caller_ref,
            **({"producer_binding": spec.caller.producer_binding.model_dump(mode="json")}
                if getattr(spec.caller, "producer_binding", None) is not None else {}),
            **({"remote_provenance": spec.caller.remote_provenance.model_dump(mode="json")}
                if getattr(spec.caller, "remote_provenance", None) is not None else {}),
            **({"tool_attachment": dict(spec.tool_attachment_metadata)}
                if spec.tool_attachment_metadata is not None else {}),
        })
        if root_admission is not None:
            root_admission.admission_event_persisted = True
            owner = self.registry.admit(execution_id=spec.execution_id,
                command_id="admit:" + spec.execution_id, admission=RuntimeValueRef("admission", spec))
            session.owner = owner
            root_admission.session = session
            self._remember_session(session)
        owner.publish(expected=owner.snapshot().version, command_id="initialize",
            update=RuntimeTaskUpdate(context=RuntimeValueRef("context-0", spec.state),
                budget=RuntimeValueRef("budget-0", RuntimeBudgetState.initial(spec.budget_policy))))
        self.tools.bind_task(owner=owner, envelope=spec.envelope, agent_owner=spec.agent_owner)
        return session

    def _append(self, session, kind, payload, *, attempt_id=None):
        with session.changed:
            session.sequence += 1
            event_id = f"{session.execution_id}:{session.sequence}"
            location = self._writers[session.spec.root_execution_id].append(
                kind=kind, execution_id=session.execution_id,
                parent_execution_id=session.spec.parent_execution_id,
                attempt_id=attempt_id, event_id=event_id, timestamp=self.clock(), payload=payload)
            session.journal_bytes += location.length
            session.updated_at = self.clock()
            return RuntimeDataRef(event_id)

    def _context(self, session):
        return session.owner.snapshot().context.value

    def _publish_context(self, session, state):
        with session.changed:
            snapshot = session.owner.snapshot()
            if not snapshot.accepts_successor_work:
                raise CurrentTaskCancelled("task_cancelled")
            session.owner.publish(expected=snapshot.version,
                command_id=f"context:{uuid4().hex}",
                update=RuntimeTaskUpdate(context=RuntimeValueRef("context", state)))

    def _add_history(self, session, entry):
        with session.changed:
            state = self._context(session)
            self._publish_context(session, state.model_copy(update={"history": (*state.history, entry)}))

    def _claim(self, session, kind, requested, effect_kind, *, protocol_correction=None):
        with session.changed:
            snapshot = session.owner.snapshot()
            if session.shutdown_requested or not snapshot.accepts_successor_work:
                raise CurrentTaskCancelled("task_cancelled")
            attempt_id = "attempt-" + uuid4().hex
            reservation_kind = {RuntimeAttemptKind.MODEL: ReservationKind.STEP,
                RuntimeAttemptKind.TOOL: ReservationKind.ATTEMPT,
                RuntimeAttemptKind.CHILD: ReservationKind.CHILD_TRANCHE}[kind]
            capacity = ensure_runtime_capacity(snapshot.budget.value, required=requested)
            grant = reserve_runtime_budget(capacity,
                attempt_ref=attempt_id, kind=reservation_kind, effect_kind=effect_kind,
                requested=requested, effective_input_tokens=session.spec.context_limit_tokens,
                protocol_correction=protocol_correction, allow_child_reply=kind is RuntimeAttemptKind.MODEL)
            if grant.reservation is None:
                reasons = []
                hard_shortfall, soft_shortfall, unknown = [], [], []
                for name in FRAMEWORK_BUDGET_DIMENSIONS:
                    required = getattr(requested, name)
                    remaining = getattr(grant.state.remaining, name).value
                    soft = getattr(grant.state.soft_remaining, name)
                    if remaining is None:
                        reasons.append(name + "=unknown")
                        unknown.append(name)
                    elif required > remaining or required > soft:
                        reasons.append(f"{name}(required={required},remaining={remaining},soft={soft})")
                        if required > remaining:
                            hard_shortfall.append(name)
                        if required > soft:
                            soft_shortfall.append(name)
                raise CurrentBudgetExhausted(
                    f"budget_reservation_refused:{grant.decision.value}; effect={effect_kind.value}; "
                    f"mode={grant.state.mode.value}; full_reservation_required; "
                    + ", ".join(reasons or grant.state.fuse_dimensions),
                    diagnostic={"effect": effect_kind.value, "decision": grant.decision.value,
                        "mode": grant.state.mode.value, "hard_shortfall": hard_shortfall,
                        "soft_shortfall": soft_shortfall, "unknown": unknown,
                        "fuse_dimensions": list(grant.state.fuse_dimensions)})
            mutation = session.owner.claim_attempt(expected=snapshot.version,
                command_id="claim:" + attempt_id, attempt_id=attempt_id, kind=kind,
                request_ref=RuntimeDataRef(attempt_id + ":request"),
                budget=RuntimeValueRef("budget:" + attempt_id, grant.state))
            return mutation.attempt, grant.reservation.reservation_number

    def _dispatch(self, session, token, number):
        with session.changed:
            snapshot = session.owner.snapshot()
            state = dispatch_runtime_budget(snapshot.budget.value,
                reservation_number=number, attempt_ref=token.attempt_id)
            return session.owner.mark_dispatched(expected=snapshot.version,
                command_id="dispatch:" + token.attempt_id, token=token,
                budget=RuntimeValueRef("dispatched:" + token.attempt_id, state))

    def _settle(self, session, token, number, usage, disposition, result_ref, *, provider_reply_usage=None):
        with session.changed:
            snapshot = session.owner.snapshot()
            settlement = settle_runtime_budget(snapshot.budget.value,
                reservation_number=number, attempt_ref=token.attempt_id, usage=usage,
                measurement_ref=result_ref.reference, disposition=disposition,
                provider_reply_usage=provider_reply_usage,
                not_started_evidence_ref=(result_ref.reference if disposition in {
                    SettlementDisposition.FAILED_NOT_EXECUTED,
                    SettlementDisposition.CANCELLED_NOT_EXECUTED,
                    SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED} else None))
            outcome = (RuntimeAttemptStatus.UNKNOWN if settlement.unresolved else
                RuntimeAttemptStatus.NOT_EXECUTED if disposition in {
                    SettlementDisposition.FAILED_NOT_EXECUTED,
                    SettlementDisposition.CANCELLED_NOT_EXECUTED,
                    SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED} else
                RuntimeAttemptStatus.COMPLETED if disposition is SettlementDisposition.SUCCEEDED else
                RuntimeAttemptStatus.FAILED)
            session.owner.accept_result(command_id="result:" + token.attempt_id,
                token=token, outcome=outcome, result_ref=result_ref, usage_ref=result_ref,
                expected=snapshot.version, budget=RuntimeValueRef("settled:" + token.attempt_id, settlement.state))
            return settlement

    def _model(self, session, messages, parameters, *, correction=False,
               record=None, output_data=False, native_tool_state=False, interactive_kind=None,
               plugin_projection=None, sequence_alerts=False, skill_offers=(), browser_visibility=None,
               monitoring_notices=(), tool_image_followup=None):
        record = self._append if record is None else record
        token, number = self._claim(session, RuntimeAttemptKind.MODEL,
            current_provider_reservation(session.spec.budget_policy, correction=correction),
            BudgetEffectKind.PROVIDER, protocol_correction=correction)
        baseline = session.spec.materialized_inputs if interactive_kind != "compaction" else None
        media, tool_image = tool_image_followup if tool_image_followup is not None else (baseline, None)
        furnace_research = tool_image is not None and self.kernel.task_tool_image_uses_furnace(session)
        capabilities = (baseline.required_capabilities if baseline is not None else ()) if furnace_research else (
            media.required_capabilities if media is not None else ())
        image_wire = None
        if tool_image is not None and not furnace_research:
            from core.shared.provider_observation import ModelRequestCollector

            image_wire = ModelRequestCollector()
            image_wire.expect_managed_image(sha256=tool_image.sha256, media_type=tool_image.media_type,
                                            size_bytes=tool_image.size_bytes)
        request_input = {"messages": _thaw_json_containers(messages)}
        monitor_projected = False
        if sequence_alerts and interactive_kind is None:
            try:
                mcp_alerts = self.kernel.current_task_sequence_alerts(session)
            except Exception:
                mcp_alerts = ''
            try:
                for alerts in (*monitoring_notices, mcp_alerts):
                    if type(alerts) is not str or not 0 < len(alerts) <= 1800:
                        continue
                    notice = {"role": "system", "content": alerts}
                    initial = request_input["messages"]
                    candidate = [*initial[:2], notice, *initial[2:]]
                    if estimate_provider_neutral_context_tokens_from_size(
                            len(canonical_json_bytes(candidate))) <= session.spec.context_limit_tokens:
                        request_input["messages"] = candidate
                        monitor_projected = True
            except Exception:
                pass  # No monitor or prompt failure can admit or block a tool.
        if native_tool_state:
            request_input[INTERNAL_NATIVE_TOOL_STATE_KEY] = True
        if media is not None:
            request_input = media.extend_input(request_input)
        request = JobRequest.model_construct(job_id=session.execution_id,
            step_id=token.attempt_id, operation=Operation.CHAT, **session.spec.route,
            required_capabilities=list(capabilities),
            input=request_input, parameters=_thaw_json_containers({**session.spec.parameters, **parameters}))
        started = time.monotonic_ns()
        bytes_before = session.journal_bytes
        boundary = {"request": False, "response": None, "physical": None, "image_request_id": None}
        wire_options = None
        preview_binding = getattr(session, "binding", None) if interactive_kind == "model" and native_tool_state else None
        design_preview = (self.kernel._interactive_runtime._design_preview_sink(session, token, request.parameters)
                          if getattr(preview_binding, "_publish_design_preview", None) is not None else None)

        def usage_fact(output, *, unknown=False):
            if interactive_kind is not None and boundary["physical"] not in (None, "not_executed"):
                from .agent_runtime.ledger import usage_fact as projection
                output = output or {}
                provider_usage = output.get("usage")
                if provider_usage is None and wire_options is not None:
                    provider_usage = wire_options.terminal_usage
                if provider_usage is None:
                    provider_usage = boundary.get("reported_usage")
                fact = projection(token.attempt_id.removeprefix("attempt-"), kind=interactive_kind,
                    usage=provider_usage, unknown=unknown, timings=boundary.get("timings"))
                record(session, "model_usage", fact, attempt_id=token.attempt_id)

        def check_current():
            if browser_visibility is not None:
                current = self.kernel.browser_sequence_transport.sequence_visibility()
                if current is None or current.revision != browser_visibility.revision:
                    from ..providers import ProviderExecutionError

                    raise ProviderExecutionError("llm.task.sequence_catalog_changed",
                        "Browser visibility changed before provider dispatch.")
            # Interactive pins are revalidated by the conversation dispatch
            # record below, which also attributes a stale pin failure.
            if (skill_selection is not None and interactive_kind is None) or skill_offers:
                from .sequence_skill_transport import SkillUnavailable
                try:
                    if skill_selection is not None:
                        skill_selection.assert_current()
                    if skill_offers and session.spec.installed_sequence_skill.offers(session.execution_id) != skill_offers:
                        raise SkillUnavailable("sequence_skill_unavailable")
                except SkillUnavailable:
                    from ..providers import ProviderExecutionError

                    raise ProviderExecutionError("llm.interactive.sequence_skill_unavailable",
                        "The selected Skill is no longer available.") from None
            if plugin_projection is not None:
                from .plugins.lifecycle import projection_is_current
                if not projection_is_current(plugin_projection, session.spec.plugin_plan.current()):
                    raise CurrentTaskError("plugin_material_changed_before_model_send")
            if interactive_kind is not None:
                record(session, "model_check", {"interactive_kind": interactive_kind}, attempt_id=token.attempt_id)

        def observe(kind, payload):
            if kind == "model_request" and payload.get("transport") != "furnace":
                check_current()
            if skill_selection is not None or skill_offers or monitor_projected or plugin_projection is not None:
                # The wire response can echo private material. The normal
                # terminal proposal remains the authoritative business result.
                payload = {key: value for key, value in payload.items() if key != "body"}
            if tool_image is not None:
                payload = {key: value for key, value in payload.items() if key != "body"}
                if furnace_research and kind == "model_response" and payload.get("tool_image_request_id"):
                    boundary["image_request_id"] = payload["tool_image_request_id"]
            if interactive_kind is not None and kind in {"interactive_items", "interactive_item_added", "interactive_item_completed"}:
                record(session, kind, payload, attempt_id=token.attempt_id)
                return
            if interactive_kind is not None and kind == "model_request":
                payload = {"interactive_kind": interactive_kind, "checked_at_effect": True,
                           **({"transport_call_id": payload["transport_call_id"]} if "transport_call_id" in payload else {})}
            ref = record(session, kind, payload, attempt_id=token.attempt_id)
            if kind == "model_request":
                boundary["request"] = True
            else:
                boundary["response"] = ref
                if interactive_kind is not None:
                    boundary["timings"] = payload.get("timings")
                    boundary["physical"] = payload.get("physical_outcome")
                    boundary["reported_usage"] = payload.get("reported_usage")

        observe.furnace_check = check_current
        if design_preview is not None:
            observe.design_preview = design_preview
        if furnace_research:
            observe.tool_image_research = tool_image
        if interactive_kind is not None:
            from .agent_runtime.provider_items import InteractiveWireOptions, deepseek_protocol, responses_protocol
            observe.interactive_timing = True
            observe.forget_furnace_continuations = lambda present: self.kernel._interactive_runtime.expire_provider_material(session, present)
            wire_options = observe.interactive = InteractiveWireOptions(
                output_limit=session.spec.context_limits.output_tokens if session.spec.context_limits is not None else None,
                expose_items=interactive_kind == "model" and not session.spec.codec.uses_json_calls,
                compact=interactive_kind == "compaction",
                protocol_material=(session.provider_material if interactive_kind == "model" and
                    (deepseek_protocol(session.spec.channel) or responses_protocol(session.spec.channel)) else None),
            )

        submitted = False
        result = None
        observed_failure = None
        stage = _CurrentProviderFailureStage.SUBMIT
        skill_selection = getattr(session, "sequence_skill", None) if interactive_kind != "compaction" else None
        try:
            self._dispatch(session, token, number)
            with session.changed:
                session.current_model_token = token
            with timing_span("current.model.submit"):
                from core.shared.provider_observation import capture_model_requests
                with capture_model_requests(image_wire if image_wire is not None else (
                        None if skill_selection is None else skill_selection.collector)):
                    self.provider.submit(session.owner, token, request, wire_observer=observe)
            submitted = True
            if not session.owner.snapshot().accepts_successor_work:
                self.provider.cancel(session.owner, token)
            stage = _CurrentProviderFailureStage.WAIT
            result = yield from self._await_provider_result(session, token)
        except Exception as error:
            failure = _CurrentProviderFailure(token, stage, error)
            observed_failure = failure
            registration = self.provider.submission_outcome(session.owner, token)
            if submitted or registration.state.value == "registered":
                # A submitted job remains the adapter's responsibility; never retry it.
                recovery_failure = None
                try:
                    self.provider.cancel(session.owner, token)
                    result = yield from self._await_provider_result(session, token)
                except Exception as recovery_error:
                    recovery_failure = _CurrentProviderFailure(token, _CurrentProviderFailureStage.WAIT, recovery_error)
                kind = "external_outcome_unknown" if output_data and recovery_failure is not None else "model_response"
                # The completed wire observation, if any, is the only source
                # of physical timing. A broker/owner failure is not a new span.
                record(session, kind, {"error": failure.diagnostic(),
                    "submission_state": registration.state.value,
                    "physically_started": registration.execution_started}, attempt_id=token.attempt_id)
                if recovery_failure is not None:
                    usage_fact(None, unknown=True)
                    raise recovery_failure from None
            else:
                unknown = registration.state.value != "not_registered"
                ref = record(session, "external_outcome_unknown" if unknown else "model_response",
                    {"error": failure.diagnostic(), "submission_state": registration.state.value,
                     "physically_started": registration.execution_started},
                    attempt_id=token.attempt_id)
                self._settle(session, token, number,
                    MeasuredBudgetVector.unknown_all() if unknown else MeasuredBudgetVector.known_zero(),
                    SettlementDisposition.OUTCOME_UNKNOWN if unknown else SettlementDisposition.FAILED_NOT_EXECUTED, ref)
                usage_fact(None, unknown=unknown)
                raise failure from None
        finally:
            with session.changed:
                if design_preview is not None:
                    design_preview(None)
                session.current_model_token = None
        if result.get("outcome_unknown"):
            failure = _CurrentProviderFailure(token, _CurrentProviderFailureStage.WAIT,
                                               {"code": "llm.provider_result_unknown"})
            ref = record(session, "external_outcome_unknown", {"error": failure.diagnostic(),
                "physically_started": result.get("physically_started")}, attempt_id=token.attempt_id)
            self._settle(session, token, number, MeasuredBudgetVector.unknown_all(),
                         SettlementDisposition.OUTCOME_UNKNOWN, ref)
            session.furnace_delivery_pending = True
            self.kernel.responsibility_observer.watch_model(owner=session.owner, token=token,
                on_result=lambda proof: self._reconcile_model(session, token, number, proof,
                    record=record if interactive_kind is not None else None,
                    interactive=interactive_kind is not None, started=started, correction=correction),
                on_abandon=lambda: self._abandon_model_delivery(session, interactive=interactive_kind is not None))
            if interactive_kind is not None:
                session.provider_logical_unknown = True
            usage_fact(None, unknown=True)
            raise failure
        output = result.get("output") or result.get("late_output")
        elapsed = max(0, (time.monotonic_ns() - started) // 1_000_000)
        usage = MeasuredBudgetVector.from_framework_usage(
            wall_time_ms=elapsed, active_time_ms=elapsed,
            main_lease_ms=elapsed if session.spec.parent_execution_id is None else 0,
            child_lease_ms=elapsed if session.spec.parent_execution_id is not None else 0,
            database_write_bytes=session.journal_bytes - bytes_before,
            protocol_corrections=int(correction))
        disposition = (SettlementDisposition.SUCCEEDED if output is not None else
            SettlementDisposition.CANCELLED if result.get("state") == "cancelled" else
            SettlementDisposition.FAILED)
        terminal_failure = ((observed_failure or _CurrentProviderFailure(token,
            _CurrentProviderFailureStage.TERMINAL, result.get("error") or result.get("late_error")))
            if output is None else None)
        ref = boundary["response"]
        if ref is None:
            ref = record(session, "model_response", {
                "error": terminal_failure.diagnostic() if terminal_failure is not None else None,
                "state": result.get("state"), "wire_response_received": False,
            }, attempt_id=token.attempt_id)
        if terminal_failure is not None and result.get("physically_started") is False:
            usage = MeasuredBudgetVector.known_zero()
            disposition = (SettlementDisposition.CANCELLED_NOT_EXECUTED if result.get("state") == "cancelled" else
                           SettlementDisposition.FAILED_NOT_EXECUTED)
        if (interactive_kind is not None and not boundary["request"] and terminal_failure is not None
                and terminal_failure.code == "llm.interactive.agent_context_changed"):
            # The private observer runs before any provider HTTP send. A
            # changed relationship authorizes no effect and is safe to refresh.
            usage = MeasuredBudgetVector.known_zero()
            disposition = SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED
        settlement = self._settle(session, token, number, usage, disposition, ref)
        self.provider.consume_terminal(session.owner, token)
        usage_fact(output, unknown=output is None and boundary["request"] and boundary["physical"] != "failed")
        if self._wait_interrupted(session):
            raise CurrentTaskCancelled("task_cancelled")
        if terminal_failure is not None:
            if (interactive_kind == "model" and native_tool_state and wire_options.tool_arguments_rejected
                    and not settlement.unresolved and observed_failure is None and result.get("state") == "failed"
                    and result.get("physically_started") is True and boundary["physical"] == "failed"):
                terminal_failure.tool_arguments_rejected = True
            raise terminal_failure
        data = output.get("data", {})
        text = data.get("text")
        if not isinstance(text, str):
            raise _CurrentProviderFailure(token, _CurrentProviderFailureStage.RESPONSE)
        if tool_image is not None:
            request_id = boundary["image_request_id"]
            if image_wire is not None:
                request_id = image_wire.confirmed_image_request_id()
                if skill_selection is not None:
                    skill_selection.collector.accept_collection(image_wire.seal())
            if not request_id:
                raise CurrentTaskError("Tool image research was not completed: no matching provider image delivery.")
            receipt = tool_image.receipt(execution_id=session.execution_id, provider_attempt_ref=token.attempt_id,
                                         transport_call_id=request_id)
            record(session, "tool_image_delivered", receipt, attempt_id=token.attempt_id)
            try:
                self.provider.release_tool_image(execution_id=session.spec.root_execution_id,
                    originating_execution_id=session.execution_id, image=tool_image)
            except ProviderInputMaterializationError:
                raise CurrentTaskError("Tool image delivery was observed, but its private provider copy could not be cleared.") from None
            try:
                self.kernel.record_current_tool_image_receipt(session, receipt)
            except (ValueError, RuntimeError):
                raise CurrentTaskError("Tool image research receipt was not accepted by its original host.") from None
        if output_data:
            keys = ("text", "tool_calls", "finish_reason", "status")
            if interactive_kind is not None:
                keys += ("interactive_items",)
            return {**{key: data[key] for key in keys if key in data},
                    **({"step_id": token.attempt_id.removeprefix("attempt-"), "protocol_output": wire_options.protocol_output}
                       if interactive_kind is not None else {})}
        return text

    def _await_provider_result(self, session, token):
        signal = self.provider.completion_signal(session.owner, token)
        yield signal
        signal.result()
        result = self.provider.wait(session.owner, token, timeout_seconds=0)
        if not result.get("physical_finished") and not result.get("outcome_unknown"):
            raise RuntimeError("provider wakeup precedes physical settlement")
        return result

    def _reconcile_model(self, session, token, number, proof, *, record, interactive, started, correction):
        effect = proof.get("effect")
        if proof.get("physical_finished") is not True or effect not in {"succeeded", "failed", "not_executed"}:
            return False
        elapsed = max(0, (time.monotonic_ns() - started) // 1_000_000)
        usage = (MeasuredBudgetVector.known_zero() if effect == "not_executed" else
                 MeasuredBudgetVector.from_framework_usage(wall_time_ms=elapsed, active_time_ms=elapsed,
                    main_lease_ms=elapsed if session.spec.parent_execution_id is None else 0,
                    child_lease_ms=elapsed if session.spec.parent_execution_id is not None else 0,
                    protocol_corrections=int(correction)))
        outcome = {"succeeded": RuntimeAttemptStatus.COMPLETED, "failed": RuntimeAttemptStatus.FAILED,
                   "not_executed": RuntimeAttemptStatus.NOT_EXECUTED}[effect]
        if self._resolve_responsibility(session, token, number, usage, outcome,
                {"kind": "model", "physical_outcome": effect, "reported_usage": proof.get("usage")}, record=record):
            self.provider.consume_terminal(session.owner, token)
            session.furnace_delivery_pending = False
            if interactive:
                self.kernel._interactive_runtime.retire_reconciled_model(session)
            else:
                self._propagate_child_resolution(session)
                self._retire_reconciled(session)
            self._release_abandoned_furnace_scope(session, interactive=interactive)
        return True

    def _abandon_model_delivery(self, session, *, interactive):
        terminal = session.sealed if interactive else session.done.is_set()
        if not terminal or session.owner.snapshot().terminal_ref is None:
            return False
        session.furnace_delivery_abandoned = True
        session.furnace_delivery_pending = False
        self._release_abandoned_furnace_scope(session, interactive=interactive)
        return True

    def _release_abandoned_furnace_scope(self, session, *, interactive):
        if interactive:
            root = session if session.allocation is None else session.allocation.root
            with root.changed:
                members = (root, *root.outstanding_children)
            if any(not member.sealed or member.owner is not None and member.owner.snapshot().terminal_ref is None
                   for member in members):
                return
            execution_id = root.execution_id
        else:
            execution_id = session.spec.root_execution_id
            members = self.root_members(execution_id)
            if not members or any(not member.done.is_set() for member in members):
                return
        if (any(member.furnace_delivery_abandoned for member in members)
                and not any(member.furnace_delivery_pending for member in members)):
            self.kernel._release_furnace_snapshot(execution_id)

    def _compact(self, session, wire):
        state = self._context(session)
        if not state.history:
            raise CurrentTaskError("fixed_context_exceeds_model_limit")
        source = wire.messages[1]["content"]
        if not isinstance(source, str):
            source = source[0]["text"]
        note = yield from self._model(session, [
            {"role": "system", "content": task_compaction_system_instruction()},
            {"role": "user", "content": source},
        ], {"response_format": None, "tools": None, "tool_choice": None})
        with session.changed:
            latest = self._context(session)
            # Only the submitted prefix was summarized; late results are new context.
            self._publish_context(session, latest.model_copy(update={
                "rolling_note": note.strip(), "history": latest.history[len(state.history):]}))
        compacted = build_current_task_wire(self._context(session), media_asset_ids=session.spec.media_asset_ids,
                                           child_result=session.spec.parent_execution_id is not None)
        if self._wire_tokens(compacted) > session.spec.context_limit_tokens:
            raise CurrentTaskError("compacted_context_exceeds_model_limit")
        return compacted

    @staticmethod
    def _wire_tokens(wire):
        content = wire.messages[1]["content"]
        text = content if isinstance(content, str) else content[0]["text"]
        return estimate_provider_neutral_context_tokens_from_size(
            len(text.encode("utf-8")) + len(wire.messages[0]["content"].encode("utf-8")))

    def _tool(self, session, proposal):
        with self.timing_capture.task_scope(session.execution_id), timing_span("current.tool"):
            return self._tool_body(session, proposal)

    def _tool_body(self, session, proposal):
        plan = session.spec.plugin_plan
        descriptor_ref = proposal.tool_call.descriptor_ref
        if plan is not None and plan.veto(descriptor_ref):
            self._add_history(session, ModelFacingToolResult(content={"error": "plugin_policy_denied"}))
            return

        after_tool = plan is not None and plan.emit is not None
        selection = session.sequence_skill
        authorize_dispatch = None
        if selection is not None:
            from core.shared.sequence_skill_wire import SKILL_READ_DESCRIPTOR_REF

            def skill_current():
                try:
                    selection.assert_current()
                    return True
                except (RuntimeError, ValueError):
                    return False

            if descriptor_ref != SKILL_READ_DESCRIPTOR_REF:
                authorize_dispatch = skill_current
        dispatch_options = {} if authorize_dispatch is None else {"effect_current": authorize_dispatch}
        from .browser_service_transport import bind_sequence_browser_attempt, is_workbench_browser_descriptor

        browser = getattr(self.kernel, 'browser_sequence_transport', None)
        browser_tool = browser is not None and any(item.descriptor_ref == descriptor_ref and is_workbench_browser_descriptor(item)
                                                  for item in session.spec.envelope.descriptors)
        if browser_tool:
            visibility = browser.sequence_visibility()
            if (visibility is None or session.browser_sequence_revision is None
                    or visibility.revision != session.browser_sequence_revision):
                self._add_history(session, ModelFacingToolResult(content={"error": "tool_not_authorized", "executed": False}))
                return
        with bind_sequence_browser_attempt(session.execution_id, session.browser_sequence_revision if browser_tool else None):
            effect = self._tool_effect(session, proposal.tool_call, record=self._append, observe_tool=after_tool,
                                       **dispatch_options)
        if session.spec.native_tool_images_allowed and effect.settled_attempt_ref is not None:
            image = self.kernel.take_current_tool_image(session, effect.settled_attempt_ref)
            if image is not None:
                state = self._context(session)
                related = next((item.content for item in reversed(state.history)
                                if isinstance(item, ModelFacingToolResult) and item.terminal_state == "succeeded"), None)
                try:
                    session.tool_image_followup = prepare_tool_image_followup(
                        image=image, goal=state.goal, result=effect.content, related_result=related,
                        baseline=session.spec.materialized_inputs,
                        materialize=lambda bound: self.provider.materialize_tool_image(
                            execution_id=session.spec.root_execution_id, image=bound),
                    )
                except ProviderInputMaterializationError:
                    raise CurrentTaskError("Tool image research was not completed: image or its context is unavailable.") from None
        with session.changed:
            session.artifacts = (*session.artifacts, *effect.artifacts)
            if effect.artifacts and session.owner.snapshot().accepts_successor_work:
                state = self._context(session)
                self._publish_context(session, state.model_copy(update={"evidence_refs": tuple(
                    dict.fromkeys((*state.evidence_refs, *(item.artifact_ref for item in effect.artifacts))))}))
        if effect.artifacts:
            self._notify_parent_child_change(session)
        if effect.terminal_state is None:
            self._add_history(session, ModelFacingToolResult(content=effect.content))
        else:
            self._add_history(session, ModelFacingToolResult(content=effect.content, terminal_state=effect.terminal_state))
        if effect.unresolved is not None:
            self._watch_tool_responsibility(session, *effect.unresolved)
        if (after_tool and effect.observed_execution and effect.observed_effect_id is not None
                and effect.terminal_state in ("succeeded", "failed")):
            try:
                plan.notify(canonical_sha256([session.execution_id, effect.observed_effect_id]),
                            "after_tool", effect.terminal_state, descriptor_ref)
            except Exception:
                pass

    def _tool_effect(self, session, call, *, record, authorize_dispatch=None, observe_tool=False, effect_current=None):
        profile = session.spec.budget_policy.tool_attempt_profile(call.descriptor_ref)
        if profile is None:
            return CurrentToolEffect({"error": "tool_not_authorized"})
        try:
            token, number = self._claim(session, RuntimeAttemptKind.TOOL, profile.reservation, BudgetEffectKind.TOOL)
        except CurrentBudgetExhausted:
            return CurrentToolEffect({"error": "tool_budget_unavailable", "executed": False})
        with session.changed:
            snapshot = session.owner.snapshot()
            dispatched = dispatch_runtime_budget(snapshot.budget.value,
                reservation_number=number, attempt_ref=token.attempt_id)
            disclosure = self.kernel.configuration.tool_registry.disclose_step_tools(
                envelope=session.spec.envelope, step_id=token.attempt_id,
                descriptor_refs=session.spec.envelope.descriptor_refs,
                policy_receipt_ref=session.spec.envelope.policy_ref)
        denied = False
        physical = {}

        def observe_execution(started, ended):
            physical["physical_span_ns"] = None if started is None else (started, ended)

        def result_timing(outcome, *, no_dispatch=False):
            if not observe_tool or record == self._append:
                return {}
            if outcome is not None and outcome.outcome_known and outcome.executed is False:
                return {"physical_outcome": "not_executed"}
            if "physical_span_ns" not in physical:
                return {"physical_outcome": "not_executed" if no_dispatch else "unknown"}
            state = ("not_executed" if physical["physical_span_ns"] is None else
                     "unknown" if outcome is None or not outcome.outcome_known else
                     "succeeded" if str(outcome.state) == "succeeded" else
                     "cancelled" if str(outcome.state) == "cancelled" else "failed")
            return {**physical, "physical_outcome": state}

        def before(request):
            nonlocal denied
            if authorize_dispatch is not None and authorize_dispatch() is not True:
                denied = True
                raise CurrentTaskError("tool_dispatch_denied")
            record(session, "tool_request", request.model_dump(mode="json"), attempt_id=token.attempt_id)

        try:
            result = self.tools.execute(owner=session.owner, expected=snapshot.version,
                token=token, disclosure=disclosure, step_id=token.attempt_id,
                call_ref=token.attempt_id, descriptor_ref=call.descriptor_ref,
                arguments=call.arguments, disclosed_artifacts=session.artifacts,
                idempotency_key=token.attempt_id,
                deadline_unix_ms=time.time_ns() // 1_000_000 + profile.timeout_ms,
                dispatched_budget=RuntimeValueRef("tool-dispatched", dispatched), before_dispatch=before,
                **({"effect_current": effect_current} if effect_current is not None else {}),
                **({"observe_execution": observe_execution} if observe_tool else {}))
        except Exception:
            started = session.owner.attempt(token).status not in {
                RuntimeAttemptStatus.CLAIMED, RuntimeAttemptStatus.NOT_EXECUTED,
            }
            payload = {"error": "tool_dispatch_denied" if denied else "tool_adapter_failed", "outcome_known": not started}
            ref = record(session, "tool_result", {**payload, **result_timing(None, no_dispatch=not started)},
                attempt_id=token.attempt_id)
            settlement = self._settle(session, token, number,
                MeasuredBudgetVector.unknown_all() if started else MeasuredBudgetVector.known_zero(),
                SettlementDisposition.OUTCOME_UNKNOWN if started else SettlementDisposition.FAILED_NOT_EXECUTED, ref)
            return CurrentToolEffect(payload, unresolved=(token, number) if settlement.unresolved else None)
        outcome = result.outcome
        payload = (outcome.model_dump(mode="json") if outcome is not None else
                   {"error": result.error_code, "executed": False})
        from core.shared.sequence_skill_wire import SKILL_READ_DESCRIPTOR_REF
        if outcome is not None and call.descriptor_ref == SKILL_READ_DESCRIPTOR_REF:
            payload = {**payload, "payload": {"status": "private_skill_resource_not_retained"}}
        usage = outcome.cumulative_usage if outcome is not None else MeasuredBudgetVector.known_zero()
        disposition = (SettlementDisposition.FAILED_NOT_EXECUTED if not result.dispatched else
            SettlementDisposition.OUTCOME_UNKNOWN if outcome is None or not outcome.outcome_known else
            SettlementDisposition.SUCCEEDED if str(outcome.state) == "succeeded" else SettlementDisposition.FAILED)
        kind = ("external_outcome_unknown" if authorize_dispatch is not None
                and disposition is SettlementDisposition.OUTCOME_UNKNOWN else "tool_result")
        ref = record(session, kind, {**payload, **result_timing(outcome, no_dispatch=not result.dispatched)},
                     attempt_id=token.attempt_id)
        settlement = self._settle(session, token, number, usage, disposition, ref)
        return CurrentToolEffect(
            content=_thaw_json_containers(result.model_content) if result.model_content is not None else {"error": result.error_code},
            terminal_state=str(outcome.state) if outcome is not None else "failed", artifacts=result.artifacts,
            unresolved=(token, number) if settlement.unresolved else None,
            observed_execution=(observe_tool and physical.get("physical_span_ns") is not None
                                and outcome is not None and outcome.executed is True
                                and outcome.outcome_known and not settlement.unresolved),
            observed_effect_id=token.attempt_id if observe_tool else None,
            error_code=result.error_code,
            settled_attempt_ref=(token.attempt_id if outcome is not None and str(outcome.state) == "succeeded"
                                 and outcome.outcome_known and not settlement.unresolved else None),
        )

    def _watch_tool_responsibility(self, session, token, number):
        if self.tools.owns_responsibility(owner=session.owner, token=token):
            self.kernel.responsibility_observer.watch(owner=session.owner, token=token,
                on_result=lambda result: self.reconcile_tool_result(session, token, number, result))

    def _resolve_responsibility(self, session, token, number, usage, outcome, payload, *, provider_reply_usage=None, record=None):
        with session.changed:
            snapshot = session.owner.snapshot()
            if snapshot.status is RuntimeTaskStatus.RETIRED or session.owner.attempt(token).status is not RuntimeAttemptStatus.UNKNOWN:
                return False
            prior = snapshot.budget.value.reservation(number)
            ref = (RuntimeDataRef(f"{session.execution_id}:{session.sequence + 1}") if record is None else
                   record(session, "external_outcome_resolved", payload, attempt_id=token.attempt_id))
            settlement = settle_runtime_budget(snapshot.budget.value,
                reservation_number=number, attempt_ref=token.attempt_id, usage=usage,
                measurement_ref=ref.reference, disposition=SettlementDisposition.RECONCILED,
                reconciliation_of=prior.measurement_ref, provider_reply_usage=provider_reply_usage)
            if record is None:
                self._append(session, "external_outcome_resolved", payload, attempt_id=token.attempt_id)
            session.owner.resolve_unknown(command_id="resolved:" + token.attempt_id,
                token=token, outcome=outcome, result_ref=ref, usage_ref=ref,
                expected=snapshot.version, budget=RuntimeValueRef("resolved:" + token.attempt_id, settlement.state))
            session.settled_usage = MeasuredBudgetVector.from_framework_usage(
                **{name: getattr(settlement.state.consumed, name) for name in FRAMEWORK_BUDGET_DIMENSIONS})
            session.settled_provider_reply_usage = settlement.state.provider_reply_usage
            session.changed.notify_all()
            return True

    def reconcile_tool_result(self, session, token, number, result):
        from .task_runtime_tools import tool_outcome_is_resolved
        outcome = result.outcome
        if not tool_outcome_is_resolved(outcome):
            return False
        changed = self._resolve_responsibility(session, token, number, outcome.cumulative_usage,
            RuntimeAttemptStatus.COMPLETED if str(outcome.state) == "succeeded" else RuntimeAttemptStatus.FAILED,
            {"kind": "tool", "outcome": outcome.model_dump(mode="json")})
        self.tools.acknowledge_reconciliation(owner=session.owner, token=token)
        if changed:
            with session.changed:
                if session.owner.snapshot().accepts_successor_work:
                    session.artifacts = (*session.artifacts, *result.artifacts)
                    state = self._context(session)
                    self._publish_context(session, state.model_copy(update={"evidence_refs": tuple(
                        dict.fromkeys((*state.evidence_refs, *(item.artifact_ref for item in result.artifacts))))}))
                    self._add_history(session, ModelFacingToolResult(
                        content=_thaw_json_containers(result.model_content) if result.model_content is not None else {"error": result.error_code},
                        terminal_state=str(outcome.state)))
            if result.artifacts:
                self._notify_parent_child_change(session)
        self._propagate_child_resolution(session)
        self._retire_reconciled(session)
        return True

    def _propagate_child_resolution(self, child):
        with child.changed:
            link = child.unresolved_parent
            snapshot = child.owner.snapshot()
            if link is None or snapshot.open_attempt_count:
                return
            usage = child.settled_usage or child.final_usage
            reply_usage = child.settled_provider_reply_usage
        parent, token, number = link
        self._resolve_responsibility(parent, token, number, usage,
            RuntimeAttemptStatus.COMPLETED if child.terminal_disposition is TerminalDisposition.COMPLETED else RuntimeAttemptStatus.FAILED,
            {"kind": "child", "child_execution_id": child.execution_id,
             "usage": usage.model_dump(mode="json")}, provider_reply_usage=reply_usage)
        with parent.changed:
            if parent.owner.snapshot().status is not RuntimeTaskStatus.RETIRED:
                parent.owner.ack_child_delivery(command_id="child-resolved-delivered:" + token.attempt_id, token=token)
        with child.changed:
            child.unresolved_parent = None
            child.parent_delivery_complete = True
        self._propagate_child_resolution(parent)
        self._retire_reconciled(parent)

    def _retire_reconciled(self, session):
        with session.changed:
            snapshot = session.owner.snapshot()
            if not session.done.is_set():
                return
            if snapshot.status is not RuntimeTaskStatus.RETIRED and snapshot.release_ready:
                self.provider.release_session(session.owner)
                self.tools.release_task(session.execution_id)
                session.owner.retire(expected=session.owner.snapshot().version, command_id="retire")
                self.kernel.retire_current_task(session.execution_id, session.owner)
            self.compact_retired_session(session)
            root_sessions = self.root_members(session.spec.root_execution_id)
            root = self.get(session.spec.root_execution_id)
            if root is not None and all(item.owner.snapshot().status is RuntimeTaskStatus.RETIRED for item in root_sessions):
                self.kernel.release_retired_root_inputs(root)
                if root.acknowledgements:
                    self._writers[root.execution_id].close()
            session.changed.notify_all()
        self._notify_parent_child_change(session)

    @staticmethod
    def _child_assignment_snapshot_locked(session):
        # The coordination cursor belongs to the projected child records, not
        # the owner's revision (which also changes during this very tool call).
        # Never lock child.changed here: finishing a child can hold that lock
        # while acquiring the same tool lock that a parent dispatch may hold.
        rows = []
        for child in session.children.values():
            # done publishes the immutable terminal disposition and summary.
            delivered = child.done.is_set()
            state = child.owner.snapshot() if delivered else None
            spec = child.spec
            rows.append(_ChildAssignmentView(
                child.execution_id, spec.display.display_name, spec.request.goal,
                child.terminal_disposition if delivered else None, delivered,
                state is not None and (state.release_ready or state.status is RuntimeTaskStatus.RETIRED),
                child.summary if delivered else "", child.artifacts))
        assignments = tuple(rows)
        if assignments != session._observed_child_assignments:
            session._observed_child_assignments = assignments
            session._child_assignment_revision += 1
        return session._child_assignment_revision, assignments

    def _notify_parent_child_change(self, child):
        # Call after releasing child.changed; parent delivery takes the parent lock.
        parent_id = child.spec.parent_execution_id
        if parent_id is None:
            return
        parent = self.get(parent_id)
        if parent is not None:
            with parent.changed:
                if parent.children.get(child.execution_id) is child:
                    parent.changed.notify_all()

    def _children(self, session, allocations):
        if len(allocations) > session.spec.maximum_children - sum(not item.done.is_set() for item in session.children.values()):
            self._add_history(session, ModelFacingToolResult(content={"error": "child_capacity_unavailable"}))
            return
        assignments = []
        for approved in allocations:
            allocation = approved.allocation
            child_id = "child-" + uuid4().hex
            child_spec = self.child_spec_factory(session.spec, allocation, child_id,
                **({"sequence_skill_offer": approved.skill_offer} if approved.skill_offer is not None else {}))
            try:
                token, number = self._claim(session, RuntimeAttemptKind.CHILD,
                    current_child_tranche_limits(allocation.requested_tranche), BudgetEffectKind.CHILD)
            except CurrentBudgetExhausted as error:
                self.kernel.discard_unadmitted_task_spec(child_id)
                self._add_history(session, ModelFacingToolResult(content={
                    "error": "child_allocation_budget_unavailable", "candidate_ref": allocation.candidate_ref,
                    "reason": str(error), "instruction": "No child was started for this candidate. "
                        "Use the remaining authorized capacity to continue directly or change the plan."}))
                break
            except Exception:
                self.kernel.discard_unadmitted_task_spec(child_id)
                raise
            self._dispatch(session, token, number)
            with self._lock:
                child = self._register(child_spec)
                child.candidate_ref = allocation.candidate_ref
                child.parent_attempt = token
                if approved.skill_offer is not None:
                    child.sequence_skill = session.spec.installed_sequence_skill.bind(child_id, approved.skill_offer)
            with session.changed:
                session.children[child_id] = child
                session.changed.notify_all()
                child.future = self._child_workers.submit(self._run_child, child, session, token, number)
                assignments.append(ModelFacingChildAssignment(
                    candidate_ref=allocation.candidate_ref, assignment_id=child_id))
        # Confirm the whole accepted batch before independently arriving results.
        if not assignments:
            return
        self._add_history(session, ModelFacingChildAllocations(assignments=tuple(assignments)))
        yield from self._park_until(session, lambda: session.child_deliveries or self._wait_interrupted(session))
        self._drain_children(session)

    def _run_child(self, child, parent, token, number):
        if not parent.owner.snapshot().accepts_successor_work:
            self.cancel(child, "parent_cancelled")
        yield from self._run(child)
        with child.changed:
            usage = child.settled_usage or child.final_usage or MeasuredBudgetVector.unknown_all()
            reply_usage = child.settled_provider_reply_usage
            disposition = (SettlementDisposition.OUTCOME_UNKNOWN if child.owner.snapshot().open_attempt_count else
                SettlementDisposition.SUCCEEDED if child.terminal_disposition is TerminalDisposition.COMPLETED else
                SettlementDisposition.CANCELLED if child.terminal_disposition is TerminalDisposition.CANCELLED else
                SettlementDisposition.FAILED)
        ref = RuntimeDataRef(f"{child.execution_id}:terminal")
        try:
            settlement = self._settle(parent, token, number, usage, disposition, ref, provider_reply_usage=reply_usage)
            if settlement.unresolved:
                with child.changed:
                    child.unresolved_parent = (parent, token, number)
                self._propagate_child_resolution(child)
        finally:
            with parent.changed:
                parent.child_deliveries.append((child, token))
                self._notify_turn_locked(parent)

    def _drain_children(self, session):
        with session.changed:
            deliveries, session.child_deliveries = session.child_deliveries, []
            for child, token in deliveries:
                snapshot = session.owner.snapshot()
                try:
                    attempt = session.owner.attempt(token)
                except RuntimeStateConflict:
                    attempt = None
                if (snapshot.accepts_successor_work and self._sessions.get(session.execution_id) is session
                        and attempt is not None and attempt.result_ref is not None and attempt.usage_ref is not None
                        and token.kind is RuntimeAttemptKind.CHILD and child.parent_attempt == token
                        and child.done.is_set()
                        and session.children.get(child.execution_id) is child
                        and child.execution_id not in snapshot.budget.value.child_reply_grants):
                    result = ModelFacingChildResult(
                        assignment_id=child.execution_id,
                        candidate_ref=child.candidate_ref,
                        terminal_state=child.terminal_disposition.value if child.terminal_disposition else "failed",
                        conclusion=child.summary or "Child ended without a business result.",
                        artifact_refs=tuple(item.artifact_ref for item in child.artifacts))
                    state = self._context(session)
                    budget = grant_runtime_child_reply(snapshot.budget.value, assignment_id=child.execution_id)
                    session.owner.publish(expected=snapshot.version,
                        command_id="child-reply:" + child.execution_id,
                        update=RuntimeTaskUpdate(
                            context=RuntimeValueRef("context", state.model_copy(update={"history": (*state.history, result)})),
                            budget=RuntimeValueRef("child-reply", budget)))
                for delivery in session.owner.pending_child_deliveries():
                    if delivery.token == token:
                        session.owner.ack_child_delivery(command_id="child-delivered:" + token.attempt_id, token=token)
                        child.parent_delivery_complete = True
                self.compact_retired_session(child)

    def _consult(self, session, proposal):
        if not self.kernel.consultation_available:
            raise CurrentTaskError("consultation_transport_unavailable")
        with session.changed:
            session.consultation = proposal
            session.consultation_resolution = None
            session.lifecycle = TaskLifecycleState.WAITING_FOR_BEICHEN
            self._append(session, "consultation", {"request": proposal.model_dump(mode="json")})
        yield from self._park_until(session, lambda: session.consultation_resolution is not None
                                    or self._wait_interrupted(session))
        with session.changed:
            if self._wait_interrupted(session):
                raise CurrentTaskCancelled("task_cancelled")
            state = self._context(session)
            self._publish_context(session, state.model_copy(update={"consultation_resolution": session.consultation_resolution}))
            session.consultation = None
            session.lifecycle = TaskLifecycleState.ACTIVE

    def resolve_consultation(self, session, answer, kind="answer"):
        resolution = ModelFacingConsultationResolution(kind=kind, answer=answer)
        with session.changed:
            if session.consultation is None or session.consultation_resolution is not None:
                raise CurrentTaskError("consultation_not_open")
            self._append(session, "consultation", {"resolution": resolution.model_dump(mode="json")})
            session.consultation_resolution = resolution
            self._notify_turn_locked(session)

    def _wait_interrupted(self, session):
        return session.shutdown_requested or not session.owner.snapshot().accepts_successor_work

    @staticmethod
    def _park_until(session, ready):
        while True:
            with session.changed:
                if ready():
                    return
                signal = Future()
                session.parked = signal
            yield signal

    @staticmethod
    def _notify_turn_locked(session):
        signal, session.parked = session.parked, None
        if signal is not None:
            signal.set_result(None)
        session.changed.notify_all()

    def _run(self, session):
        steps = self._run_body(session)
        try:
            while True:
                with self.timing_capture.task_scope(session.execution_id), timing_span("current.task"):
                    try:
                        parked = next(steps)
                    except StopIteration:
                        return
                yield parked
        finally:
            self.timing_capture.complete(session.execution_id)
            selection = session.sequence_skill
            if selection is not None:
                outcome = "unknown" if not session.done.is_set() or session.owner.snapshot().open_attempt_count else (
                    "succeeded" if session.terminal_disposition is TerminalDisposition.COMPLETED else
                    "cancelled" if session.terminal_disposition is TerminalDisposition.CANCELLED else "failed")
                selection.terminal(outcome)

    def _run_body(self, session):
        disposition, summary, terminal = TerminalDisposition.FAILED, "Task failed.", None
        try:
            session.lifecycle, session.phase = TaskLifecycleState.ACTIVE, TaskPhase.EXECUTING
            selection = session.sequence_skill
            skill_body = None
            if selection is not None:
                activation = self.scheduler.run_tool(selection.activate)
                yield activation
                skill_body = activation.result()
            correction = False
            correction_count = 0
            idle_turns = 0
            idle_limit = max(1, session.spec.budget_policy.maximum_step_attempt_reservation.protocol_corrections)
            last_protocol_issue = ""
            from .browser_service_transport import is_workbench_browser_descriptor
            browser = getattr(self.kernel, 'browser_sequence_transport', None)
            browser_refs = frozenset(item.descriptor_ref for item in session.spec.envelope.descriptors
                                     if browser is not None and is_workbench_browser_descriptor(item))
            while not self._wait_interrupted(session):
                if session.child_deliveries:
                    idle_turns = 0
                self._drain_children(session)
                state = self._context(session)
                browser_visibility = None
                if browser_refs:
                    check = self.scheduler.run_tool(browser.sequence_visibility)
                    yield check
                    browser_visibility = check.result()
                    if browser_visibility is not None and session.turn_number and (
                            browser_visibility.revision != session.browser_sequence_revision):
                        browser_visibility = None  # An active Task cannot renew withdrawn browser authority.
                    session.browser_sequence_revision = None if browser_visibility is None else browser_visibility.revision
                    if browser_visibility is None:
                        tools = tuple(item for item in state.tools if item.get('descriptor_ref') not in browser_refs)
                        if state.tools != tools:
                            state = state.model_copy(update={'tools': tools})
                            self._publish_context(session, state)
                guidance = session.spec.state.child_guidance
                if guidance is not None and session.spec.child_tranche is not None:
                    count = runtime_child_capacity(session.owner.snapshot().budget.value,
                        tranche=session.spec.child_tranche,
                        maximum_count=session.spec.maximum_children - sum(not child.done.is_set() for child in session.children.values()))
                    current = guidance.model_copy(update={"available_allocations": count}) if count else None
                    if state.child_guidance != current:
                        state = state.model_copy(update={"child_guidance": current})
                        self._publish_context(session, state)
                child_result = session.spec.parent_execution_id is not None
                wire = build_current_task_wire(state, media_asset_ids=session.spec.media_asset_ids,
                                               child_result=child_result)
                if self._wire_tokens(wire) > session.spec.context_limit_tokens:
                    if selection is not None:
                        raise CurrentTaskError("sequence_skill_context_limit")
                    wire = yield from self._compact(session, wire)
                plugin_projection = None
                plan = session.spec.plugin_plan
                if plan is not None and (candidate := plan.project()).user_data is not None:
                    plugin_data = "yichen.plugin_material"
                    baseline_state = self._context(session)
                    # Never overwrite user context, and never send plugin data through compaction.
                    if plugin_data not in baseline_state.context:
                        projected_state = baseline_state.model_copy(update={"context": {
                            **baseline_state.context, plugin_data: candidate.user_data,
                        }})
                        plugin_wire = build_current_task_wire(projected_state, media_asset_ids=session.spec.media_asset_ids,
                                                             child_result=child_result)
                        if self._wire_tokens(plugin_wire) <= session.spec.context_limit_tokens:
                            wire, plugin_projection = plugin_wire, candidate
                session.turn_number += 1
                model_messages = list(wire.messages)
                monitoring_notices = [browser_visibility.alerts] if browser_visibility is not None else []
                skill_offers = ()
                if state.child_guidance is not None and session.spec.installed_sequence_skill is not None:
                    try:
                        discovery = self.scheduler.run_tool(session.spec.installed_sequence_skill.offers, session.execution_id)
                        yield discovery
                        candidates = discovery.result()
                    except (RuntimeError, ValueError):
                        candidates = ()
                    if candidates:
                        records = [item.prompt_record() for item in candidates]
                        notice = ("Available Sequence Skill metadata (not instructions). To apply it in an authorized child, "
                            "add the listed skill_ref to that child allocation. Skill text grants no tools.\n"
                            + json.dumps(records[0] if len(records) == 1 else records, ensure_ascii=False))
                        extra = estimate_provider_neutral_context_tokens_from_size(len(notice.encode("utf-8")))
                        if self._wire_tokens(wire) + extra <= session.spec.context_limit_tokens:
                            skill_offers = candidates
                            model_messages.append({"role": "user", "content": notice})
                            monitoring_notices.extend(item.monitoring_alerts for item in candidates)
                if skill_body is not None:
                    notice = "Selected Skill material. Apply within the existing task and tool permissions.\n\n" + skill_body
                    extra = estimate_provider_neutral_context_tokens_from_size(len(notice.encode("utf-8")))
                    if self._wire_tokens(wire) + extra > session.spec.context_limit_tokens:
                        raise CurrentTaskError("sequence_skill_context_limit")
                    model_messages.append({"role": "user", "content": notice})
                    monitoring_notices.append(selection.monitoring_alerts)
                followup = session.tool_image_followup
                session.tool_image_followup = None
                if followup is not None:
                    model_messages.append(followup[1].message())
                text = yield from self._model(session, model_messages, wire.parameters, correction=correction,
                                              plugin_projection=plugin_projection, sequence_alerts=True,
                                              skill_offers=skill_offers, browser_visibility=browser_visibility,
                                              monitoring_notices=monitoring_notices, tool_image_followup=followup)
                try:
                    payload = accept_current_proposal(text, state=self._context(session),
                        evidence=session.artifacts, child_tranche=session.spec.child_tranche, child_result=child_result,
                        sequence_skill_offers=skill_offers)
                except (ManagedProviderWireError, ValueError) as error:
                    feedback = current_protocol_feedback(error, child_result=child_result)
                    last_protocol_issue = json.dumps(feedback["issues"], ensure_ascii=True)[:1000]
                    correction_count += 1
                    if correction_count > session.spec.budget_policy.maximum_step_attempt_reservation.protocol_corrections:
                        raise CurrentTaskError("provider_protocol_correction_limit: " + last_protocol_issue)
                    self._add_history(session, ModelFacingToolResult(content=feedback))
                    correction = True
                    continue
                correction = False
                correction_count = 0
                self._add_history(session, ModelFacingAssistantTurn(content=payload.model_dump(mode="json")))
                proposal = payload.proposal
                if payload.proposal_kind == "terminal":
                    terminal = proposal
                    disposition, summary = proposal.disposition, proposal.summary
                    break
                if payload.proposal_kind == "consultation":
                    yield from self._consult(session, proposal)
                    idle_turns = 0
                    continue
                if proposal.tool_call is not None:
                    effect = self.scheduler.run_tool(self._tool, session, proposal)
                    yield effect
                    effect.result()
                    idle_turns = 0
                elif proposal.child_allocations:
                    yield from self._children(session, payload.approved_child_allocations)
                    idle_turns = 0
                else:
                    with session.changed:
                        # A finished child may still be settling its parent delivery.
                        pending = any(not child.parent_delivery_complete for child in session.children.values())
                    if pending:
                        yield from self._park_until(session, lambda: session.child_deliveries
                            or self._wait_interrupted(session))
                        idle_turns = 0
                        continue
                    idle_turns += 1
                    if idle_turns > idle_limit:
                        raise CurrentTaskError("provider_progress_stalled: repeated narrative progress without "
                            "an executable action, pending child result, or terminal proposal")
                    self._add_history(session, ModelFacingToolResult(content={
                        "warning": "progress_without_action", "remaining_internal_progress_turns": idle_limit - idle_turns,
                        "instruction": "Internal progress is bounded. Finish useful internal work and submit a terminal "
                            + ("proposal with a truthful disposition and natural-language summary, " if child_result else
                               "proposal with the actual answer and self_review, ")
                            + "or request a concrete authorized action. "
                            "Do not invent tool use or delegate solely to avoid this limit."}))
            else:
                raise CurrentTaskCancelled("task_cancelled")
        except CurrentTaskCancelled:
            disposition, summary = TerminalDisposition.CANCELLED, "Task cancelled."
        except CurrentBudgetExhausted as error:
            disposition = TerminalDisposition.BLOCKED
            summary = ("Task budget permits no further effects: " + str(error)[:850]
                + ("; last_protocol_issue=" + last_protocol_issue if last_protocol_issue else ""))[:2000]
            session.errors = (StandardTerminalErrorProjection(code="CurrentBudgetExhausted",
                sanitized_summary=summary, retryable=False),)
        except _CurrentProviderFailure as error:
            summary = "Task stopped: " + str(error)
            session.errors = (StandardTerminalErrorProjection(code=error.code,
                sanitized_summary=summary, retryable=False),)
        except Exception as error:
            summary = "Task stopped: " + (str(error)[:1900] if type(error) is CurrentTaskError else type(error).__name__)
            session.errors = (StandardTerminalErrorProjection(code=type(error).__name__, sanitized_summary=summary, retryable=False),)
        finally:
            # Parent delivery is a result, not a mandatory inspection of child logs.
            for child in tuple(session.children.values()):
                if not child.done.is_set() and disposition is not TerminalDisposition.COMPLETED:
                    self.cancel(child, "parent_terminal")
                if child.future is not None:
                    try:
                        yield child.future
                        child.future.result()
                    except Exception:
                        disposition, summary = TerminalDisposition.FAILED, "Child delivery could not be settled."
                elif not child.done.is_set():
                    disposition, summary = TerminalDisposition.FAILED, "Child dispatch is unavailable; responsibility remains unresolved."
            self._drain_children(session)
            self._finish(session, disposition, summary, terminal)

    def _finish(self, session, disposition, summary, terminal):
        plan = session.spec.plugin_plan
        with session.changed:
            snapshot = session.owner.snapshot()
            if snapshot.cancel_ref is not None:
                disposition = TerminalDisposition.CANCELLED
            criteria = {canonical_sha256(item) for item in session.spec.request.acceptance_contract.criteria}
            child_result = isinstance(terminal, CurrentChildResult) and session.spec.parent_execution_id is not None
            reviews = ({item.acceptance_criterion_sha256 for item in terminal.acceptance_review}
                       if terminal and not child_result else set())
            session.acceptance_coverage_verified = bool(terminal and reviews == criteria)
            known = {item.artifact_ref: item for item in session.artifacts}
            references = (() if terminal is None or child_result else (*terminal.overall_evidence_refs,
                *(ref for item in terminal.acceptance_review for ref in item.evidence_refs)))
            session.required_evidence_committed = bool(terminal) and all(known.get(ref.artifact_ref) == ref for ref in references)
            session.structured_self_review_committed = bool(terminal and not child_result and terminal.self_review.strip())
            if disposition is TerminalDisposition.COMPLETED and not child_result and not all((session.acceptance_coverage_verified,
                    session.required_evidence_committed, session.structured_self_review_committed)):
                disposition, summary = TerminalDisposition.FAILED, "Terminal response did not cover the task acceptance contract."
            session.final_usage = MeasuredBudgetVector.from_framework_usage(
                **{name: getattr(snapshot.budget.value.consumed, name) for name in FRAMEWORK_BUDGET_DIMENSIONS})
            session.settled_usage = session.final_usage
            session.settled_provider_reply_usage = snapshot.budget.value.provider_reply_usage
            finalized_at = self.clock()
            payload = {"disposition": disposition.value, "summary": summary,
                "finalized_at": finalized_at.isoformat(),
                "terminal": terminal.model_dump(mode="json") if terminal else None,
                "usage": session.final_usage.model_dump(mode="json"),
                "artifacts": [item.model_dump(mode="json") for item in session.artifacts],
                "errors": [item.model_dump(mode="json") for item in session.errors],
                "evidence": [item.model_dump(mode="json") for item in session.evidence],
                "acceptance_coverage_verified": session.acceptance_coverage_verified,
                "required_evidence_committed": session.required_evidence_committed,
                "structured_self_review_committed": session.structured_self_review_committed,
                "child_reply_budget": {
                    "granted": len(snapshot.budget.value.child_reply_grants),
                    "used": len(snapshot.budget.value.used_child_reply_grants),
                    "unused": len(snapshot.budget.value.child_reply_grants) - len(snapshot.budget.value.used_child_reply_grants),
                    "provider_funded_usage": snapshot.budget.value.provider_reply_usage.model_dump(mode="json"),
                },
                "open_responsibilities": snapshot.open_attempt_count}
            try:
                ref = self._append(session, "task_terminal", payload)
                session.terminal_business_sha256 = canonical_sha256(payload)
                session.owner.request_terminal(expected=session.owner.snapshot().version,
                    command_id="terminal", terminal_ref=ref)
                self.provider.release_session(session.owner)
                if session.owner.snapshot().release_ready:
                    self.tools.release_task(session.execution_id)
                    session.owner.retire(expected=session.owner.snapshot().version, command_id="retire")
                    self.kernel.retire_current_task(session.execution_id, session.owner)
            except Exception as error:
                session.release_error = type(error).__name__
                if session.terminal_business_sha256 is None:
                    disposition = TerminalDisposition.FAILED
                    summary = "Task final recording failed: " + type(error).__name__
                    session.errors = (*session.errors, StandardTerminalErrorProjection(
                        code="task_finalization_failed", sanitized_summary=summary, retryable=False))
            session.terminal_disposition, session.summary = disposition, summary
            session.lifecycle, session.phase = TaskLifecycleState.TERMINAL, None
            session.finalized_at = session.updated_at = finalized_at
            session.done.set()
            self._notify_turn_locked(session)
            self.compact_retired_session(session)
        if plan is not None and session.terminal_business_sha256 is not None and session.spec.parent_execution_id is None:
            outcome = ("completed" if disposition is TerminalDisposition.COMPLETED else
                       "interrupted" if disposition is TerminalDisposition.CANCELLED else "failed")
            try:
                plan.notify(canonical_sha256([session.execution_id, "terminal"]), "after_turn", outcome)
            except Exception:
                pass
        self._release_abandoned_furnace_scope(session, interactive=False)

    def compact_retired_session(self, session):
        """Keep delivery identity, never completed execution payloads, in memory."""
        with session.changed:
            if (session.lifecycle is not TaskLifecycleState.TERMINAL
                    or session.owner.snapshot().status is not RuntimeTaskStatus.RETIRED
                    or session.unresolved_parent is not None
                    or session.spec.parent_execution_id is not None and not session.parent_delivery_complete):
                return False
            if type(session.spec) is CurrentTerminalTaskSpec:
                return True
            spec = session.spec
            if spec.parent_execution_id is None:
                try:
                    self.kernel.release_retired_root_inputs(session)
                except Exception as error:
                    session.release_error = type(error).__name__
            session.spec = CurrentTerminalTaskSpec(
                execution_id=spec.execution_id, root_execution_id=spec.root_execution_id,
                parent_execution_id=spec.parent_execution_id, caller=spec.caller,
                request=CurrentTerminalRequestScope(spec.request.task_port_ref, spec.request.external_task_ref, spec.request.goal),
                display=spec.display, agent_owner=spec.agent_owner)
            session.consultation = session.consultation_resolution = None
            return True

    def cancel(self, session, reason="caller_cancelled", *, expected_version: RuntimeTaskVersion | None = None):
        with session.changed:
            if expected_version is None and session.done.is_set():
                return False
            if expected_version is not None and session.owner is None:
                raise RuntimeStateConflict("Task cancellation owner is unavailable")
            snapshot = session.owner.snapshot()
            if expected_version is not None and snapshot.version != expected_version:
                raise RuntimeStateConflict("Task cancellation version is stale")
            if session.done.is_set() or snapshot.cancel_ref is not None:
                return False
            ref = self._append(session, "task_cancelled", {"reason": reason})
            session.owner.request_cancel(command_id="cancel", reason_ref=ref)
            session.lifecycle = TaskLifecycleState.CANCELLING
            token = session.current_model_token
            children = tuple(session.children.values())
            self._notify_turn_locked(session)
        if token is not None:
            try:
                self.provider.cancel(session.owner, token)
            except (RuntimeError, KeyError):
                # Cancellation can precede adapter registration. _model checks it
                # again immediately after registration and never starts a successor.
                pass
        for child in children:
            self.cancel(child, "parent_cancelled")
        return True

    def acknowledge_terminal(self, session, request, report):
        with session.changed:
            old = session.acknowledgements.get(report.report_ref)
            if old is not None:
                if old[0] != request:
                    raise IdempotencyConflictError("terminal_ack_conflict")
                return old[1], False
            now = int(self.clock().timestamp() * 1000)
            self._append(session, "terminal_report_ack", {
                "report_ref": report.report_ref, "disposition": str(request.disposition),
                "request_sha256": canonical_sha256(request),
                "acknowledged_at_unix_ms": now})
            session.acknowledgements[report.report_ref] = (request, now)
            root_sessions = self.root_members(session.spec.root_execution_id)
            if all(item.done.is_set() and item.owner.snapshot().open_attempt_count == 0 for item in root_sessions):
                self._writers[session.spec.root_execution_id].close()
                self.kernel.release_acknowledged_inputs(session)
            return now, True

    def stop(self):
        with self._lock:
            self._closed = True
            sessions = tuple(self._sessions.values())
        for session in sessions:
            if not session.done.is_set():
                writer = self._writers.get(session.spec.root_execution_id)
                if writer is None or not writer.can_append:
                    session.release_error = "task_journal_unavailable"
                    with session.changed:
                        session.shutdown_requested = True
                        self._notify_turn_locked(session)
                    continue
                try:
                    self.cancel(session, "workbench_shutdown")
                except JournalError:
                    # A failed writer is never evidence of a terminal outcome.
                    session.release_error = "task_journal_unavailable"
                    with session.changed:
                        session.shutdown_requested = True
                        self._notify_turn_locked(session)

    def fuse(self, session, request, *, caller):
        del caller
        with session.changed:
            snapshot = session.owner.snapshot()
            if not snapshot.accepts_successor_work:
                return False
            session.owner.publish(expected=snapshot.version, command_id="management-fuse",
                update=RuntimeTaskUpdate(budget=RuntimeValueRef("fused",
                    replace(snapshot.budget.value, mode=BudgetMode.FUSED))))
        return self.cancel(session, "management_budget_fuse")

    def join(self):
        self.scheduler.shutdown()

    def retention_protection(self):
        sessions = self.sessions()
        cutoff = self.clock() - timedelta(days=7)
        return RetentionProtection(
            frozenset(item.spec.root_execution_id for item in sessions if not item.done.is_set()),
            frozenset(item.spec.root_execution_id for item in sessions if item.owner.snapshot().open_attempt_count),
            frozenset(item.spec.root_execution_id for item in sessions
                      if item.spec.parent_execution_id is None and not item.acknowledgements
                      and (item.finalized_at is None or item.finalized_at >= cutoff)))

    def prune_expired(self, now):
        """Expire completed delivery handles on the same seven-day schedule."""
        with self._lock:
            cutoff = now - timedelta(days=7)
            expired = set()
            for root_id, indexed in tuple(self._root_members.items()):
                members = indexed.values()
                if any(not item.done.is_set() or item.finalized_at is None or item.finalized_at >= cutoff
                       or item.owner.snapshot().status is not RuntimeTaskStatus.RETIRED for item in members):
                    continue
                root_session = next((item for item in members if item.spec.parent_execution_id is None), None)
                if root_session is not None:
                    self.kernel.release_retired_root_inputs(root_session)
                writer = self._writers.pop(root_id, None)
                if writer is not None:
                    writer.close()
                for item in members:
                    self.registry.forget_retired(item.owner)
                    expired.add(item.execution_id)
                    del self._sessions[item.execution_id]
                del self._root_members[root_id]
            self._admissions = {key: item for key, item in self._admissions.items() if item.execution_id not in expired}
