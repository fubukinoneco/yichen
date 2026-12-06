from __future__ import annotations

import gc
import json
from pathlib import Path

from core.beichen_hub.application import RuntimeHubSettingsStore
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)


def test_notebook_current_working_set_serves_reads_after_write_and_clear(
    tmp_path: Path,
    monkeypatch,
) -> None:
    repository = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    repository.start()
    ref = ThreadLedgerRef("LWT_hot_path", 1)
    repository.ensure_thread_container(
        outbox_id="create-hot-path",
        thread_ref=ref,
        idempotency_key="create-hot-path",
        source_run_id="run-hot-path",
    )
    repository.write_task_current(ref, goal="finish the current work")
    repository.set_active_note_current(
        "temporary_memo",
        content="resume later",
        modified_by="beichen",
    )

    def unexpected_sql(*args, **kwargs):
        del args, kwargs
        raise AssertionError("current working-set read reached SQLite")

    monkeypatch.setattr(repository.database, "read_one", unexpected_sql)
    monkeypatch.setattr(repository.database, "read_all", unexpected_sql)
    monkeypatch.setattr(repository.database, "transaction", unexpected_sql)

    assert repository.list_tasks(ref)[0].goal == "finish the current work"
    assert repository.read_active_notes()[2].content == "resume later"
    snapshot = repository.freeze_context(ref)
    assert len(snapshot.tasks) == 1
    assert snapshot.active_notes[2].content == "resume later"

    monkeypatch.undo()
    assert repository.clear_tasks_current(ref) == 1
    monkeypatch.setattr(repository.database, "read_one", unexpected_sql)
    monkeypatch.setattr(repository.database, "read_all", unexpected_sql)
    monkeypatch.setattr(repository.database, "transaction", unexpected_sql)
    assert repository.list_tasks(ref) == ()
    assert repository.release_ready_revision(ref) == 3
    assert repository.freeze_context(ref).tasks == ()
    monkeypatch.undo()
    repository.stop()


def test_notebook_working_set_restores_once_when_repository_reopens(
    tmp_path: Path,
    monkeypatch,
) -> None:
    path = tmp_path / "notebook.sqlite3"
    ref = ThreadLedgerRef("LWT_reopen", 1)
    first = SQLiteNotebookV3Repository(path)
    first.start()
    first.ensure_thread_container(
        outbox_id="create-reopen",
        thread_ref=ref,
        idempotency_key="create-reopen",
        source_run_id="run-reopen",
    )
    first.write_task_current(ref, goal="persisted goal")
    first.set_active_note_current(
        "temporary_memo",
        content="persisted note",
        modified_by="beichen",
    )
    first.stop()

    reopened = SQLiteNotebookV3Repository(path)
    reopened.start()

    def unexpected_sql(*args, **kwargs):
        del args, kwargs
        raise AssertionError("restored working-set read reached SQLite")

    monkeypatch.setattr(reopened.database, "read_one", unexpected_sql)
    monkeypatch.setattr(reopened.database, "read_all", unexpected_sql)
    monkeypatch.setattr(reopened.database, "transaction", unexpected_sql)
    assert reopened.freeze_context(ref).tasks[0].goal == "persisted goal"
    assert reopened.read_active_notes()[2].content == "persisted note"
    monkeypatch.undo()
    reopened.stop()


def test_runtime_hub_settings_share_live_owner_state_and_reload_explicitly(
    tmp_path: Path,
    monkeypatch,
) -> None:
    path = tmp_path / "hub_settings.json"
    path.write_text(
        json.dumps({"time": {"timezone": "Asia/Shanghai"}}),
        encoding="utf-8",
    )
    original_read_text = Path.read_text
    reads = 0

    def counted_read_text(current: Path, *args, **kwargs):
        nonlocal reads
        if current.resolve() == path.resolve():
            reads += 1
        return original_read_text(current, *args, **kwargs)

    monkeypatch.setattr(Path, "read_text", counted_read_text)
    first = RuntimeHubSettingsStore(path)
    assert reads == 1
    assert first.load_time_settings()["timezone"] == "Asia/Shanghai"
    assert first.load_appearance()["ai_name"] == "北辰中枢"
    assert reads == 1

    peer = RuntimeHubSettingsStore(path)
    assert reads == 1
    first.write_time_settings("Asia/Hong_Kong")
    assert peer.load_time_settings()["timezone"] == "Asia/Hong_Kong"
    assert reads == 1

    path.write_text(
        json.dumps({"time": {"timezone": "UTC"}}),
        encoding="utf-8",
    )
    assert peer.load_time_settings()["timezone"] == "Asia/Hong_Kong"
    peer.reload()
    assert reads == 2
    assert first.load_time_settings()["timezone"] == "UTC"

    del first, peer
    gc.collect()
    reopened = RuntimeHubSettingsStore(path)
    assert reads == 3
    assert reopened.load_time_settings()["timezone"] == "UTC"
