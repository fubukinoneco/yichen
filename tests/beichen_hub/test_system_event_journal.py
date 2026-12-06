import json
import threading
import time
import pytest
from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace

from core.beichen_hub import (
    TraceCategory,
    TraceRecord,
)
from core.beichen_hub.maintenance import SystemEventJournalMaintenance
from core.beichen_hub.system_event_journal import SystemEventJournal


def _append_event(journal, index, *, day=None, run_id="run-target"):
    stamp = day or datetime(2026, 9, 28, tzinfo=timezone.utc)
    journal._append(stamp, {"name": f"event-{index}", "run_id": run_id,
                           "timestamp": stamp.isoformat(), "severity": "info"})


def test_query_freezes_files_and_seeks_past_new_and_backfilled_events(tmp_path):
    journal = SystemEventJournal(tmp_path)
    journal.start()
    old_day = datetime(2026, 9, 27, tzinfo=timezone.utc)
    for index in range(6):
        _append_event(journal, index, day=old_day if index < 2 else None)
    first = journal.query(limit=2, filters={"run_id": "run-target"})
    assert [r["name"] for r in first["records"]] == ["event-5", "event-4"]
    _append_event(journal, 6)
    _append_event(journal, 7, day=old_day)
    _append_event(journal, 8, day=datetime(2026, 9, 29, tzinfo=timezone.utc))
    second = journal.query(limit=2, cursor=first["next_cursor"])
    third = journal.query(limit=2, cursor=second["next_cursor"])
    assert [r["name"] for r in second["records"] + third["records"]] == [
        "event-3", "event-2", "event-1", "event-0"
    ]
    assert third["next_cursor"] is None
    assert third["snapshot_end_ref"] == first["snapshot_end_ref"]
    fresh = journal.query(limit=20, after_event_ref=first["snapshot_end_ref"])
    assert [r["name"] for r in fresh["records"]] == ["event-8", "event-6"]
    assert fresh["next_cursor"] is None
    assert journal.read(first["records"][0]["event_ref"])["name"] == "event-5"


def test_query_filters_exact_ids_and_binds_them_to_cursor(tmp_path):
    journal = SystemEventJournal(tmp_path)
    journal.start()
    for index in range(8):
        _append_event(journal, index, run_id="run-target" if index % 2 else "run-other")
    first = journal.query(limit=2, filters={"run_id": "run-target"})
    assert [r["name"] for r in first["records"]] == ["event-7", "event-5"]
    with pytest.raises(ValueError, match="filters changed"):
        journal.query(cursor=first["next_cursor"], filters={"run_id": "run-other"})
    second = journal.query(cursor=first["next_cursor"])
    assert [r["name"] for r in second["records"]] == ["event-3", "event-1"]
    assert second["next_cursor"] is None
    with pytest.raises(ValueError, match="not found"):
        journal.query(after_event_ref="beichen-system-event:" + "0" * 64)


def test_query_expired_or_invalid_cursor_never_silently_restarts(tmp_path):
    journal = SystemEventJournal(tmp_path)
    journal.start()
    _append_event(journal, 0)
    _append_event(journal, 1)
    first = journal.query(limit=1)
    for value in ("not a cursor", "e30=", "x" * 8193):
        with pytest.raises(ValueError, match="cursor is invalid"):
            journal.query(cursor=value)
    state = journal._decode_query_cursor(first["next_cursor"])
    state["files"][0][0] = "../../outside"
    with pytest.raises(ValueError, match="cursor is invalid"):
        journal.query(cursor=journal._encode_query_cursor(state))
    next(tmp_path.glob("*.jsonl")).unlink()
    with pytest.raises(ValueError, match="cursor expired"):
        journal.query(cursor=first["next_cursor"])


def test_query_scan_limit_continues_without_losing_target(tmp_path, monkeypatch):
    from core.beichen_hub import system_event_journal as module
    monkeypatch.setattr(module, "_QUERY_SCAN_LIMIT", 2)
    journal = SystemEventJournal(tmp_path)
    journal.start()
    for index in range(5):
        _append_event(journal, index)
    page = journal.query(filters={"name": "event-0"})
    assert page["records"] == [] and page["scan_limited"]
    page = journal.query(cursor=page["next_cursor"])
    assert page["records"] == [] and page["scan_limited"]
    page = journal.query(cursor=page["next_cursor"])
    assert [r["name"] for r in page["records"]] == ["event-0"]
    assert page["next_cursor"] is None


def test_system_event_journal_records_trace(tmp_path) -> None:
    journal = SystemEventJournal(tmp_path)
    journal.start()
    try:
        trace = TraceRecord(
            category=TraceCategory.RUNTIME_EVENT,
            name="test.trace",
            source_component="test",
            payload={"value": 1},
        )
        journal.record_trace(trace)

        path = next(tmp_path.glob("system_events_*.jsonl"))
        rows = [
            json.loads(line)
            for line in path.read_text(encoding="utf-8").splitlines()
        ]

        assert [row["record_kind"] for row in rows] == ["trace"]
        assert rows[0]["diagnostic_version"] == 2
        assert "payload_keys" not in rows[0]
        assert "payload_sha256" not in rows[0]
        assert rows[0]["detail_ref"] == f"trace:{trace.trace_record_id}"
        assert "payload" not in rows[0]
        latest = journal.latest(limit=2)
        assert [row["record_kind"] for row in latest] == ["trace"]
        assert latest[0]["event_ref"].startswith("beichen-system-event:")
        assert journal.read(latest[0]["event_ref"]) == latest[0]
        assert journal.latest(limit=1, offset=1) == []
    finally:
        journal.stop()


def test_system_event_journal_redacts_operational_detail_and_reports_write_failure(
    tmp_path,
) -> None:
    directory = tmp_path / "events"
    journal = SystemEventJournal(directory)
    journal.start()
    journal.record_operational_event(
        name="test.operation",
        severity="warning",
        source_component="test",
        payload={
            "status": "failed",
            "token": "private-token",
            "nested": {"prompt_text": "private prompt", "count": 2},
        },
    )
    row = journal.latest(limit=1)[0]
    assert row["detail"] == {"status": "failed"}
    assert "private-token" not in json.dumps(row)
    assert journal.health()["status"] == "healthy"

    journal.stop()
    for path in directory.iterdir():
        path.unlink()
    directory.rmdir()
    directory.write_text("not a directory", encoding="utf-8")
    journal._started = True  # noqa: SLF001
    journal.record_operational_event(
        name="test.write_failure",
        severity="error",
        source_component="test",
        payload={"status": "failed"},
    )
    assert journal.health()["status"] == "degraded"
    assert journal.health()["write_failures"] == 1
    journal.stop()


def test_system_event_maintenance_deletes_files_older_than_retention(tmp_path) -> None:
    journal = SystemEventJournal(tmp_path)
    journal.start()
    now = datetime(2026, 6, 19, 12, 0, tzinfo=timezone.utc)
    old_day = now.date() - timedelta(days=7)
    recent_day = now.date() - timedelta(days=1)
    old_file = journal.ensure_file_for_date(old_day)
    recent_file = journal.ensure_file_for_date(recent_day)

    maintenance = SystemEventJournalMaintenance(
        journal,
        retention_hours=168,
        cleanup_hour=0,
    )
    result = maintenance.run_once(now=now)

    assert old_file.name in result["deleted_files"]
    assert not old_file.exists()
    assert recent_file.exists()
    assert recent_file.name in result["kept_files"]


def test_daily_projection_keeps_a_file_with_rows_inside_retention(tmp_path) -> None:
    journal = SystemEventJournal(tmp_path)
    journal.start()
    now = datetime(2026, 6, 19, 18, 0, tzinfo=timezone.utc)
    cutoff_day_file = journal.ensure_file_for_date(now.date() - timedelta(days=6))

    result = journal.cleanup(now=now, retention_hours=168)

    assert cutoff_day_file.exists()
    assert cutoff_day_file.name in result["kept_files"]


def test_support_writer_does_not_copy_legacy_files_and_readers_keep_same_day_history(tmp_path, monkeypatch):
    import core.beichen_hub.system_event_journal as module
    stamp = datetime(2026, 11, 9, 4, 0, tzinfo=timezone.utc)
    monkeypatch.setattr(module, "utc_now", lambda: stamp)
    old_file = tmp_path / "system_events_2026-11-09.jsonl"
    old_file.write_text('{"name":"legacy","detail":{"summary":"private history"}}\n', encoding="utf-8")
    retained = tmp_path / "system_events_2026-11-02.jsonl"
    retained.write_text("{}\n", encoding="utf-8")
    unknown = tmp_path / "system_events_20261101.jsonl"
    unknown.write_text("{}\n", encoding="utf-8")
    # The Windows sandbox cannot create hard links. Exercise the guard with
    # the metadata a non-ordinary retained member would report.
    real_lstat = Path.lstat
    def lstat(path):
        value = real_lstat(path)
        if path == retained:
            return SimpleNamespace(st_mode=value.st_mode, st_nlink=2)
        return value
    monkeypatch.setattr(Path, "lstat", lstat)
    legacy_state = {"files": [["2026-11-09", old_file.stat().st_size, old_file.stat().st_ino]],
                    "file_index": 0, "before": old_file.stat().st_size, "filters": {},
                    "after_event_ref": None, "snapshot_end_ref": None}
    journal = SystemEventJournal(tmp_path / "support", read_legacy_parent=True)
    journal.start()
    try:
        assert journal.query(cursor=journal._encode_query_cursor(legacy_state))["records"][0]["name"] == "legacy"
        journal.record_operational_event(name="runtime.started", severity="info",
            source_component="beichen.runtime", payload={"status": "ready"})
        first = journal.query(limit=1)
        assert first["records"][0]["name"] == "runtime.started"
        second = journal.query(cursor=first["next_cursor"])
        assert [row["name"] for row in second["records"]] == ["legacy"]
        assert journal.read(second["records"][0]["event_ref"])["name"] == "legacy"
        assert [row["name"] for row in journal.page()["records"]] == ["runtime.started", "legacy"]
        assert [row["name"] for row in journal.latest()] == ["runtime.started", "legacy"]
        content = (journal.directory / old_file.name).read_text(encoding="utf-8")
        assert "private history" not in content
        assert retained.exists() and unknown.exists()
        assert old_file.exists()
        # No application event is needed for the ordinary retention pass.
        journal.cleanup(now=stamp + timedelta(days=7))
        assert not old_file.exists()
        assert not (journal.directory / old_file.name).exists()
        assert retained.exists() and unknown.exists()
    finally:
        journal.stop()


def test_locked_old_log_does_not_block_new_day_appends(tmp_path, monkeypatch):
    import core.beichen_hub.system_event_journal as module
    stamp = datetime(2026, 11, 9, tzinfo=timezone.utc)
    monkeypatch.setattr(module, "utc_now", lambda: stamp)
    old_file = tmp_path / "system_events_2026-11-01.jsonl"
    old_file.write_text("{}\n", encoding="utf-8")
    real_unlink = Path.unlink
    def unlink(path, *args, **kwargs):
        if path == old_file:
            raise PermissionError("a private local pathname")
        return real_unlink(path, *args, **kwargs)
    monkeypatch.setattr(Path, "unlink", unlink)
    journal = SystemEventJournal(tmp_path)
    journal.start()
    try:
        journal.record_operational_event(name="runtime.started", severity="info",
            source_component="beichen.runtime", payload={})
        assert journal.latest(limit=1)[0]["name"] == "runtime.started"
        health = journal.health()
        assert health["status"] == "degraded" and health["write_failures"] == 0
        assert health["last_retention_error"] == "PermissionError"
        assert old_file.is_file()
    finally:
        journal.stop()


def test_stop_start_waits_for_blocked_cleanup_before_restarting(tmp_path) -> None:
    journal = SystemEventJournal(tmp_path)
    journal.start()
    entered = threading.Event()
    release = threading.Event()
    lock = threading.Lock()
    active = 0
    max_active = 0
    calls = 0

    def cleanup(*, now, retention_hours):
        nonlocal active, max_active, calls
        del now, retention_hours
        with lock:
            calls += 1
            active += 1
            max_active = max(max_active, active)
            first_call = calls == 1
        entered.set()
        try:
            if first_call:
                release.wait()
            return {"deleted_files": [], "kept_files": []}
        finally:
            with lock:
                active -= 1

    journal.cleanup = cleanup  # type: ignore[method-assign]
    maintenance = SystemEventJournalMaintenance(
        journal,
        cleanup_hour=0,
        check_interval_seconds=0.001,
    )
    callbacks = {
        "submit_event": lambda event: None,
        "get_run": lambda run_id: None,
    }
    try:
        maintenance.start(**callbacks)
        assert entered.wait(timeout=2)
        old_thread = maintenance._thread

        maintenance.stop()
        assert old_thread is not None and old_thread.is_alive()
        assert maintenance._thread is old_thread

        maintenance.start(**callbacks)
        assert maintenance._thread is old_thread
        time.sleep(0.05)
        assert max_active == 1

        release.set()
        deadline = time.monotonic() + 2
        restarted_thread = None
        while time.monotonic() < deadline:
            with lock:
                restarted = calls >= 2
            current_thread = maintenance._thread
            if current_thread is not old_thread and current_thread is not None and current_thread.is_alive():
                restarted_thread = current_thread
                with maintenance._lock:
                    maintenance._last_checked_date = None
            if restarted and restarted_thread is not None:
                break
            time.sleep(0.005)
        assert calls >= 2
        current_thread = maintenance._thread
        assert current_thread is not None and current_thread.is_alive()
        assert current_thread is not old_thread
        assert max_active == 1
    finally:
        release.set()
        maintenance.stop()
        journal.stop()
