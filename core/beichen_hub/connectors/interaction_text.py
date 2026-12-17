from __future__ import annotations

import re
from collections.abc import Sequence


_WAIT_ID = re.compile(r"wait_([0-9a-f]{32})\Z")
_SELECTOR = re.compile(r"\A\s*#([0-9a-f]{8})(?=\s|[:\uff1a]|\Z)\s*[:\uff1a]?\s*", re.IGNORECASE)
_NOTICE = re.compile(r"\n\n【系统提示：北辰(?:审批|补充问题) #([0-9a-f]{8})】\n")


def interaction_code(interaction_id: str) -> str | None:
    match = _WAIT_ID.fullmatch(interaction_id)
    return match[1][:8] if match is not None else None


def split_interaction_selector(text: str) -> tuple[str | None, str]:
    match = _SELECTOR.match(text)
    return (match[1].lower(), text[match.end():]) if match is not None else (None, text)


def render_interaction_notice(kind: str, interaction_id: str, options: Sequence[str] = ()) -> str | None:
    code = interaction_code(interaction_id)
    if code is None:
        return None
    if kind == "confirmation_request":
        return (
            f"\n\n【系统提示：北辰审批 #{code}】\n"
            "A. 同意（可补充执行说明）\n"
            "B. 拒绝（可补充理由）\n"
            f"引用本消息回复，或发送 #{code} A / #{code} B。"
            "也可以写「同意」「批准」「好的」或「拒绝」，例如「同意：只处理指定文件」。"
        )
    if kind == "input_request":
        choices = "".join(f"{letter}. {' '.join(option.split())}\n" for letter, option in zip("ABC", options))
        example = f"#{code} A 或 " if choices else ""
        return (
            f"\n\n【系统提示：北辰补充问题 #{code}】\n"
            f"{choices}可直接填写自己的回答。引用本消息回复，或发送 {example}#{code} 你的回答。"
        )
    return None


def strip_interaction_notice(text: str) -> str:
    """Call only on a verified bot-authored quote, not currently typed user text."""
    for match in _NOTICE.finditer(text):
        if f"#{match[1]}" in text[match.end():] and "引用本消息回复" in text[match.end():]:
            return text[:match.start()]
    return text
