"""Kernel-owned physical tools for current tasks, without effect ledgers.

The owner grants dispatch exactly once. A backend result is evidence, not a
command to advance/cancel the task; the caller publishes accounting and results.
"""
from __future__ import annotations

from dataclasses import dataclass
import time
import threading
from typing import Mapping

from .artifacts import ArtifactEncoding
from .contracts import AgentExecutionOwner, ArtifactRef, ErrorEnvelope, ToolAttemptState, ToolExecutionDisposition, _freeze_json_containers, _thaw_json_containers
from .generated_digests import create_with_digests
from .measurements import FRAMEWORK_BUDGET_DIMENSIONS, MeasuredBudgetVector, MeasurementProvenance, MeasurementSourceKind, MeasurementState
from .task_runtime_budget import BudgetEffectKind, RuntimeBudgetState, RuntimeReservationStatus
from .task_runtime_state import KEEP, RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeAttemptToken, RuntimeTaskOwner, RuntimeTaskRegistry, RuntimeTaskStatus, RuntimeTaskVersion
from .tools.descriptors import ToolAvailabilityState, ToolSourceKind, canonical_tool_sha256
from .tools.execution_context import ToolBackendExecutionContext, ToolExecutionContextError, bind_disclosed_source_artifacts, source_artifact_fence_sha256
from .tools.registry import StepToolDisclosure, TaskToolEnvelope
from .tools.result_projection import CanonicalToolOutcome, ProjectedToolResult
from .tools.tool_attempt_records import ToolBackendOutcome

_MAX_SINGLE_MANAGED_TOOL_MODEL_BYTES = 64 * 1024


@dataclass(frozen=True, slots=True)
class _CurrentToolScope:
    owner: RuntimeTaskOwner
    envelope: TaskToolEnvelope
    agent_owner: AgentExecutionOwner
    interactive: bool


@dataclass(frozen=True, slots=True)
class CurrentToolBackendRequest:
    execution_id: str
    owner_epoch: str
    generation: int
    step_id: str
    attempt_ref: str
    call_ref: str
    descriptor_ref: str
    descriptor_sha256: str
    arguments: Mapping
    source_artifacts: tuple[ArtifactRef, ...]
    idempotency_key: str
    timeout_ms: int
    deadline_unix_ms: int
    request_sha256: str

    def model_dump(self, *, mode="python"):
        return {name: (_thaw_json_containers(value) if name == "arguments" else
                       [item.model_dump(mode=mode) for item in value] if name == "source_artifacts" else value)
                for name in self.__dataclass_fields__ for value in (getattr(self, name),)}


@dataclass(frozen=True, slots=True)
class CurrentToolResult:
    request: CurrentToolBackendRequest | None
    outcome: ToolBackendOutcome | None
    projected_result: ProjectedToolResult | None
    error_code: str | None
    dispatched: bool
    model_content: object | None = None
    artifacts: tuple[ArtifactRef, ...] = ()


def tool_outcome_is_resolved(outcome):
    return bool(outcome is not None and outcome.outcome_known
                and not outcome.cumulative_usage.unknown_dimensions()
                and all(getattr(outcome.cumulative_usage, name).state is MeasurementState.KNOWN
                        for name in FRAMEWORK_BUDGET_DIMENSIONS))


class CurrentToolProjector:
    """One bounded model value, no canonical/model/UI/ledger artifact copies."""
    def __init__(self, *, policies=None):
        self._policies = dict(policies or {})

    def project_current(self, *, descriptor, outcome, single_result_budget_bytes=0):
        from .artifacts import _model_safe_json_value, _bound_projection, ProjectionSurface
        from .task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF
        from .tools.result_projection import default_tool_output_projection_policy
        from .tools.web import WebArtifactProjector, WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF, _web_projection_policy
        policy = self._policies.get((descriptor.output_projector_ref, descriptor.output_projector_revision))
        extra_allowance = 0
        if policy is None:
            policy = (_web_projection_policy(descriptor.output_projector_ref)
                      if descriptor.descriptor_ref in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF, WEB_BODY_DESCRIPTOR_REF}
                      else default_tool_output_projection_policy())
            extra_allowance = min(single_result_budget_bytes, _MAX_SINGLE_MANAGED_TOOL_MODEL_BYTES)
        payload = _thaw_json_containers(outcome.payload)
        if descriptor.descriptor_ref in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF} and isinstance(payload, Mapping) and payload.get("kind") in {"web_search_snapshot", "web_open_result"}:
            payload = WebArtifactProjector().project_current_payload(payload, policy=policy)
        # Paged body text was redacted before storage. A second pass on a
        # fragment could change its text at the range boundary.
        excerpt = payload.pop("body_excerpt", None) if _current_web_body_projection(descriptor, outcome) else None
        content = _model_safe_json_value({
            "surface": "model", "result_ref": outcome.result_ref,
            "status": outcome.state.value, "disposition": outcome.disposition.value,
            "executed": outcome.executed, "effect": outcome.effect,
            "outcome_known": outcome.outcome_known, "result": payload,
            "error": None if outcome.error is None else outcome.error.model_dump(mode="json"),
        })
        if excerpt is not None:
            content["result"]["body_excerpt"] = excerpt
        bounded, _ = _bound_projection(content, max_bytes=max(policy.model_max_bytes, extra_allowance),
            secondary_bytes=policy.secondary_model_max_bytes, surface=ProjectionSurface.MODEL)
        return bounded.payload


def _current_web_body_projection(descriptor, outcome):
    from .task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF, WEB_BODY_OPEN_PROJECTION
    from .tools.web import WEB_OPEN_DESCRIPTOR_REF

    return (descriptor.descriptor_ref == WEB_BODY_DESCRIPTOR_REF
            or (descriptor.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF and isinstance(outcome.payload, Mapping)
                and outcome.payload.get("kind") == WEB_BODY_OPEN_PROJECTION))


def _dispatched_tool_reservation(budget, attempt_ref):
    if budget is None or type(budget.value) is not RuntimeBudgetState:
        return None
    return next((item for item in budget.value.reservations if item.attempt_ref == attempt_ref
                 and item.effect_kind is BudgetEffectKind.TOOL
                 and item.status is RuntimeReservationStatus.DISPATCHED), None)


class _CurrentCancellation:
    def __init__(self, runtime, owner, token, deadline, monotonic_ns):
        self.runtime, self.owner, self.token = runtime, owner, token
        self.deadline, self.monotonic_ns = deadline, monotonic_ns
        self.reason_code = None

    def is_set(self):
        if self.reason_code is not None:
            return True
        if self.monotonic_ns() >= self.deadline:
            self.reason_code = "tool_deadline_elapsed"
        elif not self.runtime._owns(self.owner):
            self.reason_code = "tool_owner_unavailable"
        elif self.owner.snapshot().status is not RuntimeTaskStatus.ACTIVE:
            self.reason_code = "tool_task_cancelled"
        elif self.owner.attempt(self.token).status not in {
            RuntimeAttemptStatus.DISPATCHED, RuntimeAttemptStatus.UNKNOWN,
        }:
            self.reason_code = "tool_attempt_closed"
        return self.reason_code is not None

    def checkpoint_deadline(self):
        self.is_set()


class _ReconciliationCancellation(_CurrentCancellation):
    def __init__(self, *args, stop_event=None):
        super().__init__(*args)
        self.stop_event = stop_event

    def is_set(self):
        if self.reason_code is not None:
            return True
        if self.stop_event is not None and self.stop_event.is_set():
            self.reason_code = "tool_observation_stopped"
        elif self.monotonic_ns() >= self.deadline:
            self.reason_code = "tool_observation_deadline_elapsed"
        elif not self.runtime._owns(self.owner):
            self.reason_code = "tool_owner_unavailable"
        elif self.owner.attempt(self.token).status not in {
            RuntimeAttemptStatus.DISPATCHED, RuntimeAttemptStatus.UNKNOWN,
        }:
            self.reason_code = "tool_attempt_closed"
        return self.reason_code is not None


def current_tool_failure(request, *, code, unknown=False, cancelled=False, clock=None):
    """Report only the boundary facts: pre-call zero or post-call unknown."""
    now = (clock or (lambda: time.time_ns() // 1_000_000))()
    usage = MeasuredBudgetVector.unknown_all() if unknown else MeasuredBudgetVector.known_zero()
    receipt = f"current-tool-{'unknown' if unknown else 'not-executed'}:{request.attempt_ref}"
    provenance = create_with_digests(
        MeasurementProvenance, digest_fields=("provenance_sha256",),
        authority_ref="workbench:current-task-tools", source_kind=(MeasurementSourceKind.RECONCILIATION if unknown else MeasurementSourceKind.LOCAL_NO_EXECUTION),
        source_receipt_ref=receipt, source_receipt_sha256=canonical_tool_sha256([request.request_sha256, code, unknown]),
        attempt_ref=request.attempt_ref, generation=request.generation,
        method_ref="current-tool-boundary-observation.v1", measured_at_unix_ms=now,
    )
    return ToolBackendOutcome.create(
        attempt_ref=request.attempt_ref, result_ref=f"current-tool-result:{request.attempt_ref}",
        state=(ToolAttemptState.OUTCOME_UNKNOWN if unknown else ToolAttemptState.CANCELLED if cancelled else ToolAttemptState.FAILED),
        disposition=(ToolExecutionDisposition.OUTCOME_UNKNOWN if unknown else ToolExecutionDisposition.NOT_EXECUTED),
        executed=None if unknown else False, effect=None if unknown else False,
        outcome_known=not unknown, retryable=False, receipt_ref=receipt if unknown else None,
        responsibility_receipt_ref=receipt if unknown else None,
        measurement_responsibility_receipt_ref=receipt if unknown else None,
        payload={"status": "outcome_unknown" if unknown else "failed", "failure_code": code},
        media_type="application/json", encoding=ArtifactEncoding.CANONICAL_JSON,
        cumulative_usage=usage, measurement_provenance=(provenance,),
        error=ErrorEnvelope(code=code, message="Tool call could not be completed", retryable=False, details={}),
        completed_at_unix_ms=now,
    )


class CurrentTaskToolRuntime:
    def __init__(self, *, kernel, registry: RuntimeTaskRegistry, backends: Mapping,
                 projector, materializer=None, artifact_store=None,
                 authority_map: Mapping | None = None, monotonic_ns=None, clock=None):
        from .kernel import _kernel_is_issued
        from .task_runtime_kernel import CurrentTaskProductionKernel
        if (type(kernel) is not CurrentTaskProductionKernel or not _kernel_is_issued(kernel)
                or type(registry) is not RuntimeTaskRegistry):
            raise TypeError("Current tools require the production kernel and its task registry")
        self._kernel, self._registry = kernel, registry
        self._backends = dict(backends)
        self._projector, self._materializer, self._artifact_store = projector, materializer, artifact_store
        self._authorities = dict(authority_map or {})
        self._monotonic_ns = monotonic_ns or time.monotonic_ns
        self._clock = clock or (lambda: time.time_ns() // 1_000_000)
        self._scopes = {}
        self._task_bundles = {}
        self._active = {}
        self._observing = set()
        self._attachments = {}
        self._web_body_tool = None
        self._web_body_refs = {}
        self._unresolved = {}
        self._reconciled = {}
        self._lock = threading.RLock()

    def _owns(self, owner):
        return (self._kernel._owns_current_tool_runtime(self) is True
                and self._registry.get(owner.snapshot().version.execution_id) is owner)

    def bind_task(self, *, owner, envelope: TaskToolEnvelope, agent_owner: AgentExecutionOwner, interactive=False):
        if (not self._owns(owner) or type(envelope) is not TaskToolEnvelope
                or envelope.execution_id != owner.snapshot().version.execution_id
                or agent_owner.task_execution_id != envelope.execution_id
                or self._kernel._authorize_current_tool_scope(self, owner, envelope, agent_owner) is not True):
            raise ToolExecutionContextError("Tool scope lacks its kernel admission authority")
        bundle = self._kernel._current_task_tool_bundle(envelope.execution_id)
        with self._lock:
            old = self._scopes.get(envelope.execution_id)
            scope = _CurrentToolScope(owner, envelope, agent_owner, interactive)
            if old is not None and old != scope:
                raise ToolExecutionContextError("Current task tool scope cannot be replaced")
            self._scopes[envelope.execution_id] = scope
            if bundle is not None:
                self._task_bundles[envelope.execution_id] = bundle

    def release_task(self, execution_id):
        with self._lock:
            scope = self._scopes.get(execution_id)
            if scope is not None and not scope.owner.snapshot().release_ready:
                raise ToolExecutionContextError("Tool task still owns open responsibility")
            if any(key[0] == execution_id for key in self._unresolved):
                raise ToolExecutionContextError("Tool task retains an unresolved backend outcome")
            self._scopes.pop(execution_id, None)
            self._task_bundles.pop(execution_id, None)
            self._web_body_refs.pop(execution_id, None)
            for key in tuple(self._attachments):
                if key[0] == execution_id:
                    del self._attachments[key]

    def authorizes_context(self, backend, request, context):
        with self._lock:
            active = self._active.get((request.execution_id, request.attempt_ref))
            return bool(active is not None and active[0] is backend and active[1] is request and active[2] is context
                        and self._kernel._owns_current_tool_runtime(self) is True)

    def backend_for_request(self, request):
        with self._lock:
            bundle = self._task_bundles.get(request.execution_id)
            if bundle is not None and request.descriptor_ref in bundle.backends:
                return bundle.backends[request.descriptor_ref]
            return self._backends.get(request.descriptor_ref)

    def read_shared_skill_resource(self, backend, request, context):
        from .sequence_skill_transport import read_dispatched_skill

        return read_dispatched_skill(self, backend, request, context)

    def _is_interactive_tool_scope(self, request):
        with self._lock:
            scope = self._scopes.get(request.execution_id)
            return scope is not None and scope.interactive

    def _current_web_body_owner(self, backend, request, context):
        if not self.authorizes_context(backend, request, context) or context.is_cancelled():
            return None
        owner = context.cancellation.owner
        return (owner if self._kernel._authorize_interactive_web_body(self, owner) is True
                and not context.is_cancelled() and self.authorizes_context(backend, request, context)
                and owner.snapshot().cancel_ref is None else None)

    def _save_web_body(self, backend, request, context, snapshot):
        from .store import StoreError
        from .task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF, WEB_BODY_MAX_BYTES, WEB_BODY_MEDIA_TYPE
        from .tool_artifacts import CanonicalArtifactCommitReadback
        from .tools.web import WEB_OPEN_DESCRIPTOR_REF

        if request.descriptor_ref != WEB_OPEN_DESCRIPTOR_REF or snapshot is None:
            return None, 0, "not_available"
        owner = self._current_web_body_owner(backend, request, context)
        if owner is None:
            return None, 0, "authority_revoked"
        reservation = _dispatched_tool_reservation(owner.snapshot().budget, request.attempt_ref)
        with self._lock:
            scope = self._scopes.get(request.execution_id)
        if scope is None or scope.owner is not owner or scope.envelope.descriptor(WEB_BODY_DESCRIPTOR_REF) is None:
            return None, 0, "not_available"
        size = len(snapshot)
        if size > WEB_BODY_MAX_BYTES:
            return None, 0, "snapshot_too_large"
        if reservation is None or size > reservation.reserved.artifact_bytes:
            return None, 0, "budget_unavailable"
        if self._artifact_store is None:
            return None, 0, "storage_unavailable"
        try:
            artifact, created = self._artifact_store._put_verified_artifact(
                request.execution_id, snapshot, media_type=WEB_BODY_MEDIA_TYPE)
        except (OSError, StoreError, ToolExecutionContextError):
            return None, 0, "storage_unavailable"
        written = size if created else 0
        proof = CanonicalArtifactCommitReadback.create(
            attempt_ref=request.attempt_ref, attachment_ref="web-body",
            source_sha256=artifact.sha256, source_size_bytes=size, source_media_type=WEB_BODY_MEDIA_TYPE,
            artifact=artifact, commit_receipt_ref=f"current-web-body:{request.attempt_ref}",
            committed=True, read_back_verified=True)
        return proof, written, "saved"

    def _publish_web_body_ref(self, backend, request, context, artifact):
        if self._current_web_body_owner(backend, request, context) is None:
            return False
        if artifact is not None:
            with self._lock:
                if request.execution_id not in self._scopes:
                    return False
                self._web_body_refs.setdefault(request.execution_id, set()).add(artifact)
        return True

    def _read_web_body(self, backend, request, context):
        from .store import StoreError
        from .task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF, WEB_BODY_MAX_BYTES, WEB_BODY_MEDIA_TYPE

        if (request.descriptor_ref != WEB_BODY_DESCRIPTOR_REF or len(request.source_artifacts) != 1
                or self._artifact_store is None):
            return None, False
        source = request.source_artifacts[0]
        if source.media_type != WEB_BODY_MEDIA_TYPE or not 1 <= source.size_bytes <= WEB_BODY_MAX_BYTES:
            return None, False
        owner = self._current_web_body_owner(backend, request, context)
        if owner is None:
            return None, False
        reservation = _dispatched_tool_reservation(owner.snapshot().budget, request.attempt_ref)
        if reservation is None or source.size_bytes > reservation.reserved.step_working_set_bytes:
            return None, False
        with self._lock:
            if source not in self._web_body_refs.get(request.execution_id, ()):
                return None, False
        try:
            return self._artifact_store.read_artifact(request.execution_id, source), True
        except (OSError, StoreError, ToolExecutionContextError):
            return None, True

    def authorizes_control(self, control, context, *, allow_observation=True):
        with self._lock:
            active = self._active.get((control.execution_id, control.attempt_ref))
            if active is None or active[2] is not context:
                return False
            if not allow_observation and (control.execution_id, control.attempt_ref) in self._observing:
                return False
            request = active[1]
            return (control.request_sha256 == request.request_sha256
                    and control.current_owner_epoch == request.owner_epoch
                    and control.generation == request.generation
                    and control.step_id == request.step_id
                    and control.cancellation is context.cancellation
                    and self._kernel._owns_current_tool_runtime(self) is True)

    def execute(self, *, owner: RuntimeTaskOwner, expected: RuntimeTaskVersion,
                token: RuntimeAttemptToken, disclosure: StepToolDisclosure, step_id: str,
                call_ref: str, descriptor_ref: str, arguments: Mapping,
                disclosed_artifacts: tuple[ArtifactRef, ...] = (), idempotency_key: str,
                deadline_unix_ms: int, dispatched_budget=KEEP, before_dispatch=None, observe_execution=None,
                effect_current=None):
        if not self._owns(owner) or token.kind is not RuntimeAttemptKind.TOOL:
            raise ToolExecutionContextError("Tool dispatch owner is foreign")
        with self._lock:
            scope = self._scopes.get(token.execution_id)
        if scope is None or scope.owner is not owner:
            raise ToolExecutionContextError("Tool task has no admitted scope")
        envelope, agent_owner = scope.envelope, scope.agent_owner
        descriptor = envelope.descriptor(descriptor_ref)
        if (descriptor is None or disclosure.execution_id != token.execution_id
                or disclosure.generation != envelope.generation or disclosure.step_id != step_id
                or disclosure.envelope_sha256 != envelope.envelope_sha256
                or descriptor not in disclosure.disclosed_descriptors
                or descriptor.health.state is not ToolAvailabilityState.AVAILABLE):
            return CurrentToolResult(None, None, None, "tool_scope_rejected", False)
        from .task_runtime_web_body import WEB_BODY_DESCRIPTOR_REF, WEB_BODY_UNAVAILABLE, valid_web_body_arguments
        web_body_read = descriptor_ref == WEB_BODY_DESCRIPTOR_REF
        try:
            plain = _thaw_json_containers(arguments)
            descriptor.validate_arguments(plain)
            if web_body_read and not valid_web_body_arguments(plain):
                raise ValueError("Invalid web body arguments")
        except (TypeError, ValueError, ToolExecutionContextError):
            return CurrentToolResult(None, None, None, "tool_arguments_rejected", False)
        try:
            sources = bind_disclosed_source_artifacts(descriptor=descriptor, arguments=plain,
                disclosed_artifacts=tuple(dict.fromkeys(disclosed_artifacts)) if web_body_read else disclosed_artifacts)
        except (TypeError, ValueError, ToolExecutionContextError):
            return CurrentToolResult(None, None, None,
                WEB_BODY_UNAVAILABLE if web_body_read else "tool_arguments_rejected", False)
        with self._lock:
            bundle = self._task_bundles.get(token.execution_id)
        private = bundle is not None and descriptor_ref in bundle.backends
        backend = bundle.backends.get(descriptor_ref) if private else self._backends.get(descriptor_ref)
        if backend is None or backend.descriptor_ref != descriptor_ref:
            return CurrentToolResult(None, None, None, "tool_backend_unavailable", False)
        authority = ((bundle.backend_identity_authorities if private else self._authorities)
            .get(descriptor.origin.execution_authority_ref))
        if authority is not None and authority.verify_backend_identity(descriptor=descriptor, backend=backend) is not True:
            return CurrentToolResult(None, None, None, "tool_backend_identity_rejected", False)
        timeout = min(descriptor.timeout_ms, max(0, deadline_unix_ms - self._clock()))
        values = dict(execution_id=token.execution_id, owner_epoch=token.owner_epoch,
                      generation=envelope.generation, step_id=step_id, attempt_ref=token.attempt_id,
                      call_ref=call_ref, descriptor_ref=descriptor_ref, descriptor_sha256=descriptor.descriptor_sha256,
                      arguments=plain, source_artifacts=sources, idempotency_key=idempotency_key,
                      timeout_ms=max(1, timeout), deadline_unix_ms=deadline_unix_ms)
        try:
            digest = canonical_tool_sha256(values)
        except (TypeError, ValueError):
            return CurrentToolResult(None, None, None, "tool_arguments_rejected", False)
        values["arguments"] = _freeze_json_containers(plain)
        request = CurrentToolBackendRequest(**values, request_sha256=digest)
        if timeout <= 0:
            return self._finish(request, descriptor, agent_owner, current_tool_failure(request, code="tool_deadline_elapsed", cancelled=True), False)
        with self._lock:
            if owner.attempt(token).status is not RuntimeAttemptStatus.CLAIMED:
                return CurrentToolResult(request, None, None, "tool_dispatch_already_consumed", False)
            if owner.snapshot().version != expected:
                from .task_runtime_state import RuntimeStateConflict
                raise RuntimeStateConflict("Tool request has a stale owner version")
            if before_dispatch is not None:
                before_dispatch(request)
            published = owner.mark_dispatched(expected=expected, command_id=f"tool-dispatch:{token.attempt_id}", token=token, budget=dispatched_budget)
        if not published.applied:
            return CurrentToolResult(request, None, None, "tool_dispatch_already_consumed", False)
        deadline = self._monotonic_ns() + timeout * 1_000_000
        signal = _CurrentCancellation(self, owner, token, deadline, self._monotonic_ns)
        context = ToolBackendExecutionContext(
            execution_id=request.execution_id, generation=request.generation, step_id=step_id,
            attempt_ref=token.attempt_id, request_sha256=request.request_sha256,
            source_artifacts=sources, source_fence_sha256=source_artifact_fence_sha256(
                execution_id=request.execution_id, generation=request.generation, step_id=step_id,
                attempt_ref=token.attempt_id, source_artifacts=sources),
            deadline_monotonic_ns=deadline, cancellation=signal, _materializer=self._materializer,
            _monotonic_ns=self._monotonic_ns, _current_runtime=self,
        )
        key = (request.execution_id, request.attempt_ref)
        attachment_scope = _CurrentAttachmentScope(self, owner, token, request, descriptor)
        from dataclasses import replace
        context = replace(context, _artifact_commit=attachment_scope)
        with self._lock:
            self._active[key] = (backend, request, context)
            self._attachments[key] = attachment_scope
        entered = False
        started_ns = ended_ns = None
        try:
            context.assert_request(request)
            context.raise_if_cancelled()
            if effect_current is not None and effect_current() is not True:
                outcome = current_tool_failure(request, code="tool_dispatch_denied", clock=self._clock)
            else:
                entered = True
                if observe_execution is None:
                    outcome = backend.execute(request, context=context)
                else:
                    started_ns = time.monotonic_ns()
                    try:
                        outcome = backend.execute(request, context=context)
                    finally:
                        ended_ns = time.monotonic_ns()
            self._validate_outcome(request, descriptor, outcome)
        except Exception as error:
            outcome = current_tool_failure(request, code=getattr(error, "code", "tool_backend_failed"), unknown=entered,
                                           cancelled=not entered and signal.is_set(), clock=self._clock)
        finally:
            with self._lock:
                self._active.pop(key, None)
        if observe_execution is not None:
            # Observation is not part of tool authority, execution or settlement.
            try:
                observe_execution(started_ns, ended_ns)
            except Exception:
                pass
        single_result_budget_bytes = 0
        if not tool_outcome_is_resolved(outcome):
            with self._lock:
                self._unresolved[key] = (owner, token, backend, request, context, descriptor, agent_owner)
        elif (not private and descriptor.origin.source_kind is ToolSourceKind.TOOL_PACKAGE
                and outcome.state is ToolAttemptState.SUCCEEDED and dispatched_budget is not KEEP
                and type(dispatched_budget.value) is RuntimeBudgetState):
            # This known initial result cannot be followed by a reconciliation projection.
            reservation = _dispatched_tool_reservation(dispatched_budget, token.attempt_id)
            if reservation is not None:
                single_result_budget_bytes = (reservation.reserved.model_projection_bytes
                    - outcome.cumulative_usage.model_projection_bytes.value)
        return self._finish(request, descriptor, agent_owner, outcome, True,
                            single_result_budget_bytes=single_result_budget_bytes)

    def owns_responsibility(self, *, owner, token):
        with self._lock:
            pending = self._unresolved.get((token.execution_id, token.attempt_id))
            return bool(pending is not None and pending[0] is owner and pending[1] == token and self._owns(owner))

    def acknowledge_reconciliation(self, *, owner, token):
        """Release cached physical evidence only after the owner accepts accounting."""
        key = (token.execution_id, token.attempt_id)
        with self._lock:
            pending = self._unresolved.get(key)
            if pending is None:
                return
            if pending[0] is not owner or pending[1] != token or not self._owns(owner):
                raise ToolExecutionContextError("Reconciliation acknowledgement belongs to another owner")
            if key not in self._reconciled or owner.attempt(token).status in {
                RuntimeAttemptStatus.CLAIMED, RuntimeAttemptStatus.DISPATCHED, RuntimeAttemptStatus.UNKNOWN,
            }:
                raise ToolExecutionContextError("Reconciliation has not been accepted by the owner")
            self._unresolved.pop(key)
            self._reconciled.pop(key)

    def reconcile(self, *, owner, token, timeout_ms=2000, stop_event=None):
        """Ask only the original backend for an existing result, never execute."""
        key = (token.execution_id, token.attempt_id)
        with self._lock:
            pending = self._unresolved.get(key)
            if pending is None or pending[0] is not owner or pending[1] != token or not self._owns(owner):
                raise ToolExecutionContextError("No current tool responsibility exists")
            if key in self._reconciled:
                return self._reconciled[key]
            if owner.attempt(token).status not in {RuntimeAttemptStatus.DISPATCHED, RuntimeAttemptStatus.UNKNOWN}:
                raise ToolExecutionContextError("Tool responsibility was already settled")
            if key in self._active:
                raise ToolExecutionContextError("Tool reconciliation is already active")
            _, _, backend, request, context, descriptor, agent_owner = pending
            from dataclasses import replace
            deadline = self._monotonic_ns() + max(1, min(2000, int(timeout_ms))) * 1_000_000
            signal = _ReconciliationCancellation(self, owner, token, deadline, self._monotonic_ns,
                                                 stop_event=stop_event)
            context = replace(context, deadline_monotonic_ns=deadline, cancellation=signal)
            self._active[key] = (backend, request, context)
            self._observing.add(key)
        try:
            context.raise_if_cancelled()
            outcome = backend.reconcile(request, context=context)
            if outcome is None:
                return CurrentToolResult(request, None, None, "tool_outcome_still_unknown", False)
            self._validate_outcome(request, descriptor, outcome)
        except Exception:
            return CurrentToolResult(request, None, None, "tool_reconciliation_failed", False)
        finally:
            with self._lock:
                self._active.pop(key, None)
                self._observing.discard(key)
        result = self._finish(request, descriptor, agent_owner, outcome, False)
        if tool_outcome_is_resolved(outcome):
            with self._lock:
                self._reconciled[key] = result
        return result

    @staticmethod
    def _validate_outcome(request, descriptor, outcome):
        expected = {ToolSourceKind.TOOL_PACKAGE: MeasurementSourceKind.PACKAGE_HOST_RECEIPT,
                    ToolSourceKind.MCP: MeasurementSourceKind.MCP_RECEIPT}.get(descriptor.origin.source_kind, MeasurementSourceKind.TOOL_RECEIPT)
        if (type(outcome) is not ToolBackendOutcome or outcome.attempt_ref != request.attempt_ref
                or any(item.authority_ref != descriptor.origin.execution_authority_ref
                       or item.source_kind is not expected or item.generation != request.generation
                       for item in outcome.measurement_provenance)):
            raise ToolExecutionContextError("Tool outcome lacks its exact backend measurement authority")

    def _finish(self, request, descriptor, agent_owner, outcome, dispatched, *, single_result_budget_bytes=0):
        if type(self._projector) is CurrentToolProjector:
            try:
                model_content = self._projector.project_current(descriptor=descriptor, outcome=outcome,
                    single_result_budget_bytes=single_result_budget_bytes)
                if dispatched and tool_outcome_is_resolved(outcome) and _current_web_body_projection(descriptor, outcome):
                    outcome = self._charge_web_projection(request, outcome, model_content)
            except Exception:
                return CurrentToolResult(request, outcome, None, "tool_projection_failed", dispatched)
            return CurrentToolResult(request, outcome, None,
                None if outcome.error is None else outcome.error.code, dispatched,
                model_content=model_content,
                artifacts=tuple(item.artifact for item in outcome.canonical_artifact_commits))
        values = outcome.model_dump(mode="python")
        for key in ("schema_version", "outcome_sha256", "measurement_responsibility_receipt_ref"):
            values.pop(key, None)
        values["attempt_state"] = values.pop("state")
        canonical = CanonicalToolOutcome.create(**values, idempotency_key=request.idempotency_key)
        try:
            projected = self._projector.project(execution_id=request.execution_id, owner=agent_owner,
                generation=request.generation, created_sequence=1, call_ref=request.call_ref,
                descriptor=descriptor, outcome=canonical)
        except Exception:
            # Preserve the physical outcome even when model projection/storage fails.
            return CurrentToolResult(request, outcome, None, "tool_projection_failed", dispatched)
        return CurrentToolResult(request, outcome, projected, None if outcome.error is None else outcome.error.code, dispatched)

    def _charge_web_projection(self, request, outcome, model_content):
        from hashlib import sha256
        from .contracts import canonical_json_bytes
        from .measurements import BudgetMeasurement

        encoded = canonical_json_bytes(model_content)
        values = outcome.model_dump(mode="python", exclude={"schema_version", "outcome_sha256"})
        values["cumulative_usage"] = outcome.cumulative_usage.model_copy(
            update={"model_projection_bytes": BudgetMeasurement.known(len(encoded))})
        proof = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            authority_ref="workbench:current-task-tools", source_kind=MeasurementSourceKind.TOOL_PROJECTION,
            source_receipt_ref=f"current-web-model-projection:{request.attempt_ref}",
            source_receipt_sha256=sha256(encoded).hexdigest(), attempt_ref=request.attempt_ref,
            generation=request.generation, method_ref="current-web-model-projection.v1",
            measured_at_unix_ms=self._clock())
        values["measurement_provenance"] = (*outcome.measurement_provenance, proof)
        return ToolBackendOutcome.create(**values)


class _CurrentAttachmentScope:
    def __init__(self, runtime, owner, token, request, descriptor):
        self.runtime, self.owner, self.token = runtime, owner, token
        self.request, self.descriptor = request, descriptor
        self.commits, self.acks = {}, {}

    def _check(self, control):
        control.assert_request(self.request)
        if not self.runtime._owns(self.owner) or self.owner.attempt(self.token).status not in {RuntimeAttemptStatus.DISPATCHED, RuntimeAttemptStatus.UNKNOWN}:
            raise ToolExecutionContextError("Attachment delivery no longer belongs to a current attempt")

    def commit_batch_and_readback(self, *, control, attachments, canonical_result_max_bytes,
                                 business_result_size_bytes, cumulative_usage, outcome_known, **package):
        from .tool_artifacts import CanonicalArtifactCommitReadback
        import hashlib
        self._check(control)
        origin = self.descriptor.origin
        expected = (origin.package_id, origin.package_version, origin.package_digest, origin.package_handler_ref, self.request.attempt_ref, self.request.idempotency_key)
        if expected != tuple(package[name] for name in ("package_id", "package_version", "package_digest", "handler_ref", "attempt_ref", "idempotency_key")):
            raise ToolExecutionContextError("Attachment package identity changed")
        store = self.runtime._artifact_store
        if store is None or not attachments or len(attachments) > 16:
            raise ToolExecutionContextError("Attachment ingress is not available")
        known_bytes = cumulative_usage.artifact_bytes.value
        budget = self.owner.snapshot().budget
        reservation = next((item for item in budget.value.reservations if item.attempt_ref == self.token.attempt_id), None) if budget is not None else None
        total = sum(len(item.data) for item in attachments)
        cumulative_sources = {item.source_sha256: item.source_size_bytes for item in self.commits.values()}
        cumulative_sources.update({item.sha256: len(item.data) for item in attachments})
        new_refs = {item.attachment_ref for item in attachments} - self.commits.keys()
        if (known_bytes is None or reservation is None or total > 32 * 1024 * 1024
                or len(new_refs) + len(self.commits) > 16
                or (new_refs and any(receipt is None for _, receipt in self.acks.values()))
                or known_bytes + sum(cumulative_sources.values()) + 2 * canonical_result_max_bytes > reservation.reserved.artifact_bytes
                or business_result_size_bytes > canonical_result_max_bytes):
            raise ToolExecutionContextError("Attachment bytes exceed the current reservation")
        for item in sorted(attachments, key=lambda item: item.attachment_ref):
            if hashlib.sha256(item.data).hexdigest() != item.sha256:
                raise ToolExecutionContextError("Attachment content digest changed")
            previous = self.commits.get(item.attachment_ref)
            if previous is not None:
                if previous.source_sha256 != item.sha256 or previous.source_media_type != item.media_type or previous.source_size_bytes != len(item.data):
                    raise ToolExecutionContextError("Attachment identity changed")
                continue
            artifact = store.put_artifact(self.request.execution_id, item.data, media_type=item.media_type)
            if store.read_artifact(self.request.execution_id, artifact) != item.data:
                raise ToolExecutionContextError("Attachment readback differs")
            self.commits[item.attachment_ref] = CanonicalArtifactCommitReadback.create(
                attempt_ref=self.request.attempt_ref, attachment_ref=item.attachment_ref,
                source_sha256=item.sha256, source_media_type=item.media_type, source_size_bytes=len(item.data),
                artifact=artifact, commit_receipt_ref=f"current-artifact:{canonical_tool_sha256([self.request.request_sha256, item.attachment_ref, item.sha256])}",
                committed=True, read_back_verified=True)
        return tuple(self.commits[item.attachment_ref] for item in sorted(attachments, key=lambda item: item.attachment_ref))

    def prepare_ack(self, *, control, ack):
        self._check(control)
        if ack.attempt_ref != self.request.attempt_ref or any(self.commits.get(item.attachment_ref) != item for item in ack.commits):
            raise ToolExecutionContextError("Attachment ACK names uncommitted content")
        previous = self.acks.setdefault(ack.ack_sha256, (ack, None))
        return previous

    def accept_ack(self, *, control, receipt):
        self._check(control)
        previous = self.acks.get(receipt.ack_sha256)
        if previous is None or receipt.attempt_ref != self.request.attempt_ref or not receipt.acknowledged or previous[1] not in (None, receipt):
            raise ToolExecutionContextError("Attachment ACK receipt changed")
        self.acks[receipt.ack_sha256] = (previous[0], receipt)
