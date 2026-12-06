from __future__ import annotations

import json
import re
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

from ..contracts import canonical_json_hash
from .contracts import ExperienceAppendRequest, ExperienceAppendStatus

if TYPE_CHECKING:
    from .repository import ExperienceJournalRepository


MIGRATION_PRODUCER = "beichen.xingshi.migration"
MAX_MIGRATION_PAGE_ENTRIES = 64
MAX_MIGRATION_PAGE_BYTES = 512 * 1024
MAX_MIGRATION_SINGLETON_BYTES = 16 * 1024 * 1024

_SCHEMA = (
    """CREATE TABLE IF NOT EXISTS experience_migration_operations (
        operation_id TEXT PRIMARY KEY,
        candidate_sha256 TEXT NOT NULL,
        source_count INTEGER NOT NULL CHECK(source_count>=0),
        staged_count INTEGER NOT NULL DEFAULT 0 CHECK(staged_count>=0),
        status TEXT NOT NULL CHECK(status IN ('preparing','journal_committed')),
        completion_entry_id TEXT,
        completion_sequence INTEGER,
        completion_content_hash TEXT,
        FOREIGN KEY(completion_entry_id) REFERENCES experience_entries(entry_id)
    )""",
    """CREATE TABLE IF NOT EXISTS experience_migration_sources (
        operation_id TEXT NOT NULL REFERENCES experience_migration_operations(operation_id),
        source_ordinal INTEGER NOT NULL,
        source_binding_json TEXT NOT NULL,
        binding_sha256 TEXT NOT NULL,
        target_entry_id TEXT NOT NULL REFERENCES experience_entries(entry_id),
        target_sequence INTEGER NOT NULL,
        target_content_hash TEXT NOT NULL,
        PRIMARY KEY(operation_id,source_ordinal),
        UNIQUE(target_entry_id)
    )""",
)


@dataclass(frozen=True, slots=True)
class MigrationJournalSource:
    source_binding: dict[str, Any]
    request: ExperienceAppendRequest


def _hash(value: str) -> None:
    if re.fullmatch(r"[0-9a-f]{64}", value) is None:
        raise ValueError("invalid migration identity or digest")


def append_migration_page(
    repository: ExperienceJournalRepository,
    *,
    operation_id: str,
    candidate_sha256: str,
    source_count: int,
    sources: Sequence[MigrationJournalSource],
    completion: ExperienceAppendRequest | None,
    check_authority: Callable[[], None],
) -> dict[str, Any]:
    _hash(operation_id)
    _hash(candidate_sha256)
    values = tuple(sources)
    if not 0 <= source_count <= 100_000 or isinstance(source_count, bool):
        raise ValueError("invalid migration source count")
    if len(values) + int(completion is not None) > MAX_MIGRATION_PAGE_ENTRIES:
        raise ValueError("migration journal page exceeds the entry budget")
    if not values and completion is None:
        raise ValueError("empty migration journal page")

    # Normalize, encode and validate the entire bounded page before owner admission.
    prepared = []
    for source in values:
        ExperienceAppendRequest.model_validate(source.request.model_dump(mode="python"))
        ordinal = source.source_binding["source_ordinal"]
        if not isinstance(ordinal, int) or isinstance(ordinal, bool) or not 0 <= ordinal < source_count:
            raise ValueError("invalid migration source ordinal")
        if source.request.producer_id != MIGRATION_PRODUCER or source.request.idempotency_key != f"{operation_id}:source:{ordinal}":
            raise ValueError("migration source is not the exact native operation")
        item = repository._prepare_new(source.request)
        if item.normalized.content_hash != source.source_binding["target_journal_content_hash"]:
            raise ValueError("migration source journal hash changed")
        prepared.append(item)
    complete = None
    if completion is not None:
        ExperienceAppendRequest.model_validate(completion.model_dump(mode="python"))
        if completion.producer_id != MIGRATION_PRODUCER or completion.idempotency_key != f"{operation_id}:completion":
            raise ValueError("migration completion is not the exact native operation")
        complete = repository._prepare_new(completion)
    page_bytes = sum(item.encoded.uncompressed_bytes for item in prepared) + (0 if complete is None else complete.encoded.uncompressed_bytes)
    # A large logical source is still one original M01. It cannot borrow this
    # exception for a multi-source transaction or share it with completion.
    byte_budget = (min(repository._config.max_logical_payload_bytes, MAX_MIGRATION_SINGLETON_BYTES)
                   if len(prepared) == 1 and complete is None else MAX_MIGRATION_PAGE_BYTES)
    if page_bytes > byte_budget:
        raise ValueError("migration journal page exceeds the byte budget")

    check_authority()
    with repository._database.transaction(timeout_seconds=2.0) as connection:
        for statement in _SCHEMA:
            connection.execute(statement)
        connection.execute("INSERT INTO experience_migration_operations(operation_id,candidate_sha256,source_count,status) VALUES(?,?,?,'preparing') ON CONFLICT(operation_id) DO NOTHING",
                           (operation_id, candidate_sha256, source_count))
        operation = connection.execute("SELECT * FROM experience_migration_operations WHERE operation_id=?", (operation_id,)).fetchone()
        if operation["candidate_sha256"] != candidate_sha256 or operation["source_count"] != source_count:
            raise ValueError("migration journal candidate changed")
        receipts = []
        staged_count = int(operation["staged_count"])
        for source, item in zip(values, prepared, strict=True):
            ordinal = source.source_binding["source_ordinal"]
            binding = canonical_json_hash(source.source_binding)
            existing = connection.execute("SELECT * FROM experience_migration_sources WHERE operation_id=? AND source_ordinal=?", (operation_id, ordinal)).fetchone()
            if existing is not None:
                if existing["binding_sha256"] != binding or existing["target_content_hash"] != item.normalized.content_hash:
                    raise ValueError("migration source mapping changed")
                row = connection.execute("SELECT * FROM experience_entries WHERE entry_id=?", (existing["target_entry_id"],)).fetchone()
                repository._require_healthy_row(row)
                receipts.append(repository._receipt_from_row(row, status=ExperienceAppendStatus.DUPLICATE))
                continue
            if operation["status"] != "preparing" or ordinal != staged_count:
                raise ValueError("migration source page is not contiguous")
            if repository._find_by_idempotency(connection, source.request) is not None:
                raise ValueError("migration source has an unbound journal entry")
            receipt = repository._insert_prepared(connection, item)
            connection.execute("INSERT INTO experience_migration_sources VALUES(?,?,?,?,?,?,?)",
                               (operation_id, ordinal, json.dumps(source.source_binding, ensure_ascii=False, allow_nan=False, sort_keys=True, separators=(",", ":")),
                                binding, receipt.entry_id, receipt.sequence, receipt.content_hash))
            staged_count += 1
            receipts.append(receipt)
        completion_receipt = None
        if complete is not None:
            if staged_count != source_count:
                raise ValueError("completion cannot precede the actual imported history")
            if operation["status"] == "journal_committed":
                row = connection.execute("SELECT * FROM experience_entries WHERE entry_id=?", (operation["completion_entry_id"],)).fetchone()
                repository._require_healthy_row(row)
                if row["content_hash"] != complete.normalized.content_hash:
                    raise ValueError("migration completion changed")
                completion_receipt = repository._receipt_from_row(row, status=ExperienceAppendStatus.DUPLICATE)
            else:
                if repository._find_by_idempotency(connection, completion) is not None:
                    raise ValueError("migration completion has an unbound journal entry")
                completion_receipt = repository._insert_prepared(connection, complete)
                connection.execute("UPDATE experience_migration_operations SET status='journal_committed',completion_entry_id=?,completion_sequence=?,completion_content_hash=? WHERE operation_id=?",
                                   (completion_receipt.entry_id, completion_receipt.sequence, completion_receipt.content_hash, operation_id))
        check_authority()
        connection.execute("UPDATE experience_migration_operations SET staged_count=? WHERE operation_id=?", (staged_count, operation_id))
        return {"operation_id": operation_id, "candidate_sha256": candidate_sha256,
                "status": "journal_committed" if completion_receipt else operation["status"], "staged_count": staged_count,
                "source_receipts": [item.model_dump(mode="json") for item in receipts],
                "completion_receipt": None if completion_receipt is None else completion_receipt.model_dump(mode="json")}


def migration_journal_receipt(repository: ExperienceJournalRepository, *, operation_id: str, candidate_sha256: str) -> dict[str, Any] | None:
    _hash(operation_id)
    _hash(candidate_sha256)
    with repository._database.transaction(timeout_seconds=2.0) as connection:
        exists = connection.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='experience_migration_operations'").fetchone()
        if exists is None:
            return None
        row = connection.execute("SELECT * FROM experience_migration_operations WHERE operation_id=?", (operation_id,)).fetchone()
        if row is None:
            return None
        if row["candidate_sha256"] != candidate_sha256:
            raise ValueError("migration journal candidate changed")
        complete = None
        if row["completion_entry_id"] is not None:
            entry = connection.execute("SELECT * FROM experience_entries WHERE entry_id=?", (row["completion_entry_id"],)).fetchone()
            repository._require_healthy_row(entry)
            complete = repository._receipt_from_row(entry, status=ExperienceAppendStatus.DUPLICATE).model_dump(mode="json")
        return {"operation_id": operation_id, "candidate_sha256": candidate_sha256,
                "status": row["status"], "staged_count": row["staged_count"], "source_count": row["source_count"],
                "completion_receipt": complete}
