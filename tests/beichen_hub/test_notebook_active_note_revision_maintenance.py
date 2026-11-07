from __future__ import annotations

from datetime import datetime, timedelta, timezone

from core.beichen_hub.maintenance import NotebookActiveNoteRevisionMaintenance
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    NotebookIncrementalBackupService,
    NotebookIncrementalRestoreService,
    SQLiteNotebookV3Repository,
)


def _repository(path) -> SQLiteNotebookV3Repository:
    repository = SQLiteNotebookV3Repository(path)
    repository.start()
    return repository


def test_cleanup_keeps_current_note_and_recent_revision_and_records_one_event(tmp_path) -> None:
    repository = _repository(tmp_path / "source.sqlite3")
    try:
        first = repository.set_active_note(
            "temporary_memo",
            content="Old snapshot",
            expected_revision=0,
            modified_by="test",
        )
        second = repository.set_active_note(
            "temporary_memo",
            content="Current note",
            expected_revision=first.revision,
            modified_by="test",
        )
        now = datetime.now(timezone.utc)
        with repository.database.transaction() as connection:
            connection.execute(
                """
                UPDATE active_note_field_revisions
                SET modified_at = ?
                WHERE field_key = ? AND revision = ?
                """,
                ((now - timedelta(days=8)).isoformat(), "temporary_memo", 1),
            )

        before = repository.current_change_seq()
        result = repository.cleanup_active_note_revisions(now=now)

        assert result["status"] == "completed"
        assert result["deleted_count"] == 1
        remaining = repository.read_active_note_revisions("temporary_memo")
        assert [item["revision"] for item in remaining] == [second.revision]
        current = {item.field_key: item for item in repository.read_active_notes()}
        assert current["temporary_memo"].content == "Current note"
        assert current["temporary_memo"].revision == second.revision

        changes = repository.read_backup_delta(
            after_change_seq=before,
            cutoff_change_seq=repository.current_change_seq(),
        )
        assert len(changes) == 1
        assert changes[0]["table_name"] == "active_note_field_revisions"
        assert changes[0]["operation"] == "cleanup_before"
        assert changes[0]["record_key"] == "retention"
        assert changes[0]["revision"] == 1

        assert repository.cleanup_active_note_revisions(now=now)["status"] == "noop"
        assert repository.current_change_seq() == before + 1
    finally:
        repository.stop()


def test_cleanup_event_replays_through_incremental_backup_restore(tmp_path) -> None:
    source = _repository(tmp_path / "source.sqlite3")
    field = source.set_active_note(
        "temporary_memo",
        content="Keep this current value",
        expected_revision=0,
        modified_by="test",
    )
    modified = datetime.fromisoformat(str(field.modified_at))
    result = source.cleanup_active_note_revisions(now=modified + timedelta(days=8))
    assert result["deleted_count"] == 1
    backup_directory = tmp_path / "backup"
    backup = NotebookIncrementalBackupService(source, backup_directory).run()
    source.stop()

    restored = SQLiteNotebookV3Repository(tmp_path / "restored.sqlite3")
    service = NotebookIncrementalRestoreService(backup_directory)
    receipt = service.restore(
        restored,
        mode="empty",
        expected_chain_sha256=backup["chain_sha256"],
    )
    assert service.restore(
        restored,
        mode="empty",
        expected_chain_sha256=backup["chain_sha256"],
    ) == receipt

    restored.start()
    try:
        assert restored.read_active_note_revisions("temporary_memo") == ()
        current = {item.field_key: item for item in restored.read_active_notes()}
        assert current["temporary_memo"].content == "Keep this current value"
    finally:
        restored.stop()


def test_maintenance_runs_once_at_startup_without_llm_or_formal_organizer(tmp_path) -> None:
    repository = _repository(tmp_path / "source.sqlite3")
    try:
        field = repository.set_active_note(
            "temporary_memo",
            content="Expired inspection snapshot",
            expected_revision=0,
            modified_by="test",
        )
        with repository.database.transaction() as connection:
            connection.execute(
                """
                UPDATE active_note_field_revisions
                SET modified_at = ?
                WHERE field_key = ? AND revision = ?
                """,
                (
                    (datetime.now(timezone.utc) - timedelta(days=8)).isoformat(),
                    "temporary_memo",
                    field.revision,
                ),
            )

        maintenance = NotebookActiveNoteRevisionMaintenance(
            repository,
            check_interval_seconds=60.0,
        )
        maintenance.start(
            submit_event=lambda event: None,  # type: ignore[arg-type]
            get_run=lambda run_id: None,  # type: ignore[arg-type]
        )
        try:
            assert repository.read_active_note_revisions("temporary_memo") == ()
            assert maintenance.health()["last_result"]["deleted_count"] == 1
        finally:
            maintenance.stop()
    finally:
        repository.stop()
