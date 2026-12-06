from __future__ import annotations

import hashlib
import threading
import time
from collections.abc import Callable, Mapping
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field
from pathlib import Path
from typing import Literal

from pydantic import Field

from .contracts import (
    AgentExecutionOwner,
    AgentLogicalState,
    AgentSession,
    AgentSessionState,
    ConsultationReply,
    ConsultationRequest,
    FinalLedgerRecord,
    TaskLifecycleState,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .identity_contracts import REFERENCE_PATTERN
from .lifecycle import (
    CHILD_CONTROLLER_AUTHORITY_REF,
    COMMAND_RECEIPT_EVENT,
    EffectLeaseFence,
    EffectStartReceipt,
    EffectStartRequest,
    LifecycleController,
    LifecycleCommandReceipt,
    LifecycleAuthorizationError,
    LifecycleView,
    PerTaskMutationProposal,
    _CrossProcessFileLock,
    _LIFECYCLE_INTERNAL_CAPABILITY,
    _OwnedLifecycleMutation,
    _assert_not_effect_start_callback_reentry,
    _atomic_write_json,
    _canonical_root,
    _read_json_model,
)
from .store import (
    AGENT_SESSION_SNAPSHOT_EVENT,
    MAIN_AGENT_SNAPSHOT_EVENT,
    TASK_SNAPSHOT_EVENT,
    FinalLedgerStore,
    LedgerConflictError,
    LedgerSealedError,
    TaskExecutionStore,
)
from .store.events import LIFECYCLE_STATE_DELTA_EVENT, LIFECYCLE_COMMAND_COMMITTED_EVENT
from .store.projections import lifecycle_state_delta, lifecycle_command_changes, lifecycle_command_fact


LEASE_SCHEMA_VERSION: Literal["2.0"] = "2.0"
# Leave one bounded local proof/projection pass inside the lease window. External
# waits still renew explicitly, while a crashed owner becomes recoverable at TTL.
MAIN_SESSION_LEASE_TTL_MS = 300_000
MAIN_SESSION_HEARTBEAT_CADENCE_MS = 30_000


class LeaseError(RuntimeError):
    code = "llm.workbench.v2.lease_error"


class LeaseConflictError(LeaseError):
    code = "llm.workbench.v2.lease_conflict"


class LeaseNotExpiredError(LeaseError):
    code = "llm.workbench.v2.lease_not_expired"


class LeaseFence(EffectLeaseFence):
    schema_version: Literal["2.0"] = LEASE_SCHEMA_VERSION


_owner_scope: ContextVar[tuple["_MainSessionOwner", Callable[[], object]] | None] = (
    ContextVar("workbench_main_session_owner", default=None)
)
_fenced_verification: ContextVar[bool] = ContextVar(
    "workbench_main_session_fenced_verification", default=False
)


def _same_lease_identity(left: LeaseFence, right: LeaseFence) -> bool:
    return all(
        getattr(left, field) == getattr(right, field)
        for field in (
            "task_execution_id", "session_id", "lease_id", "lease_owner_ref", "generation"
        )
    )


class _MainSessionOwner:
    """One executing thread, with no independent lease writer or durable state."""

    def __init__(self, manager: "MainSessionLeaseManager", fence: LeaseFence) -> None:
        self.manager = manager
        self.fence = fence
        self._thread_id = threading.get_ident()

    def checkpoint(self, *, expected_fence: LeaseFence | None = None) -> LeaseFence:
        if threading.get_ident() != self._thread_id or _fenced_verification.get():
            raise LeaseConflictError("lease maintenance escaped its owner safe point")
        view = self.manager.lifecycle.read_lifecycle_view(self.fence.task_execution_id)
        current = _fence(view)
        if (
            not _same_lease_identity(self.fence, current)
            or current.lease_deadline_unix_ms < self.fence.lease_deadline_unix_ms
            or (expected_fence is not None and current != expected_fence)
        ):
            raise LeaseConflictError("Main execution lost its original lease identity")
        observed = max(
            self.manager.observed_wall_clock_high_water(view.execution_id),
            view.task_execution.updated_at_unix_ms,
        )
        if observed >= current.lease_deadline_unix_ms:
            self.manager.advance_observed_wall_clock_high_water(view.execution_id, observed)
        self.manager._validate_write_fence(
            view,
            expected_ledger_sequence=current.ledger_sequence,
            generation=current.generation,
            lease_id=current.lease_id,
            lease_owner_ref=current.lease_owner_ref,
            observed_wall_clock_unix_ms=observed,
        )
        if observed >= (
            current.lease_deadline_unix_ms - MAIN_SESSION_LEASE_TTL_MS
            + MAIN_SESSION_HEARTBEAT_CADENCE_MS
        ):
            current = self.manager.renew(
                view.execution_id,
                expected_ledger_sequence=current.ledger_sequence,
                generation=current.generation,
                lease_id=current.lease_id,
                lease_owner_ref=current.lease_owner_ref,
                command_id="owner-renew-" + canonical_sha256(
                    [current.model_dump(mode="json"), observed]
                )[:48],
                observed_wall_clock_unix_ms=observed,
            )
        self.fence = current
        return current

@contextmanager
def _main_session_owner_scope(manager: "MainSessionLeaseManager", fence: LeaseFence):
    active = _owner_scope.get()
    if active is not None:
        owner = active[0]
        if owner.manager is not manager or not _same_lease_identity(owner.fence, fence):
            raise LeaseConflictError("nested Main execution changed its lease owner")
        yield owner
        return
    owner = _MainSessionOwner(manager, fence)
    token = _owner_scope.set((owner, owner.checkpoint))
    try:
        yield owner
    finally:
        _owner_scope.reset(token)


@contextmanager
def _main_session_checkpoint_scope(checkpoint: Callable[[], object]):
    active = _owner_scope.get()
    if active is None:
        yield
        return
    token = _owner_scope.set((active[0], checkpoint))
    try:
        yield
    finally:
        _owner_scope.reset(token)


@contextmanager
def _main_session_fenced_verification_scope():
    token = _fenced_verification.set(True)
    try:
        yield
    finally:
        _fenced_verification.reset(token)


def _main_session_fenced_verification_is_active() -> bool:
    """Private read used by production domain verifiers to forbid slow fallback."""

    return _fenced_verification.get()


def _current_main_session_owner() -> _MainSessionOwner | None:
    active = _owner_scope.get()
    return None if active is None else active[0]


def _main_session_checkpoint(
    execution_id: str | None = None, *, generation: int | None = None
) -> LeaseFence | None:
    active = _owner_scope.get()
    if active is None:
        return None
    owner, checkpoint = active
    if (
        execution_id is not None and execution_id != owner.fence.task_execution_id
    ) or (generation is not None and generation != owner.fence.generation):
        raise LeaseConflictError("owner checkpoint belongs to another Task session")
    checkpoint()
    return owner.fence


class ObservedWallClockHighWater(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LEASE_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    observed_wall_clock_high_water_unix_ms: int = Field(ge=0)


class LeaseRecoveryItem(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = LEASE_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    generation: int = Field(ge=1)
    lease_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    lease_owner_ref: str = Field(
        min_length=1, max_length=192, pattern=REFERENCE_PATTERN
    )
    lease_deadline_unix_ms: int = Field(ge=0)
    expired: bool


def _now_ms() -> int:
    return time.time_ns() // 1_000_000


def _stable_ref(prefix: str, execution_id: str, generation: int) -> str:
    digest = hashlib.sha256(
        f"{prefix}\0{execution_id}\0{generation}".encode("utf-8")
    ).hexdigest()
    return f"{prefix}-{digest[:48]}"


def _stable_takeover_ref(
    prefix: str,
    execution_id: str,
    generation: int,
    predecessor_session_id: str,
) -> str:
    digest = hashlib.sha256(
        f"{prefix}\0{execution_id}\0{generation}\0{predecessor_session_id}".encode(
            "utf-8"
        )
    ).hexdigest()
    return f"{prefix}-{digest[:48]}"


def _fence(view: LifecycleView) -> LeaseFence:
    session = view.current_session
    if (
        session is None
        or session.lease_id is None
        or session.lease_owner_ref is None
        or session.lease_deadline_unix_ms is None
    ):
        raise LeaseConflictError("TaskExecution has no current leased AgentSession")
    return LeaseFence(
        task_execution_id=view.execution_id,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
        generation=session.generation,
        ledger_sequence=view.head_sequence,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
    )


def _verify_lease_renewal_suffix(
    lifecycle: LifecycleController,
    *,
    execution_id: str,
    predecessor_sequence: int,
    predecessor_sha256: str,
    successor: LifecycleView,
) -> bool:
    """Prove unchanged business state, not merely a matching renewal event name."""
    if (
        successor.execution_id == execution_id
        and predecessor_sequence == successor.head_sequence
        and predecessor_sha256 == successor.head_transaction_sha256
    ):
        return True
    try:
        transactions = lifecycle.task_store.read_transactions(execution_id)
        if (
            predecessor_sequence < 1
            or predecessor_sequence > successor.head_sequence
            or successor.head_sequence > len(transactions)
            or transactions[predecessor_sequence - 1].transaction_sha256
            != predecessor_sha256
            or transactions[successor.head_sequence - 1].transaction_sha256
            != successor.head_transaction_sha256
        ):
            return False
        prior = lifecycle._view_from_transactions(
            execution_id, transactions[:predecessor_sequence]
        )
        fence = _fence(prior)
        task, main, session = prior.task_execution, prior.main_agent, prior.current_session
        if session is None:
            return False
        previous_sha256 = predecessor_sha256
        for transaction in transactions[predecessor_sequence:successor.head_sequence]:
            events = transaction.events
            by_type = {event.event_type: event for event in events}
            at = transaction.committed_at_unix_ms
            sequence = transaction.sequence
            if (
                transaction.previous_transaction_sha256 != previous_sha256
                or transaction.generation != fence.generation
                or len(by_type) != len(events)
                or frozenset(by_type) not in {
                    frozenset((COMMAND_RECEIPT_EVENT, TASK_SNAPSHOT_EVENT,
                               MAIN_AGENT_SNAPSHOT_EVENT, AGENT_SESSION_SNAPSHOT_EVENT)),
                    frozenset((COMMAND_RECEIPT_EVENT, LIFECYCLE_STATE_DELTA_EVENT,
                               AGENT_SESSION_SNAPSHOT_EVENT)),
                    frozenset((LIFECYCLE_COMMAND_COMMITTED_EVENT, AGENT_SESSION_SNAPSHOT_EVENT)),
                }
                or at < task.updated_at_unix_ms
                or at >= fence.lease_deadline_unix_ms
                or any(
                    event.task_execution_id != execution_id
                    or event.agent_owner != main.identity.as_ref()
                    or event.occurred_at_unix_ms != at
                    or event.artifact_refs
                    for event in events
                )
            ):
                return False
            command_event = by_type.get(LIFECYCLE_COMMAND_COMMITTED_EVENT)
            if command_event is not None:
                fact = lifecycle_command_fact(command_event)
                receipt = LifecycleCommandReceipt(
                    command_id=fact.command_id, operation=fact.operation,
                    command_payload_sha256=fact.command_payload_sha256,
                    committed_sequence=sequence, resulting_generation=transaction.generation,
                )
            else:
                receipt = LifecycleCommandReceipt.model_validate_json(
                    canonical_json_bytes(by_type[COMMAND_RECEIPT_EVENT].payload)
                )
            payload = {
                "expected_ledger_sequence": sequence - 1,
                "generation": fence.generation,
                "lease_id": fence.lease_id,
                "lease_owner_ref": fence.lease_owner_ref,
                "observed_wall_clock_unix_ms": at,
            }
            if (
                receipt.operation != "lease.renew"
                or receipt.committed_sequence != sequence
                or receipt.resulting_generation != fence.generation
                or receipt.command_payload_sha256 not in {
                    canonical_sha256(payload),
                    canonical_sha256({**payload, "observed_wall_clock_unix_ms": None}),
                }
            ):
                return False
            deadline = fence.lease_deadline_unix_ms
            if at >= deadline - MAIN_SESSION_LEASE_TTL_MS + MAIN_SESSION_HEARTBEAT_CADENCE_MS:
                deadline = max(deadline, at + MAIN_SESSION_LEASE_TTL_MS)
            next_task = task.model_copy(update={"ledger_sequence": sequence, "updated_at_unix_ms": at})
            next_main = main.model_copy(update={"updated_at_unix_ms": at})
            delta = lifecycle_state_delta(task, main, next_task, next_main)
            command_changes = lifecycle_command_changes(task, main, next_task, next_main)
            task, main = next_task, next_main
            session = session.model_copy(update={
                "lease_deadline_unix_ms": deadline, "last_committed_sequence": sequence,
            })
            expected_values = {AGENT_SESSION_SNAPSHOT_EVENT: session}
            if command_event is not None:
                if fact.task != command_changes["task"] or fact.main != command_changes["main"]:
                    return False
            elif LIFECYCLE_STATE_DELTA_EVENT in by_type:
                expected_values[LIFECYCLE_STATE_DELTA_EVENT] = delta
            else:
                expected_values.update({TASK_SNAPSHOT_EVENT: task, MAIN_AGENT_SNAPSHOT_EVENT: main})
            if any(
                canonical_json_bytes(by_type[event_type].payload) != canonical_json_bytes(value)
                for event_type, value in expected_values.items()
            ):
                return False
            fence = fence.model_copy(update={
                "ledger_sequence": sequence, "lease_deadline_unix_ms": deadline,
            })
            previous_sha256 = transaction.transaction_sha256
        expected = prior.model_copy(update={
            "head_sequence": successor.head_sequence,
            "head_transaction_sha256": successor.head_transaction_sha256,
            "task_execution": task,
            "main_agent": main,
            "agent_sessions": tuple(
                session if item.session_id == session.session_id else item
                for item in prior.agent_sessions
            ),
        })
        return expected == successor and fence == _fence(successor)
    except (AttributeError, IndexError, KeyError, TypeError, ValueError, RuntimeError):
        return False


@dataclass(slots=True)
class _ObservedClockState:
    loaded: bool = False
    value: ObservedWallClockHighWater | None = None
    observed: int = 0
    lock: object = field(default_factory=threading.RLock)


class MainSessionLeaseManager:
    """Durable, generation-fenced single-writer leases for MainAgent sessions."""

    def __init__(
        self,
        task_store: TaskExecutionStore,
        *,
        wall_clock: Callable[[], int] | None = None,
        lifecycle_controller: LifecycleController | None = None,
    ) -> None:
        self.task_store = task_store
        self.data_root = _canonical_root(task_store.data_root)
        self.lifecycle = lifecycle_controller or LifecycleController(task_store)
        if _canonical_root(self.lifecycle.data_root) != self.data_root:
            raise LeaseConflictError(
                "lease manager and lifecycle controller use different data roots"
            )
        self._wall_clock = wall_clock or _now_ms
        self._root = self.data_root / "b04" / "leases"
        self._lock_root = self._root / ".locks"

    def _digest(self, execution_id: str) -> str:
        return hashlib.sha256(execution_id.encode("utf-8")).hexdigest()

    def _state_path(self, execution_id: str) -> Path:
        return self._root / f"{self._digest(execution_id)}.json"

    def _lock_path(self, execution_id: str) -> Path:
        return self._lock_root / f"{self._digest(execution_id)}.lock"

    def _observe_locked(
        self,
        execution_id: str,
        supplied_unix_ms: int | None,
        *,
        persist: bool = True,
        _state: _ObservedClockState | None = None,
    ) -> int:
        cached = _state if _state is not None else self.task_store._cached_live_value(
            execution_id, "lease.observed-clock", None, _ObservedClockState,
            immutable=True,
        )
        with cached.lock:
            if not cached.loaded:
                try:
                    state = _read_json_model(
                        self._state_path(execution_id), ObservedWallClockHighWater,
                    )
                except ValueError as exc:
                    raise LeaseError("lease wall-clock high-water is invalid") from exc
                if state is not None:
                    if state.task_execution_id != execution_id:
                        raise LeaseError("lease wall-clock high-water belongs to another task")
                    cached.observed = max(
                        cached.observed, state.observed_wall_clock_high_water_unix_ms,
                    )
                cached.value, cached.loaded = state, True
            observed = self._sample_clock(cached, supplied_unix_ms)
            if not persist or (
                cached.value is not None
                and cached.value.observed_wall_clock_high_water_unix_ms == observed
            ):
                return observed
            state = ObservedWallClockHighWater(
                task_execution_id=execution_id,
                observed_wall_clock_high_water_unix_ms=observed,
            )
            try:
                _atomic_write_json(self._state_path(execution_id), state)
            except BaseException:
                # A replace may have succeeded: reaccept durable state next time.
                cached.loaded, cached.value = False, None
                raise
            cached.value = state
            return observed

    def _sample_clock(
        self, cached: _ObservedClockState, supplied_unix_ms: int | None,
    ) -> int:
        observed = self._wall_clock() if supplied_unix_ms is None else supplied_unix_ms
        if type(observed) is not int or observed < 0:
            raise ValueError("observed wall clock must be a non-negative integer")
        cached.observed = max(cached.observed, observed)
        return cached.observed

    def observed_wall_clock_high_water(self, execution_id: str) -> int:
        _assert_not_effect_start_callback_reentry()
        with self.task_store._fresh_runtime_fence():
            cached = self.task_store._cached_live_value(
                execution_id, "lease.observed-clock", None, _ObservedClockState,
                immutable=True,
            )
            with cached.lock:
                if cached.loaded:
                    return self._sample_clock(cached, None)
            # Cold reads share the writer's lock order; warm reads never write.
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                return self._observe_locked(execution_id, None, persist=False, _state=cached)

    def advance_observed_wall_clock_high_water(
        self,
        execution_id: str,
        observed_wall_clock_unix_ms: int,
    ) -> int:
        _assert_not_effect_start_callback_reentry()
        with self.task_store._fresh_runtime_fence():
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                return self._observe_locked(
                    execution_id,
                    observed_wall_clock_unix_ms,
                )

    def prune_retired_execution_high_water(
        self,
        record: FinalLedgerRecord,
    ) -> bool:
        """Delete a settled Task's clock row after live lease authority is gone."""

        if type(record) is not FinalLedgerRecord:
            raise TypeError("lease retirement requires an exact FinalLedgerRecord")
        execution_id = record.task_execution_id
        if FinalLedgerStore(self.data_root).load_record(execution_id) != record:
            raise LeaseConflictError(
                "lease retirement requires the canonical FinalLedger"
            )
        state_path = self._state_path(execution_id)
        lock_path = self._lock_path(execution_id)
        with self.task_store._startup_runtime_fence():
            with _CrossProcessFileLock(lock_path):
                if self.task_store.has_live_task(execution_id):
                    raise LeaseConflictError(
                        "a live Task cannot lose its lease clock high-water"
                    )
                try:
                    high_water = _read_json_model(state_path, ObservedWallClockHighWater)
                except ValueError as exc:
                    raise LeaseError("lease wall-clock high-water is invalid") from exc
                if high_water is None:
                    removed = False
                else:
                    if high_water.task_execution_id != execution_id:
                        raise LeaseConflictError(
                            "lease wall-clock high-water belongs to another task"
                        )
                    state_path.unlink()
                    removed = True
            try:
                lock_path.unlink(missing_ok=True)
            except OSError as exc:
                raise LeaseError(
                    "retired lease lock could not be removed"
                ) from exc
        return removed

    def start_if_current(
        self,
        request: EffectStartRequest,
    ) -> EffectStartReceipt:
        """Atomically verify and enqueue one durable effect-start claim.

        Registered verifiers must be pure. Registered sinks may only perform a
        non-blocking durable idempotency claim/enqueue: they must not wait for
        network results or call back into B04 while these writer fences are held.
        """

        _assert_not_effect_start_callback_reentry()
        with self.task_store._fresh_runtime_fence():
            execution_id = request.task_execution_id
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                observed = self._observe_locked(execution_id, None)
                return self.lifecycle._start_effect_if_current(
                    request,
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    observed_wall_clock_unix_ms=observed,
                )

    def apply_fenced_domain_mutation(
        self,
        execution_id: str,
        *,
        expected_head_transaction_sha256: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        proposal: PerTaskMutationProposal,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LifecycleView:
        """Commit a typed domain fact under the canonical MainSession writer fence."""

        _assert_not_effect_start_callback_reentry()
        if proposal.authority_ref == CHILD_CONTROLLER_AUTHORITY_REF:
            raise LifecycleAuthorizationError(
                "child controller facts require the private composition writer"
            )
        with self.task_store._fresh_runtime_fence():
            candidate = self.lifecycle.read_lifecycle_view(execution_id)
            preverification = None
            if (
                candidate.head_transaction_sha256
                == expected_head_transaction_sha256
                and candidate.head_sequence == lease_fence.ledger_sequence
                and candidate.generation == lease_fence.generation
            ):
                with _main_session_fenced_verification_scope():
                    preverification = (
                        self.lifecycle._preverify_fenced_domain_mutation(
                            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                            execution_id=execution_id,
                            expected_head_transaction_sha256=(
                                expected_head_transaction_sha256
                            ),
                            lease_fence=lease_fence,
                            lease_owner_ref=lease_owner_ref,
                            proposal=proposal,
                            view=candidate,
                        )
                    )
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                observed = self._observe_locked(
                    execution_id, observed_wall_clock_unix_ms, persist=False,
                )
                return self.lifecycle._apply_fenced_domain_mutation(
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    execution_id=execution_id,
                    expected_head_transaction_sha256=(
                        expected_head_transaction_sha256
                    ),
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    observed_wall_clock_unix_ms=observed,
                    commit_wall_clock=lambda: self._observe_locked(
                        execution_id, None
                    ),
                    command_id=command_id,
                    proposal=proposal,
                    preverification=preverification,
                )

    def _commit_step_result_candidate(self, candidate, *, proposals, accounting_only):
        from .step_result_phase import StepResultCandidate

        if type(candidate) is not StepResultCandidate or candidate.writer is not self:
            raise LifecycleAuthorizationError("result phase writer candidate is foreign")
        candidate.assert_owner()
        if candidate.verified_publication != (self.lifecycle, accounting_only, proposals):
            raise LifecycleAuthorizationError("result phase lacks registered domain verification")
        execution_id = candidate.view.execution_id
        with self.task_store._fresh_runtime_fence(), self.task_store._startup_runtime_fence(), _CrossProcessFileLock(self._lock_path(execution_id)):
            observed = self._observe_locked(execution_id, candidate.occurred_at_unix_ms, persist=False)
            return self.lifecycle._apply_step_result_candidate(
                _capability=_LIFECYCLE_INTERNAL_CAPABILITY, candidate=candidate,
                proposals=proposals, accounting_only=accounting_only,
                observed_wall_clock_unix_ms=observed,
                commit_wall_clock=lambda: self._observe_locked(execution_id, None),
            )

    def _commit_step_preparation_candidate(self, candidate, *, proposals):
        from .step_preparation_phase import StepPreparationCandidate

        if (type(candidate) is not StepPreparationCandidate or candidate.writer is not self
                or candidate.verified_publication != (self.lifecycle, proposals)):
            raise LifecycleAuthorizationError("preparation writer candidate is foreign")
        candidate.assert_owner()
        execution_id = candidate.view.execution_id
        with (
            self.task_store._fresh_runtime_fence(),
            self.task_store._startup_runtime_fence(),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            observed = self._observe_locked(execution_id, candidate.occurred_at_unix_ms, persist=False)
            return self.lifecycle._apply_step_preparation_candidate(
                _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                candidate=candidate, proposals=proposals,
                observed_wall_clock_unix_ms=observed,
                commit_wall_clock=lambda: self._observe_locked(execution_id, None),
            )

    def enter_waiting(
        self,
        request: ConsultationRequest,
        *,
        expected_head_transaction_sha256: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        obligation_authority_ref: str,
        command_id: str,
    ) -> LifecycleView:
        """Release a live slot only under its current, unexpired lease fence."""

        _assert_not_effect_start_callback_reentry()
        execution_id = request.task_execution_id
        with self.task_store._fresh_runtime_fence():
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                observed = self._observe_locked(execution_id, None)
                result = self.lifecycle._enter_waiting_under_lease_fence(
                    request,
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    command_id=command_id,
                    obligation_authority_ref=obligation_authority_ref,
                    expected_head_transaction_sha256=(
                        expected_head_transaction_sha256
                    ),
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    observed_wall_clock_unix_ms=observed,
                )
        self.lifecycle._notify_lifecycle_change(result)
        return result

    def requeue_from_reply(
        self,
        reply: ConsultationReply,
        *,
        command_id: str,
    ) -> LifecycleView:
        """Accept a trusted Beichen reply before its durable receipt deadline."""

        _assert_not_effect_start_callback_reentry()
        execution_id = reply.task_execution_id
        with self.task_store._fresh_runtime_fence():
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                observed = self._observe_locked(execution_id, None)
                result = self.lifecycle._requeue_from_verified_reply(
                    reply,
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    command_id=command_id,
                    observed_wall_clock_unix_ms=observed,
                )
        self.lifecycle._notify_lifecycle_change(result)
        return result

    def expire_consultation(
        self,
        execution_id: str,
        *,
        request_id: str,
        generation: int,
        command_id: str,
    ) -> LifecycleView:
        """Resolve an elapsed consultation using the durable lease clock high-water."""

        _assert_not_effect_start_callback_reentry()
        with self.task_store._fresh_runtime_fence():
            with (
                self.task_store._startup_runtime_fence(),
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                observed = self._observe_locked(execution_id, None)
                result = self.lifecycle._expire_consultation_under_trusted_clock(
                    _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                    execution_id=execution_id,
                    request_id=request_id,
                    generation=generation,
                    command_id=command_id,
                    observed_wall_clock_unix_ms=observed,
                )
        self.lifecycle._notify_lifecycle_change(result)
        return result

    def _acquire_queued_under_scheduler_fence(
        self,
        execution_id: str,
        *,
        lease_owner_ref: str,
        command_id: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence:
        with self.task_store._fresh_runtime_fence():
            return self._acquire_queued_startup_gate_held(
                execution_id,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )

    def _acquire_queued_startup_gate_held(
        self,
        execution_id: str,
        *,
        lease_owner_ref: str,
        command_id: str | None = None,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence:
        _assert_not_effect_start_callback_reentry()
        with (
            self.task_store._startup_runtime_fence(),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            observed = self._observe_locked(
                execution_id, observed_wall_clock_unix_ms, persist=False,
            )
            view = self.lifecycle.read_lifecycle_view(execution_id)
            observed = self._observe_locked(
                execution_id, max(observed, view.task_execution.updated_at_unix_ms),
            )
            if view.cancel_intent_recorded:
                raise LeaseConflictError("durable cancel intent blocks lease acquisition")
            if view.task_execution.lifecycle_state is not TaskLifecycleState.QUEUED:
                raise LeaseConflictError("only queued tasks can acquire a fresh slot")
            return self._acquire_queued_locked(
                view,
                lease_owner_ref=lease_owner_ref,
                observed=observed,
                command_id=command_id,
            )

    def _acquire_queued_locked(
        self,
        view: LifecycleView,
        *,
        lease_owner_ref: str,
        observed: int,
        command_id: str | None,
    ) -> LeaseFence:
        generation = view.generation + 1
        command = command_id or _stable_ref("lease-acquire", view.execution_id, generation)

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            if (
                current.task_execution.lifecycle_state is not TaskLifecycleState.QUEUED
                or current.cancel_intent_recorded
            ):
                raise LeaseConflictError("task is no longer dispatchable")
            session_id = _stable_ref("session", view.execution_id, generation)
            lease_id = _stable_ref("lease", view.execution_id, generation)
            session = AgentSession(
                schema_version="2.0",
                session_id=session_id,
                owner=AgentExecutionOwner(
                    task_execution_id=view.execution_id,
                    identity=current.main_agent.identity,
                    parent_main_agent=None,
                    assignment_id=None,
                ),
                generation=generation,
                lease_id=lease_id,
                lease_generation=generation,
                lease_owner_ref=lease_owner_ref,
                lease_deadline_unix_ms=observed + MAIN_SESSION_LEASE_TTL_MS,
                state=AgentSessionState.RUNNING,
                last_committed_sequence=sequence,
                created_at_unix_ms=observed,
                ended_at_unix_ms=None,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "lifecycle_state": TaskLifecycleState.ACTIVE,
                        "generation": generation,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": observed,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "state": AgentLogicalState.RUNNING,
                        "current_session_id": session_id,
                        "current_generation": generation,
                        "updated_at_unix_ms": observed,
                    }
                ),
                agent_sessions=(session,),
                new_generation=generation,
            )

        result = self.lifecycle._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=view.execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command,
            operation="lease.acquire",
            command_payload={
                "lease_owner_ref": lease_owner_ref,
                "observed_wall_clock_unix_ms": observed,
                "generation": generation,
            },
            mutation=build,
            committed_at_unix_ms=observed,
        )
        return _fence(result)

    def takeover_expired(
        self,
        execution_id: str,
        *,
        lease_owner_ref: str,
        command_id: str | None = None,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence:
        with self.task_store._fresh_runtime_fence():
            return self._takeover_expired_startup_gate_held(
                execution_id,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )

    def _takeover_expired_startup_gate_held(
        self,
        execution_id: str,
        *,
        lease_owner_ref: str,
        command_id: str | None = None,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence:
        _assert_not_effect_start_callback_reentry()
        with (
            self.task_store._startup_runtime_fence(),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            observed = self._observe_locked(
                execution_id, observed_wall_clock_unix_ms, persist=False,
            )
            view = self.lifecycle.read_lifecycle_view(execution_id)
            observed = self._observe_locked(
                execution_id, max(observed, view.task_execution.updated_at_unix_ms),
            )
            return self._takeover_locked(
                view,
                lease_owner_ref=lease_owner_ref,
                observed=observed,
                command_id=command_id,
                command_observed_wall_clock_unix_ms=(
                    observed_wall_clock_unix_ms
                ),
            )

    def _takeover_locked(
        self,
        view: LifecycleView,
        *,
        lease_owner_ref: str,
        observed: int,
        command_id: str | None,
        command_observed_wall_clock_unix_ms: int | None,
    ) -> LeaseFence:
        old = view.current_session
        # Finalization evidence is generation-bound; a new lease identity and
        # ledger head fence the expired owner without invalidating that evidence.
        preserve_generation = (
            view.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING
        )
        generation = view.generation if preserve_generation else view.generation + 1
        predecessor_session_id = "missing-session" if old is None else old.session_id
        command = command_id or _stable_takeover_ref(
            "lease-takeover",
            view.execution_id,
            generation,
            predecessor_session_id,
        )

        def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
            if old is None or old.lease_deadline_unix_ms is None:
                raise LeaseConflictError(
                    "takeover requires a current leased session"
                )
            if current.task_execution.lifecycle_state not in {
                TaskLifecycleState.ACTIVE,
                TaskLifecycleState.CANCELLING,
                TaskLifecycleState.FINALIZING,
            }:
                raise LeaseConflictError(
                    "task does not own a take-over eligible slot"
                )
            current_old = current.current_session
            if (
                current_old is None
                or current_old.session_id != old.session_id
                or current_old.lease_id != old.lease_id
                or current_old.generation != view.generation
                or current_old.lease_deadline_unix_ms is None
            ):
                raise LeaseConflictError("takeover lease fence changed")
            if observed < current_old.lease_deadline_unix_ms:
                raise LeaseNotExpiredError("MainAgent lease has not expired")
            lost = current_old.model_copy(
                update={
                    "state": AgentSessionState.LOST,
                    "last_committed_sequence": sequence,
                    "ended_at_unix_ms": max(observed, current_old.lease_deadline_unix_ms),
                }
            )
            session_id = _stable_takeover_ref(
                "session",
                view.execution_id,
                generation,
                current_old.session_id,
            )
            lease_id = _stable_takeover_ref(
                "lease",
                view.execution_id,
                generation,
                current_old.session_id,
            )
            replacement = AgentSession(
                schema_version="2.0",
                session_id=session_id,
                owner=AgentExecutionOwner(
                    task_execution_id=view.execution_id,
                    identity=current.main_agent.identity,
                    parent_main_agent=None,
                    assignment_id=None,
                ),
                generation=generation,
                lease_id=lease_id,
                lease_generation=generation,
                lease_owner_ref=lease_owner_ref,
                lease_deadline_unix_ms=observed + MAIN_SESSION_LEASE_TTL_MS,
                state=AgentSessionState.RUNNING,
                last_committed_sequence=sequence,
                created_at_unix_ms=observed,
                ended_at_unix_ms=None,
            )
            return _OwnedLifecycleMutation(
                task_execution=current.task_execution.model_copy(
                    update={
                        "generation": generation,
                        "ledger_sequence": sequence,
                        "updated_at_unix_ms": observed,
                    }
                ),
                main_agent=current.main_agent.model_copy(
                    update={
                        "current_session_id": session_id,
                        "current_generation": generation,
                        "updated_at_unix_ms": observed,
                    }
                ),
                agent_sessions=(lost, replacement),
                new_generation=generation,
            )

        result = self.lifecycle._apply_owned_mutation(
            _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
            execution_id=view.execution_id,
            expected_head_sequence=view.head_sequence,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            expected_generation=view.generation,
            command_id=command,
            operation="lease.takeover",
            command_payload={
                "lease_owner_ref": lease_owner_ref,
                "observed_wall_clock_unix_ms": (
                    command_observed_wall_clock_unix_ms
                ),
            },
            mutation=build,
            committed_at_unix_ms=observed,
        )
        return _fence(result)

    def renew(
        self,
        execution_id: str,
        *,
        expected_ledger_sequence: int,
        generation: int,
        lease_id: str,
        lease_owner_ref: str,
        command_id: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence:
        with self.task_store._fresh_runtime_fence():
            return self._renew_fresh_runtime_gate_held(
                execution_id,
                expected_ledger_sequence=expected_ledger_sequence,
                generation=generation,
                lease_id=lease_id,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )

    def _renew_fresh_runtime_gate_held(
        self,
        execution_id: str,
        *,
        expected_ledger_sequence: int,
        generation: int,
        lease_id: str,
        lease_owner_ref: str,
        command_id: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence:
        _assert_not_effect_start_callback_reentry()
        command_observed_wall_clock_unix_ms = observed_wall_clock_unix_ms
        with (
            self.task_store._startup_runtime_fence(),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            observed = self._observe_locked(
                execution_id, observed_wall_clock_unix_ms, persist=False,
            )
            view = self.lifecycle.read_lifecycle_view(execution_id)
            observed = self._observe_locked(
                execution_id, max(observed, view.task_execution.updated_at_unix_ms),
            )
            def build(current: LifecycleView, sequence: int) -> _OwnedLifecycleMutation:
                self._validate_write_fence(
                    current,
                    expected_ledger_sequence=expected_ledger_sequence,
                    generation=generation,
                    lease_id=lease_id,
                    lease_owner_ref=lease_owner_ref,
                    observed_wall_clock_unix_ms=observed,
                )
                current_session = current.current_session
                assert (
                    current_session is not None
                    and current_session.lease_deadline_unix_ms is not None
                )
                last_extension_at = (
                    current_session.lease_deadline_unix_ms
                    - MAIN_SESSION_LEASE_TTL_MS
                )
                new_deadline = current_session.lease_deadline_unix_ms
                if (
                    observed
                    >= last_extension_at + MAIN_SESSION_HEARTBEAT_CADENCE_MS
                ):
                    new_deadline = max(
                        new_deadline,
                        observed + MAIN_SESSION_LEASE_TTL_MS,
                    )
                renewed = current_session.model_copy(
                    update={
                        "lease_deadline_unix_ms": new_deadline,
                        "last_committed_sequence": sequence,
                    }
                )
                return _OwnedLifecycleMutation(
                    task_execution=current.task_execution.model_copy(
                        update={
                            "ledger_sequence": sequence,
                            "updated_at_unix_ms": observed,
                        }
                    ),
                    main_agent=current.main_agent.model_copy(
                        update={"updated_at_unix_ms": observed}
                    ),
                    agent_sessions=(renewed,),
                    new_generation=current.generation,
                )

            result = self.lifecycle._apply_owned_mutation(
                _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
                execution_id=execution_id,
                expected_head_sequence=view.head_sequence,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                expected_generation=view.generation,
                command_id=command_id,
                operation="lease.renew",
                command_payload={
                    "expected_ledger_sequence": expected_ledger_sequence,
                    "generation": generation,
                    "lease_id": lease_id,
                    "lease_owner_ref": lease_owner_ref,
                    "observed_wall_clock_unix_ms": (
                        command_observed_wall_clock_unix_ms
                    ),
                },
                mutation=build,
                committed_at_unix_ms=observed,
            )
            return _fence(result)

    def validate_write_fence(
        self,
        execution_id: str,
        *,
        expected_ledger_sequence: int,
        generation: int,
        lease_id: str,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LifecycleView:
        with self.task_store._fresh_runtime_fence():
            return self._validate_write_fence_fresh_runtime_gate_held(
                execution_id,
                expected_ledger_sequence=expected_ledger_sequence,
                generation=generation,
                lease_id=lease_id,
                lease_owner_ref=lease_owner_ref,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )

    def _validate_write_fence_fresh_runtime_gate_held(
        self,
        execution_id: str,
        *,
        expected_ledger_sequence: int,
        generation: int,
        lease_id: str,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LifecycleView:
        _assert_not_effect_start_callback_reentry()
        with (
            self.task_store._startup_runtime_fence(),
            _CrossProcessFileLock(self._lock_path(execution_id)),
        ):
            observed = self._observe_locked(
                execution_id, observed_wall_clock_unix_ms
            )
            view = self.lifecycle.read_lifecycle_view(execution_id)
            self._validate_write_fence(
                view,
                expected_ledger_sequence=expected_ledger_sequence,
                generation=generation,
                lease_id=lease_id,
                lease_owner_ref=lease_owner_ref,
                observed_wall_clock_unix_ms=observed,
            )
            return view

    def recover(
        self,
        execution_ids: tuple[str, ...],
        *,
        observed_wall_clock_unix_ms: int | None = None,
        _startup_source_heads: Mapping[str, str] | None = None,
    ) -> tuple[LeaseRecoveryItem, ...]:
        """Rebuild lease status after mutable-task recovery without taking ownership."""

        _assert_not_effect_start_callback_reentry()
        recovered: list[LeaseRecoveryItem] = []
        for execution_id in tuple(dict.fromkeys(execution_ids)):
            if _startup_source_heads is None:
                startup_fence = self.task_store._startup_runtime_fence()
            else:
                source_head_sha256 = _startup_source_heads.get(execution_id)
                if (
                    source_head_sha256 is None
                    or self.task_store._startup_authority_snapshot(execution_id)[0]
                    != source_head_sha256
                ):
                    raise LeaseConflictError(
                        "startup lease recovery source head changed"
                    )
                startup_fence = (
                    self.task_store._startup_recovery_mutation_fence(
                        operation="lease.recover",
                        target_ref=execution_id,
                        source_head_sha256=source_head_sha256,
                    )
                )
            with (
                startup_fence,
                _CrossProcessFileLock(self._lock_path(execution_id)),
            ):
                try:
                    view = self.lifecycle.read_lifecycle_view(execution_id)
                except (LedgerConflictError, LedgerSealedError):
                    continue
                session = view.current_session
                if (
                    session is None
                    or session.lease_id is None
                    or session.lease_owner_ref is None
                    or session.lease_deadline_unix_ms is None
                ):
                    continue
                supplied = (
                    observed_wall_clock_unix_ms
                    if observed_wall_clock_unix_ms is not None
                    else self._wall_clock()
                )
                observed = self._observe_locked(
                    execution_id,
                    max(supplied, view.task_execution.updated_at_unix_ms),
                )
                recovered.append(
                    LeaseRecoveryItem(
                        task_execution_id=execution_id,
                        generation=session.generation,
                        lease_id=session.lease_id,
                        lease_owner_ref=session.lease_owner_ref,
                        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
                        expired=observed >= session.lease_deadline_unix_ms,
                    )
                )
        return tuple(recovered)

    @staticmethod
    def _validate_write_fence(
        view: LifecycleView,
        *,
        expected_ledger_sequence: int,
        generation: int,
        lease_id: str,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int,
    ) -> None:
        session = view.current_session
        if (
            view.head_sequence != expected_ledger_sequence
            or view.generation != generation
            or session is None
            or session.generation != generation
            or session.lease_generation != generation
            or session.lease_id != lease_id
            or session.lease_owner_ref != lease_owner_ref
            or session.lease_deadline_unix_ms is None
            or observed_wall_clock_unix_ms >= session.lease_deadline_unix_ms
            or session.state
            not in {
                AgentSessionState.LEASED,
                AgentSessionState.RUNNING,
                AgentSessionState.RELEASING,
            }
        ):
            from .lifecycle import _write_fence_rejection_facts

            error = LeaseConflictError("AgentSession writer fence is stale")
            error._fence_rejection = _write_fence_rejection_facts(
                view,
                expected_ledger_sequence=expected_ledger_sequence,
                generation=generation,
                lease_id=lease_id,
                lease_owner_ref=lease_owner_ref,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )
            raise error


__all__ = [
    "LEASE_SCHEMA_VERSION",
    "LeaseConflictError",
    "LeaseError",
    "LeaseFence",
    "LeaseNotExpiredError",
    "LeaseRecoveryItem",
    "MAIN_SESSION_HEARTBEAT_CADENCE_MS",
    "MAIN_SESSION_LEASE_TTL_MS",
    "MainSessionLeaseManager",
    "ObservedWallClockHighWater",
]
