"""Shared Beichen runtime/system-event journal."""

from __future__ import annotations

import base64
import hashlib
import json
import threading
import queue
import time
from bisect import bisect_left
from itertools import islice
from collections.abc import Callable
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

from .contracts import TraceRecord, utc_now
from .contracts.common import ensure_utc


_EVENT_REF_PREFIX = "beichen-system-event:"
_QUERY_FILTER_KEYS = frozenset({
    "run_id", "event_id", "invocation_id", "tool_call_id", "task_id",
    "trace_record_id", "name", "severity", "source_component",
})
_QUERY_SCAN_LIMIT = 5_000
_DEBUG_METADATA_KEYS = frozenset({
    "run_id", "event_id", "invocation_id", "tool_call_id", "task_id", "trace_id",
    "request_id", "job_id", "stage", "operation", "status", "error_code", "exception_type",
    "elapsed_ms", "duration_ms", "input_bytes", "output_bytes", "count", "attempt",
    "sequence", "generation", "revision", "queue_depth", "row_count", "changed_count",
    "result_count", "reason_code", "source_count", "scope", "node_id", "period_key",
    "sources_exhausted", "finish_sealed", "business_committed", "ledger_cleanup",
    "step_id", "llm_name", "diagnostic_code", "os_error", "sqlite_error_name",
    "diagnostic_stack_fingerprint", "origin_module", "origin_function", "origin_line",
})
_DEBUG_REPEAT_KEYS = (
    "stage", "job_id", "step_id", "run_id", "invocation_id", "tool_call_id",
    "event_id", "task_id", "operation", "status", "reason_code", "error_code",
    "exception_type", "attempt", "generation", "revision",
)
_SENSITIVE_KEY_MARKERS = (
    "authorization",
    "body",
    "content",
    "cookie",
    "credential",
    "identity",
    "locator",
    "message",
    "password",
    "path",
    "payload",
    "prompt",
    "raw",
    "request",
    "response",
    "secret",
    "snapshot",
    "text",
    "token",
)


def _event_reference(
    value: dict[str, Any],
    *,
    prefix: str = _EVENT_REF_PREFIX,
) -> str:
    original = {key: item for key, item in value.items() if key != "event_ref"}
    encoded = json.dumps(
        original,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return f"{prefix}{hashlib.sha256(encoded).hexdigest()}"


def _valid_event_ref(value: str) -> bool:
    if not value.startswith(_EVENT_REF_PREFIX):
        return False
    digest = value.removeprefix(_EVENT_REF_PREFIX)
    return len(digest) == 64 and all(
        character in "0123456789abcdef" for character in digest
    )


def _payload_digest(value: Any) -> tuple[str, int]:
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest(), len(encoded)


def _bounded_diagnostic_value(
    value: Any,
    *,
    key: str = "",
    depth: int = 0,
) -> Any:
    normalized_key = key.casefold()
    if any(marker in normalized_key for marker in _SENSITIVE_KEY_MARKERS):
        return "[redacted]"
    if depth >= 4:
        return "[depth-limited]"
    if value is None or isinstance(value, bool | int | float):
        return value
    if isinstance(value, str):
        return value if len(value) <= 512 else value[:512] + "...[truncated]"
    if isinstance(value, dict):
        return {
            str(item_key)[:128]: _bounded_diagnostic_value(
                item,
                key=str(item_key),
                depth=depth + 1,
            )
            for item_key, item in islice(value.items(), 32)
        }
    if isinstance(value, list | tuple):
        return [
            _bounded_diagnostic_value(item, depth=depth + 1)
            for item in value[:16]
        ]
    return f"[{type(value).__name__}]"


class SystemEventJournal:
    """Append-only JSONL runtime journal shared by Beichen components."""

    component_name = "system_event_journal"

    def __init__(self, directory: str | Path, *, daily_max_bytes: int = 16 * 1024 * 1024,
                 debug_queue_capacity: int = 256) -> None:
        self.directory = Path(directory)
        self._lock = threading.RLock()
        self._started = False
        self._write_failures = 0
        self._last_error: str | None = None
        self._page_indexes: dict[Path, tuple[int, int, list[int]]] = {}
        self._daily_max_bytes = max(4096, daily_max_bytes)
        self._debug_queue: queue.Queue = queue.Queue(maxsize=debug_queue_capacity)
        self._debug_enabled = False
        self._debug_stop = threading.Event()
        self._debug_thread: threading.Thread | None = None
        self._debug_recent: dict[tuple, float] = {}
        self._drops: dict[str, int] = {}
        self._drop_lock = threading.Lock()
        self._last_drop_summary = 0.0
        self._cleanup_day: date | None = None

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            self.directory.mkdir(parents=True, exist_ok=True)
            self._started = True
            try:
                self.cleanup()
            except OSError as exc:
                self._write_failures += 1
                self._last_error = type(exc).__name__
            self._debug_stop.clear()
            if self._debug_thread is None or not self._debug_thread.is_alive():
                self._debug_thread = threading.Thread(target=self._debug_loop,
                    name="beichen-system-debug-writer", daemon=True)
                self._debug_thread.start()

    def stop(self) -> None:
        self._debug_stop.set()
        thread = self._debug_thread
        if thread is not None:
            thread.join(timeout=2.0)
        if self._lock.acquire(blocking=False):
            try:
                self._write_drop_summary(force=True)
            finally:
                self._started = False
                self._lock.release()
        else:
            self._started = False

    @property
    def debug_enabled(self) -> bool:
        return self._debug_enabled

    def set_debug_enabled(self, enabled: bool) -> None:
        self._debug_enabled = enabled is True

    def record_debug_event(self, *, name: str, source_component: str,
                           payload: dict[str, Any] | Callable[[], dict[str, Any]],
                           severity: str = "info") -> bool:
        if not self._debug_enabled or not self._started:
            return False
        if callable(payload):
            try:
                payload = payload()
            except Exception:
                self._count_drop("payload_failed")
                return False
        if not isinstance(payload, dict):
            self._count_drop("payload_invalid")
            return False
        # Never retain a caller's mutable/private object in the writer queue.
        event = {"record_kind": "debug", "timestamp": utc_now().isoformat(),
                 "name": name[:128], "source_component": source_component[:128],
                 "severity": severity, "detail": _bounded_diagnostic_value({
                     key: value for key, value in islice(payload.items(), 64)
                     if key in _DEBUG_METADATA_KEYS})}
        try:
            self._debug_queue.put_nowait(event)
            return True
        except queue.Full:
            self._count_drop("queue_full")
            return False

    def _count_drop(self, reason: str) -> None:
        with self._drop_lock:
            self._drops[reason] = self._drops.get(reason, 0) + 1

    def _debug_loop(self) -> None:
        while not self._debug_stop.is_set() or not self._debug_queue.empty():
            try:
                event = self._debug_queue.get(timeout=1.0)
            except queue.Empty:
                with self._lock:
                    if self._cleanup_day != utc_now().date():
                        try:
                            self.cleanup()
                        except OSError as exc:
                            self._write_failures += 1
                            self._last_error = type(exc).__name__
                    self._write_drop_summary()
                continue
            try:
                if not self._debug_enabled:
                    self._count_drop("debug_disabled")
                    continue
                detail = event["detail"]
                # Only compare bounded, already-whitelisted event identity metadata.
                key = (event["name"], event["source_component"], event["severity"],
                    *(str(detail.get(field, "")) for field in _DEBUG_REPEAT_KEYS))
                now = time.monotonic()
                if now - self._debug_recent.get(key, -10.0) < 1.0:
                    self._count_drop("repeat_limited")
                    continue
                if len(self._debug_recent) >= 1024:
                    self._debug_recent.clear()
                self._debug_recent[key] = now
                self._append(utc_now(), event)
            finally:
                self._debug_queue.task_done()

    def _write_drop_summary(self, *, force: bool = False) -> None:
        now = time.monotonic()
        if not self._drops or (not force and now - self._last_drop_summary < 10):
            return
        with self._drop_lock:
            counts = dict(self._drops)
            self._drops.clear()
        self._last_drop_summary = now
        self._append(utc_now(), {"record_kind": "system", "timestamp": utc_now().isoformat(),
            "name": "system_events.dropped", "severity": "warning",
            "source_component": self.component_name, "detail": {"counts": counts}},
            drop_summary=True)

    def health(self) -> dict[str, Any]:
        with self._lock:
            return {
                "status": (
                    "degraded"
                    if self._started and self._last_error is not None
                    else "healthy"
                    if self._started
                    else "stopped"
                ),
                "directory": str(self.directory),
                "write_failures": self._write_failures,
                "last_error": self._last_error,
                "debug_enabled": self._debug_enabled,
                "debug_queue_depth": self._debug_queue.qsize(),
                "debug_daily_max_bytes": self._daily_max_bytes,
                "pending_drop_counts": dict(self._drops),
                "retention_days": 7,
            }

    def record_trace(self, record: TraceRecord, *, payload_sha256: str | None = None,
                     payload_size_bytes: int | None = None) -> None:
        if payload_sha256 is None or payload_size_bytes is None:
            payload_sha256, payload_size_bytes = _payload_digest(record.payload)
        self._append(
            record.occurred_at,
            {
                "record_kind": "trace",
                "timestamp": record.occurred_at.isoformat(),
                "recorded_at": record.recorded_at.isoformat(),
                "trace_record_id": record.trace_record_id,
                "category": record.category.value,
                "name": record.name,
                "severity": record.severity.value,
                "source_component": record.source_component,
                "run_id": record.run_id,
                "invocation_id": record.invocation_id,
                "event_id": record.event_id,
                "snapshot_id": record.snapshot_id,
                "tool_call_id": record.tool_call_id,
                "task_id": record.payload.get("task_id")
                if isinstance(record.payload.get("task_id"), str)
                else None,
                "generation": record.generation,
                "payload_keys": sorted(str(key) for key in record.payload)[:64],
                "payload_sha256": payload_sha256,
                "payload_size_bytes": payload_size_bytes,
                "detail_ref": f"trace:{record.trace_record_id}",
            },
        )

    def record_operational_event(
        self,
        *,
        name: str,
        severity: str,
        source_component: str,
        payload: dict[str, Any],
    ) -> None:
        occurred_at = utc_now()
        if name.startswith(("xingshi.", "beichen.xingshi.")) or "xingshi" in source_component:
            original = payload
            payload = {key: value for key, value in islice(payload.items(), 64)
                       if key in _DEBUG_METADATA_KEYS}
            self.record_debug_event(name=name, source_component=source_component,
                payload=original, severity=severity)
        self._append(
            occurred_at,
            {
                "record_kind": "system",
                "timestamp": occurred_at.isoformat(),
                "name": name,
                "severity": severity,
                "source_component": source_component,
                "detail": _bounded_diagnostic_value(payload),
            },
        )

    def ensure_file_for_date(self, value: date | None = None) -> Path:
        day = value or utc_now().date()
        path = self._path_for_day(day)
        with self._lock:
            self.directory.mkdir(parents=True, exist_ok=True)
            path.touch(exist_ok=True)
        return path

    def latest(
        self,
        *,
        limit: int = 100,
        offset: int = 0,
    ) -> list[dict[str, Any]]:
        if limit < 1:
            return []
        offset = max(0, offset)
        rows: list[dict[str, Any]] = []
        skipped = 0
        with self._lock:
            self.directory.mkdir(parents=True, exist_ok=True)
            files = sorted(
                self.directory.glob("system_events_*.jsonl"),
                reverse=True,
            )
            for path in files:
                try:
                    lines = path.read_text(encoding="utf-8").splitlines()
                except OSError:
                    continue
                for line in reversed(lines):
                    if not line.strip():
                        continue
                    try:
                        value = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if isinstance(value, dict):
                        if skipped < offset:
                            skipped += 1
                            continue
                        rows.append(self._with_reference(value))
                    if len(rows) >= limit:
                        return rows
        return rows

    def _indexed_files(self) -> list[Path]:
        files = sorted(self.directory.glob("system_events_*.jsonl"), reverse=True)
        self._page_indexes = {
            path: index for path, index in self._page_indexes.items() if path in files
        }
        for path in files:
            stat = path.stat()
            cached = self._page_indexes.get(path)
            if cached is not None and cached[:2] == (stat.st_mtime_ns, stat.st_size):
                continue
            positions: list[int] = []
            with path.open("rb") as stream:
                while True:
                    position = stream.tell()
                    line = stream.readline()
                    if not line:
                        break
                    try:
                        value = json.loads(line)
                    except (ValueError, UnicodeDecodeError):
                        continue
                    if isinstance(value, dict):
                        positions.append(position)
            self._page_indexes[path] = (stat.st_mtime_ns, stat.st_size, positions)
        return files

    def query(
        self, *, limit: int = 20, cursor: str | None = None,
        filters: dict[str, str] | None = None, after_event_ref: str | None = None,
    ) -> dict[str, Any]:
        """Seek backwards through frozen file boundaries, never through live offsets."""
        if isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 100:
            raise ValueError("limit must be between 1 and 100")
        if filters is not None and (
            not isinstance(filters, dict) or not set(filters) <= _QUERY_FILTER_KEYS
            or any(not isinstance(v, str) or not 1 <= len(v) <= 256 for v in filters.values())
        ):
            raise ValueError("system event filters are invalid")
        if after_event_ref is not None and not _valid_event_ref(after_event_ref):
            raise ValueError("after_event_ref is invalid")
        with self._lock:
            files = [p for p in self._indexed_files() if self._date_from_path(p) is not None]
            if cursor is None:
                if len(files) > 64:
                    raise ValueError("system event retention exceeds the query snapshot limit")
                state = {
                    "files": [[self._date_from_path(p).isoformat(), p.stat().st_size,
                               p.stat().st_ino] for p in files],
                    "file_index": 0, "before": files[0].stat().st_size if files else 0,
                    "filters": filters or {}, "after_event_ref": after_event_ref,
                    "snapshot_end_ref": None,
                }
            else:
                state = self._decode_query_cursor(cursor)
                if filters is not None and filters != state["filters"]:
                    raise ValueError("cursor filters changed; start a new query without cursor")
                if after_event_ref is not None and after_event_ref != state["after_event_ref"]:
                    raise ValueError("cursor lower boundary changed")
            frozen = state["files"]
            for day, size, inode in frozen:
                path = self._path_for_day(date.fromisoformat(day))
                if path not in self._page_indexes:
                    raise ValueError("system event cursor expired: a snapshot file was removed")
                stat = path.stat()
                if stat.st_size < size or stat.st_ino != inode:
                    raise ValueError("system event cursor expired: a snapshot file was replaced")
            rows: list[dict[str, Any]] = []
            scanned = 0
            boundary_reached = state["after_event_ref"] is None
            while state["file_index"] < len(frozen):
                day, _, _ = frozen[state["file_index"]]
                path = self._path_for_day(date.fromisoformat(day))
                positions = self._page_indexes[path][2]
                index = bisect_left(positions, state["before"]) - 1
                with path.open("rb") as stream:
                    while index >= 0:
                        position = positions[index]
                        stream.seek(position)
                        record = self._with_reference(json.loads(stream.readline()))
                        state["before"] = position
                        index -= 1
                        scanned += 1
                        if state["snapshot_end_ref"] is None:
                            state["snapshot_end_ref"] = record["event_ref"]
                        if record["event_ref"] == state["after_event_ref"]:
                            boundary_reached = True
                            state["file_index"] = len(frozen)
                            break
                        detail = record.get("detail")
                        detail = detail if isinstance(detail, dict) else {}
                        if all(record.get(k, detail.get(k)) == v for k, v in state["filters"].items()):
                            rows.append(record)
                        if len(rows) == limit or scanned >= _QUERY_SCAN_LIMIT:
                            break
                if state["file_index"] == len(frozen):
                    break
                if index < 0:
                    state["file_index"] += 1
                    state["before"] = (
                        frozen[state["file_index"]][1]
                        if state["file_index"] < len(frozen) else 0
                    )
                if len(rows) == limit or scanned >= _QUERY_SCAN_LIMIT:
                    break
            has_more = state["file_index"] < len(frozen)
            if not has_more and not boundary_reached:
                raise ValueError("after_event_ref not found in retained logs; do not treat this as a complete delta")
            next_cursor = self._encode_query_cursor(state) if has_more else None
            return {
                "records": rows, "next_cursor": next_cursor,
                "snapshot_end_ref": state["snapshot_end_ref"], "order": "newest_first",
                "filters": state["filters"], "scanned_records": scanned,
                "scan_limited": scanned >= _QUERY_SCAN_LIMIT and has_more,
            }

    @staticmethod
    def _encode_query_cursor(state: dict[str, Any]) -> str:
        cursor = base64.urlsafe_b64encode(json.dumps(state, separators=(",", ":")).encode()).decode()
        if len(cursor) > 8192:
            raise ValueError("system event query cursor exceeds the supported size")
        return cursor

    @staticmethod
    def _decode_query_cursor(cursor: str) -> dict[str, Any]:
        try:
            if not isinstance(cursor, str) or not 1 <= len(cursor) <= 8192:
                raise ValueError
            state = json.loads(base64.b64decode(cursor, altchars=b"-_", validate=True))
            if not isinstance(state, dict) or set(state) != {
                "files", "file_index", "before", "filters", "after_event_ref", "snapshot_end_ref"
            }:
                raise ValueError
            files = state["files"]
            if not isinstance(files, list) or not 1 <= len(files) <= 64:
                raise ValueError
            previous_day = None
            for item in files:
                if not isinstance(item, list) or len(item) != 3:
                    raise ValueError
                day, size, inode = item
                if not isinstance(day, str) or date.fromisoformat(day).isoformat() != day:
                    raise ValueError
                if previous_day is not None and day >= previous_day:
                    raise ValueError
                previous_day = day
                if any(isinstance(v, bool) or not isinstance(v, int) or v < 0 for v in (size, inode)):
                    raise ValueError
            file_index, before = state["file_index"], state["before"]
            if type(file_index) is not int or not 0 <= file_index < len(files):
                raise ValueError
            if type(before) is not int or not 0 <= before <= files[file_index][1]:
                raise ValueError
            filters = state["filters"]
            if not isinstance(filters, dict) or not set(filters) <= _QUERY_FILTER_KEYS:
                raise ValueError
            if any(not isinstance(v, str) or not 1 <= len(v) <= 256 for v in filters.values()):
                raise ValueError
            for key in ("after_event_ref", "snapshot_end_ref"):
                if state[key] is not None and (not isinstance(state[key], str) or not _valid_event_ref(state[key])):
                    raise ValueError
            return state
        except (ValueError, TypeError, KeyError, UnicodeError) as exc:
            raise ValueError("system event cursor is invalid; start a new query without cursor") from exc

    def page(self, *, limit: int = 20, offset: int = 0) -> dict[str, Any]:
        """Index valid JSONL records once per file revision; read only this page."""
        limit = min(100, max(1, limit))
        with self._lock:
            files = self._indexed_files()
            total = sum(len(self._page_indexes[path][2]) for path in files)
            offset = min(max(0, offset), ((max(1, total) - 1) // limit) * limit)
            skip = offset
            rows = []
            for path in files:
                positions = self._page_indexes[path][2]
                if skip >= len(positions):
                    skip -= len(positions)
                    continue
                count = min(limit - len(rows), len(positions) - skip)
                with path.open("rb") as stream:
                    for index in range(len(positions) - skip - 1, len(positions) - skip - count - 1, -1):
                        stream.seek(positions[index])
                        rows.append(self._with_reference(json.loads(stream.readline())))
                skip = 0
                if len(rows) == limit:
                    break
            return {
                "records": rows, "total": total, "offset": offset, "limit": limit,
                "next_offset": offset + limit if offset + len(rows) < total else None,
            }

    def read(self, event_ref: str) -> dict[str, Any]:
        if not _valid_event_ref(event_ref):
            raise ValueError("system event reference is invalid")
        with self._lock:
            self.directory.mkdir(parents=True, exist_ok=True)
            files = sorted(
                self.directory.glob("system_events_*.jsonl"),
                reverse=True,
            )
            for path in files:
                try:
                    lines = path.read_text(encoding="utf-8").splitlines()
                except OSError:
                    continue
                for line in reversed(lines):
                    if not line.strip():
                        continue
                    try:
                        value = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if isinstance(value, dict) and event_ref == _event_reference(value):
                        return self._with_reference(value)
        raise KeyError(f"system event not found: {event_ref}")

    @staticmethod
    def _with_reference(value: dict[str, Any]) -> dict[str, Any]:
        return {**value, "event_ref": _event_reference(value)}

    def cleanup(
        self,
        *,
        now: datetime | None = None,
        retention_hours: int = 168,
    ) -> dict[str, Any]:
        current = ensure_utc(now or utc_now())
        # The diagnostic contract is seven UTC dates, including today.
        cutoff_day = current.date() - timedelta(days=6)
        deleted: list[str] = []
        kept: list[str] = []
        with self._lock:
            self.directory.mkdir(parents=True, exist_ok=True)
            for path in self.directory.glob("system_events_*.jsonl"):
                day = self._date_from_path(path)
                if day is None:
                    kept.append(path.name)
                    continue
                if day < cutoff_day:
                    path.unlink(missing_ok=True)
                    self._page_indexes.pop(path, None)
                    deleted.append(path.name)
                else:
                    kept.append(path.name)
            self._cleanup_day = current.date()
        return {
            "status": "completed",
            "checked_at": current.isoformat(),
            "retention_hours": 168,
            "retention_days": 7,
            "deleted_files": deleted,
            "kept_files": kept,
        }

    def _append(self, occurred_at: datetime, payload: dict[str, Any], *,
                drop_summary: bool = False) -> None:
        with self._lock:
            if not self._started:
                return
            try:
                self.directory.mkdir(parents=True, exist_ok=True)
                if self._cleanup_day != utc_now().date():
                    self.cleanup()
                path = self._path_for_day(ensure_utc(occurred_at).date())
                encoded = (json.dumps(payload, ensure_ascii=False, sort_keys=True,
                    separators=(",", ":")) + "\n").encode("utf-8")
                size = path.stat().st_size if path.exists() else 0
                budget = self._daily_max_bytes - 2048
                if not drop_summary and payload.get("record_kind") == "debug" and size + len(encoded) > budget:
                    self._count_drop("daily_capacity")
                    self._write_drop_summary()
                    return
                cached = self._page_indexes.get(path)
                previous_stat = path.stat() if cached is not None else None
                with path.open("ab") as file:
                    file.write(encoded)
                if cached is not None and previous_stat is not None and cached[:2] == (
                    previous_stat.st_mtime_ns, previous_stat.st_size
                ):
                    cached[2].append(previous_stat.st_size)
                    stat = path.stat()
                    self._page_indexes[path] = (stat.st_mtime_ns, stat.st_size, cached[2])
                self._last_error = None
            except Exception as exc:
                self._write_failures += 1
                self._last_error = type(exc).__name__

    def _path_for_day(self, day: date) -> Path:
        return self.directory / f"system_events_{day.isoformat()}.jsonl"

    @staticmethod
    def _date_from_path(path: Path) -> date | None:
        stem = path.stem
        prefix = "system_events_"
        if not stem.startswith(prefix):
            return None
        try:
            return date.fromisoformat(stem[len(prefix) :])
        except ValueError:
            return None


__all__ = ["SystemEventJournal"]
