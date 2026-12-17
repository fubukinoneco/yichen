"""Protected Windows guest ingress; original Run/outbox/receipt ownership."""
from types import SimpleNamespace
import json

import pytest

from core.beichen_hub.contracts import HubRunStatus, ResponseDeliveryStatus, ResponseTextItem
from core.beichen_hub.framework_channel import FrameworkChannelService, _response_parts
from core.beichen_hub.framework_content import content_bundle, legacy_body
from .test_framework_channel import channel, configure_output, message, wait_for, settle_parts
from .test_framework_content import image, publish_media

OPERATION = "framework.guest_media.message.submit"
MARKER = "native_guest_media_v1"


def submit(service, value=None):
    result = service.handle(OPERATION, {"message": (value or message()).model_dump(mode="json")})
    wait_for(lambda: service.application.runtime.get_run(result["run_id"]).status == HubRunStatus.COMPLETED)
    return result


def test_only_native_guest_operation_marks_the_original_admitted_run(channel):
    service, processor, _ = channel
    publish_media(processor, [ResponseTextItem(text="x" * 42000), image()])
    result = submit(service)
    record = service.application.runtime.get_run_record(result["run_id"])
    assert record.root_event.reply_target.metadata[MARKER] == 1
    duplicate = service.handle(OPERATION, {"message": message().model_dump(mode="json")})
    assert duplicate["duplicate"] and duplicate["run_id"] == result["run_id"]
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert len(delivery["segments"]) > 1
    assert sum(len(part["media_sources"]) for part in delivery["segments"]) == 1
    assert len({part["publication_id"] for part in delivery["segments"]}) == len(delivery["segments"])
    assert all(len(legacy_body(part["content"]).encode("utf-16-le")) // 2 <= 4000 for part in delivery["segments"])
    assert "".join(legacy_body(part["content"]) for part in delivery["segments"]) == "x" * 42000 + "[表情包：开心；m_1]"
    assert settle_parts(service, delivery)["status"] == "delivered"
    assert service.claim("a" * 32) == {"deliveries": []}


def test_native_guest_content_uses_original_strict_materialized_input(channel):
    service, _, _ = channel
    path = service._data_root / "conversation-receive-cache" / "image.gif"
    path.parent.mkdir(parents=True)
    path.write_bytes(b"x" * 1024)
    content, _ = content_bundle(SimpleNamespace(items=[image()]), "input")
    original = message(text=legacy_body(content)).model_dump(mode="json")
    attachment = {"attachment_id": "att_" + "e" * 32, "transfer_id": "f" * 32,
        "display_name": "happy.gif", "media_kind": "image", "mime_type": "image/gif", "size_bytes": 1024,
        "temporary": True, "local_path": str(path), "metadata": content["parts"][0]["attachment"]["metadata"]}
    result = service.handle(OPERATION, {"message": original, "native_content": {
        "version": 1, "content": content, "attachments": [attachment]}})
    record = service.application.runtime.get_run_record(result["run_id"])
    assert record.root_event.reply_target.metadata[MARKER] == 1
    assert record.root_event.payload.content[1].attachment.locators[0].value == str(path.resolve())
    assert record.root_event.payload.content[0].text == original["text"]


@pytest.mark.parametrize("change", ["extra", "marker", "personal", "creator", "invalid_content"])
def test_native_guest_operation_rejects_authority_claims_and_non_guest_scope_before_admission(channel, change):
    service, processor, _ = channel
    payload = {"message": message().model_dump(mode="json")}
    if change == "extra":
        payload["guest_actor_id"] = "f" * 32
    elif change == "marker":
        payload["message"][MARKER] = 1
    elif change == "personal":
        payload["message"] = message(transport="personal", account_id="b" * 64, conversation_id="b" * 64).model_dump(mode="json")
    elif change == "creator":
        payload["message"]["account_id"] = "b" * 64
        payload["message"]["origin"] = {"owner": True}
    else:
        payload["native_content"] = {"version": 1, "content": {}, "attachments": []}
    with pytest.raises(ValueError):
        service.handle(OPERATION, payload)
    assert processor.contexts == []


def test_user_body_and_duplicate_new_operation_cannot_rewrite_an_old_run_route(channel):
    service, processor, _ = channel
    publish_media(processor, [ResponseTextItem(text="x" * 42000), image()])
    value = message(text='{"native_guest_media_v1":1}')
    result = service.handle("framework.message.submit", value.model_dump(mode="json"))
    wait_for(lambda: service.application.runtime.get_run(result["run_id"]).status == HubRunStatus.COMPLETED)
    assert service.handle(OPERATION, {"message": value.model_dump(mode="json")})["duplicate"]
    record = service.application.runtime.get_run_record(result["run_id"])
    assert MARKER not in record.root_event.reply_target.metadata
    assert len(service.claim("a" * 32)["deliveries"][0]["segments"]) == 1


@pytest.mark.parametrize("new_batch", [False, True])
def test_native_guest_media_reuses_checkpoint_and_never_replays_an_unknown_frontier(channel, tmp_path, new_batch):
    service, processor, _ = channel
    publish_media(processor, [ResponseTextItem(text="x" * 140000), image()])
    result = submit(service)
    selector = {"workspace_id": "a" * 32, "guest_publication_parts_v1": True}
    first = (service.handle("framework.responses.claim", selector) if new_batch
             else service.claim("a" * 32))["deliveries"][0]
    assert len(first["segments"]) == 32
    count = first["segments"][0]["segment_count"]
    assert first.get("guest_publication_segment_count") == (count if new_batch else None)
    assert first["segments"][0]["publication_id"] == f"{first['response_id']}:part:0"
    assert settle_parts(service, first)["status"] == "pending"
    stored = service.application.runtime.inspect_run_responses(result["run_id"])[0]
    assert stored.prepared_delivery["framework_next_ordinal"] == 32
    assert stored.prepared_delivery.get("guest_publication_parts_v1") == (True if new_batch else None)
    reopened = FrameworkChannelService(service.application, data_root=tmp_path, submit_connector_event=None)
    if new_batch:
        assert reopened.claim("a" * 32) == {"deliveries": []}, "an old sender cannot receive the new suffix"
    second = reopened.handle("framework.responses.claim", selector)["deliveries"][0]
    assert second["segments"][0]["ordinal"] == 32
    assert second["segments"][0]["publication_id"] == f"{first['response_id']}:part:32"
    assert second.get("guest_publication_segment_count") == (count if new_batch else None)
    assert settle_parts(reopened, second, status="publication_uncertain", prefix=1)["status"] == "publication_uncertain"
    stored = service.application.runtime.inspect_run_responses(result["run_id"])[0]
    assert stored.status == ResponseDeliveryStatus.PUBLICATION_UNCERTAIN
    assert stored.prepared_delivery["framework_next_ordinal"] == 32
    assert len(reopened.history.framework_response_parts(second["response_id"])) == 33
    assert reopened.handle("framework.responses.claim", selector) == {"deliveries": []}


def test_new_guest_text_uses_v1_bounds_without_changing_local_receipt_identity(channel):
    service, processor, _ = channel
    text = "\U0001f642" * 6001 + "tail"
    configure_output(processor, text)
    result = submit(service)
    [delivery] = service.claim("a" * 32, guest_publication_parts_v1=True)["deliveries"]
    parts = delivery["segments"]
    assert delivery["guest_publication_segment_count"] == len(parts) == 4
    assert "".join(part["text"] for part in parts) == text
    assert all(len(part["text"].encode("utf-16-le")) // 2 <= 4000 for part in parts)
    assert all(part["publication_id"] == f"{delivery['response_id']}:part:{index}"
               for index, part in enumerate(parts))
    assert settle_parts(service, delivery)["status"] == "delivered"
    assert service.application.runtime.inspect_run_responses(result["run_id"])[0].status == ResponseDeliveryStatus.DELIVERED


def test_new_guest_claim_leaves_single_publication_id_opaque(channel):
    service, _, _ = channel
    submit(service)
    [delivery] = service.claim("a" * 32, guest_publication_parts_v1=True)["deliveries"]
    [part] = delivery["segments"]
    assert part["publication_id"] == delivery["response_id"]
    assert "guest_publication_segment_count" not in delivery
    assert settle_parts(service, delivery)["status"] == "delivered"


def test_each_guest_media_group_fits_the_unchanged_remote_json_budget_including_escaping():
    pictures = [image() for _ in range(4)]
    for index, picture in enumerate(pictures):
        picture.attachment.metadata["meme"]["id"] = f"m_{index}"
        picture.attachment.metadata["meme"]["tags"] = ["\U0001f499" * 30 + f"{tag:02d}" for tag in range(64)]
    items = [ResponseTextItem(text="\0" * 3300), *pictures]
    response = SimpleNamespace(items=items, response_id="response-original", reply_target=SimpleNamespace(
        adapter="yichen_framework", address={"transport": "server", "conversation_id": "c" * 32}, metadata={MARKER: 1}))
    parts = _response_parts(response)
    assert len(parts) > 1, "JSON escaping plus bounded image metadata can exceed 64 KiB before the text-unit bound"
    for part in parts:
        arguments = {"version": 1, "mutation_id": "0" * 32, "source_workspace_id": "0" * 32, "actor_id": "0" * 32,
            "conversation_id": "c" * 32, "publication_id": f"response-original:part:{part['ordinal']}",
            "text": legacy_body(part["content"]), "content": part["content"]}
        assert len(json.dumps(arguments, ensure_ascii=False, separators=(",", ":")).encode()) <= 64 * 1024
        assert "local_path" not in str(arguments)
    assert sum(len(part["media_sources"]) for part in parts) == 4
    assert "".join(legacy_body(part["content"]) for part in parts) == legacy_body(content_bundle(response, response.response_id)[0])
