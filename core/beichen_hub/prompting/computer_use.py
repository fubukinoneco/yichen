"""One-request guidance for the existing visible Computer Use tool group."""

from __future__ import annotations

import json
import re
from collections.abc import Sequence
from typing import Any

from core.llm_core import ChatMessage, ContentPart

from ..capture_evidence import COMPUTER_USE_HANDOFF, COMPUTER_USE_PIXEL_SIZE, computer_use_attachment_id
from ..contracts.agent import AgentToolResultDelivery
from ..contracts.capability import (
    COMPUTER_USE_ENTER_TOOL_ID, COMPUTER_USE_INPUT_TOOL_IDS, visible_computer_use_target,
)


_CALL_ID = re.compile(r"call_[0-9a-f]{32}")
COMPUTER_USE_CAPTION_READY = "beichen_computer_use_caption_ready"

_ENTER_GUIDANCE = (
    "外部窗口已进入控制。先用工具目录取得 yichen.computer_use.capture 和拟用的一项输入的定义，再单独取帧；"
    "长期观察图不能用于输入。"
)
_READBACK_GUIDANCE = (
    "输入回执不是应用效果。原目标和许可仍有效时，等画面稳定后单独取新帧核对预期变化；"
    "停止、失焦、撤权或无法核对时停步。"
)
FRAME_GUIDANCE = (
    "若有前一步，先核对它的预期界面变化；未证实不报完成。确需继续且目标清楚、许可仍有效时，"
    "只用本次 frame_ref 提议一个输入和可核对的预期变化。不要猜点、重用旧帧或批量输入。"
)


def admitted_frame_guidance(image: ContentPart) -> ContentPart | None:
    if image.media is None or not isinstance(handoff := image.media.metadata.get(COMPUTER_USE_HANDOFF), dict):
        return None
    frame_ref = handoff.get("frame_ref")
    if computer_use_attachment_id(frame_ref) != image.media.asset_id:
        return None
    size = image.media.metadata.get(COMPUTER_USE_PIXEL_SIZE)
    if not (isinstance(size, (list, tuple)) and len(size) == 2 and all(type(n) is int and n > 0 for n in size)):
        return None
    header = f"Computer Use {size[0]}×{size[1]}，frame_ref={frame_ref}。"
    if isinstance(input_call_id := handoff.get("input_call_id"), str) and _CALL_ID.fullmatch(input_call_id):
        header += f"关联的前一步输入：{input_call_id}；关联不证明应用效果。"
    return ContentPart(type="text", text=header + FRAME_GUIDANCE)


def computer_use_result_projection(
    continuation: Sequence[ChatMessage],
    pending_deliveries: Sequence[AgentToolResultDelivery],
    *,
    run_id: str,
) -> tuple[ChatMessage, ChatMessage] | None:
    """Overlay a fresh gateway result without writing instructions to the transcript."""
    if not pending_deliveries:
        return None
    tool_messages = []
    for message in reversed(continuation):
        if message.role == "tool":
            tool_messages.append(message)
        elif message.role == "assistant":
            break
    else:
        return None
    selected = [
        (call.call_id, target)
        for call in message.tool_calls
        if (target := visible_computer_use_target(call.name, call.arguments)) is not None
    ]
    if len(selected) != 1:
        return None
    call_id, target = selected[0]
    if target != COMPUTER_USE_ENTER_TOOL_ID and target not in COMPUTER_USE_INPUT_TOOL_IDS:
        return None
    if not any(item.provider_call_id == call_id and item.source_run_id == run_id for item in pending_deliveries):
        return None
    matching = [item for item in tool_messages if item.tool_call_id == call_id]
    if len(matching) != 1 or len(matching[0].content) != 1:
        return None
    source = matching[0]
    try:
        payload = json.loads(source.content[0].text or "")
    except ValueError:
        return None
    if not isinstance(payload, dict):
        return None
    guidance = _result_guidance(target, payload)
    if guidance is None:
        return None
    projected = source.model_copy(update={"content": [ContentPart(
        type="text",
        text=json.dumps({**payload, "runtime_guidance": guidance}, ensure_ascii=False, sort_keys=True, separators=(",", ":")),
    )]})
    return source, projected


def _result_guidance(target: str, payload: dict[str, Any]) -> str | None:
    if payload.get("status") != "succeeded" or not isinstance(result := payload.get("output"), dict):
        return None
    if (
        result.get("status") != "succeeded" or result.get("tool_id") != target
        or not isinstance(call_id := result.get("call_id"), str) or not _CALL_ID.fullmatch(call_id)
        or not isinstance(native := result.get("output"), dict)
    ):
        return None
    if target == COMPUTER_USE_ENTER_TOOL_ID:
        if (native.get("session_state") == "active" and native.get("native_input_qualified") is True
                and native.get("stop_reason") is None and type(native.get("remaining_ms")) is int
                and native["remaining_ms"] > 0):
            return _ENTER_GUIDANCE
    elif (target in COMPUTER_USE_INPUT_TOOL_IDS and native.get("call_id") == call_id
            and native.get("operation") == target.rsplit(".", 1)[1]
            and native.get("status") in ("input_inserted", "effect_verified")
            and native.get("application_effect_verified") is False):
        return _READBACK_GUIDANCE
    return None
