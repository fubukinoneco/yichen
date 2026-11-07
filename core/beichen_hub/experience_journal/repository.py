from __future__ import annotations

import hashlib
import json
import sqlite3
import time
import zlib
from collections.abc import Callable, Sequence
from contextlib import closing
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Literal

from ..contracts.common import ensure_utc, utc_now
from ..errors import HubRuntimeError
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .config import ExperienceJournalConfig
from .contracts import (
    CURRENT_HASH_ALGORITHM,
    CURRENT_NORMALIZATION_VERSION,
    ExperienceAppendRequest,
    ExperienceAppendStatus,
    ExperienceBatchReceipt,
    ExperienceBatchStatus,
    ExperienceConflict,
    ExperienceConflictId,
    ExperienceDamageDescriptor,
    ExperienceEntry,
    ExperienceEnvelope,
    ExperienceObjectReference,
    ExperiencePage,
    ExperiencePayloadDescriptor,
    ExperiencePayloadFragment,
    ExperienceSourcePage,
    EXPERIENCE_PAYLOAD_VERSION,
    MAX_EXPERIENCE_FRAGMENT_BYTES,
    ExperienceProvenance,
    ExperienceReadItem,
    ExperienceReceipt,
    new_experience_entry_id,
)
from .errors import (
    HUB_EXPERIENCE_BATCH_INVALID,
    HUB_EXPERIENCE_CONFLICT_NOT_FOUND,
    HUB_EXPERIENCE_CORRUPTED,
    HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
    HUB_EXPERIENCE_IMPORT_INVALID,
    HUB_EXPERIENCE_NOT_FOUND,
    HUB_EXPERIENCE_PAYLOAD_TOO_LARGE,
)
from .normalization import (
    EncodedEnvelope,
    ExperienceEnvelopeCodec,
    ExperienceNormalizerRegistry,
    NormalizedExperience,
    _strict_json_bytes,
)
from .schema import (
    EXPERIENCE_JOURNAL_DATABASE_IDENTITY,
    EXPERIENCE_JOURNAL_SCHEMA_VERSION,
)


_EXPECTED_TABLES = {
    "experience_conflict_audits",
    "experience_correlations",
    "experience_entries",
    "experience_payload_parts",
    "journal_meta",
    "schema_meta",
    "sqlite_sequence",
    "experience_migration_operations",
    "experience_migration_sources",
}


@dataclass(frozen=True, slots=True)
class _PreparedAppend:
    request: ExperienceAppendRequest
    entry_id: str
    journaled_at: datetime
    normalized: NormalizedExperience
    encoded: EncodedEnvelope
    parts: tuple[bytes, ...] = ()


@dataclass(frozen=True, slots=True)
class _PendingConflict:
    request: ExperienceAppendRequest
    original_row: sqlite3.Row
    attempted: NormalizedExperience


class ExperienceJournalRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        config: ExperienceJournalConfig,
        *,
        clock: Callable[[], datetime] = utc_now,
    ) -> None:
        self._database = database
        self._config = config
        self._clock = clock
        self._normalizers = ExperienceNormalizerRegistry()
        self._codec = ExperienceEnvelopeCodec(
            config.compression_threshold_bytes
        )

    def read_migration_snapshot(self, raw: bytes, *, check_scope: Callable[[], None]) -> tuple[ExperienceReadItem, ...]:
        """Decode a passive snapshot with the original M01 codec, never reopen it as a live owner."""
        check_scope()
        deadline = time.monotonic() + 120.0
        with closing(sqlite3.connect(":memory:")) as connection:
            # SQLite's documented deserialize workaround applies to this passive
            # complete backup only, never the signed material or live source.
            # https://sqlite.org/c3ref/deserialize.html
            if raw.startswith(b"SQLite format 3\0") and raw[18:20] == b"\x02\x02":
                raw = raw[:18] + b"\x01\x01" + raw[20:]
            connection.deserialize(raw)
            connection.row_factory = sqlite3.Row
            connection.set_progress_handler(lambda: int(time.monotonic() >= deadline), 10_000)
            connection.execute("PRAGMA query_only=ON")
            identity = connection.execute("SELECT value FROM journal_meta WHERE key='database_identity'").fetchone()
            if identity is None or identity[0] != EXPERIENCE_JOURNAL_DATABASE_IDENTITY:
                raise ValueError("migration material needs a compatible M01 adapter")
            count = connection.execute("SELECT count(*) FROM experience_entries").fetchone()[0]
            if count > 100_000:
                raise ValueError("migration history exceeds native candidate budget")
            result = []
            for index, row in enumerate(connection.execute("SELECT * FROM experience_entries ORDER BY sequence")):
                if index % 64 == 0:
                    check_scope()
                result.append(self._read_item(row, connection=connection))
        check_scope()
        return tuple(result)

    def initialize(self, *, database_was_new: bool) -> int:
        with self._database.transaction() as connection:
            identity = connection.execute(
                "SELECT value FROM journal_meta WHERE key = 'database_identity'"
            ).fetchone()
            if identity is None:
                tables = {
                    str(row["name"])
                    for row in connection.execute(
                        """
                        SELECT name FROM sqlite_master
                        WHERE type = 'table'
                        """
                    ).fetchall()
                }
                unexpected = tables - _EXPECTED_TABLES
                if not database_was_new and unexpected:
                    raise HubRuntimeError(
                        HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
                        "The configured database is not an experience journal.",
                        details={"unexpected_tables": sorted(unexpected)},
                    )
                connection.execute(
                    "INSERT INTO journal_meta(key, value) VALUES(?, ?)",
                    ("database_identity", EXPERIENCE_JOURNAL_DATABASE_IDENTITY),
                )
            elif str(identity["value"]) != EXPERIENCE_JOURNAL_DATABASE_IDENTITY:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_DATABASE_IDENTITY_MISMATCH,
                    "The configured database identity does not match M01.",
                )
            connection.execute(
                f"PRAGMA wal_autocheckpoint = "
                f"{self._config.wal_autocheckpoint_pages}"
            )
            generation = self._meta_int(connection, "startup_generation") + 1
            self._set_meta(connection, "startup_generation", str(generation))
            self._set_meta(
                connection,
                "schema_generation",
                str(EXPERIENCE_JOURNAL_SCHEMA_VERSION),
            )
            return generation

    def append(
        self,
        request: ExperienceAppendRequest,
    ) -> ExperienceReceipt | ExperienceConflict:
        with self._database.transaction() as connection:
            original = self._find_by_idempotency(connection, request)
            if original is not None:
                attempted = self._normalize_for_row(request, original)
                self._require_healthy_row(original)
                if attempted.content_hash == str(original["content_hash"]):
                    return self._receipt_from_row(
                        original,
                        status=ExperienceAppendStatus.DUPLICATE,
                    )
                return self._record_conflict(
                    connection,
                    _PendingConflict(request, original, attempted),
                )
            prepared = self._prepare_new(request)
            return self._insert_prepared(connection, prepared)

    def append_batch(
        self,
        requests: Sequence[ExperienceAppendRequest],
    ) -> ExperienceBatchReceipt:
        values = tuple(requests)
        self._validate_batch(values)
        conflicts: list[_PendingConflict] = []
        try:
            with self._database.transaction() as connection:
                for request in values:
                    original = self._find_by_idempotency(connection, request)
                    if original is None:
                        continue
                    attempted = self._normalize_for_row(request, original)
                    self._require_healthy_row(original)
                    if attempted.content_hash != str(original["content_hash"]):
                        conflicts.append(
                            _PendingConflict(request, original, attempted)
                        )
                if conflicts:
                    raise _BatchConflictRollback

                receipts: list[ExperienceReceipt] = []
                for request in values:
                    original = self._find_by_idempotency(connection, request)
                    if original is not None:
                        receipts.append(
                            self._receipt_from_row(
                                original,
                                status=ExperienceAppendStatus.DUPLICATE,
                            )
                        )
                        continue
                    receipts.append(
                        self._insert_prepared(
                            connection,
                            self._prepare_new(request),
                        )
                    )
                return ExperienceBatchReceipt(
                    status=ExperienceBatchStatus.COMMITTED,
                    receipts=tuple(receipts),
                )
        except _BatchConflictRollback:
            pass

        with self._database.transaction() as connection:
            recorded = tuple(
                self._record_conflict(connection, pending)
                for pending in conflicts
            )
        return ExperienceBatchReceipt(
            status=ExperienceBatchStatus.ABORTED_CONFLICT,
            conflicts=recorded,
        )

    def append_recovered(
        self,
        request: ExperienceAppendRequest,
    ) -> ExperienceReceipt | ExperienceConflict:
        if request.envelope.provenance == ExperienceProvenance.NATIVE:
            raise HubRuntimeError(
                HUB_EXPERIENCE_IMPORT_INVALID,
                "Recovered append requires recovered/imported provenance.",
            )
        return self.append(request)

    def get(self, entry_id: str) -> ExperienceReadItem:
        row = self._database.read_one(
            "SELECT * FROM experience_entries WHERE entry_id = ?",
            (entry_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_EXPERIENCE_NOT_FOUND,
                "The experience journal entry was not found.",
            )
        return self._read_item(row)

    def audit_archive_source(self, *, entry_id: str, sequence: int, content_hash: str) -> dict[str, Any] | None:
        """Read one exact immutable envelope through its original codec/hash domains."""
        row = self._database.read_one(
            """SELECT * FROM experience_entries WHERE entry_id=? AND sequence=? AND content_hash=?
               AND payload_bytes BETWEEN 1 AND 16777216 AND length(payload)<=16842752""",
            (entry_id, sequence, content_hash),
        )
        if row is None:
            return None
        if row["integrity_state"] != "normal" or row["provenance"] != "native":
            raise ValueError("audit archive M01 source is not a healthy native entry")
        raw = self._payload_bytes(row)
        if hashlib.sha256(raw).hexdigest() != row["payload_sha256"]:
            raise ValueError("audit archive M01 payload hash mismatch")
        envelope = ExperienceEnvelope.model_validate_json(raw)
        normalized = self._normalizers.normalize(
            version=str(row["normalization_version"]), algorithm=str(row["hash_algorithm"]),
            producer_id=str(row["producer_id"]), envelope=envelope,
        )
        if normalized.content_hash != content_hash:
            raise ValueError("audit archive M01 content hash mismatch")
        return {"codec": str(row["payload_codec"]), "payload": raw, "sha256": str(row["payload_sha256"]),
                "bytes": len(raw), "entry_id": entry_id, "sequence": sequence, "content_hash": content_hash,
                "producer_id": str(row["producer_id"]), "idempotency_key": str(row["idempotency_key"]),
                "normalization_version": str(row["normalization_version"]), "hash_algorithm": str(row["hash_algorithm"]),
                "envelope": envelope}

    def find_receipt(
        self,
        *,
        producer_id: str,
        idempotency_key: str,
    ) -> ExperienceReceipt | None:
        row = self._database.read_one(
            """
            SELECT * FROM experience_entries
            WHERE producer_id = ? AND idempotency_key = ?
            """,
            (producer_id, idempotency_key),
        )
        if row is None:
            return None
        self._require_healthy_row(row)
        return self._receipt_from_row(
            row,
            status=ExperienceAppendStatus.DUPLICATE,
        )

    def page(
        self,
        *,
        cursor: int = 0,
        limit: int | None = None,
    ) -> ExperiencePage:
        size = self._page_size(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM experience_entries
            WHERE sequence > ?
            ORDER BY sequence
            LIMIT ?
            """,
            (cursor, size + 1),
        )
        return self._page_from_rows(rows, cursor=cursor, size=size)

    def page_by_correlation(
        self,
        reference: ExperienceObjectReference,
        *,
        cursor: int = 0,
        limit: int | None = None,
    ) -> ExperiencePage:
        size = self._page_size(limit)
        rows = self._database.read_all(
            """
            SELECT e.* FROM experience_entries e
            JOIN experience_correlations c ON c.sequence = e.sequence
            WHERE c.owner_module = ?
              AND c.reference_kind = ?
              AND c.reference_id = ?
              AND c.version_id = ?
              AND e.sequence > ?
            ORDER BY e.sequence
            LIMIT ?
            """,
            (
                reference.owner_module,
                reference.reference_kind,
                reference.reference_id,
                reference.version_id or "",
                cursor,
                size + 1,
            ),
        )
        return self._page_from_rows(rows, cursor=cursor, size=size)

    def source_page(self, *, cursor: int = 0, limit: int | None = None) -> ExperienceSourcePage:
        """Bound transport bytes without changing the local logical read contract."""
        size = self._page_size(limit)
        rows = self._database.read_all(
            "SELECT * FROM experience_entries WHERE sequence > ? ORDER BY sequence LIMIT ?",
            (cursor, size + 1),
        )
        selected: list[ExperienceReadItem | ExperiencePayloadDescriptor] = []
        byte_count = 512  # Page and sidecar response metadata, outside entry payloads.
        logical_bytes = 0
        for row in rows[:size]:
            row_bytes = int(row["payload_bytes"])
            item = self._read_item(row)
            item_bytes = _strict_json_bytes(item.model_dump(mode="json"))
            if isinstance(item, ExperienceEntry) and len(item_bytes) > MAX_EXPERIENCE_FRAGMENT_BYTES:
                item = ExperiencePayloadDescriptor(
                    **item.model_dump(mode="python", exclude={"envelope"}),
                    payload_sha256=str(row["payload_sha256"]),
                    total_bytes=int(row["payload_bytes"]),
                )
                item_bytes = _strict_json_bytes(item.model_dump(mode="json"))
            logical_cost = row_bytes if isinstance(item, ExperiencePayloadDescriptor) else len(item_bytes)
            if selected and logical_bytes + logical_cost > 31 * 1024 * 1024:
                break
            if selected and byte_count + len(item_bytes) + 1 > self._config.max_source_page_bytes:
                break
            if byte_count + len(item_bytes) + 1 > self._config.max_source_page_bytes:
                raise HubRuntimeError(HUB_EXPERIENCE_PAYLOAD_TOO_LARGE, "Source descriptor exceeds its transport budget.")
            selected.append(item)
            byte_count += len(item_bytes) + 1
            logical_bytes += logical_cost
        return ExperienceSourcePage(
            items=tuple(selected), cursor=cursor,
            next_cursor=selected[-1].sequence if selected else cursor,
            has_more=len(rows) > len(selected), high_watermark=self.high_watermark(),
        )

    def read_payload_fragment(
        self, *, entry_id: str, sequence: int, content_hash: str,
        payload_sha256: str, payload_version: str, offset: int = 0,
        max_bytes: int = MAX_EXPERIENCE_FRAGMENT_BYTES,
    ) -> ExperiencePayloadFragment:
        if (payload_version != EXPERIENCE_PAYLOAD_VERSION or isinstance(offset, bool)
                or not isinstance(offset, int) or offset < 0 or isinstance(max_bytes, bool)
                or not isinstance(max_bytes, int) or not 4 <= max_bytes <= MAX_EXPERIENCE_FRAGMENT_BYTES):
            raise ValueError("invalid experience payload fragment request")
        row = self._database.read_one("SELECT * FROM experience_entries WHERE entry_id = ?", (entry_id,))
        if row is None:
            raise HubRuntimeError(HUB_EXPERIENCE_NOT_FOUND, "The experience journal entry was not found.")
        if (int(row["sequence"]) != sequence or row["content_hash"] != content_hash
                or row["payload_sha256"] != payload_sha256):
            raise HubRuntimeError(HUB_EXPERIENCE_CORRUPTED, "The requested source payload revision changed.")
        try:
            raw = self._payload_bytes(row)
        except Exception as exc:
            raise HubRuntimeError(HUB_EXPERIENCE_CORRUPTED, "The source envelope is incomplete or damaged.") from exc
        if offset > len(raw) or (offset < len(raw) and raw[offset] & 0xC0 == 0x80):
            raise ValueError("experience fragment offset is not a UTF-8 boundary")
        end = _utf8_end(raw, min(len(raw), offset + max_bytes))
        fragment = raw[offset:end]
        return ExperiencePayloadFragment(
            entry_id=entry_id, sequence=sequence, content_hash=content_hash,
            payload_sha256=payload_sha256, offset=offset, next_offset=end,
            total_bytes=len(raw), text=fragment.decode("utf-8"),
            fragment_sha256=hashlib.sha256(fragment).hexdigest(), eof=end == len(raw),
        )

    def get_conflict(self, conflict_id: str) -> ExperienceConflict:
        row = self._database.read_one(
            """
            SELECT * FROM experience_conflict_audits
            WHERE conflict_id = ?
            """,
            (conflict_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CONFLICT_NOT_FOUND,
                "The experience conflict audit was not found.",
            )
        return self._conflict_from_row(row)

    def list_conflicts(self, *, limit: int = 100) -> tuple[ExperienceConflict, ...]:
        if isinstance(limit, bool) or limit < 1 or limit > 1000:
            raise ValueError("conflict limit must be between 1 and 1000")
        rows = self._database.read_all(
            """
            SELECT * FROM experience_conflict_audits
            ORDER BY first_observed_at, conflict_id
            LIMIT ?
            """,
            (limit,),
        )
        return tuple(self._conflict_from_row(row) for row in rows)

    def high_watermark(self) -> int:
        row = self._database.read_one(
            "SELECT MAX(sequence) AS value FROM experience_entries"
        )
        return int(row["value"]) if row is not None and row["value"] else 0

    def startup_generation(self) -> int:
        row = self._database.read_one(
            "SELECT value FROM journal_meta WHERE key = 'startup_generation'"
        )
        return int(row["value"]) if row is not None else 0

    def last_full_integrity_at(self) -> datetime | None:
        row = self._database.read_one(
            """
            SELECT value FROM journal_meta
            WHERE key = 'last_full_integrity_at'
            """
        )
        if row is None:
            return None
        return ensure_utc(datetime.fromisoformat(str(row["value"])))

    def last_full_integrity_schema(self) -> int | None:
        row = self._database.read_one(
            """
            SELECT value FROM journal_meta
            WHERE key = 'last_full_integrity_schema'
            """
        )
        return int(row["value"]) if row is not None else None

    def record_full_integrity(self, checked_at: datetime) -> None:
        value = ensure_utc(checked_at).isoformat()
        with self._database.transaction() as connection:
            self._set_meta(connection, "last_full_integrity_at", value)
            self._set_meta(
                connection,
                "last_full_integrity_schema",
                str(EXPERIENCE_JOURNAL_SCHEMA_VERSION),
            )

    def _prepare_new(
        self,
        request: ExperienceAppendRequest,
    ) -> _PreparedAppend:
        normalized = self._normalizers.normalize(
            version=CURRENT_NORMALIZATION_VERSION,
            algorithm=CURRENT_HASH_ALGORITHM,
            producer_id=request.producer_id,
            envelope=request.envelope,
        )
        encoded = self._codec.encode(request.envelope)
        if encoded.uncompressed_bytes > self._config.max_logical_payload_bytes:
            raise HubRuntimeError(
                HUB_EXPERIENCE_PAYLOAD_TOO_LARGE,
                "The logical experience envelope exceeds the total resource safety limit; final information remains pending.",
                details={
                    "payload_bytes": encoded.uncompressed_bytes,
                    "max_payload_bytes": self._config.max_logical_payload_bytes,
                    "physical_record_bytes": self._config.max_inline_payload_bytes,
                    "durable_status": "journal_pending",
                },
            )
        prepared = _PreparedAppend(
            request=request,
            entry_id=new_experience_entry_id(),
            journaled_at=ensure_utc(self._clock()),
            normalized=normalized,
            encoded=encoded,
        )
        # Reserve the actual serialized row metadata, not only the text bytes.
        metadata_bytes = len(_strict_json_bytes({
            "entry_id": prepared.entry_id, "producer_id": request.producer_id,
            "idempotency_key": request.idempotency_key,
            "producer_runtime_generation": request.producer_runtime_generation,
            "kind": request.envelope.kind, "envelope_version": request.envelope.envelope_version,
            "normalization_version": normalized.version, "hash_algorithm": normalized.algorithm,
            "content_hash": normalized.content_hash, "journaled_at": prepared.journaled_at.isoformat(),
            "occurred_at": _optional_iso(request.envelope.occurred_at),
            "received_at": _optional_iso(request.envelope.received_at),
            "integrity_state": request.envelope.integrity_state.value, "provenance": request.envelope.provenance.value,
            "payload_codec": "json+parts.v1", "payload_sha256": encoded.payload_sha256,
            "payload_bytes": encoded.uncompressed_bytes,
        }))
        budget = self._config.max_inline_payload_bytes
        if encoded.uncompressed_bytes + metadata_bytes <= budget:
            return prepared
        raw = _strict_json_bytes(request.envelope.model_dump(mode="json"))
        parts = _split_payload(raw, entry_id=prepared.entry_id, budget=budget)
        manifest = _strict_json_bytes({
            "payload_version": EXPERIENCE_PAYLOAD_VERSION, "entry_id": prepared.entry_id,
            "payload_sha256": encoded.payload_sha256, "total_bytes": len(raw),
            "part_count": len(parts), "physical_record_bytes": budget,
        })
        if len(manifest) + metadata_bytes > budget:
            raise HubRuntimeError(HUB_EXPERIENCE_PAYLOAD_TOO_LARGE, "The experience manifest metadata exceeds its physical record budget.")
        return _PreparedAppend(
            request=request, entry_id=prepared.entry_id, journaled_at=prepared.journaled_at,
            normalized=normalized, encoded=EncodedEnvelope(
                codec="json+parts.v1", payload=manifest, payload_sha256=encoded.payload_sha256,
                uncompressed_bytes=len(raw),
            ), parts=parts,
        )

    def _insert_prepared(
        self,
        connection: sqlite3.Connection,
        prepared: _PreparedAppend,
    ) -> ExperienceReceipt:
        request = prepared.request
        envelope = request.envelope
        cursor = connection.execute(
            """
            INSERT INTO experience_entries(
                entry_id, producer_id, idempotency_key,
                producer_runtime_generation, kind, envelope_version,
                normalization_version, hash_algorithm, content_hash,
                occurred_at, received_at, journaled_at, integrity_state,
                provenance, payload_codec, payload, payload_sha256,
                payload_bytes
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                prepared.entry_id,
                request.producer_id,
                request.idempotency_key,
                request.producer_runtime_generation,
                envelope.kind,
                envelope.envelope_version,
                prepared.normalized.version,
                prepared.normalized.algorithm,
                prepared.normalized.content_hash,
                envelope.occurred_at.isoformat() if envelope.occurred_at else None,
                envelope.received_at.isoformat() if envelope.received_at else None,
                prepared.journaled_at.isoformat(),
                envelope.integrity_state.value,
                envelope.provenance.value,
                prepared.encoded.codec,
                prepared.encoded.payload,
                prepared.encoded.payload_sha256,
                prepared.encoded.uncompressed_bytes,
            ),
        )
        if cursor.lastrowid is None:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CORRUPTED,
                "The experience journal insert returned no sequence.",
            )
        sequence = int(cursor.lastrowid)
        for index, payload in enumerate(prepared.parts):
            part = json.loads(payload)
            connection.execute(
                "INSERT INTO experience_payload_parts(sequence, part_index, byte_offset, payload) VALUES(?, ?, ?, ?)",
                (sequence, index, part["offset"], payload),
            )
        for reference in envelope.correlation_references:
            connection.execute(
                """
                INSERT INTO experience_correlations(
                    sequence, owner_module, reference_kind,
                    reference_id, version_id
                ) VALUES(?, ?, ?, ?, ?)
                """,
                (
                    sequence,
                    reference.owner_module,
                    reference.reference_kind,
                    reference.reference_id,
                    reference.version_id or "",
                ),
            )
        return ExperienceReceipt(
            status=ExperienceAppendStatus.COMMITTED,
            entry_id=prepared.entry_id,
            sequence=sequence,
            producer_id=request.producer_id,
            idempotency_key=request.idempotency_key,
            content_hash=prepared.normalized.content_hash,
            hash_algorithm=prepared.normalized.algorithm,
            normalization_version=prepared.normalized.version,
            journaled_at=prepared.journaled_at,
        )

    def _find_by_idempotency(
        self,
        connection: sqlite3.Connection,
        request: ExperienceAppendRequest,
    ) -> sqlite3.Row | None:
        return connection.execute(
            """
            SELECT * FROM experience_entries
            WHERE producer_id = ? AND idempotency_key = ?
            """,
            (request.producer_id, request.idempotency_key),
        ).fetchone()

    def _normalize_for_row(
        self,
        request: ExperienceAppendRequest,
        row: sqlite3.Row,
    ) -> NormalizedExperience:
        return self._normalizers.normalize(
            version=str(row["normalization_version"]),
            algorithm=str(row["hash_algorithm"]),
            producer_id=request.producer_id,
            envelope=request.envelope,
        )

    def _record_conflict(
        self,
        connection: sqlite3.Connection,
        pending: _PendingConflict,
    ) -> ExperienceConflict:
        request = pending.request
        row = pending.original_row
        conflict_id = _conflict_id(
            request.producer_id,
            request.idempotency_key,
            pending.attempted.content_hash,
        )
        diagnostic_json = (
            json.dumps(
                request.diagnostic_reference.model_dump(mode="json"),
                ensure_ascii=False,
                allow_nan=False,
                sort_keys=True,
                separators=(",", ":"),
            )
            if request.diagnostic_reference is not None
            else None
        )
        connection.execute(
            """
            INSERT OR IGNORE INTO experience_conflict_audits(
                conflict_id, producer_id, idempotency_key,
                original_entry_id, original_content_hash,
                attempted_content_hash, hash_algorithm,
                normalization_version, first_observed_at,
                producer_runtime_generation, diagnostic_reference_json
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                conflict_id,
                request.producer_id,
                request.idempotency_key,
                str(row["entry_id"]),
                str(row["content_hash"]),
                pending.attempted.content_hash,
                pending.attempted.algorithm,
                pending.attempted.version,
                ensure_utc(self._clock()).isoformat(),
                request.producer_runtime_generation,
                diagnostic_json,
            ),
        )
        stored = connection.execute(
            """
            SELECT * FROM experience_conflict_audits
            WHERE conflict_id = ?
            """,
            (conflict_id,),
        ).fetchone()
        if stored is None:
            raise HubRuntimeError(
                HUB_EXPERIENCE_CORRUPTED,
                "The conflict audit did not close durably.",
            )
        return self._conflict_from_row(stored)

    def _payload_bytes(self, row: sqlite3.Row, *, connection: sqlite3.Connection | None = None) -> bytes:
        codec = str(row["payload_codec"])
        if codec == "json+parts.v1":
            manifest = json.loads(bytes(row["payload"]))
            if (manifest.get("payload_version") != EXPERIENCE_PAYLOAD_VERSION
                    or manifest.get("entry_id") != row["entry_id"]
                    or manifest.get("payload_sha256") != row["payload_sha256"]
                    or manifest.get("total_bytes") != row["payload_bytes"]):
                raise ValueError("experience manifest identity changed")
            total = int(row["payload_bytes"])
            part_count = manifest.get("part_count")
            physical_budget = manifest.get("physical_record_bytes")
            if (not 0 < total <= self._config.max_logical_payload_bytes
                    or not isinstance(part_count, int) or isinstance(part_count, bool)
                    or not 1 <= part_count <= total
                    or not isinstance(physical_budget, int) or isinstance(physical_budget, bool)
                    or not 1 <= physical_budget <= self._config.max_logical_payload_bytes):
                raise ValueError("experience manifest budget is invalid")
            parameters = (row["sequence"],)
            sql = "SELECT COUNT(*) AS count FROM experience_payload_parts WHERE sequence = ?"
            count_row = connection.execute(sql, parameters).fetchone() if connection is not None else self._database.read_one(sql, parameters)
            if int(count_row["count"]) != part_count:
                raise ValueError("experience payload parts are missing")
            chunks: list[bytes] = []
            offset = 0
            for index in range(part_count):
                # Fetch one bounded physical row at a time. Damaged manifests
                # cannot force an unbounded part-list allocation before checks.
                sql = """SELECT part_index, byte_offset, length(payload) AS encoded_bytes,
                         CASE WHEN length(payload) <= ? THEN payload ELSE NULL END AS payload
                         FROM experience_payload_parts WHERE sequence = ? AND part_index = ?"""
                parameters = (physical_budget, row["sequence"], index)
                part_row = connection.execute(sql, parameters).fetchone() if connection is not None else self._database.read_one(sql, parameters)
                if part_row is None or part_row["payload"] is None:
                    raise ValueError("experience payload part exceeds its budget")
                payload = bytes(part_row["payload"])
                part = json.loads(payload)
                if (len(payload) > manifest["physical_record_bytes"]
                        or part_row["part_index"] != index or part_row["byte_offset"] != offset
                        or part.get("entry_id") != row["entry_id"] or part.get("part_index") != index
                        or part.get("payload_version") != EXPERIENCE_PAYLOAD_VERSION
                        or part.get("offset") != offset):
                    raise ValueError("experience payload part identity is invalid")
                chunk = part["text"].encode("utf-8")
                if not chunk or part.get("end_offset") != offset + len(chunk) or part.get("sha256") != hashlib.sha256(chunk).hexdigest():
                    raise ValueError("experience payload part length or hash is invalid")
                if offset + len(chunk) > total:
                    raise ValueError("experience payload parts exceed declared total")
                chunks.append(chunk)
                offset += len(chunk)
            raw = b"".join(chunks)
        elif codec == "json":
            raw = bytes(row["payload"])
        elif codec == "json+zlib":
            declared = int(row["payload_bytes"])
            if declared < 1:
                raise ValueError("experience compressed length is invalid")
            decoder = zlib.decompressobj()
            raw = decoder.decompress(bytes(row["payload"]), declared + 1)
            if len(raw) > declared or not decoder.eof or decoder.unused_data or decoder.unconsumed_tail:
                raise ValueError("experience compressed length is invalid")
        else:
            raise ValueError("unsupported experience payload codec")
        if len(raw) != row["payload_bytes"] or (codec == "json+parts.v1" and hashlib.sha256(raw).hexdigest() != row["payload_sha256"]):
            raise ValueError("experience payload total length or hash is invalid")
        return raw

    def _entry_from_row(self, row: sqlite3.Row, *, connection: sqlite3.Connection | None = None) -> ExperienceEntry:
        envelope = ExperienceEnvelope.model_validate_json(self._payload_bytes(row, connection=connection))
        return ExperienceEntry(
            entry_id=str(row["entry_id"]),
            sequence=int(row["sequence"]),
            producer_id=str(row["producer_id"]),
            idempotency_key=str(row["idempotency_key"]),
            producer_runtime_generation=(
                int(row["producer_runtime_generation"])
                if row["producer_runtime_generation"] is not None
                else None
            ),
            envelope=envelope,
            content_hash=str(row["content_hash"]),
            hash_algorithm=_row_hash_algorithm(row),
            normalization_version=str(row["normalization_version"]),
            journaled_at=datetime.fromisoformat(str(row["journaled_at"])),
        )

    def _read_item(self, row: sqlite3.Row, *, connection: sqlite3.Connection | None = None) -> ExperienceReadItem:
        try:
            return self._entry_from_row(row, connection=connection)
        except Exception as exc:
            if not isinstance(exc, HubRuntimeError):
                exc = HubRuntimeError(HUB_EXPERIENCE_CORRUPTED, "Stored experience journal envelope is corrupted.")
            return self._damage_from_row(row, exc)

    def _require_healthy_row(self, row: sqlite3.Row) -> None:
        item = self._read_item(row)
        if isinstance(item, ExperienceDamageDescriptor):
            raise HubRuntimeError(
                HUB_EXPERIENCE_CORRUPTED,
                "The original experience entry is damaged.",
                details=item.model_dump(mode="json"),
            )

    def _damage_from_row(
        self,
        row: sqlite3.Row,
        exc: Exception,
    ) -> ExperienceDamageDescriptor:
        raw = _row_bytes(row, "payload")
        return ExperienceDamageDescriptor(
            entry_id=_safe_row_text(row, "entry_id"),
            sequence=max(1, _safe_row_int(row, "sequence", default=1)),
            kind=_safe_row_text(row, "kind"),
            producer_id=_safe_row_text(row, "producer_id"),
            expected_payload_hash=_safe_row_text(row, "payload_sha256"),
            observed_payload_hash=hashlib.sha256(raw).hexdigest(),
            payload_bytes=len(raw),
            error_code=(
                exc.code if isinstance(exc, HubRuntimeError) else type(exc).__name__
            ),
        )

    def _receipt_from_row(
        self,
        row: sqlite3.Row,
        *,
        status: ExperienceAppendStatus,
    ) -> ExperienceReceipt:
        return ExperienceReceipt(
            status=status,
            entry_id=str(row["entry_id"]),
            sequence=int(row["sequence"]),
            producer_id=str(row["producer_id"]),
            idempotency_key=str(row["idempotency_key"]),
            content_hash=str(row["content_hash"]),
            hash_algorithm=_row_hash_algorithm(row),
            normalization_version=str(row["normalization_version"]),
            journaled_at=datetime.fromisoformat(str(row["journaled_at"])),
        )

    def _conflict_from_row(self, row: sqlite3.Row) -> ExperienceConflict:
        raw_reference = row["diagnostic_reference_json"]
        reference = (
            ExperienceObjectReference.model_validate(json.loads(str(raw_reference)))
            if raw_reference is not None
            else None
        )
        return ExperienceConflict(
            conflict_id=str(row["conflict_id"]),
            producer_id=str(row["producer_id"]),
            idempotency_key=str(row["idempotency_key"]),
            original_entry_id=str(row["original_entry_id"]),
            original_content_hash=str(row["original_content_hash"]),
            attempted_content_hash=str(row["attempted_content_hash"]),
            hash_algorithm=_row_hash_algorithm(row),
            normalization_version=str(row["normalization_version"]),
            first_observed_at=datetime.fromisoformat(
                str(row["first_observed_at"])
            ),
            producer_runtime_generation=(
                int(row["producer_runtime_generation"])
                if row["producer_runtime_generation"] is not None
                else None
            ),
            diagnostic_reference=reference,
        )

    def _page_from_rows(
        self,
        rows: list[sqlite3.Row],
        *,
        cursor: int,
        size: int,
    ) -> ExperiencePage:
        has_more = len(rows) > size
        selected = rows[:size]
        items = tuple(self._read_item(row) for row in selected)
        next_cursor = int(selected[-1]["sequence"]) if selected else cursor
        return ExperiencePage(
            items=items,
            cursor=cursor,
            next_cursor=next_cursor,
            has_more=has_more,
            high_watermark=self.high_watermark(),
        )

    def _page_size(self, limit: int | None) -> int:
        value = self._config.default_page_size if limit is None else limit
        if (
            isinstance(value, bool)
            or not isinstance(value, int)
            or value < 1
            or value > self._config.max_page_size
        ):
            raise ValueError(
                f"page limit must be between 1 and {self._config.max_page_size}"
            )
        return value

    def _validate_batch(
        self,
        requests: tuple[ExperienceAppendRequest, ...],
    ) -> None:
        if not requests or len(requests) > self._config.max_batch_size:
            raise HubRuntimeError(
                HUB_EXPERIENCE_BATCH_INVALID,
                "Experience batch size is outside the configured boundary.",
            )
        producers = {request.producer_id for request in requests}
        if len(producers) != 1:
            raise HubRuntimeError(
                HUB_EXPERIENCE_BATCH_INVALID,
                "Experience batch requests must share one stable producer.",
            )
        by_key: dict[str, str] = {}
        for request in requests:
            normalized = self._normalizers.normalize(
                version=CURRENT_NORMALIZATION_VERSION,
                algorithm=CURRENT_HASH_ALGORITHM,
                producer_id=request.producer_id,
                envelope=request.envelope,
            )
            prior = by_key.setdefault(
                request.idempotency_key,
                normalized.content_hash,
            )
            if prior != normalized.content_hash:
                raise HubRuntimeError(
                    HUB_EXPERIENCE_BATCH_INVALID,
                    "One batch contains different content for the same key.",
                )

    @staticmethod
    def _set_meta(
        connection: sqlite3.Connection,
        key: str,
        value: str,
    ) -> None:
        connection.execute(
            """
            INSERT INTO journal_meta(key, value) VALUES(?, ?)
            ON CONFLICT(key) DO UPDATE SET value = excluded.value
            """,
            (key, value),
        )

    @staticmethod
    def _meta_int(connection: sqlite3.Connection, key: str) -> int:
        row = connection.execute(
            "SELECT value FROM journal_meta WHERE key = ?",
            (key,),
        ).fetchone()
        return int(row["value"]) if row is not None else 0


class _BatchConflictRollback(Exception):
    pass


def _utf8_end(raw: bytes, end: int) -> int:
    while end < len(raw) and end > 0 and raw[end] & 0xC0 == 0x80:
        end -= 1
    return end


def _split_payload(raw: bytes, *, entry_id: str, budget: int) -> tuple[bytes, ...]:
    parts: list[bytes] = []
    offset = 0
    while offset < len(raw):
        def encode(end: int) -> bytes:
            chunk = raw[offset:end]
            return _strict_json_bytes({
                "payload_version": EXPERIENCE_PAYLOAD_VERSION, "entry_id": entry_id,
                "part_index": len(parts), "offset": offset, "end_offset": end,
                "sha256": hashlib.sha256(chunk).hexdigest(), "text": chunk.decode("utf-8"),
            })

        low, high = offset + 1, min(len(raw), offset + budget)
        selected_end = offset
        selected_payload = b""
        while low <= high:
            middle = (low + high) // 2
            end = _utf8_end(raw, middle)
            if end <= offset:
                low = middle + 1
                continue
            payload = encode(end)
            # Account for the SQL sequence/index/offset outside the part blob.
            if len(payload) + 64 <= budget:
                selected_end, selected_payload = end, payload
                low = middle + 1
            else:
                high = middle - 1
        if selected_end <= offset:
            raise HubRuntimeError(HUB_EXPERIENCE_PAYLOAD_TOO_LARGE, "Experience part metadata cannot fit its physical record budget.")
        parts.append(selected_payload)
        offset = selected_end
    return tuple(parts)


def _conflict_id(
    producer_id: str,
    idempotency_key: str,
    attempted_hash: str,
) -> ExperienceConflictId:
    digest = hashlib.sha256(
        f"{producer_id}\0{idempotency_key}\0{attempted_hash}".encode("utf-8")
    ).hexdigest()[:32]
    return f"xcf_{digest}"


def _optional_iso(value: datetime | None) -> str | None:
    return value.isoformat() if value is not None else None


def _optional_text(value: Any) -> str | None:
    return str(value) if value is not None else None


def _safe_row_text(row: sqlite3.Row, key: str) -> str | None:
    try:
        value = row[key]
    except (IndexError, KeyError, TypeError):
        return None
    return str(value) if value is not None else None


def _safe_row_int(row: sqlite3.Row, key: str, *, default: int) -> int:
    try:
        return int(row[key])
    except (IndexError, KeyError, TypeError, ValueError, OverflowError):
        return default


def _row_bytes(row: sqlite3.Row, key: str) -> bytes:
    try:
        value = row[key]
    except (IndexError, KeyError, TypeError):
        return b""
    if isinstance(value, bytes):
        return value
    if isinstance(value, str):
        return value.encode("utf-8", errors="surrogatepass")
    return repr(value).encode("utf-8", errors="backslashreplace")


def _row_hash_algorithm(row: sqlite3.Row) -> Literal["sha256"]:
    value = str(row["hash_algorithm"])
    if value != CURRENT_HASH_ALGORITHM:
        raise HubRuntimeError(
            HUB_EXPERIENCE_CORRUPTED,
            f"Unsupported stored experience hash algorithm: {value}",
        )
    return CURRENT_HASH_ALGORITHM
