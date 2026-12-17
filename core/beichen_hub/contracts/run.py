from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any

from pydantic import Field, field_validator, model_validator

from .interaction import InteractionOptions

from .common import (
    ContractModel,
    EventId,
    InvocationId,
    RunId,
    WaitId,
    ensure_json_serializable,
    ensure_utc,
    new_run_id,
    new_wait_id,
    utc_now,
)


class HubRunStatus(StrEnum):
    QUEUED = "queued"
    RUNNING = "running"
    WAITING_FOR_INPUT = "waiting_for_input"
    WAITING_FOR_CONFIRMATION = "waiting_for_confirmation"
    COMPLETED = "completed"
    FAILED = "failed"
    CANCELLED = "cancelled"
    TIMED_OUT = "timed_out"


class HubRunPhase(StrEnum):
    NORMALIZING = "normalizing"
    LOADING_CONTEXT = "loading_context"
    RENDERING_PROMPT = "rendering_prompt"
    CALLING_MODEL = "calling_model"
    PROCESSING_MODEL_OUTPUT = "processing_model_output"
    EXECUTING_TOOL = "executing_tool"
    PROCESSING_TOOL_RESULT = "processing_tool_result"
    FINALIZING = "finalizing"
    PERSISTING = "persisting"


class InteractionKind(StrEnum):
    INPUT = "input"
    CONFIRMATION = "confirmation"


class InvalidRunTransition(ValueError):
    pass


class PendingInteraction(ContractModel):
    interaction_id: WaitId = Field(default_factory=new_wait_id)
    kind: InteractionKind
    requested_by_invocation_id: InvocationId
    prompt: str = Field(min_length=1)
    subject: str | None = None
    expected_format: dict[str, Any] | None = None
    options: InteractionOptions = Field(default_factory=list)
    created_at: datetime = Field(default_factory=utc_now)
    expires_at: datetime | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("created_at", "expires_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @field_validator("expected_format", "metadata")
    @classmethod
    def validate_json_fields(cls, value: Any, info: Any) -> Any:
        return ensure_json_serializable(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_interaction(self) -> "PendingInteraction":
        if self.kind == InteractionKind.CONFIRMATION and not self.subject:
            raise ValueError("confirmation interaction requires subject")
        if self.kind == InteractionKind.INPUT and self.subject is not None:
            raise ValueError("input interaction cannot include confirmation subject")
        if self.expires_at is not None and self.expires_at <= self.created_at:
            raise ValueError("expires_at must be later than created_at")
        return self


TERMINAL_STATUSES = {
    HubRunStatus.COMPLETED,
    HubRunStatus.FAILED,
    HubRunStatus.CANCELLED,
    HubRunStatus.TIMED_OUT,
}

ALLOWED_TRANSITIONS = {
    HubRunStatus.QUEUED: {
        HubRunStatus.RUNNING,
        HubRunStatus.CANCELLED,
        HubRunStatus.TIMED_OUT,
    },
    HubRunStatus.RUNNING: {
        HubRunStatus.QUEUED,
        HubRunStatus.WAITING_FOR_INPUT,
        HubRunStatus.WAITING_FOR_CONFIRMATION,
        HubRunStatus.COMPLETED,
        HubRunStatus.FAILED,
        HubRunStatus.CANCELLED,
        HubRunStatus.TIMED_OUT,
    },
    HubRunStatus.WAITING_FOR_INPUT: {
        HubRunStatus.QUEUED,
        HubRunStatus.FAILED,
        HubRunStatus.CANCELLED,
        HubRunStatus.TIMED_OUT,
    },
    HubRunStatus.WAITING_FOR_CONFIRMATION: {
        HubRunStatus.QUEUED,
        HubRunStatus.FAILED,
        HubRunStatus.CANCELLED,
        HubRunStatus.TIMED_OUT,
    },
}


class HubRunState(ContractModel):
    run_id: RunId = Field(default_factory=new_run_id)
    inbound_event_id: EventId
    status: HubRunStatus = HubRunStatus.QUEUED
    phase: HubRunPhase | None = None
    revision: int = Field(default=0, ge=0)
    current_invocation_id: InvocationId | None = None
    pending_interaction: PendingInteraction | None = None
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)
    started_at: datetime | None = None
    finished_at: datetime | None = None
    failure_code: str | None = None
    failure_message: str | None = None
    cancellation_reason: str | None = None
    completion_reason: str | None = None

    @field_validator("created_at", "updated_at", "started_at", "finished_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_state(self) -> "HubRunState":
        if self.updated_at < self.created_at:
            raise ValueError("updated_at cannot be earlier than created_at")
        if self.started_at is not None and self.started_at < self.created_at:
            raise ValueError("started_at cannot be earlier than created_at")
        if self.finished_at is not None:
            if (
                self.started_at is not None
                and self.finished_at < self.started_at
            ):
                raise ValueError("finished_at cannot be earlier than started_at")

        if self.status == HubRunStatus.RUNNING:
            if self.phase is None:
                raise ValueError("running state requires phase")
        elif self.phase is not None:
            raise ValueError("only running state may include phase")

        expected_interaction = {
            HubRunStatus.WAITING_FOR_INPUT: InteractionKind.INPUT,
            HubRunStatus.WAITING_FOR_CONFIRMATION: InteractionKind.CONFIRMATION,
        }.get(self.status)
        if expected_interaction is None:
            if self.pending_interaction is not None:
                raise ValueError("non-waiting state cannot include pending interaction")
        elif (
            self.pending_interaction is None
            or self.pending_interaction.kind != expected_interaction
        ):
            raise ValueError(
                f"{self.status.value} requires {expected_interaction.value} interaction"
            )

        if self.status in TERMINAL_STATUSES:
            if self.finished_at is None:
                raise ValueError("terminal state requires finished_at")
            if (
                self.status in {HubRunStatus.COMPLETED, HubRunStatus.FAILED}
                and self.started_at is None
            ):
                raise ValueError("completed and failed states require started_at")
        elif self.finished_at is not None:
            raise ValueError("non-terminal state cannot include finished_at")

        has_failure = self.failure_code is not None or self.failure_message is not None
        if self.status == HubRunStatus.FAILED:
            if not self.failure_code or not self.failure_message:
                raise ValueError("failed state requires failure code and message")
        elif has_failure:
            raise ValueError("failure details are valid only for failed state")

        if self.status == HubRunStatus.CANCELLED:
            if not self.cancellation_reason:
                raise ValueError("cancelled state requires cancellation reason")
        elif self.cancellation_reason is not None:
            raise ValueError("cancellation reason is valid only for cancelled state")
        return self

    @classmethod
    def create(
        cls,
        inbound_event_id: EventId,
        *,
        run_id: RunId | None = None,
        now: datetime | None = None,
    ) -> "HubRunState":
        timestamp = ensure_utc(now) if now is not None else utc_now()
        return cls(
            run_id=run_id or new_run_id(),
            inbound_event_id=inbound_event_id,
            created_at=timestamp,
            updated_at=timestamp,
        )

    def advance_phase(
        self,
        phase: HubRunPhase,
        *,
        current_invocation_id: InvocationId | None = None,
        now: datetime | None = None,
    ) -> "HubRunState":
        if self.status != HubRunStatus.RUNNING:
            raise InvalidRunTransition("only a running run can advance phase")
        timestamp = self._next_timestamp(now)
        payload = self.model_dump(mode="python")
        payload.update(
            {
                "phase": phase,
                "current_invocation_id": (
                    current_invocation_id
                    if current_invocation_id is not None
                    else self.current_invocation_id
                ),
                "revision": self.revision + 1,
                "updated_at": timestamp,
            }
        )
        return HubRunState.model_validate(payload)

    def transition(
        self,
        target: HubRunStatus,
        *,
        phase: HubRunPhase | None = None,
        current_invocation_id: InvocationId | None = None,
        pending_interaction: PendingInteraction | None = None,
        failure_code: str | None = None,
        failure_message: str | None = None,
        cancellation_reason: str | None = None,
        completion_reason: str | None = None,
        now: datetime | None = None,
    ) -> "HubRunState":
        if target not in ALLOWED_TRANSITIONS.get(self.status, set()):
            raise InvalidRunTransition(
                f"cannot transition run from {self.status.value} to {target.value}"
            )
        timestamp = self._next_timestamp(now)
        payload = self.model_dump(mode="python")
        next_invocation_id = (
            None
            if target == HubRunStatus.QUEUED
            else (
                current_invocation_id
                if current_invocation_id is not None
                else self.current_invocation_id
            )
        )
        payload.update(
            {
                "status": target,
                "phase": None,
                "revision": self.revision + 1,
                "updated_at": timestamp,
                "current_invocation_id": next_invocation_id,
                "pending_interaction": None,
                "finished_at": None,
                "failure_code": None,
                "failure_message": None,
                "cancellation_reason": None,
                "completion_reason": None,
            }
        )

        if target == HubRunStatus.RUNNING:
            payload["phase"] = phase or HubRunPhase.NORMALIZING
            payload["started_at"] = self.started_at or timestamp
        elif target in {
            HubRunStatus.WAITING_FOR_INPUT,
            HubRunStatus.WAITING_FOR_CONFIRMATION,
        }:
            payload["pending_interaction"] = pending_interaction
        elif target in TERMINAL_STATUSES:
            payload["finished_at"] = timestamp
            if target == HubRunStatus.COMPLETED:
                payload["completion_reason"] = completion_reason
            elif target == HubRunStatus.FAILED:
                payload["failure_code"] = failure_code
                payload["failure_message"] = failure_message
            elif target == HubRunStatus.CANCELLED:
                payload["cancellation_reason"] = cancellation_reason

        try:
            return HubRunState.model_validate(payload)
        except ValueError as exc:
            raise InvalidRunTransition(str(exc)) from exc

    def recover_after_crash(
        self,
        *,
        now: datetime | None = None,
    ) -> "HubRunState":
        if self.status != HubRunStatus.RUNNING:
            raise InvalidRunTransition(
                "only a running run can be recovered after a crash"
            )
        timestamp = self._next_timestamp(now)
        payload = self.model_dump(mode="python")
        payload.update(
            {
                "status": HubRunStatus.QUEUED,
                "phase": None,
                "revision": self.revision + 1,
                "updated_at": timestamp,
                "current_invocation_id": None,
                "pending_interaction": None,
                "finished_at": None,
                "failure_code": None,
                "failure_message": None,
                "cancellation_reason": None,
            }
        )
        return HubRunState.model_validate(payload)

    def _next_timestamp(self, value: datetime | None) -> datetime:
        timestamp = ensure_utc(value) if value is not None else utc_now()
        if timestamp < self.updated_at:
            raise InvalidRunTransition("transition time cannot move backwards")
        return timestamp
