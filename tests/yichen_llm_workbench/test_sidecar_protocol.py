from __future__ import annotations

import io
import json
import os
import runpy
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

import pytest

from core.beichen_hub import sidecar as furnace_sidecar
from core.llm_core.ocr import worker as ocr_worker
from core import llm_core_ocr_worker_bootstrap as ocr_bootstrap
from core.yichen_llm_workbench import sidecar as workbench_sidecar
from core.yichen_llm_workbench.sidecar_protocol import (
    SIDECAR_MAX_IN_FLIGHT,
    SidecarProtocolServer,
    SidecarRequest,
    SidecarResponder,
    _FrameWriter,
)


PROJECT_ROOT = Path(__file__).resolve().parents[2]


def test_shipped_workbench_has_no_physical_ocr_worker_route(monkeypatch) -> None:
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    with pytest.raises(SystemExit) as error:
        workbench_sidecar.main(["--ocr-worker", "--ocr-runtime-root", "ignored"])
    assert error.value.code == 2


def test_private_ocr_worker_derives_python_runtime_from_ocr_runtime_root(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_root = (tmp_path / "ocr-runtime").resolve()
    runtime = runtime_root / "python-runtime"
    runtime.mkdir(parents=True)
    original = list(sys.path)

    def run_worker() -> int:
        assert sys.path[0] == str(runtime)
        return 19

    monkeypatch.setattr(ocr_worker, "main", run_worker)
    try:
        assert furnace_sidecar.main(
            ["--ocr-worker", "--ocr-runtime-root", str(runtime_root)]
        ) == 19
    finally:
        sys.path[:] = original


def test_private_ocr_worker_rejects_link_like_python_runtime(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_root = (tmp_path / "ocr-runtime").resolve()
    runtime = runtime_root / "python-runtime"
    runtime.mkdir(parents=True)
    dispatched: list[bool] = []
    original = list(sys.path)
    original_lstat = type(runtime).lstat
    def lstat(path):
        if path == runtime:
            return type("Link", (), {"st_mode": 0o120777})()
        return original_lstat(path)
    monkeypatch.setattr(type(runtime), "lstat", lstat)
    monkeypatch.setattr(
        ocr_worker,
        "main",
        lambda: dispatched.append(True) or 0,
    )
    try:
        assert furnace_sidecar.main(
            ["--ocr-worker", "--ocr-runtime-root", str(runtime_root)]
        ) == 2
        assert dispatched == []
        assert sys.path == original
    finally:
        sys.path[:] = original


def test_frozen_ocr_worker_sets_user_site_from_trusted_runtime(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_root = (tmp_path / "ocr-runtime").resolve()
    runtime = runtime_root / "python-runtime"
    runtime.mkdir(parents=True)
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(ocr_bootstrap.site, "USER_SITE", None)
    monkeypatch.setattr(ocr_worker, "main", lambda: 0)
    monkeypatch.setattr(sys, "path", list(sys.path))

    assert furnace_sidecar.main(
        ["--ocr-worker", "--ocr-runtime-root", str(runtime_root)]
    ) == 0
    assert ocr_bootstrap.site.USER_SITE == str(runtime)


@pytest.mark.parametrize("frozen", [False, True])
def test_ocr_worker_does_not_overwrite_existing_or_nonfrozen_user_site(
    tmp_path: Path, monkeypatch, frozen: bool
) -> None:
    runtime_root = (tmp_path / "ocr-runtime").resolve()
    (runtime_root / "python-runtime").mkdir(parents=True)
    monkeypatch.setattr(sys, "frozen", frozen, raising=False)
    original = "existing-user-site" if frozen else None
    monkeypatch.setattr(ocr_bootstrap.site, "USER_SITE", original)
    monkeypatch.setattr(ocr_worker, "main", lambda: 0)
    monkeypatch.setattr(sys, "path", list(sys.path))

    assert furnace_sidecar.main(
        ["--ocr-worker", "--ocr-runtime-root", str(runtime_root)]
    ) == 0
    assert ocr_bootstrap.site.USER_SITE == original


def test_invalid_ocr_runtime_does_not_set_frozen_user_site(
    tmp_path: Path, monkeypatch
) -> None:
    runtime_root = (tmp_path / "missing-ocr-runtime").resolve()
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(ocr_bootstrap.site, "USER_SITE", None)
    monkeypatch.setattr(ocr_worker, "main", lambda: 0)

    assert furnace_sidecar.main(
        ["--ocr-worker", "--ocr-runtime-root", str(runtime_root)]
    ) == 2
    assert ocr_bootstrap.site.USER_SITE is None


def test_ocr_runtime_hook_mounts_only_for_the_frozen_worker(
    tmp_path: Path, monkeypatch
) -> None:
    hook = PROJECT_ROOT / "tools/sidecar/beichen-ocr-worker-runtime-hook.py"
    root = (tmp_path / "software").resolve()
    runtime = root / "python-runtime"
    runtime.mkdir(parents=True)
    original = list(sys.path)
    monkeypatch.setattr(sys, "path", list(original))
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(ocr_bootstrap, "_frozen_arguments", None)
    monkeypatch.setattr(ocr_bootstrap.site, "USER_SITE", None)
    ordinary = ["beichen-sidecar", "--supervised-stdio", "--ocr-runtime-root", str(root)]

    monkeypatch.setattr(sys, "argv", ordinary)
    runpy.run_path(str(hook))
    assert sys.path == original
    assert ocr_bootstrap.site.USER_SITE is None

    monkeypatch.setattr(sys, "argv", [ordinary[0], "--ocr-worker", *ordinary[2:]])
    runpy.run_path(str(hook))
    assert sys.path == [str(runtime), *original]
    assert ocr_bootstrap.site.USER_SITE == str(runtime)

    def rerun_bootstrap(_argv):
        pytest.fail("the frozen worker should use the already mounted runtime")

    monkeypatch.setattr(ocr_bootstrap, "_prepare_worker_runtime", rerun_bootstrap)
    monkeypatch.setattr(ocr_worker, "main", lambda: 19)
    assert ocr_bootstrap.worker_main(sys.argv[2:]) == 19


def test_ocr_python_runtime_is_prepended_once(tmp_path: Path) -> None:
    runtime_root = tmp_path / "ocr-runtime"
    runtime = runtime_root / "python-runtime"
    runtime.mkdir(parents=True)
    original = list(sys.path)
    try:
        workbench_sidecar._prepend_ocr_python_runtime(runtime_root)
        workbench_sidecar._prepend_ocr_python_runtime(runtime_root)
        assert sys.path[0] == str(runtime)
        assert sys.path.count(str(runtime)) == 1
    finally:
        sys.path[:] = original


def test_missing_ocr_python_runtime_is_optional(tmp_path: Path) -> None:
    original = list(sys.path)
    workbench_sidecar._prepend_ocr_python_runtime(tmp_path / "missing")
    assert sys.path == original


def test_bootstrap_roots_keep_ocr_runtime_and_models_disjoint(tmp_path: Path) -> None:
    data = tmp_path / "data"
    resources = tmp_path / "resources"
    ocr_runtime = tmp_path / "runtime" / "ocr-runtime"
    model_assets = tmp_path / "runtime" / "model-assets"
    ocr_runtime.mkdir(parents=True)
    model_assets.mkdir(parents=True)

    roots = workbench_sidecar.WorkbenchRoots.resolve(
        str(data.resolve()),
        str(resources.resolve()),
        str(ocr_runtime.resolve()),
        str(model_assets.resolve()),
    )

    assert roots.ocr_runtime_root == ocr_runtime.resolve()
    assert roots.model_asset_root == model_assets.resolve()


def test_bootstrap_rejects_ocr_runtime_containing_model_root(tmp_path: Path) -> None:
    ocr_runtime = tmp_path / "ocr-runtime"
    model_assets = ocr_runtime / "model-assets"
    model_assets.mkdir(parents=True)

    with pytest.raises(
        workbench_sidecar.WorkbenchBootstrapError,
        match="workbench.ocr_runtime_root_invalid",
    ):
        workbench_sidecar.WorkbenchRoots.resolve(
            str((tmp_path / "data").resolve()),
            str((tmp_path / "resources").resolve()),
            str(ocr_runtime.resolve()),
            str(model_assets.resolve()),
        )


def _line(payload: dict[str, object]) -> bytes:
    return json.dumps(payload, separators=(",", ":")).encode("utf-8") + b"\n"


def _read_process_frame(process: subprocess.Popen[str]) -> dict[str, object]:
    assert process.stdout is not None
    line = process.stdout.readline()
    if line:
        return json.loads(line)
    process.wait(timeout=10)
    assert process.stderr is not None
    raise AssertionError(
        "LLM workbench sidecar exited before replying: " + process.stderr.read()
    )


def test_stdio_protocol_is_v3_compatible_and_authenticated() -> None:
    token = "a" * 64
    input_stream = io.BytesIO(
        b"".join(
            [
                _line(
                    {
                        "type": "hello",
                            "protocol_version": 3,
                        "session_token": token,
                    }
                ),
                _line(
                    {
                        "type": "request",
                            "protocol_version": 3,
                        "request_id": "request-1",
                        "operation": "system.health",
                        "trace": {"trace_id": "1" * 32, "span_id": "2" * 16},
                        "payload": {},
                        "max_output_bytes": 1024,
                    }
                ),
                    _line({"type": "shutdown", "protocol_version": 3}),
            ]
        )
    )
    output = io.BytesIO()

    def handler(request, responder, _cancelled) -> None:
        assert request.operation == "system.health"
        responder.complete({"status": "healthy"})

    SidecarProtocolServer(handler).serve(input_stream, output, token)
    frames = [json.loads(line) for line in output.getvalue().splitlines()]
    assert frames[0]["type"] == "hello_accepted"
    assert frames[0]["protocol_version"] == 3
    assert frames[1]["type"] == "result"
    assert frames[1]["payload"] == {"status": "healthy"}


def test_stdio_protocol_accepts_standard_terminal_report_operation() -> None:
    token = "a" * 64
    input_stream = io.BytesIO(
        b"".join(
            [
                _line(
                    {
                        "type": "hello",
                        "protocol_version": 3,
                        "session_token": token,
                    }
                ),
                _line(
                    {
                        "type": "request",
                        "protocol_version": 3,
                        "request_id": "terminal-report-1",
                        "operation": "llm.task.terminal-report.pull",
                        "trace": {"trace_id": "1" * 32, "span_id": "2" * 16},
                        "payload": {
                            "schema_version": "2.0",
                            "operation": "llm.task.terminal-report.pull",
                        },
                        "max_output_bytes": 4096,
                    }
                ),
                _line({"type": "shutdown", "protocol_version": 3}),
            ]
        )
    )
    output = io.BytesIO()

    def handler(request, responder, _cancelled) -> None:
        assert request.operation == "llm.task.terminal-report.pull"
        responder.complete({"reports": []})

    SidecarProtocolServer(handler).serve(input_stream, output, token)
    frames = [json.loads(line) for line in output.getvalue().splitlines()]
    assert frames[1]["type"] == "result"
    assert frames[1]["payload"] == {"reports": []}






def test_host_gateway_allows_a_run_lifetime_callback_after_submit_returns() -> None:
    output = io.BytesIO()
    server = SidecarProtocolServer(lambda _request, _responder, _cancelled: None)
    server.host_gateway.bind(_FrameWriter(output))
    result: list[dict[str, object]] = []
    failure: list[Exception] = []

    def call_host() -> None:
        try:
            result.append(
                server.host_gateway.request(
                    parent_request_id="run-submit-request",
                    operation="resource.stage1.tool",
                    payload={"run_id": "stage1-run", "tool": "fact_read"},
                )
            )
        except Exception as error:  # pragma: no cover - asserted below
            failure.append(error)

    worker = threading.Thread(target=call_host)
    worker.start()
    deadline = time.monotonic() + 1
    while b"host_request" not in output.getvalue():
        assert time.monotonic() < deadline
        time.sleep(0.005)
    frame = json.loads(output.getvalue().splitlines()[0])
    assert frame["parent_request_id"] == "run-submit-request"
    assert frame["operation"] == "resource.stage1.tool"
    server.host_gateway.resolve(
        {
            "type": "host_result",
            "protocol_version": 3,
            "gateway_request_id": frame["gateway_request_id"],
            "payload": {"tool": "fact_read", "disposition": "applied"},
        }
    )
    worker.join(timeout=1)
    server.host_gateway.close()

    assert not worker.is_alive()
    assert failure == []
    assert result == [{"tool": "fact_read", "disposition": "applied"}]


def test_host_gateway_drops_late_response_without_fatal_protocol_error() -> None:
    output = io.BytesIO()
    server = SidecarProtocolServer(lambda _request, _responder, _cancelled: None)
    server.host_gateway.bind(_FrameWriter(output))
    server.host_gateway.resolve(
        {
            "type": "host_result",
            "protocol_version": 3,
            "gateway_request_id": "gateway-never-pending",
            "payload": {"tool": "fact_read", "disposition": "applied"},
        }
    )
    diagnostics = server.host_gateway.diagnostics()
    assert len(diagnostics["dropped_host_responses"]) == 1
    server.host_gateway.close()


def test_serve_reports_eof_and_shutdown_reasons() -> None:
    token = "a" * 64
    server = SidecarProtocolServer(lambda _request, _responder, _cancelled: None)
    reason = server.serve(io.BytesIO(b""), io.BytesIO(), token)
    assert reason == "eof"

    input_stream = io.BytesIO(
        _line({"type": "hello", "protocol_version": 3, "session_token": token})
        + _line({"type": "shutdown", "protocol_version": 3})
    )
    reason = server.serve(input_stream, io.BytesIO(), token)
    assert reason == "shutdown"


def test_failure_frame_omits_legacy_optional_hint_and_bounds_new_hint() -> None:
    request = SidecarRequest(
        request_id="failure-metadata",
        operation="llm.web_search",
        trace={"trace_id": "1" * 32, "span_id": "2" * 16},
        payload={"query": "test"},
        max_output_bytes=1_024,
    )
    output = io.BytesIO()
    responder = SidecarResponder(request, _FrameWriter(output))
    responder.fail("llm.web_search.timeout", retryable=True)
    legacy = json.loads(output.getvalue())
    assert "retry_after_ms" not in legacy

    hinted_output = io.BytesIO()
    hinted = SidecarResponder(request, _FrameWriter(hinted_output))
    hinted.fail(
        "llm.web_search.rate_limited",
        retryable=True,
        retry_after_ms=900_000,
    )
    assert json.loads(hinted_output.getvalue())["retry_after_ms"] == 900_000


def test_more_than_four_concurrent_requests_are_bounded_and_recover() -> None:
    release = threading.Event()
    lock = threading.Lock()
    started: list[str] = []
    running = 0
    peak = 0

    def handler(request, responder, _cancelled) -> None:
        nonlocal running, peak
        with lock:
            started.append(request.request_id)
            running += 1
            peak = max(peak, running)
        try:
            assert release.wait(timeout=2)
            responder.complete({"request_id": request.request_id})
        finally:
            with lock:
                running -= 1

    def request(ordinal: int) -> SidecarRequest:
        return SidecarRequest(
            request_id=f"bounded-{ordinal}",
            operation="system.health",
            trace={"trace_id": "1" * 32, "span_id": "2" * 16},
            payload={},
            max_output_bytes=1_024,
        )

    output = io.BytesIO()
    server = SidecarProtocolServer(handler)
    writer = _FrameWriter(output)
    try:
        for ordinal in range(SIDECAR_MAX_IN_FLIGHT):
            server._start_request(request(ordinal), writer)
        deadline = time.monotonic() + 1
        while True:
            with lock:
                if len(started) == SIDECAR_MAX_IN_FLIGHT:
                    break
            assert time.monotonic() < deadline
            time.sleep(0.005)

        server._start_request(request(SIDECAR_MAX_IN_FLIGHT), writer)
        frames = [json.loads(line) for line in output.getvalue().splitlines()]
        rejected = [
            frame
            for frame in frames
            if frame.get("request_id") == f"bounded-{SIDECAR_MAX_IN_FLIGHT}"
        ]
        assert rejected == [
            {
                "type": "failure",
                "protocol_version": 3,
                "request_id": f"bounded-{SIDECAR_MAX_IN_FLIGHT}",
                "sequence": None,
                "code": "sidecar.concurrency_limit_reached",
                "retryable": True,
            }
        ]
        with lock:
            assert peak == SIDECAR_MAX_IN_FLIGHT
            assert len(started) == SIDECAR_MAX_IN_FLIGHT

        release.set()
        deadline = time.monotonic() + 1
        while True:
            with server._active_lock:
                if not server._active:
                    break
            assert time.monotonic() < deadline
            time.sleep(0.005)

        recovered_ordinal = SIDECAR_MAX_IN_FLIGHT + 1
        server._start_request(request(recovered_ordinal), writer)
        deadline = time.monotonic() + 1
        while True:
            with server._active_lock:
                if not server._active:
                    break
            assert time.monotonic() < deadline
            time.sleep(0.005)
        frames = [json.loads(line) for line in output.getvalue().splitlines()]
        assert any(
            frame.get("type") == "result"
            and frame.get("request_id") == f"bounded-{recovered_ordinal}"
            for frame in frames
        )
        with lock:
            assert peak == SIDECAR_MAX_IN_FLIGHT
            assert started[-1] == f"bounded-{recovered_ordinal}"
    finally:
        release.set()
        server._cancel_and_join_active()




def test_real_sidecar_exposes_v2_task_control_and_existing_ocr_ports(
    tmp_path: Path,
) -> None:
    token = "b" * 64
    resource_root = tmp_path / "resources"
    shutil.copytree(
        PROJECT_ROOT / "core" / "yichen_llm_workbench" / "config",
        resource_root / "core" / "yichen_llm_workbench" / "config",
    )
    shutil.copytree(
        PROJECT_ROOT / "tool_packages" / "browser.service",
        resource_root / "tool_packages" / "browser.service",
    )
    shutil.copytree(
        PROJECT_ROOT / "tool_packages" / "beichen.target",
        resource_root / "tool_packages" / "beichen.target",
    )
    shutil.copytree(
        PROJECT_ROOT / "tool_packages" / "resource_index.structure",
        resource_root / "tool_packages" / "resource_index.structure",
    )
    environment = dict(os.environ)
    environment["YICHEN_LLM_WORKBENCH_SESSION_TOKEN"] = token
    process = subprocess.Popen(
        [
            sys.executable,
            "-m",
            "core.yichen_llm_workbench.sidecar",
            "--stdio",
            "--data-root",
            str(tmp_path / "data"),
            "--resource-root",
            str(resource_root),
            "--channel-config-root",
            str(tmp_path / "beichen" / "config" / "llm_core"),
            "--search-channel-config",
            str(tmp_path / "beichen" / "search_channels.json"),
            "--channel-permit-root",
            str(tmp_path / "system" / "channel-permits"),
        ],
        cwd=PROJECT_ROOT,
        env=environment,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    assert process.stdin is not None
    assert process.stdout is not None
    try:
        process.stdin.write(
            json.dumps(
                {
                    "type": "hello",
                    "protocol_version": 3,
                    "session_token": token,
                }
            )
            + "\n"
        )
        process.stdin.flush()
        accepted = _read_process_frame(process)
        assert accepted["type"] == "hello_accepted"

        requests = (
            (
                "health-1",
                "system.health",
                {},
            ),
            (
                "task-list-1",
                "llm.task.list",
                {
                    "schema_version": "2.0",
                    "operation": "llm.task.list",
                    "limit": 10,
                },
            ),
            (
                "control-snapshot-1",
                "llm.control.snapshot",
                {
                    "schema_version": "2.0",
                    "operation": "llm.control.snapshot",
                },
            ),
            (
                "ocr-settings-1",
                "llm.ocr.settings.get",
                {},
            ),
            (
                "injected-grant-1",
                "llm.task.list",
                {
                    "schema_version": "2.0",
                    "operation": "llm.task.list",
                    "caller_grant": {"authenticated": True},
                },
            ),
        )
        responses = []
        for request_id, operation, payload in requests:
            process.stdin.write(
                json.dumps(
                    {
                        "type": "request",
                        "protocol_version": 3,
                        "request_id": request_id,
                        "operation": operation,
                        "trace": {
                            "trace_id": "3" * 32,
                            "span_id": "4" * 16,
                        },
                        "payload": payload,
                        "max_output_bytes": 65_536,
                    }
                )
                + "\n"
            )
            process.stdin.flush()
            responses.append(_read_process_frame(process))

        assert responses[0]["type"] == "result"
        assert responses[0]["payload"]["protocol"] == (
            "yichen.llm-workbench-sidecar.v2"
        )
        assert responses[0]["payload"]["status"] == "ready"
        assert responses[0]["payload"]["channel_configuration"] == "beichen"
        assert responses[0]["payload"]["chat"]["status"] == "unconfigured"
        assert responses[0]["payload"]["standard_ports"] == {
            "task": "llm.task.*",
            "control": "llm.control.*",
            "ocr": "llm.ocr.*",
        }
        assert responses[0]["payload"]["ocr"]["status"] == "healthy"
        assert responses[1]["type"] == "failure"
        assert responses[1]["code"] == "llm.workbench.runtime_not_started"
        assert responses[2]["type"] == "result"
        assert responses[2]["payload"]["operation"] == (
            "llm.control.snapshot.result"
        )
        assert responses[2]["payload"]["model_options"]["options"] == []
        assert responses[3]["type"] == "result"
        assert responses[3]["payload"] == {
            "protocol": "yichen.llm-workbench.ocr.v1",
            "revision": 1,
            "enabled": True,
        }
        assert responses[4]["type"] == "failure"
        assert responses[4]["code"] == "llm.workbench.runtime_not_started"
    finally:
        active_error = sys.exc_info()[0] is not None
        if process.poll() is None:
            try:
                process.stdin.write(
                    json.dumps({"type": "shutdown", "protocol_version": 3}) + "\n"
                )
                process.stdin.flush()
            except (BrokenPipeError, OSError):
                pass
        process.wait(timeout=10)
        if not active_error and process.returncode != 0:
            assert process.stderr is not None
            raise AssertionError(process.stderr.read())
