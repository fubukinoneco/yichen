from __future__ import annotations

import json
import sqlite3
import threading
from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Protocol

from ..contracts import sequence_canonical_hash
from ..xingshi_graph.sqlite_database import sqlite_file_uri


@dataclass(frozen=True, slots=True)
class ProtocolInvocationPin:
    invocation_id: str
    protocol_id: str
    protocol_version: str
    caller_binding: Mapping[str, Any]
    registry_generation: int = 0
    input_hash: str | None = None
    script_manifest_hash: str | None = None
    parent_operation_id: str | None = None


class ProtocolInvocationJournal(Protocol):
    def start(self) -> int: ...

    def begin(self, pin: ProtocolInvocationPin) -> None: ...

    def record_node(
        self,
        invocation_id: str,
        *,
        node_id: str,
        status: str,
        receipt: Mapping[str, Any] | None,
    ) -> None: ...

    def finish(
        self,
        invocation_id: str,
        *,
        status: str,
        output_hash: str | None = None,
    ) -> None: ...

    def health(self) -> Mapping[str, Any]: ...

    def suspend(self, invocation_id: str, checkpoint: Mapping[str, Any]) -> None: ...

    def checkpoint(self, invocation_id: str) -> dict[str, Any]: ...

    def continuation_proof(self, invocation_id: str) -> dict[str, Any]: ...

    def resume(self, invocation_id: str, checkpoint_hash: str) -> None: ...


class InMemoryProtocolInvocationJournal:
    def __init__(self) -> None:
        self._records: dict[str, dict[str, Any]] = {}
        self._lock = threading.RLock()

    def start(self) -> int:
        recovered = 0
        for record in self._records.values():
            if record["status"] == "running":
                record["status"] = "recovery_blocked"
                recovered += 1
        return recovered

    def begin(self, pin: ProtocolInvocationPin) -> None:
        if pin.invocation_id in self._records:
            raise ValueError("protocol invocation already exists")
        self._records[pin.invocation_id] = {
            "pin": pin,
            "status": "running",
            "nodes": [],
            "output_hash": None,
        }

    def record_node(
        self,
        invocation_id: str,
        *,
        node_id: str,
        status: str,
        receipt: Mapping[str, Any] | None,
    ) -> None:
        self._records[invocation_id]["nodes"].append(
            {
                "node_id": node_id,
                "status": status,
                "receipt": dict(receipt) if receipt is not None else None,
            }
        )

    def finish(
        self,
        invocation_id: str,
        *,
        status: str,
        output_hash: str | None = None,
    ) -> None:
        self._records[invocation_id]["status"] = status
        self._records[invocation_id]["output_hash"] = output_hash

    def suspend(self, invocation_id: str, checkpoint: Mapping[str, Any]) -> None:
        value = _checkpoint_value(checkpoint)
        with self._lock:
            record = self._records[invocation_id]
            if record["status"] != "running":
                raise ValueError("only a running invocation can await its child")
            record.update(status="awaiting_child", checkpoint=value)

    def checkpoint(self, invocation_id: str) -> dict[str, Any]:
        with self._lock:
            record = self._records.get(invocation_id)
            if record is None or record["status"] != "awaiting_child":
                raise ValueError("the invocation has no resumable child checkpoint")
            return _checkpoint_value(record["checkpoint"])

    def continuation_proof(self, invocation_id: str) -> dict[str, Any]:
        with self._lock:
            record = self._records.get(invocation_id)
            if record is None or "checkpoint" not in record:
                raise ValueError("the invocation has no durable child admission")
            value = _checkpoint_value(record["checkpoint"])
            if value.get("parent_operation_id") != record["pin"].parent_operation_id:
                raise ValueError("the child admission differs from its original operation")
            return value

    def resume(self, invocation_id: str, checkpoint_hash: str) -> None:
        with self._lock:
            checkpoint = self.checkpoint(invocation_id)
            if sequence_canonical_hash(checkpoint) != checkpoint_hash:
                raise ValueError("the invocation checkpoint changed before resume")
            self._records[invocation_id]["status"] = "running"

    def health(self) -> Mapping[str, Any]:
        return {
            "kind": "memory",
            "records": len(self._records),
            "recovery_blocked": sum(
                record["status"] == "recovery_blocked"
                for record in self._records.values()
            ),
        }


class SQLiteProtocolInvocationJournal:
    """Small durable journal for pins and node receipts, not a second runtime."""

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)
        self._lock = threading.RLock()
        self._legacy_protocol_hash_column = False

    def start(self) -> int:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with self._connect() as connection:
            connection.execute(
                """
                CREATE TABLE IF NOT EXISTS protocol_invocations (
                    invocation_id TEXT PRIMARY KEY,
                    protocol_id TEXT NOT NULL,
                    protocol_version TEXT NOT NULL,
                    registry_generation INTEGER NOT NULL DEFAULT 0,
                    input_hash TEXT,
                    script_manifest_hash TEXT,
                    parent_operation_id TEXT,
                    caller_binding_json TEXT NOT NULL,
                    status TEXT NOT NULL,
                    current_node_id TEXT,
                    node_receipts_json TEXT NOT NULL,
                    started_at TEXT NOT NULL,
                    finished_at TEXT,
                    output_hash TEXT,
                    resume_checkpoint_json TEXT
                )
                """
            )
            self._ensure_columns(connection)
            self._legacy_protocol_hash_column = any(
                str(row[1]) == "protocol_hash"
                for row in connection.execute(
                    "PRAGMA table_info(protocol_invocations)"
                ).fetchall()
            )
            cursor = connection.execute(
                """
                UPDATE protocol_invocations
                SET status = 'recovery_blocked', finished_at = ?
                WHERE status = 'running'
                """,
                (_utc_text(),),
            )
            return max(0, cursor.rowcount)

    def begin(self, pin: ProtocolInvocationPin) -> None:
        with self._lock, self._connect() as connection:
            if self._legacy_protocol_hash_column:
                # Existing journals may still have the former NOT NULL column.
                # Keep them writable without computing or restoring that field.
                connection.execute(
                    """
                    INSERT INTO protocol_invocations (
                        invocation_id, protocol_id, protocol_version, protocol_hash,
                        registry_generation, input_hash, script_manifest_hash,
                        parent_operation_id, caller_binding_json, status,
                        current_node_id, node_receipts_json, started_at, finished_at,
                        output_hash
                    ) VALUES (?, ?, ?, '', ?, ?, ?, ?, ?, 'running', NULL, '[]', ?, NULL, NULL)
                    """,
                    (
                        pin.invocation_id,
                        pin.protocol_id,
                        pin.protocol_version,
                        pin.registry_generation,
                        pin.input_hash,
                        pin.script_manifest_hash,
                        pin.parent_operation_id,
                        _json(pin.caller_binding),
                        _utc_text(),
                    ),
                )
            else:
                connection.execute(
                    """
                    INSERT INTO protocol_invocations (
                        invocation_id, protocol_id, protocol_version,
                        registry_generation, input_hash, script_manifest_hash,
                        parent_operation_id, caller_binding_json, status,
                        current_node_id, node_receipts_json, started_at, finished_at,
                        output_hash
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'running', NULL, '[]', ?, NULL, NULL)
                    """,
                    (
                        pin.invocation_id,
                        pin.protocol_id,
                        pin.protocol_version,
                        pin.registry_generation,
                        pin.input_hash,
                        pin.script_manifest_hash,
                        pin.parent_operation_id,
                        _json(pin.caller_binding),
                        _utc_text(),
                    ),
                )

    def record_node(
        self,
        invocation_id: str,
        *,
        node_id: str,
        status: str,
        receipt: Mapping[str, Any] | None,
    ) -> None:
        with self._lock, self._connect() as connection:
            row = connection.execute(
                "SELECT node_receipts_json FROM protocol_invocations WHERE invocation_id = ?",
                (invocation_id,),
            ).fetchone()
            if row is None:
                raise ValueError("protocol invocation is not journaled")
            receipts = json.loads(str(row[0]))
            receipts.append(
                {
                    "node_id": node_id,
                    "status": status,
                    "receipt": dict(receipt) if receipt is not None else None,
                }
            )
            connection.execute(
                """
                UPDATE protocol_invocations
                SET current_node_id = ?, node_receipts_json = ?
                WHERE invocation_id = ?
                """,
                (node_id, _json(receipts), invocation_id),
            )

    def finish(
        self,
        invocation_id: str,
        *,
        status: str,
        output_hash: str | None = None,
    ) -> None:
        with self._lock, self._connect() as connection:
            connection.execute(
                """
                UPDATE protocol_invocations
                SET status = ?, finished_at = ?, output_hash = ?
                WHERE invocation_id = ?
                """,
                (status, _utc_text(), output_hash, invocation_id),
            )

    def suspend(self, invocation_id: str, checkpoint: Mapping[str, Any]) -> None:
        value = _checkpoint_value(checkpoint)
        with self._lock, self._connect() as connection:
            cursor = connection.execute(
                "UPDATE protocol_invocations SET status='awaiting_child', "
                "resume_checkpoint_json=?, finished_at=NULL "
                "WHERE invocation_id=? AND status='running'",
                (_json(value), invocation_id),
            )
            if cursor.rowcount != 1:
                raise ValueError("only a running invocation can await its child")

    def checkpoint(self, invocation_id: str) -> dict[str, Any]:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT resume_checkpoint_json FROM protocol_invocations "
                "WHERE invocation_id=? AND status='awaiting_child'",
                (invocation_id,),
            ).fetchone()
        if row is None or row[0] is None:
            raise ValueError("the invocation has no resumable child checkpoint")
        return _checkpoint_value(json.loads(str(row[0])))

    def continuation_proof(self, invocation_id: str) -> dict[str, Any]:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT resume_checkpoint_json, parent_operation_id FROM protocol_invocations "
                "WHERE invocation_id=?", (invocation_id,),
            ).fetchone()
        if row is None or row[0] is None:
            raise ValueError("the invocation has no durable child admission")
        value = _checkpoint_value(json.loads(str(row[0])))
        if value.get("parent_operation_id") != row[1]:
            raise ValueError("the child admission differs from its original operation")
        return value

    def resume(self, invocation_id: str, checkpoint_hash: str) -> None:
        with self._lock, self._connect() as connection:
            connection.execute("BEGIN IMMEDIATE")
            row = connection.execute(
                "SELECT resume_checkpoint_json FROM protocol_invocations "
                "WHERE invocation_id=? AND status='awaiting_child'",
                (invocation_id,),
            ).fetchone()
            if (row is None or row[0] is None
                    or sequence_canonical_hash(json.loads(str(row[0]))) != checkpoint_hash):
                raise ValueError("the invocation checkpoint is unavailable or changed")
            connection.execute(
                "UPDATE protocol_invocations SET status='running', finished_at=NULL "
                "WHERE invocation_id=? AND status='awaiting_child'", (invocation_id,),
            )

    def health(self) -> Mapping[str, Any]:
        if not self.path.exists():
            return {"kind": "sqlite", "records": 0, "recovery_blocked": 0}
        with self._connect() as connection:
            records = int(
                connection.execute(
                    "SELECT COUNT(*) FROM protocol_invocations"
                ).fetchone()[0]
            )
            blocked = int(
                connection.execute(
                    "SELECT COUNT(*) FROM protocol_invocations WHERE status = 'recovery_blocked'"
                ).fetchone()[0]
            )
        return {"kind": "sqlite", "records": records, "recovery_blocked": blocked}

    def read(self, invocation_id: str) -> dict[str, Any] | None:
        with self._connect() as connection:
            row = connection.execute(
                "SELECT * FROM protocol_invocations WHERE invocation_id = ?",
                (invocation_id,),
            ).fetchone()
        if row is None:
            return None
        return dict(row)

    def read_status(self, invocation_id: str) -> str | None:
        """Read one indexed status without creating, migrating or opening writes."""
        connection = sqlite3.connect(
            sqlite_file_uri(self.path) + "?mode=ro",
            uri=True,
            timeout=0.05,
        )
        try:
            row = connection.execute(
                "SELECT status FROM protocol_invocations WHERE invocation_id = ? LIMIT 1",
                (invocation_id,),
            ).fetchone()
            return str(row[0]) if row is not None else None
        finally:
            connection.close()

    def _connect(self) -> sqlite3.Connection:
        connection = sqlite3.connect(self.path, timeout=10)
        connection.row_factory = sqlite3.Row
        return connection

    @staticmethod
    def _ensure_columns(connection: sqlite3.Connection) -> None:
        existing = {
            str(row[1])
            for row in connection.execute(
                "PRAGMA table_info(protocol_invocations)"
            ).fetchall()
        }
        additions = {
            "registry_generation": "INTEGER NOT NULL DEFAULT 0",
            "input_hash": "TEXT",
            "script_manifest_hash": "TEXT",
            "parent_operation_id": "TEXT",
            "output_hash": "TEXT",
            "resume_checkpoint_json": "TEXT",
        }
        for name, declaration in additions.items():
            if name not in existing:
                connection.execute(
                    f"ALTER TABLE protocol_invocations ADD COLUMN {name} {declaration}"
                )


def _json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _checkpoint_value(value: Mapping[str, Any]) -> dict[str, Any]:
    serialized = _json(dict(value))
    if len(serialized.encode("utf-8")) > 1_048_576:
        raise ValueError("the protocol child checkpoint exceeds its bounded size")
    return json.loads(serialized)


def _utc_text() -> str:
    return datetime.now(timezone.utc).isoformat()
