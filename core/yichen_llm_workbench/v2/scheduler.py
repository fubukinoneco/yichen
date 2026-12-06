from __future__ import annotations

import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import Literal

from pydantic import Field, model_validator

from .contracts import (
    OwnerRef,
    TaskLifecycleState,
    TaskOriginKind,
    WorkbenchV2Contract,
    canonical_sha256,
)
from .identity_contracts import REFERENCE_PATTERN, SHA256_PATTERN
from .leases import LeaseConflictError, LeaseFence, MainSessionLeaseManager
from .lifecycle import (
    LifecycleController,
    _CrossProcessFileLock,
    _atomic_write_json,
    _canonical_root,
    _read_json_model,
)
from .store import (
    FinalLedgerStore,
    LedgerConflictError,
    LedgerSealedError,
    TaskExecutionStore,
)
from .store.store import _StartupAuthorityGate


SCHEDULER_SCHEMA_VERSION: Literal["2.0"] = "2.0"
DEFAULT_ACTIVE_MAIN_SLOTS = 5
# Aging is measured in durable dispatches, not elapsed wall time.
AGING_DISPATCH_THRESHOLD = 8
# Local condition notifications are immediate. Other instances observe durable
# revisions through this bounded, non-busy recheck cadence.
CROSS_INSTANCE_REVISION_RECHECK_SECONDS = 1.0


class SchedulerError(RuntimeError):
    code = "llm.workbench.v2.scheduler_error"


class SchedulerConflictError(SchedulerError):
    code = "llm.workbench.v2.scheduler_conflict"


def scheduler_group_key(owner: OwnerRef, origin_kind: TaskOriginKind) -> str:
    return canonical_sha256(
        {
            "owner_namespace": owner.owner_namespace,
            "owner_id": owner.owner_id,
            "origin_kind": origin_kind.value,
        }
    )


class SchedulerTaskRecord(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = SCHEDULER_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    group_key: str = Field(pattern=SHA256_PATTERN)
    admission_ordinal: int = Field(ge=1)
    queue_ordinal: int | None = Field(default=None, ge=1)
    enqueued_dispatch_count: int | None = Field(default=None, ge=0)
    last_accounted_generation: int = Field(default=0, ge=0)
    retired: bool = False

    @model_validator(mode="after")
    def validate_queue_position(self) -> "SchedulerTaskRecord":
        if (self.queue_ordinal is None) != (self.enqueued_dispatch_count is None):
            raise ValueError("scheduler queue facts must be all present or absent")
        if self.retired and self.queue_ordinal is not None:
            raise ValueError("retired scheduler record cannot remain queued")
        return self


class SchedulerState(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = SCHEDULER_SCHEMA_VERSION
    revision: int = Field(ge=0)
    next_admission_ordinal: int = Field(ge=1)
    next_queue_ordinal: int = Field(ge=1)
    dispatch_count: int = Field(ge=0)
    round_robin_cursor_group: str | None = Field(default=None, pattern=SHA256_PATTERN)
    admission_scope_ordinals: dict[str, int] = Field(default_factory=dict)
    tasks: tuple[SchedulerTaskRecord, ...] = Field(default=(), max_length=100_000)

    @model_validator(mode="after")
    def validate_state(self) -> "SchedulerState":
        execution_ids = [item.execution_id for item in self.tasks]
        if len(set(execution_ids)) != len(execution_ids):
            raise ValueError("scheduler TaskExecution records must be unique")
        admission_ordinals = [item.admission_ordinal for item in self.tasks]
        if any(value >= self.next_admission_ordinal for value in admission_ordinals):
            raise ValueError("scheduler admission ordinal high-water is invalid")
        if any(value >= self.next_admission_ordinal for value in self.admission_scope_ordinals.values()):
            raise ValueError("scheduler scope ordinal high-water is invalid")
        queue_ordinals = [item.queue_ordinal for item in self.tasks if item.queue_ordinal]
        if len(set(queue_ordinals)) != len(queue_ordinals):
            raise ValueError("scheduler queue ordinals must be unique")
        if any(value >= self.next_queue_ordinal for value in queue_ordinals):
            raise ValueError("scheduler queue ordinal high-water is invalid")
        return self


class SchedulerSnapshot(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = SCHEDULER_SCHEMA_VERSION
    revision: int = Field(ge=0)
    dispatch_count: int = Field(ge=0)
    round_robin_cursor_group: str | None = Field(default=None, pattern=SHA256_PATTERN)
    queued_execution_ids: tuple[str, ...] = ()
    active_execution_ids: tuple[str, ...] = ()
    closing_execution_ids: tuple[str, ...] = ()


def _empty_state() -> SchedulerState:
    return SchedulerState(
        revision=0,
        next_admission_ordinal=1,
        next_queue_ordinal=1,
        dispatch_count=0,
        round_robin_cursor_group=None,
        admission_scope_ordinals={},
        tasks=(),
    )


@dataclass(slots=True)
class _AcceptedSchedulerState:
    value: SchedulerState | None = None


class DurableMainScheduler:
    """Persisted grouped FIFO with round-robin fairness and deterministic aging."""

    def __init__(
        self,
        task_store: TaskExecutionStore,
        *,
        active_slots_provider: Callable[[], int] | None = None,
    ) -> None:
        self.task_store = task_store
        self.lifecycle = LifecycleController(task_store)
        self.data_root = _canonical_root(task_store.data_root)
        self._final_store = FinalLedgerStore(self.data_root)
        self._active_slots_provider = active_slots_provider or (
            lambda: DEFAULT_ACTIVE_MAIN_SLOTS
        )
        self._root = self.data_root / "b04" / "scheduler"
        self._state_path = self._root / "state.json"
        self._lock_path = self._root / ".writer.lock"
        self._root.mkdir(parents=True, exist_ok=True)
        self._startup_gate = _StartupAuthorityGate(
            self.data_root,
            self.data_root / "task_state_v2" / ".locks",
            authority_paths=(self._root,),
        )
        self._startup_gate.initialize_empty_root()
        self._condition = threading.Condition()
        self._local_revision = 0

    def _load_locked(self) -> SchedulerState:
        accepted = self.task_store._cached_root_value(
            "scheduler.state", self._state_path, _AcceptedSchedulerState,
        )
        if accepted.value is not None:
            return accepted.value
        try:
            state = _read_json_model(self._state_path, SchedulerState)
        except ValueError as exc:
            raise SchedulerError("durable scheduler state is invalid") from exc
        accepted.value = _empty_state() if state is None else state
        return accepted.value

    def _save_locked(self, state: SchedulerState) -> SchedulerState:
        accepted = self.task_store._cached_root_value(
            "scheduler.state", self._state_path, _AcceptedSchedulerState,
        )
        try:
            _atomic_write_json(self._state_path, state)
        except BaseException:
            accepted.value = None
            raise
        accepted.value = state
        with self._condition:
            self._local_revision = max(self._local_revision, state.revision)
            self._condition.notify_all()
        return state

    def _startup_target_ref(self) -> str:
        return canonical_sha256(
            {
                "kind": "b04.durable_main_scheduler",
                "data_root": str(self.data_root),
            }
        )

    def _startup_recovery_source_head_sha256(self) -> str:
        with _CrossProcessFileLock(self._lock_path):
            return canonical_sha256(self._load_locked())

    @staticmethod
    def _replace_tasks(
        state: SchedulerState,
        tasks: dict[str, SchedulerTaskRecord],
        **updates,
    ) -> SchedulerState:
        return state.model_copy(
            update={
                "tasks": tuple(tasks[key] for key in sorted(tasks)),
                **updates,
            }
        )

    def reserve_admission_ordinal(self, scoped_key: str) -> int:
        with self._startup_gate.runtime_fence():
            return self._reserve_admission_ordinal_unfenced(scoped_key)

    def _reserve_admission_ordinal_unfenced(self, scoped_key: str) -> int:
        if len(scoped_key) != 64 or any(character not in "0123456789abcdef" for character in scoped_key):
            raise ValueError("scoped admission key must be lowercase SHA-256")
        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            existing = state.admission_scope_ordinals.get(scoped_key)
            if existing is not None:
                return existing
            ordinal = state.next_admission_ordinal
            mappings = dict(state.admission_scope_ordinals)
            mappings[scoped_key] = ordinal
            self._save_locked(
                state.model_copy(
                    update={
                        "revision": state.revision + 1,
                        "next_admission_ordinal": ordinal + 1,
                        "admission_scope_ordinals": mappings,
                    }
                )
            )
            return ordinal

    def abandon_admission_ordinal(self, scoped_key: str, ordinal: int) -> None:
        """Release only an unbound pre-admission scope; the high-water never rewinds."""

        with self._startup_gate.runtime_fence():
            self._abandon_admission_ordinal_unfenced(scoped_key, ordinal)

    def _abandon_admission_ordinal_for_startup(
        self,
        scoped_key: str,
        ordinal: int,
        *,
        task_execution_id: str,
        source_head_sha256: str,
    ) -> None:
        with self._startup_gate.recovery_mutation_fence(
            operation="scheduler.admission.abandon",
            target_ref=task_execution_id,
            source_head_sha256=source_head_sha256,
        ):
            self._abandon_admission_ordinal_unfenced(scoped_key, ordinal)

    def _abandon_admission_ordinal_unfenced(
        self,
        scoped_key: str,
        ordinal: int,
    ) -> None:

        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            if state.admission_scope_ordinals.get(scoped_key) != ordinal:
                return
            if any(item.admission_ordinal == ordinal for item in state.tasks):
                raise SchedulerConflictError("successful admission ordinal cannot be abandoned")
            mappings = dict(state.admission_scope_ordinals)
            mappings.pop(scoped_key, None)
            self._save_locked(
                state.model_copy(
                    update={
                        "revision": state.revision + 1,
                        "admission_scope_ordinals": mappings,
                    }
                )
            )

    def enqueue_admitted(
        self,
        execution_id: str,
        *,
        scoped_key: str,
        admission_ordinal: int,
    ) -> SchedulerTaskRecord:
        with self._startup_gate.runtime_fence():
            return self._enqueue_admitted_unfenced(
                execution_id,
                scoped_key=scoped_key,
                admission_ordinal=admission_ordinal,
            )

    def _enqueue_admitted_for_startup(
        self,
        execution_id: str,
        *,
        scoped_key: str,
        admission_ordinal: int,
        source_head_sha256: str,
    ) -> SchedulerTaskRecord:
        with self._startup_gate.recovery_mutation_fence(
            operation="scheduler.admission.enqueue",
            target_ref=execution_id,
            source_head_sha256=source_head_sha256,
        ):
            return self._enqueue_admitted_unfenced(
                execution_id,
                scoped_key=scoped_key,
                admission_ordinal=admission_ordinal,
            )

    def _enqueue_admitted_unfenced(
        self,
        execution_id: str,
        *,
        scoped_key: str,
        admission_ordinal: int,
    ) -> SchedulerTaskRecord:
        view = self.lifecycle.read_lifecycle_view(execution_id)
        group = scheduler_group_key(
            view.task_execution.owner,
            view.task_execution.origin.origin_kind,
        )
        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            if state.admission_scope_ordinals.get(scoped_key) != admission_ordinal:
                raise SchedulerConflictError("admission ordinal is not bound to its scope")
            tasks = {item.execution_id: item for item in state.tasks}
            existing = tasks.get(execution_id)
            authority_closed = bool(
                self._final_store.load_record(execution_id) is not None
                or not self.task_store.has_live_task(execution_id)
            )
            if existing is not None:
                if (
                    existing.group_key != group
                    or existing.admission_ordinal != admission_ordinal
                ):
                    raise SchedulerConflictError("scheduler task admission facts conflict")
                if authority_closed and not existing.retired:
                    existing = existing.model_copy(
                        update={
                            "queue_ordinal": None,
                            "enqueued_dispatch_count": None,
                            "retired": True,
                        }
                    )
                    tasks[execution_id] = existing
                    self._save_locked(
                        self._replace_tasks(
                            state,
                            tasks,
                            revision=state.revision + 1,
                        )
                    )
                return existing
            lifecycle_state = view.task_execution.lifecycle_state
            if authority_closed or lifecycle_state is TaskLifecycleState.TERMINAL:
                record = SchedulerTaskRecord(
                    execution_id=execution_id,
                    group_key=group,
                    admission_ordinal=admission_ordinal,
                    queue_ordinal=None,
                    enqueued_dispatch_count=None,
                    retired=True,
                )
                tasks[execution_id] = record
                self._save_locked(
                    self._replace_tasks(
                        state,
                        tasks,
                        revision=state.revision + 1,
                    )
                )
                return record
            if lifecycle_state is not TaskLifecycleState.QUEUED:
                record = SchedulerTaskRecord(
                    execution_id=execution_id,
                    group_key=group,
                    admission_ordinal=admission_ordinal,
                    queue_ordinal=None,
                    enqueued_dispatch_count=None,
                    retired=False,
                )
                tasks[execution_id] = record
                self._save_locked(
                    self._replace_tasks(
                        state,
                        tasks,
                        revision=state.revision + 1,
                    )
                )
                return record
            queue_ordinal = state.next_queue_ordinal
            record = SchedulerTaskRecord(
                execution_id=execution_id,
                group_key=group,
                admission_ordinal=admission_ordinal,
                queue_ordinal=queue_ordinal,
                enqueued_dispatch_count=state.dispatch_count,
                retired=False,
            )
            tasks[execution_id] = record
            self._save_locked(
                self._replace_tasks(
                    state,
                    tasks,
                    revision=state.revision + 1,
                    next_queue_ordinal=queue_ordinal + 1,
                )
            )
            return record

    def _reconcile_locked(self, state: SchedulerState) -> SchedulerState:
        tasks = {item.execution_id: item for item in state.tasks}
        next_queue = state.next_queue_ordinal
        dispatch_count = state.dispatch_count
        round_robin_cursor = state.round_robin_cursor_group
        changed = False
        ordered = sorted(
            state.tasks,
            key=lambda item: (
                item.queue_ordinal is None,
                item.queue_ordinal or item.admission_ordinal,
                item.admission_ordinal,
            ),
        )
        for record in ordered:
            execution_id = record.execution_id
            if record.retired:
                continue
            if (
                self._final_store.load_record(execution_id) is not None
                or not self.task_store.has_live_task(execution_id)
            ):
                tasks[execution_id] = record.model_copy(
                    update={
                        "queue_ordinal": None,
                        "enqueued_dispatch_count": None,
                        "retired": True,
                    }
                )
                changed = True
                continue
            try:
                view = self.lifecycle.read_lifecycle_view(execution_id)
            except (LedgerConflictError, LedgerSealedError):
                tasks[execution_id] = record.model_copy(
                    update={
                        "queue_ordinal": None,
                        "enqueued_dispatch_count": None,
                        "retired": True,
                    }
                )
                changed = True
                continue
            lifecycle_state = view.task_execution.lifecycle_state
            if lifecycle_state is TaskLifecycleState.TERMINAL:
                tasks[execution_id] = record.model_copy(
                    update={
                        "queue_ordinal": None,
                        "enqueued_dispatch_count": None,
                        "retired": True,
                    }
                )
                changed = True
            elif record.queue_ordinal is not None and view.occupies_slot:
                updates = {
                    "queue_ordinal": None,
                    "enqueued_dispatch_count": None,
                }
                if view.generation > record.last_accounted_generation:
                    # A generation acquired while this durable queue position
                    # still existed is the crash receipt for one dispatch.
                    updates["last_accounted_generation"] = view.generation
                    dispatch_count += 1
                    round_robin_cursor = record.group_key
                tasks[execution_id] = record.model_copy(update=updates)
                changed = True
            elif lifecycle_state is TaskLifecycleState.QUEUED and not view.cancel_intent_recorded:
                if record.queue_ordinal is None:
                    tasks[execution_id] = record.model_copy(
                        update={
                            "queue_ordinal": next_queue,
                            "enqueued_dispatch_count": state.dispatch_count,
                        }
                    )
                    next_queue += 1
                    changed = True
            elif record.queue_ordinal is not None:
                tasks[execution_id] = record.model_copy(
                    update={
                        "queue_ordinal": None,
                        "enqueued_dispatch_count": None,
                    }
                )
                changed = True
        if not changed:
            return state
        return self._replace_tasks(
            state,
            tasks,
            revision=state.revision + 1,
            next_queue_ordinal=next_queue,
            dispatch_count=dispatch_count,
            round_robin_cursor_group=round_robin_cursor,
        )

    def recover(self) -> SchedulerSnapshot:
        with self._startup_gate.runtime_fence():
            return self._recover_unfenced()

    def _recover_for_startup(
        self,
        *,
        source_head_sha256: str,
        retire_execution_ids: tuple[str, ...] = (),
    ) -> SchedulerSnapshot:
        with self._startup_gate.recovery_mutation_fence(
            operation="scheduler.recover",
            target_ref=self._startup_target_ref(),
            source_head_sha256=source_head_sha256,
        ):
            return self._recover_unfenced(
                expected_source_head_sha256=source_head_sha256,
                retire_execution_ids=retire_execution_ids,
            )

    def _recover_unfenced(
        self,
        *,
        expected_source_head_sha256: str | None = None,
        retire_execution_ids: tuple[str, ...] = (),
    ) -> SchedulerSnapshot:
        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            if (
                expected_source_head_sha256 is not None
                and canonical_sha256(state) != expected_source_head_sha256
            ):
                raise SchedulerConflictError(
                    "startup scheduler source head changed"
                )
            recovered = self._reconcile_locked(state)
            if retire_execution_ids:
                retired_ids = set(retire_execution_ids)
                for execution_id in retired_ids:
                    view = self.lifecycle.read_lifecycle_view(execution_id)
                    if not view.cancel_intent_recorded and view.task_execution.lifecycle_state not in {
                        TaskLifecycleState.FINALIZING,
                        TaskLifecycleState.TERMINAL,
                    }:
                        raise SchedulerConflictError(
                            "startup retirement requires a durable business stop"
                        )
                tasks = {
                    item.execution_id: item.model_copy(
                        update={
                            "queue_ordinal": None,
                            "enqueued_dispatch_count": None,
                            "retired": True,
                        }
                    ) if item.execution_id in retired_ids else item
                    for item in recovered.tasks
                }
                if tuple(tasks.values()) != recovered.tasks:
                    recovered = self._replace_tasks(
                        recovered, tasks, revision=recovered.revision + 1
                    )
            if recovered != state:
                self._save_locked(recovered)
            return self._snapshot_locked(recovered)

    def notify_lifecycle_change(self, execution_id: str) -> SchedulerSnapshot:
        """Persist queue/slot reconciliation and wake local or remote dispatchers."""

        with self._startup_gate.runtime_fence():
            return self._notify_lifecycle_change_unfenced(execution_id)

    def _notify_lifecycle_change_unfenced(
        self,
        execution_id: str,
    ) -> SchedulerSnapshot:

        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            if not any(item.execution_id == execution_id for item in state.tasks):
                raise SchedulerConflictError(
                    "lifecycle notification belongs to an unadmitted task"
                )
            reconciled = self._reconcile_locked(state)
            if reconciled == state:
                reconciled = state.model_copy(
                    update={"revision": state.revision + 1}
                )
            self._save_locked(reconciled)
            return self._snapshot_locked(reconciled)

    def prune_retired_execution(self, execution_id: str) -> bool:
        """Remove one settled retired row without rewinding scheduler high-water."""

        with self._startup_gate.runtime_fence():
            with _CrossProcessFileLock(self._lock_path):
                state = self._load_locked()
                reconciled = self._reconcile_locked(state)
                if reconciled != state:
                    self._save_locked(reconciled)
                    state = reconciled
                record = next(
                    (
                        item
                        for item in state.tasks
                        if item.execution_id == execution_id
                    ),
                    None,
                )
                if record is None:
                    return False
                if not record.retired:
                    raise SchedulerConflictError(
                        "only a retired scheduler Task can be pruned"
                    )
                if self.task_store.has_live_task(execution_id):
                    raise SchedulerConflictError(
                        "a live Task cannot lose its scheduler record"
                    )
                remaining = tuple(
                    item
                    for item in state.tasks
                    if item.execution_id != execution_id
                )
                compacted = state.model_copy(
                    update={
                        "revision": state.revision + 1,
                        "tasks": remaining,
                    }
                )
                self._save_locked(compacted)
                return True

    def _slot_occupants_locked(self, state: SchedulerState) -> tuple[str, ...]:
        active: list[str] = []
        for record in state.tasks:
            if record.retired:
                continue
            if (
                self._final_store.load_record(record.execution_id) is not None
                or not self.task_store.has_live_task(record.execution_id)
            ):
                continue
            try:
                view = self.lifecycle.read_lifecycle_view(record.execution_id)
            except (LedgerConflictError, LedgerSealedError):
                continue
            if view.occupies_slot:
                active.append(record.execution_id)
        return tuple(sorted(active))

    def _closing_tasks_locked(self, state: SchedulerState) -> tuple[str, ...]:
        closing: list[str] = []
        for record in state.tasks:
            if record.retired or not self.task_store.has_live_task(record.execution_id):
                continue
            try:
                view = self.lifecycle.read_lifecycle_view(record.execution_id)
            except (LedgerConflictError, LedgerSealedError):
                continue
            if (
                view.task_execution.lifecycle_state
                is TaskLifecycleState.CANCELLING
            ):
                closing.append(record.execution_id)
        return tuple(sorted(closing))

    @staticmethod
    def _select_record(state: SchedulerState) -> SchedulerTaskRecord | None:
        queued = tuple(item for item in state.tasks if item.queue_ordinal is not None)
        if not queued:
            return None
        aged = tuple(
            item
            for item in queued
            if item.enqueued_dispatch_count is not None
            and state.dispatch_count - item.enqueued_dispatch_count
            >= AGING_DISPATCH_THRESHOLD
        )
        if aged:
            return min(aged, key=lambda item: (item.queue_ordinal, item.admission_ordinal))

        heads: dict[str, SchedulerTaskRecord] = {}
        for item in queued:
            previous = heads.get(item.group_key)
            if previous is None or item.queue_ordinal < previous.queue_ordinal:
                heads[item.group_key] = item
        groups = sorted(heads)
        cursor = state.round_robin_cursor_group
        selected_group = next((group for group in groups if cursor is None or group > cursor), groups[0])
        return heads[selected_group]

    def dispatch_next(
        self,
        lease_manager: MainSessionLeaseManager,
        *,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence | None:
        # The same-root startup fence spans selection, lease acquisition, and
        # scheduler publication.  A second process can neither slip a fresh
        # dispatch into startup nor use an abandoned in-progress handoff.
        with self._startup_gate.fresh_runtime_fence():
            return self._dispatch_next_startup_gate_held(
                lease_manager,
                lease_owner_ref=lease_owner_ref,
                observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
            )

    def _dispatch_next_startup_gate_held(
        self,
        lease_manager: MainSessionLeaseManager,
        *,
        lease_owner_ref: str,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LeaseFence | None:
        if _canonical_root(lease_manager.data_root) != self.data_root:
            raise SchedulerConflictError("scheduler and lease manager use different data roots")
        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            state = self._reconcile_locked(state)
            active_slots = self._active_slots_provider()
            if type(active_slots) is not int or active_slots < 1:
                raise SchedulerError("active_main_slots provider returned an invalid value")
            occupants = self._slot_occupants_locked(state)
            if len(occupants) >= active_slots:
                if state != self._load_locked():
                    self._save_locked(state)
                return None
            selected = self._select_record(state)
            if selected is None:
                if state != self._load_locked():
                    self._save_locked(state)
                return None
            # Fresh acquisitions are intentionally reachable only while the
            # durable scheduler capacity/group writer fence is held.
            try:
                fence = lease_manager._acquire_queued_under_scheduler_fence(
                    selected.execution_id,
                    lease_owner_ref=lease_owner_ref,
                    command_id=f"scheduler-dispatch-{selected.queue_ordinal}",
                    observed_wall_clock_unix_ms=observed_wall_clock_unix_ms,
                )
            except LeaseConflictError:
                current = self.lifecycle.read_lifecycle_view(selected.execution_id)
                if not (
                    current.cancel_intent_recorded
                    and current.task_execution.lifecycle_state
                    is TaskLifecycleState.CANCELLING
                ):
                    raise
                # Cancellation can win after selection. Publish the closing
                # state so the next driver cycle closes it instead of exiting.
                reconciled = self._reconcile_locked(state)
                if reconciled != self._load_locked():
                    self._save_locked(reconciled)
                return None
            tasks = {item.execution_id: item for item in state.tasks}
            tasks[selected.execution_id] = selected.model_copy(
                update={
                    "queue_ordinal": None,
                    "enqueued_dispatch_count": None,
                    "last_accounted_generation": fence.generation,
                }
            )
            self._save_locked(
                self._replace_tasks(
                    state,
                    tasks,
                    revision=state.revision + 1,
                    dispatch_count=state.dispatch_count + 1,
                    round_robin_cursor_group=selected.group_key,
                )
            )
            return fence

    def _snapshot_locked(self, state: SchedulerState) -> SchedulerSnapshot:
        active: list[str] = []
        closing: list[str] = []
        for record in state.tasks:
            if record.retired or not self.task_store.has_live_task(record.execution_id):
                continue
            try:
                view = self.lifecycle.read_lifecycle_view(record.execution_id)
            except (LedgerConflictError, LedgerSealedError):
                continue
            if (
                self._final_store.load_record(record.execution_id) is None
                and view.occupies_slot
            ):
                active.append(record.execution_id)
            if view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
                closing.append(record.execution_id)
        return SchedulerSnapshot(
            revision=state.revision,
            dispatch_count=state.dispatch_count,
            round_robin_cursor_group=state.round_robin_cursor_group,
            queued_execution_ids=tuple(
                item.execution_id
                for item in sorted(
                    (task for task in state.tasks if task.queue_ordinal is not None),
                    key=lambda task: task.queue_ordinal,
                )
            ),
            active_execution_ids=tuple(sorted(active)),
            closing_execution_ids=tuple(sorted(closing)),
        )

    def snapshot(self) -> SchedulerSnapshot:
        with _CrossProcessFileLock(self._lock_path):
            state = self._load_locked()
            return self._snapshot_locked(state)

    def wait_for_change(
        self,
        *,
        after_revision: int,
        timeout_seconds: float | None = None,
    ) -> int:
        """Wait locally, with bounded durable rechecks for other instances."""

        if timeout_seconds is not None and timeout_seconds < 0:
            raise ValueError("scheduler wait timeout cannot be negative")
        deadline = (
            None if timeout_seconds is None else time.monotonic() + timeout_seconds
        )
        while True:
            with _CrossProcessFileLock(self._lock_path):
                durable_revision = self._load_locked().revision
            if durable_revision > after_revision:
                return durable_revision
            if deadline is not None:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return durable_revision
                wait_seconds = min(
                    CROSS_INSTANCE_REVISION_RECHECK_SECONDS,
                    remaining,
                )
            else:
                wait_seconds = CROSS_INSTANCE_REVISION_RECHECK_SECONDS
            with self._condition:
                self._condition.wait(timeout=wait_seconds)


__all__ = [
    "AGING_DISPATCH_THRESHOLD",
    "CROSS_INSTANCE_REVISION_RECHECK_SECONDS",
    "DEFAULT_ACTIVE_MAIN_SLOTS",
    "DurableMainScheduler",
    "SCHEDULER_SCHEMA_VERSION",
    "SchedulerConflictError",
    "SchedulerError",
    "SchedulerSnapshot",
    "SchedulerState",
    "SchedulerTaskRecord",
    "scheduler_group_key",
]
