from __future__ import annotations

import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

import core.yichen_llm_workbench.v2.store.store as store_module
from core.yichen_llm_workbench.v2.contracts import ArtifactRef, canonical_sha256
from core.yichen_llm_workbench.v2.effect_queue import (
    DurableEffectClaimQueue,
    DurableEffectQueueConflictError,
    DurableEffectQueueCorruptionError,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    EffectLeaseFence,
    EffectStartClaimRequest,
    ProviderEffectStartRequest,
)
from core.yichen_llm_workbench.v2.scheduler import DurableMainScheduler
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.store import (
    LedgerCorruptionError,
    StoreError,
    TaskExecutionStore,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
)


def _ready_queue(root: Path) -> DurableEffectClaimQueue:
    queue = DurableEffectClaimQueue(root)
    task_store = TaskExecutionStore(root)
    _complete_store_startup_handoff(task_store)
    return queue


def _claim_request(*, intent_sha256: str = "a" * 64) -> EffectStartClaimRequest:
    fence = EffectLeaseFence(
        task_execution_id="task-1",
        session_id="session-1",
        lease_id="lease-1",
        lease_owner_ref="worker-1",
        generation=2,
        ledger_sequence=7,
        lease_deadline_unix_ms=2_000,
    )
    artifact = ArtifactRef(
        artifact_ref="artifact:prompt",
        sha256="b" * 64,
        media_type="application/json",
        size_bytes=128,
    )
    request = ProviderEffectStartRequest(
        authority_ref="b05.provider",
        task_execution_id="task-1",
        command_id="provider-call-1",
        idempotency_key="provider-attempt-1",
        expected_head_sequence=7,
        expected_head_transaction_sha256="c" * 64,
        expected_generation=2,
        artifact_refs=(artifact,),
        subject_ref="step-1",
        intent_ref="provider-attempt-1",
        intent_sha256=intent_sha256,
        start_deadline_unix_ms=1_900,
        lease_fence=fence,
        lease_owner_ref="worker-1",
    )
    return EffectStartClaimRequest(
        authorization_payload_sha256="d" * 64,
        authorized_head_transaction_sha256="e" * 64,
        authorized_sequence=8,
        authorized_generation=2,
        trusted_now_unix_ms=1_000,
        authorization_deadline_unix_ms=1_900,
        request=request,
        request_sha256=canonical_sha256(request),
    )


def test_effect_claim_is_durable_exact_and_restart_replayable(tmp_path: Path) -> None:
    request = _claim_request()
    queue = _ready_queue(tmp_path)
    first = queue.ensure_started_once(request)
    replay = DurableEffectClaimQueue(tmp_path).ensure_started_once(request)

    assert replay == first
    assert first.sink_claim_ref.startswith("effect-claim-")
    assert first.artifact_refs == request.request.artifact_refs
    items = DurableEffectClaimQueue(tmp_path).list_enqueued(
        execution_ids=("task-1",)
    )
    assert len(items) == 1
    assert items[0].claim_request == request
    assert items[0].sink_claim == first


def test_effect_claim_concurrency_publishes_one_canonical_item(tmp_path: Path) -> None:
    queue = _ready_queue(tmp_path)
    request = _claim_request()
    with ThreadPoolExecutor(max_workers=8) as pool:
        claims = tuple(pool.map(lambda _index: queue.ensure_started_once(request), range(16)))

    assert len(set(canonical_sha256(item) for item in claims)) == 1
    assert len(queue.list_enqueued()) == 1


def test_same_effect_idempotency_cannot_change_authorized_request(tmp_path: Path) -> None:
    queue = _ready_queue(tmp_path)
    queue.ensure_started_once(_claim_request())

    with pytest.raises(DurableEffectQueueConflictError, match="another authorization"):
        queue.ensure_started_once(_claim_request(intent_sha256="f" * 64))


def test_effect_queue_corruption_fails_closed(tmp_path: Path) -> None:
    queue = _ready_queue(tmp_path)
    queue.ensure_started_once(_claim_request())
    [path] = tuple((tmp_path / "v2_effect_queue" / "claims").glob("*.json"))
    payload = json.loads(path.read_text(encoding="utf-8"))
    payload["sink_claim"]["request_sha256"] = "0" * 64
    path.write_text(json.dumps(payload), encoding="utf-8")

    with pytest.raises(DurableEffectQueueCorruptionError):
        DurableEffectClaimQueue(tmp_path).list_enqueued()


def test_effect_claim_read_holds_exact_file_identity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue = _ready_queue(tmp_path)
    queue.ensure_started_once(_claim_request())
    [claim_path] = tuple((tmp_path / "v2_effect_queue" / "claims").glob("*.json"))
    replacement = tmp_path / "replacement-claim.json"
    replacement.write_bytes(claim_path.read_bytes())
    original = store_module._PinnedRegularFileAuthority.read_bytes
    drift_attempted = False

    def drift(authority):
        nonlocal drift_attempted
        payload = original(authority)
        if authority.path == claim_path and not drift_attempted:
            drift_attempted = True
            replacement.replace(claim_path)
        return payload

    monkeypatch.setattr(
        store_module._PinnedRegularFileAuthority,
        "read_bytes",
        drift,
    )
    with pytest.raises(DurableEffectQueueCorruptionError):
        queue.list_enqueued()
    assert drift_attempted


def test_startup_state_read_identity_drift_blocks_fresh_dispatch(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _complete_store_startup_handoff(store)
    state_path = (
        tmp_path / "task_state_v2" / ".locks" / "startup-authority-state.json"
    )
    replacement = tmp_path / "replacement-state.json"
    replacement.write_bytes(state_path.read_bytes())
    original = store_module._PinnedRegularFileAuthority.read_bytes

    def drift(authority):
        payload = original(authority)
        if authority.path == state_path:
            replacement.replace(state_path)
        return payload

    monkeypatch.setattr(
        store_module._PinnedRegularFileAuthority,
        "read_bytes",
        drift,
    )
    with pytest.raises(StoreError):
        DurableMainScheduler(store).dispatch_next(
            MainSessionLeaseManager(store),
            lease_owner_ref="identity-drift",
        )


def test_startup_token_rejects_pre_read_state_file_replacement(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _complete_store_startup_handoff(store)
    state_path = (
        tmp_path / "task_state_v2" / ".locks" / "startup-authority-state.json"
    )
    replacement = tmp_path / "same-state-new-identity.json"
    replacement.write_bytes(state_path.read_bytes())
    replacement.replace(state_path)

    with pytest.raises(StoreError, match="exact handoff"):
        DurableMainScheduler(store).dispatch_next(
            MainSessionLeaseManager(store),
            lease_owner_ref="replaced-state",
        )


def test_startup_token_rejects_lock_file_replacement(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _complete_store_startup_handoff(store)
    lock_path = (
        tmp_path / "task_state_v2" / ".locks" / "startup-authority.lock"
    )
    replacement = tmp_path / "same-lock-new-identity.lock"
    replacement.write_bytes(lock_path.read_bytes())
    replacement.replace(lock_path)

    with pytest.raises(StoreError, match="exact handoff"):
        DurableMainScheduler(store).dispatch_next(
            MainSessionLeaseManager(store),
            lease_owner_ref="replaced-lock",
        )


def test_startup_journal_scan_pins_all_record_identities(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _complete_store_startup_handoff(store)
    journal_root = (
        tmp_path
        / "task_state_v2"
        / ".locks"
        / "startup-authority-journal"
    )
    first, second, *_rest = tuple(sorted(journal_root.glob("*.json")))
    replacement = tmp_path / "same-journal-new-identity.json"
    replacement.write_bytes(first.read_bytes())
    original = store_module._PinnedRegularFileAuthority.read_bytes
    attempted = False
    replacement_blocked = False

    def drift(authority):
        nonlocal attempted, replacement_blocked
        payload = original(authority)
        if authority.path == second and not attempted:
            attempted = True
            try:
                replacement.replace(first)
            except OSError:
                replacement_blocked = True
        return payload

    monkeypatch.setattr(
        store_module._PinnedRegularFileAuthority,
        "read_bytes",
        drift,
    )
    drift_detected = False
    try:
        with store._fresh_runtime_fence():
            pass
    except StoreError:
        drift_detected = True

    assert attempted
    assert replacement_blocked or drift_detected


def test_lock_identity_failure_precedes_effect_claim_publication(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    queue = _ready_queue(tmp_path)
    original = store_module._WriterFileLock._verify_identity
    failed = False

    def fail_once(lock) -> None:
        nonlocal failed
        original(lock)
        if not failed:
            failed = True
            raise LedgerCorruptionError("injected lock identity drift")

    monkeypatch.setattr(store_module._WriterFileLock, "_verify_identity", fail_once)
    with pytest.raises(LedgerCorruptionError, match="identity drift"):
        queue.ensure_started_once(_claim_request())
    assert tuple((tmp_path / "v2_effect_queue" / "claims").glob("*.json")) == ()
