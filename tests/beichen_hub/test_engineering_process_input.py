from __future__ import annotations

import json
import subprocess
import sys
import threading
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub.capabilities.engineering import process as process_module
from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.process import (
    MAX_PROCESS_INPUT_BYTES, ControlledProcessRunner,
)
from core.beichen_hub.errors import (
    HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED, HUB_ENGINEERING_PROCESS_CANCELLED,
    HUB_ENGINEERING_PROCESS_TIMEOUT, HubRuntimeError,
)


def runner(output_limit=512 * 1024):
    return ControlledProcessRunner(EngineeringConfig(
        process_poll_seconds=0.005, max_process_output_bytes=output_limit,
    ))


def test_managed_stdin_drains_output_concurrently_without_pipe_deadlock(tmp_path):
    data = b"x" * (512 * 1024)
    result = runner().run(
        [sys.executable, "-I", "-c",
         "import sys;sys.stdout.write('y'*131072);sys.stdout.flush();"
         "data=sys.stdin.buffer.read();sys.stdout.write(str(len(data)))"],
        cwd=tmp_path, timeout_seconds=5, cancellation_check=lambda: False,
        input_bytes=data,
    )
    assert result.exit_code == 0
    assert result.stdout == "y" * 131072 + str(len(data))


def test_environment_replace_omits_parent_secrets_and_default_still_inherits(tmp_path, monkeypatch):
    monkeypatch.setenv("YICHEN_SIDECAR_SESSION_TOKEN", "synthetic-no-production-secret")
    command = [sys.executable, "-I", "-c",
               "import os,json;print(json.dumps({'token':os.getenv('YICHEN_SIDECAR_SESSION_TOKEN'),"
               "'owned':os.getenv('MANAGED_SYNTHETIC')}))"]
    explicit = runner().run(command, cwd=tmp_path, timeout_seconds=5,
        cancellation_check=lambda: False, input_bytes=b"",
        environment={"MANAGED_SYNTHETIC": "present"}, environment_mode="replace")
    assert json.loads(explicit.stdout) == {"token": None, "owned": "present"}
    inherited = runner().run(command, cwd=tmp_path, timeout_seconds=5,
        cancellation_check=lambda: False, environment={"MANAGED_SYNTHETIC": "present"})
    assert json.loads(inherited.stdout)["token"] == "synthetic-no-production-secret"


@pytest.mark.parametrize("outcome", ["timeout", "cancel", "output"])
def test_blocked_writer_obeys_same_timeout_cancel_and_output_budget(tmp_path, outcome):
    io_finished = {name: threading.Event() for name in ("stdin", "stdout", "stderr")}

    class ObservedRunner(ControlledProcessRunner):
        def _read_stream(self, stream, name, output):
            try:
                super()._read_stream(stream, name, output)
            finally:
                io_finished[name].set()

        def _write_input(self, stream, value, failed):
            try:
                super()._write_input(stream, value, failed)
            finally:
                io_finished["stdin"].set()

    controlled = ObservedRunner(EngineeringConfig(
        process_poll_seconds=0.005, max_process_output_bytes=1024,
    ))
    cancelled = threading.Event()
    timer = None
    if outcome == "cancel":
        timer = threading.Timer(0.1, cancelled.set)
        timer.start()
    code = "import time;time.sleep(10)"
    expected = HUB_ENGINEERING_PROCESS_TIMEOUT
    timeout = 0.15
    if outcome == "cancel":
        expected, timeout = HUB_ENGINEERING_PROCESS_CANCELLED, 5
    elif outcome == "output":
        code = "import sys,time;sys.stdout.write('y'*131072);sys.stdout.flush();time.sleep(10)"
        expected, timeout = HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED, 5
    started = time.monotonic()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            controlled.run([sys.executable, "-I", "-c", code],
                cwd=tmp_path, timeout_seconds=timeout,
                cancellation_check=cancelled.is_set, input_bytes=b"x" * MAX_PROCESS_INPUT_BYTES)
        assert captured.value.code == expected
        assert isinstance(captured.value.details["exit_code"], int)
        assert time.monotonic() - started < 4
        assert all(finished.wait(0.25) for finished in io_finished.values())
    finally:
        if timer is not None:
            timer.cancel()


@pytest.mark.parametrize("returncode,root_exited,expected_kill", [
    (1, False, True), (1, True, False), (0, False, False),
])
def test_windows_tree_stop_failure_falls_back_without_another_exit_wait(
    monkeypatch, returncode, root_exited, expected_kill,
):
    class FakeProcess:
        pid = 123
        returncode = None
        killed = False
        waits = []

        def poll(self):
            return self.returncode

        def send_signal(self, _signal):
            pass

        def wait(self, *, timeout):
            self.waits.append(timeout)
            raise subprocess.TimeoutExpired("synthetic_process", timeout)

        def kill(self):
            self.killed = True
            self.returncode = 1

    process = FakeProcess()

    def taskkill(command, **kwargs):
        assert command == ["taskkill.exe", "/PID", "123", "/T", "/F"]
        assert kwargs["timeout"] == 5
        if root_exited:
            process.returncode = 1
        return subprocess.CompletedProcess(command, returncode)

    monkeypatch.setattr(process_module, "os", SimpleNamespace(name="nt"))
    monkeypatch.setattr(process_module, "signal", SimpleNamespace(CTRL_BREAK_EVENT=1))
    monkeypatch.setattr(subprocess, "CREATE_NO_WINDOW", 0, raising=False)
    monkeypatch.setattr(subprocess, "run", taskkill)
    ControlledProcessRunner._terminate_process_group(process)
    assert process.killed is expected_kill
    assert process.waits == [1]


def test_oversized_input_is_rejected_before_process_start(tmp_path):
    with pytest.raises(HubRuntimeError) as captured:
        runner().run([sys.executable, "-c", "raise AssertionError('not reached')"],
            cwd=tmp_path, timeout_seconds=5, cancellation_check=lambda: False,
            input_bytes=b"x" * (MAX_PROCESS_INPUT_BYTES + 1))
    assert captured.value.details["outcome"] == "not_started"
