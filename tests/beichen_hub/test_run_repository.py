import threading

import pytest

from core.beichen_hub import (
    ConfirmationAuthorization,
    HubRunStatus,
    HubRuntimeError,
    InMemoryRunRepository,
    InteractionKind,
    PendingInteraction,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.contracts import new_invocation_id

from .runtime_factories import interaction_event, message_event


def test_concurrent_duplicate_registration_creates_one_run() -> None:
    repository = InMemoryRunRepository()
    policy = SameActorConfirmationPolicy()
    results = []
    lock = threading.Lock()

    def register() -> None:
        event = message_event("message:duplicate")
        result = repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=policy,
        )
        with lock:
            results.append(result)

    threads = [threading.Thread(target=register) for _ in range(8)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()

    assert len({result.run_id for result in results}) == 1
    assert sum(not result.duplicate for result in results) == 1
    assert all(result.accepted for result in results)


def test_confirmation_from_other_actor_is_recorded_but_not_resumed() -> None:
    repository = InMemoryRunRepository()
    policy = SameActorConfirmationPolicy()
    root = message_event("message:confirmation")
    created = repository.register_event(
        root,
        scheduling_key=scheduling_key_for_event(root),
        confirmation_policy=policy,
    )
    record = repository.get(created.run_id)
    running = record.state.transition(HubRunStatus.RUNNING)
    repository.replace_state(
        created.run_id,
        expected_revision=record.state.revision,
        state=running,
    )
    pending = PendingInteraction(
        kind=InteractionKind.CONFIRMATION,
        requested_by_invocation_id=new_invocation_id(),
        prompt="Approve?",
        subject="project change",
    )
    record = repository.get(created.run_id)
    waiting = record.state.transition(
        HubRunStatus.WAITING_FOR_CONFIRMATION,
        pending_interaction=pending,
    )
    repository.replace_state(
        created.run_id,
        expected_revision=record.state.revision,
        state=waiting,
    )

    response = interaction_event(
        "confirmation:other-actor",
        run_id=created.run_id,
        interaction_id=pending.interaction_id,
        interaction_kind=InteractionKind.CONFIRMATION,
        actor_id="user-2",
    )
    result = repository.register_event(
        response,
        scheduling_key="ignored-for-resume",
        confirmation_policy=policy,
    )

    record = repository.get(created.run_id)
    assert result.accepted is True
    assert result.scheduled is False
    assert result.confirmation_authorization == ConfirmationAuthorization.DENIED
    assert record.state.status == HubRunStatus.WAITING_FOR_CONFIRMATION
    assert record.interaction_events == (response,)


def test_interaction_resume_requires_exact_session_and_wait() -> None:
    repository = InMemoryRunRepository()
    policy = SameActorConfirmationPolicy()
    root = message_event("message:input")
    created = repository.register_event(
        root,
        scheduling_key=scheduling_key_for_event(root),
        confirmation_policy=policy,
    )
    record = repository.get(created.run_id)
    running = record.state.transition(HubRunStatus.RUNNING)
    repository.replace_state(
        created.run_id,
        expected_revision=record.state.revision,
        state=running,
    )
    pending = PendingInteraction(
        kind=InteractionKind.INPUT,
        requested_by_invocation_id=new_invocation_id(),
        prompt="More input?",
    )
    record = repository.get(created.run_id)
    waiting = record.state.transition(
        HubRunStatus.WAITING_FOR_INPUT,
        pending_interaction=pending,
    )
    repository.replace_state(
        created.run_id,
        expected_revision=record.state.revision,
        state=waiting,
    )

    response = interaction_event(
        "input:wrong-session",
        run_id=created.run_id,
        interaction_id=pending.interaction_id,
        interaction_kind=InteractionKind.INPUT,
        session_id="session-2",
    )
    with pytest.raises(HubRuntimeError) as captured:
        repository.register_event(
            response,
            scheduling_key="ignored-for-resume",
            confirmation_policy=policy,
        )
    assert captured.value.code == "HUB-INTERACTION-MISMATCH"
