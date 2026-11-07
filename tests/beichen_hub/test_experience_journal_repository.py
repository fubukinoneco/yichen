from __future__ import annotations

import sqlite3
import hashlib
import json
import zlib
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from pathlib import Path

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.experience_journal import (
    EvidenceDurability,
    ExperienceAppendRequest,
    ExperienceAppendStatus,
    ExperienceBatchStatus,
    ExperienceConflict,
    ExperienceContent,
    ExperienceDamageDescriptor,
    ExperienceEntry,
    ExperienceEntryEnvelope,
    ExperienceEvidenceReference,
    ExperienceIntegrityState,
    ExperienceJournalConfig,
    ExperienceJournalService,
    ExperienceObjectReference,
    ExperienceProvenance,
    ExperienceReceipt,
)
from core.beichen_hub.experience_journal.errors import (
    HUB_EXPERIENCE_CORRUPTED,
    HUB_EXPERIENCE_IMPORT_INVALID,
    HUB_EXPERIENCE_PAYLOAD_TOO_LARGE,
)


def _service(tmp_path: Path, **overrides: object) -> ExperienceJournalService:
    return ExperienceJournalService(
        config=ExperienceJournalConfig(
            data_directory=str(tmp_path),
            full_integrity_interval_seconds=24 * 60 * 60,
            **overrides,
        )
    )


def _reference(
    *,
    owner_module: str = "tests.correlation",
    reference_kind: str = "run",
    reference_id: str = "run-1",
    version_id: str | None = None,
) -> ExperienceObjectReference:
    return ExperienceObjectReference(
        owner_module=owner_module,
        reference_kind=reference_kind,
        reference_id=reference_id,
        version_id=version_id,
    )


def _request(
    key: str,
    text: str = "hello",
    *,
    producer_id: str = "tests.repository",
    generation: int | None = None,
    correlation_references: tuple[ExperienceObjectReference, ...] = (),
    diagnostic_reference: ExperienceObjectReference | None = None,
    envelope: ExperienceEntryEnvelope | None = None,
) -> ExperienceAppendRequest:
    return ExperienceAppendRequest(
        producer_id=producer_id,
        idempotency_key=key,
        producer_runtime_generation=generation,
        diagnostic_reference=diagnostic_reference,
        envelope=envelope
        or ExperienceEntryEnvelope(
            kind="perception.message",
            correlation_references=correlation_references,
            content=ExperienceContent(inline_snapshot={"text": text}),
        ),
    )


def test_new_reconstruction_bounds_corrupt_compressed_output_before_allocation(tmp_path, monkeypatch):
    service = _service(tmp_path, compression_threshold_bytes=1024)
    service.start()
    try:
        receipt = service.append(_request("bounded-zlib", "x" * 50000))
        row = service._database.read_one("SELECT * FROM experience_entries WHERE entry_id = ?", (receipt.entry_id,))
        assert row["payload_codec"] == "json+zlib"
        with service._database.transaction() as connection:
            connection.execute("UPDATE experience_entries SET payload_bytes = 32 WHERE entry_id = ?", (receipt.entry_id,))
        original = zlib.decompressobj
        limits = []

        class BoundedDecoder:
            def __init__(self):
                self.inner = original()

            def decompress(self, data, max_length=0):
                limits.append(max_length)
                assert max_length == 33
                return self.inner.decompress(data, max_length)

            def __getattr__(self, name):
                return getattr(self.inner, name)

        monkeypatch.setattr(zlib, "decompressobj", BoundedDecoder)
        assert isinstance(service.get(receipt.entry_id), ExperienceDamageDescriptor)
        assert limits == [33]
    finally:
        service.stop()


def test_segmented_reconstruction_refuses_chunks_exceeding_declared_total(tmp_path):
    service = _service(tmp_path, max_inline_payload_bytes=4096)
    service.start()
    try:
        receipt = service.append(_request("bounded-parts", "x" * 50000))
        row = service._database.read_one("SELECT * FROM experience_entries WHERE entry_id = ?", (receipt.entry_id,))
        manifest = json.loads(bytes(row["payload"]))
        manifest["total_bytes"] -= 4096
        with service._database.transaction() as connection:
            connection.execute("UPDATE experience_entries SET payload_bytes = ?, payload = ? WHERE entry_id = ?", (manifest["total_bytes"], json.dumps(manifest, separators=(",", ":")).encode(), receipt.entry_id))
        assert isinstance(service.get(receipt.entry_id), ExperienceDamageDescriptor)
        assert service.repository.high_watermark() == receipt.sequence
    finally:
        service.stop()


def test_new_and_duplicate_reuse_receipt_across_runtime_generation(
    tmp_path: Path,
) -> None:
    first = _service(tmp_path)
    first.start()
    try:
        committed = first.append(_request("cross-generation", "same", generation=1))
        assert isinstance(committed, ExperienceReceipt)
        assert committed.status == ExperienceAppendStatus.COMMITTED
    finally:
        first.stop()

    second = _service(tmp_path)
    second.start()
    try:
        duplicate = second.append(
            _request("cross-generation", "same", generation=2)
        )
        assert isinstance(duplicate, ExperienceReceipt)
        assert duplicate.status == ExperienceAppendStatus.DUPLICATE
        assert duplicate.entry_id == committed.entry_id
        assert duplicate.sequence == committed.sequence
        assert duplicate.content_hash == committed.content_hash

        entry = second.get(committed.entry_id)
        assert isinstance(entry, ExperienceEntry)
        assert entry.producer_runtime_generation == 1
        assert second.repository.high_watermark() == committed.sequence
    finally:
        second.stop()


def test_conflict_audit_is_durable_and_deduplicated_by_attempted_hash(
    tmp_path: Path,
) -> None:
    diagnostic = _reference(
        owner_module="tests.repository",
        reference_kind="audit.attempt",
        reference_id="attempt-1",
    )
    service = _service(tmp_path)
    service.start()
    try:
        original = service.append(_request("conflict", "original", generation=1))
        assert isinstance(original, ExperienceReceipt)

        conflict = service.append(
            _request(
                "conflict",
                "changed",
                generation=2,
                diagnostic_reference=diagnostic,
            )
        )
        assert isinstance(conflict, ExperienceConflict)
        assert conflict.original_entry_id == original.entry_id
        assert conflict.original_content_hash == original.content_hash
        assert conflict.attempted_content_hash != original.content_hash
        assert conflict.producer_runtime_generation == 2
        assert conflict.diagnostic_reference == diagnostic
        assert service.repository.high_watermark() == original.sequence

        repeated = service.append(
            _request(
                "conflict",
                "changed",
                generation=3,
                diagnostic_reference=diagnostic,
            )
        )
        assert isinstance(repeated, ExperienceConflict)
        assert repeated.conflict_id == conflict.conflict_id
        assert len(service.list_conflicts()) == 1
    finally:
        service.stop()

    restarted = _service(tmp_path)
    restarted.start()
    try:
        durable = restarted.get_conflict(conflict.conflict_id)
        assert durable == conflict
        assert restarted.repository.high_watermark() == original.sequence
        assert restarted.page().items[0].entry_id == original.entry_id
    finally:
        restarted.stop()


def test_conflicting_batch_aborts_all_new_entries_but_durably_audits_conflict(
    tmp_path: Path,
) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        original = service.append(_request("batch-existing", "original"))
        assert isinstance(original, ExperienceReceipt)

        batch = service.append_batch(
            (
                _request("batch-existing", "changed", generation=2),
                _request("batch-new", "must-not-commit", generation=2),
            )
        )
        assert batch.status == ExperienceBatchStatus.ABORTED_CONFLICT
        assert batch.receipts == ()
        assert len(batch.conflicts) == 1
        assert batch.conflicts[0].original_entry_id == original.entry_id
        assert service.find_receipt(
            producer_id="tests.repository",
            idempotency_key="batch-new",
        ) is None
        assert service.repository.high_watermark() == original.sequence
        assert len(service.page().items) == 1
        assert len(service.list_conflicts()) == 1
    finally:
        service.stop()


def test_evidence_reference_roundtrips_without_inline_payload(tmp_path: Path) -> None:
    evidence = ExperienceEvidenceReference(
        owner_module="tests.evidence",
        evidence_id="artifact-1",
        content_sha256="a" * 64,
        byte_size=128,
        media_type="application/octet-stream",
        durability=EvidenceDurability.JOURNAL_LIFETIME,
        reader_capability="tests.reader",
        locator="opaque-artifact-1",
    )
    service = _service(tmp_path)
    service.start()
    try:
        result = service.append(
            _request(
                "evidence-only",
                envelope=ExperienceEntryEnvelope(
                    kind="action.tool_result",
                    content=ExperienceContent(evidence_references=(evidence,)),
                ),
            )
        )
        assert isinstance(result, ExperienceReceipt)
        entry = service.get(result.entry_id)
        assert isinstance(entry, ExperienceEntry)
        assert entry.envelope.content.inline_snapshot is None
        assert entry.envelope.content.evidence_references == (evidence,)
    finally:
        service.stop()


def test_correlation_page_cursor_handles_sequence_gap_without_reuse(
    tmp_path: Path,
) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        correlation = _reference(version_id="v1")
        for index in range(5):
            references = (correlation,) if index in {0, 2, 4} else ()
            result = service.append(
                _request(
                    f"page-{index}",
                    str(index),
                    correlation_references=references,
                )
            )
            assert isinstance(result, ExperienceReceipt)
            assert result.sequence == index + 1

        # Seed a missing sequence as a storage fixture; production exposes no delete API.
        with service._database.transaction() as connection:
            connection.execute(
                "DELETE FROM experience_entries WHERE sequence = ?",
                (2,),
            )

        later = service.append(_request("page-later", "later"))
        assert isinstance(later, ExperienceReceipt)
        assert later.sequence == 6

        first = service.page(limit=2)
        second = service.page(cursor=first.next_cursor, limit=2)
        third = service.page(cursor=second.next_cursor, limit=2)
        assert [item.sequence for item in first.items] == [1, 3]
        assert first.has_more is True
        assert first.next_cursor == 3
        assert first.high_watermark == 6
        assert [item.sequence for item in second.items] == [4, 5]
        assert second.has_more is True
        assert second.next_cursor == 5
        assert [item.sequence for item in third.items] == [6]
        assert third.has_more is False
        assert third.next_cursor == 6

        correlated = service.page_by_correlation(correlation, limit=2)
        correlated_tail = service.page_by_correlation(
            correlation,
            cursor=correlated.next_cursor,
            limit=2,
        )
        assert [item.sequence for item in correlated.items] == [1, 3]
        assert correlated.has_more is True
        assert [item.sequence for item in correlated_tail.items] == [5]
        assert correlated_tail.has_more is False
    finally:
        service.stop()


def test_read_does_not_rehash_or_renormalize_accepted_entries(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        receipt = service.append(_request("read-without-hashing"))
        assert isinstance(receipt, ExperienceReceipt)

        def unexpected_hash(*_args, **_kwargs):
            raise AssertionError("reading stored M01 must not rehash its content")

        monkeypatch.setattr("hashlib.sha256", unexpected_hash)
        entry = service.get(receipt.entry_id)
        assert entry.entry_id == receipt.entry_id
        assert entry.content_hash == receipt.content_hash
        assert service.page().items[0] == entry
    finally:
        service.stop()


def test_corrupted_payload_is_returned_as_damage_descriptor(tmp_path: Path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        committed = service.append(_request("damage"))
        assert isinstance(committed, ExperienceReceipt)
        database = service.database_path
    finally:
        service.stop()

    connection = sqlite3.connect(database)
    try:
        connection.execute(
            "UPDATE experience_entries SET payload = ? WHERE entry_id = ?",
            (b"not-json", committed.entry_id),
        )
        connection.commit()
    finally:
        connection.close()

    restarted = _service(tmp_path)
    restarted.start()
    try:
        item = restarted.get(committed.entry_id)
        assert isinstance(item, ExperienceDamageDescriptor)
        assert item.entry_id == committed.entry_id
        assert item.sequence == committed.sequence
        assert item.expected_payload_hash is not None
        assert item.observed_payload_hash != item.expected_payload_hash
        assert item.payload_bytes == len(b"not-json")
        assert item.error_code == HUB_EXPERIENCE_CORRUPTED
        assert isinstance(restarted.page().items[0], ExperienceDamageDescriptor)
    finally:
        restarted.stop()


def test_logical_payload_over_limit_is_rejected_without_a_canonical_entry(
    tmp_path: Path,
) -> None:
    service = _service(
        tmp_path,
        compression_threshold_bytes=0,
        max_inline_payload_bytes=4096,
        max_logical_payload_bytes=8192,
    )
    service.start()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            service.append(
                _request("too-large", "x" * 12_000),
            )
        assert captured.value.code == HUB_EXPERIENCE_PAYLOAD_TOO_LARGE
        assert service.repository.high_watermark() == 0
        assert service.page().items == ()
        assert service.find_receipt(
            producer_id="tests.repository",
            idempotency_key="too-large",
        ) is None
    finally:
        service.stop()


@pytest.mark.parametrize("text", ["x" * 12000, "\u4e2d\U0001f642\\\"" * 3000], ids=["ascii", "utf8-escaped"])
def test_physical_parts_keep_one_logical_envelope_and_replay(tmp_path: Path, text: str) -> None:
    service = _service(tmp_path, max_inline_payload_bytes=4096)
    service.start()
    try:
        receipt = service.append(_request("segmented", text))
        entry = service.get(receipt.entry_id)
        assert isinstance(entry, ExperienceEntry)
        assert entry.envelope.content.inline_snapshot == {"text": text}
        assert service.append(_request("segmented", text)).entry_id == receipt.entry_id
        rows = service._database.read_all("SELECT * FROM experience_payload_parts ORDER BY part_index")
        assert len(rows) >= 3
        assert all(len(row["payload"]) + 64 <= 4096 for row in rows)
        assert service.repository.high_watermark() == 1
        # Passive backups must use their own connection, not the live source.
        with sqlite3.connect(":memory:") as captured:
            service._database._connection.backup(captured)
            raw = captured.serialize()
        restored = service.repository.read_migration_snapshot(raw, check_scope=lambda: None)
        assert restored == (entry,)
    finally:
        service.stop()
    restarted = _service(tmp_path, max_inline_payload_bytes=4096)
    restarted.start()
    try:
        assert restarted.get(receipt.entry_id) == entry
    finally:
        restarted.stop()


@pytest.mark.parametrize("damage", ["missing", "hash", "offset", "version"])
def test_segment_damage_never_exposes_partial_payload(tmp_path: Path, damage: str) -> None:
    service = _service(tmp_path, max_inline_payload_bytes=4096)
    service.start()
    try:
        receipt = service.append(_request("damaged-parts", "\u4e2d" * 7000))
        with service._database.transaction() as connection:
            if damage == "missing":
                connection.execute("DELETE FROM experience_payload_parts WHERE part_index=1")
            else:
                row = connection.execute("SELECT payload FROM experience_payload_parts WHERE part_index=1").fetchone()
                part = json.loads(row["payload"])
                key, value = {"hash": ("sha256", "0" * 64), "offset": ("offset", 0), "version": ("payload_version", "wrong")}[damage]
                part[key] = value
                connection.execute("UPDATE experience_payload_parts SET payload=? WHERE part_index=1", (json.dumps(part).encode(),))
        assert isinstance(service.get(receipt.entry_id), ExperienceDamageDescriptor)
        with pytest.raises(HubRuntimeError, match="damaged"):
            service.find_receipt(producer_id="tests.repository", idempotency_key="damaged-parts")
        assert service.repository.high_watermark() == receipt.sequence
    finally:
        service.stop()


def test_source_descriptor_is_losslessly_paginated_and_revision_bound(tmp_path: Path) -> None:
    service = _service(tmp_path)
    service.start()
    try:
        receipt = service.append(_request("large-wire", "\u4e2d\U0001f642" * 180000))
        descriptor = service.source_page(limit=50).items[0]
        assert descriptor.item_type == "payload_descriptor"
        assert len(json.dumps(service.source_page().model_dump(mode="json")).encode()) < 3 * 1024 * 1024
        identity = {key: getattr(descriptor, key) for key in ("entry_id", "sequence", "content_hash", "payload_sha256", "payload_version")}
        chunks = []
        offset = 0
        while offset < descriptor.total_bytes:
            fragment = service.read_payload_fragment(**identity, offset=offset, max_bytes=262144)
            chunk = fragment.text.encode()
            assert 0 < len(chunk) <= 262144
            assert fragment.fragment_sha256 == hashlib.sha256(chunk).hexdigest()
            assert fragment.next_offset == offset + len(chunk)
            chunks.append(chunk)
            offset = fragment.next_offset
        raw = b"".join(chunks)
        assert hashlib.sha256(raw).hexdigest() == descriptor.payload_sha256
        assert json.loads(raw) == service.get(receipt.entry_id).envelope.model_dump(mode="json")
        with pytest.raises(HubRuntimeError):
            service.read_payload_fragment(**{**identity, "content_hash": "0" * 64})
    finally:
        service.stop()


def test_v1_inline_migrates_and_part_failure_rolls_back_whole_entry(tmp_path: Path) -> None:
    service = _service(tmp_path)
    service.start()
    legacy = service.append(_request("old-inline", "old"))
    service.stop()
    with sqlite3.connect(service.database_path) as connection:
        connection.execute("DROP TABLE experience_payload_parts")
        connection.execute("UPDATE schema_meta SET value='1' WHERE key='schema_version'")
    upgraded = _service(tmp_path, max_inline_payload_bytes=4096)
    upgraded.start()
    try:
        assert upgraded.get(legacy.entry_id).envelope.content.inline_snapshot == {"text": "old"}
        with upgraded._database.transaction() as connection:
            connection.execute("CREATE TRIGGER injected_part_failure BEFORE INSERT ON experience_payload_parts WHEN NEW.part_index=1 BEGIN SELECT RAISE(ABORT,'injected failure'); END")
        with pytest.raises(HubRuntimeError):
            upgraded.append(_request("atomic-large", "x" * 20000))
        assert upgraded.repository.high_watermark() == legacy.sequence
        assert upgraded._database.read_all("SELECT * FROM experience_payload_parts") == []
        assert upgraded.find_receipt(producer_id="tests.repository", idempotency_key="atomic-large") is None
    finally:
        upgraded.stop()


def test_concurrent_threads_commit_unique_strictly_increasing_sequences(
    tmp_path: Path,
) -> None:
    service = _service(tmp_path, busy_timeout_ms=10_000)
    service.start()
    try:
        def append_one(index: int) -> ExperienceReceipt | ExperienceConflict:
            return service.append(
                _request(
                    f"concurrent-{index}",
                    f"message-{index}",
                    producer_id="tests.concurrent",
                    generation=index,
                )
            )

        with ThreadPoolExecutor(max_workers=8) as executor:
            results = list(executor.map(append_one, range(32)))

        assert all(isinstance(result, ExperienceReceipt) for result in results)
        sequences = sorted(result.sequence for result in results)
        assert sequences == list(range(1, 33))
        assert len(sequences) == len(set(sequences))
        assert service.repository.high_watermark() == 32
    finally:
        service.stop()


def test_recovered_append_preserves_provenance_and_historical_times(
    tmp_path: Path,
) -> None:
    import_reference = _reference(
        owner_module="tests.repair",
        reference_kind="source",
        reference_id="repair-1",
    )
    occurred_at = datetime(
        2026,
        8,
        20,
        9,
        30,
        tzinfo=timezone(timedelta(hours=8)),
    )
    envelope = ExperienceEntryEnvelope(
        kind="system.recovery",
        occurred_at=occurred_at,
        content=ExperienceContent(inline_snapshot={"text": "replayed"}),
        provenance=ExperienceProvenance.RECOVERED,
        integrity_state=ExperienceIntegrityState.RECOVERED,
        import_reference=import_reference,
    )
    request = _request(
        "recovered",
        generation=9,
        envelope=envelope,
    )
    service = _service(tmp_path)
    service.start()
    try:
        result = service.append_recovered(request)
        assert isinstance(result, ExperienceReceipt)
        with pytest.raises(HubRuntimeError) as captured:
            service.append(request)
        assert captured.value.code == HUB_EXPERIENCE_IMPORT_INVALID
    finally:
        service.stop()

    restarted = _service(tmp_path)
    restarted.start()
    try:
        entry = restarted.get(result.entry_id)
        assert isinstance(entry, ExperienceEntry)
        assert entry.envelope.provenance == ExperienceProvenance.RECOVERED
        assert entry.envelope.integrity_state == ExperienceIntegrityState.RECOVERED
        assert entry.envelope.import_reference == import_reference
        assert entry.envelope.occurred_at == datetime(
            2026,
            8,
            20,
            1,
            30,
            tzinfo=timezone.utc,
        )
        assert entry.sequence == 1
    finally:
        restarted.stop()
