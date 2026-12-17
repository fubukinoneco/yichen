from __future__ import annotations

import threading
import time
import queue
from dataclasses import replace

import pytest

from core.beichen_hub import (
    HubRunStatus,
    HubRuntimeConfig,
    InMemoryRunRepository,
    InteractionKind,
    PendingInteraction,
    RunDirective,
    RunDirectiveKind,
)
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import new_invocation_id
from core.beichen_hub.coordinator import RunCoordinator, _public_error_message
from core.beichen_hub.errors import HUB_INTERACTION_MODEL_UNAVAILABLE
from core.beichen_hub.processor import RunCancelledError, RunModelSnapshot, current_run_model_scope
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig, ChannelsConfig, RuntimeConfig
from core.llm_core.llm_manager import LLMManager, RouteSnapshot

from .runtime_factories import interaction_event, message_event


class _GateProcessor:
    def __init__(self) -> None:
        self.started = threading.Event()
        self.release = threading.Event()
        self.cancelled_after_release = False

    def process(self, context) -> RunDirective:
        self.started.set()
        self.release.wait(timeout=1)
        self.cancelled_after_release = context.is_cancelled()
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


class _LateErrorProcessor:
    def __init__(self, error: Exception) -> None:
        self.error = error
        self.started = threading.Event()
        self.release = threading.Event()

    def process(self, _context) -> RunDirective:
        self.started.set()
        self.release.wait(timeout=1)
        raise self.error


class _ConcurrentGateProcessor:
    def __init__(self) -> None:
        self._condition = threading.Condition()
        self.started: list[tuple[str, bool]] = []
        self.release = threading.Event()

    def process(self, context) -> RunDirective:
        with self._condition:
            self.started.append(
                (
                    context.root_event.session.session_id,
                    context.is_auxiliary_attention(),
                )
            )
            self._condition.notify_all()
        self.release.wait(timeout=2)
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    def wait_for_started(self, count: int, *, timeout: float = 1) -> bool:
        deadline = time.monotonic() + timeout
        with self._condition:
            while len(self.started) < count:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return False
                self._condition.wait(timeout=remaining)
            return True


class _FailOnceRepository(InMemoryRunRepository):
    def __init__(self, stage: str) -> None:
        super().__init__()
        self.stage = stage
        self.failed_run_id: str | None = None

    def register_event(self, event, **kwargs):
        if self.stage == "register":
            self.stage = ""
            raise RuntimeError("register failed")
        return super().register_event(event, **kwargs)

    def get(self, run_id):
        if self.stage == "get":
            self.stage = ""
            self.failed_run_id = run_id
            raise RuntimeError("get failed")
        return super().get(run_id)


class _FailOnceRecorder:
    def __init__(self, enabled: bool) -> None:
        self.enabled = enabled
        self.failed_run_id: str | None = None

    def record_submission(self, _event, result) -> None:
        if self.enabled:
            self.enabled = False
            self.failed_run_id = result.run_id
            raise RuntimeError("record failed")

    def __getattr__(self, _name):
        return lambda *_args, **_kwargs: None


class _ErrorRecorder:
    def __init__(self) -> None:
        self.errors: list[dict[str, object]] = []

    def record_error(self, **kwargs) -> None:
        self.errors.append(kwargs)

    def __getattr__(self, _name):
        return lambda *_args, **_kwargs: None


class _BrokenErrorRecorder(_ErrorRecorder):
    def record_error(self, **_kwargs) -> None:
        raise OSError("diagnostic store is unavailable")


def _coordinator(
    repository,
    processor,
    recorder=None,
    observer=None,
    *,
    input_queue_size: int = 1,
    terminal_run_observer=None,
    personality_capacity_provider=None,
    execution_ready=None,
    capture_model_snapshot=None,
) -> RunCoordinator:
    return RunCoordinator(
        generation=1,
        config=HubRuntimeConfig(
            worker_threads=1,
            input_queue_size=input_queue_size,
            coordinator_interval_seconds=0.005,
        ),
        repository=repository,
        processor=processor,
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        observer=observer,
        recorder=recorder,
        terminal_run_observer=terminal_run_observer,
        personality_capacity_provider=personality_capacity_provider,
        execution_ready=execution_ready,
        capture_model_snapshot=capture_model_snapshot,
    )


def test_execution_readiness_retains_original_run_without_blocking_other_sessions() -> None:
    repository = InMemoryRunRepository()
    processor = _ConcurrentGateProcessor()
    processor.release.set()
    verified = threading.Event()
    coordinator = _coordinator(
        repository, processor, input_queue_size=4,
        execution_ready=lambda event, _run: event.session.session_id != "held" or verified.is_set(),
    )
    coordinator.start()
    try:
        held = coordinator.submit(message_event("readiness:held", session_id="held"))
        before = repository.get(held.run_id).state.model_dump(mode="json")
        coordinator.submit(message_event("readiness:free", session_id="free"))
        assert processor.wait_for_started(1)
        assert processor.started[0][0] == "free"
        assert repository.get(held.run_id).state.model_dump(mode="json") == before
        assert coordinator.queued_count == 1
        verified.set()
        coordinator.notify_execution_readiness()
        assert processor.wait_for_started(2)
        assert processor.started[1][0] == "held"
        assert repository.find_by_deduplication_key("readiness:held").state.run_id == held.run_id
    finally:
        coordinator.stop(graceful_timeout_seconds=1)


def test_model_snapshot_is_fixed_at_run_admission_and_safe_boundary_requeue() -> None:
    selection = {"value": "old"}
    ready = threading.Event()
    observed = queue.Queue()
    run_passes = {}

    class Processor:
        def process(self, context):
            run_id = context.run_state.run_id
            assert current_run_model_scope(run_id) is context
            count = run_passes.get(run_id, 0) + 1
            run_passes[run_id] = count
            observed.put((run_id, context.model_snapshot.primary["version"], count))
            if context.root_event.deduplication_key == "freeze:old" and count == 1:
                return RunDirective(kind=RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY, safe_boundary_reason="personality_model_switch")
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    coordinator = _coordinator(InMemoryRunRepository(), Processor(), input_queue_size=4,
        execution_ready=lambda _event, _run: ready.is_set(),
        capture_model_snapshot=lambda: RunModelSnapshot({"version": selection["value"]}, None, None))
    coordinator.start()
    try:
        first = coordinator.submit(message_event("freeze:old"))
        selection["value"] = "new"
        second = coordinator.submit(message_event("freeze:new", session_id="new"))
        ready.set()
        coordinator.notify_execution_readiness()
        assert {observed.get(timeout=2) for _ in range(3)} == {
            (first.run_id, "old", 1), (first.run_id, "old", 2), (second.run_id, "new", 1)}
    finally:
        ready.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_ordinary_tool_continuations_belong_to_a_run_not_its_view_or_shared_routes() -> None:
    routes = RouteSnapshot(1, object(), {})
    admission = RunModelSnapshot({"channel_id": "test-channel", "model_id": "test-model"}, None, routes)
    coordinator = _coordinator(InMemoryRunRepository(), _GateProcessor(), input_queue_size=4,
        execution_ready=lambda *_: False, capture_model_snapshot=lambda: admission)
    coordinator.start()
    try:
        native = message_event("tools:native")
        native = native.model_copy(update={
            "source": native.source.model_copy(update={"adapter": "native_frontend", "instance_id": "native-default"}),
            "reply_target": native.reply_target.model_copy(update={"adapter": "native_frontend", "instance_id": "native-default"}),
        })
        events = [native, message_event("tools:other-connector"), message_event("tools:next-message")]
        snapshots = [coordinator.admitted_model_snapshot(coordinator.submit(event).run_id) for event in events]
        assert all(item.routes is routes and item.tool_continuation is not None for item in snapshots)
        assert len({id(item.tool_continuation) for item in snapshots}) == len(events)
        assert admission.tool_continuation is None
    finally:
        coordinator.stop(graceful_timeout_seconds=0.1)


@pytest.mark.parametrize("case", ["same", "hot", "rotated", "rerouted", "recreated", "role", "legacy"])
def test_confirmation_never_executes_on_an_unproved_cold_model(tmp_path, case) -> None:
    channel = ChannelConfig(
        channel_id="review", provider_id="openai", adapter="openai", enabled=True,
        base_url="https://example.invalid/v1", auth_kind="bearer", api_key="fixture-only",
        models=[{"model_id": "m", "provider_model": "worker", "operations": ["chat"],
                 "capabilities": ["vision_input", "tool_calling"]}],
    )
    config = ConfigStore.next_channels(ChannelsConfig(channels=[]), [channel])
    if case == "legacy":
        config = config.model_copy(update={"credential_generations": {}})
    settings = RuntimeConfig()
    settings.media.artifact_dir = str(tmp_path / "artifacts")
    owner = LLMManager(config, settings, ArtifactManager(settings.media), shared_channel_store=ConfigStore(tmp_path))
    primary = {"enabled": True, "channel_id": "review", "model_id": "m", "personality_generation": 1}
    original = RunModelSnapshot(primary, None, owner.capture_routes())
    current = original
    pending = PendingInteraction(kind=InteractionKind.CONFIRMATION, requested_by_invocation_id=new_invocation_id(),
                                 prompt="Approve?", subject="fixture")
    repository = InMemoryRunRepository()
    terminal = queue.Queue()
    effects = []

    class Processor:
        def process(self, context):
            if context.trigger_event == context.root_event:
                return RunDirective(kind=RunDirectiveKind.WAIT_FOR_CONFIRMATION, pending_interaction=pending)
            effects.append(context.model_snapshot)
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    def start():
        coordinator = _coordinator(repository, Processor(), terminal_run_observer=terminal.put,
                                   capture_model_snapshot=lambda: current)
        coordinator.start()
        return coordinator

    worker = start()
    try:
        run_id = worker.submit(message_event("wait:root")).run_id
        deadline = time.monotonic() + 3
        while repository.get(run_id).state.pending_interaction is None and time.monotonic() < deadline:
            time.sleep(.005)
        waiting = repository.get(run_id)
        assert waiting.state.pending_interaction == pending and not pending.metadata
        assert bool(waiting.wait_model_binding) == (case != "legacy")
        if case != "hot":
            worker.stop(graceful_timeout_seconds=1)
        if case in ("rotated", "hot"):
            config = ConfigStore.next_channels(config, [channel.model_copy(update={"api_key": "new-fixture"})])
        if case == "rerouted":
            config = ConfigStore.next_channels(config, [channel.model_copy(update={"base_url": "https://new.invalid"})])
        if case == "recreated":
            config = ConfigStore.next_channels(ConfigStore.next_channels(config, []), [channel])
        owner.publish(config)
        current = replace(original, routes=owner.capture_routes(), vision={"enabled": True} if case == "role" else None)
        if case != "hot":
            worker = start()
            assert worker.admitted_model_snapshot(run_id, interaction_id="other-wait") is None
        restored = worker.admitted_model_snapshot(run_id, interaction_id=pending.interaction_id)
        assert (restored is not None) == (case in ("same", "hot"))
        answer = interaction_event("wait:approve", run_id=run_id, interaction_id=pending.interaction_id,
                                   interaction_kind=pending.kind)
        assert worker.submit(answer, admitted_model_snapshot=original).resumed
        assert terminal.get(timeout=3) == run_id
        assert worker.submit(answer).duplicate
        record = repository.get(run_id)
        assert record.interaction_events == (answer,) and record.wait_model_binding is None
        if case in ("same", "hot"):
            assert record.state.status == HubRunStatus.COMPLETED and len(effects) == 1
            assert effects[0].routes is (original.routes if case == "hot" else current.routes)
            assert (effects[0].tool_continuation is not None) == (case == "hot")
        else:
            assert not effects
            assert record.state.failure_code == HUB_INTERACTION_MODEL_UNAVAILABLE
    finally:
        worker.stop(graceful_timeout_seconds=1)
        owner.close()


@pytest.mark.parametrize("probe_raises", [False, True])
def test_cold_recovered_run_waits_for_readiness_without_claim_or_failure(probe_raises: bool) -> None:
    repository = InMemoryRunRepository()
    event = message_event("readiness:cold")
    original = repository.register_event(
        event, scheduling_key="cold", confirmation_policy=SameActorConfirmationPolicy(),
    )
    processor = _GateProcessor()
    ready = threading.Event()
    observed = threading.Event()

    def probe(root_event, run_id):
        assert root_event == event
        assert run_id == original.run_id
        observed.set()
        if not ready.is_set() and probe_raises:
            raise RuntimeError("synthetic authority unavailable")
        return ready.is_set()

    coordinator = _coordinator(repository, processor, execution_ready=probe)
    coordinator.start()
    try:
        assert observed.wait(timeout=1)
        assert not processor.started.is_set()
        assert coordinator.active_count == 0
        assert coordinator.queued_count == 1
        assert repository.get(original.run_id).state.status == HubRunStatus.QUEUED
        assert repository.get(original.run_id).root_event == event
        ready.set()
        coordinator.notify_execution_readiness()
        assert processor.started.wait(timeout=1)
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


@pytest.mark.parametrize("failure_stage", ["register", "record", "get"])
def test_failed_submission_does_not_consume_capacity_or_leave_active_run(
    failure_stage: str,
) -> None:
    repository = _FailOnceRepository(failure_stage)
    processor = _GateProcessor()
    recorder = _FailOnceRecorder(failure_stage == "record")
    terminal_runs: list[str] = []
    coordinator = _coordinator(
        repository,
        processor,
        recorder,
        terminal_run_observer=terminal_runs.append,
    )
    coordinator.start()
    try:
        with pytest.raises(RuntimeError):
            coordinator.submit(message_event(f"coordinator:{failure_stage}:failed"))

        failed_run_id = recorder.failed_run_id or repository.failed_run_id
        if failed_run_id is not None:
            assert repository.get(failed_run_id).state.status == HubRunStatus.CANCELLED
            assert failed_run_id in terminal_runs

        accepted = coordinator.submit(
            message_event(f"coordinator:{failure_stage}:accepted")
        )
        assert accepted.scheduled is True
        assert processor.started.wait(timeout=1)
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_external_cancellation_during_processing_does_not_report_processor_failure() -> None:
    repository = InMemoryRunRepository()
    processor = _GateProcessor()
    recorder = _ErrorRecorder()
    coordinator = _coordinator(repository, processor, recorder)
    coordinator.start()
    try:
        accepted = coordinator.submit(message_event("coordinator:cancelled:active"))
        assert processor.started.wait(timeout=1)

        repository.cancel_if_active(accepted.run_id, "test cancellation")
        processor.release.set()

        deadline = time.monotonic() + 1
        while coordinator.active_count and time.monotonic() < deadline:
            time.sleep(0.005)

        assert coordinator.active_count == 0
        assert processor.cancelled_after_release is True
        assert repository.get(accepted.run_id).state.status == HubRunStatus.CANCELLED
        assert not any(
            error.get("name") == "run.processor_failed" for error in recorder.errors
        )
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_cancel_releases_terminal_run_observer_immediately() -> None:
    repository = InMemoryRunRepository()
    terminal_runs: list[str] = []
    processor = _GateProcessor()
    coordinator = _coordinator(
        repository,
        processor,
        terminal_run_observer=terminal_runs.append,
    )
    coordinator.start()
    try:
        accepted = coordinator.submit(message_event("coordinator:cancelled:queued"))
        cancelled = coordinator.cancel(accepted.run_id, reason="test cancellation")

        assert cancelled.state.status == HubRunStatus.CANCELLED
        assert terminal_runs == [accepted.run_id]
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_processor_failure_with_broken_diagnostics_releases_same_lane() -> None:
    class FailFirstProcessor:
        def __init__(self) -> None:
            self.calls = 0

        def process(self, _context) -> RunDirective:
            self.calls += 1
            if self.calls == 1:
                raise RuntimeError("poison event")
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    repository = InMemoryRunRepository()
    processor = FailFirstProcessor()
    observed: list[dict[str, object]] = []
    coordinator = _coordinator(
        repository,
        processor,
        _BrokenErrorRecorder(),
        observer=observed.append,
        input_queue_size=2,
    )
    coordinator.start()
    try:
        poisoned = coordinator.submit(
            message_event("coordinator:poison:first", session_id="same")
        )
        healthy = coordinator.submit(
            message_event("coordinator:poison:second", session_id="same")
        )

        deadline = time.monotonic() + 1
        while (
            repository.get(healthy.run_id).state.status != HubRunStatus.COMPLETED
            and time.monotonic() < deadline
        ):
            time.sleep(0.005)

        assert repository.get(poisoned.run_id).state.status == HubRunStatus.FAILED
        assert repository.get(healthy.run_id).state.status == HubRunStatus.COMPLETED
        assert coordinator.active_count == 0
        assert coordinator.queued_count == 0
        assert any(
            event.get("event") == "run.processor_failure_record_failed"
            for event in observed
        )
    finally:
        coordinator.stop(graceful_timeout_seconds=1)


def test_processor_failure_records_only_safe_bounded_exception_evidence() -> None:
    class StructuredFailureProcessor:
        def process(self, _context) -> RunDirective:
            error = RuntimeError("private processor detail")
            error.beichen_diagnostic_code = "beichen.processor_input_invalid"
            error.beichen_start_component = "conversation_processor"
            error.beichen_failure_stage = "runtime.conversation.process"
            raise error

    repository = InMemoryRunRepository()
    recorder = _ErrorRecorder()
    coordinator = _coordinator(repository, StructuredFailureProcessor(), recorder)
    coordinator.start()
    try:
        accepted = coordinator.submit(message_event("coordinator:evidence:failed"))
        deadline = time.monotonic() + 1
        while (
            repository.get(accepted.run_id).state.status != HubRunStatus.FAILED
            and time.monotonic() < deadline
        ):
            time.sleep(0.005)

        processor_error = next(
            error
            for error in recorder.errors
            if error.get("name") == "run.processor_failed"
        )
        payload = processor_error["payload"]
        assert payload["diagnostic_code"] == "beichen.processor_input_invalid"
        assert payload["failure_component"] == "conversation_processor"
        assert payload["failure_stage"] == "runtime.conversation.process"
        assert payload["diagnostic_evidence_incomplete"] is False
        assert len(payload["diagnostic_stack_fingerprint"]) == 64
        assert payload["origin"]["module_basename"] == "coordinator.py"
        assert payload["origin"]["function"] == "_execute"
        assert isinstance(payload["origin"]["line"], int)
        assert set(payload["origin"]) == {"module_basename", "function", "line"}
    finally:
        coordinator.stop(graceful_timeout_seconds=1)


def test_default_personality_capacity_serializes_different_paths() -> None:
    repository = InMemoryRunRepository()
    processor = _ConcurrentGateProcessor()
    coordinator = _coordinator(
        repository,
        processor,
        input_queue_size=2,
        personality_capacity_provider=lambda: 1,
    )
    coordinator.start()
    try:
        coordinator.submit(message_event("capacity-one:first", session_id="path-a"))
        coordinator.submit(message_event("capacity-one:second", session_id="path-b"))

        assert processor.wait_for_started(1)
        assert processor.wait_for_started(2, timeout=0.1) is False
        assert processor.started == [("path-a", False)]
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_parallel_capacity_provider_cannot_bypass_serial_limit() -> None:
    repository = InMemoryRunRepository()
    processor = _ConcurrentGateProcessor()
    provider_calls: list[bool] = []

    def parallel_capacity() -> int:
        provider_calls.append(True)
        return 2

    coordinator = _coordinator(
        repository,
        processor,
        input_queue_size=2,
        personality_capacity_provider=parallel_capacity,
    )
    coordinator.start()
    try:
        coordinator.submit(message_event("capacity-two:first", session_id="path-a"))
        coordinator.submit(message_event("capacity-two:second", session_id="path-b"))

        assert processor.wait_for_started(1)
        assert processor.wait_for_started(2, timeout=0.1) is False
        assert processor.started == [("path-a", False)]
        assert provider_calls == []
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_personality_capacity_two_keeps_same_path_strictly_ordered() -> None:
    repository = InMemoryRunRepository()
    processor = _ConcurrentGateProcessor()
    coordinator = _coordinator(
        repository,
        processor,
        input_queue_size=2,
        personality_capacity_provider=lambda: 2,
    )
    coordinator.start()
    try:
        coordinator.submit(message_event("same-path:first", session_id="path-a"))
        coordinator.submit(message_event("same-path:second", session_id="path-a"))

        assert processor.wait_for_started(1)
        assert processor.wait_for_started(2, timeout=0.1) is False
        assert processor.started == [("path-a", False)]
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


@pytest.mark.parametrize(
    "late_error",
    [
        RuntimeError("processor failed after cancellation"),
        RunCancelledError("processor observed cancellation"),
    ],
    ids=["ordinary-error", "run-cancelled-error"],
)
def test_external_cancellation_owns_processor_error_that_arrives_late(
    late_error: Exception,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    repository = InMemoryRunRepository()
    processor = _LateErrorProcessor(late_error)
    recorder = _ErrorRecorder()
    observed: list[dict[str, object]] = []
    coordinator = _coordinator(
        repository,
        processor,
        recorder,
        observer=observed.append,
    )
    fail_attempts: list[dict[str, object]] = []
    original_fail_run = coordinator._fail_run

    def track_fail_attempt(*args, **kwargs) -> None:
        fail_attempts.append(kwargs)
        original_fail_run(*args, **kwargs)

    monkeypatch.setattr(coordinator, "_fail_run", track_fail_attempt)
    coordinator.start()
    try:
        accepted = coordinator.submit(
            message_event(f"coordinator:cancelled:{type(late_error).__name__}")
        )
        assert processor.started.wait(timeout=1)

        repository.cancel_if_active(accepted.run_id, "external cancellation")
        processor.release.set()

        deadline = time.monotonic() + 1
        while coordinator.active_count and time.monotonic() < deadline:
            time.sleep(0.005)

        assert coordinator.active_count == 0
        assert repository.get(accepted.run_id).state.status == HubRunStatus.CANCELLED
        assert fail_attempts == []
        assert not any(
            error.get("name") == "run.processor_failed" for error in recorder.errors
        )
        assert not any(
            event.get("event") in {"run.processor_failed", "run.worker_failed"}
            for event in observed
        )
    finally:
        processor.release.set()
        coordinator.stop(graceful_timeout_seconds=1)


def test_unknown_error_codes_always_use_the_safe_public_message() -> None:
    chinese = _public_error_message("HUB-UNKNOWN", "可以直接显示的业务说明")
    technical = _public_error_message(
        "HUB-UNKNOWN",
        "The operation failed with a private timeout error.",
    )

    assert chinese == technical
    assert "业务说明" not in chinese
    assert "private timeout" not in technical
    assert "联系我的管理员" in chinese


def test_loop_stall_reports_stopped_not_still_waiting_or_completed() -> None:
    message = _public_error_message("HUB-AGENT-TOOL-LOOP-STALLED", "PRIVATE-RESULT")
    assert "已停止本次执行" in message
    assert "任务尚未完成" in message
    assert "如果超过一定时间" not in message
    assert "PRIVATE" not in message
