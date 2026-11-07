from core.beichen_hub.contracts import (
    AssistantMessageItem,
    ConfirmationRequestItem,
    HubResponseKind,
    InputRequestItem,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    ReplyTarget,
    StatusKind,
    StatusMessageItem,
    ToolCallItem,
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.response_projector import (
    has_internal_final_message,
    project_model_output,
)


def target() -> ReplyTarget:
    return ReplyTarget(
        adapter="napcat",
        instance_id="bot-1",
        address={"group_id": 100},
    )


def output(items, action: ModelNextAction) -> ModelOutput:
    return ModelOutput(
        invocation_id=new_invocation_id(),
        items=items,
        next_action=action,
    )


def project(value: ModelOutput, *, reply_target=target()):
    return project_model_output(
        value,
        run_id=new_run_id(),
        inbound_event_id=new_event_id(),
        reply_target=reply_target,
        sequence=1,
    )


def test_tool_calls_and_internal_status_never_leave_hub() -> None:
    assert project(
        output(
            [
                StatusMessageItem(content="reading"),
                ToolCallItem(tool_name="read_file"),
            ],
            ModelNextAction.EXECUTE_TOOLS,
        )
    ) is None


def test_public_items_keep_order_while_tools_are_removed() -> None:
    response = project(
        output(
            [
                AssistantMessageItem(content="I will inspect."),
                ToolCallItem(tool_name="read_file"),
                StatusMessageItem(
                    content="Inspection started.",
                    visibility=OutputVisibility.PUBLIC,
                    status=StatusKind.NOTICE,
                ),
            ],
            ModelNextAction.EXECUTE_TOOLS,
        )
    )
    assert response is not None
    assert response.kind == HubResponseKind.PROGRESS
    assert [item.kind for item in response.items] == ["text", "status"]


def test_wait_requests_become_interaction_responses() -> None:
    input_request = InputRequestItem(prompt="Provide a path.")
    response = project(
        output(
            [
                AssistantMessageItem(content="More information is required."),
                input_request,
            ],
            ModelNextAction.WAIT_FOR_INPUT,
        )
    )
    assert response is not None
    assert response.kind == HubResponseKind.INTERACTION
    assert response.items[-1].kind == "input_request"
    assert response.items[-1].interaction_id == input_request.interaction_id

    confirmation = ConfirmationRequestItem(
        prompt="Continue?",
        subject="Modify configuration",
    )
    response = project(
        output(
            [confirmation],
            ModelNextAction.WAIT_FOR_CONFIRMATION,
        )
    )
    assert response is not None
    assert response.items[0].kind == "confirmation_request"


def test_final_output_maps_to_final_and_raw_input_is_not_involved() -> None:
    response = project(
        output(
            [AssistantMessageItem(content="done")],
            ModelNextAction.FINAL,
        )
    )
    assert response is not None
    assert response.kind == HubResponseKind.FINAL
    dumped = response.model_dump(mode="json")
    assert "raw_payload" not in dumped
    assert "tool_call" not in str(dumped)


def test_missing_reply_target_prevents_external_response() -> None:
    assert project(
        output(
            [AssistantMessageItem(content="internal destination")],
            ModelNextAction.FINAL,
        ),
        reply_target=None,
    ) is None


def test_internal_final_is_recognized_without_becoming_a_response() -> None:
    internal = output(
        [
            AssistantMessageItem(
                content="任务完成；未对外通知。",
                visibility=OutputVisibility.INTERNAL,
            )
        ],
        ModelNextAction.FINAL,
    )
    assert has_internal_final_message(internal)
    assert project(internal) is None

    status_only = output(
        [StatusMessageItem(content="internal status")],
        ModelNextAction.FINAL,
    )
    assert not has_internal_final_message(status_only)
    whitespace = output(
        [
            AssistantMessageItem(
                content=" \n ",
                visibility=OutputVisibility.INTERNAL,
            )
        ],
        ModelNextAction.FINAL,
    )
    assert not has_internal_final_message(whitespace)
