from datetime import datetime, timezone

import pytest

from core.beichen_hub import (
    AssistantMessageItem,
    AssistantMessagePresentation,
    HubRuntimeError,
    LLMInvocationOutcome,
    LLMInvocationResult,
    ModelNextAction,
    OutputVisibility,
    ToolCallItem,
    adapt_chat_invocation,
    project_model_output,
)
from core.beichen_hub.contracts import new_event_id, new_invocation_id, new_run_id
from core.llm_core import (
    ChatOutput,
    ErrorInfo,
    EventType,
    LLMEvent,
    LLMRoute,
    Operation,
    ReasoningOutputItem,
    TextOutputItem,
    TimingInfo,
    ToolCall,
    ToolCallOutputItem,
    UsageInfo,
)


def invocation_result(
    output: ChatOutput,
    *,
    outcome: LLMInvocationOutcome = LLMInvocationOutcome.COMPLETED,
) -> LLMInvocationResult:
    now = datetime.now(timezone.utc)
    event = LLMEvent(
        event_type=(
            EventType.TASK_COMPLETED
            if outcome == LLMInvocationOutcome.COMPLETED
            else EventType.TASK_FAILED
        ),
        task_id="task-1",
        request_id="request-1",
        trace_id="trace",
        route=LLMRoute(channel_id="channel", model_id="model"),
        operation=Operation.CHAT,
        sequence=2,
        attempt=1,
        data=output.to_event_data(),
        usage=UsageInfo(input_tokens=3, output_tokens=5, total_tokens=8),
        timing=TimingInfo(
            submitted_at=now,
            started_at=now,
            completed_at=now,
        ),
        error=(
            ErrorInfo(code="REMOTE-001", module="REMOTE", message="failed")
            if outcome == LLMInvocationOutcome.FAILED
            else None
        ),
    )
    return LLMInvocationResult(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        llm_task_id=event.task_id,
        request_id=event.request_id,
        outcome=outcome,
        terminal_event=event,
        events=[event],
    )


def test_pure_text_defaults_to_public_final_message() -> None:
    result = invocation_result(
        ChatOutput(
            items=[
                ReasoningOutputItem(text="private reasoning"),
                TextOutputItem(text="final answer"),
            ],
            finish_reason="stop",
        )
    )
    output = adapt_chat_invocation(result)

    message = output.items[0]
    assert isinstance(message, AssistantMessageItem)
    assert message.visibility == OutputVisibility.PUBLIC
    assert message.presentation == AssistantMessagePresentation.FINAL
    assert output.next_action == ModelNextAction.FINAL
    assert output.reasoning == "private reasoning"
    assert output.usage is not None
    assert output.usage.total_tokens == 8


def test_self_summary_wording_does_not_create_a_private_output_channel() -> None:
    summary = "Internal self-summary: task complete, route_id=synthetic-route."
    output = adapt_chat_invocation(
        invocation_result(ChatOutput(items=[TextOutputItem(text=summary)]))
    )
    message = output.items[0]
    assert isinstance(message, AssistantMessageItem)
    assert message.content == summary
    assert message.visibility == OutputVisibility.PUBLIC
    assert output.next_action == ModelNextAction.FINAL


def test_mixed_text_and_tools_keeps_text_public_without_ending_run() -> None:
    result = invocation_result(
        ChatOutput(
            items=[
                TextOutputItem(text="I will inspect the file."),
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id="provider-call-1",
                        provider_item_id="provider-item-1",
                        name="read_file",
                        arguments={"path": "a.py"},
                        metadata={"provider": "test"},
                    )
                ),
            ],
        )
    )
    output = adapt_chat_invocation(result)

    message = output.items[0]
    tool = output.items[1]
    assert isinstance(message, AssistantMessageItem)
    assert message.visibility == OutputVisibility.PUBLIC
    assert (
        message.presentation
        == AssistantMessagePresentation.FINAL
    )
    assert isinstance(tool, ToolCallItem)
    assert tool.provider_call_id == "provider-call-1"
    assert tool.provider_item_id == "provider-item-1"
    assert tool.provider_metadata == {"provider": "test"}
    assert output.next_action == ModelNextAction.EXECUTE_TOOLS

    assert (
        project_model_output(
            output,
            run_id=result.run_id,
            inbound_event_id=new_event_id(),
            reply_target=None,
            sequence=1,
        )
        is None
    )


def test_multiple_tool_calls_preserve_provider_order() -> None:
    result = invocation_result(
        ChatOutput(
            items=[
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id="call-1",
                        name="first",
                    )
                ),
                ToolCallOutputItem(
                    tool_call=ToolCall(
                        call_id="call-2",
                        name="second",
                    )
                ),
            ],
        )
    )
    output = adapt_chat_invocation(result)
    tools = [item for item in output.items if isinstance(item, ToolCallItem)]
    assert [item.tool_name for item in tools] == ["first", "second"]


def test_failed_invocation_is_not_adapted_as_model_output() -> None:
    result = invocation_result(
        ChatOutput(items=[TextOutputItem(text="ignored")]),
        outcome=LLMInvocationOutcome.FAILED,
    )
    with pytest.raises(HubRuntimeError) as captured:
        adapt_chat_invocation(result)
    assert captured.value.code == "HUB-LLM-OUTPUT-INVALID"
