from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any, Literal

from pydantic import Field, field_validator, model_validator

from core.llm_core import EventType as LLMEventType
from core.llm_core import LLMEvent

from .common import (
    ContractModel,
    InvocationId,
    RunId,
    ensure_json_serializable,
    ensure_utc,
    utc_now,
)


class LLMReplyEnvelope(ContractModel):
    protocol: Literal["beichen.llm.reply.v1"] = "beichen.llm.reply.v1"
    run_id: RunId
    invocation_id: InvocationId
    gateway_generation: int = Field(ge=1)
    upstream_reply_to: Any = None
    upstream_trace_id: str | None = None

    @field_validator("upstream_reply_to")
    @classmethod
    def validate_upstream_reply_to(cls, value: Any) -> Any:
        return ensure_json_serializable(
            value,
            field_name="upstream_reply_to",
        )


class LLMInvocationOutcome(StrEnum):
    COMPLETED = "completed"
    FAILED = "failed"


class LLMInvocationResult(ContractModel):
    run_id: RunId
    invocation_id: InvocationId
    llm_task_id: str = Field(min_length=1)
    request_id: str = Field(min_length=1)
    outcome: LLMInvocationOutcome
    terminal_event: LLMEvent
    events: list[LLMEvent] = Field(default_factory=list)
    dropped_event_count: int = Field(default=0, ge=0)

    @model_validator(mode="after")
    def validate_terminal_event(self) -> "LLMInvocationResult":
        expected = {
            LLMInvocationOutcome.COMPLETED: LLMEventType.TASK_COMPLETED,
            LLMInvocationOutcome.FAILED: LLMEventType.TASK_FAILED,
        }[self.outcome]
        if self.terminal_event.event_type != expected:
            raise ValueError("outcome does not match terminal event")
        if self.terminal_event.task_id != self.llm_task_id:
            raise ValueError("terminal event task_id does not match result")
        if self.terminal_event.request_id != self.request_id:
            raise ValueError("terminal event request_id does not match result")
        return self


class OrphanEventSummary(ContractModel):
    reason: str = Field(min_length=1)
    event_type: str = Field(min_length=1)
    task_id: str = Field(min_length=1)
    request_id: str = Field(min_length=1)
    run_id: RunId | None = None
    invocation_id: InvocationId | None = None
    gateway_generation: int | None = Field(default=None, ge=1)
    error_code: str | None = None
    observed_at: datetime = Field(default_factory=utc_now)

    @field_validator("observed_at")
    @classmethod
    def validate_observed_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)
