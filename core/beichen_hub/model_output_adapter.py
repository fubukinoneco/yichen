from __future__ import annotations

from core.llm_core import (
    ChatOutput,
    Operation,
    ReasoningOutputItem,
    TextOutputItem,
    ToolCallOutputItem,
)

from .contracts import (
    AssistantMessageItem,
    AssistantMessagePresentation,
    InvocationUsage,
    LLMInvocationOutcome,
    LLMInvocationResult,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    ToolCallItem,
)
from .contracts.model_output import ModelOutputItem
from .errors import HUB_LLM_OUTPUT_INVALID, HubRuntimeError


def adapt_chat_invocation(result: LLMInvocationResult) -> ModelOutput:
    terminal = result.terminal_event
    if result.outcome != LLMInvocationOutcome.COMPLETED:
        raise HubRuntimeError(
            HUB_LLM_OUTPUT_INVALID,
            "A failed LLM invocation cannot be adapted as model output.",
        )
    if terminal.operation != Operation.CHAT:
        raise HubRuntimeError(
            HUB_LLM_OUTPUT_INVALID,
            "Only chat invocation results can be adapted as model output.",
        )

    data = terminal.data
    canonical = {
        key: data[key]
        for key in (
            "items",
            "finish_reason",
            "provider_response_id",
            "status",
            "provider_metadata",
        )
        if key in data
    }
    try:
        output = ChatOutput.model_validate(canonical)
    except Exception as exc:
        raise HubRuntimeError(
            HUB_LLM_OUTPUT_INVALID,
            "The completed chat result did not match the expected output schema.",
        ) from exc

    has_tools = any(
        isinstance(item, ToolCallOutputItem) for item in output.items
    )
    items: list[ModelOutputItem] = []
    reasoning_parts: list[str] = []
    for item in output.items:
        if isinstance(item, TextOutputItem):
            if not item.text:
                continue
            items.append(
                AssistantMessageItem(
                    content=item.text,
                    visibility=OutputVisibility.PUBLIC,
                    presentation=AssistantMessagePresentation.FINAL,
                )
            )
        elif isinstance(item, ReasoningOutputItem):
            if item.text:
                reasoning_parts.append(item.text)
        elif isinstance(item, ToolCallOutputItem):
            call = item.tool_call
            items.append(
                ToolCallItem(
                    provider_call_id=call.call_id,
                    provider_item_id=call.provider_item_id,
                    tool_name=call.name,
                    arguments=call.arguments,
                    provider_metadata=call.metadata,
                )
            )

    if not items:
        raise HubRuntimeError(
            HUB_LLM_OUTPUT_INVALID,
            "The completed chat result contained no actionable output.",
        )

    provider_metadata = dict(output.provider_metadata)
    if output.provider_response_id is not None:
        provider_metadata["provider_response_id"] = output.provider_response_id
    if output.status is not None:
        provider_metadata["provider_status"] = output.status
    usage = (
        InvocationUsage(
            input_tokens=terminal.usage.input_tokens,
            output_tokens=terminal.usage.output_tokens,
            total_tokens=terminal.usage.total_tokens,
        )
        if terminal.usage is not None
        else None
    )
    return ModelOutput(
        invocation_id=result.invocation_id,
        items=items,
        next_action=(
            ModelNextAction.EXECUTE_TOOLS
            if has_tools
            else ModelNextAction.FINAL
        ),
        provider_finish_reason=output.finish_reason,
        reasoning="".join(reasoning_parts) or None,
        usage=usage,
        provider_metadata=provider_metadata,
    )
