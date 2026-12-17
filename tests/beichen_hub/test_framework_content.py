from types import SimpleNamespace
import json
from pathlib import Path

import pytest

from core.beichen_hub.contracts import (
    AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ResponseAttachmentItem, ResponseTextItem,
    HubResponseKind, RunDirective, RunDirectiveKind, ResponseDeliveryStatus,
    ResponseInputRequestItem, ResponseConfirmationRequestItem,
)
from core.beichen_hub.framework_content import content_bundle, legacy_body, history_content, history_fields
from core.beichen_hub.framework_channel import _response_parts
from core.beichen_hub.framework_pdi import digest
from .test_framework_channel import channel, message, submit_complete


def image(*, path="I:/owned/meme_library/outgoing/sample.gif", variant="small", temporary=False):
    return ResponseAttachmentItem(attachment=AttachmentReference(
        media_type=AttachmentMediaType.IMAGE, filename="happy.gif", mime_type="image/gif",
        size_bytes=1024, locators=[AttachmentLocator(
            kind=AttachmentLocatorKind.LOCAL_PATH, value=path, temporary=temporary)],
        metadata={"sha256": "a" * 64, "width": 120, "height": 100, "animated": True,
                  "meme": {"id": "m_1", "category": "开心", "tags": ["赞同"], "variant": variant}},
    ))


def test_media_projection_preserves_order_and_separates_private_sources():
    response = SimpleNamespace(items=[ResponseTextItem(text="before"), image(), ResponseTextItem(text="after")])
    content, sources = content_bundle(response, "publication-1")
    assert [part["kind"] for part in content["parts"]] == ["text", "attachment", "text"]
    assert legacy_body(content) == "before[表情包：开心；m_1]after"
    assert sources[0]["media_ref"] == content["parts"][1]["attachment"]["media_ref"]
    assert "local_path" not in str(content)
    assert "I:/owned" not in str(content)
    assert content == content_bundle(response, "publication-1")[0]


@pytest.mark.parametrize("question", [ResponseInputRequestItem(interaction_id="wait_" + "1" * 32, prompt="Which image?"),
    ResponseConfirmationRequestItem(interaction_id="wait_" + "2" * 32, prompt="Use this image?", subject="Publish approval")])
@pytest.mark.parametrize("transport", ["personal", "server"])
def test_media_question_uses_ordinary_ordered_text_and_original_publication_identity(question, transport):
    response = SimpleNamespace(items=[ResponseTextItem(text="Before"), image(), question], response_id="question-response",
        reply_target=SimpleNamespace(address={"transport": transport}))
    parts = _response_parts(response)
    content = [part for row in parts for part in row["content"]["parts"]]
    assert [part["kind"] for part in content] == ["text", "attachment", "text"]
    assert content[-1]["text"] == ("Publish approval\n\nUse this image?" if isinstance(question, ResponseConfirmationRequestItem) else "Which image?")
    assert parts == _response_parts(response)
    assert sum(len(row["media_sources"]) for row in parts) == 1
    assert "I:/owned" not in json.dumps(content)


def test_media_identity_is_bound_to_original_publication_not_machine_path():
    first = SimpleNamespace(items=[image()])
    moved = SimpleNamespace(items=[image(path="I:/new-root/meme_library/outgoing/sample.gif")])
    assert content_bundle(first, "publication-1")[0] == content_bundle(moved, "publication-1")[0]
    assert content_bundle(first, "publication-1")[0] != content_bundle(first, "publication-2")[0]


def test_original_variant_is_explicit_and_pure_image_is_valid():
    content, sources = content_bundle(SimpleNamespace(items=[image(variant="original")]), "publication-1")
    assert len(content["parts"]) == len(sources) == 1
    assert content["parts"][0]["attachment"]["metadata"]["meme"]["variant"] == "original"


def test_missing_frozen_descriptor_does_not_become_a_path_only_network_attachment():
    item = image()
    item.attachment.metadata.pop("sha256")
    with pytest.raises(ValueError, match="media_descriptor_invalid"):
        content_bundle(SimpleNamespace(items=[item]), "publication-1")


def test_temporary_attachment_cannot_be_only_history_source():
    item = image(temporary=True)
    with pytest.raises(ValueError, match="media_descriptor_invalid"):
        content_bundle(SimpleNamespace(items=[item]), "publication-1")


def test_native_snapshot_is_private_and_does_not_change_public_v1_encoding():
    legacy = image()
    native = image(temporary=True)
    native = native.model_copy(update={"attachment": native.attachment.model_copy(update={"attachment_id": legacy.attachment.attachment_id})})
    snapshot = {"version": 2, "owner": "yichen.conversation.meme-snapshot.v2", "person_id": "b" * 64,
                "request_id": "c" * 64, "snapshot_id": "d" * 32,
                "attachment_id": native.attachment.attachment_id, "sha256": "a" * 64}
    native.attachment.metadata["_native_snapshot_v2"] = snapshot
    public, sources = content_bundle(SimpleNamespace(items=[native]), "publication-1")
    assert public == content_bundle(SimpleNamespace(items=[legacy]), "publication-1")[0]
    assert sources == [{"media_ref": public["parts"][0]["attachment"]["media_ref"],
                        "attachment_id": native.attachment.attachment_id, "snapshot_ref": snapshot}]
    assert "snapshot" not in json.dumps(public) and "local_path" not in json.dumps(sources)
    for field in ("version", "owner", "attachment_id", "sha256", "person_id", "request_id", "snapshot_id"):
        value = snapshot[field]
        snapshot[field] = "forged"
        with pytest.raises(ValueError, match="media_descriptor_invalid"):
            content_bundle(SimpleNamespace(items=[native]), "publication-1")
        snapshot[field] = value


def test_one_publication_never_silently_truncates_extra_images():
    with pytest.raises(ValueError, match="media_content_invalid"):
        content_bundle(SimpleNamespace(items=[image() for _ in range(5)]), "publication-1")


def test_media_contract_uses_exact_compact_byte_and_tag_bounds():
    attachment = image()
    attachment.attachment.metadata["meme"]["tags"] = [f"tag-{index}" for index in range(64)]
    response = SimpleNamespace(items=[ResponseTextItem(text="seed"), attachment])
    content, _ = content_bundle(response, "bounded")
    overhead = len(json.dumps(content, ensure_ascii=False, separators=(",", ":")).encode()) - 4
    response.items[0] = ResponseTextItem(text="x" * (160_000 - overhead))
    assert len(json.dumps(content_bundle(response, "bounded")[0], ensure_ascii=False,
                          separators=(",", ":")).encode()) == 160_000
    response.items[0] = ResponseTextItem(text=response.items[0].text + "x")
    with pytest.raises(ValueError, match="projection_too_large"):
        content_bundle(response, "bounded")
    response.items[0] = ResponseTextItem(text="short")
    attachment.attachment.metadata["meme"]["tags"].append("too-many")
    with pytest.raises(ValueError, match="media_descriptor_invalid"):
        content_bundle(response, "bounded")


def test_repeated_library_item_keeps_two_distinct_history_occurrences():
    item = image()
    content, sources = content_bundle(SimpleNamespace(items=[item, ResponseTextItem(text="between"), item]), "one")
    fields = history_fields(content, sources)
    assert history_content({"message_id": "one", **fields}) == content
    assert "local_path" not in str(fields)
    assert "I:/owned" not in str(fields)


def test_personal_media_keeps_old_row_bounds_without_truncating_reply():
    text = "middle" * 7000
    response = SimpleNamespace(items=[ResponseTextItem(text=text), image(), ResponseTextItem(text="tail")],
        response_id="reply", reply_target=SimpleNamespace(address={"transport": "personal"}))
    parts = _response_parts(response)
    assert len(parts) > 1
    assert "".join(part["text"] for part in parts) == text + "[表情包：开心；m_1]tail"
    assert all(len(part["text"].encode("utf-8")) <= 16000 for part in parts)
    assert sum(len(part["media_sources"]) for part in parts) == 1
    response.reply_target.address["transport"] = "server"
    assert len(_response_parts(response)) == 1


def test_media_row_bound_counts_utf16_without_splitting_emoji():
    text = "\U0001f642" * 2100
    response = SimpleNamespace(items=[ResponseTextItem(text=text), image()], response_id="emoji",
        reply_target=SimpleNamespace(address={"transport": "personal"}))
    parts = _response_parts(response)
    assert len(parts) == 2
    assert all(len(part["text"].encode("utf-16-le")) // 2 <= 4000 for part in parts)
    assert "".join(part["text"] for part in parts) == text + "[表情包：开心；m_1]"


def publish_media(processor, items):
    def process(context):
        processor.contexts.append(context)
        if context.trigger_event.reply_target:
            context.publish(HubResponseKind.FINAL, items)
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    processor.process = process


@pytest.mark.parametrize("managed", [False, True])
def test_personal_media_requires_native_archive_ack_then_survives_history_read(channel, managed):
    service, processor, _ = channel
    publish_media(processor, [ResponseTextItem(text="before"), image(), ResponseTextItem(text="after")])
    owner = {"workspace_id": "a" * 32, "account_id": "b" * 64}
    selector, message_id = "b" * 64, "d" * 32
    if managed:
        receipt = service.handle("framework.session.create", {**owner, "request": {
            "mutation_id": "c" * 32, "title": "Media chat", "target": {"kind": "beichen"},
        }})
        selector = receipt["session"]["session"]["conversation_id"]
        message_id = f"{owner['workspace_id']}:{owner['account_id']}:{message_id}"
    request = {**owner, "conversation_id": selector}
    incoming = message(transport="personal", **owner, conversation_id=owner["account_id"], message_id=message_id)
    if managed:
        from core.beichen_hub.connectors.framework import FrameworkPersonalSessionMessage
        incoming = FrameworkPersonalSessionMessage.model_validate(incoming.model_dump(mode="json") | request)
    submit_complete(service, incoming)
    # Polling old history must not claim and silently discard a native media job.
    assert len(service.messages(**request)["messages"]) == 1
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert delivery["transport"] == "personal"
    assert delivery["account_id"] == "b" * 64
    assert delivery["conversation_id"] == selector
    assert delivery["live_body"]
    with pytest.raises(ValueError, match="delivery_segments_invalid"):
        service.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"], status="delivered")
    segments = [{"ordinal": part["ordinal"], "platform_message_id": part["publication_id"]}
                for part in delivery["segments"]]
    result = service.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"],
                            status="delivered", segments=segments)
    assert result["status"] == "delivered"
    rows = service.handle("framework.content_history", request)["messages"]
    row = rows[-1]
    assert row["text"] == "before[表情包：开心；m_1]after"
    assert [part["kind"] for part in row["content"]["parts"]] == ["text", "attachment", "text"]
    assert "local_path" not in str(rows)
    assert "I:/owned" not in str(rows)
    assert "content" not in service.messages(**request)["messages"][-1]
    media = row["content"]["parts"][1]["attachment"]["media_ref"]
    lookup = {**request, "message_id": row["message_id"], "media_id": media["media_id"]}
    snapshot = service.handle("framework.content_media_snapshot", lookup)
    assert snapshot == {"attachment_id": row["attachments"][0]["attachment_id"], "media_ref": media}
    with pytest.raises(ValueError, match="session_not_found" if managed else "media_not_found"):
        service.handle("framework.content_media_snapshot", {
            **lookup, "account_id": "c" * 64, "conversation_id": selector if managed else "c" * 64})
    if managed:
        other = service.handle("framework.session.create", {**owner, "request": {
            "mutation_id": "e" * 32, "title": "Other chat", "target": {"kind": "beichen"},
        }})["session"]["session"]["conversation_id"]
        with pytest.raises(ValueError, match="media_not_found"):
            service.handle("framework.content_media_snapshot", {**lookup, "conversation_id": other})
        assert service.handle("framework.runs.observe", {**owner, "conversation_id": other,
            "transport": "personal", "message_ids": [lookup["message_id"]], "include_runs": False}) == {"message_parts": {}}


def test_media_channel_switch_is_rechecked_before_framework_claim(channel):
    service, processor, _ = channel
    publish_media(processor, [image()])
    accepted = submit_complete(service, message())
    settings = service.settings.load()
    service.settings.update({"expected_revision": settings.revision, "meme_enabled": False,
        "group_require_trigger": settings.group_require_trigger,
        "group_regex_triggers": settings.group_regex_triggers})
    assert service.claim("a" * 32)["deliveries"] == []
    responses = service.application.runtime.inspect_run_responses(accepted["run_id"])
    assert responses[0].status == ResponseDeliveryStatus.DEAD_LETTER
    assert responses[0].error_code == "beichen.memes.channel_disabled"


def test_server_media_stays_one_frozen_publication_with_private_sources(channel):
    service, processor, _ = channel
    publish_media(processor, [ResponseTextItem(text="x" * 42000), image()])
    submit_complete(service, message())
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert len(delivery["segments"]) == 1
    segment = delivery["segments"][0]
    assert segment["publication_id"] == delivery["response_id"]
    assert len(segment["content"]["parts"][0]["text"]) == 42000
    assert segment["media_sources"][0]["attachment_id"]
    assert "local_path" not in str(segment["content"])


def test_history_batch_failure_does_not_leave_a_partial_reply(channel):
    service, _, _ = channel
    first = {"workspace_id": "a" * 32, "actor_id": "b" * 64, "session_id": "b" * 64,
             "message_id": "batch-one", "request_id": "request", "role": "assistant",
             "text": "one", "attachments": []}
    with pytest.raises(ValueError, match="history role"):
        service.history.record_messages([first, {**first, "message_id": "batch-two", "role": "invalid"}])
    assert service.history.list_messages(workspace_id="a" * 32, actor_id="b" * 64,
                                         session_id="b" * 64)["messages"] == []


def test_shared_unicode_content_fingerprint_matches_rust_golden():
    fixture = Path(__file__).resolve().parents[2] / "crates/yichen-contracts/tests/fixtures/conversation-content-v1.json"
    golden = json.loads(fixture.read_text(encoding="utf-8"))
    assert digest(["yichen.conversation.content.v1", golden["content"]]) == golden["content_sha256"]


def test_human_sticker_metadata_is_independent_and_tags_are_always_readable():
    from core.beichen_hub.framework_content import content_attachments, public_metadata
    item = image()
    item.attachment.metadata.pop("meme")
    item.attachment.metadata["sticker"] = {"id": "generated-id", "tags": ["赞同", "谢谢"]}
    content, sources = content_bundle(SimpleNamespace(items=[item]), "human-message")
    assert legacy_body(content) == "[表情包：赞同；谢谢]"
    assert history_content({"message_id": "human-message", **history_fields(content, sources)}) == content
    assert content_attachments(content)[0]["metadata"] == {"sticker": {"id": "generated-id", "tags": ["赞同", "谢谢"]}}
    for invalid in [{"sticker": {"id": "id", "tags": []}},
                    {"sticker": {"id": "id", "tags": [" trimmed "]}},
                    {"sticker": {"id": "id", "tags": ["same", "same"]}},
                    {"sticker": {"id": "id", "tags": ["tag"], "name": "unneeded"}},
                    {"sticker": {"id": "id", "tags": ["tag"]}, "meme": {}}]:
        with pytest.raises(ValueError, match="media_descriptor_invalid"):
            public_metadata(invalid)
    content["parts"][0]["attachment"]["media_ref"]["width"] = 321
    with pytest.raises(ValueError, match="media_content_invalid"):
        content_attachments(content)


@pytest.mark.parametrize("personal", [False, True])
def test_native_sticker_input_preserves_issued_route_and_real_image(tmp_path, personal):
    from copy import deepcopy
    from core.beichen_hub.connectors.framework import FrameworkPdiMessageV2
    from core.beichen_hub.framework_content import attach_native_content, native_content_text_event
    from core.beichen_hub.framework_pdi import admission_ack_for, native_event_route, route_for
    from .test_framework_pdi_v3 import relay_message, relay_event
    item = image()
    item.attachment.metadata.pop("meme")
    item.attachment.metadata["sticker"] = {"id": "generated-id", "tags": ["赞同"]}
    content, _ = content_bundle(SimpleNamespace(items=[item]), "human-message")
    message = relay_message(personal=personal).model_dump(mode="json")
    message["text"] = legacy_body(content)
    message["delivery"]["event_sha256"] = digest({
        "event_id": message["event_id"], "actor": {"kind": message["actor_kind"], "account_id": message["account_id"], "display_name": message["account_name"]},
        "conversation": {"id": message["conversation_id"], "kind": message["conversation_kind"]},
        "text": message["text"], "timestamp_ms": message["timestamp_ms"], "origin": message["origin"],
    })
    message = FrameworkPdiMessageV2.model_validate(message)
    original = relay_event(message)
    # Pixel verification is owned by native; this exercises its existing file handoff.
    path = tmp_path / "owned.gif"
    path.write_bytes(b"x" * 1024)
    metadata = content["parts"][0]["attachment"]["metadata"]
    raw = {"attachment_id": "att_" + "b" * 32, "transfer_id": "transfer-" + "b" * 32,
           "display_name": "happy.gif", "media_kind": "image", "mime_type": "image/gif",
           "size_bytes": 1024, "temporary": True, "local_path": str(path), "metadata": metadata}
    bundle = {"version": 1, "content": content, "attachments": [raw]}
    enriched = attach_native_content(original, bundle, allowed_root=tmp_path)
    assert native_content_text_event(enriched) == original
    assert native_event_route(enriched, enriched.metadata["standard_information"]) == route_for(message)
    assert admission_ack_for(enriched) == admission_ack_for(original)
    attachment = enriched.payload.content[1].attachment
    assert attachment.locators[0].value == str(path.resolve())
    assert attachment.locators[0].temporary is True
    assert attachment.metadata["sticker"] == metadata["sticker"]
    assert enriched.payload.content[0].text == "[表情包：赞同]"
    changed = deepcopy(bundle)
    changed["attachments"][0]["metadata"]["sticker"]["tags"] = ["wrong"]
    with pytest.raises(ValueError, match="native_content_invalid"):
        attach_native_content(original, changed, allowed_root=tmp_path)


@pytest.mark.parametrize("settlement", ["delivered", "publication_uncertain"])
def test_server_member_sticker_uses_original_member_identity_and_real_attachment(channel, settlement):
    from .test_framework_channel import wait_for
    service, processor, _ = channel
    item = image()
    item.attachment.metadata.pop("meme")
    item.attachment.metadata["sticker"] = {"id": "framework-item", "tags": ["hello"]}
    content, _ = content_bundle(SimpleNamespace(items=[item]), "member-sticker")
    path = service._data_root / "owned.gif"
    path.write_bytes(b"x" * 1024)
    bundle = {"version": 1, "content": content, "attachments": [{
        "attachment_id": "att_" + "e" * 32, "transfer_id": "transfer-" + "e" * 32,
        "display_name": "happy.gif", "media_kind": "image", "mime_type": "image/gif",
        "size_bytes": 1024, "temporary": True, "local_path": str(path),
        "metadata": content["parts"][0]["attachment"]["metadata"],
    }]}
    result = service.handle("framework.message.submit", {
        "message": message(text=legacy_body(content)).model_dump(mode="json"), "native_content": bundle})
    assert result["accepted"]
    wait_for(lambda: bool(processor.contexts))
    event = processor.contexts[-1].trigger_event
    assert event.actor.external_id == "b" * 32
    assert "authenticated_server_origin" not in event.metadata["standard_information"]["metadata"]
    assert event.payload.content[0].text == "[表情包：hello]"
    assert event.payload.content[1].attachment.locators[0].value == str(path.resolve())
    assert event.payload.content[1].attachment.locators[0].temporary is True
    from core.beichen_hub.contracts import HubRunStatus
    wait_for(lambda: service.application.runtime.get_run(result["run_id"]).status == HubRunStatus.COMPLETED)
    retention = {"run_id": result["run_id"], "attachment_id": bundle["attachments"][0]["attachment_id"],
                 "sha256": content["parts"][0]["attachment"]["media_ref"]["sha256"]}
    # This fixture uses the real Run/outbox owners, but no model processor or
    # trace service. Its separate trace-owner stub asserts only an empty index.
    service.application.runtime_evidence = SimpleNamespace(trace_repository=SimpleNamespace(
        formal_artifact_recovery_metadata=lambda run: {"protected": False}))
    assert service.handle("framework.media_retention.read", retention)["releasable"] is False
    delivery = service.claim("a" * 32)["deliveries"][0]
    service.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"], status=settlement)
    assert service.handle("framework.media_retention.read", retention)["releasable"] is (settlement == "delivered")


@pytest.mark.parametrize("origin", [{}, {"personal": True}, {"creator": True}])
def test_pdi_media_preserves_original_delivery_and_receipt_binding(channel, origin):
    from .test_framework_pdi import receive
    from .test_framework_pdi_v3 import completed, relay_message, relay_claim, relay_settle, relay_receipt
    from core.beichen_hub.framework_pdi import PDI_PREPARATION_KEY, PDI_ROUTE_KEY

    service, processor, _ = channel
    receive(service)
    publish_media(processor, [ResponseTextItem(text="before"), image(), ResponseTextItem(text="after")])
    inbound = relay_message(**origin)
    run_id = completed(service, processor, inbound)
    delivery = relay_claim(service)[0]
    publication = delivery["publication"]
    assert set(publication["output"]) == {"version", "content"}
    assert publication["output_sha256"] == digest(publication["output"])
    assert publication["delivery"] == inbound.delivery.model_dump(mode="json")
    assert len(delivery["media_sources"]) == 1
    prepared = service.application.runtime.inspect_run_responses(run_id)[0].prepared_delivery
    assert set(prepared) == {PDI_ROUTE_KEY, PDI_PREPARATION_KEY}
    assert "local_path" not in str(prepared)
    assert relay_settle(service, delivery, status="publication_uncertain")["status"] == "publication_uncertain"
    settings = service.settings.load()
    service.settings.update({"expected_revision": settings.revision, "meme_enabled": False,
        "group_require_trigger": settings.group_require_trigger,
        "group_regex_triggers": settings.group_regex_triggers})
    recovered = relay_claim(service)[0]
    assert recovered["publication"] == publication
    assert relay_settle(service, recovered, receipt=relay_receipt(recovered))["status"] == "delivered"


def test_pdi_v1_media_keeps_original_publication_sources_and_exact_receipt(channel):
    from .test_framework_pdi import receive, complete, claim, settle, receipt

    service, processor, _ = channel
    receive(service)
    publish_media(processor, [ResponseTextItem(text="before"), image(), ResponseTextItem(text="after")])
    context = complete(service, processor)
    delivery = claim(service)[0]
    publication = delivery["publication"]
    assert delivery["route"]["route_version"] == "pdi.desktop.v1"
    assert set(publication) == {"publication_id", "event_id", "conversation_id", "output", "output_sha256"}
    expected_id = "pdi-desktop-" + digest([
        "pdi.desktop.v1", "a" * 32, "1" * 32, "local", "2" * 32, "d" * 32, delivery["response_id"],
    ])
    assert publication["publication_id"] == expected_id
    assert publication["output_sha256"] == digest(publication["output"])
    content = publication["output"]["content"]
    assert [part["kind"] for part in content["parts"]] == ["text", "attachment", "text"]
    assert len(delivery["media_sources"]) == 1
    assert delivery["media_sources"][0]["media_ref"] == content["parts"][1]["attachment"]["media_ref"]
    prepared = service.application.runtime.inspect_run_responses(context.run_state.run_id)[0].prepared_delivery
    assert "local_path" not in str(prepared)
    assert settle(service, delivery, status="publication_uncertain")["status"] == "publication_uncertain"
    settings = service.settings.load()
    service.settings.update({"expected_revision": settings.revision, "meme_enabled": False,
        "group_require_trigger": settings.group_require_trigger,
        "group_regex_triggers": settings.group_regex_triggers})
    recovered = claim(service)[0]
    assert recovered["publication"] == publication
    with pytest.raises(ValueError, match="pdi_receipt_mismatch"):
        settle(service, recovered, receipt=receipt(recovered, output_sha256="0" * 64))
    assert settle(service, recovered, receipt=receipt(recovered))["status"] == "delivered"
    assert claim(service) == []


def test_pdi_v1_media_channel_disabled_before_preparation_is_not_published(channel):
    from .test_framework_pdi import receive, complete, claim

    service, processor, _ = channel
    receive(service)
    publish_media(processor, [image()])
    context = complete(service, processor)
    settings = service.settings.load()
    service.settings.update({"expected_revision": settings.revision, "meme_enabled": False,
        "group_require_trigger": settings.group_require_trigger,
        "group_regex_triggers": settings.group_regex_triggers})
    assert claim(service) == []
    response = service.application.runtime.inspect_run_responses(context.run_state.run_id)[0]
    assert response.status == ResponseDeliveryStatus.DEAD_LETTER
    assert response.error_code == "beichen.memes.channel_disabled"
    assert response.prepared_delivery is None
