from __future__ import annotations

import json
import math
import re
import time
from copy import deepcopy
from typing import Any, Callable, Iterable


MAX_EXECUTION_TRANSCRIPT_EVENTS = 128
MAX_EXECUTION_TRANSCRIPT_BYTES = 98_304
MAX_EXECUTION_TRANSCRIPT_EVENT_BYTES = 12_288
# Run snapshots add phase, task_id, and attempt_id after events have been
# recorded. Reserve their maximum encoded footprint here so the final sidecar
# envelope still satisfies the Rust contract.
_EXECUTION_TRANSCRIPT_EVENT_ENVELOPE_BYTES = 256
_MAX_RECORDED_EVENT_BYTES = (
    MAX_EXECUTION_TRANSCRIPT_EVENT_BYTES
    - _EXECUTION_TRANSCRIPT_EVENT_ENVELOPE_BYTES
)
_REGULAR_TRANSCRIPT_BYTES = (
    MAX_EXECUTION_TRANSCRIPT_BYTES - MAX_EXECUTION_TRANSCRIPT_EVENT_BYTES
)
_MAX_CONTENT_BYTES = 7_168
_MAX_PAYLOAD_BYTES = 7_168
_REDACTED = "[REDACTED]"
_TRUNCATED = "...[truncated]..."
_EVENT_KINDS = frozenset(
    {
        "message",
        "reasoning",
        "tool_call",
        "tool_result",
        "context_compaction",
        "protocol_correction",
        "terminal",
        "transcript_truncated",
    }
)
_ROLES = frozenset({"system", "user", "assistant", "tool"})
_DURABLE_EVENT_KEYS = frozenset(
    {
        "sequence",
        "at_unix_ms",
        "kind",
        "role",
        "injected",
        "native",
        "content",
        "tool_name",
        "call_id",
        "correction_kind",
        "status",
        "payload",
        "truncated",
        "original_size_bytes",
    }
)
_SECRET_KEY = re.compile(
    r"^(?:authorization|proxy_authorization|api[_-]?key|access[_-]?key|"
    r"private[_-]?key|client[_-]?secret|password|passwd|secret|credential|"
    r"cookie|set[_-]?cookie|token|access[_-]?token|refresh[_-]?token|"
    r"id[_-]?token|private[_-]?token|session[_-]?(?:id|key|token)|"
    r"qrsig|skey|p_skey)$",
    re.IGNORECASE,
)
_INLINE_SECRET = re.compile(
    r"(?i)([\"']?\b(?:authorization|api[_-]?key|access[_-]?token|"
    r"refresh[_-]?token|private[_-]?token|password|passwd|client[_-]?secret|"
    r"cookie|qrsig|skey|p_skey)\b[\"']?\s*[:=]\s*)"
    r"(?:\"[^\"]*\"|'[^']*'|[^\s,;}]+)"
)
_BEARER_SECRET = re.compile(r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+")


ExecutionEventSink = Callable[[dict[str, Any]], None]


def now_unix_ms() -> int:
    return int(time.time() * 1_000)


def _json_bytes(value: Any) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=False,
        allow_nan=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


def _truncate_text(value: str, limit: int) -> tuple[str, bool, int]:
    encoded = value.encode("utf-8", errors="replace")
    original_size = len(encoded)
    if original_size <= limit:
        return value, False, original_size
    marker = _TRUNCATED.encode("utf-8")
    available = max(0, limit - len(marker))
    head = available * 2 // 3
    tail = available - head
    bounded = (
        encoded[:head].decode("utf-8", errors="ignore")
        + _TRUNCATED
        + encoded[-tail:].decode("utf-8", errors="ignore")
        if tail
        else encoded[:head].decode("utf-8", errors="ignore") + _TRUNCATED
    )
    return bounded, True, original_size


def _redact_text(value: str) -> str:
    if value.lstrip().startswith(("{", "[")):
        try:
            parsed = json.loads(value)
        except (TypeError, ValueError, json.JSONDecodeError):
            parsed = None
        if isinstance(parsed, (dict, list)):
            safe, _ = _sanitize_value(parsed)
            return json.dumps(
                safe,
                ensure_ascii=False,
                allow_nan=False,
                separators=(",", ":"),
            )
    redacted = _BEARER_SECRET.sub(f"Bearer {_REDACTED}", value)
    return _INLINE_SECRET.sub(lambda match: f"{match.group(1)}{_REDACTED}", redacted)


def _sanitize_value(
    value: Any,
    *,
    key: str | None = None,
    depth: int = 0,
) -> tuple[Any, bool]:
    if key is not None and _SECRET_KEY.fullmatch(key):
        return _REDACTED, False
    if value is None or isinstance(value, (bool, int)):
        return value, False
    if isinstance(value, float):
        return (value, False) if math.isfinite(value) else (str(value), True)
    if isinstance(value, str):
        return _redact_text(value), False
    if depth >= 10:
        return _TRUNCATED, True
    if isinstance(value, dict):
        result: dict[str, Any] = {}
        truncated = False
        for index, (raw_key, item) in enumerate(value.items()):
            if index >= 128:
                result["__truncated_entries__"] = len(value) - index
                truncated = True
                break
            item_key = str(raw_key)[:256]
            safe, item_truncated = _sanitize_value(
                item,
                key=item_key,
                depth=depth + 1,
            )
            result[item_key] = safe
            truncated = truncated or item_truncated
        return result, truncated
    if isinstance(value, (list, tuple)):
        result = []
        truncated = len(value) > 128
        for item in value[:128]:
            safe, item_truncated = _sanitize_value(item, depth=depth + 1)
            result.append(safe)
            truncated = truncated or item_truncated
        if len(value) > 128:
            result.append({"truncated_items": len(value) - 128})
        return result, truncated
    return _redact_text(str(value)), True


def _bounded_payload(value: Any, limit: int) -> tuple[Any, bool, int]:
    safe, truncated = _sanitize_value(value)
    encoded = _json_bytes(safe)
    original_size = len(encoded)
    if original_size <= limit:
        return safe, truncated, original_size
    preview, _, _ = _truncate_text(encoded.decode("utf-8"), limit - 128)
    return (
        {
            "preview": preview,
            "truncated": True,
            "original_size_bytes": original_size,
        },
        True,
        original_size,
    )


def _compact_event_to_recorded_limit(
    event: dict[str, Any],
    *,
    sequence: int,
    at_unix_ms: int,
    kind: str,
    role: Any,
) -> dict[str, Any]:
    encoded = _json_bytes(event)
    if len(encoded) <= _MAX_RECORDED_EVENT_BYTES:
        return event

    compact_payload = {
        key: event[key]
        for key in ("tool_name", "call_id", "correction_kind", "status")
        if key in event
    }
    original = len(encoded)
    source = encoded.decode("utf-8")

    def candidate(preview_limit: int) -> dict[str, Any]:
        preview = (
            _truncate_text(source, preview_limit)[0]
            if preview_limit > 0
            else ""
        )
        return {
            "sequence": sequence,
            "at_unix_ms": at_unix_ms,
            "kind": kind,
            **({"role": role} if role in _ROLES else {}),
            **compact_payload,
            "payload": {
                "preview": preview,
                "truncated": True,
                "original_size_bytes": original,
            },
            "truncated": True,
            "original_size_bytes": original,
        }

    def fits(current: dict[str, Any]) -> bool:
        payload = current.get("payload")
        return (
            len(_json_bytes(current)) <= _MAX_RECORDED_EVENT_BYTES
            and len(_json_bytes(payload)) <= _MAX_PAYLOAD_BYTES
        )

    # Preview text can be rich in quotes and backslashes. Its UTF-8 size is
    # therefore not its size after it is embedded in JSON again. Find the
    # largest preview whose final encoded envelope fits instead of assuming a
    # fixed byte subtraction is sufficient.
    low = 0
    high = len(encoded)
    best = candidate(0)
    while low <= high:
        middle = (low + high) // 2
        current = candidate(middle)
        if fits(current):
            best = current
            low = middle + 1
        else:
            high = middle - 1

    # Keep this as a hard postcondition even if future preview formatting makes
    # encoded size non-monotonic.
    while not fits(best):
        preview = best["payload"]["preview"]
        if not preview:
            best.pop("payload", None)
            break
        best["payload"]["preview"] = preview[: len(preview) // 2]
    return best


def _enveloped_transcript_size(recorded_bytes: int, event_count: int) -> int:
    return (
        recorded_bytes
        + event_count * _EXECUTION_TRANSCRIPT_EVENT_ENVELOPE_BYTES
        + 2
    )


def _legacy_event_shape_is_safe(value: Any, sequence: int) -> bool:
    if not isinstance(value, dict) or not set(value).issubset(_DURABLE_EVENT_KEYS):
        return False
    if value.get("sequence") != sequence or value.get("kind") not in _EVENT_KINDS:
        return False
    at_unix_ms = value.get("at_unix_ms")
    if (
        not isinstance(at_unix_ms, int)
        or isinstance(at_unix_ms, bool)
        or at_unix_ms <= 0
    ):
        return False
    if "role" in value and value.get("role") not in _ROLES:
        return False
    for key in ("tool_name", "call_id", "correction_kind", "status"):
        item = value.get(key)
        if key in value and (
            not isinstance(item, str) or not item or len(item) > 256
        ):
            return False
    for key in ("injected", "native", "truncated"):
        if key in value and not isinstance(value.get(key), bool):
            return False
    if "content" in value and not isinstance(value.get("content"), str):
        return False
    original_size = value.get("original_size_bytes")
    if "original_size_bytes" in value and (
        not isinstance(original_size, int)
        or isinstance(original_size, bool)
        or original_size < 0
    ):
        return False
    try:
        _json_bytes(value)
    except (TypeError, ValueError):
        return False
    return True


def normalize_execution_event(
    value: Any,
    *,
    sequence: int,
) -> dict[str, Any] | None:
    if not isinstance(value, dict):
        return None
    kind = value.get("kind")
    if kind not in _EVENT_KINDS:
        return None
    raw_time = value.get("at_unix_ms")
    at_unix_ms = (
        raw_time
        if isinstance(raw_time, int) and not isinstance(raw_time, bool) and raw_time > 0
        else now_unix_ms()
    )
    event: dict[str, Any] = {
        "sequence": sequence,
        "at_unix_ms": at_unix_ms,
        "kind": kind,
    }
    role = value.get("role")
    if role in _ROLES:
        event["role"] = role
    for key in (
        "tool_name",
        "call_id",
        "correction_kind",
        "status",
    ):
        item = value.get(key)
        if isinstance(item, str) and item:
            event[key] = item[:256]
    for key in ("injected", "native"):
        item = value.get(key)
        if isinstance(item, bool):
            event[key] = item

    truncated = value.get("truncated") is True
    original_size = value.get("original_size_bytes")
    content = value.get("content")
    if isinstance(content, str):
        safe_content, content_truncated, content_size = _truncate_text(
            _redact_text(content),
            _MAX_CONTENT_BYTES,
        )
        event["content"] = safe_content
        truncated = truncated or content_truncated
        if content_truncated:
            original_size = max(
                content_size,
                original_size if isinstance(original_size, int) else 0,
            )
    if "payload" in value:
        payload, payload_truncated, payload_size = _bounded_payload(
            value.get("payload"),
            _MAX_PAYLOAD_BYTES,
        )
        event["payload"] = payload
        truncated = truncated or payload_truncated
        if payload_truncated:
            original_size = max(
                payload_size,
                original_size if isinstance(original_size, int) else 0,
            )
    event["truncated"] = truncated
    if isinstance(original_size, int) and not isinstance(original_size, bool):
        event["original_size_bytes"] = max(0, original_size)

    return _compact_event_to_recorded_limit(
        event,
        sequence=sequence,
        at_unix_ms=at_unix_ms,
        kind=kind,
        role=role,
    )


def bounded_execution_transcript(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, (list, tuple)):
        return []
    raw_events = list(value)
    terminal_raw: Any = None
    if raw_events and isinstance(raw_events[-1], dict):
        if raw_events[-1].get("kind") == "terminal":
            terminal_raw = raw_events.pop()

    result: list[dict[str, Any]] = []
    total_bytes = 0
    regular_event_limit = (
        MAX_EXECUTION_TRANSCRIPT_EVENTS - 1
        if terminal_raw is not None
        else MAX_EXECUTION_TRANSCRIPT_EVENTS
    )
    regular_byte_limit = (
        _REGULAR_TRANSCRIPT_BYTES
        if terminal_raw is not None
        else MAX_EXECUTION_TRANSCRIPT_BYTES
    )
    for raw_event in raw_events:
        if len(result) >= regular_event_limit:
            break
        event = normalize_execution_event(raw_event, sequence=len(result) + 1)
        if event is None:
            continue
        event_bytes = len(_json_bytes(event))
        if (
            _enveloped_transcript_size(
                total_bytes + event_bytes,
                len(result) + 1,
            )
            > regular_byte_limit
        ):
            break
        result.append(event)
        total_bytes += event_bytes

    if terminal_raw is not None:
        terminal = normalize_execution_event(
            terminal_raw,
            sequence=len(result) + 1,
        )
        if terminal is not None:
            terminal_bytes = len(_json_bytes(terminal))
            while result and (
                _enveloped_transcript_size(
                    total_bytes + terminal_bytes,
                    len(result) + 1,
                )
                > MAX_EXECUTION_TRANSCRIPT_BYTES
            ):
                total_bytes -= len(_json_bytes(result.pop()))
                terminal = normalize_execution_event(
                    terminal_raw,
                    sequence=len(result) + 1,
                )
                if terminal is None:
                    break
                terminal_bytes = len(_json_bytes(terminal))
            if terminal is not None and (
                _enveloped_transcript_size(
                    total_bytes + terminal_bytes,
                    len(result) + 1,
                )
                <= MAX_EXECUTION_TRANSCRIPT_BYTES
            ):
                result.append(terminal)
    return result


def migrate_durable_execution_transcript(value: Any) -> Any:
    """Tightly migrate transcripts emitted by the pre-envelope-size recorder."""

    if (
        not isinstance(value, list)
        or len(value) > MAX_EXECUTION_TRANSCRIPT_EVENTS
        or any(
            not _legacy_event_shape_is_safe(event, index)
            for index, event in enumerate(value, start=1)
        )
    ):
        return value
    normalized = bounded_execution_transcript(value)
    if normalized == value:
        return value

    recorded_bytes = sum(len(_json_bytes(event)) for event in value)
    boundary_migration_needed = any(
        len(_json_bytes(event)) > _MAX_RECORDED_EVENT_BYTES for event in value
    ) or (
        _enveloped_transcript_size(recorded_bytes, len(value))
        > MAX_EXECUTION_TRANSCRIPT_BYTES
    )
    if not boundary_migration_needed:
        return value
    if value and value[-1].get("kind") == "terminal":
        if not normalized or normalized[-1].get("kind") != "terminal":
            return value
    return normalized


class ExecutionTranscriptRecorder:
    def __init__(self, sink: ExecutionEventSink | None = None) -> None:
        self._sink = sink
        self._events: list[dict[str, Any]] = []
        self._total_bytes = 0
        self._dropped_events = 0
        self._truncation_emitted = False

    def emit(self, kind: str, *, force: bool = False, **fields: Any) -> None:
        event = normalize_execution_event(
            {"kind": kind, "at_unix_ms": now_unix_ms(), **fields},
            sequence=len(self._events) + 1,
        )
        if event is None:
            return
        encoded_size = len(_json_bytes(event))
        limit = (
            MAX_EXECUTION_TRANSCRIPT_BYTES if force else _REGULAR_TRANSCRIPT_BYTES
        )
        event_limit = (
            MAX_EXECUTION_TRANSCRIPT_EVENTS
            if force
            else MAX_EXECUTION_TRANSCRIPT_EVENTS - 1
        )
        if (
            len(self._events) >= event_limit
            or _enveloped_transcript_size(
                self._total_bytes + encoded_size,
                len(self._events) + 1,
            )
            > limit
        ):
            self._dropped_events += 1
            self._emit_truncation_marker()
            return
        self._append(event, encoded_size)

    def terminal(self, status: str, *, payload: Any = None) -> None:
        fields: dict[str, Any] = {"status": status}
        if payload is not None:
            fields["payload"] = payload
        self.emit("terminal", force=True, **fields)

    def snapshot(self) -> list[dict[str, Any]]:
        return deepcopy(self._events)

    def _emit_truncation_marker(self) -> None:
        if self._truncation_emitted:
            return
        marker = normalize_execution_event(
            {
                "kind": "transcript_truncated",
                "at_unix_ms": now_unix_ms(),
                "status": "limit_reached",
                "payload": {"dropped_events": self._dropped_events},
                "truncated": True,
            },
            sequence=len(self._events) + 1,
        )
        if marker is None:
            return
        encoded_size = len(_json_bytes(marker))
        if (
            len(self._events) < MAX_EXECUTION_TRANSCRIPT_EVENTS - 1
            and _enveloped_transcript_size(
                self._total_bytes + encoded_size,
                len(self._events) + 1,
            )
            <= _REGULAR_TRANSCRIPT_BYTES
        ):
            self._truncation_emitted = True
            self._append(marker, encoded_size)

    def _append(self, event: dict[str, Any], encoded_size: int) -> None:
        self._events.append(event)
        self._total_bytes += encoded_size
        if self._sink is None:
            return
        try:
            self._sink(deepcopy(event))
        except Exception:
            # Observability must never alter provider execution semantics.
            return


def transcript_size_bytes(events: Iterable[dict[str, Any]]) -> int:
    return len(_json_bytes(list(events)))
