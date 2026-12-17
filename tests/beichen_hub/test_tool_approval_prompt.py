from types import SimpleNamespace

import pytest

from core.beichen_hub.agent.runner import _tool_confirmation_prompt
from core.beichen_hub.contracts import ToolCallItem
from core.llm_core import ChatMessage, ContentPart, ToolCall

from .runtime_factories import message_event


@pytest.mark.parametrize("speech", ["我先替你整理一下，确认后就继续。", "Let me tidy that up for you.", "Je vais organiser ces fichiers pour vous."])
def test_confirmation_reuses_only_public_speech_for_exact_call(speech):
    call = ToolCallItem(tool_name="test_tool", provider_call_id="current", arguments={})
    session = SimpleNamespace(transcript=[
        ChatMessage(role="assistant", content=[ContentPart(type="text", text="old explanation")],
                    tool_calls=[ToolCall(call_id="old", name="test_tool", arguments={})]),
        ChatMessage(role="assistant", content=[ContentPart(type="text", text=speech)],
                    tool_calls=[ToolCall(call_id="current", name="test_tool", arguments={})]),
    ])
    assert _tool_confirmation_prompt(session, call, message_event("prompt"), subject="Write sample file") == speech


@pytest.mark.parametrize("text,expected", [
    ("请整理文件", "接下来这一步是：Write sample file。需要你确认后才能执行，是否继续？"),
    ("Please organize the files", "The next action is: Write sample file. It needs your confirmation before it can run. Continue?"),
])
def test_missing_speech_does_not_reuse_previous_turn(text, expected):
    call = ToolCallItem(tool_name="test_tool", provider_call_id="current", arguments={})
    session = SimpleNamespace(transcript=[
        ChatMessage(role="assistant", content=[ContentPart(type="text", text="stale private-looking instruction")],
                    tool_calls=[ToolCall(call_id="old", name="test_tool", arguments={})]),
        ChatMessage(role="assistant", content=[],
                    tool_calls=[ToolCall(call_id="current", name="test_tool", arguments={})]),
    ])
    assert _tool_confirmation_prompt(session, call, message_event("prompt", text=text), subject="Write sample file") == expected
