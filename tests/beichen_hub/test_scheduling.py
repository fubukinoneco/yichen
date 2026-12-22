from __future__ import annotations

import time
import hashlib
import json
from datetime import datetime, timedelta, timezone
from typing import Any

import pytest

from core.beichen_hub import (
    BeichenHubRuntime,
    CapabilityCatalogSnapshot,
    ExecutionContext,
    HubRunState,
    HubRunStatus,
    HubRuntimeConfig,
    InboundEvent,
    InteractionKind,
    PendingInteraction,
    ResolvedWorkMode,
    RunContext,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
    ScheduleEventSource,
    ScheduleKind,
    ScheduleExecutionMode,
    ScheduleOccurrenceStatus,
    ScheduleService,
    ScheduleStatus,
    ScheduledTask,
    SchedulerConfig,
    SubmissionResult,
    TextContentPart,
    ToolExecutionContext,
    WorkModeDefinition,
    WorkModeSelectionSource,
)
from core.beichen_hub.errors import HUB_SCHEDULE_CONFLICT, HubRuntimeError
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import (
    new_invocation_id,
    new_run_id,
    new_schedule_id,
    utc_now,
)
from core.beichen_hub.scheduling.event_factory import event_for_occurrence
from core.beichen_hub.automation_event_policy import AUTOMATION_NOTIFICATION_EVENT
from core.beichen_hub.scheduling.recurrence import (
    CalendarRule,
    next_calendar_occurrence,
)

from .runtime_factories import message_event


def wait_until(predicate: Any, timeout: float = 4) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.01)
    raise AssertionError("condition was not reached before timeout")


def state_service(tmp_path) -> RuntimeStateService:
    return RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )


def runtime_config() -> HubRuntimeConfig:
    return HubRuntimeConfig(
        worker_threads=1,
        input_queue_size=20,
        output_queue_size=0,
        coordinator_interval_seconds=0.005,
        graceful_shutdown_timeout_seconds=1,
        response_publish_timeout_seconds=0.01,
    )


def task(
    *,
    kind: ScheduleKind,
    next_fire_at,
    interval_seconds: int | None = None,
    make_up: bool = False,
) -> ScheduledTask:
    event = message_event(f"schedule:{new_schedule_id()}")
    assert event.execution is not None
    return ScheduledTask(
        schedule_id=new_schedule_id(),
        title="Scheduled check",
        content=[TextContentPart(text="check project")],
        kind=kind,
        run_at=next_fire_at if kind == ScheduleKind.ONCE else None,
        interval_seconds=interval_seconds,
        anchor_at=next_fire_at,
        next_fire_at=next_fire_at,
        source=event.source,
        actor=event.actor,
        session=event.session,
        reply_target=event.reply_target,
        execution=event.execution,
        make_up=make_up,
        make_up_instructions="run missed occurrences" if make_up else None,
    )


class CompleteProcessor:
    def process(self, context: RunContext) -> RunDirective:
        del context
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


class RecordingSubmitter:
    def __init__(self) -> None:
        self.events: list[InboundEvent] = []
        self.states: dict[str, HubRunState] = {}

    def submit(self, event) -> SubmissionResult:
        run_id = new_run_id()
        state = HubRunState.create(event.event_id, run_id=run_id)
        state = state.transition(HubRunStatus.RUNNING)
        state = state.transition(
            HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=PendingInteraction(
                kind=InteractionKind.INPUT,
                requested_by_invocation_id=new_invocation_id(),
                prompt="Keep this occurrence active.",
            ),
        )
        self.events.append(event)
        self.states[run_id] = state
        return SubmissionResult(
            event_id=event.event_id,
            run_id=run_id,
            accepted=True,
            scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )

    def get_run(self, run_id: str) -> HubRunState:
        return self.states[run_id]

    def complete(self, run_id: str) -> None:
        state = self.states[run_id]
        state = state.transition(HubRunStatus.QUEUED)
        state = state.transition(HubRunStatus.RUNNING)
        self.states[run_id] = state.transition(HubRunStatus.COMPLETED)


def tool_context_for(event: InboundEvent) -> ToolExecutionContext:
    assert event.execution is not None
    mode = ResolvedWorkMode(
        scope_key=f"session:{event.session.session_id}",
        definition=WorkModeDefinition(mode_id=1, title="Default"),
        source=WorkModeSelectionSource.DEFAULT,
    )
    catalog = CapabilityCatalogSnapshot.create(
        generation=1,
        work_mode_id=1,
        control_mode=event.execution.control_mode,
        capabilities=[],
    )
    return ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=mode.scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        runtime_generation=3,
        execution_context=event.execution,
        cancellation_check=lambda: False,
    )


def test_schedule_service_freezes_current_execution_context(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:context")
    assert event.execution is not None
    mode = ResolvedWorkMode(
        scope_key="session:context",
        definition=WorkModeDefinition(mode_id=1, title="Daily"),
        source=WorkModeSelectionSource.DEFAULT,
    )
    catalog = CapabilityCatalogSnapshot.create(
        generation=1,
        work_mode_id=1,
        control_mode=event.execution.control_mode,
        capabilities=[],
    )
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=mode.scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        runtime_generation=3,
        execution_context=ExecutionContext(
            control_mode=event.execution.control_mode,
        ),
        cancellation_check=lambda: False,
    )
    service = ScheduleService(state.schedules)
    run_at = utc_now() + timedelta(minutes=5)
    try:
        created = service.create(
            {
                "title": "One time",
                "content": "inspect state",
                "kind": "once",
                "run_at": run_at.isoformat(),
            },
            context,
        )
        assert created.source == event.source
        assert created.actor == event.actor
        assert created.session == event.session
        assert created.reply_target == event.reply_target
        assert created.execution.control_mode == event.execution.control_mode
        assert created.execution.model_route is None
        assert created.execution.work_mode_id == 1

        cancelled = service.cancel(created.schedule_id)
        assert cancelled.status == ScheduleStatus.CANCELLED
    finally:
        state.stop()


def test_schedule_service_updates_and_deletes_task(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:update")
    assert event.execution is not None
    mode = ResolvedWorkMode(
        scope_key="session:update",
        definition=WorkModeDefinition(mode_id=1, title="Default"),
        source=WorkModeSelectionSource.DEFAULT,
    )
    catalog = CapabilityCatalogSnapshot.create(
        generation=1,
        work_mode_id=1,
        control_mode=event.execution.control_mode,
        capabilities=[],
    )
    context = ToolExecutionContext(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        event_id=event.event_id,
        source=event.source,
        actor=event.actor,
        session=event.session,
        control_mode=event.execution.control_mode,
        work_mode=mode,
        work_mode_scope_key=mode.scope_key,
        catalog_snapshot=catalog,
        reply_target=event.reply_target,
        runtime_generation=3,
        execution_context=event.execution,
        cancellation_check=lambda: False,
    )
    service = ScheduleService(state.schedules)
    try:
        created = service.create(
            {
                "title": "Old",
                "content": "old content",
                "kind": "interval",
                "interval_seconds": 60,
            },
            context,
        )
        updated = service.update(
            created.schedule_id,
            {
                "title": "New",
                "content": "new content",
                "kind": "interval",
                "interval_seconds": 120,
            },
        )
        assert updated.title == "New"
        assert updated.interval_seconds == 120
        assert updated.content[0].text == "new content"
        assert updated.revision == created.revision + 1

        deleted = service.delete(created.schedule_id)
        assert deleted.schedule_id == created.schedule_id
        assert service.list() == []
    finally:
        state.stop()


def test_schedule_update_waits_until_in_flight_occurrence_is_terminal(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:update-in-flight")
    service = ScheduleService(state.schedules)
    created = service.create(
        {
            "title": "Frozen while claimed",
            "content": "old content",
            "kind": "interval",
            "interval_seconds": 60,
            "first_run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
        },
        tool_context_for(event),
    )
    try:
        claimed = state.schedules.claim_due(created.schedule_id, utc_now())
        assert claimed is not None
        with pytest.raises(HubRuntimeError) as conflict:
            service.update(created.schedule_id, {"content": "new content"})
        assert conflict.value.code == HUB_SCHEDULE_CONFLICT
        assert state.schedules.get(created.schedule_id).content[0].text == "old content"

        state.schedules.mark_submission_failed(claimed, "submission stopped")
        updated = service.update(created.schedule_id, {"content": "new content"})
        assert updated.content[0].text == "new content"
    finally:
        state.stop()


@pytest.mark.parametrize("stop_method", ("cancel", "delete"))
def test_stale_update_cannot_revive_stopped_plan(tmp_path, stop_method: str) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.INTERVAL,
        next_fire_at=utc_now() + timedelta(minutes=1),
        interval_seconds=60,
    )
    state.schedules.create(scheduled)
    stale_update = ScheduledTask.model_validate(
        scheduled.model_copy(
            update={
                "title": "stale update",
                "revision": scheduled.revision + 1,
                "updated_at": utc_now(),
            }
        )
    )
    try:
        stopped = getattr(state.schedules, stop_method)(scheduled.schedule_id)
        with pytest.raises(HubRuntimeError) as conflict:
            state.schedules.update(stale_update)
        assert conflict.value.code == HUB_SCHEDULE_CONFLICT
        current = state.schedules.get(scheduled.schedule_id)
        assert current.status == stopped.status
        assert current.revision == stopped.revision
    finally:
        state.stop()


@pytest.mark.parametrize("stop_method", ("cancel", "delete"))
def test_stopped_plan_finishes_existing_coalesced_occurrence(
    tmp_path,
    stop_method: str,
) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.INTERVAL,
        next_fire_at=utc_now() - timedelta(seconds=1),
        interval_seconds=60,
    )
    state.schedules.create(scheduled)
    try:
        coalesced = state.schedules.coalesce_due(scheduled.schedule_id, utc_now())
        assert coalesced is not None
        stopped = getattr(state.schedules, stop_method)(scheduled.schedule_id)

        due = state.schedules.list_due(utc_now(), limit=10)
        assert [item.schedule_id for item in due] == [scheduled.schedule_id]
        claimed = state.schedules.claim_coalesced(scheduled.schedule_id)
        assert claimed is not None
        assert claimed.occurrence_key == coalesced.occurrence_key
        current = state.schedules.get(scheduled.schedule_id)
        assert current.status == stopped.status
        assert current.pending_coalesced is False
        assert state.schedules.list_due(utc_now(), limit=10) == []
        occurrences = state.schedules.list_occurrences(scheduled.schedule_id)
        assert [item.occurrence_key for item in occurrences] == [
            coalesced.occurrence_key
        ]
    finally:
        state.stop()


def test_pending_active_pages_do_not_starve_work_or_exceed_one_slot(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    try:
        sink = RecordingSubmitter()
        anchor = utc_now() - timedelta(seconds=1)
        tasks = [
            state.schedules.create(task(
                kind=ScheduleKind.INTERVAL, next_fire_at=anchor, interval_seconds=600, make_up=True,
            ))
            for _ in range(9)
        ]
        initial = ScheduleEventSource(state.schedules, config=SchedulerConfig(due_batch_size=10))
        initial._submit, initial._get_run, initial._startup_reconciled = sink.submit, sink.get_run, True
        initial._tick()
        assert len(sink.events) == len(tasks)
        for scheduled in tasks:
            next_fire = state.schedules.get(scheduled.schedule_id).next_fire_at
            assert state.schedules.coalesce_due(scheduled.schedule_id, next_fire) is not None
        ordinary = [state.schedules.create(task(kind=ScheduleKind.ONCE, next_fire_at=anchor)) for _ in range(2)]
        scheduler = ScheduleEventSource(state.schedules, config=SchedulerConfig(due_batch_size=1))
        scheduler._submit, scheduler._get_run, scheduler._startup_reconciled = sink.submit, sink.get_run, True
        for _ in range(6):
            before = len(sink.events)
            scheduler._tick()
            assert len(sink.events) - before <= 1
        assert [event.payload.schedule_id for event in sink.events[len(tasks):]] == sorted(
            item.schedule_id for item in ordinary
        )
        assert all(state.schedules.get(item.schedule_id).pending_coalesced for item in tasks)
        sink.complete(state.schedules.get(tasks[0].schedule_id).last_run_id)
        for _ in range(4):
            scheduler._tick()
        assert len(sink.events) == len(tasks) + 3
        assert sink.events[-1].payload.schedule_id == tasks[0].schedule_id
    finally:
        state.stop()


def test_make_up_interval_coalesces_one_opportunity(
    tmp_path,
) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.INTERVAL,
        next_fire_at=utc_now() - timedelta(milliseconds=50),
        interval_seconds=1,
        make_up=True,
    )
    state.schedules.create(scheduled)
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(
        submit_event=submitter.submit,
        get_run=submitter.get_run,
    )
    try:
        wait_until(lambda: len(submitter.events) == 1)
        first_run_id = state.schedules.get(scheduled.schedule_id).last_run_id
        assert first_run_id is not None
        wait_until(
            lambda: any(
                occurrence.status
                == ScheduleOccurrenceStatus.COALESCED
                for occurrence in state.schedules.list_occurrences(
                    scheduled.schedule_id
                )
            ),
            timeout=2.5,
        )
        assert len(submitter.events) == 1

        submitter.complete(first_run_id)
        wait_until(lambda: len(submitter.events) == 2)
        occurrences = state.schedules.list_occurrences(
            scheduled.schedule_id
        )
        assert sum(
            item.status == ScheduleOccurrenceStatus.SUBMITTED
            for item in occurrences
        ) == 1
        assert sum(
            item.status == ScheduleOccurrenceStatus.SKIPPED
            for item in occurrences
        ) == 0

        source.stop()
        count_after_stop = len(
            state.schedules.list_occurrences(scheduled.schedule_id)
        )
        time.sleep(1.1)
        assert (
            len(state.schedules.list_occurrences(scheduled.schedule_id))
            == count_after_stop
        )
    finally:
        source.stop()
        state.stop()


def test_interval_without_make_up_skips_busy_period_instead_of_coalescing(
    tmp_path,
) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.INTERVAL,
        next_fire_at=utc_now() - timedelta(milliseconds=50),
        interval_seconds=1,
        make_up=False,
    )
    state.schedules.create(scheduled)
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(lambda: len(submitter.events) == 1)
        first_run_id = state.schedules.get(scheduled.schedule_id).last_run_id
        assert first_run_id is not None
        wait_until(
            lambda: any(
                occurrence.status == ScheduleOccurrenceStatus.SKIPPED
                for occurrence in state.schedules.list_occurrences(
                    scheduled.schedule_id
                )
            ),
            timeout=2.5,
        )
        occurrences = state.schedules.list_occurrences(scheduled.schedule_id)
        assert not any(
            item.status == ScheduleOccurrenceStatus.COALESCED
            for item in occurrences
        )
        assert state.schedules.get(scheduled.schedule_id).pending_coalesced is False

        submitter.complete(first_run_id)
        time.sleep(0.2)
        assert len(submitter.events) == 1
    finally:
        source.stop()
        state.stop()


def test_claim_executes_definition_frozen_after_due_list_snapshot(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() - timedelta(milliseconds=50),
        make_up=True,
    )
    state.schedules.create(scheduled)
    service = ScheduleService(state.schedules)
    original_claim = state.schedules.claim_due
    updated_revision: list[int] = []

    def claim_after_update(schedule_id, now):
        if not updated_revision:
            updated = service.update(
                schedule_id,
                {"content": "new content frozen by claim"},
            )
            updated_revision.append(updated.revision)
        return original_claim(schedule_id, now)

    state.schedules.claim_due = claim_after_update
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(lambda: len(submitter.events) == 1)
        occurrence = state.schedules.list_occurrences(scheduled.schedule_id)[0]
        assert occurrence.plan_revision == updated_revision[0]
        assert submitter.events[0].payload.content[0].text == (
            "new content frozen by claim"
        )
    finally:
        source.stop()
        state.stop()


def test_due_one_time_task_triggers_after_restart_and_runtime_start(
    tmp_path,
) -> None:
    first = state_service(tmp_path)
    first.start()
    scheduled = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() + timedelta(milliseconds=80),
        make_up=True,
    )
    first.schedules.create(scheduled)
    first.stop()
    time.sleep(0.1)

    second = state_service(tmp_path)
    source = ScheduleEventSource(
        second.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=runtime_config(),
        repository=second.run_repository,
        components=(second,),
        event_sources=(source,),
    )
    runtime.start()
    try:
        wait_until(
            lambda: second.schedules.get(scheduled.schedule_id).last_run_id
            is not None
        )
        restored = second.schedules.get(scheduled.schedule_id)
        assert restored.status == ScheduleStatus.COMPLETED
        assert restored.last_run_id is not None
        wait_until(
            lambda: runtime.get_run(restored.last_run_id).status
            == HubRunStatus.COMPLETED
        )
        wait_until(
            lambda: second.schedules.list_occurrences(
                scheduled.schedule_id
            )[0].status
            == ScheduleOccurrenceStatus.COMPLETED
        )
        occurrence = second.schedules.list_occurrences(
            scheduled.schedule_id
        )[0]
        assert occurrence.trigger_event_id is not None
        assert occurrence.run_id == restored.last_run_id
        assert source.health()["last_error"] is None
    finally:
        runtime.stop()


def test_calendar_monthly_31_skips_short_months_without_shifting() -> None:
    rule = CalendarRule(
        frequency="monthly",
        day=31,
        time="09:00",
        timezone="Asia/Hong_Kong",
    )
    after = datetime(2026, 2, 1, tzinfo=timezone.utc)
    assert next_calendar_occurrence(rule, after) == datetime(
        2026,
        3,
        31,
        1,
        tzinfo=timezone.utc,
    )


def test_schedule_service_persists_rich_free_plan_fields(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:rich")
    context = tool_context_for(event)
    run_at = utc_now() + timedelta(minutes=5)
    script = {
        "capability_id": "test.refresh_memory",
        "arguments": {"scope": "memory"},
    }
    script_hash = hashlib.sha256(
        json.dumps(
            script,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode()
    ).hexdigest()
    service = ScheduleService(state.schedules)
    try:
        created = service.create(
            {
                "name_zh": "刷新记忆",
                "name_en": "refresh_memory",
                "content": "refresh the memory index",
                "goal": "keep the index current",
                "kind": "once",
                "run_at": run_at.isoformat(),
                "execution_mode": "automation_script",
                "script": script,
                "script_sha256": script_hash,
                "make_up": True,
                "make_up_instructions": "Run one combined refresh for all missed times.",
                "notify_beichen": True,
                "notification_prompt": "Review the refresh result.",
                "planner": {"id": "person_1", "name": "Planner"},
            },
            context,
        )
        assert created.title == "刷新记忆"
        assert created.name_zh == "刷新记忆"
        assert created.name_en == "refresh_memory"
        assert created.execution_mode == ScheduleExecutionMode.AUTOMATION_SCRIPT
        assert created.make_up is True
        assert created.notify_beichen is True
        assert created.planner == "person_1"
        assert created.script_sha256 == script_hash
    finally:
        state.stop()


def test_free_plan_event_uses_trusted_beichen_identity(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:identity")
    service = ScheduleService(state.schedules)
    try:
        created = service.create(
            {
                "title": "Internal task",
                "content": "run internally",
                "kind": "once",
                "run_at": (utc_now() + timedelta(minutes=1)).isoformat(),
            },
            tool_context_for(event),
        )
        occurrence = state.schedules.claim_due(
            created.schedule_id,
            utc_now() + timedelta(minutes=2),
        )
        assert occurrence is not None
        trigger = event_for_occurrence(created, occurrence)
        assert trigger.source.adapter == "beichen_internal"
        assert trigger.source.module_id == "beichen.automation"
        assert trigger.actor.kind.value == "service"
        assert trigger.session.scope.value == "internal"
        assert trigger.reply_target is None
        assert trigger.metadata["trusted_internal_event"] is True
        assert trigger.metadata["beichen_automation_task"] is True
        assert trigger.source.metadata["trusted_internal_event"] is True
        assert trigger.execution.work_mode_id is None
        latest = state.schedules.latest_occurrences()
        assert latest[created.schedule_id].occurrence_key == occurrence.occurrence_key
    finally:
        state.stop()


def test_scheduler_submits_one_requested_result_notification(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:notification")
    service = ScheduleService(state.schedules)
    created = service.create(
        {
            "title": "Notify after run",
            "content": "finish the planned task",
            "kind": "once",
            "run_at": (utc_now() + timedelta(milliseconds=100)).isoformat(),
            "notify_beichen": True,
            "notification_prompt": "Review the planned task result once.",
        },
        tool_context_for(event),
    )
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(lambda: len(submitter.events) == 1)
        occurrence = state.schedules.latest_occurrences()[created.schedule_id]
        assert occurrence.run_id is not None
        submitter.complete(occurrence.run_id)
        wait_until(lambda: len(submitter.events) == 2)
        notification = submitter.events[1]
        assert notification.payload.event_name == AUTOMATION_NOTIFICATION_EVENT
        wait_until(
            lambda: state.schedules.latest_occurrences()[created.schedule_id].notification_sent
        )
        assert state.schedules.list_pending_notifications() == []
        time.sleep(0.05)
        assert len(submitter.events) == 2
    finally:
        source.stop()
        state.stop()


def test_delete_is_logical_and_retains_occurrence_audit(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() - timedelta(seconds=1),
    )
    state.schedules.create(scheduled)
    try:
        occurrence = state.schedules.claim_due(
            scheduled.schedule_id,
            utc_now(),
        )
        assert occurrence is not None
        deleted = state.schedules.delete(scheduled.schedule_id)
        assert deleted.status == ScheduleStatus.DELETED
        assert state.schedules.list_tasks() == []
        assert len(state.schedules.list_occurrences(scheduled.schedule_id)) == 1
    finally:
        state.stop()


def test_scheduler_recovers_claimed_occurrence_after_interruption(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() - timedelta(seconds=1),
    )
    state.schedules.create(scheduled)
    claimed = state.schedules.claim_due(scheduled.schedule_id, utc_now())
    assert claimed is not None
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(lambda: len(submitter.events) == 1)
        recovered = state.schedules.list_occurrences(scheduled.schedule_id)[0]
        assert recovered.status == ScheduleOccurrenceStatus.SUBMITTED
        assert submitter.events[0].source.adapter == "beichen_internal"
    finally:
        source.stop()
        state.stop()


@pytest.mark.parametrize(
    "fault", ["diagnostics", "occurrence_commit", "submit_result", "rejected", "unknown"]
)
def test_scheduler_reconciles_exact_admission_after_submission_fault(
    tmp_path, monkeypatch, caplog, fault: str,
) -> None:
    state = state_service(tmp_path)
    state.start()
    try:
        scheduled = task(
            kind=ScheduleKind.ONCE, next_fire_at=utc_now() - timedelta(seconds=1)
        )
        state.schedules.create(scheduled)
        claimed = state.schedules.claim_due(scheduled.schedule_id, utc_now())
        assert claimed is not None
        event = event_for_occurrence(scheduled, claimed)
        submitted_events: list[str] = []

        class Recorder:
            def record_process_event(self, payload):
                if fault == "diagnostics":
                    raise OSError("trace unavailable")

            def record_error(self, **kwargs):
                pass

        def submit(inbound):
            submitted_events.append(inbound.event_id)
            if fault == "rejected":
                raise ValueError("admission rejected")
            result = state.run_repository.register_event(
                inbound,
                scheduling_key="schedule",
                confirmation_policy=SameActorConfirmationPolicy(),
            )
            if fault in {"submit_result", "unknown"}:
                raise OSError("admission response unavailable")
            return result

        find_run = state.run_repository.find_by_deduplication_key

        def lookup(key):
            if fault == "unknown" and submitted_events:
                raise OSError("admission lookup unavailable")
            return find_run(key)

        source = ScheduleEventSource(
            state.schedules,
            config=SchedulerConfig(),
            recorder=Recorder(),
            find_run_by_deduplication_key=lookup,
        )
        source._submit = submit

        def latest():
            return state.schedules.list_occurrences(scheduled.schedule_id)[0]

        if fault == "rejected":
            with pytest.raises(ValueError, match="admission rejected"):
                source._submit_occurrence(scheduled, claimed)
            assert latest().status == ScheduleOccurrenceStatus.FAILED
            assert find_run(event.deduplication_key) is None
            return
        if fault == "occurrence_commit":
            def reject_commit(*args, **kwargs):
                raise OSError("occurrence write unavailable")

            with monkeypatch.context() as patch:
                patch.setattr(state.schedules, "mark_submitted", reject_commit)
                with pytest.raises(OSError, match="occurrence write unavailable"):
                    source._submit_occurrence(scheduled, claimed)
            assert latest().status == ScheduleOccurrenceStatus.CLAIMED
            source._recover_claimed()
        elif fault == "unknown":
            with pytest.raises(OSError, match="admission lookup unavailable"):
                source._submit_occurrence(scheduled, claimed)
            assert latest().status == ScheduleOccurrenceStatus.CLAIMED
            monkeypatch.setattr(source, "_find_run_by_deduplication_key", find_run)
            source._recover_claimed()
        else:
            source._submit_occurrence(scheduled, claimed)
        assert submitted_events == [event.event_id]
        admitted = find_run(event.deduplication_key)
        assert admitted is not None
        assert latest().status == ScheduleOccurrenceStatus.SUBMITTED
        assert latest().run_id == admitted.state.run_id
        assert latest().trigger_event_id == event.event_id
        assert state.schedules.mark_submission_failed(claimed, "stale").status == (
            ScheduleOccurrenceStatus.SUBMITTED
        )
        complete = admitted.state.transition(HubRunStatus.RUNNING).transition(
            HubRunStatus.COMPLETED
        )
        source._reconcile(lambda _run_id: complete)
        assert latest().status == ScheduleOccurrenceStatus.COMPLETED
        if fault == "diagnostics":
            assert "Scheduler diagnostics failed (schedule.submitted): OSError" in caplog.text
    finally:
        state.stop()


def test_cancelled_plan_still_recovers_already_claimed_occurrence(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:cancelled-claimed")
    service = ScheduleService(state.schedules)
    created = service.create(
        {
            "title": "Already claimed",
            "content": "finish accepted work",
            "kind": "once",
            "run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
        },
        tool_context_for(event),
    )
    claimed = state.schedules.claim_due(created.schedule_id, utc_now())
    assert claimed is not None
    service.cancel(created.schedule_id)
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(lambda: len(submitter.events) == 1)
        recovered = state.schedules.list_occurrences(created.schedule_id)[0]
        assert recovered.status == ScheduleOccurrenceStatus.SUBMITTED
        assert recovered.run_id is not None
    finally:
        source.stop()
        state.stop()


def test_scheduler_marks_missing_script_runner_as_failed(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:no-runner")
    service = ScheduleService(state.schedules)
    created = service.create(
        {
            "title": "Script task",
            "content": "run script",
            "kind": "once",
            "run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
            "execution_mode": "automation_script",
            "script": {"capability_id": "test.noop", "arguments": {}},
            "make_up": True,
            "make_up_instructions": "Retry the missed script once.",
        },
        tool_context_for(event),
    )
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(
            lambda: state.schedules.list_occurrences(created.schedule_id)
            and state.schedules.list_occurrences(created.schedule_id)[0].status
            == ScheduleOccurrenceStatus.FAILED
        )
        occurrence = state.schedules.list_occurrences(created.schedule_id)[0]
        assert occurrence.receipt is not None
        assert occurrence.receipt["reason_code"] == "runner_unavailable"
        assert not submitter.events
    finally:
        source.stop()
        state.stop()


@pytest.mark.parametrize("authorized", [True, False], ids=["authorized", "denied"])
def test_scheduler_composes_with_free_plan_script_port(tmp_path, authorized: bool) -> None:
    from core.automation.free_plan_script_port import (
        FreePlanScriptExecutionStatus,
        FreePlanScriptPort,
        FreePlanScriptRunnerOutcome,
    )

    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:port")
    service = ScheduleService(state.schedules)
    script = {"capability_id": "test.noop", "arguments": {}}
    script_hash = hashlib.sha256(
        json.dumps(
            script,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode()
    ).hexdigest()
    created = service.create(
        {
            "title": "Script port",
            "content": "run script",
            "kind": "once",
            "run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
            "execution_mode": "automation_script",
            "script": script,
            "script_sha256": script_hash,
            "make_up": True,
            "make_up_instructions": "Run the missed script.",
        },
        tool_context_for(event),
    )
    calls: list[str] = []
    authorization_calls: list[frozenset[str]] = []

    class Runner:
        def run(self, request):
            calls.append(request.occurrence_key)
            return FreePlanScriptRunnerOutcome(
                status=FreePlanScriptExecutionStatus.SUCCEEDED,
                reason_code="test_succeeded",
                message="done",
                output={"result": "ok"},
            )

    class Authorizer:
        def authorize(self, required_hard_permissions):
            authorization_calls.append(required_hard_permissions)
            return authorized and required_hard_permissions == frozenset()

    port = FreePlanScriptPort(
        runner=Runner(),
        authorizer=Authorizer(),
    )
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
        script_runner=port,
    )
    expected_status = (
        ScheduleOccurrenceStatus.COMPLETED if authorized else ScheduleOccurrenceStatus.FAILED
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(
            lambda: state.schedules.list_occurrences(created.schedule_id)
            and state.schedules.list_occurrences(created.schedule_id)[0].status
            == expected_status
        )
        assert authorization_calls == [frozenset()]
        assert len(calls) == (1 if authorized else 0)
        occurrence = state.schedules.list_occurrences(created.schedule_id)[0]
        assert occurrence.receipt is not None
        if authorized:
            assert occurrence.result_summary == "done"
            assert occurrence.receipt["reason_code"] == "test_succeeded"
            assert occurrence.receipt["status"] == "completed"
        else:
            assert occurrence.receipt["reason_code"] == "free_plan_authorization_denied"
            assert occurrence.receipt["status"] == "blocked"
    finally:
        source.stop()
        state.stop()


def test_scheduler_skips_persisted_overdue_task_without_make_up_on_startup(
    tmp_path,
) -> None:
    state = state_service(tmp_path)
    state.start()
    scheduled = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() - timedelta(seconds=1),
    )
    state.schedules.create(scheduled)
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(
            lambda: state.schedules.list_occurrences(scheduled.schedule_id)
            and state.schedules.list_occurrences(scheduled.schedule_id)[0].status
            == ScheduleOccurrenceStatus.SKIPPED
        )
        assert not submitter.events
        assert state.schedules.get(scheduled.schedule_id).status == ScheduleStatus.COMPLETED
    finally:
        source.stop()
        state.stop()


def test_scheduler_startup_scan_handles_make_up_and_no_make_up_together(
    tmp_path,
) -> None:
    state = state_service(tmp_path)
    state.start()
    make_up_task = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() - timedelta(seconds=2),
        make_up=True,
    )
    no_make_up_task = task(
        kind=ScheduleKind.ONCE,
        next_fire_at=utc_now() - timedelta(seconds=1),
    )
    state.schedules.create(make_up_task)
    state.schedules.create(no_make_up_task)
    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=1),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(
            lambda: state.schedules.list_occurrences(no_make_up_task.schedule_id)
            and state.schedules.list_occurrences(no_make_up_task.schedule_id)[0].status
            == ScheduleOccurrenceStatus.SKIPPED
        )
        wait_until(lambda: len(submitter.events) == 1)
        assert state.schedules.get(make_up_task.schedule_id).last_run_id is not None
        assert (
            state.schedules.list_occurrences(make_up_task.schedule_id)[0].status
            != ScheduleOccurrenceStatus.SKIPPED
        )
    finally:
        source.stop()
        state.stop()


def test_make_up_coalesced_occurrence_collects_later_missed_periods(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    anchor = utc_now() - timedelta(seconds=1)
    scheduled = task(
        kind=ScheduleKind.INTERVAL,
        next_fire_at=anchor,
        interval_seconds=1,
        make_up=True,
    )
    state.schedules.create(scheduled)
    try:
        first = state.schedules.claim_due(scheduled.schedule_id, anchor)
        assert first is not None
        coalesced = state.schedules.coalesce_due(
            scheduled.schedule_id,
            anchor + timedelta(seconds=3),
        )
        assert coalesced is not None
        initial_count = len(coalesced.missed_scheduled_for)
        assert initial_count >= 1
        assert (
            state.schedules.skip_due(
                scheduled.schedule_id,
                anchor + timedelta(seconds=5),
            )
            is None
        )
        occurrences = state.schedules.list_occurrences(scheduled.schedule_id)
        assert len(occurrences) == 2
        merged = next(
            item
            for item in occurrences
            if item.status == ScheduleOccurrenceStatus.COALESCED
        )
        assert len(merged.missed_scheduled_for) > initial_count
    finally:
        state.stop()


def test_scheduler_reconciles_claimed_script_without_rerunning_effect(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:claimed-script")
    service = ScheduleService(state.schedules)
    script = {"capability_id": "test.noop", "arguments": {}}
    script_hash = hashlib.sha256(
        json.dumps(
            script,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode()
    ).hexdigest()
    created = service.create(
        {
            "title": "Claimed script",
            "content": "run script",
            "kind": "once",
            "run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
            "execution_mode": "automation_script",
            "script": script,
            "script_sha256": script_hash,
        },
        tool_context_for(event),
    )
    claimed = state.schedules.claim_due(created.schedule_id, utc_now())
    assert claimed is not None
    state.schedules.mark_receipt(
        claimed.occurrence_key,
        {
            "receipt_type": "free_plan_script_operation",
            "status": "started",
            "schedule_id": created.schedule_id,
            "plan_revision": claimed.plan_revision,
            "occurrence_key": claimed.occurrence_key,
            "script_sha256": script_hash,
        },
    )
    service.delete(created.schedule_id)

    execute_calls: list[str] = []
    reconcile_calls: list[str] = []

    class Runner:
        def execute(self, request):
            execute_calls.append(request.occurrence_key)
            raise AssertionError("a started effect must not be executed again")

        def reconcile(self, request):
            reconcile_calls.append(request.occurrence_key)
            return {
                "status": "succeeded",
                "summary": "reconciled stored success",
                "receipt": {"execution_id": "exec_stored"},
            }

    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
        script_runner=Runner(),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(
            lambda: state.schedules.list_occurrences(created.schedule_id)[0].status
            == ScheduleOccurrenceStatus.COMPLETED
        )
        occurrence = state.schedules.list_occurrences(created.schedule_id)[0]
        assert execute_calls == []
        assert reconcile_calls == [claimed.occurrence_key]
        assert occurrence.receipt is not None
        assert occurrence.receipt["status"] == "completed"
        assert occurrence.receipt["execution_id"] == "exec_stored"
        assert occurrence.result_summary == "reconciled stored success"
    finally:
        source.stop()
        state.stop()


def test_scheduler_marks_started_script_unknown_when_evidence_is_missing(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    event = message_event("schedule:missing-script-evidence")
    service = ScheduleService(state.schedules)
    script = {"capability_id": "test.noop", "arguments": {}}
    script_hash = hashlib.sha256(
        json.dumps(
            script,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode()
    ).hexdigest()
    created = service.create(
        {
            "title": "Missing script evidence",
            "content": "run script",
            "kind": "once",
            "run_at": (utc_now() - timedelta(seconds=1)).isoformat(),
            "execution_mode": "automation_script",
            "script": script,
            "script_sha256": script_hash,
        },
        tool_context_for(event),
    )
    claimed = state.schedules.claim_due(created.schedule_id, utc_now())
    assert claimed is not None
    state.schedules.mark_receipt(
        claimed.occurrence_key,
        {
            "receipt_type": "free_plan_script_operation",
            "status": "started",
            "schedule_id": created.schedule_id,
            "plan_revision": claimed.plan_revision,
            "occurrence_key": claimed.occurrence_key,
            "script_sha256": script_hash,
        },
    )

    class Runner:
        def execute(self, request):
            raise AssertionError("missing historical evidence must not rerun the effect")

        def reconcile(self, request):
            return {
                "status": "effect_unknown",
                "reason_code": "free_plan_reconciliation_evidence_missing",
            }

    submitter = RecordingSubmitter()
    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
        script_runner=Runner(),
    )
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(
            lambda: state.schedules.list_occurrences(created.schedule_id)[0].status
            == ScheduleOccurrenceStatus.FAILED
        )
        occurrence = state.schedules.list_occurrences(created.schedule_id)[0]
        assert occurrence.receipt is not None
        assert occurrence.receipt["status"] == "effect_unknown"
        assert occurrence.receipt["reason_code"] == (
            "free_plan_reconciliation_evidence_missing"
        )
    finally:
        source.stop()
        state.stop()


def test_scheduler_result_observer_is_best_effort_per_tick(tmp_path) -> None:
    state = state_service(tmp_path)
    state.start()
    submitter = RecordingSubmitter()
    observed: list[tuple[bool, dict[str, Any]]] = []

    def observer(success: bool, result: dict[str, Any]) -> None:
        observed.append((success, dict(result)))
        raise RuntimeError("observer must not stop the scheduler")

    source = ScheduleEventSource(
        state.schedules,
        config=SchedulerConfig(poll_seconds=0.02, due_batch_size=20),
    )
    source.bind_result_observer(observer)
    source.start(submit_event=submitter.submit, get_run=submitter.get_run)
    try:
        wait_until(lambda: bool(observed))
        assert observed[0][0] is True
        assert source.health()["last_error"] is None
    finally:
        source.stop()
        state.stop()
