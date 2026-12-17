"""Run one separately approved command under the ordinary Windows user token."""

from __future__ import annotations

from asyncio import CancelledError
from contextlib import ExitStack, suppress
import ctypes
from ctypes import wintypes
import os
from pathlib import Path
import subprocess
import tempfile
import time
from types import SimpleNamespace
from typing import Callable, Literal, Mapping, Sequence

from .local_llm.windows_process import WindowsKillOnCloseJob
from .windows_mxc import MxcNotStarted, MxcResult, MxcResultUnknown
from .windows_mxc_installation import windows_system_directory


WINDOWS_HOST_COMMAND_BACKEND = "windows_host_current_user"
_CREATE_SUSPENDED = 0x00000004
_MAX_OUTPUT_BYTES = 512 * 1024
_MAX_INPUT_BYTES = 512 * 1024
_POLL_MS = 20
_STOP_SECONDS = 2.0


def _windows_token_elevated() -> bool:
    import _winapi

    security = ctypes.WinDLL("advapi32", use_last_error=True)
    open_token = security.OpenProcessToken
    open_token.argtypes = (wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE))
    open_token.restype = wintypes.BOOL
    token_info = security.GetTokenInformation
    token_info.argtypes = (
        wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD),
    )
    token_info.restype = wintypes.BOOL
    token = wintypes.HANDLE()
    if not open_token(_winapi.GetCurrentProcess(), 0x0008, ctypes.byref(token)):  # TOKEN_QUERY
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        elevated, size = wintypes.DWORD(), wintypes.DWORD()
        if not token_info(token, 20, ctypes.byref(elevated), ctypes.sizeof(elevated), ctypes.byref(size)):
            raise ctypes.WinError(ctypes.get_last_error())  # TokenElevation
        return bool(elevated.value)
    finally:
        _winapi.CloseHandle(token.value)


def assert_windows_host_available() -> None:
    """Check the current process token without launching a probe or requesting elevation."""
    if os.name != "nt":
        raise MxcNotStarted("host_command_unsupported")
    try:
        elevated = _windows_token_elevated()
    except (AttributeError, ImportError, OSError) as error:
        raise MxcNotStarted("host_command_unavailable") from error
    if elevated:
        raise MxcNotStarted("host_command_elevation_refused")


def _local_absolute(path: Path) -> bool:
    drive = path.drive
    return (path.is_absolute() and len(drive) == 2 and drive[1] == ":"
            and drive[0].isascii() and drive[0].isalpha() and ".." not in path.parts)


def _child_environment(overrides: Mapping[str, str] | None) -> dict[str, str]:
    system = windows_system_directory()
    env = {"PATH": str(system)}
    if overrides is not None:
        for key, value in overrides.items():
            if (type(key) is not str or not key or "=" in key or "\0" in key
                    or type(value) is not str or "\0" in value):
                raise MxcNotStarted("host_command_request_invalid")
            env[key.upper()] = value
    env.update(SYSTEMROOT=str(system.parent), WINDIR=str(system.parent),
               SYSTEMDRIVE=system.drive, COMSPEC=str(system / "cmd.exe"))
    return env


def _resume_thread(thread: int) -> None:
    resume = ctypes.WinDLL("kernel32", use_last_error=True).ResumeThread
    resume.argtypes = (wintypes.HANDLE,)
    resume.restype = wintypes.DWORD
    count = resume(thread)
    if count == 0xFFFFFFFF:
        raise ctypes.WinError(ctypes.get_last_error())
    if count != 1:
        raise OSError("Unexpected Windows command suspend count.")


def _exited(winapi, process: int, timeout_ms: int = 0) -> bool:
    result = winapi.WaitForSingleObject(process, timeout_ms)
    if result == winapi.WAIT_OBJECT_0:
        return True
    if result == winapi.WAIT_TIMEOUT:
        return False
    raise OSError("Windows command exit could not be checked.")


class _Output:
    def __init__(self, winapi, stdout: int, stderr: int, limit: int) -> None:
        self.winapi = winapi
        self.stdout = bytearray()
        self.stderr = bytearray()
        self.pipes = {stdout: self.stdout, stderr: self.stderr}
        self.limit = limit
        self.limited = False

    def drain_ready(self) -> bool:
        """Read only buffered bytes; a third party holding a pipe cannot block us."""
        winapi = self.winapi
        closed = {winapi.ERROR_BROKEN_PIPE, winapi.ERROR_NO_DATA}
        progressed = False
        for pipe, buffer in tuple(self.pipes.items()):
            remaining = self.limit - len(self.stdout) - len(self.stderr)
            try:
                available, _ = winapi.PeekNamedPipe(pipe)
                if not available:
                    continue
                chunk, error = winapi.ReadFile(pipe, min(available, remaining + 1, 8192))
            except OSError as error:
                if getattr(error, "winerror", None) not in closed:
                    raise
                del self.pipes[pipe]
                continue
            if error in closed:
                del self.pipes[pipe]
            elif error or not chunk:
                raise OSError("Windows command output could not be read.")
            buffer.extend(chunk[:remaining])
            progressed = True
            if len(chunk) > remaining:
                self.limited = True
                break
        return progressed


def _await_exit(winapi, process, output, deadline, is_cancelled) -> Literal["exited", "cancelled", "timed_out"]:
    while not _exited(winapi, process):
        if is_cancelled():
            return "cancelled"
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return "timed_out"
        progressed = output.drain_ready()
        if output.limited:
            break
        if not progressed and _exited(winapi, process, min(_POLL_MS, max(1, int(remaining * 1000)))):
            break
    return "exited"


def _retire(winapi, job, process: int | None, assigned: bool) -> float:
    deadline = time.monotonic() + _STOP_SECONDS
    try:
        # A failed assignment leaves a suspended image outside our job.
        if process is not None and not assigned and not _exited(winapi, process):
            winapi.TerminateProcess(process, 1)
    finally:
        try:
            job.close()
        except OSError:
            if process is not None:
                with suppress(OSError):
                    winapi.TerminateProcess(process, 1)
            raise
    if process is not None and not _exited(winapi, process, max(0, int((deadline - time.monotonic()) * 1000))):
        raise OSError("Windows command termination could not be confirmed.")
    return deadline


def _finish_output(output: _Output, deadline: float) -> None:
    while output.pipes and not output.limited:
        progressed = output.drain_ready()
        if not output.pipes or output.limited:
            break
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise OSError("Windows command output retirement could not be confirmed.")
        if not progressed:
            time.sleep(min(_POLL_MS / 1000, remaining))


def _redirected_startup(winapi, msvcrt, handles: ExitStack, child: ExitStack, *, cwd, input_bytes):
    stdout, stdout_write = winapi.CreatePipe(None, 0)
    handles.callback(winapi.CloseHandle, stdout)
    child.callback(winapi.CloseHandle, stdout_write)
    stderr, stderr_write = winapi.CreatePipe(None, 0)
    handles.callback(winapi.CloseHandle, stderr)
    child.callback(winapi.CloseHandle, stderr_write)
    if input_bytes is None:
        stdin = child.enter_context(open(os.devnull, "rb"))
    else:
        # A finite private input lets the child see EOF without a blocked pipe writer.
        stdin = child.enter_context(tempfile.TemporaryFile(dir=cwd))
        stdin.write(input_bytes)
        stdin.seek(0)
    parent = winapi.GetCurrentProcess()
    inherit = []
    for source in (msvcrt.get_osfhandle(stdin.fileno()), stdout_write, stderr_write):
        handle = winapi.DuplicateHandle(parent, source, parent, 0, True, winapi.DUPLICATE_SAME_ACCESS)
        child.callback(winapi.CloseHandle, handle)
        inherit.append(handle)
    startup = subprocess.STARTUPINFO(
        dwFlags=winapi.STARTF_USESTDHANDLES,
        hStdInput=inherit[0], hStdOutput=inherit[1], hStdError=inherit[2],
        lpAttributeList={"handle_list": inherit},
    )
    return startup, stdout, stderr


def run_windows_host_command(
    argv: Sequence[str], *, cwd: Path, timeout_ms: int, output_limit: int,
    is_cancelled: Callable[[], bool], assert_current: Callable[[], None],
    environment: Mapping[str, str] | None = None,
    input_bytes: bytes | None = None,
) -> MxcResult:
    """Run pinned argv and cwd; the caller owns exact approval, pins and trusted environment overrides.

    The job is a lifetime boundary, not a filesystem or network sandbox. No
    other backend is attempted. Cancellation and timeout cannot undo effects.
    """
    assert_windows_host_available()
    issued = False
    authorization_error = None
    try:
        import _winapi
        import msvcrt

        if isinstance(argv, str):
            raise MxcNotStarted("host_command_request_invalid")
        command = tuple(argv)
        cwd = Path(cwd)
        if (not command or any(type(value) is not str or "\0" in value for value in command)
                or not _local_absolute(Path(command[0])) or Path(command[0]).suffix.casefold() != ".exe"
                or not _local_absolute(cwd)
                or type(timeout_ms) is not int or not 1 <= timeout_ms <= 600_000
                or type(output_limit) is not int or not 1 <= output_limit <= _MAX_OUTPUT_BYTES
                or input_bytes is not None and (type(input_bytes) is not bytes or len(input_bytes) > _MAX_INPUT_BYTES)):
            raise MxcNotStarted("host_command_request_invalid")
        command_line = subprocess.list2cmdline(command)
        if len(command_line.encode("utf-16-le")) > 2 * 32766:
            raise MxcNotStarted("host_command_request_invalid")
        if is_cancelled():
            raise MxcNotStarted("cancelled_before_dispatch")
        env = _child_environment(environment)

        with ExitStack() as handles:
            job = WindowsKillOnCloseJob()
            process = None
            assigned = False
            try:
                with ExitStack() as child:
                    startup, stdout, stderr = _redirected_startup(
                        _winapi, msvcrt, handles, child, cwd=cwd, input_bytes=input_bytes,
                    )
                    process, thread, _, _ = _winapi.CreateProcess(
                        command[0], command_line, None, None, True,
                        subprocess.CREATE_NO_WINDOW | _CREATE_SUSPENDED, env, str(cwd), startup,
                    )
                    handles.callback(_winapi.CloseHandle, process)
                    handles.callback(_winapi.CloseHandle, thread)
                    # The command cannot execute a descendant before job assignment.
                    job.assign(SimpleNamespace(_handle=process))
                    assigned = True
                output = _Output(_winapi, stdout, stderr, output_limit)
                if is_cancelled():
                    raise MxcNotStarted("cancelled_before_dispatch")
                try:
                    assert_current()
                except Exception as error:
                    authorization_error = error
                    raise
                if is_cancelled():
                    raise MxcNotStarted("cancelled_before_dispatch")
                started = time.monotonic()
                # A resume attempt is the irreversible dispatch boundary.
                issued = True
                _resume_thread(thread)
                status = _await_exit(_winapi, process, output, started + timeout_ms / 1000, is_cancelled)
            finally:
                retire_deadline = _retire(_winapi, job, process, assigned)
            exit_code = _winapi.GetExitCodeProcess(process)
            _finish_output(output, retire_deadline)
    except (Exception, CancelledError) as error:
        if issued:
            raise MxcResultUnknown("engineering_command_result_unknown") from error
        if isinstance(error, MxcNotStarted) or error is authorization_error:
            raise
        raise MxcNotStarted("host_command_unavailable") from error

    return MxcResult(status, exit_code, output.stdout.decode("utf-8", errors="ignore"),
                     output.stderr.decode("utf-8", errors="ignore"),
                     time.monotonic() - started, output.limited)
