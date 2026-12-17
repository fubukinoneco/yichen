from __future__ import annotations

from datetime import datetime
from typing import Annotated, Any, Literal

from pydantic import Field, field_validator, model_serializer, model_validator

from core.llm_core import ChatMessage

from .capability import (
    CapabilityCatalogSnapshot,
    ToolExecutionResult,
)
from .common import (
    ContractModel,
    EventId,
    InvocationId,
    RunId,
    ToolCallId,
    WaitId,
    ensure_json_serializable,
    ensure_utc,
    utc_now,
)
from .event import ControlMode
from .model_output import ToolCallItem
from .prompt import ModelInvocationBinding
from .response import HubResponseItem, ResponseFormalTaskTerminalItem
from .run import PendingInteraction
from .work_mode import ResolvedWorkMode
from .work_thread import LogicalWorkThreadRef


class AgentPendingInput(ContractModel):
    kind: Literal["input"] = "input"
    interaction: PendingInteraction
    invocation_id: InvocationId
    tool_call: ToolCallItem | None = None
    tool_result: ToolExecutionResult | None = None

    @model_validator(mode="after")
    def validate_input(self) -> "AgentPendingInput":
        if self.interaction.kind.value != "input":
            raise ValueError("agent input pending state requires input interaction")
        if (self.tool_call is None) != (self.tool_result is None):
            raise ValueError(
                "request-input tool call and result must be stored together"
            )
        return self


class AgentPendingConfirmation(ContractModel):
    kind: Literal["confirmation"] = "confirmation"
    interaction: PendingInteraction
    invocation_id: InvocationId
    calls: list[ToolCallItem] = Field(min_length=1)
    initial_results: list[ToolExecutionResult] = Field(min_length=1)
    confirmation_index: int = Field(ge=0)
    catalog: CapabilityCatalogSnapshot
    work_mode: ResolvedWorkMode
    run_revision: int = Field(ge=0)
    provider_invocation_admitted_at: datetime | None = None

    @field_validator("provider_invocation_admitted_at")
    @classmethod
    def validate_provider_invocation_admitted_at(
        cls, value: datetime | None
    ) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_confirmation(self) -> "AgentPendingConfirmation":
        if self.interaction.kind.value != "confirmation":
            raise ValueError(
                "agent confirmation pending state requires confirmation interaction"
            )
        if len(self.calls) != len(self.initial_results):
            raise ValueError(
                "confirmation pending calls and initial results must align"
            )
        if self.confirmation_index >= len(self.calls):
            raise ValueError("confirmation index is outside the tool batch")
        target = self.initial_results[self.confirmation_index]
        if target.status.value != "confirmation_required":
            raise ValueError(
                "confirmation index must identify confirmation_required result"
            )
        for call, result in zip(self.calls, self.initial_results, strict=True):
            if call.tool_call_id != result.tool_call_id:
                raise ValueError(
                    "confirmation pending tool calls and results must align"
                )
        return self


class AgentPendingModelConfirmation(ContractModel):
    kind: Literal["model_confirmation"] = "model_confirmation"
    interaction: PendingInteraction
    invocation_id: InvocationId

    @model_validator(mode="after")
    def validate_confirmation(self) -> "AgentPendingModelConfirmation":
        if self.interaction.kind.value != "confirmation":
            raise ValueError(
                "model confirmation pending state requires confirmation interaction"
            )
        return self


class AgentApprovedToolFollowup(ContractModel):
    """Runtime-owned one-shot continuation for an authenticated annotated approval."""

    response_event_id: EventId
    interaction_id: WaitId
    original_tool_call_id: ToolCallId
    capability_id: str
    llm_name: str
    arguments_hashes: tuple[str, ...] = Field(min_length=1, max_length=2)
    catalog_generation: int
    catalog_hash: str
    work_mode_id: int
    control_mode: ControlMode
    runtime_generation: int
    run_revision: int
    expires_at: datetime
    host_command_plan_sha256: str | None = None

    @field_validator("expires_at")
    @classmethod
    def validate_expiry(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class AgentReadBudget(ContractModel):
    """Host-only byte allowance frozen from the actual model request budget."""
    run_id: RunId
    invocation_id: InvocationId
    snapshot_id: str = Field(min_length=1)
    budget_version: str = Field(pattern=r"^[0-9a-f]{64}$")
    estimated_request_tokens: int = Field(ge=0)
    input_limit_tokens: int = Field(ge=1)
    reserved_output_tokens: int = Field(ge=0)
    transcript_bytes: int = Field(ge=0)
    transcript_limit_bytes: int = Field(ge=1024)
    maximum_payload_bytes: int = Field(ge=0, le=32768)


class AgentPendingToolBatch(ContractModel):
    kind: Literal["tool_batch"] = "tool_batch"
    invocation_id: InvocationId
    calls: list[ToolCallItem] = Field(min_length=1)
    catalog: CapabilityCatalogSnapshot
    work_mode: ResolvedWorkMode
    # Optional only for records written before D3 admission binding existed.
    # Missing legacy values cannot authorize a non-foundational provider tool.
    provider_invocation_admitted_at: datetime | None = None
    model_binding: ModelInvocationBinding | None = None
    provider_model_generation: int | None = Field(default=None, ge=0)
    read_budget: AgentReadBudget | None = None

    @field_validator("provider_invocation_admitted_at")
    @classmethod
    def validate_provider_invocation_admitted_at(
        cls,
        value: datetime | None,
    ) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_provider_binding(self) -> "AgentPendingToolBatch":
        present = (
            self.provider_invocation_admitted_at is not None,
            self.model_binding is not None,
            self.provider_model_generation is not None,
        )
        if any(present) and not all(present):
            raise ValueError(
                "tool batch provider admission, model binding, and generation must coexist"
            )
        return self


class AgentPendingModelInvocation(ContractModel):
    """Durable evidence that a model request may have crossed the process boundary."""

    kind: Literal["model_invocation"] = "model_invocation"
    invocation_id: InvocationId
    # Legacy sessions may carry this field. New sessions do not hash the full
    # request merely to mark an in-flight provider call.
    request_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    channel_id: str = Field(min_length=1, max_length=512)
    model_id: str = Field(min_length=1, max_length=512)
    budget_reservation_id: str | None = Field(default=None, min_length=1)
    prepared_at: datetime = Field(default_factory=utc_now)

    @field_validator("prepared_at")
    @classmethod
    def validate_prepared_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class AgentPendingTerminalResponse(ContractModel):
    kind: Literal["terminal_response"] = "terminal_response"
    invocation_id: InvocationId
    text: str | None = Field(default=None, min_length=1, max_length=2_048)
    items: list[HubResponseItem] = Field(default_factory=list)
    metadata: dict[str, Any] = Field(default_factory=dict)
    emission_key: str | None = Field(default=None, min_length=1, max_length=512)

    @field_validator("text")
    @classmethod
    def validate_text(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if value != value.strip() or any(
            ord(character) < 32 and character not in "\n\t" for character in value
        ):
            raise ValueError("pending terminal response text is invalid")
        return value

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_terminal_response(self) -> "AgentPendingTerminalResponse":
        if (self.text is None) == (not self.items):
            raise ValueError("terminal response requires exactly one response payload")
        return self

    @model_serializer(mode="wrap")
    def serialize_terminal_response(self, handler: Any) -> dict[str, Any]:
        payload = handler(self)
        if self.text is None:
            payload.pop("text", None)
        if not self.items:
            payload.pop("items", None)
        if not self.metadata:
            payload.pop("metadata", None)
        if self.emission_key is None:
            payload.pop("emission_key", None)
        return payload


AgentPendingState = Annotated[
    AgentPendingInput
    | AgentPendingConfirmation
    | AgentPendingModelConfirmation
    | AgentPendingModelInvocation
    | AgentPendingToolBatch
    | AgentPendingTerminalResponse,
    Field(discriminator="kind"),
]


class AgentSafeBoundaryCheckpoint(ContractModel):
    source_run_id: RunId
    source_event_id: EventId
    created_at: datetime = Field(default_factory=utc_now)
    reason: Literal[
        "direct_user_interaction",
        "later_same_path_input",
        "personality_model_switch",
        "formal_task_dependency",
        "managed_child_dependency",
    ] = "later_same_path_input"
    candidate_text: str | None = Field(default=None, max_length=8_192)
    proposed_tool_names: tuple[str, ...] = Field(default_factory=tuple, max_length=64)
    requested_action: str | None = Field(default=None, max_length=128)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ConfirmationGrant(ContractModel):
    run_id: RunId
    interaction_id: WaitId
    tool_call_id: ToolCallId
    capability_id: str = Field(min_length=1)
    arguments_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    catalog_generation: int = Field(ge=0)
    catalog_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    work_mode_id: int = Field(ge=1)
    control_mode: ControlMode
    session_id: str = Field(min_length=1)
    run_revision: int = Field(ge=0)
    host_command_plan_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    expires_at: datetime | None = None

    @field_validator("expires_at")
    @classmethod
    def validate_expiry(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None


class AgentToolResultDelivery(ContractModel):
    """Host-only identity for a tool result awaiting provider delivery."""

    execution_id: str = Field(min_length=1)
    source_run_id: RunId
    source_invocation_id: InvocationId
    provider_call_id: str = Field(min_length=1)


AgentToolEvidenceHash = Annotated[str, Field(pattern=r"^[0-9a-f]{64}$")]
MAX_AGENT_TOOL_EVIDENCE = 256


class AgentToolLoopObservation(ContractModel):
    outcome: AgentToolEvidenceHash
    invocation_id: InvocationId
    matches: Literal[1, 2] = 1
    reviewed: bool = False


class AgentToolLoopGuard(ContractModel):
    """Per-run observations keyed by exact operation, not tool authorization."""

    observations: dict[AgentToolEvidenceHash, AgentToolLoopObservation] = Field(
        default_factory=dict, max_length=MAX_AGENT_TOOL_EVIDENCE,
    )
    # Accept old checkpoints; only a previously committed stop remains decisive.
    seen: tuple[AgentToolEvidenceHash, ...] = Field(default=(), max_length=MAX_AGENT_TOOL_EVIDENCE)
    repeated_windows: int = Field(default=0, ge=0)
    last_reason: Literal["repeated_result", "repeated_blocker"] | None = None
    warned: bool = False
    stopped: bool = False

    @model_validator(mode="after")
    def validate_observation(self) -> "AgentToolLoopGuard":
        if bool(self.repeated_windows) != (self.last_reason is not None) or (
            self.stopped and not self.repeated_windows and not any(
                item.reviewed for item in self.observations.values()
            )
        ):
            raise ValueError("a tool loop decision needs observed repeat windows")
        return self


CadenceHint = Literal["long_silence", "frequent_progress"]


class AgentSession(ContractModel):
    run_id: RunId
    root_event_id: EventId
    revision: int = Field(default=0, ge=0)
    last_generation: int = Field(default=0, ge=0)
    prior_history: list[ChatMessage] = Field(default_factory=list)
    transcript: list[ChatMessage] = Field(default_factory=list)
    model_invocation_count: int = Field(default=0, ge=0)
    silent_tool_rounds: int = Field(default=0, ge=0)
    consecutive_public_progress_rounds: int = Field(default=0, ge=0)
    pending_cadence_hint: CadenceHint | None = None
    tool_call_count: int = Field(default=0, ge=0)
    consecutive_failed_tool_batches: int = Field(default=0, ge=0)
    tool_loop_guard: AgentToolLoopGuard = Field(default_factory=AgentToolLoopGuard)
    protocol_failure_count: int = Field(default=0, ge=0)
    compaction_count: int = Field(default=0, ge=0)
    compacted_message_count: int = Field(default=0, ge=0)
    estimated_transcript_tokens: int = Field(default=0, ge=0)
    active_elapsed_seconds: float = Field(default=0.0, ge=0)
    pending_tool_result_deliveries: list[AgentToolResultDelivery] = Field(
        default_factory=list
    )
    pending: AgentPendingState | None = None
    approved_tool_followup: AgentApprovedToolFollowup | None = None
    model_result_recovery_required: bool = False
    formal_material_checkpoint_required: bool = False
    formal_seal_ready_invocation_id: InvocationId | None = None
    handoff_source_run_id: RunId | None = None
    handoff_disclosure_scope_sha256: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{64}$"
    )
    handoff_disclosure_work_thread: LogicalWorkThreadRef | None = None
    handoff_disclosure_receipt_ids: tuple[str, ...] = ()
    safe_boundary_checkpoint: AgentSafeBoundaryCheckpoint | None = None
    managed_child_terminal_receipt_ids: tuple[str, ...] = ()
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @property
    def pending_formal_delivery(self) -> bool:
        return self.formal_seal_ready_invocation_id is not None or (
            isinstance(self.pending, AgentPendingTerminalResponse)
            and any(isinstance(item, ResponseFormalTaskTerminalItem) for item in self.pending.items)
        )

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_session(self) -> "AgentSession":
        if self.tool_loop_guard.stopped and (self.pending is not None or self.model_result_recovery_required):
            raise ValueError("a stopped tool loop cannot have unresolved pending work")
        if self.handoff_disclosure_receipt_ids and (
            self.handoff_source_run_id is None
            or self.handoff_disclosure_scope_sha256 is None
            or self.handoff_disclosure_work_thread is None
        ):
            raise ValueError("handoff disclosure authority requires its trusted scope")
        if self.updated_at < self.created_at:
            raise ValueError("agent session update time cannot move backwards")
        if any(
            message.role == "system"
            for message in [*self.prior_history, *self.transcript]
        ):
            raise ValueError("agent history cannot contain system messages")
        return self
