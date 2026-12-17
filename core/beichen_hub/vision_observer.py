"""Private policy for a native, read-only periodic observation."""

from __future__ import annotations

from typing import TYPE_CHECKING

from .capture_evidence import VISION_OBSERVER_SCOPE_KEY, trusted_desktop_capture_scope
from .connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER, NATIVE_RUNTIME_INSTANCE_ID
from .contracts import EventType, InboundEvent

if TYPE_CHECKING:
    from .capabilities.provider import ToolExecutionContext


VISION_OBSERVER_SURFACE_ID = "system:vision_control:active_poll"
VISION_OBSERVER_CAPABILITY_IDS = frozenset({"beichen.outbound.list_routes", "beichen.outbound.send_text"})
VISION_OBSERVER_SCOPE_INVALID = "beichen.conversation_vision_observer_invalid"
_HOST_SCOPE_KEY = "beichen_trusted_host_scope"


def vision_observer_requested(scope: object) -> bool:
    return isinstance(scope, dict) and VISION_OBSERVER_SCOPE_KEY in scope


def is_vision_observer_event(event: InboundEvent | None) -> bool:
    return event is not None and vision_observer_requested(event.source.metadata.get(_HOST_SCOPE_KEY))


def vision_observer_event_scope(event: InboundEvent | None) -> dict | None:
    if not is_vision_observer_event(event):
        return None
    assert event is not None
    scope = event.source.metadata[_HOST_SCOPE_KEY]
    if (
        trusted_desktop_capture_scope(scope, allow_vision_observer=True) is None
        or event.source.adapter != NATIVE_RUNTIME_ADAPTER
        or event.source.instance_id != NATIVE_RUNTIME_INSTANCE_ID
        or event.source.module_id != NATIVE_CONNECTOR_ID
        or not event.source.external_event_id
        or event.event_type != EventType.MESSAGE
        or event.direct_user_interaction
        or event.reply_target is not None
        or event.source.metadata.get("memory_policy") != "ignore"
        or event.session.session_id != scope["desktop_session_id"]
        or event.actor.external_id != scope["principal_id"]
    ):
        return None
    return scope


def is_vision_observer_context(context: ToolExecutionContext) -> bool:
    return vision_observer_requested(context.source.metadata.get(_HOST_SCOPE_KEY)) or is_vision_observer_event(context.root_event)


def vision_observer_context_scope(context: ToolExecutionContext) -> dict | None:
    from .capabilities.execution_evidence import ToolExecutionOriginKind

    event = context.root_event
    scope = vision_observer_event_scope(event)
    if (
        scope is None or event is None
        or context.source != event.source or context.actor != event.actor or context.session != event.session
        or context.event_id != event.event_id or context.reply_target is not None
        or (context.trigger_event is not None and context.trigger_event.event_id != event.event_id)
        or context.execution_caller_binding().origin_kind != ToolExecutionOriginKind.MODEL
        or context.monitoring_parent_invocation_id is not None
    ):
        return None
    return scope
