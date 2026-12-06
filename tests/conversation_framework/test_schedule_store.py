"""Persistence and CAS tests; control receipts here are inert metadata."""

from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
from threading import Barrier

import pytest

from core.conversation_framework import schedule_store as stores
from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.schedule_contracts import (
    ControlReceipt, MutationResult, OwnerKey, ScheduleState, operation_key,
)
from core.conversation_framework.storage import canonical

EMPTY = b'{"version":1,"generation":0,"schedules":{},"operations":{},"occurrences":{}}'


def _changed(state, operation_id="one"):
    owner = OwnerKey(subject_id="subject", workspace_id="workspace")
    state.operations[operation_key(owner, operation_id)] = ControlReceipt(
        owner=owner, operation_id=operation_id, fingerprint="a" * 64,
        result=MutationResult(
            schedule_id="b" * 32, revision=1, changed=True, removed=False,
            next_due_unix_ms=None,
        ),
    )
    return state


@pytest.fixture
def store(tmp_path):
    value = stores.ScheduleStateStore(tmp_path)
    try:
        yield value
    finally:
        value.close()


def test_missing_roundtrip_and_close(store, tmp_path):
    empty = store.snapshot()
    assert empty == ScheduleState.model_validate(stores._load_json(EMPTY))
    path = tmp_path / "schedules.json"
    assert not path.exists()
    result = store.commit(0, _changed(empty))
    assert result.generation == 1
    assert path.read_bytes() == canonical(result.model_dump(mode="json"))
    result.operations.clear()
    expected = store.snapshot()
    assert len(expected.operations) == 1
    store.close()
    store.close()
    for operation in (store.ensure_open, store.snapshot, lambda: store.commit(1, expected)):
        with pytest.raises(FrameworkError, match="storage_unavailable"):
            operation()
    reopened = stores.ScheduleStateStore(tmp_path)
    try:
        assert reopened.snapshot() == expected
    finally:
        reopened.close()


def test_cas_and_noop(store, tmp_path, monkeypatch):
    initial = store.snapshot()
    assert store.commit(0, initial) == initial
    assert not (tmp_path / "schedules.json").exists()
    current = store.commit(0, _changed(store.snapshot()))
    before = (tmp_path / "schedules.json").read_bytes()

    def unexpected_write(*args, **kwargs):
        pytest.fail("no-op or conflict attempted a write")

    monkeypatch.setattr(stores, "_atomic_write_bytes", unexpected_write)
    assert store.commit(1, store.snapshot()) == current
    for expected, candidate in ((0, initial), (1, initial), (0, current)):
        with pytest.raises(FrameworkError, match="schedule_generation_conflict"):
            store.commit(expected, candidate)
    assert (tmp_path / "schedules.json").read_bytes() == before


def test_snapshots_are_independently_nested(store):
    store.commit(0, _changed(store.snapshot()))
    first, second = store.snapshot(), store.snapshot()
    receipt = next(iter(first.operations.values()))
    receipt.owner.subject_id = "other"
    receipt.result.revision = 7
    assert second == store.snapshot()
    first.operations.clear()
    assert second == store.snapshot()


def test_revalidation_and_invalid_tokens_do_not_poison(store):
    candidate = _changed(store.snapshot())
    forged = [
        candidate.model_copy(update={"version": True}),
        candidate.model_copy(update={"generation": False}),
        ScheduleState.model_construct(
            version=1, generation=0, schedules={"bad": None}, operations={}, occurrences={}
        ),
    ]
    nested = candidate.model_copy(deep=True)
    key, receipt = next(iter(nested.operations.items()))
    nested.operations[key] = receipt.model_copy(update={
        "result": receipt.result.model_copy(update={"revision": True}),
    })
    for bad in [*forged, nested]:
        with pytest.raises(FrameworkError, match="schedule_state_invalid"):
            store.commit(0, bad)
    for token in (True, False, -1, 0.0, "0"):
        with pytest.raises(FrameworkError, match="schedule_state_invalid"):
            store.commit(token, candidate)
    assert store.snapshot().generation == 0
    assert store.commit(0, candidate).generation == 1


def test_capacity_is_prepublication(store, tmp_path, monkeypatch):
    limit = stores.MAX_STATE_BYTES
    monkeypatch.setattr(stores, "MAX_STATE_BYTES", 1)
    with pytest.raises(FrameworkError, match="schedule_capacity"):
        store.commit(0, _changed(store.snapshot()))
    assert store.snapshot().generation == 0
    assert not (tmp_path / "schedules.json").exists()
    monkeypatch.setattr(stores, "MAX_STATE_BYTES", limit)
    assert store.commit(0, _changed(store.snapshot())).generation == 1


@pytest.mark.parametrize("content", [
    b"{", b"\xff", b"{}",
    EMPTY.replace(b'"version":1', b'"version":1,"version":1'),
    EMPTY.replace(b'"generation":0', b'"generation":true'),
    EMPTY + b" " * 1024,
])
def test_invalid_existing_file_is_untouched(tmp_path, monkeypatch, content):
    monkeypatch.setattr(stores, "MAX_STATE_BYTES", 1024)
    path = tmp_path / "schedules.json"
    path.write_bytes(content)
    with pytest.raises(FrameworkError, match="schedule_state_invalid"):
        stores.ScheduleStateStore(tmp_path)
    assert path.read_bytes() == content
    writer = stores._own_writer(tmp_path / ".schedules.lock")
    writer.close()


def test_existing_real_writer_refused(tmp_path):
    writer = stores._own_writer(tmp_path / ".schedules.lock")
    try:
        with pytest.raises(FrameworkError, match="storage_unavailable"):
            stores.ScheduleStateStore(tmp_path)
        writer.verify_live_epoch_hold()
    finally:
        writer.close()


def test_competing_threads_have_one_winner(store):
    barrier = Barrier(2)

    def attempt(operation_id):
        candidate = _changed(store.snapshot(), operation_id)
        barrier.wait(timeout=10)
        try:
            return store.commit(0, candidate).generation
        except FrameworkError as error:
            assert "schedule_generation_conflict" in str(error)
            return "conflict"

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(attempt, ("one", "two")))
    assert results.count(1) == results.count("conflict") == 1
    assert store.snapshot().generation == 1
    assert len(store.snapshot().operations) == 1


@pytest.mark.parametrize("published", (False, True))
def test_write_failure_fences_until_truthful_reopen(store, tmp_path, monkeypatch, published):
    baseline = store.commit(0, _changed(store.snapshot()))
    candidate = _changed(store.snapshot(), "two")
    real_write = stores._atomic_write_bytes
    attempts = []

    def fail(path, payload, *, stage):
        attempts.append(stage)
        if published:
            real_write(path, payload, stage=stage)
        raise OSError("injected write failure")

    monkeypatch.setattr(stores, "_atomic_write_bytes", fail)
    with pytest.raises(FrameworkError, match="storage_result_unknown"):
        store.commit(1, candidate)
    for operation in (store.snapshot, lambda: store.commit(1, candidate)):
        with pytest.raises(FrameworkError, match="storage_result_unknown"):
            operation()
    assert attempts == ["conversation.framework.schedules"]
    store.close()
    with pytest.raises(FrameworkError, match="storage_unavailable"):
        store.ensure_open()
    reopened = stores.ScheduleStateStore(tmp_path)
    try:
        expected = candidate.model_copy(update={"generation": 2}) if published else baseline
        assert reopened.snapshot() == expected
    finally:
        reopened.close()


def test_root_must_be_absolute_and_existing(tmp_path):
    for root in (Path("relative-root"), tmp_path / "absent"):
        with pytest.raises(FrameworkError, match="storage_unavailable"):
            stores.ScheduleStateStore(root)
    assert not (tmp_path / "absent").exists()


@pytest.mark.parametrize("kind", ("root", "state", "lock", "hardlink"))
def test_real_helpers_reject_links(tmp_path, kind):
    root = tmp_path / "root"
    root.mkdir()
    target = tmp_path / "target"
    target.write_bytes(EMPTY)
    link = tmp_path / "linked-root" if kind == "root" else root / (
        ".schedules.lock" if kind == "lock" else "schedules.json"
    )
    try:
        if kind == "hardlink":
            os.link(target, link)
        else:
            link.symlink_to(
                root if kind == "root" else target, target_is_directory=kind == "root"
            )
    except (NotImplementedError, OSError):
        pytest.skip("filesystem link creation unavailable")
    with pytest.raises(FrameworkError, match="storage_unavailable"):
        stores.ScheduleStateStore(link if kind == "root" else root)
    assert target.read_bytes() == EMPTY
