from __future__ import annotations

import sqlite3
import threading

import pytest

from core.beichen_hub.experience_journal import ExperienceLifecycleStatus

from .test_experience_journal_lifecycle import _request, _service


def test_actual_m01_owner_online_capture_keeps_live_append_and_captured_sequence_consistent(tmp_path) -> None:
    journal = _service(tmp_path, compression_threshold_bytes=1_048_576)
    journal.start()
    destination = sqlite3.connect(":memory:")
    try:
        for index in range(32):
            journal.append(_request(f"history-{index}", "synthetic historical memory" * 400))
        with journal._database.transaction() as connection:
            connection.execute("ALTER TABLE experience_entries ADD COLUMN custom_chain_marker TEXT")
            connection.execute("UPDATE experience_entries SET custom_chain_marker='custom cognitive lineage'")
        wrote = threading.Event()
        errors = []

        def normal_append() -> None:
            try:
                journal.append(_request("ordinary-live-input", "normal M01 input continues"))
                wrote.set()
            except Exception as error:
                errors.append(error)

        worker = threading.Thread(target=normal_append, daemon=True)
        checks = 0

        def check_scope() -> None:
            nonlocal checks
            checks += 1
            if checks == 2:
                worker.start()
                assert wrote.wait(5), "M01 normal append must not wait for the full capture"

        receipt = journal.migration_online_backup_into(destination,
            maximum_bytes=4_194_304, deadline_seconds=10, check_scope=check_scope)
        worker.join(5)
        assert not worker.is_alive() and not errors
        assert journal.status == ExperienceLifecycleStatus.READY and journal._active_operations == 0
        assert destination.execute("SELECT count(*),min(sequence),max(sequence) FROM experience_entries").fetchone() == (33, 1, 33)
        assert destination.execute("SELECT count(*) FROM experience_entries WHERE custom_chain_marker='custom cognitive lineage'").fetchone() == (32,)
        assert destination.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert receipt["source_owner"] == "experience_journal" and receipt["cross_store_atomic"] is False
        journal.append(_request("after-capture", "source is still the ordinary owner"))
        assert journal.repository.high_watermark() == 34
    finally:
        destination.close()
        journal.stop()


def test_destination_corruption_error_does_not_reclassify_live_m01_source_as_repair_required(tmp_path, monkeypatch) -> None:
    journal = _service(tmp_path)
    journal.start()
    destination = sqlite3.connect(":memory:")
    try:
        def failed_destination(*args, **kwargs):
            error = sqlite3.DatabaseError("synthetic destination corruption")
            error.sqlite_errorcode = sqlite3.SQLITE_CORRUPT
            raise error

        monkeypatch.setattr(journal._database, "online_backup_into", failed_destination)
        with pytest.raises(sqlite3.DatabaseError, match="destination corruption"):
            journal.migration_online_backup_into(destination,
                maximum_bytes=4_194_304, deadline_seconds=10, check_scope=lambda: None)
        assert journal.status == ExperienceLifecycleStatus.READY and journal._active_operations == 0
        journal.append(_request("normal-input-after-target-failure"))
        assert journal.repository.high_watermark() == 1
    finally:
        destination.close()
        journal.stop()
