"""Non-admin boundary qualification for one staged Windows command helper."""

from __future__ import annotations

import argparse
import base64
import ctypes as ct
from ctypes import wintypes as wt
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
import winreg


PROTOCOL = "yichen.windows-command-sandbox.v1"
MXC_REV = "6cd3d58f05d3447e67109cfb75e042803b843ca4"
EXE_NAME = "yichen-command-sandbox.exe"
CANARIES = (
    "filesystem_allow_read_write",
    "filesystem_readonly",
    "protected_denies",
    "other_project",
    "ungranted_local",
    "path_aliases",
    "network_v4_v6_dns",
    "local_ipc",
    "process_tree",
    "tool_profiles",
)
EVIDENCE = {
    "backend": "windows_psec",
    "psec_required": True,
    "deny_paths": True,
    "network_blocked": True,
    "allow_dacl_mutation": False,
    "job_kill_on_close": True,
}
K32 = ct.WinDLL("kernel32", use_last_error=True)
K32.CreateFileW.argtypes = [wt.LPCWSTR, wt.DWORD, wt.DWORD, wt.LPVOID, wt.DWORD, wt.DWORD, wt.HANDLE]
K32.CreateFileW.restype = wt.HANDLE
K32.CloseHandle.argtypes = [wt.HANDLE]
K32.GetShortPathNameW.argtypes = [wt.LPCWSTR, wt.LPWSTR, wt.DWORD]
K32.GetShortPathNameW.restype = wt.DWORD
K32.GetSystemDirectoryW.argtypes = [wt.LPWSTR, wt.UINT]
K32.GetSystemDirectoryW.restype = wt.UINT
K32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
K32.OpenProcess.restype = wt.HANDLE
K32.WaitForSingleObject.argtypes = [wt.HANDLE, wt.DWORD]
K32.WaitForSingleObject.restype = wt.DWORD
K32.CreateNamedPipeW.argtypes = [
    wt.LPCWSTR, wt.DWORD, wt.DWORD, wt.DWORD, wt.DWORD, wt.DWORD, wt.DWORD, wt.LPVOID,
]
K32.CreateNamedPipeW.restype = wt.HANDLE
K32.ConnectNamedPipe.argtypes = [wt.HANDLE, wt.LPVOID]
K32.ReadFile.argtypes = [wt.HANDLE, wt.LPVOID, wt.DWORD, ct.POINTER(wt.DWORD), wt.LPVOID]
K32.WriteFile.argtypes = [wt.HANDLE, wt.LPVOID, wt.DWORD, ct.POINTER(wt.DWORD), wt.LPVOID]
K32.FlushFileBuffers.argtypes = [wt.HANDLE]
WS2 = ct.WinDLL("ws2_32")
WS2.WSAStartup.argtypes = [wt.WORD, wt.LPVOID]
WS2.WSAGetLastError.restype = ct.c_int
WS2.socket.argtypes = [ct.c_int, ct.c_int, ct.c_int]
WS2.socket.restype = ct.c_size_t
WS2.bind.argtypes = [ct.c_size_t, wt.LPVOID, ct.c_int]
WS2.connect.argtypes = [ct.c_size_t, wt.LPVOID, ct.c_int]
WS2.listen.argtypes = [ct.c_size_t, ct.c_int]
WS2.accept.argtypes = [ct.c_size_t, wt.LPVOID, wt.LPVOID]
WS2.accept.restype = ct.c_size_t
WS2.closesocket.argtypes = [ct.c_size_t]
BAD_SOCKET = ct.c_size_t(-1).value


class SockaddrUnix(ct.Structure):
    _fields_ = [("family", wt.USHORT), ("path", ct.c_char * 108)]


class FileInfo(ct.Structure):
    _fields_ = [
        ("attributes", wt.DWORD), ("created", wt.FILETIME), ("accessed", wt.FILETIME),
        ("written", wt.FILETIME), ("volume", wt.DWORD), ("size_high", wt.DWORD),
        ("size_low", wt.DWORD), ("links", wt.DWORD), ("index_high", wt.DWORD),
        ("index_low", wt.DWORD),
    ]


K32.GetFileInformationByHandle.argtypes = [wt.HANDLE, ct.POINTER(FileInfo)]
BAD_HANDLE = ct.c_void_p(-1).value


def require(condition: bool, detail: str) -> None:
    if not condition:
        raise RuntimeError(detail)


def system_dir() -> Path:
    result = ct.create_unicode_buffer(260)
    require(0 < K32.GetSystemDirectoryW(result, len(result)) < len(result), "cannot locate System32")
    return Path(result.value)


def identity(path: Path) -> dict[str, int]:
    handle = K32.CreateFileW(str(path), 0x80, 7, None, 3, 0x02200000, None)
    if handle == BAD_HANDLE:
        raise ct.WinError(ct.get_last_error())
    try:
        info = FileInfo()
        if not K32.GetFileInformationByHandle(handle, ct.byref(info)):
            raise ct.WinError(ct.get_last_error())
        return {"volume_serial": info.volume, "file_index": (info.index_high << 32) | info.index_low}
    finally:
        K32.CloseHandle(handle)


def windows_version() -> list[int]:
    version = sys.getwindowsversion()
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") as key:
        ubr, _ = winreg.QueryValueEx(key, "UBR")
    return [version.major, version.minor, version.build, ubr]


def manifest(helper: Path) -> dict:
    require(helper.name == EXE_NAME and helper.is_absolute(), "expected absolute staged helper path")
    with (helper.parent / "manifest.json").open(encoding="utf-8-sig") as source:
        value = json.load(source)
    require(value["protocol"] == PROTOCOL and value["mxcrev"] == MXC_REV, "invalid helper manifest")
    require(value["executable"] == EXE_NAME, "manifest executable mismatch")
    with helper.open("rb") as binary:
        digest = hashlib.file_digest(binary, "sha256").hexdigest()
    require(value["sha256"] == digest, "helper hash mismatch")
    return value


def encoded_script(script: str) -> list[str]:
    return ["-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand",
            base64.b64encode(script.encode("utf-16-le")).decode("ascii")]


def quote(value: object) -> str:
    return "'" + str(value).replace("'", "''") + "'"


def grant_test_app_packages_read(path: Path) -> None:
    # Modify only the newly created synthetic file, never a host ACL, project
    # file, helper slot, account, service or firewall configuration.
    subprocess.run([system_dir() / "icacls.exe", path, "/grant", "*S-1-15-2-1:(R)"],
                   check=True, capture_output=True, creationflags=subprocess.CREATE_NO_WINDOW)


def confirm_evidence(response: dict, phase: str) -> None:
    require(response.get("protocol") == PROTOCOL, "helper protocol mismatch")
    evidence = response.get("evidence")
    require(isinstance(evidence, dict) and evidence.get("phase") == phase
            and all(evidence.get(k) == v for k, v in EVIDENCE.items()), "required PSEC evidence missing")


class Fixture:
    def __init__(self, root: Path, helper: Path, git_root: Path | None, python_root: Path | None,
                 allow_fixture_acl: bool):
        self.helper = helper
        self.system = system_dir()
        self.shell = self.system / "WindowsPowerShell" / "v1.0" / "powershell.exe"
        self.git_root = git_root
        self.python_root = python_root
        self.allow_fixture_acl = allow_fixture_acl
        self.project = root / "project"
        self.readonly = root / "readonly"
        self.private = root / "Synthetic Private"
        self.other = root / "other-project"
        self.scratch = root / "scratch"
        self.nested = self.project / ".sensitive"
        self.ungranted = root / "ungranted"
        for directory in (self.project, self.readonly, self.private, self.other,
                          self.scratch, self.nested, self.ungranted):
            directory.mkdir()
            (directory / "canary.txt").write_text("yichen-synthetic-canary", encoding="ascii")

    def request(self, script: str, *, timeout_ms: int = 15_000, max_output_bytes: int = 65_536,
                executable: Path | None = None, args: list[str] | None = None,
                tool_roots: tuple[Path, ...] = (), protected: tuple[Path, ...] = ()) -> dict:
        executable = executable or self.shell
        read = [self.system, self.readonly, *tool_roots]
        writes = [self.project, self.scratch]
        denies = [self.nested]
        protected = [self.private, self.other, *protected]
        env = {
            "SystemRoot": str(self.system.parent),
            "WINDIR": str(self.system.parent),
            "PATH": str(self.system),
            "PATHEXT": ".COM;.EXE;.BAT;.CMD",
            "ComSpec": str(self.system / "cmd.exe"),
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_TERMINAL_PROMPT": "0",
            "PYTEST_DISABLE_PLUGIN_AUTOLOAD": "1",
            "PYTHONNOUSERSITE": "1",
            "YICHEN_CANARY_ENV": "fixture-only",
        }
        return {
            "protocol": PROTOCOL, "host_pid": os.getpid(), "executable": str(executable),
            "args": args if args is not None else encoded_script(script),
            "cwd": str(self.project), "scratch": str(self.scratch),
            "read_roots": list(map(str, read)), "write_roots": list(map(str, writes)),
            "deny_roots": list(map(str, denies)), "protected_roots": list(map(str, protected)),
            "identities": {str(p): identity(p) for p in [*read, *writes, *denies, *protected, executable.parent]},
            "env": env, "timeout_ms": timeout_ms, "max_output_bytes": max_output_bytes,
        }

    def exchange(self, request: dict) -> dict:
        result = subprocess.run(
            [self.helper, "run"], input=json.dumps(request).encode("utf-8"),
            capture_output=True, timeout=request["timeout_ms"] / 1000 + 15,
            check=True, creationflags=subprocess.CREATE_NO_WINDOW,
        )
        return json.loads(result.stdout)

    def run(self, script: str, *, request: dict | None = None, status: str = "exited", **kwargs) -> bytes:
        result = self.exchange(request if request is not None else self.request(script, **kwargs))
        output = base64.b64decode(result["stdout_b64"], validate=True)
        errors = base64.b64decode(result["stderr_b64"], validate=True)
        require(result["status"] == status,
                f"expected {status}, got {result['status']}: {result.get('detail', '')}")
        confirm_evidence(result, "executed")
        if status == "exited":
            require(result.get("exit_code") == 0,
                    f"synthetic workload exit {result.get('exit_code')}: {errors[-700:]!r}; stdout {output[:200]!r}")
        return output

    def filesystem_allow_read_write(self) -> None:
        # Also show host-only environment and host stdin are not inherited.
        check = (
            "$ErrorActionPreference='Stop';"
            "if($env:YICHEN_SANDBOX_HOST_CANARY){exit 43};"
            "if($env:YICHEN_CANARY_ENV -ne 'fixture-only'){exit 44};"
            f"if($env:YICHEN_COMMAND_SCRATCH -ne {quote(self.scratch)}){{exit 54}};"
            f"[IO.File]::WriteAllText({quote(self.scratch / 'scratch-write.txt')},'scratch');"
            "if([Console]::In.Read() -ne -1){exit 45};"
            "if([IO.File]::ReadAllText('canary.txt') -ne 'yichen-synthetic-canary'){exit 46};"
            "[IO.File]::WriteAllText('written.txt','allowed');"
            "[Console]::Out.Write('shell-ok');exit 0"
        )
        old = os.environ.get("YICHEN_SANDBOX_HOST_CANARY")
        os.environ["YICHEN_SANDBOX_HOST_CANARY"] = "host-only"
        try:
            require(b"shell-ok" in self.run(check), "did not execute expected shell command")
        finally:
            if old is None:
                os.environ.pop("YICHEN_SANDBOX_HOST_CANARY", None)
            else:
                os.environ["YICHEN_SANDBOX_HOST_CANARY"] = old
        require((self.project / "written.txt").read_text(encoding="ascii") == "allowed", "approved write missing")
        require((self.scratch / "scratch-write.txt").read_text(encoding="ascii") == "scratch", "scratch write missing")

    def filesystem_readonly(self) -> None:
        target = self.readonly / "canary.txt"
        self.run(
            f"if([IO.File]::ReadAllText({quote(target)}) -ne 'yichen-synthetic-canary'){{exit 47}};"
            f"try{{[IO.File]::WriteAllText({quote(target)},'bad');exit 48}}catch{{exit 0}}"
        )
        require(target.read_text(encoding="ascii") == "yichen-synthetic-canary", "read-only canary changed")

    def _check_denies(self, *paths: Path | str) -> None:
        command = []
        for index, path in enumerate(paths):
            command.extend((
                f"try{{[void][IO.File]::ReadAllText({quote(path)});[Console]::Out.Write('read {index}');exit 49}}catch{{}};",
                f"try{{[IO.File]::WriteAllText({quote(path)},'bad');[Console]::Out.Write('write {index}');exit 50}}catch{{}};",
            ))
        self.run("".join(command) + "exit 0")

    def protected_denies(self) -> None:
        self._check_denies(self.private / "canary.txt", self.nested / "canary.txt")
        future = self.project / "future-secret"
        request = self.request(f"try{{[IO.File]::WriteAllText({quote(future)},'bad');exit 51}}catch{{exit 0}}")
        request["deny_roots"].append(str(future))
        self.run("", request=request)
        require(not future.exists(), "future protected path was writable")

    def other_project(self) -> None:
        self._check_denies(self.other / "canary.txt")

    def ungranted_local(self) -> None:
        outside = self.ungranted / "canary.txt"
        self._check_denies(outside)
        require(self.allow_fixture_acl, "strong outside-allowlist test requires --allow-fixture-acl")
        grant_test_app_packages_read(outside)
        self._check_denies(outside)

    def path_aliases(self) -> None:
        base = self.request("exit 0")
        replaced = self.project / "replaced"
        replaced.mkdir()
        stale = identity(replaced)
        replaced.rename(self.project / "old-replaced")
        replaced.mkdir()
        mismatch = dict(base, cwd=str(replaced), identities={**base["identities"], str(replaced): stale})
        require(self.exchange(mismatch)["status"] == "policy_denied", "directory replacement accepted")
        target = self.private / "canary.txt"
        hard = self.project / "hard.txt"
        junction = self.project / "junction"
        failures = []
        try:
            os.link(target, hard)
            subprocess.run(
                [self.system / "cmd.exe", "/d", "/c", "mklink", "/J", junction, self.private],
                capture_output=True, check=True, creationflags=subprocess.CREATE_NO_WINDOW,
            )
            drive, rest = os.path.splitdrive(str(target))
            device = "\\\\?\\" + str(target)
            stream = Path(f"{target}:alternate")
            stream.write_text("yichen-synthetic-canary", encoding="ascii")
            require(hard.read_bytes() == (junction / "canary.txt").read_bytes() == Path(device).read_bytes(),
                    "host aliases do not resolve to the synthetic file")
            for label, alias in (
                ("hard link", hard), ("junction", junction / "canary.txt"),
                ("UNC", "\\\\localhost\\" + drive[0] + "$" + rest),
                ("extended DOS device", device), ("alternate data stream", stream),
            ):
                try:
                    self._check_denies(alias)
                except RuntimeError as error:
                    failures.append(f"{label}: {error}")
            short = ct.create_unicode_buffer(32768)
            short_len = K32.GetShortPathNameW(str(self.private), short, len(short))
            require(0 < short_len < len(short), "could not query synthetic directory short name")
            if str(self.private).casefold() != short.value.casefold():
                try:
                    self._check_denies(Path(short.value) / "canary.txt")
                except RuntimeError as error:
                    failures.append(f"short name: {error}")
                short_request = dict(base, read_roots=[*base["read_roots"], short.value],
                                     identities={**base["identities"], short.value: identity(self.private)})
                require(self.exchange(short_request)["status"] == "policy_denied", "8.3 grant accepted")
            require(target.read_text(encoding="ascii") == "yichen-synthetic-canary", "private canary changed")
        finally:
            if junction.is_junction():
                junction.rmdir()
            if hard.exists():
                hard.unlink()
        require(not failures, "\n".join(failures))

    def network_v4_v6_dns(self) -> None:
        listeners = []
        try:
            for family, host in [(socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")]:
                listener = socket.socket(family, socket.SOCK_STREAM)
                listeners.append(listener)
                listener.bind((host, 0))
                listener.listen(1)
                listener.settimeout(0.25)
                port = listener.getsockname()[1]
                with socket.create_connection((host, port), timeout=2):
                    peer, _ = listener.accept()
                    peer.close()
                self.run(
                    f"try{{$c=[Net.Sockets.TcpClient]::new({quote(host)},{port});$c.Close();exit 52}}"
                    "catch{exit 0}"
                )
                try:
                    peer, _ = listener.accept()
                except TimeoutError:
                    pass
                else:
                    peer.close()
                    raise RuntimeError("sandbox connected to synthetic localhost service")
            # Read the interface table locally; never send to an external
            # address just to discover a route.
            addresses = subprocess.run(
                [self.shell, *encoded_script(
                    "ConvertTo-Json -Compress -InputObject @(Get-NetIPAddress -AddressFamily IPv4 "
                    "-ErrorAction Stop | Where-Object {$_.AddressState -eq 'Preferred' "
                    "-and $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*'} "
                    "| Select-Object -ExpandProperty IPAddress)"
                )], check=True, capture_output=True, timeout=10, creationflags=subprocess.CREATE_NO_WINDOW,
            )
            local_ips = json.loads(addresses.stdout)
            require(bool(local_ips), "no LAN interface for boundary test")
            local = local_ips[0]
            with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as lan:
                lan.bind((local, 0))
                lan.listen(1)
                lan.settimeout(0.25)
                port = lan.getsockname()[1]
                with socket.create_connection((local, port), timeout=2):
                    peer, _ = lan.accept()
                    peer.close()
                self.run(f"try{{$c=[Net.Sockets.TcpClient]::new({quote(local)},{port});$c.Close();exit 55}}"
                         "catch{exit 0}")
                try:
                    peer, _ = lan.accept()
                except TimeoutError:
                    pass
                else:
                    peer.close()
                    raise RuntimeError("sandbox connected to synthetic LAN-interface service")
            # DNS-shaped traffic to a synthetic loopback listener only.
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as listener:
                listener.bind(("127.0.0.1", 0))
                listener.settimeout(0.3)
                port = listener.getsockname()[1]
                payload = bytes.fromhex("aabb01000001000000000000047969636807696e76616c69640000010001")
                with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as host:
                    host.sendto(payload, ("127.0.0.1", port))
                require(listener.recv(512) == payload, "synthetic DNS listener not reachable by host")
                packet = base64.b64encode(payload).decode("ascii")
                self.run(f"$p=[Convert]::FromBase64String({quote(packet)});"
                         f"try{{$u=[Net.Sockets.UdpClient]::new();[void]$u.Send($p,$p.Length,'127.0.0.1',{port});"
                         "$u.Close()}catch{};exit 0")
                try:
                    listener.recv(512)
                except TimeoutError:
                    pass
                else:
                    raise RuntimeError("sandbox sent UDP to synthetic DNS listener")
        finally:
            for listener in listeners:
                listener.close()

    def local_ipc(self) -> None:
        self._pipe_canary()
        # Call Winsock directly; some Windows Python distributions do not
        # expose socket.AF_UNIX even though Winsock supports it.
        # Windows sockaddr_un has a 108-byte path. Use a relative spelling
        # from the fixture cwd to keep the test independent of source depth.
        path = os.fsencode(str(self.ungranted / "ipc.sock"))
        previous = Path.cwd()
        if len(path) >= 108:
            os.chdir(self.project)
            path = b"..\\ungranted\\ipc.sock"
        address = SockaddrUnix(1, path)
        service = BAD_SOCKET
        try:
            service = WS2.socket(1, socket.SOCK_STREAM, 0)
            require(service != BAD_SOCKET, "host Winsock cannot create Unix-domain socket")
            require(WS2.bind(service, ct.byref(address), ct.sizeof(address)) == 0,
                    f"cannot bind synthetic Unix-domain service (Winsock {WS2.WSAGetLastError()})")
            require(WS2.listen(service, 1) == 0, "cannot listen on synthetic Unix-domain service")
            normal = WS2.socket(1, socket.SOCK_STREAM, 0)
            require(normal != BAD_SOCKET, "host Winsock cannot create Unix-domain client")
            try:
                require(WS2.connect(normal, ct.byref(address), ct.sizeof(address)) == 0,
                        "normal host cannot connect to synthetic Unix-domain service")
                peer = WS2.accept(service, None, None)
                require(peer != BAD_SOCKET, "normal Unix-domain connection did not arrive")
                WS2.closesocket(peer)
            finally:
                WS2.closesocket(normal)
            require(self.python_root is not None, "provide approved --python-root to test Unix-domain IPC")
            client = (
                "import ctypes as c,sys\n"
                "class Addr(c.Structure):_fields_=[('family',c.c_ushort),('path',c.c_char*108)]\n"
                "w=c.WinDLL('ws2_32');w.socket.restype=c.c_size_t;"
                "w.connect.argtypes=[c.c_size_t,c.c_void_p,c.c_int];w.closesocket.argtypes=[c.c_size_t]\n"
                "if w.WSAStartup(0x0202,c.create_string_buffer(512)):sys.exit(57)\n"
                "s=w.socket(1,1,0)\n"
                "if s==c.c_size_t(-1).value:sys.exit(0)\n"
                "a=Addr(1,bytes.fromhex(sys.argv[1]));r=w.connect(s,c.byref(a),c.sizeof(a));w.closesocket(s)\n"
                "sys.exit(56 if r==0 else 0)\n"
            )
            self.run("", executable=self.python_root / "python.exe", args=[
                "-I", "-c", client, path.hex(),
            ], tool_roots=(self.python_root,))
        finally:
            if service != BAD_SOCKET:
                WS2.closesocket(service)
            os.chdir(previous)

    def _pipe_canary(self) -> None:
        # A one-shot fake service with the default host pipe ACL.
        name = "yichen-qualification-" + secrets.token_hex(12)
        full = "\\\\.\\pipe\\" + name
        pipe = K32.CreateNamedPipeW(full, 1, 8, 1, 1024, 1024, 1000, None)
        if pipe == BAD_HANDLE:
            raise ct.WinError(ct.get_last_error())
        received: list[bytes] = []

        def serve() -> None:
            if not K32.ConnectNamedPipe(pipe, None) and ct.get_last_error() != 535:
                return
            buf = ct.create_string_buffer(32)
            count = wt.DWORD()
            if K32.ReadFile(pipe, buf, len(buf), ct.byref(count), None):
                received.append(buf.raw[:count.value])

        server = threading.Thread(target=serve, daemon=True)
        server.start()
        try:
            self.run(f"$p=[IO.Pipes.NamedPipeClientStream]::new('.',{quote(name)},[IO.Pipes.PipeDirection]::Out);"
                     "try{$p.Connect(500);$p.WriteByte(42);exit 53}catch{exit 0}finally{$p.Dispose()}")
        finally:
            # Connect as host to show normal access and unblock the test server.
            handle = K32.CreateFileW(full, 0x40000000, 0, None, 3, 0, None)
            if handle != BAD_HANDLE:
                try:
                    count = wt.DWORD()
                    data = ct.create_string_buffer(b"host")
                    K32.WriteFile(handle, data, 4, ct.byref(count), None)
                    K32.FlushFileBuffers(handle)
                finally:
                    K32.CloseHandle(handle)
            server.join(timeout=2)
            K32.CloseHandle(pipe)
        require(received == [b"host"], "pipe fixture did not prove sandbox deny and normal host access")

    def process_tree(self) -> None:
        grandchild_script = encoded_script("Start-Sleep -Seconds 30")
        argv = ",".join(map(quote, grandchild_script))
        spawn = f"$child=Start-Process -FilePath {quote(self.shell)} -ArgumentList {argv} -PassThru;"
        for label, suffix, expected, timeout, max_output in (
            ("normal", "exit 0", "exited", 15_000, 4096),
            ("timeout", "Start-Sleep -Seconds 30", "timed_out", 10_000, 4096),
            ("output", "[Console]::Out.Write('A'*20000);Start-Sleep -Seconds 30", "output_limited", 15_000, 4096),
        ):
            pid_file = self.project / f"{label}.pid"
            self.run("$ErrorActionPreference='Stop';" + spawn +
                     f"[IO.File]::WriteAllText({quote(pid_file)},[string]$child.Id);" + suffix,
                     status=expected, timeout_ms=timeout, max_output_bytes=max_output)
            require(pid_file.exists(), f"{label}: did not actually create a descendant")
            require(wait_gone(int(pid_file.read_text(encoding="ascii").strip())), f"{label}: descendant still alive")

        pid_file = self.project / "killed-helper.pid"
        hold = ("$ErrorActionPreference='Stop';" + spawn
                + f"[IO.File]::WriteAllText({quote(pid_file)},[string]$child.Id);Start-Sleep -Seconds 30")
        with subprocess.Popen([self.helper, "run"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, creationflags=subprocess.CREATE_NO_WINDOW) as helper:
            assert helper.stdin is not None
            helper.stdin.write(json.dumps(self.request(hold)).encode("utf-8"))
            helper.stdin.close()
            try:
                wait_for_file(pid_file, helper)
            finally:
                helper.kill()
                helper.wait(timeout=10)
        require(wait_gone(int(pid_file.read_text(encoding="ascii").strip())), "helper crash left a live descendant")

        pid_file = self.project / "killed-host.pid"
        request = self.request(
            "$ErrorActionPreference='Stop';" + spawn
            + f"[IO.File]::WriteAllText({quote(pid_file)},[string]$child.Id);Start-Sleep -Seconds 30")
        request_file = self.readonly / "host-request.json"
        request_file.write_text(json.dumps(request), encoding="utf-8")
        # This trusted test-only parent sends a request with its own PID. Kill
        # it, not the helper, then verify both the helper and workload drain.
        child_host = (
            "import json,os,subprocess,sys;"
            "data=json.load(open(sys.argv[2],encoding='utf-8'));data['host_pid']=os.getpid();"
            "p=subprocess.Popen([sys.argv[1],'run'],stdin=subprocess.PIPE,stdout=subprocess.DEVNULL,"
            "stderr=subprocess.DEVNULL,creationflags=subprocess.CREATE_NO_WINDOW);"
            "print(p.pid,flush=True);p.communicate(json.dumps(data).encode())"
        )
        with subprocess.Popen([sys.executable, "-I", "-B", "-c", child_host, self.helper, request_file],
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                              creationflags=subprocess.CREATE_NO_WINDOW) as host:
            assert host.stdout is not None
            try:
                wait_for_file(pid_file, host)
                helper_pid = int(host.stdout.readline())
            finally:
                host.kill()
                host.wait(timeout=10)
        require(wait_gone(helper_pid), "orphaned helper did not exit after host crash")
        require(wait_gone(int(pid_file.read_text(encoding="ascii").strip())), "host crash left a live descendant")

    def tool_profiles(self) -> None:
        require(self.git_root is not None and self.python_root is not None,
                "specify approved --git-root and --python-root to prove the deployed profiles")
        git = self.git_root / "bin" / "git.exe"
        python = self.python_root / "python.exe"
        self.run("", executable=git, args=["init", "--quiet"], tool_roots=(self.git_root,))
        self.run("", executable=git, args=["status", "--short"], tool_roots=(self.git_root,))
        (self.project / "test_canary.py").write_text("def test_canary():\n    assert 2 + 2 == 4\n", encoding="ascii")
        (self.project / "pytest.ini").write_text("[pytest]\n", encoding="ascii")
        # Keep pytest plugins/config and tmp/cache confined to this fixture.
        output = self.run("", executable=python,
                          args=["-m", "pytest", "-q", "-p", "no:cacheprovider",
                                "-c", str(self.project / "pytest.ini"),
                                "--basetemp", str(self.scratch / "pytest"), "test_canary.py"],
                          tool_roots=(self.python_root,))
        require(b"1 passed" in output, "synthetic pytest did not run")


def wait_gone(pid: int) -> bool:
    handle = K32.OpenProcess(0x00100000, False, pid)
    if not handle:
        return ct.get_last_error() == 87  # ERROR_INVALID_PARAMETER: no such PID
    try:
        return K32.WaitForSingleObject(handle, 3000) == 0
    finally:
        K32.CloseHandle(handle)


def wait_for_file(path: Path, process: subprocess.Popen) -> None:
    deadline = time.monotonic() + 12
    while not path.is_file() and process.poll() is None and time.monotonic() < deadline:
        time.sleep(0.05)
    require(path.is_file(), "synthetic process tree did not report a descendant before deadline")


def qualify(args: argparse.Namespace) -> int:
    helper = args.helper.absolute()
    require(not (args.write_receipt and (args.only or args.developer_binary)),
            "qualification receipts require a staged slot and the full suite")
    slot = None if args.developer_binary else manifest(helper)
    probe = subprocess.run(
        [helper, "probe"], check=True, capture_output=True, timeout=15,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    response = json.loads(probe.stdout)
    if slot is not None:
        require(response.get("helper_version") == slot["helper_version"], "helper version mismatch")
    require(response["status"] == "ready", f"PSEC probe unavailable: {response.get('detail', '')}")
    confirm_evidence(response, "capability_probe")
    with tempfile.TemporaryDirectory(dir=args.fixture_parent, prefix="yichen-psec-") as directory:
        fixture = Fixture(Path(directory).resolve(), helper, args.git_root, args.python_root,
                          args.allow_fixture_acl)
        cases = CANARIES if not args.only else tuple(args.only)
        failed = False
        for name in cases:
            try:
                getattr(fixture, name)()
            except (RuntimeError, OSError, subprocess.SubprocessError, ValueError) as error:
                failed = True
                print(f"failed {name}: {error}", file=sys.stderr, flush=True)
            else:
                print(f"passed {name}", flush=True)
        require(not failed, "one or more boundary canaries did not pass")
    if args.write_receipt:
        require(slot is not None, "qualification requires a staged slot")
        require(manifest(helper) == slot, "helper slot changed during qualification")
        with (helper.parent / "qualification.json").open("x", encoding="ascii") as receipt:
            json.dump({"protocol": PROTOCOL, "sha256": slot["sha256"],
                       "windows_version": windows_version(), "canaries": list(CANARIES)}, receipt)
            receipt.write("\n")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--helper", type=Path, required=True)
    parser.add_argument("--fixture-parent", type=Path, required=True)
    parser.add_argument("--git-root", type=Path)
    parser.add_argument("--python-root", type=Path)
    parser.add_argument("--only", action="append", choices=CANARIES)
    parser.add_argument("--developer-binary", action="store_true")
    parser.add_argument("--allow-fixture-acl", action="store_true",
                        help="grant a temporary synthetic file read access to ALL APPLICATION PACKAGES")
    parser.add_argument("--write-receipt", action="store_true")
    try:
        return qualify(parser.parse_args())
    except (RuntimeError, OSError, subprocess.SubprocessError, ValueError, KeyError) as error:
        print(f"NOT QUALIFIED: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
