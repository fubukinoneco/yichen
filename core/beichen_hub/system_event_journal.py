"""Shared Beichen runtime/system-event journal."""

from __future__ import annotations

import base64
import hashlib
import json
import os
import stat
import threading
import queue
import time
from bisect import bisect_left
from collections.abc import Callable
from dataclasses import dataclass
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

from .contracts import TraceRecord, utc_now
from .contracts.common import ensure_utc
from .system_event_projection import DiagnosticProjection
from .system_event_vocabulary import PUBLIC_METADATA_VALUES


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
_REPARSE = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
_MONITOR_SUMMARY_SECONDS = 60.0
_MONITOR_TRACES = {
    ("scheduler.tick_failed", "beichen.scheduler"): "schedule_event_source",
    ("llm_core.maintenance.heartbeat_failed", "llm_core_health_maintenance"): "llm_core_health_maintenance",
    ("module_health.heartbeat", "module_health_maintenance"): "module_health_maintenance",
    ("run_once", "agent_task_maintenance"): "agent_task_maintenance",
}
_REQUEST_EVIDENCE_FIELDS = frozenset({
    "run_id", "invocation_id", "event_id", "tool_call_id", "execution_id", "task_id", "request_id",
    "gateway_request_id", "parent_request_id", "trace_id", "schedule_id", "occurrence_key", "job_id", "step_id",
})


@dataclass
class _MonitorEpisode:
    signature: dict[str, Any]
    latest: dict[str, Any]
    summary_after: float
    repeat_count: int = 0
    first_repeat_at: str | None = None
    last_repeat_at: str | None = None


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


def _ordinary_info(info: os.stat_result, *, directory: bool) -> bool:
    if getattr(info, "st_file_attributes", 0) & _REPARSE:
        return False
    if directory:
        return stat.S_ISDIR(info.st_mode)
    return stat.S_ISREG(info.st_mode) and info.st_nlink == 1


def _ordinary(path: Path, *, directory: bool) -> bool:
    try:
        return _ordinary_info(path.lstat(), directory=directory)
    except FileNotFoundError:
        return False


class SystemEventJournal:
    """Append-only JSONL runtime journal shared by Beichen components."""

    component_name = "system_event_journal"

    def __init__(self, directory: str | Path, *, daily_max_bytes: int = 16 * 1024 * 1024,
                 debug_queue_capacity: int = 256, read_legacy_parent: bool = False) -> None:
        self.directory = Path(directory)
        if read_legacy_parent and self.directory.name != "support":
            raise ValueError("legacy parent is only supported by the dedicated support directory")
        self._legacy_directory = self.directory.parent if read_legacy_parent else None
        self._projection = DiagnosticProjection()
        self._lock = threading.RLock()
        self._started = False
        self._write_failures = 0
        self._retention_failures = 0
        self._last_error: str | None = None
        self._last_retention_error: str | None = None
        self._last_written_at: str | None = None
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
        self._next_storage_retry = 0.0
        self._monitor_episodes: dict[tuple[str, str], _MonitorEpisode] = {}

    def _prepare_directory(self) -> None:
        for directory in (*reversed(self.directory.absolute().parents), self.directory):
            if not _ordinary(directory, directory=True):
                directory.mkdir(exist_ok=True)
                if not _ordinary(directory, directory=True):
                    raise OSError("system event directory is not an ordinary directory")

    def start(self) -> None:
        with self._lock:
            if self._started:
                return
            self._started = True
            try:
                self._prepare_directory()
            except OSError as exc:
                self._storage_failure(exc)
            else:
                self._cleanup_if_due()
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
        event = self._event(
            utc_now(), "debug", name, severity, source_component,
            self._projection.metadata(payload),
        )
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
                    if time.monotonic() >= self._next_storage_retry:
                        self._cleanup_if_due()
                        self._flush_monitor_episodes(time.monotonic())
                    self._write_drop_summary()
                continue
            try:
                if not self._debug_enabled:
                    self._count_drop("debug_disabled")
                    continue
                detail = event["detail"]
                # Only compare bounded, already-whitelisted event identity metadata.
                key = (event["name"], event.get("event_name_ref"), event["source_component"],
                    event.get("source_component_ref"), event["severity"],
                    *(str(detail.get(field, detail.get(f"{field}_ref", ""))) for field in _DEBUG_REPEAT_KEYS))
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
        with self._lock:
            self._flush_monitor_episodes(time.monotonic(), close=True)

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
                    if self._started and (self._last_error is not None or self._last_retention_error is not None)
                    else "healthy"
                    if self._started
                    else "stopped"
                ),
                "directory": str(self.directory),
                "write_failures": self._write_failures,
                "last_error": self._last_error,
                "retention_failures": self._retention_failures,
                "last_retention_error": self._last_retention_error,
                "last_written_at": self._last_written_at,
                "debug_enabled": self._debug_enabled,
                "debug_queue_depth": self._debug_queue.qsize(),
                "debug_daily_max_bytes": self._daily_max_bytes,
                "pending_drop_counts": dict(self._drops),
                "pending_monitor_repeats": sum(episode.repeat_count for episode in self._monitor_episodes.values()),
                "retention_days": 7,
            }

    def _event(self, occurred_at: datetime, kind: str, name: str, severity: str,
               source_component: str, detail: dict[str, Any]) -> dict[str, Any]:
        return {
            "record_kind": kind, "timestamp": occurred_at.isoformat(),
            **self._projection.event_identity(name, source_component),
            "severity": severity if severity in {"debug", "info", "warning", "error", "critical"} else "info",
            "detail": detail,
        }

    def record_trace(self, record: TraceRecord, *, payload_size_bytes: int | None = None) -> None:
        if record.name == "llm.stream.delta" and record.severity.value == "info":
            return  # Stream fragments remain in private trace, not in shareable logs.
        detail = self._projection.trace_detail(record.name, record.payload)
        self._record_support(
            utc_now(),
            {
                **self._event(record.occurred_at, "trace", record.name, record.severity.value,
                              record.source_component, detail),
                "recorded_at": record.recorded_at.isoformat(),
                "trace_record_id": record.trace_record_id,
                "category": record.category.value,
                "run_id": record.run_id,
                "invocation_id": record.invocation_id,
                "event_id": record.event_id,
                "snapshot_id": record.snapshot_id,
                "tool_call_id": record.tool_call_id,
                "task_id": detail.get("task_id"),
                "generation": record.generation,
                "payload_size_bytes": payload_size_bytes,
                "detail_ref": f"trace:{record.trace_record_id}",
            },
            raw_metadata=record.payload,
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
        self._record_support(occurred_at, self._event(
            occurred_at, "system", name, severity, source_component,
            self._projection.metadata(payload),
        ), raw_metadata=payload)

    def _record_support(self, occurred_at: datetime, event: dict[str, Any], *, raw_metadata: Any) -> None:
        name, component = event["name"], event["source_component"]
        detail = event["detail"]
        pair = name, component
        owner = _MONITOR_TRACES.get(pair)
        quiet = False
        recovered = False
        if pair == ("automation.owner_result", "beichen.automation"):
            task_name = detail.get("task_name")
            if task_name in PUBLIC_METADATA_VALUES["task_name"]:
                owner = task_name
                recovered = detail.get("status") == "succeeded"
        elif pair == ("llm_core.heartbeat.healthy", "llm_core_health_maintenance"):
            owner = "llm_core_health_maintenance"
            quiet = True
        elif pair == ("module_health.heartbeat", "module_health_maintenance"):
            if detail.get("repair_count") != 0 or detail.get("modules_truncated"):
                owner = None  # Actual repair activity or an incomplete observation.
            elif detail.get("status") == "healthy":
                quiet = True
            elif detail.get("status") == "degraded" and event["severity"] == "info":
                event = {**event, "severity": "warning"}
        # A private request ID may have been omitted by the projection. That
        # still makes this a distinct business observation, not a poll.
        if owner is None or any(event.get(field) is not None or (
            isinstance(raw_metadata, dict) and raw_metadata.get(field) is not None
        ) for field in _REQUEST_EVIDENCE_FIELDS):
            self._append(occurred_at, event)
            return
        with self._lock:
            now = time.monotonic()
            if quiet or recovered:
                self._flush_monitor_episodes(now, close=True, owner=owner)
                if not quiet:
                    self._append(occurred_at, event)
                return
            if event["severity"] not in {"error", "warning", "critical"}:
                self._append(occurred_at, event)
                return
            key = owner, name
            signature = {"severity": event["severity"],
                         **{key: value for key, value in detail.items() if key != "consecutive_failures"}}
            previous = self._monitor_episodes.get(key)
            if previous is not None and previous.signature == signature:
                previous.latest = detail
                previous.repeat_count += 1
                previous.last_repeat_at = event["timestamp"]
                if previous.first_repeat_at is None:
                    previous.first_repeat_at = previous.last_repeat_at
                self._flush_monitor_episode(key, previous, now)
                return
            if previous is not None and not self._flush_monitor_episode(key, previous, now, force=True):
                # A failed flush leaves the old count intact. The write health
                # exposes that the new observation could not be recorded.
                return
            if self._append(occurred_at, event):
                self._monitor_episodes[key] = _MonitorEpisode(signature, detail, now + _MONITOR_SUMMARY_SECONDS)

    def _flush_monitor_episode(self, key: tuple[str, str], episode: _MonitorEpisode,
                               now: float, *, force: bool = False) -> bool:
        if not episode.repeat_count or (not force and now < episode.summary_after):
            return True
        utc = utc_now()
        if not self._append(utc, self._event(utc, "system", "system_events.monitoring_repeated", "warning",
                self.component_name, {"task_name": key[0], "observation": key[1],
                    "repeat_count": episode.repeat_count, "first_repeated_at": episode.first_repeat_at,
                    "last_repeated_at": episode.last_repeat_at, "latest": episode.latest})):
            return False
        episode.repeat_count = 0
        episode.first_repeat_at = None
        episode.summary_after = now + _MONITOR_SUMMARY_SECONDS
        return True

    def _flush_monitor_episodes(self, now: float, *, close: bool = False, owner: str | None = None) -> None:
        # The finite keys come only from the built-in owners and trace pairs.
        for key, episode in tuple(self._monitor_episodes.items()):
            if owner is not None and key[0] != owner:
                continue
            if self._flush_monitor_episode(key, episode, now, force=close) and close:
                del self._monitor_episodes[key]

    def record_core_observation(self, payload: dict[str, Any]) -> None:
        projected = self._projection.core_detail(payload)
        if projected is None:
            return
        name, severity, detail = projected
        occurred_at = utc_now()
        self._append(occurred_at, self._event(
            occurred_at, "system", name, severity, "beichen.llm_core", detail,
        ))

    def ensure_file_for_date(self, value: date | None = None) -> Path:
        day = value or utc_now().date()
        path = self._path_for_day(day)
        with self._lock:
            self._prepare_directory()
            if not _ordinary(path, directory=False):
                path.touch(exist_ok=False)
        return path

    def _log_files(self) -> list[Path]:
        directories = (self.directory, self._legacy_directory)
        files = [path for directory in directories if directory is not None
                 and _ordinary(directory, directory=True)
                 for path in directory.glob("system_events_*.jsonl")
                 if self._date_from_path(path) is not None and _ordinary(path, directory=False)]
        return sorted(files, key=lambda path: (self._date_from_path(path), path.parent == self.directory),
                      reverse=True)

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
            files = self._log_files()
            for path in files:
                try:
                    lines = path.read_text(encoding="utf-8").splitlines()
                except (OSError, UnicodeDecodeError):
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
        files = self._log_files()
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
                               p.stat().st_ino, "active" if p.parent == self.directory else "legacy"]
                              for p in files],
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
            for day, size, inode, source in frozen:
                path = self._path_for_day(date.fromisoformat(day), source=source)
                if path not in self._page_indexes:
                    raise ValueError("system event cursor expired: a snapshot file was removed")
                stat = path.stat()
                if stat.st_size < size or stat.st_ino != inode:
                    raise ValueError("system event cursor expired: a snapshot file was replaced")
            rows: list[dict[str, Any]] = []
            scanned = 0
            boundary_reached = state["after_event_ref"] is None
            while state["file_index"] < len(frozen):
                day, _, _, source = frozen[state["file_index"]]
                path = self._path_for_day(date.fromisoformat(day), source=source)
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

    def _decode_query_cursor(self, cursor: str) -> dict[str, Any]:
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
            previous_key = None
            for item in files:
                if not isinstance(item, list) or len(item) not in {3, 4}:
                    raise ValueError
                if len(item) == 3:
                    item.append("legacy" if self._legacy_directory is not None else "active")
                day, size, inode, source = item
                if not isinstance(day, str) or date.fromisoformat(day).isoformat() != day:
                    raise ValueError
                if source not in {"active", "legacy"} or (source == "legacy" and self._legacy_directory is None):
                    raise ValueError
                key = day, source == "active"
                if previous_key is not None and key >= previous_key:
                    raise ValueError
                previous_key = key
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
            files = self._log_files()
            for path in files:
                try:
                    lines = path.read_text(encoding="utf-8").splitlines()
                except (OSError, UnicodeDecodeError):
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
            try:
                if not _ordinary(self.directory, directory=True):
                    self._prepare_directory()
                failure: OSError | None = None
                for path in self._log_files():
                    day = self._date_from_path(path)
                    if day is not None and day < cutoff_day:
                        try:
                            path.unlink(missing_ok=True)
                        except OSError as error:
                            failure = failure or error
                        else:
                            self._page_indexes.pop(path, None)
                            deleted.append(path.name)
                    else:
                        kept.append(path.name)
                if failure is not None:
                    raise failure
            except OSError as error:
                self._retention_failures += 1
                self._last_retention_error = type(error).__name__
                raise
            else:
                self._last_retention_error = None
            finally:
                self._cleanup_day = current.date()
        return {
            "status": "completed",
            "checked_at": current.isoformat(),
            "retention_hours": 168,
            "retention_days": 7,
            "deleted_files": deleted,
            "kept_files": kept,
        }

    def _cleanup_if_due(self) -> None:
        current = utc_now()
        if self._cleanup_day != current.date():
            try:
                self.cleanup(now=current)
            except OSError:
                # Retention has its own health status; an old locked segment
                # must not prevent the new day from being logged.
                pass

    def _append(self, occurred_at: datetime, payload: dict[str, Any], *,
                drop_summary: bool = False) -> bool:
        with self._lock:
            if not self._started:
                return False
            try:
                if time.monotonic() < self._next_storage_retry:
                    self._write_failures += 1
                    return False
                if not _ordinary(self.directory, directory=True):
                    self._prepare_directory()
                self._cleanup_if_due()
                path = self._path_for_day(ensure_utc(occurred_at).date())
                encoded = (json.dumps({**payload, "diagnostic_version": 2}, ensure_ascii=False, sort_keys=True,
                    separators=(",", ":")) + "\n").encode("utf-8")
                try:
                    previous_stat = path.lstat()
                except FileNotFoundError:
                    previous_stat = None
                if previous_stat is not None and not _ordinary_info(previous_stat, directory=False):
                    raise OSError("system event file is not an ordinary file")
                size = previous_stat.st_size if previous_stat is not None else 0
                budget = self._daily_max_bytes - 2048
                if not drop_summary and payload.get("record_kind") == "debug" and size + len(encoded) > budget:
                    self._count_drop("daily_capacity")
                    self._write_drop_summary()
                    return False
                cached = self._page_indexes.get(path)
                if previous_stat is None:
                    with path.open("xb") as file:
                        file.write(encoded)
                else:
                    flags = os.O_WRONLY | os.O_APPEND | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
                    with os.fdopen(os.open(path, flags), "ab") as file:
                        opened = os.fstat(file.fileno())
                        if not _ordinary_info(opened, directory=False) or (
                            opened.st_dev, opened.st_ino
                        ) != (previous_stat.st_dev, previous_stat.st_ino):
                            raise OSError("system event file identity changed before append")
                        file.write(encoded)
                if cached is not None and previous_stat is not None and cached[:2] == (
                    previous_stat.st_mtime_ns, previous_stat.st_size
                ):
                    cached[2].append(previous_stat.st_size)
                    stat = path.stat()
                    self._page_indexes[path] = (stat.st_mtime_ns, stat.st_size, cached[2])
                self._last_error = None
                self._last_written_at = utc_now().isoformat()
                return True
            except Exception as exc:
                self._storage_failure(exc)
                return False

    def _storage_failure(self, error: Exception) -> None:
        self._write_failures += 1
        self._last_error = type(error).__name__
        self._next_storage_retry = time.monotonic() + 30

    def _path_for_day(self, day: date, *, source: str = "active") -> Path:
        directory = self._legacy_directory if source == "legacy" else self.directory
        if directory is None:
            raise ValueError("no legacy system event directory")
        return directory / f"system_events_{day.isoformat()}.jsonl"

    @staticmethod
    def _date_from_path(path: Path) -> date | None:
        stem = path.stem
        prefix = "system_events_"
        if not stem.startswith(prefix):
            return None
        try:
            day = date.fromisoformat(stem[len(prefix) :])
            return day if path.name == f"system_events_{day.isoformat()}.jsonl" else None
        except ValueError:
            return None


__all__ = ["SystemEventJournal"]
