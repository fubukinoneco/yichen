from __future__ import annotations

import hmac
import json
import re
import secrets
import threading
from dataclasses import dataclass
from typing import BinaryIO, Callable, Mapping


SIDECAR_PROTOCOL_VERSION = 3
SIDECAR_SESSION_TOKEN_ENV = "YICHEN_SIDECAR_SESSION_TOKEN"
SIDECAR_SESSION_TOKEN_HEX_LENGTH = 64
SIDECAR_MAX_FRAME_BYTES = 4_194_304
SIDECAR_MAX_REQUEST_BYTES = 2_097_152
SIDECAR_MAX_RESULT_BYTES = 4_194_304
SIDECAR_MAX_HOST_PAYLOAD_BYTES = 2_097_152
SIDECAR_MAX_IN_FLIGHT = 4
SIDECAR_MAX_RESERVED_IN_FLIGHT = 1
FURNACE_CHECK_ROUTE = "beichen-native-furnace-authority"
FURNACE_CHECK_OPERATION = "host.furnace.check"
_FURNACE_DATA_LIMIT = 8
_FURNACE_CONTROL_LIMIT = 4
_HOST_CORRELATION_LIMIT = 64

_IDENTIFIER = re.compile(r"^[!-~]{1,128}$")
_NAMESPACE = re.compile(r"^[a-z0-9_]+(?:\.[a-z0-9_]+)+$")
_LOWER_HEX = re.compile(r"^[0-9a-f]+$")


class SidecarProtocolViolation(RuntimeError):
    def __init__(self, code: str, request_id: str | None = None) -> None:
        super().__init__(code)
        self.code = code
        self.request_id = request_id


class SidecarHostGatewayError(RuntimeError):
    def __init__(self, code: str, *, diagnostic: Mapping[str, object] | None = None) -> None:
        super().__init__(code)
        self.code = code
        self.diagnostic = dict(diagnostic or {})


@dataclass(frozen=True, slots=True)
class SidecarRequest:
    request_id: str
    operation: str
    trace: dict[str, object]
    payload: dict[str, object]
    max_output_bytes: int


class _FrameWriter:
    def __init__(self, output: BinaryIO) -> None:
        self._output = output
        self._lock = threading.Lock()

    def write(self, frame: dict[str, object]) -> None:
        encoded = _encode_frame(frame)
        with self._lock:
            self._output.write(encoded)
            self._output.flush()


@dataclass(slots=True)
class _PendingHostRequest:
    event: threading.Event
    result: dict[str, object] | None = None
    error_code: str | None = None


class SidecarHostGateway:
    def __init__(self) -> None:
        self._writer: _FrameWriter | None = None
        # None reserves the identity of a sent request whose caller timed out.
        self._pending: dict[str, _PendingHostRequest | None] = {}
        self._lock = threading.Lock()
        self._failure_observer: Callable[[dict[str, object]], None] | None = None

    def set_failure_observer(self, observer: Callable[[dict[str, object]], None] | None) -> None:
        with self._lock:
            self._failure_observer = observer

    def _failure(self, code: str, *, parent_request_id: str, gateway_request_id: str,
                 operation: str, stage: str) -> SidecarHostGatewayError:
        diagnostic = {"parent_request_id": parent_request_id, "gateway_request_id": gateway_request_id,
                      "operation": operation, "stage": stage, "error_code": code,
                      "exception_type": "SidecarHostGatewayError"}
        with self._lock:
            observer = self._failure_observer
        if observer is not None:
            try:
                observer(dict(diagnostic))
            except Exception:
                # Diagnostics cannot change the original transport outcome.
                pass
        return SidecarHostGatewayError(code, diagnostic=diagnostic)

    def bind(self, writer: _FrameWriter) -> None:
        with self._lock:
            if self._writer is not None:
                raise SidecarHostGatewayError("sidecar.host_gateway_already_bound")
            self._writer = writer

    def request(
        self,
        *,
        parent_request_id: str,
        operation: str,
        payload: dict[str, object],
        timeout_seconds: float = 30.0,
    ) -> dict[str, object]:
        if (
            _IDENTIFIER.fullmatch(parent_request_id) is None
            or not _valid_namespace(operation)
            or not isinstance(payload, dict)
            or len(_encode_json(payload)) > SIDECAR_MAX_HOST_PAYLOAD_BYTES
            or not 0.0 < timeout_seconds <= 180.0
        ):
            raise SidecarHostGatewayError("sidecar.host_request_invalid")
        gateway_request_id = f"gateway-{secrets.token_hex(16)}"
        pending = _PendingHostRequest(event=threading.Event())
        with self._lock:
            writer = self._writer
            busy = len(self._pending) >= _HOST_CORRELATION_LIMIT or gateway_request_id in self._pending
            if writer is not None and not busy:
                self._pending[gateway_request_id] = pending
        if writer is None:
            raise self._failure("sidecar.host_gateway_unavailable", parent_request_id=parent_request_id,
                                gateway_request_id=gateway_request_id, operation=operation, stage="host.request_unbound")
        if busy:
            raise self._failure("sidecar.host_gateway_busy", parent_request_id=parent_request_id,
                                gateway_request_id=gateway_request_id, operation=operation, stage="host.request_admission")
        try:
            writer.write(
                {
                    "type": "host_request",
                    "protocol_version": SIDECAR_PROTOCOL_VERSION,
                    "parent_request_id": parent_request_id,
                    "gateway_request_id": gateway_request_id,
                    "operation": operation,
                    "payload": payload,
                }
            )
            if not pending.event.wait(timeout_seconds):
                with self._lock:
                    if self._pending.get(gateway_request_id) is pending:
                        self._pending[gateway_request_id] = None
                raise self._failure("sidecar.host_request_timed_out", parent_request_id=parent_request_id,
                                    gateway_request_id=gateway_request_id, operation=operation, stage="host.response_timeout")
            if pending.error_code is not None:
                raise self._failure(pending.error_code, parent_request_id=parent_request_id,
                                    gateway_request_id=gateway_request_id, operation=operation, stage="host.response_error")
            if pending.result is None:
                raise self._failure("sidecar.host_response_invalid", parent_request_id=parent_request_id,
                                    gateway_request_id=gateway_request_id, operation=operation, stage="host.response_invalid")
            return pending.result
        finally:
            with self._lock:
                if self._pending.get(gateway_request_id) is pending:
                    del self._pending[gateway_request_id]

    def resolve(self, frame: dict[str, object]) -> None:
        frame_type = frame.get("type")
        expected = (
            {"type", "protocol_version", "gateway_request_id", "payload"}
            if frame_type == "host_result"
            else {"type", "protocol_version", "gateway_request_id", "code"}
        )
        _require_keys(frame, expected)
        _require_version(frame)
        gateway_request_id = _require_identifier(
            frame.get("gateway_request_id"), "gateway_request_id"
        )
        payload, code = None, None
        if frame_type == "host_result":
            payload = frame.get("payload")
            if not isinstance(payload, dict):
                raise SidecarProtocolViolation("sidecar.host_response_invalid")
            if len(_encode_json(payload)) > SIDECAR_MAX_HOST_PAYLOAD_BYTES:
                raise SidecarProtocolViolation("sidecar.host_response_too_large")
        else:
            code = frame.get("code")
            if not isinstance(code, str) or not _valid_namespace(code):
                raise SidecarProtocolViolation("sidecar.host_response_invalid")
        with self._lock:
            if gateway_request_id not in self._pending:
                raise SidecarProtocolViolation("sidecar.host_response_unknown")
            pending = self._pending.pop(gateway_request_id)
            if pending is None:
                return
            pending.result = payload
            pending.error_code = code
            pending.event.set()

    def close(self) -> None:
        with self._lock:
            self._writer = None
            pending = [item for item in self._pending.values() if item is not None]
            self._pending.clear()
        for item in pending:
            if item.result is None and item.error_code is None:
                item.error_code = "sidecar.host_gateway_closed"
            item.event.set()


class SidecarResponder:
    def __init__(
        self,
        request: SidecarRequest,
        writer: _FrameWriter,
    ) -> None:
        self._request = request
        self._writer = writer
        self._sequence = 0
        self._output_bytes = 0
        self._terminal = False
        self._lock = threading.Lock()

    @property
    def terminal(self) -> bool:
        with self._lock:
            return self._terminal

    def event(self, event: str, payload: dict[str, object]) -> bool:
        if event not in {"status", "delta"}:
            raise ValueError("event must be status or delta")
        with self._lock:
            if self._terminal:
                return False
            if not self._reserve(payload):
                self._write_limit_failure()
                return False
            self._writer.write(
                {
                    "type": "event",
                    "protocol_version": SIDECAR_PROTOCOL_VERSION,
                    "request_id": self._request.request_id,
                    "sequence": self._sequence,
                    "event": event,
                    "payload": payload,
                }
            )
            self._sequence += 1
            return True

    def complete(self, payload: dict[str, object]) -> bool:
        with self._lock:
            if self._terminal:
                return False
            if not self._reserve(payload):
                self._write_limit_failure()
                return False
            self._writer.write(
                {
                    "type": "result",
                    "protocol_version": SIDECAR_PROTOCOL_VERSION,
                    "request_id": self._request.request_id,
                    "sequence": self._sequence,
                    "payload": payload,
                }
            )
            self._terminal = True
            return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        if not _valid_namespace(code):
            raise ValueError("failure code must be a stable namespace")
        with self._lock:
            if self._terminal:
                return False
            self._writer.write(
                _failure_frame(
                    code,
                    request_id=self._request.request_id,
                    sequence=self._sequence,
                    retryable=retryable,
                )
            )
            self._terminal = True
            return True

    def _reserve(self, payload: dict[str, object]) -> bool:
        if not isinstance(payload, dict):
            raise ValueError("payload must be a JSON object")
        size = len(_encode_json(payload))
        budget = min(self._request.max_output_bytes, SIDECAR_MAX_RESULT_BYTES)
        if self._output_bytes + size > budget:
            return False
        self._output_bytes += size
        return True

    def _write_limit_failure(self) -> None:
        self._writer.write(
            _failure_frame(
                "sidecar.result_limit_exceeded",
                request_id=self._request.request_id,
                sequence=self._sequence,
            )
        )
        self._terminal = True


SidecarRequestHandler = Callable[
    [SidecarRequest, SidecarResponder, threading.Event],
    None,
]


class SidecarProtocolServer:
    def __init__(
        self,
        handler: SidecarRequestHandler,
        *,
        reserved_operations: Mapping[str, SidecarRequestHandler] | None = None,
        background_reserved_operations: set[str] | None = None,
        sequence_reserved_operations: frozenset[str] = frozenset(),
        furnace_data_operations: frozenset[str] = frozenset(),
        furnace_control_operations: frozenset[str] = frozenset(),
        on_authenticated: Callable[[], None] | None = None,
    ) -> None:
        self._handler = handler
        self._reserved_operations = dict(reserved_operations or {})
        for operation, reserved_handler in self._reserved_operations.items():
            if not _valid_namespace(operation) or not callable(reserved_handler):
                raise ValueError("invalid reserved sidecar operation")
        self._background_reserved_operations = frozenset(
            background_reserved_operations or set()
        )
        if not self._background_reserved_operations <= self._reserved_operations.keys():
            raise ValueError("background operation is not reserved")
        self._sequence_reserved_operations = sequence_reserved_operations
        if not sequence_reserved_operations <= self._background_reserved_operations:
            raise ValueError("external Sequence is not an independent background operation")
        self._furnace_data_operations = furnace_data_operations
        self._furnace_control_operations = furnace_control_operations
        if (not (furnace_data_operations | furnace_control_operations) <= self._background_reserved_operations
                or furnace_data_operations & furnace_control_operations):
            raise ValueError("Furnace operations must be reserved on an exact lane")
        self._on_authenticated = on_authenticated
        self._active: dict[str, tuple[threading.Event, threading.Thread]] = {}
        self._reserved_active: dict[
            str,
            tuple[threading.Event, threading.Thread],
        ] = {}
        self._sequence_active: dict[str, tuple[threading.Event, threading.Thread]] = {}
        self._furnace_data_active: dict[str, tuple[threading.Event, threading.Thread]] = {}
        self._furnace_control_active: dict[str, tuple[threading.Event, threading.Thread]] = {}
        self._lanes = (self._active, self._reserved_active, self._sequence_active,
                       self._furnace_data_active, self._furnace_control_active)
        self._active_lock = threading.Lock()
        self.host_gateway = SidecarHostGateway()

    def serve(
        self,
        input_stream: BinaryIO,
        output_stream: BinaryIO,
        expected_token: str,
    ) -> None:
        writer = _FrameWriter(output_stream)
        if not _valid_session_token(expected_token):
            writer.write(_failure_frame("sidecar.authentication_unavailable"))
            return
        try:
            first = _read_frame(input_stream)
            if first is None:
                return
            self._authenticate(first, expected_token)
            self.host_gateway.bind(writer)
            writer.write(
                {
                    "type": "hello_accepted",
                    "protocol_version": SIDECAR_PROTOCOL_VERSION,
                    "max_frame_bytes": SIDECAR_MAX_FRAME_BYTES,
                    "max_request_bytes": SIDECAR_MAX_REQUEST_BYTES,
                    "max_result_bytes": SIDECAR_MAX_RESULT_BYTES,
                    "max_in_flight": SIDECAR_MAX_IN_FLIGHT,
                }
            )
            if self._on_authenticated is not None:
                try:
                    self._on_authenticated()
                except SidecarProtocolViolation:
                    raise
                except Exception as exc:
                    raise SidecarProtocolViolation(
                        "sidecar.bootstrap_hook_failed"
                    ) from exc
            while True:
                frame = _read_frame(input_stream)
                if frame is None:
                    break
                frame_type = frame.get("type")
                if frame_type == "request":
                    request = _parse_request(frame)
                    reserved_handler = self._reserved_operations.get(request.operation)
                    if reserved_handler is None:
                        self._start_request(request, writer)
                    elif request.operation in self._background_reserved_operations:
                        self._start_background_reserved_request(
                            request,
                            reserved_handler,
                            writer,
                        )
                    else:
                        self._run_reserved_request(request, reserved_handler, writer)
                elif frame_type == "cancel":
                    self._cancel_request(frame, writer)
                elif frame_type in {"host_result", "host_failure"}:
                    self.host_gateway.resolve(frame)
                elif frame_type == "shutdown":
                    _parse_shutdown(frame)
                    break
                else:
                    raise SidecarProtocolViolation("sidecar.frame_type_invalid")
        except SidecarProtocolViolation as error:
            writer.write(_failure_frame(error.code, request_id=error.request_id))
        finally:
            self.host_gateway.close()
            self._cancel_and_join_active()

    def _authenticate(self, frame: dict[str, object], expected_token: str) -> None:
        _require_keys(frame, {"type", "protocol_version", "session_token"})
        if frame.get("type") != "hello":
            raise SidecarProtocolViolation("sidecar.authentication_required")
        _require_version(frame)
        token = frame.get("session_token")
        if not isinstance(token, str) or not _valid_session_token(token):
            raise SidecarProtocolViolation("sidecar.authentication_failed")
        if not hmac.compare_digest(token, expected_token):
            raise SidecarProtocolViolation("sidecar.authentication_failed")

    def _start_request(self, request: SidecarRequest, writer: _FrameWriter) -> None:
        with self._active_lock:
            if any(request.request_id in lane for lane in self._lanes):
                writer.write(
                    _failure_frame(
                        "sidecar.request_duplicate",
                        request_id=request.request_id,
                    )
                )
                return
            if len(self._active) >= SIDECAR_MAX_IN_FLIGHT:
                writer.write(
                    _failure_frame(
                        "sidecar.concurrency_limit_reached",
                        request_id=request.request_id,
                        retryable=True,
                    )
                )
                return
            cancelled = threading.Event()
            responder = SidecarResponder(request, writer)
            worker = threading.Thread(
                target=self._run_request,
                args=(request, responder, cancelled),
                name=f"beichen-sidecar-{request.request_id}",
                daemon=True,
            )
            self._active[request.request_id] = (cancelled, worker)
            try:
                worker.start()
            except RuntimeError:
                self._active.pop(request.request_id, None)
                writer.write(
                    _failure_frame(
                        "sidecar.worker_unavailable",
                        request_id=request.request_id,
                        retryable=True,
                    )
                )

    def _start_background_reserved_request(
        self,
        request: SidecarRequest,
        handler: SidecarRequestHandler,
        writer: _FrameWriter,
    ) -> None:
        if request.operation in self._furnace_data_operations:
            lane, limit = self._furnace_data_active, _FURNACE_DATA_LIMIT
        elif request.operation in self._furnace_control_operations:
            lane, limit = self._furnace_control_active, _FURNACE_CONTROL_LIMIT
        else:
            lane = (self._sequence_active if request.operation in self._sequence_reserved_operations
                    else self._reserved_active)
            limit = SIDECAR_MAX_RESERVED_IN_FLIGHT
        with self._active_lock:
            if any(request.request_id in active for active in self._lanes):
                writer.write(
                    _failure_frame(
                        "sidecar.request_duplicate",
                        request_id=request.request_id,
                    )
                )
                return
            if len(lane) >= limit:
                writer.write(
                    _failure_frame(
                        ("sidecar.furnace_concurrency_limit_reached" if request.operation in self._furnace_data_operations
                         or request.operation in self._furnace_control_operations
                         else "sidecar.reserved_concurrency_limit_reached"),
                        request_id=request.request_id,
                        retryable=True,
                    )
                )
                return
            cancelled = threading.Event()
            responder = SidecarResponder(request, writer)
            worker = threading.Thread(
                target=self._run_background_reserved_request,
                args=(request, handler, responder, cancelled, lane),
                name=f"beichen-sidecar-control-{request.request_id}",
                daemon=True,
            )
            lane[request.request_id] = (cancelled, worker)
            try:
                worker.start()
            except RuntimeError:
                lane.pop(request.request_id, None)
                writer.write(
                    _failure_frame(
                        "sidecar.worker_unavailable",
                        request_id=request.request_id,
                        retryable=True,
                    )
                )

    def _run_background_reserved_request(
        self,
        request: SidecarRequest,
        handler: SidecarRequestHandler,
        responder: SidecarResponder,
        cancelled: threading.Event,
        lane: dict[str, tuple[threading.Event, threading.Thread]],
    ) -> None:
        try:
            handler(request, responder, cancelled)
            if not responder.terminal:
                responder.fail("sidecar.handler_incomplete")
        except Exception:
            responder.fail("sidecar.handler_failed")
        finally:
            with self._active_lock:
                lane.pop(request.request_id, None)

    def _run_reserved_request(
        self,
        request: SidecarRequest,
        handler: SidecarRequestHandler,
        writer: _FrameWriter,
    ) -> None:
        with self._active_lock:
            if any(request.request_id in lane for lane in self._lanes):
                writer.write(
                    _failure_frame(
                        "sidecar.request_duplicate",
                        request_id=request.request_id,
                    )
                )
                return
        responder = SidecarResponder(request, writer)
        try:
            handler(request, responder, threading.Event())
            if not responder.terminal:
                responder.fail("sidecar.handler_incomplete")
        except Exception:
            responder.fail("sidecar.handler_failed")

    def _run_request(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        try:
            self._handler(request, responder, cancelled)
            if not responder.terminal:
                responder.fail("sidecar.handler_incomplete")
        except Exception:
            responder.fail("sidecar.handler_failed")
        finally:
            with self._active_lock:
                self._active.pop(request.request_id, None)

    def _cancel_request(
        self,
        frame: dict[str, object],
        writer: _FrameWriter,
    ) -> None:
        _require_keys(frame, {"type", "protocol_version", "request_id"})
        _require_version(frame)
        request_id = _require_identifier(frame.get("request_id"), "request_id")
        with self._active_lock:
            active = next((lane[request_id] for lane in self._lanes if request_id in lane), None)
            if active is not None:
                active[0].set()
        writer.write(
            {
                "type": "cancel_accepted",
                "protocol_version": SIDECAR_PROTOCOL_VERSION,
                "request_id": request_id,
                "accepted": active is not None,
            }
        )

    def _cancel_and_join_active(self) -> None:
        with self._active_lock:
            active = [record for lane in self._lanes for record in lane.values()]
        for cancelled, _ in active:
            cancelled.set()
        for _, worker in active:
            worker.join(timeout=2.0)


def _parse_request(frame: dict[str, object]) -> SidecarRequest:
    _require_keys(
        frame,
        {
            "type",
            "protocol_version",
            "request_id",
            "operation",
            "trace",
            "payload",
            "max_output_bytes",
        },
    )
    _require_version(frame)
    request_id = _require_identifier(frame.get("request_id"), "request_id")
    operation = frame.get("operation")
    if not isinstance(operation, str) or not _valid_namespace(operation):
        raise SidecarProtocolViolation("sidecar.operation_invalid", request_id)
    trace = frame.get("trace")
    if not isinstance(trace, dict) or not _valid_trace(trace):
        raise SidecarProtocolViolation("sidecar.trace_invalid", request_id)
    payload = frame.get("payload")
    if not isinstance(payload, dict):
        raise SidecarProtocolViolation("sidecar.payload_invalid", request_id)
    output_budget = frame.get("max_output_bytes")
    if (
        not isinstance(output_budget, int)
        or isinstance(output_budget, bool)
        or output_budget < 1
        or output_budget > SIDECAR_MAX_RESULT_BYTES
    ):
        raise SidecarProtocolViolation("sidecar.output_budget_invalid", request_id)
    if len(_encode_json(frame)) > SIDECAR_MAX_REQUEST_BYTES:
        raise SidecarProtocolViolation("sidecar.request_too_large", request_id)
    return SidecarRequest(
        request_id=request_id,
        operation=operation,
        trace=trace,
        payload=payload,
        max_output_bytes=output_budget,
    )


def _parse_shutdown(frame: dict[str, object]) -> None:
    _require_keys(frame, {"type", "protocol_version"})
    _require_version(frame)


def _read_frame(input_stream: BinaryIO) -> dict[str, object] | None:
    line = input_stream.readline(SIDECAR_MAX_FRAME_BYTES + 1)
    if line == b"":
        return None
    if len(line) > SIDECAR_MAX_FRAME_BYTES or not line.endswith(b"\n"):
        raise SidecarProtocolViolation("sidecar.frame_too_large")
    try:
        decoded = json.loads(
            line,
            object_pairs_hook=_strict_json_object,
            parse_constant=_reject_json_constant,
        )
    except (UnicodeDecodeError, ValueError) as error:
        raise SidecarProtocolViolation("sidecar.frame_invalid") from error
    if not isinstance(decoded, dict):
        raise SidecarProtocolViolation("sidecar.frame_invalid")
    return decoded


def _strict_json_object(pairs: list[tuple[str, object]]) -> dict[str, object]:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def _reject_json_constant(_value: str) -> object:
    raise ValueError("non-finite JSON number")


def _encode_frame(frame: dict[str, object]) -> bytes:
    encoded = _encode_json(frame) + b"\n"
    if len(encoded) > SIDECAR_MAX_FRAME_BYTES:
        raise SidecarProtocolViolation("sidecar.frame_too_large")
    return encoded


def _encode_json(value: object) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")


def _failure_frame(
    code: str,
    *,
    request_id: str | None = None,
    sequence: int | None = None,
    retryable: bool = False,
) -> dict[str, object]:
    return {
        "type": "failure",
        "protocol_version": SIDECAR_PROTOCOL_VERSION,
        "request_id": request_id,
        "sequence": sequence,
        "code": code,
        "retryable": retryable,
    }


def _require_keys(frame: dict[str, object], expected: set[str]) -> None:
    if set(frame) != expected:
        raise SidecarProtocolViolation("sidecar.frame_shape_invalid")


def _require_version(frame: dict[str, object]) -> None:
    if frame.get("protocol_version") != SIDECAR_PROTOCOL_VERSION:
        raise SidecarProtocolViolation("sidecar.protocol_unsupported")


def _require_identifier(value: object, field: str) -> str:
    if not isinstance(value, str) or _IDENTIFIER.fullmatch(value) is None:
        raise SidecarProtocolViolation(f"sidecar.{field}_invalid")
    return value


def _valid_namespace(value: str) -> bool:
    return len(value) <= 128 and _NAMESPACE.fullmatch(value) is not None


def _valid_session_token(value: str) -> bool:
    return (
        len(value) == SIDECAR_SESSION_TOKEN_HEX_LENGTH
        and _LOWER_HEX.fullmatch(value) is not None
        and set(value) != {"0"}
    )


def _valid_trace(value: dict[str, object]) -> bool:
    if set(value) - {"trace_id", "span_id", "parent_span_id"}:
        return False
    trace_id = value.get("trace_id")
    span_id = value.get("span_id")
    parent = value.get("parent_span_id")
    return (
        _valid_lower_hex_id(trace_id, 32)
        and _valid_lower_hex_id(span_id, 16)
        and (parent is None or _valid_lower_hex_id(parent, 16))
    )


def _valid_lower_hex_id(value: object, length: int) -> bool:
    return (
        isinstance(value, str)
        and len(value) == length
        and _LOWER_HEX.fullmatch(value) is not None
        and set(value) != {"0"}
    )
