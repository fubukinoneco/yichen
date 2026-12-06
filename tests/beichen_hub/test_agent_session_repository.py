import pytest

from core.beichen_hub import (
    InMemoryAgentSessionRepository,
    HubRuntimeError,
    RuntimeStateConfig,
    RuntimeStateService,
)
from core.beichen_hub.contracts import AgentPendingTerminalResponse, ResponseFormalTaskTerminalItem, new_event_id, new_run_id, new_invocation_id


def test_new_generation_lease_blocks_late_worker_save() -> None:
    repository = InMemoryAgentSessionRepository()
    run_id = new_run_id()
    root_event_id = new_event_id()
    old = repository.acquire(
        run_id=run_id,
        root_event_id=root_event_id,
        generation=1,
    )
    newer = repository.acquire(
        run_id=run_id,
        root_event_id=root_event_id,
        generation=2,
    )

    with pytest.raises(HubRuntimeError) as captured:
        repository.save(old, old.session)
    assert captured.value.code == "HUB-AGENT-SESSION-CONFLICT"

    saved = repository.save(
        newer,
        newer.session.model_copy(update={"tool_call_count": 1}),
    )
    assert saved.tool_call_count == 1


def test_same_generation_cannot_acquire_active_session_twice() -> None:
    repository = InMemoryAgentSessionRepository()
    run_id = new_run_id()
    root_event_id = new_event_id()
    lease = repository.acquire(
        run_id=run_id,
        root_event_id=root_event_id,
        generation=1,
    )
    try:
        with pytest.raises(HubRuntimeError) as captured:
            repository.acquire(
                run_id=run_id,
                root_event_id=root_event_id,
                generation=1,
            )
        assert captured.value.code == "HUB-AGENT-SESSION-CONFLICT"
    finally:
        repository.release(lease)


@pytest.mark.parametrize("persistent", [False, True])
@pytest.mark.parametrize("state_kind", ["ready_hint", "pending_terminal"])
def test_pending_formal_delivery_survives_cleanup_and_clears_after_delivery(tmp_path, persistent, state_kind):
    service = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))) if persistent else None
    if service is not None:
        service.start()
    repository = service.agent_sessions if service is not None else InMemoryAgentSessionRepository()
    run_id, event_id, invocation_id = new_run_id(), new_event_id(), new_invocation_id()
    lease = repository.acquire(run_id=run_id, root_event_id=event_id, generation=1)
    signal = ResponseFormalTaskTerminalItem(beichen_run_id=run_id, formal_run_id="formal-1",
                                          formal_step_id="step-1", proposal_sha256="a" * 64)
    update = {"formal_seal_ready_invocation_id": invocation_id} if state_kind == "ready_hint" else {
        "pending": AgentPendingTerminalResponse(invocation_id=invocation_id, items=[signal])}
    try:
        repository.save(lease, lease.session.model_copy(update=update))
        repository.release(lease)
        if service is not None:
            service.stop()
            service.start()
        assert repository.get(run_id).pending_formal_delivery
        assert repository.mark_cleanup_if_unleased(run_id) is False
        lease = repository.acquire(run_id=run_id, root_event_id=event_id, generation=1)
        repository.save(lease, lease.session.model_copy(update={"pending": None, "formal_seal_ready_invocation_id": None}))
        repository.release(lease)
        assert not repository.get(run_id).pending_formal_delivery
        assert repository.mark_cleanup_if_unleased(run_id) is True
    finally:
        if service is not None:
            service.stop()
