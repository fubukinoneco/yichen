from __future__ import annotations

import json
from datetime import datetime
from enum import StrEnum
from typing import Annotated, Any, Literal
from uuid import uuid4

from pydantic import Field, StringConstraints, field_validator, model_validator

from core.llm_core import LLMRequest

from ..contracts.common import (
    ContractModel,
    InvocationId,
    RunId,
    ensure_json_serializable,
    ensure_utc,
    utc_now,
)


DelegationBatchId = Annotated[
    str,
    StringConstraints(pattern=r"^dlgb_[0-9a-f]{32}$"),
]
DelegationChildTaskId = Annotated[
    str,
    StringConstraints(pattern=r"^dlgc_[0-9a-f]{32}$"),
]
DelegationWaitPolicy = Literal["all_settled"]
MAX_DELEGATION_METADATA_BYTES = 32_768
MAX_DELEGATION_ERROR_DETAILS_BYTES = 65_536
MAX_DELEGATION_OUTPUT_BYTES = 1_048_576


def new_delegation_batch_id() -> DelegationBatchId:
    return f"dlgb_{uuid4().hex}"


def new_delegation_child_task_id() -> DelegationChildTaskId:
    return f"dlgc_{uuid4().hex}"


class DelegationChildState(StrEnum):
    QUEUED = "queued"
    RUNNING = "running"
    CANCEL_REQUESTED = "cancel_requested"
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    ABANDONED = "abandoned"

    @property
    def terminal(self) -> bool:
        return self in {
            DelegationChildState.SUCCEEDED,
            DelegationChildState.FAILED,
            DelegationChildState.ABANDONED,
        }


class DelegationBatchState(StrEnum):
    RUNNING = "running"
    SETTLED = "settled"


class DelegationCorrelation(ContractModel):
    request_id: str = Field(min_length=1)
    channel_id: str = Field(min_length=1)
    model_id: str = Field(min_length=1)
    invocation_id: InvocationId | None = None
    llm_task_id: str | None = Field(default=None, min_length=1)


class DelegationChildRequest(ContractModel):
    child_task_id: DelegationChildTaskId = Field(
        default_factory=new_delegation_child_task_id
    )
    request: LLMRequest
    timeout_seconds: float = Field(default=120.0, gt=0, le=3600)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        ensure_json_serializable(value, field_name="metadata")
        _require_json_size(
            value,
            field_name="metadata",
            max_bytes=MAX_DELEGATION_METADATA_BYTES,
        )
        return value

    @model_validator(mode="after")
    def require_non_streaming_request(self) -> "DelegationChildRequest":
        if self.request.stream:
            raise ValueError("delegation children must use non-streaming requests")
        return self


class DelegationBatchRequest(ContractModel):
    batch_id: DelegationBatchId = Field(default_factory=new_delegation_batch_id)
    parent_run_id: RunId
    children: list[DelegationChildRequest] = Field(min_length=1, max_length=32)
    max_parallel: int = Field(default=4, ge=1, le=16)
    wait_policy: DelegationWaitPolicy = "all_settled"

    @model_validator(mode="after")
    def require_unique_child_correlations(self) -> "DelegationBatchRequest":
        child_ids = [child.child_task_id for child in self.children]
        if len(child_ids) != len(set(child_ids)):
            raise ValueError("delegation child_task_id values must be unique")
        request_ids = [child.request.request_id for child in self.children]
        if len(request_ids) != len(set(request_ids)):
            raise ValueError("delegation child request_id values must be unique")
        return self


class DelegationError(ContractModel):
    code: str = Field(min_length=1, max_length=128)
    message: str = Field(min_length=1, max_length=2048)
    retryable: bool = False
    details: dict[str, Any] = Field(default_factory=dict)

    @field_validator("details")
    @classmethod
    def validate_details(cls, value: dict[str, Any]) -> dict[str, Any]:
        ensure_json_serializable(value, field_name="details")
        _require_json_size(
            value,
            field_name="details",
            max_bytes=MAX_DELEGATION_ERROR_DETAILS_BYTES,
        )
        return value


class DelegationInvocationOutput(ContractModel):
    data: dict[str, Any] = Field(default_factory=dict)
    artifacts: list[dict[str, Any]] = Field(default_factory=list)
    usage: dict[str, Any] | None = None

    @model_validator(mode="after")
    def validate_json_payload(self) -> "DelegationInvocationOutput":
        payload = self.model_dump(mode="json")
        ensure_json_serializable(
            payload,
            field_name="delegation invocation output",
        )
        _require_json_size(
            payload,
            field_name="delegation invocation output",
            max_bytes=MAX_DELEGATION_OUTPUT_BYTES,
        )
        return self


class DelegationChildSnapshot(ContractModel):
    child_task_id: DelegationChildTaskId
    state: DelegationChildState
    correlation: DelegationCorrelation
    metadata: dict[str, Any] = Field(default_factory=dict)
    cancellation_requested: bool = False
    output: DelegationInvocationOutput | None = None
    error: DelegationError | None = None
    submitted_at: datetime = Field(default_factory=utc_now)
    started_at: datetime | None = None
    cancellation_requested_at: datetime | None = None
    completed_at: datetime | None = None

    @field_validator(
        "submitted_at",
        "started_at",
        "cancellation_requested_at",
        "completed_at",
    )
    @classmethod
    def validate_timestamps(cls, value: datetime | None) -> datetime | None:
        return None if value is None else ensure_utc(value)

    @model_validator(mode="after")
    def validate_state_payload(self) -> "DelegationChildSnapshot":
        if self.state == DelegationChildState.SUCCEEDED:
            if self.output is None or self.error is not None:
                raise ValueError("a succeeded child requires output and no error")
        elif self.state in {
            DelegationChildState.FAILED,
            DelegationChildState.ABANDONED,
        }:
            if self.output is not None or self.error is None:
                raise ValueError("a failed or abandoned child requires only an error")
        elif self.output is not None or self.error is not None:
            raise ValueError("a non-terminal child cannot contain output or error")
        if self.state.terminal:
            if self.completed_at is None:
                raise ValueError("a terminal child must contain completed_at")
        elif self.completed_at is not None:
            raise ValueError("a non-terminal child cannot contain completed_at")
        if self.cancellation_requested != (
            self.cancellation_requested_at is not None
        ):
            raise ValueError("cancellation flag and timestamp must agree")
        if (
            self.state == DelegationChildState.CANCEL_REQUESTED
            and not self.cancellation_requested
        ):
            raise ValueError("cancel_requested state requires a cancellation request")
        return self


class DelegationBatchSnapshot(ContractModel):
    batch_id: DelegationBatchId
    parent_run_id: RunId
    state: DelegationBatchState
    wait_policy: DelegationWaitPolicy = "all_settled"
    max_parallel: int = Field(ge=1, le=16)
    children: list[DelegationChildSnapshot] = Field(min_length=1)
    submitted_at: datetime = Field(default_factory=utc_now)
    settled_at: datetime | None = None

    @field_validator("submitted_at", "settled_at")
    @classmethod
    def validate_timestamps(cls, value: datetime | None) -> datetime | None:
        return None if value is None else ensure_utc(value)

    @model_validator(mode="after")
    def validate_settlement(self) -> "DelegationBatchSnapshot":
        child_ids = [child.child_task_id for child in self.children]
        if len(child_ids) != len(set(child_ids)):
            raise ValueError("batch snapshot child_task_id values must be unique")
        all_terminal = all(child.state.terminal for child in self.children)
        if self.state == DelegationBatchState.SETTLED:
            if not all_terminal or self.settled_at is None:
                raise ValueError("a settled batch requires terminal children")
        elif all_terminal:
            raise ValueError("a batch with terminal children must be settled")
        return self


def _require_json_size(
    value: Any,
    *,
    field_name: str,
    max_bytes: int,
) -> None:
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        separators=(",", ":"),
    ).encode("utf-8")
    if len(encoded) > max_bytes:
        raise ValueError(f"{field_name} exceeds {max_bytes} bytes")
