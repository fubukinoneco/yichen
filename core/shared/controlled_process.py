from __future__ import annotations

import os
import signal
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Literal

from typing import Protocol


class ProcessConfig(Protocol):
    max_process_output_bytes: int
    process_poll_seconds: float


@dataclass(frozen=True, slots=True)
class ControlledProcessConfig:
    max_process_output_bytes: int = 256 * 1024
    process_poll_seconds: float = 0.05


class ControlledProcessError(RuntimeError):
    def __init__(self, code: str, message: str, *, details=None) -> None:
        super().__init__(message)
        self.code = code
        self.message = message
        self.details = details or {}


PROCESS_FAILED = "process_failed"
PROCESS_CANCELLED = "process_cancelled"
PROCESS_TIMEOUT = "process_timeout"
OUTPUT_LIMIT_EXCEEDED = "output_limit_exceeded"


MAX_PROCESS_INPUT_BYTES = 1024 * 1024


@dataclass(frozen=True, slots=True)
class ProcessResult:
    outcome: str
    exit_code: int
    stdout: str
    stderr: str
    duration_seconds: float

    def to_dict(self) -> dict[str, object]:
        return {
            "outcome": self.outcome,
            "exit_code": self.exit_code,
            "stdout": self.stdout,
            "stderr": self.stderr,
            "duration_seconds": self.duration_seconds,
        }


class _BoundedProcessOutput:
    def __init__(self, limit: int) -> None:
        self.limit = limit
        self.lock = threading.Lock()
        self.stdout = bytearray()
        self.stderr = bytearray()
        self.total = 0
        self.exceeded = threading.Event()

    def append(self, stream: str, chunk: bytes) -> None:
        with self.lock:
            remaining = max(self.limit - self.total, 0)
            accepted = chunk[:remaining]
            target = self.stdout if stream == "stdout" else self.stderr
            target.extend(accepted)
            self.total += len(accepted)
            if len(accepted) < len(chunk):
                self.exceeded.set()


class ControlledProcessRunner:
    def __init__(self, config: ProcessConfig) -> None:
        self.config = config

    def run(
        self,
        command: list[str],
        *,
        cwd: Path,
        timeout_seconds: float,
        output_limit_bytes: int | None = None,
        cancellation_check: Callable[[], bool],
        environment: dict[str, str] | None = None,
        environment_mode: Literal["inherit", "replace"] = "inherit",
        input_bytes: bytes | None = None,
    ) -> ProcessResult:
        if not command or any(not isinstance(item, str) for item in command):
            raise ControlledProcessError(
                PROCESS_FAILED,
                "The controlled process command was invalid.",
            )
        if environment_mode not in {"inherit", "replace"} or (
            input_bytes is not None
            and (not isinstance(input_bytes, bytes) or len(input_bytes) > MAX_PROCESS_INPUT_BYTES)
        ):
            raise ControlledProcessError(
                PROCESS_FAILED,
                "The controlled process input or environment mode was invalid.",
                details={"outcome": "not_started"},
            )
        limit = min(
            (
                output_limit_bytes
                if output_limit_bytes is not None
                else self.config.max_process_output_bytes
            ),
            self.config.max_process_output_bytes,
        )
        if limit <= 0:
            raise ControlledProcessError(
                OUTPUT_LIMIT_EXCEEDED,
                "No process output budget remained.",
                details={"outcome": "output_limit_exceeded"},
            )
        output = _BoundedProcessOutput(limit)
        env = os.environ.copy() if environment_mode == "inherit" else {}
        if environment:
            env.update(environment)
        started = time.monotonic()
        try:
            if os.name == "nt":
                process = subprocess.Popen(
                    command,
                    cwd=cwd,
                    stdin=subprocess.DEVNULL if input_bytes is None else subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    shell=False,
                    env=env,
                    bufsize=-1 if input_bytes is None else 0,
                    creationflags=(
                        subprocess.CREATE_NEW_PROCESS_GROUP
                        | subprocess.CREATE_NO_WINDOW
                    ),
                )
            else:
                process = subprocess.Popen(
                    command,
                    cwd=cwd,
                    stdin=subprocess.DEVNULL if input_bytes is None else subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    shell=False,
                    env=env,
                    bufsize=-1 if input_bytes is None else 0,
                    start_new_session=True,
                )
        except OSError as exc:
            raise ControlledProcessError(
                PROCESS_FAILED,
                "The controlled process could not be started.",
                details={
                    "outcome": "launch_failed",
                    "exception_type": type(exc).__name__,
                },
            ) from exc

        readers = [
            threading.Thread(
                target=self._read_stream,
                args=(process.stdout, "stdout", output),
                daemon=True,
            ),
            threading.Thread(
                target=self._read_stream,
                args=(process.stderr, "stderr", output),
                daemon=True,
            ),
        ]
        for reader in readers:
            reader.start()

        writer: threading.Thread | None = None
        input_failed = threading.Event()
        if input_bytes is not None:
            writer = threading.Thread(
                target=self._write_input,
                args=(process.stdin, input_bytes, input_failed),
                daemon=True,
            )
            writer.start()

        failure: tuple[str, str] | None = None
        deadline = started + timeout_seconds
        while process.poll() is None or (
            input_bytes is not None
            and any(thread.is_alive() for thread in [*readers, writer] if thread is not None)
        ):
            if cancellation_check():
                failure = (
                    PROCESS_CANCELLED,
                    "cancelled",
                )
                break
            if output.exceeded.is_set():
                failure = (
                    OUTPUT_LIMIT_EXCEEDED,
                    "output_limit_exceeded",
                )
                break
            if time.monotonic() >= deadline:
                failure = (
                    PROCESS_TIMEOUT,
                    "timed_out",
                )
                break
            time.sleep(min(self.config.process_poll_seconds, max(deadline - time.monotonic(), 0)))

        if failure is not None:
            self._terminate_process_group(process)
        try:
            exit_code = process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            exit_code = process.wait(timeout=5)
        for thread in [*readers, writer]:
            if thread is not None:
                # Managed stdin and output pipes share the process deadline;
                # a descendant holding a pipe must not block the caller forever.
                thread.join(
                    None if input_bytes is None
                    else max(0, min(0.25, deadline - time.monotonic()))
                )
        incomplete_io = input_bytes is not None and any(
            thread.is_alive() for thread in [*readers, writer] if thread is not None
        )
        for stream in (process.stdout, process.stderr, process.stdin):
            if stream is not None:
                stream.close()
        duration = time.monotonic() - started
        stdout = bytes(output.stdout).decode("utf-8", errors="replace")
        stderr = bytes(output.stderr).decode("utf-8", errors="replace")
        if failure is None and output.exceeded.is_set():
            failure = (
                OUTPUT_LIMIT_EXCEEDED,
                "output_limit_exceeded",
            )
        if failure is None and (incomplete_io or input_failed.is_set()):
            failure = (PROCESS_FAILED, "io_incomplete")
        if failure is not None:
            code, outcome = failure
            raise ControlledProcessError(
                code,
                f"The controlled process ended with outcome {outcome}.",
                details={
                    "outcome": outcome,
                    "exit_code": exit_code,
                    "stdout": stdout,
                    "stderr": stderr,
                    "duration_seconds": duration,
                },
            )
        return ProcessResult(
            outcome="completed",
            exit_code=exit_code,
            stdout=stdout,
            stderr=stderr,
            duration_seconds=duration,
        )

    @staticmethod
    def _write_input(stream: object, value: bytes, failed: threading.Event) -> None:
        if stream is None or not hasattr(stream, "write"):
            failed.set()
            return
        try:
            offset = 0
            while offset < len(value):
                written = stream.write(value[offset : offset + 8192])
                if not written:
                    failed.set()
                    return
                offset += written
        except (OSError, ValueError):
            failed.set()
        finally:
            try:
                stream.close()
            except (OSError, ValueError):
                failed.set()

    @staticmethod
    def _read_stream(
        stream: object,
        name: str,
        output: _BoundedProcessOutput,
    ) -> None:
        if stream is None or not hasattr(stream, "read"):
            return
        reader = stream
        while True:
            try:
                chunk = reader.read(8192)
            except (OSError, ValueError):
                return
            if not chunk:
                return
            output.append(name, chunk)

    @staticmethod
    def _terminate_process_group(process: subprocess.Popen[bytes]) -> None:
        if process.poll() is not None:
            return
        if os.name == "nt":
            try:
                process.send_signal(signal.CTRL_BREAK_EVENT)
                process.wait(timeout=1)
                return
            except (OSError, subprocess.TimeoutExpired):
                pass
            try:
                terminated = subprocess.run(
                    [
                        "taskkill.exe",
                        "/PID",
                        str(process.pid),
                        "/T",
                        "/F",
                    ],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    shell=False,
                    check=False,
                    creationflags=subprocess.CREATE_NO_WINDOW,
                    timeout=5,
                )
                # taskkill can fail under the current token even though our
                # original process handle still permits terminating the child.
                if terminated.returncode != 0 and process.poll() is None:
                    process.kill()
            except (OSError, subprocess.TimeoutExpired):
                process.kill()
            return
        killpg = getattr(os, "killpg", None)
        sigkill = getattr(signal, "SIGKILL", signal.SIGTERM)
        if killpg is None:
            process.kill()
            return
        try:
            killpg(process.pid, signal.SIGTERM)
            process.wait(timeout=1)
        except (OSError, subprocess.TimeoutExpired):
            try:
                killpg(process.pid, sigkill)
            except OSError:
                process.kill()


