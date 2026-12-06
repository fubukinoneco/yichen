from __future__ import annotations

import queue
import threading
import time
from collections.abc import Mapping
from datetime import timedelta
from typing import Any
from unittest.mock import patch

import pytest

from core.beichen_hub import (
    BeichenHubRuntime,
    ConfirmationAuthorization,
    HubLifecycleStatus,
    HubResponseKind,
    HubRunPhase,
    HubRunStatus,
    HubRuntimeConfig,
    HubRuntimeError,
    InMemoryResponseOutboxRepository,
    InMemoryRunRepository,
    InteractionKind,
    PendingInteraction,
    ResponseTextItem,
    ResponseDeliveryService,
    RunContext,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
    SessionContext,
    SessionScope,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import new_invocation_id, utc_now

from .runtime_factories import interaction_event, message_event


def config(
    *,
    workers: int = 2,
    input_size: int = 20,
    output_size: int = 0,
    shutdown_timeout: float = 1,
) -> HubRuntimeConfig:
    return HubRuntimeConfig(
        worker_threads=workers,
        input_queue_size=input_size,
        output_queue_size=output_size,
        coordinator_interval_seconds=0.005,
        graceful_shutdown_timeout_seconds=shutdown_timeout,
        response_publish_timeout_seconds=0.01,
    )


def wait_until(predicate: Any, timeout: float = 2) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.005)
    raise AssertionError("condition was not reached before timeout")


class CompleteProcessor:
    def process(self, context: RunContext) -> RunDirective:
        context.publish(
            HubResponseKind.FINAL,
            [ResponseTextItem(text="done")],
        )
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


class GateProcessor:
    def __init__(self) -> None:
        self.release = threading.Event()
        self._condition = threading.Condition()
        self.started_sessions: list[str] = []
        self.active_by_session: dict[str, int] = {}
        self.max_active_by_session: dict[str, int] = {}
        self.max_active_total = 0

    def process(self, context: RunContext) -> RunDirective:
        session_id = context.trigger_event.session.session_id
        with self._condition:
            self.started_sessions.append(session_id)
            active = self.active_by_session.get(session_id, 0) + 1
            self.active_by_session[session_id] = active
            self.max_active_total = max(
                self.max_active_total, sum(self.active_by_session.values())
            )
            self.max_active_by_session[session_id] = max(
                active,
                self.max_active_by_session.get(session_id, 0),
            )
            self._condition.notify_all()
        self.release.wait(timeout=2)
        with self._condition:
            self.active_by_session[session_id] -= 1
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    def wait_for_starts(self, count: int) -> None:
        with self._condition:
            reached = self._condition.wait_for(
                lambda: len(self.started_sessions) >= count,
                timeout=1,
            )
        assert reached


class WaitThenCompleteProcessor:
    def __init__(self, kind: InteractionKind) -> None:
        self.kind = kind
        self.pending: PendingInteraction | None = None

    def process(self, context: RunContext) -> RunDirective:
        if context.trigger_event.event_type.value == "interaction_response":
            return RunDirective(kind=RunDirectiveKind.COMPLETE)
        self.pending = PendingInteraction(
            kind=self.kind,
            requested_by_invocation_id=new_invocation_id(),
            prompt="Please continue.",
            subject=(
                "project change"
                if self.kind == InteractionKind.CONFIRMATION
                else None
            ),
        )
        return RunDirective(
            kind=(
                RunDirectiveKind.WAIT_FOR_CONFIRMATION
                if self.kind == InteractionKind.CONFIRMATION
                else RunDirectiveKind.WAIT_FOR_INPUT
            ),
            pending_interaction=self.pending,
        )


class ExpiredWaitProcessor:
    def __init__(self) -> None:
        self.pending: PendingInteraction | None = None

    def process(self, context: RunContext) -> RunDirective:
        del context
        created_at = utc_now() - timedelta(minutes=2)
        self.pending = PendingInteraction(
            kind=InteractionKind.INPUT,
            requested_by_invocation_id=new_invocation_id(),
            prompt="This prompt has expired.",
            created_at=created_at,
            expires_at=created_at + timedelta(minutes=1),
        )
        return RunDirective(
            kind=RunDirectiveKind.WAIT_FOR_INPUT,
            pending_interaction=self.pending,
        )


class FailingProcessor:
    def process(self, context: RunContext) -> RunDirective:
        del context
        raise RuntimeError("private diagnostic detail")


class InvocationPhaseProcessor:
    def __init__(self) -> None:
        self.invocation_id = new_invocation_id()

    def process(self, context: RunContext) -> RunDirective:
        context.advance_phase(
            HubRunPhase.CALLING_MODEL,
            current_invocation_id=self.invocation_id,
        )
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


class FakeComponent:
    def __init__(self, name: str, *, fail_start: bool = False) -> None:
        self._name = name
        self.fail_start = fail_start
        self.started = False
        self.stopped = False

    @property
    def component_name(self) -> str:
        return self._name

    def start(self) -> None:
        if self.fail_start:
            raise RuntimeError("start failed")
        self.started = True

    def stop(self) -> None:
        self.stopped = True

    def health(self) -> Mapping[str, Any]:
        return {"status": "healthy" if self.started else "stopped"}


class FakeEventSource:
    def __init__(self, name: str, *, fail_start: bool = False) -> None:
        self._name = name
        self.fail_start = fail_start
        self.started = False
        self.stopped = False

    @property
    def component_name(self) -> str:
        return self._name

    def start(self, *, submit_event, get_run) -> None:
        del submit_event, get_run
        if self.fail_start:
            raise RuntimeError("source start failed")
        self.started = True

    def stop(self) -> None:
        self.stopped = True

    def health(self) -> Mapping[str, Any]:
        return {"status": "running" if self.started else "stopped"}


class RecoveryProbeRepository(InMemoryRunRepository):
    def __init__(self) -> None:
        super().__init__()
        self.recover_calls = 0

    def recover_runnable(self):
        self.recover_calls += 1
        return super().recover_runnable()


class _RejectingOutbox(InMemoryResponseOutboxRepository):
    def __init__(self) -> None:
        super().__init__()
        self.attempted = threading.Event()

    def enqueue(self, response, *, emission_key):
        del response, emission_key
        self.attempted.set()
        raise OSError("simulated crash before outbox write")


class _TerminalDirectiveProcessor:
    def __init__(self, kind: RunDirectiveKind) -> None:
        self.kind = kind

    def process(self, context: RunContext) -> RunDirective:
        del context
        return RunDirective(
            kind=self.kind,
            failure_code="TEST-TERMINAL-ERROR",
            public_message="The terminal result failed.",
            internal_message="simulated terminal diagnostic",
        )


class _LegacyRunRepository:
    """Pre-extension RunRepository shape used by existing Python embedders."""

    def __init__(self) -> None:
        self.delegate = InMemoryRunRepository()

    def find_by_deduplication_key(self, key: str) -> Any:
        return self.delegate.find_by_deduplication_key(key)

    def register_event(
        self,
        event: Any,
        *,
        scheduling_key: str,
        confirmation_policy: Any,
    ) -> Any:
        return self.delegate.register_event(
            event,
            scheduling_key=scheduling_key,
            confirmation_policy=confirmation_policy,
        )

    def get(self, run_id: str) -> Any:
        return self.delegate.get(run_id)

    def recover_runnable(self) -> list[Any]:
        return self.delegate.recover_runnable()

    def claim_for_execution(
        self,
        run_id: str,
        *,
        generation: int,
        lease_id: str,
    ) -> Any:
        return self.delegate.claim_for_execution(
            run_id,
            generation=generation,
            lease_id=lease_id,
        )

    def replace_state(
        self,
        run_id: str,
        *,
        expected_revision: int,
        state: Any,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> Any:
        return self.delegate.replace_state(
            run_id,
            expected_revision=expected_revision,
            state=state,
            generation=generation,
            lease_id=lease_id,
        )

    def advance_phase(
        self,
        run_id: str,
        phase: HubRunPhase,
        *,
        current_invocation_id: str | None = None,
        generation: int | None = None,
        lease_id: str | None = None,
    ) -> Any:
        return self.delegate.advance_phase(
            run_id,
            phase,
            current_invocation_id=current_invocation_id,
            generation=generation,
            lease_id=lease_id,
        )

    def allocate_response_sequence(self, run_id: str) -> int:
        return self.delegate.allocate_response_sequence(run_id)

    def cancel_if_active(self, run_id: str, reason: str) -> Any:
        return self.delegate.cancel_if_active(run_id, reason)

    def status_counts(self) -> dict[str, int]:
        return self.delegate.status_counts()


def test_same_and_different_sessions_are_globally_serial() -> None:
    processor = GateProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(workers=3),
    )
    runtime.start()
    try:
        runtime.submit_event(message_event("m:1", session_id="same"))
        processor.wait_for_starts(1)
        runtime.submit_event(message_event("m:2", session_id="same"))
        runtime.submit_event(message_event("m:3", session_id="other"))

        assert processor.started_sessions == ["same"]
        assert runtime.health().active_runs == 1
        assert runtime.health().queued_runs == 2
        assert processor.max_active_by_session["same"] == 1
        processor.release.set()
        processor.wait_for_starts(3)
        wait_until(lambda: runtime.health().active_runs == 0)
        assert processor.started_sessions == ["same", "same", "other"]
        assert processor.max_active_total == 1
        assert processor.max_active_by_session == {"same": 1, "other": 1}
    finally:
        processor.release.set()
        runtime.stop()


def test_duplicate_submission_is_acknowledged_without_new_work() -> None:
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(),
    )
    runtime.start()
    try:
        first = runtime.submit_event(message_event("m:duplicate"))
        duplicate = runtime.submit_event(message_event("m:duplicate"))
        assert first.run_id == duplicate.run_id
        assert duplicate.accepted is True
        assert duplicate.duplicate is True
        assert duplicate.scheduled is False
    finally:
        runtime.stop()


def test_waiting_run_survives_stop_start_with_same_repository() -> None:
    repository = InMemoryRunRepository()
    processor = WaitThenCompleteProcessor(InteractionKind.INPUT)
    runtime = BeichenHubRuntime(
        processor=processor,
        repository=repository,
        config=config(),
    )
    runtime.start()
    created = runtime.submit_event(message_event("m:wait"))
    wait_until(
        lambda: runtime.get_run(created.run_id).status
        == HubRunStatus.WAITING_FOR_INPUT
    )
    runtime.stop()
    assert runtime.get_run(created.run_id).status == HubRunStatus.WAITING_FOR_INPUT
    assert repository.get(created.run_id).next_response_sequence == 2

    runtime.start()
    try:
        assert repository.get(created.run_id).next_response_sequence == 2
        assert processor.pending is not None
        resumed = runtime.submit_event(
            interaction_event(
                "input:resume",
                run_id=created.run_id,
                interaction_id=processor.pending.interaction_id,
                interaction_kind=InteractionKind.INPUT,
            )
        )
        assert resumed.resumed is True
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.COMPLETED
        )
    finally:
        runtime.stop()


@pytest.mark.parametrize(
    ("kind", "status"),
    [
        (InteractionKind.INPUT, HubRunStatus.WAITING_FOR_INPUT),
        (
            InteractionKind.CONFIRMATION,
            HubRunStatus.WAITING_FOR_CONFIRMATION,
        ),
    ],
)
def test_waiting_run_can_be_cancelled(
    kind: InteractionKind,
    status: HubRunStatus,
) -> None:
    runtime = BeichenHubRuntime(
        processor=WaitThenCompleteProcessor(kind),
        config=config(),
    )
    runtime.start()
    try:
        created = runtime.submit_event(message_event(f"cancel:{kind.value}"))
        wait_until(lambda: runtime.get_run(created.run_id).status == status)

        cancelled = runtime.cancel_run(created.run_id, reason="user cancelled wait")

        assert cancelled.status == HubRunStatus.CANCELLED
        assert cancelled.cancellation_reason == "user cancelled wait"
        assert cancelled.pending_interaction is None
    finally:
        runtime.stop()


def test_interaction_response_is_one_shot_but_same_event_replay_is_idempotent() -> None:
    processor = WaitThenCompleteProcessor(InteractionKind.INPUT)
    runtime = BeichenHubRuntime(processor=processor, config=config())
    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:one-shot"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        assert processor.pending is not None
        response = interaction_event(
            "input:one-shot",
            run_id=created.run_id,
            interaction_id=processor.pending.interaction_id,
            interaction_kind=InteractionKind.INPUT,
        )
        accepted = runtime.submit_event(response)
        replay = runtime.submit_event(response)
        assert accepted.resumed is True
        assert replay.duplicate is True
        with pytest.raises(HubRuntimeError) as captured:
            runtime.submit_event(
                interaction_event(
                    "input:second-response",
                    run_id=created.run_id,
                    interaction_id=processor.pending.interaction_id,
                    interaction_kind=InteractionKind.INPUT,
                )
            )
        assert captured.value.code == "HUB-INTERACTION-MISMATCH"
    finally:
        runtime.stop()


def test_expired_interaction_is_timed_out_and_publishes_terminal_error() -> None:
    processor = ExpiredWaitProcessor()
    runtime = BeichenHubRuntime(processor=processor, config=config())
    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:expired-interaction"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.TIMED_OUT
        )
        assert processor.pending is not None
        responses = [runtime.get_response(timeout=1), runtime.get_response(timeout=1)]
        assert [response.kind for response in responses] == [
            HubResponseKind.INTERACTION,
            HubResponseKind.ERROR,
        ]
        assert responses[0].items[0].expires_at == processor.pending.expires_at
        assert responses[1].items[0].code == "HUB-INTERACTION-EXPIRED"
        with pytest.raises(HubRuntimeError) as captured:
            runtime.submit_event(
                interaction_event(
                    "input:expired-response",
                    run_id=created.run_id,
                    interaction_id=processor.pending.interaction_id,
                    interaction_kind=InteractionKind.INPUT,
                )
            )
        assert captured.value.code == "HUB-INTERACTION-MISMATCH"
    finally:
        runtime.stop()


def test_start_reconciles_waiting_interaction_missing_from_outbox() -> None:
    repository = InMemoryRunRepository()
    processor = WaitThenCompleteProcessor(InteractionKind.INPUT)
    first = BeichenHubRuntime(
        processor=processor,
        repository=repository,
        config=config(),
    )
    first.start()
    created = first.submit_event(message_event("m:lost-interaction-outbox"))
    wait_until(
        lambda: first.get_run(created.run_id).status
        == HubRunStatus.WAITING_FOR_INPUT
    )
    assert repository.get(created.run_id).next_response_sequence == 2
    first.stop()

    replacement_delivery = ResponseDeliveryService(
        InMemoryResponseOutboxRepository()
    )
    second = BeichenHubRuntime(
        processor=processor,
        repository=repository,
        response_delivery=replacement_delivery,
        config=config(),
    )
    second.start()
    try:
        recovered = second.get_response(timeout=1)
        assert recovered.kind == HubResponseKind.INTERACTION
        assert recovered.sequence == 2
        assert recovered.items[0].interaction_id == (
            processor.pending.interaction_id
        )
        assert repository.get(created.run_id).next_response_sequence == 3
    finally:
        second.stop()


@pytest.mark.parametrize(
    ("directive_kind", "terminal_status", "retryable"),
    [
        (RunDirectiveKind.FAIL, HubRunStatus.FAILED, False),
        (RunDirectiveKind.TIME_OUT, HubRunStatus.TIMED_OUT, True),
    ],
)
def test_terminal_error_intent_reconciles_after_outbox_crash(
    directive_kind: RunDirectiveKind,
    terminal_status: HubRunStatus,
    retryable: bool,
) -> None:
    repository = InMemoryRunRepository()
    rejecting_outbox = _RejectingOutbox()
    first = BeichenHubRuntime(
        processor=_TerminalDirectiveProcessor(directive_kind),
        repository=repository,
        response_delivery=ResponseDeliveryService(rejecting_outbox),
        config=config(),
    )
    first.start()
    event = message_event(f"terminal-intent:{directive_kind.value}")
    event = event.model_copy(
        update={"metadata": {"beichen_auto_diagnostic": True}}
    )
    created = first.submit_event(event)
    wait_until(lambda: first.get_run(created.run_id).status == terminal_status)
    assert rejecting_outbox.attempted.wait(1)
    stored = repository.get(created.run_id)
    assert stored.terminal_response_intent is not None
    assert stored.next_response_sequence == 1
    first.stop()

    delivery = ResponseDeliveryService(InMemoryResponseOutboxRepository())
    second = BeichenHubRuntime(
        processor=_TerminalDirectiveProcessor(directive_kind),
        repository=repository,
        response_delivery=delivery,
        config=config(),
    )
    second.start()
    response = second.get_response(timeout=1)
    assert response.kind == HubResponseKind.ERROR
    assert response.sequence == 1
    assert response.items[0].code == "TEST-TERMINAL-ERROR"
    assert response.items[0].retryable is retryable
    assert repository.get(created.run_id).next_response_sequence == 2
    second.stop()

    second.start()
    try:
        assert repository.get(created.run_id).next_response_sequence == 2
        with pytest.raises(queue.Empty):
            second.get_response_nowait()
    finally:
        second.stop()


def test_legacy_run_repository_starts_and_publishes_failure_without_extensions() -> None:
    repository = _LegacyRunRepository()
    runtime = BeichenHubRuntime(
        processor=_TerminalDirectiveProcessor(RunDirectiveKind.FAIL),
        repository=repository,
        config=config(),
    )
    runtime.start()
    try:
        created = runtime.submit_event(message_event("legacy-repository:failure"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status == HubRunStatus.FAILED
        )
        response = runtime.get_response(timeout=1)
        assert response.kind == HubResponseKind.ERROR
        assert response.items[0].code == "TEST-TERMINAL-ERROR"
        assert repository.delegate.get(created.run_id).terminal_response_intent is None
    finally:
        runtime.stop()


def test_other_actor_confirmation_is_recorded_and_denied_by_policy() -> None:
    processor = WaitThenCompleteProcessor(InteractionKind.CONFIRMATION)
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(),
    )
    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:confirm"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.WAITING_FOR_CONFIRMATION
        )
        assert processor.pending is not None
        denied = runtime.submit_event(
            interaction_event(
                "confirm:other",
                run_id=created.run_id,
                interaction_id=processor.pending.interaction_id,
                interaction_kind=InteractionKind.CONFIRMATION,
                actor_id="user-2",
            )
        )
        assert denied.accepted is True
        assert denied.scheduled is False
        assert (
            denied.confirmation_authorization
            == ConfirmationAuthorization.DENIED
        )
        assert (
            runtime.get_run(created.run_id).status
            == HubRunStatus.WAITING_FOR_CONFIRMATION
        )

        responses = []
        while True:
            try:
                responses.append(runtime.get_response_nowait())
            except queue.Empty:
                break
        public_errors = [
            item
            for response in responses
            for item in response.items
            if item.kind == "error"
        ]
        assert public_errors[-1].code == "HUB-CONFIRMATION-ACTOR-DENIED"
    finally:
        runtime.stop()


def test_shutdown_timeout_cancels_active_run_and_ignores_late_result() -> None:
    processor = GateProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(workers=1, shutdown_timeout=0.02),
    )
    runtime.start()
    created = runtime.submit_event(message_event("m:blocked"))
    processor.wait_for_starts(1)

    runtime.stop()
    cancelled = runtime.get_run(created.run_id)
    assert cancelled.status == HubRunStatus.CANCELLED
    assert cancelled.cancellation_reason is not None
    assert "HUB-SHUTDOWN-CANCELLED" in cancelled.cancellation_reason

    processor.release.set()
    time.sleep(0.05)
    assert runtime.get_run(created.run_id).status == HubRunStatus.CANCELLED


def test_shutdown_timeout_cancels_queued_and_active_runs() -> None:
    processor = GateProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(workers=1, input_size=2, shutdown_timeout=0.02),
    )
    runtime.start()
    first = runtime.submit_event(message_event("m:active", session_id="same"))
    second = runtime.submit_event(message_event("m:queued", session_id="same"))
    processor.wait_for_starts(1)

    runtime.stop()
    processor.release.set()
    assert runtime.get_run(first.run_id).status == HubRunStatus.CANCELLED
    assert runtime.get_run(second.run_id).status == HubRunStatus.CANCELLED


def test_input_capacity_counts_active_work() -> None:
    processor = GateProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(workers=1, input_size=1),
    )
    runtime.start()
    try:
        runtime.submit_event(message_event("m:capacity-1"))
        processor.wait_for_starts(1)
        with pytest.raises(HubRuntimeError) as captured:
            runtime.submit_event(message_event("m:capacity-2"))
        assert captured.value.code == "HUB-INPUT-QUEUE-FULL"
    finally:
        processor.release.set()
        runtime.stop()


def test_cancelling_queued_run_immediately_releases_input_capacity() -> None:
    processor = GateProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(workers=1, input_size=2),
    )
    runtime.start()
    try:
        active = runtime.submit_event(message_event("m:cancel-active"))
        processor.wait_for_starts(1)
        queued = runtime.submit_event(message_event("m:cancel-queued"))

        cancelled = runtime.cancel_run(queued.run_id, reason="test purge")

        assert cancelled.status == HubRunStatus.CANCELLED
        assert runtime.health().queued_runs == 0
        replacement = runtime.submit_event(message_event("m:cancel-replacement"))
        assert replacement.accepted is True
        assert runtime.get_run(active.run_id).status == HubRunStatus.RUNNING
    finally:
        processor.release.set()
        runtime.stop()


def test_response_capacity_failure_does_not_expose_internal_details() -> None:
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(output_size=1),
    )
    runtime.start()
    try:
        first = runtime.submit_event(message_event("m:output-1"))
        wait_until(
            lambda: runtime.get_run(first.run_id).status
            == HubRunStatus.COMPLETED
        )
        second = runtime.submit_event(message_event("m:output-2"))
        wait_until(
            lambda: runtime.get_run(second.run_id).status
            == HubRunStatus.FAILED
        )
        assert runtime.get_run(second.run_id).failure_code == (
            "HUB-PROCESSOR-FAILED"
        )
    finally:
        runtime.stop()


def test_scheduling_fallback_is_stable_when_session_id_is_missing() -> None:
    event = message_event("m:fallback")
    invalid_session = SessionContext.model_construct(
        session_id="",
        scope=SessionScope.DIRECT,
        external_id="external-session",
        thread_id=None,
        metadata={},
    )
    migrated = event.model_copy(update={"session": invalid_session})
    assert scheduling_key_for_event(migrated) == scheduling_key_for_event(migrated)


def test_sqlite_admission_reuses_the_scheduling_normalization_result(tmp_path) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(),
        repository=state.run_repository,
        components=(state,),
        information_adapter=state.information_adapter,
    )
    original = state.information_adapter.adapt
    with patch.object(
        state.information_adapter,
        "adapt",
        wraps=original,
    ) as adapt:
        runtime.start()
        try:
            submitted = runtime.submit_event(message_event("m:single-normalization"))
            wait_until(
                lambda: runtime.get_run(submitted.run_id).status
                == HubRunStatus.COMPLETED
            )
            assert adapt.call_count == 1
            record = state.information_control.query(event_id=submitted.event_id)
            assert record is not None
            assert record.channel_information is not None
            assert record.channel_information.path.path_key == (
                state.run_repository.get(submitted.run_id).scheduling_key
            )
        finally:
            runtime.stop()


def test_processor_exception_is_traced_but_public_response_is_sanitized() -> None:
    observed: list[dict[str, Any]] = []
    runtime = BeichenHubRuntime(
        processor=FailingProcessor(),
        config=config(),
        process_observer=observed.append,
    )
    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:failure"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.FAILED
        )
        response = runtime.get_response(timeout=1)
        error = response.items[0]
        assert error.kind == "error"
        assert error.code == "HUB-PROCESSOR-FAILED"
        assert "private diagnostic detail" not in error.message
        assert any(
            event.get("exception_message") == "private diagnostic detail"
            for event in observed
        )
    finally:
        runtime.stop()


def test_component_start_failure_rolls_back_started_components() -> None:
    first = FakeComponent("first")
    second = FakeComponent("second", fail_start=True)
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(),
        components=(first, second),
    )
    with pytest.raises(HubRuntimeError):
        runtime.start()
    assert first.started is True
    assert first.stopped is True
    assert runtime.lifecycle_status == HubLifecycleStatus.FAILED


def test_explicit_optional_component_failure_keeps_core_runtime_available() -> None:
    optional = FakeComponent("optional", fail_start=True)
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(),
        components=(optional,),
        optional_component_names=frozenset({"optional"}),
    )

    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:optional-component"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.COMPLETED
        )
        health = runtime.health()
        assert health.accepting_events is True
        assert health.component_health["optional"] == {
            "status": "degraded",
            "diagnostic_code": "beichen.optional_owner_start_failed",
            "error": "RuntimeError",
        }
        assert optional.stopped is True
    finally:
        runtime.stop()


def test_explicit_optional_event_source_failure_does_not_disable_ingress() -> None:
    optional = FakeEventSource("optional_source", fail_start=True)
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(),
        event_sources=(optional,),
        optional_event_source_names=frozenset({"optional_source"}),
    )

    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:optional-source"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.COMPLETED
        )
        health = runtime.health()
        assert health.accepting_events is True
        assert health.component_health["optional_source"] == {
            "status": "degraded",
            "diagnostic_code": "beichen.optional_owner_start_failed",
            "error": "RuntimeError",
        }
        assert optional.stopped is True
    finally:
        runtime.stop()


def test_missing_thread_ledger_uses_minimal_ingress_without_resuming_old_runs() -> None:
    repository = RecoveryProbeRepository()
    threaded_source = FakeEventSource("threaded_source")
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=config(),
        repository=repository,
        event_sources=(threaded_source,),
        logical_work_threads=object(),  # type: ignore[arg-type]
        logical_work_threads_available=lambda: False,
        event_source_names_requiring_logical_work_threads=frozenset(
            {"threaded_source"}
        ),
        degraded_ingress_predicate=lambda event: event.source.adapter == "test",
    )

    runtime.start()
    try:
        assert repository.recover_calls == 0
        assert threaded_source.started is False
        health = runtime.health()
        assert health.accepting_events is True
        assert health.component_health["logical_work_thread_runtime_binding"] == {
            "status": "degraded",
            "active": False,
            "resume_existing_runs": False,
            "ingress_profile": "minimal_trusted",
        }
        assert health.component_health["threaded_source"]["status"] == "disabled"

        created = runtime.submit_event(message_event("m:minimal-ingress"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.COMPLETED
        )
        blocked = message_event("m:blocked-ingress").model_copy(
            update={
                "source": message_event("m:blocked-source").source.model_copy(
                    update={"adapter": "external"}
                )
            }
        )
        with pytest.raises(HubRuntimeError) as denied:
            runtime.submit_event(blocked)
        assert denied.value.code == "HUB-RUNTIME-DEGRADED-INGRESS-DENIED"
    finally:
        runtime.stop()


def test_run_context_records_current_model_invocation() -> None:
    processor = InvocationPhaseProcessor()
    runtime = BeichenHubRuntime(
        processor=processor,
        config=config(),
    )
    runtime.start()
    try:
        created = runtime.submit_event(message_event("m:invocation-phase"))
        wait_until(
            lambda: runtime.get_run(created.run_id).status
            == HubRunStatus.COMPLETED
        )
        assert (
            runtime.get_run(created.run_id).current_invocation_id
            == processor.invocation_id
        )
    finally:
        runtime.stop()
