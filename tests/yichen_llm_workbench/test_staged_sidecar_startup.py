from __future__ import annotations

import asyncio
import io
import json
import os
from pathlib import Path
import sys
import threading

import pytest

from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar import _StagedRuntime
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarProtocolServer, SidecarRequest
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime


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
        SidecarRequest("staged-startup", operation, {}, payload or {}, 1048576),
        response,
        cancelled or threading.Event(),
    )
    return response


def test_pristine_shared_startup_loads_native_conversation_control_and_ocr(tmp_path):
    roots = WorkbenchRoots.resolve(
        str(tmp_path / "workbench"), str(Path(__file__).resolve().parents[2]),
        channel_config_root=str(tmp_path / "beichen" / "config" / "llm_core"),
        search_channel_config=str(tmp_path / "beichen" / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "permits"),
    )
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="b" * 64, host_gateway=SidecarHostGateway())
    staged = _StagedRuntime(runtime)
    staged.start()
    try:
        staged._thread.join(10)
        assert not staged._thread.is_alive()
        assert staged.error is None, staged.error

        from core.conversation_framework.native_host import NativeConversationHost

        assert type(runtime._interactive_framework) is NativeConversationHost
        health = request(staged).payload
        assert health["status"] == "ready" and health["channel_configuration"] == "beichen"
        assert health["chat"]["status"] == "unconfigured"
        assert health["ocr"]["status"] == "healthy" and health["ocr"]["registered_models"] == 2
        snapshot = request(staged, "llm.control.snapshot", payload={
            "schema_version": "2.0", "operation": "llm.control.snapshot",
        }).payload
        assert snapshot["operation"] == "llm.control.snapshot.result"
        assert snapshot["model_options"]["options"] == []
        ocr = request(staged, "llm.ocr.catalog").payload
        assert ocr["protocol"] == "yichen.llm-workbench.ocr.v1" and len(ocr["models"]) == 2
        assert runtime._host is None and runtime._furnace is not None
        assert not roots.channel_config_root.exists()
    finally:
        staged.stop()
    assert runtime.terminal_zero_active


@pytest.mark.skipif(os.name != "nt", reason="native Windows launch arguments")
def test_pristine_windows_desktop_argv_reaches_unconfigured_readiness(tmp_path):
    root = Path("\\\\?\\" + str(tmp_path)) / "install" / "data"
    workbench = root / "sidecars" / "llm-workbench" / "person"
    beichen = root / "sidecars" / "beichen" / "person"
    workbench.mkdir(parents=True)
    repo = Path(__file__).resolve().parents[2]
    token = "d" * 64

    async def verify():
        process = await asyncio.create_subprocess_exec(
            sys.executable, "-B", "-m", "core.yichen_llm_workbench.sidecar", "--staged-stdio",
            "--data-root", str(workbench),
            "--resource-root", "\\\\?\\" + str(repo),
            "--channel-config-root", str(beichen / "config" / "llm_core"),
            "--search-channel-config", str(beichen / "runtime_state" / "beichen_hub" / "search_channels.json"),
            "--channel-permit-root", str(root / "system" / "beichen-channel-permits" / "person"),
            cwd=repo, env={**os.environ, "YICHEN_LLM_WORKBENCH_SESSION_TOKEN": token},
            stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        )

        async def send(frame):
            process.stdin.write((json.dumps({"protocol_version": 3, **frame}) + "\n").encode("utf-8"))
            await process.stdin.drain()

        async def read():
            line = await process.stdout.readline()
            assert line, "sidecar exited before responding"
            return json.loads(line)

        try:
            async with asyncio.timeout(30):
                await send({"type": "hello", "session_token": token})
                assert (await read())["type"] == "hello_accepted"
                attempt = 0
                while True:
                    attempt += 1
                    request_id = f"health-{attempt}"
                    await send({"type": "request", "request_id": request_id, "operation": "system.health",
                                "trace": {"trace_id": "1" * 32, "span_id": "2" * 16},
                                "payload": {}, "max_output_bytes": 65536})
                    frame = await read()
                    assert frame["type"] == "result" and frame["request_id"] == request_id, frame
                    health = frame["payload"]
                    if health["status"] != "starting":
                        break
                    await asyncio.sleep(0.1)
                await send({"type": "shutdown"})
                stdout, stderr = await process.communicate()
                assert health["status"] == "ready", (health, stderr)
                assert health["channel_configuration"] == "beichen"
                assert health["chat"]["status"] == "unconfigured"
                assert process.returncode == 0 and stdout == b"" and stderr == b"", stderr
        finally:
            if process.returncode is None:
                try:
                    process.kill()
                except ProcessLookupError:
                    pass
                await asyncio.wait_for(process.communicate(), 5)

    asyncio.run(verify())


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
