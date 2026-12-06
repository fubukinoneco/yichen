from __future__ import annotations

import sqlite3
import hashlib
import json
import zlib
import threading
from collections import OrderedDict
from typing import Any

from ..contracts import TraceRecord, TraceRecordId
from ..errors import HUB_XINGSHI_TRACE_WRITE_FAILED, HubRuntimeError
from .codec import PayloadCodec
from .sqlite_database import SQLiteDatabase
from ..system_event_journal import SystemEventJournal
from ..tool_failure_diagnostics import filter_failure_metadata


class SQLiteTraceRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
        system_event_journal: SystemEventJournal | None = None,
    ) -> None:
        self._database = database
        self._codec = codec
        self._system_event_journal = system_event_journal
        self._xingshi_runs: OrderedDict[str, bool] = OrderedDict()
        self._scope_lock = threading.Lock()

    def bind_xingshi_run(self, run_id: str) -> None:
        if run_id is not None:
            self._remember_run(run_id, True)

    def _remember_run(self, run_id: str, formal: bool) -> None:
        with self._scope_lock:
            self._xingshi_runs[run_id] = formal
            self._xingshi_runs.move_to_end(run_id)
            if len(self._xingshi_runs) > 4096:
                self._xingshi_runs.popitem(last=False)

    def is_xingshi_run(self, run_id: str | None) -> bool:
        if run_id is None:
            return False
        with self._scope_lock:
            if run_id in self._xingshi_runs:
                return self._xingshi_runs[run_id]
        # Recovered runs retain the original trusted inbound source, not a UI flag.
        row = self._database.read_one("""SELECT inbound.* FROM trace_records submission
            JOIN trace_records inbound ON inbound.event_id=submission.event_id
            WHERE submission.run_id=? AND submission.name='inbound.event.submitted'
              AND inbound.name='inbound.event.received' ORDER BY inbound.row_number LIMIT 1""", (run_id,))
        formal = row is not None and self._decode_row(row).payload.get("source_adapter") == "xingshi_formal"
        self._remember_run(run_id, formal)
        return formal

    @property
    def debug_enabled(self) -> bool:
        return self._system_event_journal is not None and self._system_event_journal.debug_enabled

    def record_debug_event(self, *, name: str, source_component: str,
                           payload: dict[str, Any], severity: str = "info") -> None:
        if self._system_event_journal is not None:
            self._system_event_journal.record_debug_event(name=name,
                source_component=source_component, payload=payload, severity=severity)

    def record_system_trace(self, record: TraceRecord) -> None:
        """Publish a bounded diagnostic without storing a second full trace."""
        if self._system_event_journal is not None:
            self._system_event_journal.record_trace(record)

    def record_recovery_summary(self, *, name: str, source_component: str,
                                payload: dict[str, Any]) -> None:
        # Per-round model, tool, context and ledger events remain detailed-only.
        if name != "run.crash_recovered" or self._system_event_journal is None:
            return
        summary = {}
        if isinstance(payload.get("run_id"), str):
            summary["run_id"] = payload["run_id"]
        for key in ("revision", "generation"):
            value = payload.get(key)
            if type(value) is int and value >= 0:
                summary[key] = value
        self._system_event_journal.record_operational_event(name=name,
            severity="info", source_component=source_component, payload=summary)

    def _is_debug_record(self, record: TraceRecord) -> bool:
        if record.category.value not in {"runtime_event", "error", "llm_request", "llm_event", "tool_call", "tool_result"}:
            return False
        if record.name in {"inbound.event.processed", "information.finalized"}:
            return False
        return (record.name.startswith(("xingshi.", "beichen.xingshi."))
                or "xingshi" in record.source_component
                or self.is_xingshi_run(record.run_id))

    def save(self, record: TraceRecord) -> None:
        if self._is_debug_record(record):
            if self._system_event_journal is not None:
                metadata = {"run_id": record.run_id, "invocation_id": record.invocation_id,
                            "event_id": record.event_id, "tool_call_id": record.tool_call_id}
                if record.severity.value == "error":
                    self._system_event_journal.record_operational_event(name=record.name,
                        severity="error", source_component=record.source_component,
                        payload={**metadata, "error_code": record.payload.get("error_code", record.name),
                            **filter_failure_metadata(record.payload),
                            **{key: record.payload[key] for key in ("llm_name", "exception_type", "diagnostic_code")
                               if record.payload.get(key) is not None}})
                elif record.category.value == "runtime_event":
                    self.record_recovery_summary(name=record.name,
                        source_component=record.source_component,
                        payload={**record.payload, **metadata, "generation": record.generation
                            if record.generation is not None else record.payload.get("generation")})
                self.record_debug_event(name=record.name, source_component=record.source_component,
                    severity=record.severity.value, payload={**record.payload, **metadata})
            return
        try:
            with self._database.transaction() as connection:
                self.insert(connection, record)
        except Exception as exc:
            raise HubRuntimeError(
                HUB_XINGSHI_TRACE_WRITE_FAILED,
                "The full trace record could not be saved.",
            ) from exc

    def save_model_result(self, record: TraceRecord, *, snapshot_id: str) -> None:
        encoded = self._codec.encode(record.payload)
        if encoded.uncompressed_bytes > 16 * 1024 * 1024:
            raise HubRuntimeError("HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED", "The model returned successfully, but its complete terminal result exceeds the durable-result safety budget.")
        try:
            with self._database.transaction() as connection:
                existing = connection.execute("SELECT * FROM model_result_pending WHERE run_id=? AND invocation_id=?", (record.run_id, record.invocation_id)).fetchone()
                if existing is not None:
                    if existing["event_id"] != record.event_id or existing["terminal_sha256"] != encoded.sha256 or existing["snapshot_id"] != snapshot_id:
                        raise ValueError("terminal result identity or version changed")
                    self._verify_result_index(existing)
                    terminal = connection.execute("SELECT * FROM trace_records WHERE trace_record_id=?", (existing["terminal_trace_id"],)).fetchone()
                    self._verified_payload(terminal)
                    return
                snapshot = connection.execute("SELECT * FROM prompt_snapshots WHERE snapshot_id=?", (snapshot_id,)).fetchone()
                if snapshot is None or snapshot["run_id"] != record.run_id or snapshot["invocation_id"] != record.invocation_id or snapshot["root_event_id"] != record.event_id:
                    raise ValueError("terminal result has no matching durable frozen prompt")
                bindings = self._snapshot_bindings(connection, snapshot)
                pending = connection.execute("SELECT count(*) AS count, coalesce(sum(terminal_bytes),0) AS bytes FROM model_result_pending WHERE status='pending'").fetchone()
                if pending["count"] >= 64 or pending["bytes"] + encoded.uncompressed_bytes > 128 * 1024 * 1024:
                    raise ValueError("durable terminal-result backlog resource budget exhausted")
                self.insert(connection, record)
                index = {
                    "run_id": record.run_id, "invocation_id": record.invocation_id, "event_id": record.event_id,
                    "terminal_trace_id": record.trace_record_id, "terminal_sha256": encoded.sha256,
                    "terminal_bytes": encoded.uncompressed_bytes, "snapshot_id": snapshot_id,
                    "snapshot_sha256": snapshot["payload_sha256"], "output_trace_id": None, "output_sha256": None,
                    "snapshot_bindings_json": json.dumps(bindings, sort_keys=True, separators=(",", ":")),
                    "completed_children_json": "[]", "status": "pending",
                }
                connection.execute(
                    """INSERT INTO model_result_pending(run_id,invocation_id,event_id,terminal_trace_id,terminal_sha256,terminal_bytes,snapshot_id,snapshot_sha256,snapshot_bindings_json,state_sha256)
                       VALUES(?,?,?,?,?,?,?,?,?,?)""",
                    (record.run_id, record.invocation_id, record.event_id, record.trace_record_id, encoded.sha256, encoded.uncompressed_bytes, snapshot_id, snapshot["payload_sha256"], index["snapshot_bindings_json"], _result_index_sha256(index)),
                )
        except Exception as exc:
            raise HubRuntimeError("HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED", "The model returned successfully, but its complete terminal result could not be persisted; no final delivery is confirmed.") from exc

    def formal_artifact_recovery_metadata(self, run_id: str) -> dict[str, Any]:
        """Verify bounded terminal-result indexes without decoding any response."""
        rows = self._database.read_all("SELECT * FROM model_result_pending WHERE run_id=? ORDER BY invocation_id LIMIT 1025", (run_id,))
        if len(rows) > 1024:
            raise ValueError("formal artifact model-result index projection exceeds its budget")
        for row in rows:
            self._verify_result_index(row)
            if row["status"] not in {"pending", "completed"}:
                raise ValueError("formal artifact model-result status is unknown")
            if row["status"] == "pending":
                return {"protected": True, "invocation_id": row["invocation_id"]}
        return {"protected": False}

    def model_result(self, *, run_id: str, invocation_id: str, event_id: str) -> dict[str, Any] | None:
        index = self._database.read_one("SELECT * FROM model_result_pending WHERE run_id=? AND invocation_id=?", (run_id, invocation_id))
        if index is None:
            return None
        if index["event_id"] != event_id:
            raise HubRuntimeError("HUB-AGENT-MODEL-RESULT-CORRUPTED", "Terminal result belongs to another root event.")
        try:
            self._verify_result_index(index)
            row = self._database.read_one("SELECT * FROM trace_records WHERE trace_record_id=?", (index["terminal_trace_id"],))
            if (
                row is None or row["payload_sha256"] != index["terminal_sha256"]
                or row["payload_bytes"] != index["terminal_bytes"]
                or row["name"] != "model.result.terminal_pending"
                or row["run_id"] != run_id or row["invocation_id"] != invocation_id
                or row["event_id"] != event_id or row["snapshot_id"] != index["snapshot_id"]
            ):
                raise ValueError("terminal result index does not match its full payload")
            payload = self._verified_payload(row)
            snapshot = self._database.read_one("SELECT * FROM prompt_snapshots WHERE snapshot_id=?", (index["snapshot_id"],))
            if (snapshot is None or snapshot["payload_sha256"] != index["snapshot_sha256"]
                    or snapshot["run_id"] != run_id or snapshot["invocation_id"] != invocation_id or snapshot["root_event_id"] != event_id):
                raise ValueError("terminal frozen snapshot binding changed")
            self._verified_payload(snapshot)
            for binding in json.loads(index["snapshot_bindings_json"]):
                source = self._database.read_one("SELECT * FROM prompt_snapshots WHERE snapshot_id=?", (binding["snapshot_id"],))
                if (source is None or source["payload_sha256"] != binding["sha256"]
                        or source["payload_bytes"] != binding["payload_bytes"] or source["run_id"] != run_id):
                    raise ValueError("terminal prompt reference closure changed")
                self._verified_payload(source)
            result = {
                "payload": payload, "completed_children": set(json.loads(index["completed_children_json"])),
                "status": index["status"], "result_sha256": index["terminal_sha256"],
                "terminal_trace_id": index["terminal_trace_id"],
            }
            if index["output_trace_id"] is not None:
                output = self._database.read_one("SELECT * FROM trace_records WHERE trace_record_id=?", (index["output_trace_id"],))
                if output is None or output["run_id"] != run_id or output["invocation_id"] != invocation_id or output["event_id"] != event_id or output["payload_sha256"] != index["output_sha256"]:
                    raise ValueError("adapted output binding changed")
                result["output"] = self._verified_payload(output)
            return result
        except Exception as exc:
            raise HubRuntimeError("HUB-AGENT-MODEL-RESULT-CORRUPTED", "The durable terminal result or its frozen prompt is incomplete or damaged; it was not regenerated.") from exc

    def save_model_result_output(self, record: TraceRecord) -> None:
        with self._database.transaction() as connection:
            index = connection.execute("SELECT * FROM model_result_pending WHERE run_id=? AND invocation_id=?", (record.run_id, record.invocation_id)).fetchone()
            if index is None:
                self.insert(connection, record)
                return
            self._verify_result_index(index)
            if index["event_id"] != record.event_id:
                raise ValueError("adapted output belongs to another root event")
            if index["output_trace_id"] is not None:
                existing = connection.execute("SELECT * FROM trace_records WHERE trace_record_id=?", (index["output_trace_id"],)).fetchone()
                if self._codec.encode(record.payload).sha256 != existing["payload_sha256"]:
                    raise ValueError("adapted terminal output version changed")
                self._verified_payload(existing)
                return
            self.insert(connection, record)
            children = set(json.loads(index["completed_children_json"])) | {"adapted_output"}
            updated = {**dict(index), "output_trace_id": record.trace_record_id, "output_sha256": self._codec.encode(record.payload).sha256, "completed_children_json": json.dumps(sorted(children))}
            connection.execute("UPDATE model_result_pending SET output_trace_id=?,output_sha256=?,completed_children_json=?,state_sha256=? WHERE run_id=? AND invocation_id=?", (record.trace_record_id, updated["output_sha256"], updated["completed_children_json"], _result_index_sha256(updated), record.run_id, record.invocation_id))

    def complete_model_result_child(self, *, run_id: str, invocation_id: str, child: str) -> None:
        if child not in {"thought", "projection", "budget", "provider_deliveries", "context_notice"}:
            raise ValueError("unknown terminal-result child")
        with self._database.transaction() as connection:
            index = connection.execute("SELECT * FROM model_result_pending WHERE run_id=? AND invocation_id=?", (run_id, invocation_id)).fetchone()
            if index is None:
                return
            self._verify_result_index(index)
            children = set(json.loads(index["completed_children_json"])) | {child}
            status = "completed" if {"adapted_output", "thought", "projection", "budget", "provider_deliveries"} <= children else "pending"
            updated = {**dict(index), "completed_children_json": json.dumps(sorted(children)), "status": status}
            connection.execute("UPDATE model_result_pending SET completed_children_json=?,status=?,state_sha256=? WHERE run_id=? AND invocation_id=?", (updated["completed_children_json"], status, _result_index_sha256(updated), run_id, invocation_id))

    @staticmethod
    def _verify_result_index(row: sqlite3.Row) -> None:
        if row["state_sha256"] != _result_index_sha256(dict(row)):
            raise ValueError("terminal-result child receipt or index binding is damaged")

    @classmethod
    def _snapshot_bindings(cls, connection: sqlite3.Connection, snapshot: sqlite3.Row) -> list[dict[str, Any]]:
        queue = [str(snapshot["snapshot_id"])]
        bindings: dict[str, dict[str, Any]] = {}
        byte_count = 0
        while queue:
            identity = queue.pop()
            if identity in bindings:
                continue
            row = connection.execute("SELECT * FROM prompt_snapshots WHERE snapshot_id=?", (identity,)).fetchone()
            if (row is None or row["run_id"] != snapshot["run_id"] or row["root_event_id"] != snapshot["root_event_id"]
                    or str(row["created_at"])[:10] != str(snapshot["created_at"])[:10]):
                raise ValueError("terminal prompt reference is missing or belongs to another run")
            payload = cls._verified_payload(row)
            byte_count += row["payload_bytes"]
            if len(bindings) >= 1024 or byte_count > 32 * 1024 * 1024:
                raise ValueError("terminal prompt reference closure exceeds its safety budget")
            bindings[identity] = {"snapshot_id": identity, "sha256": row["payload_sha256"], "payload_bytes": row["payload_bytes"]}
            queue.extend(str(reference["source_snapshot_id"]) for reference in payload.get("message_references", ()) if reference is not None)
            queue.extend(str(payload[key]) for key in ("capability_catalog_reference", "sequence_protocol_catalog_reference") if payload.get(key) is not None)
        return [bindings[key] for key in sorted(bindings)]

    @staticmethod
    def _verified_payload(row: sqlite3.Row) -> Any:
        declared = int(row["payload_bytes"])
        if not 0 <= declared <= 32 * 1024 * 1024:
            raise ValueError("durable result or prompt exceeds its declared safety budget")
        if row["payload_codec"] == "json":
            raw = bytes(row["payload"])
        elif row["payload_codec"] == "json+zlib":
            decoder = zlib.decompressobj()
            raw = decoder.decompress(bytes(row["payload"]), declared + 1)
            if not decoder.eof or decoder.unused_data:
                raise ValueError("durable-result compressed payload is incomplete or oversized")
        else:
            raise ValueError("unknown durable-result codec")
        if len(raw) != row["payload_bytes"] or hashlib.sha256(raw).hexdigest() != row["payload_sha256"]:
            raise ValueError("durable-result hash or length mismatch")
        return json.loads(raw)

    def insert(
        self,
        connection: sqlite3.Connection,
        record: TraceRecord,
    ) -> None:
        encoded = self._codec.encode(record.payload)
        connection.execute(
            """
            INSERT INTO trace_records(
                trace_record_id, category, name, severity,
                source_component, run_id, invocation_id, event_id,
                snapshot_id, tool_call_id, generation,
                occurred_at, recorded_at, payload_codec, payload,
                payload_sha256, payload_bytes
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                record.trace_record_id,
                record.category.value,
                record.name,
                record.severity.value,
                record.source_component,
                record.run_id,
                record.invocation_id,
                record.event_id,
                record.snapshot_id,
                record.tool_call_id,
                record.generation,
                record.occurred_at.isoformat(),
                record.recorded_at.isoformat(),
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
            ),
        )
        if (record.run_id is not None and record.name == "inbound.event.submitted"
                and isinstance(record.payload, dict)
                and record.payload.get("diagnostic_origin_version") == 1):
            connection.execute(
                """INSERT OR IGNORE INTO trace_diagnostic_runs(run_id, started_row)
                   SELECT ?, row_number FROM trace_records WHERE trace_record_id=?""",
                (record.run_id, record.trace_record_id),
            )
        if self._system_event_journal is not None:
            self._system_event_journal.record_trace(record,
                payload_size_bytes=encoded.uncompressed_bytes)

    def get(self, trace_record_id: TraceRecordId) -> TraceRecord:
        row = self._database.read_one(
            """
            SELECT * FROM trace_records
            WHERE trace_record_id = ?
            """,
            (trace_record_id,),
        )
        if row is None:
            raise KeyError(f"trace record not found: {trace_record_id}")
        return self._decode_row(row)

    def get_tool_flow_trace(self, trace_record_id: TraceRecordId) -> TraceRecord | None:
        limit = 64 * 1024
        row = self._database.read_one(
            """SELECT * FROM trace_records WHERE trace_record_id = ?
               AND source_component = 'beichen.capability_executor'
               AND category IN ('tool_call', 'tool_result')
               AND payload_bytes BETWEEN 0 AND ? AND length(payload) <= ?""",
            (trace_record_id, limit, limit),
        )
        return self._decode_row(row, declared_bytes=row["payload_bytes"]) if row is not None else None

    def latest_for_run(
        self,
        run_id: str,
        *,
        limit: int = 100,
    ) -> tuple[TraceRecord, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM trace_records
            WHERE run_id = ?
            ORDER BY row_number DESC
            LIMIT ?
            """,
            (run_id, limit),
        )
        return tuple(self._decode_row(row) for row in rows)

    def diagnostic_page_for_run(self, run_id: str, *, scope: list[str],
                                category: str, cursor: str | None) -> dict[str, Any]:
        from .trace_paging import read_trace_page
        return read_trace_page(self._database, run_id=run_id, scope=scope,
            category=category, cursor=cursor)

    def latest(self, *, limit: int = 100) -> tuple[TraceRecord, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM trace_records
            ORDER BY row_number DESC
            LIMIT ?
            """,
            (limit,),
        )
        return tuple(self._decode_row(row) for row in rows)

    def latest_for_event(
        self,
        event_id: str,
        *,
        limit: int = 100,
    ) -> tuple[TraceRecord, ...]:
        rows = self._database.read_all(
            """
            SELECT * FROM trace_records
            WHERE event_id = ?
            ORDER BY row_number DESC
            LIMIT ?
            """,
            (event_id, limit),
        )
        return tuple(self._decode_row(row) for row in rows)

    def _decode_row(self, row: sqlite3.Row, *, declared_bytes: int | None = None) -> TraceRecord:
        payload = self._codec.decode(
            codec=row["payload_codec"],
            payload=bytes(row["payload"]),
            sha256=row["payload_sha256"],
            declared_bytes=declared_bytes,
        )
        return TraceRecord.model_validate(
            {
                "trace_record_id": row["trace_record_id"],
                "category": row["category"],
                "name": row["name"],
                "severity": row["severity"],
                "source_component": row["source_component"],
                "run_id": row["run_id"],
                "invocation_id": row["invocation_id"],
                "event_id": row["event_id"],
                "snapshot_id": row["snapshot_id"],
                "tool_call_id": row["tool_call_id"],
                "generation": row["generation"],
                "occurred_at": row["occurred_at"],
                "recorded_at": row["recorded_at"],
                "payload": payload,
            }
        )

    def health(self) -> dict[str, Any]:
        return self._database.health(table_counts=("trace_records", "prompt_snapshots", "model_result_pending"))


def _result_index_sha256(index: dict[str, Any]) -> str:
    payload = {key: index[key] for key in (
        "run_id", "invocation_id", "event_id", "terminal_trace_id", "terminal_sha256", "terminal_bytes",
        "snapshot_id", "snapshot_sha256", "snapshot_bindings_json", "output_trace_id", "output_sha256", "completed_children_json", "status",
    )}
    return hashlib.sha256(json.dumps(payload, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
