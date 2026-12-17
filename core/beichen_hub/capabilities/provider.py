from __future__ import annotations

from ..contracts.protocol_continuation import ProtocolToolContinuation

from collections.abc import Callable, Mapping
from dataclasses import dataclass
from datetime import datetime
from typing import Any, Protocol

from ..contracts import (
    ActorReference,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityInvocationGrant,
    CapabilityPolicyDecision,
    ConfirmationGrant,
    ControlMode,
    EventId,
    ExecutionContext,
    ExecutionId,
    InboundEvent,
    InvocationId,
    LogicalWorkThreadRef,
    ReplyTarget,
    ResolvedWorkMode,
    RunId,
    SessionContext,
    SourceContext,
    ToolCallId,
    ToolExecutionRequest,
)
from .execution_evidence import (
    ToolEffectReceipt,
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
)
from ..contracts.capability import (
    HostCommandPlan,
    YICHEN_CAPTURE_ATTACHMENT_MARKERS,
    ToolModelAttachment,
    YichenCaptureToolId,
    validate_tool_model_attachments,
)
from ..contracts.agent import AgentReadBudget


@dataclass(frozen=True, slots=True)
class GovernanceCallerBinding:
    """Frozen M2/M4 identity used only to reauthorize hard effects."""

    run_id: RunId
    principal_id: str
    permission_group_id: str
    governance_revision: int

    def __post_init__(self) -> None:
        if not str(self.run_id).strip():
            raise ValueError("governance run ID is required")
        if not self.principal_id.strip():
            raise ValueError("governance principal ID is required")
        if not self.permission_group_id.strip():
            raise ValueError("governance permission group ID is required")
        if self.governance_revision < 1:
            raise ValueError("governance revision must be positive")


@dataclass(frozen=True, slots=True)
class ToolExecutionContext:
    run_id: RunId
    invocation_id: InvocationId
    event_id: EventId
    source: SourceContext
    actor: ActorReference
    session: SessionContext
    control_mode: ControlMode
    work_mode: ResolvedWorkMode
    work_mode_scope_key: str
    catalog_snapshot: CapabilityCatalogSnapshot
    reply_target: ReplyTarget | None
    cancellation_check: Callable[[], bool]
    # Runtime-owned identity only. Capability arguments must never select it.
    logical_work_thread: LogicalWorkThreadRef | None = None
    effect_gate: Callable[[], str | None] = lambda: None
    confirmation_grant: ConfirmationGrant | None = None
    # Executor-owned, scoped to one already-authorized handler invocation.
    automatic_confirmation_approved: bool = False
    consume_confirmation_grant: Callable[[ToolExecutionRequest], bool] | None = None
    confirmation_followup_call_id: ToolCallId | None = None
    runtime_generation: int = 0
    # Original M02 account owner, derived only from durable managed Run lineage.
    budget_owner_run_id: RunId | None = None
    protocol_execution_budget: Any = None
    # Provider invocation generation may differ after crash-resuming a
    # durable pending tool batch. It is used only for D3 validation.
    model_generation: int | None = None
    execution_context: ExecutionContext | None = None
    root_event: InboundEvent | None = None
    # Set only by CapabilityExecutor for the duration of this handler call.
    # Nested runtimes use it as their trusted parent operation identity.
    current_execution_id: ExecutionId | None = None
    current_execution_request: ToolExecutionRequest | None = None
    # Trusted entrypoints may provide a stricter origin. Older callers remain
    # readable and are conservatively classified from runtime-owned context.
    caller_binding: ToolExecutionCallerBinding | None = None
    # Derived only from a resolved Final Standard Information projection. It
    # freezes caller identity for audit; the authorizer still reads live M4
    # authority immediately before an effect.
    governance_caller_binding: GovernanceCallerBinding | None = None
    invocation_grants: Mapping[str, CapabilityInvocationGrant] | None = None
    provider_invocation_admitted_at: datetime | None = None
    model_configuration_revision: int | None = None
    # Temporary, runtime-owned migration escape hatch. Production callers
    # default to D3 enforcement; only inventoried direct adapters may set this.
    allow_legacy_model_without_invocation_grant: bool = False
    read_budget: AgentReadBudget | None = None
    # The actual trigger is separate from the original conversation owner.
    trigger_event: InboundEvent | None = None
    # Observation only: exact managed Run lineage, never execution authority.
    monitoring_parent_invocation_id: str | None = None
    # Executor-owned after one exact native approval; never model inputs.
    approved_host_command: HostCommandPlan | None = None
    assert_host_command_authorized: Callable[[], None] | None = None
    # Native runner proof of the displayed scope and executor fence for one public read.
    public_web_conversation_confirmed: bool = False
    assert_public_web_authorized: Callable[[ToolExecutionRequest], int] | None = None
    # Local executor fence, never serialized or supplied by the model.
    _project_create_hold: Callable | None = None

    def __post_init__(self) -> None:
        if self.read_budget is not None and (
            self.read_budget.run_id != self.run_id
            or self.read_budget.invocation_id != self.invocation_id
        ):
            raise ValueError("read budget does not match the host invocation")
        if self.model_generation is not None and self.model_generation < 0:
            raise ValueError("model_generation must be non-negative")
        if self.logical_work_thread is not None and not isinstance(
            self.logical_work_thread,
            LogicalWorkThreadRef,
        ):
            raise TypeError("logical_work_thread must be a runtime-owned ref")
        if self.caller_binding is not None:
            if (
                self.caller_binding.run_id is not None
                and self.caller_binding.run_id != self.run_id
            ):
                raise ValueError("caller binding run does not match context")
            if (
                self.caller_binding.invocation_id is not None
                and self.caller_binding.invocation_id != self.invocation_id
            ):
                raise ValueError("caller binding invocation does not match context")
            expected = self.logical_work_thread
            if expected is not None and (
                self.caller_binding.logical_thread_id != expected.thread_id
                or self.caller_binding.logical_thread_generation
                != expected.generation
            ):
                raise ValueError("caller binding logical thread does not match context")
        if self.provider_invocation_admitted_at is not None and (
            self.provider_invocation_admitted_at.tzinfo is None
            or self.provider_invocation_admitted_at.utcoffset() is None
        ):
            raise ValueError("provider invocation admission time must be timezone-aware")

    def is_cancelled(self) -> bool:
        return self.cancellation_check()

    def read_payload_budget_bytes(self, maximum: int = 16384) -> int:
        return min(maximum, self.read_budget.maximum_payload_bytes) if self.read_budget is not None else min(maximum, 16384)

    def begin_effect(self) -> str | None:
        return self.effect_gate()

    def execution_caller_binding(self) -> ToolExecutionCallerBinding:
        if self.caller_binding is not None:
            return self.caller_binding
        adapter = self.source.adapter.casefold()
        module = (self.source.module_id or "").casefold()
        if self.logical_work_thread is not None:
            origin_kind = ToolExecutionOriginKind.MODEL
        elif "schedule" in adapter or "schedule" in module:
            origin_kind = ToolExecutionOriginKind.AUTOMATION
        elif "yichen" in adapter:
            origin_kind = ToolExecutionOriginKind.YICHEN
        elif "native" in adapter or "frontend" in adapter:
            origin_kind = ToolExecutionOriginKind.UI
        else:
            origin_kind = ToolExecutionOriginKind.LEGACY
        thread = self.logical_work_thread
        model_bound = origin_kind == ToolExecutionOriginKind.MODEL
        return ToolExecutionCallerBinding(
            origin_kind=origin_kind,
            run_id=self.run_id if model_bound else None,
            invocation_id=self.invocation_id if model_bound else None,
            source_adapter=self.source.adapter,
            source_instance_id=self.source.instance_id,
            logical_thread_id=(thread.thread_id if thread is not None else None),
            logical_thread_generation=(
                thread.generation if thread is not None else None
            ),
            thread_bound=thread is not None,
            trusted_binding_ref=(
                None
                if model_bound
                else (
                    f"source:{self.source.adapter}:"
                    f"{self.source.instance_id}:{self.session.session_id}"
                )
            ),
        )

    def authorize_confirmation(
        self,
        request: ToolExecutionRequest,
    ) -> bool:
        if self.confirmation_grant is None:
            return False
        if self.consume_confirmation_grant is None:
            return False
        return self.consume_confirmation_grant(request)


@dataclass(frozen=True, slots=True)
class CapabilityHandlerResult:
    """Trusted handler output with an optional deterministic terminal response."""

    output: Any
    terminal_response_text: str | None = None
    effect_receipt: ToolEffectReceipt | None = None
    capture_tool_id: YichenCaptureToolId | None = None
    protocol_continuation: ProtocolToolContinuation | None = None
    model_attachments: tuple[ToolModelAttachment, ...] = ()

    def __post_init__(self) -> None:
        validate_tool_model_attachments(self.model_attachments)
        if self.protocol_continuation is not None and (
            not isinstance(self.protocol_continuation, ProtocolToolContinuation)
            or not self.protocol_continuation.host_issued
        ):
            raise ValueError("protocol continuation must be issued by the installed owner")
        if self.capture_tool_id is not None and (
            not isinstance(self.capture_tool_id, str)
            or self.capture_tool_id not in YICHEN_CAPTURE_ATTACHMENT_MARKERS
        ):
            raise ValueError("capture_tool_id is invalid")
        text = self.terminal_response_text
        if text is not None and (
            text != text.strip()
            or not text
            or len(text) > 2_048
            or any(ord(character) < 32 and character not in "\n\t" for character in text)
        ):
            raise ValueError("terminal_response_text is invalid")


class CapabilityHandler(Protocol):
    def execute(
        self,
        arguments: dict[str, Any],
        context: ToolExecutionContext,
    ) -> Any | CapabilityHandlerResult: ...


class CapabilityGuard(Protocol):
    def evaluate(
        self,
        request: ToolExecutionRequest,
        definition: CapabilityDefinition,
        context: ToolExecutionContext,
    ) -> CapabilityPolicyDecision: ...


@dataclass(frozen=True, slots=True)
class CapabilityRegistration:
    definition: CapabilityDefinition
    handler: CapabilityHandler
    guard: CapabilityGuard | None = None
    manual_confirmation_only: bool = False


class CapabilityProvider(Protocol):
    provider_id: str

    def load(self) -> tuple[CapabilityRegistration, ...]: ...


class StaticCapabilityProvider:
    def __init__(
        self,
        provider_id: str,
        registrations: tuple[CapabilityRegistration, ...],
    ) -> None:
        if not provider_id.strip():
            raise ValueError("provider_id cannot be empty")
        self.provider_id = provider_id
        self._registrations = registrations

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return self._registrations
