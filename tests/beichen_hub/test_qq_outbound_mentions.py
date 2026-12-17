from __future__ import annotations

import asyncio
import hashlib
import json
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.beichen_hub.capabilities import OutboundMessagingCapabilityProvider
from core.beichen_hub.connectors import NapCatQQConnector, NapCatSettingsStore, OneBotReverseWebSocketServer
from core.beichen_hub.connectors.napcat import (
    NAPCAT_CONNECTOR_ID, QQ_REPLY_MENTION_ACTOR, NapCatOutboundTarget, qq_outbound_mention_part,
)
from core.beichen_hub.contracts import (
    AttachmentReference, HubResponse, HubResponseKind, HubRunStatus, OutboundIntentStatus,
    OutboundSendRequest, PayloadPart, PayloadPartType, ReplyTarget, ResponseAttachmentItem,
    ResponseDeliveryStatus, ResponseTextItem, SubmissionResult, new_event_id, new_invocation_id, new_run_id,
)
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository, ResponseDeliveryService
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.outbound import OutboundMessagingController, OutboundRouteRegistry, stable_outbound_route
from core.beichen_hub.prompting import PromptManager
from core.beichen_hub.prompting.persona_store import JsonPersonaStateStore
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.state_store.outbound import OUTBOUND_IDEMPOTENCY_CONFLICT, OUTBOUND_MENTION_INVALID


SENDER = "20002"
GROUP = "10001"
BOT = "30003"
DIRECTIVE = f"[[@qq:{SENDER}]]"
GROUP_AT = {"type": "at", "data": {"qq": SENDER}}


class FakeOneBotSocket:
    def __init__(self, server, *, result):
        self.server = server
        self.sent = []
        self.result = result

    async def send(self, serialized):
        payload = json.loads(serialized)
        self.sent.append(payload)
        await self.server._handle_message(self, json.dumps({**self.result, "echo": payload["echo"]}))


def _target(*, group=True, permits_mention=True):
    return ReplyTarget(
        adapter=NAPCAT_CONNECTOR_ID, instance_id="napcat-main",
        address={"scope": "group" if group else "direct", "actor_id": SENDER,
                 "group_id" if group else "user_id": GROUP if group else SENDER},
        metadata={QQ_REPLY_MENTION_ACTOR: SENDER} if permits_mention else {},
    )


def _reply(target, text, *, kind=HubResponseKind.FINAL, image=False):
    items = [ResponseTextItem(text=text)]
    if image:
        items.append(ResponseAttachmentItem(attachment=AttachmentReference(
            media_type="image", locators=[{"kind": "url", "value": "https://example.invalid/chart.png"}],
        )))
    return HubResponse(run_id=new_run_id(), inbound_event_id=new_event_id(), sequence=1, kind=kind,
                       reply_target=target, items=items)


def test_qq_reply_mention_uses_real_ingress_prompt_and_ordered_group_receipt(tmp_path):
    async def run():
        store = NapCatSettingsStore(tmp_path / "napcat.json", route_provider=lambda: [])
        store.update({"reply": {"at_sender_on_reply": True}, "segmentation": {"enabled": True}})
        outbox = ResponseDeliveryService(InMemoryResponseOutboxRepository())
        server = OneBotReverseWebSocketServer(
            connector=NapCatQQConnector(settings=store.load()), settings_store=store,
            claim_responses=outbox.claim, ack_response=outbox.ack, nack_response=outbox.nack,
            mark_response_publication_started=outbox.mark_publication_started,
            mark_response_publication_uncertain=outbox.mark_publication_uncertain,
        )
        events = []

        def submit(event):
            events.append(event)
            return SubmissionResult(event_id=event.event_id, run_id=new_run_id(), accepted=True,
                                    scheduled=event.execution is not None, current_status=HubRunStatus.QUEUED)

        server._submit_event = submit
        server._loop = asyncio.get_running_loop()
        socket = FakeOneBotSocket(server, result={"status": "ok", "retcode": 0, "data": {"message_id": 19}})
        await server._process_event(socket, {
            "post_type": "message", "message_type": "group", "sub_type": "normal",
            "self_id": int(BOT), "user_id": int(SENDER), "group_id": int(GROUP), "message_id": 1,
            "message": [{"type": "at", "data": {"qq": BOT}}, {"type": "text", "data": {"text": "chart"}}],
        })
        event, = events
        assert event.reply_target.metadata[QQ_REPLY_MENTION_ACTOR] == SENDER
        assembly = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json")).assemble(
            root_event=event, trigger_event=event, run_id=new_run_id(), invocation_id=new_invocation_id(),
        )
        module, = [item for item in assembly.snapshot.modules if "runtime:channel:qq_group_mention" in item.sources]
        assert DIRECTIVE in module.rendered_content
        assert any(DIRECTIVE in (part.text or "") for part in assembly.messages[0].content)
        response = _reply(event.reply_target, f"{DIRECTIVE} Here is the chart.", image=True)
        outbox.publish(response, emission_key="final:qq-mention")
        scope = {"adapter": NAPCAT_CONNECTOR_ID, "instance_id": "napcat-main"}
        delivery, = outbox.claim(**scope, consumer_id="napcat.qq.main.onebot")
        await server._deliver_response(socket, delivery)
        message, = socket.sent
        assert message["action"] == "send_group_msg"
        assert message["params"] == {"group_id": int(GROUP), "message": [
            GROUP_AT, {"type": "text", "data": {"text": "Here is the chart."}},
            {"type": "image", "data": {"file": "https://example.invalid/chart.png"}},
        ]}
        assert outbox.inspect(response.response_id).status == ResponseDeliveryStatus.DELIVERED
        assert not outbox.claim(**scope, consumer_id="replacement")

    asyncio.run(run())


@pytest.mark.parametrize("text,group,permit,kind", [
    (f"{DIRECTIVE} literal old output", True, False, HubResponseKind.FINAL),
    (f"{DIRECTIVE} private example", False, True, HubResponseKind.FINAL),
    (f"{DIRECTIVE} status", True, True, HubResponseKind.PROGRESS),
    (f"> {DIRECTIVE} quoted", True, True, HubResponseKind.FINAL),
    (f"`{DIRECTIVE} example`", True, True, HubResponseKind.FINAL),
    ("[[@qq:20003]] different account", True, True, HubResponseKind.FINAL),
    ("[[@qq:all]] @all [CQ:at,qq=all] @20002", True, True, HubResponseKind.FINAL),
])
def test_qq_reply_mention_leaves_unqualified_text_literal(text, group, permit, kind):
    connector = NapCatQQConnector()
    response = _reply(_target(group=group, permits_mention=permit), text, kind=kind)
    action = connector.reply_output_action(response)
    payload = connector.onebot_action_from_output(action)
    assert payload["params"]["message"] == [{"type": "text", "data": {"text": text}}]


@pytest.mark.parametrize("part,group", [
    (qq_outbound_mention_part(SENDER), False),
    (qq_outbound_mention_part("all"), True),
    (PayloadPart(part_type=PayloadPartType.EMOJI, metadata={"segment_type": "at", "data": {"qq": "all"}}), True),
])
def test_qq_transport_rejects_unapproved_mention_shapes(part, group):
    connector = NapCatQQConnector()
    action = connector.reply_output_action(_reply(_target(group=group), "body"))
    with pytest.raises(ValueError, match="beichen.qq.mention_"):
        connector.onebot_actions_from_output(action.model_copy(update={"payload_parts": [part]}))


@pytest.mark.parametrize("receipt,status", [
    ({"message_id": 19}, OutboundIntentStatus.ACKED),
    ({}, OutboundIntentStatus.PUBLICATION_UNCERTAIN),
])
def test_qq_active_mention_cold_claim_and_exact_receipt_never_requeue(tmp_path, receipt, status):
    route_config = NapCatOutboundTarget(target_kind="group", target_id=GROUP, label="Synthetic QQ group")
    config = RuntimeStateConfig(data_directory=str(tmp_path / "state"))
    routes = OutboundRouteRegistry()
    service = RuntimeStateService(config=config)
    service.start()
    try:
        controller = OutboundMessagingController(service.outbound_intents, routes)
        lookup, send = OutboundMessagingCapabilityProvider(controller, qq_targets=lambda: (route_config,)).load()
        ctx = SimpleNamespace(root_event=None, actor=SimpleNamespace(external_id="test-owner"),
                              source=SimpleNamespace(metadata={}), session=SimpleNamespace(session_id="test-session"),
                              run_id=new_run_id())
        route, = lookup.handler.execute({}, ctx)["routes"]
        assert "mention_target" in send.definition.input_schema["properties"]
        assert GROUP not in str(route)
        args = {"route_id": route["route_id"], "text": "@all is ordinary text", "mention_target": SENDER,
                "idempotency_key": "synthetic-notice", "reason": "verify wire shape"}
        queued = send.handler.execute(args, ctx)
        assert queued["state"] == "queued"
        with pytest.raises(HubRuntimeError) as exc:
            send.handler.execute({**args, "mention_target": "20003"}, ctx)
        assert exc.value.code == OUTBOUND_IDEMPOTENCY_CONFLICT
    finally:
        service.stop()

    service = RuntimeStateService(config=config)
    service.start()
    try:
        controller = OutboundMessagingController(service.outbound_intents, routes)
        scope = {"connector_id": NAPCAT_CONNECTOR_ID, "connector_instance": "napcat-main"}
        intent, = controller.claim(**scope, consumer_id="napcat.qq.main.onebot")
        assert intent.mention_target == SENDER and intent.message_summary == f"@{SENDER} {args['text']}"
        assert intent.intent_id == queued["intent_id"] and intent.text == args["text"]

        async def deliver():
            server = OneBotReverseWebSocketServer(
                connector=NapCatQQConnector(),
                settings_store=NapCatSettingsStore(tmp_path / "napcat.json", route_provider=lambda: []),
                claim_responses=lambda **_: (), ack_response=lambda *a, **k: None, nack_response=lambda *a, **k: None,
                begin_outbound=controller.begin_sending, fail_outbound_before_send=controller.fail_before_sending,
                settle_outbound=controller.settle_sending,
            )
            server._loop = asyncio.get_running_loop()
            socket = FakeOneBotSocket(server, result={"status": "ok", "retcode": 0, "data": receipt})
            await server._deliver_outbound_intent(socket, intent)
            message, = socket.sent
            assert message["action"] == "send_group_msg"
            assert message["params"] == {"group_id": int(GROUP), "message": [GROUP_AT, {
                "type": "text", "data": {"text": args["text"]},
            }]}

        asyncio.run(deliver())
        settled = service.outbound_intents.inspect(intent.intent_id)
        assert settled.status == status
        segment, = settled.segments
        assert segment.crossed_send_boundary and segment.platform_receipt_id == ("19" if receipt else None)
        assert not controller.claim(**scope, consumer_id="replacement")
    finally:
        service.stop()


def test_active_group_mention_preserves_legacy_identity_but_rejects_other_routes(tmp_path):
    config = RuntimeStateConfig(data_directory=str(tmp_path))
    service = RuntimeStateService(config=config)
    service.start()
    try:
        registry = OutboundRouteRegistry()
        controller = OutboundMessagingController(service.outbound_intents, registry)
        identity = {"owner_id": "synthetic-owner", "principal_id": "synthetic-principal"}
        for connector, channel, target in [
            ("napcat.qq.main", "qq_private", {"scope": "direct", "user_id": SENDER}),
            ("yichen.framework.main", "framework_direct", {"scope": "direct", "conversation_id": "test"}),
            ("custom", "qq_group", {"scope": "group", "group_id": GROUP}),
        ]:
            route = stable_outbound_route(**identity, connector_id=connector, channel_kind=channel,
                                          connector_instance="test", display_label="Synthetic", route_revision=1,
                                          physical_target=target)
            registry.upsert((route,))
            request = OutboundSendRequest(route_id=route.route_id, expected_route_revision=1,
                                          text="hello", idempotency_key=f"legacy:{channel}", reason="synthetic")
            old_bytes = json.dumps(request.model_dump(mode="json", exclude={"mention_target"}),
                                   ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
            assert service.outbound_intents._request_hash(request) == hashlib.sha256(old_bytes).hexdigest()
            with pytest.raises(HubRuntimeError) as exc:
                controller.request_send(**identity, request=request.model_copy(update={"mention_target": SENDER}))
            assert exc.value.code == OUTBOUND_MENTION_INVALID
        for target in ("", " ALL ", "全体成员", "@foo", "foo\nbar", "foo\u2028bar", 20002):
            with pytest.raises(ValidationError):
                OutboundSendRequest.model_validate({**request.model_dump(mode="json"), "mention_target": target})
        assert service.outbound_intents.list_for_owner(identity["owner_id"]) == ()
    finally:
        service.stop()
