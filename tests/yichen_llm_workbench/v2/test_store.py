from __future__ import annotations

import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Event, Thread

import pytest

import core.yichen_llm_workbench.v2.store.store as store_module
from core.yichen_llm_workbench.v2.contracts import (
    TaskLifecycleState,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.timing_diagnostics import TaskTimingCaptureOwner

from core.yichen_llm_workbench.v2.store import (
    CheckpointTooLargeError,
    FinalLedgerStore,
    INBOX_CONSUMED_EVENT,
    INBOX_UPSERT_EVENT,
    IdempotencyConflictError,
    LedgerConflictError,
    LedgerCorruptionError,
    LedgerEvent,
    LedgerHead,
    LedgerSealedError,
    LedgerTransaction,
    ProjectionError,
    STORE_SCHEMA_VERSION,
    StoreError,
    StoreUnavailableError,
    TaskExecutionStore,
)
from core.yichen_llm_workbench.v2.tools.execution_context import (
    source_artifact_fence_sha256,
)
from tests.yichen_llm_workbench.v2.phase_gate import PhaseGate


class _LiveEpochOwner:
    pass


class _SyntheticLiveEpochPathAuthority:
    def __init__(
        self,
        *,
        verify_failures: int = 0,
        release_error: BaseException | None = None,
    ) -> None:
        self.held = True
        self.verify_calls = 0
        self.release_calls = 0
        self._verify_failures = verify_failures
        self._release_error = release_error

    def verify_live_epoch_hold(self) -> None:
        self.verify_calls += 1
        if not self.held:
            raise AssertionError("synthetic path authority was already released")
        if self._verify_failures:
            self._verify_failures -= 1
            raise OSError("synthetic live epoch path preflight failure")

    def _release_live_epoch_hold(self) -> None:
        self.release_calls += 1
        self.held = False
        if self._release_error is not None:
            raise self._release_error


class _SyntheticDetachedWriterLock:
    def __init__(
        self,
        *,
        verify_failures: int = 0,
        release_error: BaseException | None = None,
    ) -> None:
        self.held = True
        self.verify_calls = 0
        self.release_calls = 0
        self._verify_failures = verify_failures
        self._release_error = release_error

    @property
    def is_held(self) -> bool:
        return self.held

    def verify_live_epoch_hold(self) -> None:
        self.verify_calls += 1
        if not self.held:
            raise AssertionError("synthetic startup lock was already released")
        if self._verify_failures:
            self._verify_failures -= 1
            raise OSError("synthetic live epoch writer preflight failure")

    def close(self) -> None:
        self.release_calls += 1
        self.held = False
        if self._release_error is not None:
            raise self._release_error


class _BlockingTokenRegistry(dict):
    def __init__(
        self,
        source: dict,
        *,
        target_key: str,
        retirement_entered: Event,
        release_retirement: Event,
    ) -> None:
        super().__init__(source)
        self._target_key = target_key
        self._retirement_entered = retirement_entered
        self._release_retirement = release_retirement

    def pop(self, key, *args):
        if key == self._target_key:
            self._retirement_entered.set()
            if not self._release_retirement.wait(timeout=1.0):
                raise TimeoutError("synthetic token retirement was not released")
        return super().pop(key, *args)


def _install_synthetic_live_epoch(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    path_authority: _SyntheticLiveEpochPathAuthority,
    startup_lock: _SyntheticDetachedWriterLock,
):
    store = TaskExecutionStore(tmp_path)
    owner = _LiveEpochOwner()
    request = store_module._LiveRuntimeEpochRequest(store.data_root, owner)
    token = store_module._StartupHandoffToken(
        data_root=store.data_root,
        process_id=os.getpid(),
        process_instance_id=store_module._STARTUP_PROCESS_INSTANCE_ID,
        epoch=1,
        nonce="synthetic-live-epoch",
        ready_record_sha256="0" * 64,
        state_file_identity=store_module._FileIdentity(1, 1, 1),
        startup_lock_identity=store_module._FileIdentity(1, 2, 1),
        authority_directory_identities=(),
    )
    epoch = store_module._LiveRuntimeEpoch(
        request=request,
        token=token,
        path_authority=path_authority,
        startup_lock=startup_lock,
    )
    key = store_module._startup_gate_key(store.data_root)
    monkeypatch.setitem(store_module._LIVE_RUNTIME_EPOCH_REQUESTS, key, request)
    monkeypatch.setitem(store_module._LIVE_RUNTIME_EPOCHS, key, epoch)
    monkeypatch.setitem(store_module._STARTUP_READY_TOKENS, key, token)
    return store, owner, request, token, epoch, key


@pytest.mark.parametrize("failed_preflight", ("path", "writer"))
def test_live_epoch_close_preflight_failure_retains_authority_for_retry(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    failed_preflight: str,
) -> None:
    path_authority = _SyntheticLiveEpochPathAuthority(
        verify_failures=int(failed_preflight == "path")
    )
    startup_lock = _SyntheticDetachedWriterLock(
        verify_failures=int(failed_preflight == "writer")
    )
    store, owner, request, token, epoch, key = _install_synthetic_live_epoch(
        tmp_path,
        monkeypatch,
        path_authority=path_authority,
        startup_lock=startup_lock,
    )

    with pytest.raises(store_module._LiveRuntimeEpochCloseError) as captured:
        store._close_kernel_live_epoch(owner, request)

    assert (
        captured.value.outcome
        is store_module._LiveRuntimeEpochCloseOutcome.RETRYABLE_PRECHECK_FAILURE
    )
    assert path_authority.held
    assert startup_lock.held
    assert path_authority.release_calls == 0
    assert startup_lock.release_calls == 0
    assert store_module._LIVE_RUNTIME_EPOCHS[key] is epoch
    assert store_module._LIVE_RUNTIME_EPOCH_REQUESTS[key] is request
    assert store_module._current_handoff_token(store.data_root) is token
    assert store._kernel_live_epoch_is_owned(owner, request)

    assert (
        store._close_kernel_live_epoch(owner, request)
        is store_module._LiveRuntimeEpochCloseOutcome.CLOSED
    )
    assert not path_authority.held
    assert not startup_lock.held
    assert key not in store_module._LIVE_RUNTIME_EPOCHS
    assert key not in store_module._LIVE_RUNTIME_EPOCH_REQUESTS
    assert store_module._current_handoff_token(store.data_root) is None


def test_live_epoch_successful_retirement_has_no_fresh_fence_gap(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store, owner, request, _token, _epoch, key = _install_synthetic_live_epoch(
        tmp_path,
        monkeypatch,
        path_authority=_SyntheticLiveEpochPathAuthority(),
        startup_lock=_SyntheticDetachedWriterLock(),
    )
    retirement_entered = Event()
    release_retirement = Event()
    observer_started = Event()
    observer_done = Event()
    close_results: list[object] = []
    errors: list[BaseException] = []
    observed: list[tuple[object | None, object | None]] = []
    monkeypatch.setattr(
        store_module,
        "_STARTUP_READY_TOKENS",
        _BlockingTokenRegistry(
            store_module._STARTUP_READY_TOKENS,
            target_key=key,
            retirement_entered=retirement_entered,
            release_retirement=release_retirement,
        ),
    )

    def close_epoch() -> None:
        try:
            close_results.append(store._close_kernel_live_epoch(owner, request))
        except BaseException as exc:
            errors.append(exc)

    def observe_fresh_fence_inputs() -> None:
        observer_started.set()
        observed.append(
            (
                store_module._live_runtime_epoch(store.data_root),
                store_module._current_handoff_token(store.data_root),
            )
        )
        observer_done.set()

    closer = Thread(target=close_epoch)
    observer = Thread(target=observe_fresh_fence_inputs)
    try:
        closer.start()
        assert retirement_entered.wait(timeout=1.0)
        observer.start()
        assert observer_started.wait(timeout=1.0)
        assert not observer_done.is_set()
    finally:
        release_retirement.set()
        closer.join(timeout=1.0)
        observer.join(timeout=1.0)

    assert not closer.is_alive()
    assert not observer.is_alive()
    assert errors == []
    assert close_results == [store_module._LiveRuntimeEpochCloseOutcome.CLOSED]
    assert observed == [(None, None)]


@pytest.mark.parametrize("failed_release", ("path", "writer"))
def test_live_epoch_uncertain_release_poison_fences_the_root(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    failed_release: str,
) -> None:
    path_authority = _SyntheticLiveEpochPathAuthority(
        release_error=(
            OSError("synthetic path release uncertainty")
            if failed_release == "path"
            else None
        )
    )
    startup_lock = _SyntheticDetachedWriterLock(
        release_error=(
            OSError("synthetic writer release uncertainty")
            if failed_release == "writer"
            else None
        )
    )
    store, owner, request, _token, epoch, key = _install_synthetic_live_epoch(
        tmp_path,
        monkeypatch,
        path_authority=path_authority,
        startup_lock=startup_lock,
    )

    with pytest.raises(store_module._LiveRuntimeEpochCloseError) as captured:
        store._close_kernel_live_epoch(owner, request)

    assert (
        captured.value.outcome
        is store_module._LiveRuntimeEpochCloseOutcome.POISONED_RELEASE_UNCERTAIN
    )
    assert store_module._LIVE_RUNTIME_EPOCHS[key] is epoch
    assert key not in store_module._LIVE_RUNTIME_EPOCH_REQUESTS
    assert store_module._current_handoff_token(store.data_root) is None
    assert not epoch.is_available
    assert not store._kernel_live_epoch_is_owned(owner, request)
    assert not store._kernel_live_epoch_is_armed(owner, request)
    if failed_release == "path":
        assert startup_lock.held
        assert startup_lock.release_calls == 0
    else:
        assert startup_lock.release_calls == 1
    with pytest.raises(store_module.StartupAuthorityError, match="is closing"):
        with store._startup_gate.runtime_fence():
            pass
    with pytest.raises(
        store_module.StartupAuthorityError,
        match="already active",
    ):
        store._arm_kernel_live_epoch(_LiveEpochOwner())
    with pytest.raises(store_module._LiveRuntimeEpochCloseError) as poisoned:
        store._close_kernel_live_epoch(owner, request)
    assert (
        poisoned.value.outcome
        is store_module._LiveRuntimeEpochCloseOutcome.POISONED_RELEASE_UNCERTAIN
    )


def _event(
    *,
    event_id: str,
    event_type: str = "test.fact",
    payload: dict | None = None,
    at: int = 1,
) -> LedgerEvent:
    return LedgerEvent.create(
        event_id=event_id,
        event_type=event_type,
        payload=payload or {"value": event_id},
        task_execution_id="task-1",
        occurred_at_unix_ms=at,
    )


def test_transaction_chain_fences_and_idempotency(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    first_event = _event(event_id="event-1")
    first = store.commit(
        "task-1",
        (first_event,),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
        new_generation=1,
    )
    assert first.sequence == 1
    assert first.generation == 1

    # Response loss replay returns the original immutable transaction even if
    # the caller's expected fence is now stale.
    replay = store.commit(
        "task-1",
        (first_event,),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=999,
        new_generation=1,
    )
    assert replay == first

    with pytest.raises(IdempotencyConflictError):
        store.commit(
            "task-1",
            (_event(event_id="event-other"),),
            expected_sequence=1,
            expected_generation=1,
            idempotency_key="operation-1",
        )
    with pytest.raises(LedgerConflictError):
        store.commit(
            "task-1",
            (_event(event_id="event-2"),),
            expected_sequence=0,
            expected_generation=1,
            idempotency_key="operation-2",
        )
    with pytest.raises(LedgerConflictError):
        store.commit(
            "task-1",
            (_event(event_id="event-3"),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="operation-3",
        )

    second = store.commit(
        "task-1",
        (_event(event_id="event-4", at=2),),
        expected_sequence=1,
        expected_generation=1,
        idempotency_key="operation-4",
        committed_at_unix_ms=2,
    )
    assert second.previous_transaction_sha256 == first.transaction_sha256
    assert store.load_head("task-1").sequence == 2


def test_store_split_probe_uses_bytes_already_read_and_reports_cache_path(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="probe-event"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="probe-operation",
        committed_at_unix_ms=1,
    )
    artifact = store.put_artifact(
        "task-1", b"probe-artifact", media_type="application/octet-stream"
    )
    owner = TaskTimingCaptureOwner()
    owner.arm_task("task-1", 30_000)

    with owner.task_scope("task-1"):
        transactions = store.read_transactions("task-1")
        assert len(transactions) == 1
        assert store.read_artifact("task-1", artifact) == b"probe-artifact"
        with store.read_scope("task-1"):
            assert store.read_transactions("task-1") == transactions
            assert store.read_transactions("task-1") == transactions

    snapshot = owner.snapshot("task-1")
    assert snapshot is not None
    metrics = {
        (item["origin"], item["operation"]): item
        for item in snapshot["probe_metrics"]
    }
    assert metrics[("business", "store.read-transactions.full-recovery")][
        "total_units"
    ] >= 1
    assert metrics[("business", "store.ledger-transaction-bytes")][
        "total_units"
    ] > 0
    assert metrics[("business", "store.artifact-blob-bytes")][
        "total_units"
    ] == len(b"probe-artifact")
    assert (
        metrics[("business", "store.read-transactions.scope-hit")]["total_units"]
        == 1
    )


@pytest.mark.parametrize("history_size", (1, 8, 32))
def test_task_mutation_session_validates_prefix_once_then_only_new_transactions(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    history_size: int,
) -> None:
    store = TaskExecutionStore(tmp_path)
    with store._task_mutation_session("task-1"):
        for sequence in range(1, history_size + 1):
            store.commit(
                "task-1",
                (_event(event_id=f"history-event-{sequence}", at=sequence),),
                expected_sequence=sequence - 1,
                expected_generation=0,
                idempotency_key=f"history-operation-{sequence}",
                committed_at_unix_ms=sequence,
            )

    import core.yichen_llm_workbench.v2.store.projections as projections

    recover_calls = 0
    advanced_transactions = 0
    projection_writes = 0
    original_recover = store_module.ImmutableJsonLedger._recover_locked
    original_advance = projections._advance_task_projection_state

    def counted_recover(ledger, *args, **kwargs):
        nonlocal recover_calls
        recover_calls += 1
        return original_recover(ledger, *args, **kwargs)

    def counted_advance(*args, **kwargs):
        nonlocal advanced_transactions
        advanced_transactions += 1
        return original_advance(*args, **kwargs)

    def counted_write(task_store, *args, **kwargs):
        nonlocal projection_writes
        projection_writes += 1
        pytest.fail("a normal mutation published disposable projections")

    monkeypatch.setattr(
        store_module.ImmutableJsonLedger,
        "_recover_locked",
        counted_recover,
    )
    monkeypatch.setattr(
        projections,
        "_advance_task_projection_state",
        counted_advance,
    )
    monkeypatch.setattr(
        TaskExecutionStore,
        "_write_projections_locked",
        counted_write,
    )

    with store._task_mutation_session("task-1"):
        for offset in range(1, 4):
            sequence = history_size + offset
            store.commit(
                "task-1",
                (_event(event_id=f"new-event-{offset}", at=sequence),),
                expected_sequence=sequence - 1,
                expected_generation=0,
                idempotency_key=f"new-operation-{offset}",
                committed_at_unix_ms=sequence,
            )

    assert recover_calls == 1
    assert advanced_transactions == history_size + 3
    assert projection_writes == 0


def test_successful_task_publication_reuses_prevalidated_transaction(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    with store._task_mutation_session("task-1"):
        def unexpected_parse(*_args, **_kwargs):
            pytest.fail("a successfully published typed transaction was parsed again")

        monkeypatch.setattr(
            store_module.ImmutableJsonLedger,
            "_validate_transaction_payload",
            unexpected_parse,
        )
        transaction = store.commit(
            "task-1",
            (_event(event_id="prevalidated-publication"),),
            expected_sequence=0,
            expected_generation=0,
            idempotency_key="prevalidated-publication",
            committed_at_unix_ms=1,
        )

    monkeypatch.undo()
    cold_store = TaskExecutionStore(tmp_path)
    cold_store._invalidate_live_task_volatile_state("task-1")
    cold_transactions = cold_store.read_transactions("task-1")
    assert cold_transactions == (transaction,)


def test_live_terminal_prefix_rejects_append_after_one_prefix_validation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from tests.yichen_llm_workbench.v2.test_final_records import _prepared_task

    _allocator, _reservation, store, record = _prepared_task(tmp_path)
    import core.yichen_llm_workbench.v2.store.projections as projections

    advanced_transactions = 0
    original_advance = projections._advance_task_projection_state

    def counted_advance(*args, **kwargs):
        nonlocal advanced_transactions
        advanced_transactions += 1
        return original_advance(*args, **kwargs)

    monkeypatch.setattr(
        projections,
        "_advance_task_projection_state",
        counted_advance,
    )

    with pytest.raises(LedgerSealedError):
        store.commit(
            record.task_execution_id,
            (_event(event_id="post-terminal-append", at=100),),
            expected_sequence=record.last_ledger_sequence,
            expected_generation=1,
            idempotency_key="post-terminal-append",
            committed_at_unix_ms=100,
        )

    assert advanced_transactions == record.last_ledger_sequence


def test_projection_load_rejects_materialized_post_terminal_domain_transaction(
    tmp_path: Path,
) -> None:
    from tests.yichen_llm_workbench.v2.test_final_records import _prepared_task

    _allocator, _reservation, store, record = _prepared_task(tmp_path)
    task_projection, _inbox_projection = store.load_projections(
        record.task_execution_id
    )
    assert task_projection.task_execution is not None
    assert (
        task_projection.task_execution.lifecycle_state
        is TaskLifecycleState.TERMINAL
    )
    transactions = store.read_transactions(record.task_execution_id)
    current = transactions[-1]
    event = LedgerEvent.create(
        event_id="materialized-post-terminal-domain-event",
        event_type="test.post_terminal_domain_fact",
        payload={"invalid": True},
        task_execution_id=record.task_execution_id,
        occurred_at_unix_ms=current.committed_at_unix_ms + 1,
    )
    candidate = LedgerTransaction.create(
        ledger_id=record.task_execution_id,
        ledger_kind="task",
        sequence=current.sequence + 1,
        previous_transaction_sha256=current.transaction_sha256,
        generation=current.generation,
        idempotency_key="materialized-post-terminal-domain-event",
        idempotency_payload_sha256=canonical_sha256(
            [event.model_dump(mode="json")]
        ),
        events=(event,),
        committed_at_unix_ms=current.committed_at_unix_ms + 1,
    )
    ledger_root = store.task_path(record.task_execution_id) / "ledger"
    (ledger_root / f"{candidate.sequence:020d}-{candidate.transaction_sha256}.json").write_bytes(
        candidate.encoded()
    )
    head = LedgerHead(
        schema_version=STORE_SCHEMA_VERSION,
        ledger_id=record.task_execution_id,
        ledger_kind="task",
        sequence=candidate.sequence,
        transaction_sha256=candidate.transaction_sha256,
        generation=candidate.generation,
        updated_at_unix_ms=candidate.committed_at_unix_ms,
    )
    (store.task_path(record.task_execution_id) / "head.json").write_text(
        head.model_dump_json(),
        encoding="utf-8",
    )

    with pytest.raises(ProjectionError, match="terminal TaskExecution"):
        store.load_projections(record.task_execution_id)


def test_new_task_mutation_session_revalidates_earlier_transaction_tamper(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    for sequence in range(1, 3):
        store.commit(
            "task-1",
            (_event(event_id=f"tamper-event-{sequence}", at=sequence),),
            expected_sequence=sequence - 1,
            expected_generation=0,
            idempotency_key=f"tamper-operation-{sequence}",
            committed_at_unix_ms=sequence,
        )
    first_path = sorted((store.task_path("task-1") / "ledger").glob("*.json"))[0]
    tampered = json.loads(first_path.read_text(encoding="utf-8"))
    tampered["events"][0]["payload"] = {"value": "rewritten-prefix"}
    first_path.write_text(json.dumps(tampered), encoding="utf-8")

    with pytest.raises(LedgerCorruptionError):
        store.commit(
            "task-1",
            (_event(event_id="tamper-append", at=3),),
            expected_sequence=2,
            expected_generation=0,
            idempotency_key="tamper-append",
            committed_at_unix_ms=3,
        )


def test_task_mutation_session_rejects_redirected_ledger_path(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="direct-ledger-event"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="direct-ledger-operation",
        committed_at_unix_ms=1,
    )
    ledger_root = store.task_path("task-1") / "ledger"
    original = TaskExecutionStore._is_redirected_path

    monkeypatch.setattr(
        TaskExecutionStore,
        "_is_redirected_path",
        staticmethod(
            lambda path: Path(path) == ledger_root or original(Path(path))
        ),
    )

    with pytest.raises(LedgerCorruptionError):
        store.commit(
            "task-1",
            (_event(event_id="redirected-ledger-append", at=2),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="redirected-ledger-append",
            committed_at_unix_ms=2,
        )


@pytest.mark.parametrize("fault_stage", ("transaction.after_replace", "head.after_replace"))
def test_outcome_unknown_publication_invalidates_active_read_scope(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    fault_stage: str,
) -> None:
    class Fault:
        def __call__(self, stage: str, _path: Path) -> None:
            if stage == fault_stage:
                raise OSError(f"injected {fault_stage}")

    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="unknown-publication-prefix"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="unknown-publication-prefix",
        committed_at_unix_ms=1,
    )
    with store.read_scope("task-1"):
        old_transactions = store.read_transactions("task-1")
        store.fault_injector = Fault()
        with pytest.raises(StoreUnavailableError):
            store.commit(
                "task-1",
                (_event(event_id="unknown-publication-candidate", at=2),),
                expected_sequence=1,
                expected_generation=0,
                idempotency_key="unknown-publication-candidate",
                committed_at_unix_ms=2,
            )
        store.fault_injector = None

        recover_calls = 0
        original_recover = store_module.ImmutableJsonLedger._recover_locked

        def counted_recover(ledger, *args, **kwargs):
            nonlocal recover_calls
            recover_calls += 1
            return original_recover(ledger, *args, **kwargs)

        monkeypatch.setattr(
            store_module.ImmutableJsonLedger,
            "_recover_locked",
            counted_recover,
        )
        recovered_transactions = store.read_transactions("task-1")

        assert recover_calls == 1
        assert recovered_transactions is not old_transactions
        assert tuple(
            transaction.idempotency_key for transaction in recovered_transactions
        ) == (
            "unknown-publication-prefix",
            "unknown-publication-candidate",
        )


def test_nested_same_startup_gate_reuses_the_outer_directory_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = TaskExecutionStore(tmp_path)
    second = TaskExecutionStore(tmp_path)
    enters = 0
    original_enter = store_module._PinnedDirectoryAuthority.__enter__

    def counted_enter(authority):
        nonlocal enters
        enters += 1
        return original_enter(authority)

    monkeypatch.setattr(
        store_module._PinnedDirectoryAuthority,
        "__enter__",
        counted_enter,
    )

    with first._startup_gate.runtime_fence():
        outer_enters = enters
        with first._startup_gate.runtime_fence():
            assert enters == outer_enters
        with second._startup_gate.runtime_fence():
            assert enters == outer_enters + 1


def test_inbox_and_ui_projections_rebuild_from_ledger(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    upsert = _event(
        event_id="inbox-1",
        event_type=INBOX_UPSERT_EVENT,
        payload={
            "inbox_id": "child-result-1",
            "inbox_kind": "child_result",
            "payload": {"summary": "durable"},
        },
    )
    store.commit(
        "task-1",
        (upsert,),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="inbox-operation-1",
        committed_at_unix_ms=1,
    )
    task_projection, inbox_projection = store.load_projections("task-1")
    assert task_projection.last_sequence == 1
    assert [item.inbox_id for item in inbox_projection.pending_items] == [
        "child-result-1"
    ]

    root = store.task_path("task-1")
    task_projection_path = root / "projection.json"
    inbox_projection_path = root / "inbox_projection.json"
    assert not task_projection_path.exists()
    assert not inbox_projection_path.exists()
    rebuilt_task, rebuilt_inbox = store.rebuild_projections("task-1")
    assert rebuilt_task == task_projection
    assert rebuilt_inbox == inbox_projection
    same_watermark_task = json.loads(
        task_projection_path.read_text(encoding="utf-8")
    )
    same_watermark_task["timeline"] = []
    task_projection_path.write_text(
        json.dumps(same_watermark_task),
        encoding="utf-8",
    )
    same_watermark_inbox = json.loads(
        inbox_projection_path.read_text(encoding="utf-8")
    )
    same_watermark_inbox["pending_items"] = []
    inbox_projection_path.write_text(
        json.dumps(same_watermark_inbox),
        encoding="utf-8",
    )
    assert store.load_projections("task-1") == (task_projection, inbox_projection)
    assert (
        json.loads(inbox_projection_path.read_text(encoding="utf-8"))["pending_items"]
        == []
    )
    assert json.loads(
        task_projection_path.read_text(encoding="utf-8")
    ) == same_watermark_task
    assert json.loads(
        inbox_projection_path.read_text(encoding="utf-8")
    ) == same_watermark_inbox

    rebuilt_task, rebuilt_inbox = store.rebuild_projections("task-1")
    assert rebuilt_task == task_projection
    assert rebuilt_inbox == inbox_projection
    assert json.loads(
        task_projection_path.read_text(encoding="utf-8")
    ) == task_projection.model_dump(mode="json")
    assert json.loads(
        inbox_projection_path.read_text(encoding="utf-8")
    ) == inbox_projection.model_dump(mode="json")

    task_projection_path.write_text("{", encoding="utf-8")
    inbox_projection_path.unlink()
    rebuilt_task, rebuilt_inbox = store.rebuild_projections("task-1")
    assert rebuilt_task == task_projection
    assert rebuilt_inbox == inbox_projection

    consumed = _event(
        event_id="inbox-2",
        event_type=INBOX_CONSUMED_EVENT,
        payload={"inbox_id": "child-result-1"},
        at=2,
    )
    store.commit(
        "task-1",
        (consumed,),
        expected_sequence=1,
        expected_generation=0,
        idempotency_key="inbox-operation-2",
        committed_at_unix_ms=2,
    )
    assert store.load_projections("task-1")[1].pending_items == ()


def test_read_projections_does_not_repair_or_publish_accelerators(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="read-only-projection"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="read-only-projection",
        committed_at_unix_ms=1,
    )
    expected = store.load_projections("task-1")
    root = store.task_path("task-1")
    (root / "projection.json").unlink(missing_ok=True)
    (root / "inbox_projection.json").write_text("{", encoding="utf-8")

    def unexpected_publication(*_args, **_kwargs):
        pytest.fail("an observation published a derived file")

    monkeypatch.setattr(store_module, "_atomic_write_bytes", unexpected_publication)
    with store.read_scope("task-1"):
        first = store.read_projections("task-1")
        assert first == expected
        assert store.read_projections("task-1") is first
        assert store.load_projections("task-1") is first
    assert not (root / "projection.json").exists()
    assert (root / "inbox_projection.json").read_text(encoding="utf-8") == "{"


def test_unchanged_projection_load_does_not_replace_accelerators(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="unchanged-projection"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="unchanged-projection",
        committed_at_unix_ms=1,
    )
    expected = store.load_projections("task-1")
    store.rebuild_projections("task-1")
    publications = []
    original = store_module._atomic_write_bytes

    def observed_publication(path, payload, **kwargs):
        publications.append(path.name)
        return original(path, payload, **kwargs)

    monkeypatch.setattr(store_module, "_atomic_write_bytes", observed_publication)
    assert store.load_projections("task-1") == expected
    assert publications == []
    projection_path = store.task_path("task-1") / "projection.json"
    projection_path.write_text("{", encoding="utf-8")
    assert store.load_projections("task-1") == expected
    assert publications == []
    assert projection_path.read_text(encoding="utf-8") == "{"


def test_read_projection_snapshot_is_invalidated_by_local_commit(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="projection-prefix"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="projection-prefix",
        committed_at_unix_ms=1,
    )
    with store.read_scope("task-1"):
        first = store.read_projections("task-1")
        transaction = store.commit(
            "task-1",
            (_event(event_id="projection-next", at=2),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="projection-next",
            committed_at_unix_ms=2,
        )
        second = store.read_projections("task-1")
        assert second is not first
        assert first[0].last_sequence == 1
        assert second[0].last_sequence == transaction.sequence
        assert second[0].last_transaction_sha256 == transaction.transaction_sha256
        assert store.read_projections("task-1") is second


def test_scoped_read_commit_reuses_projection_fold_state_and_keeps_old_snapshot(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="scoped-prefix"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="scoped-prefix",
        committed_at_unix_ms=1,
    )

    import core.yichen_llm_workbench.v2.store.projections as projections

    projection_builds = 0
    original_build = projections._build_task_projection_fold_state

    def counted_build(*args, **kwargs):
        nonlocal projection_builds
        projection_builds += 1
        return original_build(*args, **kwargs)

    monkeypatch.setattr(
        projections,
        "_build_task_projection_fold_state",
        counted_build,
    )

    with store.read_scope("task-1"):
        before = store.read_projections("task-1")
        assert projection_builds == 1
        transaction = store.commit(
            "task-1",
            (_event(event_id="scoped-append", at=2),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="scoped-append",
            committed_at_unix_ms=2,
        )
        after = store.read_projections("task-1")

    assert projection_builds == 1
    assert before is not after
    assert before[0].last_sequence == 1
    assert after[0].last_sequence == transaction.sequence == 2
    assert store.load_head("task-1").sequence == transaction.sequence


@pytest.mark.parametrize("external_change", ("head", "tampered_prefix"))
def test_task_mutation_session_revalidates_external_change_despite_read_scope_cache(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    external_change: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="external-prefix"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="external-prefix",
        committed_at_unix_ms=1,
    )

    external = TaskExecutionStore(tmp_path)
    with store.read_scope("task-1"):
        cached = store.read_projections("task-1")
        assert cached[0].last_sequence == 1

        if external_change == "head":
            external.commit(
                "task-1",
                (_event(event_id="external-head", at=2),),
                expected_sequence=1,
                expected_generation=0,
                idempotency_key="external-head",
                committed_at_unix_ms=2,
            )
        else:
            first_path = sorted(
                (external.task_path("task-1") / "ledger").glob("*.json")
            )[0]
            tampered = json.loads(first_path.read_text(encoding="utf-8"))
            tampered["events"][0]["payload"] = {"value": "rewritten-prefix"}
            first_path.write_text(json.dumps(tampered), encoding="utf-8")

        recover_calls = 0
        original_recover = store_module.ImmutableJsonLedger._recover_locked

        def counted_recover(ledger, *args, **kwargs):
            nonlocal recover_calls
            recover_calls += 1
            return original_recover(ledger, *args, **kwargs)

        monkeypatch.setattr(
            store_module.ImmutableJsonLedger,
            "_recover_locked",
            counted_recover,
        )

        if external_change == "head":
            committed = store.commit(
                "task-1",
                (_event(event_id="after-external-head", at=3),),
                expected_sequence=2,
                expected_generation=0,
                idempotency_key="after-external-head",
                committed_at_unix_ms=3,
            )
            assert committed.sequence == 3
            assert store.read_projections("task-1")[0].last_sequence == 3
        else:
            with pytest.raises(LedgerCorruptionError):
                store.commit(
                    "task-1",
                    (_event(event_id="after-tampered-prefix", at=2),),
                    expected_sequence=1,
                    expected_generation=0,
                    idempotency_key="after-tampered-prefix",
                    committed_at_unix_ms=2,
                )

        assert recover_calls >= 1


def test_scoped_checkpoint_read_reuses_fold_state_across_head_change_and_corruption(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="checkpoint-prefix"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="checkpoint-prefix",
        committed_at_unix_ms=1,
    )
    checkpoint = store.save_checkpoint(
        "task-1",
        expected_sequence=1,
        expected_generation=0,
        expected_checkpoint_payload_sha256=None,
        checkpoint_kind="agent_recovery",
        payload={"next": "review"},
        created_at_unix_ms=2,
    )

    import core.yichen_llm_workbench.v2.store.projections as projections

    projection_builds = 0
    original_build = projections._build_task_projection_fold_state

    def counted_build(*args, **kwargs):
        nonlocal projection_builds
        projection_builds += 1
        return original_build(*args, **kwargs)

    monkeypatch.setattr(
        projections,
        "_build_task_projection_fold_state",
        counted_build,
    )

    with store.read_scope("task-1"):
        assert store.read_projections("task-1")[0].last_sequence == 1
        assert store.load_checkpoint("task-1") == checkpoint
        assert projection_builds == 1

        transaction = store.commit(
            "task-1",
            (_event(event_id="checkpoint-head", at=3),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="checkpoint-head",
            committed_at_unix_ms=3,
        )
        assert transaction.sequence == 2
        assert store.load_checkpoint("task-1") == checkpoint
        assert projection_builds == 1

        checkpoint_path = store.task_path("task-1") / "checkpoint.json"
        checkpoint_path.write_text("not-json", encoding="utf-8")
        assert store.load_checkpoint("task-1") is None
        assert projection_builds == 1

    assert list(
        store.task_path("task-1").glob("checkpoint.json.corrupt.*")
    )


def test_bounded_checkpoint_and_content_addressed_artifact(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path, max_checkpoint_bytes=700)
    store.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    artifact = store.put_artifact(
        "task-1",
        b"canonical artifact",
        media_type="text/plain",
    )
    checkpoint = store.save_checkpoint(
        "task-1",
        expected_sequence=1,
        expected_generation=0,
        expected_checkpoint_payload_sha256=None,
        checkpoint_kind="agent_recovery",
        payload={"next": "review"},
        artifact_refs=(artifact,),
        created_at_unix_ms=2,
    )
    assert store.load_checkpoint("task-1") == checkpoint
    assert store.read_artifact("task-1", artifact) == b"canonical artifact"
    with pytest.raises(LedgerConflictError):
        store.put_artifact(
            "task-1",
            b"canonical artifact",
            media_type="application/octet-stream",
        )

    descriptor_path = (
        store.task_path("task-1") / "artifacts" / f"{artifact.sha256}.json"
    )
    descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
    descriptor["media_type"] = "application/octet-stream"
    descriptor_path.write_text(json.dumps(descriptor), encoding="utf-8")
    with pytest.raises(LedgerCorruptionError):
        store.read_artifact("task-1", artifact)

    with pytest.raises(CheckpointTooLargeError):
        store.save_checkpoint(
            "task-1",
            expected_sequence=1,
            expected_generation=0,
            expected_checkpoint_payload_sha256=checkpoint.payload_sha256,
            checkpoint_kind="agent_recovery",
            payload={"large": "x" * 2_000},
            created_at_unix_ms=3,
        )

    checkpoint_path = store.task_path("task-1") / "checkpoint.json"
    tampered = json.loads(checkpoint_path.read_text(encoding="utf-8"))
    tampered["generation"] = checkpoint.generation + 1
    checkpoint_path.write_text(json.dumps(tampered), encoding="utf-8")
    assert store.load_checkpoint("task-1") is None

    store.save_checkpoint(
        "task-1",
        expected_sequence=1,
        expected_generation=0,
        expected_checkpoint_payload_sha256=None,
        checkpoint_kind="agent_recovery",
        payload={"next": "review"},
        created_at_unix_ms=3,
    )
    checkpoint_path.write_text("not-json", encoding="utf-8")
    assert store.load_checkpoint("task-1") is None
    assert list(store.task_path("task-1").glob("checkpoint.json.corrupt.*"))


def test_tool_source_materialization_is_task_owned_fenced_and_ephemeral(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="tool-source-init"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="tool-source-init",
        new_generation=1,
        committed_at_unix_ms=1,
    )
    content = b"fixture-image"
    source = store.put_artifact(
        "task-1",
        content,
        media_type="image/png",
    )
    sources = (source,)
    fence = source_artifact_fence_sha256(
        execution_id="task-1",
        generation=1,
        step_id="step-ocr",
        attempt_ref="attempt-ocr",
        source_artifacts=sources,
    )

    with store.materialize_tool_source(
        "task-1",
        generation=1,
        step_id="step-ocr",
        attempt_ref="attempt-ocr",
        source=source,
        source_artifacts=sources,
        source_fence_sha256=fence,
    ) as materialized:
        materialized_path = Path(materialized)
        assert materialized_path.read_bytes() == content
        assert store.task_path("task-1") in materialized_path.parents
        assert ".tool_materializations" in materialized_path.parts

    assert not (store.task_path("task-1") / ".tool_materializations").exists()
    assert store.read_artifact("task-1", source) == content
    with pytest.raises(StoreError):
        with store.materialize_tool_source(
            "task-1",
            generation=1,
            step_id="step-ocr",
            attempt_ref="attempt-ocr",
            source=source,
            source_artifacts=sources,
            source_fence_sha256="0" * 64,
        ):
            raise AssertionError("invalid source fence was materialized")
def test_checkpoint_predecessor_cas_allows_one_cross_writer_success(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = TaskExecutionStore(tmp_path)
    first.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    base = first.save_checkpoint(
        "task-1",
        expected_sequence=1,
        expected_generation=0,
        expected_checkpoint_payload_sha256=None,
        checkpoint_kind="semantic_context_v1",
        payload={"revision": 1},
        created_at_unix_ms=2,
    )

    gate = PhaseGate("checkpoint predecessor CAS")

    def pause_first_checkpoint(stage: str, path: Path) -> None:
        if stage == "checkpoint.before_replace":
            gate.enter((stage, path))
            gate.wait_for_release(timeout=5)

    stores = (
        TaskExecutionStore(tmp_path, fault_injector=pause_first_checkpoint),
        TaskExecutionStore(tmp_path),
    )
    gate.install_contender_lock_factory_observer(
        monkeypatch,
        store_module,
        "_startup_gate_thread_lock",
        matches=lambda data_root: Path(data_root).absolute() == first.data_root,
    )

    def replace(index: int):
        try:
            return stores[index].save_checkpoint(
                "task-1",
                expected_sequence=1,
                expected_generation=0,
                expected_checkpoint_payload_sha256=base.payload_sha256,
                checkpoint_kind="semantic_context_v1",
                payload={"revision": index + 2},
                created_at_unix_ms=index + 3,
            )
        except LedgerConflictError as exc:
            return exc

    with ThreadPoolExecutor(max_workers=2) as pool:
        first_write = pool.submit(gate.run_worker, "holder", replace, 0)
        gate.wait_until_entered(timeout=5)
        second_write = pool.submit(gate.run_worker, "contender", replace, 1)
        try:
            gate.assert_contender_waiting(second_write, timeout=5)
        finally:
            gate.release()
        results = (
            gate.join(first_write, timeout=5),
            gate.join(second_write, timeout=5),
        )

    assert sum(not isinstance(item, LedgerConflictError) for item in results) == 1
    assert sum(isinstance(item, LedgerConflictError) for item in results) == 1
    winner = next(item for item in results if not isinstance(item, LedgerConflictError))
    assert first.load_checkpoint("task-1") == winner
    replay = first.save_checkpoint(
        "task-1",
        expected_sequence=1,
        expected_generation=0,
        expected_checkpoint_payload_sha256=base.payload_sha256,
        checkpoint_kind="semantic_context_v1",
        payload=dict(winner.payload),
        created_at_unix_ms=999,
    )
    assert replay == winner


def test_checkpoint_remains_valid_as_an_exact_ledger_prefix(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    first = store.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    checkpoint = store.save_checkpoint(
        "task-1",
        expected_sequence=first.sequence,
        expected_generation=first.generation,
        expected_checkpoint_payload_sha256=None,
        checkpoint_kind="agent_recovery",
        payload={"revision": 1},
        created_at_unix_ms=2,
    )
    store.commit(
        "task-1",
        (_event(event_id="event-2", at=3),),
        expected_sequence=first.sequence,
        expected_generation=first.generation,
        idempotency_key="operation-2",
        committed_at_unix_ms=3,
    )

    assert store.load_checkpoint("task-1") == checkpoint
    assert not list(store.task_path("task-1").glob("checkpoint.json.corrupt.*"))


def test_artifact_descriptor_binding_is_serialized_across_store_instances(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    gate = PhaseGate("artifact descriptor binding")

    class PauseFirstDescriptor:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "artifact_descriptor.before_replace" and not self.triggered:
                self.triggered = True
                gate.enter((stage, _path))
                gate.wait_for_release(timeout=5)

    pause = PauseFirstDescriptor()
    first_store = TaskExecutionStore(tmp_path, fault_injector=pause)
    second_store = TaskExecutionStore(tmp_path)
    gate.install_contender_lock_factory_observer(
        monkeypatch,
        store_module,
        "_startup_gate_thread_lock",
        matches=lambda data_root: Path(data_root).absolute() == first_store.data_root,
    )
    first_store.commit(
        "task-race",
        (
            LedgerEvent.create(
                event_id="task-race-created",
                event_type="test.fact",
                payload={"created": True},
                task_execution_id="task-race",
                occurred_at_unix_ms=1,
            ),
        ),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="task-race-created",
        committed_at_unix_ms=1,
    )
    with ThreadPoolExecutor(max_workers=2) as executor:
        first = executor.submit(
            gate.run_worker,
            "holder",
            first_store.put_artifact,
            "task-race",
            b"same-content",
            media_type="application/json",
        )
        gate.wait_until_entered(timeout=5)
        second = executor.submit(
            gate.run_worker,
            "contender",
            second_store.put_artifact,
            "task-race",
            b"same-content",
            media_type="text/plain",
        )
        try:
            gate.assert_contender_waiting(second, timeout=5)
        finally:
            gate.release()
        outcomes: list[object] = []
        for future in (first, second):
            try:
                outcomes.append(gate.join(future, timeout=5))
            except LedgerConflictError as exc:
                outcomes.append(exc)

    successes = [item for item in outcomes if not isinstance(item, Exception)]
    conflicts = [item for item in outcomes if isinstance(item, LedgerConflictError)]
    assert len(successes) == 1
    assert len(conflicts) == 1
    durable = successes[0]
    descriptor_path = (
        first_store.task_path("task-race") / "artifacts" / f"{durable.sha256}.json"
    )
    assert json.loads(descriptor_path.read_text(encoding="utf-8")) == (
        durable.model_dump(mode="json")
    )


def test_task_store_exposes_only_read_only_ledger_access(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    store.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    assert not hasattr(store, "ledger_for")
    assert store.load_head("task-1").sequence == 1
    assert store.read_transactions("task-1")[0].sequence == 1


def test_live_inventory_waits_for_canonical_transaction_publication(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    reader = TaskExecutionStore(tmp_path)
    reader.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    gate = PhaseGate("live inventory during transaction publication")

    def pause_transaction(stage: str, path: Path) -> None:
        if stage == "transaction.before_replace":
            gate.enter(path)
            gate.wait_for_release(timeout=5)

    writer = TaskExecutionStore(tmp_path, fault_injector=pause_transaction)
    gate.install_contender_context_type_observer(
        monkeypatch,
        store_module._WriterFileLock,
        matches=lambda lock: lock._path == reader._task_lock_path("task-1"),
    )
    with ThreadPoolExecutor(max_workers=2) as pool:
        write = pool.submit(
            gate.run_worker,
            "holder",
            writer.commit,
            "task-1",
            (_event(event_id="event-2", at=2),),
            expected_sequence=1,
            expected_generation=0,
            idempotency_key="operation-2",
            committed_at_unix_ms=2,
        )
        try:
            transaction_path = gate.wait_until_entered(timeout=5)
            assert transaction_path.parent == reader.task_path("task-1") / "ledger"
            temporary_files = tuple(
                transaction_path.parent.glob(f".{transaction_path.name}.*.tmp")
            )
            assert len(temporary_files) == 1
            inventory = pool.submit(
                gate.run_worker,
                "contender",
                reader.list_live_execution_ids,
            )
            gate.assert_contender_waiting(inventory, timeout=5)
        finally:
            gate.release()
        committed = gate.join(write, timeout=5)
        assert gate.join(inventory, timeout=5) == ("task-1",)

    assert committed.sequence == 2
    projection, _inbox = reader.load_projections("task-1")
    assert projection.last_transaction_sha256 == committed.transaction_sha256
    assert not tuple(reader.task_path("task-1").glob("*.tmp"))


def test_normal_commit_does_not_publish_disposable_projections(
    tmp_path: Path,
) -> None:
    class Fault:
        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "projection.before_replace":
                raise OSError("injected disposable projection failure")

    store = TaskExecutionStore(tmp_path, fault_injector=Fault())
    committed = store.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    assert committed.sequence == 1
    assert not (store.task_path("task-1") / "projection.json").exists()
    assert not (store.task_path("task-1") / "inbox_projection.json").exists()
    recovered_projection, _ = TaskExecutionStore(tmp_path).load_projections("task-1")
    assert recovered_projection.last_transaction_sha256 == committed.transaction_sha256


@pytest.mark.parametrize(
    "target_kind",
    ("head", "transaction", "checkpoint", "artifact_descriptor", "artifact_blob"),
)
def test_canonical_reads_pin_exact_file_identity_across_validation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    target_kind: str,
) -> None:
    store = TaskExecutionStore(tmp_path)
    transaction = store.commit(
        "task-1",
        (_event(event_id="identity-event"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="identity-operation",
        committed_at_unix_ms=1,
    )
    store.save_checkpoint(
        "task-1",
        expected_sequence=1,
        expected_generation=0,
        expected_checkpoint_payload_sha256=None,
        checkpoint_kind="agent_recovery",
        payload={"identity": "pinned"},
        created_at_unix_ms=2,
    )
    artifact = store.put_artifact(
        "task-1",
        b"pinned artifact",
        media_type="text/plain",
    )
    task_root = store.task_path("task-1")
    targets = {
        "head": task_root / "head.json",
        "transaction": (
            task_root
            / "ledger"
            / f"{transaction.sequence:020d}-{transaction.transaction_sha256}.json"
        ),
        "checkpoint": task_root / "checkpoint.json",
        "artifact_descriptor": (
            task_root / "artifacts" / f"{artifact.sha256}.json"
        ),
        "artifact_blob": task_root / "artifacts" / f"{artifact.sha256}.blob",
    }
    target = targets[target_kind]
    replacement = tmp_path / f"replacement-{target_kind}"
    replacement.write_bytes(target.read_bytes())
    original = store_module._PinnedRegularFileAuthority.read_bytes
    attempted = False
    replacement_blocked = False

    def replace_while_pinned(authority):
        nonlocal attempted, replacement_blocked
        payload = original(authority)
        if authority.path == target and not attempted:
            attempted = True
            try:
                replacement.replace(target)
            except OSError:
                replacement_blocked = True
        return payload

    monkeypatch.setattr(
        store_module._PinnedRegularFileAuthority,
        "read_bytes",
        replace_while_pinned,
    )
    failed_closed = False
    try:
        if target_kind == "head":
            store.load_head("task-1")
        elif target_kind == "transaction":
            store.read_transactions("task-1")
        elif target_kind == "checkpoint":
            failed_closed = store.load_checkpoint("task-1") is None
        else:
            store.read_artifact("task-1", artifact)
    except (LedgerCorruptionError, LedgerConflictError):
        failed_closed = True

    assert attempted
    assert replacement_blocked or failed_closed


def test_transaction_recovery_pins_shared_ledger_root_across_file_reads(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    for sequence in range(1, 3):
        store.commit(
            "task-1",
            (_event(event_id=f"shared-ledger-{sequence}"),),
            expected_sequence=sequence - 1,
            expected_generation=0,
            idempotency_key=f"shared-ledger-{sequence}",
            committed_at_unix_ms=sequence,
        )
    ledger_root = store.task_path("task-1") / "ledger"
    parked = ledger_root.with_name("ledger-pinned-original")
    replacement = tmp_path / "replacement-ledger"
    replacement.mkdir()
    for source in ledger_root.iterdir():
        if source.is_file():
            (replacement / source.name).write_bytes(source.read_bytes())

    original = store_module._PinnedRegularFileAuthority.read_bytes
    attempted = False
    replacement_blocked = False

    def replace_ledger_while_file_is_pinned(authority):
        nonlocal attempted, replacement_blocked
        payload = original(authority)
        if authority.path.parent == ledger_root and not attempted:
            attempted = True
            try:
                ledger_root.replace(parked)
                replacement.replace(ledger_root)
            except OSError:
                replacement_blocked = True
        return payload

    monkeypatch.setattr(
        store_module._PinnedRegularFileAuthority,
        "read_bytes",
        replace_ledger_while_file_is_pinned,
    )
    failed_closed = False
    try:
        store.read_transactions("task-1")
    except (LedgerCorruptionError, LedgerConflictError):
        failed_closed = True

    assert attempted
    assert replacement_blocked or failed_closed


def test_startup_state_batch_borrows_one_pinned_directory_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    gate = store._startup_gate
    nested_enters = 0
    original_enter = store_module._PinnedDirectoryAuthority.__enter__

    with store_module._PinnedDirectoryAuthority(
        gate._authority_paths(),
        create=False,
    ) as path_authority:

        def counted_enter(authority):
            nonlocal nested_enters
            nested_enters += 1
            return original_enter(authority)

        monkeypatch.setattr(
            store_module._PinnedDirectoryAuthority,
            "__enter__",
            counted_enter,
        )
        state, _record_sha256 = gate._require_consistent_state(
            path_authority=path_authority,
        )

    assert state["state"] == "uninitialized"
    assert nested_enters == 0


@pytest.mark.skipif(os.name != "nt", reason="requires native Windows handles")
def test_windows_file_api_binding_is_typed_once_and_shared_by_consumers(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import ctypes

    original_win_dll = ctypes.WinDLL
    loads = 0
    gate = PhaseGate("Windows file API singleton initialization")

    def counted_win_dll(*args, **kwargs):
        nonlocal loads
        loads += 1
        gate.enter("ctypes.WinDLL")
        gate.wait_for_release(timeout=5)
        return original_win_dll(*args, **kwargs)

    monkeypatch.setattr(store_module, "_WINDOWS_FILE_API", None)
    monkeypatch.setattr(ctypes, "WinDLL", counted_win_dll)
    gate.install_contender_lock_observer(
        monkeypatch,
        store_module,
        "_WINDOWS_FILE_API_LOCK",
    )
    with ThreadPoolExecutor(max_workers=8) as pool:
        holder = pool.submit(
            gate.run_worker,
            "holder",
            store_module._windows_file_api,
        )
        gate.wait_until_entered(timeout=5)
        contenders = tuple(
            pool.submit(
                gate.run_worker,
                "contender",
                store_module._windows_file_api,
            )
            for _index in range(31)
        )
        try:
            gate.assert_contender_waiting(contenders[0], timeout=5)
        finally:
            gate.release()
        bindings = (gate.join(holder, timeout=5),) + tuple(
            gate.join(future, timeout=5) for future in contenders
        )

    binding = bindings[0]
    assert all(candidate is binding for candidate in bindings)
    assert loads == 1
    assert binding.create_file.argtypes is not None
    assert binding.create_file.restype is not None
    assert binding.get_information.argtypes is not None
    assert binding.get_information.restype is not None
    assert binding.get_final_path.argtypes is not None
    assert binding.get_final_path.restype is not None
    assert binding.close_handle.argtypes is not None
    assert binding.close_handle.restype is not None

    regular_path = tmp_path / "unified-binding.json"
    regular_path.write_bytes(b"binding")
    with store_module._PinnedDirectoryAuthority(
        (tmp_path,), create=False
    ) as directory_authority:
        directory_authority.verify()
    with store_module._PinnedRegularFileAuthority(
        regular_path
    ) as regular_authority:
        assert regular_authority.read_bytes() == b"binding"
        assert regular_authority.identity == (
            store_module._file_identity_from_descriptor(
                regular_authority._file.fileno()
            )
        )
    with store_module._WriterFileLock(tmp_path / "unified-binding.lock") as writer:
        assert writer._identity == store_module._file_identity_from_descriptor(
            writer._handle.fileno()
        )

    assert store_module._windows_file_api() is binding
    assert loads == 1


@pytest.mark.skipif(os.name != "nt", reason="requires Windows CRT adoption")
@pytest.mark.parametrize(
    ("failure_stage", "expected_raw_closes", "expected_descriptor_closes"),
    (
        ("information", [101], []),
        ("crt_adoption", [101], []),
        ("python_adoption", [], [71]),
    ),
)
def test_windows_regular_file_adoption_keeps_exactly_one_owner_on_failure(
    monkeypatch: pytest.MonkeyPatch,
    failure_stage: str,
    expected_raw_closes: list[int],
    expected_descriptor_closes: list[int],
) -> None:
    import msvcrt

    raw_closes: list[int] = []
    descriptor_closes: list[int] = []

    class FakeApi:
        @staticmethod
        def close_handle(value: int) -> bool:
            raw_closes.append(value)
            return True

    class Information:
        dwFileAttributes = 0
        dwVolumeSerialNumber = 1
        nFileIndexHigh = 0
        nFileIndexLow = 2
        nFileSizeHigh = 0
        nFileSizeLow = 3

    owner = store_module._OwnedWindowsHandle(101, FakeApi())
    monkeypatch.setattr(
        store_module,
        "_open_owned_windows_handle",
        lambda *args, **kwargs: owner,
    )

    def read_information(native_handle: int) -> Information:
        assert native_handle == 101
        if failure_stage == "information":
            raise RuntimeError("information")
        return Information()

    def adopt_to_crt(native_handle: int, flags: int) -> int:
        assert native_handle == 101
        assert flags == os.O_RDONLY
        if failure_stage == "crt_adoption":
            raise RuntimeError("crt_adoption")
        return 71

    def adopt_to_python(descriptor: int, mode: str, *, buffering: int) -> None:
        assert descriptor == 71
        assert mode == "rb"
        assert buffering == 0
        raise RuntimeError("python_adoption")

    monkeypatch.setattr(store_module, "_windows_handle_information", read_information)
    monkeypatch.setattr(msvcrt, "open_osfhandle", adopt_to_crt)
    monkeypatch.setattr(os, "fdopen", adopt_to_python)
    monkeypatch.setattr(os, "close", descriptor_closes.append)

    with pytest.raises(RuntimeError, match=failure_stage):
        store_module._open_windows_regular_file(
            Path("unused"),
            desired_access=0,
            share_mode=0,
            creation_disposition=3,
            flags_and_attributes=0,
            descriptor_flags=os.O_RDONLY,
            mode="rb",
        )

    owner.close()
    assert raw_closes == expected_raw_closes
    assert descriptor_closes == expected_descriptor_closes


def test_writer_file_lock_serializes_threads_across_store_instances(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first_store = TaskExecutionStore(tmp_path)
    second_store = TaskExecutionStore(tmp_path)
    first_store.commit(
        "task-1",
        (_event(event_id="event-1"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="operation-1",
        committed_at_unix_ms=1,
    )
    gate = PhaseGate("same-task writer file lock")
    original = store_module._WriterFileLock._verify_identity
    paused = False

    def pause_first_reader(writer_lock):
        nonlocal paused
        original(writer_lock)
        if not paused:
            paused = True
            gate.enter(writer_lock._path)
            gate.wait_for_release(timeout=5)

    monkeypatch.setattr(
        store_module._WriterFileLock,
        "_verify_identity",
        pause_first_reader,
    )
    task_lock_path = first_store._task_lock_path("task-1")
    gate.install_contender_context_type_observer(
        monkeypatch,
        store_module._WriterFileLock,
        matches=lambda writer_lock: writer_lock._path == task_lock_path,
    )
    with ThreadPoolExecutor(max_workers=2) as pool:
        first = pool.submit(
            gate.run_worker,
            "holder",
            first_store.read_transactions,
            "task-1",
        )
        gate.wait_until_entered(timeout=5)
        second = pool.submit(
            gate.run_worker,
            "contender",
            second_store.read_transactions,
            "task-1",
        )
        try:
            gate.assert_contender_waiting(second, timeout=5)
        finally:
            gate.release()
        assert gate.join(first, timeout=5) == gate.join(second, timeout=5)


def test_writer_file_lock_reuses_one_physical_lock_for_thread_reentry(
    tmp_path: Path,
) -> None:
    path = tmp_path / "reentrant-writer.lock"
    with store_module._WriterFileLock(path) as outer:
        with store_module._WriterFileLock(path) as inner:
            assert inner._handle is outer._handle


@pytest.mark.parametrize(
    ("reentrant", "expected_thread_entries"),
    ((False, 1), (True, 2)),
)
def test_writer_file_lock_timing_buckets_only_record_taken_paths(
    tmp_path: Path,
    reentrant: bool,
    expected_thread_entries: int,
) -> None:
    owner = TaskTimingCaptureOwner()
    with store_module._WriterFileLock(tmp_path / "uncaptured-writer.lock"):
        pass
    assert owner.snapshot("writer-lock-timing") is None
    assert owner.arm_next_task(30_000)["state"] == "armed"

    with owner.task_scope("writer-lock-timing") as capturing:
        assert capturing is True
        with store_module._WriterFileLock(tmp_path / "timed-writer.lock"):
            if reentrant:
                with store_module._WriterFileLock(tmp_path / "timed-writer.lock"):
                    pass

    snapshot = owner.snapshot("writer-lock-timing")
    assert snapshot is not None
    counters = {item["operation"]: item for item in snapshot["counters"]}
    assert counters["store.writer-lock-acquire"]["count"] == expected_thread_entries
    assert counters["store.writer-lock.thread-wait"]["count"] == expected_thread_entries
    assert counters["store.writer-lock.physical-open-pin"]["count"] == 1
    assert counters["store.writer-lock.os-lock"]["count"] == 1
    assert counters["store.writer-lock.identity-verify"]["count"] == 1
    if reentrant:
        assert counters["store.writer-lock.reentrant"]["count"] == 1
    else:
        assert "store.writer-lock.reentrant" not in counters


def test_nonblocking_writer_lock_rejects_detached_physical_owner(
    tmp_path: Path,
) -> None:
    path = tmp_path / "strict-owner.lock"
    writer = store_module._WriterFileLock(path, blocking=False)
    writer.__enter__()
    detached = writer._detach_for_live_epoch()
    try:
        with pytest.raises(StoreUnavailableError, match="already held"):
            with store_module._WriterFileLock(path, blocking=False):
                pass
    finally:
        detached.close()

    with store_module._WriterFileLock(path, blocking=False):
        pass


def test_writer_file_lock_exit_before_enter_is_a_noop(tmp_path: Path) -> None:
    writer_lock = store_module._WriterFileLock(tmp_path / "never-entered.lock")
    writer_lock.__exit__(None, None, None)


def test_writer_file_lock_exit_verifies_directory_authority_once(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    writer_lock = store_module._WriterFileLock(tmp_path / "exit-verify.lock")
    writer_lock.__enter__()
    verification_calls = 0
    original_verify = store_module._PinnedDirectoryAuthority.verify

    def counted_verify(authority) -> None:
        nonlocal verification_calls
        verification_calls += 1
        original_verify(authority)

    monkeypatch.setattr(
        store_module._PinnedDirectoryAuthority,
        "verify",
        counted_verify,
    )
    writer_lock.__exit__(None, None, None)

    assert verification_calls == 1


def test_writer_file_lock_entry_cleanup_fault_releases_thread_gate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    path = tmp_path / "entry-cleanup-fault.lock"
    original_verify = store_module._WriterFileLock._verify_identity
    original_authority_exit = store_module._PinnedDirectoryAuthority.__exit__
    verify_failed = False
    cleanup_failed = False

    def fail_verify_once(writer_lock):
        nonlocal verify_failed
        if not verify_failed:
            verify_failed = True
            raise LedgerCorruptionError("entry identity failed")
        return original_verify(writer_lock)

    def fail_cleanup_once(authority, exc_type, exc_value, traceback):
        nonlocal cleanup_failed
        result = original_authority_exit(
            authority,
            exc_type,
            exc_value,
            traceback,
        )
        if not cleanup_failed:
            cleanup_failed = True
            raise LedgerCorruptionError("entry authority cleanup failed")
        return result

    monkeypatch.setattr(
        store_module._WriterFileLock,
        "_verify_identity",
        fail_verify_once,
    )
    monkeypatch.setattr(
        store_module._PinnedDirectoryAuthority,
        "__exit__",
        fail_cleanup_once,
    )
    with pytest.raises(LedgerCorruptionError, match="entry identity failed"):
        with store_module._WriterFileLock(path):
            pass
    assert cleanup_failed
    with store_module._WriterFileLock(path):
        pass


@pytest.mark.skipif(os.name != "nt", reason="requires native Windows byte locks")
def test_writer_file_lock_unlock_fault_still_releases_thread_gate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import msvcrt

    path = tmp_path / "unlock-cleanup-fault.lock"
    original_locking = msvcrt.locking
    unlock_failed = False

    def fail_unlock_once(descriptor: int, mode: int, size: int) -> None:
        nonlocal unlock_failed
        if mode == msvcrt.LK_UNLCK and not unlock_failed:
            unlock_failed = True
            raise OSError("native unlock failed")
        original_locking(descriptor, mode, size)

    monkeypatch.setattr(msvcrt, "locking", fail_unlock_once)
    with pytest.raises(OSError, match="native unlock failed"):
        with store_module._WriterFileLock(path):
            pass
    assert unlock_failed
    with store_module._WriterFileLock(path):
        pass


@pytest.mark.parametrize(
    "target_kind",
    ("inventory", "final", "cleanup"),
)
def test_directory_authority_blocks_or_detects_same_path_substitution(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    target_kind: str,
) -> None:
    task_store = TaskExecutionStore(tmp_path)
    task_store.commit(
        "task-1",
        (_event(event_id="directory-identity"),),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="directory-identity",
        committed_at_unix_ms=1,
    )
    final_store = FinalLedgerStore(tmp_path)
    targets = {
        "inventory": task_store.task_root,
        "final": final_store.root,
        "cleanup": final_store.continuation_root,
    }
    actions = {
        "inventory": task_store.list_live_execution_ids,
        "final": final_store.list_records,
        "cleanup": lambda: final_store.recover_finalizations(
            task_store=task_store
        ),
    }
    target = targets[target_kind]
    parked = target.with_name(f"{target.name}-pinned-original")
    replacement = tmp_path / f"replacement-{target_kind}-directory"
    replacement.mkdir()
    original_verify = store_module._PinnedDirectoryAuthority.verify
    attempted = False
    replacement_blocked = False

    def substitute_same_path(authority) -> None:
        nonlocal attempted, replacement_blocked
        pins_target = any(
            path == target for path, _handle, _identity, _handle_path in authority._handles
        )
        if pins_target and not attempted:
            attempted = True
            try:
                target.replace(parked)
                replacement.replace(target)
            except OSError:
                replacement_blocked = True
        original_verify(authority)

    monkeypatch.setattr(
        store_module._PinnedDirectoryAuthority,
        "verify",
        substitute_same_path,
    )
    failed_closed = False
    try:
        actions[target_kind]()
    except (LedgerCorruptionError, LedgerConflictError):
        failed_closed = True

    assert attempted
    assert replacement_blocked or failed_closed
