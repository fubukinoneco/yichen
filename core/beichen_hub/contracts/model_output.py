from __future__ import annotations

from enum import StrEnum
from typing import Annotated, Any, Literal

from pydantic import Field, field_validator, model_validator

from .interaction import InteractionOptions

from .common import (
    ContractModel,
    InvocationId,
    ToolCallId,
    WaitId,
    ensure_json_serializable,
    new_tool_call_id,
    new_wait_id,
)


class OutputVisibility(StrEnum):
    PUBLIC = "public"
    INTERNAL = "internal"


class AssistantMessagePresentation(StrEnum):
    FINAL = "final"
    PROGRESS_CANDIDATE = "progress_candidate"


class StatusKind(StrEnum):
    PROGRESS = "progress"
    NOTICE = "notice"
    SUCCESS = "success"
    WARNING = "warning"
    ERROR = "error"


class ModelNextAction(StrEnum):
    FINAL = "final"
    EXECUTE_TOOLS = "execute_tools"
    WAIT_FOR_INPUT = "wait_for_input"
    WAIT_FOR_CONFIRMATION = "wait_for_confirmation"


class AssistantMessageItem(ContractModel):
    kind: Literal["assistant_message"] = "assistant_message"
    content: str = Field(min_length=1)
    visibility: OutputVisibility = OutputVisibility.PUBLIC
    presentation: AssistantMessagePresentation = AssistantMessagePresentation.FINAL

    @model_validator(mode="after")
    def validate_presentation(self) -> "AssistantMessageItem":
        if (
            self.presentation == AssistantMessagePresentation.PROGRESS_CANDIDATE
            and self.visibility != OutputVisibility.INTERNAL
        ):
            raise ValueError("progress candidate assistant message must be internal")
        return self


class StatusMessageItem(ContractModel):
    kind: Literal["status_message"] = "status_message"
    content: str = Field(min_length=1)
    visibility: OutputVisibility = OutputVisibility.INTERNAL
    status: StatusKind = StatusKind.PROGRESS


class ToolCallItem(ContractModel):
    kind: Literal["tool_call"] = "tool_call"
    tool_call_id: ToolCallId = Field(default_factory=new_tool_call_id)
    provider_call_id: str | None = None
    provider_item_id: str | None = None
    tool_name: str = Field(min_length=1)
    arguments: dict[str, Any] = Field(default_factory=dict)
    provider_metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("arguments", "provider_metadata")
    @classmethod
    def validate_json_fields(
        cls,
        value: dict[str, Any],
        info: Any,
    ) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name=info.field_name)


class InputRequestItem(ContractModel):
    kind: Literal["input_request"] = "input_request"
    interaction_id: WaitId = Field(default_factory=new_wait_id)
    prompt: str = Field(min_length=1)
    expected_format: dict[str, Any] | None = None
    options: InteractionOptions = Field(default_factory=list)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("expected_format", "metadata")
    @classmethod
    def validate_json_fields(cls, value: Any, info: Any) -> Any:
        return ensure_json_serializable(value, field_name=info.field_name)


class ConfirmationRequestItem(ContractModel):
    kind: Literal["confirmation_request"] = "confirmation_request"
    interaction_id: WaitId = Field(default_factory=new_wait_id)
    prompt: str = Field(min_length=1)
    subject: str = Field(min_length=1)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


ModelOutputItem = Annotated[
    AssistantMessageItem
    | StatusMessageItem
    | ToolCallItem
    | InputRequestItem
    | ConfirmationRequestItem,
    Field(discriminator="kind"),
]


class InvocationUsage(ContractModel):
    input_tokens: int | None = Field(default=None, ge=0)
    output_tokens: int | None = Field(default=None, ge=0)
    total_tokens: int | None = Field(default=None, ge=0)


class ModelOutput(ContractModel):
    invocation_id: InvocationId
    items: list[ModelOutputItem] = Field(min_length=1)
    next_action: ModelNextAction
    provider_finish_reason: str | None = None
    reasoning: str | None = None
    usage: InvocationUsage | None = None
    provider_metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("provider_metadata")
    @classmethod
    def validate_provider_metadata(
        cls,
        value: dict[str, Any],
    ) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="provider_metadata")

    @model_validator(mode="after")
    def validate_action(self) -> "ModelOutput":
        tool_calls = [
            item for item in self.items if isinstance(item, ToolCallItem)
        ]
        tool_call_ids = [item.tool_call_id for item in tool_calls]
        if len(tool_call_ids) != len(set(tool_call_ids)):
            raise ValueError("tool call IDs must be unique within model output")
        provider_call_ids = [
            item.provider_call_id
            for item in tool_calls
            if item.provider_call_id is not None
        ]
        if len(provider_call_ids) != len(set(provider_call_ids)):
            raise ValueError("provider tool call IDs must be unique")
        input_requests = [
            item for item in self.items if isinstance(item, InputRequestItem)
        ]
        confirmations = [
            item for item in self.items if isinstance(item, ConfirmationRequestItem)
        ]

        if len(input_requests) > 1 or len(confirmations) > 1:
            raise ValueError("only one pending interaction may be requested")
        if input_requests and confirmations:
            raise ValueError("input and confirmation requests cannot be combined")
        if (input_requests or confirmations) and tool_calls:
            raise ValueError("pending interaction requests cannot include tool calls")
        if input_requests and self.items[-1] is not input_requests[0]:
            raise ValueError("input request must be the final output item")
        if confirmations and self.items[-1] is not confirmations[0]:
            raise ValueError("confirmation request must be the final output item")

        if tool_calls:
            expected = ModelNextAction.EXECUTE_TOOLS
        elif input_requests:
            expected = ModelNextAction.WAIT_FOR_INPUT
        elif confirmations:
            expected = ModelNextAction.WAIT_FOR_CONFIRMATION
        else:
            expected = ModelNextAction.FINAL
        if self.next_action != expected:
            raise ValueError(
                f"next_action must be {expected.value} for the supplied output items"
            )
        return self
