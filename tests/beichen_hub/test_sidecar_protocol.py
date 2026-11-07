from __future__ import annotations

import io
import json
import threading
from unittest.mock import patch

from core.beichen_hub.sidecar_protocol import (
    SIDECAR_MAX_FRAME_BYTES,
    SIDECAR_MAX_IN_FLIGHT,
    SIDECAR_MAX_REQUEST_BYTES,
    SIDECAR_MAX_RESULT_BYTES,
    SIDECAR_PROTOCOL_VERSION,
    SidecarProtocolServer,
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
