"""Ephemeral provider body preview for a single admitted native conversation."""
from __future__ import annotations

import json
import re
import threading
from collections.abc import Callable

from core.llm_core import EventType, LLMEvent

from .public_web import PUBLIC_WEB_CITATION_MARKER


_PREVIEW_BYTES = 64 * 1024
_EXPRESSION_SOURCE_CHARS = 16_384
_EXPRESSION_FENCE = "```yc1"
_FENCE_OPEN = re.compile(r"```yc1[ \t]*\r?\n\Z")
_FENCE_CLOSE = re.compile(r"```[ \t]*\r?\n\Z")
_UNRESOLVED_MARKUP = re.compile(r"[<{\[`~\x00-\x08\x0b\x0c\x0e-\x1f\x7f\u2028\u2029]|\r(?!\n)")
_COMMAND_START = re.compile(r"[ \t]*/")
_CITATION_EXAMPLE = re.compile(r"`" + PUBLIC_WEB_CITATION_MARKER.pattern + r"`(?=[^`])")
_CITATION_TAIL_CHARS = 128
_CITATION_PREVIEW = "\u2026"
_EXPRESSION_TYPES = frozenset({
    "bar", "line", "pie", "scatter", "function", "drawing", "table", "timeline",
    "tree", "flow", "network", "columns", "sum", "quiz", "experiment", "group",
})
_CONTROL_KEYS = frozenset({"action", "channel", "reasoning", "reasoning_content", "tool_calls"})


def _strict_json_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs) or {"action", "channel"} <= result.keys():
        raise ValueError("ambiguous expression object")
    return result


def _reject_constant(_):
    raise ValueError("nonfinite expression value")


def _public_expression_envelope(source: str) -> bool:
    if len(source) > _EXPRESSION_SOURCE_CHARS:
        return False
    try:
        obj = json.loads(source, object_pairs_hook=_strict_json_object, parse_constant=_reject_constant)
    except (ValueError, RecursionError):
        return False
    # The WebView's expression parser remains the authority for component
    # schemas. Candidates there never have a raw-source fallback while live.
    return (isinstance(obj, dict) and isinstance(obj.get("type"), str)
            and obj["type"] in _EXPRESSION_TYPES and not (_CONTROL_KEYS & obj.keys())
            and ("version" not in obj or type(obj["version"]) is int and obj["version"] == 1))


class _PublicBody:
    """Release stable prose and whole closed expression fences, never controls."""

    def __init__(self) -> None:
        self._line_start = True
        self._line_blank = True
        self._pending_cr = False
        self._after_backslash = False
        self._markup_tail = ""
        self._fence: str | None = None
        self._opening_end = 0
        self._fence_line_start = 0
        self._deferred = False

    def feed(self, text: str) -> str:
        if self._deferred:
            return ""
        if self._pending_cr:
            text = "\r" + text
        self._pending_cr = text.endswith("\r")
        if self._pending_cr:
            text = text[:-1]
        output: list[str] = []
        lines = text.split("\n")
        for index, line in enumerate(lines):
            if index < len(lines) - 1:
                line += "\n"
            if not line:
                continue
            if self._fence is None:
                fence_opening = self._feed_prose(line, output)
                if self._deferred:
                    break
                if fence_opening is None:
                    continue
                line = fence_opening
                self._fence, self._opening_end, self._fence_line_start = "", 0, 0

            # Buffer the possible fence from its first backtick. Unsupported
            # fences / oversized ambiguous input remain terminal-only.
            self._fence += line
            if len(self._fence) > _EXPRESSION_SOURCE_CHARS + 256:
                self._fence, self._deferred = None, True
                break
            if not self._opening_end:
                if not line.endswith("\n"):
                    lead = self._fence.rstrip(" \t\r")
                    if not _EXPRESSION_FENCE.startswith(lead):
                        self._fence, self._deferred = None, True
                        break
                elif _FENCE_OPEN.fullmatch(self._fence):
                    self._opening_end = self._fence_line_start = len(self._fence)
                else:
                    self._fence, self._deferred = None, True
                    break
                continue

            if line.endswith("\n"):
                if _FENCE_CLOSE.fullmatch(self._fence[self._fence_line_start:]):
                    if not _public_expression_envelope(self._fence[self._opening_end:self._fence_line_start]):
                        self._fence, self._deferred = None, True
                        break
                    output.append(self._fence)
                    self._fence = None
                    self._line_start = self._line_blank = True
                else:
                    self._fence_line_start = len(self._fence)
        return "".join(output)

    def _feed_prose(self, line: str, output: list[str]) -> str | None:
        """Append visible prose, or return the rest of a possible fence opener."""
        line = self._markup_tail + line
        self._markup_tail = ""
        offset = 0
        while offset < len(line):
            if self._line_blank and _COMMAND_START.match(line, offset):
                # All configured meme command prefixes start with slash.
                self._deferred = True
                break
            marker = _UNRESOLVED_MARKUP.search(line, offset)
            start = marker.start() if marker else len(line)
            if start > offset:
                prose = line[offset:start]
                output.append(prose)
                self._line_start = prose.endswith("\n")
                self._line_blank = self._line_start or self._line_blank and not prose.strip(" \t")
                self._after_backslash = prose.endswith("\\")
            if marker is None:
                break

            lead = marker[0]
            if not self._after_backslash and lead in "[`":
                if lead == "`" and start + 1 == len(line):
                    # The next byte distinguishes a fence from the inline example.
                    self._markup_tail = "`"
                    break
                example = line.startswith("`[", start)
                if lead == "`" and not example and self._line_start:
                    return line[start:]
                if lead == "[" or example:
                    pattern = _CITATION_EXAMPLE if example else PUBLIC_WEB_CITATION_MARKER
                    citation = pattern.match(line, start)
                    if citation is not None:
                        # Shape alone proves nothing. Keep a non-markup boundary
                        # without disclosing the source or numbering it here.
                        output.append(_CITATION_PREVIEW)
                        self._line_start = False
                        offset = citation.end()
                        continue
                    if not line.endswith("\n") and len(line) - start <= _CITATION_TAIL_CHARS:
                        self._markup_tail = line[start:]
                        break
            self._deferred = True
            break
        return None


def _is_clean_body_completion(event: LLMEvent) -> bool:
    reason = event.data.get("finish_reason")
    status = event.data.get("status")
    # Preserve only a provisional body that may immediately reconcile with an
    # authoritative completion. Never keep a preview across a tool turn.
    return (event.event_type == EventType.TASK_COMPLETED and not event.data.get("tool_calls")
            and isinstance(text := event.data.get("text"), str) and bool(text.strip())
            and status in (None, "completed")
            and reason in (None, "stop", "completed", "end_turn"))


class NativeTextStream:
    def __init__(self, request_id: str, run_id: str, admitted: Callable[[], bool]) -> None:
        self.request_id = request_id
        self.run_id = run_id
        self._admitted = admitted
        self._lock = threading.Lock()
        self._closed = False
        self._invocation_id: str | None = None
        self._authority: Callable[[], bool] | None = None
        self._attempt = 0
        self._sequence = 0
        self._body: _PublicBody | None = None
        self._pending = ""
        self._emitted_bytes = 0
        self._displayed_attempt: str | None = None
        self._reset = False

    def begin(self, invocation_id: str, authorized: Callable[[], bool]) -> bool:
        with self._lock:
            if self._closed:
                return False
            self._invalidate_body()
            self._invocation_id, self._authority = invocation_id, authorized
            self._attempt = self._sequence = 0
            return True

    def receive(self, invocation_id: str, event: LLMEvent) -> None:
        with self._lock:
            if (self._closed or self._invocation_id != invocation_id or event.trace_id != self.run_id
                    or event.sequence <= self._sequence or event.attempt < self._attempt):
                return
            self._sequence = event.sequence
            if event.event_type == EventType.STREAM_STARTED and event.attempt > self._attempt:
                self._invalidate_body()
                self._attempt = event.attempt
                self._body = _PublicBody()
            elif event.event_type == EventType.STREAM_RESET:
                self._invalidate_body()
            elif event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}:
                if _is_clean_body_completion(event):
                    self._body = None
                    self._pending = ""
                else:
                    self._invalidate_body()
                self._invocation_id = None
            elif (event.event_type == EventType.STREAM_DELTA and event.attempt == self._attempt
                  and self._body is not None and isinstance(text := event.data.get("native_text"), str)):
                try:
                    visible = self._body.feed(text)
                    size = len(visible.encode("utf-8"))
                except UnicodeError:
                    self._invalidate_body()
                    return
                if self._emitted_bytes + size <= _PREVIEW_BYTES:
                    self._pending += visible
                    self._emitted_bytes += size
                else:
                    self._body = None  # Keep only the prefix already admitted.

    def abandon(self, invocation_id: str) -> None:
        with self._lock:
            if self._invocation_id == invocation_id:
                self._invalidate_body()
                self._invocation_id = None

    def drain(self, invocation_id: str | None) -> list[dict[str, str]]:
        # Route revocation may require a registry read. Never perform it on the
        # shared LLM event consumer or while holding the mailbox lock.
        with self._lock:
            if self._closed:
                return []
            authorization = (self._authority if (self._pending or self._displayed_attempt is not None)
                             and invocation_id is not None and self._invocation_id == invocation_id else None)
        try:
            allowed = authorization is not None and self._admitted() and authorization()
        except Exception:
            allowed = False
        with self._lock:
            if self._closed:
                return []
            if authorization is not None and authorization is self._authority and not allowed:
                self._invalidate_body()
            result: list[dict[str, str]] = []
            if self._reset and self._displayed_attempt is not None:
                result.append(self._frame("visible_text_reset", self._displayed_attempt))
                self._displayed_attempt = None
            self._reset = False
            if (allowed and authorization is self._authority and self._invocation_id == invocation_id
                    and self._pending):
                attempt_id = f"{self._invocation_id}:{self._attempt}"
                result.append({**self._frame("visible_text_delta", attempt_id), "text": self._pending})
                self._displayed_attempt = attempt_id
                self._pending = ""
            return result

    def invalidate(self) -> None:
        with self._lock:
            self._invalidate_body()

    def close(self) -> None:
        with self._lock:
            self._closed = True
            self._invalidate_body()
            self._authority = None
            self._displayed_attempt = None

    def _invalidate_body(self) -> None:
        self._body = None
        self._pending = ""
        self._emitted_bytes = 0
        self._reset = self._displayed_attempt is not None

    def _frame(self, kind: str, attempt_id: str) -> dict[str, str]:
        return {"kind": kind, "request_id": self.request_id, "run_id": self.run_id, "attempt_id": attempt_id}


class NativeTextStreams:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._streams: dict[tuple[str, str], NativeTextStream] = {}

    def open(self, request_id: str, run_id: str, admitted: Callable[[], bool]) -> NativeTextStream | None:
        key = run_id, request_id
        with self._lock:
            if key in self._streams:
                return None
            stream = self._streams[key] = NativeTextStream(request_id, run_id, admitted)
            return stream

    def find(self, run_id: str, request_id: str) -> NativeTextStream | None:
        with self._lock:
            return self._streams.get((run_id, request_id))

    def close(self, stream: NativeTextStream) -> None:
        key = stream.run_id, stream.request_id
        with self._lock:
            if self._streams.get(key) is stream:
                del self._streams[key]
        stream.close()
