from __future__ import annotations

import json
import subprocess
import threading
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from core.yichen_llm_workbench.local_deploy import server as server_module
from core.yichen_llm_workbench.local_deploy import windows_process as process_module
from core.yichen_llm_workbench.local_deploy.server import (
    LocalLlamaServerError,
    LocalLlamaServerSession,
    LocalLlamaState,
)
from core.yichen_llm_workbench.local_deploy.supervisor import LocalLlamaSupervisor
from core.yichen_llm_workbench.v2 import provider_runtime_host as host_module
from tests.yichen_llm_workbench.v2.test_kernel import (
    _provider_host_local_registration,
    _provider_host_runtime_inputs,
)


class _Resource:
    def __init__(self, failures: int = 0) -> None:
        self.failures = failures
        self.closed = 0

    def close(self) -> None:
        self.closed += 1
        if self.failures:
            self.failures -= 1
            raise OSError(5, "private-error /private/model/path secret-token")


class _Process:
    pid = 12345

    def __init__(
        self,
        *,
        exit_code: int | None = None,
        terminate_exits: bool = True,
        kill_exits: bool = True,
    ) -> None:
        self.exit_code = exit_code
        self.terminate_exits = terminate_exits
        self.kill_exits = kill_exits
        self.terminates = 0
        self.kills = 0
        self.polls = 0
        self.waits = 0
        self.stdout = _Resource()

    def poll(self) -> int | None:
        self.polls += 1
        return self.exit_code

    def terminate(self) -> None:
        self.terminates += 1
        if self.terminate_exits:
            self.exit_code = 1

    def kill(self) -> None:
        self.kills += 1
        if self.kill_exits:
            self.exit_code = 9

    def wait(self, *, timeout: float) -> int:
        self.waits += 1
        if self.exit_code is None:
            raise subprocess.TimeoutExpired("private-command", timeout)
        return self.exit_code


def _session(tmp_path: Path, process: _Process | None = None) -> LocalLlamaServerSession:
    catalog = SimpleNamespace(
        verify_runtime=lambda **_: None,
        verify_model=lambda *_, **__: None,
        runtime_directory=tmp_path,
        runtime_executable=tmp_path / "private-native.exe",
        model_path=lambda _: tmp_path / "private-model.gguf",
    )
    session = LocalLlamaServerSession(catalog, "test-model", threads=1)
    if process is not None:
        session._process = process
        session._process_started = (process.pid, 123456789)
        session._client = _Resource()
        session._job = _Resource()
        session.state = LocalLlamaState.BUSY
        session._operation = "generation"
    return session


class _RequestClient(_Resource):
    def __init__(self, error: Exception | None = None, before_error: Any = None) -> None:
        super().__init__()
        self.error = error
        self.before_error = before_error
        self.posts: list[tuple[str, dict[str, Any]]] = []

    def post(self, path: str, *, json: dict[str, Any], timeout: Any) -> Any:
        self.posts.append((path, json))
        if self.error is not None:
            if self.before_error is not None:
                self.before_error()
            raise self.error
        body = (
            {"object": "response.input_tokens", "input_tokens": 37}
            if path.endswith("/input_tokens")
            else {"choices": [{"message": {"content": "answer"}}]}
        )
        return server_module.httpx.Response(200, json=body)

    def get(self, path: str, **_kwargs: Any) -> Any:
        assert path == "/props"
        return server_module.httpx.Response(
            200, json={"is_sleeping": False},
            request=server_module.httpx.Request("GET", "http://localhost/props"),
        )


def _invoke_native(supervisor: LocalLlamaSupervisor, operation: str) -> Any:
    runtime, _, channel = _provider_host_runtime_inputs()
    messages = [{"role": "user", "content": "private-prompt secret-token"}]
    kwargs = {"invocation_key": "test-request", "channel": channel, "runtime": runtime}
    if operation == "tokenization":
        return supervisor.count_chat_input_tokens("test-model", messages, **kwargs)
    return supervisor.chat("test-model", messages, {}, **kwargs)


@pytest.mark.parametrize("operation", ["tokenization", "generation"])
@pytest.mark.parametrize("poll_fails", [False, True], ids=["still-alive", "poll-unavailable"])
def test_native_request_failure_does_not_claim_ready_or_hide_original_error(
    tmp_path: Path, operation: str, poll_fails: bool, caplog: pytest.LogCaptureFixture,
) -> None:
    process = _Process()
    original_poll = process.poll
    session = _session(tmp_path, process)
    supervisor = LocalLlamaSupervisor(tmp_path)
    supervisor._session = session
    supervisor._active_model_id = "test-model"
    supervisor.start()
    error = server_module.httpx.ReadError("private-prompt secret-token /private/path")

    def break_poll() -> None:
        def unavailable() -> None:
            raise OSError("private-poll-error")
        process.poll = unavailable

    client = _RequestClient(error, break_poll if poll_fails else None)
    session._client = client
    session._log_lines.extend([
        "unclassified private-prompt secret-token /private/path",
        "native entering sleep mode private-model",
        "GGML_ASSERT private-source secret-token",
    ])
    with pytest.raises(LocalLlamaServerError) as caught:
        _invoke_native(supervisor, operation)
    assert caught.value.__cause__ is error
    assert session.state == LocalLlamaState.FAILED
    assert supervisor._session is session
    assert process.terminates == process.kills == 0 and len(client.posts) == 1
    polls = process.polls
    diagnostic = supervisor.native_process_diagnostics()["current"]
    assert process.polls == polls
    failure = diagnostic["request_failure"]
    assert diagnostic["operation"] == failure["stage"] == f"{operation}_failed"
    assert failure["endpoint"] == client.posts[0][0]
    assert failure["exception_type"] == "ReadError"
    assert failure["exit_known"] is False and failure["exit_code_u32"] is None
    assert failure["poll_error_type"] == ("OSError" if poll_fails else None)
    assert failure["native_log_categories"] == ["assertion_message", "sleep_message"]
    assert failure["native_log_lines_examined"] == 3
    assert "private" not in json.dumps(diagnostic) + caplog.text
    assert "secret-token" not in json.dumps(diagnostic) + caplog.text
    process.poll = original_poll
    session.properties()
    assert session.state == LocalLlamaState.FAILED
    assert supervisor.close()["cleanup_complete"] is True


@pytest.mark.parametrize("operation", ["tokenization", "generation"])
def test_native_request_failure_then_late_exit_preserves_failure_and_first_exit(
    tmp_path: Path, operation: str,
) -> None:
    process = _Process()
    session = _session(tmp_path, process)
    supervisor = LocalLlamaSupervisor(tmp_path)
    supervisor._session = session
    supervisor._active_model_id = "test-model"
    supervisor.start()
    session._client = _RequestClient(server_module.httpx.ReadError("private-error"))
    with pytest.raises(LocalLlamaServerError):
        _invoke_native(supervisor, operation)
    first_failure = session.native_process_diagnostics()["request_failure"]
    assert first_failure["exit_known"] is False
    process.exit_code = 0xC0000005
    assert session.pid is None
    first_exit = session.native_process_diagnostics()["exit_observation"]
    assert first_exit["phase"] == f"{operation}_failed"
    assert first_exit["exit_code_u32"] == 0xC0000005
    closed = supervisor.close()
    assert closed["cleanup_complete"] is True and closed["exited_before_close"] is True
    assert closed["terminate_requested"] is False and closed["kill_requested"] is False
    assert process.terminates == process.kills == 0
    assert supervisor.close() == closed
    retained = supervisor.native_process_diagnostics()["last_closed"]
    assert retained["request_failure"] == first_failure
    assert retained["exit_observation"] == first_exit


@pytest.mark.parametrize("operation", ["tokenization", "generation"])
def test_native_success_still_becomes_ready_without_failure_observation(
    tmp_path: Path, operation: str,
) -> None:
    session = _session(tmp_path, _Process())
    session._client = _RequestClient()
    supervisor = LocalLlamaSupervisor(tmp_path)
    supervisor._session = session
    supervisor._active_model_id = "test-model"
    supervisor.start()
    result = _invoke_native(supervisor, operation)
    assert result == 37 if operation == "tokenization" else result["data"]["text"] == "answer"
    diagnostic = supervisor.native_process_diagnostics()["current"]
    assert diagnostic["state"] == "ready" and diagnostic["operation"] == "idle"
    assert diagnostic["request_failure"] is None and diagnostic["exit_observation"] is None
    assert len(session._client.posts) == 1
    supervisor.close()


def test_native_sleep_disable_is_exact_opt_in_through_factory_and_cli(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    catalog = _session(tmp_path).catalog
    commands: list[list[str]] = []
    processes: list[_Process] = []

    def spawn(command: list[str], **_kwargs: Any) -> _Process:
        commands.append(command)
        process = _Process()
        processes.append(process)
        return process

    job = _Resource()
    job.assign = lambda _process: None
    monkeypatch.setattr(server_module.subprocess, "Popen", spawn)
    monkeypatch.setattr(server_module, "WindowsKillOnCloseJob", lambda: job)
    monkeypatch.setattr(server_module.httpx, "Client", lambda **_k: _RequestClient())
    monkeypatch.setattr(LocalLlamaServerSession, "_start_log_drain", lambda *_: None)
    monkeypatch.setattr(LocalLlamaServerSession, "_wait_ready", lambda *_: None)
    runtime, _, original_channel = _provider_host_runtime_inputs()
    original_options = dict(original_channel.options)
    for value in (None, -1, 1, 3600, 0, -2, 3601, True, False, 1.5, [], "invalid"):
        options = dict(original_options)
        if value is None:
            options.pop("sleep_idle_seconds", None)
        else:
            options["sleep_idle_seconds"] = value
        channel = original_channel.model_copy(update={"options": options})
        supervisor = LocalLlamaSupervisor(tmp_path)
        supervisor._catalog = catalog
        supervisor.start()
        previous_spawns = len(commands)
        valid = value is None or type(value) is int and (value == -1 or 1 <= value <= 3600)
        if not valid:
            with pytest.raises(ValueError, match="sleep_idle_seconds"):
                LocalLlamaServerSession(catalog, "test-model", threads=1, sleep_idle_seconds=value)
            with pytest.raises(LocalLlamaServerError) as caught:
                supervisor.count_chat_input_tokens(
                    "test-model", [{"role": "user", "content": "test"}],
                    invocation_key="test-request", channel=channel, runtime=runtime,
                )
            assert caught.value.code == "llm.local.configuration_invalid"
            assert len(commands) == previous_spawns
        else:
            assert supervisor.count_chat_input_tokens(
                "test-model", [{"role": "user", "content": "test"}],
                invocation_key="test-request", channel=channel, runtime=runtime,
            ) == 37
            command = commands[-1]
            assert command[command.index("--sleep-idle-seconds") + 1] == str(5 if value is None else value)
            assert supervisor._session.sleep_idle_seconds == (5 if value is None else value)
        assert supervisor.close()["stopped"] is True
    assert original_channel.options == original_options
    assert len(processes) == 4 and all(process.terminates == 1 for process in processes)


@pytest.mark.parametrize(
    "exit_code,terminate_exits,expected_code,forced,phase",
    [
        (0, True, 0, False, "generation"),
        (0xC0000005, True, 0xC0000005, False, "generation"),
        (-1073741819, True, -1073741819, False, "generation"),
        (None, True, 1, False, "close_after_terminate"),
        (None, False, 9, True, "close_after_kill"),
    ],
    ids=["already-exited-zero", "access-violation", "signed-access-violation", "requested-exit-one", "timeout-then-kill"],
)
def test_native_close_preserves_first_exit_and_is_idempotent(
    tmp_path: Path,
    exit_code: int | None,
    terminate_exits: bool,
    expected_code: int,
    forced: bool,
    phase: str,
) -> None:
    process = _Process(exit_code=exit_code, terminate_exits=terminate_exits)
    session = _session(tmp_path, process)
    assert session.pid == (process.pid if exit_code is None else None)
    result = session.close(timeout_seconds=0.001)
    assert result["stopped"] is True
    assert result["cleanup_complete"] is True
    assert result["exit_code"] == expected_code
    assert result["forced"] is forced
    assert result["exited_before_close"] is (exit_code is not None)
    assert result["terminate_requested"] is (exit_code is None)
    assert result["kill_requested"] is forced
    assert result["pid"] == process.pid
    assert process.terminates == (0 if exit_code is not None else 1)
    assert process.kills == int(forced)
    observed = session.native_process_diagnostics()
    assert observed["exit_observation"]["phase"] == phase
    assert observed["exit_observation"]["exit_code_u32"] == expected_code & 0xFFFFFFFF
    assert observed["first_close"] == result
    assert observed["last_close"] == result
    counts = (process.polls, process.terminates, process.kills, process.waits)
    assert session.close() == result
    assert (process.polls, process.terminates, process.kills, process.waits) == counts
    result["errors"].append({"private": True})
    assert session.native_process_diagnostics()["first_close"]["errors"] == []


def test_native_close_without_start_and_readonly_diagnostics_do_not_spawn_or_probe(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    session = _session(tmp_path)
    monkeypatch.setattr(server_module.subprocess, "Popen", lambda *_a, **_k: pytest.fail("spawn"))
    result = session.close()
    assert result["stopped"] is True and result["exit_code"] is None
    assert result["pid"] is None and result["forced"] is False
    assert session.close() == result
    active = _session(tmp_path, _Process())
    monkeypatch.setattr(active._process, "poll", lambda: pytest.fail("diagnostic poll"))
    supervisor = LocalLlamaSupervisor(tmp_path)
    supervisor._session = active
    diagnostic = supervisor.native_process_diagnostics()
    assert diagnostic["current"]["pid"] == 12345
    assert diagnostic["current"]["exit_observation"] is None


def test_native_close_isolates_failures_then_finishes_without_rewriting_first_report(
    tmp_path: Path, caplog: pytest.LogCaptureFixture,
) -> None:
    caplog.set_level("INFO", logger=server_module.__name__)
    process = _Process()
    session = _session(tmp_path, process)
    client = _Resource(failures=1)
    job = session._job
    session._client = client
    with pytest.raises(LocalLlamaServerError) as caught:
        session.close()
    assert caught.value.code == "llm.local.shutdown_incomplete"
    assert isinstance(caught.value.__cause__, OSError)
    first = session.native_process_diagnostics()["first_close"]
    assert first["stopped"] is True and first["cleanup_complete"] is False
    assert first["errors"] == [{"stage": "client_close", "kind": "os_error", "errno": 5, "winerror": None}]
    assert process.terminates == 1 and job.closed == 1 and process.stdout.closed == 1
    assert session._process is process and session._client is client
    final = session.close()
    assert final["cleanup_complete"] is True
    assert session._process is None and session._client is None
    diagnostic = session.native_process_diagnostics()
    assert diagnostic["first_close"] == first
    assert diagnostic["last_close"] == final
    assert diagnostic["exit_observation"]["phase"] == "close_after_terminate"
    assert session.close() == final
    assert "private" not in json.dumps(diagnostic)
    assert "private" not in caplog.text and "secret-token" not in caplog.text


def test_native_unreaped_process_keeps_owner_and_can_be_closed_after_exit(tmp_path: Path) -> None:
    process = _Process(terminate_exits=False, kill_exits=False)
    session = _session(tmp_path, process)
    supervisor = LocalLlamaSupervisor(tmp_path)
    supervisor.start()
    supervisor._session = session
    supervisor._active_model_id = "test-model"
    with pytest.raises(LocalLlamaServerError):
        supervisor.close()
    assert supervisor._session is session and session._process is process
    assert process.stdout.closed == 0
    first = supervisor.native_process_diagnostics()["current"]["first_close"]
    assert first["stopped"] is False and first["reaped"] is False
    assert first["kill_requested"] is True
    supervisor._last_error_code = "llm.local.response_invalid"
    with pytest.raises(LocalLlamaServerError, match="finish cleanup"):
        supervisor.start()
    process.exit_code = 9
    result = supervisor.close()
    assert result["stopped"] is True and result["cleanup_complete"] is True
    assert supervisor._session is None
    assert supervisor.close() == result
    diagnostic = supervisor.native_process_diagnostics()
    assert diagnostic["last_closed"]["first_close"] == first
    assert diagnostic["current"] is None
    supervisor._close_session(_session(tmp_path))
    assert supervisor.close() == result
    assert supervisor.native_process_diagnostics() == diagnostic


def test_supervisor_never_holds_state_lock_while_waiting_for_native_close(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    process = _Process()
    session = _session(tmp_path, process)
    supervisor = LocalLlamaSupervisor(tmp_path)
    supervisor._session = session
    finished = threading.Event()
    workers: list[threading.Thread] = []

    def terminate() -> None:
        def finish_invocation() -> None:
            with supervisor._state_lock:
                finished.set()

        worker = threading.Thread(target=finish_invocation)
        workers.append(worker)
        worker.start()
        assert finished.wait(1), "supervisor state lock blocked native close"
        process.exit_code = 1

    monkeypatch.setattr(process, "terminate", terminate)
    try:
        assert supervisor.close()["cleanup_complete"] is True
    finally:
        for worker in workers:
            worker.join(1)
    assert all(not worker.is_alive() for worker in workers)


def test_start_publishes_native_identity_and_cancelled_start_cannot_spawn(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    session = _session(tmp_path)
    process = _Process()
    job = _Resource()
    job.assign = lambda _process: None
    monkeypatch.setattr(server_module.subprocess, "Popen", lambda *_a, **_k: process)
    monkeypatch.setattr(server_module, "WindowsKillOnCloseJob", lambda: job)
    monkeypatch.setattr(server_module.httpx, "Client", lambda **_k: _Resource())
    monkeypatch.setattr(session, "_start_log_drain", lambda _process: None)
    monkeypatch.setattr(session, "_wait_ready", lambda _started: None)
    session.start()
    diagnostic = session.native_process_diagnostics()
    assert diagnostic["pid"] == process.pid
    assert diagnostic["started_at_unix_ms"] > 0
    assert diagnostic["operation"] == "idle"
    session.close()

    cancelled = _session(tmp_path)
    entered = threading.Event()
    release = threading.Event()
    errors: list[LocalLlamaServerError] = []

    def verify(**_kwargs: Any) -> None:
        entered.set()
        assert release.wait(1)

    cancelled.catalog.verify_runtime = verify
    monkeypatch.setattr(server_module.subprocess, "Popen", lambda *_a, **_k: pytest.fail("cancelled spawn"))

    def start() -> None:
        try:
            cancelled.start()
        except LocalLlamaServerError as error:
            errors.append(error)

    worker = threading.Thread(target=start)
    worker.start()
    try:
        assert entered.wait(1)
        assert cancelled.close()["pid"] is None
    finally:
        release.set()
        worker.join(2)
    assert not worker.is_alive()
    assert [error.code for error in errors] == ["llm.local.start_cancelled"]
    assert cancelled.native_process_diagnostics()["pid"] is None
    assert cancelled.state == LocalLlamaState.STOPPED


def _host(tmp_path: Path):
    runtime, channels, local_channel = _provider_host_runtime_inputs()
    host = host_module._prepare_provider_runtime_host(
        data_root=tmp_path / "host-data",
        resource_root=Path(__file__).resolve().parents[2],
        model_asset_root=None,
        runtime_config=runtime,
        channels_config=channels,
    )
    registration = _provider_host_local_registration(host, local_channel)
    owner = object()
    host._start_for_kernel(owner, (registration,))
    return host, owner


def test_host_uses_aggregate_scheduling_diagnostics_without_channel_details(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    host, owner = _host(tmp_path)
    snapshot = {
        "observed_at_unix_ms": 123,
        "running_jobs": 1,
        "pending_jobs": 2,
        "configured_capacity": 1,
    }
    monkeypatch.setattr(type(host._runtime), "scheduling_diagnostics", lambda _self: snapshot)

    def unexpected_channel_details(_self):
        pytest.fail("aggregate diagnostics must not read private channel snapshots")

    monkeypatch.setattr(type(host._runtime), "channel_snapshots", unexpected_channel_details)
    try:
        assert host.scheduling_diagnostics() == snapshot
    finally:
        host._stop_for_kernel(owner)


def test_host_keeps_first_shutdown_error_when_final_close_recovers(tmp_path: Path) -> None:
    host, owner = _host(tmp_path)
    process = _Process()
    session = _session(tmp_path, process)
    session._client = _Resource(failures=1)
    host._local_supervisor._session = session
    host._local_supervisor._active_model_id = "test-model"
    with pytest.raises(host_module.ProviderRuntimeHostError) as caught:
        host._stop_for_kernel(owner)
    assert isinstance(caught.value.__cause__, LocalLlamaServerError)
    assert caught.value.__cause__.code == "llm.local.shutdown_incomplete"
    diagnostic = host.native_process_diagnostics()
    assert diagnostic["host_phase"] == "failed"
    assert diagnostic["local"]["current"] is None
    closed = diagnostic["local"]["last_closed"]
    assert closed["first_close"]["cleanup_complete"] is False
    assert closed["last_close"]["cleanup_complete"] is True
    assert closed["pid"] == process.pid
    host._stop_for_kernel(owner)
    assert host.native_process_diagnostics()["host_phase"] == "stopped"
    assert host.native_process_diagnostics()["local"]["last_closed"] == closed


def test_host_cannot_report_clean_shutdown_while_native_process_is_unreaped(tmp_path: Path) -> None:
    host, owner = _host(tmp_path)
    process = _Process(terminate_exits=False, kill_exits=False)
    session = _session(tmp_path, process)
    host._local_supervisor._session = session
    with pytest.raises(host_module.ProviderRuntimeHostError):
        host._stop_for_kernel(owner)
    diagnostic = host.native_process_diagnostics()
    assert diagnostic["host_phase"] == "failed"
    assert diagnostic["local"]["current"]["last_close"]["reaped"] is False
    assert host._local_supervisor._session is session
    process.exit_code = 9
    host._stop_for_kernel(owner)
    diagnostic = host.native_process_diagnostics()
    assert diagnostic["host_phase"] == "stopped"
    assert diagnostic["local"]["current"] is None
    assert diagnostic["local"]["last_closed"]["first_close"]["reaped"] is False
    assert diagnostic["local"]["last_closed"]["last_close"]["reaped"] is True


def test_job_close_failure_retains_handle_and_prevents_false_cleanup_complete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    calls: list[int] = []

    def close_handle(handle: int) -> bool:
        calls.append(handle)
        return len(calls) > 1

    error = OSError(22, "private-error-path")
    error.winerror = 87
    monkeypatch.setattr(process_module, "_kernel32", SimpleNamespace(CloseHandle=close_handle), raising=False)
    monkeypatch.setattr(process_module.ctypes, "get_last_error", lambda: 87, raising=False)
    monkeypatch.setattr(process_module.ctypes, "WinError", lambda code: error if code == 87 else pytest.fail("error changed"), raising=False)
    job = object.__new__(process_module.WindowsKillOnCloseJob)
    job._handle = 98765
    process = _Process()
    session = _session(tmp_path, process)
    session._job = job
    with pytest.raises(LocalLlamaServerError) as caught:
        session.close()
    assert caught.value.__cause__ is error
    assert job._handle == 98765 and session._job is job
    first = session.native_process_diagnostics()["first_close"]
    assert first["reaped"] is True and first["cleanup_complete"] is False
    assert first["errors"] == [{"stage": "job_close", "kind": "os_error", "errno": 22, "winerror": 87}]
    assert session.close()["cleanup_complete"] is True
    assert job._handle is None and session._job is None
    assert session.native_process_diagnostics()["first_close"] == first
    job.close()
    assert calls == [98765, 98765]
