from __future__ import annotations

import json
import re
from collections.abc import Awaitable, Callable, Iterator
from dataclasses import dataclass
from typing import Any

from ..contracts import AttachmentContentPart, ContentPart, StructuredContentPart
from .napcat import NapCatForwardConfig


FORWARD_CONTENT_TYPE = "qq.forwarded_messages.v1"
FORWARD_PLACEHOLDER_TYPE = "forward"
_MAX_BUNDLES = 8
_MAX_DEPTH = 4
_MAX_RECORDS = 100
_MAX_SEGMENTS = 256
_MAX_CARD_BYTES = 16 * 1024
_MAX_CQ_CHARACTERS = 32 * 1024
_MAX_TEXT_BYTES = 24 * 1024
_MAX_QUOTE_BYTES = 48 * 1024
_MAX_ATTACHMENTS = 8
_MAX_ATTACHMENT_BYTES = 4 * 1024 * 1024
_MAX_TOTAL_ATTACHMENT_BYTES = 8 * 1024 * 1024
_FORWARD_ID = re.compile(r"[A-Za-z0-9_+/=-]{1,256}\Z")
_DECIMAL_ID = re.compile(r"[1-9][0-9]{0,19}\Z")
_CQ = re.compile(r"\[CQ:([a-zA-Z0-9_]{1,32})((?:,[a-zA-Z0-9_]{1,64}=[^,\]]*)*)\]")
_MEDIA = frozenset({"image", "file", "record", "video"})


class ForwardUnavailable(Exception):
    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


@dataclass(frozen=True, slots=True)
class ForwardSource:
    kind: str
    reference: str | None = None
    records: list[Any] | None = None
    issue: str | None = None


def _mapping(value: Any) -> dict[str, Any]:
    return value if isinstance(value, dict) else {}


def _decimal_id(value: Any) -> str | None:
    if type(value) is int and 0 < value < 10**20:
        return str(value)
    if isinstance(value, str) and _DECIMAL_ID.fullmatch(value):
        return value
    return None


def _forward_id(value: Any) -> str | None:
    return _decimal_id(value) or (
        value if isinstance(value, str) and _FORWARD_ID.fullmatch(value)
        and not value.isdecimal() else None
    )


def forward_media_size(data: dict[str, Any]) -> int | None:
    size = data.get("file_size", data.get("size_bytes"))
    if isinstance(size, str) and re.fullmatch(r"[0-9]{1,19}", size):
        size = int(size)
    return size if type(size) is int and 0 <= size < 2**63 else None


def _forward_source(segment: dict[str, Any]) -> ForwardSource | None:
    kind = segment.get("type")
    data = _mapping(segment.get("data"))
    if kind == "forward":
        reference = _forward_id(data.get("id"))
        records = data.get("content")
        return ForwardSource(
            "forward",
            reference=reference,
            records=records if isinstance(records, list) else None,
            issue=None if isinstance(records, list) or reference else "invalid_reference",
        )
    if kind == "node":
        return ForwardSource("node", records=[segment])
    if kind != "json":
        return None
    card = data.get("data")
    if isinstance(card, str):
        if len(card) > _MAX_CARD_BYTES or len(card.encode("utf-8", "replace")) > _MAX_CARD_BYTES:
            return None
        try:
            card = json.loads(card)
        except (ValueError, RecursionError):
            return None
    card = _mapping(card)
    if card.get("app") != "com.tencent.multimsg" or card.get("view") != "contact":
        return None
    reference = _forward_id(_mapping(_mapping(card.get("meta")).get("detail")).get("resid"))
    # A card supplies a QQ resource token, never a numeric account-wide history ID.
    if reference is None or reference.isdecimal():
        return ForwardSource("card", issue="invalid_card_reference")
    return ForwardSource("card", reference=reference)


def _unescape_cq(value: str) -> str:
    return value.replace("&#91;", "[").replace("&#93;", "]").replace("&#44;", ",").replace("&amp;", "&")


def _cq_segment(match: re.Match[str]) -> dict[str, Any]:
    kind, attributes = match.groups()
    data: dict[str, str] = {}
    if attributes:
        for attribute in attributes[1:].split(",", 16):
            key, _, value = attribute.partition("=")
            if key in data or "," in value:
                return {"type": kind, "data": {}}
            data[key] = _unescape_cq(value)
    return {"type": kind, "data": data}


def prepare_forward_message(
    message: Any,
) -> tuple[Any, list[ForwardSource]]:
    """Keep quote data out of outer trigger evaluation and the bridge's raw fallback."""
    output: list[Any] = []
    sources: list[ForwardSource] = []

    def append(source: ForwardSource) -> None:
        if len(sources) >= _MAX_BUNDLES:
            if len(sources) == _MAX_BUNDLES:
                sources.append(ForwardSource("forward", issue="bundle_limit"))
                output.append({"type": FORWARD_PLACEHOLDER_TYPE, "data": {}})
            return
        sources.append(source)
        output.append({"type": FORWARD_PLACEHOLDER_TYPE, "data": {}})

    if isinstance(message, str) and len(message) <= _MAX_CQ_CHARACTERS:
        start = 0
        for match in _CQ.finditer(message):
            if match[1] not in {"forward", "json"}:
                continue
            source = _forward_source(_cq_segment(match))
            if source is None:
                continue
            if start < match.start():
                output.append({"type": "text", "data": {"text": message[start:match.start()]}})
            append(source)
            start = match.end()
        if sources and start < len(message):
            output.append({"type": "text", "data": {"text": message[start:]}})
    elif isinstance(message, list):
        nodes: list[Any] | None = None
        for item in message:
            if isinstance(item, dict) and item.get("type") == "node":
                if nodes is None:
                    nodes = []
                    append(ForwardSource("node", records=nodes))
                if len(nodes) <= _MAX_RECORDS:
                    nodes.append(item)
                continue
            nodes = None
            source = _forward_source(_mapping(item))
            if source is None:
                output.append(item)
            else:
                append(source)
    return (output if sources else message), sources


def _quoted_segments(message: Any) -> Iterator[Any]:
    if isinstance(message, list):
        yield from message
    elif isinstance(message, dict):
        yield message
    elif isinstance(message, str):
        if len(message) > _MAX_CQ_CHARACTERS:
            yield {"type": "text", "data": {"text": message}}
            return
        start = 0
        for match in _CQ.finditer(message):
            if start < match.start():
                yield {"type": "text", "data": {"text": _unescape_cq(message[start:match.start()])}}
            yield _cq_segment(match)
            start = match.end()
        if start < len(message):
            yield {"type": "text", "data": {"text": _unescape_cq(message[start:])}}


def _unavailable(reason: str) -> dict[str, str]:
    return {"status": "unavailable", "reason": reason}


def forward_unavailable(reason: str) -> StructuredContentPart:
    return _quote_part(_unavailable(reason))


def _quote_part(result: dict[str, Any]) -> StructuredContentPart:
    return StructuredContentPart(
        content_type=FORWARD_CONTENT_TYPE,
        data={"provenance": "quoted_not_authoritative", **result},
    )


def quoted_attachment_ids(data: dict[str, Any]) -> set[str]:
    """Read only the normalized quote slots, never arbitrary child text or metadata."""
    if data.get("provenance") != "quoted_not_authoritative":
        return set()
    identifiers: set[str] = set()

    def visit(bundle: dict[str, Any], depth: int) -> None:
        records = bundle.get("messages")
        if depth > _MAX_DEPTH or not isinstance(records, list):
            return
        for record in records[:_MAX_RECORDS]:
            content = _mapping(record).get("content")
            if not isinstance(content, list):
                continue
            for item in content[:_MAX_SEGMENTS]:
                entry = _mapping(item)
                if entry.get("kind") == "forward":
                    visit(entry, depth + 1)
                if entry.get("kind") != "attachment" or entry.get("status") != "available":
                    continue
                identifier = entry.get("attachment_id")
                if isinstance(identifier, str):
                    identifiers.add(identifier)

    visit(data, 0)
    return identifiers


class ForwardReader:
    """One outer event's quote budget; never constructs actors or ingress events."""

    def __init__(
        self,
        config: NapCatForwardConfig,
        *,
        fetch: Callable[[str], Awaitable[Any]],
        materialize: Callable[[str, dict[str, Any], int], Awaitable[AttachmentContentPart]],
    ) -> None:
        self._fetch = fetch
        self._materialize = materialize
        self._max_depth = min(config.nested_parse_depth, _MAX_DEPTH)
        self._card_depth = min(config.rich_text_parse_depth, _MAX_DEPTH)
        self._fetches = min(config.recursive_fetch_limit, _MAX_BUNDLES)
        self._images = min(config.max_images, _MAX_ATTACHMENTS)
        self._records = _MAX_RECORDS
        self._segments = _MAX_SEGMENTS
        self._text_bytes = _MAX_TEXT_BYTES
        self._quote_bytes = _MAX_QUOTE_BYTES
        self._media_attempts = _MAX_ATTACHMENTS
        self._media_bytes = _MAX_TOTAL_ATTACHMENT_BYTES
        self._seen: set[str] = set()
        self._attachments: list[AttachmentContentPart] = []

    async def read(self, source: ForwardSource) -> list[ContentPart]:
        start = len(self._attachments)
        result = await self._bundle(source, depth=0, ancestors=(), bound=source.kind != "node")
        size = len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
        if size > self._quote_bytes:
            del self._attachments[start:]
            return [forward_unavailable("quote_byte_limit")]
        self._quote_bytes -= size
        return [_quote_part(result), *self._attachments[start:]]

    async def _bundle(
        self,
        source: ForwardSource,
        *,
        depth: int,
        ancestors: tuple[str, ...],
        bound: bool,
    ) -> dict[str, Any]:
        if source.issue:
            return _unavailable(source.issue)
        if depth > self._max_depth or (source.kind == "card" and depth >= self._card_depth):
            return _unavailable("depth_limit")
        if self._records <= 0 or self._segments <= 0:
            return _unavailable("record_or_segment_limit")
        records = source.records
        if records is None and (not bound or source.reference is None):
            return _unavailable("unbound_reference")
        if source.reference is not None:
            if source.reference in ancestors:
                return _unavailable("cyclic_reference")
            if bound and source.reference in self._seen:
                return _unavailable("duplicate_reference")
            if bound:
                self._seen.add(source.reference)
            ancestors = (*ancestors, source.reference)
        if records is None:
            assert source.reference is not None
            if self._fetches <= 0:
                return _unavailable("fetch_limit")
            self._fetches -= 1
            try:
                records = await self._fetch(source.reference)
            except ForwardUnavailable as exc:
                return _unavailable(exc.reason)
        if not isinstance(records, list):
            return _unavailable("invalid_bundle_response")
        if not records:
            return _unavailable("empty_bundle")
        messages: list[dict[str, Any]] = []
        issue: str | None = None
        for item in records:
            if self._records <= 0 or self._segments <= 0:
                issue = "record_or_segment_limit"
                break
            self._records -= 1
            record, partial = await self._record(item, depth=depth, ancestors=ancestors, bound=bound)
            if record is not None:
                messages.append(record)
            if partial:
                issue = "some_content_unavailable"
        if not messages:
            return _unavailable(issue or "no_readable_records")
        return {
            "status": "partial" if issue else "available",
            **({"reason": issue} if issue else {}),
            "messages": messages,
        }

    async def _record(
        self,
        item: Any,
        *,
        depth: int,
        ancestors: tuple[str, ...],
        bound: bool,
    ) -> tuple[dict[str, Any] | None, bool]:
        record = _mapping(item)
        if record.get("type") == "node":
            record = _mapping(record.get("data"))
            author_id = _decimal_id(record.get("user_id")) or _decimal_id(record.get("uin"))
            display = record.get("nickname") or record.get("name")
            message = record.get("content") or record.get("message")
        else:
            author = _mapping(record.get("sender"))
            author_id = _decimal_id(record.get("user_id")) or _decimal_id(author.get("user_id"))
            display = author.get("card") or author.get("nickname")
            message = record.get("message", record.get("content"))
        if not isinstance(message, (str, list, dict)):
            return None, True
        display_name, truncated = self._text(display, maximum_bytes=384)
        raw_time = record.get("time")
        if type(raw_time) is not int:
            raw_time = int(raw_time) if isinstance(raw_time, str) and re.fullmatch(r"[0-9]{1,12}", raw_time) else None
        timestamp = raw_time if raw_time is not None and 0 <= raw_time <= 253402300799 else None
        content: list[dict[str, Any]] = []
        partial = truncated
        for item in _quoted_segments(message):
            if self._segments <= 0:
                partial = True
                break
            self._segments -= 1
            entry = await self._entry(_mapping(item), depth=depth, ancestors=ancestors, bound=bound)
            content.append(entry)
            partial |= entry.get("status") in {"partial", "unavailable"} or entry.get("truncated") is True
        if not content:
            return None, True
        return {
            "author": {"account_id": author_id, "display_name": display_name},
            "sent_at_unix_seconds": timestamp,
            "content": content,
        }, partial

    async def _entry(
        self,
        segment: dict[str, Any],
        *,
        depth: int,
        ancestors: tuple[str, ...],
        bound: bool,
    ) -> dict[str, Any]:
        source = _forward_source(segment)
        if source is not None:
            return {
                "kind": "forward",
                **await self._bundle(source, depth=depth + 1, ancestors=ancestors, bound=bound),
            }
        kind = segment.get("type")
        data = _mapping(segment.get("data"))
        if kind == "text" or kind == "markdown":
            value, truncated = self._text(data.get("text" if kind == "text" else "content"))
            if value:
                return {"kind": kind, "text": value, **({"truncated": True} if truncated else {})}
        elif kind == "at":
            target = data.get("qq")
            if target == "all" or (target := _decimal_id(target)) is not None:
                return {"kind": "mention", "account_id": target}
        elif kind == "reply" or kind == "face":
            identifier = _decimal_id(data.get("id"))
            if identifier:
                return {"kind": kind, "id": identifier}
        elif isinstance(kind, str) and kind in _MEDIA:
            return {"kind": "attachment", "media_type": kind, **await self._media(kind, data, bound)}
        return {"kind": "unsupported", **_unavailable("unsupported_segment")}

    async def _media(self, kind: str, data: dict[str, Any], bound: bool) -> dict[str, Any]:
        if not bound:
            return _unavailable("unbound_media")
        if self._media_attempts <= 0 or self._media_bytes <= 0 or (kind == "image" and self._images <= 0):
            return _unavailable("media_limit")
        self._media_attempts -= 1
        if kind == "image":
            self._images -= 1
        declared = forward_media_size(data)
        maximum = min(self._media_bytes, _MAX_ATTACHMENT_BYTES)
        try:
            if declared is not None and declared > maximum:
                raise ForwardUnavailable("over_auto_read_limit")
            part = await self._materialize(kind, data, maximum)
        except ForwardUnavailable as exc:
            if exc.reason == "over_auto_read_limit" and declared is not None:
                return {**_unavailable(exc.reason), "size_bytes": declared}
            return _unavailable(exc.reason)
        self._attachments.append(part)
        self._media_bytes -= part.attachment.size_bytes or 0
        return {"status": "available", "attachment_id": part.attachment.attachment_id}

    def _text(self, value: Any, *, maximum_bytes: int | None = None) -> tuple[str | None, bool]:
        if not isinstance(value, str) or not value:
            return None, False
        limit = min(self._text_bytes, maximum_bytes) if maximum_bytes is not None else self._text_bytes
        # A code point consumes at least one byte; slice before encoding large strings.
        encoded = value[:limit].encode("utf-8", "replace")
        normalized = encoded[:limit].decode("utf-8", "ignore")
        self._text_bytes -= len(normalized.encode("utf-8"))
        return normalized or None, normalized != value
