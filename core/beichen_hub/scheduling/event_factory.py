from __future__ import annotations

import hashlib
from typing import Any

from ..automation_event_policy import (
    AUTOMATION_ACTOR,
    AUTOMATION_NOTIFICATION_EVENT,
    AUTOMATION_SOURCE_INSTANCE,
    AUTOMATION_SOURCE_MODULE,
    REGISTERED_AUTOMATION_SOURCE_INSTANCE,
)

from ..contracts import (
    ActorKind,
    ActorReference,
    EventType,
    ExecutionContext,
    InboundEvent,
    ScheduleOwnership,
    ScheduleOccurrence,
    ScheduledTask,
    ScheduledTaskTriggerPayload,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
    utc_now,
)


def event_for_occurrence(
    task: ScheduledTask,
    occurrence: ScheduleOccurrence,
    *,
    execution: ExecutionContext | None = None,
) -> InboundEvent:
    """Build the ordinary M1 trigger for one schedule occurrence.

    No wakeup impersonates a person or reuses the creator's conversation.
    A registered wakeup has a separate internal origin; its grant is read from
    the schedule owner and never carried in the event. System ownership keeps
    its legacy source binding.
    """

    event_id = "evt_" + hashlib.sha256(
        occurrence.occurrence_key.encode("utf-8")
    ).hexdigest()[:32]
    if task.ownership == ScheduleOwnership.SYSTEM:
        source = task.source.model_copy(
            update={"external_event_id": occurrence.occurrence_key}
        )
        actor = task.actor
        session = task.session
        reply_target = task.reply_target
        metadata: dict[str, Any] = {"schedule_id": task.schedule_id}
    else:
        source = SourceContext(
            adapter="beichen_internal",
            instance_id=(REGISTERED_AUTOMATION_SOURCE_INSTANCE
                         if task.registered_authority is not None else AUTOMATION_SOURCE_INSTANCE),
            module_id=AUTOMATION_SOURCE_MODULE,
            external_event_id=occurrence.occurrence_key,
            metadata={
                "trusted_internal_event": True,
                "beichen_automation_task": True,
                "schedule_id": task.schedule_id,
                "plan_revision": occurrence.plan_revision,
            },
        )
        actor = ActorReference(
            kind=ActorKind.SERVICE,
            external_id=AUTOMATION_ACTOR,
            display_name="北辰自动化任务",
        )
        session = SessionContext(
            session_id=f"automation:{task.schedule_id}",
            scope=SessionScope.INTERNAL,
            external_id=task.schedule_id,
            thread_id=occurrence.occurrence_key,
        )
        reply_target = None
        metadata = {
            "schedule_id": task.schedule_id,
            "trusted_internal_event": True,
            "beichen_automation_task": True,
            "plan_revision": occurrence.plan_revision,
        }
    event_execution = execution or task.execution.model_copy(
        update={"model_route": None, "work_mode_id": None}
    )
    trigger_metadata = {
        **metadata,
        "occurrence_key": occurrence.occurrence_key,
        "execution_mode": task.execution_mode.value,
        "make_up": task.make_up,
        "missed_scheduled_for": [
            value.isoformat() for value in occurrence.missed_scheduled_for
        ],
        "missed_count": len(occurrence.missed_scheduled_for),
    }
    if occurrence.make_up_instructions:
        trigger_metadata["make_up_instructions"] = occurrence.make_up_instructions
    if task.goal:
        trigger_metadata["goal"] = task.goal
    if occurrence.script_sha256:
        trigger_metadata["script_sha256"] = occurrence.script_sha256
    return InboundEvent(
        event_id=event_id,
        deduplication_key=occurrence.deduplication_key,
        event_type=EventType.SCHEDULED_TASK_TRIGGER,
        occurred_at=utc_now(),
        source=source,
        actor=actor,
        session=session,
        reply_target=reply_target,
        execution=event_execution,
        payload=ScheduledTaskTriggerPayload(
            schedule_id=task.schedule_id,
            scheduled_for=occurrence.scheduled_for,
            content=task.content,
            metadata=trigger_metadata,
        ),
        metadata=metadata,
    )


def notification_event_for_occurrence(
    task: ScheduledTask,
    occurrence: ScheduleOccurrence,
    *,
    execution: ExecutionContext | None = None,
) -> InboundEvent:
    """Build the optional second, internal result-review wakeup."""

    digest = hashlib.sha256(
        f"notification:{occurrence.occurrence_key}".encode("utf-8")
    ).hexdigest()[:32]
    event_id = f"evt_{digest}"
    result = occurrence.result_summary or occurrence.status.value
    prompt = (
        occurrence.notification_prompt
        or task.notification_prompt
        or "请检查这次自动化任务的结果。"
    )
    return InboundEvent(
        event_id=event_id,
        deduplication_key=f"schedule-notification:{occurrence.occurrence_key}",
        event_type=EventType.SYSTEM_EVENT,
        occurred_at=utc_now(),
        source=SourceContext(
            adapter="beichen_internal",
            instance_id=AUTOMATION_SOURCE_INSTANCE,
            module_id=AUTOMATION_SOURCE_MODULE,
            external_event_id=occurrence.occurrence_key,
            metadata={
                "trusted_internal_event": True,
                "beichen_automation_task": True,
                "schedule_id": task.schedule_id,
                "notification": True,
            },
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id=AUTOMATION_ACTOR,
            display_name="北辰自动化任务",
        ),
        session=SessionContext(
            session_id=f"automation:{task.schedule_id}",
            scope=SessionScope.INTERNAL,
            external_id=task.schedule_id,
            thread_id=f"notification:{occurrence.occurrence_key}",
        ),
        reply_target=None,
        execution=execution
        or task.execution.model_copy(
            update={"model_route": None, "work_mode_id": None}
        ),
        payload=SystemEventPayload(
            event_name=AUTOMATION_NOTIFICATION_EVENT,
            content=[TextContentPart(text=prompt)],
            data={
                "schedule_id": task.schedule_id,
                "occurrence_key": occurrence.occurrence_key,
                "scheduled_for": occurrence.scheduled_for.isoformat(),
                "status": occurrence.status.value,
                "result_summary": result,
                "make_up": task.make_up,
                "missed_count": len(occurrence.missed_scheduled_for),
            },
        ),
        metadata={
            "trusted_internal_event": True,
            "beichen_automation_task": True,
            "schedule_id": task.schedule_id,
            "notification": True,
        },
    )
