"""Shared expression through the real model, reply and publication projections."""
from __future__ import annotations

from dataclasses import replace

import pytest

from core.beichen_hub.connectors.framework import FRAMEWORK_CONNECTOR_ID, FrameworkSettings
from core.beichen_hub.contracts import (
    AssistantMessageItem, EventType, HubRunStatus, InteractionKind, InteractionResponsePayload,
    ModelNextAction, ModelOutput, OutputVisibility, ResponseTextItem, StatusMessageItem, TextContentPart,
    new_event_id, new_invocation_id, new_run_id, new_wait_id,
)
from core.beichen_hub.conversation_expression import (
    FRAMEWORK_EXPRESSION_BOUND, SHARED_SILENT_FINAL, apply_shared_reply_choice,
    join_native_expression_body, shared_expression_reply_supported,
)
from core.beichen_hub.framework_pdi import PDI_ROUTE_V2, digest, route_for, source_event_for
from core.beichen_hub.response_projector import project_meme_output
from core.beichen_hub.sequence_protocol.guidance import YICHEN_OPERATING_GUIDE_ID
from core.beichen_hub.sequence_protocol.guidance_reader import LOCAL_EXPRESSION_GUIDE_PURPOSE, StandardGuidanceReader
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    SidecarApplicationRuntime, SidecarRoots,
)
from core.llm_core import ChatOutput, TextOutputItem, UsageInfo
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderResult
from core.shared.conversation_expression import EXPRESSION_HINT, SHARED_EXPRESSION_GUIDE, SHARED_EXPRESSION_HINT

from .test_conversation_expression_native import _qq_event
from .test_framework_channel import channel, message, pdi_receiver_fixture, settle_parts, wait_for  # noqa: F401
from .test_framework_pdi import pdi_message, receipt, settle
from .test_framework_pdi_v3 import relay_message, relay_receipt, relay_settle
from .test_sequence_owned_async import graph  # noqa: F401
from .test_sidecar_application import _TrustedActivityHostGateway, _pin_test_primary_chat, resource_fixture


class _SharedHost(_TrustedActivityHostGateway):
    def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
        if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
            result = {"authority_token": "synthetic", "expires_in_seconds": 60, "host_scope": None}
            if "native_pdi_admission" in payload or "native_pdi_scope" in payload:
                result["pdi_native_receiver"] = pdi_receiver_fixture()
            return result
        if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
            return {"bound": True}
        if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
            return {"released": True}
        if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            operation, payload = payload["operation"], payload["payload"]
        return super().request(parent_request_id=parent_request_id, operation=operation,
                               payload=payload, timeout_seconds=timeout_seconds)


@pytest.mark.parametrize("silent", (False, True), ids=("publish", "read-without-reply"))
def test_final_provider_fragments_survive_server_guest_and_both_pdi_reply_routes(tmp_path, monkeypatch, silent):
    chunks = (
        r"Formula \(x", "^2=4\\)\n\n| Name | Value |\n| -", "-- | --- |\n| A | 3 |\n\n``",
        '`yc1\n{"type":"bar","values":{"A":', '3,"B":5}}\n``', "`\n\nEnd marker.",
    )
    if silent:
        chunks = ("  [[yichen:", "no-reply]]\n")
    body = "".join(chunks)
    requests = []
    create_adapter = LLMManager._create_adapter

    def placeholder(manager, configured_channel):
        adapter = create_adapter(manager, configured_channel)
        if configured_channel.adapter == "test_placeholder":
            def reply(request, progress=None, resume_state=None):
                requests.append(request)
                return ProviderResult(
                    data=ChatOutput(items=[TextOutputItem(text=fragment) for fragment in chunks],
                                    finish_reason="stop").to_event_data(),
                    usage=UsageInfo(input_tokens=1, output_tokens=5, total_tokens=6),
                )
            adapter.execute = reply
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", placeholder)
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    sidecar.start(host_gateway=_SharedHost())
    try:
        sidecar.yichen_bridge.install_connector_ingress("shared-expression-fixture")
        app = sidecar.application
        service = app.framework_channel
        service.settings.update({
            "expected_revision": 0, "group_require_trigger": True,
            "group_regex_triggers": ["^@Current "], "join_connected_servers": True,
        })
        for operation, value in (
            ("framework.message.submit", message()),
            ("framework.guest_media.message.submit", message(
                actor_kind="bot", conversation_kind="group", text="@Current show the numbers",
                message_id="guest-bot-group",
            )),
            ("framework.pdi.message.submit", pdi_message()),
            ("framework.pdi.message.submit", relay_message()),
            ("framework.pdi.message.submit", relay_message(bot=True, personal=True)),
        ):
            wire = value.model_dump(mode="json")
            pdi = operation == "framework.pdi.message.submit"
            submission = service.handle(operation, (
                {"message": wire, "native_proof_ref": "f" * 32} if pdi else
                {"message": wire} if ".guest_media." in operation else wire
            ))
            assert submission["accepted"]
            if pdi:
                route = route_for(value)
                record = app.runtime_state.run_repository.find_by_deduplication_key(
                    f"{FRAMEWORK_CONNECTOR_ID}:{source_event_for(route)}"
                )
                run_id = record.state.run_id
            else:
                run_id = submission["run_id"]
            wait_for(lambda: app.runtime.get_run(run_id).status == HubRunStatus.COMPLETED)
            if silent:
                assert not app.runtime.inspect_run_responses(run_id)
                continue
            [stored] = app.runtime.inspect_run_responses(run_id)
            assert [item.text for item in stored.response.items] == [body]
            if not pdi:
                [delivery] = service.claim(value.workspace_id)["deliveries"]
                assert delivery["text"] == delivery["segments"][0]["text"] == body
                assert settle_parts(service, delivery)["status"] == "delivered"
            else:
                v2 = value.route_version == PDI_ROUTE_V2
                selector = ({"native_scope_ref": "f" * 32, "route_version": PDI_ROUTE_V2} if v2 else
                            {"workspace_id": value.workspace_id, "host_device_id": value.host_device_id})
                [delivery] = service.handle("framework.pdi.responses.claim", selector)["deliveries"]
                publication = delivery["publication"]
                output = publication["output"]
                assert [part["content"] for part in output["payload_parts"]] == [body]
                assert publication["output_sha256"] == digest(output)
                assert output["target"]["metadata"] == {}
                settlement = (relay_settle(service, delivery, receipt=relay_receipt(delivery))
                              if v2 else settle(service, delivery, receipt=receipt(delivery)))
                assert settlement["status"] == "delivered"

        assert len(requests) == 5
        for request in requests:
            system = request.input.messages[0].content[0].text
            assert not request.stream
            assert system.count(SHARED_EXPRESSION_HINT) == 1 and EXPRESSION_HINT not in system
            assert SHARED_EXPRESSION_GUIDE not in system
            assert LOCAL_EXPRESSION_GUIDE_PURPOSE in system
            assert "[[cite:原样的source_identity_ref]]" not in system
    finally:
        sidecar.stop()


def test_shared_guide_follows_admitted_root_and_matching_interaction(channel, graph):
    service, _, _ = channel
    submitted = service.handle("framework.message.submit", message().model_dump(mode="json"))
    root = service.application.runtime.get_run_record(submitted["run_id"]).root_event
    context = graph.context(root)
    continuation = root.model_copy(update={
        "event_id": new_event_id(), "event_type": EventType.INTERACTION_RESPONSE,
        "execution": None,
        "payload": InteractionResponsePayload(run_id=context.run_id, interaction_id=new_wait_id(),
                                              interaction_kind=InteractionKind.INPUT,
                                              content=[TextContentPart(text="continue")]),
    })
    guide_args = {"guide_id": YICHEN_OPERATING_GUIDE_ID, "purpose": LOCAL_EXPRESSION_GUIDE_PURPOSE}
    guide = graph.call("beichen_sequence_read_guide", guide_args, replace(context, trigger_event=continuation)).output
    assert guide["complete"] and guide["read_only"] and SHARED_EXPRESSION_GUIDE in guide["content"]
    assert '"type":"html"' not in guide["content"]
    assert "media_ref" not in guide["content"] and "artifact:" not in guide["content"]

    qq = _qq_event()
    bare = service.connector.bridge.to_inbound_event(
        service.connector.information(message(), display_name="Current", settings=FrameworkSettings())
    )
    assert FRAMEWORK_EXPRESSION_BOUND not in bare.metadata
    marker = ModelOutput(invocation_id=new_invocation_id(), next_action=ModelNextAction.FINAL,
                         items=[AssistantMessageItem(content=SHARED_SILENT_FINAL)])
    for literal in (f"`{SHARED_SILENT_FINAL}`", "说明：" + SHARED_SILENT_FINAL):
        ordinary = marker.model_copy(update={"items": [AssistantMessageItem(content=literal)]})
        assert apply_shared_reply_choice(ordinary, root, root, run_id=context.run_id) is ordinary
    for original, trigger in (
        (bare, bare), (qq, qq), (root, qq),
        (root, continuation.model_copy(update={"reply_target": qq.reply_target})),
        (root, continuation.model_copy(update={"payload": continuation.payload.model_copy(
            update={"run_id": new_run_id()},
        )})),
    ):
        assert not shared_expression_reply_supported(original, trigger, run_id=context.run_id)
        assert apply_shared_reply_choice(marker, original, trigger, run_id=context.run_id) is marker
    rejected = graph.call("beichen_sequence_read_guide", guide_args, replace(context, trigger_event=qq)).output
    assert rejected == StandardGuidanceReader().read(**guide_args)


def test_shared_projection_never_joins_across_items_that_are_not_public_final_text():
    output = ModelOutput(invocation_id=new_invocation_id(), next_action=ModelNextAction.FINAL, items=[
        AssistantMessageItem(content="head"), AssistantMessageItem(content=" tail"),
        StatusMessageItem(content="status", visibility=OutputVisibility.PUBLIC),
        AssistantMessageItem(content="middle"), AssistantMessageItem(content="internal", visibility=OutputVisibility.INTERNAL),
        AssistantMessageItem(content="end"),
    ])
    assert [item.content for item in join_native_expression_body(output, shared=True).items] == [
        "head tail", "status", "middle", "internal", "end",
    ]
    _, items = project_meme_output(output, None, event=_qq_event(), selection_key="test",
                                  join_final_text_fragments=True)
    assert [item.text for item in items] == ["head tail", "status", "middle", "end"]
    split_command = output.model_copy(update={"items": [
        AssistantMessageItem(content="/表"), AssistantMessageItem(content="情 分类:示例"),
    ]})
    _, items = project_meme_output(split_command, None, event=_qq_event(), selection_key="test",
                                  join_final_text_fragments=True)
    assert len(items) == 1 and isinstance(items[0], ResponseTextItem)
    assert items[0].text == "/表情 分类:示例"
