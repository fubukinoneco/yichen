from __future__ import annotations

import queue
import threading
import time
from types import SimpleNamespace

from core.automation.llm_maintenance import (
    MaintenanceAction,
    MaintenanceRequest,
    heartbeat,
    run_maintenance,
)
from core.llm_core.contracts import (
    ChatMessage,
    ContentPart,
    ErrorInfo,
    EventType,
    LLMInput,
    LLMRequest,
    LLMRoute,
    Operation,
    ToolDefinition,
)
from core.llm_core.remote_call.base import ProviderError, ProviderEvent
from core.llm_core.runtime import LLMCoreRuntime
from core.llm_core.llm_message_processor import MessageProcessorError


def chat_request(channel: str, delay: float = 0, *, stream: bool = False) -> LLMRequest:
    return LLMRequest(
        route=LLMRoute(channel_id=channel, model_id="local_all"),
        operation=Operation.CHAT,
        stream=stream,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="hello")],
                )
            ]
        ),
        reply_to={"module": "test"},
        metadata={"placeholder_delay_seconds": delay},
    )


def terminal_events(runtime: LLMCoreRuntime, task_ids: set[str], timeout: float = 3):
    events = []
    completed = set()
    deadline = time.monotonic() + timeout
    while completed != task_ids and time.monotonic() < deadline:
        event = runtime.get_event(timeout=max(0.01, deadline - time.monotonic()))
        events.append(event)
        if event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}:
            completed.add(event.task_id)
    return events


def test_same_channel_is_fifo(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        first = runtime.submit(chat_request("local_a", 0.08))
        second = runtime.submit(chat_request("local_a", 0.01))
        events = terminal_events(runtime, {first, second})
        positions = {
            (event.task_id, event.event_type): index
            for index, event in enumerate(events)
        }
        assert (
            positions[(first, EventType.TASK_COMPLETED)]
            < positions[(second, EventType.TASK_STARTED)]
        )
    finally:
        runtime.stop()


def test_cancelled_running_task_releases_single_channel_for_next_task(
    config_dir, monkeypatch
) -> None:
    runtime = LLMCoreRuntime(config_dir)
    reconnects: list[str] = []
    original_reconnect = runtime.manager.reconnect

    def tracking_reconnect(channel_id: str) -> None:
        reconnects.append(channel_id)
        original_reconnect(channel_id)

    monkeypatch.setattr(runtime.manager, "reconnect", tracking_reconnect)
    runtime.start()
    try:
        first = runtime.submit(chat_request("local_a", 0.5))
        while True:
            event = runtime.get_event(timeout=1)
            if event.task_id == first and event.event_type == EventType.TASK_STARTED:
                break

        second = runtime.submit(chat_request("local_a", 0))
        cancelled_at = time.monotonic()
        assert runtime.cancel(first) is True

        events = terminal_events(runtime, {first, second}, timeout=1)
        first_terminal = next(
            event
            for event in events
            if event.task_id == first and event.event_type == EventType.TASK_FAILED
        )
        assert first_terminal.error is not None
        assert first_terminal.error.code == "TASK-CANCELLED"
        assert any(
            event.task_id == second and event.event_type == EventType.TASK_COMPLETED
            for event in events
        )
        assert time.monotonic() - cancelled_at < 0.4
        assert reconnects == ["local_a"]
        assert runtime.health_snapshot()["queue"]["cancelled"] == 1
    finally:
        runtime.stop()


def test_cancelled_running_task_detaches_single_worker_before_provider_returns(
    config_dir, monkeypatch
) -> None:
    import json

    runtime_path = config_dir / "runtime.json"
    runtime_config = json.loads(runtime_path.read_text(encoding="utf-8"))
    runtime_config["worker_threads"] = 1
    runtime_path.write_text(json.dumps(runtime_config), encoding="utf-8")

    runtime = LLMCoreRuntime(config_dir)
    first_entered = threading.Event()
    release_first = threading.Event()
    first_returned = threading.Event()
    second_entered = threading.Event()
    original_execute = runtime.manager.execute

    def controlled_execute(request, *, progress=None, resume_state=None):
        delay = request.metadata.get("placeholder_delay_seconds")
        if delay == 99:
            first_entered.set()
            assert release_first.wait(2)
            first_returned.set()
            return SimpleNamespace(data={"text": "late"}, artifacts=[], usage=None)
        second_entered.set()
        return original_execute(request, progress=progress, resume_state=resume_state)

    monkeypatch.setattr(runtime.manager, "execute", controlled_execute)
    runtime.start()
    try:
        first = runtime.submit(chat_request("local_a", 99))
        assert first_entered.wait(1)
        second = runtime.submit(chat_request("local_a", 0))

        assert runtime.cancel(first) is True
        assert runtime.cancel(first) is True
        assert second_entered.wait(1)
        assert not first_returned.is_set()

        events = terminal_events(runtime, {first, second}, timeout=1)
        first_terminal = [
            event
            for event in events
            if event.task_id == first
            and event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
        ]
        assert [event.event_type for event in first_terminal] == [EventType.TASK_FAILED]
        assert first_terminal[0].error is not None
        assert first_terminal[0].error.code == "TASK-CANCELLED"
        assert any(
            event.task_id == second and event.event_type == EventType.TASK_COMPLETED
            for event in events
        )
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            with runtime._worker_lock:
                if second not in runtime._task_ownership:
                    break
            time.sleep(0.005)
        assert runtime.health_snapshot()["processor"]["active_workers"] == 0

        release_first.set()
        assert first_returned.wait(1)
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            with runtime._worker_lock:
                if first not in runtime._task_ownership:
                    break
            time.sleep(0.005)
        with runtime._worker_lock:
            assert first not in runtime._task_ownership
        while True:
            try:
                events.append(runtime.get_event_nowait())
            except queue.Empty:
                break
        assert [
            event.event_type
            for event in events
            if event.task_id == first
            and event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
        ] == [EventType.TASK_FAILED]
        health = runtime.health_snapshot()
        assert health["processor"]["active_workers"] == 0
        assert health["queue"]["cancelled"] == 1
        assert health["queue"]["completed"] == 1
        assert health["queue"]["running"] == 0
    finally:
        release_first.set()
        runtime.stop()


def test_cancel_terminal_race_keeps_late_provider_result_suppressed(
    config_dir, monkeypatch
) -> None:
    runtime = LLMCoreRuntime(config_dir)
    provider_entered = threading.Event()
    release_provider = threading.Event()
    cancel_emit_entered = threading.Event()
    release_cancel_emit = threading.Event()
    first_finished = threading.Event()
    first_task_id: list[str] = []
    original_execute = runtime.manager.execute
    original_emit = runtime._emit
    original_finish_ownership = runtime._finish_task_ownership

    def controlled_execute(request, *, progress=None, resume_state=None):
        if request.metadata.get("placeholder_delay_seconds") == 99:
            provider_entered.set()
            assert release_provider.wait(1)
            return SimpleNamespace(data={"text": "late"}, artifacts=[], usage=None)
        return original_execute(request, progress=progress, resume_state=resume_state)

    def barrier_emit(record, event_type, **kwargs):
        if event_type == EventType.TASK_FAILED and kwargs.get("_allow_cancelled"):
            cancel_emit_entered.set()
            assert release_cancel_emit.wait(1)
        return original_emit(record, event_type, **kwargs)

    def tracking_finish_ownership(record) -> int:
        active_workers = original_finish_ownership(record)
        if first_task_id and record.task_id == first_task_id[0]:
            first_finished.set()
        return active_workers

    monkeypatch.setattr(runtime.manager, "execute", controlled_execute)
    monkeypatch.setattr(runtime, "_emit", barrier_emit)
    monkeypatch.setattr(runtime, "_finish_task_ownership", tracking_finish_ownership)
    runtime.start()
    try:
        first = runtime.submit(chat_request("local_a", 99))
        first_task_id.append(first)
        assert provider_entered.wait(1)
        second = runtime.submit(chat_request("local_a", 0))
        cancellation_result: list[bool] = []
        cancel_thread = threading.Thread(
            target=lambda: cancellation_result.append(runtime.cancel(first))
        )
        cancel_thread.start()
        assert cancel_emit_entered.wait(1)

        release_provider.set()
        assert first_finished.wait(1)
        events = []
        deadline = time.monotonic() + 1
        while not any(
            event.task_id == second and event.event_type == EventType.TASK_STARTED
            for event in events
        ):
            events.append(
                runtime.get_event(timeout=max(0.01, deadline - time.monotonic()))
            )

        release_cancel_emit.set()
        cancel_thread.join(timeout=1)
        assert not cancel_thread.is_alive()
        deadline = time.monotonic() + 1
        while not (
            any(
                event.task_id == first and event.event_type == EventType.TASK_FAILED
                for event in events
            )
            and any(
                event.task_id == second and event.event_type == EventType.TASK_COMPLETED
                for event in events
            )
        ):
            events.append(
                runtime.get_event(timeout=max(0.01, deadline - time.monotonic()))
            )
        while True:
            try:
                events.append(runtime.get_event_nowait())
            except queue.Empty:
                break

        first_terminal = [
            event
            for event in events
            if event.task_id == first
            and event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
        ]
        assert [event.event_type for event in first_terminal] == [EventType.TASK_FAILED]
        assert first_terminal[0].error is not None
        assert first_terminal[0].error.code == "TASK-CANCELLED"
        assert cancellation_result == [True]
    finally:
        release_provider.set()
        release_cancel_emit.set()
        runtime.stop()


def test_cancel_claim_owns_terminal_while_queue_removal_is_blocked(
    config_dir, monkeypatch
) -> None:
    runtime = LLMCoreRuntime(config_dir)
    provider_entered = threading.Event()
    release_provider = threading.Event()
    provider_returned = threading.Event()
    cancel_lookup_entered = threading.Event()
    release_cancel_lookup = threading.Event()
    original_cancel = runtime.queue_manager.cancel

    def controlled_execute(request, *, progress=None, resume_state=None):
        provider_entered.set()
        assert release_provider.wait(2)
        provider_returned.set()
        return SimpleNamespace(data={"text": "late"}, artifacts=[], usage=None)

    def barrier_cancel(task_id, *, before_running_release=None):
        cancel_lookup_entered.set()
        assert release_cancel_lookup.wait(2)
        return original_cancel(
            task_id,
            before_running_release=before_running_release,
        )

    monkeypatch.setattr(runtime.manager, "execute", controlled_execute)
    monkeypatch.setattr(runtime.queue_manager, "cancel", barrier_cancel)
    runtime.start()
    try:
        task_id = runtime.submit(chat_request("local_a", 99))
        assert provider_entered.wait(1)
        cancellation_result: list[bool] = []
        cancel_thread = threading.Thread(
            target=lambda: cancellation_result.append(runtime.cancel(task_id))
        )
        cancel_thread.start()
        assert cancel_lookup_entered.wait(1)

        release_provider.set()
        assert provider_returned.wait(1)
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            with runtime._worker_lock:
                if task_id not in runtime._task_ownership:
                    break
            time.sleep(0.005)
        with runtime._worker_lock:
            assert task_id not in runtime._task_ownership

        release_cancel_lookup.set()
        cancel_thread.join(timeout=1)
        assert not cancel_thread.is_alive()
        assert cancellation_result == [True]

        events = terminal_events(runtime, {task_id}, timeout=1)
        while True:
            try:
                events.append(runtime.get_event_nowait())
            except queue.Empty:
                break
        terminal = [
            event
            for event in events
            if event.task_id == task_id
            and event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
        ]
        assert [event.event_type for event in terminal] == [EventType.TASK_FAILED]
        assert terminal[0].error is not None
        assert terminal[0].error.code == "TASK-CANCELLED"
        health = runtime.health_snapshot()
        assert health["processor"]["active_workers"] == 0
        assert health["queue"]["running"] == 0
        assert health["queue"]["cancelled"] == 1
    finally:
        release_provider.set()
        release_cancel_lookup.set()
        runtime.stop()


def test_cancelled_queued_task_is_removed_before_it_starts(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        first = runtime.submit(chat_request("local_a", 0.3))
        second = runtime.submit(chat_request("local_a", 0))
        while True:
            event = runtime.get_event(timeout=1)
            if event.task_id == first and event.event_type == EventType.TASK_STARTED:
                break

        assert runtime.cancel(second) is True
        terminal = runtime.get_event(timeout=1)
        assert terminal.task_id == second
        assert terminal.event_type == EventType.TASK_FAILED
        assert terminal.error is not None
        assert terminal.error.code == "TASK-CANCELLED"
        assert runtime.health_snapshot()["queue"]["queued"] == 0
    finally:
        runtime.stop()


def test_cancel_during_input_to_channel_handoff_emits_one_terminal(
    config_dir, monkeypatch
) -> None:
    runtime = LLMCoreRuntime(config_dir)
    handoff_entered = threading.Event()
    release_handoff = threading.Event()
    original_enqueue = runtime.queue_manager.enqueue

    def barrier_enqueue(record) -> None:
        handoff_entered.set()
        assert release_handoff.wait(1)
        original_enqueue(record)

    monkeypatch.setattr(runtime.queue_manager, "enqueue", barrier_enqueue)
    runtime.start()
    try:
        task_id = runtime.submit(chat_request("local_a", 0))
        assert handoff_entered.wait(1)

        assert runtime.cancel(task_id) is True
        release_handoff.set()

        terminal = runtime.get_event(timeout=1)
        assert terminal.task_id == task_id
        assert terminal.event_type == EventType.TASK_FAILED
        assert terminal.error is not None
        assert terminal.error.code == "TASK-CANCELLED"
        time.sleep(0.05)
        assert runtime.health_snapshot()["queue"]["queued"] == 0
        assert runtime.health_snapshot()["queue"]["running"] == 0
        try:
            late_event = runtime.get_event_nowait()
        except queue.Empty:
            pass
        else:
            raise AssertionError(f"unexpected duplicate event: {late_event}")
    finally:
        release_handoff.set()
        runtime.stop()


def test_different_channels_run_in_parallel(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        started = time.monotonic()
        first = runtime.submit(chat_request("local_a", 0.12))
        second = runtime.submit(chat_request("local_b", 0.12))
        events = terminal_events(runtime, {first, second})
        elapsed = time.monotonic() - started
        starts = [
            event for event in events if event.event_type == EventType.TASK_STARTED
        ]
        completes = [
            event for event in events if event.event_type == EventType.TASK_COMPLETED
        ]
        assert len(starts) == 2
        assert len(completes) == 2
        assert elapsed < 0.22
    finally:
        runtime.stop()


def test_task_capacity_covers_pending_and_running(config_dir) -> None:
    import json

    runtime_path = config_dir / "runtime.json"
    data = json.loads(runtime_path.read_text(encoding="utf-8"))
    data["input_queue_size"] = 1
    runtime_path.write_text(json.dumps(data), encoding="utf-8")
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        runtime.submit(chat_request("local_a", 0.2))
        time.sleep(0.03)
        try:
            runtime.submit(chat_request("local_a", 0))
        except MessageProcessorError as exc:
            assert "capacity" in str(exc)
        else:
            raise AssertionError("second task should exceed total task capacity")
    finally:
        runtime.stop()


def test_unsupported_route_fails_before_queue(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        request = chat_request("local_a")
        request.route.model_id = "missing"
        task_id = runtime.submit(request)
        event = runtime.get_event(timeout=1)
        assert event.task_id == task_id
        assert event.event_type == EventType.TASK_FAILED
        assert event.error is not None
        assert event.error.code == "MANAGER-002"
        assert runtime.health_snapshot()["queue"]["queued"] == 0
        assert runtime.health_snapshot()["queue"]["running"] == 0
    finally:
        runtime.stop()


def test_tool_call_output_flows_through_runtime(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        request = chat_request("local_a")
        request = LLMRequest.model_validate(
            {
                **request.model_dump(mode="json"),
                "tools": [
                    ToolDefinition(
                        name="read_file",
                        parameters={
                            "type": "object",
                            "properties": {"path": {"type": "string"}},
                        },
                    ).model_dump(mode="json")
                ],
                "metadata": {
                    "placeholder_tool_call": {
                        "call_id": "local-call-1",
                        "name": "read_file",
                        "arguments": {"path": "a.py"},
                    }
                },
            }
        )
        task_id = runtime.submit(request)
        events = terminal_events(runtime, {task_id})
        completed = next(
            event for event in events if event.event_type == EventType.TASK_COMPLETED
        )
        assert [item["kind"] for item in completed.data["items"]] == [
            "text",
            "tool_call",
        ]
        assert completed.data["tool_calls"][0]["arguments"] == {"path": "a.py"}
    finally:
        runtime.stop()


def test_streaming_tool_call_is_rejected_before_queue(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        request = chat_request("local_a", stream=True)
        request = LLMRequest.model_validate(
            {
                **request.model_dump(mode="json"),
                "tools": [
                    ToolDefinition(
                        name="read_file",
                    ).model_dump(mode="json")
                ],
            }
        )
        task_id = runtime.submit(request)
        event = runtime.get_event(timeout=1)
        assert event.task_id == task_id
        assert event.event_type == EventType.TASK_FAILED
        assert event.error is not None
        assert event.error.code == "MSG-002"
        assert runtime.health_snapshot()["queue"]["queued"] == 0
    finally:
        runtime.stop()


class RetryStreamManager:
    def __init__(self) -> None:
        self.calls = 0
        self.reconnects = 0

    def stream(self, request):
        self.calls += 1
        if self.calls == 1:
            yield ProviderEvent(kind="delta", data={"text": "partial"})
            raise ProviderError(
                ErrorInfo(
                    code="REMOTE-005",
                    module="REMOTE",
                    message="connection lost",
                    retryable=True,
                )
            )
        yield ProviderEvent(kind="delta", data={"text": "complete"})
        yield ProviderEvent(kind="completed")

    def validate(self, request):
        return (
            SimpleNamespace(
                provider_id="local",
                adapter="local_placeholder",
                max_concurrent=1,
            ),
            SimpleNamespace(
                provider_model="local-placeholder",
                operations={Operation.CHAT},
                capabilities={"streaming"},
            ),
        )

    def reconnect(self, channel_id):
        self.reconnects += 1

    def close(self):
        return None

    def health(self):
        return {"local_a": {"status": "ready"}}


class FailingExecuteManager(RetryStreamManager):
    def execute(self, request, progress=None, resume_state=None):
        raise ProviderError(
            ErrorInfo(
                code="REMOTE-001",
                module="REMOTE",
                message="authentication failed for sk-abcdefghijklmnop",
            )
        )


def test_stream_failure_resets_before_retry(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    fake = RetryStreamManager()
    runtime.manager.close()
    runtime.manager = fake
    runtime.start()
    try:
        task_id = runtime.submit(chat_request("local_a", stream=True))
        events = terminal_events(runtime, {task_id})
        event_types = [event.event_type for event in events]
        assert EventType.STREAM_RESET in event_types
        reset_index = event_types.index(EventType.STREAM_RESET)
        final_delta_index = max(
            index
            for index, event in enumerate(events)
            if event.event_type == EventType.STREAM_DELTA
        )
        assert reset_index < final_delta_index
        assert fake.reconnects == 1
    finally:
        runtime.stop()


def test_reload_repair_restores_running_task(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        task_id = runtime.submit(chat_request("local_a", 0.3))
        while runtime.get_event(timeout=1).event_type != EventType.TASK_STARTED:
            pass
        result = runtime.reload_repair()
        assert result["restored_tasks"] == 1
        assert not (config_dir.parent / "recovery.json").exists()
        events = terminal_events(runtime, {task_id}, timeout=2)
        completed = [
            event
            for event in events
            if event.task_id == task_id and event.event_type == EventType.TASK_COMPLETED
        ]
        assert completed
        assert completed[-1].reply_to == {"module": "test"}
    finally:
        runtime.stop()


def test_heartbeat_reports_blocked_worker(config_dir) -> None:
    import json

    runtime_path = config_dir / "runtime.json"
    data = json.loads(runtime_path.read_text(encoding="utf-8"))
    data["blocked_task_seconds"] = 0.02
    runtime_path.write_text(json.dumps(data), encoding="utf-8")
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        runtime.submit(chat_request("local_a", 0.15))
        time.sleep(0.06)
        result = heartbeat(runtime)
        assert result.data["status"] == "degraded"
        assert result.data["queue"]["blocked"] == 1
    finally:
        runtime.stop()


def test_full_restart_discards_tasks_and_maintenance(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.start()
    try:
        runtime.submit(chat_request("local_a", 0.3))
        runtime.submit(chat_request("local_a", 0.3))
        while runtime.get_event(timeout=1).event_type != EventType.TASK_STARTED:
            pass
        result = run_maintenance(
            runtime,
            MaintenanceRequest(action=MaintenanceAction.FULL_RESTART),
        )
        assert result.success
        assert result.data["discarded_tasks"] == 2
        assert runtime.health_snapshot()["queue"]["queued"] == 0
        beat = heartbeat(runtime)
        assert beat.success
        assert beat.data["status"] == "healthy"
    finally:
        runtime.stop()


def test_process_observer_receives_redacted_errors(config_dir) -> None:
    observed = []
    runtime = LLMCoreRuntime(config_dir, process_observer=observed.append)
    runtime._observe(
        "audit.test",
        error={
            "api_key": "secret",
            "message": "authentication failed for sk-abcdefghijklmnop",
        },
    )

    event = observed[-1]
    assert event["details"]["error"]["api_key"] == "***"
    assert event["details"]["error"]["message"].endswith("sk-***")


def test_failed_event_redacts_provider_credentials(config_dir) -> None:
    runtime = LLMCoreRuntime(config_dir)
    runtime.manager.close()
    runtime.manager = FailingExecuteManager()
    runtime.start()
    try:
        task_id = runtime.submit(chat_request("local_a"))
        events = terminal_events(runtime, {task_id})
        failed = next(
            event for event in events if event.event_type == EventType.TASK_FAILED
        )
        assert failed.error is not None
        assert failed.error.message.endswith("sk-***")
    finally:
        runtime.stop()
