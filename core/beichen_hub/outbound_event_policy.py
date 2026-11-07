from __future__ import annotations

from dataclasses import dataclass

from .contracts import (
    ActorKind,
    EventType,
    InboundEvent,
    SessionScope,
    SystemEventPayload,
)


OUTBOUND_TERMINAL_EVENT_NAME = "beichen.outbound.delivery_failed"
OUTBOUND_TERMINAL_SOURCE_MODULE = "beichen.outbound"
OUTBOUND_TERMINAL_ACTOR = "outbound-messaging-controller"


@dataclass(frozen=True, slots=True)
class TrustedOutboundTerminalIdentity:
    owner_id: str
    principal_id: str
    origin_session_id: str
    workspace_id: str | None

    @property
    def outbound_scope(self) -> tuple[str, str]:
        return self.owner_id, self.principal_id


def trusted_outbound_terminal_identity(
    event: InboundEvent,
) -> TrustedOutboundTerminalIdentity | None:
    payload = event.payload
    marker = event.metadata.get("outbound_terminal")
    if (
        event.event_type != EventType.SYSTEM_EVENT
        or not isinstance(payload, SystemEventPayload)
        or payload.event_name != OUTBOUND_TERMINAL_EVENT_NAME
        or event.reply_target is not None
        or event.execution is not None
        or event.source.adapter != "beichen_internal"
        or event.source.instance_id != "outbound_messaging"
        or event.source.module_id != OUTBOUND_TERMINAL_SOURCE_MODULE
        or event.actor.kind != ActorKind.SERVICE
        or event.actor.external_id != OUTBOUND_TERMINAL_ACTOR
        or event.session.scope != SessionScope.INTERNAL
        or event.metadata.get("trusted_internal_event") is not True
        or not isinstance(marker, dict)
    ):
        return None
    owner_id = marker.get("owner_id")
    principal_id = marker.get("principal_id")
    origin_session_id = marker.get("origin_session_id")
    workspace_id = marker.get("workspace_id")
    intent_id = marker.get("intent_id")
    terminal_revision = marker.get("terminal_revision")
    status = payload.data.get("status")
    if (
        not isinstance(owner_id, str)
        or not owner_id.strip()
        or not isinstance(principal_id, str)
        or not principal_id.strip()
        or not isinstance(origin_session_id, str)
        or not origin_session_id.strip()
        or (
            workspace_id is not None
            and (not isinstance(workspace_id, str) or not workspace_id.strip())
        )
        or not isinstance(intent_id, str)
        or payload.data.get("intent_id") != intent_id
        or not isinstance(terminal_revision, int)
        or isinstance(terminal_revision, bool)
        or payload.data.get("terminal_revision") != terminal_revision
        or status not in {"failed", "publication_uncertain"}
        or payload.data.get("possibly_delivered")
        != (status == "publication_uncertain")
        or event.deduplication_key != f"outbound:{intent_id}:{terminal_revision}"
        or event.session.session_id != origin_session_id
        or payload.data.get("owner_id") != owner_id
        or payload.data.get("principal_id") != principal_id
    ):
        return None
    return TrustedOutboundTerminalIdentity(
        owner_id=owner_id,
        principal_id=principal_id,
        origin_session_id=origin_session_id,
        workspace_id=workspace_id,
    )
