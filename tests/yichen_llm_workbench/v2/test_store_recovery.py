from __future__ import annotations

import os
import subprocess
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.store import (
    FinalLedgerStore,
    LedgerCorruptionError,
    LedgerEvent,
    LedgerQuarantinedError,
    RecoveryDisposition,
    StoreUnavailableError,
    TaskExecutionStore,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _startup_coordinator_for_store,
)


class _OneShotFault:
    def __init__(self, target_stage: str) -> None:
        self.target_stage = target_stage
        self.triggered = False

    def __call__(self, stage: str, _path: Path) -> None:
        if stage == self.target_stage and not self.triggered:
            self.triggered = True
            raise OSError("injected crash")


def _event(event_id: str, at: int) -> LedgerEvent:
    return LedgerEvent.create(
        event_id=event_id,
        event_type="test.fact",
        payload={"event": event_id},
        task_execution_id="task-1",
        occurred_at_unix_ms=at,
    )


def _event_for(execution_id: str, event_id: str, at: int) -> LedgerEvent:
    return LedgerEvent.create(
        event_id=event_id,
        event_type="test.fact",
        payload={"event": event_id},
        task_execution_id=execution_id,
        occurred_at_unix_ms=at,
    )


def _filesystem_snapshot(root: Path) -> dict[str, tuple[bool, int, int]]:
    snapshot: dict[str, tuple[bool, int, int]] = {}
    for path in sorted(root.rglob("*")):
        stat = path.stat()
        snapshot[path.relative_to(root).as_posix()] = (
            path.is_dir(),
            stat.st_mtime_ns,
            stat.st_size,
        )
    return snapshot


def test_live_inventory_enumerates_two_tasks_without_writing(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    for execution_id in ("task-z", "task-a"):
        store.commit(
            execution_id,
            (_event_for(execution_id, f"{execution_id}-created", 1),),
            expected_sequence=0,
            expected_generation=0,
            idempotency_key=f"{execution_id}-created",
            committed_at_unix_ms=1,
        )

    before = _filesystem_snapshot(tmp_path)
    assert store.list_live_execution_ids() == ("task-a", "task-z")
    assert _filesystem_snapshot(tmp_path) == before


def test_live_inventory_rejects_hash_mismatched_task_directory(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    store.task_path("task-1").replace(store.task_path("forged-task"))

    with pytest.raises(LedgerCorruptionError, match="directory hash"):
        store.list_live_execution_ids()


def test_live_inventory_fails_closed_on_corrupt_immutable_ledger(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    transaction = store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    transaction_path = (
        store.task_path("task-1")
        / "ledger"
        / f"{transaction.sequence:020d}-{transaction.transaction_sha256}.json"
    )
    transaction_path.write_text("{", encoding="utf-8")

    with pytest.raises(LedgerCorruptionError, match="identity transaction"):
        store.list_live_execution_ids()


def test_live_inventory_fails_closed_without_writing_on_unclaimed_corrupt_tail(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    fault = _OneShotFault("transaction.after_replace")
    crashing = TaskExecutionStore(tmp_path, fault_injector=fault)
    with pytest.raises(StoreUnavailableError):
        crashing.commit(
            "task-1",
            (_event("event-2", 2),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="operation-2",
            committed_at_unix_ms=2,
        )
    tail = next(
        path
        for path in (store.task_path("task-1") / "ledger").iterdir()
        if path.name.startswith(f"{2:020d}-")
    )
    tail.write_text("{", encoding="utf-8")

    before = _filesystem_snapshot(tmp_path)
    with pytest.raises(LedgerCorruptionError, match="ledger tail"):
        store.list_live_execution_ids()
    assert _filesystem_snapshot(tmp_path) == before


@pytest.mark.parametrize(
    "entry_name",
    (
        f".deleting-{'a' * 64}",
        ".task-inventory.123.tmp",
    ),
)
def test_live_inventory_rejects_cleanup_tombstones_and_temporary_entries(
    tmp_path: Path,
    entry_name: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    (store.task_root / entry_name).mkdir()

    with pytest.raises(LedgerCorruptionError):
        store.list_live_execution_ids()


def test_live_inventory_rejects_task_local_temporary_entry(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    (store.task_path("task-1") / ".projection.json.interrupted.tmp").write_bytes(
        b"partial"
    )

    with pytest.raises(LedgerCorruptionError, match="task contains"):
        store.list_live_execution_ids()


def _directory_symlink_or_skip(link: Path, target: Path) -> None:
    target.mkdir(parents=True)
    try:
        link.symlink_to(target, target_is_directory=True)
    except (NotImplementedError, OSError) as exc:
        pytest.skip(f"directory symlinks are unavailable: {exc}")


def test_live_inventory_rejects_redirected_task_root(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    data_root.mkdir()
    _directory_symlink_or_skip(
        data_root / "task_state_v2",
        tmp_path / "redirected-task-root",
    )
    store = TaskExecutionStore(data_root)

    with pytest.raises(LedgerCorruptionError, match="TaskExecution root"):
        store.list_live_execution_ids()


def test_live_inventory_rejects_redirected_control_root(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    task_root = data_root / "task_state_v2"
    task_root.mkdir(parents=True)
    _directory_symlink_or_skip(
        task_root / ".locks",
        tmp_path / "redirected-lock-root",
    )
    store = TaskExecutionStore(data_root)

    with pytest.raises(LedgerCorruptionError, match="control root"):
        store.list_live_execution_ids()


@pytest.mark.skipif(os.name != "nt", reason="Windows junction contract")
def test_live_inventory_rejects_task_root_junction(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    data_root.mkdir()
    target = tmp_path / "junction-target"
    target.mkdir()
    junction = data_root / "task_state_v2"
    completed = subprocess.run(
        ["cmd", "/c", "mklink", "/J", str(junction), str(target)],
        check=False,
        capture_output=True,
        text=True,
    )
    if completed.returncode != 0:
        pytest.skip("Windows junction creation is unavailable")
    before = tuple(sorted(path.relative_to(target) for path in target.rglob("*")))
    with pytest.raises(LedgerCorruptionError, match="root"):
        TaskExecutionStore(data_root)
    after = tuple(sorted(path.relative_to(target) for path in target.rglob("*")))
    assert after == before


@pytest.mark.skipif(os.name != "nt", reason="Windows junction contract")
def test_store_constructors_reject_configured_root_junction_without_target_writes(
    tmp_path: Path,
) -> None:
    target = tmp_path / "configured-root-target"
    target.mkdir()
    (target / "sentinel.txt").write_text("unchanged", encoding="utf-8")
    junction = tmp_path / "configured-root"
    completed = subprocess.run(
        ["cmd", "/c", "mklink", "/J", str(junction), str(target)],
        check=False,
        capture_output=True,
        text=True,
    )
    if completed.returncode != 0:
        pytest.skip("Windows junction creation is unavailable")
    before = _filesystem_snapshot(target)

    for constructor in (TaskExecutionStore, FinalLedgerStore):
        with pytest.raises(LedgerCorruptionError, match="redirected"):
            constructor(junction)
        assert _filesystem_snapshot(target) == before


@pytest.mark.parametrize("constructor", (TaskExecutionStore, FinalLedgerStore))
def test_store_constructor_reparse_rejection_precedes_subroot_creation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    constructor: type[TaskExecutionStore] | type[FinalLedgerStore],
) -> None:
    configured_root = tmp_path / constructor.__name__
    configured_root.mkdir()
    before = _filesystem_snapshot(configured_root)
    original = TaskExecutionStore._has_windows_reparse_point

    def has_reparse_point(path: Path) -> bool:
        return path == configured_root or original(path)

    monkeypatch.setattr(
        TaskExecutionStore,
        "_has_windows_reparse_point",
        staticmethod(has_reparse_point),
    )
    with pytest.raises(LedgerCorruptionError, match="redirected"):
        constructor(configured_root)
    assert _filesystem_snapshot(configured_root) == before


@pytest.mark.skipif(os.name != "nt", reason="Windows no-share-delete contract")
def test_commit_pins_task_directory_against_junction_swap(
    tmp_path: Path,
) -> None:
    base = TaskExecutionStore(tmp_path)
    base.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    task_path = base.task_path("task-1")
    moved = tmp_path / "moved-task"
    redirect_target = tmp_path / "redirect-target"
    redirect_target.mkdir()
    (redirect_target / "sentinel.txt").write_text("unchanged", encoding="utf-8")
    target_before = _filesystem_snapshot(redirect_target)
    swap_attempted = False

    def attempt_swap(stage: str, _path: Path) -> None:
        nonlocal swap_attempted
        if stage != "transaction.before_replace" or swap_attempted:
            return
        swap_attempted = True
        with pytest.raises(OSError):
            os.replace(task_path, moved)

    racing = TaskExecutionStore(tmp_path, fault_injector=attempt_swap)
    racing.commit(
        "task-1",
        (_event("event-2", 2),),
        expected_sequence=1,
        expected_generation=0,
        idempotency_key="operation-2",
        committed_at_unix_ms=2,
    )

    assert swap_attempted
    assert task_path.is_dir()
    assert not moved.exists()
    assert _filesystem_snapshot(redirect_target) == target_before


@pytest.mark.skipif(os.name != "nt", reason="Windows junction contract")
def test_startup_writer_lock_rejects_junction_without_target_writes(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    target = tmp_path / "startup-lock-target"
    target.mkdir()
    (target / "sentinel.txt").write_text("unchanged", encoding="utf-8")
    lock_path = store.task_lock_root / "startup-authority.lock"
    completed = subprocess.run(
        ["cmd", "/c", "mklink", "/J", str(lock_path), str(target)],
        check=False,
        capture_output=True,
        text=True,
    )
    if completed.returncode != 0:
        pytest.skip("Windows junction creation is unavailable")
    before = _filesystem_snapshot(target)

    coordinator = _startup_coordinator_for_store(store)
    with pytest.raises(LedgerCorruptionError, match="writer lock is redirected"):
        with coordinator.startup_authority():
            pytest.fail("redirected startup lock unexpectedly granted authority")

    assert not (store.task_lock_root / "startup-authority-state.json").exists()
    assert _filesystem_snapshot(target) == before


@pytest.mark.parametrize(
    "root_attribute",
    ("task_root", "task_lock_root", "artifact_lock_root", "seal_root"),
)
def test_live_inventory_rejects_arbitrary_root_reparse_metadata(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    root_attribute: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    original = TaskExecutionStore._has_windows_reparse_point
    redirected_root = getattr(store, root_attribute)

    def has_reparse_point(path: Path) -> bool:
        return path == redirected_root or original(path)

    monkeypatch.setattr(
        TaskExecutionStore,
        "_has_windows_reparse_point",
        staticmethod(has_reparse_point),
    )

    with pytest.raises(LedgerCorruptionError, match="root"):
        store.list_live_execution_ids()


@pytest.mark.parametrize("root_attribute", ("task_root", "task_lock_root"))
def test_live_inventory_rejects_simulated_root_symlink(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    root_attribute: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    redirected_root = getattr(store, root_attribute)
    original = Path.is_symlink

    def is_symlink(path: Path) -> bool:
        return path == redirected_root or original(path)

    monkeypatch.setattr(Path, "is_symlink", is_symlink)

    with pytest.raises(LedgerCorruptionError, match="root"):
        store.list_live_execution_ids()


def test_orphan_transaction_is_adopted_when_head_was_not_advanced(
    tmp_path: Path,
) -> None:
    fault = _OneShotFault("transaction.after_replace")
    crashing = TaskExecutionStore(tmp_path, fault_injector=fault)
    with pytest.raises(StoreUnavailableError):
        crashing.commit(
            "task-1",
            (_event("event-1", 1),),
            expected_sequence=0,
            expected_generation=0,
            idempotency_key="operation-1",
            committed_at_unix_ms=1,
        )

    recovered = TaskExecutionStore(tmp_path)
    before = _filesystem_snapshot(tmp_path)
    assert recovered.list_live_execution_ids() == ("task-1",)
    assert _filesystem_snapshot(tmp_path) == before
    report = recovered.recover_task("task-1")
    assert report.disposition is RecoveryDisposition.ORPHAN_ADOPTED
    assert report.adopted_orphan_sequences == (1,)
    assert recovered.load_head("task-1").sequence == 1

    replay = recovered.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=99,
    )
    assert replay.sequence == 1


def test_torn_uncommitted_tail_is_quarantined_without_losing_head(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    ledger_root = store.task_path("task-1") / "ledger"
    torn = ledger_root / f"{2:020d}-{'0' * 64}.json"
    torn.write_bytes(b'{"schema_version":"2.0"')

    report = store.recover_task("task-1")
    assert report.disposition is RecoveryDisposition.TAIL_REPAIRED
    assert report.recovered_head.sequence == 1
    assert report.quarantined_tail_files
    assert not torn.exists()


def test_corrupt_head_projection_rebuilds_from_immutable_chain(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    (store.task_path("task-1") / "head.json").write_text("{", encoding="utf-8")
    report = store.recover_task("task-1")
    assert report.disposition is RecoveryDisposition.HEAD_REBUILT
    assert report.recovered_head.sequence == 1


def test_middle_fact_gap_quarantines_entire_task_fail_closed(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    first = store.commit(
        "task-1",
        (_event("event-1", 1),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    store.commit(
        "task-1",
        (_event("event-2", 2),),
        expected_sequence=1,
        expected_generation=0,
        idempotency_key="operation-2",
        committed_at_unix_ms=2,
    )
    first_path = (
        store.task_path("task-1")
        / "ledger"
        / f"{first.sequence:020d}-{first.transaction_sha256}.json"
    )
    first_path.unlink()

    with pytest.raises(LedgerQuarantinedError):
        store.recover_task("task-1")
    assert not store.task_path("task-1").exists()
    assert list((tmp_path / "quarantine").glob("task-*"))


def test_startup_quarantines_directory_when_head_and_first_fact_are_unreadable(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    task_dir = store.task_path("task-unreadable")
    ledger_dir = task_dir / "ledger"
    ledger_dir.mkdir(parents=True)
    (task_dir / "head.json").write_text("{", encoding="utf-8")
    (ledger_dir / f"{1:020d}-{'0' * 64}.json").write_text("{", encoding="utf-8")

    with pytest.raises(LedgerQuarantinedError):
        store.recover_all()
    assert not task_dir.exists()
    reasons = tuple((tmp_path / "quarantine").glob("*.reason.json"))
    assert len(reasons) == 1
    assert "first immutable transaction are unreadable" in reasons[0].read_text(
        encoding="utf-8"
    )
