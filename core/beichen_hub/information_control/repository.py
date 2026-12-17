from __future__ import annotations

import sqlite3
from datetime import datetime
from typing import Any

from ..contracts.common import ensure_utc, utc_now
from ..errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from ..experience_journal.contracts import ExperienceReceipt
from ..xingshi_graph.codec import EncodedPayload, PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .contracts import (
    ChannelNormalizedInformation,
    FinalStandardInformation,
    InformationDirection,
)
from .state import (
    ExperienceBoundaryKind,
    InformationRecord,
    InformationRecordStatus,
    transition_is_legal,
)


INFORMATION_NOT_FOUND = "beichen.information_control.not_found"
INFORMATION_STATE_CONFLICT = "beichen.information_control.state_conflict"
INFORMATION_IDEMPOTENCY_CONFLICT = "beichen.information_control.idempotency_conflict"
INFORMATION_PAYLOAD_CORRUPT = "beichen.information_control.payload_corrupt"
_DIALOGUE_RECORD_BYTES = 256 * 1024


_SELECT_RECORD = """
SELECT
    r.*,
    b.boundary_kind AS stored_boundary_kind,
    b.boundary_at AS stored_boundary_at,
    b.information_id AS boundary_information_id
FROM information_records AS r
LEFT JOIN experience_boundaries AS b
    ON b.experience_order = r.experience_order
"""


class SQLiteInformationControlRepository:
    """Persists admission, experience boundaries, and M01 delivery state."""

    def __init__(self, database: SQLiteDatabase, codec: PayloadCodec) -> None:
        self._database = database
        self._codec = codec

    def register_admission(
        self,
        information: ChannelNormalizedInformation,
        *,
        event_id: str,
        run_id: str,
        admitted_at: datetime | None = None,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            return self.register_admission_in_transaction(
                connection,
                information,
                event_id=event_id,
                run_id=run_id,
                admitted_at=admitted_at,
            )

    def register_admission_in_transaction(
        self,
        connection: sqlite3.Connection,
        information: ChannelNormalizedInformation,
        *,
        event_id: str,
        run_id: str,
        admitted_at: datetime | None = None,
    ) -> InformationRecord:
        if information.direction != InformationDirection.INBOUND:
            raise ValueError("durable admission requires inbound information")
        if not event_id or not run_id:
            raise ValueError("admission event_id and run_id cannot be empty")
        encoded = self._codec.encode(information.model_dump(mode="json"))
        existing = self._find_by_idempotency_in_transaction(
            connection,
            direction=InformationDirection.INBOUND,
            idempotency_key=information.idempotency_key,
        )
        if existing is not None:
            return self._resolve_registration_replay(
                connection,
                existing,
                encoded=encoded,
                information_id=information.information_id,
                run_id=run_id,
                event_id=event_id,
                collision_code=INFORMATION_IDEMPOTENCY_CONFLICT,
            )

        collision = connection.execute(
            _SELECT_RECORD + " WHERE r.information_id = ? OR r.event_id = ? LIMIT 1",
            (information.information_id, event_id),
        ).fetchone()
        if collision is not None:
            return self._resolve_registration_replay(
                connection,
                collision,
                encoded=encoded,
                information_id=information.information_id,
                run_id=run_id,
                event_id=event_id,
                collision_code=INFORMATION_IDEMPOTENCY_CONFLICT,
            )

        event = connection.execute(
            "SELECT run_id FROM inbound_events WHERE event_id = ?",
            (event_id,),
        ).fetchone()
        if event is None or str(event["run_id"]) != run_id:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Admission must reference the durable inbound event and its run.",
            )
        now = ensure_utc(admitted_at) if admitted_at is not None else utc_now()
        connection.execute(
            """
            INSERT INTO information_records(
                information_id, direction, event_id, response_id, run_id,
                path_key, idempotency_key, status, revision,
                channel_payload_codec, channel_payload,
                channel_payload_sha256, channel_payload_bytes,
                created_at, updated_at
            ) VALUES(?, ?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                information.information_id,
                information.direction.value,
                event_id,
                run_id,
                information.path.path_key,
                information.idempotency_key,
                InformationRecordStatus.ADMITTED.value,
                1,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                now.isoformat(),
                now.isoformat(),
            ),
        )
        return self._registered_record(
            information, encoded, run_id=run_id, event_id=event_id, now=now,
        )

    def claim_inbound(
        self,
        event_id: str,
        run_id: str,
        received_at: datetime,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            return self.claim_inbound_in_transaction(
                connection,
                event_id,
                run_id,
                received_at,
            )

    def claim_inbound_in_transaction(
        self,
        connection: sqlite3.Connection,
        event_id: str,
        run_id: str,
        received_at: datetime,
    ) -> InformationRecord:
        boundary_at = ensure_utc(received_at)
        row = connection.execute(
            _SELECT_RECORD + " WHERE r.direction = 'inbound' AND r.event_id = ?",
            (event_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                INFORMATION_NOT_FOUND,
                "Inbound admission was not found.",
            )
        if str(row["run_id"]) != run_id:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Inbound admission belongs to a different run.",
            )
        current = self._decode(row)
        if current.boundary_at is not None:
            return current
        if current.status != InformationRecordStatus.ADMITTED:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Inbound admission cannot be claimed from its current state.",
            )
        experience_order = self._allocate_boundary(
            connection,
            information_id=current.information_id,
            kind=ExperienceBoundaryKind.RECEIVED,
            boundary_at=boundary_at,
        )
        updated_at = utc_now()
        cursor = connection.execute(
            """
            UPDATE information_records
            SET status = ?, revision = ?, boundary_at = ?,
                experience_order = ?, updated_at = ?
            WHERE information_id = ? AND revision = ? AND status = ?
                AND boundary_at IS NULL AND experience_order IS NULL
            """,
            (
                InformationRecordStatus.CLAIMED.value,
                current.revision + 1,
                boundary_at.isoformat(),
                experience_order,
                updated_at.isoformat(),
                current.information_id,
                current.revision,
                InformationRecordStatus.ADMITTED.value,
            ),
        )
        self._require_single_cas(cursor)
        return current.model_copy(
            update={
                "status": InformationRecordStatus.CLAIMED,
                "revision": current.revision + 1,
                "boundary_kind": ExperienceBoundaryKind.RECEIVED,
                "boundary_at": boundary_at,
                "experience_order": experience_order,
                "updated_at": updated_at,
            },
        )

    def register_outbound_boundary(
        self,
        information: ChannelNormalizedInformation,
        *,
        response_id: str,
        run_id: str,
        sent_at: datetime,
    ) -> InformationRecord:
        if information.direction != InformationDirection.OUTBOUND:
            raise ValueError("outbound boundary requires outbound information")
        if not response_id or not run_id:
            raise ValueError("outbound response_id and run_id cannot be empty")
        encoded = self._codec.encode(information.model_dump(mode="json"))
        boundary_at = ensure_utc(sent_at)
        with self._database.transaction() as connection:
            existing = self._find_by_idempotency_in_transaction(
                connection,
                direction=InformationDirection.OUTBOUND,
                idempotency_key=information.idempotency_key,
            )
            if existing is not None:
                return self._resolve_registration_replay(
                    connection,
                    existing,
                    encoded=encoded,
                    information_id=information.information_id,
                    run_id=run_id,
                    response_id=response_id,
                    collision_code=INFORMATION_IDEMPOTENCY_CONFLICT,
                )
            collision = connection.execute(
                _SELECT_RECORD
                + " WHERE r.information_id = ? OR r.response_id = ? LIMIT 1",
                (information.information_id, response_id),
            ).fetchone()
            if collision is not None:
                return self._resolve_registration_replay(
                    connection,
                    collision,
                    encoded=encoded,
                    information_id=information.information_id,
                    run_id=run_id,
                    response_id=response_id,
                    collision_code=INFORMATION_IDEMPOTENCY_CONFLICT,
                )
            response = connection.execute(
                "SELECT run_id FROM response_outbox WHERE response_id = ?",
                (response_id,),
            ).fetchone()
            if response is None or str(response["run_id"]) != run_id:
                raise HubRuntimeError(
                    INFORMATION_STATE_CONFLICT,
                    "Outbound boundary must reference its durable response.",
                )
            now = utc_now()
            connection.execute(
                """
                INSERT INTO information_records(
                    information_id, direction, event_id, response_id, run_id,
                    path_key, idempotency_key, status, revision,
                    channel_payload_codec, channel_payload,
                    channel_payload_sha256, channel_payload_bytes,
                    created_at, updated_at
                ) VALUES(?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    information.information_id,
                    information.direction.value,
                    response_id,
                    run_id,
                    information.path.path_key,
                    information.idempotency_key,
                    InformationRecordStatus.ADMITTED.value,
                    1,
                    encoded.codec,
                    encoded.payload,
                    encoded.sha256,
                    encoded.uncompressed_bytes,
                    now.isoformat(),
                    now.isoformat(),
                ),
            )
            experience_order = self._allocate_boundary(
                connection,
                information_id=information.information_id,
                kind=ExperienceBoundaryKind.SENT,
                boundary_at=boundary_at,
            )
            cursor = connection.execute(
                """
                UPDATE information_records
                SET status = ?, revision = 2, boundary_at = ?,
                    experience_order = ?, updated_at = ?
                WHERE information_id = ? AND revision = 1 AND status = ?
                """,
                (
                    InformationRecordStatus.CLAIMED.value,
                    boundary_at.isoformat(),
                    experience_order,
                    now.isoformat(),
                    information.information_id,
                    InformationRecordStatus.ADMITTED.value,
                ),
            )
            self._require_single_cas(cursor)
            return self._registered_record(
                information, encoded, run_id=run_id, response_id=response_id,
                now=now, boundary_at=boundary_at, experience_order=experience_order,
            )

    def register_internal_boundary(
        self,
        information: ChannelNormalizedInformation,
        *,
        observed_at: datetime,
        run_id: str | None = None,
    ) -> InformationRecord:
        if information.direction != InformationDirection.INTERNAL:
            raise ValueError("internal boundary requires internal information")
        encoded = self._codec.encode(information.model_dump(mode="json"))
        boundary_at = ensure_utc(observed_at)
        with self._database.transaction() as connection:
            existing = self._find_by_idempotency_in_transaction(
                connection,
                direction=InformationDirection.INTERNAL,
                idempotency_key=information.idempotency_key,
            )
            if existing is not None:
                return self._resolve_registration_replay(
                    connection,
                    existing,
                    encoded=encoded,
                    information_id=information.information_id,
                    run_id=run_id,
                    collision_code=INFORMATION_IDEMPOTENCY_CONFLICT,
                )
            collision = connection.execute(
                _SELECT_RECORD + " WHERE r.information_id = ? LIMIT 1",
                (information.information_id,),
            ).fetchone()
            if collision is not None:
                return self._resolve_registration_replay(
                    connection,
                    collision,
                    encoded=encoded,
                    information_id=information.information_id,
                    run_id=run_id,
                    collision_code=INFORMATION_IDEMPOTENCY_CONFLICT,
                )
            now = utc_now()
            connection.execute(
                """
                INSERT INTO information_records(
                    information_id, direction, event_id, response_id, run_id,
                    path_key, idempotency_key, status, revision,
                    channel_payload_codec, channel_payload,
                    channel_payload_sha256, channel_payload_bytes,
                    created_at, updated_at
                ) VALUES(?, ?, NULL, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    information.information_id,
                    information.direction.value,
                    run_id,
                    information.path.path_key,
                    information.idempotency_key,
                    InformationRecordStatus.ADMITTED.value,
                    1,
                    encoded.codec,
                    encoded.payload,
                    encoded.sha256,
                    encoded.uncompressed_bytes,
                    now.isoformat(),
                    now.isoformat(),
                ),
            )
            experience_order = self._allocate_boundary(
                connection,
                information_id=information.information_id,
                kind=ExperienceBoundaryKind.OBSERVED,
                boundary_at=boundary_at,
            )
            cursor = connection.execute(
                """
                UPDATE information_records
                SET status = ?, revision = 2, boundary_at = ?,
                    experience_order = ?, updated_at = ?
                WHERE information_id = ? AND revision = 1 AND status = ?
                """,
                (
                    InformationRecordStatus.CLAIMED.value,
                    boundary_at.isoformat(),
                    experience_order,
                    now.isoformat(),
                    information.information_id,
                    InformationRecordStatus.ADMITTED.value,
                ),
            )
            self._require_single_cas(cursor)
            return self._registered_record(
                information, encoded, run_id=run_id, now=now,
                boundary_at=boundary_at, experience_order=experience_order,
            )

    def query(
        self,
        information_id: str | None = None,
        *,
        event_id: str | None = None,
        response_id: str | None = None,
    ) -> InformationRecord | None:
        selectors = tuple(
            value
            for value in (information_id, event_id, response_id)
            if value is not None
        )
        if len(selectors) != 1:
            raise ValueError("query requires exactly one information selector")
        if information_id is not None:
            condition, parameter = "r.information_id = ?", information_id
        elif event_id is not None:
            condition, parameter = "r.event_id = ?", event_id
        else:
            assert response_id is not None
            condition, parameter = "r.response_id = ?", response_id
        row = self._database.read_one(
            _SELECT_RECORD + f" WHERE {condition}",
            (parameter,),
        )
        if row is None:
            return None
        try:
            return self._decode(row)
        except Exception as exc:
            return self._isolate_corrupt_row(str(row["information_id"]), exc)

    def recent_dialogue_before(
        self, *, path_key: str, experience_order: int, limit: int,
    ) -> list[InformationRecord]:
        """Read only prior, journaled dialogue candidates on one exact path."""
        if not 1 <= limit <= 50:
            raise ValueError("dialogue candidate limit is invalid")
        rows = self._database.read_all(
            _SELECT_RECORD + """
            WHERE r.path_key = ?1 AND r.experience_order < ?2 AND r.status = 'journaled'
              AND r.direction IN ('inbound', 'outbound')
              AND r.channel_payload_bytes BETWEEN 1 AND ?3 AND length(r.channel_payload) <= ?3
              AND r.final_payload_bytes BETWEEN 1 AND ?3 AND length(r.final_payload) <= ?3
              AND r.journal_receipt_bytes BETWEEN 1 AND ?3 AND length(r.journal_receipt) <= ?3
            ORDER BY r.created_at DESC, r.information_id DESC LIMIT ?4
            """,
            (path_key, experience_order, _DIALOGUE_RECORD_BYTES, limit),
        )
        records: list[InformationRecord] = []
        for row in rows:
            try:
                records.append(self._decode(row))
            except (HubRuntimeError, TypeError, ValueError):
                # This projection never repairs or replaces a damaged record.
                continue
        return sorted(records, key=lambda record: record.experience_order or 0, reverse=True)

    def audit_archive_source(self, information_id: str) -> dict[str, Any] | None:
        """Passive copy source; unlike query(), never isolates or rewrites damage."""
        row = self._database.read_one(
            """SELECT * FROM information_records WHERE information_id=?
               AND channel_payload_bytes BETWEEN 1 AND 16777216
               AND final_payload_bytes BETWEEN 1 AND 16777216
               AND journal_receipt_bytes BETWEEN 1 AND 16777216
               AND length(channel_payload)<=16842752 AND length(final_payload)<=16842752
               AND length(journal_receipt)<=16842752""", (information_id,),
        )
        if row is None:
            return None
        return {
            "information_id": str(row["information_id"]), "final_hash": row["final_hash"],
            "status": str(row["status"]), "direction": str(row["direction"]),
            "run_id": row["run_id"], "error_code": row["error_code"],
            "payloads": {
                name: {
                    "codec": row[f"{prefix}_codec"], "payload": bytes(row[prefix]),
                    "sha256": row[f"{prefix}_sha256"], "bytes": row[f"{prefix}_bytes"],
                }
                for name, prefix in (("channel", "channel_payload"), ("final", "final_payload"),
                                     ("journal_receipt", "journal_receipt"))
            },
        }

    def finalize(
        self,
        information_id: str,
        final_information: FinalStandardInformation,
        *,
        expected_revision: int,
        _current: InformationRecord | None = None,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            current = self._current_record(
                connection,
                information_id,
                _current,
            )
            if current.final_hash is not None:
                if current.final_hash == final_information.final_hash:
                    return current
                self._require_expected_revision(current, expected_revision)
                return self._mark_conflict_in_transaction(
                    connection,
                    current,
                    error_code="information.final_hash_conflict",
                    error_message=(
                        "The final information hash differs from the stored final."
                    ),
                )
            self._require_expected_revision(current, expected_revision)
            self._validate_final(current, final_information)
            self._require_transition(
                current,
                InformationRecordStatus.STANDARDIZED,
            )
            encoded = self._codec.encode(final_information.model_dump(mode="json"))
            updated_at = utc_now()
            cursor = connection.execute(
                """
                UPDATE information_records
                SET status = ?, revision = ?, final_payload_codec = ?,
                    final_payload = ?, final_payload_sha256 = ?,
                    final_payload_bytes = ?, final_hash = ?,
                    error_code = NULL, error_message = NULL, updated_at = ?
                WHERE information_id = ? AND revision = ? AND status = ?
                    AND final_payload IS NULL AND final_hash IS NULL
                """,
                (
                    InformationRecordStatus.STANDARDIZED.value,
                    current.revision + 1,
                    encoded.codec,
                    encoded.payload,
                    encoded.sha256,
                    encoded.uncompressed_bytes,
                    final_information.final_hash,
                    updated_at.isoformat(),
                    information_id,
                    current.revision,
                    current.status.value,
                ),
            )
            if cursor.rowcount != 1:
                latest = self._require_decoded_in_transaction(connection, information_id)
                if latest.final_hash == final_information.final_hash:
                    return latest
                self._require_single_cas(cursor)
            return current.model_copy(
                update={
                    "status": InformationRecordStatus.STANDARDIZED,
                    "revision": current.revision + 1,
                    "final_information": final_information,
                    "final_payload_sha256": encoded.sha256,
                    "final_hash": final_information.final_hash,
                    "error_code": None,
                    "error_message": None,
                    "updated_at": updated_at,
                },
            )

    def mark_journal_pending(
        self,
        information_id: str,
        *,
        expected_revision: int,
        _current: InformationRecord | None = None,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            current = self._current_record(
                connection,
                information_id,
                _current,
            )
            if current.status in {
                InformationRecordStatus.JOURNAL_PENDING,
                InformationRecordStatus.JOURNALED,
            }:
                return current
            self._require_expected_revision(current, expected_revision)
            self._require_transition(
                current,
                InformationRecordStatus.JOURNAL_PENDING,
            )
            return self._write_status_transition(
                connection,
                current,
                target=InformationRecordStatus.JOURNAL_PENDING,
            )

    def mark_journaled(
        self,
        information_id: str,
        receipt: ExperienceReceipt,
        *,
        expected_revision: int,
        _current: InformationRecord | None = None,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            current = self._current_record(
                connection,
                information_id,
                _current,
            )
            if current.journal_receipt is not None:
                if self._same_receipt(current.journal_receipt, receipt):
                    return current
                self._require_expected_revision(current, expected_revision)
                return self._mark_conflict_in_transaction(
                    connection,
                    current,
                    error_code="information.journal_receipt_conflict",
                    error_message="The M01 receipt differs from the stored receipt.",
                )
            self._require_expected_revision(current, expected_revision)
            self._require_transition(
                current,
                InformationRecordStatus.JOURNALED,
            )
            encoded = self._codec.encode(receipt.model_dump(mode="json"))
            updated_at = utc_now()
            cursor = connection.execute(
                """
                UPDATE information_records
                SET status = ?, revision = ?, journal_receipt_codec = ?,
                    journal_receipt = ?, journal_receipt_sha256 = ?,
                    journal_receipt_bytes = ?, error_code = NULL,
                    error_message = NULL, updated_at = ?
                WHERE information_id = ? AND revision = ? AND status = ?
                    AND journal_receipt IS NULL
                """,
                (
                    InformationRecordStatus.JOURNALED.value,
                    current.revision + 1,
                    encoded.codec,
                    encoded.payload,
                    encoded.sha256,
                    encoded.uncompressed_bytes,
                    updated_at.isoformat(),
                    information_id,
                    current.revision,
                    current.status.value,
                ),
            )
            if cursor.rowcount != 1:
                latest = self._require_decoded_in_transaction(connection, information_id)
                if latest.journal_receipt is not None and self._same_receipt(
                    latest.journal_receipt, receipt,
                ):
                    return latest
                self._require_single_cas(cursor)
            return current.model_copy(
                update={
                    "status": InformationRecordStatus.JOURNALED,
                    "revision": current.revision + 1,
                    "journal_receipt": receipt,
                    "journal_receipt_sha256": encoded.sha256,
                    "error_code": None,
                    "error_message": None,
                    "updated_at": updated_at,
                },
            )

    def mark_conflict(
        self,
        information_id: str,
        *,
        expected_revision: int,
        error_code: str,
        error_message: str | None = None,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            current = self._require_decoded_in_transaction(
                connection,
                information_id,
            )
            if (
                current.status == InformationRecordStatus.CONFLICT
                and current.error_code == error_code
                and current.error_message == error_message
            ):
                return current
            self._require_expected_revision(current, expected_revision)
            return self._mark_conflict_in_transaction(
                connection,
                current,
                error_code=error_code,
                error_message=error_message,
            )

    def mark_failed(
        self,
        information_id: str,
        *,
        expected_revision: int,
        error_code: str,
        error_message: str | None = None,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            current = self._require_decoded_in_transaction(
                connection,
                information_id,
            )
            if (
                current.status == InformationRecordStatus.FAILED
                and current.error_code == error_code
                and current.error_message == error_message
            ):
                return current
            self._require_expected_revision(current, expected_revision)
            self._require_transition(current, InformationRecordStatus.FAILED)
            return self._write_status_transition(
                connection,
                current,
                target=InformationRecordStatus.FAILED,
                error_code=error_code,
                error_message=error_message,
            )

    def list_pending_journal(
        self,
        *,
        limit: int = 100,
        after_experience_order: int = 0,
    ) -> tuple[InformationRecord, ...]:
        if isinstance(limit, bool) or limit < 1 or limit > 1_000:
            raise ValueError("pending journal limit must be between 1 and 1000")
        rows = self._database.read_all(
            _SELECT_RECORD
            + """
            WHERE r.status IN ('standardized', 'journal_pending')
              AND r.experience_order > ?
            ORDER BY r.experience_order, r.information_id
            LIMIT ?
            """,
            (after_experience_order, limit),
        )
        pending: list[InformationRecord] = []
        for row in rows:
            try:
                pending.append(self._decode(row))
            except Exception as exc:
                self._isolate_corrupt_row(str(row["information_id"]), exc)
        return tuple(pending)

    def record_journal_error(self, information_id: str, *, error_code: str, error_message: str) -> None:
        # A delivery error is not a failed/consumed final record. Keep its full
        # payload and recoverable status, with an owner-visible durable reason.
        with self._database.transaction() as connection:
            connection.execute(
                """UPDATE information_records SET error_code=?, error_message=?
                   WHERE information_id=? AND status IN ('standardized','journal_pending')""",
                (error_code, error_message[:2048], information_id),
            )

    def pending_journal_health(self) -> dict[str, object]:
        rows = self._database.read_all(
            """SELECT information_id, experience_order, error_code FROM information_records
               WHERE status IN ('standardized','journal_pending') AND error_code IS NOT NULL
               ORDER BY experience_order LIMIT 20""",
        )
        count = self._database.read_one(
            "SELECT count(*) AS count FROM information_records WHERE status IN ('standardized','journal_pending')",
        )
        return {"pending_count": int(count["count"]), "blocked_records": [dict(row) for row in rows]}

    def _find_by_idempotency_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        direction: InformationDirection,
        idempotency_key: str,
    ) -> sqlite3.Row | None:
        return connection.execute(
            _SELECT_RECORD + " WHERE r.direction = ? AND r.idempotency_key = ?",
            (direction.value, idempotency_key),
        ).fetchone()

    def _resolve_registration_replay(
        self,
        connection: sqlite3.Connection,
        row: sqlite3.Row,
        *,
        encoded: EncodedPayload,
        information_id: str,
        run_id: str | None,
        event_id: str | None = None,
        response_id: str | None = None,
        collision_code: str,
    ) -> InformationRecord:
        current = self._decode(row)
        if (
            str(row["channel_payload_sha256"]) == encoded.sha256
            and current.information_id == information_id
            and current.run_id == run_id
            and (event_id is None or current.event_id == event_id)
            and (response_id is None or current.response_id == response_id)
        ):
            return current
        if current.status in {
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }:
            return current
        return self._mark_conflict_in_transaction(
            connection,
            current,
            error_code=collision_code,
            error_message=(
                "The information identity or idempotency key has different content."
            ),
        )

    def _allocate_boundary(
        self,
        connection: sqlite3.Connection,
        *,
        information_id: str,
        kind: ExperienceBoundaryKind,
        boundary_at: datetime,
    ) -> int:
        cursor = connection.execute(
            """
            INSERT INTO experience_boundaries(
                boundary_kind, boundary_at, information_id
            ) VALUES(?, ?, ?)
            """,
            (kind.value, boundary_at.isoformat(), information_id),
        )
        if cursor.lastrowid is None:
            raise HubRuntimeError(
                HUB_STATE_DATABASE_FAILED,
                "Experience boundary order was not allocated.",
            )
        return int(cursor.lastrowid)

    def _mark_conflict_in_transaction(
        self,
        connection: sqlite3.Connection,
        current: InformationRecord,
        *,
        error_code: str,
        error_message: str | None,
    ) -> InformationRecord:
        self._require_transition(current, InformationRecordStatus.CONFLICT)
        return self._write_status_transition(
            connection,
            current,
            target=InformationRecordStatus.CONFLICT,
            error_code=error_code,
            error_message=error_message,
        )

    def _write_status_transition(
        self,
        connection: sqlite3.Connection,
        current: InformationRecord,
        *,
        target: InformationRecordStatus,
        error_code: str | None = None,
        error_message: str | None = None,
    ) -> InformationRecord:
        updated_at = utc_now()
        cursor = connection.execute(
            """
            UPDATE information_records
            SET status = ?, revision = ?, error_code = ?, error_message = ?,
                updated_at = ?
            WHERE information_id = ? AND revision = ? AND status = ?
            """,
            (
                target.value,
                current.revision + 1,
                error_code,
                error_message,
                updated_at.isoformat(),
                current.information_id,
                current.revision,
                current.status.value,
            ),
        )
        if cursor.rowcount != 1:
            if target == InformationRecordStatus.JOURNAL_PENDING:
                latest = self._require_decoded_in_transaction(
                    connection, current.information_id,
                )
                if latest.status in {
                    InformationRecordStatus.JOURNAL_PENDING,
                    InformationRecordStatus.JOURNALED,
                }:
                    return latest
            self._require_single_cas(cursor)
        return current.model_copy(
            update={
                "status": target,
                "revision": current.revision + 1,
                "error_code": error_code,
                "error_message": error_message,
                "updated_at": updated_at,
            },
        )

    @staticmethod
    def _registered_record(
        information: ChannelNormalizedInformation,
        encoded: EncodedPayload,
        *,
        run_id: str | None,
        now: datetime,
        event_id: str | None = None,
        response_id: str | None = None,
        boundary_at: datetime | None = None,
        experience_order: int | None = None,
    ) -> InformationRecord:
        claimed = experience_order is not None
        return InformationRecord(
            information_id=information.information_id,
            direction=information.direction,
            event_id=event_id,
            response_id=response_id,
            run_id=run_id,
            path_key=information.path.path_key,
            idempotency_key=information.idempotency_key,
            status=(InformationRecordStatus.CLAIMED if claimed
                    else InformationRecordStatus.ADMITTED),
            revision=2 if claimed else 1,
            channel_information=information,
            channel_payload_sha256=encoded.sha256,
            boundary_kind=(ExperienceBoundaryKind.for_direction(information.direction)
                           if claimed else None),
            boundary_at=boundary_at,
            experience_order=experience_order,
            created_at=now,
            updated_at=now,
        )

    def _current_record(
        self,
        connection: sqlite3.Connection,
        information_id: str,
        current: InformationRecord | None,
    ) -> InformationRecord:
        if current is None:
            return self._require_decoded_in_transaction(connection, information_id)
        if current.information_id != information_id:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "The current information belongs to a different record.",
            )
        return current

    def _require_decoded_in_transaction(
        self,
        connection: sqlite3.Connection,
        information_id: str,
    ) -> InformationRecord:
        row = connection.execute(
            _SELECT_RECORD + " WHERE r.information_id = ?",
            (information_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                INFORMATION_NOT_FOUND,
                "Information record was not found.",
            )
        return self._decode(row)

    def _decode(self, row: Any) -> InformationRecord:
        channel_payload = self._codec.decode(
            codec=str(row["channel_payload_codec"]),
            payload=bytes(row["channel_payload"]),
            sha256=str(row["channel_payload_sha256"]),
        )
        channel = ChannelNormalizedInformation.model_validate(channel_payload)
        final: FinalStandardInformation | None = None
        if row["final_payload_codec"] is not None:
            final_payload = self._codec.decode(
                codec=str(row["final_payload_codec"]),
                payload=bytes(row["final_payload"]),
                sha256=str(row["final_payload_sha256"]),
            )
            final = FinalStandardInformation.model_validate(final_payload)
        receipt: ExperienceReceipt | None = None
        if row["journal_receipt_codec"] is not None:
            receipt_payload = self._codec.decode(
                codec=str(row["journal_receipt_codec"]),
                payload=bytes(row["journal_receipt"]),
                sha256=str(row["journal_receipt_sha256"]),
            )
            receipt = ExperienceReceipt.model_validate(receipt_payload)

        boundary_kind: ExperienceBoundaryKind | None = None
        boundary_at: datetime | None = None
        experience_order = row["experience_order"]
        if experience_order is not None:
            if (
                row["stored_boundary_kind"] is None
                or row["stored_boundary_at"] is None
                or row["boundary_information_id"] != row["information_id"]
                or row["stored_boundary_at"] != row["boundary_at"]
            ):
                raise ValueError("stored experience boundary is inconsistent")
            boundary_kind = ExperienceBoundaryKind(str(row["stored_boundary_kind"]))
            boundary_at = self._parse_time(str(row["stored_boundary_at"]))

        return InformationRecord(
            information_id=str(row["information_id"]),
            direction=InformationDirection(str(row["direction"])),
            event_id=row["event_id"],
            response_id=row["response_id"],
            run_id=row["run_id"],
            path_key=str(row["path_key"]),
            idempotency_key=str(row["idempotency_key"]),
            status=InformationRecordStatus(str(row["status"])),
            revision=int(row["revision"]),
            channel_information=channel,
            channel_payload_sha256=str(row["channel_payload_sha256"]),
            boundary_kind=boundary_kind,
            boundary_at=boundary_at,
            experience_order=(
                int(experience_order) if experience_order is not None else None
            ),
            final_information=final,
            final_payload_sha256=row["final_payload_sha256"],
            final_hash=row["final_hash"],
            journal_receipt=receipt,
            journal_receipt_sha256=row["journal_receipt_sha256"],
            error_code=row["error_code"],
            error_message=row["error_message"],
            created_at=self._parse_time(str(row["created_at"])),
            updated_at=self._parse_time(str(row["updated_at"])),
        )

    def _isolate_corrupt_row(
        self,
        information_id: str,
        exc: Exception,
    ) -> InformationRecord:
        with self._database.transaction() as connection:
            row = connection.execute(
                _SELECT_RECORD + " WHERE r.information_id = ?",
                (information_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(
                    INFORMATION_NOT_FOUND,
                    "Information record was not found.",
                )
            if (
                str(row["status"]) == InformationRecordStatus.FAILED.value
                and row["error_code"] == INFORMATION_PAYLOAD_CORRUPT
            ):
                return self._decode_failed_placeholder(row, now=utc_now())
            revision = int(row["revision"])
            now = utc_now()
            cursor = connection.execute(
                """
                UPDATE information_records
                SET status = 'failed', revision = ?, error_code = ?,
                    error_message = ?, updated_at = ?
                WHERE information_id = ? AND revision = ?
                """,
                (
                    revision + 1,
                    INFORMATION_PAYLOAD_CORRUPT,
                    f"Stored information payload is invalid ({type(exc).__name__}).",
                    now.isoformat(),
                    information_id,
                    revision,
                ),
            )
            self._require_single_cas(cursor)
            failed = connection.execute(
                _SELECT_RECORD + " WHERE r.information_id = ?",
                (information_id,),
            ).fetchone()
            if failed is None:
                raise AssertionError("isolated information row disappeared")
            return self._decode_failed_placeholder(failed, now=now)

    def _decode_failed_placeholder(
        self,
        row: Any,
        *,
        now: datetime,
    ) -> InformationRecord:
        created_at = self._safe_time(row["created_at"], fallback=now)
        updated_at = self._safe_time(row["updated_at"], fallback=now)
        if updated_at < created_at:
            updated_at = created_at
        boundary_kind: ExperienceBoundaryKind | None = None
        boundary_at: datetime | None = None
        experience_order: int | None = None
        try:
            if (
                row["experience_order"] is not None
                and row["stored_boundary_kind"] is not None
                and row["stored_boundary_at"] == row["boundary_at"]
                and row["boundary_information_id"] == row["information_id"]
            ):
                boundary_kind = ExperienceBoundaryKind(str(row["stored_boundary_kind"]))
                boundary_at = self._parse_time(str(row["stored_boundary_at"]))
                experience_order = int(row["experience_order"])
        except (TypeError, ValueError):
            boundary_kind = None
            boundary_at = None
            experience_order = None
        channel_hash = str(row["channel_payload_sha256"])
        if len(channel_hash) != 64 or any(
            character not in "0123456789abcdef" for character in channel_hash
        ):
            channel_hash = "0" * 64
        return InformationRecord(
            information_id=str(row["information_id"]) or "damaged-information",
            direction=InformationDirection(str(row["direction"])),
            event_id=row["event_id"],
            response_id=row["response_id"],
            run_id=row["run_id"],
            path_key=str(row["path_key"]) or "damaged-path",
            idempotency_key=(str(row["idempotency_key"]) or "damaged-idempotency"),
            status=InformationRecordStatus.FAILED,
            revision=int(row["revision"]),
            channel_information=None,
            channel_payload_sha256=channel_hash,
            boundary_kind=boundary_kind,
            boundary_at=boundary_at,
            experience_order=experience_order,
            final_information=None,
            final_payload_sha256=self._safe_hash(row["final_payload_sha256"]),
            final_hash=self._safe_hash(row["final_hash"]),
            journal_receipt=None,
            journal_receipt_sha256=self._safe_hash(row["journal_receipt_sha256"]),
            error_code=INFORMATION_PAYLOAD_CORRUPT,
            error_message=str(row["error_message"]),
            created_at=created_at,
            updated_at=updated_at,
        )

    @staticmethod
    def _validate_final(
        current: InformationRecord,
        final: FinalStandardInformation,
    ) -> None:
        if current.channel_information is None:
            raise HubRuntimeError(
                INFORMATION_PAYLOAD_CORRUPT,
                "Damaged channel information cannot be finalized.",
            )
        for field_name in ChannelNormalizedInformation.model_fields:
            if field_name == "schema_name":
                continue
            if getattr(current.channel_information, field_name) != getattr(
                final,
                field_name,
            ):
                raise HubRuntimeError(
                    INFORMATION_STATE_CONFLICT,
                    "Final information changed its channel-normalized source.",
                )
        if (
            final.information_id != current.information_id
            or final.experience_order != current.experience_order
        ):
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Final information does not match the claimed boundary.",
            )
        expected_time = {
            InformationDirection.INBOUND: final.received_at,
            InformationDirection.OUTBOUND: final.sent_at,
            InformationDirection.INTERNAL: final.observed_at,
        }[current.direction]
        if expected_time != current.boundary_at:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Final information does not match the claimed boundary time.",
            )
        if final.runtime.run_id is not None and final.runtime.run_id != current.run_id:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Final information belongs to a different run.",
            )

    @staticmethod
    def _same_receipt(left: ExperienceReceipt, right: ExperienceReceipt) -> bool:
        return left.model_dump(mode="json", exclude={"status"}) == right.model_dump(
            mode="json",
            exclude={"status"},
        )

    @staticmethod
    def _require_expected_revision(
        current: InformationRecord,
        expected_revision: int,
    ) -> None:
        if current.revision != expected_revision:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Information state changed concurrently.",
                retryable=True,
            )

    @staticmethod
    def _require_transition(
        current: InformationRecord,
        target: InformationRecordStatus,
    ) -> None:
        if not transition_is_legal(current.status, target):
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                f"Information cannot transition from {current.status} to {target}.",
            )

    @staticmethod
    def _require_single_cas(cursor: sqlite3.Cursor) -> None:
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                INFORMATION_STATE_CONFLICT,
                "Information state changed concurrently.",
                retryable=True,
            )

    @staticmethod
    def _parse_time(value: str) -> datetime:
        return ensure_utc(datetime.fromisoformat(value.replace("Z", "+00:00")))

    @classmethod
    def _safe_time(cls, value: Any, *, fallback: datetime) -> datetime:
        try:
            return cls._parse_time(str(value))
        except (TypeError, ValueError):
            return fallback

    @staticmethod
    def _safe_hash(value: Any) -> str | None:
        if value is None:
            return None
        candidate = str(value)
        if len(candidate) == 64 and all(
            character in "0123456789abcdef" for character in candidate
        ):
            return candidate
        return None
