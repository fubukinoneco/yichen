from __future__ import annotations

import os
from pathlib import Path
from types import SimpleNamespace
from datetime import UTC, datetime
import sqlite3

import pytest

from core.beichen_hub.recovery.cognition_cache import (
    COGNITION_RECOVERY_CACHE_ARM_OPERATION,
    COGNITION_RECOVERY_CACHE_BEGIN_DRAIN_OPERATION,
    COGNITION_RECOVERY_CACHE_CONFIRM_CLOSE_OPERATION,
    COGNITION_RECOVERY_CACHE_STATUS_OPERATION,
    CognitionRecoveryCache,
    CognitionRecoveryCacheError,
    CognitionRecoveryContextProvider,
    MANUAL_REPAIR_TRIGGER,
)
from core.beichen_hub.sidecar_application import (
    REPAIR_EVIDENCE_IMPORT_OPERATION,
    SidecarApplicationRuntime,
    _record_cognition_recovery_information,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> bool:
        self.result = payload
        return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        self.failure = (code, retryable)
        return True


def _request(operation: str, payload: dict[str, object]) -> SidecarRequest:
    return SidecarRequest(
        request_id="recovery-control-01",
        operation=operation,
        trace={},
        payload=payload,
        max_output_bytes=1_048_576,
    )


def _record(
    cache: CognitionRecoveryCache,
    request_id: str,
    role: str,
    text: str,
) -> bool:
    return cache.record_message(
        source_instance_id="native-device-01",
        activity_scope="session-01",
        actor_external_id="person-01",
        request_id=request_id,
        role=role,  # type: ignore[arg-type]
        text=text,
        attachments=[],
        source_final_hash=("a" if role == "user" else "b") * 64,
    )


def test_cache_is_isolated_and_cannot_write_before_explicit_arm(
    tmp_path: Path,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)

    assert cache.status()["state"] == "inactive"
    assert _record(cache, "request-before-arm", "user", "not cached") is False
    assert cache.status()["pending_entry_count"] == 0
    assert cache.path == (
        tmp_path
        / "runtime_state"
        / "beichen_hub"
        / "recovery"
        / "cognition_recovery_cache.sqlite3"
    )
    assert "notebook" not in str(cache.path).lower()


def test_status_uses_read_only_connection_and_does_not_create_missing_store(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    cache.arm(trigger=MANUAL_REPAIR_TRIGGER, incident_id="diagnostic-test")
    before = cache.status()
    connection = cache._connect(read_only=True)
    try:
        with pytest.raises(sqlite3.OperationalError, match="readonly"):
            connection.execute("CREATE TABLE diagnostic_must_not_write (value INTEGER)")
    finally:
        connection.close()
    assert cache.status() == before
    missing_path = tmp_path / "missing-diagnostic-store.sqlite3"
    monkeypatch.setattr(cache, "_path", missing_path)
    with pytest.raises(CognitionRecoveryCacheError):
        cache.status()
    assert not missing_path.exists()


@pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only")
def test_status_reads_windows_extended_path_without_writable_fallback(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    expected = cache.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="extended-path-diagnostic-test",
    )
    extended_path = Path("\\\\?\\" + str(cache.path.resolve()))
    monkeypatch.setattr(cache, "_path", extended_path)

    assert cache.status() == expected
    connection = cache._connect(read_only=True)
    try:
        with pytest.raises(sqlite3.OperationalError, match="readonly"):
            connection.execute(
                "CREATE TABLE extended_path_must_not_write (value INTEGER)"
            )
    finally:
        connection.close()

    missing_path = Path(
        "\\\\?\\" + str((tmp_path / "missing-extended-store.sqlite3").resolve())
    )
    monkeypatch.setattr(cache, "_path", missing_path)
    with pytest.raises(CognitionRecoveryCacheError):
        cache.status()
    assert not missing_path.exists()


def test_recovery_context_is_a_bounded_same_session_window(
    tmp_path: Path,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    cache.arm(trigger=MANUAL_REPAIR_TRIGGER, incident_id="incident-context-01")
    for index in range(26):
        assert cache.record_message(
            source_instance_id="native-device-01",
            activity_scope="session-01",
            actor_external_id="person-01",
            request_id=f"request-context-{index}",
            role="user",
            text=f"window-message-{index}",
            attachments=[],
            source_final_hash="a" * 64,
        )

    provider = CognitionRecoveryContextProvider(cache)
    fragments = provider.query(
        SimpleNamespace(
            source_instance_id="native-device-01",
            session_id="session-01",
            actor_external_id="person-01",
            root_event_id="event-current",
            run_id="run-current",
        )
    )

    assert len(fragments) == 1
    fragment = fragments[0]
    assert "当前会话的有限暂存窗口" in fragment.content
    assert "不代表完整恢复缓存、未读数量或全部历史" in fragment.content
    assert "window-message-0" not in fragment.content
    assert "window-message-25" in fragment.content
    assert fragment.metadata["scope"] == "same_session_bounded_window"
    assert fragment.metadata["cache_inventory_disclosed"] is False


def test_drain_requires_exact_watermark_and_close_disables_cache(
    tmp_path: Path,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    armed = cache.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="incident-01",
    )
    activation_id = str(armed["activation_id"])
    assert _record(cache, "request-01", "user", "first user") is True
    assert _record(cache, "request-01", "assistant", "first assistant") is True
    assert "first user" in cache.session_context(
        source_instance_id="native-device-01",
        activity_scope="session-01",
        actor_external_id="person-01",
    )

    first_page = cache.begin_drain(
        activation_id=activation_id,
        after_sequence=0,
        limit=10,
    )
    first_watermark = int(first_page["expected_watermark"])
    assert first_watermark == 2
    assert [item["role"] for item in first_page["entries"]] == [
        "user",
        "assistant",
    ]

    # Recovery dialogue can continue while the owner drains. A stale snapshot
    # must never close over the new entry.
    assert _record(cache, "request-02", "user", "arrived during drain") is True
    confirmed_first = cache.confirm_replay(
        activation_id=activation_id,
        confirmations=[
            {
                "sequence": item["sequence"],
                "information_id": item["information_id"],
                "final_hash": item["final_hash"],
                "formal_receipt_id": f"receipt-{item['sequence']}",
                "formal_revision": f"revision-{item['sequence']}",
                "formal_readback_hash": "a" * 64,
            }
            for item in first_page["entries"]
        ],
    )
    assert confirmed_first["confirmed_entry_count"] == 2
    with pytest.raises(
        CognitionRecoveryCacheError,
        match="beichen.cognition_recovery_cache_not_fully_confirmed",
    ):
        cache.confirm_close(
            activation_id=activation_id,
            expected_watermark=first_watermark,
            confirmed_watermark=first_watermark,
            owner_probe_receipt_id="owner-probe-stale",
            owner_readback_verified=True,
        )

    second_page = cache.begin_drain(
        activation_id=activation_id,
        after_sequence=first_watermark,
        limit=10,
    )
    final_watermark = int(second_page["expected_watermark"])
    assert final_watermark == 3
    assert [item["text"] for item in second_page["entries"]] == [
        "arrived during drain"
    ]
    cache.confirm_replay(
        activation_id=activation_id,
        confirmations=[
            {
                "sequence": second_page["entries"][0]["sequence"],
                "information_id": second_page["entries"][0]["information_id"],
                "final_hash": second_page["entries"][0]["final_hash"],
                "formal_receipt_id": "receipt-3",
                "formal_revision": "revision-3",
                "formal_readback_hash": "b" * 64,
            }
        ],
    )
    closed = cache.confirm_close(
        activation_id=activation_id,
        expected_watermark=final_watermark,
        confirmed_watermark=final_watermark,
        owner_probe_receipt_id="owner-probe-final",
        owner_readback_verified=True,
    )
    assert closed["state"] == "inactive"
    assert closed["pending_entry_count"] == 0
    assert _record(cache, "request-after-close", "user", "not cached") is False


def test_active_generation_survives_reopen_without_touching_notebook(
    tmp_path: Path,
) -> None:
    first = CognitionRecoveryCache(tmp_path)
    armed = first.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="incident-persistent",
    )
    assert _record(first, "request-persistent", "user", "durable recovery")

    reopened = CognitionRecoveryCache(tmp_path)
    status = reopened.status()
    assert status["state"] == "active"
    assert status["activation_id"] == armed["activation_id"]
    assert status["pending_entry_count"] == 1
    assert not (
        tmp_path
        / "runtime_state"
        / "beichen_hub"
        / "xingshi_notebook_v3"
    ).exists()


def test_confirmed_draining_generation_survives_restart_and_finishes_close(
    tmp_path: Path,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    armed = cache.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="incident-draining-restart",
    )
    activation_id = str(armed["activation_id"])
    assert _record(cache, "request-draining-restart", "user", "keep until close")
    page = cache.begin_drain(
        activation_id=activation_id,
        after_sequence=0,
        limit=10,
    )
    cache.confirm_replay(
        activation_id=activation_id,
        confirmations=[
            {
                "sequence": page["entries"][0]["sequence"],
                "information_id": page["entries"][0]["information_id"],
                "final_hash": page["entries"][0]["final_hash"],
                "formal_receipt_id": "restart-receipt-1",
                "formal_revision": "restart-revision-1",
                "formal_readback_hash": "c" * 64,
            }
        ],
    )

    reopened = CognitionRecoveryCache(tmp_path)
    status = reopened.status()
    assert status["state"] == "draining"
    assert status["activation_id"] == activation_id
    assert status["replay_resume_after_sequence"] == 1
    tail = reopened.begin_drain(
        activation_id=activation_id,
        after_sequence=1,
        limit=10,
    )
    assert tail["entries"] == []
    assert tail["page_complete"] is True

    closed = reopened.confirm_close(
        activation_id=activation_id,
        expected_watermark=1,
        confirmed_watermark=1,
        owner_probe_receipt_id="restart-owner-probe",
        owner_readback_verified=True,
    )
    assert closed["state"] == "inactive"
    assert reopened.path.exists()


def test_close_hygiene_failure_does_not_reopen_committed_generation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    armed = cache.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="incident-hygiene",
    )
    activation_id = str(armed["activation_id"])
    page = cache.begin_drain(
        activation_id=activation_id,
        after_sequence=0,
        limit=10,
    )
    assert page["expected_watermark"] == 0

    def fail_checkpoint() -> None:
        raise OSError("checkpoint unavailable")

    monkeypatch.setattr(cache, "_truncate_wal_after_close", fail_checkpoint)
    closed = cache.confirm_close(
        activation_id=activation_id,
        expected_watermark=0,
        confirmed_watermark=0,
        owner_probe_receipt_id="hygiene-owner-probe",
        owner_readback_verified=True,
    )
    assert closed["state"] == "inactive"
    assert cache.status()["state"] == "inactive"


def test_recovery_cache_does_not_mutate_existing_notebook_or_sentinel(
    tmp_path: Path,
) -> None:
    notebook_path = (
        tmp_path
        / "runtime_state"
        / "beichen_hub"
        / "xingshi_graph"
        / "notebook.sqlite3"
    )
    notebook = SQLiteNotebookV3Repository(notebook_path)
    notebook.start()
    notebook.stop()
    sentinel_path = notebook_path.with_name("notebook-recovery-sentinel.txt")
    sentinel_path.write_bytes(b"notebook must remain owned by the notebook store")
    notebook_before = notebook_path.read_bytes()
    sentinel_before = sentinel_path.read_bytes()

    cache = CognitionRecoveryCache(tmp_path)
    armed = cache.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="incident-notebook-isolation",
    )
    activation_id = str(armed["activation_id"])
    assert _record(cache, "request-isolation", "user", "recover me") is True
    assert _record(cache, "request-isolation", "assistant", "recovery noted") is True

    page = cache.begin_drain(
        activation_id=activation_id,
        after_sequence=0,
        limit=10,
    )
    assert page["expected_watermark"] == 2
    cache.confirm_replay(
        activation_id=activation_id,
        confirmations=[
            {
                "sequence": item["sequence"],
                "information_id": item["information_id"],
                "final_hash": item["final_hash"],
                "formal_receipt_id": f"notebook-isolation-receipt-{item['sequence']}",
                "formal_revision": f"notebook-isolation-revision-{item['sequence']}",
                "formal_readback_hash": (
                    "a" * 64 if item["role"] == "user" else "b" * 64
                ),
            }
            for item in page["entries"]
        ],
    )
    closed = cache.confirm_close(
        activation_id=activation_id,
        expected_watermark=2,
        confirmed_watermark=2,
        owner_probe_receipt_id="notebook-isolation-owner-probe",
        owner_readback_verified=True,
    )
    assert closed["state"] == "inactive"
    assert notebook_path.read_bytes() == notebook_before
    assert sentinel_path.read_bytes() == sentinel_before


def test_fixed_repair_evidence_is_observed_with_system_role(tmp_path: Path) -> None:
    cache = CognitionRecoveryCache(tmp_path)
    armed = cache.arm(
        trigger=MANUAL_REPAIR_TRIGGER,
        incident_id="incident-repair-evidence",
    )
    now = datetime.now(UTC)
    information = SimpleNamespace(
        category=SimpleNamespace(value="repair_event"),
        direction=SimpleNamespace(value="internal"),
        actor=SimpleNamespace(
            kind=SimpleNamespace(value="system_component"),
            channel_account_id="beichen.recovery.repair_shell",
        ),
        path=SimpleNamespace(
            stable_endpoint="repair-shell-01",
            activity_scope="repair-session-01",
        ),
        content=(
            SimpleNamespace(
                kind="structured",
                content_type="beichen.recovery.repair_evidence",
                data={
                    "role": "system",
                    "kind": "terminal",
                    "text": "",
                    "code": "beichen.repair_guidance_provider_failed",
                    "repair_entry_id": "repair-entry-01",
                    "request_id": "repair-request-01",
                    "person_id": "person-01",
                    "actor_external_id": "native-account-01",
                    "source_instance_id": "repair-shell-01",
                    "activity_scope": "repair-session-01",
                    "occurred_at_unix_ms": int(now.timestamp() * 1000),
                    "sequence": 1,
                },
            ),
        ),
        runtime=SimpleNamespace(run_id=None),
        received_at=None,
        sent_at=None,
        observed_at=now,
        standardized_at=now,
        information_id="repair-information-01",
        source_revision="repair-evidence:v1",
        final_hash="c" * 64,
        experience_order=1,
    )

    _record_cognition_recovery_information(cache, information, "repair-event-01")

    page = cache.begin_drain(
        activation_id=str(armed["activation_id"]),
        after_sequence=0,
        limit=10,
    )
    assert page["entries"][0]["role"] == "system"
    assert "provider_failed" in page["entries"][0]["text"]
    assert cache.find_linked_information(
        information_id="repair-information-01",
        final_hash="c" * 64,
    ) == armed["activation_id"]


def test_repair_evidence_import_succeeds_without_inactive_cache_observation(
    tmp_path: Path,
) -> None:
    class InformationControl:
        def record_repair_evidence(self, **payload):
            assert payload["actor_external_id"] == "native-account-01"
            return SimpleNamespace(
                information_id="repair-information-inactive",
                final_hash="d" * 64,
            )

    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.cognition_recovery_cache = CognitionRecoveryCache(tmp_path)
    runtime.application = SimpleNamespace(
        information_control=InformationControl()
    )
    responder = _Responder()
    runtime._handle_repair_evidence_import(
        _request(
            REPAIR_EVIDENCE_IMPORT_OPERATION,
            {
                "schema_version": 1,
                "current_owner_person_id": "person-01",
                "sequence": 1,
                "evidence_id": "repair-entry-inactive",
                "request_id": "repair-request-inactive",
                "person_id": "person-01",
                "actor_external_id": "native-account-01",
                "session_id": "repair-session-01",
                "source_instance_id": "repair-shell-01",
                "activity_scope": "repair-session-01",
                "role": "user",
                "kind": "user_message",
                "text": "检查认知系统。",
                "code": None,
                "occurred_at_unix_ms": 1_700_000_000_000,
            },
        ),
        responder,  # type: ignore[arg-type]
    )
    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["recovery_cache_observed"] is False
    assert responder.result["recovery_cache_activation_id"] is None


def test_repair_evidence_import_rejects_a_different_current_owner(
    tmp_path: Path,
) -> None:
    class InformationControl:
        def record_repair_evidence(self, **payload):
            raise AssertionError("cross-owner evidence reached M01")

    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.cognition_recovery_cache = CognitionRecoveryCache(tmp_path)
    runtime.application = SimpleNamespace(
        information_control=InformationControl()
    )
    responder = _Responder()
    runtime._handle_repair_evidence_import(
        _request(
            REPAIR_EVIDENCE_IMPORT_OPERATION,
            {
                "schema_version": 1,
                "current_owner_person_id": "person-b",
                "sequence": 1,
                "evidence_id": "repair-entry-owner-mismatch",
                "request_id": "repair-request-owner-mismatch",
                "person_id": "person-a",
                "actor_external_id": "native-account-01",
                "session_id": "repair-session-01",
                "source_instance_id": "repair-shell-01",
                "activity_scope": "repair-session-01",
                "role": "user",
                "kind": "user_message",
                "text": "不应跨账户导入。",
                "code": None,
                "occurred_at_unix_ms": 1_700_000_000_000,
            },
        ),
        responder,  # type: ignore[arg-type]
    )
    assert responder.result is None
    assert responder.failure == (
        "beichen.repair_evidence_owner_mismatch",
        False,
    )


def test_sidecar_control_operations_enforce_manual_arm_and_confirmed_close(
    tmp_path: Path,
) -> None:
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.cognition_recovery_cache = CognitionRecoveryCache(tmp_path)
    runtime.application = SimpleNamespace()

    invalid_arm = _Responder()
    runtime._dispatch_request(
        _request(
            COGNITION_RECOVERY_CACHE_ARM_OPERATION,
            {
                "schema_version": 1,
                "trigger": "formal_quarantined",
                "incident_id": "forged",
            },
        ),
        invalid_arm,  # type: ignore[arg-type]
        SimpleNamespace(is_set=lambda: False),  # type: ignore[arg-type]
    )
    assert invalid_arm.failure == (
        "beichen.cognition_recovery_cache_arm_invalid",
        False,
    )

    armed = _Responder()
    runtime._dispatch_request(
        _request(
            COGNITION_RECOVERY_CACHE_ARM_OPERATION,
            {
                "schema_version": 1,
                "trigger": "manual_repair",
                "incident_id": "incident-control",
            },
        ),
        armed,  # type: ignore[arg-type]
        SimpleNamespace(is_set=lambda: False),  # type: ignore[arg-type]
    )
    assert armed.failure is None
    assert armed.result is not None
    activation_id = str(armed.result["activation_id"])

    status = _Responder()
    runtime._dispatch_request(
        _request(COGNITION_RECOVERY_CACHE_STATUS_OPERATION, {}),
        status,  # type: ignore[arg-type]
        SimpleNamespace(is_set=lambda: False),  # type: ignore[arg-type]
    )
    assert status.result is not None and status.result["state"] == "active"

    drained = _Responder()
    runtime._dispatch_request(
        _request(
            COGNITION_RECOVERY_CACHE_BEGIN_DRAIN_OPERATION,
            {
                "schema_version": 1,
                "activation_id": activation_id,
                "after_sequence": 0,
                "limit": 50,
            },
        ),
        drained,  # type: ignore[arg-type]
        SimpleNamespace(is_set=lambda: False),  # type: ignore[arg-type]
    )
    assert drained.result is not None
    assert drained.result["expected_watermark"] == 0

    closed = _Responder()
    runtime._dispatch_request(
        _request(
            COGNITION_RECOVERY_CACHE_CONFIRM_CLOSE_OPERATION,
            {
                "schema_version": 1,
                "activation_id": activation_id,
                "expected_watermark": 0,
                "confirmed_watermark": 0,
                "owner_probe_receipt_id": "owner-probe-empty",
                "owner_readback_verified": True,
            },
        ),
        closed,  # type: ignore[arg-type]
        SimpleNamespace(is_set=lambda: False),  # type: ignore[arg-type]
    )
    assert closed.result is not None and closed.result["state"] == "inactive"
