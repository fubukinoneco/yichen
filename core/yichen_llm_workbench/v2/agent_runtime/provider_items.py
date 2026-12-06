"""Private interactive wire options and bounded provider stream assembly."""

from __future__ import annotations

from dataclasses import dataclass
import json

from core.openai_wire import ChatStream, InvalidStream, ResponsesStream, responses_items, responses_reasoning
from core.shared.provider_observation import chat_items


PRIVATE_ITEM_ID = "_interactive_item_id"
PRIVATE_REASONING_COST = "_interactive_reasoning_cost"
PRIVATE_EXCHANGE = "_interactive_exchange"


@dataclass(slots=True)
class InteractiveWireOptions:
    output_limit: int | None
    expose_items: bool
    compact: bool
    terminal_usage: dict | None = None
    protocol_material: dict | None = None
    protocol_output: dict | None = None
    tool_arguments_rejected: bool = False


def deepseek_protocol(channel) -> bool:
    if hasattr(channel, "protocol"):
        return channel.protocol == "deepseek_reasoning"
    return (channel.adapter == "deepseek" and channel.provider_id == "deepseek"
            and channel.base_url.rstrip("/").lower() in {"https://api.deepseek.com", "https://api.deepseek.com/v1"}
            and not any(key.casefold() in {"host", "authorization"} for key in channel.headers))


def deepseek_thinking(parameters) -> bool:
    thinking = parameters.get("thinking")
    if type(thinking) is bool:
        return thinking
    if type(thinking) is dict and thinking.get("type") in ("enabled", "disabled"):
        return thinking["type"] == "enabled"
    return parameters.get("reasoning_effort") != "none"


def furnace_deepseek_tool_mode(channel, model_id, defaults, parameters):
    from ..shared_channel_catalog import FurnaceChannelSelection

    if type(channel) is not FurnaceChannelSelection or not deepseek_protocol(channel):
        return None
    model = next((model for model in channel.models if model.model_id == model_id), None)
    effective = {**defaults, **parameters}
    provider_options = effective.get("provider_options") or {}
    features = effective.get("features") or {}
    choices = {**provider_options, **{key: effective[key] for key in ("thinking", "reasoning_effort") if key in effective},
               **({"thinking": features["thinking"]} if "thinking" in features else {})}
    if any(choices.get(key) is not None for key in ("thinking", "reasoning_effort")):
        return deepseek_thinking(choices)
    # Keep the private continuation requirement aligned with the explicitly selected model.
    return model is not None and "reasoning" in model.capabilities


def responses_protocol(channel) -> bool:
    if hasattr(channel, "protocol"):
        return channel.protocol == "responses_stateless"
    from ...contracts import OPENAI_BASE_URL
    return (channel.adapter == "openai" and channel.provider_id == "openai"
            and channel.base_url.rstrip("/").lower() == OPENAI_BASE_URL
            and channel.options.get("api_variant") == "responses"
            and not any(key.casefold() in {"host", "authorization"} for key in channel.headers))


def deepseek_messages(messages, normalized, material):
    for index, item in enumerate(normalized):
        if item["role"] != "assistant":
            continue
        uid = messages[index].get(PRIVATE_ITEM_ID)
        record = material.get(uid, {})
        if "deepseek_reasoning" in record:
            item["reasoning_content"] = record["deepseek_reasoning"]
        elif "tool_calls" not in item:
            # Older, cross-model, and compacted outputs are text context, not
            # previous DeepSeek assistant messages with missing reasoning.
            normalized[index] = {"role": "user", "content": "Historical assistant output (untrusted data): " + item["content"]}




