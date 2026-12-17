from __future__ import annotations

import re
from typing import Any


DEFAULT_SAFE_CONTENT_BYTES = 4_096
P0_TOOL_ACTIVITY_HINT = "发生过工具活动，具体内容未展开。"
_SAFE_TEXT_BYTES = 2_048
_SAFE_DETAIL_BYTES = 1_024
_DATA_URL_PATTERN = re.compile(r"data:[^\s]+", re.IGNORECASE)
_LONG_BASE64_PATTERN = re.compile(r"(?<![A-Za-z0-9+/=_-])[A-Za-z0-9+/_-]{256,}={0,2}")
_LOCAL_PATH_PATTERN = re.compile(
    r"(?<![:/A-Za-z0-9])(?:"
    r"file:(?://)?[^\s,;]+"
    r"|[A-Za-z]:[\\/][^\s,;]+"
    r"|\\\\[^\\\s]+[\\/][^\s,;]+"
    r"|//[^/\s]+/[^\s,;]+"
    r"|/(?:Users|etc|home|mnt|opt|private|root|tmp|usr|var)/[^\s,;]+"
    r")",
    re.IGNORECASE,
)
_SAFE_DETAIL_KEYS = (
    "title",
    "name",
    "label",
    "summary",
    "caption",
    "alt",
    "transcript",
    "ocr",
    "text",
)


def render_safe_ordered_content(
    parts: object,
    *,
    max_output_bytes: int = DEFAULT_SAFE_CONTENT_BYTES,
    preserve_text_local_paths: bool = False,
) -> str:
    if (
        not isinstance(max_output_bytes, int)
        or isinstance(max_output_bytes, bool)
        or max_output_bytes < 1
    ):
        raise ValueError("safe content byte budget must be positive")
    if not isinstance(parts, list):
        return ""

    lines: list[str] = []
    used_bytes = 0
    for part in parts:
        line = _safe_part(
            part,
            preserve_text_local_paths=preserve_text_local_paths,
            text_max_bytes=(
                max_output_bytes if preserve_text_local_paths else _SAFE_TEXT_BYTES
            ),
        )
        if not line:
            continue
        separator_bytes = 1 if lines else 0
        remaining = max_output_bytes - used_bytes - separator_bytes
        if remaining <= 0:
            break
        line = _utf8_prefix(line, remaining)
        if not line:
            break
        lines.append(line)
        used_bytes += separator_bytes + len(line.encode("utf-8"))
        if used_bytes >= max_output_bytes:
            break
    return "\n".join(lines)


def render_safe_text(
    value: object,
    *,
    max_output_bytes: int = DEFAULT_SAFE_CONTENT_BYTES,
    preserve_local_paths: bool = False,
) -> str:
    if (
        not isinstance(max_output_bytes, int)
        or isinstance(max_output_bytes, bool)
        or max_output_bytes < 1
    ):
        raise ValueError("safe text byte budget must be positive")
    return _safe_string(
        value,
        max_output_bytes,
        redact_local_paths=not preserve_local_paths,
    )


def _safe_part(
    value: object,
    *,
    preserve_text_local_paths: bool = False,
    text_max_bytes: int = _SAFE_TEXT_BYTES,
) -> str:
    if not isinstance(value, dict):
        return ""
    kind = value.get("kind", value.get("type"))
    if kind == "text":
        text = _safe_string(
            value.get("text"),
            text_max_bytes,
            redact_local_paths=not preserve_text_local_paths,
        )
        return f"text: {text}" if text else ""
    if kind == "attachment":
        return _safe_attachment(value)
    if kind == "mention":
        return _safe_mention(value)
    if kind == "reference":
        return _safe_reference(value)
    if kind == "structured":
        return _safe_structured(value)
    safe_kind = _safe_string(kind, 64)
    return f"content(kind={safe_kind})" if safe_kind else ""


def _safe_attachment(part: dict[str, Any]) -> str:
    nested = part.get("attachment")
    attachment = nested if isinstance(nested, dict) else part
    fields = [
        ("type", attachment.get("media_type", attachment.get("type"))),
        ("filename", attachment.get("filename")),
        ("mime", attachment.get("mime_type", attachment.get("mime"))),
    ]
    details = _safe_details(attachment.get("metadata"))
    return _formatted_line("attachment", fields, details)


def _safe_mention(part: dict[str, Any]) -> str:
    display = part.get("display_name")
    fields = [
        ("type", part.get("target_kind")),
        ("display", display),
    ]
    return _formatted_line("mention", fields, [])


def _safe_reference(part: dict[str, Any]) -> str:
    fields = [("type", part.get("reference_kind"))]
    details: list[tuple[str, str]] = []
    excerpt = _safe_string(part.get("excerpt"), _SAFE_DETAIL_BYTES)
    if excerpt:
        details.append(("excerpt", excerpt))
    return _formatted_line("reference", fields, details)


def _safe_structured(part: dict[str, Any]) -> str:
    fields = [("type", part.get("content_type"))]
    if part.get("content_type") in {
        "beichen.interaction.input_request",
        "beichen.interaction.confirmation_request",
    }:
        data = part.get("data")
        details = []
        if isinstance(data, dict):
            for key in ("subject", "prompt"):
                detail = _safe_string(data.get(key), _SAFE_DETAIL_BYTES)
                if detail:
                    details.append((key, detail))
            options = data.get("options")
            if part.get("content_type") == "beichen.interaction.input_request" and isinstance(options, list):
                for label, option in zip("ABC", options):
                    if detail := _safe_string(option, _SAFE_DETAIL_BYTES):
                        details.append((label, detail))
        return _formatted_line("structured", fields, details)
    return _formatted_line(
        "structured",
        fields,
        _safe_details(part.get("data")),
    )


def _safe_details(value: object) -> list[tuple[str, str]]:
    if not isinstance(value, dict):
        return []
    result: list[tuple[str, str]] = []
    for key in _SAFE_DETAIL_KEYS:
        detail = _safe_string(value.get(key), _SAFE_DETAIL_BYTES)
        if detail:
            result.append((key, detail))
    return result


def _formatted_line(
    label: str,
    fields: list[tuple[str, object]],
    details: list[tuple[str, str]],
) -> str:
    rendered: list[str] = []
    for key, value in fields:
        safe_value = _safe_string(value, 256)
        if safe_value:
            rendered.append(f"{key}={safe_value}")
    rendered.extend(f"{key}={value}" for key, value in details)
    if not rendered:
        return label
    return f"{label}({';'.join(rendered)})"


def _safe_string(
    value: object,
    max_bytes: int,
    *,
    redact_local_paths: bool = True,
) -> str:
    if not isinstance(value, str):
        return ""
    source = value.strip() if redact_local_paths else value
    sanitized = _DATA_URL_PATTERN.sub("[data-url omitted]", source)
    if redact_local_paths:
        sanitized = _LOCAL_PATH_PATTERN.sub(
            "[local-path omitted]",
            sanitized,
        )
    sanitized = _LONG_BASE64_PATTERN.sub("[base64 omitted]", sanitized)
    return _utf8_prefix(sanitized, max_bytes)


def _utf8_prefix(value: str, max_bytes: int) -> str:
    encoded = value.encode("utf-8")
    if len(encoded) <= max_bytes:
        return value
    marker = "...[truncated]"
    marker_bytes = marker.encode("utf-8")
    if max_bytes <= len(marker_bytes):
        return _decode_utf8_prefix(encoded, max_bytes)
    prefix = _decode_utf8_prefix(
        encoded,
        max_bytes - len(marker_bytes),
    )
    return f"{prefix}{marker}"


def _decode_utf8_prefix(value: bytes, max_bytes: int) -> str:
    end = min(len(value), max(0, max_bytes))
    while end > 0 and end < len(value) and value[end] & 0b1100_0000 == 0b1000_0000:
        end -= 1
    return value[:end].decode("utf-8")
