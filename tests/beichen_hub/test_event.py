from datetime import timedelta

import pytest
from pydantic import ValidationError

from core.beichen_hub.contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    InteractionDecision,
    InteractionKind,
    InteractionResponsePayload,
    MessagePayload,
    ModelRoute,
    ReplyTarget,
    ScheduledTaskTriggerPayload,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
    new_run_id,
    new_schedule_id,
    new_wait_id,
    utc_now,
)


def base_event_fields(
    deduplication_key: str = "napcat:message:100",
) -> dict:
    return {
        "deduplication_key": deduplication_key,
        "occurred_at": utc_now(),
        "source": SourceContext(
            adapter="napcat",
            instance_id="bot-1",
            external_event_id="100",
        ),
        "actor": ActorReference(
            kind=ActorKind.USER,
            external_id="qq-1",
            display_name="user",
        ),
        "session": SessionContext(
            session_id="session-1",
            scope=SessionScope.GROUP,
            external_id="group-1",
        ),
        "reply_target": ReplyTarget(
            adapter="napcat",
            instance_id="bot-1",
            address={"group_id": 123},
            reply_to_external_message_id="100",
        ),
    }


def project_execution() -> ExecutionContext:
    return ExecutionContext(
        control_mode=ControlMode.PROJECT,
        model_route=ModelRoute(
            channel_id="deepseek_default",
            model_id="deepseek_flash",
        ),
    )


def test_message_event_contains_only_current_content_and_preselected_route() -> None:
    event = InboundEvent(
        **base_event_fields(),
        event_type=EventType.MESSAGE,
        execution=project_execution(),
        payload=MessagePayload(
            content=[TextContentPart(text="current message")]
        ),
        raw_payload={"post_type": "message", "raw_message": "current message"},
    )
    assert event.payload.content[0].text == "current message"
    assert "history" not in type(event).model_fields
    assert event.execution is not None
    assert event.execution.model_route is not None
    assert event.execution.work_mode_id is None


def test_execution_can_request_a_numbered_work_mode() -> None:
    execution = ExecutionContext(
        control_mode=ControlMode.PROJECT,
        model_route=ModelRoute(
            channel_id="deepseek_default",
            model_id="deepseek_flash",
            route_name="primary",
            credential_ref="credential-slot-a",
        ),
        work_mode_id=2,
    )
    assert execution.work_mode_id == 2
    assert execution.model_route is not None
    assert execution.model_route.route_name == "primary"

    with pytest.raises(ValidationError):
        ExecutionContext(
            control_mode=ControlMode.PROJECT,
            model_route=ModelRoute(
                channel_id="deepseek_default",
                model_id="deepseek_flash",
            ),
            work_mode_id=0,
        )


def test_message_can_be_record_only_while_scheduled_events_require_execution() -> None:
    message = InboundEvent(
        **base_event_fields(),
        event_type=EventType.MESSAGE,
        execution=ExecutionContext(control_mode=ControlMode.WORKSPACE),
        payload=MessagePayload(content=[TextContentPart(text="hello")]),
    )
    scheduled = InboundEvent(
        **base_event_fields("schedule:fire:1"),
        event_type=EventType.SCHEDULED_TASK_TRIGGER,
        execution=ExecutionContext(control_mode=ControlMode.WORKSPACE),
        payload=ScheduledTaskTriggerPayload(
            schedule_id=new_schedule_id(),
            scheduled_for=utc_now() + timedelta(minutes=1),
            content=[TextContentPart(text="run check")],
        ),
    )
    assert message.execution is not None
    assert message.execution.model_route is None
    assert scheduled.execution is not None
    assert scheduled.execution.model_route is None

    record_only_fields = base_event_fields("message:record-only")
    record_only_fields["reply_target"] = None
    record_only = InboundEvent(
        **record_only_fields,
        event_type=EventType.MESSAGE,
        payload=MessagePayload(content=[TextContentPart(text="hello")]),
    )
    assert record_only.execution is None

    with pytest.raises(ValidationError, match="cannot carry a reply target"):
        InboundEvent(
            **base_event_fields("message:missing-execution"),
            event_type=EventType.MESSAGE,
            payload=MessagePayload(content=[TextContentPart(text="hello")]),
        )

    with pytest.raises(ValidationError, match="require execution policy"):
        InboundEvent(
            **base_event_fields("schedule:missing-execution"),
            event_type=EventType.SCHEDULED_TASK_TRIGGER,
            payload=ScheduledTaskTriggerPayload(
                schedule_id=new_schedule_id(),
                scheduled_for=utc_now() + timedelta(minutes=1),
                content=[TextContentPart(text="run check")],
            ),
        )


def test_system_event_can_omit_route() -> None:
    event = InboundEvent(
        **base_event_fields("system:heartbeat:1"),
        event_type=EventType.SYSTEM_EVENT,
        payload=SystemEventPayload(
            event_name="heartbeat.degraded",
            data={"blocked": 1},
        ),
    )
    assert event.execution is None


def test_interaction_response_references_exact_wait_and_inherits_execution() -> None:
    event = InboundEvent(
        **base_event_fields("interaction:reply:1"),
        event_type=EventType.INTERACTION_RESPONSE,
        payload=InteractionResponsePayload(
            run_id=new_run_id(),
            interaction_id=new_wait_id(),
            interaction_kind=InteractionKind.CONFIRMATION,
            decision=InteractionDecision.ACCEPTED,
        ),
    )
    assert event.execution is None

    with pytest.raises(ValidationError, match="inherit"):
        InboundEvent(
            **base_event_fields("interaction:reply:2"),
            event_type=EventType.INTERACTION_RESPONSE,
            execution=project_execution(),
            payload=event.payload,
        )


def test_interaction_response_shapes_are_strict() -> None:
    with pytest.raises(ValidationError, match="requires content"):
        InteractionResponsePayload(
            run_id=new_run_id(),
            interaction_id=new_wait_id(),
            interaction_kind=InteractionKind.INPUT,
        )
    with pytest.raises(ValidationError, match="requires decision"):
        InteractionResponsePayload(
            run_id=new_run_id(),
            interaction_id=new_wait_id(),
            interaction_kind=InteractionKind.CONFIRMATION,
        )


def test_event_type_deduplication_and_raw_payload_are_validated() -> None:
    with pytest.raises(ValidationError, match="match payload"):
        InboundEvent(
            **base_event_fields(),
            event_type=EventType.SYSTEM_EVENT,
            execution=project_execution(),
            payload=MessagePayload(
                content=[TextContentPart(text="hello")]
            ),
        )
    with pytest.raises(ValidationError):
        InboundEvent(
            **base_event_fields(" "),
            event_type=EventType.MESSAGE,
            execution=project_execution(),
            payload=MessagePayload(
                content=[TextContentPart(text="hello")]
            ),
        )
    with pytest.raises(ValidationError, match="JSON serializable"):
        InboundEvent(
            **base_event_fields(),
            event_type=EventType.MESSAGE,
            execution=project_execution(),
            payload=MessagePayload(
                content=[TextContentPart(text="hello")]
            ),
            raw_payload={"invalid": object()},
        )
