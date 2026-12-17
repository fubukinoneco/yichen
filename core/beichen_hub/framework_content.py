"""Ordered media projection for the existing local framework delivery bridge."""
from __future__ import annotations

import hashlib
import json
import re
from typing import Any

from .contracts import (
    AttachmentLocatorKind, AttachmentMediaType, InboundEvent, MessagePayload, ResponseAttachmentItem,
    ResponseConfirmationRequestItem, ResponseErrorItem, ResponseInputRequestItem,
    ResponseStatusItem, ResponseTextItem,
)


_IMAGE_TYPES = {"image/png", "image/jpeg", "image/gif", "image/webp"}
_SHA256 = re.compile(r"^[0-9a-f]{64}$")


def public_metadata(value: Any) -> dict:
    """The two libraries share image transport, not their catalog metadata."""
    if not isinstance(value, dict) or set(value) - {"meme", "sticker"} or len(value) > 1:
        raise ValueError("framework.media_descriptor_invalid")
    for kind, item in value.items():
        keys = {"id", "tags"} if kind == "sticker" else {"id", "category", "tags", "variant"}
        if (not isinstance(item, dict) or set(item) != keys
                or not _visible(item["id"], 128) or not isinstance(item["tags"], list)
                or not (1 if kind == "sticker" else 0) <= len(item["tags"]) <= 64
                or any(not _visible(tag, 32) for tag in item["tags"])
                or len(set(item["tags"])) != len(item["tags"])):
            raise ValueError("framework.media_descriptor_invalid")
        if kind == "sticker":
            if (not item["id"].isascii() or any(c.isspace() for c in item["id"])
                    or any(tag.strip() != tag for tag in item["tags"])):
                raise ValueError("framework.media_descriptor_invalid")
        elif not _visible(item["category"], 32) or item["variant"] not in {"small", "original"}:
            raise ValueError("framework.media_descriptor_invalid")
    return value


def _visible(value: Any, limit: int) -> bool:
    return isinstance(value, str) and 0 < len(value) <= limit and bool(value.strip()) and not any(
        ord(char) < 32 or 127 <= ord(char) <= 159 for char in value)


def content_attachments(content: Any) -> list[dict]:
    """Read the bounded public contract; bytes remain the native owner's job."""
    invalid = "framework.media_content_invalid"
    if (not isinstance(content, dict) or set(content) != {"version", "parts"}
            or type(content["version"]) is not int or content["version"] != 1
            or not isinstance(content["parts"], list) or not 1 <= len(content["parts"]) <= 40):
        raise ValueError(invalid)
    ids, attachments = set(), []
    for part in content["parts"]:
        if not isinstance(part, dict):
            raise ValueError(invalid)
        part_id = part.get("part_id")
        if (not isinstance(part_id, str) or not 1 <= len(part_id) <= 128 or not part_id.isascii()
                or any(c.isspace() for c in part_id) or part_id in ids):
            raise ValueError(invalid)
        ids.add(part_id)
        if part.get("kind") == "text":
            if set(part) != {"kind", "part_id", "text"} or not isinstance(part["text"], str) or not part["text"]:
                raise ValueError(invalid)
            continue
        if part.get("kind") != "attachment" or set(part) != {"kind", "part_id", "attachment"}:
            raise ValueError(invalid)
        item = part["attachment"]
        if (not isinstance(item, dict) or set(item) != {"media_ref", "display_name", "metadata"}
                or not _visible(item["display_name"], 255)):
            raise ValueError(invalid)
        metadata = public_metadata(item["metadata"])
        ref = item["media_ref"]
        if (not isinstance(ref, dict) or set(ref) != {"version", "media_id", "sha256", "byte_length",
                "mime_type", "width", "height", "animated"}
                or type(ref["version"]) is not int or ref["version"] != 1
                or not isinstance(ref["media_id"], str) or re.fullmatch(r"[0-9a-f]{32}", ref["media_id"]) is None
                or not isinstance(ref["sha256"], str) or _SHA256.fullmatch(ref["sha256"]) is None
                or type(ref["byte_length"]) is not int or not 0 < ref["byte_length"] <= 32 * 1024 * 1024
                or not isinstance(ref["mime_type"], str) or ref["mime_type"] not in _IMAGE_TYPES or type(ref["animated"]) is not bool
                or (ref["animated"] and ref["mime_type"] == "image/jpeg")
                or any(type(ref[key]) is not int or not 1 <= ref[key] <= 16_384 for key in ("width", "height"))
                or ref["width"] * ref["height"] > 64 * 1024 * 1024):
            raise ValueError(invalid)
        if "sticker" in metadata or metadata.get("meme", {}).get("variant") == "small":
            edge, limit = (320, 1024 * 1024) if ref["animated"] else (512, 512 * 1024)
            if max(ref["width"], ref["height"]) > edge or ref["byte_length"] > limit:
                raise ValueError(invalid)
        attachments.append(item)
    if len(attachments) > 4 or not legacy_body(content).strip():
        raise ValueError(invalid)
    if len(json.dumps(content, ensure_ascii=False, separators=(",", ":")).encode("utf-8")) > 160_000:
        raise ValueError("framework.pdi_projection_too_large")
    return attachments


def attach_native_content(event, bundle: Any, *, allowed_root):
    """Use the native capture's existing attachment materialization, not a URL."""
    if bundle is None:
        return event
    from .contracts import AttachmentContentPart, PayloadPart, PayloadPartType
    from .sidecar_application import _validate_conversation_attachments
    if (not isinstance(bundle, dict) or set(bundle) != {"version", "content", "attachments"}
            or type(bundle["version"]) is not int or bundle["version"] != 1):
        raise ValueError("framework.native_content_invalid")
    content = bundle["content"]
    content_attachments(content)
    attachments = _validate_conversation_attachments(bundle["attachments"], allowed_root=allowed_root)
    standard = event.metadata["standard_information"]
    image_parts = [part for part in content["parts"] if part["kind"] == "attachment"]
    if len(attachments) != len(image_parts):
        raise ValueError("framework.native_content_invalid")
    parts = [PayloadPart(part_id=part["part_id"], part_type=PayloadPartType.IMAGE,
                        attachment=item).model_dump(mode="json") for part, item in zip(image_parts, attachments)]
    enriched = event.model_copy(update={
        "payload": event.payload.model_copy(update={"content": [*event.payload.content,
            *(AttachmentContentPart(attachment=item) for item in attachments)]}),
        "metadata": {**event.metadata, "pdi_content_v1": content, "standard_information": {
            **standard, "payload_parts": [*standard["payload_parts"], *parts]}},
    })
    native_content_text_event(enriched)
    return enriched


def native_content_text_event(event):
    """Project an already frozen image event to the original route's text shape.

    This checks shape only. The native admission owner separately matches the
    full image event to its captured content and registered local files.
    """
    content = event.metadata.get("pdi_content_v1")
    if content is None:
        return event
    public = content_attachments(content)
    standard = event.metadata["standard_information"]
    parts, values = standard["payload_parts"], event.payload.content
    if (not public or len(parts) != len(public) + 1 or len(values) != len(parts)
            or parts[0].get("part_type") != "text" or parts[0].get("content") != legacy_body(content)
            or getattr(values[0], "text", None) != legacy_body(content)):
        raise ValueError("framework.native_content_invalid")
    for descriptor, part, value in zip(public, parts[1:], values[1:]):
        attachment = getattr(value, "attachment", None)
        if attachment is None:
            raise ValueError("framework.native_content_invalid")
        ref = descriptor["media_ref"]
        if (part.get("part_type") != "image" or part.get("attachment") != attachment.model_dump(mode="json")
                or attachment.media_type != AttachmentMediaType.IMAGE
                or attachment.filename != descriptor["display_name"] or attachment.mime_type != ref["mime_type"]
                or attachment.size_bytes != ref["byte_length"]
                or {key: value for key, value in attachment.metadata.items() if key != "transfer_id"} != descriptor["metadata"]):
            raise ValueError("framework.native_content_invalid")
    metadata = {key: value for key, value in event.metadata.items() if key != "pdi_content_v1"}
    metadata["standard_information"] = {**standard, "payload_parts": parts[:1]}
    return event.model_copy(update={"payload": event.payload.model_copy(update={"content": values[:1]}),
                                   "metadata": metadata})


def native_content_model_order(event: InboundEvent) -> list[str | int] | None:
    """Read model-only text slices and indices into already admitted media."""
    content = event.metadata.get("pdi_content_v1")
    if not isinstance(content, dict) or not isinstance(event.payload, MessagePayload):
        return None
    from .connectors.framework import FRAMEWORK_ADAPTER, FRAMEWORK_CONNECTOR_ID

    if event.source.adapter != FRAMEWORK_ADAPTER or event.source.module_id != FRAMEWORK_CONNECTOR_ID:
        return None
    try:
        # The native owner already admitted this event. Reuse its Python shape
        # check without altering the frozen text proof or attachment sources.
        native_content_text_event(event)
        frozen_parts = event.metadata["standard_information"]["payload_parts"]
        order: list[str | int] = []
        image_index = 0
        for part in content["parts"]:
            if part["kind"] == "text":
                order.append(part["text"])
                continue
            image_index += 1
            if frozen_parts[image_index]["part_id"] != part["part_id"]:
                return None
            if part["attachment"]["metadata"]:
                # Sticker and meme labels remain visible even without pixels.
                order.append(legacy_body({"parts": [part]}))
            order.append(image_index)
        return order
    except (ValueError, KeyError, TypeError, AttributeError):
        return None


def _digest(value: Any) -> str:
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True,
        separators=(",", ":"), allow_nan=False).encode("utf-8")).hexdigest()


def has_media(response: Any) -> bool:
    return any(isinstance(item, ResponseAttachmentItem) for item in response.items)


def interaction_question_text(item: Any) -> str | None:
    if isinstance(item, ResponseConfirmationRequestItem):
        return f"{item.subject}\n\n{item.prompt}" if item.subject else item.prompt
    if isinstance(item, ResponseInputRequestItem):
        return item.prompt
    return None


def contains_interaction_question(text: str, question: str) -> bool:
    return bool(question) and (
        text == question or text.startswith(f"{question}\n")
        or text.endswith(f"\n{question}") or f"\n{question}\n" in text
    )


def content_bundle(response: Any, publication_id: str, *, include_questions: bool = True) -> tuple[dict, list[dict]]:
    """Use frozen descriptors; the native media owner copies and checks bytes.

    Local source paths are returned separately and must never enter the public
    output, its fingerprint, or a network control request.
    """
    parts: list[dict] = []
    sources: list[dict] = []
    for index, item in enumerate(response.items):
        part_id = "part_" + _digest(["pdi.external.part.v1", publication_id, index])[:32]
        if isinstance(item, ResponseTextItem):
            parts.append({"kind": "text", "part_id": part_id, "text": item.text})
            continue
        question = interaction_question_text(item)
        if question is not None:
            if include_questions and not contains_interaction_question("".join(part["text"] for part in parts if part["kind"] == "text"), question):
                parts.append({"kind": "text", "part_id": part_id, "text": question})
            continue
        if isinstance(item, ResponseStatusItem):
            continue
        if isinstance(item, ResponseErrorItem):
            from .sidecar_application import _public_conversation_error_failure
            code, _ = _public_conversation_error_failure(item)
            parts.append({"kind": "text", "part_id": part_id,
                          "text": f"Conversation failed ({code})"})
            continue
        if not isinstance(item, ResponseAttachmentItem):
            raise ValueError("framework.response_type_unsupported")
        attachment = item.attachment
        if attachment.media_type != AttachmentMediaType.IMAGE:
            raise ValueError("framework.response_type_unsupported")
        metadata = attachment.metadata
        sha = metadata.get("sha256")
        width, height, animated = (metadata.get(key) for key in ("width", "height", "animated"))
        snapshot = metadata.get("_native_snapshot_v2")
        generated_chart = metadata.get("_native_generated_chart_v1")
        path = next((locator.value for locator in attachment.locators
                     if locator.kind == AttachmentLocatorKind.LOCAL_PATH
                     and locator.temporary == (snapshot is not None or generated_chart is not None)), None)
        if (attachment.mime_type not in _IMAGE_TYPES or path is None
                or snapshot is not None and generated_chart is not None
                or not isinstance(sha, str) or _SHA256.fullmatch(sha) is None
                or type(width) is not int or type(height) is not int or min(width, height) < 1
                or max(width, height) > 16_384 or width * height > 64 * 1024 * 1024
                or type(animated) is not bool
                or not isinstance(attachment.size_bytes, int)
                or not 0 < attachment.size_bytes <= 32 * 1024 * 1024):
            raise ValueError("framework.media_descriptor_invalid")
        public = public_metadata({key: metadata[key] for key in ("meme", "sticker") if key in metadata})
        media_ref = {
            "version": 1,
            "media_id": _digest(["yichen.conversation.media.v1", publication_id, part_id, sha])[:32],
            "sha256": sha, "byte_length": attachment.size_bytes,
            "mime_type": attachment.mime_type, "width": width, "height": height, "animated": animated,
        }
        parts.append({"kind": "attachment", "part_id": part_id, "attachment": {
            "media_ref": media_ref, "display_name": attachment.filename or "image",
            "metadata": public,
        }})
        source = {"media_ref": media_ref, "attachment_id": attachment.attachment_id}
        if generated_chart is not None:
            if (not isinstance(generated_chart, dict) or set(generated_chart) != {
                    "version", "owner", "person_id", "request_id", "snapshot_id", "attachment_id", "sha256"}
                    or type(generated_chart["version"]) is not int or generated_chart["version"] != 1
                    or generated_chart["owner"] != "yichen.conversation.generated-chart.v1"
                    or generated_chart["attachment_id"] != attachment.attachment_id or generated_chart["sha256"] != sha
                    or not isinstance(generated_chart["person_id"], str) or _SHA256.fullmatch(generated_chart["person_id"]) is None
                    or not isinstance(generated_chart["request_id"], str) or _SHA256.fullmatch(generated_chart["request_id"]) is None
                    or not isinstance(generated_chart["snapshot_id"], str) or re.fullmatch(r"[0-9a-f]{32}", generated_chart["snapshot_id"]) is None
                    or metadata.get("producer") != "beichen.data_chart" or public or len(attachment.locators) != 1):
                raise ValueError("framework.media_descriptor_invalid")
            source["generated_chart_ref"] = generated_chart
        elif snapshot is None:
            source["local_path"] = path
        else:
            if (not isinstance(snapshot, dict) or set(snapshot) != {"version", "owner", "person_id", "request_id", "snapshot_id", "attachment_id", "sha256"}
                    or snapshot["version"] != 2 or snapshot["owner"] != "yichen.conversation.meme-snapshot.v2"
                    or snapshot["attachment_id"] != attachment.attachment_id or snapshot["sha256"] != sha
                    or not isinstance(snapshot["person_id"], str) or _SHA256.fullmatch(snapshot["person_id"]) is None
                    or not isinstance(snapshot["request_id"], str) or _SHA256.fullmatch(snapshot["request_id"]) is None
                    or not isinstance(snapshot["snapshot_id"], str) or re.fullmatch(r"[0-9a-f]{32}", snapshot["snapshot_id"]) is None
                    or "meme" not in public or len(attachment.locators) != 1):
                raise ValueError("framework.media_descriptor_invalid")
            source["snapshot_ref"] = snapshot
        sources.append(source)
    content = {"version": 1, "parts": parts}
    content_attachments(content)
    return content, sources


def legacy_body(content: dict) -> str:
    parts = []
    for part in content["parts"]:
        if part["kind"] == "text":
            parts.append(part["text"])
        else:
            attachment = part["attachment"]
            meme = attachment["metadata"].get("meme")
            sticker = attachment["metadata"].get("sticker")
            parts.append(f"[表情包：{meme['category']}；{meme['id']}]" if meme else
                         f"[表情包：{'；'.join(sticker['tags'])}]" if sticker else
                         f"[图片：{attachment['display_name']}]")
    return "".join(parts)


def history_fields(content: dict, sources: list[dict]) -> dict:
    """Keep public descriptors and order, never a local file path, in history."""
    ids = {source["media_ref"]["media_id"]: source["attachment_id"] for source in sources}
    attachments, blocks = [], []
    for part in content["parts"]:
        if part["kind"] == "text":
            blocks.append({"kind": "text", "part_id": part["part_id"], "text": part["text"]})
        else:
            value = part["attachment"]
            ref = value["media_ref"]
            attachment_id = ids[ref["media_id"]]
            attachments.append({
                "attachment_id": attachment_id, "media_kind": "image",
                "part_id": part["part_id"],
                "mime_type": ref["mime_type"], "size_bytes": ref["byte_length"],
                "display_name": value["display_name"],
                "media_ref": ref, "metadata": value["metadata"],
            })
            blocks.append({"kind": "attachment", "part_id": part["part_id"],
                           "attachment_id": attachment_id})
    return {"text": legacy_body(content), "attachments": attachments, "blocks": blocks}


def history_content(message: dict) -> dict | None:
    """Rebuild v1 from the saved snapshot, without consulting the meme library."""
    attachments = {(item.get("part_id"), item["attachment_id"]): item for item in message["attachments"]
                   if "media_ref" in item}
    parts = []
    for index, block in enumerate(message["blocks"]):
        part_id = block.get("part_id") or "part_" + _digest([message["message_id"], index])[:32]
        if block["kind"] == "text":
            parts.append({"kind": "text", "part_id": part_id, "text": block["text"]})
        elif block["kind"] == "attachment":
            item = attachments.get((block.get("part_id"), block["attachment_id"]))
            if item is None:
                return None
            parts.append({"kind": "attachment", "part_id": part_id, "attachment": {
                "media_ref": item["media_ref"], "display_name": item["display_name"],
                "metadata": item.get("metadata", {}),
            }})
    return {"version": 1, "parts": parts} if parts else None
