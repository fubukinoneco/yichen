from __future__ import annotations

import sqlite3
import threading
import time
from pathlib import Path

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.experience_journal import (
    ExperienceAppendRequest,
    ExperienceAppendStatus,
    ExperienceContent,
    ExperienceEntryEnvelope,
    ExperienceJournalConfig,
    ExperienceJournalService,
    ExperienceLifecycleStatus,
    ExperienceShutdownStatus,
)
from core.beichen_hub.experience_journal.errors import (
    HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
    HUB_EXPERIENCE_INTEGRITY_FAILED,
    HUB_EXPERIENCE_REPAIR_REQUIRED,
    HUB_EXPERIENCE_SCHEMA_UNSUPPORTED,
    HUB_EXPERIENCE_STOPPING,
    HUB_EXPERIENCE_STOP_TIMEOUT,
)


def _service(tmp_path: Path, **overrides: object) -> ExperienceJournalService:
    return ExperienceJournalService(
        config=ExperienceJournalConfig(
            data_directory=str(tmp_path),
            full_integrity_interval_seconds=24 * 60 * 60,
            **overrides,
        )
    )


def _request(key: str, text: str = "hello") -> ExperienceAppendRequest:
    return ExperienceAppendRequest(
        producer_id="tests.lifecycle",
        idempotency_key=key,
        envelope=ExperienceEntryEnvelope(
            kind="perception.message",
            content=ExperienceContent(inline_snapshot={"text": text}),
        ),
    )


def test_clean_restart_preserves_receipt_and_uses_shutdown_manifest(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = _service(tmp_path)
    first.start()
    committed = first.append(_request("restart"))
    shutdown = first.stop()
    assert shutdown.status == ExperienceShutdownStatus.STOPPED
    assert first.shutdown_manifest_path.exists()

    restarted = _service(tmp_path)
    original_integrity = restarted._database.inspect_file_integrity
    full_checks = 0

    def tracked_integrity(path=None):
        nonlocal full_checks
        full_checks += 1
        return original_integrity(path)

    monkeypatch.setattr(
        restarted._database,
        "inspect_file_integrity",
        tracked_integrity,
    )
    restarted.start()
    try:
        duplicate = restarted.append(_request("restart"))
        assert duplicate.status == ExperienceAppendStatus.DUPLICATE
        assert duplicate.entry_id == committed.entry_id
        assert restarted.health().startup_generation == 2
        assert full_checks == 0
        assert not restarted.shutdown_manifest_path.exists()
    finally:
        restarted.stop()


def test_missing_clean_manifest_forces_full_integrity_check(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = _service(tmp_path)
    first.start()
    first.append(_request("unclean"))
    first.stop()
    first.shutdown_manifest_path.unlink()

    restarted = _service(tmp_path)
    original_integrity = restarted._database.inspect_file_integrity
    full_checks = 0

    def tracked_integrity(path=None):
        nonlocal full_checks
        full_checks += 1
        return original_integrity(path)

    monkeypatch.setattr(
        restarted._database,
        "inspect_file_integrity",
        tracked_integrity,
    )
    restarted.start()
    try:
        assert full_checks == 1
        assert restarted.health().ready is True
    finally:
        restarted.stop()


def test_newer_schema_is_rejected_before_m01_writes_any_table(
    tmp_path: Path,
) -> None:
    database = tmp_path / "experience_journal.sqlite3"
    connection = sqlite3.connect(database)
    connection.execute(
        "CREATE TABLE schema_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    )
    connection.execute(
        "INSERT INTO schema_meta(key, value) VALUES('schema_version', '999')"
    )
    connection.execute("CREATE TABLE future_owner(value TEXT NOT NULL)")
    connection.commit()
    connection.close()

    service = _service(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        service.start()
    assert captured.value.code == HUB_EXPERIENCE_SCHEMA_UNSUPPORTED
    assert service.status == ExperienceLifecycleStatus.UNSUPPORTED_SCHEMA

    inspection = sqlite3.connect(database)
    try:
        tables = {
            row[0]
            for row in inspection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
    finally:
        inspection.close()
    assert "future_owner" in tables
    assert "experience_entries" not in tables


def test_foreign_version_one_database_is_rejected_without_mutation(
    tmp_path: Path,
) -> None:
    database = tmp_path / "experience_journal.sqlite3"
    connection = sqlite3.connect(database)
    connection.execute(
        "CREATE TABLE schema_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)"
    )
    connection.execute(
        "INSERT INTO schema_meta(key, value) VALUES('schema_version', '1')"
    )
    connection.execute("CREATE TABLE foreign_state(value TEXT NOT NULL)")
    connection.commit()
    connection.close()

    service = _service(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        service.start()
    assert captured.value.code == HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH

    inspection = sqlite3.connect(database)
    try:
        tables = {
            row[0]
            for row in inspection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
    finally:
        inspection.close()
    assert tables == {"schema_meta", "foreign_state"}


def test_corrupt_database_fails_closed_without_quarantine_or_replacement(
    tmp_path: Path,
) -> None:
    database = tmp_path / "experience_journal.sqlite3"
    damaged = b"not-an-experience-journal"
    database.write_bytes(damaged)

    service = _service(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        service.start()
    assert captured.value.code == HUB_EXPERIENCE_INTEGRITY_FAILED
    assert service.status == ExperienceLifecycleStatus.REPAIR_REQUIRED
    assert database.read_bytes() == damaged
    assert not list(tmp_path.glob("experience_journal.sqlite3.corrupt-*"))


def test_integrity_failure_blocks_new_appends_until_external_repair(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    service = _service(tmp_path)
    service.start()
    monkeypatch.setattr(
        service._database,
        "inspect_file_integrity",
        lambda path=None: "failed",
    )
    with pytest.raises(HubRuntimeError) as captured:
        service.run_full_integrity_check()
    assert captured.value.code == HUB_EXPERIENCE_INTEGRITY_FAILED
    assert service.status == ExperienceLifecycleStatus.REPAIR_REQUIRED
    with pytest.raises(HubRuntimeError) as blocked:
        service.append(_request("blocked"))
    assert blocked.value.code == HUB_EXPERIENCE_REPAIR_REQUIRED
    service.stop()


def test_checkpoint_snapshot_and_sqlite_safety_settings(tmp_path: Path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        receipt = service.append(_request("snapshot"))
        checkpoint = service.checkpoint()
        manifest = service.snapshot_manifest()
        assert checkpoint.status == "completed"
        assert checkpoint.high_watermark == receipt.sequence
        assert manifest.high_watermark == receipt.sequence
        assert manifest.database_bytes > 0
        assert service.health().quick_check == "ok"

        connection = sqlite3.connect(service.database_path)
        try:
            assert connection.execute("PRAGMA journal_mode").fetchone()[0] == "wal"
            assert connection.execute("PRAGMA synchronous").fetchone()[0] == 2
            assert connection.execute("PRAGMA foreign_keys").fetchone()[0] == 0
        finally:
            connection.close()
        assert service._database.health(table_counts=())["connection_settings"][
            "foreign_keys"
        ] is True
    finally:
        service.stop()


def test_stop_timeout_does_not_close_an_inflight_transaction_boundary(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    service = _service(tmp_path)
    service.start()
    entered = threading.Event()
    release = threading.Event()
    original_append = service.repository.append

    def blocked_append(request):
        entered.set()
        assert release.wait(timeout=5)
        return original_append(request)

    monkeypatch.setattr(service.repository, "append", blocked_append)
    worker = threading.Thread(
        target=lambda: service.append(_request("inflight")),
        daemon=True,
    )
    worker.start()
    assert entered.wait(timeout=2)

    with pytest.raises(HubRuntimeError) as captured:
        service.stop(timeout_seconds=0.01)
    assert captured.value.code == HUB_EXPERIENCE_STOP_TIMEOUT
    assert service.status == ExperienceLifecycleStatus.READY

    release.set()
    worker.join(timeout=3)
    assert not worker.is_alive()
    assert service.stop().status == ExperienceShutdownStatus.STOPPED


def test_stopping_rejects_new_operations_and_waits_for_existing_one(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    service = _service(tmp_path)
    service.start()
    entered = threading.Event()
    release = threading.Event()
    stopped = threading.Event()
    original_append = service.repository.append

    def blocked_append(request):
        entered.set()
        assert release.wait(timeout=5)
        return original_append(request)

    monkeypatch.setattr(service.repository, "append", blocked_append)
    worker = threading.Thread(
        target=lambda: service.append(_request("existing")),
        daemon=True,
    )
    worker.start()
    assert entered.wait(timeout=2)

    stop_result: list[object] = []

    def stop_service() -> None:
        stop_result.append(service.stop(timeout_seconds=3))
        stopped.set()

    stopper = threading.Thread(target=stop_service, daemon=True)
    stopper.start()
    _wait_for_status(service, ExperienceLifecycleStatus.STOPPING)
    with pytest.raises(HubRuntimeError) as captured:
        service.append(_request("rejected"))
    assert captured.value.code == HUB_EXPERIENCE_STOPPING
    assert not stopped.is_set()

    release.set()
    worker.join(timeout=3)
    stopper.join(timeout=3)
    assert not worker.is_alive()
    assert not stopper.is_alive()
    assert stop_result[0].status == ExperienceShutdownStatus.STOPPED


def _wait_for_status(
    service: ExperienceJournalService,
    expected: ExperienceLifecycleStatus,
) -> None:
    deadline = time.monotonic() + 2
    while time.monotonic() < deadline:
        if service.status == expected:
            return
        time.sleep(0.005)
    raise AssertionError(f"service did not reach {expected.value}")
