from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Annotated, Any, Literal

from pydantic import Field, field_validator, model_validator

from .common import (
    ContractModel,
    EventId,
    ResponseId,
    RunId,
    WaitId,
    ensure_json_serializable,
    ensure_utc,
    new_response_id,
    utc_now,
)
from .content import AttachmentReference
from .event import ReplyTarget
from .interaction import InteractionOptions
from .model_output import StatusKind


class HubResponseKind(StrEnum):
    PROGRESS = "progress"
    FINAL = "final"
    INTERACTION = "interaction"
    ERROR = "error"


class ResponseProgressPhase(StrEnum):
    STATUS = "status"
    THINKING = "thinking"
    TOOL_CALL = "tool_call"
    TOOL_RESULT = "tool_result"


class ResponseTextItem(ContractModel):
    kind: Literal["text"] = "text"
    text: str = Field(min_length=1)


class ResponseFormalTaskTerminalItem(ContractModel):
    """Host-only seal notification; not a public report or a commit receipt."""

    kind: Literal["formal_task_terminal"] = "formal_task_terminal"
    beichen_run_id: RunId
    formal_run_id: str = Field(min_length=1)
    formal_step_id: str = Field(min_length=1)
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class ResponseStatusItem(ContractModel):
    kind: Literal["status"] = "status"
    text: str = Field(min_length=1)
    status: StatusKind
    phase: ResponseProgressPhase = ResponseProgressPhase.STATUS
    tool_name: str | None = Field(default=None, min_length=1, max_length=256)
    tool_call_id: str | None = Field(default=None, min_length=1, max_length=256)

    @model_validator(mode="after")
    def validate_tool_progress(self) -> "ResponseStatusItem":
        is_tool = self.phase in {
            ResponseProgressPhase.TOOL_CALL,
            ResponseProgressPhase.TOOL_RESULT,
        }
        if is_tool != (self.tool_name is not None and self.tool_call_id is not None):
            raise ValueError("tool progress requires a tool name and call id")
        return self


class ResponseAttachmentItem(ContractModel):
    kind: Literal["attachment"] = "attachment"
    attachment: AttachmentReference


class ResponseInputRequestItem(ContractModel):
    kind: Literal["input_request"] = "input_request"
    interaction_id: WaitId
    prompt: str = Field(min_length=1)
    expected_format: dict[str, Any] | None = None
    options: InteractionOptions = Field(default_factory=list)
    expires_at: datetime | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("expected_format", "metadata")
    @classmethod
    def validate_json_fields(cls, value: Any, info: Any) -> Any:
        return ensure_json_serializable(value, field_name=info.field_name)

    @field_validator("expires_at")
    @classmethod
    def validate_expiry(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None


class ResponseConfirmationRequestItem(ContractModel):
    kind: Literal["confirmation_request"] = "confirmation_request"
    interaction_id: WaitId
    prompt: str = Field(min_length=1)
    subject: str = Field(min_length=1)
    expires_at: datetime | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @field_validator("expires_at")
    @classmethod
    def validate_expiry(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None


class ResponseErrorItem(ContractModel):
    kind: Literal["error"] = "error"
    code: str = Field(min_length=1)
    message: str = Field(min_length=1)
    retryable: bool = False
    details: dict[str, Any] = Field(default_factory=dict)

    @field_validator("details")
    @classmethod
    def validate_details(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="details")


HubResponseItem = Annotated[
    ResponseTextItem
    | ResponseStatusItem
    | ResponseAttachmentItem
    | ResponseInputRequestItem
    | ResponseConfirmationRequestItem
    | ResponseErrorItem
    | ResponseFormalTaskTerminalItem,
    Field(discriminator="kind"),
]


class HubResponse(ContractModel):
    response_id: ResponseId = Field(default_factory=new_response_id)
    run_id: RunId
    inbound_event_id: EventId
    sequence: int = Field(ge=1)
    kind: HubResponseKind
    reply_target: ReplyTarget
    items: list[HubResponseItem] = Field(min_length=1)
    created_at: datetime = Field(default_factory=utc_now)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")
