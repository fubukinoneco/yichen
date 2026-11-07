from __future__ import annotations

import inspect
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Event

import pytest

from core.yichen_llm_workbench.v2.contracts import OwnerRef, TaskOriginEnvelope, TaskOriginKind
from core.yichen_llm_workbench.v2.leases import LeaseConflictError, MainSessionLeaseManager
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.scheduler import (
    AGING_DISPATCH_THRESHOLD,
    DurableMainScheduler,
    SchedulerConflictError,
    SchedulerState,
    SchedulerTaskRecord,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _request,
)


def _origin(owner_id: str, *, kind: TaskOriginKind = TaskOriginKind.WORKBENCH_USER):
    owner = OwnerRef(owner_namespace="person/workbench", owner_id=owner_id)
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=kind,
        owner=owner,
        caller_ref=f"caller-{owner_id}",
        authenticated=True,
        authentication_context_ref=f"auth-{owner_id}",
        beichen_consultation_allowed=(kind is TaskOriginKind.BEICHEN),
    )


def _admit_many(root: Path, labels: tuple[tuple[str, str], ...]):
    controller, task_store, _allocator, _scheduler = _controller(
        root,
        catalog=NameCatalog.load_managed(),
    )
    execution_by_label: dict[str, str] = {}
    for label, owner_id in labels:
        response = controller.submit(
            _request(goal=f"Run {label}.", key=f"key-{label}"),
            origin=_origin(owner_id),
        )
        assert response.execution_id is not None
        execution_by_label[label] = response.execution_id
    _complete_store_startup_handoff(task_store)
    return task_store, execution_by_label


def test_group_fifo_and_round_robin_cursor_survive_restart(tmp_path: Path) -> None:
    task_store, ids = _admit_many(
        tmp_path,
        (("a1", "owner-a"), ("a2", "owner-a"), ("b1", "owner-b"), ("b2", "owner-b")),
    )
    leases = MainSessionLeaseManager(task_store, wall_clock=lambda: 1_777_000_000_000)
    first_scheduler = DurableMainScheduler(task_store, active_slots_provider=lambda: 10)
    first = first_scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=1_777_000_000_000,
    )
    assert first is not None

    restarted = DurableMainScheduler(task_store, active_slots_provider=lambda: 10)
    dispatched = [first.task_execution_id]
    for index in range(2, 5):
        fence = restarted.dispatch_next(
            leases,
            lease_owner_ref=f"worker-{index}",
            observed_wall_clock_unix_ms=1_777_000_000_000 + index,
        )
        assert fence is not None
        dispatched.append(fence.task_execution_id)

    inverse = {execution_id: label for label, execution_id in ids.items()}
    labels = [inverse[item] for item in dispatched]
    assert labels.index("a1") < labels.index("a2")
    assert labels.index("b1") < labels.index("b2")
    assert labels[0][0] != labels[1][0]
    assert restarted.snapshot().dispatch_count == 4


def test_dynamic_slot_limit_is_read_for_each_acquisition_and_never_cancels(
    tmp_path: Path,
) -> None:
    task_store, ids = _admit_many(
        tmp_path,
        (("one", "owner-a"), ("two", "owner-b"), ("three", "owner-c")),
    )
    setting = {"slots": 1, "reads": 0}

    def active_slots() -> int:
        setting["reads"] += 1
        return setting["slots"]

    scheduler = DurableMainScheduler(task_store, active_slots_provider=active_slots)
    leases = MainSessionLeaseManager(task_store, wall_clock=lambda: 1_777_000_000_000)
    first = scheduler.dispatch_next(leases, lease_owner_ref="worker-1")
    assert first is not None
    assert scheduler.dispatch_next(leases, lease_owner_ref="worker-2") is None
    setting["slots"] = 2
    second = scheduler.dispatch_next(leases, lease_owner_ref="worker-2")
    assert second is not None
    setting["slots"] = 1
    assert scheduler.dispatch_next(leases, lease_owner_ref="worker-3") is None
    snapshot = scheduler.snapshot()
    assert set(snapshot.active_execution_ids) == {
        first.task_execution_id,
        second.task_execution_id,
    }
    assert len(snapshot.queued_execution_ids) == 1
    assert setting["reads"] == 4
    assert set(ids.values()) == set(snapshot.active_execution_ids) | set(snapshot.queued_execution_ids)


def test_aging_uses_durable_dispatch_count_and_oldest_aged_record_wins() -> None:
    old = SchedulerTaskRecord(
        execution_id="task-old",
        group_key="f" * 64,
        admission_ordinal=1,
        queue_ordinal=1,
        enqueued_dispatch_count=0,
        retired=False,
    )
    newer = SchedulerTaskRecord(
        execution_id="task-new",
        group_key="0" * 64,
        admission_ordinal=2,
        queue_ordinal=2,
        enqueued_dispatch_count=AGING_DISPATCH_THRESHOLD,
        retired=False,
    )
    state = SchedulerState(
        revision=1,
        next_admission_ordinal=3,
        next_queue_ordinal=3,
        dispatch_count=AGING_DISPATCH_THRESHOLD,
        round_robin_cursor_group=None,
        admission_scope_ordinals={},
        tasks=(old, newer),
    )
    assert DurableMainScheduler._select_record(state) == old


def test_retired_scheduler_row_prune_preserves_all_high_water_facts(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    scope_key = "a" * 64
    retired = SchedulerTaskRecord(
        execution_id="task-retired",
        group_key="b" * 64,
        admission_ordinal=3,
        queue_ordinal=None,
        enqueued_dispatch_count=None,
        last_accounted_generation=2,
        retired=True,
    )
    state = SchedulerState(
        revision=7,
        next_admission_ordinal=9,
        next_queue_ordinal=12,
        dispatch_count=11,
        round_robin_cursor_group="c" * 64,
        admission_scope_ordinals={scope_key: 3},
        tasks=(retired,),
    )
    scheduler._save_locked(state)

    assert scheduler.prune_retired_execution(retired.execution_id)
    compacted = scheduler._load_locked()
    assert compacted.tasks == ()
    assert compacted.revision == state.revision + 1
    assert compacted.next_admission_ordinal == state.next_admission_ordinal
    assert compacted.next_queue_ordinal == state.next_queue_ordinal
    assert compacted.dispatch_count == state.dispatch_count
    assert compacted.round_robin_cursor_group == state.round_robin_cursor_group
    assert compacted.admission_scope_ordinals == state.admission_scope_ordinals
    assert not scheduler.prune_retired_execution(retired.execution_id)

    admitted = controller.submit(
        _request(goal="Keep this Task live.", key="scheduler-prune-live"),
        origin=_origin("scheduler-prune-owner"),
    )
    assert admitted.execution_id is not None
    with pytest.raises(SchedulerConflictError, match="only a retired"):
        scheduler.prune_retired_execution(admitted.execution_id)


def test_crash_after_lease_commit_recovery_does_not_dispatch_duplicate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_store, _ids = _admit_many(tmp_path, (("one", "owner-a"),))
    scheduler = DurableMainScheduler(task_store)
    leases = MainSessionLeaseManager(task_store, wall_clock=lambda: 1_777_000_000_000)
    original_save = scheduler._save_locked
    calls = 0

    def fail_first_save(state):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise RuntimeError("scheduler response-loss crash")
        return original_save(state)

    monkeypatch.setattr(scheduler, "_save_locked", fail_first_save)
    with pytest.raises(RuntimeError, match="response-loss"):
        scheduler.dispatch_next(leases, lease_owner_ref="worker-1")

    restarted = DurableMainScheduler(task_store)
    snapshot = restarted.recover()
    assert len(snapshot.active_execution_ids) == 1
    assert snapshot.queued_execution_ids == ()
    assert snapshot.dispatch_count == 1
    assert snapshot.round_robin_cursor_group is not None
    second_recovery = restarted.recover()
    assert second_recovery.dispatch_count == 1
    assert second_recovery.round_robin_cursor_group == snapshot.round_robin_cursor_group
    assert restarted.dispatch_next(leases, lease_owner_ref="worker-2") is None


def test_reconcile_retires_final_authority_before_dispatch(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_store, ids = _admit_many(tmp_path, (("one", "owner-a"),))
    scheduler = DurableMainScheduler(task_store)
    execution_id = ids["one"]
    monkeypatch.setattr(
        scheduler._final_store,
        "load_record",
        lambda candidate: object() if candidate == execution_id else None,
    )
    snapshot = scheduler.recover()
    assert snapshot.queued_execution_ids == ()
    leases = MainSessionLeaseManager(task_store, wall_clock=lambda: 1_777_000_000_000)
    assert scheduler.dispatch_next(leases, lease_owner_ref="worker-1") is None


def test_idle_wait_uses_condition_without_fixed_sleep_loop(tmp_path: Path) -> None:
    task_store = _controller(tmp_path)[1]
    scheduler = DurableMainScheduler(task_store)
    source = inspect.getsource(DurableMainScheduler.wait_for_change)
    assert "sleep(" not in source
    revision = scheduler.snapshot().revision
    started = time.monotonic()
    assert scheduler.wait_for_change(after_revision=revision, timeout_seconds=0.01) == revision
    assert time.monotonic() - started < 0.25


def test_indefinite_wait_observes_another_scheduler_instance(tmp_path: Path) -> None:
    task_store = _controller(tmp_path)[1]
    waiting = DurableMainScheduler(task_store)
    writer = DurableMainScheduler(task_store)
    revision = waiting.snapshot().revision
    started = Event()

    def wait() -> int:
        started.set()
        return waiting.wait_for_change(
            after_revision=revision,
            timeout_seconds=None,
        )

    with ThreadPoolExecutor(max_workers=1) as pool:
        future = pool.submit(wait)
        assert started.wait(timeout=1)
        writer.reserve_admission_ordinal("e" * 64)
        assert future.result(timeout=2.5) > revision


def test_cancel_racing_dispatch_reconciles_to_closing_without_dispatch(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_store, ids = _admit_many(tmp_path, (("race", "owner-a"),))
    execution_id = ids["race"]
    scheduler = DurableMainScheduler(task_store)
    leases = MainSessionLeaseManager(task_store)
    before = scheduler.snapshot()
    assert before.queued_execution_ids == (execution_id,)
    assert before.dispatch_count == 0

    acquire = leases._acquire_queued_under_scheduler_fence

    def cancel_between_selection_and_acquisition(candidate_execution_id, **kwargs):
        assert candidate_execution_id == execution_id
        current = scheduler.lifecycle.read_lifecycle_view(execution_id)
        scheduler.lifecycle.request_cancel(
            execution_id,
            command_id="cancel-after-scheduler-selection",
            reason="Deterministic scheduler race test.",
            requested_by="scheduler-race-test",
            occurred_at_unix_ms=current.task_execution.updated_at_unix_ms + 1,
        )
        return acquire(candidate_execution_id, **kwargs)

    monkeypatch.setattr(
        leases,
        "_acquire_queued_under_scheduler_fence",
        cancel_between_selection_and_acquisition,
    )

    assert scheduler.dispatch_next(leases, lease_owner_ref="worker-race") is None
    after = scheduler.snapshot()
    assert after.queued_execution_ids == ()
    assert after.closing_execution_ids == (execution_id,)
    assert after.dispatch_count == before.dispatch_count


def test_unrelated_lease_conflict_is_not_swallowed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_store, ids = _admit_many(tmp_path, (("conflict", "owner-a"),))
    execution_id = ids["conflict"]
    scheduler = DurableMainScheduler(task_store)
    leases = MainSessionLeaseManager(task_store)

    def raise_unrelated_conflict(*_args, **_kwargs):
        raise LeaseConflictError("unrelated lease conflict")

    monkeypatch.setattr(
        leases,
        "_acquire_queued_under_scheduler_fence",
        raise_unrelated_conflict,
    )
    with pytest.raises(LeaseConflictError, match="unrelated lease conflict"):
        scheduler.dispatch_next(leases, lease_owner_ref="worker-conflict")

    after = scheduler.snapshot()
    assert after.queued_execution_ids == (execution_id,)
    assert after.closing_execution_ids == ()
    assert after.dispatch_count == 0
