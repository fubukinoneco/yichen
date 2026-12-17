from __future__ import annotations

import hashlib
import json
import sqlite3
from contextlib import ExitStack
from datetime import datetime, timedelta
from uuid import uuid4

from ..contracts.outbound import (
    OutboundIntent,
    OutboundIntentStatus,
    OutboundRouteProjection,
    OutboundSegmentReceipt,
    OutboundSendRequest,
    outbound_text_digest,
    validate_outbound_mention_route,
)
from ..contracts import utc_now
from ..errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from ..xingshi_graph.codec import EncodedPayload, PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase, SQLiteTransactionAdmissionBusy


OUTBOUND_IDEMPOTENCY_CONFLICT = "beichen.outbound.idempotency_conflict"
OUTBOUND_ROUTE_CHANGED = "beichen.outbound.route_changed"
OUTBOUND_ROUTE_UNAVAILABLE = "beichen.outbound.route_unavailable"
OUTBOUND_STATE_CONFLICT = "beichen.outbound.state_conflict"
OUTBOUND_MENTION_INVALID = "beichen.outbound.mention_invalid"


class OutboundClaimAdmissionBusy(RuntimeError):
    """The outbound claim did not enter a transaction and has no effects."""


class SQLiteOutboundIntentRepository:
    def __init__(self, database: SQLiteDatabase, codec: PayloadCodec) -> None:
        self._database = database
        self._codec = codec

    def prepare(
        self,
        *,
        route: OutboundRouteProjection,
        request: OutboundSendRequest,
        owner_id: str,
        principal_id: str,
        origin_run_id: str | None = None,
    ) -> OutboundIntent:
        if not route.enabled or route.availability.value != "available":
            raise HubRuntimeError(
                OUTBOUND_ROUTE_CHANGED,
                "The outbound route is no longer available.",
            )
        if route.owner_id != owner_id or route.principal_id != principal_id:
            raise HubRuntimeError(
                OUTBOUND_ROUTE_CHANGED,
                "The outbound route does not belong to this principal.",
            )
        if request.route_id != route.route_id or (
            request.expected_route_revision != route.route_revision
        ):
            raise HubRuntimeError(
                OUTBOUND_ROUTE_CHANGED,
                "The outbound route changed; list routes again.",
            )
        if request.mention_target is not None:
            try:
                channel = validate_outbound_mention_route(
                    connector_id=route.connector_id, physical_target=route.physical_target,
                    mention_target=request.mention_target, text=request.text,
                )
                if channel != route.channel_kind:
                    raise ValueError("The outbound mention does not match the selected route kind.")
            except ValueError as exc:
                raise HubRuntimeError(OUTBOUND_MENTION_INVALID, str(exc)) from exc
        request_hash = self._request_hash(request)
        intent = OutboundIntent(
            owner_id=owner_id,
            origin_run_id=origin_run_id,
            principal_id=principal_id,
            route_id=route.route_id,
            route_revision=route.route_revision,
            route_fingerprint=route.route_fingerprint,
            connector_id=route.connector_id,
            connector_instance=route.connector_instance,
            route_label=route.display_label,
            physical_target=route.physical_target,
            text=request.text,
            mention_target=request.mention_target,
            text_digest=outbound_text_digest(request.text),
            message_summary=self._summary(
                request.text if request.mention_target is None else f"@{request.mention_target} {request.text}"
            ),
            idempotency_key=request.idempotency_key,
            reason=request.reason,
        )
        encoded = self._encode_intent(intent)
        try:
            with self._database.transaction() as connection:
                existing = connection.execute(
                    """
                    SELECT * FROM outbound_intents
                    WHERE owner_id = ? AND idempotency_key = ?
                    """,
                    (owner_id, request.idempotency_key),
                ).fetchone()
                if existing is not None:
                    if str(existing["request_hash"]) != request_hash:
                        raise HubRuntimeError(
                            OUTBOUND_IDEMPOTENCY_CONFLICT,
                            "The outbound idempotency key has different content.",
                        )
                    return self._decode(existing)
                connection.execute(
                    """
                    INSERT INTO outbound_intents(
                        intent_id, owner_id, origin_run_id, idempotency_key, request_hash,
                        route_id, connector_id, connector_instance, status,
                        revision, terminal_revision, payload_codec, payload,
                        payload_sha256, payload_bytes, created_at, updated_at
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        intent.intent_id,
                        intent.owner_id,
                        intent.origin_run_id,
                        intent.idempotency_key,
                        request_hash,
                        intent.route_id,
                        intent.connector_id,
                        intent.connector_instance,
                        intent.status.value,
                        intent.revision,
                        intent.terminal_revision,
                        encoded.codec,
                        encoded.payload,
                        encoded.sha256,
                        encoded.uncompressed_bytes,
                        intent.created_at.isoformat(),
                        intent.updated_at.isoformat(),
                    ),
                )
            return intent
        except HubRuntimeError:
            raise
        except Exception as exc:
            raise HubRuntimeError(
                HUB_STATE_DATABASE_FAILED,
                "The outbound intent could not be persisted.",
            ) from exc

    def inspect(self, intent_id: str) -> OutboundIntent | None:
        row = self._database.read_one(
            "SELECT * FROM outbound_intents WHERE intent_id = ?",
            (intent_id,),
        )
        return None if row is None else self._decode(row)

    def list_for_owner(self, owner_id: str, *, limit: int = 100) -> tuple[OutboundIntent, ...]:
        if limit < 1 or limit > 500:
            raise ValueError("outbound intent limit must be between 1 and 500")
        rows = self._database.read_all(
            """
            SELECT * FROM outbound_intents
            WHERE owner_id = ?
            ORDER BY created_at DESC, intent_id DESC
            LIMIT ?
            """,
            (owner_id, limit),
        )
        return tuple(self._decode(row) for row in rows)

    def release_blockers_for_runs(
        self,
        run_ids: tuple[str, ...],
    ) -> tuple[str, ...]:
        """List unresolved effects for these Runs, conservatively including legacy rows."""

        if not run_ids:
            return ()
        statuses = self._release_blocking_statuses()
        run_placeholders = ", ".join("?" for _ in run_ids)
        status_placeholders = ", ".join("?" for _ in statuses)
        rows = self._database.read_all(
            self._release_blocker_query(run_placeholders, status_placeholders),
            (*run_ids, *statuses),
        )
        return self._decode_release_blockers(rows)

    def release_blockers_for_runs_in_transaction(
        self,
        connection: sqlite3.Connection,
        run_ids: tuple[str, ...],
    ) -> tuple[str, ...]:
        """List unresolved effects using the caller's M01 transaction."""

        if not run_ids:
            return ()
        statuses = self._release_blocking_statuses()
        run_placeholders = ", ".join("?" for _ in run_ids)
        status_placeholders = ", ".join("?" for _ in statuses)
        rows = connection.execute(
            self._release_blocker_query(run_placeholders, status_placeholders),
            (*run_ids, *statuses),
        ).fetchall()
        return self._decode_release_blockers(rows)

    @staticmethod
    def _release_blocking_statuses() -> tuple[str, ...]:
        return (
            OutboundIntentStatus.PREPARED.value,
            OutboundIntentStatus.QUEUED.value,
            OutboundIntentStatus.LEASED.value,
            OutboundIntentStatus.SENDING.value,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN.value,
        )

    @staticmethod
    def _release_blocker_query(
        run_placeholders: str,
        status_placeholders: str,
    ) -> str:
        return f"""
            SELECT * FROM outbound_intents
            WHERE (origin_run_id IN ({run_placeholders}) OR origin_run_id IS NULL)
              AND status IN ({status_placeholders})
            ORDER BY origin_run_id, created_at, intent_id
            """

    def _decode_release_blockers(
        self,
        rows: list[sqlite3.Row],
    ) -> tuple[str, ...]:
        blockers: list[str] = []
        for row in rows:
            try:
                intent = self._decode(row)
            except Exception:
                blockers.append(f"unreadable_outbound_intent:{row['intent_id']}")
                continue
            if intent.origin_run_id is None:
                blockers.append(f"unattributed_outbound_intent:{intent.intent_id}")
            else:
                blockers.append(f"{intent.status.value}_outbound_intent:{intent.intent_id}")
        return tuple(blockers)

    def list_pending_terminal_events(self) -> tuple[OutboundIntent, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM outbound_intents
            WHERE status IN (?, ?)
            ORDER BY updated_at, intent_id
            """,
            (
                OutboundIntentStatus.FAILED.value,
                OutboundIntentStatus.PUBLICATION_UNCERTAIN.value,
            ),
        )
        return tuple(
            intent
            for row in rows
            if (intent := self._decode(row)).terminal_event_pending
        )

    def mark_terminal_event_submitted(
        self,
        intent_id: str,
        *,
        terminal_revision: int,
    ) -> OutboundIntent:
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM outbound_intents WHERE intent_id = ?",
                (intent_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(
                    OUTBOUND_STATE_CONFLICT,
                    "The outbound terminal event is unavailable.",
                )
            current = self._decode(row)
            if (
                current.terminal_revision != terminal_revision
                or not current.terminal_event_pending
                or current.status
                not in {
                    OutboundIntentStatus.FAILED,
                    OutboundIntentStatus.PUBLICATION_UNCERTAIN,
                }
            ):
                raise HubRuntimeError(
                    OUTBOUND_STATE_CONFLICT,
                    "The outbound terminal event is no longer pending.",
                )
            submitted_at = utc_now()
            updated = OutboundIntent.model_validate(
                current.model_copy(
                    update={
                        "revision": current.revision + 1,
                        "terminal_event_pending": False,
                        "terminal_event_submitted_at": submitted_at,
                        "updated_at": submitted_at,
                    }
                ).model_dump(mode="json")
            )
            self._write_transition(
                connection,
                current=current,
                updated=updated,
                expected_status=current.status,
            )
        return updated

    def transition(
        self,
        intent: OutboundIntent,
        *,
        expected_status: OutboundIntentStatus,
        next_status: OutboundIntentStatus,
        error_code: str | None = None,
        partial_delivery: bool | None = None,
        segments: tuple[OutboundSegmentReceipt, ...] | None = None,
        lease_id: str | None = None,
        lease_consumer_id: str | None = None,
        lease_expires_at: datetime | None = None,
    ) -> OutboundIntent:
        if intent.status != expected_status:
            raise HubRuntimeError(
                OUTBOUND_STATE_CONFLICT,
                "The outbound intent changed; inspect it again.",
            )
        revision = intent.revision + 1
        terminal_revision = revision if next_status.terminal else None
        terminal_event_pending = next_status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }
        updated = intent.model_copy(
            update={
                "status": next_status,
                "revision": revision,
                "terminal_revision": terminal_revision,
                "lease_id": lease_id,
                "lease_consumer_id": lease_consumer_id,
                "lease_expires_at": lease_expires_at,
                "error_code": error_code,
                "terminal_event_pending": terminal_event_pending,
                "terminal_event_submitted_at": None,
                "partial_delivery": (
                    intent.partial_delivery
                    if partial_delivery is None
                    else partial_delivery
                ),
                "segments": intent.segments if segments is None else segments,
                "updated_at": utc_now(),
            }
        )
        updated = OutboundIntent.model_validate(updated.model_dump(mode="json"))
        encoded = self._encode_intent(updated)
        with self._database.transaction() as connection:
            cursor = connection.execute(
                """
                UPDATE outbound_intents
                SET status = ?, revision = ?, terminal_revision = ?,
                    lease_id = ?, lease_consumer_id = ?, lease_expires_at = ?,
                    payload_codec = ?, payload = ?, payload_sha256 = ?,
                    payload_bytes = ?, updated_at = ?
                WHERE intent_id = ? AND revision = ? AND status = ?
                """,
                (
                    updated.status.value,
                    updated.revision,
                    updated.terminal_revision,
                    updated.lease_id,
                    updated.lease_consumer_id,
                    (
                        updated.lease_expires_at.isoformat()
                        if updated.lease_expires_at is not None
                        else None
                    ),
                    encoded.codec,
                    encoded.payload,
                    encoded.sha256,
                    encoded.uncompressed_bytes,
                    updated.updated_at.isoformat(),
                    intent.intent_id,
                    intent.revision,
                    expected_status.value,
                ),
            )
            if cursor.rowcount != 1:
                raise HubRuntimeError(
                    OUTBOUND_STATE_CONFLICT,
                    "The outbound intent changed; inspect it again.",
                )
        return updated

    def claim(
        self,
        *,
        connector_id: str,
        connector_instance: str,
        consumer_id: str,
        limit: int = 1,
        lease_seconds: float = 30.0,
        admission_timeout_seconds: float | None = None,
    ) -> tuple[OutboundIntent, ...]:
        if not connector_id or not connector_instance or not consumer_id:
            raise ValueError("outbound claim scope cannot be empty")
        if limit < 1 or limit > 100 or lease_seconds <= 0:
            raise ValueError("outbound claim bounds are invalid")
        now = utc_now()
        expires_at = now + timedelta(seconds=lease_seconds)
        claimed: list[OutboundIntent] = []
        transaction = (
            self._database.transaction() if admission_timeout_seconds is None
            else self._database.transaction(admission_timeout_seconds=admission_timeout_seconds)
        )
        with ExitStack() as stack:
            try:
                connection = stack.enter_context(transaction)
            except SQLiteTransactionAdmissionBusy as exc:
                if admission_timeout_seconds is None:
                    raise
                raise OutboundClaimAdmissionBusy from exc
            stale_rows = connection.execute(
                """
                SELECT * FROM outbound_intents
                WHERE status = ? AND lease_expires_at <= ?
                """,
                (OutboundIntentStatus.LEASED.value, now.isoformat()),
            ).fetchall()
            for row in stale_rows:
                stale = self._decode(row)
                queued = self._updated(
                    stale,
                    next_status=OutboundIntentStatus.QUEUED,
                )
                self._write_transition(
                    connection,
                    current=stale,
                    updated=queued,
                    expected_status=OutboundIntentStatus.LEASED,
                )
            rows = connection.execute(
                """
                SELECT * FROM outbound_intents
                WHERE connector_id = ? AND connector_instance = ? AND status = ?
                ORDER BY created_at, intent_id
                LIMIT ?
                """,
                (
                    connector_id,
                    connector_instance,
                    OutboundIntentStatus.QUEUED.value,
                    limit,
                ),
            ).fetchall()
            for row in rows:
                current = self._decode(row)
                leased = self._updated(
                    current,
                    next_status=OutboundIntentStatus.LEASED,
                    lease_id=f"outlease_{uuid4().hex}",
                    lease_consumer_id=consumer_id,
                    lease_expires_at=expires_at,
                )
                self._write_transition(
                    connection,
                    current=current,
                    updated=leased,
                    expected_status=OutboundIntentStatus.QUEUED,
                )
                claimed.append(leased)
        return tuple(claimed)

    def claim_intent(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_seconds: float = 30.0,
    ) -> OutboundIntent:
        if not intent_id or not consumer_id:
            raise ValueError("outbound intent claim scope cannot be empty")
        if lease_seconds <= 0:
            raise ValueError("outbound intent lease must be positive")
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM outbound_intents WHERE intent_id = ?",
                (intent_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(
                    OUTBOUND_STATE_CONFLICT,
                    "The outbound intent is unavailable.",
                )
            current = self._decode(row)
            leased = self._updated(
                current,
                next_status=OutboundIntentStatus.LEASED,
                lease_id=f"outlease_{uuid4().hex}",
                lease_consumer_id=consumer_id,
                lease_expires_at=utc_now() + timedelta(seconds=lease_seconds),
            )
            self._write_transition(
                connection,
                current=current,
                updated=leased,
                expected_status=OutboundIntentStatus.QUEUED,
            )
        return leased

    def recover_incomplete(self) -> tuple[OutboundIntent, ...]:
        recovered_uncertain: list[OutboundIntent] = []
        with self._database.transaction() as connection:
            rows = connection.execute(
                "SELECT * FROM outbound_intents WHERE status IN (?, ?)",
                (
                    OutboundIntentStatus.LEASED.value,
                    OutboundIntentStatus.SENDING.value,
                ),
            ).fetchall()
            for row in rows:
                current = self._decode(row)
                next_status = (
                    OutboundIntentStatus.QUEUED
                    if current.status == OutboundIntentStatus.LEASED
                    else OutboundIntentStatus.PUBLICATION_UNCERTAIN
                )
                updated = self._updated(
                    current,
                    next_status=next_status,
                    error_code=(
                        "outbound_recovered_after_send_boundary"
                        if next_status == OutboundIntentStatus.PUBLICATION_UNCERTAIN
                        else None
                    ),
                )
                self._write_transition(
                    connection,
                    current=current,
                    updated=updated,
                    expected_status=current.status,
                )
                if next_status == OutboundIntentStatus.PUBLICATION_UNCERTAIN:
                    recovered_uncertain.append(updated)
        return tuple(recovered_uncertain)

    def begin_sending(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> OutboundIntent:
        intent = self._require_lease(intent_id, consumer_id=consumer_id, lease_id=lease_id)
        return self.transition(
            intent,
            expected_status=OutboundIntentStatus.LEASED,
            next_status=OutboundIntentStatus.SENDING,
        )

    def settle_leased(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        status: OutboundIntentStatus,
        error_code: str | None = None,
        partial_delivery: bool = False,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        if not status.terminal:
            raise ValueError("outbound settlement requires terminal status")
        intent = self._require_lease(intent_id, consumer_id=consumer_id, lease_id=lease_id)
        sending = self.transition(
            intent,
            expected_status=OutboundIntentStatus.LEASED,
            next_status=OutboundIntentStatus.SENDING,
        )
        return self.transition(
            sending,
            expected_status=OutboundIntentStatus.SENDING,
            next_status=status,
            error_code=error_code,
            partial_delivery=partial_delivery,
            segments=segments,
        )

    def fail_before_sending(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        error_code: str,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        intent = self._require_lease(
            intent_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
        )
        return self.transition(
            intent,
            expected_status=OutboundIntentStatus.LEASED,
            next_status=OutboundIntentStatus.FAILED,
            error_code=error_code,
            partial_delivery=False,
            segments=segments,
        )

    def begin_sending_leased(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> OutboundIntent:
        return self.begin_sending(
            intent_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
        )

    def settle_sending(
        self,
        intent_id: str,
        *,
        status: OutboundIntentStatus,
        error_code: str | None = None,
        partial_delivery: bool = False,
        segments: tuple[OutboundSegmentReceipt, ...] = (),
    ) -> OutboundIntent:
        if not status.terminal:
            raise ValueError("outbound settlement requires terminal status")
        intent = self.inspect(intent_id)
        if intent is None or intent.status != OutboundIntentStatus.SENDING:
            raise HubRuntimeError(
                OUTBOUND_STATE_CONFLICT,
                "The outbound intent is not at the send boundary.",
            )
        return self.transition(
            intent,
            expected_status=OutboundIntentStatus.SENDING,
            next_status=status,
            error_code=error_code,
            partial_delivery=partial_delivery,
            segments=segments,
        )

    def _require_lease(
        self,
        intent_id: str,
        *,
        consumer_id: str,
        lease_id: str,
    ) -> OutboundIntent:
        intent = self.inspect(intent_id)
        if (
            intent is None
            or intent.status != OutboundIntentStatus.LEASED
            or intent.lease_consumer_id != consumer_id
            or intent.lease_id != lease_id
            or intent.lease_expires_at is None
            or intent.lease_expires_at <= utc_now()
        ):
            raise HubRuntimeError(
                OUTBOUND_STATE_CONFLICT,
                "The outbound delivery lease is no longer valid.",
            )
        return intent

    def _updated(
        self,
        intent: OutboundIntent,
        *,
        next_status: OutboundIntentStatus,
        lease_id: str | None = None,
        lease_consumer_id: str | None = None,
        lease_expires_at: datetime | None = None,
        error_code: str | None = None,
    ) -> OutboundIntent:
        revision = intent.revision + 1
        terminal_event_pending = next_status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }
        return OutboundIntent.model_validate(
            intent.model_copy(
                update={
                    "status": next_status,
                    "revision": revision,
                    "terminal_revision": revision if next_status.terminal else None,
                    "lease_id": lease_id,
                    "lease_consumer_id": lease_consumer_id,
                    "lease_expires_at": lease_expires_at,
                    "error_code": error_code,
                    "terminal_event_pending": terminal_event_pending,
                    "terminal_event_submitted_at": None,
                    "updated_at": utc_now(),
                }
            ).model_dump(mode="json")
        )

    def _write_transition(
        self,
        connection: sqlite3.Connection,
        *,
        current: OutboundIntent,
        updated: OutboundIntent,
        expected_status: OutboundIntentStatus,
    ) -> None:
        encoded = self._encode_intent(updated)
        cursor = connection.execute(
            """
            UPDATE outbound_intents
            SET status = ?, revision = ?, terminal_revision = ?,
                lease_id = ?, lease_consumer_id = ?, lease_expires_at = ?,
                payload_codec = ?, payload = ?, payload_sha256 = ?,
                payload_bytes = ?, updated_at = ?
            WHERE intent_id = ? AND revision = ? AND status = ?
            """,
            (
                updated.status.value,
                updated.revision,
                updated.terminal_revision,
                updated.lease_id,
                updated.lease_consumer_id,
                (
                    updated.lease_expires_at.isoformat()
                    if updated.lease_expires_at is not None
                    else None
                ),
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                updated.updated_at.isoformat(),
                current.intent_id,
                current.revision,
                expected_status.value,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                OUTBOUND_STATE_CONFLICT,
                "The outbound intent changed; inspect it again.",
            )

    def _decode(self, row: sqlite3.Row) -> OutboundIntent:
        payload = self._codec.decode(
            codec=str(row["payload_codec"]),
            payload=bytes(row["payload"]),
            sha256=str(row["payload_sha256"]),
        )
        intent = OutboundIntent.model_validate(payload)
        origin_run_id = (
            str(row["origin_run_id"])
            if row["origin_run_id"] is not None
            else None
        )
        if intent.origin_run_id != origin_run_id:
            raise HubRuntimeError(
                HUB_STATE_DATABASE_FAILED,
                "The outbound intent origin Run does not match its durable index.",
            )
        return intent

    @staticmethod
    def _request_hash(request: OutboundSendRequest) -> str:
        # Omitted/null mentions retain the exact pre-mention idempotency identity.
        raw = json.dumps(
            request.model_dump(mode="json", exclude={"mention_target"} if request.mention_target is None else None),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        return hashlib.sha256(raw).hexdigest()

    def _encode_intent(self, intent: OutboundIntent) -> EncodedPayload:
        return self._codec.encode(intent.model_dump(
            mode="json", exclude={"mention_target"} if intent.mention_target is None else None,
        ))

    @staticmethod
    def _summary(text: str) -> str:
        collapsed = " ".join(text.split())
        return collapsed[:256] or "(empty)"
