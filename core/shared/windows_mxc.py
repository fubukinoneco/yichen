"""Private transport for one approved command on the upstream Windows MXC backend."""

from __future__ import annotations

import asyncio
from contextlib import contextmanager, suppress
from dataclasses import dataclass
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from typing import Callable, Literal, Mapping, Sequence
from uuid import uuid4

from .windows_mxc_paths import comparison_path, pinned_directory


_MAX_REQUEST_BYTES = 256 * 1024
_MAX_OUTPUT_BYTES = 512 * 1024
_MAX_RESPONSE_BYTES = 8 * 1024 * 1024
_STARTUP_SECONDS = 5.0
_STOP_SECONDS = 4.0
_POLL_SECONDS = 0.05


class MxcNotStarted(RuntimeError):
    """The user command was not sent; its effects cannot have occurred."""


class MxcResultUnknown(RuntimeError):
    """The command may have run. The caller must not replay it."""


class _TransportError(RuntimeError):
    pass


@dataclass(frozen=True, slots=True)
class MxcScope:
    workspace: Path
    cwd: Path
    access: Literal["read", "write"]
    protected_roots: tuple[Path, ...]
    denied_paths: tuple[Path, ...] = ()
    read_only_tools: Path | None = None
    powershell_tools: Path | None = None


@dataclass(frozen=True, slots=True)
class MxcResult:
    status: Literal["exited", "cancelled", "timed_out"]
    exit_code: int
    stdout: str
    stderr: str
    duration_seconds: float
    output_limited: bool = False


def _overlap(first: Path, second: Path) -> bool:
    first, second = comparison_path(first), comparison_path(second)
    return first.is_relative_to(second) or second.is_relative_to(first)


def _toml_string(value: str | Path) -> str:
    # TOML basic string syntax for an absolute local Windows path.
    return json.dumps(str(value), ensure_ascii=False)


def _profile_config(scope: MxcScope, protected: tuple[Path, ...], runtime_appdata: Path) -> str:
    private_terminal = scope.powershell_tools is not None
    parent = ":workspace" if not private_terminal and scope.access == "write" else ":read-only"
    rules = [f'{_toml_string(path)} = "deny"' for path in dict.fromkeys(protected + scope.denied_paths)]
    if private_terminal:
        rules[:0] = ['":root" = "deny"', '":minimal" = "read"']
    # The SDK creates its native TEMP under this command's LOCALAPPDATA. Keep
    # that writable (also in read mode), but never grant the App Server's TEMP.
    rules += ['":tmpdir" = "deny"', f'{_toml_string(runtime_appdata)} = "write"']
    if private_terminal or scope.access == "read":
        rules.append(f'{_toml_string(scope.workspace)} = "{scope.access}"')
    for tools in (scope.read_only_tools, scope.powershell_tools):
        if tools is not None:
            rules.append(f'{_toml_string(tools)} = "read"')
    filesystem = "\n".join(rules)
    network = "[permissions.yichen-command.network]\nenabled = false\n" if private_terminal else ""
    project_modes = "\n".join(
        f'[projects.{_toml_string(path)}]\ntrust_level = "untrusted"'
        for path in dict.fromkeys((scope.workspace, scope.cwd))
    )
    return f'''default_permissions = "yichen-command"
approval_policy = "never"
cli_auth_credentials_store = "file"
check_for_update_on_startup = false

[windows]
sandbox = "mxc"

[analytics]
enabled = false

[features]
remote_control = false
apps = false
plugins = false

[shell_environment_policy]
inherit = "core"

[permissions.yichen-command]
extends = "{parent}"

[permissions.yichen-command.workspace_roots]
{_toml_string(scope.workspace)} = true

[permissions.yichen-command.filesystem]
{filesystem}

{network}
{project_modes}
'''


def _frame(method, params=None, *, request_id=None) -> bytes:
    message = {"method": method}
    if request_id is not None:
        message["id"] = request_id
    if params is not None:
        message["params"] = params
    encoded = json.dumps(message, separators=(",", ":"), allow_nan=False).encode("ascii") + b"\n"
    if len(encoded) > _MAX_REQUEST_BYTES:
        raise MxcNotStarted("sandbox_request_too_large")
    return encoded


async def _send(process, frame: bytes, deadline: float):
    process.stdin.write(frame)
    await asyncio.wait_for(process.stdin.drain(), max(deadline - time.monotonic(), 0))


async def _read_response(process) -> dict:
    while True:
        line = await process.stdout.readline()
        if not line.endswith(b"\n"):
            raise _TransportError("sandbox_worker_disconnected")
        try:
            response = json.loads(line)
        except (ValueError, RecursionError) as error:
            raise _TransportError("sandbox_response_invalid") from error
        if isinstance(response, dict) and type(response.get("id")) is int and "method" not in response:
            return response
        if not isinstance(response, dict) or "id" in response or type(response.get("method")) is not str:
            raise _TransportError("sandbox_response_invalid")


async def _startup_reply(process, request_id, deadline, is_cancelled):
    pending = asyncio.create_task(_read_response(process))
    try:
        while True:
            if is_cancelled():
                raise MxcNotStarted("cancelled_before_dispatch")
            left = deadline - time.monotonic()
            if left <= 0:
                raise MxcNotStarted("sandbox_startup_timeout")
            done, _ = await asyncio.wait((pending,), timeout=min(_POLL_SECONDS, left))
            if done:
                reply = pending.result()
                if (reply["id"] != request_id or "error" in reply or type(reply.get("result")) is not dict):
                    raise MxcNotStarted("sandbox_startup_rejected")
                return reply["result"]
    finally:
        pending.cancel()
        with suppress(asyncio.CancelledError):
            await pending


def _command_result(result, status, started, output_limit):
    if (type(result) is not dict or type(result.get("exitCode")) is not int
            or type(result.get("stdout")) is not str or type(result.get("stderr")) is not str):
        raise _TransportError("sandbox_command_reply_invalid")
    stdout, stderr = (result[name].encode("utf-8") for name in ("stdout", "stderr"))
    # App Server caps each stream separately; Yichen exposes a combined cap.
    limited = len(stdout) + len(stderr) > output_limit
    out = stdout[:output_limit]
    err = stderr[:max(0, output_limit - len(out))]
    return MxcResult(status, result["exitCode"], out.decode("utf-8", errors="ignore"),
                     err.decode("utf-8", errors="ignore"), time.monotonic() - started, limited)


async def _await_command(process, process_id, started, timeout_ms, output_limit, is_cancelled):
    deadline = started + timeout_ms / 1000
    status = "exited"
    pending = asyncio.create_task(_read_response(process))
    try:
        while True:
            if not pending.done() and status == "exited":
                if is_cancelled():
                    status = "cancelled"
                elif time.monotonic() >= deadline:
                    status = "timed_out"
                if status != "exited":
                    deadline = time.monotonic() + _STOP_SECONDS
                    await _send(process, _frame("command/exec/terminate", {"processId": process_id}, request_id=4), deadline)
            remaining = deadline - time.monotonic()
            if remaining <= 0 and status != "exited" and not pending.done():
                raise _TransportError("sandbox_stop_unconfirmed")
            done, _ = await asyncio.wait((pending,), timeout=min(_POLL_SECONDS, max(0, remaining)))
            if not done:
                continue
            reply = pending.result()
            if reply["id"] == 3:
                if "error" in reply:
                    raise _TransportError("sandbox_command_rejected_after_dispatch")
                return _command_result(reply.get("result"), status, started, output_limit)
            if reply["id"] != 4 or status == "exited":
                raise _TransportError("sandbox_command_reply_unmatched")
            # A terminate response (including no-active-process races) never proves completion.
            pending = asyncio.create_task(_read_response(process))
    finally:
        pending.cancel()
        with suppress(asyncio.CancelledError):
            await pending


async def _retire(process) -> bool:
    async def drain_stdout():
        while await process.stdout.read(8192):
            pass

    process.stdin.close()
    drained = asyncio.create_task(drain_stdout())
    exited = asyncio.create_task(process.wait())
    try:
        _, pending = await asyncio.wait((drained, exited), timeout=_STOP_SECONDS)
        if pending or process.returncode is None:
            if process.returncode is None:
                with suppress(ProcessLookupError):
                    process.kill()
            if pending:
                _, pending = await asyncio.wait(pending, timeout=_STOP_SECONDS)
        return (not pending and process.returncode is not None
                and drained.exception() is None and exited.exception() is None)
    finally:
        for task in (drained, exited):
            task.cancel()
        await asyncio.gather(drained, exited, return_exceptions=True)


@contextmanager
def _worker_directories(owner: Path):
    with (pinned_directory(owner), tempfile.TemporaryDirectory(prefix="mxs-", dir=owner) as directory):
        state = Path(directory)
        with pinned_directory(state) as verify:
            scratch, runtime_appdata = state / "t", state / "l"
            scratch.mkdir()
            runtime_appdata.mkdir()
            yield state, scratch, runtime_appdata, verify


class WindowsMxc:
    """A host-owned binary and workspace grant, with one fresh stdio connection per effect.

    The caller must pin the verified packaged executable and current workspace
    identity. There is deliberately no discovery from PATH or backend fallback.
    """

    def __init__(self, executable: Path, *, system_directory: Path, state_parent: Path):
        self.executable = executable
        self.system = system_directory
        self.state_parent = state_parent

    def _check(self, scope, argv, timeout_ms, output_limit):
        protected = tuple(dict.fromkeys((*scope.protected_roots, self.executable.parent, self.state_parent)))
        dirs = (scope.workspace, scope.cwd, self.state_parent, self.system)
        if (os.name != "nt" or not self.executable.is_absolute() or not self.executable.is_file()
                or any(not path.is_absolute() or not path.is_dir() for path in dirs)):
            raise MxcNotStarted("sandbox_runtime_unavailable")
        cwd, workspace = comparison_path(scope.cwd), comparison_path(scope.workspace)
        if (scope.access not in {"read", "write"} or not cwd.is_relative_to(workspace)
                or scope.workspace.parent == scope.workspace
                or any(_overlap(path, scope.workspace) for path in protected)
                or any(not path.is_absolute() or not path.parent.is_dir() for path in protected + scope.denied_paths)
                or any(cwd.is_relative_to(comparison_path(path)) for path in scope.denied_paths)):
            raise MxcNotStarted("sandbox_workspace_conflicts_with_protected_path")
        tool_roots = tuple(path for path in (scope.read_only_tools, scope.powershell_tools) if path is not None)
        for index, tools in enumerate(tool_roots):
            if (not tools.is_absolute() or not tools.is_dir()
                    or any(_overlap(tools, path) for path in (scope.workspace, self.system, *protected,
                                                              *scope.denied_paths, *tool_roots[:index]))):
                raise MxcNotStarted("sandbox_base_tools_path_conflict")
        if (not argv or any(type(item) is not str or "\x00" in item for item in argv) or not Path(argv[0]).is_absolute()
                or type(timeout_ms) is not int or not 1 <= timeout_ms <= 600_000
                or type(output_limit) is not int or not 1 <= output_limit <= _MAX_OUTPUT_BYTES):
            raise MxcNotStarted("sandbox_request_invalid")
        if any(comparison_path(argv[0]).is_relative_to(comparison_path(path)) for path in protected + scope.denied_paths):
            raise MxcNotStarted("sandbox_tool_runtime_protected")
        return protected

    async def _spawn(self, cwd, state, scratch, runtime_appdata):
        return await asyncio.create_subprocess_exec(
            str(self.executable), "--listen", "stdio://", "--strict-config",
            executable=str(self.executable), cwd=cwd,
            stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.DEVNULL, limit=_MAX_RESPONSE_BYTES,
            creationflags=subprocess.CREATE_NO_WINDOW,
            env={"CODEX_HOME": str(state), "CODEX_ENABLE_OTEL": "0",
                 "SYSTEMROOT": str(self.system.parent), "WINDIR": str(self.system.parent),
                 "SYSTEMDRIVE": self.system.drive, "LOCALAPPDATA": str(runtime_appdata),
                 "PATH": str(self.system), "TEMP": str(scratch), "TMP": str(scratch)},
        )

    async def execute(self, scope: MxcScope, argv: Sequence[str], *, timeout_ms: int, output_limit: int,
                      assert_current: Callable[[], None], is_cancelled: Callable[[], bool],
                      environment: Mapping[str, str] | None = None) -> MxcResult:
        protected = self._check(scope, argv, timeout_ms, output_limit)
        if is_cancelled():
            raise MxcNotStarted("cancelled_before_dispatch")
        process_id = uuid4().hex
        params = {"command": list(argv), "cwd": str(scope.cwd), "processId": process_id,
                  "permissionProfile": "yichen-command", "outputBytesCap": output_limit + 1,
                  "timeoutMs": timeout_ms + int(_STOP_SECONDS * 1000)}
        if environment is not None:
            params["env"] = dict(environment)
        command = _frame("command/exec", params, request_id=3)
        issued = False
        try:
            with _worker_directories(self.state_parent) as (state, scratch, runtime_appdata, verify):
                (state / "config.toml").write_text(_profile_config(scope, protected, runtime_appdata), encoding="utf-8")
                process = await asyncio.wait_for(self._spawn(scope.workspace, state, scratch, runtime_appdata), _STARTUP_SECONDS)
                try:
                    start_deadline = time.monotonic() + _STARTUP_SECONDS
                    await _send(process, _frame("initialize", {
                        "clientInfo": {"name": "yichen-command", "version": "1"},
                        "capabilities": {"experimentalApi": True},
                    }, request_id=1), start_deadline)
                    await _startup_reply(process, 1, start_deadline, is_cancelled)
                    await _send(process, _frame("initialized"), start_deadline)
                    await _send(process, _frame("windowsSandbox/readiness", request_id=2), start_deadline)
                    ready = await _startup_reply(process, 2, start_deadline, is_cancelled)
                    if ready.get("status") != "ready":
                        raise MxcNotStarted("sandbox_mxc_not_ready")
                    assert_current()
                    verify()
                    if is_cancelled():
                        raise MxcNotStarted("cancelled_before_dispatch")
                    started = time.monotonic()
                    # After writing any part of this frame, transport loss does not prove no writes.
                    issued = True
                    await _send(process, command, started + _STOP_SECONDS)
                    result = await _await_command(process, process_id, started, timeout_ms, output_limit, is_cancelled)
                finally:
                    if not await _retire(process):
                        raise _TransportError("sandbox_worker_retirement_unconfirmed")
        except (OSError, TimeoutError, ValueError, _TransportError) as error:
            if issued:
                raise MxcResultUnknown("engineering_command_result_unknown") from error
            raise MxcNotStarted("sandbox_worker_unavailable") from error
        return result
