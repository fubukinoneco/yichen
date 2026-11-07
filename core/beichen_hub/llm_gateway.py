from __future__ import annotations

import queue
import threading
import time
from collections import deque
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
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
    HubRuntimeError,
)
from .runtime_config import HubRuntimeConfig

if TYPE_CHECKING:
    from .xingshi_graph.recorder import XingshiRecorder


ProcessObserver = Callable[[dict[str, Any]], None]
CancellationCheck = Callable[[], bool]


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

    def full_restart(self) -> dict[str, Any]:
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
        run_id: RunId,
        invocation_id: InvocationId,
        request_id: str,
        abandon_callback: Callable[[InvocationId, str, str], bool],
    ) -> None:
        self.run_id = run_id
        self.invocation_id = invocation_id
        self.request_id = request_id
        self._abandon_callback = abandon_callback
        self._condition = threading.Condition()
        self._llm_task_id: str | None = None
        self._result: LLMInvocationResult | None = None
        self._error: HubRuntimeError | None = None

    @property
    def llm_task_id(self) -> str | None:
        with self._condition:
            return self._llm_task_id

    @property
    def done(self) -> bool:
        with self._condition:
            return self._result is not None or self._error is not None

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
        return self._abandon_callback(self.invocation_id, code, message)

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

    def _set_error(self, error: HubRuntimeError) -> None:
        with self._condition:
            if self._result is not None or self._error is not None:
                return
            self._error = error
            self._condition.notify_all()


@dataclass(slots=True)
class _PendingInvocation:
    run_id: RunId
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


@dataclass(slots=True)
class _Diagnostics:
    orphans: deque[OrphanEventSummary]
    orphan_total: int = 0
    router_failure: str | None = None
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

    def submit(
        self,
        request: LLMRequest,
        *,
        run_id: RunId,
        invocation_id: InvocationId | None = None,
    ) -> InvocationHandle:
        with self._lifecycle_lock:
            self._ensure_accepting()
            if request.stream:
                raise HubRuntimeError(
                    HUB_LLM_STREAMING_UNSUPPORTED,
                    "The first-stage LLM gateway supports non-streaming requests only.",
                )
            invocation_id = invocation_id or new_invocation_id()
            envelope = LLMReplyEnvelope(
                run_id=run_id,
                invocation_id=invocation_id,
                gateway_generation=self._generation,
                upstream_reply_to=request.reply_to,
                upstream_trace_id=request.trace_id,
            )
            routed_request = request.model_copy(
                update={
                    "trace_id": run_id,
                    "reply_to": {
                        "beichen_hub": envelope.model_dump(mode="json")
                    },
                },
                deep=True,
            )
            if self._recorder is not None:
                self._recorder.record_llm_request(
                    routed_request,
                    run_id=run_id,
                    invocation_id=invocation_id,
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
            )
            with self._pending_lock:
                if invocation_id in self._pending:
                    raise HubRuntimeError(
                        HUB_LLM_DUPLICATE_INVOCATION,
                        "The invocation ID is already pending.",
                    )
                self._pending[invocation_id] = pending

            try:
                task_id = self._core.submit(routed_request)
            except Exception as exc:
                with self._pending_lock:
                    self._pending.pop(invocation_id, None)
                core_code = (
                    exc.code if isinstance(exc, MessageProcessorError) else None
                )
                error = HubRuntimeError(
                    HUB_LLM_SUBMIT_FAILED,
                    "The LLM request could not be submitted.",
                    retryable=core_code in {"HEALTH-001", "QUEUE-001"},
                    details={"core_error_code": core_code},
                )
                handle._set_error(error)
                self._observe(
                    {
                        "event": "invocation.submit_failed",
                        "run_id": run_id,
                        "invocation_id": invocation_id,
                        "request_id": routed_request.request_id,
                        "core_error_code": core_code,
                        "exception_type": type(exc).__name__,
                        "exception_message": str(exc),
                    }
                )
                raise error from exc

            try:
                handle._bind_task_id(task_id)
                with self._pending_lock:
                    current = self._pending.get(invocation_id)
                    if current is not None:
                        if (
                            current.task_id is not None
                            and current.task_id != task_id
                        ):
                            raise ValueError(
                                "Core returned a task ID that conflicts with its event"
                            )
                        current.task_id = task_id
            except Exception as exc:
                self._abandon(
                    invocation_id,
                    HUB_LLM_EVENT_PROTOCOL_INVALID,
                    "The LLM invocation correlation was invalid.",
                )
                raise HubRuntimeError(
                    HUB_LLM_EVENT_PROTOCOL_INVALID,
                    "The LLM invocation correlation was invalid.",
                ) from exc
            return handle

    def invoke(
        self,
        request: LLMRequest,
        *,
        run_id: RunId,
        invocation_id: InvocationId | None = None,
        timeout: float | None = None,
        cancellation_check: CancellationCheck | None = None,
    ) -> LLMInvocationResult:
        handle = self.submit(
            request,
            run_id=run_id,
            invocation_id=invocation_id,
        )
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
            finally:
                if (
                    self._status == LLMGatewayStatus.RUNNING
                    and self._consumer_is_alive()
                ):
                    self._accepting = True

    def full_restart(self) -> dict[str, Any]:
        with self._lifecycle_lock:
            self._ensure_accepting()
            self._accepting = False
            self._fail_all_pending(
                HUB_LLM_CORE_RESTARTED,
                "LLM Core restarted before the invocation completed.",
            )
            self._generation += 1
            try:
                result = self._core.full_restart()
            except Exception:
                self._status = LLMGatewayStatus.FAILED
                raise
            if self._consumer_is_alive():
                self._accepting = True
            else:
                self._status = LLMGatewayStatus.FAILED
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

        result: LLMInvocationResult | None = None
        handle: InvocationHandle | None = None
        abandoned_terminal = False
        routed_abandoned = False
        with self._pending_lock:
            pending = self._pending.get(envelope.invocation_id)
            if pending is None:
                self._record_orphan(event, "unknown_invocation", envelope)
                return
            if (
                pending.run_id != envelope.run_id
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

            if not pending.abandoned and self._recorder is not None:
                self._recorder.record_llm_event(
                    event,
                    run_id=envelope.run_id,
                    invocation_id=envelope.invocation_id,
                )
            if len(pending.events) >= self._config.llm_event_history_limit:
                pending.events.popleft()
                pending.dropped_event_count += 1
            pending.events.append(event)
            terminal = event.event_type in {
                LLMEventType.TASK_COMPLETED,
                LLMEventType.TASK_FAILED,
            }
            if pending.abandoned:
                routed_abandoned = True
                pending.abandoned_event_count += 1
                if terminal:
                    abandoned_terminal = True
                    self._pending.pop(envelope.invocation_id, None)
            elif terminal:
                outcome = (
                    LLMInvocationOutcome.COMPLETED
                    if event.event_type == LLMEventType.TASK_COMPLETED
                    else LLMInvocationOutcome.FAILED
                )
                result = LLMInvocationResult(
                    run_id=pending.run_id,
                    invocation_id=pending.invocation_id,
                    llm_task_id=event.task_id,
                    request_id=event.request_id,
                    outcome=outcome,
                    terminal_event=event,
                    events=list(pending.events),
                    dropped_event_count=pending.dropped_event_count,
                )
                handle = pending.handle
                self._pending.pop(envelope.invocation_id, None)

        if abandoned_terminal:
            self._record_orphan(event, "abandoned_terminal", envelope)
        elif result is not None and handle is not None:
            handle._set_result(result)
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

    def _parse_envelope(
        self,
        event: LLMEvent,
    ) -> tuple[LLMReplyEnvelope | None, str]:
        reply_to = event.reply_to
        if not isinstance(reply_to, dict):
            return None, "missing_reply_envelope"
        payload = reply_to.get("beichen_hub")
        if not isinstance(payload, dict):
            return None, "missing_reply_envelope"
        try:
            return LLMReplyEnvelope.model_validate(payload), ""
        except ValidationError:
            return None, "invalid_reply_envelope"

    def _abandon(
        self,
        invocation_id: InvocationId,
        code: str,
        message: str,
    ) -> bool:
        handle: InvocationHandle | None = None
        task_id: str | None = None
        with self._pending_lock:
            pending = self._pending.get(invocation_id)
            if pending is None or pending.abandoned:
                return False
            pending.abandoned = True
            pending.abandon_code = code
            pending.abandon_message = message
            handle = pending.handle
            task_id = pending.task_id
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
        envelope: LLMReplyEnvelope | None = None,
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
            self._recorder.record_orphan_summary(
                summary.model_dump(mode="json")
            )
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
