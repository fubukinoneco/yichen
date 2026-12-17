from __future__ import annotations

import json
from threading import Event
from time import monotonic, sleep
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    BeichenHubRuntime,
    HubResponseKind,
    HubRunStatus,
    HubRuntimeConfig,
    ResponseTextItem,
    RunDirective,
    RunDirectiveKind,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.connectors import (
    ConnectorRuntimeBridge,
    NapCatQQConnector,
    NapCatQQSettings,
    NapCatReplyConfig,
    NativeInteractionConnector,
)
from core.beichen_hub.contracts.response import HubResponse, ResponseStatusItem, StatusKind
from core.beichen_hub.conversation_context import ConversationContext, _dialogue_message
from core.beichen_hub.conversation_history import (
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
    ConversationHistoryStore,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import ResponseDeliveryService
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.xingshi_graph.context_provider import HostFormalMemoryContextProvider

from .test_prompt_context import context_query


@pytest.fixture
def stores(tmp_path):
    runtime = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    runtime.start()
    journal.start()
    try:
        delivery = ResponseDeliveryService(runtime.response_outbox)
        information = InformationControlService(runtime.information_control, journal)
        delivery.bind_result_observer(information.record_response_delivery_result)
        information.start()

        def receive(event):
            result = runtime.run_repository.register_event(
                event, scheduling_key=scheduling_key_for_event(event),
                confirmation_policy=SameActorConfirmationPolicy(),
            )
            runtime.run_repository.claim_for_execution(result.run_id, generation=1, lease_id=f"ctx-{event.event_id}")
            ready = information.prepare_inbound(event, result.run_id)
            return result.run_id, ready.model_visible_information

        yield runtime, journal, delivery, receive
    finally:
        journal.stop()
        runtime.stop()


def _texts(messages):
    return [(message.role, message.content[0].text) for message in messages]


def test_historical_descriptor_is_text_only_and_points_to_staged_discovery():
    visible = {"source_id": "evt_exact", "attachment_id": "selected", "media_type": "image",
               "read_capability_id": "beichen.history.read_attachment", "filename": "escaped\nname.png"}
    message = _dialogue_message("user", "older caption", [{
        **visible, "path": "private-path", "sha256": "private-digest", "bytes": "private-pixels",
    }])
    assert message.role == "user" and len(message.content) == 1 and message.content[0].type == "text"
    caption, reference, notice = message.content[0].text.splitlines()
    assert caption == "older caption"
    assert json.loads(reference.removeprefix("Historical attachment: ")) == visible
    assert "not been opened" in notice and "beichen_describe_capability" in notice


def test_native_history_after_reopen_uses_only_exact_public_messages_before_current(tmp_path, stores):
    runtime, _, delivery, receive = stores
    history = ConversationHistoryStore(tmp_path / "desktop")
    owner = {"source_workspace_id": "source-desk", "actor_id": "owner-one"}
    binding = history.mutate_native_session(
        **owner, operation="create",
        request={"mutation_id": "a" * 32, "target": {"kind": "beichen"}, "title": "Current chat"},
    )["session"]["session"]
    session = binding["conversation_id"]
    other = history.mutate_native_session(
        **owner, operation="create",
        request={"mutation_id": "b" * 32, "target": {"kind": "beichen"}, "title": "Other chat"},
    )["session"]["session"]["conversation_id"]

    def write(request_id, role, text, *, session_id=session, actor_id=owner["actor_id"]):
        history.record_message(
            workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, actor_id=actor_id,
            session_id=session_id, request_id=request_id, message_id=f"{request_id}:{role}",
            role=role, text=text, attachments=[],
        )

    def native_event(request_id, text, *, workspace=owner["source_workspace_id"], session_id=session):
        connector = NativeInteractionConnector()
        scope = {"owner_id": owner["actor_id"], "principal_id": "native-owner",
                 "workspace_id": workspace, "desktop_session_id": session_id,
                 "desktop_worker_generation": 2}
        submitted = []
        connector.submit_text(
            None, text=text, actor_id=owner["actor_id"], workspace_id=workspace, session_id=session_id,
            channel_id="unused", model_id="unused",
            external_event_id=request_id, trusted_host_scope=scope,
            event_submitter=lambda event: submitted.append(event) or SimpleNamespace(model_dump=lambda **_: {}),
        )
        return submitted[0]

    first = native_event("prior", "PRIVATE-MODEL-CONTEXT prior public question")
    assert first.actor.external_id == "native-owner" != owner["actor_id"]
    write("prior", "user", "prior public question")
    first_run, _ = receive(first)
    write("prior", "assistant", "prior public reply")
    write("status", "system", "INTERNAL-STATUS")
    write("other-scope", "user", "OTHER-SESSION", session_id=other)
    write("other-actor", "user", "OTHER-OWNER", actor_id="owner-two")
    write("follow-up", "user", "current input")
    write("later", "assistant", "FUTURE-RESULT")

    follow_up = native_event("follow-up", "current input")
    followup_run, current = receive(follow_up)
    assert first_run != followup_run
    reopened = ConversationHistoryStore(tmp_path / "desktop")
    context = ConversationContext(runtime.information_control, delivery.inspect, native_history=lambda: reopened)
    assert _texts(context.messages(follow_up, current)) == [
        ("user", "prior public question"), ("assistant", "prior public reply"),
    ]
    mismatched = native_event("follow-up", "current input", workspace="other-workspace")
    forged_projection = current.model_copy(update={"source_information_id": mismatched.event_id})
    assert context.messages(mismatched, forged_projection) == []
    assert reopened.native_dialogue_before(
        **owner, session_id=other, request_id="follow-up", limit=10,
    ) == []
    assert reopened.native_dialogue_before(
        **(owner | {"source_workspace_id": "other-workspace"}), session_id=session, request_id="follow-up", limit=10,
    ) == []
    reopened.mutate_native_session(
        **owner, operation="close",
        request={"mutation_id": "c" * 32, "session": binding, "expected_revision": 1},
    )
    assert context.messages(follow_up, current) == []


def test_external_continuity_only_uses_actual_same_room_expressions_and_allowed_speakers(stores):
    runtime, _, delivery, receive = stores
    connector = NapCatQQConnector(settings=NapCatQQSettings(reply=NapCatReplyConfig(refused_qq_ids=["20002"])))

    def incoming(index, user, text, *, group=10001, bot=30003, mention=True):
        content = [{"type": "text", "data": {"text": text}}]
        if mention:
            content.insert(0, {"type": "at", "data": {"qq": str(bot)}})
        information = connector.information_from_onebot_event({
            "post_type": "message", "message_type": "group" if group else "private",
            "message_id": index, "user_id": user, "self_id": bot,
            **({"group_id": group} if group else {}),
            "sender": {"user_id": user, "card": f"Test actor {user}"}, "message": content,
        })
        assert information is not None
        event = ConnectorRuntimeBridge().to_inbound_event(information)
        return event, *receive(event)

    def respond(event, run_id, sequence, *items, acknowledge=True):
        response = HubResponse(
            run_id=run_id, inbound_event_id=event.event_id, sequence=sequence,
            reply_target=event.reply_target, kind=HubResponseKind.PROGRESS, items=list(items),
        )
        delivery.publish(response, emission_key=f"continuity:{response.response_id}")
        if acknowledge:
            lease = delivery.claim_any(consumer_id="context-test")
            assert lease is not None and lease.response == response
            delivery.ack(response.response_id, consumer_id=lease.consumer_id, lease_id=lease.lease_id)
        return response

    group_first, group_run, _ = incoming(1, 20001, "first question")
    respond(
        group_first, group_run, 1, ResponseTextItem(text="published answer"),
        ResponseStatusItem(text="INTERNAL-PROGRESS", status=StatusKind.NOTICE),
    )
    _, _, quiet = incoming(2, 20003, "regular quiet group message", mention=False)
    _, _, refused = incoming(3, 20002, "REFUSED MESSAGE")
    assert quiet is None and refused is None
    incoming(4, 20001, "OTHER GROUP", group=10002)
    incoming(5, 20001, "OTHER BOT", bot=30004)
    incoming(6, 20001, "PRIVATE MESSAGE", group=None)
    incoming(7, 30003, "SELF ECHO", mention=False)
    respond(group_first, group_run, 2, ResponseTextItem(text="QUEUED BUT NOT DELIVERED"), acknowledge=False)
    follow_up, next_run, current = incoming(8, 20003, "follow-up question")
    assert next_run != group_run
    incoming(9, 20001, "FUTURE MESSAGE")

    messages = ConversationContext(runtime.information_control, delivery.inspect).messages(follow_up, current)
    assert _texts(messages) == [
        ("user", 'Historical speaker: {"id": "20001", "name": "Test actor 20001"}\nfirst question'),
        ("assistant", "published answer"),
        ("user", 'Historical speaker: {"id": "20003", "name": "Test actor 20003"}\nregular quiet group message'),
    ]
    assert all(not message.tool_calls and message.tool_call_id is None for message in messages)


@pytest.mark.parametrize("same_speaker", [True, False])
def test_active_group_transcript_cannot_handoff_to_a_different_public_speaker(same_speaker):
    connector = NapCatQQConnector()

    def event(index, sender):
        return connector.bridge.to_inbound_event(connector.information_from_onebot_event({
            "post_type": "message", "message_type": "group", "message_id": index,
            "group_id": 10001, "user_id": sender, "self_id": 30003,
            "message": [{"type": "at", "data": {"qq": "30003"}},
                        {"type": "text", "data": {"text": "message in shared room"}}],
        }))

    first = event(1, 20001)
    next_input = event(2, 20001 if same_speaker else 20002)
    assert scheduling_key_for_event(first) == scheduling_key_for_event(next_input)
    started, continue_run = Event(), Event()
    handoffs = []

    class Processor:
        def process(self, context):
            if context.root_event.event_id == first.event_id:
                started.set()
                assert continue_run.wait(timeout=3)
                handoffs.append(context.next_later_input())
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    runtime = BeichenHubRuntime(
        processor=Processor(), config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
    )
    runtime.start()
    try:
        initial = runtime.submit_event(first)
        assert started.wait(timeout=3)
        later = runtime.submit_event(next_input)
        continue_run.set()
        deadline = monotonic() + 3
        while monotonic() < deadline and runtime.get_run(later.run_id).status != HubRunStatus.COMPLETED:
            sleep(0.01)
        assert runtime.get_run(initial.run_id).status == runtime.get_run(later.run_id).status == HubRunStatus.COMPLETED
        assert handoffs == [(later.run_id, next_input.event_id) if same_speaker else None]
    finally:
        continue_run.set()
        runtime.stop()


@pytest.mark.parametrize("domain,scope", [("external_channel", "group_session"), ("yichen_native", "direct_session")])
def test_ordinary_local_projection_never_falls_back_to_raw_formal_memory(domain, scope):
    class Bridge:
        def request(self, *_):
            raise RuntimeError("legacy formal provider was called")

    provider = HostFormalMemoryContextProvider(Bridge(), local_dialogue_context=True)
    query = context_query().model_copy(update={
        "source_adapter": domain, "session_scope": scope, "event_type": "human_message",
    })
    assert provider.query(query) == []
    with pytest.raises(RuntimeError, match="legacy formal provider"):
        provider.query(query.model_copy(update={"session_scope": "internal", "event_type": "automation_wakeup"}))
