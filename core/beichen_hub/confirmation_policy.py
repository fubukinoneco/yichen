from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from .contracts import InboundEvent, PendingInteraction
from .errors import HUB_CONFIRMATION_ACTOR_DENIED


@dataclass(frozen=True, slots=True)
class ConfirmationDecision:
    authorized: bool
    code: str | None = None
    public_message: str | None = None


class ConfirmationPolicy(Protocol):
    def authorize(
        self,
        *,
        root_event: InboundEvent,
        response_event: InboundEvent,
        pending_interaction: PendingInteraction,
    ) -> ConfirmationDecision:
        ...


def same_interaction_session(root_event: InboundEvent, response_event: InboundEvent) -> bool:
    first, current = root_event.session, response_event.session
    return (first.session_id, first.scope, first.thread_id) == (current.session_id, current.scope, current.thread_id)


def same_interaction_actor(root_event: InboundEvent, response_event: InboundEvent) -> bool:
    return (
        root_event.source.adapter == response_event.source.adapter
        and root_event.source.instance_id == response_event.source.instance_id
        and root_event.actor.kind == response_event.actor.kind
        and root_event.actor.external_id == response_event.actor.external_id
    )


class SameActorConfirmationPolicy:
    """Conservative placeholder until the relationship permission layer exists."""

    def authorize(
        self,
        *,
        root_event: InboundEvent,
        response_event: InboundEvent,
        pending_interaction: PendingInteraction,
    ) -> ConfirmationDecision:
        del pending_interaction
        if same_interaction_actor(root_event, response_event):
            return ConfirmationDecision(authorized=True)
        return ConfirmationDecision(
            authorized=False,
            code=HUB_CONFIRMATION_ACTOR_DENIED,
            public_message="This confirmation requires authorization.",
        )
