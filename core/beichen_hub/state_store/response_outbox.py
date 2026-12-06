from __future__ import annotations

import sqlite3
import json
from contextlib import ExitStack
from datetime import datetime, timedelta
from typing import Any
from uuid import uuid4

from ..contracts import (
    HubResponse,
    OutputDeliveryModality,
    ResponseDelivery,
    ResponseDeliveryResult,
    ResponseDeliveryStatus,
    ResponseId,
    canonical_json_hash,
    utc_now,
)
from ..errors import (
    HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
    HUB_RESPONSE_DELIVERY_NOT_FOUND,
    HUB_RESPONSE_EMISSION_CONFLICT,
    HUB_RESPONSE_OUTBOX_WRITE_FAILED,
    HubRuntimeError,
)
from ..run_repository import RunRepository
from ..xingshi_graph.codec import PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase, SQLiteTransactionAdmissionBusy
from ..framework_pdi import (
    PDI_ROUTE, PDI_DELIVERY_ADAPTER, matches_route, recoverable_preparation,
    storage_route, storage_instance, PDI_ROUTE_V2, host_storage_prefix,
)
from .run_repository import SQLiteRunRepository


def response_content_hash(response: HubResponse) -> str:
    return canonical_json_hash(
        {
            "run_id": response.run_id,
            "inbound_event_id": response.inbound_event_id,
            "kind": response.kind.value,
            "reply_target": response.reply_target.model_dump(mode="json"),
            "items": [item.model_dump(mode="json") for item in response.items],
            "metadata": response.metadata,
        }
    )


class FrameworkResponseClaimBusy(RuntimeError):
    """The framework claim was not admitted and did not change the outbox."""


class SQLiteResponseOutboxRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
    ) -> None:
        self._database = database
        self._codec = codec

    def formal_artifact_recovery_metadata(self, run_id: str) -> dict[str, Any]:
        """Inspect delivery columns only, including prepared/uncertain receipts."""
        row = self._database.read_one("""SELECT response_id,status,lease_id,
            prepared_delivery IS NOT NULL AS prepared FROM response_outbox
            WHERE run_id=? AND (status!='delivered' OR lease_id IS NOT NULL)
            ORDER BY sequence LIMIT 1""", (run_id,))
        if row is None:
            return {"protected": False}
        return {"protected": True, "status": row["status"], "leased": row["lease_id"] is not None,
                "prepared": bool(row["prepared"]), "response_id": row["response_id"]}

    def enqueue(
        self,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> HubResponse:
        try:
            with self._database.transaction() as connection:
                stored, _ = self._enqueue_in_transaction(
                    connection, response, emission_key=emission_key,
                )
            return stored
        except HubRuntimeError:
            raise
        except Exception as exc:
            raise HubRuntimeError(
                HUB_RESPONSE_OUTBOX_WRITE_FAILED,
                "The response could not be saved for delivery.",
            ) from exc

    def enqueue_for_run(
        self,
        run_repository: RunRepository,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> tuple[HubResponse, bool] | None:
        try:
            if not isinstance(run_repository, SQLiteRunRepository):
                raise ValueError("A SQLite response outbox requires its SQLite run repository.")
            return run_repository.enqueue_response_with_sequence(
                self._database,
                response,
                lambda connection, sequenced: self._enqueue_in_transaction(
                    connection, sequenced, emission_key=emission_key,
                ),
            )
        except HubRuntimeError:
            raise
        except Exception as exc:
            raise HubRuntimeError(
                HUB_RESPONSE_OUTBOX_WRITE_FAILED,
                "The response could not be saved for delivery.",
            ) from exc

    def _enqueue_in_transaction(
        self,
        connection: sqlite3.Connection,
        response: HubResponse,
        *,
        emission_key: str,
    ) -> tuple[HubResponse, bool]:
        content_hash = response_content_hash(response)
        existing = connection.execute(
            """
            SELECT * FROM response_outbox
            WHERE run_id = ? AND emission_key = ?
            """,
            (response.run_id, emission_key),
        ).fetchone()
        if existing is not None:
            stored = self._decode_response(existing)
            if (str(existing["content_hash"]) != content_hash
                    or response_content_hash(stored) != content_hash):
                raise HubRuntimeError(
                    HUB_RESPONSE_EMISSION_CONFLICT,
                    "The response emission key already has different content.",
                )
            return stored, False
        encoded = self._codec.encode(response.model_dump(mode="json"))
        delivery_adapter, delivery_instance = storage_route(response)
        now = utc_now().isoformat()
        connection.execute(
            """
            INSERT INTO response_outbox(
                response_id, run_id, sequence, adapter, instance_id,
                emission_key, content_hash, status, attempt_count,
                next_attempt_at, payload_codec, payload,
                payload_sha256, payload_bytes, created_at, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                response.response_id,
                response.run_id,
                response.sequence,
                delivery_adapter,
                delivery_instance,
                emission_key,
                content_hash,
                ResponseDeliveryStatus.PENDING.value,
                now,
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                response.created_at.isoformat(),
                now,
            ),
        )
        return response, True

    def claim_with_admission_timeout(
        self, *, admission_timeout_seconds: float, **scope: Any,
    ) -> tuple[ResponseDelivery, ...]:
        return self.claim(_admission_timeout_seconds=admission_timeout_seconds, **scope)

    def claim(
        self,
        *,
        consumer_id: str,
        lease_seconds: float,
        limit: int = 1,
        adapter: str | None = None,
        instance_id: str | None = None,
        run_id: str | None = None,
        framework_route: str | None = None,
        framework_host_device_id: str | None = None,
        framework_host_source_ref: dict | None = None,
        framework_target_source_ref: dict | None = None,
        _admission_timeout_seconds: float | None = None,
    ) -> tuple[ResponseDelivery, ...]:
        if framework_route is not None and (framework_route not in {"legacy", PDI_ROUTE,PDI_ROUTE_V2}
                or adapter != "yichen_framework" or instance_id is None):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        prefix=None
        if framework_route==PDI_ROUTE_V2:
            prefix=host_storage_prefix(framework_host_source_ref,framework_target_source_ref)
            if instance_id!=framework_host_source_ref["source_workspace_id"]:
                raise ValueError("framework.pdi_delivery_scope_invalid")
        elif framework_host_source_ref is not None or framework_target_source_ref is not None:
            raise ValueError("framework.pdi_delivery_scope_invalid")
        if framework_route == PDI_ROUTE and (not isinstance(framework_host_device_id, str)
                or len(framework_host_device_id) != 32
                or any(char not in "0123456789abcdef" for char in framework_host_device_id)):
            raise ValueError("framework.pdi_delivery_scope_invalid")
        now = utc_now()
        expires = now + timedelta(seconds=lease_seconds)
        transaction = (
            self._database.transaction() if _admission_timeout_seconds is None
            else self._database.transaction(admission_timeout_seconds=_admission_timeout_seconds)
        )
        with ExitStack() as stack:
            try:
                # Errors after admission may have effects and must not report a safe retry.
                connection = stack.enter_context(transaction)
            except SQLiteTransactionAdmissionBusy as exc:
                if _admission_timeout_seconds is None:
                    raise
                raise FrameworkResponseClaimBusy from exc
            connection.execute(
                """
                UPDATE response_outbox
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, next_attempt_at = ?,
                    last_error_code = ?, updated_at = ?
                WHERE status = ? AND lease_expires_at <= ?
                    AND publication_started_at IS NOT NULL
                """,
                (
                    ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value,
                    now.isoformat(),
                    "response_lease_expired_after_publication_started",
                    now.isoformat(),
                    ResponseDeliveryStatus.LEASED.value,
                    now.isoformat(),
                ),
            )
            connection.execute(
                """
                UPDATE response_outbox
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, updated_at = ?
                WHERE status = ? AND lease_expires_at <= ?
                    AND publication_started_at IS NULL
                """,
                (
                    ResponseDeliveryStatus.PENDING.value,
                    now.isoformat(),
                    ResponseDeliveryStatus.LEASED.value,
                    now.isoformat(),
                ),
            )
            clauses = [
                "o.status IN (?, ?)" if framework_route in {PDI_ROUTE,PDI_ROUTE_V2} else "o.status = ?",
                "o.next_attempt_at <= ?",
                """
                NOT EXISTS(
                    SELECT 1 FROM response_outbox earlier
                    WHERE (
                        (earlier.run_id = o.run_id AND earlier.sequence < o.sequence)
                        OR (
                            earlier.run_id != o.run_id AND earlier.rowid < o.rowid AND EXISTS(
                                SELECT 1 FROM runs previous_run, runs current_run
                                WHERE previous_run.run_id = earlier.run_id
                                  AND current_run.run_id = o.run_id
                                  AND previous_run.scheduling_key = current_run.scheduling_key
                            )
                        )
                    )
                    AND earlier.status IN (?, ?)
                )
                """,
            ]
            parameters: list[Any] = [
                ResponseDeliveryStatus.PENDING.value,
                *([ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value] if framework_route in {PDI_ROUTE,PDI_ROUTE_V2} else []),
                now.isoformat(),
                ResponseDeliveryStatus.PENDING.value,
                ResponseDeliveryStatus.LEASED.value,
            ]
            if framework_route == PDI_ROUTE:
                adapter, instance_id = PDI_DELIVERY_ADAPTER, storage_instance(instance_id, framework_host_device_id)
            elif framework_route==PDI_ROUTE_V2:
                adapter,instance_id=PDI_DELIVERY_ADAPTER,None
                clauses.extend(["o.instance_id >= ?","o.instance_id < ?"])
                parameters.extend([prefix,prefix[:-1]+";"])
            else:
                clauses.append("o.adapter <> ?")
                parameters.append(PDI_DELIVERY_ADAPTER)
            if adapter is not None:
                clauses.append("o.adapter = ?")
                parameters.append(adapter)
            if instance_id is not None:
                clauses.append("o.instance_id = ?")
                parameters.append(instance_id)
            if run_id is not None:
                clauses.append("o.run_id = ?")
                parameters.append(run_id)
            rows = connection.execute(
                f"""
                SELECT o.* FROM response_outbox o
                WHERE {" AND ".join(clauses)}
                ORDER BY o.rowid
                LIMIT ?
                """,
                (*parameters, limit),
            )
            deliveries: list[ResponseDelivery] = []
            for row in rows:
                if limit >= 0 and len(deliveries) >= limit:
                    break
                response = self._decode_response(row)
                prepared = self._prepared_delivery(row)
                if not matches_route(response, framework_route, framework_host_device_id):
                    continue
                if row["status"] != ResponseDeliveryStatus.PENDING.value and not (
                    framework_route in {PDI_ROUTE,PDI_ROUTE_V2} and recoverable_preparation(response, prepared)
                ):
                    continue
                lease_id = f"lease_{uuid4().hex}"
                connection.execute(
                    """
                    UPDATE response_outbox
                    SET status = ?, attempt_count = attempt_count + 1,
                        consumer_id = ?, lease_id = ?, lease_expires_at = ?,
                        updated_at = ?
                    WHERE response_id = ? AND status = ?
                    """,
                    (
                        ResponseDeliveryStatus.LEASED.value,
                        consumer_id,
                        lease_id,
                        expires.isoformat(),
                        now.isoformat(),
                        row["response_id"],
                        row["status"],
                    ),
                )
                deliveries.append(
                    ResponseDelivery(
                        response=response,
                        emission_key=str(row["emission_key"]),
                        status=ResponseDeliveryStatus.LEASED,
                        attempt_count=int(row["attempt_count"]) + 1,
                        consumer_id=consumer_id,
                        lease_id=lease_id,
                        lease_expires_at=expires,
                        prepared_delivery=prepared,
                    )
                )
            return tuple(deliveries)

    def save_preparation(
        self, response_id: ResponseId, *, consumer_id: str, lease_id: str,
        prepared_delivery: dict[str, Any],
    ) -> ResponseDeliveryResult:
        now = utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM response_outbox WHERE response_id = ?", (response_id,),
            ).fetchone()
            self._require_matching_lease(
                row, response_id=response_id, consumer_id=consumer_id, lease_id=lease_id,
            )
            if row["lease_expires_at"] is None or datetime.fromisoformat(row["lease_expires_at"]) <= now:
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
                    "The response preparation lease has expired.",
                )
            previous = self._prepared_delivery(row)
            if previous is not None and previous != prepared_delivery:
                raise HubRuntimeError(
                    HUB_RESPONSE_EMISSION_CONFLICT,
                    "The response already has a different delivery preparation.",
                )
            connection.execute(
                "UPDATE response_outbox SET prepared_delivery = COALESCE(prepared_delivery, ?), updated_at = ? WHERE response_id = ?",
                (json.dumps(prepared_delivery, ensure_ascii=False), now.isoformat(), response_id),
            )
            return ResponseDeliveryResult(
                response_id=response_id, status=ResponseDeliveryStatus.LEASED,
                response=self._decode_response(row), prepared_delivery=prepared_delivery,
            )

    @staticmethod
    def _prepared_delivery(row: sqlite3.Row) -> dict[str, Any] | None:
        value = row["prepared_delivery"]
        return json.loads(value) if value is not None else None

    def ack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        output_modality: OutputDeliveryModality | None = None,
    ) -> ResponseDeliveryResult:
        return self._finish(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            retryable=None,
            error_code=None,
            retry_delay_seconds=0,
            output_modality=output_modality,
        )

    def nack(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool,
        error_code: str | None = None,
        retry_delay_seconds: float = 0,
    ) -> ResponseDeliveryResult:
        return self._finish(
            response_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            retryable=retryable,
            error_code=error_code,
            retry_delay_seconds=retry_delay_seconds,
        )

    def mark_publication_started(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> ResponseDeliveryResult:
        now = utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM response_outbox WHERE response_id = ?",
                (response_id,),
            ).fetchone()
            self._require_matching_lease(
                row,
                response_id=response_id,
                consumer_id=consumer_id,
                lease_id=lease_id,
            )
            connection.execute(
                """
                UPDATE response_outbox
                SET publication_started_at = COALESCE(publication_started_at, ?),
                    updated_at = ?
                WHERE response_id = ?
                """,
                (now.isoformat(), now.isoformat(), response_id),
            )
            return ResponseDeliveryResult(
                response_id=response_id,
                status=ResponseDeliveryStatus.LEASED,
                response=self._decode_response(row),
                prepared_delivery=self._prepared_delivery(row),
                error_code=(
                    str(row["last_error_code"])
                    if row["last_error_code"] is not None
                    else None
                ),
            )

    def checkpoint_framework_publication(self, response_id: ResponseId, *, consumer_id: str,
                                         lease_id: str, next_ordinal: int,
                                         segment_count: int) -> ResponseDeliveryResult:
        from ..delivery import _framework_checkpoint_preparation

        now = utc_now()
        with self._database.transaction() as connection:
            row = connection.execute("SELECT * FROM response_outbox WHERE response_id = ?", (response_id,)).fetchone()
            self._require_matching_lease(row, response_id=response_id, consumer_id=consumer_id, lease_id=lease_id)
            response = self._decode_response(row)
            prepared = _framework_checkpoint_preparation(response, self._prepared_delivery(row), next_ordinal, segment_count)
            # Only a confirmed batch may reopen the boundary for its as-yet-unsent suffix.
            connection.execute("""
                UPDATE response_outbox SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, publication_started_at = NULL,
                    next_attempt_at = ?, prepared_delivery = ?, updated_at = ? WHERE response_id = ?
            """, (ResponseDeliveryStatus.PENDING.value, now.isoformat(), json.dumps(prepared), now.isoformat(), response_id))
            return ResponseDeliveryResult(response_id=response_id, response=response,
                                          status=ResponseDeliveryStatus.PENDING, prepared_delivery=prepared)

    def mark_publication_uncertain(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        error_code: str,
    ) -> ResponseDeliveryResult:
        now = utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM response_outbox WHERE response_id = ?",
                (response_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(
                    HUB_RESPONSE_DELIVERY_NOT_FOUND,
                    "The response delivery was not found.",
                )
            if row["status"] == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value:
                return self._result_from_row(row)
            self._require_matching_lease(
                row,
                response_id=response_id,
                consumer_id=consumer_id,
                lease_id=lease_id,
            )
            connection.execute(
                """
                UPDATE response_outbox
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, next_attempt_at = ?,
                    last_error_code = ?, sent_at = NULL, updated_at = ?
                WHERE response_id = ?
                """,
                (
                    ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value,
                    now.isoformat(),
                    error_code,
                    now.isoformat(),
                    response_id,
                ),
            )
            return ResponseDeliveryResult(
                response_id=response_id,
                status=ResponseDeliveryStatus.PUBLICATION_UNCERTAIN,
                response=self._decode_response(row),
                prepared_delivery=self._prepared_delivery(row),
                error_code=error_code,
                terminal_at=now,
            )

    def health(self) -> dict[str, Any]:
        values = self._database.read_all(
            """
            SELECT status, COUNT(*) AS count
            FROM response_outbox GROUP BY status
            """
        )
        counts = {status.value: 0 for status in ResponseDeliveryStatus}
        for row in values:
            counts[str(row["status"])] = int(row["count"])
        return {"status": "healthy", **counts}

    def inspect(
        self,
        response_id: ResponseId,
    ) -> ResponseDeliveryResult:
        row = self._database.read_one(
            "SELECT * FROM response_outbox WHERE response_id = ?",
            (response_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSE_DELIVERY_NOT_FOUND,
                "The response delivery was not found.",
            )
        return ResponseDeliveryResult(
            response_id=response_id,
            status=ResponseDeliveryStatus(str(row["status"])),
            response=self._decode_response(row),
            error_code=(
                str(row["last_error_code"])
                if row["last_error_code"] is not None
                else None
            ),
            sent_at=(
                datetime.fromisoformat(str(row["sent_at"]))
                if row["sent_at"] is not None
                else None
            ),
            terminal_at=self._terminal_at(row),
            output_modality=self._output_modality(row),
            prepared_delivery=self._prepared_delivery(row),
        )

    def inspect_run(self, run_id: str) -> tuple[ResponseDeliveryResult, ...]:
        rows = self._database.read_all(
            "SELECT * FROM response_outbox WHERE run_id = ? ORDER BY sequence",
            (run_id,),
        )
        return tuple(
            ResponseDeliveryResult(
                response_id=str(row["response_id"]),
                status=ResponseDeliveryStatus(str(row["status"])),
                response=self._decode_response(row),
                error_code=(
                    str(row["last_error_code"])
                    if row["last_error_code"] is not None
                    else None
                ),
                sent_at=(
                    datetime.fromisoformat(str(row["sent_at"]))
                    if row["sent_at"] is not None
                    else None
                ),
                terminal_at=self._terminal_at(row),
                output_modality=self._output_modality(row),
                prepared_delivery=self._prepared_delivery(row),
            )
            for row in rows
        )

    def release_blockers_for_runs_in_transaction(
        self,
        connection: sqlite3.Connection,
        run_ids: tuple[str, ...],
    ) -> tuple[str, ...]:
        if not run_ids:
            return ()
        placeholders = ", ".join("?" for _ in run_ids)
        rows = connection.execute(
            f"""
            SELECT response_id FROM response_outbox
            WHERE run_id IN ({placeholders})
              AND status IN (?, ?)
            ORDER BY run_id, sequence
            """,
            (
                *run_ids,
                ResponseDeliveryStatus.PENDING.value,
                ResponseDeliveryStatus.LEASED.value,
            ),
        ).fetchall()
        return tuple(f"pending_response:{row['response_id']}" for row in rows)

    def close_native_run(
        self, run_id: str, *, reason_code: str
    ) -> tuple[ResponseDeliveryResult, ...]:
        with self._database.transaction() as connection:
            return self.close_native_run_in_transaction(
                connection, run_id, reason_code=reason_code
            )

    def close_native_run_in_transaction(
        self, connection: sqlite3.Connection, run_id: str, *, reason_code: str
    ) -> tuple[ResponseDeliveryResult, ...]:
        # Cancellation is not delivery. Keep payloads and uncertain publications
        # for audit; only unsent local entries stop blocking the active FIFO.
        now = utc_now().isoformat()
        rows = connection.execute(
            """
            SELECT * FROM response_outbox
            WHERE run_id = ? AND adapter = ? AND instance_id = ?
              AND status IN (?, ?)
            ORDER BY sequence
            """,
            (
                run_id,
                "native_frontend",
                "native-default",
                ResponseDeliveryStatus.PENDING.value,
                ResponseDeliveryStatus.LEASED.value,
            ),
        ).fetchall()
        for row in rows:
            connection.execute(
                """
                UPDATE response_outbox
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, last_error_code = ?, updated_at = ?
                WHERE response_id = ?
                """,
                (
                    (
                        ResponseDeliveryStatus.DEAD_LETTER.value
                        if row["publication_started_at"] is None
                        else ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value
                    ),
                    reason_code,
                    now,
                    row["response_id"],
                ),
            )
        return tuple(
            self._result_from_row(
                connection.execute(
                    "SELECT * FROM response_outbox WHERE response_id = ?",
                    (row["response_id"],),
                ).fetchone()
            )
            for row in rows
        )

    def list_delivered(
        self,
        *,
        limit: int = 1_000,
    ) -> tuple[ResponseDeliveryResult, ...]:
        if limit < 1:
            raise ValueError("delivered response limit must be positive")
        rows = self._database.read_all(
            """
            SELECT * FROM response_outbox
            WHERE status = ?
            ORDER BY sent_at DESC, created_at DESC, response_id DESC
            LIMIT ?
            """,
            (ResponseDeliveryStatus.DELIVERED.value, limit),
        )
        return tuple(
            ResponseDeliveryResult(
                response_id=str(row["response_id"]),
                status=ResponseDeliveryStatus.DELIVERED,
                response=self._decode_response(row),
                error_code=(
                    str(row["last_error_code"])
                    if row["last_error_code"] is not None
                    else None
                ),
                sent_at=(
                    datetime.fromisoformat(str(row["sent_at"]))
                    if row["sent_at"] is not None
                    else None
                ),
                terminal_at=self._terminal_at(row),
                output_modality=self._output_modality(row),
                prepared_delivery=self._prepared_delivery(row),
            )
            for row in rows
        )

    def list_terminal(
        self,
        *,
        limit: int = 1_000,
        before_terminal_at: datetime | None = None,
        before_response_id: str | None = None,
    ) -> tuple[ResponseDeliveryResult, ...]:
        if limit < 1:
            raise ValueError("terminal response limit must be positive")
        if (before_terminal_at is None) != (before_response_id is None):
            raise ValueError("terminal response cursor must be complete")
        query = """
            SELECT * FROM response_outbox
            WHERE status IN (?, ?, ?)
        """
        parameters: list[object] = [
            ResponseDeliveryStatus.DELIVERED.value,
            ResponseDeliveryStatus.DEAD_LETTER.value,
            ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value,
        ]
        if before_terminal_at is not None and before_response_id is not None:
            cursor = before_terminal_at.isoformat()
            query += """
                AND (
                    COALESCE(sent_at, updated_at) < ?
                    OR (
                        COALESCE(sent_at, updated_at) = ?
                        AND response_id < ?
                    )
                )
            """
            parameters.extend((cursor, cursor, before_response_id))
        query += """
            ORDER BY COALESCE(sent_at, updated_at) DESC, response_id DESC
            LIMIT ?
        """
        parameters.append(limit)
        rows = self._database.read_all(
            query,
            tuple(parameters),
        )
        return tuple(
            ResponseDeliveryResult(
                response_id=str(row["response_id"]),
                status=ResponseDeliveryStatus(str(row["status"])),
                response=self._decode_response(row),
                error_code=(
                    str(row["last_error_code"])
                    if row["last_error_code"] is not None
                    else None
                ),
                sent_at=(
                    datetime.fromisoformat(str(row["sent_at"]))
                    if row["sent_at"] is not None
                    else None
                ),
                terminal_at=self._terminal_at(row),
                output_modality=self._output_modality(row),
                prepared_delivery=self._prepared_delivery(row),
            )
            for row in rows
        )

    def _finish(
        self,
        response_id: ResponseId,
        *,
        consumer_id: str,
        lease_id: str,
        retryable: bool | None,
        error_code: str | None,
        retry_delay_seconds: float,
        output_modality: OutputDeliveryModality | None = None,
    ) -> ResponseDeliveryResult:
        now = utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM response_outbox WHERE response_id = ?",
                (response_id,),
            ).fetchone()
            self._require_matching_lease(
                row,
                response_id=response_id,
                consumer_id=consumer_id,
                lease_id=lease_id,
            )
            if retryable is None:
                status = ResponseDeliveryStatus.DELIVERED
                next_attempt = now
            elif retryable:
                if row["publication_started_at"] is None:
                    status = ResponseDeliveryStatus.PENDING
                    next_attempt = now + timedelta(seconds=retry_delay_seconds)
                else:
                    status = ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
                    next_attempt = now
                    error_code = (
                        error_code
                        or "response_retry_disallowed_after_publication_started"
                    )
            else:
                status = ResponseDeliveryStatus.DEAD_LETTER
                next_attempt = now
            connection.execute(
                """
                UPDATE response_outbox
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, next_attempt_at = ?,
                    last_error_code = ?, sent_at = ?, output_modality = ?,
                    updated_at = ?
                WHERE response_id = ?
                """,
                (
                    status.value,
                    next_attempt.isoformat(),
                    error_code,
                    now.isoformat() if status == ResponseDeliveryStatus.DELIVERED else None,
                    (
                        output_modality.value
                        if status == ResponseDeliveryStatus.DELIVERED
                        and output_modality is not None
                        else None
                    ),
                    now.isoformat(),
                    response_id,
                ),
            )
            return ResponseDeliveryResult(
                response_id=response_id,
                status=status,
                response=self._decode_response(row),
                prepared_delivery=self._prepared_delivery(row),
                error_code=error_code,
                sent_at=(
                    now if status == ResponseDeliveryStatus.DELIVERED else None
                ),
                terminal_at=(
                    now
                    if status
                    in {
                        ResponseDeliveryStatus.DELIVERED,
                        ResponseDeliveryStatus.DEAD_LETTER,
                        ResponseDeliveryStatus.PUBLICATION_UNCERTAIN,
                    }
                    else None
                ),
                output_modality=(
                    output_modality
                    if status == ResponseDeliveryStatus.DELIVERED
                    else None
                ),
            )

    @staticmethod
    def _terminal_at(row: sqlite3.Row) -> datetime | None:
        if row["status"] not in {
            ResponseDeliveryStatus.DELIVERED.value,
            ResponseDeliveryStatus.DEAD_LETTER.value,
            ResponseDeliveryStatus.PUBLICATION_UNCERTAIN.value,
        }:
            return None
        return datetime.fromisoformat(str(row["updated_at"]))

    @staticmethod
    def _require_matching_lease(
        row: sqlite3.Row | None,
        *,
        response_id: ResponseId,
        consumer_id: str,
        lease_id: str,
    ) -> None:
        if row is None:
            raise HubRuntimeError(
                HUB_RESPONSE_DELIVERY_NOT_FOUND,
                "The response delivery was not found.",
            )
        if (
            row["status"] != ResponseDeliveryStatus.LEASED.value
            or row["consumer_id"] != consumer_id
            or row["lease_id"] != lease_id
        ):
            raise HubRuntimeError(
                HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
                "The response delivery lease does not match.",
            )

    def _result_from_row(self, row: sqlite3.Row) -> ResponseDeliveryResult:
        return ResponseDeliveryResult(
            response_id=str(row["response_id"]),
            status=ResponseDeliveryStatus(str(row["status"])),
            response=self._decode_response(row),
            error_code=(
                str(row["last_error_code"])
                if row["last_error_code"] is not None
                else None
            ),
            sent_at=(
                datetime.fromisoformat(str(row["sent_at"]))
                if row["sent_at"] is not None
                else None
            ),
            terminal_at=self._terminal_at(row),
            output_modality=self._output_modality(row),
            prepared_delivery=self._prepared_delivery(row),
        )

    @staticmethod
    def _output_modality(row: sqlite3.Row) -> OutputDeliveryModality | None:
        value = row["output_modality"]
        return OutputDeliveryModality(str(value)) if value is not None else None

    def _decode_response(self, row: sqlite3.Row) -> HubResponse:
        payload = self._codec.decode(
            codec=str(row["payload_codec"]),
            payload=bytes(row["payload"]),
            sha256=str(row["payload_sha256"]),
            declared_bytes=row["payload_bytes"],
        )
        response = HubResponse.model_validate(payload)
        expected = storage_route(response)
        if (row["adapter"] == PDI_DELIVERY_ADAPTER or expected[0] == PDI_DELIVERY_ADAPTER) and (
                str(row["adapter"]), str(row["instance_id"])) != expected:
            raise HubRuntimeError(HUB_RESPONSE_EMISSION_CONFLICT,
                                  "Stored response delivery route does not match its frozen response.")
        return response
