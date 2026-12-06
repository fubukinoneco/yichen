import pytest
from pydantic import ValidationError

from core.beichen_hub.contracts import (
    AssistantMessageItem,
    ConfirmationRequestItem,
    InputRequestItem,
    ModelNextAction,
    ModelOutput,
    StatusMessageItem,
    ToolCallItem,
    new_invocation_id,
)


def output(items, action: ModelNextAction) -> ModelOutput:
    return ModelOutput(
        invocation_id=new_invocation_id(),
        items=items,
        next_action=action,
    )


def test_dialogue_and_multiple_tool_calls_keep_declared_order() -> None:
    value = output(
        [
            AssistantMessageItem(content="我先检查。"),
            ToolCallItem(tool_name="read_file", arguments={"path": "a.py"}),
            StatusMessageItem(content="随后运行测试。"),
            ToolCallItem(tool_name="run_tests", arguments={"target": "tests"}),
        ],
        ModelNextAction.EXECUTE_TOOLS,
    )

    assert [item.kind for item in value.items] == [
        "assistant_message",
        "tool_call",
        "status_message",
        "tool_call",
    ]
    restored = ModelOutput.model_validate(value.model_dump(mode="json"))
    assert [item.kind for item in restored.items] == [
        item.kind for item in value.items
    ]


def test_pure_dialogue_and_pure_tool_output_are_valid() -> None:
    assert output(
        [AssistantMessageItem(content="完成。")],
        ModelNextAction.FINAL,
    ).next_action == ModelNextAction.FINAL
    assert output(
        [ToolCallItem(tool_name="health_check")],
        ModelNextAction.EXECUTE_TOOLS,
    ).next_action == ModelNextAction.EXECUTE_TOOLS


def test_input_and_confirmation_requests_are_distinct() -> None:
    input_value = output(
        [
            AssistantMessageItem(content="还缺少目标路径。"),
            InputRequestItem(prompt="请提供目标路径。"),
        ],
        ModelNextAction.WAIT_FOR_INPUT,
    )
    confirmation_value = output(
        [
            ConfirmationRequestItem(
                prompt="是否继续？",
                subject="修改渠道密钥",
            )
        ],
        ModelNextAction.WAIT_FOR_CONFIRMATION,
    )
    assert input_value.items[-1].kind == "input_request"
    assert confirmation_value.items[-1].kind == "confirmation_request"


@pytest.mark.parametrize(
    ("items", "action"),
    [
        (
            [ToolCallItem(tool_name="read_file")],
            ModelNextAction.FINAL,
        ),
        (
            [InputRequestItem(prompt="补充信息"), AssistantMessageItem(content="x")],
            ModelNextAction.WAIT_FOR_INPUT,
        ),
        (
            [
                ToolCallItem(tool_name="read_file"),
                ConfirmationRequestItem(prompt="确认", subject="读取"),
            ],
            ModelNextAction.WAIT_FOR_CONFIRMATION,
        ),
        (
            [
                InputRequestItem(prompt="输入"),
                ConfirmationRequestItem(prompt="确认", subject="操作"),
            ],
            ModelNextAction.WAIT_FOR_INPUT,
        ),
    ],
)
def test_invalid_output_combinations_are_rejected(items, action) -> None:
    with pytest.raises(ValidationError):
        output(items, action)


def test_tool_arguments_must_be_json_serializable() -> None:
    with pytest.raises(ValidationError, match="JSON serializable"):
        ToolCallItem(tool_name="bad", arguments={"value": object()})


def test_tool_call_ids_must_be_unique() -> None:
    first = ToolCallItem(tool_name="one")
    with pytest.raises(ValidationError, match="unique"):
        output(
            [
                first,
                ToolCallItem(
                    tool_call_id=first.tool_call_id,
                    tool_name="two",
                ),
            ],
            ModelNextAction.EXECUTE_TOOLS,
        )
