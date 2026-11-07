from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass
from datetime import datetime, timedelta
from enum import StrEnum
from typing import Any, Mapping
from uuid import uuid4

from ..contracts import utc_now
from ..xingshi_graph.sqlite_database import SQLiteDatabase


class ConnectorIngressStatus(StrEnum):
    PENDING = "pending"
    LEASED = "leased"
    RETRYABLE = "retryable"
    COMPLETED = "completed"


class ConnectorIngressConflictError(RuntimeError):
    pass


class ConnectorIngressLeaseError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class ConnectorIngressRecord:
    spool_id: str
    stable_event_id: str
    connector_instance_id: str
    config_revision: str
    raw_payload_json: str
    raw_payload_sha256: str
    status: ConnectorIngressStatus
    consumer_id: str | None
    lease_id: str | None
    lease_expires_at: datetime | None
    attempt_count: int
    next_attempt_at: datetime
    last_error: str | None
    created_at: datetime
    updated_at: datetime
    completed_at: datetime | None

    def raw_payload(self) -> dict[str, Any]:
        payload = json.loads(self.raw_payload_json)
        if not isinstance(payload, dict):
            raise ValueError("Connector ingress payload is not a JSON object")
        return payload


class SQLiteConnectorIngressRepository:
    """Small durable admission spool for connector protocol events."""

    def __init__(self, database: SQLiteDatabase) -> None:
        self._database = database

    def append(
        self,
        *,
        stable_event_id: str,
        connector_instance_id: str,
        config_revision: str,
        raw_payload: Mapping[str, Any],
        now: datetime | None = None,
    ) -> ConnectorIngressRecord:
        stable_event_id = self._required_text(stable_event_id, "stable event ID")
        connector_instance_id = self._required_text(
            connector_instance_id, "connector instance ID"
        )
        config_revision = self._required_text(config_revision, "config revision")
        raw_payload_json = json.dumps(
            dict(raw_payload),
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        )
        raw_payload_sha256 = hashlib.sha256(
            raw_payload_json.encode("utf-8")
        ).hexdigest()
        admitted_at = now or utc_now()
        admitted_iso = admitted_at.isoformat()
        spool_id = f"cing_{uuid4().hex}"

        with self._database.transaction() as connection:
            existing = connection.execute(
                """
                SELECT * FROM connector_ingress_spool
                WHERE stable_event_id = ?
                """,
                (stable_event_id,),
            ).fetchone()
            if existing is not None:
                if (
                    str(existing["connector_instance_id"]) != connector_instance_id
                    or str(existing["raw_payload_sha256"]) != raw_payload_sha256
                ):
                    raise ConnectorIngressConflictError(
                        "The stable connector event ID already has different evidence."
                    )
                return self._decode(existing)
            connection.execute(
                """
                INSERT INTO connector_ingress_spool(
                    spool_id, stable_event_id, connector_instance_id,
                    config_revision, raw_payload_json, raw_payload_sha256,
                    status, attempt_count, next_attempt_at, created_at, updated_at
                ) VALUES(?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?)
                """,
                (
                    spool_id,
                    stable_event_id,
                    connector_instance_id,
                    config_revision,
                    raw_payload_json,
                    raw_payload_sha256,
                    ConnectorIngressStatus.PENDING.value,
                    admitted_iso,
                    admitted_iso,
                    admitted_iso,
                ),
            )
            row = connection.execute(
                "SELECT * FROM connector_ingress_spool WHERE spool_id = ?",
                (spool_id,),
            ).fetchone()
            assert row is not None
            return self._decode(row)

    def claim_next(
        self,
        *,
        connector_instance_id: str,
        consumer_id: str,
        lease_seconds: float,
        now: datetime | None = None,
    ) -> ConnectorIngressRecord | None:
        connector_instance_id = self._required_text(
            connector_instance_id, "connector instance ID"
        )
        consumer_id = self._required_text(consumer_id, "consumer ID")
        if lease_seconds <= 0:
            raise ValueError("Connector ingress lease must be positive")
        claimed_at = now or utc_now()
        claimed_iso = claimed_at.isoformat()
        expires_at = claimed_at + timedelta(seconds=lease_seconds)
        lease_id = f"lease_{uuid4().hex}"
        with self._database.transaction() as connection:
            row = connection.execute(
                """
                SELECT * FROM connector_ingress_spool
                WHERE connector_instance_id = ?
                  AND next_attempt_at <= ?
                  AND (
                    status IN (?, ?)
                    OR (status = ? AND lease_expires_at <= ?)
                  )
                ORDER BY created_at, spool_id
                LIMIT 1
                """,
                (
                    connector_instance_id,
                    claimed_iso,
                    ConnectorIngressStatus.PENDING.value,
                    ConnectorIngressStatus.RETRYABLE.value,
                    ConnectorIngressStatus.LEASED.value,
                    claimed_iso,
                ),
            ).fetchone()
            if row is None:
                return None
            changed = connection.execute(
                """
                UPDATE connector_ingress_spool
                SET status = ?, consumer_id = ?, lease_id = ?,
                    lease_expires_at = ?, attempt_count = attempt_count + 1,
                    updated_at = ?
                WHERE spool_id = ?
                  AND (
                    status IN (?, ?)
                    OR (status = ? AND lease_expires_at <= ?)
                  )
                """,
                (
                    ConnectorIngressStatus.LEASED.value,
                    consumer_id,
                    lease_id,
                    expires_at.isoformat(),
                    claimed_iso,
                    str(row["spool_id"]),
                    ConnectorIngressStatus.PENDING.value,
                    ConnectorIngressStatus.RETRYABLE.value,
                    ConnectorIngressStatus.LEASED.value,
                    claimed_iso,
                ),
            )
            if changed.rowcount != 1:
                return None
            claimed = connection.execute(
                "SELECT * FROM connector_ingress_spool WHERE spool_id = ?",
                (str(row["spool_id"]),),
            ).fetchone()
            assert claimed is not None
            return self._decode(claimed)

    def complete(
        self,
        spool_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        now: datetime | None = None,
    ) -> ConnectorIngressRecord:
        return self._settle(
            spool_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            completed=True,
            retry_delay_seconds=0,
            error=None,
            now=now,
        )

    def retry(
        self,
        spool_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        error: str,
        retry_delay_seconds: float = 0,
        now: datetime | None = None,
    ) -> ConnectorIngressRecord:
        if retry_delay_seconds < 0:
            raise ValueError("Connector ingress retry delay cannot be negative")
        return self._settle(
            spool_id,
            consumer_id=consumer_id,
            lease_id=lease_id,
            completed=False,
            retry_delay_seconds=retry_delay_seconds,
            error=(error.strip() or "connector_ingress_failed")[:2000],
            now=now,
        )

    def release_consumer(
        self,
        *,
        connector_instance_id: str,
        consumer_id: str,
        now: datetime | None = None,
    ) -> int:
        released_at = now or utc_now()
        released_iso = released_at.isoformat()
        with self._database.transaction() as connection:
            changed = connection.execute(
                """
                UPDATE connector_ingress_spool
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, next_attempt_at = ?,
                    last_error = COALESCE(last_error, ?), updated_at = ?
                WHERE connector_instance_id = ? AND consumer_id = ?
                  AND status = ?
                """,
                (
                    ConnectorIngressStatus.RETRYABLE.value,
                    released_iso,
                    "connector_consumer_stopped",
                    released_iso,
                    connector_instance_id,
                    consumer_id,
                    ConnectorIngressStatus.LEASED.value,
                ),
            )
            return int(changed.rowcount)

    def get(self, spool_id: str) -> ConnectorIngressRecord | None:
        row = self._database.read_one(
            "SELECT * FROM connector_ingress_spool WHERE spool_id = ?",
            (spool_id,),
        )
        return self._decode(row) if row is not None else None

    def get_by_stable_event(
        self, stable_event_id: str
    ) -> ConnectorIngressRecord | None:
        row = self._database.read_one(
            "SELECT * FROM connector_ingress_spool WHERE stable_event_id = ?",
            (stable_event_id,),
        )
        return self._decode(row) if row is not None else None

    def health(self, *, connector_instance_id: str | None = None) -> dict[str, int]:
        if connector_instance_id is None:
            rows = self._database.read_all(
                """
                SELECT status, COUNT(*) AS count
                FROM connector_ingress_spool GROUP BY status
                """
            )
        else:
            rows = self._database.read_all(
                """
                SELECT status, COUNT(*) AS count
                FROM connector_ingress_spool
                WHERE connector_instance_id = ? GROUP BY status
                """,
                (connector_instance_id,),
            )
        counts = {status.value: 0 for status in ConnectorIngressStatus}
        for row in rows:
            counts[str(row["status"])] = int(row["count"])
        return counts

    def _settle(
        self,
        spool_id: str,
        *,
        consumer_id: str,
        lease_id: str,
        completed: bool,
        retry_delay_seconds: float,
        error: str | None,
        now: datetime | None,
    ) -> ConnectorIngressRecord:
        settled_at = now or utc_now()
        status = (
            ConnectorIngressStatus.COMPLETED
            if completed
            else ConnectorIngressStatus.RETRYABLE
        )
        next_attempt_at = settled_at + timedelta(seconds=retry_delay_seconds)
        with self._database.transaction() as connection:
            changed = connection.execute(
                """
                UPDATE connector_ingress_spool
                SET status = ?, consumer_id = NULL, lease_id = NULL,
                    lease_expires_at = NULL, next_attempt_at = ?,
                    last_error = ?, completed_at = ?, updated_at = ?
                WHERE spool_id = ? AND status = ?
                  AND consumer_id = ? AND lease_id = ?
                """,
                (
                    status.value,
                    next_attempt_at.isoformat(),
                    error,
                    settled_at.isoformat() if completed else None,
                    settled_at.isoformat(),
                    spool_id,
                    ConnectorIngressStatus.LEASED.value,
                    consumer_id,
                    lease_id,
                ),
            )
            if changed.rowcount != 1:
                raise ConnectorIngressLeaseError(
                    "The connector ingress lease no longer matches."
                )
            row = connection.execute(
                "SELECT * FROM connector_ingress_spool WHERE spool_id = ?",
                (spool_id,),
            ).fetchone()
            assert row is not None
            return self._decode(row)

    @staticmethod
    def _required_text(value: str, label: str) -> str:
        normalized = str(value).strip()
        if not normalized:
            raise ValueError(f"Connector ingress {label} cannot be empty")
        return normalized

    @staticmethod
    def _decode(row: Any) -> ConnectorIngressRecord:
        return ConnectorIngressRecord(
            spool_id=str(row["spool_id"]),
            stable_event_id=str(row["stable_event_id"]),
            connector_instance_id=str(row["connector_instance_id"]),
            config_revision=str(row["config_revision"]),
            raw_payload_json=str(row["raw_payload_json"]),
            raw_payload_sha256=str(row["raw_payload_sha256"]),
            status=ConnectorIngressStatus(str(row["status"])),
            consumer_id=(
                str(row["consumer_id"]) if row["consumer_id"] is not None else None
            ),
            lease_id=(str(row["lease_id"]) if row["lease_id"] is not None else None),
            lease_expires_at=(
                datetime.fromisoformat(str(row["lease_expires_at"]))
                if row["lease_expires_at"] is not None
                else None
            ),
            attempt_count=int(row["attempt_count"]),
            next_attempt_at=datetime.fromisoformat(str(row["next_attempt_at"])),
            last_error=(
                str(row["last_error"]) if row["last_error"] is not None else None
            ),
            created_at=datetime.fromisoformat(str(row["created_at"])),
            updated_at=datetime.fromisoformat(str(row["updated_at"])),
            completed_at=(
                datetime.fromisoformat(str(row["completed_at"]))
                if row["completed_at"] is not None
                else None
            ),
        )
