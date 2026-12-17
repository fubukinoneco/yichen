from __future__ import annotations

import re
from typing import Any
from urllib.parse import urlsplit, urlunsplit


_CQ = re.compile(r"\[CQ:([a-zA-Z0-9_]{1,32})((?:,[a-zA-Z0-9_]{1,64}=[^,\]]*)*)\]")
_MEDIA = frozenset({"image", "record", "video", "file"})
_MAX_CQ_SEGMENTS = 256


def _unescape(value: str, *, attribute: bool = False) -> str:
    value = value.replace("&#91;", "[").replace("&#93;", "]")
    if attribute:
        value = value.replace("&#44;", ",")
    return value.replace("&amp;", "&")


def _parse_cq(message: str) -> tuple[list[dict[str, Any]], bool]:
    segments: list[dict[str, Any]] = []
    offset = 0
    limited = False
    for match in _CQ.finditer(message):
        if len(segments) >= _MAX_CQ_SEGMENTS:
            limited = True
            break
        if offset < match.start():
            segments.append({"type": "text", "data": {"text": _unescape(message[offset:match.start()])}})
        data: dict[str, str] = {}
        malformed = False
        attributes = match[2][1:].split(",", 16) if match[2] else []
        for attribute in attributes:
            key, _, value = attribute.partition("=")
            if key in data or "," in value:
                malformed = True
                break
            data[key] = _unescape(value, attribute=True)
        segments.append(
            {"type": "text", "data": {"text": _unescape(match[0])}}
            if malformed else {"type": match[1], "data": data}
        )
        offset = match.end()
    if offset < len(message):
        segments.append({"type": "text", "data": {"text": _unescape(message[offset:])}})
    return segments, limited


def normalize_onebot_message(message: Any) -> tuple[Any, tuple[str, ...]]:
    """Decode only OneBot string format, never CQ-looking text in array format."""
    issues: list[str] = []
    if isinstance(message, str):
        message, limited = _parse_cq(message)
        if limited:
            issues.append("cq_segment_limit")
    if not isinstance(message, list):
        return message, tuple(issues)
    output = []
    for segment in message:
        kind = segment.get("type") if isinstance(segment, dict) else None
        if not isinstance(kind, str) or kind not in _MEDIA:
            output.append(segment)
            continue
        raw = segment.get("data")
        data = dict(raw) if isinstance(raw, dict) else {}
        # This flag is owned by successful server-side materialization.
        data.pop("beichen_materialized", None)
        data.pop("beichen_qq_attachment_reference_only", None)
        data.pop("beichen_qq_current_document_sha256", None)
        url = data.get("url")
        if isinstance(url, str):
            try:
                parsed = urlsplit(url.strip())
                if parsed.scheme.lower() in {"http", "https"} and parsed.netloc:
                    data["url"] = urlunsplit(parsed._replace(scheme=parsed.scheme.lower()))
            except ValueError:
                pass
        for key in ("size_bytes", "file_size", "size"):
            if key not in data:
                continue
            value = data[key]
            if isinstance(value, str) and re.fullmatch(r"[0-9]{1,20}", value):
                value = int(value)
            if type(value) is int and value >= 0:
                data[key] = value
            else:
                del data[key]
                if "invalid_media_size" not in issues:
                    issues.append("invalid_media_size")
        output.append({**segment, "data": data})
    return output, tuple(issues)
