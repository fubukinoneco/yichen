"""Task-neutral transport observations and pure chat item projection."""

from __future__ import annotations

import base64
import binascii
import hashlib
from asyncio import CancelledError
import re
from collections.abc import Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from threading import Lock
from time import monotonic_ns
from typing import Annotated, Any, Literal
from urllib.parse import urlsplit
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_validator


# Keep one collection within the existing durable resource-attempt grammar.
MAX_CAPTURED_MODEL_REQUESTS = 8
_Ref = Annotated[str, StringConstraints(pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:+-]{0,127}$")]
_Counter = Annotated[int, Field(ge=0, le=(1 << 63) - 1)]
_WireId = Annotated[str, StringConstraints(pattern=r"^model-wire:[a-f0-9]{32}$")]
_SAFE_REF = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:+-]{0,127}")
TOOL_IMAGE_MEDIA_TYPES = frozenset({"image/png", "image/jpeg", "image/webp", "image/gif"})
MAX_TOOL_IMAGE_BYTES = 1_310_720
MAX_TOOL_IMAGE_PROMPT_BYTES = 16_384


def _has_exact_wire_image(payload, expected, *, native_ollama):
    """Recognize actual protocol image blocks, never a caption or JSON text."""
    if type(payload) is not dict:
        return False
    sha256, mime, size = expected
    uri_prefix = f"data:{mime};base64,"
    encoded_size = 4 * ((size + 2) // 3)

    def matches(encoded):
        if type(encoded) is not str or len(encoded) != encoded_size:
            return False
        try:
            data = base64.b64decode(encoded, validate=True)
        except (binascii.Error, ValueError):
            return False
        return len(data) == size and hashlib.sha256(data).hexdigest() == sha256

    for field in ("messages", "input"):
        rows = payload.get(field)
        if type(rows) is not list:
            continue
        for row in rows:
            if type(row) is not dict or row.get("role") != "user":
                continue
            # Ollama's native image block has no separate MIME field; exact
            # bytes retain the MIME already validated at input admission.
            if native_ollama and field == "messages" and type(row.get("images")) is list:
                if any(matches(image) for image in row["images"]):
                    return True
            if type(parts := row.get("content")) is not list:
                continue
            for part in parts:
                if type(part) is not dict:
                    continue
                image = part.get("image_url")
                if field == "messages" and part.get("type") == "image_url" and type(image) is dict:
                    uri = image.get("url")
                elif field == "input" and part.get("type") == "input_image":
                    uri = image
                else:
                    continue
                if type(uri) is str and uri.startswith(uri_prefix) and matches(uri[len(uri_prefix):]):
                    return True
    return False


class ModelRequestFact(BaseModel):
    """Safe telemetry from an actual model exchange, not a model response."""

    model_config = ConfigDict(frozen=True, strict=True, extra="forbid")
    request_id: _WireId
    provider: _Ref
    channel_ref: _Ref
    model_ref: _Ref
    outcome: Literal["succeeded", "failed", "unknown"] = "unknown"
    http_status: Annotated[int, Field(ge=100, le=599)] | None = None
    input_tokens: _Counter | None = None
    output_tokens: _Counter | None = None
    total_tokens: _Counter | None = None


class ModelRequestCollection(BaseModel):
    model_config = ConfigDict(frozen=True, strict=True, extra="forbid", revalidate_instances="always")
    requests: tuple[ModelRequestFact, ...] = Field(max_length=MAX_CAPTURED_MODEL_REQUESTS)
    complete: bool

    @model_validator(mode="after")
    def unique_sends(self):
        if len({fact.request_id for fact in self.requests}) != len(self.requests):
            raise ValueError("Repeated physical model transport identity")
        return self


class ModelRequestCollector:
    """One admitted owner's bounded, non-authoritative live collection."""

    def __init__(self) -> None:
        self._lock = Lock()
        self._requests: dict[str, ModelRequestFact] = {}
        self._in_flight: set[str] = set()
        self._partial = False
        self._terminal: ModelRequestCollection | None = None
        self._first_wire_ns: int | None = None
        self._last_wire_ns: int | None = None
        self._expected_image: tuple[str, str, int] | None = None
        self._image_sends: set[str] = set()

    def expect_managed_image(self, *, sha256: str, media_type: str, size_bytes: int) -> None:
        """Arm coverage before this owner's invocation; never persist image bytes."""
        if (type(sha256) is not str or re.fullmatch(r"[a-f0-9]{64}", sha256) is None
                or type(media_type) is not str or media_type not in TOOL_IMAGE_MEDIA_TYPES
                or type(size_bytes) is not int or not 0 < size_bytes <= MAX_TOOL_IMAGE_BYTES):
            raise ValueError("Invalid managed image observation")
        with self._lock:
            if self._expected_image is not None or self._requests or self._terminal is not None:
                raise ValueError("Model image observation is immutable once armed")
            self._expected_image = sha256, media_type, size_bytes

    def confirmed_image_request_id(self) -> str | None:
        with self._lock:
            if self._partial or self._in_flight:
                return None
            matches = [request_id for request_id in self._image_sends if self._requests[request_id].outcome == "succeeded"]
            return matches[0] if len(matches) == 1 else None

    def physical_span_ns(self) -> tuple[int, int] | None:
        with self._lock:
            if self._partial or self._in_flight or self._first_wire_ns is None or self._last_wire_ns is None:
                return None
            return self._first_wire_ns, self._last_wire_ns

    def request_ids(self) -> tuple[str, ...]:
        """Read the bounded transport IDs seen so far without sealing collection."""
        with self._lock:
            return tuple(self._requests)

    def mark_partial(self) -> None:
        with self._lock:
            self._partial = True

    def accept_collection(self, collection: ModelRequestCollection) -> None:
        """Merge authenticated observations without minting a transport identity."""
        if type(collection) is not ModelRequestCollection:
            raise ValueError("Invalid observed model request collection")
        with self._lock:
            if self._terminal is not None:
                return
            for fact in collection.requests:
                existing = self._requests.get(fact.request_id)
                if existing is not None and existing != fact:
                    self._partial = True
                    raise ValueError("Conflicting model transport observation")
            self._partial |= not collection.complete
            for fact in collection.requests:
                if fact.request_id in self._requests:
                    continue
                if len(self._requests) >= MAX_CAPTURED_MODEL_REQUESTS:
                    self._partial = True
                    break
                self._requests[fact.request_id] = fact

    def seal(self) -> ModelRequestCollection:
        with self._lock:
            if self._terminal is None:
                self._terminal = ModelRequestCollection(requests=tuple(self._requests.values()),
                    complete=not (self._partial or self._in_flight))
            return self._terminal

    def _begin(self, provider: str, channel: str, model: str, *, exact_image: bool = False) -> str | None:
        with self._lock:
            if self._terminal is not None:
                return None
            if len(self._requests) >= MAX_CAPTURED_MODEL_REQUESTS:
                self._partial = True
                return None
            request_id = f"model-wire:{uuid4().hex}"
            self._requests[request_id] = ModelRequestFact(
                request_id=request_id, provider=provider, channel_ref=channel, model_ref=model)
            self._in_flight.add(request_id)
            if exact_image:
                self._image_sends.add(request_id)
            if self._first_wire_ns is None:
                self._first_wire_ns = monotonic_ns()
            return request_id

    def _finish(self, request_id: str, **fields) -> None:
        with self._lock:
            if self._terminal is not None or request_id not in self._in_flight:
                return
            self._requests[request_id] = self._requests[request_id].model_copy(update=fields)
            self._in_flight.remove(request_id)
            self._last_wire_ns = monotonic_ns()


_COLLECTOR: ContextVar[ModelRequestCollector | None] = ContextVar("model_request_collector", default=None)
_ROUTE: ContextVar[tuple[ModelRequestCollector, str, str, str] | None] = ContextVar(
    "model_request_transport_route", default=None)


@contextmanager
def capture_model_requests(collector: ModelRequestCollector | None) -> Iterator[None]:
    """Scope only the exact private synchronous submission; workers rebind it."""
    token = _COLLECTOR.set(collector if type(collector) is ModelRequestCollector else None)
    try:
        yield
    finally:
        _COLLECTOR.reset(token)


def current_model_request_collector() -> ModelRequestCollector | None:
    return _COLLECTOR.get()


@contextmanager
def observe_model_route(collector: ModelRequestCollector | None, provider: str,
                        channel: str, model: str, *, covered: bool = True) -> Iterator[None]:
    if collector is not None:
        covered = covered and all(type(value) is str and _SAFE_REF.fullmatch(value) is not None
                                  for value in (provider, channel, model))
    if collector is not None and not covered:
            collector.mark_partial()
    token = _ROUTE.set((collector, provider, channel, model) if collector is not None and covered else None)
    try:
        yield
    finally:
        _ROUTE.reset(token)


class ModelHttpExchange:
    """Observe the httpcore write, excluding connection setup and proxy CONNECT.

    A response from an injected/in-process transport also proves a dispatch.
    An attempted header write proves a transport attempt, not provider receipt.
    """

    def __init__(self, method: str, *, asynchronous: bool = False, json_payload=None, native_ollama: bool = False) -> None:
        self._route = _ROUTE.get()
        self._method = method.encode("ascii", errors="ignore") if self._route is not None else b""
        self._send_seen = False
        self._request_id = None
        self._status = None
        self._usage = {}
        expected = self._route[0]._expected_image if self._route is not None and method == "POST" else None
        self._exact_image = (expected is not None and _has_exact_wire_image(json_payload, expected,
                                                                           native_ollama=native_ollama))
        self.options = ({"extensions": {"trace": self._atrace if asynchronous else self._trace}}
                        if self._route is not None else {})

    def __enter__(self):
        return self

    def __exit__(self, _kind, error, _traceback) -> None:
        self.finish(error)

    def _begin(self) -> None:
        collector, provider, channel, model = self._route
        if self._send_seen:
            self.finish()
            collector.mark_partial()
        self._status = None
        self._usage = {}
        self._send_seen = True
        self._request_id = collector._begin(provider, channel, model, exact_image=self._exact_image)

    def _trace(self, event, info) -> None:
        try:
            if event.endswith(".send_request_headers.started") and getattr(info.get("request"), "method", None) == self._method:
                self._begin()
        except Exception:
            self._route[0].mark_partial()

    async def _atrace(self, event, info) -> None:
        self._trace(event, info)

    def received(self, status: int) -> None:
        if self._route is None:
            return
        try:
            if not self._send_seen:
                self._begin()
            self._status = status if type(status) is int and 100 <= status <= 599 else None
        except Exception:
            self._route[0].mark_partial()

    def report(self, usage, *, ollama: bool = False) -> None:
        if self._route is None or type(usage) is not dict:
            return
        def observed(*keys):
            values = [usage[key] for key in keys if key in usage]
            if values and all(type(value) is int and 0 <= value < (1 << 63) and value == values[0]
                              for value in values):
                return values[0]
            return None

        self._usage = {
            "input_tokens": observed("prompt_eval_count") if ollama else observed("input_tokens", "prompt_tokens"),
            "output_tokens": observed("eval_count") if ollama else observed("output_tokens", "completion_tokens"),
            "total_tokens": observed("total_tokens"),
        }

    def finish(self, error=None) -> None:
        request_id, self._request_id = self._request_id, None
        if request_id is not None:
            try:
                status = self._status
                outcome = ("failed" if (status is not None and status >= 400)
                           or (error is not None and not isinstance(error, (CancelledError, GeneratorExit))) else
                           "succeeded" if error is None and status is not None and 200 <= status < 300 else "unknown")
                self._route[0]._finish(request_id, outcome=outcome, http_status=status, **self._usage)
            except Exception:
                self._route[0].mark_partial()


class ProviderWireObservation:
    """One actual transport call, without URL authority, headers or credentials."""

    def __init__(self, observer, *, method: str, path: str, payload: dict[str, Any]):
        self.observer = observer
        self.call_id = uuid4().hex if observer is not None else ""
        self.status_code: int | None = None
        self.body: dict[str, Any] | None = None
        self.body_complete = False
        self.lines: list[str] | None = None
        self.timings: dict[str, int | None] | None = None
        self.measure = getattr(observer, "interactive_timing", False) is True
        self.started_ns: int | None = None
        self.ended_ns: int | None = None
        self.reported_usage: dict | None = None
        if observer is not None:
            observer("model_request", {
                "transport_call_id": self.call_id, "method": method,
                "path": urlsplit(path).path,
                **({"body": payload} if not self.measure and getattr(observer, "interactive", None) is None else {}),
            })

    def received(self, status_code: int, content: bytes, *, complete: bool = True) -> None:
        if self.observer is None:
            return
        self.status_code = status_code
        self.body_complete = complete
        if self.measure:
            return
        try:
            self.body = {"encoding": "utf-8", "text": content.decode("utf-8")}
        except UnicodeDecodeError:
            self.body = {"encoding": "base64", "data": base64.b64encode(content).decode("ascii")}

    def finish(self, error: BaseException | None = None) -> None:
        observer, self.observer = self.observer, None
        if observer is None:
            return
        payload: dict[str, Any] = {
            "transport_call_id": self.call_id, "status_code": self.status_code,
            "body": self.body,
            "body_complete": self.body_complete,
        }
        if self.lines is not None:
            payload["body"] = {"encoding": "ndjson-lines", "lines": self.lines}
            payload["body_complete"] = error is None
        if self.timings is not None:
            payload["timings"] = self.timings
        if self.measure:
            payload["physical_span_ns"] = (None if self.started_ns is None else (self.started_ns, self.ended_ns))
            payload["physical_outcome"] = (
                "not_executed" if self.started_ns is None else
                "succeeded" if error is None and self.status_code is not None and 200 <= self.status_code < 300 else
                "failed" if self.status_code is not None and self.status_code >= 400 else "unknown"
            )
            if self.reported_usage is not None:
                payload["reported_usage"] = self.reported_usage
        if error is not None:
            # Exception strings may embed signed URLs or credential-bearing data.
            payload["error"] = {"type": type(error).__name__}
            code = getattr(error, "code", None)
            if isinstance(code, str) and code.startswith("llm."):
                payload["error"]["code"] = code
        observer("model_response", payload)


def chat_items(text: str, reasoning: str) -> list[dict]:
    return ([{"index": 0, "item_type": "assistant_message", "text": text}] if text else []) + (
        [{"index": 1, "item_type": "reasoning"}] if reasoning else [])
