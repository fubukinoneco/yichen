"""The native proof stays flat; the admitted primary request does not."""

import base64
from copy import deepcopy
from hashlib import sha256
from types import SimpleNamespace

import pytest
from PIL import Image

from core.beichen_hub.connectors.framework import FrameworkPdiMessageV2
from core.beichen_hub.connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER
from core.beichen_hub.framework_content import legacy_body, native_content_text_event
from core.beichen_hub.framework_pdi import admission_ack_for, digest, native_event_route, route_for
from core.beichen_hub.processor import capture_run_model_scope
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.prompting.manager import PromptManager
from core.beichen_hub.prompting.vision_caption import ImageCaptionService
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from .test_framework_channel import channel, message, wait_for
from .test_framework_pdi import receive
from .test_framework_pdi_v3 import relay_message
from .test_native_media_qa023 import attachment_payload, frozen_test_routes, invoke_primary
from .test_vision_caption import _Gateway


@pytest.fixture
def mixed_bundle(tmp_path):
    ordered, sources, originals = [], [], []
    for index, (text, color) in enumerate((("left ", "red"), (" middle ", "blue")), 1):
        path = tmp_path / f"frame-{index}.png"
        Image.new("RGB", (9, 6), color).save(path)
        originals.append(path.read_bytes())
        source = attachment_payload(path, index, "image", "image/png")
        sources.append(source)
        ordered.extend([
            {"kind": "text", "part_id": f"text-{index}", "text": text},
            {"kind": "attachment", "part_id": f"image-{index}", "attachment": {
                "display_name": path.name, "metadata": {}, "media_ref": {
                    "version": 1, "media_id": f"{index:032x}", "sha256": sha256(originals[-1]).hexdigest(),
                    "byte_length": source["size_bytes"], "mime_type": "image/png", "width": 9,
                    "height": 6, "animated": False,
                },
            }},
        ])
    ordered.append({"kind": "text", "part_id": "last", "text": " right"})
    return {"version": 1, "content": {"version": 1, "parts": ordered}, "attachments": sources}, originals


def _submit(channel, route, bundle):
    owner, processor, _ = channel
    text = legacy_body(bundle["content"])
    pdi = None
    if route.startswith("pdi_"):
        receive(owner)
        candidate = relay_message(personal=route == "pdi_personal").model_dump(mode="json")
        candidate["text"] = text
        candidate["delivery"]["event_sha256"] = digest({
            "event_id": candidate["event_id"], "actor": {
                "kind": candidate["actor_kind"], "account_id": candidate["account_id"],
                "display_name": candidate["account_name"],
            },
            "conversation": {"id": candidate["conversation_id"], "kind": candidate["conversation_kind"]},
            "text": text, "timestamp_ms": candidate["timestamp_ms"], "origin": candidate["origin"],
        })
        pdi = FrameworkPdiMessageV2.model_validate(candidate)
        result = owner.handle("framework.pdi.message.submit", {
            "message": candidate, "native_proof_ref": "f" * 32, "native_content": bundle,
        })
        assert result["accepted_event_ids"] == [candidate["event_id"]]
    else:
        operation = ("framework.message.submit" if route == "server_host"
                     else "framework.guest_media.message.submit")
        result = owner.handle(operation, {
            "message": message(text=text).model_dump(mode="json"), "native_content": bundle,
        })
        assert result["accepted"]
    wait_for(lambda: bool(processor.contexts))
    context = processor.contexts[-1]
    assert result["run_id"] == str(context.run_state.run_id)
    assert context.model_visible_information is not None
    if pdi is not None:
        event = context.trigger_event
        assert native_event_route(event, event.metadata["standard_information"]) == route_for(pdi)
        assert admission_ack_for(event) == admission_ack_for(native_content_text_event(event))
    return context


@pytest.mark.parametrize("route", ["server_host", "server_guest", "pdi_personal", "pdi_server"])
@pytest.mark.parametrize("vision_enabled", [False, True])
def test_model_order_keeps_frozen_route_and_primary_wire_order(channel, mixed_bundle, tmp_path, route, vision_enabled):
    bundle, originals = mixed_bundle
    context = _submit(channel, route, bundle)
    event = context.trigger_event
    frozen = event.model_dump(mode="json")
    assert event.payload.content[0].text == legacy_body(bundle["content"])
    assert len(event.payload.content) == 3

    run, encoder = frozen_test_routes(tmp_path, event, vision=set() if vision_enabled else None)
    gateway = _Gateway(texts=["first caption", "second caption"])
    captioner = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway)
    manager = PromptManager(image_captioner=captioner.caption_user_message)
    invocation = "inv-framework-order"
    with capture_run_model_scope(run):
        projected = manager.to_model_information_message(
            context.model_visible_information, source_event=event,
            run_id=run.run_state.run_id, invocation_id=invocation,
        )
    request = invoke_primary(run, [projected], invocation_id=invocation)
    primary = request.input.messages[0]
    assert primary.context_source_information_id == context.model_visible_information.source_information_id
    assert [primary.content[index].text for index in (0, 2, 4)] == ["left ", " middle ", " right"]
    assert primary.content[5].text.startswith("[BEICHEN_MESSAGE_ATTACHMENTS]")
    if vision_enabled:
        assert len(gateway.calls) == 2
        assert [base64.b64decode(call[0].input.messages[0].content[1].media.sources[0].value, validate=True)
                for call in gateway.calls] == originals
        assert all(part.type == "text" for part in primary.content)
        assert "first caption" in primary.content[1].text and "second caption" in primary.content[3].text
    else:
        assert not gateway.calls
        wire = OpenAIAdapter._chat_completions_content(encoder, primary.content)
        assert [part["type"] for part in wire] == ["text", "image_url", "text", "image_url", "text", "text"]
        assert [base64.b64decode(wire[index]["image_url"]["url"].partition(",")[2], validate=True)
                for index in (1, 3)] == originals
    assert event.model_dump(mode="json") == frozen


def test_model_order_never_restores_filtered_text_or_images(channel, mixed_bundle):
    bundle, _ = mixed_bundle
    context = _submit(channel, "server_guest", bundle)
    event = context.trigger_event
    information = context.model_visible_information
    text, _, last = information.content
    filtered = information.model_copy(update={
        "content": (text.model_copy(update={"text": "approved replacement"}), last),
    })
    adapter = CurrentContentAdapter()
    result = adapter.to_projected_user_message(filtered, source_event=event)
    retained = event.payload.content[2].attachment.attachment_id
    excluded = event.payload.content[1].attachment.attachment_id
    assert [(part.type, part.text) for part in result.content[:2]] == [
        ("text", "approved replacement"), ("image", None),
    ]
    assert result.content[1].media.asset_id == retained
    assert retained in result.content[-1].text and excluded not in result.content[-1].text


@pytest.mark.parametrize("changed", ["text", "reference", "position"])
def test_rewritten_projection_cannot_request_the_original_order(channel, mixed_bundle, changed):
    context = _submit(channel, "server_guest", mixed_bundle[0])
    event = context.trigger_event
    information = context.model_visible_information
    text, first, last = information.content
    if changed == "text":
        text = text.model_copy(update={"text": "replacement"})
    elif changed == "reference":
        first = first.model_copy(update={"durable_reference": last.durable_reference})
    else:
        last, first = first, last
    rewritten = information.model_copy(update={"content": (text, first, last)})
    result = CurrentContentAdapter().to_projected_user_message(rewritten, source_event=event)
    assert [part.type for part in result.content[:3]] == ["text", "image", "image"]
    assert result.content[0].text == text.text
    assert result.content[1].media.asset_id == event.payload.content[2 if changed == "position" else 1].attachment.attachment_id


def test_fallback_keeps_labels_and_does_not_infer_framework_order_for_local_input(channel, mixed_bundle):
    bundle = deepcopy(mixed_bundle[0])
    sticker = {"sticker": {"id": "happy", "tags": ["approval"]}}
    bundle["content"]["parts"][1]["attachment"]["metadata"] = sticker
    bundle["attachments"][0]["metadata"] = sticker
    event = _submit(channel, "server_host", bundle).trigger_event
    adapter = CurrentContentAdapter()
    model = adapter.to_user_message(event)
    assert model.content[1].type == "text" and "approval" in model.content[1].text
    assert [part.type for part in model.content] == ["text", "text", "image", "text", "image", "text", "text"]
    local = event.model_copy(update={"source": event.source.model_copy(update={
        "adapter": NATIVE_RUNTIME_ADAPTER, "module_id": NATIVE_CONNECTOR_ID,
    })})
    unchanged = adapter.to_user_message(local)
    assert [part.type for part in unchanged.content] == ["text", "image", "image", "text"]
    assert unchanged.content[0].text == event.payload.content[0].text
