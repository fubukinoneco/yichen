from __future__ import annotations

import sqlite3
import threading
import time

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase


def _source(tmp_path) -> SQLiteDatabase:
    source = SQLiteDatabase(
        tmp_path / "source.db", schema_name="synthetic-custom-notebook",
        supported_schema_version=1, busy_timeout_ms=100,
        schema_sql="""
            CREATE TABLE IF NOT EXISTS schema_meta(key TEXT PRIMARY KEY, value TEXT);
            CREATE TABLE IF NOT EXISTS custom_cognition(
                id INTEGER PRIMARY KEY, unknown_field BLOB, generation INTEGER NOT NULL
            );
            CREATE TRIGGER IF NOT EXISTS custom_guard BEFORE INSERT ON custom_cognition
            WHEN NEW.generation < 0 BEGIN SELECT RAISE(ABORT, 'invalid fixture generation'); END;
        """,
    )
    source.start()
    with source.transaction() as connection:
        connection.executemany(
            "INSERT INTO custom_cognition VALUES (?, ?, ?)",
            ((index, bytes([index % 256]) * 8192, 1) for index in range(128)),
        )
    return source


def test_online_backup_uses_live_owner_and_allows_normal_same_connection_transactions(tmp_path, monkeypatch) -> None:
    source = _source(tmp_path)
    destination = sqlite3.connect(":memory:")
    wrote = threading.Event()
    writer_errors: list[Exception] = []
    scope_checks = 0

    def write_normal_memory() -> None:
        try:
            with source.transaction() as connection:
                connection.execute("UPDATE custom_cognition SET generation = 2")
                connection.execute("INSERT INTO custom_cognition VALUES (128, ?, 2)", (b"ordinary new memory",))
            wrote.set()
        except Exception as error:
            writer_errors.append(error)

    writer = threading.Thread(target=write_normal_memory, daemon=True)

    def current_scope() -> None:
        nonlocal scope_checks
        scope_checks += 1
        if scope_checks == 2:
            writer.start()
            assert wrote.wait(5), "normal source writes must not wait for the complete capture"

    def no_path_reopen(*args, **kwargs):
        raise AssertionError("capture must use the actual live connection, not any reopened path")

    monkeypatch.setattr(sqlite3, "connect", no_path_reopen)
    try:
        evidence = source.online_backup_into(
            destination, maximum_bytes=4_194_304, deadline_seconds=10,
            pages_per_step=1, check_scope=current_scope,
        )
        writer.join(5)
        assert not writer.is_alive() and not writer_errors
        assert source.started and scope_checks > 2
        assert source.read_one("SELECT count(*) AS count FROM custom_cognition")["count"] == 129
        assert destination.execute("SELECT count(*), min(generation), max(generation) FROM custom_cognition").fetchone() == (129, 2, 2)
        assert destination.execute("SELECT unknown_field FROM custom_cognition WHERE id = 2").fetchone()[0] == bytes([2]) * 8192
        assert destination.execute("SELECT sql FROM sqlite_schema WHERE name = 'custom_guard'").fetchone()[0].startswith("CREATE TRIGGER")
        assert destination.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert evidence["source_owner"] == "synthetic-custom-notebook"
        assert evidence["snapshot_bytes"] <= 4_194_304
        assert evidence["cross_store_atomic"] is False
        assert source._last_write_at is not None
        assert source._online_backups == {}
    finally:
        destination.close()
        source.stop()


def test_capture_byte_and_scope_failures_do_not_change_source_or_publish_success(tmp_path) -> None:
    source = _source(tmp_path)
    before_write = source._last_write_at
    destination = sqlite3.connect(":memory:")
    try:
        with pytest.raises(HubRuntimeError) as budget:
            source.online_backup_into(destination, maximum_bytes=4096, deadline_seconds=2, check_scope=lambda: None)
        assert budget.value.code == "xingshi.migration.capture_budget_exceeded"
        checks = 0

        def changed_scope() -> None:
            nonlocal checks
            checks += 1
            if checks > 2:
                raise HubRuntimeError("xingshi.migration.scope_changed", "synthetic changed owner")

        with pytest.raises(HubRuntimeError) as changed:
            source.online_backup_into(
                destination, maximum_bytes=4_194_304, deadline_seconds=2,
                check_scope=changed_scope, pages_per_step=1,
            )
        assert changed.value.code == "xingshi.migration.scope_changed"
        assert source._last_write_at == before_write and source._last_error is None
        assert source._online_backups == {} and source.started
        with source.transaction() as connection:
            connection.execute("INSERT INTO custom_cognition VALUES (129, ?, 3)", (b"normal write after failure",))
    finally:
        destination.close()
        source.stop()


def test_external_writes_restart_capture_but_deadline_terminates_it(tmp_path) -> None:
    source = _source(tmp_path)
    external = sqlite3.connect(source.path, isolation_level=None)
    destination = sqlite3.connect(":memory:")
    writes = 0

    def normal_external_write() -> None:
        nonlocal writes
        external.execute("UPDATE custom_cognition SET generation = generation + 1 WHERE id = 127")
        writes += 1

    started = time.monotonic()
    try:
        with pytest.raises(HubRuntimeError) as timeout:
            source.online_backup_into(
                destination, maximum_bytes=4_194_304, deadline_seconds=0.1,
                check_scope=normal_external_write, pages_per_step=1,
            )
        assert timeout.value.code == "xingshi.migration.capture_timeout"
        assert writes > 2 and time.monotonic() - started < 3
        assert source.read_one("SELECT generation FROM custom_cognition WHERE id = 127")["generation"] == 1 + writes
        assert source.started and source._online_backups == {}
    finally:
        external.close()
        destination.close()
        source.stop()


def test_normal_source_stop_cancels_capture_before_closing_live_connection(tmp_path) -> None:
    source = _source(tmp_path)
    destination = sqlite3.connect(":memory:", check_same_thread=False)
    capture_entered = threading.Event()
    release_step = threading.Event()
    capture_errors: list[Exception] = []
    checks = 0

    def current_scope() -> None:
        nonlocal checks
        checks += 1
        if checks == 2:
            capture_entered.set()
            assert release_step.wait(5)

    def capture() -> None:
        try:
            source.online_backup_into(
                destination, maximum_bytes=4_194_304, deadline_seconds=10,
                check_scope=current_scope, pages_per_step=1,
            )
        except Exception as error:
            capture_errors.append(error)

    reader = threading.Thread(target=capture, daemon=True)
    stopper = threading.Thread(target=source.stop, daemon=True)
    reader.start()
    try:
        assert capture_entered.wait(5)
        stopper.start()
        # Stop cancels, but keeps the actual source handle alive until backup finishes.
        with source._lock:
            assert source._connection is not None
            cancellations = [cancelled for _, cancelled in source._online_backups.values()]
        assert all(cancelled.wait(2) for cancelled in cancellations)
        release_step.set()
        reader.join(5)
        stopper.join(5)
        assert not reader.is_alive() and not stopper.is_alive()
        assert len(capture_errors) == 1 and isinstance(capture_errors[0], HubRuntimeError)
        assert capture_errors[0].code == "xingshi.migration.capture_cancelled"
        assert not source.started and source._online_backups == {}
    finally:
        release_step.set()
        reader.join(5)
        if stopper.ident is not None:
            stopper.join(5)
        destination.close()
        source.stop()
