from __future__ import annotations

import ipaddress
import re
import time
from collections.abc import Awaitable, Callable, Iterable
from typing import Any
from urllib.parse import urlsplit, urlunsplit

from ..contracts import (
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ContentPart,
    InboundEvent,
    StructuredContentPart,
)
from .napcat import NAPCAT_CONNECTOR_ID
from .napcat_attachment import (
    MAX_QQ_ATTACHMENT_BYTES,
    MAX_QQ_INLINE_ATTACHMENT_BYTES,
    NapCatAttachmentError,
    NapCatAttachmentExporter,
    attachment_descriptor,
    attachment_size,
    attachment_token,
    is_public_attachment_url,
)
from .napcat_forward import FORWARD_CONTENT_TYPE, ForwardUnavailable, quoted_attachment_ids
from .napcat_reply import REPLY_CONTENT_TYPE


VIDEO_CONTENT_TYPE = "qq.video_attachment.v1"
VIDEO_REMOTE_STATUS = "remote_reference_requires_validation"
VIDEO_UNVERIFIED = "unverified_video_source"
VIDEO_TOTAL_AUTOREAD_BYTES = MAX_QQ_ATTACHMENT_BYTES
_MAX_VIDEOS = 4
_VIDEO_PLACEHOLDER = "beichen-video-awaiting-export"
_DNS_LABEL = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\Z")

VideoSource = dict[str, Any] | None


def _deferred_video_url(value: Any) -> str | None:
    if (
        not isinstance(value, str)
        or not 1 <= len(value) <= 4096
        or not value.isascii()
        or any(character.isspace() or not character.isprintable() for character in value)
        or "\\" in value
    ):
        return None
    # This check does not resolve DNS or download bytes. The multimedia tool
    # validates the resolved address and each redirect when called.
    if not is_public_attachment_url(value):
        return None
    try:
        parsed = urlsplit(value)
        hostname = (parsed.hostname or "").rstrip(".")
        try:
            ipaddress.ip_address(hostname)
        except ValueError:
            labels = hostname.split(".")
            if (
                len(hostname) > 253 or len(labels) < 2
                or not labels[-1][0:1].isalpha()
                or labels[-1].lower() in {"local", "localhost", "internal", "lan"}
                or any(not _DNS_LABEL.fullmatch(label) for label in labels)
            ):
                return None
        return urlunsplit(parsed._replace(fragment=""))
    except ValueError:
        return None


def prepare_video_message(message: Any) -> tuple[Any, list[VideoSource]]:
    """Replace unverified raw locators before the connector can bridge them."""
    if not isinstance(message, list):
        return message, []
    output: list[Any] = []
    sources: list[VideoSource] = []
    for segment in message:
        if not isinstance(segment, dict) or segment.get("type") != "video":
            output.append(segment)
            continue
        if len(sources) > _MAX_VIDEOS:
            continue
        if len(sources) == _MAX_VIDEOS:
            sources.append(None)
        else:
            data = segment.get("data")
            data = data if isinstance(data, dict) else {}
            source = {
                key: data[key] for key in ("file", "file_id", "file_name", "name")
                if isinstance(data.get(key), str) and len(data[key]) <= 512
            }
            source["file_size"] = attachment_descriptor(data, kind="video")["size_bytes"]
            url = _deferred_video_url(data.get("url"))
            if url is not None:
                source["url"] = url
            sources.append(source)
        output.append({"type": "video", "data": {"file": _VIDEO_PLACEHOLDER}})
    return (output if sources else message), sources


def is_video_placeholder(part: ContentPart) -> bool:
    if not isinstance(part, AttachmentContentPart):
        return False
    attachment = part.attachment
    if attachment.media_type != AttachmentMediaType.VIDEO or len(attachment.locators) != 1:
        return False
    locator = attachment.locators[0]
    return (
        locator.kind == AttachmentLocatorKind.PROVIDER
        and locator.provider == "connector_asset"
        and locator.value == _VIDEO_PLACEHOLDER
    )


def video_unavailable(reason: str, declared: int | None = None) -> StructuredContentPart:
    return StructuredContentPart(
        content_type=VIDEO_CONTENT_TYPE,
        data={
            "status": "unavailable",
            "reason": reason,
            **({"size_bytes": declared} if declared is not None else {}),
        },
    )


def video_reference(part: AttachmentContentPart) -> StructuredContentPart:
    remote = part.attachment.locators[0].kind == AttachmentLocatorKind.URL
    return StructuredContentPart(
        content_type=VIDEO_CONTENT_TYPE,
        data={
            "status": VIDEO_REMOTE_STATUS if remote else "available",
            "attachment_id": part.attachment.attachment_id,
            "media_type": "video",
        },
    )


def qq_attachment_proof(
    event: InboundEvent, content: list[ContentPart],
) -> tuple[set[str], dict[str, str]]:
    """Bind connector-owned proof to actual attachment IDs in this event."""
    if event.source.adapter != NAPCAT_CONNECTOR_ID:
        return set(), {}
    forward_ids: set[str] = set()
    reply_ids: set[str] = set()
    video_proofs: dict[str, str] = {}
    if event.source.module_id == NAPCAT_CONNECTOR_ID:
        for part in content:
            if not isinstance(part, StructuredContentPart):
                continue
            if part.content_type == FORWARD_CONTENT_TYPE:
                forward_ids.update(quoted_attachment_ids(part.data))
            elif part.content_type == REPLY_CONTENT_TYPE:
                reply_ids.update(quoted_attachment_ids(part.data))
            elif part.content_type == VIDEO_CONTENT_TYPE and part.data.get("media_type") == "video":
                identifier, status = part.data.get("attachment_id"), part.data.get("status")
                if isinstance(identifier, str) and status in ("available", VIDEO_REMOTE_STATUS):
                    video_proofs[identifier] = status

    quoted: set[str] = set()
    videos: dict[str, str] = {}
    for part in content:
        if not isinstance(part, AttachmentContentPart):
            continue
        attachment = part.attachment
        identifier = attachment.attachment_id
        kind = attachment.locators[0].kind if len(attachment.locators) == 1 else None
        if kind == AttachmentLocatorKind.LOCAL_PATH and (
            identifier in reply_ids
            or (identifier in forward_ids and attachment.media_type in {
                AttachmentMediaType.AUDIO, AttachmentMediaType.VIDEO,
            })
        ):
            quoted.add(identifier)
            continue
        if attachment.media_type != AttachmentMediaType.VIDEO:
            continue
        proof = video_proofs.get(identifier)
        if kind == AttachmentLocatorKind.LOCAL_PATH and proof == "available":
            videos[identifier] = "available_for_attachment_tools"
        elif kind == AttachmentLocatorKind.URL and proof == VIDEO_REMOTE_STATUS:
            videos[identifier] = VIDEO_REMOTE_STATUS
        else:
            videos[identifier] = VIDEO_UNVERIFIED
    return quoted, videos


def video_attachment(
    *, value: str, filename: str | None, mime_type: str | None, size_bytes: int | None,
    remote: bool = False,
) -> AttachmentContentPart:
    return AttachmentContentPart(
        attachment=AttachmentReference(
            media_type=AttachmentMediaType.VIDEO,
            filename=filename,
            mime_type=mime_type,
            size_bytes=size_bytes,
            locators=[AttachmentLocator(
                kind=AttachmentLocatorKind.URL if remote else AttachmentLocatorKind.LOCAL_PATH,
                value=value,
                temporary=not remote,
            )],
        )
    )


def deferred_video_attachment(source: dict[str, Any]) -> AttachmentContentPart | None:
    url = source.get("url")
    if not isinstance(url, str):
        return None
    descriptor = attachment_descriptor(source, kind="video")
    return video_attachment(
        value=url, filename=descriptor["file_name"], mime_type=None,
        size_bytes=descriptor["size_bytes"], remote=True,
    )


async def export_video_attachment(
    source: dict[str, Any],
    *,
    request: Callable[[str, dict[str, Any]], Awaitable[Any]],
    exporter: NapCatAttachmentExporter,
    allowed_roots: Iterable[str],
    maximum_bytes: int,
    remaining_seconds: Callable[[], float],
) -> AttachmentContentPart:
    try:
        declared = attachment_size(source)
        if declared is None:
            raise ForwardUnavailable("size_unverified")
        # NapCat get_file cannot suppress base64. Above the wire inline limit,
        # retain a safe URL reference instead of requesting a large WS reply.
        if declared > min(maximum_bytes, MAX_QQ_INLINE_ATTACHMENT_BYTES):
            raise ForwardUnavailable("over_auto_read_limit")
        token = attachment_token(source)
        if token is None:
            raise ForwardUnavailable("invalid_media_token")
        receipt = await request("get_file", {"file_id": token})
        exported = await exporter.export_receipt(
            source, receipt, kind="video", allowed_roots=allowed_roots,
            maximum_bytes=maximum_bytes,
            deadline=time.monotonic() + remaining_seconds(),
            reuse_local=False,
        )
    except NapCatAttachmentError as exc:
        raise ForwardUnavailable("timeout" if exc.code == "deadline" else exc.code) from exc
    remaining_seconds()
    return video_attachment(
        value=exported["url"], filename=exported["file_name"],
        mime_type=exported["mime_type"], size_bytes=exported["size_bytes"],
    )
