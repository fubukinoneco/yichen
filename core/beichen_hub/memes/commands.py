"""Declarative commands in top-level Markdown text, never executable code."""
from __future__ import annotations

import re
import unicodedata
from typing import Any

from markdown_it import MarkdownIt


DEFAULT_PROFILE = {"prefix": "/表情", "category": "分类", "tags": "标签", "id": "编号", "separator": "；"}
MAX_TEXT_BYTES = 128 * 1024
MAX_COMMAND_BYTES = 8192
_CONTROL = re.compile(r"[\x00-\x1f\x7f]")


def normalize(value: str) -> str:
    return unicodedata.normalize("NFKC", value).strip().casefold()


def validate_name(value: str, profile: dict[str, str] | None = None) -> str:
    if not isinstance(value, str):
        raise ValueError("名称必须是文字")
    value = unicodedata.normalize("NFKC", value).strip()
    separator = (profile or DEFAULT_PROFILE)["separator"]
    if not value or len(value) > 32 or _CONTROL.search(value) or any(c in value for c in (":", "：", separator, normalize(separator), "\n", "\r")):
        raise ValueError("名称须为1至32字，不能含控制字符、冒号或标签分隔符")
    return value


def compile_profile(value: dict[str, Any] | None = None, *, names: list[str] | None = None) -> dict[str, str]:
    value = DEFAULT_PROFILE if value is None else value
    if not isinstance(value, dict) or set(value) != set(DEFAULT_PROFILE):
        raise ValueError("指令需包含前缀、分类、标签、编号和分隔符五个字段")
    profile: dict[str, str] = {}
    for key, item in value.items():
        if not isinstance(item, str) or not item or item != item.strip() or len(item) > 24 or _CONTROL.search(item) or any(c.isspace() for c in item):
            raise ValueError("指令字段不能为空、含空白或超过24字")
        profile[key] = item
    if not profile["prefix"].startswith("/") or len(profile["prefix"]) < 2:
        raise ValueError("指令前缀必须以斜杠开始")
    if any(c in "`*_[]<>\\#" for item in profile.values() for c in item):
        raise ValueError("指令字段不能包含Markdown保留符号")
    keywords = [normalize(profile[key]) for key in ("category", "tags", "id")]
    if any(a.startswith(b) for i, a in enumerate(keywords) for j, b in enumerate(keywords) if i != j):
        raise ValueError("分类、标签与编号关键字不能重复或互为前缀")
    if len(profile["separator"]) != 1 or profile["separator"] in ":：/" or any(profile["separator"] in profile[k] for k in ("prefix", "category", "tags", "id")):
        raise ValueError("标签分隔符须为独立单字符且不能与指令冲突")
    for name in names or []:
        validate_name(name, profile)
    return profile


def parse_line(line: str, profile: dict[str, str]) -> dict[str, Any]:
    if len(line.encode("utf-8")) > MAX_COMMAND_BYTES:
        return {"kind": "error", "code": "command_too_large"}
    tail = line[len(profile["prefix"]):].strip()
    for key, mode in (("category", "category"), ("tags", "tags"), ("id", "id")):
        keyword = profile[key]
        if not tail.startswith(keyword):
            continue
        raw = tail[len(keyword):].lstrip()
        if raw.startswith((":", "：")):
            raw = raw[1:].strip()
        values = raw.split(profile["separator"]) if mode == "tags" else [raw]
        values = [normalize(item) for item in values]
        if not all(values) or (mode != "tags" and profile["separator"] in raw) or any(_CONTROL.search(v) for v in values):
            return {"kind": "error", "code": "invalid_directive"}
        return {"kind": "selector", "selector": {"mode": mode, "values": list(dict.fromkeys(values))}}
    return {"kind": "error", "code": "invalid_directive"}


def extract(text: str, profile: dict[str, str] | None = None, phase: str = "final") -> list[dict[str, Any]]:
    """Keep source order; the Markdown lexer decides which lines are plain text."""
    profile = compile_profile(profile)
    if profile["prefix"] not in text:
        return [{"kind": "text", "text": text}]
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    if len(text.encode("utf-8")) > MAX_TEXT_BYTES:
        return [{"kind": "error", "code": "response_too_large"}]
    lines = text.splitlines(keepends=True)
    hits: dict[int, dict[str, Any]] = {}
    parser = MarkdownIt("commonmark")

    def directive_rule(state: Any, silent: bool) -> bool:
        if state.level or state.linkLevel or (state.pos and state.src[state.pos - 1] != "\n"):
            return False
        end = state.src.find("\n", state.pos)
        end = len(state.src) if end < 0 else end
        raw = state.src[state.pos:end]
        line = raw.lstrip(" ")
        if len(raw) - len(line) > 3 or not line.startswith(profile["prefix"]):
            return False
        tail = line[len(profile["prefix"]):]
        if tail and not tail[0].isspace() and not any(tail.startswith(profile[k]) for k in ("category", "tags", "id")):
            return False
        if not silent:
            state.env["meme_lines"].append((state.src[:state.pos].count("\n"), line))
            state.push("text", "", 0).content = raw
        state.pos = end
        return True

    parser.inline.ruler.before("text", "meme_directive", directive_rule)
    # Parse blocks separately so nested quotes, lists, HTML and fences cannot
    # create an executable inline context. Inline code consumes its own range.
    blocks: list[Any] = []
    parser.block.parse(text, parser, {}, blocks)
    for index, block in enumerate(blocks):
        if block.type != "inline" or index == 0 or blocks[index - 1].type != "paragraph_open" or blocks[index - 1].level != 0 or block.map is None:
            continue
        env: dict[str, Any] = {"meme_lines": []}
        parser.inline.parse(block.content, parser, env, [])
        for offset, line in env["meme_lines"]:
            line_index = block.map[0] + offset
            # The source line must be exactly the lexed command, not an entity,
            # a lazy quote continuation, or other reconstructed Markdown text.
            if line_index < len(lines) and lines[line_index].strip() == line.strip():
                hits[line_index] = parse_line(line, profile) if phase == "final" else {"kind": "error", "code": "phase_not_final"}
    result: list[dict[str, Any]] = []
    buffer: list[str] = []
    for index, line in enumerate(lines):
        if index not in hits:
            buffer.append(line)
            continue
        if buffer:
            result.append({"kind": "text", "text": "".join(buffer)})
            buffer.clear()
        result.append(hits[index])
    if buffer:
        result.append({"kind": "text", "text": "".join(buffer)})
    return result
