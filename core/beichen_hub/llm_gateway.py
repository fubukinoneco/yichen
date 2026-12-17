from __future__ import annotations

import queue
import threading
import time
from collections import deque
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field, replace
from enum import StrEnum
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol

from pydantic import ValidationError

from core.llm_core import (
    EventType as LLMEventType,
    LLMCoreRuntime,
    LLMEvent,
    LLMRequest,
    MessageProcessorError,
)
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.runtime import CoreExecution, LLMCoreInFlightError

from .contracts import (
    InvocationId,
    LLMInvocationOutcome,
    LLMInvocationResult,
    LLMReplyEnvelope,
    OrphanEventSummary,
    RunId,
    new_invocation_id,
)
from .errors import (
    HUB_LLM_CORE_RESTARTED,
    HUB_LLM_DUPLICATE_INVOCATION,
    HUB_LLM_EVENT_PROTOCOL_INVALID,
    HUB_LLM_GATEWAY_NOT_RUNNING,
    HUB_LLM_GATEWAY_STOPPED,
    HUB_LLM_INVOCATION_TIMEOUT,
    HUB_LLM_OUTPUT_QUEUE_BOUNDED,
    HUB_LLM_ROUTER_FAILED,
    HUB_LLM_RUN_CANCELLED,
    HUB_LLM_STREAMING_UNSUPPORTED,
    HUB_LLM_SUBMIT_FAILED,
    HUB_XINGSHI_TRACE_WRITE_FAILED,
    HubRuntimeError,
)
from .runtime_config import HubRuntimeConfig
from .processor import current_run_model_scope
from .native_text_stream import NativeTextStream, NativeTextStreams

if TYPE_CHECKING:
    from .xingshi_graph.recorder import XingshiRecorder


ProcessObserver = Callable[[dict[str, Any]], None]
CancellationCheck = Callable[[], bool]
_TRACE_INVOCATIONS = 64
_TRACE_OBSERVATIONS = 256
_TRACE_CLOSE_SECONDS = 1.0


class _CoreRuntime(Protocol):
    runtime_config: Any

    def start(self) -> None:
        ...

    def stop(self) -> None:
        ...

    def submit(self, request: LLMRequest) -> str:
        ...

    def cancel(self, task_id: str) -> bool:
        ...

    def get_event(self, timeout: float | None = None) -> LLMEvent:
        ...

    def health_snapshot(self) -> dict[str, Any]:
        ...

    def reload_repair(self) -> dict[str, Any]:
        ...

    def full_restart(self, *, require_idle: bool = False) -> dict[str, Any]:
        ...


class LLMGatewayStatus(StrEnum):
    INITIALIZED = "initialized"
    STARTING = "starting"
    RUNNING = "running"
    STOPPING = "stopping"
    STOPPED = "stopped"
    FAILED = "failed"


class InvocationHandle:
    def __init__(
        self,
        *,
        run_id: RunId | None,
        invocation_id: InvocationId,
        request_id: str,
        abandon_callback: Callable[[InvocationHandle, str, str], bool],
    ) -> None:
        self.run_id = run_id
        self.invocation_id = invocation_id
        self.request_id = request_id
        self._abandon_callback = abandon_callback
        self._condition = threading.Condition()
        self._llm_task_id: str | None = None
        self._result: LLMInvocationResult | None = None
        self._error: HubRuntimeError | None = None
        self._private_terminal = False

    @property
    def llm_task_id(self) -> str | None:
        with self._condition:
            return self._llm_task_id

    @property
    def done(self) -> bool:
        with self._condition:
            return self._result is not None or self._error is not None or self._private_terminal

    def wait(self, timeout: float | None = None) -> LLMInvocationResult:
        with self._condition:
            completed = self._condition.wait_for(
                lambda: self._result is not None or self._error is not None,
                timeout=timeout,
            )
            if not completed:
                raise TimeoutError("LLM invocation did not complete before timeout")
            if self._error is not None:
                raise self._error
            if self._result is None:
                raise RuntimeError("invocation completed without a result")
            return self._result

    def abandon(
        self,
        *,
        code: str = HUB_LLM_RUN_CANCELLED,
        message: str = "The run stopped waiting for this LLM invocation.",
    ) -> bool:
        return self._abandon_callback(self, code, message)

    def _bind_task_id(self, task_id: str) -> None:
        with self._condition:
            if self._llm_task_id is not None and self._llm_task_id != task_id:
                raise ValueError("invocation received conflicting LLM task IDs")
            self._llm_task_id = task_id

    def _set_result(self, result: LLMInvocationResult) -> None:
        with self._condition:
            if self._result is not None or self._error is not None:
                return
            self._llm_task_id = result.llm_task_id
            self._result = result
            self._condition.notify_all()

    def _set_private_terminal(self) -> None:
        with self._condition:
            self._private_terminal = True
            self._condition.notify_all()

    def _set_error(self, error: HubRuntimeError) -> None:
        with self._condition:
            if self._result is not None or self._error is not None:
                return
            self._error = error
            self._condition.notify_all()


@dataclass(slots=True)
class _PendingInvocation:
    run_id: RunId | None
    invocation_id: InvocationId
    request_id: str
    gateway_generation: int
    handle: InvocationHandle
    events: deque[LLMEvent]
    task_id: str | None = None
    dropped_event_count: int = 0
    abandoned: bool = False
    abandon_code: str | None = None
    abandon_message: str | None = None
    abandoned_event_count: int = 0
    external_sink: Callable[[LLMEvent], None] | None = None
    native_text: NativeTextStream | None = None
    native_delta_observed: bool = False
    trace_lane: _BeichenTraceLane | None = None
    preparing_trace: bool = False


@dataclass(frozen=True, slots=True)
class _TraceEvent:
    run_id: RunId
    invocation_id: InvocationId
    event: LLMEvent
    terminal: bool


class _BeichenTraceLane:
    """The Core reader never waits for the full trace owner."""

    def __init__(self) -> None:
        self._changed = threading.Condition()
        self._items: deque[_TraceEvent | OrphanEventSummary] = deque()
        self._invocations = 0
        self._preparing = 0
        self._writing = False
        self._close_at: float | None = None

    def reserve_invocation(self) -> bool:
        with self._changed:
            if self._close_at is not None or self._invocations >= _TRACE_INVOCATIONS:
                return False
            self._invocations += 1
            self._preparing += 1
            return True

    def finish_request(self) -> None:
        with self._changed:
            self._preparing -= 1
            self._changed.notify_all()

    def release_invocation(self) -> None:
        with self._changed:
            self._invocations -= 1

    def accepting(self) -> bool:
        with self._changed:
            return self._close_at is None

    def offer(self, item: _TraceEvent | OrphanEventSummary) -> bool:
        terminal = isinstance(item, _TraceEvent) and item.terminal
        limit = _TRACE_OBSERVATIONS + (_TRACE_INVOCATIONS if terminal else 0)
        with self._changed:
            if self._close_at is not None or len(self._items) >= limit:
                return False
            # Each accepted invocation owns one terminal slot, even after its
            # business waiter has consumed the result.
            self._items.append(item)
            self._changed.notify()
            return True

    def take(self) -> _TraceEvent | OrphanEventSummary | None:
        with self._changed:
            self._changed.wait_for(lambda: self._items or self._close_at is not None)
            if not self._items:
                return None
            self._writing = True
            return self._items.popleft()

    def finish_write(self) -> None:
        with self._changed:
            self._writing = False
            self._changed.notify_all()

    def close(self) -> None:
        with self._changed:
            if self._close_at is None:
                self._close_at = time.monotonic() + _TRACE_CLOSE_SECONDS
            self._changed.notify_all()

    def outstanding(self, *, wait: bool = False) -> int:
        with self._changed:
            def pending() -> int:
                return len(self._items) + self._preparing + int(self._writing)

            if wait and self._close_at is not None:
                self._changed.wait_for(lambda: not pending(), max(0, self._close_at - time.monotonic()))
            return pending()


@dataclass(frozen=True, slots=True)
class _FurnaceReply:
    invocation_id: InvocationId
    gateway_generation: int
    run_id: None = None


@dataclass(slots=True)
class _Diagnostics:
    orphans: deque[OrphanEventSummary]
    orphan_total: int = 0
    router_failure: str | None = None
    trace_write_failures: int = 0
    trace_observations_unrecorded: int = 0
    trace_close_unconfirmed: int = 0
    lock: threading.Lock = field(default_factory=threading.Lock)


class LLMCoreGateway:
    component_name = "llm_core_gateway"

    def __init__(
        self,
        *,
        hub_config: HubRuntimeConfig,
        core_runtime: _CoreRuntime | None = None,
        core_config_dir: str | Path | None = None,
        process_observer: ProcessObserver | None = None,
        recorder: XingshiRecorder | None = None,
    ) -> None:
        if core_runtime is not None and core_config_dir is not None:
            raise ValueError(
                "core_runtime and core_config_dir cannot both be provided"
            )
        self._config = hub_config
        self._observer = process_observer
        self._recorder = recorder
        self._core: _CoreRuntime = core_runtime or LLMCoreRuntime(
            core_config_dir,
            process_observer=process_observer,
        )

        self._lifecycle_lock = threading.RLock()
        self._pending_lock = threading.RLock()
        self._status = LLMGatewayStatus.INITIALIZED
        self._accepting = False
        self._generation = 0
        self._consumer_stop = threading.Event()
        self._consumer: threading.Thread | None = None
        self._pending: dict[InvocationId, _PendingInvocation] = {}
        self._trace_lane: _BeichenTraceLane | None = None
        self._trace_worker: threading.Thread | None = None
        self._trace_sealed = False
        self.native_text_streams = NativeTextStreams()
        self._diagnostics = _Diagnostics(
            orphans=deque(maxlen=self._config.llm_orphan_history_limit)
        )

    @property
    def status(self) -> LLMGatewayStatus:
        with self._lifecycle_lock:
            return self._status

    @property
    def generation(self) -> int:
        with self._lifecycle_lock:
            return self._generation

    def start(self) -> None:
        with self._lifecycle_lock:
            if self._status == LLMGatewayStatus.RUNNING:
                return
            if self._status in {
                LLMGatewayStatus.STARTING,
                LLMGatewayStatus.STOPPING,
            }:
                raise HubRuntimeError(
                    HUB_LLM_GATEWAY_NOT_RUNNING,
                    "LLM gateway lifecycle transition is in progress.",
                    retryable=True,
                )
            if self._core.runtime_config.output_queue_size != 0:
                raise HubRuntimeError(
                    HUB_LLM_OUTPUT_QUEUE_BOUNDED,
                    "The first-stage LLM gateway requires an unbounded Core output queue.",
                )
            self._status = LLMGatewayStatus.STARTING
            self._generation += 1
            self._consumer_stop = threading.Event()
            self._trace_sealed = False
            with self._diagnostics.lock:
                self._diagnostics.router_failure = None
            try:
                self._core.start()
                consumer = threading.Thread(
                    target=self._consume_events,
                    name=f"beichen-llm-router-{self._generation}",
                    daemon=True,
                )
                self._consumer = consumer
                self._accepting = True
                self._status = LLMGatewayStatus.RUNNING
                consumer.start()
                self._trace_lane_locked()
            except Exception as exc:
                self._accepting = False
                self._status = LLMGatewayStatus.FAILED
                try:
                    self._core.stop()
                except Exception:
                    pass
                self._observe(
                    {
                        "event": "gateway.start_failed",
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )
                if isinstance(exc, HubRuntimeError):
                    raise
                raise HubRuntimeError(
                    HUB_LLM_GATEWAY_NOT_RUNNING,
                    "LLM gateway failed to start.",
                ) from exc

    def stop(self) -> None:
        with self._lifecycle_lock:
            if self._status in {
                LLMGatewayStatus.INITIALIZED,
                LLMGatewayStatus.STOPPED,
            }:
                self._status = LLMGatewayStatus.STOPPED
                return
            if self._status == LLMGatewayStatus.STOPPING:
                return
            self._accepting = False
            self._status = LLMGatewayStatus.STOPPING

        self._fail_all_pending(
            HUB_LLM_GATEWAY_STOPPED,
            "The LLM gateway stopped before the invocation completed.",
        )
        core_error: Exception | None = None
        try:
            self._core.stop()
        except Exception as exc:
            core_error = exc
        self._consumer_stop.set()
        consumer = self._consumer
        if consumer is not None and consumer is not threading.current_thread():
            consumer.join(timeout=max(1.0, self._config.llm_event_poll_seconds * 4))
        try:
            self.close_beichen_evidence()
        except HubRuntimeError as exc:
            trace_error = exc
        else:
            trace_error = None

        with self._lifecycle_lock:
            self._consumer = None
            self._status = (
                LLMGatewayStatus.FAILED
                if core_error is not None
                else LLMGatewayStatus.STOPPED
            )
        if core_error is not None:
            raise HubRuntimeError(
                HUB_LLM_GATEWAY_STOPPED,
                "LLM Core failed while the gateway was stopping.",
            ) from core_error
        if trace_error is not None:
            raise trace_error

    def close_beichen_evidence(self) -> None:
        """Seal only the Beichen trace lane before its SQLite owner closes."""
        with self._lifecycle_lock:
            self._trace_sealed = True
            lane = self._trace_lane
            worker = self._trace_worker
            if lane is None:
                return
            lane.close()
        pending = lane.outstanding(wait=True)
        if pending:
            with self._diagnostics.lock:
                self._diagnostics.trace_close_unconfirmed = pending
            raise HubRuntimeError(
                HUB_XINGSHI_TRACE_WRITE_FAILED,
                f"Beichen trace shutdown could not confirm {pending} writes.",
                details={"trace_writes_unconfirmed": pending},
            )
        if worker is not None and worker is not threading.current_thread():
            worker.join(timeout=0.05)

    def _trace_lane_locked(self) -> _BeichenTraceLane | None:
        if self._recorder is None or self._trace_sealed:
            return None
        previous = self._trace_lane
        worker = self._trace_worker
        if worker is not None and worker.is_alive():
            return previous if previous is not None and previous.accepting() else None
        if previous is not None and previous.outstanding():
            return None
        lane = _BeichenTraceLane()
        worker = threading.Thread(target=self._write_trace, args=(lane,), name="beichen-llm-trace", daemon=True)
        try:
            worker.start()
        except (RuntimeError, OSError):
            with self._diagnostics.lock:
                self._diagnostics.trace_write_failures += 1
            return None
        self._trace_lane, self._trace_worker = lane, worker
        return lane

    def submit(
        self,
        request: LLMRequest,
        *,
        run_id: RunId | None,
        invocation_id: InvocationId | None = None,
        execution: CoreExecution | None = None,
        _external_sink: Callable[[LLMEvent], None] | None = None,
        _native_text: NativeTextStream | None = None,
    ) -> InvocationHandle:
        if (run_id is None) != (_external_sink is not None):
            raise ValueError("a model submission must have one execution owner")
        if _native_text is not None and (
            _native_text.run_id != run_id or execution is None or execution.private
            or not execution.native_chat_stream or not request.stream
        ):
            raise ValueError("a native body preview must belong to its original chat invocation")
        run_scope = current_run_model_scope(run_id) if run_id is not None else None
        if execution is None and run_scope is not None:
            snapshot = run_scope.model_snapshot.routes
            if snapshot is None:
                raise HubRuntimeError(HUB_LLM_SUBMIT_FAILED, "The Run's original model admission is unavailable.")
            execution = CoreExecution(snapshot, still_authorized=lambda: not run_scope.is_cancelled())
        with self._lifecycle_lock:
            self._ensure_accepting()
            if request.stream and _external_sink is None and _native_text is None:
                raise HubRuntimeError(
                    HUB_LLM_STREAMING_UNSUPPORTED,
                    "Streaming requires a separately admitted local consumer.",
                )
            invocation_id = invocation_id or new_invocation_id()
            if run_id is None:
                reply_to = {"furnace_private": {"invocation_id": invocation_id, "gateway_generation": self._generation}}
            else:
                envelope = LLMReplyEnvelope(
                    run_id=run_id,
                    invocation_id=invocation_id,
                    gateway_generation=self._generation,
                    upstream_reply_to=request.reply_to,
                    upstream_trace_id=request.trace_id,
                )
                reply_to = {"beichen_hub": envelope.model_dump(mode="json")}
            routed_request = request.model_copy(
                update={
                    "trace_id": run_id,
                    "reply_to": reply_to,
                },
                deep=True,
            )
            handle = InvocationHandle(
                run_id=run_id,
                invocation_id=invocation_id,
                request_id=routed_request.request_id,
                abandon_callback=self._abandon,
            )
            pending = _PendingInvocation(
                run_id=run_id,
                invocation_id=invocation_id,
                request_id=routed_request.request_id,
                gateway_generation=self._generation,
                handle=handle,
                events=deque(),
                external_sink=_external_sink,
                native_text=_native_text,
            )
            with self._pending_lock:
                if invocation_id in self._pending:
                    raise HubRuntimeError(
                        HUB_LLM_DUPLICATE_INVOCATION,
                        "The invocation ID is already pending.",
                    )
                if self._recorder is not None and _external_sink is None:
                    lane = self._trace_lane_locked()
                    if lane is None or not lane.reserve_invocation():
                        raise HubRuntimeError(
                            HUB_XINGSHI_TRACE_WRITE_FAILED,
                            "The Beichen trace owner cannot admit this model request.",
                        )
                    pending.trace_lane = lane
                    pending.preparing_trace = True
                self._pending[invocation_id] = pending
            lane = pending.trace_lane
            if lane is None:
                return self._submit_prepared(pending, routed_request, execution)

        assert self._recorder is not None and run_id is not None
        try:
            try:
                self._recorder.record_llm_request(routed_request, run_id=run_id, invocation_id=invocation_id)
            except Exception as exc:
                with self._diagnostics.lock:
                    self._diagnostics.trace_write_failures += 1
                raise HubRuntimeError(
                    HUB_XINGSHI_TRACE_WRITE_FAILED,
                    "The model request was not submitted because its original trace could not be saved.",
                ) from exc
            finally:
                lane.finish_request()
            if run_scope is not None and run_scope.is_cancelled():
                raise HubRuntimeError(HUB_LLM_RUN_CANCELLED, "The original run no longer authorizes this invocation.")
        except BaseException:
            self._discard_pending(pending)
            raise
        with self._lifecycle_lock:
            try:
                if pending.gateway_generation != self._generation:
                    raise HubRuntimeError(HUB_LLM_CORE_RESTARTED, "The original gateway generation has ended.")
                self._ensure_accepting()
                with self._pending_lock:
                    if (self._pending.get(invocation_id) is not pending or pending.abandoned
                            or pending.trace_lane is not lane or not lane.accepting()):
                        raise HubRuntimeError(HUB_LLM_GATEWAY_NOT_RUNNING, "The original trace admission is no longer open.")
                    pending.preparing_trace = False
            except Exception:
                self._discard_pending(pending)
                raise
            return self._submit_prepared(pending, routed_request, execution)

    def _submit_prepared(
        self, pending: _PendingInvocation, routed_request: LLMRequest, execution: CoreExecution | None,
    ) -> InvocationHandle:
        try:
            task_id = (self._core.submit(routed_request) if execution is None else
                       self._core.submit(routed_request, execution=execution))
        except Exception as exc:
            self._discard_pending(pending)
            core_code = (exc.code if isinstance(exc, MessageProcessorError) else
                         exc.error.code if isinstance(exc, ProviderError) else None)
            error = HubRuntimeError(
                HUB_LLM_SUBMIT_FAILED,
                "The LLM request could not be submitted.",
                retryable=core_code in {"HEALTH-001", "QUEUE-001"},
                details={"core_error_code": core_code},
            )
            pending.handle._set_error(error)
            self._observe({
                "event": "invocation.submit_failed",
                "run_id": pending.run_id,
                "invocation_id": pending.invocation_id,
                "request_id": pending.request_id,
                "core_error_code": core_code,
                "exception_type": type(exc).__name__,
                **({"exception_message": str(exc)} if pending.external_sink is None else {}),
            })
            raise error from exc
        try:
            pending.handle._bind_task_id(task_id)
            with self._pending_lock:
                if self._pending.get(pending.invocation_id) is pending:
                    if pending.task_id is not None and pending.task_id != task_id:
                        raise ValueError("Core returned a task ID that conflicts with its event")
                    pending.task_id = task_id
        except Exception as exc:
            self._abandon(
                pending.handle,
                HUB_LLM_EVENT_PROTOCOL_INVALID,
                "The LLM invocation correlation was invalid.",
            )
            raise HubRuntimeError(
                HUB_LLM_EVENT_PROTOCOL_INVALID,
                "The LLM invocation correlation was invalid.",
                details={"core_task_id": task_id} if pending.external_sink is not None else None,
            ) from exc
        return pending.handle

    def _discard_pending(self, pending: _PendingInvocation) -> None:
        if pending.native_text is not None:
            pending.native_text.abandon(pending.invocation_id)
        with self._pending_lock:
            if self._pending.get(pending.invocation_id) is pending:
                self._pending.pop(pending.invocation_id)
                self._release_trace_slot(pending)

    @staticmethod
    def _release_trace_slot(pending: _PendingInvocation) -> None:
        lane = pending.trace_lane
        if lane is not None:
            pending.trace_lane = None
            lane.release_invocation()

    def submit_private(self, request: LLMRequest, execution: CoreExecution,
                       receive: Callable[[LLMEvent], None]) -> InvocationHandle:
        if not execution.private:
            raise ValueError("private dispatch requires an owner admission")
        return self.submit(request, run_id=None, execution=execution, _external_sink=receive)

    def invoke(
        self,
        request: LLMRequest,
        *,
        run_id: RunId,
        invocation_id: InvocationId | None = None,
        timeout: float | None = None,
        cancellation_check: CancellationCheck | None = None,
        execution: CoreExecution | None = None,
        _allow_native_text: bool = False,
    ) -> LLMInvocationResult:
        run_scope = current_run_model_scope(run_id)
        if cancellation_check is None and run_scope is not None:
            cancellation_check = run_scope.is_cancelled
        native_text = None
        if _allow_native_text and run_scope is not None and isinstance(self._core, LLMCoreRuntime):
            ingress_id = run_scope.trigger_event.source.external_event_id
            snapshot = run_scope.model_snapshot.routes
            if ingress_id and snapshot is not None and (execution is None or not execution.private):
                candidate = self.native_text_streams.find(run_id, ingress_id)
                if candidate is not None:
                    stream_request = request.model_copy(update={"stream": True})
                    authority = self._core.native_chat_stream_authority(snapshot, stream_request)
                    if authority is not None:
                        invocation_id = invocation_id or new_invocation_id()
                        if candidate.begin(invocation_id, lambda: not run_scope.is_cancelled() and authority()):
                            native_text, request = candidate, stream_request
                            execution = (CoreExecution(snapshot, still_authorized=lambda: not run_scope.is_cancelled(),
                                                       native_chat_stream=True) if execution is None else
                                         replace(execution, native_chat_stream=True))
        try:
            handle = self.submit(
                request, run_id=run_id, invocation_id=invocation_id, execution=execution,
                **({"_native_text": native_text} if native_text is not None else {}),
            )
        except BaseException:
            if native_text is not None and invocation_id is not None:
                native_text.abandon(invocation_id)
            raise
        configured_timeout = self._dynamic_invocation_timeout(request)
        wait_seconds = (
            configured_timeout
            if timeout is None
            else min(float(timeout), configured_timeout)
        )
        deadline = time.monotonic() + wait_seconds
        while True:
            if cancellation_check is not None and cancellation_check():
                if handle.abandon(
                    code=HUB_LLM_RUN_CANCELLED,
                    message="The run stopped waiting for the LLM invocation.",
                ):
                    raise HubRuntimeError(
                        HUB_LLM_RUN_CANCELLED,
                        "The run stopped waiting for the LLM invocation.",
                    )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                if handle.abandon(
                    code=HUB_LLM_INVOCATION_TIMEOUT,
                    message="The LLM invocation exceeded its wait timeout.",
                ):
                    raise HubRuntimeError(
                        HUB_LLM_INVOCATION_TIMEOUT,
                        "The LLM invocation exceeded its wait timeout.",
                        retryable=True,
                    )
                return handle.wait(timeout=0)
            try:
                return handle.wait(
                    timeout=min(
                        remaining,
                        self._config.llm_event_poll_seconds,
                    )
                )
            except TimeoutError:
                continue

    def invoke_stream(self, *_: Any, **__: Any) -> None:
        raise HubRuntimeError(
            HUB_LLM_STREAMING_UNSUPPORTED,
            "Streaming invocation is reserved for a later phase.",
        )

    def reload_repair(self) -> dict[str, Any]:
        with self._lifecycle_lock:
            self._ensure_accepting()
            self._accepting = False
            try:
                return self._core.reload_repair()
            except LLMCoreInFlightError as exc:
                return self._deferred_maintenance(
                    "reload_repair", exc.active_tasks, generation=exc.generation
                )
            finally:
                if (
                    self._status == LLMGatewayStatus.RUNNING
                    and self._consumer_is_alive()
                ):
                    self._accepting = True

    def full_restart(self, *, require_idle: bool = False) -> dict[str, Any]:
        with self._lifecycle_lock:
            self._ensure_accepting()
            if require_idle:
                with self._pending_lock:
                    pending = len(self._pending)
                if pending:
                    return self._deferred_maintenance("full_restart", pending)
            self._accepting = False
            if not require_idle:
                self._fail_all_pending(
                    HUB_LLM_CORE_RESTARTED,
                    "LLM Core restarted before the invocation completed.",
                )
                self._generation += 1
            try:
                result = (
                    self._core.full_restart(require_idle=True)
                    if require_idle else self._core.full_restart()
                )
            except LLMCoreInFlightError as exc:
                self._accepting = self._consumer_is_alive()
                return self._deferred_maintenance(
                    "full_restart", exc.active_tasks, generation=exc.generation
                )
            except Exception:
                self._status = LLMGatewayStatus.FAILED
                raise
            if require_idle:
                self._generation += 1
            if self._consumer_is_alive():
                self._accepting = True
            else:
                self._status = LLMGatewayStatus.FAILED
            return result

    @staticmethod
    def _deferred_maintenance(
        action: str, active_tasks: int, *, generation: int | None = None,
    ) -> dict[str, Any]:
        result = {
            "action": action,
            "status": "deferred_inflight",
            "active_tasks": active_tasks,
        }
        if generation is not None:
            result["generation"] = generation
        return result

    def _dynamic_invocation_timeout(self, request: LLMRequest) -> float:
        """Return the configured per-model wait budget.

        Runtime speed is not derivable from prompt or token counts, especially
        for local models. Callers may still pass an explicit shorter timeout.
        """
        del request
        return float(self._config.llm_invocation_timeout_seconds)

    def health(self) -> Mapping[str, Any]:
        with self._lifecycle_lock:
            status = self._status
            accepting = self._accepting
            generation = self._generation
            consumer_alive = self._consumer_is_alive()
        with self._pending_lock:
            pending_count = len(self._pending)
            abandoned_count = sum(
                pending.abandoned for pending in self._pending.values()
            )
        with self._diagnostics.lock:
            recent_orphans = [
                summary.model_dump(mode="json")
                for summary in self._diagnostics.orphans
            ]
            orphan_total = self._diagnostics.orphan_total
            router_failure = self._diagnostics.router_failure
            trace = {
                "write_failures": self._diagnostics.trace_write_failures,
                "observations_unrecorded": self._diagnostics.trace_observations_unrecorded,
                "close_writes_unconfirmed": self._diagnostics.trace_close_unconfirmed,
            }
        try:
            core_health = self._core.health_snapshot()
        except Exception as exc:
            core_health = {
                "status": "failed",
                "error": type(exc).__name__,
            }

        effective_status = status.value
        if status == LLMGatewayStatus.RUNNING and not consumer_alive:
            effective_status = LLMGatewayStatus.FAILED.value
        elif (
            status == LLMGatewayStatus.RUNNING
            and core_health.get("status") == "degraded"
        ):
            effective_status = "degraded"
        return {
            "status": effective_status,
            "accepting": accepting,
            "generation": generation,
            "consumer_alive": consumer_alive,
            "pending_invocations": pending_count,
            "abandoned_invocations": abandoned_count,
            "orphan_total": orphan_total,
            "recent_orphans": recent_orphans,
            "router_failure": router_failure,
            "beichen_trace": trace,
            "core": core_health,
        }

    def orphan_summaries(self) -> tuple[OrphanEventSummary, ...]:
        with self._diagnostics.lock:
            return tuple(self._diagnostics.orphans)

    def _consume_events(self) -> None:
        try:
            while True:
                try:
                    event = self._core.get_event(
                        timeout=self._config.llm_event_poll_seconds
                    )
                except queue.Empty:
                    if self._consumer_stop.is_set():
                        return
                    continue
                self._route_event(event)
        except Exception as exc:
            self._router_failed(exc)

    def _route_event(self, event: LLMEvent) -> None:
        envelope, reason = self._parse_envelope(event)
        if envelope is None:
            self._record_orphan(event, reason)
            return
        with self._lifecycle_lock:
            current_generation = self._generation
        if envelope.gateway_generation != current_generation:
            self._record_orphan(event, "gateway_generation_mismatch", envelope)
            return

        handle: InvocationHandle | None = None
        abandoned_terminal = False
        routed_abandoned = False
        external_sink = None
        private_terminal = False
        with self._pending_lock:
            pending = self._pending.get(envelope.invocation_id)
            if pending is None:
                self._record_orphan(event, "unknown_invocation", envelope)
                return
            if pending.preparing_trace:
                self._record_orphan(event, "unsubmitted_invocation", envelope)
                return
            if (
                pending.gateway_generation != envelope.gateway_generation
                or pending.run_id != envelope.run_id
                or pending.request_id != event.request_id
                or event.trace_id != envelope.run_id
            ):
                self._record_orphan(event, "correlation_mismatch", envelope)
                return
            if pending.task_id is not None and pending.task_id != event.task_id:
                self._record_orphan(event, "task_id_mismatch", envelope)
                return
            if pending.task_id is None:
                pending.task_id = event.task_id
                pending.handle._bind_task_id(event.task_id)

            external_sink = pending.external_sink
            observe_trace = True
            if (native := pending.native_text) is not None:
                if not pending.abandoned:
                    try:
                        native.receive(pending.invocation_id, event)
                    except Exception:
                        native.abandon(pending.invocation_id)
                if event.event_type == LLMEventType.STREAM_DELTA:
                    # Keep first-delta timing, never provisional provider text.
                    observe_trace = not pending.native_delta_observed
                    pending.native_delta_observed = True
                if event.event_type in {LLMEventType.STREAM_DELTA, LLMEventType.STREAM_ITEM_ADDED,
                                        LLMEventType.STREAM_RESET}:
                    event = event.model_copy(update={"data": {}})
            if external_sink is None and observe_trace:
                if len(pending.events) >= self._config.llm_event_history_limit:
                    pending.events.popleft()
                    pending.dropped_event_count += 1
                pending.events.append(event)
            terminal = event.event_type in {
                LLMEventType.TASK_COMPLETED,
                LLMEventType.TASK_FAILED,
            }
            if observe_trace and not pending.abandoned and (lane := pending.trace_lane) is not None:
                assert pending.run_id is not None
                if lane.offer(_TraceEvent(pending.run_id, pending.invocation_id, event, terminal)):
                    if terminal:
                        pending.trace_lane = None  # The trace item owns this slot until its write settles.
                else:
                    self._note_unrecorded_observation()
            if pending.abandoned:
                routed_abandoned = True
                pending.abandoned_event_count += 1
                if terminal:
                    abandoned_terminal = True
            elif terminal:
                outcome = (
                    LLMInvocationOutcome.COMPLETED
                    if event.event_type == LLMEventType.TASK_COMPLETED
                    else LLMInvocationOutcome.FAILED
                )
                if external_sink is not None:
                    private_terminal = True
                else:
                    # Correlated provider evidence, not the diagnostic write,
                    # settles the original waiter before timeout/cancel can win.
                    pending.handle._set_result(LLMInvocationResult(
                        run_id=pending.run_id,
                        invocation_id=pending.invocation_id,
                        llm_task_id=event.task_id,
                        request_id=event.request_id,
                        outcome=outcome,
                        terminal_event=event,
                        events=list(pending.events),
                        dropped_event_count=pending.dropped_event_count,
                    ))
                handle = pending.handle
            if terminal:
                self._pending.pop(envelope.invocation_id, None)
                self._release_trace_slot(pending)

        if external_sink is not None:
            # The private owner queues bounded in-memory evidence only. A copy
            # or a caller's IPC wait must not run on the sole Core event reader.
            try:
                external_sink(event)
            except Exception as exc:
                self._observe({"event": "invocation.private_delivery_failed", "exception_type": type(exc).__name__})
        if abandoned_terminal:
            self._record_orphan(event, "abandoned_terminal", envelope)
        elif private_terminal and handle is not None:
            handle._set_private_terminal()
        self._observe(
            {
                "event": "event.routed",
                "run_id": envelope.run_id,
                "invocation_id": envelope.invocation_id,
                "request_id": event.request_id,
                "task_id": event.task_id,
                "event_type": event.event_type.value,
                "sequence": event.sequence,
                "attempt": event.attempt,
                "abandoned": routed_abandoned,
            }
        )

    def _write_trace(self, lane: _BeichenTraceLane) -> None:
        recorder = self._recorder
        assert recorder is not None
        while (item := lane.take()) is not None:
            try:
                try:
                    if isinstance(item, _TraceEvent):
                        recorder.record_llm_event(
                            item.event, run_id=item.run_id, invocation_id=item.invocation_id,
                        )
                    else:
                        recorder.record_orphan_summary(item.model_dump(mode="json"))
                except Exception:
                    # Metadata failure does not change a physical provider outcome.
                    with self._diagnostics.lock:
                        self._diagnostics.trace_write_failures += 1
            finally:
                if isinstance(item, _TraceEvent) and item.terminal:
                    lane.release_invocation()
                lane.finish_write()

    def _note_unrecorded_observation(self) -> None:
        with self._diagnostics.lock:
            self._diagnostics.trace_observations_unrecorded += 1

    def _parse_envelope(
        self,
        event: LLMEvent,
    ) -> tuple[LLMReplyEnvelope | _FurnaceReply | None, str]:
        reply_to = event.reply_to
        if not isinstance(reply_to, dict):
            return None, "missing_reply_envelope"
        if reply_to.keys() == {"furnace_private"}:
            private = reply_to["furnace_private"]
            if (type(private) is not dict or private.keys() != {"invocation_id", "gateway_generation"}
                    or type(private["invocation_id"]) is not str or type(private["gateway_generation"]) is not int):
                return None, "invalid_reply_envelope"
            return _FurnaceReply(private["invocation_id"], private["gateway_generation"]), ""
        payload = reply_to.get("beichen_hub")
        if not isinstance(payload, dict):
            return None, "missing_reply_envelope"
        try:
            return LLMReplyEnvelope.model_validate(payload), ""
        except ValidationError:
            return None, "invalid_reply_envelope"

    def _abandon(
        self,
        original: InvocationHandle,
        code: str,
        message: str,
    ) -> bool:
        handle: InvocationHandle | None = None
        task_id: str | None = None
        invocation_id = original.invocation_id
        with self._pending_lock:
            pending = self._pending.get(invocation_id)
            if pending is None or pending.handle is not original or pending.abandoned:
                return False
            pending.abandoned = True
            pending.abandon_code = code
            pending.abandon_message = message
            handle = pending.handle
            task_id = pending.task_id
            if pending.native_text is not None:
                pending.native_text.abandon(invocation_id)
        core_cancelled = False
        cancel_error: str | None = None
        if task_id is not None:
            try:
                core_cancelled = self._core.cancel(task_id)
            except Exception as exc:
                cancel_error = f"{type(exc).__name__}: {exc}"
        error = HubRuntimeError(
            code, message, retryable=code == HUB_LLM_INVOCATION_TIMEOUT
        )
        handle._set_error(error)
        self._observe(
            {
                "event": "invocation.abandoned",
                "run_id": handle.run_id,
                "invocation_id": invocation_id,
                "request_id": handle.request_id,
                "error_code": code,
                "llm_task_id": task_id,
                "core_cancelled": core_cancelled,
                "core_cancel_error": cancel_error,
            }
        )
        return True

    def _fail_all_pending(self, code: str, message: str) -> None:
        with self._pending_lock:
            pending = list(self._pending.values())
            self._pending.clear()
            for item in pending:
                self._release_trace_slot(item)
        for item in pending:
            if item.native_text is not None:
                item.native_text.abandon(item.invocation_id)
            item.handle._set_error(HubRuntimeError(code, message))
            self._observe(
                {
                    "event": "invocation.failed_by_gateway",
                    "run_id": item.run_id,
                    "invocation_id": item.invocation_id,
                    "request_id": item.request_id,
                    "task_id": item.task_id,
                    "error_code": code,
                    "was_abandoned": item.abandoned,
                }
            )

    def _record_orphan(
        self,
        event: LLMEvent,
        reason: str,
        envelope: LLMReplyEnvelope | _FurnaceReply | None = None,
    ) -> None:
        summary = OrphanEventSummary(
            reason=reason,
            event_type=event.event_type.value,
            task_id=event.task_id,
            request_id=event.request_id,
            run_id=envelope.run_id if envelope else None,
            invocation_id=envelope.invocation_id if envelope else None,
            gateway_generation=(
                envelope.gateway_generation if envelope else None
            ),
            error_code=event.error.code if event.error else None,
        )
        with self._diagnostics.lock:
            self._diagnostics.orphan_total += 1
            self._diagnostics.orphans.append(summary)
        if self._recorder is not None:
            lane = self._trace_lane
            if lane is None or not lane.offer(summary):
                self._note_unrecorded_observation()
        self._observe(
            {
                "event": "event.orphaned",
                **summary.model_dump(mode="json"),
            }
        )

    def _router_failed(self, exc: Exception) -> None:
        with self._diagnostics.lock:
            self._diagnostics.router_failure = (
                f"{type(exc).__name__}: {exc}"
            )
        with self._lifecycle_lock:
            self._accepting = False
            self._status = LLMGatewayStatus.FAILED
        self._fail_all_pending(
            HUB_LLM_ROUTER_FAILED,
            "The LLM event consumer stopped unexpectedly.",
        )
        self._observe(
            {
                "event": "router.failed",
                "exception_type": type(exc).__name__,
                "exception_message": str(exc),
            }
        )
        try:
            self._core.stop()
        except Exception as stop_exc:
            self._observe(
                {
                    "event": "router.core_stop_failed",
                    "exception_type": type(stop_exc).__name__,
                    "exception_message": str(stop_exc),
                }
            )

    def _ensure_accepting(self) -> None:
        if (
            self._status != LLMGatewayStatus.RUNNING
            or not self._accepting
            or not self._consumer_is_alive()
        ):
            raise HubRuntimeError(
                HUB_LLM_GATEWAY_NOT_RUNNING,
                "LLM gateway is not accepting invocations.",
                retryable=True,
            )

    def _consumer_is_alive(self) -> bool:
        return self._consumer is not None and self._consumer.is_alive()

    def _observe(self, payload: dict[str, Any]) -> None:
        if self._observer is None:
            return
        try:
            self._observer({"component": "beichen.llm_gateway", **payload})
        except Exception:
            return
