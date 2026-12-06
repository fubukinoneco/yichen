from __future__ import annotations

import re
import json
from copy import deepcopy
from dataclasses import dataclass
from datetime import datetime
from typing import Any

from .contracts import AssistantMessageItem, ModelNextAction, ModelOutput, OutputVisibility


COT_ITEM_MAX_BYTES = 16 * 1024
COT_MESSAGE_MAX_BYTES = 64 * 1024
COT_PAGE_MAX_BYTES = 256 * 1024
COT_TRACE_LIMIT = 200
COT_TOOL_CALL_LIMIT = 64
_IDENTIFIER = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}\Z")


@dataclass(frozen=True, slots=True)
class ConversationReasoningCandidate:
    progress: dict[str, Any]
    public_text: tuple[str, ...]


def cot_debug_enabled(application: Any) -> bool:
    reader = getattr(application, "module01_runtime_settings", None)
    if not callable(reader):
        return False
    value = getattr(reader(), "conversation_debug", None)
    return getattr(value, "cot_enabled", None) is True


def project_reasoning_records(
    records: tuple[Any, ...] | list[Any],
    *,
    run_id: str,
    root_event_id: str,
    after: datetime | None = None,
    before: datetime | None = None,
) -> list[ConversationReasoningCandidate]:
    """Read only the main runner's provider output, never worker or thought data."""
    tool_ids: dict[str, set[str]] = {}
    for record in records:
        payload = record.payload if isinstance(record.payload, dict) else {}
        if (
            record.run_id == run_id
            and record.event_id == root_event_id
            and record.category.value in {"tool_call", "tool_result"}
            and record.source_component == "beichen.capability_executor"
            and isinstance(payload.get("llm_name"), str)
            and payload["llm_name"]
            and isinstance(record.tool_call_id, str)
            and _IDENTIFIER.fullmatch(record.tool_call_id)
        ):
            tool_ids.setdefault(str(record.invocation_id), set()).add(record.tool_call_id)

    candidates: list[ConversationReasoningCandidate] = []
    seen: set[str] = set()
    for record in reversed(records):
        if (
            record.run_id != run_id
            or record.event_id != root_event_id
            or record.category.value != "model_output"
            or record.name != "model.output.adapted"
            or record.source_component != "beichen.agent_runner"
            or (after is not None and record.occurred_at < after)
            or (before is not None and record.occurred_at >= before)
            or not isinstance(record.payload, dict)
        ):
            continue
        try:
            output = ModelOutput.model_validate(
                {key: value for key, value in record.payload.items() if key != "work_mode_id"}
            )
        except ValueError:
            continue
        invocation_id = output.invocation_id
        if (
            invocation_id != record.invocation_id
            or not _IDENTIFIER.fullmatch(invocation_id)
            or invocation_id in seen
            or not isinstance(output.reasoning, str)
            or not output.reasoning.strip()
        ):
            continue
        public_text = tuple(
            item.content
            for item in output.items
            if isinstance(item, AssistantMessageItem)
            and item.visibility == OutputVisibility.PUBLIC
        )
        if output.next_action == ModelNextAction.EXECUTE_TOOLS:
            joined_ids = tool_ids.get(invocation_id, set())
            calls = [
                item.tool_call_id for item in output.items
                if item.kind == "tool_call" and item.tool_call_id in joined_ids
            ]
            if not calls:
                continue
            scope = "tool_round"
        elif public_text:
            scope, calls = "reply", []
        else:
            # An internal completion does not become public through the debug view.
            continue
        try:
            encoded = output.reasoning.encode("utf-8")
        except UnicodeEncodeError:
            continue
        observed_at = int(record.occurred_at.timestamp() * 1000)
        if observed_at <= 0:
            continue
        text = encoded[:COT_ITEM_MAX_BYTES].decode("utf-8", errors="ignore")
        reasoning = {
            "text": text,
            "invocation_id": invocation_id,
            "scope": scope,
            "tool_call_ids": calls[:COT_TOOL_CALL_LIMIT],
            "observed_at_unix_ms": observed_at,
            "truncated": (
                len(encoded) > COT_ITEM_MAX_BYTES or len(calls) > COT_TOOL_CALL_LIMIT
            ),
        }
        candidates.append(
            ConversationReasoningCandidate(
                progress={
                    "item_id": f"reasoning:{invocation_id}",
                    "kind": "thinking",
                    "state": "completed",
                    "label": "工具轮思考" if calls else "模型思考",
                    "detail": None,
                    "reasoning": reasoning,
                },
                public_text=public_text,
            )
        )
        seen.add(invocation_id)
    return candidates


def supplement_history_message(
    message: dict[str, Any],
    candidates: list[ConversationReasoningCandidate],
    *,
    byte_budget: int,
) -> tuple[dict[str, Any], int, bool]:
    result = deepcopy(message)
    progress = result.setdefault("progress", [])
    blocks = result.setdefault("blocks", [])
    if not blocks and result.get("text"):
        blocks.append({"kind": "text", "text": result["text"]})
    remaining = min(byte_budget, COT_MESSAGE_MAX_BYTES)
    used = 0
    truncated = False
    for candidate in candidates:
        item = candidate.progress
        reasoning = item["reasoning"]
        call_ids = set(reasoning["tool_call_ids"])
        insert_at = next(
            (
                index for index, block in enumerate(blocks)
                if block.get("kind") == "progress"
                and block.get("progress", {}).get("item_id") in call_ids
            ),
            None,
        ) if call_ids else next(
            (
                index for index, block in enumerate(blocks)
                if block.get("kind") == "text"
                and any(text in block.get("text", "") for text in candidate.public_text)
            ),
            None,
        )
        if insert_at is None:
            continue
        size = len(json.dumps(item, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))
        if size > remaining:
            truncated = True
            continue
        copied = deepcopy(item)
        progress.append(copied)
        blocks.insert(insert_at, {"kind": "progress", "progress": deepcopy(copied)})
        remaining -= size
        used += size
        truncated |= reasoning["truncated"]
    return result, used, truncated
