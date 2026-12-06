from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any

from pydantic import Field, field_validator

from .common import (
    ContractModel,
    EventId,
    InvocationId,
    RunId,
    SnapshotId,
    ToolCallId,
    TraceRecordId,
    ensure_json_serializable,
    ensure_utc,
    new_trace_record_id,
    utc_now,
)


class TraceCategory(StrEnum):
    INBOUND_EVENT = "inbound_event"
    SUBMISSION = "submission"
    RUN_STATE = "run_state"
    PROMPT_SNAPSHOT = "prompt_snapshot"
    LLM_REQUEST = "llm_request"
    LLM_EVENT = "llm_event"
    MODEL_OUTPUT = "model_output"
    TOOL_CALL = "tool_call"
    TOOL_RESULT = "tool_result"
    RESPONSE = "response"
    ERROR = "error"
    RUNTIME_EVENT = "runtime_event"


class TraceSeverity(StrEnum):
    DEBUG = "debug"
    INFO = "info"
    WARNING = "warning"
    ERROR = "error"
    CRITICAL = "critical"


class TraceRecord(ContractModel):
    trace_record_id: TraceRecordId = Field(default_factory=new_trace_record_id)
    category: TraceCategory
    name: str = Field(min_length=1, max_length=256)
    source_component: str = Field(min_length=1, max_length=256)
    severity: TraceSeverity = TraceSeverity.INFO
    run_id: RunId | None = None
    invocation_id: InvocationId | None = None
    event_id: EventId | None = None
    snapshot_id: SnapshotId | None = None
    tool_call_id: ToolCallId | None = None
    generation: int | None = Field(default=None, ge=0)
    occurred_at: datetime = Field(default_factory=utc_now)
    recorded_at: datetime = Field(default_factory=utc_now)
    payload: Any

    @field_validator("occurred_at", "recorded_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("payload")
    @classmethod
    def validate_payload(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="payload")

