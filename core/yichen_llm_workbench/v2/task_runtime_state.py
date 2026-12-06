"""Process-local task authority, independent of journals and replay projections.

Only accepted immutable values belong in RuntimeValueRef. Their identity, not
serialization or user-defined equality, is used for command conflict detection.
Data refs name business records; this module never loads or writes those records.
An applied dispatch mutation is a one-use authorization, not proof of execution.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import Enum
from itertools import count
from threading import RLock
from typing import Generic, TypeVar
from uuid import uuid4

from .task_runtime_budget import RuntimeBudgetState


class RuntimeStateError(RuntimeError):
    pass


class RuntimeStateConflict(RuntimeStateError):
    pass


class RuntimeTaskClosed(RuntimeStateError):
    pass


class RuntimeTaskStatus(str, Enum):
    ACTIVE = "active"
    CANCELLING = "cancelling"
    FINALIZING = "finalizing"
    RETIRED = "retired"


class RuntimeAttemptKind(str, Enum):
    MODEL = "model"
    TOOL = "tool"
    CHILD = "child"


class RuntimeAttemptStatus(str, Enum):
    CLAIMED = "claimed"
    DISPATCHED = "dispatched"
    UNKNOWN = "unknown"
    COMPLETED = "completed"
    FAILED = "failed"
    NOT_EXECUTED = "not_executed"


_VALUE_IDENTITIES = count(1)
_REGISTRY_ISSUER = object()
_OPEN = frozenset({RuntimeAttemptStatus.CLAIMED, RuntimeAttemptStatus.DISPATCHED,
                   RuntimeAttemptStatus.UNKNOWN})
_RESULTS = frozenset({RuntimeAttemptStatus.UNKNOWN, RuntimeAttemptStatus.COMPLETED,
                      RuntimeAttemptStatus.FAILED, RuntimeAttemptStatus.NOT_EXECUTED})
T = TypeVar("T")


def _text(value: str, name: str) -> None:
    if type(value) is not str or not value:
        raise ValueError(f"{name} must be nonempty text")


@dataclass(frozen=True, slots=True)
class RuntimeDataRef:
    reference: str

    def __post_init__(self) -> None:
        _text(self.reference, "reference")


@dataclass(frozen=True, slots=True, eq=False)
class RuntimeValueRef(Generic[T]):
    reference: str
    value: T
    identity: int = field(default_factory=lambda: next(_VALUE_IDENTITIES), init=False)

    def __post_init__(self) -> None:
        _text(self.reference, "reference")


@dataclass(frozen=True, slots=True)
class RuntimeTaskVersion:
    execution_id: str
    owner_epoch: str
    revision: int

    def __post_init__(self) -> None:
        _text(self.execution_id, "execution_id")
        _text(self.owner_epoch, "owner_epoch")
        if type(self.revision) is not int or self.revision < 0:
            raise ValueError("revision must be a nonnegative integer")


class _Keep(Enum):
    VALUE = "keep"


KEEP = _Keep.VALUE


@dataclass(frozen=True, slots=True)
class RuntimeTaskUpdate:
    plan: RuntimeValueRef | None | _Keep = KEEP
    active_item_id: str | None | _Keep = KEEP
    proposal: RuntimeValueRef | None | _Keep = KEEP
    context: RuntimeValueRef | None | _Keep = KEEP
    budget: RuntimeValueRef | None | _Keep = KEEP


@dataclass(frozen=True, slots=True)
class RuntimeAttemptToken:
    execution_id: str
    owner_epoch: str
    attempt_id: str
    kind: RuntimeAttemptKind
    claim_revision: int

    def __post_init__(self) -> None:
        _text(self.execution_id, "execution_id")
        _text(self.owner_epoch, "owner_epoch")
        _text(self.attempt_id, "attempt_id")
        if type(self.kind) is not RuntimeAttemptKind:
            raise TypeError("kind must be RuntimeAttemptKind")
        if type(self.claim_revision) is not int or self.claim_revision < 1:
            raise ValueError("claim revision must be positive")


@dataclass(frozen=True, slots=True)
class RuntimeAttemptSnapshot:
    token: RuntimeAttemptToken
    status: RuntimeAttemptStatus
    request_ref: RuntimeDataRef
    result_ref: RuntimeDataRef | None = None
    usage_ref: RuntimeDataRef | None = None


@dataclass(frozen=True, slots=True)
class RuntimeChildDelivery:
    token: RuntimeAttemptToken
    status: RuntimeAttemptStatus
    result_ref: RuntimeDataRef
    usage_ref: RuntimeDataRef


@dataclass(frozen=True, slots=True)
class RuntimeMutationResult:
    version: RuntimeTaskVersion
    applied: bool
    attempt: RuntimeAttemptToken | None = None


@dataclass(frozen=True, slots=True)
class RuntimeTaskSnapshot:
    version: RuntimeTaskVersion
    status: RuntimeTaskStatus
    admission: RuntimeValueRef | None
    plan: RuntimeValueRef | None
    active_item_id: str | None
    proposal: RuntimeValueRef | None
    context: RuntimeValueRef | None
    budget: RuntimeValueRef | None
    cancel_ref: RuntimeDataRef | None
    terminal_ref: RuntimeDataRef | None
    open_attempt_count: int
    unknown_attempt_count: int
    pending_child_count: int
    budget_release_ready: bool

    @property
    def accepts_successor_work(self) -> bool:
        return self.status is RuntimeTaskStatus.ACTIVE

    @property
    def release_ready(self) -> bool:
        return (self.status in {RuntimeTaskStatus.CANCELLING, RuntimeTaskStatus.FINALIZING}
                and self.terminal_ref is not None and self.open_attempt_count == 0
                and self.pending_child_count == 0 and self.budget_release_ready)


@dataclass(frozen=True, slots=True)
class _Command:
    signature: tuple
    version: RuntimeTaskVersion
    attempt: RuntimeAttemptToken | None


def _data_key(value: RuntimeDataRef) -> str:
    if type(value) is not RuntimeDataRef:
        raise TypeError("business record reference must be RuntimeDataRef")
    return value.reference


def _value_key(value: RuntimeValueRef | None | _Keep):
    if value is KEEP or value is None:
        return value
    if type(value) is not RuntimeValueRef:
        raise TypeError("current state must use an accepted RuntimeValueRef")
    return value.identity


class RuntimeTaskOwner:
    """One lock protects one task and all of its external attempt identities.

    Command ids are unique across operations within this owner. Exact command
    replay is a no-op even when its expected version has since become stale.
    Final result replay is also a no-op; conflicting final results are rejected.
    Retirement drops current values and per-attempt/command indexes. Afterwards
    only snapshot reads and exact retirement replay are valid.
    """

    def __init__(self, *, execution_id: str, owner_epoch: str,
                 admission: RuntimeValueRef, _issuer: object = None) -> None:
        if _issuer is not _REGISTRY_ISSUER:
            raise RuntimeStateConflict("task owners must be issued by their registry")
        _text(execution_id, "execution_id")
        _text(owner_epoch, "owner_epoch")
        _value_key(admission)
        if admission is None or admission is KEEP:
            raise TypeError("admission must be an accepted value")
        self._lock = RLock()
        self._version = RuntimeTaskVersion(execution_id, owner_epoch, 0)
        self._status = RuntimeTaskStatus.ACTIVE
        self._admission = admission
        self._plan = self._proposal = self._context = self._budget = None
        self._active_item_id: str | None = None
        self._cancel_ref: RuntimeDataRef | None = None
        self._terminal_ref: RuntimeDataRef | None = None
        self._attempts: dict[str, RuntimeAttemptSnapshot] = {}
        self._open_attempt_ids: set[str] = set()
        self._deliveries: dict[str, RuntimeChildDelivery] = {}
        self._commands: dict[str, _Command] = {}
        self._open_count = self._unknown_count = 0

    def snapshot(self) -> RuntimeTaskSnapshot:
        with self._lock:
            return RuntimeTaskSnapshot(
                self._version, self._status, self._admission, self._plan,
                self._active_item_id, self._proposal, self._context, self._budget,
                self._cancel_ref, self._terminal_ref, self._open_count,
                self._unknown_count, len(self._deliveries), self._budget_is_released())

    def _budget_is_released(self) -> bool:
        if self._budget is None:
            return True
        state = self._budget.value
        return type(state) is RuntimeBudgetState and not state.reservations

    def _replay(self, command_id: str, signature: tuple) -> RuntimeMutationResult | None:
        _text(command_id, "command_id")
        old = self._commands.get(command_id)
        if old is not None:
            if old.signature != signature:
                raise RuntimeStateConflict("command id has a different operation or payload")
            return RuntimeMutationResult(old.version, False, old.attempt)
        if self._status is RuntimeTaskStatus.RETIRED:
            raise RuntimeTaskClosed("task owner is retired")
        return None

    def _expect(self, expected: RuntimeTaskVersion) -> None:
        if type(expected) is not RuntimeTaskVersion or expected != self._version:
            raise RuntimeStateConflict("task version is foreign or stale")

    def _active(self) -> None:
        if self._status is not RuntimeTaskStatus.ACTIVE:
            raise RuntimeTaskClosed("task no longer accepts successor work")

    def _commit(self, command_id: str, signature: tuple, *,
                attempt: RuntimeAttemptToken | None = None,
                changed: bool = True) -> RuntimeMutationResult:
        if changed:
            old = self._version
            self._version = RuntimeTaskVersion(old.execution_id, old.owner_epoch,
                                               old.revision + 1)
        self._commands[command_id] = _Command(signature, self._version, attempt)
        return RuntimeMutationResult(self._version, changed, attempt)

    def publish(self, *, expected: RuntimeTaskVersion, command_id: str,
                update: RuntimeTaskUpdate) -> RuntimeMutationResult:
        if type(update) is not RuntimeTaskUpdate:
            raise TypeError("update must be RuntimeTaskUpdate")
        keys = tuple(_value_key(value) for value in
                     (update.plan, update.proposal, update.context, update.budget))
        if update.active_item_id is not None and update.active_item_id is not KEEP:
            _text(update.active_item_id, "active_item_id")
        signature = ("publish", *keys, update.active_item_id)
        with self._lock:
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            self._expect(expected)
            self._active()
            if update.budget is None and self._budget is not None:
                raise RuntimeStateConflict("published accounting state cannot be discarded")
            for attribute, value in (("_plan", update.plan), ("_proposal", update.proposal),
                                     ("_context", update.context), ("_budget", update.budget),
                                     ("_active_item_id", update.active_item_id)):
                if value is not KEEP:
                    setattr(self, attribute, value)
            return self._commit(command_id, signature)

    def claim_attempt(self, *, expected: RuntimeTaskVersion, command_id: str,
                      attempt_id: str, kind: RuntimeAttemptKind,
                      request_ref: RuntimeDataRef,
                      budget: RuntimeValueRef | _Keep = KEEP) -> RuntimeMutationResult:
        _text(attempt_id, "attempt_id")
        if type(kind) is not RuntimeAttemptKind:
            raise TypeError("kind must be RuntimeAttemptKind")
        budget_key = _value_key(budget)
        if budget is None:
            raise TypeError("claim budget cannot clear accounting state")
        signature = ("claim", attempt_id, kind, _data_key(request_ref), budget_key)
        with self._lock:
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            self._expect(expected)
            self._active()
            if attempt_id in self._attempts:
                raise RuntimeStateConflict("attempt identity was already used")
            token = RuntimeAttemptToken(self._version.execution_id, self._version.owner_epoch,
                                        attempt_id, kind, self._version.revision + 1)
            self._attempts[attempt_id] = RuntimeAttemptSnapshot(
                token, RuntimeAttemptStatus.CLAIMED, request_ref)
            self._open_attempt_ids.add(attempt_id)
            if budget is not KEEP:
                self._budget = budget
            self._open_count += 1
            return self._commit(command_id, signature, attempt=token)

    def _attempt(self, token: RuntimeAttemptToken) -> RuntimeAttemptSnapshot:
        if type(token) is not RuntimeAttemptToken:
            raise TypeError("attempt token must be RuntimeAttemptToken")
        record = self._attempts.get(token.attempt_id)
        if record is None or record.token != token:
            raise RuntimeStateConflict("attempt token is foreign or unavailable")
        return record

    def attempt(self, token: RuntimeAttemptToken) -> RuntimeAttemptSnapshot:
        with self._lock:
            return self._attempt(token)

    def mark_dispatched(self, *, expected: RuntimeTaskVersion, command_id: str,
                        token: RuntimeAttemptToken,
                        budget: RuntimeValueRef | _Keep = KEEP) -> RuntimeMutationResult:
        budget_key = _value_key(budget)
        if budget is None:
            raise TypeError("dispatch budget cannot clear accounting state")
        signature = ("dispatch", token, budget_key)
        with self._lock:
            record = self._attempt(token)
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            self._expect(expected)
            self._active()
            if record.status is not RuntimeAttemptStatus.CLAIMED:
                raise RuntimeStateConflict("attempt is not available for dispatch")
            self._attempts[token.attempt_id] = RuntimeAttemptSnapshot(
                token, RuntimeAttemptStatus.DISPATCHED, record.request_ref)
            if budget is not KEEP:
                self._budget = budget
            return self._commit(command_id, signature, attempt=token)

    def request_cancel(self, *, command_id: str,
                       reason_ref: RuntimeDataRef) -> RuntimeMutationResult:
        signature = ("cancel", _data_key(reason_ref))
        with self._lock:
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            if self._cancel_ref is not None:
                return self._commit(command_id, signature, changed=False)
            if self._status is RuntimeTaskStatus.ACTIVE:
                self._status = RuntimeTaskStatus.CANCELLING
            self._cancel_ref = reason_ref
            # No transport owns a CLAIMED attempt yet; dispatched work is kept.
            for attempt_id in tuple(self._open_attempt_ids):
                record = self._attempts[attempt_id]
                if record.status is RuntimeAttemptStatus.CLAIMED:
                    self._attempts[attempt_id] = RuntimeAttemptSnapshot(
                        record.token, RuntimeAttemptStatus.NOT_EXECUTED, record.request_ref)
                    self._open_count -= 1
                    self._open_attempt_ids.remove(attempt_id)
            return self._commit(command_id, signature)

    def accept_result(self, *, command_id: str, token: RuntimeAttemptToken,
                      outcome: RuntimeAttemptStatus, result_ref: RuntimeDataRef,
                      usage_ref: RuntimeDataRef,
                      expected: RuntimeTaskVersion | None = None,
                      budget: RuntimeValueRef | _Keep = KEEP) -> RuntimeMutationResult:
        """Accept a physical outcome, including after cancellation/finalization.

        UNKNOWN retains responsibility. Only resolve_unknown may replace it.
        Real usage validation/accounting belongs to the bound budget policy.
        """
        return self._result(command_id=command_id, token=token, outcome=outcome,
                            result_ref=result_ref, usage_ref=usage_ref, resolving=False,
                            expected=expected, budget=budget)

    def resolve_unknown(self, *, command_id: str, token: RuntimeAttemptToken,
                        outcome: RuntimeAttemptStatus, result_ref: RuntimeDataRef,
                        usage_ref: RuntimeDataRef,
                        expected: RuntimeTaskVersion | None = None,
                        budget: RuntimeValueRef | _Keep = KEEP) -> RuntimeMutationResult:
        return self._result(command_id=command_id, token=token, outcome=outcome,
                            result_ref=result_ref, usage_ref=usage_ref, resolving=True,
                            expected=expected, budget=budget)

    def _result(self, *, command_id: str, token: RuntimeAttemptToken,
                outcome: RuntimeAttemptStatus, result_ref: RuntimeDataRef,
                usage_ref: RuntimeDataRef, resolving: bool,
                expected: RuntimeTaskVersion | None,
                budget: RuntimeValueRef | _Keep) -> RuntimeMutationResult:
        if type(outcome) is not RuntimeAttemptStatus or outcome not in _RESULTS:
            raise ValueError("result requires an external outcome")
        if resolving and outcome is RuntimeAttemptStatus.UNKNOWN:
            raise ValueError("unknown resolution must establish a known outcome")
        budget_key = _value_key(budget)
        if budget is None or (budget is not KEEP and expected is None):
            raise ValueError("accounting publication requires a current task version")
        signature = ("resolve" if resolving else "result", token, outcome,
                     _data_key(result_ref), _data_key(usage_ref), budget_key)
        with self._lock:
            record = self._attempt(token)
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            if (record.status is outcome and record.result_ref == result_ref
                    and record.usage_ref == usage_ref):
                return self._commit(command_id, signature, attempt=token, changed=False)
            if expected is not None:
                self._expect(expected)
            required = RuntimeAttemptStatus.UNKNOWN if resolving else RuntimeAttemptStatus.DISPATCHED
            cancelled_claim = (record.status is RuntimeAttemptStatus.NOT_EXECUTED
                               and record.result_ref is None and not resolving
                               and outcome is RuntimeAttemptStatus.NOT_EXECUTED)
            if record.status is not required:
                if not (not resolving and record.status is RuntimeAttemptStatus.CLAIMED
                        and outcome is RuntimeAttemptStatus.NOT_EXECUTED) and not cancelled_claim:
                    raise RuntimeStateConflict("result conflicts with current attempt outcome")
            self._attempts[token.attempt_id] = RuntimeAttemptSnapshot(
                token, outcome, record.request_ref, result_ref, usage_ref)
            if budget is not KEEP:
                self._budget = budget
            if record.status is RuntimeAttemptStatus.UNKNOWN:
                self._unknown_count -= 1
            if outcome is RuntimeAttemptStatus.UNKNOWN:
                self._unknown_count += 1
            else:
                if not cancelled_claim:
                    self._open_count -= 1
                    self._open_attempt_ids.remove(token.attempt_id)
                if token.kind is RuntimeAttemptKind.CHILD:
                    self._deliveries[token.attempt_id] = RuntimeChildDelivery(
                        token, outcome, result_ref, usage_ref)
            return self._commit(command_id, signature, attempt=token)

    def pending_child_deliveries(self) -> tuple[RuntimeChildDelivery, ...]:
        with self._lock:
            return tuple(self._deliveries.values())

    def ack_child_delivery(self, *, command_id: str,
                           token: RuntimeAttemptToken) -> RuntimeMutationResult:
        signature = ("child-ack", token)
        with self._lock:
            record = self._attempt(token)
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            if token.kind is not RuntimeAttemptKind.CHILD or record.status in _OPEN:
                raise RuntimeStateConflict("child has no final delivery")
            delivery = self._deliveries.pop(token.attempt_id, None)
            return self._commit(command_id, signature, attempt=token,
                                changed=delivery is not None)

    def request_terminal(self, *, expected: RuntimeTaskVersion, command_id: str,
                         terminal_ref: RuntimeDataRef) -> RuntimeMutationResult:
        signature = ("terminal", _data_key(terminal_ref))
        with self._lock:
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            self._expect(expected)
            if self._terminal_ref is not None:
                if self._terminal_ref != terminal_ref:
                    raise RuntimeStateConflict("terminal record was already selected")
                return self._commit(command_id, signature, changed=False)
            self._terminal_ref = terminal_ref
            if self._status is RuntimeTaskStatus.ACTIVE:
                self._status = RuntimeTaskStatus.FINALIZING
            return self._commit(command_id, signature)

    def retire(self, *, expected: RuntimeTaskVersion,
               command_id: str) -> RuntimeMutationResult:
        signature = ("retire",)
        with self._lock:
            replay = self._replay(command_id, signature)
            if replay is not None:
                return replay
            self._expect(expected)
            if (self._status not in {RuntimeTaskStatus.CANCELLING, RuntimeTaskStatus.FINALIZING}
                    or self._terminal_ref is None or self._open_count or self._deliveries
                    or not self._budget_is_released()):
                raise RuntimeStateConflict("task still owns work, delivery, or terminal responsibility")
            self._status = RuntimeTaskStatus.RETIRED
            self._admission = self._plan = self._proposal = self._context = self._budget = None
            self._active_item_id = None
            self._attempts.clear()
            self._open_attempt_ids.clear()
            self._commands.clear()
            return self._commit(command_id, signature)


class RuntimeTaskRegistry:
    """A fresh process epoch starts empty; journals are not an input to admission."""

    def __init__(self) -> None:
        self._lock = RLock()
        self._epoch = uuid4().hex
        self._owners: dict[str, RuntimeTaskOwner] = {}
        self._admissions: dict[str, tuple[str, int]] = {}

    @property
    def owner_epoch(self) -> str:
        return self._epoch

    def admit(self, *, execution_id: str, command_id: str,
              admission: RuntimeValueRef) -> RuntimeTaskOwner:
        _text(execution_id, "execution_id")
        _text(command_id, "command_id")
        identity = _value_key(admission)
        if admission is None or admission is KEEP:
            raise TypeError("admission must be an accepted value")
        signature = (execution_id, identity)
        with self._lock:
            old = self._admissions.get(command_id)
            if old is not None:
                if old != signature:
                    raise RuntimeStateConflict("admission command conflicts")
                return self._owners[execution_id]
            if execution_id in self._owners:
                raise RuntimeStateConflict("execution identity was already admitted")
            owner = RuntimeTaskOwner(execution_id=execution_id, owner_epoch=self._epoch,
                                     admission=admission, _issuer=_REGISTRY_ISSUER)
            self._owners[execution_id] = owner
            self._admissions[command_id] = signature
            return owner

    def get(self, execution_id: str) -> RuntimeTaskOwner | None:
        _text(execution_id, "execution_id")
        with self._lock:
            return self._owners.get(execution_id)

    def snapshots(self) -> tuple[RuntimeTaskSnapshot, ...]:
        with self._lock:
            owners = tuple(self._owners.values())
        return tuple(owner.snapshot() for owner in owners)

    def forget_retired(self, owner: RuntimeTaskOwner) -> None:
        """Drop an expired tombstone, never an active or uncertain owner."""
        with self._lock:
            snapshot = owner.snapshot()
            execution_id = snapshot.version.execution_id
            if self._owners.get(execution_id) is not owner or snapshot.status is not RuntimeTaskStatus.RETIRED:
                raise RuntimeStateConflict("Only this registry's retired owner can expire")
            del self._owners[execution_id]
            self._admissions = {key: value for key, value in self._admissions.items() if value[0] != execution_id}
