from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import sys
import time

import pytest

from core.shared import windows_host_command as host
from core.shared.local_llm.windows_process import process_exists
from core.shared.windows_mxc import MxcNotStarted, MxcResultUnknown


pytestmark = pytest.mark.skipif(os.name != "nt", reason="native Windows process contract")


def _run(script, cwd, *, args=(), **overrides):
    return host.run_windows_host_command(
        (str(Path(sys.executable).resolve(strict=True)), "-I", "-S", "-B", "-c", script, *args),
        cwd=cwd,
        **{
            "timeout_ms": 5_000,
            "output_limit": 4_096,
            "is_cancelled": lambda: False,
            "assert_current": lambda: None,
            **overrides,
        },
    )


def test_exact_argv_and_cwd_without_parent_secrets_or_profile(tmp_path, monkeypatch):
    from core.shared.windows_mxc_installation import windows_system_directory

    monkeypatch.setenv("OPENAI_API_KEY", "parent-secret-fixture")
    monkeypatch.setenv("CODEX_HOME", str(tmp_path / "parent-codex-home"))
    monkeypatch.setenv("PATH", str(tmp_path / "ambient-path"))
    args = ("two words", 'literal"quotes', "C:\\a path\\", "", "& | >")

    result = _run(
        "import ctypes, json, os, sys;"
        "print(json.dumps({'argv':sys.argv[1:], 'cwd':os.getcwd(), 'input':sys.stdin.read(),"
        "'parent_key':os.getenv('OPENAI_API_KEY'), 'parent_home':os.getenv('CODEX_HOME'),"
        "'path':os.getenv('PATH'), 'root':os.getenv('SYSTEMROOT'), 'allowed':os.getenv('YICHEN_ALLOWED'),"
        "'admin':bool(ctypes.windll.shell32.IsUserAnAdmin())}));"
        "print('stderr', file=sys.stderr); sys.exit(7)",
        tmp_path,
        args=args,
        environment={"Yichen_Allowed": "explicit", "systemroot": str(tmp_path)},
    )

    assert result.status == "exited"
    assert result.exit_code == 7
    assert not result.output_limited
    assert result.stderr.strip() == "stderr"
    assert json.loads(result.stdout) == {
        "argv": list(args), "cwd": str(tmp_path), "input": "", "parent_key": None,
        "parent_home": None, "path": str(windows_system_directory()),
        "root": str(windows_system_directory().parent), "allowed": "explicit", "admin": False,
    }


def test_private_stdin_is_exact_finite_and_not_in_argv(tmp_path):
    body = ("private stdin \u539f\u6587\r\n".encode("utf-8") * 4000) + b"\x00\xff"
    result = _run(
        "import hashlib,json,sys; raw=sys.stdin.buffer.read();"
        "print(json.dumps([hashlib.sha256(raw).hexdigest(),len(raw),sys.argv[1:]]))",
        tmp_path, input_bytes=body,
    )
    assert result.status == "exited" and result.exit_code == 0
    assert json.loads(result.stdout) == [hashlib.sha256(body).hexdigest(), len(body), []]
    assert list(tmp_path.iterdir()) == []


def test_cancellation_and_authority_loss_before_resume_prove_no_effect(tmp_path):
    marker = tmp_path / "marker"
    script = "import pathlib; pathlib.Path('marker').write_text('launched')"
    checks = []

    class ApprovalRevoked(RuntimeError):
        pass

    def revoked():
        checks.append("rechecked")
        assert not marker.exists()
        raise ApprovalRevoked

    with pytest.raises(MxcNotStarted, match="cancelled_before_dispatch"):
        _run(script, tmp_path, is_cancelled=lambda: True, assert_current=revoked)
    assert checks == []
    with pytest.raises(ApprovalRevoked):
        _run(script, tmp_path, assert_current=revoked)
    assert checks == ["rechecked"]
    assert not marker.exists()


def test_refuses_elevated_parent_and_relative_or_batch_executables(tmp_path, monkeypatch):
    original = host._windows_token_elevated
    monkeypatch.setattr(host, "_windows_token_elevated", lambda: True)
    with pytest.raises(MxcNotStarted, match="host_command_elevation_refused"):
        _run("raise AssertionError('must not run')", tmp_path)
    monkeypatch.setattr(host, "_windows_token_elevated", original)
    for command in (("python.exe",), (str(tmp_path / "launch.cmd"),)):
        with pytest.raises(MxcNotStarted, match="host_command_request_invalid"):
            host.run_windows_host_command(command, cwd=tmp_path, timeout_ms=200, output_limit=64,
                                          is_cancelled=lambda: False, assert_current=lambda: None)


def test_combined_output_cap_stops_a_live_writer(tmp_path):
    result = _run(
        "import sys, time;"
        "sys.stdout.buffer.write(b'O' * 17); sys.stdout.flush();"
        "sys.stderr.buffer.write(b'E' * 1000000); sys.stderr.flush();"
        "time.sleep(10)",
        tmp_path,
        output_limit=1_024,
    )

    assert result.status == "exited" and result.output_limited
    assert len(result.stdout.encode("utf-8")) + len(result.stderr.encode("utf-8")) == 1_024
    assert result.stdout == "O" * 17
    assert result.stderr == "E" * (1_024 - 17)


_START_CHILD = """
from pathlib import Path
import subprocess
import sys
import time

child = subprocess.Popen(
    [sys.executable, '-I', '-S', '-B', '-c', 'import time; time.sleep(15)'],
    stdout=sys.stdout,
    stderr=sys.stderr,
)
print('started', flush=True)
Path('child.tmp').write_text(str(child.pid), encoding='ascii')
Path('child.tmp').replace('child.pid')
if sys.argv[1] != 'exited':
    time.sleep(15)
"""


@pytest.mark.parametrize("outcome", ["exited", "timed_out", "cancelled", "unknown"])
def test_retires_descendants_even_when_they_keep_the_pipes_open(tmp_path, outcome):
    child_pid = tmp_path / "child.pid"

    def may_stop():
        if child_pid.is_file():
            if outcome == "unknown":
                raise OSError("progress pipe failed")
            return outcome == "cancelled"
        return False

    options = {"args": (outcome,), "is_cancelled": may_stop, "timeout_ms": 2_500}
    if outcome == "unknown":
        with pytest.raises(MxcResultUnknown, match="engineering_command_result_unknown"):
            _run(_START_CHILD, tmp_path, **options)
    else:
        result = _run(_START_CHILD, tmp_path, **options)
        assert result.status == outcome
        assert result.stdout.strip() == "started"

    pid = int(child_pid.read_text(encoding="ascii"))
    deadline = time.monotonic() + 1
    while process_exists(pid) and time.monotonic() < deadline:
        time.sleep(0.02)
    assert not process_exists(pid)
