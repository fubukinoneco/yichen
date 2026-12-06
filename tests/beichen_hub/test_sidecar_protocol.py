from __future__ import annotations

import io
import json
import threading
from unittest.mock import patch

import pytest

from core.beichen_hub.sidecar_protocol import (
    FURNACE_CHECK_OPERATION,
    FURNACE_CHECK_ROUTE,
    SIDECAR_MAX_FRAME_BYTES,
    SIDECAR_MAX_IN_FLIGHT,
    SIDECAR_MAX_REQUEST_BYTES,
    SIDECAR_MAX_RESULT_BYTES,
    SIDECAR_PROTOCOL_VERSION,
    SidecarHostGateway,
    SidecarHostGatewayError,
    SidecarProtocolServer,
    SidecarProtocolViolation,
    SidecarRequest,
    SidecarResponder,
)


TOKEN = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
TRACE = {
    "trace_id": "0123456789abcdef0123456789abcdef",
    "span_id": "0123456789abcdef",
}


def encode(*frames: dict[str, object]) -> io.BytesIO:
    return io.BytesIO(
        b"".join(
            json.dumps(frame, separators=(",", ":")).encode("utf-8") + b"\n"
            for frame in frames
        )
    )


def decode(output: io.BytesIO) -> list[dict[str, object]]:
    return [json.loads(line) for line in output.getvalue().splitlines()]


def hello(token: str = TOKEN) -> dict[str, object]:
    return {
        "type": "hello",
        "protocol_version": SIDECAR_PROTOCOL_VERSION,
        "session_token": token,
    }


def request(
    request_id: str = "request-01",
    *,
    operation: str = "test.stream",
    max_output_bytes: int = 4096,
) -> dict[str, object]:
    return {
        "type": "request",
        "protocol_version": SIDECAR_PROTOCOL_VERSION,
        "request_id": request_id,
        "operation": operation,
        "trace": TRACE,
        "payload": {},
        "max_output_bytes": max_output_bytes,
    }


def shutdown() -> dict[str, object]:
    return {"type": "shutdown", "protocol_version": SIDECAR_PROTOCOL_VERSION}


def test_authenticated_request_streams_ordered_events_and_result() -> None:
    def handler(
        incoming: SidecarRequest,
        responder: SidecarResponder,
        _cancelled: threading.Event,
    ) -> None:
        assert incoming.operation == "test.stream"
        responder.event("status", {"state": "running"})
        responder.event("delta", {"text": "part"})
        responder.complete({"status": "completed"})

    output = io.BytesIO()
    SidecarProtocolServer(handler).serve(
        encode(hello(), request(), shutdown()),
        output,
        TOKEN,
    )

    frames = decode(output)
    assert frames[0] == {
        "type": "hello_accepted",
        "protocol_version": 3,
        "max_frame_bytes": SIDECAR_MAX_FRAME_BYTES,
        "max_request_bytes": SIDECAR_MAX_REQUEST_BYTES,
        "max_result_bytes": SIDECAR_MAX_RESULT_BYTES,
        "max_in_flight": SIDECAR_MAX_IN_FLIGHT,
    }
    request_frames = [frame for frame in frames if frame.get("request_id") == "request-01"]
    terminal = [frame for frame in request_frames if frame["type"] == "result"]
    assert len(terminal) == 1
    assert [frame["sequence"] for frame in request_frames] == [0, 1, 2]


def test_wrong_authentication_token_is_rejected_without_echoing_secret() -> None:
    output = io.BytesIO()
    SidecarProtocolServer(lambda *_: None).serve(
        encode(hello("f" * 64)),
        output,
        TOKEN,
    )

    frames = decode(output)
    assert frames[0]["code"] == "sidecar.authentication_failed"
    assert TOKEN.encode() not in output.getvalue()
    assert ("f" * 64).encode() not in output.getvalue()


def test_cancel_frame_signals_the_active_request_and_yields_one_terminal() -> None:
    started = threading.Event()

    def handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        started.set()
        cancelled.wait(timeout=1)
        responder.fail("sidecar.request_cancelled")

    output = io.BytesIO()
    SidecarProtocolServer(handler).serve(
        encode(
            hello(),
            request(),
            {
                "type": "cancel",
                "protocol_version": SIDECAR_PROTOCOL_VERSION,
                "request_id": "request-01",
            },
            shutdown(),
        ),
        output,
        TOKEN,
    )

    assert started.is_set()
    frames = decode(output)
    assert any(
        frame["type"] == "cancel_accepted" and frame["accepted"] is True
        for frame in frames
    )
    terminal = [
        frame
        for frame in frames
        if frame.get("request_id") == "request-01" and frame["type"] in {"result", "failure"}
    ]
    assert len(terminal) == 1
    assert terminal[0]["code"] == "sidecar.request_cancelled"


def test_result_budget_terminates_oversized_handler_output() -> None:
    def handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        _cancelled: threading.Event,
    ) -> None:
        responder.complete({"text": "x" * 200})

    output = io.BytesIO()
    SidecarProtocolServer(handler).serve(
        encode(hello(), request(max_output_bytes=32), shutdown()),
        output,
        TOKEN,
    )

    terminal = [frame for frame in decode(output) if frame["type"] == "failure"]
    assert terminal[-1]["code"] == "sidecar.result_limit_exceeded"


def test_poison_handler_failure_does_not_block_next_request() -> None:
    def handler(
        incoming: SidecarRequest,
        responder: SidecarResponder,
        _cancelled: threading.Event,
    ) -> None:
        if incoming.request_id == "poison-01":
            raise RuntimeError("malformed processor result")
        responder.complete({"status": "healthy"})

    output = io.BytesIO()
    SidecarProtocolServer(handler).serve(
        encode(
            hello(),
            request("poison-01"),
            request("healthy-01"),
            shutdown(),
        ),
        output,
        TOKEN,
    )

    by_request = {
        request_id: [
            frame
            for frame in decode(output)
            if frame.get("request_id") == request_id
        ]
        for request_id in ("poison-01", "healthy-01")
    }
    assert by_request["poison-01"][-1]["code"] == "sidecar.handler_failed"
    assert by_request["healthy-01"][-1]["payload"] == {"status": "healthy"}


def test_invalid_or_oversized_frames_end_transport_with_safe_failure() -> None:
    invalid_output = io.BytesIO()
    SidecarProtocolServer(lambda *_: None).serve(
        io.BytesIO(b"not-json\n"),
        invalid_output,
        TOKEN,
    )
    assert decode(invalid_output)[0]["code"] == "sidecar.frame_invalid"

    oversized_output = io.BytesIO()
    SidecarProtocolServer(lambda *_: None).serve(
        io.BytesIO(b"x" * (SIDECAR_MAX_FRAME_BYTES + 1)),
        oversized_output,
        TOKEN,
    )
    assert decode(oversized_output)[0]["code"] == "sidecar.frame_too_large"

    duplicate_output = io.BytesIO()
    duplicate_hello = (
        b'{"type":"hello","protocol_version":3,'
        b'"session_token":"' + TOKEN.encode("ascii") + b'",'
        b'"session_token":"' + TOKEN.encode("ascii") + b'"}\n'
    )
    SidecarProtocolServer(lambda *_: None).serve(
        io.BytesIO(duplicate_hello),
        duplicate_output,
        TOKEN,
    )
    assert decode(duplicate_output)[0]["code"] == "sidecar.frame_invalid"


def test_unknown_fields_and_unsupported_versions_are_rejected() -> None:
    invalid_hello = hello()
    invalid_hello["unexpected"] = True
    output = io.BytesIO()
    SidecarProtocolServer(lambda *_: None).serve(
        encode(invalid_hello),
        output,
        TOKEN,
    )
    assert decode(output)[0]["code"] == "sidecar.frame_shape_invalid"

    output = io.BytesIO()
    SidecarProtocolServer(lambda *_: None).serve(
        encode({**hello(), "protocol_version": 4}),
        output,
        TOKEN,
    )
    assert decode(output)[0]["code"] == "sidecar.protocol_unsupported"


def test_worker_can_call_one_correlated_host_gateway_request() -> None:
    server: SidecarProtocolServer

    def handler(
        incoming: SidecarRequest,
        responder: SidecarResponder,
        _cancelled: threading.Event,
    ) -> None:
        result = server.host_gateway.request(
            parent_request_id=incoming.request_id,
            operation="yichen.tools.search",
            payload={"query": "resource"},
        )
        responder.complete({"catalog": result["catalog"]})

    server = SidecarProtocolServer(handler)
    gateway_request_id = "gateway-" + "1" * 32
    with patch(
        "core.beichen_hub.sidecar_protocol.secrets.token_hex",
        return_value="1" * 32,
    ):
        output = io.BytesIO()
        server.serve(
            encode(
                hello(),
                request(),
                {
                    "type": "host_result",
                    "protocol_version": SIDECAR_PROTOCOL_VERSION,
                    "gateway_request_id": gateway_request_id,
                    "payload": {"catalog": "current"},
                },
                shutdown(),
            ),
            output,
            TOKEN,
        )

    frames = decode(output)
    host_request = next(frame for frame in frames if frame["type"] == "host_request")
    assert host_request["gateway_request_id"] == gateway_request_id
    assert host_request["parent_request_id"] == "request-01"
    assert any(
        frame.get("type") == "result"
        and frame.get("payload") == {"catalog": "current"}
        for frame in frames
    )


def test_late_furnace_check_reply_does_not_break_another_callback() -> None:
    gateway = SidecarHostGateway()
    writes = []

    def reply(request_id):
        return {"type": "host_result", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                "gateway_request_id": request_id, "payload": {"allowed": True}}

    class Writer:
        def write(self, frame):
            writes.append(frame)
            if len(writes) == 2:
                gateway.resolve(reply(writes[0]["gateway_request_id"]))
                gateway.resolve(reply(frame["gateway_request_id"]))

    gateway.bind(Writer())
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_request_timed_out"):
        gateway.request(parent_request_id=FURNACE_CHECK_ROUTE, operation=FURNACE_CHECK_OPERATION,
                        payload={}, timeout_seconds=0.001)
    first = reply(writes[0]["gateway_request_id"])
    with pytest.raises(SidecarProtocolViolation, match="sidecar.host_response_invalid"):
        gateway.resolve({**first, "payload": "invalid"})
    assert gateway.request(parent_request_id="other", operation="other.check", payload={}) == {"allowed": True}
    for request_id in (first["gateway_request_id"], "gateway-" + "a" * 32):
        with pytest.raises(SidecarProtocolViolation, match="sidecar.host_response_unknown"):
            gateway.resolve(reply(request_id))


@pytest.mark.parametrize("late_body", [
    {"type": "host_result", "payload": {"clicked": True}},
    {"type": "host_failure", "code": "vision_control.input_execution_failed"},
])
def test_late_invoke_reply_leaves_reader_and_in_flight_request_alive(late_body) -> None:
    expired, healthy_waiting = threading.Event(), threading.Event()

    class Output(io.BytesIO):
        def write(self, data):
            count = super().write(data)
            if json.loads(data).get("parent_request_id") == "healthy":
                healthy_waiting.set()
            return count

    output = Output()

    def handle(incoming, responder, cancelled):
        if incoming.request_id == "healthy":
            result = server.host_gateway.request(parent_request_id="healthy", operation="test.read",
                                                 payload={}, timeout_seconds=3)
            responder.complete(result)
        else:
            assert healthy_waiting.wait(3)
            with pytest.raises(SidecarHostGatewayError, match="sidecar.host_request_timed_out"):
                server.host_gateway.request(parent_request_id="expired", operation="yichen.tools.invoke",
                                            payload={}, timeout_seconds=0.01)
            responder.fail("sidecar.host_request_timed_out")
            expired.set()

    def frames():
        yield hello()
        yield request("healthy")
        yield request("expired")
        assert expired.wait(3)
        ids = {f["parent_request_id"]: f["gateway_request_id"] for f in decode(output)
               if f["type"] == "host_request"}
        yield {**late_body, "protocol_version": SIDECAR_PROTOCOL_VERSION, "gateway_request_id": ids["expired"]}
        yield {"type": "host_result", "protocol_version": SIDECAR_PROTOCOL_VERSION,
               "gateway_request_id": ids["healthy"], "payload": {"healthy": True}}
        yield shutdown()

    script = frames()

    class Input:
        def readline(self, limit):
            return encode(next(script)).readline(limit)

    server = SidecarProtocolServer(handle)
    server.serve(Input(), output, TOKEN)
    observed = decode(output)
    assert sum(frame["type"] == "host_request" for frame in observed) == 2
    assert [f["code"] for f in observed if f["type"] == "failure"] == ["sidecar.host_request_timed_out"]
    assert [f["payload"] for f in observed if f["type"] == "result"] == [{"healthy": True}]


def test_gateway_backpressure_never_evicts_an_unanswered_identity(monkeypatch) -> None:
    monkeypatch.setattr("core.beichen_hub.sidecar_protocol._HOST_CORRELATION_LIMIT", 1)
    gateway = SidecarHostGateway()
    writes = []

    class Writer:
        def write(self, frame):
            writes.append(frame)

    gateway.bind(Writer())
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_request_timed_out"):
        gateway.request(parent_request_id="expired", operation="test.invoke", payload={}, timeout_seconds=0.001)
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_busy"):
        gateway.request(parent_request_id="other", operation="test.invoke", payload={})
    assert len(writes) == 1
    gateway.resolve({"type": "host_failure", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                     "gateway_request_id": writes[0]["gateway_request_id"], "code": "test.failed"})
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_request_timed_out"):
        gateway.request(parent_request_id="other", operation="test.invoke", payload={}, timeout_seconds=0.001)
    assert len(writes) == 2


def test_concurrency_limit_rejects_the_fifth_active_request() -> None:
    def handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        cancelled.wait(timeout=1)
        responder.fail("sidecar.request_cancelled")

    frames = [hello()]
    frames.extend(request(f"request-{index:02d}") for index in range(1, 6))
    frames.append(shutdown())
    output = io.BytesIO()
    SidecarProtocolServer(handler).serve(encode(*frames), output, TOKEN)

    failures = decode(output)
    assert any(
        frame.get("request_id") == "request-05"
        and frame.get("code") == "sidecar.concurrency_limit_reached"
        and frame.get("retryable") is True
        for frame in failures
    )


def test_authenticated_hook_runs_only_after_hello_is_flushed() -> None:
    class FlushRecordingBuffer(io.BytesIO):
        flushed = False

        def flush(self) -> None:
            self.flushed = True
            super().flush()

    output = FlushRecordingBuffer()
    observed: list[dict[str, object]] = []

    def on_authenticated() -> None:
        assert output.flushed is True
        observed.extend(decode(output))

    SidecarProtocolServer(
        lambda *_: None,
        on_authenticated=on_authenticated,
    ).serve(encode(hello(), shutdown()), output, TOKEN)

    assert len(observed) == 1
    assert observed[0]["type"] == "hello_accepted"


def test_reserved_health_bypasses_four_blocked_business_requests() -> None:
    def blocked_handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        cancelled.wait(timeout=1)
        responder.fail("sidecar.request_cancelled")

    def health_handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        _cancelled: threading.Event,
    ) -> None:
        responder.complete({"status": "core_ready"})

    frames = [hello()]
    frames.extend(request(f"request-{index:02d}") for index in range(1, 5))
    frames.append(request("health-01", operation="system.health"))
    frames.append(shutdown())
    output = io.BytesIO()
    SidecarProtocolServer(
        blocked_handler,
        reserved_operations={"system.health": health_handler},
    ).serve(encode(*frames), output, TOKEN)

    health_frames = [
        frame for frame in decode(output) if frame.get("request_id") == "health-01"
    ]
    assert len(health_frames) == 1
    assert health_frames[0]["type"] == "result"
    assert health_frames[0]["payload"] == {"status": "core_ready"}


def test_background_bootstrap_control_cannot_block_reserved_health() -> None:
    def control_handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        cancelled.wait(timeout=1)
        responder.fail("sidecar.request_cancelled")

    def health_handler(
        _incoming: SidecarRequest,
        responder: SidecarResponder,
        _cancelled: threading.Event,
    ) -> None:
        responder.complete({"status": "core_ready"})

    output = io.BytesIO()
    SidecarProtocolServer(
        lambda *_: None,
        reserved_operations={
            "system.bootstrap_control": control_handler,
            "system.health": health_handler,
        },
        background_reserved_operations={"system.bootstrap_control"},
    ).serve(
        encode(
            hello(),
            request("control-01", operation="system.bootstrap_control"),
            request("health-01", operation="system.health"),
            shutdown(),
        ),
        output,
        TOKEN,
    )

    health_frames = [
        frame for frame in decode(output) if frame.get("request_id") == "health-01"
    ]
    assert len(health_frames) == 1
    assert health_frames[0]["type"] == "result"


def test_external_sequence_uses_its_own_bounded_reserved_slot() -> None:
    def parked(_incoming, responder, cancelled):
        cancelled.wait(1)
        responder.complete({"parked": True})

    def health(_incoming, responder, _cancelled):
        responder.complete({"status": "core_ready"})

    sequence = "host.workbench.sequence.discover"
    bootstrap = "system.bootstrap_control"
    output = io.BytesIO()
    SidecarProtocolServer(
        parked, reserved_operations={sequence: parked, bootstrap: parked, "system.health": health},
        background_reserved_operations={bootstrap, sequence}, sequence_reserved_operations=frozenset({sequence}),
    ).serve(
        encode(hello(), *(request(f"ordinary-{index}") for index in range(4)),
               request("bootstrap", operation=bootstrap), request("sequence-1", operation=sequence),
               request("sequence-2", operation=sequence), request("health", operation="system.health"), shutdown()),
        output, TOKEN,
    )
    results = {item["request_id"]: item for item in decode(output) if "request_id" in item}
    assert results["bootstrap"]["type"] == results["sequence-1"]["type"] == results["health"]["type"] == "result"
    assert results["sequence-2"]["code"] == "sidecar.reserved_concurrency_limit_reached"
