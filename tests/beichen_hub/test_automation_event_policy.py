from __future__ import annotations

import hashlib
from types import SimpleNamespace

from core.beichen_hub.automation_event_policy import (
    AUTOMATION_FAILURE_EVENT,
    AUTOMATION_REGISTRY_ACTOR,
    AUTOMATION_REGISTRY_INSTANCE,
    AUTOMATION_SOURCE_MODULE,
    is_trusted_automation_system_event,
)
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
    utc_now,
)


def _failure_event() -> InboundEvent:
    alert_id = "autofail_0123456789abcdef0123456789abcdef"
    task_id = "module_health_maintenance"
    digest = hashlib.sha256(alert_id.encode("ascii")).hexdigest()[:32]
    return InboundEvent(
        event_id=f"evt_{digest}",
        deduplication_key=f"automation-failure:{task_id}:{alert_id}",
        event_type=EventType.SYSTEM_EVENT,
        occurred_at=utc_now(),
        source=SourceContext(
            adapter="beichen_internal",
            instance_id=AUTOMATION_REGISTRY_INSTANCE,
            module_id=AUTOMATION_SOURCE_MODULE,
            external_event_id=alert_id,
            metadata={
                "trusted_internal_event": True,
                "beichen_automation_task": True,
            },
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id=AUTOMATION_REGISTRY_ACTOR,
        ),
        session=SessionContext(
            session_id="automation:maintenance-alerts",
            scope=SessionScope.INTERNAL,
            thread_id=task_id,
        ),
        execution=ExecutionContext(control_mode=ControlMode.FULL_SYSTEM),
        payload=SystemEventPayload(
            event_name=AUTOMATION_FAILURE_EVENT,
            content=[TextContentPart(text="请检修。")],
            data={
                "alert_id": alert_id,
                "task_id": task_id,
                "reason": "sixth_consecutive_failure",
                "consecutive_failures": 6,
                "recent_failures": [],
            },
        ),
        metadata={
            "trusted_internal_event": True,
            "beichen_automation_task": True,
            "automation_failure_alert": True,
            "task_id": task_id,
        },
    )


def test_exact_automation_failure_event_reaches_normal_agent_routing() -> None:
    event = _failure_event()

    assert is_trusted_automation_system_event(event) is True
    assert CommandRoutingProcessor._is_silent_event(
        SimpleNamespace(trigger_event=event, model_visible_information=None)
    ) is False


def test_copied_automation_markers_do_not_wake_the_agent() -> None:
    event = _failure_event().model_copy(
        update={"deduplication_key": "automation-failure:spoof"}
    )

    assert is_trusted_automation_system_event(event) is False
    assert CommandRoutingProcessor._is_silent_event(
        SimpleNamespace(trigger_event=event, model_visible_information=None)
    ) is True
