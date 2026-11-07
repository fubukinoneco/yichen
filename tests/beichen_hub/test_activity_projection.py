from __future__ import annotations

import json
import threading

from core.beichen_hub.activity_projection import CoalescedActivityPublisher, activity_channels
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import HubRunPhase, HubRunState, HubRunStatus, ReplyTarget, SourceContext
from core.beichen_hub.run_repository import InMemoryRunRepository, RunRecord
from core.beichen_hub.runtime import BeichenHubRuntime
from core.beichen_hub.contracts.runtime import HubLifecycleStatus

from .runtime_factories import message_event


def record(adapter="native_frontend", phase=HubRunPhase.CALLING_MODEL, status=HubRunStatus.RUNNING):
    event = message_event("activity", text="private body and cot")
    event = event.model_copy(update={
        "source": SourceContext(adapter=adapter, instance_id="native-default", metadata={
            "beichen_trusted_host_scope": {"owner_id": "private-owner", "desktop_session_id": "private-session"}}),
        "reply_target": ReplyTarget(adapter=adapter, instance_id="native-default", address={
            "session_id": "private-session", "transport": "server", "account_id": "private-account"}),
    })
    state = HubRunState(inbound_event_id=event.event_id).model_copy(update={"phase":phase, "status":status})
    return RunRecord(state=state, root_event=event, trigger_event=event, scheduling_key="private-key")


def test_activity_is_source_typed_and_qq_cannot_carry_content_or_tool_phase():
    records = [record("napcat.qq.main", HubRunPhase.EXECUTING_TOOL),
               record("yichen_framework", HubRunPhase.EXECUTING_TOOL), record()]
    channels = activity_channels(records)
    assert channels == [{"channel":"native","phase":"thinking"},
                        {"channel":"qq","phase":"thinking"},
                        {"channel":"server_framework","phase":"tool"}]
    assert "private" not in json.dumps(channels)


def test_one_terminal_run_does_not_clear_other_active_run():
    assert activity_channels([record(status=HubRunStatus.COMPLETED), record("napcat.qq.main")]) == [
        {"channel":"qq","phase":"thinking"}]
    assert activity_channels([record(status=HubRunStatus.CANCELLED)]) == []


def test_snapshot_is_pure_and_does_not_expire_recover_or_claim(monkeypatch):
    repository = InMemoryRunRepository()
    event = message_event("snapshot")
    repository.register_event(event, scheduling_key="key", confirmation_policy=SameActorConfirmationPolicy())
    runtime = BeichenHubRuntime(processor=object(), repository=repository)
    runtime._lifecycle_status = HubLifecycleStatus.RUNNING
    def forbidden(*args, **kwargs):
        raise AssertionError("snapshot mutated runtime")
    monkeypatch.setattr(runtime, "_expire_waiting_interactions_if_running", forbidden)
    monkeypatch.setattr(repository, "recover_runnable", forbidden)
    monkeypatch.setattr(repository, "claim_for_execution", forbidden)
    before = repository.list_activity_records()
    assert runtime.activity_snapshot() == [{"channel":"other","phase":"queued"}]
    assert repository.list_activity_records() == before


def test_publisher_coalesces_without_blocking_business_thread():
    entered, release, finished = threading.Event(), threading.Event(), threading.Event()
    state = [{"channel":"qq","phase":"thinking"}]
    deliveries = []
    def send(payload):
        deliveries.append(payload)
        if len(deliveries) == 1:
            entered.set()
            assert release.wait(3)
        else:
            finished.set()
    publisher = CoalescedActivityPublisher(lambda: list(state), send)
    publisher.start()
    try:
        assert entered.wait(3)
        state.clear()
        for _ in range(1000):
            publisher.notify({"event":"run.activity_changed"})
        release.set()
        assert finished.wait(3)
        assert deliveries == [{"revision":1,"channels":[{"channel":"qq","phase":"thinking"}]},
                              {"revision":2,"channels":[]}]
    finally:
        release.set()
        publisher.stop()
