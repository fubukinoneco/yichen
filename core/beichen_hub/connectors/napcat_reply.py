from __future__ import annotations

import hashlib
import json
import re
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any

from ..confirmation_policy import same_interaction_actor, same_interaction_session
from ..contracts import (
    AttachmentContentPart, AttachmentLocatorKind, AttachmentMediaType, ContentPart, InboundEvent,
    InteractionResponsePayload, MessagePayload, ReferenceContentPart, ReferenceKind, StructuredContentPart,
)
from .interaction_text import strip_interaction_notice
from .napcat import NAPCAT_CONNECTOR_ID
from .napcat_forward import ForwardUnavailable
from .napcat_message import normalize_onebot_message


REPLY_CONTENT_TYPE = "qq.replied_message.v1"
QQ_REPLY_IMAGE_PROOF = "beichen_qq_current_reply_image"
MAX_REPLY_REFERENCES = 4
_MAX_SEGMENTS = 48
_MAX_TEXT_BYTES = 8 * 1024
_MAX_BODY_INPUT = 128 * 1024
_MAX_ATTACHMENTS = 4
_MAX_ATTACHMENT_BYTES = 4 * 1024 * 1024
_MAX_EXCERPT_BYTES = 256
_MEDIA = frozenset({"image", "file", "record", "video"})
_ACCOUNT_ID = re.compile(r"[1-9][0-9]{0,19}\Z")
_MESSAGE_ID = re.compile(r"-?[1-9][0-9]{0,9}\Z")


def onebot_message_id(value: Any) -> int | None:
    if isinstance(value, str) and _MESSAGE_ID.fullmatch(value):
        value = int(value)
    return value if type(value) is int and -(2**31) <= value < 2**31 and value != 0 else None


def qq_account_id(value: Any) -> str | None:
    if type(value) is int and 0 < value < 10**20:
        return str(value)
    return value if isinstance(value, str) and _ACCOUNT_ID.fullmatch(value) else None


def sent_time(value: Any) -> int | None:
    if isinstance(value, str) and re.fullmatch(r"[0-9]{1,12}", value):
        value = int(value)
    return value if type(value) is int and 0 < value <= 253402300799 else None


def _mapping(value: Any) -> dict[str, Any]:
    return value if isinstance(value, dict) else {}


@dataclass(frozen=True, slots=True)
class ReplyScope:
    self_id: str
    kind: str
    target: str
    outer_id: int | None
    outer_time: int | None

    @classmethod
    def from_event(cls, payload: dict[str, Any]) -> ReplyScope | None:
        self_id = qq_account_id(payload.get("self_id"))
        user_id = qq_account_id(payload.get("user_id"))
        kind = payload.get("message_type")
        if payload.get("post_type") != "message" or not self_id or not user_id or self_id == user_id:
            return None
        if kind == "group":
            target = qq_account_id(payload.get("group_id"))
        elif kind == "private" and _ordinary_private(payload):
            target = user_id
            if payload.get("target_id") is not None and qq_account_id(payload["target_id"]) != target:
                return None
        else:
            return None
        if not target:
            return None
        return cls(self_id, kind, target, onebot_message_id(payload.get("message_id")), sent_time(payload.get("time")))

    @classmethod
    def for_interaction(cls, root: InboundEvent, trigger: InboundEvent) -> ReplyScope | None:
        """The reply message may change; the bot, conversation and respondent may not."""
        scope = cls.from_event(root.raw_payload) if isinstance(root.raw_payload, dict) else None
        if scope is None or root.reply_target is None:
            return None
        if trigger.event_id != root.event_id:
            current = cls.from_event(trigger.raw_payload) if isinstance(trigger.raw_payload, dict) else None
            if (
                current is None or (current.self_id, current.kind, current.target) != (scope.self_id, scope.kind, scope.target)
                or not isinstance(trigger.payload, InteractionResponsePayload)
                or not same_interaction_actor(root, trigger) or not same_interaction_session(root, trigger)
            ):
                return None
        target = trigger.reply_target or root.reply_target
        if (
            target.adapter != root.reply_target.adapter or target.instance_id != root.reply_target.instance_id
            or target.metadata.get("onebot_account_id", scope.self_id) != scope.self_id
        ):
            return None
        return scope

    def verified_author(self, payload: Any, reference: int, *, journal: bool = False) -> str:
        if not isinstance(payload, dict) or onebot_message_id(payload.get("message_id")) != reference:
            raise ForwardUnavailable("message_identity_mismatch")
        if qq_account_id(payload.get("self_id")) != self.self_id:
            raise ForwardUnavailable("account_mismatch")
        if payload.get("message_type") != self.kind:
            raise ForwardUnavailable("conversation_mismatch")
        author = qq_account_id(payload.get("user_id"))
        sender_id = _mapping(payload.get("sender")).get("user_id")
        timestamp = sent_time(payload.get("time"))
        if not author or (sender_id is not None and qq_account_id(sender_id) != author):
            raise ForwardUnavailable("message_identity_mismatch")
        if journal and payload.get("post_type") != ("message_sent" if author == self.self_id else "message"):
            raise ForwardUnavailable("message_identity_mismatch")
        if self.outer_time is not None and timestamp is not None and timestamp > self.outer_time:
            raise ForwardUnavailable("message_time_mismatch")
        if self.kind == "group":
            if qq_account_id(payload.get("group_id")) != self.target:
                raise ForwardUnavailable("conversation_mismatch")
        else:
            target = payload.get("target_id")
            if (
                not _ordinary_private(payload)
                or author not in {self.target, self.self_id}
                or (target is not None and qq_account_id(target) != self.target)
            ):
                raise ForwardUnavailable("conversation_mismatch")
            if journal and author == self.self_id and qq_account_id(target) != self.target:
                raise ForwardUnavailable("private_peer_unverified")
        return author


def _ordinary_private(payload: dict[str, Any]) -> bool:
    # NapCat represents temporary group chats as private messages with group scope.
    return payload.get("group_id") is None and payload.get("sub_type") in (None, "friend")


def _segments(message: Any) -> tuple[list[Any], bool]:
    if isinstance(message, str):
        if len(message) > _MAX_BODY_INPUT or len(message.encode("utf-8", "replace")) > _MAX_BODY_INPUT:
            raise ForwardUnavailable("message_size_limit")
        parsed, issues = normalize_onebot_message(message)
        return parsed, bool(issues)
    if not isinstance(message, list):
        raise ForwardUnavailable("message_body_unavailable")
    return message, False


def _simple_segment(kind: Any, data: dict[str, Any]) -> dict[str, Any] | None:
    if kind == "reply" and (reference := onebot_message_id(data.get("id"))) is not None:
        return {"kind": "reply", "reference_id": str(reference)}
    if kind == "at":
        target = data.get("qq")
        if target == "all" or (target := qq_account_id(target)) is not None:
            return {"kind": "mention", "account_id": target}
    if kind == "face" and (face_id := qq_account_id(data.get("id"))) is not None:
        return {"kind": "face", "id": face_id}
    return None


def private_reply_body_digest(message: Any) -> str | None:
    """Prove exact readable private bot content, not an arbitrary get_msg result."""
    try:
        segments, partial = _segments(message)
    except ForwardUnavailable:
        return None
    if partial or len(segments) > _MAX_SEGMENTS:
        return None
    canonical: list[dict[str, Any]] = []
    text_bytes = 0
    for raw in segments:
        segment = _mapping(raw)
        kind = segment.get("type")
        data = _mapping(segment.get("data"))
        if kind == "text":
            value = data.get("text")
            if not isinstance(value, str) or len(value) > _MAX_BODY_INPUT:
                return None
            try:
                text_bytes += len(value.encode("utf-8"))
            except UnicodeEncodeError:
                return None
            if text_bytes > _MAX_BODY_INPUT:
                return None
            if canonical and canonical[-1]["kind"] == "text":
                canonical[-1]["text"] += value
            elif value:
                canonical.append({"kind": "text", "text": value})
        elif (entry := _simple_segment(kind, data)) is not None:
            canonical.append(entry)
        else:
            # Without a proven peer, an attachment token is not authorization.
            return None
    if not any(item["kind"] == "text" and item["text"].strip() for item in canonical):
        return None
    encoded = json.dumps(canonical, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


def _limited_text(value: Any, limit: int) -> tuple[str, bool]:
    if not isinstance(value, str):
        return "", True
    text = value[:limit].encode("utf-8", "replace")[:limit].decode("utf-8", "ignore")
    return text, text != value


def _quote_part(reference: int | None, **data: Any) -> StructuredContentPart:
    return StructuredContentPart(
        content_type=REPLY_CONTENT_TYPE,
        data={
            "provenance": "quoted_not_authoritative",
            "reference_id": str(reference) if reference is not None else None,
            **data,
        },
    )


def unavailable_reply(reference: int | None, reason: str) -> StructuredContentPart:
    return _quote_part(reference, status="unavailable", reason=reason, messages=[])


def direct_reply_image_ids(quote: ContentPart, reference: str) -> set[str]:
    """Read the direct reply's image slots without traversing nested references."""
    if not isinstance(quote, StructuredContentPart) or quote.content_type != REPLY_CONTENT_TYPE:
        return set()
    data = quote.data
    records = data.get("messages")
    if (data.get("reference_id") != reference or data.get("provenance") != "quoted_not_authoritative"
            or data.get("status") not in {"available", "partial"} or not isinstance(records, list) or len(records) != 1):
        return set()
    content = _mapping(records[0]).get("content")
    if not isinstance(content, list):
        return set()
    return {
        item["attachment_id"] for item in content[:_MAX_SEGMENTS]
        if isinstance(item, dict) and item.get("kind") == "attachment" and item.get("media_type") == "image"
        and item.get("status") == "available" and isinstance(item.get("attachment_id"), str)
    }


def current_reply_image_ids(event: InboundEvent) -> set[str]:
    """Match the connector's materialized-image receipt to this exact reply event."""
    if (event.source.adapter != NAPCAT_CONNECTOR_ID or event.source.module_id != NAPCAT_CONNECTOR_ID
            or event.execution is None or not isinstance(event.payload, MessagePayload)):
        return set()
    result: set[str] = set()
    parts = event.payload.content
    for index, part in enumerate(parts[:-1]):
        if not isinstance(part, ReferenceContentPart) or part.reference_kind != ReferenceKind.MESSAGE:
            continue
        ids = direct_reply_image_ids(parts[index + 1], part.reference_id)
        if not ids:
            continue
        proof = {"event_id": str(event.event_id), "reference_id": part.reference_id}
        for candidate in parts[index + 2:index + 2 + _MAX_ATTACHMENTS]:
            if not isinstance(candidate, AttachmentContentPart):
                break
            attachment = candidate.attachment
            if (attachment.attachment_id in ids and attachment.media_type == AttachmentMediaType.IMAGE
                    and attachment.mime_type in {"image/png", "image/jpeg"}
                    and type(attachment.size_bytes) is int and 0 < attachment.size_bytes <= _MAX_ATTACHMENT_BYTES
                    and len(attachment.locators) == 1 and attachment.locators[0].kind == AttachmentLocatorKind.LOCAL_PATH
                    and attachment.metadata.get(QQ_REPLY_IMAGE_PROOF) == proof):
                result.add(attachment.attachment_id)
    return result


class ReplyReader:
    """Project only the directly quoted message. Nested references never cause actions."""

    def __init__(self, materialize: Callable[[str, dict[str, Any], int], Awaitable[AttachmentContentPart]]) -> None:
        self._materialize = materialize
        self._segments = _MAX_SEGMENTS
        self._text_bytes = _MAX_TEXT_BYTES
        self._media_attempts = _MAX_ATTACHMENTS
        self._media_bytes = _MAX_ATTACHMENT_BYTES

    async def read(
        self, payload: dict[str, Any], reference: int, author_id: str, outer_id: int | None,
        *, authored_by_bot: bool = False,
    ) -> tuple[str | None, list[ContentPart]]:
        segments, limited = _segments(payload.get("message"))
        if not segments:
            raise ForwardUnavailable("message_body_unavailable")
        sender = _mapping(payload.get("sender"))
        display, _ = _limited_text(sender.get("card") or sender.get("nickname") or author_id, 256)
        content: list[dict[str, Any]] = []
        attachments: list[AttachmentContentPart] = []
        excerpts: list[str] = []
        for raw in segments:
            if self._segments <= 0:
                limited = True
                break
            self._segments -= 1
            segment = _mapping(raw)
            kind = segment.get("type")
            data = _mapping(segment.get("data"))
            if kind == "text" or kind == "markdown":
                text = data.get("text" if kind == "text" else "content")
                if authored_by_bot and isinstance(text, str) and kind == "text":
                    text = strip_interaction_notice(text)
                value, truncated = _limited_text(text, self._text_bytes)
                self._text_bytes -= len(value.encode("utf-8"))
                if value:
                    content.append({"kind": kind, "text": value, **({"truncated": True} if truncated else {})})
                    excerpts.append(value)
                limited |= truncated
                continue
            if (entry := _simple_segment(kind, data)) is not None:
                if kind == "reply":
                    nested = int(entry["reference_id"])
                    entry.update(status="unavailable", reason="cyclic_reference" if nested in {reference, outer_id} else "depth_limit")
                    limited = True
                content.append(entry)
                continue
            if isinstance(kind, str) and kind in _MEDIA:
                entry = {"kind": "attachment", "media_type": kind}
                try:
                    if self._media_attempts <= 0 or self._media_bytes <= 0:
                        raise ForwardUnavailable("media_limit")
                    self._media_attempts -= 1
                    part = await self._materialize(kind, data, self._media_bytes)
                    attachments.append(part)
                    self._media_bytes -= part.attachment.size_bytes or 0
                    entry.update(status="available", attachment_id=part.attachment.attachment_id)
                except ForwardUnavailable as exc:
                    entry.update(status="unavailable", reason=exc.reason)
                    limited = True
                content.append(entry)
                continue
            content.append({"kind": "unsupported", "status": "unavailable", "reason": "unsupported_segment"})
            limited = True
        if not content:
            raise ForwardUnavailable("message_body_unavailable")
        readable = any(item.get("status") != "unavailable" for item in content)
        result = _quote_part(
            reference,
            status=("partial" if readable else "unavailable") if limited else "available",
            **({"reason": "some_content_unavailable"} if limited else {}),
            messages=[{
                "author": {"account_id": author_id, "display_name": display},
                "sent_at_unix_seconds": sent_time(payload.get("time")),
                "content": content,
            }],
        )
        excerpt, _ = _limited_text("\n".join(excerpts), _MAX_EXCERPT_BYTES)
        return excerpt or None, [result, *attachments]
