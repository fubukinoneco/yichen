from __future__ import annotations

import random
import string
import tempfile
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest

from core.beichen_hub import (
    CompositeContextProvider,
    JsonPersonaStateStore,
    PromptManager,
    PromptingConfig,
    TraceCategory,
    TraceRecord,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id, utc_now
from core.beichen_hub.maintenance import SystemEventJournalMaintenance
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig

from .runtime_factories import message_event


@pytest.fixture
def runtime_data_dir(tmp_path: Path):
    with tempfile.TemporaryDirectory(
        prefix="prompt-snapshot-retention-",
        dir=tmp_path,
    ) as raw_directory:
        directory = Path(raw_directory)
        yield directory
    assert not directory.exists()


def _start_evidence(directory: Path) -> RuntimeEvidenceService:
    evidence = RuntimeEvidenceService(
        config=XingshiConfig(data_directory=str(directory))
    )
    evidence.start()
    return evidence


class SnapshotFactory:
    def __init__(self, evidence: RuntimeEvidenceService, directory: Path) -> None:
        self._manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(directory / "persona.json"),
            context_retriever=CompositeContextProvider(()),
            snapshot_repository=evidence.prompt_snapshots,
        )
        self._event = message_event(
            "snapshot:retention-test",
            text="Keep this prompt snapshot for retention testing.",
        )

    def make(
        self,
        *,
        created_at: datetime,
        run_id: str | None = None,
        text: str | None = None,
    ):
        event = (
            self._event
            if text is None
            else message_event(
                f"snapshot:retention:{new_invocation_id()}",
                text=text,
            )
        )
        invocation_id = new_invocation_id()
        frozen = self._manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id or new_run_id(),
            invocation_id=invocation_id,
        )
        snapshot = self._manager.assemble_frozen(
            frozen,
            persist_snapshot=False,
        ).snapshot
        return snapshot.model_copy(update={"created_at": created_at})


def _database_page_stats(evidence: RuntimeEvidenceService) -> tuple[int, int]:
    connection = evidence.trace_database._require_connection()
    page_count = int(connection.execute("PRAGMA page_count").fetchone()[0])
    freelist_count = int(connection.execute("PRAGMA freelist_count").fetchone()[0])
    return page_count, freelist_count


def _raw_snapshot_payload(evidence: RuntimeEvidenceService, snapshot_id: str) -> dict:
    row = evidence.trace_database.read_one(
        "SELECT payload_codec, payload, payload_sha256 FROM prompt_snapshots "
        "WHERE snapshot_id = ?",
        (snapshot_id,),
    )
    assert row is not None
    return evidence.prompt_snapshots._codec.decode(
        codec=row["payload_codec"],
        payload=bytes(row["payload"]),
        sha256=row["payload_sha256"],
    )


def test_same_run_reuses_only_within_the_same_utc_day_and_restores_cold(
    runtime_data_dir: Path,
) -> None:
    evidence = _start_evidence(runtime_data_dir)
    factory = SnapshotFactory(evidence, runtime_data_dir)
    run_id = new_run_id()
    try:
        first = factory.make(
            created_at=datetime(
                2035, 4, 2, 0, 30, tzinfo=timezone(timedelta(hours=9))
            ),
            run_id=run_id,
        )
        same_utc_day = factory.make(
            created_at=datetime(
                2035, 4, 1, 23, 30, tzinfo=timezone(timedelta(hours=8))
            ),
            run_id=run_id,
        )
        next_utc_day = factory.make(
            created_at=datetime(2035, 4, 2, 0, 10, tzinfo=timezone.utc),
            run_id=run_id,
        )

        evidence.prompt_snapshots.save(first)
        evidence.prompt_snapshots.save(same_utc_day)
        same_day_payload = _raw_snapshot_payload(
            evidence, str(same_utc_day.snapshot_id)
        )
        assert any(
            item is not None
            and item["source_snapshot_id"] == str(first.snapshot_id)
            for item in same_day_payload["message_references"]
        )

        evidence.prompt_snapshots.save(next_utc_day)
        next_day_payload = _raw_snapshot_payload(
            evidence, str(next_utc_day.snapshot_id)
        )
        assert "message_references" not in next_day_payload
        assert "capability_catalog_reference" not in next_day_payload
        assert all(item is not None for item in next_day_payload["messages"])
    finally:
        evidence.stop()

    restarted = _start_evidence(runtime_data_dir)
    try:
        assert restarted.prompt_snapshots.get(first.snapshot_id) == first
        assert restarted.prompt_snapshots.get(same_utc_day.snapshot_id) == same_utc_day
        assert restarted.prompt_snapshots.get(next_utc_day.snapshot_id) == next_utc_day
    finally:
        restarted.stop()


def test_cleanup_obeys_seven_day_boundary_and_deletes_only_snapshot_projection(
    runtime_data_dir: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    evidence = _start_evidence(runtime_data_dir)
    factory = SnapshotFactory(evidence, runtime_data_dir)
    now = datetime(2040, 6, 19, 12, tzinfo=timezone.utc)
    cutoff = (now - timedelta(days=6)).replace(
        hour=0, minute=0, second=0, microsecond=0
    )
    expired = factory.make(created_at=cutoff - timedelta(microseconds=1))
    boundary = factory.make(created_at=cutoff)
    current = factory.make(created_at=now)
    try:
        for snapshot in (expired, boundary, current):
            evidence.prompt_snapshots.save(snapshot)

        old_saved_trace = evidence.trace_database.read_one(
            "SELECT trace_record_id FROM trace_records "
            "WHERE snapshot_id = ? AND category = ? "
            "AND name = 'prompt.snapshot.saved'",
            (expired.snapshot_id, TraceCategory.PROMPT_SNAPSHOT.value),
        )
        assert old_saved_trace is not None

        unrelated_prompt_trace = TraceRecord(
            category=TraceCategory.PROMPT_SNAPSHOT,
            name="prompt.snapshot.inspected",
            source_component="retention-test",
            snapshot_id=expired.snapshot_id,
            occurred_at=expired.created_at,
            payload={"preserve": "other prompt trace"},
        )
        unrelated_runtime_trace = TraceRecord(
            category=TraceCategory.RUNTIME_EVENT,
            name="formal.business.change",
            source_component="retention-test",
            snapshot_id=expired.snapshot_id,
            occurred_at=expired.created_at,
            payload={"preserve": "business/runtime evidence"},
        )
        evidence.trace_repository.save(unrelated_prompt_trace)
        evidence.trace_repository.save(unrelated_runtime_trace)

        connection = evidence.trace_database._require_connection()
        statements: list[str] = []
        connection.set_trace_callback(statements.append)

        def unexpected_codec_work(*_args, **_kwargs):
            raise AssertionError("snapshot cleanup must not encode or decode payloads")

        import core.beichen_hub.xingshi_graph.codec as codec_module

        monkeypatch.setattr(evidence.prompt_snapshots._codec, "encode", unexpected_codec_work)
        monkeypatch.setattr(evidence.prompt_snapshots._codec, "decode", unexpected_codec_work)
        monkeypatch.setattr(codec_module.hashlib, "sha256", unexpected_codec_work)
        try:
            result = evidence.prompt_snapshots.cleanup(retention_days=7, now=now)
        finally:
            connection.set_trace_callback(None)

        assert result["deleted_snapshots"] == 1
        assert result["deleted_notifications"] == 1
        assert result["cutoff_utc"] == cutoff.isoformat()
        assert evidence.trace_database.read_one(
            "SELECT 1 FROM prompt_snapshots WHERE snapshot_id = ?",
            (expired.snapshot_id,),
        ) is None
        assert evidence.trace_database.read_one(
            "SELECT 1 FROM prompt_snapshots WHERE snapshot_id = ?",
            (boundary.snapshot_id,),
        ) is not None
        assert evidence.trace_database.read_one(
            "SELECT 1 FROM prompt_snapshots WHERE snapshot_id = ?",
            (current.snapshot_id,),
        ) is not None
        assert evidence.trace_database.read_one(
            "SELECT 1 FROM trace_records WHERE trace_record_id = ?",
            (old_saved_trace["trace_record_id"],),
        ) is None
        for trace in (unrelated_prompt_trace, unrelated_runtime_trace):
            assert evidence.trace_database.read_one(
                "SELECT 1 FROM trace_records WHERE trace_record_id = ?",
                (trace.trace_record_id,),
            ) is not None

        # SQLite repeats the outer DELETE trace callback while its metadata-only
        # retention-gap trigger runs; distinct deletion targets remain unchanged.
        deletes = sorted({
            statement.strip().lower()
            for statement in statements
            if statement.lstrip().lower().startswith("delete")
        })
        assert len(deletes) == 2
        assert evidence.trace_database.read_one(
            "SELECT count(*) FROM trace_record_gaps WHERE run_id=? AND category='prompt_snapshot'",
            (expired.run_id,),
        )[0] == 1
        assert any(statement.startswith("delete from trace_records") for statement in deletes)
        assert any(statement.startswith("delete from prompt_snapshots") for statement in deletes)
        assert all(
            "notebook" not in statement and "business" not in statement
            for statement in deletes
        )

        plans = [
            connection.execute(f"EXPLAIN QUERY PLAN {statement}").fetchall()
            for statement in deletes
        ]
        details = " ".join(str(row[3]).lower() for plan in plans for row in plan)
        assert "search prompt_snapshots" in details
        assert "search trace_records" in details
        assert "prompt_snapshots using" in details
        assert "trace_records using" in details
        assert "scan prompt_snapshots" not in details
        assert "scan trace_records" not in details
    finally:
        evidence.stop()


def test_cleanup_evicts_expired_reuse_cache_before_the_next_save(
    runtime_data_dir: Path,
) -> None:
    evidence = _start_evidence(runtime_data_dir)
    factory = SnapshotFactory(evidence, runtime_data_dir)
    now = datetime(2040, 8, 10, 12, tzinfo=timezone.utc)
    run_id = new_run_id()
    expired = factory.make(created_at=now - timedelta(days=8), run_id=run_id)
    try:
        evidence.prompt_snapshots.save(expired)
        result = evidence.prompt_snapshots.cleanup(retention_days=7, now=now)
        assert result["deleted_snapshots"] == 1

        successor = factory.make(created_at=now, run_id=run_id)
        evidence.prompt_snapshots.save(successor)
        payload = _raw_snapshot_payload(evidence, str(successor.snapshot_id))
        assert "message_references" not in payload
        assert "capability_catalog_reference" not in payload
        assert all(item is not None for item in payload["messages"])
    finally:
        evidence.stop()


def test_runtime_start_and_daily_run_once_trigger_snapshot_cleanup(
    runtime_data_dir: Path,
) -> None:
    evidence = _start_evidence(runtime_data_dir)
    try:
        factory = SnapshotFactory(evidence, runtime_data_dir)
        first_expired = factory.make(created_at=utc_now() - timedelta(days=30))
        evidence.prompt_snapshots.save(first_expired)
    finally:
        evidence.stop()

    restarted = _start_evidence(runtime_data_dir)
    try:
        with pytest.raises(KeyError):
            restarted.prompt_snapshots.get(first_expired.snapshot_id)

        daily_expired = SnapshotFactory(restarted, runtime_data_dir).make(
            created_at=utc_now() - timedelta(days=30)
        )
        restarted.prompt_snapshots.save(daily_expired)
        maintenance = SystemEventJournalMaintenance(
            restarted.system_event_journal,
            prompt_snapshots=restarted.prompt_snapshots,
            prompt_snapshot_retention_days=7,
        )
        result = maintenance.run_once(now=utc_now())
        assert result["prompt_snapshots"]["deleted_snapshots"] == 1
        with pytest.raises(KeyError):
            restarted.prompt_snapshots.get(daily_expired.snapshot_id)
    finally:
        restarted.stop()


def test_thirty_daily_saves_stabilize_at_today_and_six_previous_days(
    runtime_data_dir: Path,
) -> None:
    evidence = _start_evidence(runtime_data_dir)
    factory = SnapshotFactory(evidence, runtime_data_dir)
    maintenance = SystemEventJournalMaintenance(
        evidence.system_event_journal,
        prompt_snapshots=evidence.prompt_snapshots,
        prompt_snapshot_retention_days=7,
    )
    first_day = datetime(2042, 1, 1, tzinfo=timezone.utc)
    daily_counts: list[tuple[int, int]] = []
    daily_pages: list[tuple[int, int, int, int, int, int]] = []
    payload_characters = 16_000
    text_alphabet = string.ascii_letters + string.digits
    try:
        for day_index in range(30):
            day = first_day + timedelta(days=day_index)
            page_count_before, free_before = _database_page_stats(evidence)
            snapshot = factory.make(
                created_at=day.replace(hour=12),
                text="".join(
                    random.Random(day_index).choices(
                        text_alphabet,
                        k=payload_characters,
                    )
                ),
            )
            evidence.prompt_snapshots.save(snapshot)
            page_count_after_save, free_after_save = _database_page_stats(evidence)
            result = maintenance.run_once(now=day.replace(hour=18))
            assert result["prompt_snapshots"]["deleted_snapshots"] == int(
                day_index >= 7
            )
            page_count_after_cleanup, free_after_cleanup = _database_page_stats(
                evidence
            )
            daily_pages.append(
                (
                    page_count_before,
                    free_before,
                    page_count_after_save,
                    free_after_save,
                    page_count_after_cleanup,
                    free_after_cleanup,
                )
            )

            snapshot_count = int(
                evidence.trace_database.read_one(
                    "SELECT COUNT(*) AS n FROM prompt_snapshots"
                )["n"]
            )
            trace_count = int(
                evidence.trace_database.read_one(
                    "SELECT COUNT(*) AS n FROM trace_records "
                    "WHERE category = ? AND name = 'prompt.snapshot.saved'",
                    (TraceCategory.PROMPT_SNAPSHOT.value,),
                )["n"]
            )
            daily_counts.append((snapshot_count, trace_count))

        expected = list(range(1, 8)) + [7] * 23
        assert [snapshots for snapshots, _ in daily_counts] == expected
        assert [traces for _, traces in daily_counts] == expected
        assert daily_counts[-1] == (7, 7)
        deleted_pages = daily_pages[8][5]
        next_save_free_pages = daily_pages[9][3]
        assert deleted_pages > 0, daily_pages
        assert next_save_free_pages < deleted_pages, daily_pages
        final_database_bytes = evidence.trace_database.path.stat().st_size
        final_wal_path = Path(f"{evidence.trace_database.path}-wal")
        final_wal_bytes = final_wal_path.stat().st_size if final_wal_path.exists() else 0
        print(
            "30-day prompt snapshot storage: "
            f"saves=30, retained_rows={daily_counts[0][0]}->{daily_counts[-1][0]}, "
            "page_count(day9 before/save/cleanup, day10 save)="
            f"{daily_pages[8][0]}/{daily_pages[8][2]}/"
            f"{daily_pages[8][4]}/{daily_pages[9][2]}, "
            f"freelist(after delete/after next save)="
            f"{deleted_pages}/{next_save_free_pages}, "
            f"db/wal bytes={final_database_bytes}/{final_wal_bytes}"
        )
        retained = evidence.trace_database.read_all(
            "SELECT created_at FROM prompt_snapshots ORDER BY created_at"
        )
        assert len(retained) == 7
        assert retained[0]["created_at"].startswith("2042-01-24T")
        assert retained[-1]["created_at"].startswith("2042-01-30T")
    finally:
        evidence.stop()
