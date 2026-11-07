import json
import threading
import time
import pytest
from datetime import datetime, timedelta, timezone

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
        assert rows[0]["payload_keys"] == ["value"]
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
    assert row["detail"] == {
        "status": "failed",
        "token": "[redacted]",
        "nested": {"prompt_text": "[redacted]", "count": 2},
    }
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
