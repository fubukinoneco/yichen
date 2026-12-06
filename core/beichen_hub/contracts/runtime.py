from __future__ import annotations

from enum import StrEnum
from typing import Any, Literal

from pydantic import Field, model_validator

from .common import ContractModel, EventId, RunId
from .run import HubRunStatus, InteractionKind, PendingInteraction


class HubLifecycleStatus(StrEnum):
    INITIALIZED = "initialized"
    STARTING = "starting"
    RUNNING = "running"
    STOPPING = "stopping"
    STOPPED = "stopped"
    FAILED = "failed"


class RunDirectiveKind(StrEnum):
    COMPLETE = "complete"
    REQUEUE_AT_SAFE_BOUNDARY = "requeue_at_safe_boundary"
    WAIT_FOR_INPUT = "wait_for_input"
    WAIT_FOR_CONFIRMATION = "wait_for_confirmation"
    TIME_OUT = "time_out"
    FAIL = "fail"


class ConfirmationAuthorization(StrEnum):
    NOT_REQUIRED = "not_required"
    AUTHORIZED = "authorized"
    DENIED = "denied"


class SubmissionResult(ContractModel):
    event_id: EventId
    run_id: RunId
    accepted: bool
    duplicate: bool = False
    scheduled: bool = False
    resumed: bool = False
    confirmation_authorization: ConfirmationAuthorization = (
        ConfirmationAuthorization.NOT_REQUIRED
    )
    current_status: HubRunStatus

    @model_validator(mode="after")
    def validate_result(self) -> "SubmissionResult":
        if self.duplicate and not self.accepted:
            raise ValueError("duplicate submission is an idempotent success")
        if self.duplicate and self.scheduled:
            raise ValueError("duplicate submission cannot schedule new work")
        if self.resumed and not self.scheduled:
            raise ValueError("resumed submission must schedule work")
        if not self.accepted and not self.duplicate:
            raise ValueError("unsuccessful non-duplicate submissions must raise an error")
        return self


class ModelFailureDiagnostic(ContractModel):
    schema_version: Literal[1] = 1
    source: Literal["llm_terminal_event_v1"] = "llm_terminal_event_v1"
    error_code: Literal[
        "MANAGER-001",
        "MANAGER-002",
        "MANAGER-003",
        "MSG-001",
        "MSG-002",
        "QUEUE-002",
        "QUEUE-003",
        "REMOTE-001",
        "REMOTE-002",
        "REMOTE-003",
        "REMOTE-004",
        "REMOTE-005",
        "REMOTE-006",
        "TASK-CANCELLED",
    ]
    error_module: Literal["MANAGER", "MSG", "QUEUE", "REMOTE", "TASK"]
    llm_error_retryable: bool
    llm_attempt: int = Field(ge=1, le=100)
    timeout_subtype: Literal[
        "connect",
        "read",
        "write",
        "pool",
        "unknown",
        "total_budget",
    ] | None = None
    queue_milliseconds: int | None = Field(default=None, ge=0, le=86_400_000)
    total_milliseconds: int | None = Field(default=None, ge=0, le=86_400_000)
    task_started_observed: bool
    stream_started_observed: bool
    stream_delta_observed: bool
    stream_reset_observed: bool
    task_progress_observed: bool
    task_failed_observed: bool
    event_history_truncated: bool

    @model_validator(mode="after")
    def validate_error_binding(self) -> "ModelFailureDiagnostic":
        expected_module = self.error_code.split("-", 1)[0]
        if self.error_module != expected_module:
            raise ValueError("model failure diagnostic module mismatch")
        return self


class RunDirective(ContractModel):
    kind: RunDirectiveKind
    pending_interaction: PendingInteraction | None = None
    failure_code: str | None = None
    public_message: str | None = None
    internal_message: str | None = None
    model_failure_diagnostic: ModelFailureDiagnostic | None = None
    safe_boundary_reason: Literal[
        "direct_user_interaction",
        "later_same_path_input",
        "personality_model_switch",
        "formal_task_dependency",
        "managed_child_dependency",
    ] | None = None

    @model_validator(mode="after")
    def validate_directive(self) -> "RunDirective":
        expected_interaction = {
            RunDirectiveKind.WAIT_FOR_INPUT: InteractionKind.INPUT,
            RunDirectiveKind.WAIT_FOR_CONFIRMATION: InteractionKind.CONFIRMATION,
        }.get(self.kind)
        if expected_interaction is None:
            if self.pending_interaction is not None:
                raise ValueError("non-wait directive cannot include pending interaction")
        elif (
            self.pending_interaction is None
            or self.pending_interaction.kind != expected_interaction
        ):
            raise ValueError(
                f"{self.kind.value} requires {expected_interaction.value} interaction"
            )

        failure_fields = (
            self.failure_code,
            self.public_message,
            self.internal_message,
        )
        if self.kind in {
            RunDirectiveKind.FAIL,
            RunDirectiveKind.TIME_OUT,
        }:
            if not self.failure_code or not self.public_message:
                raise ValueError(
                    "terminal error directive requires code and public message"
                )
        elif any(value is not None for value in failure_fields):
            raise ValueError(
                "failure details are valid only for terminal error directives"
            )
        if (
            self.model_failure_diagnostic is not None
            and self.kind != RunDirectiveKind.FAIL
        ):
            raise ValueError("model failure diagnostic is valid only for failed directives")
        if (
            self.model_failure_diagnostic is not None
            and self.failure_code != "HUB-AGENT-MODEL-FAILED"
        ):
            raise ValueError("model failure diagnostic requires a model failure")
        if self.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY:
            if self.safe_boundary_reason is None:
                raise ValueError("safe-boundary requeue requires a reason")
        elif self.kind == RunDirectiveKind.COMPLETE:
            if self.safe_boundary_reason not in {
                None,
                "later_same_path_input",
            }:
                raise ValueError(
                    "completed safe-boundary handoff requires later same-path input"
                )
        elif self.safe_boundary_reason is not None:
            raise ValueError("safe-boundary reason is not valid for this directive")
        return self


class HubHealthSnapshot(ContractModel):
    lifecycle_status: HubLifecycleStatus
    generation: int = Field(ge=0)
    accepting_events: bool
    queued_runs: int = Field(ge=0)
    active_runs: int = Field(ge=0)
    waiting_runs: int = Field(ge=0)
    response_queue_size: int = Field(ge=0)
    status_counts: dict[str, int] = Field(default_factory=dict)
    component_health: dict[str, Any] = Field(default_factory=dict)
