from __future__ import annotations

import io
import json
import threading
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.sidecar import _StagedRuntime
from core.yichen_llm_workbench.sidecar_protocol import SidecarProtocolServer


class Runtime:
    def __init__(self, *, fail=False):
        self.entered = threading.Event()
        self.release = threading.Event()
        self.finished = threading.Event()
        self.fail = fail
        self.calls = []

    def start(self):
        self.calls.append("start")
        self.entered.set()
        assert self.release.wait(5)
        self.finished.set()
        if self.fail:
            raise RuntimeError("private diagnostic text must not escape")

    def handle(self, request, responder, cancelled):
        self.calls.append(request.operation)
        responder.complete({"status": "ready", "ocr": {"status": "healthy"}})

    def stop(self):
        assert self.finished.is_set(), "stop must not race preparation"
        self.calls.append("stop")


class Response:
    def complete(self, payload):
        self.payload = payload

    def fail(self, code, **kwargs):
        self.failure = (code, kwargs)


def request(staged, operation="system.health", cancelled=None, payload=None):
    response = Response()
    staged.handle(
        SimpleNamespace(operation=operation, payload=payload or {}),
        response,
        cancelled or threading.Event(),
    )
    return response


def test_staged_start_keeps_health_responsive_and_rejects_business_until_ready():
    runtime = Runtime()
    staged = _StagedRuntime(runtime)
    staged.start()
    try:
        assert runtime.entered.wait(1)
        assert request(staged).payload == {
            "protocol": "yichen.llm-workbench-sidecar.v2", "status": "starting"
        }
        assert request(staged, "llm.task.submit").failure == (
            "llm.workbench.runtime_not_started",
            {"retryable": True, "retry_after_ms": 1000},
        )
        assert runtime.calls == ["start"]
        assert request(staged, payload={"unexpected": True}).failure[0] == "llm.workbench.request_invalid"
        runtime.release.set()
        staged._thread.join(1)
        assert request(staged).payload["ocr"] == {"status": "healthy"}
        assert request(staged, "llm.task.submit").payload["status"] == "ready"
    finally:
        runtime.release.set()
        staged.stop()
    assert runtime.calls.count("stop") == 1


def test_staged_failure_never_publishes_ready_and_has_safe_diagnostics(capsys):
    runtime = Runtime(fail=True)
    staged = _StagedRuntime(runtime)
    staged.start()
    runtime.release.set()
    staged._thread.join(1)
    assert request(staged).payload["status"] == "failed"
    assert request(staged, "llm.task.submit").failure[1]["retryable"] is False
    diagnostic = capsys.readouterr().err
    assert "private diagnostic text" not in diagnostic
    assert json.loads(diagnostic)["diagnostic"]["exception_type"] == "RuntimeError"
    staged.stop()
    assert runtime.calls == ["start", "stop"]


def test_staged_shutdown_closes_admission_before_joining_startup():
    runtime = Runtime()
    staged = _StagedRuntime(runtime)
    staged.start()
    assert runtime.entered.wait(1)
    staged.close_admission()
    stopping = threading.Thread(target=staged.stop)
    stopping.start()
    try:
        assert request(staged, "llm.task.submit").failure[1]["retryable"] is False
        assert "stop" not in runtime.calls
        runtime.release.set()
        stopping.join(1)
        assert not stopping.is_alive()
        assert staged._state == "stopping"
        assert runtime.calls == ["start", "stop"]
    finally:
        runtime.release.set()
        stopping.join(5)


@pytest.mark.parametrize("authenticated", [False, True])
def test_staged_start_occurs_only_after_accepted_hello(authenticated):
    token = "a" * 64
    runtime = Runtime()
    staged = _StagedRuntime(runtime)
    output = io.BytesIO()

    def start():
        assert json.loads(output.getvalue().splitlines()[0])["type"] == "hello_accepted"
        staged.start()

    frames = [
        {"type": "hello", "protocol_version": 3,
         "session_token": token if authenticated else "b" * 64},
        {"type": "shutdown", "protocol_version": 3},
    ]
    server = SidecarProtocolServer(
        staged.handle, on_authenticated=start, on_stopping=staged.close_admission
    )
    server.serve(io.BytesIO(b"".join(json.dumps(f).encode() + b"\n" for f in frames)), output, token)
    runtime.release.set()
    staged.stop()
    assert runtime.calls == (["start", "stop"] if authenticated else [])
