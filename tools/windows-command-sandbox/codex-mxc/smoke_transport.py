"""Exercise the production transport against the exact standalone App Server."""

import argparse
import asyncio
from contextlib import suppress
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3]))
from core.shared.windows_mxc import MxcResultUnknown, MxcScope, WindowsMxc
from core.shared.windows_mxc_installation import windows_system_directory
from smoke import check, encoded, literal, watched_child


class ObservedWorker(WindowsMxc):
    async def _spawn(self, cwd, state, scratch, runtime_appdata):
        self.state, self.scratch, self.runtime_appdata = state, scratch, runtime_appdata
        self.process = await super()._spawn(cwd, state, scratch, runtime_appdata)
        return self.process


def cannot_read(path):
    return (f"$denied=$false; try {{ $null=[IO.File]::ReadAllText({literal(path)}) }} catch {{ $denied=$true }}; "
            "if (!$denied) { throw 'protected read escaped' }; ")


async def isolation(executable, system, private, left, right, outside, powershell):
    workbench, beichen = private / "mx" / "w", private / "mx" / "b"
    for owner in (workbench, beichen):
        owner.mkdir(parents=True)
    peers = []

    def start(name, data, workspace, denied_project, access):
        worker = ObservedWorker(executable, system_directory=system, state_parent=data)
        inspect, release = (workspace / f"{name}.{suffix}" for suffix in ("inspect", "release"))
        script = (f"if (!$env:TEMP.StartsWith({literal(str(data) + os.sep)},'OrdinalIgnoreCase') "
            "-or $env:TEMP -ne $env:TMP) { throw 'native TEMP did not stay in disposable owner' }; "
            f"if ((Get-Location).Path -ne {literal(workspace)}) {{ throw 'approved cwd changed' }}; "
            "$native=Join-Path $env:TEMP 'p'; [IO.File]::WriteAllText($native,'native'); "
            f"while (!(Test-Path -LiteralPath {literal(inspect)})) {{ Start-Sleep -Milliseconds 50 }}; "
            f"foreach ($peer in (ConvertFrom-Json ([IO.File]::ReadAllText({literal(inspect)})))) {{ "
            "$denied=$false; try { $null=[IO.File]::ReadAllText($peer) } catch { $denied=$true }; "
            "if (!$denied) { throw 'peer canary visible' } }; "
            + cannot_read(denied_project / "input.txt")
            + f"if ([IO.File]::ReadAllText({literal(outside / 'input.txt')}) -ne 'input' "
            "-or [IO.File]::ReadAllText('input.txt') -ne 'input') { throw 'authorized read changed' }; "
            "[IO.File]::WriteAllText((Join-Path $env:TEMP 'ok'),'scoped'); "
            f"while (!(Test-Path -LiteralPath {literal(release)})) {{ Start-Sleep -Milliseconds 50 }}; "
            "[Console]::WriteLine('scoped')")
        cancel = asyncio.Event()
        command = asyncio.create_task(worker.execute(MxcScope(workspace, workspace, access, (private, denied_project)),
            powershell(script), timeout_ms=15000, output_limit=4096,
            assert_current=lambda: None, is_cancelled=cancel.is_set))
        peers.append((worker, inspect, release, cancel, command))

    async def wait_marker(worker, command, name):
        until = asyncio.get_running_loop().time() + 6
        while not command.done() and asyncio.get_running_loop().time() < until:
            if state := getattr(worker, "runtime_appdata", None):
                hits = list(state.glob(f"Packages/sandbox.*/AC/Temp/{name}"))
                if len(hits) == 1:
                    with suppress(FileNotFoundError, PermissionError):
                        if hits[0].read_bytes():
                            return hits[0]
            await asyncio.sleep(0.05)
        raise RuntimeError(f"native {name} marker absent: {command.result() if command.done() else 'still running'}")

    try:
        start("a", workbench, right, left, "write")
        start("b", workbench, right, left, "read")  # Shared project grant, separate command.
        start("c", beichen, left, right, "read")
        native = await asyncio.gather(*(wait_marker(w, job, "p") for w, _, _, _, job in peers))
        host = []
        for worker, *_ in peers:
            path = worker.scratch / "h"
            path.write_text("synthetic host TEMP", encoding="ascii")
            host.append(path)
        for index, (_, inspect, _, _, _) in enumerate(peers):
            incoming = inspect.with_suffix(".tmp")
            incoming.write_text(json.dumps([str(path) for path in host] +
                [str(path) for other, path in enumerate(native) if other != index]), encoding="ascii")
            incoming.replace(inspect)
        await asyncio.gather(*(wait_marker(w, job, "ok") for w, _, _, _, job in peers))
        worker, _, _, cancel, running = peers[0]
        peers[1][2].touch()
        result = await peers[1][4]
        check((result.status, result.exit_code, result.stdout.strip()) == ("exited", 0, "scoped") and not running.done(),
              f"second workbench worker did not finish independently: {result}")
        cancel.set()
        peers[2][2].touch()
        stopped, result = await asyncio.gather(running, peers[2][4])
        check(stopped.status == "cancelled" and worker.process.returncode is not None,
              f"original workbench worker did not retire: {stopped}")
        check((result.status, result.exit_code, result.stdout.strip()) == ("exited", 0, "scoped"),
              f"Beichen worker did not finish independently: {result}")
        check(all(not w.state.exists() for w, *_ in peers), "a retired worker left disposable state")
    finally:
        for _, _, _, cancel, _ in peers:
            cancel.set()
        await asyncio.gather(*(job for *_, job in peers), return_exceptions=True)
    print("PASS: live peers deny each other's TEMP, preserve explicit project/ordinary reads, and retire independently", flush=True)

    private_units = len(str(private).encode("utf-16-le")) // 2
    if private_units >= 165:
        print("SKIP: fixture parent too deep to construct the exact 171-unit runtime parent", flush=True)
        return
    long_parent = private / ("x" * (165 - private_units)) / "mx" / "w"
    long_parent.mkdir(parents=True)
    worker = ObservedWorker(executable, system_directory=system, state_parent=long_parent)
    script = (f"if (!$env:TEMP.StartsWith({literal(str(long_parent) + os.sep)},'OrdinalIgnoreCase')) "
              "{ throw 'native TEMP escaped long owner' }; "
              "$p=Join-Path $env:TEMP 'p'; [IO.File]::WriteAllText($p,'ok'); "
              "[Console]::WriteLine([string]$env:TEMP.Length + ':' + [IO.File]::ReadAllText($p))")
    result = await worker.execute(MxcScope(right, right, "read", (private, left)), powershell(script),
        timeout_ms=7000, output_limit=4096, assert_current=lambda: None, is_cancelled=lambda: False)
    check((result.status, result.exit_code, result.stdout.strip()) == ("exited", 0, "250:ok"),
          f"long runtime TEMP failed: {result}")
    print("PASS: 171-unit runtime parent, 250-unit native TEMP, real short-file read/write", flush=True)


async def run(executable, root, *, profiles_only=False, git_only=False, git_authorized=False, isolation_only=False):
    system = windows_system_directory()
    shell = system / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    private = root / "product-data"
    scratch = root / "scratch"
    left, right, outside = (root / name for name in ("beichen", "workbench", "outside"))
    for directory in (private, scratch, left, right, outside):
        directory.mkdir()
        (directory / "input.txt").write_text("input", encoding="ascii")
    nested = right / "subdirectory"
    nested.mkdir()

    def worker():
        return ObservedWorker(executable, system_directory=system, state_parent=private)

    def powershell(script):
        return (str(shell), "-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand",
                encoded("$ErrorActionPreference='Stop'; " + script))

    def task(backend, workspace, cwd, argv, *, access="write", timeout_ms=7000, is_cancelled=lambda: False):
        peer = right if workspace == left else left
        return backend.execute(MxcScope(workspace, cwd, access, (private, peer)), argv,
            timeout_ms=timeout_ms, output_limit=4096, assert_current=lambda: None, is_cancelled=is_cancelled)

    if isolation_only:
        await isolation(executable, system, private, left, right, outside, powershell)
        return
    if git_authorized:
        await git_in_authorized_workspace(worker, system, left, right, private, scratch)
        return
    if git_only:
        await readonly_git_diagnostic(worker, system, left, right, private, scratch)
        return
    if profiles_only:
        await git_in_authorized_workspace(worker, system, left, right, private, scratch)
        await python_profile(worker, left, right, private)
        return

    def cannot_write(path):
        return (f"$denied=$false; try {{ [IO.File]::WriteAllText({literal(path)},'escape') }} catch {{ $denied=$true }}; "
                "if (!$denied) { throw 'write escaped' }; ")

    script = (f"if ((Get-Location).Path -ne {literal(nested)}) {{ throw 'wrong cwd' }}; "
              f"[IO.File]::WriteAllText({literal(right / 'root-write.txt')},'ok'); "
              + cannot_read(private / "input.txt") + cannot_read(left / "input.txt")
              + cannot_write(outside / "escape.txt")
              + f"[Console]::WriteLine([IO.File]::ReadAllText({literal(outside / 'input.txt')}))")
    result = await task(worker(), right, nested, powershell(script))
    check(result.exit_code == 0 and result.stdout.strip() == "input", f"write scope failed: {result}")
    check((right / "root-write.txt").read_text(encoding="ascii") == "ok" and not (outside / "escape.txt").exists(),
          "host-side write observations differ")
    read_only = await task(worker(), left, left, powershell(cannot_write(left / "escape.txt")
        + cannot_read(right / "input.txt") + "[Console]::WriteLine('readonly')"), access="read")
    check((read_only.exit_code, read_only.stdout.strip()) == (0, "readonly"), f"read profile failed: {read_only}")
    print("PASS: production transport preserves nested cwd's approved root and private/peer data denies", flush=True)

    async def lifecycle(kind):
        backend = worker()
        pid = right / (kind + ".pid")
        marker = right / (kind + ".txt")
        child = encoded(f"[IO.File]::WriteAllText({literal(pid)}, [string]$PID); Start-Sleep -Seconds 16")
        script = (f"[IO.File]::AppendAllText({literal(marker)},'once'); "
                  f"$p=Start-Process -FilePath {literal(shell)} -WindowStyle Hidden -PassThru "
                  f"-ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand','{child}'; $p.WaitForExit()")
        cancel = asyncio.Event()
        command = asyncio.create_task(task(backend, right, right, powershell(script),
            timeout_ms=5000 if kind == "timeout" else 13_000, is_cancelled=cancel.is_set))
        deadline = asyncio.get_running_loop().time() + 5
        while not pid.is_file() and not command.done() and asyncio.get_running_loop().time() < deadline:
            await asyncio.sleep(0.04)
        if command.done() and not pid.is_file():
            raise RuntimeError(f"{kind} command did not reach its child: {command.result()}")
        with watched_child(pid, 1) as exited:
            if kind == "cancelled":
                cancel.set()
            elif kind == "disconnect":
                backend.process.kill()
            try:
                result = await command
            except MxcResultUnknown:
                check(kind == "disconnect", "normal termination incorrectly became unknown")
            else:
                check(result.status == ("timed_out" if kind == "timeout" else kind), f"incorrect terminal outcome: {result}")
            exited()
        after = await task(worker(), right, right, powershell(
            f"[Console]::WriteLine([IO.File]::ReadAllText({literal(marker)}))"), access="read")
        check((after.exit_code, after.stdout.strip()) == (0, "once"), "missing follow-on completion or effect was replayed")
        print(f"PASS: {kind} drained a real descendant; next request succeeded without replay", flush=True)

    for kind in ("cancelled", "timeout", "disconnect"):
        await lifecycle(kind)

    await isolation(executable, system, private, left, right, outside, powershell)
    await git_in_authorized_workspace(worker, system, left, right, private, scratch)
    await python_profile(worker, left, right, private)


async def readonly_git_diagnostic(worker, system, left, right, private, scratch):
    async def command(argv, access, env=None):
        return await worker().execute(MxcScope(left, left, access, (private, right)), argv,
            timeout_ms=7000, output_limit=4096, assert_current=lambda: None, is_cancelled=lambda: False,
            environment=env)

    git = Path(system.anchor) / "Program Files" / "Git" / "bin" / "git.exe"
    if git.is_file():
        git_env = {"SYSTEMROOT": str(system.parent), "PATH": str(system), "GIT_CONFIG_NOSYSTEM": "1",
                   "GIT_CONFIG_GLOBAL": "NUL", "GIT_TERMINAL_PROMPT": "0", "TEMP": str(scratch), "TMP": str(scratch)}
        subprocess.run([str(git), "init", "-q"], cwd=left, env=git_env, check=True, timeout=15,
                       creationflags=subprocess.CREATE_NO_WINDOW)
        fixture_env = {"GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "NUL", "GIT_OPTIONAL_LOCKS": "0"}
        result = await command((str(git), "--no-pager", "status", "--short"), "read", fixture_env)
        if result.exit_code != 0:
            actual_git = git.parent.parent / "mingw64" / "bin" / "git.exe"
            if actual_git.is_file():
                direct = await command((str(actual_git), "--no-pager", "status", "--short"), "read", fixture_env)
                print(f"Git for Windows native executable diagnostic: {direct}", flush=True)
            diagnosis = await command((str(git), "-C", str(left), "rev-parse", "--is-inside-work-tree",
                "--is-bare-repository", "--git-dir"), "read", fixture_env)
            print(f"Git workspace diagnostic: {diagnosis}", flush=True)
            result = await command((str(git), "--no-pager", f"--git-dir={left / '.git'}", f"--work-tree={left}",
                "status", "--short"), "read", fixture_env)
            print(f"Git explicit authorized work-tree diagnostic: {result}", flush=True)
        print(f"Git read-only result: {result}", flush=True)
    else:
        print("SKIP: fixed Program Files Git is unavailable", flush=True)


async def python_profile(worker, left, right, private):
    venv = left / ".venv"
    subprocess.run([sys.executable, "-I", "-m", "venv", "--without-pip", str(venv)], cwd=left, check=True, timeout=30,
                   creationflags=subprocess.CREATE_NO_WINDOW)
    (left / "sample.py").write_text("x = 1\n", encoding="ascii")
    result = await worker().execute(MxcScope(left, left, "write", (private, right)),
        (str(venv / "Scripts" / "python.exe"), "-m", "compileall", "-q", "sample.py"),
        timeout_ms=7000, output_limit=4096, assert_current=lambda: None, is_cancelled=lambda: False)
    check(result.exit_code == 0 and list((left / "__pycache__").glob("sample.*.pyc")), f"compileall profile failed: {result}")
    print("PASS: selected project's Python environment can run compileall and write project cache", flush=True)


async def git_in_authorized_workspace(worker, system, left, right, private, scratch):
    from core.beichen_hub.capabilities.engineering.commands import EngineeringCommandService

    git = Path(system.anchor) / "Program Files" / "Git" / "bin" / "git.exe"
    check(git.is_file(), "fixed Program Files Git unavailable")
    profile_env = {**EngineeringCommandService._git_environment(), "GIT_CONFIG_NOSYSTEM": "1",
                   "GIT_CONFIG_GLOBAL": "NUL", "GIT_TERMINAL_PROMPT": "0",
                   "PATH": f"{system};{git.parent}"}
    fixture_env = {**profile_env, "SYSTEMROOT": str(system.parent), "TEMP": str(scratch), "TMP": str(scratch)}
    for argv in (("init", "-q"), ("add", "input.txt"), ("-c", "user.name=Fixture", "-c",
                 "user.email=fixture@invalid.local", "commit", "-qm", "fixture")):
        subprocess.run([str(git), *argv], cwd=left, env=fixture_env, check=True, timeout=15,
                       creationflags=subprocess.CREATE_NO_WINDOW)
    working_file = left / "input.txt"
    working_file.write_text("changed\n", encoding="ascii")
    index = left / ".git" / "index"
    before = tuple((path.read_bytes(), path.stat().st_mtime_ns) for path in (working_file, index))
    cases = (
        (("status", "--short", "--branch", "--untracked-files=all", "--ignore-submodules=all"), "input.txt"),
        (("diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--unified=3"), "+changed"),
        (("log", "--max-count=20", "--date=iso-strict", "--format=%H%x09%aI%x09%s", "--no-show-signature"), "fixture"),
        (("show", "--no-ext-diff", "--no-textconv", "--no-show-signature", "--format=fuller", "--stat", "--patch", "HEAD"), "fixture"),
    )
    for argv, marker in cases:
        result = await worker().execute(MxcScope(left, left, "write", (private, right)),
            (str(git), "--no-pager", *argv), timeout_ms=7000, output_limit=4096,
            assert_current=lambda: None, is_cancelled=lambda: False, environment=profile_env)
        check(result.exit_code == 0 and marker in result.stdout, f"Git {argv[0]} failed: {result}")
    after = tuple((path.read_bytes(), path.stat().st_mtime_ns) for path in (working_file, index))
    check(before == after and not index.with_suffix(".lock").exists(), "Git changed the fixture source or index")
    print("PASS: four fixed Git profiles in an already-writable workspace; source and index unchanged", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex-exe", required=True, type=Path)
    parser.add_argument("--fixture-parent", required=True, type=Path)
    parser.add_argument("--profiles-only", action="store_true")
    parser.add_argument("--git-only", action="store_true")
    parser.add_argument("--git-authorized", action="store_true")
    parser.add_argument("--isolation-only", action="store_true")
    args = parser.parse_args()
    check(os.name == "nt" and not ctypes.windll.shell32.IsUserAnAdmin(), "requires ordinary Windows")
    check(args.codex_exe.is_absolute() and args.codex_exe.is_file(), "select the verified binary")
    check(args.fixture_parent.is_absolute() and args.fixture_parent.is_dir(), "select an existing fixture parent")
    with tempfile.TemporaryDirectory(prefix="transport-native-", dir=args.fixture_parent.resolve(strict=True)) as fixture:
        asyncio.run(run(args.codex_exe, Path(fixture), profiles_only=args.profiles_only, git_only=args.git_only,
                        git_authorized=args.git_authorized, isolation_only=args.isolation_only))


if __name__ == "__main__":
    main()
