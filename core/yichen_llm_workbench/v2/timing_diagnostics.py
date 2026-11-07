from __future__ import annotations

from collections import OrderedDict
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field
from functools import wraps
import re
import sys
import threading
import time
from types import FrameType, ModuleType
from collections.abc import Callable, Iterator, Mapping
from typing import Literal, ParamSpec, TypeVar


_SAFE_CODE = re.compile(r"^[a-z][a-z0-9_.-]{0,95}$")
_MAX_SPANS = 64
_MAX_STAGE_AGGREGATES = 64
_MAX_COUNTERS = 32
_MAX_GLOBAL_PROBE_METRICS = 64
_MAX_SUBJECT_PROBE_METRICS = 32
_MAX_CANONICAL_JSON_CALLSITES = 512
_MAX_RELEASE_PROBES = 16
_MAX_TIMING_INTERVALS = 64
_MAX_WINDOW_MS = 1_800_000
_MAX_STACK_PROFILE_WINDOW_MS = 900_000
_RETAIN_MS = 600_000
_MAX_TIMELINE_EVENTS = 128
_MAX_TIMELINE_STAGE_COUNTS = 32
_PROFILE_INTERVAL_MS = 100
_MAX_PROFILE_TICKS = 9_216
_MAX_PROFILE_GROUPS = 64
_MAX_PROFILE_FRAMES = 8
_MAX_PROFILE_FRAME_WALK = 24
_MAX_PROFILE_DROPS = 27_648
_MAX_PROFILE_HEAD_SAMPLES = 8
_MAX_PROFILE_TAIL_SAMPLES = 16
_MAX_PROFILE_LOCKS = 128
_MAX_ACCUMULATED_NS = 9_223_372_036_854_775_807
_FIRST_PARTY_PREFIX = "core.yichen_llm_workbench.v2"
_CANONICAL_CALLSITE_MODULE_PREFIX = "core.yichen_llm_workbench"
_CANONICAL_CALLSITE_CONTRACTS_MODULE = (
    "core.yichen_llm_workbench.v2.contracts"
)
_CANONICAL_CALLSITE_DESCRIPTORS_MODULE = (
    "core.yichen_llm_workbench.v2.tools.descriptors"
)
_CANONICAL_CALLSITE_WRAPPERS = {
    (_CANONICAL_CALLSITE_CONTRACTS_MODULE, "_cached_immutable_digest"),
    (_CANONICAL_CALLSITE_CONTRACTS_MODULE, "canonical_sha256"),
    (_CANONICAL_CALLSITE_DESCRIPTORS_MODULE, "canonical_tool_sha256"),
}
_CANONICAL_CALLSITE_LAMBDA_MODULES = {
    _CANONICAL_CALLSITE_CONTRACTS_MODULE,
    _CANONICAL_CALLSITE_DESCRIPTORS_MODULE,
}
_MAX_CANONICAL_CALLSITE_FRAME_WALK = 6
_SAFE_MODULE = re.compile(
    r"^core\.yichen_llm_workbench\.v2(?:\.[A-Za-z0-9_]+)*$"
)
_SAFE_FUNCTION = re.compile(r"^[A-Za-z0-9_.-]{1,128}$")
_COMPILER_FUNCTIONS = {
    "<lambda>": "lambda", "<genexpr>": "genexpr", "<listcomp>": "listcomp",
    "<dictcomp>": "dictcomp", "<setcomp>": "setcomp", "<module>": "module",
}
_ProfileMode = Literal["timing", "first-party-stacks"]


@dataclass(frozen=True, slots=True)
class _TimingSpan:
    sequence: int
    stage: str
    started_offset_ms: int
    duration_ms: int
    outcome: str


@dataclass(slots=True)
class _StageTimingAggregate:
    stage: str
    count: int = 0
    failed_count: int = 0
    inclusive_wall_ns: int = 0
    inclusive_thread_cpu_ns: int = 0
    self_thread_cpu_ns: int = 0
    thread_cpu_available: bool = True


@dataclass(slots=True)
class _ActiveTimingSpan:
    stage: str
    started_ns: int
    thread_cpu_started_ns: int | None
    child_thread_cpu_ns: int = 0
    child_thread_cpu_available: bool = True


@dataclass(slots=True)
class _TimingCounter:
    operation: str
    count: int = 0
    total_ns: int = 0
    max_ns: int = 0


@dataclass(slots=True)
class _ProbeMetric:
    operation: str
    origin: str
    subject_sha256: str | None
    count: int = 0
    total_ns: int = 0
    max_ns: int = 0
    total_units: int = 0
    max_units: int = 0


@dataclass(slots=True)
class _CanonicalJsonCallsite:
    origin: str
    module: str
    function: str
    line: int
    count: int = 0
    total_output_bytes: int = 0


@dataclass(frozen=True, slots=True)
class _ReleaseProbe:
    sequence: int
    resource: str
    phase: str
    outcome: str
    offset_ms: int


@dataclass(frozen=True, slots=True)
class _TimelineEvent:
    sequence: int
    stage: str
    offset_ms: int
    occurred_at_unix_ms: int
    caller: str
    attempt_ordinal: int | None
    aggregate_count: int
    outcome: str
    block_reason_code: str | None
    critical: bool


@dataclass(slots=True)
class _TimelineStageCount:
    stage: str
    count: int
    first_offset_ms: int
    last_offset_ms: int
    last_occurred_at_unix_ms: int
    last_caller: str
    last_outcome: str
    last_block_reason_code: str | None


@dataclass(frozen=True, slots=True)
class _ProfileFrame:
    module: str
    function: str
    line: int


@dataclass(slots=True)
class _ProfileGroup:
    role: str
    state: str
    frames: tuple[_ProfileFrame, ...]
    sample_count: int
    first_offset_ms: int
    last_offset_ms: int
    estimated_wall_ms: int


@dataclass(frozen=True, slots=True)
class _ProfileSample:
    offset_ms: int
    observations: tuple[tuple[str, str, tuple[_ProfileFrame, ...]], ...]


@dataclass(slots=True)
class _TaskProfileRecord:
    groups: OrderedDict[tuple[object, ...], _ProfileGroup] = field(
        default_factory=OrderedDict
    )
    sample_count: int = 0
    dropped_sample_count: int = 0
    evicted_observation_count: int = 0
    first_sample_offset_ms: int | None = None
    last_sample_offset_ms: int | None = None
    profile_truncated: bool = False
    scope_generation: int = 0
    sampler_stop: threading.Event | None = None
    active_token: object | None = None
    head_samples: list[_ProfileSample] = field(default_factory=list)
    tail_samples: list[_ProfileSample] = field(default_factory=list)
    lock_links: OrderedDict[tuple[str, str], int] = field(
        default_factory=OrderedDict
    )


@dataclass(slots=True)
class _TaskTimingRecord:
    execution_id: str
    captured_at_ns: int
    captured_at_unix_ms: int
    deadline_ns: int
    monotonic_ns: Callable[[], int]
    wall_clock_ms: Callable[[], int]
    transition_observer: Callable[[str, str, str, int | None], None] | None = None
    state: str = "capturing"
    spans: list[_TimingSpan] = field(default_factory=list)
    stage_aggregates: OrderedDict[str, _StageTimingAggregate] = field(
        default_factory=OrderedDict
    )
    stage_aggregates_truncated: bool = False
    active_span_stacks: dict[int, list[_ActiveTimingSpan]] = field(
        default_factory=dict
    )
    counters: OrderedDict[str, _TimingCounter] = field(default_factory=OrderedDict)
    probe_global_metrics: OrderedDict[tuple[str, str], _ProbeMetric] = field(
        default_factory=OrderedDict
    )
    probe_subject_metrics: OrderedDict[tuple[str, str, str], _ProbeMetric] = field(
        default_factory=OrderedDict
    )
    probe_global_truncated: bool = False
    probe_subject_truncated: bool = False
    canonical_json_callsites: OrderedDict[
        tuple[str, str, str, int], _CanonicalJsonCallsite
    ] = field(default_factory=OrderedDict)
    canonical_json_callsites_truncated: bool = False
    release_probes: list[_ReleaseProbe] = field(default_factory=list)
    release_probe_next_sequence: int = 1
    truncated: bool = False
    worker_scope_count: int = 0
    active_worker_scopes: int = 0
    worker_wall_ns: int = 0
    worker_measurement_available: bool = True
    worker_thread_cpu_ns: int = 0
    worker_cpu_available: bool = True
    worker_thread_id: int | None = None
    thread_cpu_clock: Callable[[], int] | None = None
    provider_submit_and_wait_intervals: list[tuple[int, int]] = field(
        default_factory=list
    )
    provider_intervals_truncated: bool = False
    next_sequence: int = 1
    timeline_events: list[_TimelineEvent] = field(default_factory=list)
    timeline_stage_counts: OrderedDict[str, _TimelineStageCount] = field(
        default_factory=OrderedDict
    )
    timeline_next_sequence: int = 1
    timeline_dropped_event_count: int = 0
    timeline_truncated: bool = False
    retain_until_ns: int | None = None
    completed_at_unix_ms: int | None = None
    profile: _TaskProfileRecord | None = None
    lock: threading.RLock = field(default_factory=threading.RLock)


_CURRENT_RECORD: ContextVar[_TaskTimingRecord | None] = ContextVar(
    "workbench_task_timing_record",
    default=None,
)
_CURRENT_PROBE_ORIGIN: ContextVar[str] = ContextVar(
    "workbench_task_probe_origin",
    default="business",
)
_CURRENT_PROBE_SUBJECT: ContextVar[str | None] = ContextVar(
    "workbench_task_probe_subject",
    default=None,
)
_CURRENT_PROBE_OPERATION: ContextVar[str | None] = ContextVar(
    "workbench_task_probe_operation",
    default=None,
)
_P = ParamSpec("_P")
_R = TypeVar("_R")


@dataclass(frozen=True, slots=True)
class _WriterLockProbe:
    capture_token: object
    lock_id: int
    thread_id: int
    marked_waiter: bool
    operation: str


@dataclass(slots=True)
class _ProfileLockState:
    owner_thread_id: int | None = None
    owner_depth: int = 0
    owner_operation: str = "unattributed"
    owner_operations: list[str] = field(default_factory=list)
    waiter_thread_ids: set[int] = field(default_factory=set)
    waiter_operations: dict[int, str] = field(default_factory=dict)


@dataclass(frozen=True, slots=True)
class _ProfileLockSnapshot:
    worker_wait_lock_id: int | None
    holder_thread_id: int | None
    waiter_operation: str
    holder_operation: str
    dropped_count: int


_PROFILE_REGISTRY_GUARD = threading.Lock()
_PROFILE_REGISTRY_TOKEN: object | None = None
_PROFILE_REGISTRY_WORKER_ID: int | None = None
_PROFILE_REGISTRY_LOCKS: dict[int, _ProfileLockState] = {}
_PROFILE_REGISTRY_DROPS = 0


def _activate_profile_lock_registry(capture_token: object, worker_id: int) -> None:
    global _PROFILE_REGISTRY_TOKEN, _PROFILE_REGISTRY_WORKER_ID
    global _PROFILE_REGISTRY_DROPS
    with _PROFILE_REGISTRY_GUARD:
        _PROFILE_REGISTRY_TOKEN = capture_token
        _PROFILE_REGISTRY_WORKER_ID = worker_id
        _PROFILE_REGISTRY_LOCKS.clear()
        _PROFILE_REGISTRY_DROPS = 0


def _deactivate_profile_lock_registry(capture_token: object) -> None:
    global _PROFILE_REGISTRY_TOKEN, _PROFILE_REGISTRY_WORKER_ID
    global _PROFILE_REGISTRY_DROPS
    with _PROFILE_REGISTRY_GUARD:
        if _PROFILE_REGISTRY_TOKEN is not capture_token:
            return
        _PROFILE_REGISTRY_TOKEN = None
        _PROFILE_REGISTRY_WORKER_ID = None
        _PROFILE_REGISTRY_LOCKS.clear()
        _PROFILE_REGISTRY_DROPS = 0


def profile_writer_lock_acquire_start(
    thread_lock: threading.RLock,
    *,
    reentrant: bool,
) -> _WriterLockProbe | None:
    """Register one writer-RLock acquisition only while stack capture is active."""

    global _PROFILE_REGISTRY_DROPS
    try:
        token = _PROFILE_REGISTRY_TOKEN
        if token is None:
            return None
        thread_id = threading.get_ident()
        lock_id = id(thread_lock)
        with _PROFILE_REGISTRY_GUARD:
            if _PROFILE_REGISTRY_TOKEN is not token:
                return None
            state = _PROFILE_REGISTRY_LOCKS.get(lock_id)
            if state is None:
                if len(_PROFILE_REGISTRY_LOCKS) >= _MAX_PROFILE_LOCKS:
                    _PROFILE_REGISTRY_DROPS = min(
                        _MAX_PROFILE_DROPS, _PROFILE_REGISTRY_DROPS + 1
                    )
                    return None
                state = _ProfileLockState()
                _PROFILE_REGISTRY_LOCKS[lock_id] = state
            operation = _CURRENT_PROBE_OPERATION.get() or "unattributed"
            marked_waiter = not reentrant
            if marked_waiter:
                state.waiter_thread_ids.add(thread_id)
                state.waiter_operations[thread_id] = operation
            return _WriterLockProbe(
                token, lock_id, thread_id, marked_waiter, operation
            )
    except Exception:
        return None


def profile_writer_lock_acquire_finish(
    probe: _WriterLockProbe | None,
    *,
    acquired: bool,
) -> None:
    try:
        if probe is None:
            return
        with _PROFILE_REGISTRY_GUARD:
            if _PROFILE_REGISTRY_TOKEN is not probe.capture_token:
                return
            state = _PROFILE_REGISTRY_LOCKS.get(probe.lock_id)
            if state is None:
                return
            if probe.marked_waiter:
                state.waiter_thread_ids.discard(probe.thread_id)
                state.waiter_operations.pop(probe.thread_id, None)
            if acquired:
                if state.owner_thread_id in {None, probe.thread_id}:
                    state.owner_thread_id = probe.thread_id
                    state.owner_depth += 1
                    state.owner_operations.append(probe.operation)
                    state.owner_operation = state.owner_operations[-1]
            if (
                not acquired
                and state.owner_depth == 0
                and not state.waiter_thread_ids
            ):
                _PROFILE_REGISTRY_LOCKS.pop(probe.lock_id, None)
    except Exception:
        return


def profile_writer_lock_released(thread_lock: threading.RLock) -> None:
    try:
        token = _PROFILE_REGISTRY_TOKEN
        if token is None:
            return
        lock_id = id(thread_lock)
        thread_id = threading.get_ident()
        with _PROFILE_REGISTRY_GUARD:
            if _PROFILE_REGISTRY_TOKEN is not token:
                return
            state = _PROFILE_REGISTRY_LOCKS.get(lock_id)
            if state is None or state.owner_thread_id != thread_id:
                return
            state.owner_depth -= 1
            if state.owner_operations:
                state.owner_operations.pop()
            if state.owner_depth <= 0:
                state.owner_thread_id = None
                state.owner_depth = 0
                state.owner_operation = "unattributed"
                state.owner_operations.clear()
            else:
                state.owner_operation = (
                    state.owner_operations[-1]
                    if state.owner_operations
                    else "unattributed"
                )
            if state.owner_depth == 0 and not state.waiter_thread_ids:
                _PROFILE_REGISTRY_LOCKS.pop(lock_id, None)
    except Exception:
        return


def _profile_lock_snapshot(capture_token: object) -> _ProfileLockSnapshot:
    with _PROFILE_REGISTRY_GUARD:
        if _PROFILE_REGISTRY_TOKEN is not capture_token:
            return _ProfileLockSnapshot(
                None, None, "unattributed", "unattributed", 0
            )
        worker_id = _PROFILE_REGISTRY_WORKER_ID
        wait_lock_id = None
        holder_thread_id = None
        waiter_operation = "unattributed"
        holder_operation = "unattributed"
        if worker_id is not None:
            for lock_id, state in _PROFILE_REGISTRY_LOCKS.items():
                if worker_id in state.waiter_thread_ids:
                    wait_lock_id = lock_id
                    holder_thread_id = state.owner_thread_id
                    waiter_operation = state.waiter_operations.get(
                        worker_id, "unattributed"
                    )
                    holder_operation = state.owner_operation
                    break
        return _ProfileLockSnapshot(
            wait_lock_id,
            holder_thread_id,
            waiter_operation,
            holder_operation,
            _PROFILE_REGISTRY_DROPS,
        )


class TaskTimingCaptureOwner:
    """Bounded capture with an optional fail-open transition observer."""

    def __init__(
        self,
        *,
        monotonic_ns=None,
        wall_clock_ms=None,
        thread_cpu_ns=None,
        transition_observer: (
            Callable[[str, str, str, int | None], None] | None
        ) = None,
    ) -> None:
        self._monotonic_ns = monotonic_ns or time.monotonic_ns
        self._wall_clock_ms = wall_clock_ms or (lambda: time.time_ns() // 1_000_000)
        self._thread_cpu_ns = thread_cpu_ns or getattr(time, "thread_time_ns", None)
        self._transition_observer = transition_observer
        self._lock = threading.RLock()
        self._armed_deadline_ns: int | None = None
        self._armed_window_ms: int | None = None
        self._armed_profile_mode: _ProfileMode | None = None
        self._record: _TaskTimingRecord | None = None

    def arm_next_task(
        self,
        window_ms: int,
        profile_mode: _ProfileMode = "timing",
    ) -> Mapping[str, object]:
        return self._arm(
            window_ms=window_ms,
            profile_mode=profile_mode,
            execution_id=None,
        )

    def arm_task(
        self,
        execution_id: str,
        window_ms: int,
        profile_mode: _ProfileMode = "timing",
    ) -> Mapping[str, object]:
        """Start one bounded capture for an already scope-verified Task."""

        if not isinstance(execution_id, str) or not execution_id:
            raise ValueError("timing capture requires an execution identity")
        return self._arm(
            window_ms=window_ms,
            profile_mode=profile_mode,
            execution_id=execution_id,
        )

    def _arm(
        self,
        *,
        window_ms: int,
        profile_mode: _ProfileMode,
        execution_id: str | None,
    ) -> Mapping[str, object]:
        if type(window_ms) is not int or not 1 <= window_ms <= _MAX_WINDOW_MS:
            raise ValueError("timing capture window is outside its bounded range")
        if profile_mode not in {"timing", "first-party-stacks"}:
            raise ValueError("timing capture profile mode is invalid")
        if (
            profile_mode == "first-party-stacks"
            and window_ms > _MAX_STACK_PROFILE_WINDOW_MS
        ):
            raise ValueError("stack timing capture window is outside its bounded range")
        now = self._monotonic_ns()
        with self._lock:
            self._expire_locked(now)
            record = self._record
            if record is not None:
                if record.state == "capturing":
                    if (
                        execution_id is not None
                        and record.execution_id == execution_id
                    ):
                        state = "active"
                    else:
                        state = "busy"
                    return {
                        "state": state,
                        "window_ms": window_ms,
                        "profile_mode": profile_mode,
                    }
                # A new explicit capture supersedes the retained completed
                # snapshot; retention is for reads only while no new capture
                # is requested.
                self._record = None
            if self._armed_deadline_ns is not None:
                return {
                    "state": "busy",
                    "window_ms": window_ms,
                    "profile_mode": profile_mode,
                }
            if execution_id is None:
                self._armed_deadline_ns = now + window_ms * 1_000_000
                self._armed_window_ms = window_ms
                self._armed_profile_mode = profile_mode
                return {
                    "state": "armed",
                    "window_ms": window_ms,
                    "profile_mode": profile_mode,
                }
            self._record = self._new_record(
                execution_id=execution_id,
                now=now,
                window_ms=window_ms,
                profile_mode=profile_mode,
            )
            return {
                "state": "active",
                "window_ms": window_ms,
                "profile_mode": profile_mode,
            }

    def _new_record(
        self,
        *,
        execution_id: str,
        now: int,
        window_ms: int,
        profile_mode: _ProfileMode,
    ) -> _TaskTimingRecord:
        return _TaskTimingRecord(
            execution_id=execution_id,
            captured_at_ns=now,
            captured_at_unix_ms=self._wall_clock_ms(),
            deadline_ns=now + window_ms * 1_000_000,
            monotonic_ns=self._monotonic_ns,
            wall_clock_ms=self._wall_clock_ms,
            transition_observer=self._transition_observer,
            worker_cpu_available=callable(self._thread_cpu_ns),
            thread_cpu_clock=(
                self._thread_cpu_ns if callable(self._thread_cpu_ns) else None
            ),
            profile=(
                _TaskProfileRecord()
                if profile_mode == "first-party-stacks"
                else None
            ),
        )

    @contextmanager
    def task_scope(self, execution_id: str) -> Iterator[bool]:
        record = self._claim_or_resume(execution_id)
        if record is None:
            yield False
            return
        worker_scope = self._start_worker_measurement(record)
        token = _CURRENT_RECORD.set(record)
        profile_scope = self._start_profile_scope(record)
        try:
            yield True
        finally:
            self._stop_profile_scope(record, profile_scope)
            self._finish_worker_measurement(record, worker_scope)
            _CURRENT_RECORD.reset(token)

    @contextmanager
    def observation_scope(self, execution_id: str) -> Iterator[bool]:
        """Attach exact-Task diagnostic reads without counting worker time."""

        try:
            now = self._monotonic_ns()
            with self._lock:
                self._expire_locked(now)
                record = self._record
                if (
                    record is None
                    or record.execution_id != execution_id
                    or record.state != "capturing"
                ):
                    record = None
        except Exception:
            record = None
        if record is None:
            yield False
            return
        record_token = _CURRENT_RECORD.set(record)
        origin_token = _CURRENT_PROBE_ORIGIN.set("diagnostic")
        try:
            yield True
        finally:
            _CURRENT_PROBE_ORIGIN.reset(origin_token)
            _CURRENT_RECORD.reset(record_token)

    def record_release_probe_for_execution(
        self,
        execution_id: str,
        *,
        resource: str,
        phase: str,
        outcome: str,
    ) -> None:
        """Append a content-free exact-Task release fact while capture is retained."""

        if (
            not isinstance(execution_id, str)
            or not execution_id
            or not all(
                isinstance(value, str) and _SAFE_CODE.fullmatch(value) is not None
                for value in (resource, phase, outcome)
            )
        ):
            return
        try:
            now = self._monotonic_ns()
            with self._lock:
                self._expire_locked(now)
                record = self._record
                if (
                    record is None
                    or record.execution_id != execution_id
                    or (
                        record.retain_until_ns is not None
                        and now > record.retain_until_ns
                    )
                ):
                    return
                with record.lock:
                    _append_release_probe(
                        record,
                        now=now,
                        resource=resource,
                        phase=phase,
                        outcome=outcome,
                    )
        except Exception:
            return

    def _start_worker_measurement(
        self,
        record: _TaskTimingRecord,
    ) -> tuple[int, int | None, int | None]:
        thread_id = threading.get_ident()
        try:
            started_ns = record.monotonic_ns()
        except Exception:
            started_ns = None
        cpu_started_ns = None
        cpu_clock = self._thread_cpu_ns
        if callable(cpu_clock):
            try:
                cpu_started_ns = cpu_clock()
            except Exception:
                pass
        with record.lock:
            record.worker_scope_count += 1
            record.active_worker_scopes += 1
            if started_ns is None:
                record.worker_measurement_available = False
            if record.worker_thread_id is None:
                record.worker_thread_id = thread_id
            elif record.worker_thread_id != thread_id:
                record.worker_cpu_available = False
            if cpu_started_ns is None:
                record.worker_cpu_available = False
        return thread_id, started_ns, cpu_started_ns

    def _finish_worker_measurement(
        self,
        record: _TaskTimingRecord,
        scope: tuple[int, int | None, int | None],
    ) -> None:
        thread_id, started_ns, cpu_started_ns = scope
        try:
            completed_ns = record.monotonic_ns()
        except Exception:
            completed_ns = None
        cpu_completed_ns = None
        cpu_clock = self._thread_cpu_ns
        if callable(cpu_clock) and cpu_started_ns is not None:
            try:
                cpu_completed_ns = cpu_clock()
            except Exception:
                pass
        with record.lock:
            record.active_worker_scopes = max(0, record.active_worker_scopes - 1)
            if started_ns is None or completed_ns is None:
                record.worker_measurement_available = False
                record.worker_cpu_available = False
                return
            clipped_start = max(record.captured_at_ns, started_ns)
            clipped_end = min(record.deadline_ns, max(started_ns, completed_ns))
            elapsed_ns = max(0, clipped_end - clipped_start)
            record.worker_wall_ns = min(
                _MAX_WINDOW_MS * 1_000_000,
                record.worker_wall_ns + elapsed_ns,
            )
            if completed_ns > record.deadline_ns:
                record.truncated = True
                record.worker_cpu_available = False
            if (
                record.worker_cpu_available
                and record.worker_thread_id == thread_id
                and cpu_started_ns is not None
                and cpu_completed_ns is not None
                and cpu_completed_ns >= cpu_started_ns
            ):
                record.worker_thread_cpu_ns = min(
                    _MAX_WINDOW_MS * 1_000_000,
                    record.worker_thread_cpu_ns
                    + (cpu_completed_ns - cpu_started_ns),
                )
            else:
                record.worker_cpu_available = False
            _expire_record(record, completed_ns)

    def complete(self, execution_id: str) -> None:
        try:
            now = self._monotonic_ns()
            with self._lock:
                self._expire_locked(now)
                record = self._record
                if (
                    record is not None
                    and record.execution_id == execution_id
                    and record.state == "capturing"
                ):
                    try:
                        completed_at_unix_ms = self._wall_clock_ms()
                    except Exception:
                        completed_at_unix_ms = record.captured_at_unix_ms + max(
                            0, (now - record.captured_at_ns) // 1_000_000
                        )
                    with record.lock:
                        record.state = "complete"
                        record.completed_at_unix_ms = completed_at_unix_ms
                        # Completion stops observation now, but a late host
                        # delivery must still be able to read the terminal
                        # timeline through the original capture window's tail.
                        record.retain_until_ns = (
                            record.deadline_ns + _RETAIN_MS * 1_000_000
                        )
                    self._signal_profile_stop(record)
        except Exception:
            return

    def record_timeline_event_for_execution(
        self,
        execution_id: str,
        stage: str,
        *,
        caller: str,
        outcome: str,
        attempt_ordinal: int | None = None,
        block_reason_code: str | None = None,
        critical: bool = False,
    ) -> None:
        """Record one content-free, task-bound diagnostic transition.

        This deliberately accepts only closed-code values.  The caller owns
        public-ref authorization; this owner only matches its internal Task
        identity and fails open when no bounded capture is active.
        """

        if not _valid_timeline_event(
            execution_id=execution_id,
            stage=stage,
            caller=caller,
            outcome=outcome,
            attempt_ordinal=attempt_ordinal,
            block_reason_code=block_reason_code,
            critical=critical,
        ):
            return
        try:
            now = self._monotonic_ns()
            with self._lock:
                self._expire_locked(now)
                record = self._record
                if record is None or record.execution_id != execution_id:
                    return
                with record.lock:
                    event = _record_timeline_event(
                        record,
                        now=now,
                        stage=stage,
                        caller=caller,
                        outcome=outcome,
                        attempt_ordinal=attempt_ordinal,
                        block_reason_code=block_reason_code,
                        critical=critical,
                    )
            if event is not None:
                _emit_timeline_transition(record, event)
        except Exception:
            return

    def stop(self) -> None:
        """Stop active diagnostics without joining the observed task worker."""

        try:
            with self._lock:
                self._armed_deadline_ns = None
                self._armed_window_ms = None
                self._armed_profile_mode = None
                record = self._record
                if record is not None:
                    self.complete(record.execution_id)
                    self._signal_profile_stop(record)
        except Exception:
            return

    def current_snapshot(self) -> tuple[str, Mapping[str, object]] | None:
        """Return the already-retained capture without consulting Task state."""

        try:
            with self._lock:
                record = self._record
                execution_id = None if record is None else record.execution_id
            if execution_id is None:
                return None
            snapshot = self.snapshot(execution_id)
            if snapshot is None:
                return None
            return execution_id, snapshot
        except Exception:
            return None

    def snapshot(self, execution_id: str) -> Mapping[str, object] | None:
        try:
            now = self._monotonic_ns()
            with self._lock:
                self._expire_locked(now)
                record = self._record
                if record is None or record.execution_id != execution_id:
                    return None
                with record.lock:
                    summary = _timing_summary(record)
                    return {
                        "state": record.state,
                        "captured_at_unix_ms": record.captured_at_unix_ms,
                        "completed_at_unix_ms": record.completed_at_unix_ms,
                        **summary,
                        "spans": tuple(
                            {
                                "sequence": item.sequence,
                                "stage": item.stage,
                                "started_offset_ms": item.started_offset_ms,
                                "duration_ms": item.duration_ms,
                                "outcome": item.outcome,
                            }
                            for item in record.spans
                        ),
                        "stage_aggregates": tuple(
                            {
                                "stage": item.stage,
                                "count": item.count,
                                "failed_count": item.failed_count,
                                "inclusive_wall_ms": (
                                    item.inclusive_wall_ns // 1_000_000
                                ),
                                "thread_cpu_available": (
                                    item.thread_cpu_available
                                ),
                                "inclusive_thread_cpu_ms": (
                                    item.inclusive_thread_cpu_ns // 1_000_000
                                    if item.thread_cpu_available
                                    else None
                                ),
                                "self_thread_cpu_ms": (
                                    item.self_thread_cpu_ns // 1_000_000
                                    if item.thread_cpu_available
                                    else None
                                ),
                            }
                            for item in record.stage_aggregates.values()
                        ),
                        "stage_aggregates_truncated": (
                            record.stage_aggregates_truncated
                        ),
                        "counters": tuple(
                            {
                                "operation": item.operation,
                                "count": item.count,
                                "total_ms": item.total_ns // 1_000_000,
                                "max_ms": item.max_ns // 1_000_000,
                            }
                            for item in record.counters.values()
                        ),
                        "probe_metrics": tuple(
                            {
                                "operation": item.operation,
                                "origin": item.origin,
                                "subject_sha256": item.subject_sha256,
                                "count": item.count,
                                "total_ms": item.total_ns // 1_000_000,
                                "max_ms": item.max_ns // 1_000_000,
                                "total_units": item.total_units,
                                "max_units": item.max_units,
                            }
                            for item in (
                                *record.probe_global_metrics.values(),
                                *record.probe_subject_metrics.values(),
                            )
                        ),
                        "probe_global_truncated": record.probe_global_truncated,
                        "probe_subject_truncated": record.probe_subject_truncated,
                        "canonical_json_callsites": tuple(
                            {
                                "origin": item.origin,
                                "module": item.module,
                                "function": item.function,
                                "line": item.line,
                                "count": item.count,
                                "total_output_bytes": item.total_output_bytes,
                            }
                            for item in record.canonical_json_callsites.values()
                        ),
                        "canonical_json_callsites_truncated": (
                            record.canonical_json_callsites_truncated
                        ),
                        "release_probes": tuple(
                            {
                                "sequence": item.sequence,
                                "resource": item.resource,
                                "phase": item.phase,
                                "outcome": item.outcome,
                                "offset_ms": item.offset_ms,
                            }
                            for item in record.release_probes
                        ),
                        "timeline": _timeline_snapshot(record),
                        "truncated": record.truncated,
                        "profile": _profile_snapshot(record.profile),
                    }
        except Exception:
            return None

    def _claim_or_resume(self, execution_id: str) -> _TaskTimingRecord | None:
        try:
            now = self._monotonic_ns()
            with self._lock:
                self._expire_locked(now)
                record = self._record
                if record is not None:
                    if (
                        record.execution_id == execution_id
                        and record.state == "capturing"
                    ):
                        return record
                    return None
                if self._armed_deadline_ns is None or now > self._armed_deadline_ns:
                    return None
                assert self._armed_window_ms is not None
                assert self._armed_profile_mode is not None
                window_ms = self._armed_window_ms
                profile_mode = self._armed_profile_mode
                self._armed_deadline_ns = None
                self._armed_window_ms = None
                self._armed_profile_mode = None
                record = self._new_record(
                    execution_id=execution_id,
                    now=now,
                    window_ms=window_ms,
                    profile_mode=profile_mode,
                )
                self._record = record
                return record
        except Exception:
            return None

    def _expire_locked(self, now: int) -> None:
        if self._armed_deadline_ns is not None and now > self._armed_deadline_ns:
            self._armed_deadline_ns = None
            self._armed_window_ms = None
            self._armed_profile_mode = None
        record = self._record
        if record is None:
            return
        with record.lock:
            _expire_record(record, now)
        if record.state != "capturing":
            self._signal_profile_stop(record)
        if record.retain_until_ns is not None and now > record.retain_until_ns:
            self._record = None

    def _start_profile_scope(
        self,
        record: _TaskTimingRecord,
    ) -> tuple[object, int, threading.Event] | None:
        profile = record.profile
        if profile is None:
            return None
        capture_token = object()
        stop = threading.Event()
        try:
            worker_id = threading.get_ident()
            with record.lock:
                if record.state != "capturing":
                    return None
                profile.scope_generation += 1
                generation = profile.scope_generation
                previous_stop = profile.sampler_stop
                profile.sampler_stop = stop
                profile.active_token = capture_token
            if previous_stop is not None:
                previous_stop.set()
            _activate_profile_lock_registry(capture_token, worker_id)
            sampler = threading.Thread(
                target=_sample_profile,
                args=(record, profile, capture_token, worker_id, generation, stop),
                name="workbench-first-party-stack-sampler",
                daemon=True,
            )
            sampler.start()
            return capture_token, generation, stop
        except Exception:
            try:
                stop.set()
                _deactivate_profile_lock_registry(capture_token)
            except Exception:
                pass
            return None

    @staticmethod
    def _stop_profile_scope(
        record: _TaskTimingRecord,
        scope: tuple[object, int, threading.Event] | None,
    ) -> None:
        if scope is None:
            return
        capture_token, generation, stop = scope
        try:
            stop.set()
            _deactivate_profile_lock_registry(capture_token)
            profile = record.profile
            if profile is None:
                return
            with record.lock:
                if profile.scope_generation == generation:
                    profile.sampler_stop = None
                    profile.active_token = None
        except Exception:
            return

    @staticmethod
    def _signal_profile_stop(record: _TaskTimingRecord) -> None:
        profile = record.profile
        if profile is None:
            return
        stop = profile.sampler_stop
        if stop is not None:
            stop.set()
        token = profile.active_token
        if token is not None:
            _deactivate_profile_lock_registry(token)


def _add_bounded_interval(
    intervals: list[tuple[int, int]],
    *,
    started_ns: int,
    completed_ns: int,
) -> bool:
    candidate_start = min(started_ns, completed_ns)
    candidate_end = max(started_ns, completed_ns)
    merged: list[tuple[int, int]] = []
    for current_start, current_end in sorted(
        (*intervals, (candidate_start, candidate_end)),
        key=lambda item: (item[0], item[1]),
    ):
        if not merged or current_start > merged[-1][1]:
            merged.append((current_start, current_end))
        else:
            previous_start, previous_end = merged[-1]
            merged[-1] = (previous_start, max(previous_end, current_end))
    if len(merged) > _MAX_TIMING_INTERVALS:
        return False
    intervals[:] = merged
    return True


def _timing_summary(record: _TaskTimingRecord) -> dict[str, int | None]:
    unavailable = {
        "worker_wall_ms": None,
        "worker_thread_cpu_ms": None,
        "provider_submit_and_wait_wall_ms": None,
        "unattributed_worker_wall_ms": None,
    }
    if (
        record.worker_scope_count == 0
        or record.active_worker_scopes != 0
        or not record.worker_measurement_available
        or record.provider_intervals_truncated
    ):
        return unavailable
    worker_wall_ms = min(
        _MAX_WINDOW_MS,
        max(0, record.worker_wall_ns // 1_000_000),
    )
    provider_wall_ns = sum(
        max(0, completed_ns - started_ns)
        for started_ns, completed_ns in record.provider_submit_and_wait_intervals
    )
    provider_wall_ms = min(
        worker_wall_ms,
        max(0, provider_wall_ns // 1_000_000),
    )
    worker_cpu_ms = (
        min(
            _MAX_WINDOW_MS,
            max(0, record.worker_thread_cpu_ns // 1_000_000),
        )
        if record.worker_cpu_available
        else None
    )
    return {
        "worker_wall_ms": worker_wall_ms,
        "worker_thread_cpu_ms": worker_cpu_ms,
        "provider_submit_and_wait_wall_ms": provider_wall_ms,
        "unattributed_worker_wall_ms": worker_wall_ms - provider_wall_ms,
    }


_FRAME_IDENTITY_CACHE_GUARD = threading.Lock()
_FRAME_IDENTITY_CACHE: dict[tuple[str, int, str, str], bool] = {}


def _module_source_suffix(module_name: str) -> tuple[str, ...]:
    relative = module_name.replace(".", "/").casefold()
    return (
        f"/{relative}.py",
        f"/{relative}.pyc",
        f"/{relative}/__init__.py",
        f"/{relative}/__init__.pyc",
    )


def _normalized_source(value: str) -> str:
    normalized = value.replace("\\", "/").casefold()
    return normalized if normalized.startswith("/") else "/" + normalized


def _verified_first_party_frame(frame: FrameType) -> _ProfileFrame | None:
    try:
        module_name = frame.f_globals.get("__name__")
        if (
            not isinstance(module_name, str)
            or len(module_name) > 128
            or _SAFE_MODULE.fullmatch(module_name) is None
        ):
            return None
        module = sys.modules.get(module_name)
        if not isinstance(module, ModuleType) or module.__dict__ is not frame.f_globals:
            return None
        module_file = getattr(module, "__file__", None)
        code_file = frame.f_code.co_filename
        if not isinstance(module_file, str) or not isinstance(code_file, str):
            return None
        cache_key = (module_name, id(module), module_file, code_file)
        with _FRAME_IDENTITY_CACHE_GUARD:
            verified = _FRAME_IDENTITY_CACHE.get(cache_key)
        if verified is None:
            suffixes = _module_source_suffix(module_name)
            verified = any(
                _normalized_source(module_file).endswith(suffix)
                for suffix in suffixes
            ) and any(
                _normalized_source(code_file).endswith(suffix)
                for suffix in suffixes
            )
            with _FRAME_IDENTITY_CACHE_GUARD:
                if len(_FRAME_IDENTITY_CACHE) >= 512:
                    _FRAME_IDENTITY_CACHE.clear()
                _FRAME_IDENTITY_CACHE[cache_key] = verified
        function = _COMPILER_FUNCTIONS.get(frame.f_code.co_name, frame.f_code.co_name)
        line = frame.f_lineno
        if (
            not verified
            or not isinstance(function, str)
            or _SAFE_FUNCTION.fullmatch(function) is None
            or type(line) is not int
            or not 0 < line <= 2_147_483_647
        ):
            return None
        return _ProfileFrame(module=module_name, function=function, line=line)
    except Exception:
        return None


def _safe_profile_stack(frame: FrameType | None) -> tuple[_ProfileFrame, ...]:
    frames: list[_ProfileFrame] = []
    current = frame
    for _ in range(_MAX_PROFILE_FRAME_WALK):
        if current is None:
            break
        safe = _verified_first_party_frame(current)
        if safe is not None and len(frames) < _MAX_PROFILE_FRAMES:
            frames.append(safe)
        current = current.f_back
    return tuple(frames)


def _profile_observation(
    role: str,
    frame: FrameType | None,
) -> tuple[str, str, tuple[_ProfileFrame, ...]]:
    frames = _safe_profile_stack(frame)
    return role, "observed" if frames else "unknown", frames


def _fold_profile_observation(
    profile: _TaskProfileRecord,
    *,
    role: str,
    state: str,
    frames: tuple[_ProfileFrame, ...],
    offset_ms: int,
) -> None:
    key = (
        role,
        state,
        tuple((item.module, item.function) for item in frames),
    )
    group = profile.groups.get(key)
    if group is None:
        if len(profile.groups) >= _MAX_PROFILE_GROUPS:
            victim_key, victim = min(
                profile.groups.items(),
                key=lambda item: (
                    item[1].sample_count,
                    item[1].last_offset_ms,
                ),
            )
            profile.groups.pop(victim_key)
            profile.profile_truncated = True
            profile.dropped_sample_count = min(
                _MAX_PROFILE_DROPS,
                profile.dropped_sample_count + victim.sample_count,
            )
            profile.evicted_observation_count = min(
                _MAX_PROFILE_DROPS,
                profile.evicted_observation_count + victim.sample_count,
            )
        profile.groups[key] = _ProfileGroup(
            role=role,
            state=state,
            frames=frames,
            sample_count=1,
            first_offset_ms=offset_ms,
            last_offset_ms=offset_ms,
            estimated_wall_ms=_PROFILE_INTERVAL_MS,
        )
        return
    group.frames = frames
    group.sample_count = min(_MAX_PROFILE_TICKS, group.sample_count + 1)
    group.last_offset_ms = offset_ms
    group.estimated_wall_ms = min(
        _MAX_WINDOW_MS,
        group.estimated_wall_ms + _PROFILE_INTERVAL_MS,
    )


def _sample_profile(
    record: _TaskTimingRecord,
    profile: _TaskProfileRecord,
    capture_token: object,
    worker_id: int,
    generation: int,
    stop: threading.Event,
) -> None:
    registry_drops_seen = 0
    try:
        while not stop.is_set():
            try:
                now = record.monotonic_ns()
            except Exception:
                with record.lock:
                    profile.dropped_sample_count = min(
                        _MAX_PROFILE_DROPS, profile.dropped_sample_count + 1
                    )
                    profile.profile_truncated = True
                return
            with record.lock:
                _expire_record(record, now)
                if (
                    record.state != "capturing"
                    or profile.scope_generation != generation
                    or profile.sample_count >= _MAX_PROFILE_TICKS
                ):
                    if profile.sample_count >= _MAX_PROFILE_TICKS:
                        profile.profile_truncated = True
                    return
                profile.sample_count += 1
                offset_ms = min(
                    _MAX_WINDOW_MS,
                    max(0, (now - record.captured_at_ns) // 1_000_000),
                )
                if profile.first_sample_offset_ms is None:
                    profile.first_sample_offset_ms = offset_ms
                profile.last_sample_offset_ms = offset_ms
            lock_snapshot = _profile_lock_snapshot(capture_token)
            current_frames = {}
            worker_frame = holder_frame = None
            try:
                current_frames = sys._current_frames()
                worker_frame = current_frames.get(worker_id)
                observations: list[
                    tuple[str, str, tuple[_ProfileFrame, ...]]
                ] = []
                if lock_snapshot.worker_wait_lock_id is None:
                    observations.append(_profile_observation("worker", worker_frame))
                else:
                    link = (
                        lock_snapshot.waiter_operation,
                        lock_snapshot.holder_operation,
                    )
                    if link in profile.lock_links or len(profile.lock_links) < 64:
                        profile.lock_links[link] = min(
                            2_147_483_647,
                            profile.lock_links.get(link, 0) + 1,
                        )
                    else:
                        profile.profile_truncated = True
                        profile.dropped_sample_count = min(
                            _MAX_PROFILE_DROPS,
                            profile.dropped_sample_count + 1,
                        )
                    observations.append(
                        _profile_observation("writer-lock-waiter", worker_frame)
                    )
                    holder_id = lock_snapshot.holder_thread_id
                    if holder_id is None or holder_id == worker_id:
                        observations.append(
                            ("holder-unobserved", "unobserved", ())
                        )
                    else:
                        holder_frame = current_frames.get(holder_id)
                        if holder_frame is None:
                            observations.append(
                                ("holder-unobserved", "unobserved", ())
                            )
                        else:
                            observations.append(
                                _profile_observation(
                                    "writer-lock-holder", holder_frame
                                )
                            )
            except Exception:
                observations = []
            finally:
                # Keep only projected coordinates, never live frames between ticks.
                current_frames.clear()
                worker_frame = holder_frame = None
            with record.lock:
                if profile.scope_generation != generation:
                    return
                new_registry_drops = max(
                    0, lock_snapshot.dropped_count - registry_drops_seen
                )
                registry_drops_seen = lock_snapshot.dropped_count
                profile.dropped_sample_count = min(
                    _MAX_PROFILE_DROPS,
                    profile.dropped_sample_count + new_registry_drops,
                )
                if new_registry_drops:
                    profile.profile_truncated = True
                if not observations:
                    profile.dropped_sample_count = min(
                        _MAX_PROFILE_DROPS, profile.dropped_sample_count + 1
                    )
                    profile.profile_truncated = True
                for role, state, frames in observations:
                    _fold_profile_observation(
                        profile,
                        role=role,
                        state=state,
                        frames=frames,
                        offset_ms=offset_ms,
                    )
                sample = _ProfileSample(
                    offset_ms=offset_ms,
                    observations=tuple(observations),
                )
                if len(profile.head_samples) < _MAX_PROFILE_HEAD_SAMPLES:
                    profile.head_samples.append(sample)
                profile.tail_samples.append(sample)
                if len(profile.tail_samples) > _MAX_PROFILE_TAIL_SAMPLES:
                    profile.tail_samples.pop(0)
            if stop.wait(_PROFILE_INTERVAL_MS / 1_000):
                return
    except Exception:
        with record.lock:
            profile.profile_truncated = True
            profile.dropped_sample_count = min(
                _MAX_PROFILE_DROPS, profile.dropped_sample_count + 1
            )
    finally:
        try:
            _deactivate_profile_lock_registry(capture_token)
        except Exception:
            pass


def _profile_snapshot(profile: _TaskProfileRecord | None) -> Mapping[str, object] | None:
    if profile is None:
        return None
    represented_sample_count = sum(
        group.sample_count
        for group in profile.groups.values()
        if group.role in {"worker", "writer-lock-waiter"}
    )
    return {
        "mode": "first-party-stacks",
        "grouping": "role-state-function-stack",
        "sample_interval_ms": _PROFILE_INTERVAL_MS,
        "sample_count": profile.sample_count,
        "represented_sample_count": represented_sample_count,
        "dropped_sample_count": profile.dropped_sample_count,
        "evicted_observation_count": profile.evicted_observation_count,
        "first_sample_offset_ms": profile.first_sample_offset_ms,
        "last_sample_offset_ms": profile.last_sample_offset_ms,
        "profile_truncated": profile.profile_truncated,
        "head_samples": tuple(
            _profile_sample_snapshot(sample) for sample in profile.head_samples
        ),
        "tail_samples": tuple(
            _profile_sample_snapshot(sample) for sample in profile.tail_samples
        ),
        "lock_links": tuple(
            {
                "waiter_operation": waiter_operation,
                "holder_operation": holder_operation,
                "sample_count": sample_count,
            }
            for (waiter_operation, holder_operation), sample_count
            in profile.lock_links.items()
        ),
        "groups": tuple(
            {
                "role": group.role,
                "state": group.state,
                "frames": tuple(
                    {
                        "module": frame.module,
                        "function": frame.function,
                        "line": frame.line,
                    }
                    for frame in group.frames
                ),
                "sample_count": group.sample_count,
                "first_offset_ms": group.first_offset_ms,
                "last_offset_ms": group.last_offset_ms,
                "estimated_wall_ms": group.estimated_wall_ms,
            }
            for group in profile.groups.values()
        ),
    }


def _profile_sample_snapshot(sample: _ProfileSample) -> Mapping[str, object]:
    return {
        "offset_ms": sample.offset_ms,
        "observations": tuple(
            {
                "role": role,
                "state": state,
                "frames": tuple(
                    {
                        "module": frame.module,
                        "function": frame.function,
                        "line": frame.line,
                    }
                    for frame in frames
                ),
            }
            for role, state, frames in sample.observations
        ),
    }


def _expire_record(record: _TaskTimingRecord, now: int) -> None:
    if record.state != "capturing" or now <= record.deadline_ns:
        return
    record.state = "expired"
    record.completed_at_unix_ms = record.captured_at_unix_ms + max(
        0, (record.deadline_ns - record.captured_at_ns) // 1_000_000
    )
    record.retain_until_ns = record.deadline_ns + _RETAIN_MS * 1_000_000


def _valid_timeline_event(
    *,
    execution_id: object,
    stage: object,
    caller: object,
    outcome: object,
    attempt_ordinal: object,
    block_reason_code: object,
    critical: object,
) -> bool:
    return bool(
        isinstance(execution_id, str)
        and execution_id
        and isinstance(stage, str)
        and _SAFE_CODE.fullmatch(stage) is not None
        and isinstance(caller, str)
        and _SAFE_CODE.fullmatch(caller) is not None
        and isinstance(outcome, str)
        and _SAFE_CODE.fullmatch(outcome) is not None
        and (
            attempt_ordinal is None
            or (
                type(attempt_ordinal) is int
                and 1 <= attempt_ordinal <= 2_147_483_647
            )
        )
        and (
            block_reason_code is None
            or (
                isinstance(block_reason_code, str)
                and _SAFE_CODE.fullmatch(block_reason_code) is not None
            )
        )
        and type(critical) is bool
    )


def _record_timeline_event(
    record: _TaskTimingRecord,
    *,
    now: int,
    stage: str,
    caller: str,
    outcome: str,
    attempt_ordinal: int | None,
    block_reason_code: str | None,
    critical: bool,
) -> _TimelineEvent | None:
    _expire_record(record, now)
    if record.state != "capturing":
        return None
    offset_ms = min(
        _MAX_WINDOW_MS,
        max(0, (now - record.captured_at_ns) // 1_000_000),
    )
    try:
        occurred_at_unix_ms = record.wall_clock_ms()
    except Exception:
        occurred_at_unix_ms = record.captured_at_unix_ms + offset_ms
    occurred_at_unix_ms = min(
        record.captured_at_unix_ms + _MAX_WINDOW_MS,
        max(record.captured_at_unix_ms, occurred_at_unix_ms),
    )

    aggregate = record.timeline_stage_counts.get(stage)
    if aggregate is None:
        if len(record.timeline_stage_counts) >= _MAX_TIMELINE_STAGE_COUNTS:
            _drop_timeline_event(record)
            return None
        aggregate = _TimelineStageCount(
            stage=stage,
            count=0,
            first_offset_ms=offset_ms,
            last_offset_ms=offset_ms,
            last_occurred_at_unix_ms=occurred_at_unix_ms,
            last_caller=caller,
            last_outcome=outcome,
            last_block_reason_code=block_reason_code,
        )
        record.timeline_stage_counts[stage] = aggregate
    aggregate.count = min(2_147_483_647, aggregate.count + 1)
    aggregate.last_offset_ms = offset_ms
    aggregate.last_occurred_at_unix_ms = occurred_at_unix_ms
    aggregate.last_caller = caller
    aggregate.last_outcome = outcome
    aggregate.last_block_reason_code = block_reason_code

    sequence = record.timeline_next_sequence
    record.timeline_next_sequence += 1
    event = _TimelineEvent(
        sequence=sequence,
        stage=stage,
        offset_ms=offset_ms,
        occurred_at_unix_ms=occurred_at_unix_ms,
        caller=caller,
        attempt_ordinal=attempt_ordinal,
        aggregate_count=aggregate.count,
        outcome=outcome,
        block_reason_code=block_reason_code,
        critical=critical,
    )
    if len(record.timeline_events) < _MAX_TIMELINE_EVENTS:
        record.timeline_events.append(event)
        return event
    if critical:
        for index, retained in enumerate(record.timeline_events):
            if not retained.critical:
                del record.timeline_events[index]
                record.timeline_events.append(event)
                _drop_timeline_event(record)
                return event
        # When every retained event is critical, preserve the newest critical
        # transition rather than silently losing a terminal tail event.
        del record.timeline_events[0]
        record.timeline_events.append(event)
        _drop_timeline_event(record)
        return event
    _drop_timeline_event(record)
    return event


def _emit_timeline_transition(
    record: _TaskTimingRecord,
    event: _TimelineEvent,
) -> None:
    observer = record.transition_observer
    if observer is None:
        return
    try:
        observer(
            record.execution_id,
            event.stage,
            event.outcome,
            event.attempt_ordinal,
        )
    except Exception:
        return


def _drop_timeline_event(record: _TaskTimingRecord) -> None:
    record.timeline_dropped_event_count = min(
        2_147_483_647,
        record.timeline_dropped_event_count + 1,
    )
    record.timeline_truncated = True
    record.truncated = True


def _append_release_probe(
    record: _TaskTimingRecord,
    *,
    now: int,
    resource: str,
    phase: str,
    outcome: str,
) -> None:
    if len(record.release_probes) >= _MAX_RELEASE_PROBES:
        record.truncated = True
        return
    record.release_probes.append(
        _ReleaseProbe(
            sequence=record.release_probe_next_sequence,
            resource=resource,
            phase=phase,
            outcome=outcome,
            offset_ms=min(
                _MAX_WINDOW_MS,
                max(0, (now - record.captured_at_ns) // 1_000_000),
            ),
        )
    )
    record.release_probe_next_sequence += 1


def _timeline_snapshot(record: _TaskTimingRecord) -> dict[str, object]:
    return {
        "schema_version": "1.0",
        "state": record.state,
        "started_at_unix_ms": record.captured_at_unix_ms,
        "completed_at_unix_ms": record.completed_at_unix_ms,
        "events": tuple(
            {
                "sequence": item.sequence,
                "stage": item.stage,
                "offset_ms": item.offset_ms,
                "occurred_at_unix_ms": item.occurred_at_unix_ms,
                "caller": item.caller,
                "attempt_ordinal": item.attempt_ordinal,
                "aggregate_count": item.aggregate_count,
                "outcome": item.outcome,
                "block_reason_code": item.block_reason_code,
            }
            for item in record.timeline_events
        ),
        "stage_counts": tuple(
            {
                "stage": item.stage,
                "count": item.count,
                "first_offset_ms": item.first_offset_ms,
                "last_offset_ms": item.last_offset_ms,
                "last_occurred_at_unix_ms": item.last_occurred_at_unix_ms,
                "last_caller": item.last_caller,
                "last_outcome": item.last_outcome,
                "last_block_reason_code": item.last_block_reason_code,
            }
            for item in record.timeline_stage_counts.values()
        ),
        "dropped_event_count": record.timeline_dropped_event_count,
        "truncated": record.timeline_truncated,
    }


def record_timeline_event(
    stage: str,
    *,
    caller: str,
    outcome: str,
    attempt_ordinal: int | None = None,
    block_reason_code: str | None = None,
    critical: bool = False,
) -> None:
    """Add one bounded transition to the current Task timing capture."""

    record = _CURRENT_RECORD.get()
    if record is None or not _valid_timeline_event(
        execution_id=record.execution_id,
        stage=stage,
        caller=caller,
        outcome=outcome,
        attempt_ordinal=attempt_ordinal,
        block_reason_code=block_reason_code,
        critical=critical,
    ):
        return
    try:
        now = record.monotonic_ns()
        event = None
        with record.lock:
            event = _record_timeline_event(
                record,
                now=now,
                stage=stage,
                caller=caller,
                outcome=outcome,
                attempt_ordinal=attempt_ordinal,
                block_reason_code=block_reason_code,
                critical=critical,
            )
        if event is not None:
            _emit_timeline_transition(record, event)
    except Exception:
        return


@contextmanager
def diagnostic_span(
    stage: str,
    *,
    caller: str,
    attempt_ordinal: int | None = None,
) -> Iterator[None]:
    """Capture a bounded begin/end timeline plus elapsed span when armed."""

    outcome = "completed"
    record_timeline_event(
        f"{stage}-begin",
        caller=caller,
        outcome="started",
        attempt_ordinal=attempt_ordinal,
    )
    try:
        with timing_span(stage):
            yield
    except BaseException:
        outcome = "failed"
        raise
    finally:
        record_timeline_event(
            f"{stage}-end",
            caller=caller,
            outcome=outcome,
            attempt_ordinal=attempt_ordinal,
        )


@contextmanager
def timing_span(stage: str) -> Iterator[None]:
    record = _CURRENT_RECORD.get()
    if record is None or not isinstance(stage, str) or _SAFE_CODE.fullmatch(stage) is None:
        yield
        return
    active = _start_timing_span(record, stage)
    if active is None:
        yield
        return
    outcome = "completed"
    try:
        yield
    except BaseException:
        outcome = "failed"
        raise
    finally:
        _finish_timing_span(record, active, outcome=outcome)


def _start_timing_span(
    record: _TaskTimingRecord,
    stage: str,
) -> tuple[int, _ActiveTimingSpan] | None:
    try:
        started_ns = record.monotonic_ns()
    except Exception:
        return None
    thread_cpu_started_ns = None
    cpu_clock = record.thread_cpu_clock
    if cpu_clock is not None:
        try:
            thread_cpu_started_ns = cpu_clock()
        except Exception:
            pass
    try:
        thread_id = threading.get_ident()
        active = _ActiveTimingSpan(
            stage=stage,
            started_ns=started_ns,
            thread_cpu_started_ns=thread_cpu_started_ns,
        )
        with record.lock:
            record.active_span_stacks.setdefault(thread_id, []).append(active)
        return thread_id, active
    except Exception:
        return None


def _finish_timing_span(
    record: _TaskTimingRecord,
    active_scope: tuple[int, _ActiveTimingSpan],
    *,
    outcome: str,
) -> None:
    thread_id, active = active_scope
    try:
        completed_ns = record.monotonic_ns()
    except Exception:
        completed_ns = None
    thread_cpu_completed_ns = None
    cpu_clock = record.thread_cpu_clock
    if cpu_clock is not None and active.thread_cpu_started_ns is not None:
        try:
            thread_cpu_completed_ns = cpu_clock()
        except Exception:
            pass
    try:
        with record.lock:
            stack = record.active_span_stacks.get(thread_id)
            parent = None
            if stack is not None:
                if stack and stack[-1] is active:
                    stack.pop()
                else:
                    try:
                        stack.remove(active)
                    except ValueError:
                        pass
                if stack:
                    parent = stack[-1]
                else:
                    record.active_span_stacks.pop(thread_id, None)

            inclusive_thread_cpu_ns = None
            if (
                active.thread_cpu_started_ns is not None
                and thread_cpu_completed_ns is not None
                and thread_cpu_completed_ns >= active.thread_cpu_started_ns
            ):
                inclusive_thread_cpu_ns = (
                    thread_cpu_completed_ns - active.thread_cpu_started_ns
                )
            if parent is not None:
                if inclusive_thread_cpu_ns is None:
                    parent.child_thread_cpu_available = False
                else:
                    parent.child_thread_cpu_ns = min(
                        _MAX_ACCUMULATED_NS,
                        parent.child_thread_cpu_ns + inclusive_thread_cpu_ns,
                    )

            if completed_ns is None:
                return
            if (
                active.stage == "provider.submit-and-wait"
                and record.state == "capturing"
            ):
                interval_start = max(record.captured_at_ns, active.started_ns)
                interval_end = min(
                    record.deadline_ns,
                    max(active.started_ns, completed_ns),
                )
                if not _add_bounded_interval(
                    record.provider_submit_and_wait_intervals,
                    started_ns=interval_start,
                    completed_ns=max(interval_start, interval_end),
                ):
                    record.provider_intervals_truncated = True
                    record.truncated = True
            _expire_record(record, completed_ns)
            if record.state != "capturing":
                return

            inclusive_wall_ns = max(0, completed_ns - active.started_ns)
            aggregate = record.stage_aggregates.get(active.stage)
            if aggregate is None:
                if len(record.stage_aggregates) >= _MAX_STAGE_AGGREGATES:
                    record.stage_aggregates_truncated = True
                    record.truncated = True
                else:
                    aggregate = _StageTimingAggregate(stage=active.stage)
                    record.stage_aggregates[active.stage] = aggregate
            if aggregate is not None:
                aggregate.count = min(2_147_483_647, aggregate.count + 1)
                if outcome == "failed":
                    aggregate.failed_count = min(
                        2_147_483_647, aggregate.failed_count + 1
                    )
                aggregate.inclusive_wall_ns = min(
                    _MAX_ACCUMULATED_NS,
                    aggregate.inclusive_wall_ns + inclusive_wall_ns,
                )
                occurrence_cpu_available = (
                    inclusive_thread_cpu_ns is not None
                    and active.child_thread_cpu_available
                    and active.child_thread_cpu_ns <= inclusive_thread_cpu_ns
                )
                aggregate.thread_cpu_available = (
                    aggregate.thread_cpu_available and occurrence_cpu_available
                )
                if occurrence_cpu_available:
                    assert inclusive_thread_cpu_ns is not None
                    aggregate.inclusive_thread_cpu_ns = min(
                        _MAX_ACCUMULATED_NS,
                        aggregate.inclusive_thread_cpu_ns
                        + inclusive_thread_cpu_ns,
                    )
                    aggregate.self_thread_cpu_ns = min(
                        _MAX_ACCUMULATED_NS,
                        aggregate.self_thread_cpu_ns
                        + inclusive_thread_cpu_ns
                        - active.child_thread_cpu_ns,
                    )

            if len(record.spans) >= _MAX_SPANS:
                record.truncated = True
            else:
                record.spans.append(
                    _TimingSpan(
                        sequence=record.next_sequence,
                        stage=active.stage,
                        started_offset_ms=max(
                            0,
                            (active.started_ns - record.captured_at_ns)
                            // 1_000_000,
                        ),
                        duration_ms=inclusive_wall_ns // 1_000_000,
                        outcome=outcome,
                    )
                )
                record.next_sequence += 1
    except Exception:
        return


def record_timing_operation(operation: str, duration_ns: int) -> None:
    record = _CURRENT_RECORD.get()
    if (
        record is None
        or not isinstance(operation, str)
        or _SAFE_CODE.fullmatch(operation) is None
        or type(duration_ns) is not int
        or duration_ns < 0
    ):
        return
    try:
        now = record.monotonic_ns()
        with record.lock:
            _expire_record(record, now)
            if record.state != "capturing":
                return
            counter = record.counters.get(operation)
            if counter is None:
                if len(record.counters) >= _MAX_COUNTERS:
                    record.truncated = True
                    return
                counter = _TimingCounter(operation=operation)
                record.counters[operation] = counter
            counter.count += 1
            counter.total_ns += duration_ns
            counter.max_ns = max(counter.max_ns, duration_ns)
    except Exception:
        return


def record_canonical_json_call(output_bytes: int) -> None:
    """Count one completed canonical JSON serialization at its callsite."""

    record = _CURRENT_RECORD.get()
    if record is None or type(output_bytes) is not int or output_bytes < 0:
        return
    try:
        with record.lock:
            if record.state != "capturing":
                return
            # Skip only the known digest wrappers; never walk an unbounded stack.
            caller = sys._getframe(2)
            for _ in range(_MAX_CANONICAL_CALLSITE_FRAME_WALK):
                if caller is None:
                    return
                module_name = caller.f_globals.get("__name__")
                function_name = caller.f_code.co_name
                is_wrapper = (module_name, function_name) in (
                    _CANONICAL_CALLSITE_WRAPPERS
                )
                if (
                    not is_wrapper
                    and function_name == "<lambda>"
                    and module_name in _CANONICAL_CALLSITE_LAMBDA_MODULES
                ):
                    parent = caller.f_back
                    is_wrapper = (
                        parent is not None
                        and parent.f_code.co_name == "_cached_immutable_digest"
                        and parent.f_globals.get("__name__")
                        == _CANONICAL_CALLSITE_CONTRACTS_MODULE
                    )
                if not is_wrapper:
                    break
                caller = caller.f_back
            if caller is None:
                return

            module_name = caller.f_globals.get("__name__")
            if (
                isinstance(module_name, str)
                and len(module_name) <= 128
                and (
                    module_name == _CANONICAL_CALLSITE_MODULE_PREFIX
                    or module_name.startswith(
                        f"{_CANONICAL_CALLSITE_MODULE_PREFIX}."
                    )
                )
            ):
                module = module_name
            else:
                module = "external"

            function = _COMPILER_FUNCTIONS.get(
                caller.f_code.co_name,
                caller.f_code.co_name,
            )
            if _SAFE_FUNCTION.fullmatch(function) is None:
                function = "unknown"
            line = caller.f_lineno
            if type(line) is not int or not 0 < line <= 2_147_483_647:
                return

            origin = _CURRENT_PROBE_ORIGIN.get()
            if origin not in {"business", "diagnostic"}:
                origin = "business"
            key = (origin, module, function, line)
            callsite = record.canonical_json_callsites.get(key)
            if callsite is None:
                if (
                    len(record.canonical_json_callsites)
                    >= _MAX_CANONICAL_JSON_CALLSITES
                ):
                    record.canonical_json_callsites_truncated = True
                    record.truncated = True
                    return
                callsite = _CanonicalJsonCallsite(
                    origin=origin,
                    module=module,
                    function=function,
                    line=line,
                )
                record.canonical_json_callsites[key] = callsite
            callsite.count = min(2_147_483_647, callsite.count + 1)
            callsite.total_output_bytes = min(
                _MAX_ACCUMULATED_NS,
                callsite.total_output_bytes + output_bytes,
            )
    except Exception:
        return


def record_probe_metric(
    operation: str,
    *,
    duration_ns: int = 0,
    units: int = 0,
) -> None:
    """Record bounded, content-free detail only for an armed Task capture."""

    record = _CURRENT_RECORD.get()
    origin = _CURRENT_PROBE_ORIGIN.get()
    subject_sha256 = _CURRENT_PROBE_SUBJECT.get()
    if (
        record is None
        or not isinstance(operation, str)
        or _SAFE_CODE.fullmatch(operation) is None
        or origin not in {"business", "diagnostic"}
        or (
            subject_sha256 is not None
            and re.fullmatch(r"[0-9a-f]{64}", subject_sha256) is None
        )
        or type(duration_ns) is not int
        or duration_ns < 0
        or type(units) is not int
        or units < 0
    ):
        return
    try:
        now = record.monotonic_ns()
        with record.lock:
            _expire_record(record, now)
            if record.state != "capturing":
                return
            global_key = (origin, operation)
            global_metric = record.probe_global_metrics.get(global_key)
            if global_metric is None:
                if len(record.probe_global_metrics) >= _MAX_GLOBAL_PROBE_METRICS:
                    record.probe_global_truncated = True
                    record.truncated = True
                else:
                    global_metric = _ProbeMetric(
                        operation=operation,
                        origin=origin,
                        subject_sha256=None,
                    )
                    record.probe_global_metrics[global_key] = global_metric
            if global_metric is not None:
                _update_probe_metric(global_metric, duration_ns=duration_ns, units=units)

            if subject_sha256 is not None:
                detail_key = (origin, operation, subject_sha256)
                detail_metric = record.probe_subject_metrics.get(detail_key)
                if detail_metric is None:
                    if (
                        len(record.probe_subject_metrics)
                        >= _MAX_SUBJECT_PROBE_METRICS
                    ):
                        record.probe_subject_truncated = True
                        record.truncated = True
                    else:
                        detail_metric = _ProbeMetric(
                            operation=operation,
                            origin=origin,
                            subject_sha256=subject_sha256,
                        )
                        record.probe_subject_metrics[detail_key] = detail_metric
                if detail_metric is not None:
                    _update_probe_metric(
                        detail_metric,
                        duration_ns=duration_ns,
                        units=units,
                    )
    except Exception:
        return


def probe_capture_active() -> bool:
    """Cheap gate for probe-only derivations such as hashed detail subjects."""

    record = _CURRENT_RECORD.get()
    return bool(record is not None and record.state == "capturing")


def _update_probe_metric(
    metric: _ProbeMetric,
    *,
    duration_ns: int,
    units: int,
) -> None:
    metric.count = min(2_147_483_647, metric.count + 1)
    metric.total_ns = min(
        _MAX_WINDOW_MS * 1_000_000,
        metric.total_ns + duration_ns,
    )
    metric.max_ns = max(metric.max_ns, duration_ns)
    metric.total_units = min(
        9_223_372_036_854_775_807,
        metric.total_units + units,
    )
    metric.max_units = max(metric.max_units, units)


@contextmanager
def probe_subject(subject_sha256: str) -> Iterator[None]:
    if re.fullmatch(r"[0-9a-f]{64}", subject_sha256) is None:
        yield
        return
    token = _CURRENT_PROBE_SUBJECT.set(subject_sha256)
    try:
        yield
    finally:
        _CURRENT_PROBE_SUBJECT.reset(token)


@contextmanager
def probe_operation(operation: str) -> Iterator[None]:
    if _CURRENT_RECORD.get() is None or _SAFE_CODE.fullmatch(operation) is None:
        yield
        return
    record = _CURRENT_RECORD.get()
    assert record is not None
    operation_token = _CURRENT_PROBE_OPERATION.set(operation)
    try:
        started = record.monotonic_ns()
    except Exception:
        started = None
    try:
        yield
    finally:
        _CURRENT_PROBE_OPERATION.reset(operation_token)
        if started is not None:
            try:
                completed = record.monotonic_ns()
            except Exception:
                pass
            else:
                record_probe_metric(
                    operation,
                    duration_ns=max(0, completed - started),
                )


def record_release_probe(
    resource: str,
    *,
    phase: str,
    outcome: str,
) -> None:
    record = _CURRENT_RECORD.get()
    if (
        record is None
        or not all(
            isinstance(value, str) and _SAFE_CODE.fullmatch(value) is not None
            for value in (resource, phase, outcome)
        )
    ):
        return
    try:
        now = record.monotonic_ns()
        with record.lock:
            if record.state == "capturing":
                _append_release_probe(
                    record,
                    now=now,
                    resource=resource,
                    phase=phase,
                    outcome=outcome,
                )
    except Exception:
        return


@contextmanager
def timing_operation(operation: str) -> Iterator[None]:
    if _CURRENT_RECORD.get() is None:
        yield
        return
    record = _CURRENT_RECORD.get()
    assert record is not None
    try:
        started = record.monotonic_ns()
    except Exception:
        yield
        return
    try:
        yield
    finally:
        try:
            completed = record.monotonic_ns()
        except Exception:
            pass
        else:
            record_timing_operation(operation, max(0, completed - started))


def timed(stage: str):
    if _SAFE_CODE.fullmatch(stage) is None:
        raise ValueError("timing stage code is invalid")

    def decorate(function: Callable[_P, _R]) -> Callable[_P, _R]:
        @wraps(function)
        def measured(*args: _P.args, **kwargs: _P.kwargs) -> _R:
            with timing_span(stage):
                return function(*args, **kwargs)

        return measured

    return decorate


def counted(operation: str):
    if _SAFE_CODE.fullmatch(operation) is None:
        raise ValueError("timing operation code is invalid")

    def decorate(function: Callable[_P, _R]) -> Callable[_P, _R]:
        @wraps(function)
        def measured(*args: _P.args, **kwargs: _P.kwargs) -> _R:
            with timing_operation(operation):
                return function(*args, **kwargs)

        return measured

    return decorate


def probed(operation: str):
    if _SAFE_CODE.fullmatch(operation) is None:
        raise ValueError("probe operation code is invalid")

    def decorate(function: Callable[_P, _R]) -> Callable[_P, _R]:
        @wraps(function)
        def measured(*args: _P.args, **kwargs: _P.kwargs) -> _R:
            with probe_operation(operation):
                return function(*args, **kwargs)

        return measured

    return decorate


__all__ = [
    "TaskTimingCaptureOwner",
    "counted",
    "diagnostic_span",
    "probe_operation",
    "probe_capture_active",
    "probe_subject",
    "probed",
    "record_canonical_json_call",
    "record_probe_metric",
    "record_release_probe",
    "record_timeline_event",
    "record_timing_operation",
    "timed",
    "timing_operation",
    "timing_span",
]
