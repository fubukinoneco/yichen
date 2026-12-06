from __future__ import annotations

import sqlite3
import threading
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    HubRunStatus,
    HubRuntimeConfig,
    InMemoryRunRepository,
    InteractionKind,
    PendingInteraction,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
)
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.coordinator import RunCoordinator, scheduling_key_for_event
from core.beichen_hub.contracts import new_invocation_id
from core.beichen_hub.formal_task_scheduling import (
    FormalTaskReference,
)
from core.beichen_hub.xingshi_graph.formal_analysis import build_formal_inbound_event
from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem

from .runtime_factories import message_event
from .test_agent_runner import (
    FakeGateway,
    build_runtime,
    capability,
    core_admin_message_event,
    final_output,
)
from .test_xingshi_formal_analysis import _submit_payload_for_retry_hashes


TASK = FormalTaskReference("formal-run-1", "formal-job-1")


def _formal_event(key: str, *, task: FormalTaskReference = TASK):
    payload = _submit_payload_for_retry_hashes().model_copy(
        update={
            "run_id": task.formal_run_id,
            "job_id": task.job_id,
            "step_id": key,
        }
    )
    return build_formal_inbound_event(
        payload,
        prompt="Complete this isolated scheduler fixture.",
        input_sha256="2" * 64,
        reading_view_sha256="3" * 64,
    )


def _wait_until(predicate, *, timeout: float = 2) -> None:
    deadline = time.monotonic() + timeout
    while not predicate():
        assert time.monotonic() < deadline, (
            "scheduler did not reach its expected boundary"
        )
        time.sleep(0.005)


class _CheckpointProcessor:
    def __init__(self, *, child_failure: bool = False, second_child: bool = False):
        self.coordinator = None
        self.child_failure = child_failure
        self.second_child = second_child
        self.parent_started = threading.Event()
        self.parent_checkpoint = threading.Event()
        self.child_started = threading.Event()
        self.child_release = threading.Event()
        self.finished = threading.Event()
        self.calls = []
        self.parent_calls = 0
        self.max_active = 0
        self.active = 0
        self._lock = threading.Lock()

    def process(self, context):
        with self._lock:
            self.active += 1
            self.max_active = max(self.max_active, self.active)
            self.calls.append(context.root_event.session.session_id)
        try:
            if context.root_event.source.adapter == "xingshi_formal":
                self.child_started.set()
                assert context.safe_boundary_reason() is None
                assert self.child_release.wait(timeout=2)
                context.raise_if_cancelled()
                if self.child_failure:
                    raise RuntimeError("isolated formal child failure")
                return RunDirective(kind=RunDirectiveKind.COMPLETE)
            if context.root_event.session.session_id == "parent":
                self.parent_calls += 1
                if self.parent_calls == 1:
                    self.parent_started.set()
                    assert self.parent_checkpoint.wait(timeout=2)
                elif self.parent_calls == 2 and self.second_child:
                    self.coordinator.submit(
                        _formal_event("second-child"), trusted_formal_task=TASK
                    )
                reason = context.safe_boundary_reason()
                if reason == "formal_task_dependency":
                    return RunDirective(
                        kind=RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY,
                        safe_boundary_reason=reason,
                    )
                self.finished.set()
            return RunDirective(kind=RunDirectiveKind.COMPLETE)
        finally:
            with self._lock:
                self.active -= 1


def _coordinator(processor, *, repository=None, scheduling=None, generation=1):
    coordinator = RunCoordinator(
        generation=generation,
        config=HubRuntimeConfig(
            worker_threads=4,
            input_queue_size=16,
            coordinator_interval_seconds=0.005,
        ),
        repository=repository or InMemoryRunRepository(),
        processor=processor,
        confirmation_policy=SameActorConfirmationPolicy(),
        publish_response=lambda *_args, **_kwargs: None,
        formal_task_scheduling=scheduling,
        personality_capacity_provider=lambda: 32,
    )
    processor.coordinator = coordinator
    return coordinator


def _submit_parent(coordinator, processor):
    parent = coordinator.submit(
        message_event("parent", session_id="parent").model_copy(
            update={"direct_user_interaction": True}
        )
    )
    assert processor.parent_started.wait(timeout=2)
    assert coordinator.register_formal_task_dependency(
        parent.run_id, TASK, generation=coordinator.generation
    )
    return parent


@pytest.mark.parametrize(
    "child_failure,second_child", [(False, False), (True, False), (False, True)]
)
def test_parent_yields_its_only_slot_and_resumes_after_each_admitted_child(
    child_failure, second_child
):
    processor = _CheckpointProcessor(
        child_failure=child_failure, second_child=second_child
    )
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        parent = _submit_parent(coordinator, processor)
        child = coordinator.submit(
            _formal_event("first-child"), trusted_formal_task=TASK
        )
        assert not processor.child_started.wait(timeout=0.03)
        assert coordinator.active_count == 1
        processor.parent_checkpoint.set()
        assert processor.child_started.wait(timeout=2)
        assert not processor.finished.is_set()
        assert coordinator.active_count == 1
        processor.child_release.set()
        assert processor.finished.wait(timeout=2)
        _wait_until(
            lambda: coordinator.active_count == 0 and coordinator.queued_count == 0
        )
        assert (
            coordinator._repository.get(parent.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        assert coordinator._repository.get(child.run_id).state.status == (
            HubRunStatus.FAILED if child_failure else HubRunStatus.COMPLETED
        )
        assert processor.max_active == 1
        assert processor.parent_calls == (3 if second_child else 2)
        assert not coordinator._requested_formal_tasks
        assert not coordinator._pending_formal_tasks
    finally:
        processor.parent_checkpoint.set()
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)


@pytest.mark.parametrize(
    "trusted,task",
    [(False, TASK), (True, FormalTaskReference("other-run", "other-job"))],
)
def test_metadata_or_an_unrelated_formal_task_cannot_borrow_a_parent_slot(
    trusted, task
):
    processor = _CheckpointProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        _submit_parent(coordinator, processor)
        coordinator.submit(
            _formal_event("unrelated-child", task=task),
            trusted_formal_task=task if trusted else None,
        )
        assert not processor.child_started.wait(timeout=0.03)
        processor.parent_checkpoint.set()
        assert processor.finished.wait(timeout=2)
        assert processor.child_started.wait(timeout=2)
        processor.child_release.set()
        _wait_until(
            lambda: coordinator.active_count == 0 and coordinator.queued_count == 0
        )
        assert processor.parent_calls == 1
        assert processor.max_active == 1
    finally:
        processor.parent_checkpoint.set()
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)


@pytest.mark.parametrize("cancel_child", [False, True])
def test_trusted_retry_only_indexes_a_duplicate_that_is_still_scheduled(cancel_child):
    processor = _CheckpointProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        _submit_parent(coordinator, processor)
        event = _formal_event("admission-retry-child")
        child = coordinator.submit(event)
        if cancel_child:
            coordinator.cancel(child.run_id, reason="isolated child cancellation")
        duplicate = coordinator.submit(event, trusted_formal_task=TASK)
        assert duplicate.duplicate
        assert duplicate.run_id == child.run_id
        processor.parent_checkpoint.set()
        if cancel_child:
            assert processor.finished.wait(timeout=2)
            assert not processor.child_started.is_set()
        else:
            assert processor.child_started.wait(timeout=2)
            assert not processor.finished.is_set()
            processor.child_release.set()
            assert processor.finished.wait(timeout=2)
        _wait_until(
            lambda: coordinator.active_count == 0 and coordinator.queued_count == 0
        )
        assert processor.parent_calls == (1 if cancel_child else 2)
        assert processor.max_active == 1
        assert not coordinator._requested_formal_tasks
        assert not coordinator._pending_formal_tasks
    finally:
        processor.parent_checkpoint.set()
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)


@pytest.mark.parametrize("cancel_parent", [False, True])
def test_cancellation_releases_waiting_without_cancelling_an_independent_host_job(
    cancel_parent,
):
    processor = _CheckpointProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        parent = _submit_parent(coordinator, processor)
        child = coordinator.submit(
            _formal_event("cancel-child"), trusted_formal_task=TASK
        )
        if cancel_parent:
            processor.parent_checkpoint.set()
            assert processor.child_started.wait(timeout=2)
            coordinator.cancel(parent.run_id, reason="isolated parent cancellation")
            assert (
                coordinator._repository.get(child.run_id).state.status
                == HubRunStatus.RUNNING
            )
            processor.child_release.set()
        else:
            coordinator.cancel(child.run_id, reason="isolated child cancellation")
            processor.parent_checkpoint.set()
            assert processor.finished.wait(timeout=2)
        _wait_until(
            lambda: coordinator.active_count == 0 and coordinator.queued_count == 0
        )
        assert coordinator._capacity_used == 0
        assert not coordinator._requested_formal_tasks
        assert not coordinator._pending_formal_tasks
    finally:
        processor.parent_checkpoint.set()
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)


def test_prepare_and_commit_gaps_do_not_park_a_parent_without_a_pending_child():
    processor = _CheckpointProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        _submit_parent(coordinator, processor)
        processor.parent_checkpoint.set()
        assert processor.finished.wait(timeout=2)
        _wait_until(lambda: coordinator.active_count == 0)
        assert processor.parent_calls == 1
        assert coordinator.queued_count == 0
    finally:
        processor.parent_checkpoint.set()
        coordinator.stop(graceful_timeout_seconds=2)


def test_actual_new_direct_input_keeps_priority_over_a_background_formal_child():
    processor = _CheckpointProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        _submit_parent(coordinator, processor)
        coordinator.submit(_formal_event("priority-child"), trusted_formal_task=TASK)
        coordinator.submit(
            message_event(
                "new-input", actor_id="another-person", session_id="direct-other"
            ).model_copy(update={"direct_user_interaction": True})
        )
        processor.parent_checkpoint.set()
        assert processor.child_started.wait(timeout=2)
        assert processor.calls[1] == "direct-other"
        processor.child_release.set()
        assert processor.finished.wait(timeout=2)
        _wait_until(lambda: coordinator.active_count == 0)
        assert processor.max_active == 1
    finally:
        processor.parent_checkpoint.set()
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)


def test_old_generation_cannot_register_a_new_parent_dependency():
    processor = _CheckpointProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        parent = coordinator.submit(message_event("parent", session_id="parent"))
        assert processor.parent_started.wait(timeout=2)
        assert not coordinator.register_formal_task_dependency(
            parent.run_id, TASK, generation=0
        )
        assert not coordinator._requested_formal_tasks
    finally:
        processor.parent_checkpoint.set()
        coordinator.stop(graceful_timeout_seconds=2)


def test_blocked_child_does_not_keep_its_parent_waiting():
    class WaitingProcessor(_CheckpointProcessor):
        def process(self, context):
            if context.root_event.source.adapter == "xingshi_formal":
                self.child_started.set()
                return RunDirective(
                    kind=RunDirectiveKind.WAIT_FOR_INPUT,
                    pending_interaction=PendingInteraction(
                        kind=InteractionKind.INPUT,
                        requested_by_invocation_id=new_invocation_id(),
                        prompt="An isolated fixture requires input.",
                    ),
                )
            return super().process(context)

    processor = WaitingProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        _submit_parent(coordinator, processor)
        child = coordinator.submit(
            _formal_event("blocked-child"), trusted_formal_task=TASK
        )
        processor.parent_checkpoint.set()
        assert processor.finished.wait(timeout=2)
        _wait_until(lambda: coordinator.active_count == 0)
        assert (
            coordinator._repository.get(child.run_id).state.status
            == HubRunStatus.WAITING_FOR_INPUT
        )
        assert not coordinator._pending_formal_tasks
    finally:
        processor.parent_checkpoint.set()
        coordinator.stop(graceful_timeout_seconds=2)


def test_same_path_interruption_inherits_the_dependency_without_restarting_the_job():
    class HandoffProcessor(_CheckpointProcessor):
        def process(self, context):
            if context.root_event.deduplication_key == "parent":
                self.calls.append("original-parent")
                self.parent_started.set()
                assert self.parent_checkpoint.wait(timeout=2)
                assert context.safe_boundary_reason() == "later_same_path_input"
                target = context.next_later_input()[0]
                context.inherit_later_input_work_thread(target)
                return RunDirective(
                    kind=RunDirectiveKind.COMPLETE,
                    safe_boundary_reason="later_same_path_input",
                )
            return super().process(context)

    processor = HandoffProcessor()
    coordinator = _coordinator(processor)
    coordinator.start()
    try:
        original = _submit_parent(coordinator, processor)
        coordinator.submit(_formal_event("handoff-child"), trusted_formal_task=TASK)
        latest = coordinator.submit(
            message_event("latest", session_id="parent").model_copy(
                update={"direct_user_interaction": True}
            )
        )
        processor.parent_checkpoint.set()
        assert processor.child_started.wait(timeout=2)
        assert coordinator._requested_formal_tasks[latest.run_id] == {TASK}
        assert (
            coordinator._repository.get(original.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        processor.child_release.set()
        assert processor.finished.wait(timeout=2)
        _wait_until(lambda: coordinator.active_count == 0)
        assert (
            coordinator._repository.get(latest.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        assert processor.calls[0] == "original-parent"
        assert processor.calls[1].startswith("xsf_")
        assert processor.calls[2] == "parent"
    finally:
        processor.parent_checkpoint.set()
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)


def test_durable_recovery_joins_only_trusted_requests_and_admissions(tmp_path):
    service = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    service.start()
    try:
        parent_event = message_event("parent", session_id="parent").model_copy(
            update={"direct_user_interaction": True}
        )
        child_event = _formal_event("recovered-child")
        registered = []
        for event in (parent_event, child_event):
            registered.append(
                service.run_repository.register_event(
                    event,
                    scheduling_key=scheduling_key_for_event(event),
                    confirmation_policy=SameActorConfirmationPolicy(),
                )
            )
        parent, child = registered
        service.formal_task_scheduling.record_request(parent.run_id, TASK)
        service.formal_task_scheduling.record_admission(child.run_id, TASK)
    finally:
        service.stop()

    reopened = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    reopened.start()
    processor = _CheckpointProcessor()
    processor.parent_checkpoint.set()
    coordinator = _coordinator(
        processor,
        repository=reopened.run_repository,
        scheduling=reopened.formal_task_scheduling,
        generation=2,
    )
    coordinator.start()
    try:
        assert processor.child_started.wait(timeout=2)
        assert not processor.parent_started.is_set()
        processor.child_release.set()
        assert processor.finished.wait(timeout=2)
        _wait_until(lambda: coordinator.active_count == 0)
        assert (
            reopened.run_repository.get(parent.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        assert processor.max_active == 1
    finally:
        processor.child_release.set()
        coordinator.stop(graceful_timeout_seconds=2)
        reopened.stop()


def test_schema_26_upgrade_preserves_existing_runs_and_adds_empty_admissions(tmp_path):
    config = RuntimeStateConfig(data_directory=str(tmp_path))
    service = RuntimeStateService(config=config)
    service.start()
    event = message_event("existing-schema-26")
    old = service.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    service.stop()
    with sqlite3.connect(tmp_path / config.database) as connection:
        connection.execute("DROP TABLE formal_task_scheduling_requests")
        connection.execute("DROP TABLE formal_task_scheduling_admissions")
        connection.execute(
            "UPDATE schema_meta SET value = '26' WHERE key = 'schema_version'"
        )
    upgraded = RuntimeStateService(config=config)
    upgraded.start()
    try:
        assert upgraded.run_repository.get(old.run_id).root_event == event
        state = upgraded.formal_task_scheduling.load(old.run_id)
        assert not state.requested_tasks
        assert state.admitted_task is None
    finally:
        upgraded.stop()


@pytest.mark.parametrize("invalid", [False, True])
def test_gateway_observes_only_a_validated_host_receipt(invalid):
    class Bridge:
        def request(self, run_id, operation, payload):
            return {
                "task_group_id": "group",
                "run_id": TASK.formal_run_id,
                "job_id": TASK.job_id,
                "duplicate": "false" if invalid else False,
            }

    observed = []
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(
            Bridge(),
            formal_task_observer=lambda task, context: observed.append(
                (task, context.run_id)
            ),
        ).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )
    arguments = {"task_kind": "daily_event", "period_key": "2026-09-04"}
    if invalid:
        with pytest.raises(ValueError, match="duplicate receipt"):
            registration.handler.execute(
                arguments, SimpleNamespace(run_id="parent-run")
            )
        assert not observed
    else:
        registration.handler.execute(arguments, SimpleNamespace(run_id="parent-run"))
        assert observed == [(TASK, "parent-run")]


def test_agent_checkpoint_preserves_successful_tool_receipt_and_does_not_replay(
    tmp_path,
):
    class DelegatingHandler:
        calls = 0
        runtime = None

        def execute(self, arguments, context):
            self.calls += 1
            assert self.runtime.register_formal_task_dependency(
                context.run_id, TASK, generation=context.runtime_generation
            )
            self.runtime.submit_formal_event(_formal_event("agent-child"), task=TASK)
            return {"label": "submitted-once", "value": arguments["value"]}

    class OrderedGateway(FakeGateway):
        def __init__(self, outputs):
            super().__init__(outputs)
            self.run_order = []

        def invoke(self, request, **kwargs):
            self.run_order.append(kwargs["run_id"])
            return super().invoke(request, **kwargs)

    handler = DelegatingHandler()
    gateway = OrderedGateway(
        [
            ChatOutput(
                items=[
                    ToolCallOutputItem(
                        tool_call=ToolCall(
                            call_id="delegate-1",
                            name="delegate_formal",
                            arguments={"value": 1},
                        )
                    )
                ]
            ),
            final_output("child complete"),
            final_output("parent resumed"),
        ]
    )
    runtime, _, recorder, _, _ = build_runtime(
        tmp_path,
        [],
        registrations=(capability("test.delegate_formal", "delegate_formal", handler),),
        gateway_override=gateway,
    )
    handler.runtime = runtime
    runtime.start()
    try:
        parent = runtime.submit_event(
            core_admin_message_event("agent-parent", session_id="parent")
        )
        _wait_until(
            lambda: runtime._repository.get(parent.run_id).state.status
            == HubRunStatus.COMPLETED
        )
        assert len(gateway.run_order) == 3
        assert gateway.run_order[0] == gateway.run_order[2] == parent.run_id
        assert gateway.run_order[1] != parent.run_id
        assert handler.calls == 1
        assert any(
            event["event"] == "agent.formal_task_dependency_checkpoint"
            for event in recorder.process_events
        )
        assert any(
            message.role == "tool"
            and "submitted-once" in (message.content[0].text or "")
            for message in gateway.requests[-1].input.messages
        )
    finally:
        runtime.stop()
