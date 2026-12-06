from __future__ import annotations

import json
import os
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field
from multiprocessing.context import BaseContext
from multiprocessing.connection import Connection, wait
from pathlib import Path
from uuid import uuid4


_MAX_WORKER_STACK_CHARS = 4_000
_FRESH_PROCESS_EVIDENCE_ENV = "YICHEN_V2_FRESH_PROCESS_EVIDENCE_JSONL"
_FRESH_PROCESS_EVIDENCE_SCHEMA = "workbench-v2-fresh-process-evidence.v1"


class _FreshProcessProtocolError(AssertionError):
    pass


class _FreshProcessEvidenceLog:
    """Optional append-only evidence for the protocol already observed by the parent."""

    def __init__(self, path: Path) -> None:
        self.path = path.resolve()
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._stream = self.path.open("a", encoding="utf-8", newline="\n")

    @classmethod
    def from_environment(cls) -> _FreshProcessEvidenceLog | None:
        configured = os.environ.get(_FRESH_PROCESS_EVIDENCE_ENV)
        if not configured:
            return None
        return cls(Path(configured))

    def write(self, event: Mapping[str, object]) -> None:
        payload = {
            "schema_version": _FRESH_PROCESS_EVIDENCE_SCHEMA,
            **event,
        }
        self._stream.write(json.dumps(payload, ensure_ascii=False, sort_keys=True))
        self._stream.write("\n")
        self._stream.flush()

    def close(self) -> None:
        self._stream.close()


class FreshProcessStageReporter:
    """Small worker-side protocol for observable fresh-process tests."""

    def __init__(self, channel: Connection) -> None:
        self._channel = channel
        self._last_stage: str | None = None
        self._terminal = False
        self._closed = False

    def stage(self, stage: str) -> None:
        self._ensure_open()
        self._validate_stage(stage)
        if self._terminal:
            raise RuntimeError("fresh-process reporter is already terminal")
        self._channel.send({"event": "stage", "stage": stage})
        self._last_stage = stage

    def result(self, stage: str, payload: Mapping[str, object]) -> None:
        self._ensure_open()
        self._validate_stage(stage)
        if self._terminal:
            raise RuntimeError("fresh-process reporter is already terminal")
        self._channel.send(
            {
                "event": "result",
                "stage": stage,
                "payload": dict(payload),
            }
        )
        self._last_stage = stage
        self._terminal = True

    def heartbeat(self, *, worker_stack: str | None = None) -> None:
        self._ensure_open()
        if self._terminal:
            raise RuntimeError("fresh-process reporter is already terminal")
        if self._last_stage is None:
            raise RuntimeError("fresh-process reporter has no current stage")
        message = {"event": "heartbeat", "stage": self._last_stage}
        if worker_stack is not None:
            message["worker_stack"] = worker_stack[-_MAX_WORKER_STACK_CHARS:]
        self._channel.send(message)

    def error(
        self,
        error: str,
        *,
        cleanup_error: str | None = None,
    ) -> None:
        self._ensure_open()
        if self._terminal:
            raise RuntimeError("fresh-process reporter is already terminal")
        message: dict[str, object] = {
            "event": "error",
            "stage": self._last_stage,
            "error": error,
        }
        if cleanup_error is not None:
            message["cleanup_error"] = cleanup_error
        self._channel.send(message)
        self._terminal = True

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        self._channel.close()

    def _ensure_open(self) -> None:
        if self._closed:
            raise RuntimeError("fresh-process reporter is closed")

    @staticmethod
    def _validate_stage(stage: str) -> None:
        if not isinstance(stage, str) or not stage:
            raise ValueError("fresh-process stage must be a non-empty string")


@dataclass
class _FreshProcessObservation:
    expected_stages: tuple[str, ...]
    last_progress_monotonic: float
    ordered_stages: list[str] = field(default_factory=list)
    last_stage: str | None = None
    worker_stack_snapshot: str | None = None
    result: dict[str, object] | None = None
    worker_error: str | None = None
    worker_cleanup_error: str | None = None

    def accept(self, message: object, *, now_monotonic: float) -> None:
        if not isinstance(message, dict):
            raise _FreshProcessProtocolError(
                f"fresh-process worker sent non-object message: {message!r}"
            )
        event = message.get("event")
        if event == "stage":
            self._accept_stage(message.get("stage"), now_monotonic=now_monotonic)
            return
        if event == "heartbeat":
            self._accept_heartbeat(message)
            return
        if event == "result":
            self._accept_stage(message.get("stage"), now_monotonic=now_monotonic)
            payload = message.get("payload")
            if not isinstance(payload, dict):
                raise _FreshProcessProtocolError(
                    "fresh-process terminal result payload must be an object"
                )
            self.result = dict(payload)
            return
        if event == "error":
            error = message.get("error")
            if not isinstance(error, str) or not error:
                raise _FreshProcessProtocolError(
                    "fresh-process worker error must be a non-empty string"
                )
            self.worker_error = error
            cleanup_error = message.get("cleanup_error")
            if cleanup_error is not None:
                if not isinstance(cleanup_error, str):
                    raise _FreshProcessProtocolError(
                        "fresh-process cleanup error must be a string"
                    )
                self.worker_cleanup_error = cleanup_error
            return
        raise _FreshProcessProtocolError(
            f"fresh-process worker sent unknown event: {event!r}"
        )

    @property
    def terminal(self) -> bool:
        return self.result is not None or self.worker_error is not None

    def diagnostics(self, *, exit_code: int | None) -> str:
        details = [
            f"last_stage={self.last_stage!r}",
            f"ordered_stages={tuple(self.ordered_stages)!r}",
            f"exit_code={_format_exit_code(exit_code)}",
        ]
        if self.worker_stack_snapshot is not None:
            details.append("worker_stack_snapshot=\n" + self.worker_stack_snapshot)
        return "; ".join(details)

    def _accept_stage(self, stage: object, *, now_monotonic: float) -> None:
        if not isinstance(stage, str) or not stage:
            raise _FreshProcessProtocolError(
                "fresh-process stage must be a non-empty string"
            )
        index = len(self.ordered_stages)
        if index >= len(self.expected_stages):
            raise _FreshProcessProtocolError(
                f"fresh-process worker reported unexpected extra stage {stage!r}"
            )
        expected = self.expected_stages[index]
        if stage != expected:
            raise _FreshProcessProtocolError(
                "fresh-process worker stage order mismatch: "
                f"expected {expected!r}, received {stage!r}"
            )
        self.ordered_stages.append(stage)
        self.last_stage = stage
        self.last_progress_monotonic = now_monotonic

    def _accept_heartbeat(self, message: dict[object, object]) -> None:
        stage = message.get("stage")
        if stage != self.last_stage:
            raise _FreshProcessProtocolError(
                "fresh-process heartbeat does not match the current stage: "
                f"current={self.last_stage!r}, heartbeat={stage!r}"
            )
        stack = message.get("worker_stack")
        if stack is not None and self.worker_stack_snapshot is None:
            if not isinstance(stack, str):
                raise _FreshProcessProtocolError(
                    "fresh-process worker stack snapshot must be a string"
                )
            self.worker_stack_snapshot = stack[-_MAX_WORKER_STACK_CHARS:]


def run_fresh_process(
    *,
    context: BaseContext,
    target: Callable[..., None],
    args: Sequence[object],
    label: str,
    expected_stages: Sequence[str],
    absolute_timeout_seconds: float = 240.0,
    no_stage_progress_timeout_seconds: float = 150.0,
    exit_timeout_seconds: float = 15.0,
) -> dict[str, object]:
    """Run one spawn worker and observe only protocol events and process exit."""

    stages = tuple(expected_stages)
    if not stages or any(not isinstance(stage, str) or not stage for stage in stages):
        raise ValueError("expected_stages must contain non-empty strings")
    if len(set(stages)) != len(stages):
        raise ValueError("expected_stages must not contain duplicates")
    if absolute_timeout_seconds <= no_stage_progress_timeout_seconds:
        raise ValueError(
            "absolute timeout must be greater than no-stage-progress timeout"
        )
    if no_stage_progress_timeout_seconds <= 0 or exit_timeout_seconds <= 0:
        raise ValueError("fresh-process timeouts must be positive")

    evidence = _FreshProcessEvidenceLog.from_environment()
    evidence_run_id = uuid4().hex
    parent_pid = os.getpid()
    result_channel, worker_channel = context.Pipe(duplex=False)
    process = context.Process(
        target=target,
        args=(*args, worker_channel),
    )
    try:
        process.start()
    except BaseException:
        worker_channel.close()
        result_channel.close()
        if evidence is not None:
            evidence.close()
        raise
    worker_channel.close()

    worker_pid = process.pid
    if evidence is not None:
        try:
            evidence.write(
                {
                    "event": "fresh_process_start",
                    "run_id": evidence_run_id,
                    "role": "parent",
                    "label": label,
                    "parent_pid": parent_pid,
                    "worker_pid": worker_pid,
                    "expected_stages": stages,
                    "time_ns": time.time_ns(),
                }
            )
        except BaseException:
            if process.exitcode is None:
                process.terminate()
            process.join(timeout=exit_timeout_seconds)
            result_channel.close()
            evidence.close()
            raise

    started_at = time.monotonic()
    observation = _FreshProcessObservation(
        expected_stages=stages,
        last_progress_monotonic=started_at,
    )
    failure: str | None = None
    sentinel_observed = False
    terminated = False

    def consume_ready_message() -> None:
        nonlocal failure
        try:
            message = result_channel.recv()
        except EOFError:
            if not observation.terminal:
                failure = "worker result channel closed before terminal event"
            return
        if evidence is not None:
            protocol_event = message.get("event") if isinstance(message, dict) else None
            stage = message.get("stage") if isinstance(message, dict) else None
            evidence.write(
                {
                    "event": "fresh_process_protocol",
                    "run_id": evidence_run_id,
                    "role": "worker",
                    "label": label,
                    "parent_pid": parent_pid,
                    "worker_pid": worker_pid,
                    "protocol_event": (
                        protocol_event if isinstance(protocol_event, str) else None
                    ),
                    "stage": stage if isinstance(stage, str) else None,
                    "time_ns": time.time_ns(),
                }
            )
        try:
            observation.accept(message, now_monotonic=time.monotonic())
        except _FreshProcessProtocolError as exc:
            failure = str(exc)

    try:
        absolute_deadline = started_at + absolute_timeout_seconds
        while not observation.terminal and failure is None:
            now = time.monotonic()
            progress_deadline = (
                observation.last_progress_monotonic + no_stage_progress_timeout_seconds
            )
            wake_deadline = min(absolute_deadline, progress_deadline)
            remaining = wake_deadline - now
            if remaining <= 0:
                failure = (
                    "absolute safety deadline expired"
                    if absolute_deadline <= progress_deadline
                    else "no-stage-progress deadline expired"
                )
                break

            ready = wait(
                [result_channel, process.sentinel],
                timeout=remaining,
            )
            if not ready:
                now = time.monotonic()
                failure = (
                    "absolute safety deadline expired"
                    if now >= absolute_deadline
                    else "no-stage-progress deadline expired"
                )
                break
            if result_channel in ready:
                consume_ready_message()
            if process.sentinel in ready:
                sentinel_observed = True
                if (
                    result_channel not in ready
                    and not observation.terminal
                    and failure is None
                ):
                    failure = "worker exited before terminal event"
            if observation.terminal or failure is not None:
                break

        if observation.terminal and not sentinel_observed:
            sentinel_observed = bool(
                wait([process.sentinel], timeout=exit_timeout_seconds)
            )
            if not sentinel_observed:
                failure = failure or "worker did not exit after terminal event"
    finally:
        if process.exitcode is None:
            process.terminate()
            terminated = True
        process.join(timeout=exit_timeout_seconds)
        exit_code = process.exitcode
        result_channel.close()

    cleanup_failure = None
    if exit_code is None:
        cleanup_failure = (
            "worker remained alive after one terminate and one join"
            if terminated
            else "worker remained alive after one join"
        )
    diagnostics = observation.diagnostics(exit_code=exit_code)

    if observation.worker_error is not None:
        evidence_outcome = "worker_error"
    elif failure is not None:
        evidence_outcome = (
            "timeout" if "deadline expired" in failure else "observer_failure"
        )
    elif cleanup_failure is not None:
        evidence_outcome = "cleanup_failure"
    elif exit_code != 0:
        evidence_outcome = "nonzero_exit"
    elif observation.result is None:
        evidence_outcome = "missing_result"
    else:
        evidence_outcome = "passed"
    if evidence is not None:
        evidence.write(
            {
                "event": "fresh_process_end",
                "run_id": evidence_run_id,
                "role": "parent",
                "label": label,
                "parent_pid": parent_pid,
                "worker_pid": worker_pid,
                "outcome": evidence_outcome,
                "exit_code": exit_code,
                "timeout": (
                    failure if failure is not None and "deadline expired" in failure else None
                ),
                "failure": failure or cleanup_failure,
                "last_stage": observation.last_stage,
                "ordered_stages": tuple(observation.ordered_stages),
                "time_ns": time.time_ns(),
            }
        )
        evidence.close()

    if observation.worker_error is not None:
        cleanup_notes = []
        if observation.worker_cleanup_error is not None:
            cleanup_notes.append(
                "worker cleanup error:\n" + observation.worker_cleanup_error
            )
        if cleanup_failure is not None:
            cleanup_notes.append(cleanup_failure)
        suffix = ""
        if cleanup_notes:
            suffix = "\n" + "\n".join(cleanup_notes)
        raise AssertionError(
            f"{label} worker error:\n{observation.worker_error}\n{diagnostics}{suffix}"
        )
    if failure is not None or cleanup_failure is not None:
        reason = failure or cleanup_failure
        raise AssertionError(f"{label} {reason}; {diagnostics}")
    if exit_code != 0:
        raise AssertionError(f"{label} worker exited unsuccessfully; {diagnostics}")
    if observation.result is None:
        raise AssertionError(f"{label} produced no result; {diagnostics}")
    return observation.result


def _format_exit_code(exit_code: int | None) -> str:
    if exit_code is None:
        return "None"
    if exit_code == 0:
        return "0"
    return f"{exit_code} (0x{exit_code & 0xFFFFFFFF:08X})"
