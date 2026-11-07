import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    HubRunState,
    HubRunStatus,
    InteractionKind,
    PendingInteraction,
    RunDirective,
    RunDirectiveKind,
)
from core.beichen_hub.contracts import new_event_id, new_invocation_id


def pending(kind: InteractionKind) -> PendingInteraction:
    return PendingInteraction(
        kind=kind,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Please respond.",
        subject="controlled action" if kind == InteractionKind.CONFIRMATION else None,
    )


def test_wait_directive_requires_matching_pending_interaction() -> None:
    directive = RunDirective(
        kind=RunDirectiveKind.WAIT_FOR_INPUT,
        pending_interaction=pending(InteractionKind.INPUT),
    )
    assert directive.pending_interaction is not None

    with pytest.raises(ValidationError, match="requires input interaction"):
        RunDirective(
            kind=RunDirectiveKind.WAIT_FOR_INPUT,
            pending_interaction=pending(InteractionKind.CONFIRMATION),
        )


def test_fail_directive_separates_public_and_internal_messages() -> None:
    directive = RunDirective(
        kind=RunDirectiveKind.FAIL,
        failure_code="HUB-STABLE-001",
        public_message="The request could not be completed.",
        internal_message="private stack detail",
    )
    assert directive.public_message != directive.internal_message


def test_timeout_directive_requires_stable_public_error() -> None:
    directive = RunDirective(
        kind=RunDirectiveKind.TIME_OUT,
        failure_code="HUB-TIME-LIMIT",
        public_message="The task exceeded its limit.",
        internal_message="private timing detail",
    )
    assert directive.kind == RunDirectiveKind.TIME_OUT


def test_cancelled_run_requires_reason() -> None:
    running = HubRunState.create(new_event_id()).transition(HubRunStatus.RUNNING)
    with pytest.raises(Exception, match="cancellation reason"):
        running.transition(HubRunStatus.CANCELLED)

    cancelled = running.transition(
        HubRunStatus.CANCELLED,
        cancellation_reason="operator shutdown",
    )
    assert cancelled.cancellation_reason == "operator shutdown"


def test_queued_run_can_be_cancelled_before_it_starts() -> None:
    queued = HubRunState.create(new_event_id())
    cancelled = queued.transition(
        HubRunStatus.CANCELLED,
        cancellation_reason="shutdown before dispatch",
    )
    assert cancelled.started_at is None
    assert cancelled.finished_at is not None
