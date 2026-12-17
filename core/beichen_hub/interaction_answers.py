from __future__ import annotations

import re
from dataclasses import dataclass
from typing import Sequence

from .contracts.event import InteractionDecision


# Normalize whole answer tokens only. Prose mentioning approval is not itself approval.
_DECISIONS = {
    **dict.fromkeys(("a", "批准", "同意", "好的", "好", "可以", "确认", "允许", "接受", "是",
                    "批准执行", "同意执行", "确认执行", "approve", "approved", "accept", "accepted",
                    "confirm", "yes", "y", "ok"),
                   InteractionDecision.ACCEPTED),
    **dict.fromkeys(("b", "拒绝", "不同意", "不批准", "不可以", "不行", "否", "拒绝执行",
                    "deny", "denied", "reject", "rejected", "no", "n"),
                   InteractionDecision.REJECTED),
    **dict.fromkeys(("取消", "算了", "停止", "cancel", "cancelled"), InteractionDecision.CANCELLED),
}


@dataclass(frozen=True, slots=True)
class ParsedConfirmation:
    decision: InteractionDecision
    feedback: str | None = None


def parse_confirmation_reply(text: str) -> ParsedConfirmation | None:
    parts = re.split(r"[:,\uff1a\uff0c\r\n]", text.strip(), maxsplit=1)
    token = parts[0].strip().removeprefix("/").removeprefix("\u9009").strip().casefold()
    if len(parts) == 1:
        token = token.rstrip(".!\u3002\uff01").rstrip()
    decision = _DECISIONS.get(token)
    if decision is None:
        return None
    if len(parts) == 1:
        return ParsedConfirmation(decision)
    detail = parts[1].strip()
    if not detail or len(detail) > 1024 or decision == InteractionDecision.CANCELLED:
        return None
    return ParsedConfirmation(decision, detail)


def resolve_input_reply(text: str, options: Sequence[str]) -> str:
    if not options:
        return text
    choice = re.fullmatch(r"(?:\u9009\s*)?([A-Ca-c])[.!\u3002\uff01]?", text.strip())
    if choice is not None:
        index = ord(choice[1].upper()) - ord("A")
        if index < len(options):
            return options[index]
    return text


def validate_decision_feedback(raw: object, decision: InteractionDecision | None) -> str | None:
    if raw is None:
        return None
    if (decision not in {InteractionDecision.ACCEPTED, InteractionDecision.REJECTED}
            or not isinstance(raw, str) or not 1 <= len(raw.strip()) <= 1024):
        raise ValueError("invalid confirmation feedback")
    return raw.strip()


def native_decision_text(decision: InteractionDecision, feedback: str | None = None) -> str:
    label = {
        InteractionDecision.ACCEPTED: "确认执行",
        InteractionDecision.REJECTED: "拒绝执行",
        InteractionDecision.CANCELLED: "取消任务",
    }[decision]
    return f"{label}：{feedback}" if feedback else label
