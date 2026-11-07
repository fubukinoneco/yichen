"""One process-local task loop and one business journal per root task.

The coordinator never reads a journal to decide the next operation. Provider
completion, child delivery, consultation and cancellation wake blocked workers;
an idle task has no polling loop. Only adapters can perform physical effects.
"""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field, replace
from datetime import datetime, timedelta, timezone
from enum import Enum
from threading import Condition, Event, RLock
import json
import time
from typing import Any
from uuid import uuid4

from ..contracts import JobRequest, Operation
from .budget import (
    BudgetLimitVector, BudgetMode, BudgetPolicySnapshot, ReservationKind, SettlementDisposition,
)
from .business_journal import BusinessJournal, JournalError, RetentionProtection
from .contracts import (
    AgentExecutionOwner, BudgetVector, TaskLifecycleState, TaskPhase,
    TerminalDisposition, canonical_sha256,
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
from .provider_media import MaterializedProviderInputs
from .standard_port_contracts import StandardTaskDisplaySnapshot, StandardTaskSubmitRequest, StandardTerminalErrorProjection
from .task_runtime_protocol import CurrentChildResult, accept_current_proposal, current_protocol_feedback
from .task_runtime_provider import current_provider_failure_code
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


class CurrentTaskError(RuntimeError):
    pass


class IdempotencyConflictError(CurrentTaskError):
    pass


class CurrentTaskCancelled(CurrentTaskError):
    pass


class CurrentBudgetExhausted(CurrentTaskError):
    pass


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
    children: dict = field(default_factory=dict)
    candidate_ref: str | None = None
    child_deliveries: list = field(default_factory=list)
    done: Event = field(default_factory=Event)
    changed: Condition = field(default_factory=lambda: Condition(RLock()))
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

    @property
    def execution_id(self):
        return self.spec.execution_id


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
        self._admissions = {}
        self._writers = {}
        self._closed = False
        self._main_workers = ThreadPoolExecutor(max_workers=max(1, max_active_tasks), thread_name_prefix="llm-task")
        self._child_workers = ThreadPoolExecutor(max_workers=64, thread_name_prefix="llm-child")

    def sessions(self):
        with self._lock:
            return tuple(self._sessions.values())

    def get(self, execution_id):
        with self._lock:
            return self._sessions.get(execution_id)

    def admit(self, caller, request: StandardTaskSubmitRequest, *, tool_attachment=None):
        from .task_runtime_attachments import TrustedTaskToolAttachment, task_submission_sha256
        if tool_attachment is not None:
            if type(tool_attachment) is not TrustedTaskToolAttachment:
                raise ValueError("temporary tools require a trusted host attachment")
            tool_attachment.validate_submission(caller, request)
        key = (*_scope(caller), request.task_port_ref, request.caller_idempotency_key)
        request_sha256 = task_submission_sha256(request,
            None if tool_attachment is None else tool_attachment.metadata)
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
            spec = (self.spec_factory(caller, request, execution_id) if tool_attachment is None
                else self.spec_factory(caller, request, execution_id, tool_attachment=tool_attachment))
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
            self._sessions[spec.execution_id] = session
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
            self._sessions[spec.execution_id] = session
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
            if not snapshot.accepts_successor_work:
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
                for name in FRAMEWORK_BUDGET_DIMENSIONS:
                    required = getattr(requested, name)
                    remaining = getattr(grant.state.remaining, name).value
                    soft = getattr(grant.state.soft_remaining, name)
                    if remaining is None:
                        reasons.append(name + "=unknown")
                    elif required > remaining or required > soft:
                        reasons.append(f"{name}(required={required},remaining={remaining},soft={soft})")
                raise CurrentBudgetExhausted(
                    f"budget_reservation_refused:{grant.decision.value}; effect={effect_kind.value}; "
                    f"mode={grant.state.mode.value}; full_reservation_required; "
                    + ", ".join(reasons or grant.state.fuse_dimensions))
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

    def _model(self, session, messages, parameters, *, correction=False):
        with self.timing_capture.task_scope(session.execution_id), timing_span("current.model"):
            return self._model_body(session, messages, parameters, correction=correction)

    def _model_body(self, session, messages, parameters, *, correction=False):
        token, number = self._claim(session, RuntimeAttemptKind.MODEL,
            current_provider_reservation(session.spec.budget_policy, correction=correction),
            BudgetEffectKind.PROVIDER, protocol_correction=correction)
        media = session.spec.materialized_inputs
        request_input = {"messages": _thaw_json_containers(messages)}
        if media is not None:
            request_input = media.extend_input(request_input)
        request = JobRequest.model_construct(job_id=session.execution_id,
            step_id=token.attempt_id, operation=Operation.CHAT, **session.spec.route,
            required_capabilities=list(media.required_capabilities) if media is not None else [],
            input=request_input, parameters=_thaw_json_containers({**session.spec.parameters, **parameters}))
        started = time.monotonic_ns()
        bytes_before = session.journal_bytes
        boundary = {"request": False, "response": None}

        def observe(kind, payload):
            ref = self._append(session, kind, payload, attempt_id=token.attempt_id)
            if kind == "model_request":
                boundary["request"] = True
            else:
                boundary["response"] = ref

        submitted = False
        result = None
        observed_failure = None
        stage = _CurrentProviderFailureStage.SUBMIT
        try:
            self._dispatch(session, token, number)
            with session.changed:
                session.current_model_token = token
            self.provider.submit(session.owner, token, request, wire_observer=observe)
            submitted = True
            if not session.owner.snapshot().accepts_successor_work:
                self.provider.cancel(session.owner, token)
            stage = _CurrentProviderFailureStage.WAIT
            result = self.provider.wait(session.owner, token)
        except Exception as error:
            failure = _CurrentProviderFailure(token, stage, error)
            observed_failure = failure
            registration = self.provider.submission_outcome(session.owner, token)
            if submitted or registration.state.value == "registered":
                # A submitted job remains the adapter's responsibility; never retry it.
                recovery_failure = None
                try:
                    self.provider.cancel(session.owner, token)
                    result = self.provider.wait(session.owner, token)
                except Exception as recovery_error:
                    recovery_failure = _CurrentProviderFailure(token, _CurrentProviderFailureStage.WAIT, recovery_error)
                self._append(session, "model_response", {"error": failure.diagnostic(),
                    "submission_state": registration.state.value,
                    "physically_started": registration.execution_started}, attempt_id=token.attempt_id)
                if recovery_failure is not None:
                    raise recovery_failure from None
            else:
                unknown = registration.state.value != "not_registered"
                ref = self._append(session, "external_outcome_unknown" if unknown else "model_response",
                    {"error": failure.diagnostic(), "submission_state": registration.state.value,
                     "physically_started": registration.execution_started},
                    attempt_id=token.attempt_id)
                self._settle(session, token, number,
                    MeasuredBudgetVector.unknown_all() if unknown else MeasuredBudgetVector.known_zero(),
                    SettlementDisposition.OUTCOME_UNKNOWN if unknown else SettlementDisposition.FAILED_NOT_EXECUTED, ref)
                raise failure from None
        finally:
            with session.changed:
                session.current_model_token = None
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
            ref = self._append(session, "model_response", {
                "error": terminal_failure.diagnostic() if terminal_failure is not None else None,
                "state": result.get("state"), "wire_response_received": False,
            }, attempt_id=token.attempt_id)
        self._settle(session, token, number, usage, disposition, ref)
        self.provider.consume_terminal(session.owner, token)
        if not session.owner.snapshot().accepts_successor_work:
            raise CurrentTaskCancelled("task_cancelled")
        if terminal_failure is not None:
            raise terminal_failure
        text = output.get("data", {}).get("text")
        if not isinstance(text, str):
            raise _CurrentProviderFailure(token, _CurrentProviderFailureStage.RESPONSE)
        return text

    def _compact(self, session, wire):
        state = self._context(session)
        if not state.history:
            raise CurrentTaskError("fixed_context_exceeds_model_limit")
        source = wire.messages[1]["content"]
        if not isinstance(source, str):
            source = source[0]["text"]
        note = self._model(session, [
            {"role": "system", "content": (
                "Compress the task history into a concise factual working note. "
                "Preserve completed actions, exact results and artifact references, "
                "unresolved work, accepted Child candidate_ref/assignment_id pairs "
                "still awaiting results, decisions and constraints. Do not execute tools. "
                "Return only the note; do not claim unperformed work.")},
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
        call = proposal.tool_call
        profile = session.spec.budget_policy.tool_attempt_profile(call.descriptor_ref)
        if profile is None:
            self._add_history(session, ModelFacingToolResult(content={"error": "tool_not_authorized"}))
            return
        try:
            token, number = self._claim(session, RuntimeAttemptKind.TOOL, profile.reservation, BudgetEffectKind.TOOL)
        except CurrentBudgetExhausted:
            self._add_history(session, ModelFacingToolResult(content={"error": "tool_budget_unavailable", "executed": False}))
            return
        with session.changed:
            snapshot = session.owner.snapshot()
            dispatched = dispatch_runtime_budget(snapshot.budget.value,
                reservation_number=number, attempt_ref=token.attempt_id)
            disclosure = self.kernel.configuration.tool_registry.disclose_step_tools(
                envelope=session.spec.envelope, step_id=token.attempt_id,
                descriptor_refs=session.spec.envelope.descriptor_refs,
                policy_receipt_ref=session.spec.envelope.policy_ref)
        request_ref = None

        def before(request):
            nonlocal request_ref
            request_ref = self._append(session, "tool_request", request.model_dump(mode="json"), attempt_id=token.attempt_id)

        try:
            result = self.tools.execute(owner=session.owner, expected=snapshot.version,
                token=token, disclosure=disclosure, step_id=token.attempt_id,
                call_ref=token.attempt_id, descriptor_ref=call.descriptor_ref,
                arguments=call.arguments, disclosed_artifacts=session.artifacts,
                idempotency_key=token.attempt_id,
                deadline_unix_ms=time.time_ns() // 1_000_000 + profile.timeout_ms,
                dispatched_budget=RuntimeValueRef("tool-dispatched", dispatched), before_dispatch=before)
        except Exception:
            started = session.owner.attempt(token).status is not RuntimeAttemptStatus.CLAIMED
            ref = self._append(session, "tool_result", {"error": "tool_adapter_failed", "outcome_known": not started},
                attempt_id=token.attempt_id)
            settlement = self._settle(session, token, number,
                MeasuredBudgetVector.unknown_all() if started else MeasuredBudgetVector.known_zero(),
                SettlementDisposition.OUTCOME_UNKNOWN if started else SettlementDisposition.FAILED_NOT_EXECUTED, ref)
            self._add_history(session, ModelFacingToolResult(content={
                "error": "tool_adapter_failed", "outcome_known": not started}))
            if settlement.unresolved:
                self._watch_tool_responsibility(session, token, number)
            return
        outcome = result.outcome
        payload = (outcome.model_dump(mode="json") if outcome is not None else
                   {"error": result.error_code, "executed": False})
        ref = self._append(session, "tool_result", payload, attempt_id=token.attempt_id)
        usage = outcome.cumulative_usage if outcome is not None else MeasuredBudgetVector.known_zero()
        disposition = (SettlementDisposition.FAILED_NOT_EXECUTED if not result.dispatched else
            SettlementDisposition.OUTCOME_UNKNOWN if outcome is None or not outcome.outcome_known else
            SettlementDisposition.SUCCEEDED if str(outcome.state) == "succeeded" else SettlementDisposition.FAILED)
        settlement = self._settle(session, token, number, usage, disposition, ref)
        with session.changed:
            session.artifacts = (*session.artifacts, *result.artifacts)
            if result.artifacts and session.owner.snapshot().accepts_successor_work:
                state = self._context(session)
                self._publish_context(session, state.model_copy(update={"evidence_refs": tuple(
                    dict.fromkeys((*state.evidence_refs, *(item.artifact_ref for item in result.artifacts))))}))
        self._add_history(session, ModelFacingToolResult(
            content=_thaw_json_containers(result.model_content) if result.model_content is not None else {"error": result.error_code},
            terminal_state=str(outcome.state) if outcome is not None else "failed"))
        if settlement.unresolved:
            self._watch_tool_responsibility(session, token, number)

    def _watch_tool_responsibility(self, session, token, number):
        if self.tools.owns_responsibility(owner=session.owner, token=token):
            self.kernel.responsibility_observer.watch(owner=session.owner, token=token,
                on_result=lambda result: self.reconcile_tool_result(session, token, number, result))

    def _resolve_responsibility(self, session, token, number, usage, outcome, payload, *, provider_reply_usage=None):
        with session.changed:
            snapshot = session.owner.snapshot()
            if snapshot.status is RuntimeTaskStatus.RETIRED or session.owner.attempt(token).status is not RuntimeAttemptStatus.UNKNOWN:
                return False
            prior = snapshot.budget.value.reservation(number)
            ref = RuntimeDataRef(f"{session.execution_id}:{session.sequence + 1}")
            settlement = settle_runtime_budget(snapshot.budget.value,
                reservation_number=number, attempt_ref=token.attempt_id, usage=usage,
                measurement_ref=ref.reference, disposition=SettlementDisposition.RECONCILED,
                reconciliation_of=prior.measurement_ref, provider_reply_usage=provider_reply_usage)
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
            root_sessions = [item for item in self.sessions() if item.spec.root_execution_id == session.spec.root_execution_id]
            root = next(item for item in root_sessions if item.spec.parent_execution_id is None)
            if all(item.owner.snapshot().status is RuntimeTaskStatus.RETIRED for item in root_sessions):
                self.kernel.release_retired_root_inputs(root)
                if root.acknowledgements:
                    self._writers[root.execution_id].close()
            session.changed.notify_all()

    def _children(self, session, allocations):
        if len(allocations) > session.spec.maximum_children - sum(not item.done.is_set() for item in session.children.values()):
            self._add_history(session, ModelFacingToolResult(content={"error": "child_capacity_unavailable"}))
            return
        assignments = []
        for allocation in allocations:
            child_id = "child-" + uuid4().hex
            child_spec = self.child_spec_factory(session.spec, allocation, child_id)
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
                session.children[child_id] = child
                child.future = self._child_workers.submit(self._run_child, child, session, token, number)
                assignments.append(ModelFacingChildAssignment(
                    candidate_ref=allocation.candidate_ref, assignment_id=child_id))
        # Confirm the whole accepted batch before independently arriving results.
        if not assignments:
            return
        self._add_history(session, ModelFacingChildAllocations(assignments=tuple(assignments)))
        with session.changed:
            session.changed.wait_for(lambda: session.child_deliveries or not session.owner.snapshot().accepts_successor_work)
        self._drain_children(session)

    def _run_child(self, child, parent, token, number):
        self._run(child)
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
                parent.changed.notify_all()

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
            session.changed.wait_for(lambda: session.consultation_resolution is not None
                                    or not session.owner.snapshot().accepts_successor_work)
            if not session.owner.snapshot().accepts_successor_work:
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
            session.changed.notify_all()

    def _run(self, session):
        try:
            with self.timing_capture.task_scope(session.execution_id), timing_span("current.task"):
                self._run_body(session)
        finally:
            self.timing_capture.complete(session.execution_id)

    def _run_body(self, session):
        disposition, summary, terminal = TerminalDisposition.FAILED, "Task failed.", None
        try:
            session.lifecycle, session.phase = TaskLifecycleState.ACTIVE, TaskPhase.EXECUTING
            correction = False
            correction_count = 0
            idle_turns = 0
            idle_limit = max(1, session.spec.budget_policy.maximum_step_attempt_reservation.protocol_corrections)
            last_protocol_issue = ""
            while session.owner.snapshot().accepts_successor_work:
                if session.child_deliveries:
                    idle_turns = 0
                self._drain_children(session)
                state = self._context(session)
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
                    wire = self._compact(session, wire)
                session.turn_number += 1
                text = self._model(session, list(wire.messages), wire.parameters, correction=correction)
                try:
                    payload = accept_current_proposal(text, state=self._context(session),
                        evidence=session.artifacts, child_tranche=session.spec.child_tranche, child_result=child_result)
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
                    self._consult(session, proposal)
                    idle_turns = 0
                    continue
                if proposal.tool_call is not None:
                    self._tool(session, proposal)
                    idle_turns = 0
                elif proposal.child_allocations:
                    self._children(session, proposal.child_allocations)
                    idle_turns = 0
                else:
                    with session.changed:
                        # A finished child may still be settling its parent delivery.
                        pending = any(not child.parent_delivery_complete for child in session.children.values())
                        if pending:
                            session.changed.wait_for(lambda: session.child_deliveries
                                or not session.owner.snapshot().accepts_successor_work)
                    if pending:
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
                if not child.done.is_set():
                    if disposition is not TerminalDisposition.COMPLETED:
                        self.cancel(child, "parent_terminal")
                    child.done.wait()
                if child.future is not None:
                    try:
                        child.future.result()
                    except Exception:
                        disposition, summary = TerminalDisposition.FAILED, "Child delivery could not be settled."
            self._drain_children(session)
            self._finish(session, disposition, summary, terminal)

    def _finish(self, session, disposition, summary, terminal):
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
            session.changed.notify_all()
            self.compact_retired_session(session)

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
            session.changed.notify_all()
        if token is not None:
            try:
                self.provider.cancel(session.owner, token)
            except RuntimeError:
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
            root_sessions = [item for item in self.sessions() if item.spec.root_execution_id == session.spec.root_execution_id]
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
                    continue
                try:
                    self.cancel(session, "workbench_shutdown")
                except JournalError:
                    # A failed writer is never evidence of a terminal outcome.
                    session.release_error = "task_journal_unavailable"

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
        self._main_workers.shutdown(wait=True)
        self._child_workers.shutdown(wait=True)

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
            roots = {}
            for session in self._sessions.values():
                roots.setdefault(session.spec.root_execution_id, []).append(session)
            expired = set()
            for root_id, members in roots.items():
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
            self._admissions = {key: item for key, item in self._admissions.items() if item.execution_id not in expired}
