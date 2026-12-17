from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Annotated, Any, Literal

from pydantic import Field, StringConstraints, field_validator, model_validator

from .common import (
    ContractModel,
    EventId,
    RunId,
    ScheduleId,
    WaitId,
    ensure_json_serializable,
    ensure_utc,
    new_event_id,
    utc_now,
)
from .content import ContentPart
from .interaction import InteractionDecisionFeedback, InteractionReplyText
from .run import InteractionKind


DeduplicationKey = Annotated[
    str,
    StringConstraints(strip_whitespace=True, min_length=1, max_length=512),
]


class EventType(StrEnum):
    MESSAGE = "message"
    SCHEDULED_TASK_TRIGGER = "scheduled_task_trigger"
    SYSTEM_EVENT = "system_event"
    INTERACTION_RESPONSE = "interaction_response"


class ActorKind(StrEnum):
    USER = "user"
    SYSTEM = "system"
    SERVICE = "service"


class SessionScope(StrEnum):
    DIRECT = "direct"
    GROUP = "group"
    CHANNEL = "channel"
    THREAD = "thread"
    TASK = "task"
    SYSTEM = "system"
    INTERNAL = "internal"


class ControlMode(StrEnum):
    WORKSPACE = "workspace"
    PROJECT = "project"
    FULL_SYSTEM = "full_system"


class InteractionDecision(StrEnum):
    ACCEPTED = "accepted"
    REJECTED = "rejected"
    CANCELLED = "cancelled"


class SourceContext(ContractModel):
    adapter: str = Field(min_length=1)
    instance_id: str = Field(min_length=1)
    module_id: str | None = None
    external_event_id: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class ActorReference(ContractModel):
    kind: ActorKind
    external_id: str = Field(min_length=1)
    display_name: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class SessionContext(ContractModel):
    session_id: str = Field(min_length=1)
    scope: SessionScope
    external_id: str | None = None
    thread_id: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class ReplyTarget(ContractModel):
    adapter: str = Field(min_length=1)
    instance_id: str = Field(min_length=1)
    address: dict[str, Any]
    reply_to_external_message_id: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("address", "metadata")
    @classmethod
    def validate_json_fields(cls, value: dict[str, Any], info: Any) -> dict[str, Any]:
        ensure_json_serializable(value, field_name=info.field_name)
        if info.field_name == "address" and not value:
            raise ValueError("reply target address cannot be empty")
        return value


class ModelRoute(ContractModel):
    channel_id: str = Field(min_length=1)
    model_id: str = Field(min_length=1)
    route_name: str | None = None
    credential_ref: str | None = None


class ExecutionContext(ContractModel):
    control_mode: ControlMode
    model_route: ModelRoute | None = None
    work_mode_id: int | None = Field(default=None, ge=1)


class MessagePayload(ContractModel):
    kind: Literal["message"] = "message"
    content: list[ContentPart] = Field(min_length=1)


class ScheduledTaskTriggerPayload(ContractModel):
    kind: Literal["scheduled_task_trigger"] = "scheduled_task_trigger"
    schedule_id: ScheduleId
    scheduled_for: datetime
    content: list[ContentPart] = Field(min_length=1)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("scheduled_for")
    @classmethod
    def validate_scheduled_for(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class SystemEventPayload(ContractModel):
    kind: Literal["system_event"] = "system_event"
    event_name: str = Field(min_length=1)
    content: list[ContentPart] = Field(default_factory=list)
    data: dict[str, Any] = Field(default_factory=dict)

    @field_validator("data")
    @classmethod
    def validate_data(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="data")

    @model_validator(mode="after")
    def validate_body(self) -> "SystemEventPayload":
        if not self.content and not self.data:
            raise ValueError("system event requires content or data")
        return self


class InteractionResponsePayload(ContractModel):
    kind: Literal["interaction_response"] = "interaction_response"
    run_id: RunId
    interaction_id: WaitId
    interaction_kind: InteractionKind
    content: list[ContentPart] = Field(default_factory=list)
    decision: InteractionDecision | None = None
    decision_feedback: InteractionDecisionFeedback | None = None
    reply_text: InteractionReplyText | None = None

    @model_validator(mode="after")
    def validate_response(self) -> "InteractionResponsePayload":
        if self.interaction_kind == InteractionKind.INPUT:
            if not self.content:
                raise ValueError("input response requires content")
            if self.decision is not None or self.decision_feedback is not None:
                raise ValueError("input response cannot include decision")
        else:
            if self.decision is None:
                raise ValueError("confirmation response requires decision")
            if self.content:
                raise ValueError("confirmation response cannot include content")
            if self.decision == InteractionDecision.CANCELLED and self.decision_feedback is not None:
                raise ValueError("cancelled confirmation cannot include decision feedback")
        return self


InboundPayload = Annotated[
    MessagePayload
    | ScheduledTaskTriggerPayload
    | SystemEventPayload
    | InteractionResponsePayload,
    Field(discriminator="kind"),
]


class InboundEvent(ContractModel):
    event_id: EventId = Field(default_factory=new_event_id)
    deduplication_key: DeduplicationKey
    event_type: EventType
    occurred_at: datetime
    received_at: datetime = Field(default_factory=utc_now)
    source: SourceContext
    actor: ActorReference
    session: SessionContext
    direct_user_interaction: bool = False
    reply_target: ReplyTarget | None = None
    execution: ExecutionContext | None = None
    payload: InboundPayload
    raw_payload: Any = Field(default=None, repr=False)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("occurred_at", "received_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("raw_payload", "metadata")
    @classmethod
    def validate_json_fields(cls, value: Any, info: Any) -> Any:
        return ensure_json_serializable(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_event(self) -> "InboundEvent":
        if self.event_type.value != self.payload.kind:
            raise ValueError("event_type must match payload kind")

        if isinstance(self.payload, ScheduledTaskTriggerPayload):
            if self.execution is None:
                raise ValueError("scheduled task events require execution policy")
        elif isinstance(self.payload, MessagePayload):
            if self.execution is None and self.reply_target is not None:
                raise ValueError(
                    "record-only message events cannot carry a reply target"
                )
        elif isinstance(self.payload, InteractionResponsePayload):
            if self.execution is not None:
                raise ValueError(
                    "interaction response must inherit the original execution context"
                )
        return self
