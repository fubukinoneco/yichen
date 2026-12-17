"""Safe projections of actual interactive provider items and attempt measurements."""

from __future__ import annotations

import hashlib
from collections.abc import Mapping

from core.openai_wire import ASSISTANT_MESSAGE_PHASES

ITEM_TYPES = frozenset({"user_message", "assistant_message", "reasoning", "tool_call", "tool_result"})
CHANNELS = frozenset(ASSISTANT_MESSAGE_PHASES)
USAGE_FIELDS = ("input_tokens", "output_tokens", "total_tokens", "cached_input_tokens",
                "reasoning_output_tokens", "elapsed_ms", "first_token_ms", "decode_ms")


def item_id(step_id: str, output_index: int) -> str:
    return hashlib.sha256(f"{step_id}:{output_index}".encode("ascii")).hexdigest()[:32]


def _number(value):
    return value if type(value) is int and 0 <= value <= 2**53 - 1 else None


def _detail(value, *keys):
    for key in keys:
        value = value.get(key) if isinstance(value, Mapping) else None
    return _number(value)


def usage_fact(step_id: str, *, kind: str, usage, unknown: bool, timings, approval_id: str | None = None) -> dict:
    normalized = usage if isinstance(usage, Mapping) else {}
    raw = normalized.get("provider_usage")
    input_tokens = _number(normalized.get("input_tokens"))
    output_tokens = _number(normalized.get("output_tokens"))
    # The normalizer may have synthesized total_tokens; a provider boolean is
    # not a token count and must not survive indirectly through that synthesis.
    total_tokens = _detail(raw, "total_tokens")
    if total_tokens is None and input_tokens is not None and output_tokens is not None:
        total_tokens = _number(input_tokens + output_tokens)
    cached = _detail(raw, "input_tokens_details", "cached_tokens")
    if cached is None:
        cached = _detail(raw, "prompt_tokens_details", "cached_tokens")
    if cached is None:
        cached = _detail(raw, "prompt_cache_hit_tokens")
    if input_tokens is not None and cached is not None and cached > input_tokens:
        cached = None
    reasoning = _detail(raw, "output_tokens_details", "reasoning_tokens")
    if reasoning is None:
        reasoning = _detail(raw, "completion_tokens_details", "reasoning_tokens")
    if output_tokens is not None and reasoning is not None and reasoning > output_tokens:
        reasoning = None
    counters = (input_tokens, output_tokens, total_tokens, cached, reasoning)
    status = "reported" if any(value is not None for value in counters) else ("unknown" if unknown else "unreported")
    if not isinstance(timings, dict):
        timings = {}
    elapsed = _number(timings.get("elapsed_ms"))

    def measured_ms(field):
        value = _number(timings.get(field))
        return value if value is not None and elapsed is not None and value <= elapsed else None

    # First protocol item is not necessarily visible text. Never infer it or
    # decode time from the other durations; old v1 null fields stay readable.
    durations = (elapsed, measured_ms("first_token_ms"), measured_ms("decode_ms"))
    return {"step_id": step_id, "kind": kind, "status": status,
            **({"approval_id": approval_id} if approval_id is not None else {}),
            **dict(zip(USAGE_FIELDS, (*counters, *durations), strict=True))}


def valid_ledger_event(kind: str, value: dict) -> bool:
    from .contracts import valid_object_id

    if not valid_object_id(value.get("turn_id")) or not valid_object_id(value.get("turn_epoch")):
        return False
    common = {"turn_id", "turn_epoch"}
    if kind == "model.usage":
        is_review = value.get("kind") == "approval_review"
        if (value.keys() != common | {"step_id", "kind", "status", *USAGE_FIELDS} | ({"approval_id"} if is_review else set())
                or (is_review and not valid_object_id(value["approval_id"]))
                or not valid_object_id(value["step_id"]) or value["kind"] not in ("model", "compaction", "approval_review")
                or value["status"] not in ("reported", "unreported", "unknown")
                or any(value[key] is not None and _number(value[key]) is None for key in USAGE_FIELDS)):
            return False
        return (value["status"] == "reported") == any(value[key] is not None for key in USAGE_FIELDS[:5])
    if kind == "context.state":
        required = {"input_limit_tokens", "output_reserve_tokens", "soft_limit_tokens"}
        optional_counts = {"window_tokens", "input_tokens", "media_tokens"}
        source = {"source", "window_source"}
        legacy = common | required | optional_counts | source
        if value.keys() == legacy | {"conversation_window_tokens", "channel_window_tokens", "channel_window_source"}:
            required.add("conversation_window_tokens")
            if value["channel_window_tokens"] is not None:
                required.add("channel_window_tokens")
            source.add("channel_window_source")
        elif value.keys() != legacy:
            return False
        return (all(_number(value[key]) is not None and value[key] > 0 for key in required)
                and all(value[key] is None or _number(value[key]) is not None for key in optional_counts)
                and all(type(value[key]) is str and 0 < len(value[key]) <= 120 for key in source))
    if kind == "compaction.state":
        fields = common | {"state", "before_tokens"}
        if not fields <= value.keys() or _number(value["before_tokens"]) is None:
            return False
        if value["state"] == "started":
            return value.keys() == fields
        if value["state"] == "completed":
            return (value.keys() == fields | {"after_tokens", "checkpoint_id"}
                    and _number(value["after_tokens"]) is not None and valid_object_id(value["checkpoint_id"]))
        return (value["state"] == "failed" and value.keys() == fields | {"code"}
                and type(value["code"]) is str and 0 < len(value["code"]) <= 160 and value["code"].isascii())
    fields = common | {"item_id", "item_type"}
    if (not fields <= value.keys() or not valid_object_id(value["item_id"])
            or value["item_type"] not in ITEM_TYPES
            or ("channel" in value and (value["channel"] not in CHANNELS or value["item_type"] != "assistant_message"))
            or ("text" in value and (type(value["text"]) is not str or len(value["text"].encode()) > 128 * 1024))
            or ("attachment_ids" in value and (value["item_type"] != "user_message"
                or type(value["attachment_ids"]) is not list or len(value["attachment_ids"]) > 4
                or any(not valid_object_id(uid) for uid in value["attachment_ids"])))):
        return False
    if "descriptor_ref" in value and (value["item_type"] not in {"tool_call", "tool_result"}
            or type(value["descriptor_ref"]) is not str or not 1 <= len(value["descriptor_ref"]) <= 256):
        return False
    if "call_id" in value and (value["item_type"] not in {"tool_call", "tool_result"}
            or not valid_object_id(value["call_id"])):
        return False
    if kind == "item.started":
        return value.keys() <= fields | {"channel", "descriptor_ref", "call_id"}
    if kind == "item.completed":
        if ("part_index" in value or "complete" in value) and (
            type(value.get("part_index")) is not int or not 0 <= value["part_index"] < 1024
            or type(value.get("complete")) is not bool or "text" not in value
        ):
            return False
        if "status" in value and (value["item_type"] != "tool_result"
                or value["status"] not in ("completed", "denied", "failed", "unknown", "approval_feedback_pending")):
            return False
        return value.keys() <= fields | {"channel", "text", "attachment_ids", "descriptor_ref", "call_id",
                                         "status", "part_index", "complete"}
    return False
