from __future__ import annotations

import threading
import time
from collections.abc import Callable, Iterator, Mapping, Sequence
from contextlib import AbstractContextManager, contextmanager
from dataclasses import dataclass, field, replace
from typing import Protocol

from ..contracts import ArtifactRef, TaskLifecycleState
from ..leases import _main_session_checkpoint
from .descriptors import UnifiedToolDescriptor, canonical_tool_sha256


TASK_ARTIFACT_SOURCE_CAPABILITY_REF = "workbench.tool.task-artifact-source.v1"
TASK_ARTIFACT_ARGUMENT = "source_artifact"
TOOL_DEADLINE_DURABLE_CHECKPOINT_INTERVAL_MS = 1_000


class ToolExecutionContextError(RuntimeError):
    code = "llm.workbench.v2.tool_execution_context_error"


class ToolExecutionCancelled(ToolExecutionContextError):
    code = "llm.workbench.v2.tool_execution_cancelled"


class ToolLifecycleReader(Protocol):
    def read_lifecycle_view(self, execution_id: str): ...


class ToolSourceMaterializationPort(Protocol):
    def materialize_tool_source(
        self,
        execution_id: str,
        *,
        generation: int,
        step_id: str,
        attempt_ref: str,
        source: ArtifactRef,
        source_artifacts: tuple[ArtifactRef, ...],
        source_fence_sha256: str,
    ) -> AbstractContextManager[str]: ...


class ToolCancellationSignal(Protocol):
    @property
    def reason_code(self) -> str | None: ...

    def is_set(self) -> bool: ...

    def checkpoint_deadline(self) -> None: ...


class ToolWallClockHighWater(Protocol):
    """One per-Task authority for durable wall-clock observations."""

    def observed_wall_clock_high_water(self, execution_id: str) -> int: ...

    def advance_observed_wall_clock_high_water(
        self,
        execution_id: str,
        observed_wall_clock_unix_ms: int,
    ) -> int: ...


class DetachedToolWallClockHighWater:
    """Volatile compatibility authority for detached tests only."""

    def __init__(self, wall_clock_ms: Callable[[], int] | None = None) -> None:
        self._wall_clock_ms = wall_clock_ms or (
            lambda: time.time_ns() // 1_000_000
        )
        self._observed_by_execution: dict[str, int] = {}
        self._lock = threading.Lock()

    def observed_wall_clock_high_water(self, execution_id: str) -> int:
        observed = self._wall_clock_ms()
        if type(observed) is not int or observed < 0:
            raise ToolExecutionContextError(
                "tool wall-clock authority returned an invalid observation"
            )
        return self.advance_observed_wall_clock_high_water(
            execution_id,
            observed,
        )

    def advance_observed_wall_clock_high_water(
        self,
        execution_id: str,
        observed_wall_clock_unix_ms: int,
    ) -> int:
        if (
            not execution_id
            or type(observed_wall_clock_unix_ms) is not int
            or observed_wall_clock_unix_ms < 0
        ):
            raise ToolExecutionContextError(
                "tool wall-clock checkpoint is invalid"
            )
        with self._lock:
            observed = max(
                observed_wall_clock_unix_ms,
                self._observed_by_execution.get(execution_id, 0),
            )
            self._observed_by_execution[execution_id] = observed
            return observed


def source_artifact_fence_sha256(
    *,
    execution_id: str,
    generation: int,
    step_id: str,
    attempt_ref: str,
    source_artifacts: Sequence[ArtifactRef],
) -> str:
    return canonical_tool_sha256(
        {
            "schema_version": "1.0",
            "execution_id": execution_id,
            "generation": generation,
            "step_id": step_id,
            "attempt_ref": attempt_ref,
            "source_artifacts": [
                item.model_dump(mode="json") for item in source_artifacts
            ],
        }
    )


def bind_disclosed_source_artifacts(
    *,
    descriptor: UnifiedToolDescriptor,
    arguments: Mapping[str, object],
    disclosed_artifacts: Sequence[ArtifactRef],
) -> tuple[ArtifactRef, ...]:
    """Resolve model-selected sources only from the current Step projection."""

    if TASK_ARTIFACT_SOURCE_CAPABILITY_REF not in descriptor.required_capability_refs:
        return ()
    raw = arguments.get(TASK_ARTIFACT_ARGUMENT)
    if not isinstance(raw, Mapping):
        raise ToolExecutionContextError(
            "artifact-backed tool requires one canonical source_artifact"
        )
    try:
        selected = ArtifactRef.model_validate(dict(raw))
    except (TypeError, ValueError) as error:
        raise ToolExecutionContextError(
            "tool source_artifact is not a canonical ArtifactRef"
        ) from error
    exact = tuple(item for item in disclosed_artifacts if item == selected)
    if len(exact) != 1:
        raise ToolExecutionContextError(
            "tool source_artifact is outside the current Step source fence"
        )
    return exact


class _NeverCancelledSignal:
    reason_code = None

    def is_set(self) -> bool:
        return False

    def checkpoint_deadline(self) -> None:
        return None


class _DurableLifecycleCancellationSignal:
    def __init__(
        self,
        *,
        lifecycle_reader: ToolLifecycleReader,
        execution_id: str,
        generation: int,
        deadline_monotonic_ns: int,
        deadline_unix_ms: int,
        observed_wall_clock_baseline_unix_ms: int,
        monotonic_baseline_ns: int,
        wall_clock_high_water: ToolWallClockHighWater,
        monotonic_ns: Callable[[], int],
        minimum_refresh_ns: int = 50_000_000,
        durable_checkpoint_interval_ns: int = (
            TOOL_DEADLINE_DURABLE_CHECKPOINT_INTERVAL_MS * 1_000_000
        ),
    ) -> None:
        self._reader = lifecycle_reader
        self._execution_id = execution_id
        self._generation = generation
        self._deadline = deadline_monotonic_ns
        self._deadline_unix_ms = deadline_unix_ms
        self._wall_clock_baseline_unix_ms = (
            observed_wall_clock_baseline_unix_ms
        )
        self._monotonic_baseline_ns = monotonic_baseline_ns
        self._wall_clock_high_water = wall_clock_high_water
        self._monotonic_ns = monotonic_ns
        self._minimum_refresh_ns = minimum_refresh_ns
        self._durable_checkpoint_interval_ns = durable_checkpoint_interval_ns
        self._next_refresh_ns = 0
        self._next_checkpoint_ns = (
            monotonic_baseline_ns + durable_checkpoint_interval_ns
        )
        self._checkpointed_wall_clock_unix_ms = (
            observed_wall_clock_baseline_unix_ms
        )
        self._cancelled = False
        self._reason_code: str | None = None
        self._lock = threading.Lock()

    @property
    def reason_code(self) -> str | None:
        with self._lock:
            return self._reason_code

    def _checkpoint(self, now: int, *, force: bool) -> None:
        if now < self._monotonic_baseline_ns:
            with self._lock:
                self._cancelled = True
                self._reason_code = "tool_control_state_unavailable"
            return
        observed = self._wall_clock_baseline_unix_ms + (
            now - self._monotonic_baseline_ns
        ) // 1_000_000
        with self._lock:
            if not force and now < self._next_checkpoint_ns:
                return
            self._next_checkpoint_ns = (
                now + self._durable_checkpoint_interval_ns
            )
            if observed <= self._checkpointed_wall_clock_unix_ms:
                return
            self._checkpointed_wall_clock_unix_ms = observed
        try:
            durable_observed = (
                self._wall_clock_high_water.advance_observed_wall_clock_high_water(
                    self._execution_id,
                    observed,
                )
            )
            if type(durable_observed) is not int or durable_observed < observed:
                raise ToolExecutionContextError(
                    "tool wall-clock checkpoint was not durable"
                )
            _main_session_checkpoint(self._execution_id, generation=self._generation)
        except Exception:
            with self._lock:
                self._cancelled = True
                self._reason_code = "tool_control_state_unavailable"
            return
        with self._lock:
            self._checkpointed_wall_clock_unix_ms = max(
                self._checkpointed_wall_clock_unix_ms,
                durable_observed,
            )
            if durable_observed >= self._deadline_unix_ms:
                self._cancelled = True
                self._reason_code = "tool_deadline_elapsed"

    def checkpoint_deadline(self) -> None:
        self._checkpoint(self._monotonic_ns(), force=True)

    def is_set(self) -> bool:
        now = self._monotonic_ns()
        with self._lock:
            if self._cancelled:
                return True
        self._checkpoint(now, force=now >= self._deadline)
        with self._lock:
            if self._cancelled:
                return True
            if now >= self._deadline:
                self._cancelled = True
                self._reason_code = "tool_deadline_elapsed"
                return True
            if now < self._next_refresh_ns:
                return False
            self._next_refresh_ns = now + self._minimum_refresh_ns
        try:
            view = self._reader.read_lifecycle_view(self._execution_id)
            task = view.task_execution
            cancelled = (
                view.execution_id != self._execution_id
                or view.generation != self._generation
                or task is None
                or task.lifecycle_state is not TaskLifecycleState.ACTIVE
            )
            reason = (
                "tool_task_generation_or_lifecycle_changed"
                if cancelled
                else None
            )
        except Exception:
            cancelled = True
            reason = "tool_control_state_unavailable"
        with self._lock:
            if cancelled:
                self._cancelled = True
                self._reason_code = reason
            return self._cancelled


@dataclass(frozen=True, slots=True)
class ToolExecutionControl:
    """Read-only, request-bound execution control for a physical service."""

    execution_id: str
    generation: int
    step_id: str
    attempt_ref: str
    request_sha256: str
    deadline_monotonic_ns: int
    cancellation: ToolCancellationSignal
    _monotonic_ns: Callable[[], int]
    _artifact_commit: object | None = field(default=None, repr=False, compare=False)
    current_owner_epoch: str | None = None
    _current_context: object | None = field(default=None, repr=False, compare=False)

    def assert_current_authority(self, *, allow_observation=True) -> None:
        context = self._current_context
        runtime = getattr(context, "_current_runtime", None)
        if runtime is None or runtime.authorizes_control(self, context, allow_observation=allow_observation) is not True:
            raise ToolExecutionContextError("current tool control has no active kernel authority")

    def for_transport(self) -> "ToolExecutionControl":
        return self if self._artifact_commit is None and self._current_context is None else replace(self, _artifact_commit=None, _current_context=None)

    def commit_canonical_attachment_batch(self, **values):
        if self._artifact_commit is None:
            raise ToolExecutionContextError("tool control has no controller artifact authority")
        return self._artifact_commit.commit_batch_and_readback(control=self, **values)

    def prepare_canonical_attachment_ack(self, ack):
        if self._artifact_commit is None:
            raise ToolExecutionContextError("tool control has no controller artifact authority")
        return self._artifact_commit.prepare_ack(control=self, ack=ack)

    def accept_canonical_attachment_ack(self, receipt):
        if self._artifact_commit is None:
            raise ToolExecutionContextError("tool control has no controller artifact authority")
        return self._artifact_commit.accept_ack(control=self, receipt=receipt)

    def freeze_canonical_attachment_evidence(self):
        if self._artifact_commit is None:
            raise ToolExecutionContextError("tool control has no controller artifact authority")
        return self._artifact_commit.freeze_final_evidence(control=self)

    def assert_request(self, request: object) -> None:
        if any(
            getattr(request, field, None) != expected
            for field, expected in (
                ("execution_id", self.execution_id),
                ("generation", self.generation),
                ("step_id", self.step_id),
                ("attempt_ref", self.attempt_ref),
                ("request_sha256", self.request_sha256),
            )
        ):
            raise ToolExecutionContextError(
                "tool execution control belongs to another request"
            )

    @property
    def cancellation_reason_code(self) -> str | None:
        return self.cancellation.reason_code

    def is_cancelled(self) -> bool:
        return bool(self.cancellation.is_set())

    def raise_if_cancelled(self) -> None:
        if self.is_cancelled():
            raise ToolExecutionCancelled(
                self.cancellation_reason_code or "tool execution was cancelled"
            )

    def remaining_timeout_ms(self) -> int:
        remaining_ns = max(0, self.deadline_monotonic_ns - self._monotonic_ns())
        return max(1, (remaining_ns + 999_999) // 1_000_000)

    def checkpoint_deadline(self) -> None:
        self.cancellation.checkpoint_deadline()

    def __reduce__(self):
        raise TypeError("tool execution control cannot be serialized")


@dataclass(frozen=True, slots=True)
class ToolBackendExecutionContext:
    """Ephemeral controller capability; it is never a durable contract."""

    execution_id: str
    generation: int
    step_id: str
    attempt_ref: str
    request_sha256: str
    source_artifacts: tuple[ArtifactRef, ...]
    source_fence_sha256: str
    deadline_monotonic_ns: int
    cancellation: ToolCancellationSignal
    _materializer: ToolSourceMaterializationPort | None
    _monotonic_ns: Callable[[], int]
    _artifact_commit: object | None = field(default=None, repr=False, compare=False)
    _current_runtime: object | None = field(default=None, repr=False, compare=False)

    def assert_request(self, request: object) -> None:
        if self._current_runtime is not None:
            backend = self._current_runtime.backend_for_request(request)
            if not self._current_runtime.authorizes_context(backend, request, self):
                raise ToolExecutionContextError("current tool context is not actively dispatched")
        if any(
            getattr(request, field, None) != expected
            for field, expected in (
                ("execution_id", self.execution_id),
                ("generation", self.generation),
                ("step_id", self.step_id),
                ("attempt_ref", self.attempt_ref),
                ("request_sha256", self.request_sha256),
                ("source_artifacts", self.source_artifacts),
            )
        ):
            raise ToolExecutionContextError(
                "backend execution context belongs to another request"
            )
        expected_fence = source_artifact_fence_sha256(
            execution_id=self.execution_id,
            generation=self.generation,
            step_id=self.step_id,
            attempt_ref=self.attempt_ref,
            source_artifacts=self.source_artifacts,
        )
        if expected_fence != self.source_fence_sha256:
            raise ToolExecutionContextError("tool source fence digest changed")

    def execution_control(self) -> ToolExecutionControl:
        control = ToolExecutionControl(
            execution_id=self.execution_id,
            generation=self.generation,
            step_id=self.step_id,
            attempt_ref=self.attempt_ref,
            request_sha256=self.request_sha256,
            deadline_monotonic_ns=self.deadline_monotonic_ns,
            cancellation=self.cancellation,
            _monotonic_ns=self._monotonic_ns,
            _artifact_commit=self._artifact_commit,
            current_owner_epoch=(self._current_runtime._registry.owner_epoch if self._current_runtime is not None else None),
            _current_context=self if self._current_runtime is not None else None,
        )
        return control

    @property
    def cancellation_reason_code(self) -> str | None:
        return self.cancellation.reason_code

    def is_cancelled(self) -> bool:
        return bool(self.cancellation.is_set())

    def raise_if_cancelled(self) -> None:
        if self.is_cancelled():
            raise ToolExecutionCancelled(
                self.cancellation_reason_code or "tool execution was cancelled"
            )

    def remaining_timeout_ms(self) -> int:
        remaining_ns = max(0, self.deadline_monotonic_ns - self._monotonic_ns())
        return max(1, (remaining_ns + 999_999) // 1_000_000)

    def checkpoint_deadline(self) -> None:
        self.cancellation.checkpoint_deadline()

    @contextmanager
    def materialize_source(self, source: ArtifactRef) -> Iterator[str]:
        if source not in self.source_artifacts:
            raise ToolExecutionContextError(
                "tool attempted to materialize outside its source fence"
            )
        if self._materializer is None:
            raise ToolExecutionContextError(
                "tool execution context has no Task-owned materializer"
            )
        with self._materializer.materialize_tool_source(
            self.execution_id,
            generation=self.generation,
            step_id=self.step_id,
            attempt_ref=self.attempt_ref,
            source=source,
            source_artifacts=self.source_artifacts,
            source_fence_sha256=self.source_fence_sha256,
        ) as path:
            yield path

    def __reduce__(self):
        raise TypeError("tool backend execution context cannot be serialized")


class TaskToolExecutionContextFactory:
    def __init__(
        self,
        *,
        lifecycle_reader: ToolLifecycleReader,
        materializer: ToolSourceMaterializationPort,
        wall_clock_high_water: ToolWallClockHighWater,
        monotonic_ns: Callable[[], int] | None = None,
        artifact_commit_port: object | None = None,
    ) -> None:
        self._lifecycle_reader = lifecycle_reader
        self._materializer = materializer
        self.wall_clock_high_water = wall_clock_high_water
        self._monotonic_ns = monotonic_ns or time.monotonic_ns
        self._artifact_commit_port = artifact_commit_port

    def create(self, request: object) -> ToolBackendExecutionContext:
        now = self._monotonic_ns()
        execution_id = str(getattr(request, "execution_id"))
        trusted_wall_clock_ms = (
            self.wall_clock_high_water.observed_wall_clock_high_water(
                execution_id
            )
        )
        remaining_ms = min(
            int(getattr(request, "timeout_ms")),
            max(
                0,
                int(getattr(request, "deadline_unix_ms"))
                - trusted_wall_clock_ms,
            ),
        )
        deadline = now + remaining_ms * 1_000_000
        source_artifacts = tuple(getattr(request, "source_artifacts"))
        fence = source_artifact_fence_sha256(
            execution_id=execution_id,
            generation=int(getattr(request, "generation")),
            step_id=str(getattr(request, "step_id")),
            attempt_ref=str(getattr(request, "attempt_ref")),
            source_artifacts=source_artifacts,
        )
        cancellation = _DurableLifecycleCancellationSignal(
            lifecycle_reader=self._lifecycle_reader,
            execution_id=execution_id,
            generation=int(getattr(request, "generation")),
            deadline_monotonic_ns=deadline,
            deadline_unix_ms=int(getattr(request, "deadline_unix_ms")),
            observed_wall_clock_baseline_unix_ms=trusted_wall_clock_ms,
            monotonic_baseline_ns=now,
            wall_clock_high_water=self.wall_clock_high_water,
            monotonic_ns=self._monotonic_ns,
        )
        context = ToolBackendExecutionContext(
            execution_id=str(getattr(request, "execution_id")),
            generation=int(getattr(request, "generation")),
            step_id=str(getattr(request, "step_id")),
            attempt_ref=str(getattr(request, "attempt_ref")),
            request_sha256=str(getattr(request, "request_sha256")),
            source_artifacts=source_artifacts,
            source_fence_sha256=fence,
            deadline_monotonic_ns=deadline,
            cancellation=cancellation,
            _materializer=self._materializer,
            _monotonic_ns=self._monotonic_ns,
            _artifact_commit=(
                None if self._artifact_commit_port is None
                else self._artifact_commit_port.bind(request=request)
            ),
        )
        context.assert_request(request)
        return context


class DetachedToolExecutionContextFactory:
    """Compatibility context for non-artifact unit seams only."""

    def __init__(
        self,
        *,
        monotonic_ns: Callable[[], int] | None = None,
        wall_clock_ms: Callable[[], int] | None = None,
        wall_clock_high_water: ToolWallClockHighWater | None = None,
    ) -> None:
        self._monotonic_ns = monotonic_ns or time.monotonic_ns
        if wall_clock_ms is not None and wall_clock_high_water is not None:
            raise ValueError(
                "detached tool context accepts one wall-clock authority"
            )
        self.wall_clock_high_water = (
            wall_clock_high_water
            if wall_clock_high_water is not None
            else DetachedToolWallClockHighWater(wall_clock_ms)
        )

    def create(self, request: object) -> ToolBackendExecutionContext:
        sources = tuple(getattr(request, "source_artifacts"))
        if sources:
            raise ToolExecutionContextError(
                "artifact-backed tools require the Task-owned execution context"
            )
        now = self._monotonic_ns()
        execution_id = str(getattr(request, "execution_id"))
        trusted_wall_clock_ms = (
            self.wall_clock_high_water.observed_wall_clock_high_water(
                execution_id
            )
        )
        remaining_ms = min(
            int(getattr(request, "timeout_ms")),
            max(
                0,
                int(getattr(request, "deadline_unix_ms"))
                - trusted_wall_clock_ms,
            ),
        )
        context = ToolBackendExecutionContext(
            execution_id=execution_id,
            generation=int(getattr(request, "generation")),
            step_id=str(getattr(request, "step_id")),
            attempt_ref=str(getattr(request, "attempt_ref")),
            request_sha256=str(getattr(request, "request_sha256")),
            source_artifacts=(),
            source_fence_sha256=source_artifact_fence_sha256(
                execution_id=execution_id,
                generation=int(getattr(request, "generation")),
                step_id=str(getattr(request, "step_id")),
                attempt_ref=str(getattr(request, "attempt_ref")),
                source_artifacts=(),
            ),
            deadline_monotonic_ns=now + remaining_ms * 1_000_000,
            cancellation=_NeverCancelledSignal(),
            _materializer=None,
            _monotonic_ns=self._monotonic_ns,
        )
        context.assert_request(request)
        return context


__all__ = [
    "DetachedToolWallClockHighWater",
    "DetachedToolExecutionContextFactory",
    "TASK_ARTIFACT_ARGUMENT",
    "TASK_ARTIFACT_SOURCE_CAPABILITY_REF",
    "TOOL_DEADLINE_DURABLE_CHECKPOINT_INTERVAL_MS",
    "TaskToolExecutionContextFactory",
    "ToolBackendExecutionContext",
    "ToolCancellationSignal",
    "ToolExecutionControl",
    "ToolExecutionCancelled",
    "ToolExecutionContextError",
    "ToolWallClockHighWater",
    "bind_disclosed_source_artifacts",
    "source_artifact_fence_sha256",
]
