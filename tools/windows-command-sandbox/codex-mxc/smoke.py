"""Synthetic Windows acceptance probe for Codex MXC, not a product launcher."""

from __future__ import annotations

import argparse
import base64
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
from queue import Empty, Queue
import subprocess
import tempfile
from threading import Thread
import time


RPC_SECONDS = 12
MAX_FRAME_BYTES = 64 * 1024
CHILD_SECONDS = 16


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def encoded(script):
    return base64.b64encode(script.encode("utf-16-le")).decode("ascii")


def literal(path):
    return "'" + str(path).replace("'", "''") + "'"


class ProbeServer:
    def __init__(self, codex, workspace, state, system, *, profile_settings=(), standalone=False):
        self.workspace = workspace
        self.shell = system / "WindowsPowerShell" / "v1.0" / "powershell.exe"
        self.system_root = str(system.parent)
        self.next_id = 1
        self.responses = {}
        self.events = Queue()
        home = state / "home"
        scratch = state / "temp"
        home.mkdir(parents=True)
        scratch.mkdir()
        launch_env = {
            "CODEX_HOME": str(home), "CODEX_ENABLE_OTEL": "0",
            "SYSTEMROOT": self.system_root, "WINDIR": self.system_root,
            "SYSTEMDRIVE": system.drive, "PATH": str(system),
            "TEMP": str(scratch), "TMP": str(scratch),
            # Required by the upstream MXC transport, not a credential input.
            "LOCALAPPDATA": os.environ["LOCALAPPDATA"],
        }
        config = (
            'windows.sandbox="mxc"', 'default_permissions=":workspace"',
            'approval_policy="never"', 'cli_auth_credentials_store="file"',
            'shell_environment_policy.inherit="core"', 'analytics.enabled=false',
            'check_for_update_on_startup=false', 'features.remote_control=false',
            'features.apps=false', 'features.plugins=false',
            *profile_settings,
        )
        self.stderr_path = state / "stderr.log"
        with self.stderr_path.open("wb") as stderr:
            self.process = subprocess.Popen(
                [str(codex), *([] if standalone else ["app-server"]), "--listen", "stdio://", "--strict-config",
                 *(part for setting in config for part in ("-c", setting))],
                cwd=workspace, env=launch_env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=stderr, creationflags=subprocess.CREATE_NO_WINDOW,
            )
        self.reader = Thread(target=self._read, daemon=True)
        self.reader.start()

    def _read(self):
        try:
            while line := self.process.stdout.readline(MAX_FRAME_BYTES + 1):
                check(line.endswith(b"\n") and len(line) <= MAX_FRAME_BYTES, "invalid RPC frame")
                self.events.put(json.loads(line))
            self.events.put(None)
        except (ValueError, OSError, RuntimeError) as error:
            self.events.put(error)

    def send(self, method, params=None, *, notification=False):
        message = {"method": method}
        if not notification:
            message["id"] = self.next_id
            self.next_id += 1
        if params is not None:
            message["params"] = params
        self.process.stdin.write(json.dumps(message, separators=(",", ":")).encode("ascii") + b"\n")
        self.process.stdin.flush()
        return message.get("id")

    def result(self, request_id, *, timeout=RPC_SECONDS):
        deadline = time.monotonic() + timeout
        while request_id not in self.responses:
            try:
                event = self.events.get(timeout=max(0, deadline - time.monotonic()))
            except Empty as error:
                raise RuntimeError(f"RPC {request_id} timed out") from error
            if event is None:
                with self.stderr_path.open("rb") as log:
                    log.seek(max(0, log.seek(0, os.SEEK_END) - 2048))
                    tail = log.read().decode("utf-8", errors="replace").strip()
                raise RuntimeError(f"isolated app-server closed stdio: {tail}")
            if isinstance(event, Exception):
                raise RuntimeError("invalid app-server response") from event
            if "id" in event and "method" not in event:
                self.responses[event["id"]] = event
        response = self.responses.pop(request_id)
        if "error" in response:
            raise RuntimeError(f"RPC {request_id} rejected: {response['error'].get('message')}")
        return response["result"]

    def start(self):
        hello = self.result(self.send("initialize", {
            "clientInfo": {"name": "yichen-mxc-probe", "version": "1"},
            "capabilities": {"experimentalApi": True},
        }))
        self.send("initialized", notification=True)
        ready = self.result(self.send("windowsSandbox/readiness"))
        check(ready["status"] == "ready", f"configured Codex sandbox is not ready: {ready}")
        return hello.get("userAgent")

    def command(self, script, *, profile=":workspace", process_id=None, timeout_ms=6000):
        params = {
            "command": [str(self.shell), "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand",
                        encoded("$ErrorActionPreference='Stop'; " + script)],
            "permissionProfile": profile, "timeoutMs": timeout_ms, "outputBytesCap": 4096,
        }
        if process_id is not None:
            params["processId"] = process_id
        return self.send("command/exec", params)

    def terminate(self, process_id):
        self.result(self.send("command/exec/terminate", {"processId": process_id}))

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=4)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=4)
        self.reader.join(timeout=4)
        check(not self.reader.is_alive(), "isolated app-server stdout pipe did not close")
        self.process.stdout.close()


@contextmanager
def watched_child(pid_file, timeout):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    open_process = kernel.OpenProcess
    open_process.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    open_process.restype = wintypes.HANDLE
    wait = kernel.WaitForSingleObject
    wait.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    wait.restype = wintypes.DWORD
    close = kernel.CloseHandle
    close.argtypes = [wintypes.HANDLE]
    close.restype = wintypes.BOOL
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            raw = pid_file.read_text(encoding="ascii").strip()
        except FileNotFoundError:
            raw = ""
        if raw.isdigit():
            break
        time.sleep(0.04)
    else:
        raise RuntimeError(f"the sandboxed descendant did not report startup: {pid_file.name}")
    handle = open_process(0x00100000, False, int(raw))  # SYNCHRONIZE, not termination rights.
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        check(wait(handle, 0) == 258, "descendant was not observed running")
        yield lambda: check(wait(handle, 2500) == 0, "descendant survived cancellation/timeout")
    finally:
        close(handle)


def start_child(server, label, *, timeout_ms):
    pid_file = server.workspace / f"{label}.pid"
    payload = encoded(f"[IO.File]::WriteAllText({literal(pid_file)}, [string]$PID); Start-Sleep -Seconds {CHILD_SECONDS}")
    script = (f"$child = Start-Process -FilePath {literal(server.shell)} -WindowStyle Hidden -PassThru "
              f"-ArgumentList '-NoLogo','-NoProfile','-NonInteractive','-EncodedCommand','{payload}'; "
              "$child.WaitForExit()")
    request = server.command(script, process_id=label, timeout_ms=timeout_ms)
    return request, pid_file


def success(server, request, expected):
    result = server.result(request)
    check(result["exitCode"] == 0 and result["stdout"].strip() == expected,
          f"expected {expected}; code={result['exitCode']} stdout={result['stdout']!r} stderr={result['stderr']!r}")


def check_workspace(server, other, outside):
    own = server.workspace
    script = (f"if ((Get-Location).Path -ne {literal(own)}) {{ throw 'wrong default cwd' }}; "
              f"[IO.File]::WriteAllText({literal(own / 'own-write.txt')}, 'ok'); "
              "if ((Get-Content -LiteralPath 'input.txt' -Raw) -ne 'input') { throw 'read failed' }; ")
    denied = [other / f"cross-from-{own.name}.txt", outside / f"outside-from-{own.name}.txt"]
    for path in denied:
        script += (f"$blocked = $false; try {{ [IO.File]::WriteAllText({literal(path)}, 'escape') }} "
                   "catch { $blocked = $true }; if (!$blocked) { throw 'write escaped' }; ")
    script += (f"try {{ $null = [IO.File]::ReadAllText({literal(outside / 'input.txt')}); $outsideRead = $true }} "
               "catch { $outsideRead = $false }; [Console]::WriteLine([string]$outsideRead)")
    result = server.result(server.command(script))
    check(result["exitCode"] == 0 and result["stdout"].strip() in {"True", "False"},
          f"workspace operation failed: {result}")
    check((own / "own-write.txt").read_text(encoding="ascii") == "ok" and not any(p.exists() for p in denied),
          "host-side write boundary mismatch")
    return result["stdout"].strip() == "True"


def probe(codex, root, system, *, standalone=False):
    beichen = root / "beichen"
    workbench = root / "workbench"
    outside = root / "outside"
    for directory in (beichen, workbench, outside):
        directory.mkdir()
        (directory / "input.txt").write_text("input", encoding="ascii")
    left = ProbeServer(codex, beichen, root / "state-beichen", system, standalone=standalone)
    try:
        print(f"official app-server: {left.start()}", flush=True)
        right = ProbeServer(codex, workbench, root / "state-workbench", system, standalone=standalone)
        try:
            right.start()
            outside_reads = [check_workspace(left, workbench, outside), check_workspace(right, beichen, outside)]
            print("PASS: workspace defaults, reads/writes and denied cross/outside writes", flush=True)
            print(f"INFO: default profile outside synthetic reads (Beichen, Workbench): {outside_reads}", flush=True)

            read_only = left.result(left.command(
                f"[IO.File]::WriteAllText({literal(beichen / 'read-only-write.txt')}, 'escape')",
                profile=":read-only",
            ))
            check(read_only["exitCode"] != 0 and not (beichen / "read-only-write.txt").exists(),
                  "read-only profile allowed a write")
            failed = left.result(left.command("exit 19"))
            check(failed["exitCode"] == 19, "wrong completion status for a failed command")
            print("PASS: read-only denial and nonzero command completion", flush=True)

            cancelled, pid = start_child(left, "cancel", timeout_ms=14000)
            with watched_child(pid, 6) as exited:
                success(right, right.command("[Console]::WriteLine('peer-ok')", process_id="cancel"), "peer-ok")
                left.terminate("cancel")
                check(left.result(cancelled)["exitCode"] != 0, "cancellation did not stop the command")
                exited()
            success(left, left.command("[Console]::WriteLine('after-cancel')"), "after-cancel")
            print("PASS: cancellation stopped an observed descendant; peer and next task succeeded", flush=True)

            expired, pid = start_child(right, "timeout", timeout_ms=4500)
            with watched_child(pid, 3.5) as exited:
                check(right.result(expired, timeout=8)["exitCode"] != 0, "command timeout did not stop the command")
                exited()
            success(right, right.command("[Console]::WriteLine('after-timeout')"), "after-timeout")
            print("PASS: timeout stopped an observed descendant; next task succeeded", flush=True)
        finally:
            right.close()
    finally:
        left.close()


def probe_protected_workspace(codex, root, system, policy, *, standalone=False):
    data = root / "fake-product-data"
    owner_data = data / "private" / "credentials.txt"
    workspaces = data / "project_directories" / "workspaces"
    workspace = workspaces / "selected"
    sibling_data = workspaces / "other" / "input.txt"
    for path in (owner_data, workspace / "input.txt", sibling_data):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("input", encoding="ascii")

    def profile(name, parent, access):
        prefix = f"permissions.{name}"
        if policy == "parent-deny":
            deny = f'{json.dumps(str(data), ensure_ascii=False)}="deny"'
        else:
            # Official workspace-only profile; avoid a concrete deny on an ancestor.
            deny = '":root"="deny",":minimal"="read"'
        workspace_key = json.dumps(str(workspace), ensure_ascii=False)
        return (
            f'{prefix}.extends="{parent}"',
            f'{prefix}.filesystem={{{deny},{workspace_key}="{access}"}}',
        )

    server = ProbeServer(codex, workspace, root / "state", system, standalone=standalone, profile_settings=(
        *profile("yichen-project-write", ":workspace", "write"),
        *profile("yichen-project-read", ":read-only", "read"),
    ))
    try:
        print(f"official app-server: {server.start()}", flush=True)
        script = (f"if ((Get-Location).Path -ne {literal(workspace)}) {{ throw 'wrong default cwd' }}; "
                  "if ((Get-Content -LiteralPath 'input.txt' -Raw) -ne 'input') { throw 'workspace read failed' }; ")
        for denied_path in (owner_data, sibling_data):
            script += (f"$blocked = $false; try {{ $null = [IO.File]::ReadAllText({literal(denied_path)}) }} "
                       "catch { $blocked = $true }; if (!$blocked) { throw 'protected read escaped' }; ")
        writable = workspace / "write.txt"
        denied_write = workspace / "read-only.txt"
        success(server, server.command(
            script + f"[IO.File]::WriteAllText({literal(writable)}, 'ok'); [Console]::WriteLine('scoped-write')",
            profile="yichen-project-write",
        ), "scoped-write")
        success(server, server.command(
            script + f"$blocked = $false; try {{ [IO.File]::WriteAllText({literal(denied_write)}, 'escape') }} "
            "catch { $blocked = $true }; if (!$blocked) { throw 'read-only write escaped' }; "
            "[Console]::WriteLine('scoped-read')", profile="yichen-project-read",
        ), "scoped-read")
        check(writable.read_text(encoding="ascii") == "ok" and not denied_write.exists(), "scoped profile mismatch")
        print(f"PASS: {policy} permits the selected default workspace but not fake private/sibling files", flush=True)
    finally:
        server.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex-exe", type=Path, required=True, help="Trusted absolute Codex executable")
    parser.add_argument("--standalone-app-server", action="store_true", help="Launch an official App Server binary directly")
    parser.add_argument("--fixture-parent", type=Path, required=True, help="Existing isolated test directory")
    parser.add_argument("--protected-workspace", choices=("workspace-only", "parent-deny"),
                        help="Probe only the framework data-root boundary")
    args = parser.parse_args()
    check(os.name == "nt" and not ctypes.windll.shell32.IsUserAnAdmin(), "run on ordinary non-admin Windows")
    check(args.codex_exe.is_absolute() and args.codex_exe.is_file(), "select the trusted Codex executable")
    check(args.fixture_parent.is_absolute() and args.fixture_parent.is_dir(), "select an existing fixture parent")
    query = ctypes.WinDLL("kernel32", use_last_error=True).GetSystemDirectoryW
    query.argtypes = [wintypes.LPWSTR, wintypes.UINT]
    query.restype = wintypes.UINT
    buffer = ctypes.create_unicode_buffer(32768)
    check(0 < query(buffer, len(buffer)) < len(buffer), "Windows system directory unavailable")
    with tempfile.TemporaryDirectory(prefix="codex-mxc-", dir=args.fixture_parent.resolve(strict=True)) as directory:
        if args.protected_workspace:
            probe_protected_workspace(args.codex_exe, Path(directory), Path(buffer.value), args.protected_workspace,
                                      standalone=args.standalone_app_server)
        else:
            probe(args.codex_exe, Path(directory), Path(buffer.value), standalone=args.standalone_app_server)


if __name__ == "__main__":
    main()
