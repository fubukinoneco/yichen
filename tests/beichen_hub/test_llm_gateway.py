from __future__ import annotations

import queue
import threading
import time
from datetime import datetime, timezone
from types import SimpleNamespace
from typing import Any

import pytest

from core.beichen_hub import (
    HubRuntimeConfig,
    HubRuntimeError,
    LLMCoreGateway,
    LLMGatewayStatus,
    LLMInvocationOutcome,
)
from core.beichen_hub.contracts import new_invocation_id, new_run_id
from core.llm_core import (
    ChatMessage,
    ChatOutput,
    ContentPart,
    ErrorInfo,
    EventType,
    LLMEvent,
    LLMInput,
    LLMRequest,
    LLMRoute,
    Operation,
    TextOutputItem,
    TimingInfo,
)
from core.llm_core.llm_message_processor import MessageProcessorError


def hub_config(**updates: Any) -> HubRuntimeConfig:
    values = {
        "llm_event_poll_seconds": 0.005,
        "llm_invocation_timeout_seconds": 0.1,
        "llm_event_history_limit": 3,
        "llm_orphan_history_limit": 2,
    }
    values.update(updates)
    return HubRuntimeConfig(**values)


def request(*, reply_to: Any = None) -> LLMRequest:
    return LLMRequest(
        trace_id="upstream-trace",
        reply_to=reply_to,
        route=LLMRoute(channel_id="channel", model_id="model"),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="hello")],
                )
            ]
        ),
    )


class FakeCore:
    def __init__(self, *, output_queue_size: int = 0) -> None:
        self.runtime_config = SimpleNamespace(
            output_queue_size=output_queue_size
        )
        self.events: queue.Queue[LLMEvent] = queue.Queue()
        self.requests: list[tuple[str, LLMRequest]] = []
        self.started = False
        self.stopped = False
        self.immediate_failure = False
        self.submit_error: Exception | None = None
        self.fail_get_event = threading.Event()
        self.reload_count = 0
        self.restart_count = 0
        self.cancelled: list[str] = []

    def start(self) -> None:
        self.started = True
        self.stopped = False

    def stop(self) -> None:
        self.started = False
        self.stopped = True

    def submit(self, value: LLMRequest) -> str:
        if self.submit_error is not None:
            raise self.submit_error
        task_id = f"task-{len(self.requests) + 1}"
        self.requests.append((task_id, value))
        if self.immediate_failure:
            self.events.put(
                self.make_event(
                    task_id,
                    value,
                    EventType.TASK_FAILED,
                    error=ErrorInfo(
                        code="MANAGER-002",
                        module="MANAGER",
                        message="missing model",
                    ),
                )
            )
        return task_id

    def cancel(self, task_id: str) -> bool:
        self.cancelled.append(task_id)
        return any(candidate == task_id for candidate, _ in self.requests)

    def get_event(self, timeout: float | None = None) -> LLMEvent:
        if self.fail_get_event.is_set():
            raise RuntimeError("router read failed")
        return self.events.get(timeout=timeout)

    def health_snapshot(self) -> dict[str, Any]:
        return {
            "status": "healthy" if self.started else "stopped",
            "runtime": {"running": self.started},
        }

    def reload_repair(self) -> dict[str, Any]:
        self.reload_count += 1
        return {"action": "reload_repair", "restored_tasks": len(self.requests)}

    def full_restart(self) -> dict[str, Any]:
        self.restart_count += 1
        return {"action": "full_restart", "discarded_tasks": len(self.requests)}

    def complete(self, index: int = -1, text: str = "done") -> None:
        task_id, value = self.requests[index]
        data = ChatOutput(
            items=[TextOutputItem(text=text)]
        ).to_event_data()
        self.events.put(
            self.make_event(
                task_id,
                value,
                EventType.TASK_COMPLETED,
                data=data,
            )
        )

    def emit_nonterminal(
        self,
        event_type: EventType,
        *,
        index: int = -1,
        sequence: int = 1,
    ) -> None:
        task_id, value = self.requests[index]
        event = self.make_event(task_id, value, event_type)
        event.sequence = sequence
        self.events.put(event)

    @staticmethod
    def make_event(
        task_id: str,
        value: LLMRequest,
        event_type: EventType,
        *,
        data: dict[str, Any] | None = None,
        error: ErrorInfo | None = None,
    ) -> LLMEvent:
        now = datetime.now(timezone.utc)
        return LLMEvent(
            event_type=event_type,
            task_id=task_id,
            request_id=value.request_id,
            trace_id=value.trace_id,
            reply_to=value.reply_to,
            route=value.route,
            operation=value.operation,
            sequence=1,
            attempt=1,
            data=data or {},
            timing=TimingInfo(
                submitted_at=now,
                started_at=now,
                completed_at=(
                    now
                    if event_type in {
                        EventType.TASK_COMPLETED,
                        EventType.TASK_FAILED,
                    }
                    else None
                ),
            ),
            error=error,
        )


def wait_until(predicate: Any, timeout: float = 1) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.005)
    raise AssertionError("condition was not reached")


def test_model_invocation_uses_the_full_configured_budget() -> None:
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=FakeCore())

    assert gateway._dynamic_invocation_timeout(request()) == pytest.approx(0.1)


def test_immediate_core_failure_is_correlated_before_submit_returns() -> None:
    core = FakeCore()
    core.immediate_failure = True
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        handle = gateway.submit(
            request(reply_to={"caller": "original"}),
            run_id=new_run_id(),
        )
        result = handle.wait(timeout=1)
        assert result.outcome == LLMInvocationOutcome.FAILED
        assert result.llm_task_id == "task-1"
        envelope = core.requests[0][1].reply_to["beichen_hub"]
        assert envelope["upstream_reply_to"] == {"caller": "original"}
        assert envelope["upstream_trace_id"] == "upstream-trace"
        assert gateway.health()["pending_invocations"] == 0
    finally:
        gateway.stop()


def test_concurrent_invocations_are_dispatched_to_their_own_handles() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        first = gateway.submit(request(), run_id=new_run_id())
        second = gateway.submit(request(), run_id=new_run_id())
        core.complete(1, "second")
        core.complete(0, "first")
        assert second.wait(timeout=1).terminal_event.data["text"] == "second"
        assert first.wait(timeout=1).terminal_event.data["text"] == "first"
    finally:
        gateway.stop()


def test_event_history_is_bounded_and_reports_dropped_count() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        handle = gateway.submit(request(), run_id=new_run_id())
        core.emit_nonterminal(EventType.TASK_STARTED, sequence=1)
        core.emit_nonterminal(EventType.TASK_PROGRESS, sequence=2)
        core.emit_nonterminal(EventType.TASK_PROGRESS, sequence=3)
        core.complete()
        result = handle.wait(timeout=1)
        assert len(result.events) == 3
        assert result.dropped_event_count == 1
        assert result.events[-1].event_type == EventType.TASK_COMPLETED
    finally:
        gateway.stop()


def test_timeout_abandons_waiter_and_late_terminal_becomes_diagnostic() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            gateway.invoke(
                request(),
                run_id=new_run_id(),
                timeout=0.02,
            )
        assert captured.value.code == "HUB-LLM-INVOCATION-TIMEOUT"
        assert gateway.health()["abandoned_invocations"] == 1

        core.complete()
        wait_until(lambda: gateway.health()["pending_invocations"] == 0)
        assert gateway.orphan_summaries()[-1].reason == "abandoned_terminal"
    finally:
        gateway.stop()


def test_cancellation_check_cancels_the_core_task() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            gateway.invoke(
                request(),
                run_id=new_run_id(),
                cancellation_check=lambda: True,
            )
        assert captured.value.code == "HUB-LLM-RUN-CANCELLED"
        assert core.requests
        assert core.cancelled == ["task-1"]
        assert gateway.health()["abandoned_invocations"] == 1
    finally:
        gateway.stop()


def test_reload_keeps_pending_invocation() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        handle = gateway.submit(request(), run_id=new_run_id())
        result = gateway.reload_repair()
        assert result["action"] == "reload_repair"
        assert gateway.health()["pending_invocations"] == 1
        core.complete()
        assert handle.wait(timeout=1).outcome == LLMInvocationOutcome.COMPLETED
    finally:
        gateway.stop()


def test_full_restart_fails_pending_with_stable_code() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        handle = gateway.submit(request(), run_id=new_run_id())
        gateway.full_restart()
        with pytest.raises(HubRuntimeError) as captured:
            handle.wait(timeout=1)
        assert captured.value.code == "HUB-LLM-CORE-RESTARTED"
    finally:
        gateway.stop()


def test_stop_fails_pending_with_stable_code() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    handle = gateway.submit(request(), run_id=new_run_id())
    gateway.stop()
    with pytest.raises(HubRuntimeError) as captured:
        handle.wait(timeout=1)
    assert captured.value.code == "HUB-LLM-GATEWAY-STOPPED"


def test_router_failure_marks_gateway_failed_and_rejects_new_submissions() -> None:
    observed: list[dict[str, Any]] = []
    core = FakeCore()
    gateway = LLMCoreGateway(
        hub_config=hub_config(),
        core_runtime=core,
        process_observer=observed.append,
    )
    gateway.start()
    handle = gateway.submit(request(), run_id=new_run_id())
    core.fail_get_event.set()
    wait_until(lambda: gateway.status == LLMGatewayStatus.FAILED)

    with pytest.raises(HubRuntimeError) as captured:
        handle.wait(timeout=1)
    assert captured.value.code == "HUB-LLM-ROUTER-FAILED"
    assert gateway.health()["consumer_alive"] is False
    with pytest.raises(HubRuntimeError):
        gateway.submit(request(), run_id=new_run_id())
    assert any(item.get("event") == "router.failed" for item in observed)
    gateway.stop()


def test_orphans_are_bounded_and_never_requeued() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        orphan_request = request()
        for index in range(3):
            core.events.put(
                FakeCore.make_event(
                    f"orphan-{index}",
                    orphan_request,
                    EventType.TASK_COMPLETED,
                )
            )
        wait_until(lambda: gateway.health()["orphan_total"] == 3)
        assert len(gateway.orphan_summaries()) == 2
        assert core.events.empty()
    finally:
        gateway.stop()


def test_sync_submit_failure_removes_pending_invocation() -> None:
    core = FakeCore()
    core.submit_error = MessageProcessorError("QUEUE-001", "full")
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        with pytest.raises(HubRuntimeError) as captured:
            gateway.submit(request(), run_id=new_run_id())
        assert captured.value.code == "HUB-LLM-SUBMIT-FAILED"
        assert captured.value.retryable is True
        assert gateway.health()["pending_invocations"] == 0
    finally:
        gateway.stop()


def test_bounded_core_output_queue_is_rejected() -> None:
    gateway = LLMCoreGateway(
        hub_config=hub_config(),
        core_runtime=FakeCore(output_queue_size=10),
    )
    with pytest.raises(HubRuntimeError) as captured:
        gateway.start()
    assert captured.value.code == "HUB-LLM-OUTPUT-QUEUE-BOUNDED"


def test_duplicate_pending_invocation_id_is_rejected() -> None:
    core = FakeCore()
    gateway = LLMCoreGateway(hub_config=hub_config(), core_runtime=core)
    gateway.start()
    try:
        invocation_id = new_invocation_id()
        gateway.submit(
            request(),
            run_id=new_run_id(),
            invocation_id=invocation_id,
        )
        with pytest.raises(HubRuntimeError) as captured:
            gateway.submit(
                request(),
                run_id=new_run_id(),
                invocation_id=invocation_id,
            )
        assert captured.value.code == "HUB-LLM-DUPLICATE-INVOCATION"
    finally:
        gateway.stop()
