from datetime import timedelta

import pytest
from pydantic import ValidationError

from core.beichen_hub.contracts import (
    HubRunPhase,
    HubRunState,
    HubRunStatus,
    InteractionKind,
    InvalidRunTransition,
    PendingInteraction,
    new_event_id,
    new_invocation_id,
    utc_now,
)


def pending(kind: InteractionKind) -> PendingInteraction:
    return PendingInteraction(
        kind=kind,
        requested_by_invocation_id=new_invocation_id(),
        prompt="需要用户回复",
        subject="受控操作" if kind == InteractionKind.CONFIRMATION else None,
    )


def test_run_transitions_and_phase_updates_are_immutable() -> None:
    created = HubRunState.create(new_event_id())
    running = created.transition(HubRunStatus.RUNNING)
    advanced = running.advance_phase(HubRunPhase.CALLING_MODEL)

    assert created.status == HubRunStatus.QUEUED
    assert created.revision == 0
    assert running.phase == HubRunPhase.NORMALIZING
    assert running.started_at is not None
    assert advanced.phase == HubRunPhase.CALLING_MODEL
    assert advanced.revision == 2


@pytest.mark.parametrize(
    ("status", "kind"),
    [
        (HubRunStatus.WAITING_FOR_INPUT, InteractionKind.INPUT),
        (
            HubRunStatus.WAITING_FOR_CONFIRMATION,
            InteractionKind.CONFIRMATION,
        ),
    ],
)
def test_waiting_runs_resume_through_queue(
    status: HubRunStatus,
    kind: InteractionKind,
) -> None:
    running = HubRunState.create(new_event_id()).transition(HubRunStatus.RUNNING)
    waiting = running.transition(
        status,
        pending_interaction=pending(kind),
    )
    resumed = waiting.transition(HubRunStatus.QUEUED)

    assert waiting.pending_interaction is not None
    assert resumed.status == HubRunStatus.QUEUED
    assert resumed.pending_interaction is None
    assert resumed.started_at == running.started_at


def test_waiting_state_requires_matching_interaction() -> None:
    running = HubRunState.create(new_event_id()).transition(HubRunStatus.RUNNING)
    with pytest.raises(InvalidRunTransition):
        running.transition(
            HubRunStatus.WAITING_FOR_INPUT,
            pending_interaction=pending(InteractionKind.CONFIRMATION),
        )


def test_terminal_states_cannot_resume() -> None:
    running = HubRunState.create(new_event_id()).transition(HubRunStatus.RUNNING)
    completed = running.transition(HubRunStatus.COMPLETED)
    assert completed.finished_at is not None
    with pytest.raises(InvalidRunTransition):
        completed.transition(HubRunStatus.RUNNING)


def test_failed_state_requires_error_details() -> None:
    running = HubRunState.create(new_event_id()).transition(HubRunStatus.RUNNING)
    with pytest.raises(InvalidRunTransition):
        running.transition(HubRunStatus.FAILED)

    failed = running.transition(
        HubRunStatus.FAILED,
        failure_code="HUB-001",
        failure_message="failed",
    )
    assert failed.failure_code == "HUB-001"


def test_transition_time_cannot_move_backwards() -> None:
    now = utc_now()
    created = HubRunState.create(new_event_id(), now=now)
    with pytest.raises(InvalidRunTransition):
        created.transition(
            HubRunStatus.RUNNING,
            now=now - timedelta(seconds=1),
        )


def test_unknown_fields_are_rejected() -> None:
    with pytest.raises(ValidationError):
        HubRunState.model_validate(
            {
                "inbound_event_id": new_event_id(),
                "unexpected": True,
            }
        )
