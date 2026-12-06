from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.beichen_hub.xingshi_graph import notebook_v3
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)


def test_active_note_serializes_and_hashes_once_and_skips_identical_write(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repository = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    repository.start()
    counts = {"canonical_calls": 0, "canonical_bytes": 0, "sha_calls": 0}
    original_canonical = notebook_v3._canonical_json
    original_sha256 = notebook_v3.hashlib.sha256

    def count_canonical(value):
        encoded = original_canonical(value)
        counts["canonical_calls"] += 1
        counts["canonical_bytes"] += len(encoded.encode("utf-8"))
        return encoded

    def count_sha256(data=b"", *args, **kwargs):
        counts["sha_calls"] += 1
        return original_sha256(data, *args, **kwargs)

    try:
        monkeypatch.setattr(notebook_v3, "_canonical_json", count_canonical)
        monkeypatch.setattr(notebook_v3.hashlib, "sha256", count_sha256)
        updated = repository.set_active_note_current(
            "temporary_memo", content="x" * 6_000, modified_by="beichen"
        )
        serialized_note = original_canonical(
            {
                "field_key": updated.field_key,
                "revision": updated.revision,
                "content": updated.content,
                "reason": updated.reason,
                "expression_scope": list(updated.expression_scope),
                "modified_at": updated.modified_at,
                "modified_by": updated.modified_by,
            }
        )
        assert counts == {
            "canonical_calls": 1,
            "canonical_bytes": len(serialized_note.encode("utf-8")),
            "sha_calls": 1,
        }

        change_seq = repository.current_change_seq()
        revision = repository.database.read_one(
            """
            SELECT content_sha256 FROM active_note_field_revisions
            WHERE field_key = ? AND revision = ?
            """,
            (updated.field_key, updated.revision),
        )
        change = repository.read_backup_delta(
            after_change_seq=change_seq - 1, cutoff_change_seq=change_seq
        )[0]
        assert revision["content_sha256"] == change["payload_sha256"]
        assert json.loads(change["payload_json"])["content"] == updated.content

        counts.update(canonical_calls=0, canonical_bytes=0, sha_calls=0)
        assert repository.set_active_note(
            "temporary_memo",
            content=updated.content,
            expected_revision=updated.revision,
            modified_by="beichen",
        ) is updated
        assert counts == {"canonical_calls": 0, "canonical_bytes": 0, "sha_calls": 0}

        counts.update(canonical_calls=0, canonical_bytes=0, sha_calls=0)
        before_revisions = repository.database.read_one(
            "SELECT COUNT(*) AS count FROM active_note_field_revisions WHERE field_key = ?",
            (updated.field_key,),
        )["count"]
        original_transaction = repository.database.transaction

        def unexpected_transaction():
            raise AssertionError("identical active-note update opened a transaction")

        monkeypatch.setattr(repository.database, "transaction", unexpected_transaction)
        unchanged = repository.set_active_note_current_with_outcome(
            "temporary_memo", content=updated.content, modified_by="beichen"
        )
        assert unchanged.disposition == "unchanged"
        assert unchanged.field is updated
        assert repository.set_active_note_current(
            "temporary_memo", content=updated.content, modified_by="beichen"
        ) is updated
        monkeypatch.setattr(repository.database, "transaction", original_transaction)

        assert counts == {"canonical_calls": 0, "canonical_bytes": 0, "sha_calls": 0}
        assert repository.current_change_seq() == change_seq
        after_revisions = repository.database.read_one(
            "SELECT COUNT(*) AS count FROM active_note_field_revisions WHERE field_key = ?",
            (updated.field_key,),
        )["count"]
        assert after_revisions == before_revisions

        attributed = repository.set_active_note_current_with_outcome(
            "temporary_memo", content=updated.content, modified_by="human"
        )
        assert attributed.disposition == "updated"
        assert attributed.field.revision == updated.revision + 1
        assert attributed.field.modified_by == "human"
    finally:
        repository.stop()


def test_identical_ledger_update_skips_revision_change_log_and_serialization(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    repository = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    repository.start()
    ref = ThreadLedgerRef("LWT_write_dedup", 1)
    repository.ensure_thread_container(
        outbox_id="dedup-container",
        thread_ref=ref,
        idempotency_key="dedup-container",
        source_run_id="dedup-run",
    )
    created = repository.write_task_current_with_outcome(
        ref,
        goal="measure stable ledger writes",
        current_activity_and_progress="x" * 6_000,
        confirmed_evidence=("evidence",),
        operations_and_results=("operation",),
        next_step="continue",
    )
    assert created.disposition == "created"
    task = created.task
    seq_before = repository.current_change_seq()
    container_revision_before = repository.freeze_context(ref).container_revision
    counts = {"canonical_calls": 0, "sha_calls": 0}
    original_canonical = notebook_v3._canonical_json
    original_sha256 = notebook_v3.hashlib.sha256

    def count_canonical(value):
        counts["canonical_calls"] += 1
        return original_canonical(value)

    def count_sha256(data=b"", *args, **kwargs):
        counts["sha_calls"] += 1
        return original_sha256(data, *args, **kwargs)

    try:
        with monkeypatch.context() as scoped:
            scoped.setattr(notebook_v3, "_canonical_json", count_canonical)
            scoped.setattr(notebook_v3.hashlib, "sha256", count_sha256)

            def unexpected_transaction():
                raise AssertionError("identical ledger update opened a transaction")

            scoped.setattr(repository.database, "transaction", unexpected_transaction)
            unchanged = repository.write_task_current_with_outcome(
                ref,
                ledger_task_id=task.ledger_task_id,
                goal=f"  {task.goal}  ",
                current_activity_and_progress=task.current_activity_and_progress,
                confirmed_evidence=task.confirmed_evidence,
                operations_and_results=task.operations_and_results,
                next_step=task.next_step,
                waiting_or_blockers=task.waiting_or_blockers,
                source_path_ref=task.source_path_ref,
                visibility=task.visibility,
            )
            assert repository.write_task_current(ref, next_step=task.next_step) is task
        assert unchanged.disposition == "unchanged"
        assert unchanged.task is task
        assert counts == {"canonical_calls": 0, "sha_calls": 0}
        assert repository.current_change_seq() == seq_before
        assert repository.freeze_context(ref).container_revision == container_revision_before
        assert repository.get_task(ref, task.ledger_task_id).revision == task.revision
        assert repository.update_task(
            ref, task.ledger_task_id, expected_revision=task.revision
        ) is task
        assert repository.current_change_seq() == seq_before
    finally:
        repository.stop()


def test_explicit_revision_noop_still_detects_another_repository_write(
    tmp_path: Path,
) -> None:
    path = tmp_path / "notebook.sqlite3"
    first = SQLiteNotebookV3Repository(path)
    second = SQLiteNotebookV3Repository(path)
    first.start()
    ref = ThreadLedgerRef("LWT_write_conflict", 1)
    first.ensure_thread_container(
        outbox_id="conflict-container",
        thread_ref=ref,
        idempotency_key="conflict-container",
        source_run_id="conflict-run",
    )
    task = first.write_task_current(ref, goal="conflict task")
    second.start()
    try:
        first.update_task_current(
            ref, task.ledger_task_id, current_activity_and_progress="changed elsewhere"
        )
        first.set_active_note_current(
            "temporary_memo", content="changed elsewhere", modified_by="first"
        )

        with pytest.raises(RuntimeError, match="notebook.thread_ledger_revision_conflict"):
            second.update_task(ref, task.ledger_task_id, expected_revision=task.revision)
        with pytest.raises(RuntimeError, match="notebook.active_note_revision_conflict"):
            second.set_active_note(
                "temporary_memo",
                content="",
                expected_revision=0,
                modified_by="system",
            )
    finally:
        second.stop()
        first.stop()
