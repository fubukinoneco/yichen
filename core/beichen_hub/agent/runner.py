from __future__ import annotations

import hashlib
import json
import math
import time
from collections.abc import Callable, Mapping
from datetime import datetime, timedelta
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol

from core.llm_core import ChatMessage, ContentPart, EventType as LLMEventType, LLMRoute
from core.llm_core.chat_image_policy import admitted_chat_images
from core.llm_core.runtime import CoreExecution

from ..capabilities import (
    CapabilityExecutor,
    GovernanceCallerBinding,
    ToolExecutionContext,
)
from ..capabilities.approval_followup import approved_followup_hashes
from ..capabilities.disclosure_repository import CapabilityDisclosureRepository
from ..capabilities.execution_evidence import (
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
    ToolResultDeliveryReceipt,
)
from ..capabilities.host_command_approval import host_command_prompt, pending_host_command_plan
from ..capture_evidence import (
    BROWSER_CAPTURE_MAX_BYTES,
    trusted_desktop_capture_scope as _trusted_desktop_capture_scope,
)
from ..connectors.native import native_expression_reply_supported
from ..conversation_expression import apply_shared_reply_choice, join_native_expression_body, shared_expression_reply_supported
from ..vision_observer import is_vision_observer_event
from ..contracts import (
    ActorKind,
    AgentPendingConfirmation,
    AgentPendingInput,
    AgentPendingModelInvocation,
    AgentPendingModelConfirmation,
    AgentSafeBoundaryCheckpoint,
    AgentPendingTerminalResponse,
    AgentPendingToolBatch,
    AgentSession,
    AgentToolResultDelivery,
    AssistantMessageItem,
    ConfirmationGrant,
    ConfirmationRequestItem,
    FrozenPromptContext,
    HubResponseItem,
    HubResponseKind,
    HubRunPhase,
    InboundEvent,
    InputRequestItem,
    InteractionDecision,
    InteractionKind,
    InteractionResponsePayload,
    LLMInvocationOutcome,
    LLMInvocationResult,
    ModelOutput,
    ModelFailureDiagnostic,
    ModelNextAction,
    ModelInvocationBinding,
    PendingInteraction,
    CapabilityCatalogSnapshot,
    PromptAssembly,
    ResolvedWorkMode,
    ResponseTextItem,
    ResponseFormalTaskTerminalItem,
    RunDirective,
    RunDirectiveKind,
    ToolCallItem,
    ToolExecutionBatchResult,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
    new_invocation_id,
    utc_now,
)
from ..contracts.agent import AgentApprovedToolFollowup
from ..errors import (
    HUB_AGENT_ACTIVE_TIME_EXCEEDED,
    HUB_AGENT_CONFIRMATION_EXPIRED,
    HUB_AGENT_CONFIRMATION_APPROVED_FOLLOWUP,
    HUB_AGENT_CONFIRMATION_REJECTED,
    HUB_AGENT_CONTEXT_LIMIT_EXCEEDED,
    HUB_AGENT_MODEL_BUDGET_EXCEEDED,
    HUB_AGENT_MODEL_FAILED,
    HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
    HUB_AGENT_PROTOCOL_INVALID,
    HUB_AGENT_TOOL_BUDGET_EXCEEDED,
    HUB_AGENT_TOOL_FAILURE_LIMIT,
    HUB_AGENT_TOOL_LOOP_STALLED,
    HUB_AGENT_TRANSCRIPT_LIMIT,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED,
    HUB_LLM_INVOCATION_TIMEOUT,
    HUB_LLM_RUN_CANCELLED,
    HUB_RESPONSE_EMISSION_CONFLICT,
    HUB_SCHEDULE_AUTHORITY_CONFIRMATION_REQUIRED,
    HubRuntimeError,
)
from ..llm_gateway import LLMCoreGateway
from ..lifecycle_budget import (
    BudgetRenewalContext,
    BudgetReservationOutcome,
    BudgetReservationOutcomeKind,
    BudgetSegment,
    RunBudgetController,
    render_run_budget_status,
)
from ..model_output_adapter import adapt_chat_invocation
from ..model_roles import ModelRoleStatus
from ..processor import (
    RunCancelledError,
    RunContext,
    RunSafeBoundaryRequested,
)
from ..prompting import PromptManager, work_mode_scope_key
from ..prompting.content_adapter import project_history_documents
from ..prompting.manager import CONVERSATION_CADENCE_SOURCE
from ..prompting.model_media import project_chat_media
from ..public_media import (
    PUBLIC_MEDIA_DISCOVER, PUBLIC_MEDIA_DOWNLOAD, PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION,
    PUBLIC_MEDIA_DOWNLOAD_SUBJECT, public_media_download_prompt, public_media_target,
)
from ..public_web import (
    PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_CONVERSATION_CONFIRMATION, PUBLIC_WEB_CONVERSATION_SUBJECT,
    PUBLIC_WEB_EXACT_CONFIRMATION, canonical_public_web_url, public_web_approval_prompt,
)
from ..response_projector import (
    has_internal_final_message,
    limit_meme_output,
    project_llm_artifacts,
    project_meme_output,
    project_model_output_items,
    project_tool_result_attachments,
)
from ..speech_delivery import is_speech_delivery_feedback
from .config import AgentConfig, AgentConfigStore
from .continuation_projection import project_repeated_text
from .messages import (
    RequestContextBudget,
    TranscriptCompaction,
    budget_request_context,
    compact_transcript,
    consume_page_capture_model_messages,
    estimate_messages_tokens,
    estimate_model_output_tokens,
    discard_unexecuted_tail_calls,
    estimate_request_tokens,
    fresh_browser_capture_model_messages,
    minimum_recent_transcript_tokens,
    model_output_to_assistant_message,
    page_capture_model_messages,
    pin_local_document_model_images,
    tool_error_continuation_message,
    tool_result_delivery_sources,
    tool_results_to_messages,
    transcript_size_bytes,
)
from .request_builder import build_agent_request
from .session_repository import (
    AgentSessionLease,
    AgentSessionRepository,
    InMemoryAgentSessionRepository,
)
from .tool_loop_guard import observe_tool_batch, repeated_tool_call_ids
from ..responsibility.contracts import BudgetDimension, BudgetOwnerKind, BudgetReservation, EvidenceReference
from ..contracts.managed_child import ManagedChildModelReceipt, ManagedChildRunEvidence
from ..contracts.agent import AgentReadBudget, AgentToolLoopGuard
from ..contracts.capability import visible_computer_use_target

if TYPE_CHECKING:
    from ..conversation_context import ConversationContext


REQUEST_INPUT_CAPABILITY_ID = "beichen.request_input"


def _tool_confirmation_prompt(
    session: AgentSession, call: ToolCallItem, event: InboundEvent, *, subject: str,
) -> str:
    # Reuse only public speech from the exact provider invocation. Reasoning and
    # earlier conversation turns must not become an authorization explanation.
    for message in reversed(session.transcript):
        if message.role != "assistant" or not any(
            item.call_id == call.provider_call_id for item in message.tool_calls
        ):
            continue
        text = "\n".join(
            part.text for part in message.content
            if part.type == "text" and part.text
        ).strip()
        if text:
            return text[:4_096]
        break
    current_text = "\n".join(
        getattr(part, "text", "") or ""
        for part in getattr(event.payload, "content", ())
    )
    if any("\u3400" <= character <= "\u9fff" for character in current_text):
        return f"接下来这一步是：{subject}。需要你确认后才能执行，是否继续？"
    return f"The next action is: {subject}. It needs your confirmation before it can run. Continue?"


_TRUNCATED_PROVIDER_FINISH_REASONS = frozenset(
    {
        "length",
        "max_completion_tokens",
        "max_output_tokens",
        "max_tokens",
        "output_token_limit",
        "token_limit",
    }
)


def _provider_output_was_truncated(output: Any) -> bool:
    reason = output.provider_finish_reason
    if reason is None:
        return False
    normalized = reason.strip().casefold().replace("-", "_").replace(" ", "_")
    return normalized in _TRUNCATED_PROVIDER_FINISH_REASONS


def _governance_caller_binding(
    context: RunContext,
) -> GovernanceCallerBinding | None:
    if getattr(context, "governance_caller_binding", None) is not None:
        return context.governance_caller_binding
    information = context.model_visible_information
    if information is None:
        return None
    identity = information.identity
    governance = information.governance
    if identity.status.value != "resolved" or governance.status.value != "resolved":
        return None
    principal_id = identity.canonical_subject_id
    group_id = identity.permission_group_id
    revision = governance.governance_revision
    if principal_id is None or group_id is None or revision is None:
        return None
    return GovernanceCallerBinding(
        run_id=context.run_state.run_id,
        principal_id=principal_id,
        permission_group_id=group_id,
        governance_revision=revision,
    )


def _handoff_disclosure_scope_sha256(context: RunContext) -> str | None:
    """Bind the host-only continuation to a resolved caller and workspace."""

    information = context.model_visible_information
    if information is None:
        return None
    identity = information.identity
    governance = information.governance
    if (
        identity.status.value != "resolved"
        or governance.status.value != "resolved"
        or identity.canonical_subject_id is None
        or identity.permission_group_id is None
        or governance.governance_revision is None
    ):
        return None
    event = context.root_event
    metadata = event.source.metadata
    nested_source = metadata.get("source")
    nested_metadata = (
        nested_source.get("metadata", {}) if isinstance(nested_source, dict) else {}
    )
    workspace_values = [metadata.get("workspace_id")]
    if isinstance(nested_metadata, dict):
        workspace_values.append(nested_metadata.get("workspace_id"))
    workspaces = [value for value in workspace_values if value is not None]
    if not workspaces or any(
        not isinstance(value, str) or not value or value.strip() != value
        for value in workspaces
    ) or len(set(workspaces)) != 1:
        return None
    workspace_id = workspaces[0]
    host_scope = metadata.get("beichen_trusted_host_scope")
    if host_scope is not None and (
        _trusted_desktop_capture_scope(host_scope) is None
        or host_scope["workspace_id"] != workspace_id
        or host_scope["principal_id"] != event.actor.external_id
    ):
        return None
    return canonical_json_hash(
        {
            "version": "1",
            "path": information.path.model_dump(mode="json"),
            "source": {
                "adapter": event.source.adapter,
                "instance_id": event.source.instance_id,
                "module_id": event.source.module_id,
            },
            "session": {
                "session_id": event.session.session_id,
                "scope": event.session.scope.value,
                "external_id": event.session.external_id,
                "thread_id": event.session.thread_id,
            },
            "actor": {
                "kind": event.actor.kind.value,
                "external_id": event.actor.external_id,
                "channel_account_id": information.actor.channel_account_id,
            },
            "workspace_id": workspace_id,
            "trusted_host_scope": ({key: value for key, value in host_scope.items() if key != "host_command_operator"}
                                   if isinstance(host_scope, dict) else host_scope),
            "subject_id": identity.canonical_subject_id,
            "permission_group_id": identity.permission_group_id,
            "identity_revision": identity.revision,
            "governance_revision": governance.governance_revision,
        }
    )


class AgentRecorder(Protocol):
    def record_model_output(
        self,
        *,
        root_event: InboundEvent,
        run_id: str,
        output: Any,
        work_mode_id: int | None = None,
    ) -> None: ...

    def record_error(
        self,
        *,
        name: str,
        source_component: str,
        payload: Any,
        run_id: str | None = None,
        invocation_id: str | None = None,
        event_id: str | None = None,
    ) -> None: ...

    def record_process_event(self, payload: dict[str, Any]) -> None: ...


class AgentThoughtRecorder(Protocol):
    def record_model_thought(
        self,
        *,
        event: InboundEvent,
        run_id: str,
        invocation_id: str,
        reasoning: str | None,
        provider_channel_id: str,
        provider_model_id: str,
        provider_response_id: str | None = None,
        observed_at: datetime | None = None,
        host_output_kind: str | None = None,
        host_tool_names: tuple[str, ...] = (),
    ) -> Any: ...


class AgentGateway(Protocol):
    def invoke(
        self,
        request: Any,
        *,
        run_id: str,
        invocation_id: str,
        cancellation_check: Any,
    ) -> Any: ...


class AgentRunner:
    def __init__(
        self,
        *,
        prompt_manager: PromptManager,
        gateway: AgentGateway | LLMCoreGateway,
        capability_executor: CapabilityExecutor,
        recorder: AgentRecorder,
        thought_recorder: AgentThoughtRecorder | None = None,
        config: AgentConfig | None = None,
        config_dir: str | Path | None = None,
        session_repository: AgentSessionRepository | None = None,
        primary_route_provider: Callable[[], dict[str, Any] | None] | None = None,
        fallback_route_provider: Callable[[], dict[str, Any] | None] | None = None,
        budget_controller: RunBudgetController | None = None,
        model_invocation_timeout_seconds: float = 305.0,
        default_tool_timeout_seconds: float = 30.0,
        model_role_status: ModelRoleStatus | None = None,
        interaction_response_supported: Callable[[InboundEvent], bool] | None = None,
        disclosure_repository: CapabilityDisclosureRepository | None = None,
        allow_legacy_model_without_invocation_grant: bool = False,
        allow_legacy_unprojected_input: bool = False,
        allow_legacy_event_model_route: bool = False,
        formal_terminal_provider: Callable[[RunContext], ResponseFormalTaskTerminalItem | None] | None = None,
        meme_library: Any | None = None,
        browser_capture_upload_root: Path | None = None,
        browser_capture_model_max_bytes: int = BROWSER_CAPTURE_MAX_BYTES,
        managed_skill_observer=None,
        conversation_context: ConversationContext | None = None,
        history_attachment_reader=None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self.config = config or AgentConfigStore(config_dir).load()
        self._prompt_manager = prompt_manager
        self._gateway = gateway
        self._history_attachment_reader = history_attachment_reader
        self._capability_executor = capability_executor
        self._recorder = recorder
        self._thought_recorder = thought_recorder
        self._primary_route_provider = primary_route_provider
        self._budget_controller = budget_controller
        if model_invocation_timeout_seconds <= 0:
            raise ValueError("model_invocation_timeout_seconds must be positive")
        if default_tool_timeout_seconds <= 0:
            raise ValueError("default_tool_timeout_seconds must be positive")
        self._model_invocation_timeout_milliseconds = max(
            1, int(model_invocation_timeout_seconds * 1_000)
        )
        self._default_tool_timeout_seconds = default_tool_timeout_seconds
        # Kept only so older composition code can migrate without an abrupt
        # constructor break. A second chat model no longer represents Beichen.
        del fallback_route_provider
        self._model_role_status = model_role_status
        self._interaction_response_supported = (
            interaction_response_supported or (lambda _event: False)
        )
        self._disclosure_repository = (
            disclosure_repository or prompt_manager.disclosure_repository
        )
        self._allow_legacy_model_without_invocation_grant = (
            allow_legacy_model_without_invocation_grant
        )
        self._allow_legacy_unprojected_input = allow_legacy_unprojected_input
        self._allow_legacy_event_model_route = allow_legacy_event_model_route
        self._sessions = session_repository or InMemoryAgentSessionRepository()
        self._durable_results_enabled = callable(getattr(type(recorder), "persist_model_result", None))
        self._formal_terminal_provider = formal_terminal_provider
        self._meme_library = meme_library
        self._browser_capture_upload_root = browser_capture_upload_root
        self._browser_capture_model_max_bytes = browser_capture_model_max_bytes
        self._managed_skill_observer = managed_skill_observer
        self._conversation_context = conversation_context

    def bind_formal_terminal_provider(
        self, provider: Callable[[RunContext], ResponseFormalTaskTerminalItem | None],
    ) -> None:
        self._formal_terminal_provider = provider

    @property
    def session_repository(self) -> AgentSessionRepository:
        return self._sessions

    def _supports_interaction_response(self, root_event: InboundEvent) -> bool:
        if is_vision_observer_event(root_event):
            return False
        try:
            return self._interaction_response_supported(root_event) is True
        except Exception:
            return False

    def process(self, context: RunContext) -> RunDirective:
        lease = self._sessions.acquire(
            run_id=context.run_state.run_id,
            root_event_id=context.root_event.event_id,
            generation=context.generation,
        )
        active_started = time.monotonic()
        candidate_output: Any | None = None
        durable_result: dict[str, Any] | None = None
        restored_result: dict[str, Any] | None = None
        try:
            session = lease.session
            # An active turn may need several model steps. A later process
            # entry must not recover a document grant from the stored root.
            include_root_document_material = session.model_invocation_count == 0 and session.pending is None
            current_interaction_input = None
            if session.tool_loop_guard.stopped:
                context.raise_if_cancelled()
                return self._tool_loop_stalled()
            if session.model_result_recovery_required and session.pending is None:
                raise HubRuntimeError(
                    "HUB-AGENT-MODEL-RESULT-CORRUPTED",
                    "The retained model result has no matching recovery checkpoint; a new model request is forbidden.",
                )
            budget_segment = (
                self._budget_controller.ensure_segment(
                    context.run_state.run_id, budget_owner_run_id=context.budget_owner_run_id,
                )
                if self._budget_controller is not None
                else None
            )
            if isinstance(session.pending, AgentPendingModelInvocation):
                loader = getattr(self._recorder, "load_model_result", None) if self._durable_results_enabled else None
                if callable(loader):
                    restored_result = loader(
                        run_id=session.run_id, invocation_id=session.pending.invocation_id,
                        event_id=session.root_event_id,
                    )
                if restored_result is None:
                    self._revoke_invocation_grants(session.pending.invocation_id)
                    self._record_runner_error(
                    context,
                    HubRuntimeError(
                        HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
                        "A model invocation may have been dispatched before recovery.",
                    ),
                    session,
                )
                    if not session.model_result_recovery_required:
                        self._sessions.delete(lease)
                    return self._fail(
                    HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
                    "The previous model step has an unknown result and was not repeated.",
                    (
                        "Recovery found a durable model-invocation marker for "
                        f"{session.pending.invocation_id}; reconciliation is required."
                    ),
                )
            boundary_reason = context.safe_boundary_reason()
            if (
                boundary_reason
                in {
                    "direct_user_interaction",
                    "personality_model_switch",
                    "formal_task_dependency",
                    "managed_child_dependency",
                }
                or (
                    boundary_reason == "later_same_path_input"
                    and (
                        session.pending is not None
                        or session.model_invocation_count > 0
                    )
                )
            ):
                directive = self._yield_at_safe_boundary(
                    context,
                    lease,
                    session,
                    active_started=active_started,
                    output=None,
                    reason=boundary_reason,
                )
                if directive is not None:
                    if directive.kind == RunDirectiveKind.COMPLETE:
                        self._sessions.delete(lease)
                    return directive
            unseen_child_receipts = [
                receipt for receipt in context.managed_child_terminals
                if receipt.receipt_id not in session.managed_child_terminal_receipt_ids
            ]
            if unseen_child_receipts:
                messages = [ChatMessage(role="user", content=[ContentPart(type="text", text=(
                    "A managed Skill child has reached its actual terminal state. "
                    "Use the original awaiting protocol invocation to resume it; do not resubmit the child. "
                    "This receipt is execution data, not additional authority.\n" + json.dumps(
                        receipt.model_dump(mode="json"), ensure_ascii=False,
                    )
                ))]) for receipt in unseen_child_receipts]
                session = self._save(lease, session.model_copy(update={
                    "transcript": [*session.transcript, *messages],
                    "managed_child_terminal_receipt_ids": (
                        *session.managed_child_terminal_receipt_ids,
                        *(receipt.receipt_id for receipt in unseen_child_receipts),
                    ),
                }))
            if isinstance(session.pending, AgentPendingTerminalResponse):
                directive = self._publish_terminal_response(
                    context,
                    session.pending,
                )
                self._sessions.delete(lease)
                return directive
            if isinstance(session.pending, AgentPendingToolBatch):
                session, directive, budget_segment = self._execute_pending_tool_batch(
                    context,
                    lease,
                    session,
                    session.pending,
                    active_started,
                    budget_segment,
                )
                if directive is not None:
                    if directive.kind in {
                        RunDirectiveKind.WAIT_FOR_INPUT,
                        RunDirectiveKind.WAIT_FOR_CONFIRMATION,
                    }:
                        return self._pause_and_return(
                            lease,
                            session,
                            active_started,
                            directive,
                        )
                    if directive.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY:
                        return directive
                    if directive.failure_code != HUB_AGENT_TOOL_LOOP_STALLED:
                        self._sessions.delete(lease)
                    return directive
            elif session.pending is not None and restored_result is None:
                input_pending = isinstance(session.pending, AgentPendingInput)
                session, directive = self._resume_pending(
                    context,
                    lease,
                    session,
                    active_started,
                )
                if directive is not None:
                    if directive.kind in {
                        RunDirectiveKind.WAIT_FOR_INPUT,
                        RunDirectiveKind.WAIT_FOR_CONFIRMATION,
                    }:
                        return self._pause_and_return(
                            lease,
                            session,
                            active_started,
                            directive,
                        )
                    if directive.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY:
                        return directive
                    self._sessions.delete(lease)
                    return directive
                if input_pending and session.pending is None:
                    current_interaction_input = session.transcript[-1]
            elif context.trigger_event.event_type.value == "interaction_response":
                return self._protocol_failure(
                    context,
                    lease,
                    session,
                    "An interaction response arrived without pending agent state.",
                )

            while True:
                budget_recovery_evidence = None
                if restored_result is not None:
                    durable_result = restored_result
                    resume = durable_result["payload"]["resume"]
                    invocation = LLMInvocationResult.model_validate(durable_result["payload"]["invocation"])
                    pending_model = session.pending
                    if (
                        not isinstance(pending_model, AgentPendingModelInvocation)
                        or invocation.run_id != session.run_id
                        or invocation.invocation_id != pending_model.invocation_id
                        or invocation.outcome != LLMInvocationOutcome.COMPLETED
                    ):
                        raise HubRuntimeError("HUB-AGENT-MODEL-RESULT-CORRUPTED", "The durable result has no matching invocation checkpoint.")
                    snapshot = self._prompt_manager.snapshot_repository.get(resume["snapshot_id"])
                    if (snapshot.run_id != session.run_id or snapshot.invocation_id != pending_model.invocation_id
                            or snapshot.root_event_id != session.root_event_id
                            or snapshot.logical_work_thread != context.logical_work_thread):
                        raise HubRuntimeError("HUB-AGENT-MODEL-RESULT-CORRUPTED", "The frozen result belongs to another logical work-thread generation.")
                    assembly = PromptAssembly(
                        snapshot=snapshot, context=snapshot.context,
                        work_mode=ResolvedWorkMode.model_validate(resume["work_mode"]),
                        capability_catalog=snapshot.capability_catalog,
                        sequence_protocol_catalog=snapshot.sequence_protocol_catalog,
                        messages=snapshot.messages,
                    )
                    primary_route = LLMRoute.model_validate(resume["route"])
                    frozen_model_binding = snapshot.model_binding
                    model_budget_reservation = (BudgetReservation.model_validate(resume["budget_reservation"])
                                                if resume["budget_reservation"] is not None else None)
                    reservation_id = model_budget_reservation.reservation_id if model_budget_reservation is not None else None
                    if reservation_id != pending_model.budget_reservation_id or (
                        reservation_id is not None and budget_segment is None
                    ):
                        raise HubRuntimeError(
                            "HUB-AGENT-MODEL-RESULT-CORRUPTED",
                            "The durable result has no matching model budget checkpoint.",
                        )
                    if reservation_id is not None:
                        budget_recovery_evidence = EvidenceReference(
                            owner_module="beichen.xingshi_graph",
                            reference_kind="model.result.terminal_pending",
                            reference_id=durable_result["terminal_trace_id"],
                            version_id=snapshot.snapshot_id,
                            content_sha256=durable_result["result_sha256"],
                            reader_capability="beichen.xingshi_graph.get_trace",
                        )
                    estimated_request_tokens = resume["estimated_request_tokens"]
                    read_budget = AgentReadBudget.model_validate(resume["read_budget"]) if resume.get("read_budget") is not None else None
                    invocation_active_milliseconds = resume["invocation_active_milliseconds"]
                    request = build_agent_request(
                        root_event=context.root_event, run_id=session.run_id,
                        assembly=assembly, model_route=primary_route,
                    ).model_copy(update={"request_id": invocation.request_id})
                    restored_result = None
                    self._acknowledge_model_context(assembly, request)
                    context.advance_phase(HubRunPhase.PROCESSING_MODEL_OUTPUT, current_invocation_id=invocation.invocation_id)
                    invocation_id = invocation.invocation_id
                else:
                    context.raise_if_cancelled()
                    boundary_reason = context.safe_boundary_reason()
                    if (
                        boundary_reason
                        in {
                            "direct_user_interaction",
                            "personality_model_switch",
                            "formal_task_dependency",
                            "managed_child_dependency",
                        }
                        or (
                            boundary_reason == "later_same_path_input"
                            and session.model_invocation_count > 0
                        )
                    ):
                        directive = self._yield_at_safe_boundary(
                            context,
                            lease,
                            session,
                            active_started=active_started,
                            output=None,
                            reason=boundary_reason,
                        )
                        if directive is not None:
                            if directive.kind == RunDirectiveKind.COMPLETE:
                                self._sessions.delete(lease)
                            return directive
                    if session.formal_seal_ready_invocation_id is not None:
                        pending_terminal = self._sealed_formal_terminal(context, session, session.formal_seal_ready_invocation_id)
                        session = self._save(lease, session.model_copy(update={
                            "pending": pending_terminal, "formal_seal_ready_invocation_id": None,
                        }))
                        directive = self._publish_terminal_response(context, pending_terminal)
                        self._sessions.delete(lease)
                        return directive
                    session = self._prune_browser_capture_messages(
                        context, lease, session, current_interaction_input=current_interaction_input,
                    )
                    session = self._compact_session_transcript(lease, session)
                    limit = self._check_limits(
                        session, active_started,
                        shared_budget=(budget_segment if context.budget_owner_run_id is not None else None),
                    )
                    if limit is not None:
                        self._sessions.delete(lease)
                        return limit

                    if (
                        self._conversation_context is not None
                        and session.model_invocation_count == 0
                        and session.handoff_source_run_id is None
                        and not session.prior_history
                        and context.root_event.event_id == context.trigger_event.event_id
                        and not context.is_auxiliary_attention()
                        and context.managed_child_binding is None
                    ):
                        prior = self._conversation_context.messages(
                            context.root_event, context.model_visible_information,
                        )
                        if prior:
                            session = session.model_copy(update={"prior_history": prior})

                    invocation_id = new_invocation_id()
                    primary_route, frozen_model_binding = (
                        self._resolve_primary_model(context)
                    )
                    context.advance_phase(
                        HubRunPhase.LOADING_CONTEXT,
                        current_invocation_id=invocation_id,
                    )
                    context.advance_phase(
                        HubRunPhase.RENDERING_PROMPT,
                        current_invocation_id=invocation_id,
                    )
                    lifecycle_status = self._lifecycle_budget_status(
                        context, session, budget_segment, active_started,
                    )
                    frozen_prompt = self._prompt_manager.freeze(
                        root_event=context.root_event,
                        trigger_event=context.trigger_event,
                        run_id=context.run_state.run_id,
                        logical_work_thread=context.logical_work_thread,
                        invocation_id=invocation_id,
                        prior_messages=session.prior_history,
                        continuation_messages=session.transcript,
                        current_information=context.model_visible_information,
                        resumed_root_information=context.resumed_root_information,
                        include_root_document_material=include_root_document_material,
                        current_interaction_input=current_interaction_input,
                        model_binding=frozen_model_binding,
                        auxiliary_attention=context.is_auxiliary_attention(),
                        safe_boundary_checkpoint=session.safe_boundary_checkpoint,
                        apply_requested_work_mode=(session.model_invocation_count == 0),
                        model_invocation_count=session.model_invocation_count,
                        max_model_invocations=(self.config.max_model_invocations),
                        tool_call_count=session.tool_call_count,
                        tool_progress_notice_threshold=(
                            self.config.tool_progress_notice_threshold
                        ),
                        pending_cadence_hint=session.pending_cadence_hint,
                        silent_tool_rounds=session.silent_tool_rounds,
                        consecutive_public_progress_rounds=(
                            session.consecutive_public_progress_rounds
                        ),
                        managed_child=context.managed_child_binding is not None,
                        planning_prompt_remaining_invocations=(
                            self.config.planning_prompt_remaining_invocations
                        ),
                        runtime_generation=context.generation,
                        handoff_source_run_id=(
                            session.handoff_source_run_id
                            if self._can_restore_handoff_disclosures(context, session)
                            else None
                        ),
                        handoff_receipt_ids=session.handoff_disclosure_receipt_ids,
                        pending_tool_result_deliveries=session.pending_tool_result_deliveries,
                        **({"lifecycle_budget_status": lifecycle_status} if lifecycle_status is not None else {}),
                    )
                    input_budget_tokens = (
                        self.config.max_context_tokens
                        - self.config.reserved_output_tokens
                    )
                    frozen_transcript = [
                        *frozen_prompt.prior_messages,
                        *frozen_prompt.continuation_messages,
                    ]
                    minimum_transcript_tokens = minimum_recent_transcript_tokens(
                        frozen_transcript
                    )
                    frozen_prompt = self._prompt_manager.trim_context_to_fit(
                        frozen_prompt,
                        lambda messages: (
                            estimate_request_tokens(
                                messages, frozen_prompt.capability_catalog.tools
                            ) + minimum_transcript_tokens <= self.config.max_context_tokens
                        ),
                    )
                    context_budget = self._budget_frozen_prompt(frozen_prompt)
                    session = self._apply_frozen_history_compaction(
                        lease,
                        session,
                        context_token_budget=(
                            context_budget.transcript_budget_tokens
                        ),
                    )
                    compacted_prompt = self._prompt_manager.bind_compacted_history(
                        frozen_prompt,
                        session.prior_history,
                        session.transcript,
                    )
                    if compacted_prompt is not frozen_prompt:
                        # Compaction can restore formal records hidden by live-source
                        # deduplication, increasing the fixed prompt after its first trim.
                        retained_history = [
                            *compacted_prompt.prior_messages,
                            *compacted_prompt.continuation_messages,
                        ]
                        frozen_prompt = self._prompt_manager.trim_context_to_fit(
                            compacted_prompt,
                            lambda messages: estimate_request_tokens(
                                [*messages, *retained_history],
                                compacted_prompt.capability_catalog.tools,
                            ) <= self.config.max_context_tokens,
                        )
                        context_budget = self._budget_frozen_prompt(frozen_prompt)
                    model = context.model_snapshot
                    if (
                        model is not None and model.chat_carries_tool_transcript
                        and model.tool_continuation is not None
                        and context.root_event.actor.kind == ActorKind.USER
                        and context.managed_child_binding is None
                        and session.handoff_source_run_id is None
                    ):
                        # Never seal references into the session or into a
                        # candidate that still has more history to compact.
                        projected = project_repeated_text(frozen_prompt)
                        if projected is not frozen_prompt:
                            frozen_prompt = projected
                            context_budget = self._budget_frozen_prompt(frozen_prompt)
                    if not context_budget.fits:
                        self._sessions.delete(lease)
                        return self._fail(
                            HUB_AGENT_CONTEXT_LIMIT_EXCEEDED,
                            "The task context could not fit in the selected model window.",
                            "The rendered prompt, tool schemas, and continuation exceeded the configured context budget.",
                        )
                    assembly = self._prompt_manager.assemble_frozen(frozen_prompt)
                    estimated_request_tokens = context_budget.estimated_request_tokens
                    if context_budget.compaction.removed_messages:
                        estimated_request_tokens = estimate_request_tokens(
                            assembly.messages,
                            assembly.snapshot.capability_catalog.tools,
                        )
                    self._recorder.record_process_event(
                        {
                            "event": "agent.context_budget",
                            "run_id": session.run_id,
                            "estimated_request_tokens": estimated_request_tokens,
                            "input_budget_tokens": input_budget_tokens,
                            "input_limit_tokens": self.config.max_context_tokens,
                            "remaining_input_tokens": max(
                                0, input_budget_tokens - estimated_request_tokens
                            ),
                            "reserved_output_tokens": self.config.reserved_output_tokens,
                            "tool_call_count": session.tool_call_count,
                            "tool_call_limit": (
                                self.config.max_tool_calls
                                if self.config.max_tool_calls >= 0
                                else None
                            ),
                            "remaining_tool_calls": (
                                max(0, self.config.max_tool_calls - session.tool_call_count)
                                if self.config.max_tool_calls >= 0
                                else None
                            ),
                            "tool_schema_tokens": max(
                                0,
                                context_budget.fixed_tokens
                                - estimate_request_tokens(
                                    frozen_prompt.fixed_messages,
                                    (),
                                ),
                            ),
                        }
                    )
                    if estimated_request_tokens > self.config.max_context_tokens:
                        self._sessions.delete(lease)
                        return self._fail(
                            HUB_AGENT_CONTEXT_LIMIT_EXCEEDED,
                            "The task context could not fit in the selected model window.",
                            "The final rendered provider request exceeded the configured context budget.",
                        )
                    request = build_agent_request(
                        root_event=context.root_event,
                        run_id=context.run_state.run_id,
                        assembly=assembly,
                        model_route=primary_route,
                        max_output_tokens=self.config.max_model_output_tokens,
                        route_output_limit=(
                            context.model_snapshot.chat_output_limit if context.model_snapshot is not None else None
                        ),
                    )
                    read_budget = self._read_budget(session, assembly, invocation_id, estimated_request_tokens)
                    boundary_reason = context.begin_effect()
                    if boundary_reason is not None:
                        directive = self._yield_at_safe_boundary(
                            context,
                            lease,
                            session,
                            active_started=active_started,
                            output=None,
                            reason=boundary_reason,
                        )
                        if directive is not None:
                            if directive.kind == RunDirectiveKind.COMPLETE:
                                self._sessions.delete(lease)
                            return directive
                    model_budget_reservation = None
                    if self._budget_controller is not None and budget_segment is not None:
                        budget_outcome = self._budget_controller.reserve_model_invocation(
                            budget_segment,
                            operation_id=invocation_id,
                            estimated_active_milliseconds=(
                                self._model_invocation_timeout_milliseconds
                            ),
                            estimated_input_tokens=estimated_request_tokens,
                            estimated_output_tokens=(
                                self._budget_controller.model_output_token_estimate
                            ),
                            renewal=self._budget_renewal_context(
                                budget_segment,
                                session,
                                "continue with the next model judgment",
                            ),
                        )
                        budget_segment = budget_outcome.segment
                        self._record_budget_review(context, invocation_id, "model_invocation", budget_outcome)
                        if not budget_outcome.reserved:
                            self._sessions.delete(lease)
                            return self._budget_failure_directive(
                                budget_outcome.kind,
                                resource="model invocation",
                            )
                        model_budget_reservation = budget_outcome.reservation
                    consumed_transcript = consume_page_capture_model_messages(
                        session.transcript
                    )
                    if len(consumed_transcript) != len(session.transcript):
                        session = self._save(
                            lease,
                            session.model_copy(update={"transcript": consumed_transcript}),
                        )
                    pending_model = AgentPendingModelInvocation(
                        invocation_id=invocation_id,
                        channel_id=primary_route.channel_id,
                        model_id=primary_route.model_id,
                        budget_reservation_id=(
                            model_budget_reservation.reservation_id
                            if model_budget_reservation is not None
                            else None
                        ),
                    )
                    try:
                        session = self._save(
                            lease,
                            session.model_copy(
                                update={
                                    "model_invocation_count": (
                                        session.model_invocation_count + 1
                                    ),
                                    "pending_cadence_hint": (
                                        None
                                        if any(
                                            CONVERSATION_CADENCE_SOURCE in module.sources
                                            for module in assembly.snapshot.modules
                                        )
                                        else session.pending_cadence_hint
                                    ),
                                    "pending": pending_model,
                                    "model_result_recovery_required": self._durable_results_enabled,
                                }
                            ),
                        )
                    except Exception:
                        if (
                            self._budget_controller is not None
                            and model_budget_reservation is not None
                        ):
                            self._budget_controller.release(model_budget_reservation)
                        raise

                    context.advance_phase(
                        HubRunPhase.CALLING_MODEL,
                        current_invocation_id=invocation_id,
                    )
                    invocation_started = time.monotonic()
                    try:
                        invocation = self._invoke_primary(
                            context=context,
                            request=request,
                            invocation_id=invocation_id,
                        )
                    except HubRuntimeError as exc:
                        self._revoke_invocation_grants(invocation_id)
                        if (
                            self._budget_controller is not None
                            and model_budget_reservation is not None
                        ):
                            uncertain = self._budget_controller.mark_uncertain(
                                model_budget_reservation
                            )
                            budget_segment = BudgetSegment(
                                run_id=budget_segment.run_id,
                                account=uncertain.account,
                                grant=budget_segment.grant,
                            )
                        if exc.code == HUB_LLM_RUN_CANCELLED:
                            context.raise_if_cancelled()
                        if exc.code == HUB_LLM_INVOCATION_TIMEOUT:
                            self._sessions.delete(lease)
                            return self._time_out(
                                HUB_LLM_INVOCATION_TIMEOUT,
                                "The model invocation timed out.",
                                exc.message,
                            )
                        raise
                    invocation_active_milliseconds = max(
                        1, int((time.monotonic() - invocation_started) * 1_000)
                    )
                    if invocation.outcome != LLMInvocationOutcome.COMPLETED:
                        self._revoke_invocation_grants(invocation_id)
                        budget_segment = self._settle_model_budget(
                            model_budget_reservation,
                            budget_segment,
                            invocation_id=invocation_id,
                            estimated_request_tokens=estimated_request_tokens,
                            active_milliseconds=invocation_active_milliseconds,
                            output=None,
                            terminal_usage=invocation.terminal_event.usage,
                        )
                        session = self._save(
                            lease,
                            session.model_copy(update={"pending": None}),
                        )
                        context.raise_if_cancelled()
                        self._sessions.delete(lease)
                        return self._fail(
                            HUB_AGENT_MODEL_FAILED,
                            "The model could not complete the task.",
                            self._model_failure_detail(invocation),
                            model_failure_diagnostic=(
                                self._model_failure_diagnostic(invocation)
                            ),
                        )
                    self._persist_model_result(
                        context=context, invocation=invocation,
                        resume={
                            "snapshot_id": assembly.snapshot.snapshot_id,
                            "work_mode": assembly.work_mode.model_dump(mode="json"),
                            "model_binding": frozen_model_binding.model_dump(mode="json") if frozen_model_binding is not None else None,
                            "route": primary_route.model_dump(mode="json"),
                            "budget_reservation": model_budget_reservation.model_dump(mode="json") if model_budget_reservation is not None else None,
                            "estimated_request_tokens": estimated_request_tokens,
                            "invocation_active_milliseconds": invocation_active_milliseconds,
                            "provider_model_generation": context.generation,
                            "read_budget": read_budget.model_dump(mode="json"),
                        },
                    )
                    durable_result = {"completed_children": set()} if self._durable_results_enabled else None
                    self._acknowledge_model_context(assembly, request)
                    active_limit = self._check_active_deadline(
                        session,
                        active_started,
                    )
                    if active_limit is not None:
                        self._revoke_invocation_grants(invocation_id)
                        self._sessions.delete(lease)
                        return active_limit

                    context.advance_phase(
                        HubRunPhase.PROCESSING_MODEL_OUTPUT,
                        current_invocation_id=invocation_id,
                    )
                if durable_result is None or "provider_deliveries" not in durable_result["completed_children"]:
                    delivered_execution_ids = self._mark_provider_deliveries(
                        request, invocation, session.pending_tool_result_deliveries,
                    )
                    if delivered_execution_ids:
                        session = self._save(lease, session.model_copy(update={
                            "pending_tool_result_deliveries": [source for source in session.pending_tool_result_deliveries
                                                               if source.execution_id not in delivered_execution_ids],
                        }))
                    self._complete_model_result_child(context, invocation_id, "provider_deliveries")
                try:
                    if durable_result is not None and "output" in durable_result:
                        output = ModelOutput.model_validate({key: value for key, value in durable_result["output"].items() if key != "work_mode_id"})
                    else:
                        output = adapt_chat_invocation(invocation)
                except Exception:
                    self._revoke_invocation_grants(invocation_id)
                    budget_segment = self._settle_model_budget(
                        model_budget_reservation,
                        budget_segment,
                        invocation_id=invocation_id,
                        recovery_evidence=budget_recovery_evidence,
                        estimated_request_tokens=estimated_request_tokens,
                        active_milliseconds=invocation_active_milliseconds,
                        output=None,
                        terminal_usage=invocation.terminal_event.usage,
                    )
                    session = self._save(
                        lease,
                        session.model_copy(
                            update={
                                "pending": None,
                                "safe_boundary_checkpoint": None,
                            }
                        ),
                    )
                    raise
                if _provider_output_was_truncated(output):
                    self._revoke_invocation_grants(invocation_id)
                    budget_segment = self._settle_model_budget(
                        model_budget_reservation,
                        budget_segment,
                        invocation_id=invocation_id,
                        recovery_evidence=budget_recovery_evidence,
                        estimated_request_tokens=estimated_request_tokens,
                        active_milliseconds=invocation_active_milliseconds,
                        output=output,
                        terminal_usage=invocation.terminal_event.usage,
                    )
                    session = self._save(
                        lease,
                        session.model_copy(
                            update={
                                "pending": None,
                                "safe_boundary_checkpoint": None,
                            }
                        ),
                    )
                    context.raise_if_cancelled()
                    return self._protocol_failure(
                        context,
                        lease,
                        session,
                        "The model output reached its token limit before a complete result.",
                        invocation_id=invocation_id,
                    )
                if (not invocation.terminal_event.artifacts and context.managed_child_binding is None
                        and not context.is_auxiliary_attention() and not _formal_input_is_isolated(context)):
                    output = apply_shared_reply_choice(
                        output, context.root_event, context.trigger_event, run_id=context.run_state.run_id,
                    )
                self._recorder.record_model_output(
                    root_event=context.root_event, run_id=context.run_state.run_id,
                    output=output, work_mode_id=assembly.work_mode.definition.mode_id,
                )
                candidate_output = output
                if durable_result is None or "budget" not in durable_result["completed_children"]:
                    budget_segment = self._settle_model_budget(
                        model_budget_reservation,
                        budget_segment,
                        invocation_id=invocation_id,
                        recovery_evidence=budget_recovery_evidence,
                        estimated_request_tokens=estimated_request_tokens,
                        active_milliseconds=invocation_active_milliseconds,
                        output=output,
                        terminal_usage=invocation.terminal_event.usage,
                    )
                    self._complete_model_result_child(context, invocation_id, "budget")
                if context.managed_child_binding is not None:
                    usage = output.usage or invocation.terminal_event.usage
                    actual_usage = {
                        name: value for name in ("input_tokens", "output_tokens", "total_tokens")
                        if usage is not None and isinstance(value := getattr(usage, name, None), int)
                        and not isinstance(value, bool) and value >= 0
                    }
                    final_text = None
                    if output.next_action == ModelNextAction.FINAL:
                        final_text = "\n".join(
                            item.content for item in output.items if isinstance(item, AssistantMessageItem)
                        )
                    context.record_managed_child_evidence(ManagedChildRunEvidence(model_receipts=(
                        ManagedChildModelReceipt(
                            invocation_id=invocation_id,
                            budget_reservation_id=(
                                model_budget_reservation.reservation_id
                                if model_budget_reservation is not None else None
                            ),
                            channel_id=primary_route.channel_id, model_id=primary_route.model_id,
                            usage=actual_usage, final_text=final_text,
                        ),
                    )))
                context.raise_if_cancelled()
                artifact_items = project_llm_artifacts(
                    invocation.terminal_event.artifacts
                )
                directive = self._yield_at_safe_boundary(
                    context,
                    lease,
                    session,
                    active_started=active_started,
                    output=output,
                    settled_model_invocation_id=invocation_id,
                )
                if directive is not None:
                    self._revoke_invocation_grants(invocation_id)
                    if directive.kind == RunDirectiveKind.COMPLETE:
                        self._sessions.delete(lease)
                    return directive
                if durable_result is None or "thought" not in durable_result["completed_children"]:
                    self._record_model_thought(
                        context=context, output=output, invocation_id=invocation_id,
                        route=primary_route, observed_at=invocation.terminal_event.timestamp,
                    )
                    self._complete_model_result_child(context, invocation_id, "thought")

                if output.next_action in {
                    ModelNextAction.WAIT_FOR_INPUT,
                    ModelNextAction.WAIT_FOR_CONFIRMATION,
                }:
                    self._revoke_invocation_grants(invocation_id)
                    if not self._supports_interaction_response(context.root_event):
                        self._sessions.delete(lease)
                        return self._fail(
                            HUB_AGENT_PROTOCOL_INVALID,
                            "This conversation cannot accept an interaction response.",
                            "The source cannot provide typed interaction responses.",
                        )
                    if artifact_items:
                        context.publish(
                            HubResponseKind.PROGRESS,
                            artifact_items,
                            emission_key=(
                                f"model:{invocation_id}:interaction-artifacts"
                            ),
                        )
                    session, directive = self._wait_from_model_output(
                        context,
                        lease,
                        session,
                        output,
                    )
                    self._complete_model_result_child(context, invocation_id, "projection")
                    return self._pause_and_return(
                        lease,
                        session,
                        active_started,
                        directive,
                    )

                try:
                    assistant_message = model_output_to_assistant_message(output)
                except HubRuntimeError as exc:
                    self._revoke_invocation_grants(invocation_id)
                    return self._protocol_failure(
                        context,
                        lease,
                        session,
                        exc.message,
                        invocation_id=invocation_id,
                    )
                if output.next_action == ModelNextAction.FINAL:
                    self._revoke_invocation_grants(invocation_id)
                    kind, items = self._project_output_items(output, context, assembly)
                    items.extend(artifact_items)
                    items = limit_meme_output(items)
                    if kind != HubResponseKind.FINAL:
                        return self._protocol_failure(
                            context,
                            lease,
                            session,
                            "The final model output contained no public result.",
                            invocation_id=invocation_id,
                        )
                    if not items and _formal_input_is_isolated(context):
                        try:
                            sealed_item = self._formal_terminal_provider(context) if self._formal_terminal_provider is not None else None
                        except ValueError:
                            sealed_item = None
                        if sealed_item is None or sealed_item.beichen_run_id != session.run_id:
                            return self._protocol_failure(
                                context,
                                lease,
                                session,
                                "A formal task requires a matching durable sealed result for its outbox.",
                                invocation_id=invocation_id,
                            )
                        items = [sealed_item]
                    if not items:
                        if not has_internal_final_message(output):
                            return self._protocol_failure(
                                context,
                                lease,
                                session,
                                "The final model output contained no public or internal result.",
                                invocation_id=invocation_id,
                            )
                        context.advance_phase(
                            HubRunPhase.FINALIZING,
                            current_invocation_id=invocation_id,
                        )
                        self._complete_model_result_child(context, invocation_id, "projection")
                        self._sessions.delete(lease)
                        return RunDirective(kind=RunDirectiveKind.COMPLETE)
                    metadata = (
                        {
                            "formal_prompt_bundle_hash": (
                                assembly.snapshot.prompt_bundle_hash
                            ),
                            "formal_system_prompt_hash": (
                                assembly.snapshot.system_prompt_hash
                            ),
                        }
                        if _formal_input_is_isolated(context)
                        else {}
                    )
                    pending_terminal = AgentPendingTerminalResponse(
                        invocation_id=invocation_id,
                        items=items,
                        metadata=metadata,
                        emission_key=f"model:{invocation_id}:final",
                    )
                    session = self._save(
                        lease,
                        session.model_copy(update={"pending": pending_terminal}),
                    )
                    directive = self._publish_terminal_response(
                        context,
                        pending_terminal,
                    )
                    self._sessions.delete(lease)
                    return directive

                calls = [
                    item for item in output.items if isinstance(item, ToolCallItem)
                ]
                if not calls:
                    self._revoke_invocation_grants(invocation_id)
                    return self._protocol_failure(
                        context,
                        lease,
                        session,
                        "The model requested tool execution without tool calls.",
                        invocation_id=invocation_id,
                    )
                if _tool_execution_is_forbidden(context):
                    self._revoke_invocation_grants(invocation_id)
                    return self._protocol_failure(
                        context,
                        lease,
                        session,
                        (
                            "The frozen formal analysis policy forbids "
                            "all model-requested tool execution."
                        ),
                        invocation_id=invocation_id,
                    )

                progress_kind, progress_items = self._project_output_items(output, context, assembly)
                progress_items.extend(artifact_items)
                public_text_progress = False
                if progress_items:
                    published = context.publish(
                        progress_kind,
                        progress_items,
                        emission_key=f"model:{invocation_id}:progress",
                    )
                    public_text_progress = (
                        published is not None
                        and published.kind == HubResponseKind.PROGRESS
                        and any(
                            isinstance(item, ResponseTextItem) and item.text.strip()
                            for item in published.items
                        )
                    )
                    if (
                        published is not None
                        and all(isinstance(item, ResponseTextItem) for item in progress_items)
                        and all(
                            not isinstance(item, AssistantMessageItem)
                            or item.visibility == "public"
                            for item in output.items
                        )
                    ):
                        assistant_message = assistant_message.model_copy(
                            update={"context_source_information_id": published.response_id}
                        )

                try:
                    tool_context = self._tool_context(
                        context,
                        assembly,
                        invocation_id=invocation_id,
                    )
                except Exception:
                    self._revoke_invocation_grants(invocation_id)
                    raise
                invalid_input_mix = self._invalid_request_input_mix(
                    calls,
                    assembly,
                )
                if invalid_input_mix:
                    batch = self._capability_executor.reject_ordered(
                        calls,
                        catalog=assembly.capability_catalog,
                        context=tool_context,
                        status=ToolExecutionStatus.FAILED,
                        code=HUB_AGENT_PROTOCOL_INVALID,
                        message=invalid_input_mix,
                    )
                    self._revoke_invocation_grants(invocation_id)
                    session = self._append_tool_results(
                        context,
                        lease,
                        session.model_copy(
                            update={
                                "transcript": [
                                    *session.transcript,
                                    assistant_message,
                                ]
                            }
                        ),
                        calls,
                        batch.results,
                    )
                    return self._protocol_failure(
                        context,
                        lease,
                        session,
                        invalid_input_mix,
                        invocation_id=invocation_id,
                    )

                if (
                    self.config.max_tool_calls >= 0
                    and (
                        budget_segment.account.consumed.get(BudgetDimension.TOOL_CALLS, 0)
                        if context.budget_owner_run_id is not None and budget_segment is not None
                        else session.tool_call_count
                    ) + len(calls)
                    > self.config.max_tool_calls
                ):
                    batch = self._capability_executor.reject_ordered(
                        calls,
                        catalog=assembly.capability_catalog,
                        context=tool_context,
                        status=ToolExecutionStatus.TIMED_OUT,
                        code=HUB_AGENT_TOOL_BUDGET_EXCEEDED,
                        message="The agent tool-call budget was exhausted.",
                    )
                    self._revoke_invocation_grants(invocation_id)
                    session = self._append_tool_results(
                        context,
                        lease,
                        session.model_copy(
                            update={
                                "transcript": [
                                    *session.transcript,
                                    assistant_message,
                                ]
                            }
                        ),
                        calls,
                        batch.results,
                    )
                    self._sessions.delete(lease)
                    return self._time_out(
                        HUB_AGENT_TOOL_BUDGET_EXCEEDED,
                        "The task used too many tool calls.",
                        "The configured tool-call budget was exhausted.",
                    )

                # Checkpoint cadence with admission, so execution recovery does
                # not count the same provider batch again.
                silent_tool_rounds = (
                    0 if public_text_progress else session.silent_tool_rounds + 1
                )
                public_progress_rounds = (
                    session.consecutive_public_progress_rounds + 1
                    if public_text_progress else 0
                )
                cadence_hint = session.pending_cadence_hint
                if silent_tool_rounds == self.config.silent_tool_round_notice_threshold + 1:
                    cadence_hint = "long_silence"
                elif public_progress_rounds == self.config.public_progress_round_notice_threshold:
                    cadence_hint = "frequent_progress"

                session = self._save(
                    lease,
                    session.model_copy(
                        update={
                            "transcript": [
                                *session.transcript,
                                assistant_message,
                            ],
                            "tool_call_count": (session.tool_call_count + len(calls)),
                            "silent_tool_rounds": silent_tool_rounds,
                            "consecutive_public_progress_rounds": public_progress_rounds,
                            "pending_cadence_hint": cadence_hint,
                            "pending": AgentPendingToolBatch(
                                invocation_id=invocation_id,
                                calls=calls,
                                catalog=assembly.capability_catalog,
                                work_mode=assembly.work_mode,
                                provider_invocation_admitted_at=(
                                    pending_model.prepared_at
                                ),
                                model_binding=frozen_model_binding,
                                provider_model_generation=context.generation,
                                read_budget=(read_budget.model_copy(update={
                                    "maximum_payload_bytes": max(0, read_budget.maximum_payload_bytes - transcript_size_bytes([assistant_message])) // max(1, len(calls)),
                                }) if read_budget is not None else None),
                            ),
                        }
                    ),
                )
                pending_batch = session.pending
                if not isinstance(pending_batch, AgentPendingToolBatch):
                    raise AssertionError("pending tool batch was not saved")
                self._complete_model_result_child(context, invocation_id, "projection")
                session, directive, budget_segment = self._execute_pending_tool_batch(
                    context,
                    lease,
                    session,
                    pending_batch,
                    active_started,
                    budget_segment,
                )
                if directive is not None:
                    if directive.kind in {
                        RunDirectiveKind.WAIT_FOR_INPUT,
                        RunDirectiveKind.WAIT_FOR_CONFIRMATION,
                    }:
                        return self._pause_and_return(
                            lease,
                            session,
                            active_started,
                            directive,
                        )
                    if directive.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY:
                        return directive
                    if directive.failure_code != HUB_AGENT_TOOL_LOOP_STALLED:
                        self._sessions.delete(lease)
                    return directive
                candidate_output = None
        except RunSafeBoundaryRequested as exc:
            directive = self._yield_at_safe_boundary(
                context,
                lease,
                lease.session,
                active_started=active_started,
                output=candidate_output,
                reason=exc.reason,
            )
            if directive is None:
                raise
            if directive.kind == RunDirectiveKind.COMPLETE:
                self._sessions.delete(lease)
            return directive
        except RunCancelledError:
            try:
                self._sessions.delete(lease)
            except HubRuntimeError:
                pass
            raise
        except HubRuntimeError as exc:
            if context.is_cancelled():
                raise RunCancelledError("run generation is no longer active") from exc
            self._record_runner_error(
                context,
                exc,
                lease.session,
            )
            if durable_result is None and not lease.session.model_result_recovery_required and not isinstance(lease.session.pending, (AgentPendingModelInvocation, AgentPendingTerminalResponse)):
                try:
                    self._sessions.delete(lease)
                except HubRuntimeError:
                    pass
            if exc.code in {
                HUB_AGENT_ACTIVE_TIME_EXCEEDED,
                HUB_AGENT_MODEL_BUDGET_EXCEEDED,
                HUB_AGENT_TOOL_BUDGET_EXCEEDED,
                HUB_AGENT_TOOL_FAILURE_LIMIT,
                HUB_AGENT_TRANSCRIPT_LIMIT,
                HUB_CAPABILITY_EXECUTION_TIMEOUT,
                HUB_LLM_INVOCATION_TIMEOUT,
            }:
                return self._time_out(
                    exc.code,
                    "The task exceeded an execution limit.",
                    exc.message,
                )
            return self._fail(
                exc.code,
                ("The model returned successfully, but its complete result could not be durably saved."
                 if exc.code == "HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED" else
                 "The model returned successfully; its stored result has unfinished delivery and is pending recovery."
                 if durable_result is not None else "The task could not be completed."),
                exc.message,
            )
        except Exception as exc:
            if context.is_cancelled():
                raise RunCancelledError("run generation is no longer active") from exc
            self._record_runner_error(
                context,
                exc,
                lease.session,
            )
            if durable_result is None and not lease.session.model_result_recovery_required and not isinstance(lease.session.pending, (AgentPendingModelInvocation, AgentPendingTerminalResponse)):
                try:
                    self._sessions.delete(lease)
                except HubRuntimeError:
                    pass
            return self._fail(
                ("HUB-AGENT-MODEL-RESULT-DELIVERY-PENDING" if durable_result is not None else HUB_AGENT_PROTOCOL_INVALID),
                ("The model returned successfully; its stored result has unfinished delivery and is pending recovery."
                 if durable_result is not None else "The task could not be completed."),
                f"{type(exc).__name__}: {exc}",
            )
        finally:
            self._sessions.release(lease)

    def _resolve_primary_model(
        self,
        context: RunContext,
    ) -> tuple[LLMRoute, ModelInvocationBinding]:
        if context.model_snapshot is not None or self._primary_route_provider is not None:
            binding = (context.model_snapshot.primary if context.model_snapshot is not None
                       else self._primary_route_provider())
            if not isinstance(binding, Mapping) or not binding.get("enabled", True):
                raise HubRuntimeError(
                    HUB_AGENT_PROTOCOL_INVALID,
                    "The primary Beichen model is not available.",
                )
            channel_id = binding.get("channel_id")
            model_id = binding.get("model_id")
            if not isinstance(channel_id, str) or not channel_id.strip():
                raise HubRuntimeError(
                    HUB_AGENT_PROTOCOL_INVALID,
                    "The primary Beichen model channel is invalid.",
                )
            if not isinstance(model_id, str) or not model_id.strip():
                raise HubRuntimeError(
                    HUB_AGENT_PROTOCOL_INVALID,
                    "The primary Beichen model identifier is invalid.",
                )
            return (
                LLMRoute(channel_id=channel_id, model_id=model_id),
                ModelInvocationBinding(
                    channel_id=channel_id,
                    model_id=model_id,
                    personality_generation=binding.get(
                        "personality_generation"
                    ),
                    configuration_revision=binding.get(
                        "configuration_revision"
                    ),
                ),
            )

        if not self._allow_legacy_event_model_route:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "The unique Beichen personality model is not configured.",
            )
        execution = context.root_event.execution
        legacy_route = execution.model_route if execution is not None else None
        if legacy_route is None:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "The primary Beichen model is not configured.",
            )
        route = LLMRoute(
            channel_id=legacy_route.channel_id,
            model_id=legacy_route.model_id,
        )
        return (
            route,
            ModelInvocationBinding(
                channel_id=route.channel_id,
                model_id=route.model_id,
            ),
        )

    def _invoke_primary(
        self,
        *,
        context: RunContext,
        request: Any,
        invocation_id: str,
    ) -> Any:
        primary_route = request.route
        messages = request.input.messages
        if messages is not None:
            original = messages
            messages = project_chat_media(messages, run=context, route=primary_route,
                                          history_attachment_reader=self._history_attachment_reader)
            pinned = pin_local_document_model_images(
                messages,
                capture_scope=_trusted_desktop_capture_scope(
                    context.root_event.source.metadata.get("beichen_trusted_host_scope")
                ),
                local_document_run=(str(context.run_state.run_id), context.generation),
                upload_root=self._browser_capture_upload_root,
                model_max_bytes=self._browser_capture_model_max_bytes,
            )
            if pinned is not original:
                request = request.model_copy(update={"input": request.input.model_copy(update={"messages": pinned})})
            request = admitted_chat_images(request)
        token = self._begin_model_status(
            "primary_chat",
            primary_route.channel_id,
            primary_route.model_id,
        )
        try:
            from core.shared.provider_observation import capture_model_requests

            observer = getattr(self, "_managed_skill_observer", None)
            collector = (observer.model_collector(context.run_state.run_id)
                         if observer is not None and context.managed_child_binding is not None else None)
            model = context.model_snapshot
            execution = None
            if (model is not None and model.tool_continuation is not None and model.routes is not None
                    and model.primary is not None and model.primary.get("channel_id") == primary_route.channel_id
                    and model.primary.get("model_id") == primary_route.model_id):
                execution = CoreExecution(
                    model.routes, still_authorized=lambda: not context.is_cancelled(),
                    tool_continuation=model.tool_continuation,
                )
            with capture_model_requests(collector):
                invocation = self._gateway.invoke(
                    request,
                    run_id=context.run_state.run_id,
                    invocation_id=invocation_id,
                    cancellation_check=context.is_cancelled,
                    **({"execution": execution} if execution is not None else {}),
                    **({"_allow_native_text": True} if isinstance(self._gateway, LLMCoreGateway)
                       and native_expression_reply_supported(context.root_event, target=context.trigger_event.reply_target)
                       else {}),
                )
        except HubRuntimeError as exc:
            self._finish_model_status(token, succeeded=False, error_code=exc.code)
            raise

        if invocation.outcome == LLMInvocationOutcome.COMPLETED:
            self._finish_model_status(token, succeeded=True)
            return invocation
        self._finish_model_status(
            token,
            succeeded=False,
            error_code=(
                invocation.terminal_event.error.code
                if invocation.terminal_event.error is not None
                else HUB_AGENT_MODEL_FAILED
            ),
        )
        return invocation

    def _mark_provider_deliveries(
        self,
        request: Any,
        invocation: Any,
        candidates: list[AgentToolResultDelivery],
    ) -> set[str]:
        messages = request.input.messages
        if messages is None:
            return set()
        delivered_execution_ids: set[str] = set()
        for source in tool_result_delivery_sources(messages, candidates):
            identity = {
                "execution_id": source.execution_id,
                "source_run_id": source.source_run_id,
                "source_invocation_id": source.source_invocation_id,
                "delivered_run_id": invocation.run_id,
                "delivered_invocation_id": invocation.invocation_id,
                "provider_request_id": invocation.request_id,
            }
            self._capability_executor.mark_provider_delivery(
                ToolResultDeliveryReceipt(
                    receipt_id=f"delivery_{canonical_json_hash(identity)}",
                    **identity,
                    delivered_at=invocation.terminal_event.timestamp,
                )
            )
            delivered_execution_ids.add(source.execution_id)
        return delivered_execution_ids

    def _revoke_invocation_grants(self, invocation_id: str) -> None:
        repository = self._disclosure_repository
        if repository is not None:
            repository.revoke_invocation(invocation_id)

    def _persist_model_result(self, *, context: RunContext, invocation: LLMInvocationResult, resume: dict[str, Any]) -> None:
        persist = getattr(self._recorder, "persist_model_result", None) if self._durable_results_enabled else None
        if callable(persist):
            persist(root_event=context.root_event, invocation=invocation, resume=resume)

    def _complete_model_result_child(self, context: RunContext, invocation_id: str, child: str) -> None:
        complete = getattr(self._recorder, "complete_model_result_child", None) if getattr(self, "_durable_results_enabled", False) else None
        if callable(complete):
            complete(run_id=context.run_state.run_id, invocation_id=invocation_id, child=child)

    def _acknowledge_model_context(self, assembly: PromptAssembly, request: Any) -> None:
        acknowledge = getattr(self._prompt_manager, "acknowledge_model_context", None)
        if callable(acknowledge):
            acknowledge(assembly, request.input.messages or [])

    def _read_budget(
        self, session: AgentSession, assembly: PromptAssembly, invocation_id: str,
        estimated_request_tokens: int,
    ) -> AgentReadBudget:
        transcript_bytes = transcript_size_bytes([*session.prior_history, *session.transcript])
        # Use the same three-byte estimate as the request gate, reserving the
        # provider output and the next protocol envelope before source bodies.
        remaining_bytes = max(0, (self.config.max_context_tokens - self.config.reserved_output_tokens - estimated_request_tokens) * 3 - 2048)
        return AgentReadBudget(
            run_id=session.run_id, invocation_id=invocation_id,
            snapshot_id=assembly.snapshot.snapshot_id,
            budget_version=canonical_json_hash(self.config.model_dump(mode="json")),
            estimated_request_tokens=estimated_request_tokens,
            input_limit_tokens=self.config.max_context_tokens,
            reserved_output_tokens=self.config.reserved_output_tokens,
            transcript_bytes=transcript_bytes,
            transcript_limit_bytes=self.config.max_transcript_bytes,
            maximum_payload_bytes=min(32768, remaining_bytes, max(0, self.config.max_transcript_bytes - transcript_bytes - 2048)),
        )

    @staticmethod
    def _formal_checkpoint_projection(session: AgentSession) -> list[ChatMessage]:
        locators: list[dict[str, Any]] = []
        for message in session.transcript:
            if message.role != "tool":
                continue
            for part in message.content or []:
                if part.type != "text" or not isinstance(part.text, str):
                    continue
                try:
                    receipt = json.loads(part.text)
                except (ValueError, TypeError):
                    continue
                output = receipt.get("output") if isinstance(receipt, dict) and receipt.get("status") == "succeeded" else None
                if not isinstance(output, dict):
                    continue
                aliases = [output["source_alias"]] if isinstance(output.get("source_alias"), str) else []
                for record in output.get("records") or []:
                    if isinstance(record, dict):
                        aliases.extend(record.get("source_aliases") or [])
                for alias in dict.fromkeys(aliases):
                    if isinstance(alias, str) and len(alias.encode("utf-8")) <= 64:
                        locator = {"action": "read", "source_alias": alias, "page": 0}
                        if isinstance(output.get("page_bytes"), int):
                            locator["page_bytes"] = output["page_bytes"]
                        locators.append(locator)
        value = {
            "projection_kind": "unbooked_material_locator_only",
            "complete": False, "material_processed": False,
            "retained_message_count": len(session.transcript),
            "retained_transcript_sha256": canonical_json_hash([message.model_dump(mode="json") for message in session.transcript]),
            "reread_requests": locators[-12:],
            "additional_locator_count": max(0, len(locators) - 12),
            "source_page_restart": {"action": "page", "page": 0},
        }
        return [ChatMessage(role="user", content=[ContentPart(type="text", text=(
            "未记账的完整材料仍保留在耐久任务会话和原冻结来源中。因本轮输入预算不足，这里只提供定位，"
            "不是内容摘要，也不证明已理解或已处理。可用任务账记录跨片段理解和精读位置，"
            "并按实际需要重新精读材料。\n"
            + json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        ))])]

    def _record_model_thought(
        self,
        *,
        context: RunContext,
        output: Any,
        invocation_id: str,
        route: LLMRoute,
        observed_at: datetime,
    ) -> None:
        # A delivery receipt is not a journaled inbound experience. Keep its
        # reasoning in the durable model result, not in an unowned M01 thought.
        if self._thought_recorder is None or is_speech_delivery_feedback(context.root_event):
            return
        reasoning = output.reasoning
        if not isinstance(reasoning, str) or not reasoning.strip():
            return
        has_reply = output.next_action == ModelNextAction.FINAL and any(
            isinstance(item, AssistantMessageItem) and item.content.strip() and item.visibility.value == "public"
            for item in output.items
        )
        if output.next_action != ModelNextAction.EXECUTE_TOOLS and not has_reply:
            # Internal, interaction-only, and error-only reasoning remains in
            # the complete terminal trace, not a new personality-memory body.
            return
        response_id = output.provider_metadata.get("provider_response_id")
        if not isinstance(response_id, str) or not response_id.strip():
            response_id = None
        self._thought_recorder.record_model_thought(
            event=context.root_event,
            run_id=context.run_state.run_id,
            invocation_id=invocation_id,
            reasoning=reasoning,
            provider_channel_id=route.channel_id,
            provider_model_id=route.model_id,
            provider_response_id=response_id,
            observed_at=observed_at,
            host_output_kind="tool" if output.next_action == ModelNextAction.EXECUTE_TOOLS else "reply",
            host_tool_names=tuple(item.tool_name for item in output.items if isinstance(item, ToolCallItem)),
        )

    def _begin_model_status(
        self, role: str, channel_id: str, model_id: str
    ) -> str | None:
        if self._model_role_status is None:
            return None
        return self._model_role_status.begin(role, "chat", channel_id, model_id)

    def _finish_model_status(
        self,
        token: str | None,
        *,
        succeeded: bool,
        error_code: str | None = None,
    ) -> None:
        if token is not None and self._model_role_status is not None:
            self._model_role_status.finish(
                token, succeeded=succeeded, error_code=error_code
            )

    def _execute_pending_tool_batch(
        self,
        context: RunContext,
        lease: AgentSessionLease,
        session: AgentSession,
        pending_batch: AgentPendingToolBatch,
        active_started: float,
        budget_segment: BudgetSegment | None,
    ) -> tuple[AgentSession, RunDirective | None, BudgetSegment | None]:
        calls = pending_batch.calls
        invocation_id = pending_batch.invocation_id
        if _tool_execution_is_forbidden(context):
            self._revoke_invocation_grants(invocation_id)
            return (
                session.model_copy(update={"pending": None}),
                self._fail(
                    HUB_AGENT_PROTOCOL_INVALID,
                    "The task requested a forbidden tool.",
                    (
                        "The frozen formal analysis policy forbids "
                        "all model-requested tool execution."
                    ),
                ),
                budget_segment,
            )
        tool_budget_reservation = None
        if self._budget_controller is not None and budget_segment is not None:
            budget_outcome = self._budget_controller.reserve_tool_batch(
                budget_segment,
                operation_id=f"{invocation_id}:tool-batch",
                tool_calls=len(calls),
                estimated_tool_active_milliseconds=(
                    self._tool_batch_timeout_milliseconds(
                        calls,
                        pending_batch.catalog,
                    )
                ),
                renewal=self._budget_renewal_context(
                    budget_segment,
                    session,
                    "execute the pending tool batch",
                ),
            )
            budget_segment = budget_outcome.segment
            self._record_budget_review(context, invocation_id, "tool_batch", budget_outcome)
            if not budget_outcome.reserved:
                self._revoke_invocation_grants(invocation_id)
                return (
                    session.model_copy(update={"pending": None}),
                    self._budget_failure_directive(
                        budget_outcome.kind,
                        resource="tool batch",
                    ),
                    budget_segment,
                )
            tool_budget_reservation = budget_outcome.reservation
        grant = self._approved_followup_grant(context, session, pending_batch)
        followup = session.approved_tool_followup if grant is not None else None

        def consume_followup(request: ToolExecutionRequest) -> bool:
            nonlocal session
            if (grant is None or session.approved_tool_followup is None
                    or grant.expires_at is None or utc_now() >= grant.expires_at
                    or request.run_id != grant.run_id or request.tool_call_id != grant.tool_call_id
                    or request.capability_id != grant.capability_id or request.arguments_hash != grant.arguments_hash
                    or request.catalog_generation != grant.catalog_generation or request.catalog_hash != grant.catalog_hash):
                return False
            # Burn the authorization durably before the effect owner is entered.
            session = self._save(lease, session.model_copy(update={"approved_tool_followup": None}))
            return True

        try:
            tool_context = ToolExecutionContext(
                run_id=context.run_state.run_id,
                invocation_id=invocation_id,
                event_id=context.root_event.event_id,
                source=context.root_event.source,
                actor=context.root_event.actor,
                session=context.root_event.session,
                control_mode=pending_batch.catalog.control_mode,
                work_mode=pending_batch.work_mode,
                work_mode_scope_key=work_mode_scope_key(context.root_event),
                catalog_snapshot=pending_batch.catalog,
                reply_target=context.root_event.reply_target,
                cancellation_check=context.is_cancelled,
                logical_work_thread=context.logical_work_thread,
                effect_gate=context.begin_effect,
                confirmation_grant=grant,
                consume_confirmation_grant=consume_followup if grant else None,
                confirmation_followup_call_id=followup.original_tool_call_id if followup else None,
                runtime_generation=context.generation,
                budget_owner_run_id=context.budget_owner_run_id,
                model_generation=pending_batch.provider_model_generation,
                execution_context=context.root_event.execution,
                root_event=context.root_event,
                trigger_event=context.trigger_event,
                caller_binding=self._model_caller_binding(context, invocation_id),
                governance_caller_binding=_governance_caller_binding(context),
                invocation_grants=self._invocation_grants(invocation_id, calls),
                provider_invocation_admitted_at=(
                    pending_batch.provider_invocation_admitted_at
                ),
                model_configuration_revision=(
                    pending_batch.model_binding.configuration_revision
                    if pending_batch.model_binding is not None
                    else None
                ),
                allow_legacy_model_without_invocation_grant=(
                    getattr(
                        self,
                        "_allow_legacy_model_without_invocation_grant",
                        False,
                    )
                ),
                read_budget=pending_batch.read_budget,
            )
        except Exception:
            self._revoke_invocation_grants(invocation_id)
            raise
        try:
            self._assert_tool_context_thread(context, tool_context)
            context.advance_phase(
                HubRunPhase.EXECUTING_TOOL,
                current_invocation_id=invocation_id,
            )
        except Exception:
            self._revoke_invocation_grants(invocation_id)
            raise
        try:
            batch = self._capability_executor.execute_ordered(
                calls,
                catalog=pending_batch.catalog,
                context=tool_context,
                repeated_call_ids=repeated_tool_call_ids(session.tool_loop_guard, calls, pending_batch.catalog),
            )
            phase_state = context.advance_phase(
                HubRunPhase.PROCESSING_TOOL_RESULT,
                current_invocation_id=invocation_id,
            )
            context.raise_if_cancelled()
        except Exception:
            if (
                self._budget_controller is not None
                and tool_budget_reservation is not None
            ):
                uncertain = self._budget_controller.mark_uncertain(
                    tool_budget_reservation
                )
                budget_segment = BudgetSegment(
                    run_id=budget_segment.run_id,
                    account=uncertain.account,
                    grant=budget_segment.grant,
                )
            raise
        finally:
            self._revoke_invocation_grants(invocation_id)
        safe_boundary_deferred = any(
            result.error_code == HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED
            for result in batch.results
        )
        if self._budget_controller is not None and tool_budget_reservation is not None:
            uncertain_statuses = {
                ToolExecutionStatus.UNCERTAIN,
                ToolExecutionStatus.TIMED_OUT,
                ToolExecutionStatus.CANCELLED,
            }
            if any(
                result.status in uncertain_statuses
                and result.error_code != HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED
                for result in batch.results
            ):
                budget_result = self._budget_controller.mark_uncertain(
                    tool_budget_reservation
                )
            else:
                budget_result = self._budget_controller.settle(
                    tool_budget_reservation,
                    actual={
                        BudgetDimension.TOOL_CALLS: len(calls),
                        BudgetDimension.TOOL_ACTIVE_MILLISECONDS: max(
                            1,
                            sum(
                                max(
                                    0,
                                    int(
                                        (
                                            result.finished_at
                                            - result.started_at
                                        ).total_seconds()
                                        * 1_000
                                    ),
                                )
                                for result in batch.results
                            ),
                        ),
                    },
                )
            budget_segment = BudgetSegment(
                run_id=budget_segment.run_id,
                account=budget_result.account,
                grant=budget_segment.grant,
            )
        self._publish_tool_attachments(context, invocation_id, batch.results)
        if safe_boundary_deferred:
            unsafe = self._tool_terminal_directive(batch.model_copy(update={
                "results": [result for result in batch.results if result.error_code != HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED],
            }))
            if unsafe is not None:
                session = self._append_tool_results(context, lease, session.model_copy(update={"pending": None}), calls, batch.results)
                self._record_workbench_send_outcome_unknown(context, invocation_id, batch.results)
                return session, unsafe, budget_segment
            seal_ready = invocation_id if _formal_input_is_isolated(context) and any(
                result.status == ToolExecutionStatus.SUCCEEDED
                and result.capability_id == "beichen.xingshi.formal_task.finish"
                for result in batch.results
            ) else session.formal_seal_ready_invocation_id
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None, "formal_seal_ready_invocation_id": seal_ready}),
                calls,
                batch.results,
            )
            directive = self._yield_at_safe_boundary(
                context,
                lease,
                session,
                active_started=active_started,
                output=None,
            )
            if directive is not None:
                return session, directive, budget_segment
            session = self._update_failure_counter(
                lease,
                session,
                batch,
            )
            return session, None, budget_segment
        if any(
            result.status == ToolExecutionStatus.DENIED
            and result.error_code == HUB_AGENT_PROTOCOL_INVALID
            for result in batch.results
        ):
            return (
                session,
                self._fail(
                    HUB_AGENT_PROTOCOL_INVALID,
                    "This conversation cannot accept an interaction response.",
                    "The source cannot provide typed interaction responses.",
                ),
                budget_segment,
            )
        terminal = self._tool_terminal_directive(batch)
        if terminal is not None:
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None}),
                calls,
                batch.results,
            )
            self._record_workbench_send_outcome_unknown(context, invocation_id, batch.results)
            return session, terminal, budget_segment
        terminal_messages = [
            result.terminal_response_text
            for result in batch.results
            if result.status == ToolExecutionStatus.SUCCEEDED
            and result.terminal_response_text is not None
        ]
        batch_succeeded = all(
            result.status == ToolExecutionStatus.SUCCEEDED for result in batch.results
        )
        formal_finish_succeeded = any(
            result.status == ToolExecutionStatus.SUCCEEDED
            and result.capability_id == "beichen.xingshi.formal_task.finish"
            for result in batch.results
        )
        if formal_finish_succeeded and _formal_input_is_isolated(context):
            # Only a settled finish receipt triggers loading the trusted seal.
            # Unknown effects, cancellation and deferred boundaries returned above.
            pending_terminal = self._sealed_formal_terminal(context, session, invocation_id)
            session = self._append_tool_results(
                context, lease, session.model_copy(update={"pending": pending_terminal}),
                calls, batch.results, count_failures=False,
            )
            return session, self._publish_terminal_response(context, pending_terminal), budget_segment
        if terminal_messages and batch_succeeded:
            pending_terminal = AgentPendingTerminalResponse(
                invocation_id=invocation_id,
                text="\n".join(terminal_messages),
            )
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": pending_terminal}),
                calls,
                batch.results,
            )
            return (
                session,
                self._publish_terminal_response(context, pending_terminal),
                budget_segment,
            )
        active_limit = self._check_active_deadline(
            session,
            active_started,
        )
        if active_limit is not None:
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None}),
                calls,
                batch.results,
            )
            return session, active_limit, budget_segment

        request_input_index = self._request_input_index(batch)
        if request_input_index is not None:
            result = batch.results[request_input_index]
            call = calls[request_input_index]
            output_payload = result.output
            if result.status != ToolExecutionStatus.SUCCEEDED or not isinstance(
                output_payload, Mapping
            ):
                session = self._append_tool_results(
                    context,
                    lease,
                    session.model_copy(update={"pending": None}),
                    calls,
                    batch.results,
                    count_failures=True,
                )
                return session, None, budget_segment
            if not self._supports_interaction_response(context.root_event):
                return (
                    session,
                    self._fail(
                        HUB_AGENT_PROTOCOL_INVALID,
                        "This conversation cannot accept an interaction response.",
                        "The source cannot provide typed interaction responses.",
                    ),
                    budget_segment,
                )
            pending = PendingInteraction(
                **self._interaction_expiry(),
                kind=InteractionKind.INPUT,
                requested_by_invocation_id=invocation_id,
                prompt=str(output_payload["prompt"]),
                expected_format=output_payload.get("expected_format"),
                options=output_payload.get("options") or [],
                metadata={
                    "tool_call_id": call.tool_call_id,
                    "provider_call_id": call.provider_call_id,
                    "capability_id": REQUEST_INPUT_CAPABILITY_ID,
                },
            )
            session = self._save(
                lease,
                session.model_copy(
                    update={
                        "pending": AgentPendingInput(
                            interaction=pending,
                            invocation_id=invocation_id,
                            tool_call=call,
                            tool_result=result,
                        )
                    }
                ),
            )
            return (
                session,
                RunDirective(
                    kind=RunDirectiveKind.WAIT_FOR_INPUT,
                    pending_interaction=pending,
                ),
                budget_segment,
            )

        confirmation_index = self._confirmation_index(batch)
        if confirmation_index is not None:
            if not self._supports_interaction_response(context.root_event):
                self._capability_executor.resolve_confirmation_without_execution(
                    batch.results,
                    confirmation_index=confirmation_index,
                    code=HUB_AGENT_PROTOCOL_INVALID,
                    message=(
                        "The source cannot provide typed interaction responses."
                    ),
                    root_event=context.root_event,
                )
                return (
                    session,
                    self._fail(
                        HUB_AGENT_PROTOCOL_INVALID,
                        "This conversation cannot accept an interaction response.",
                        "The source cannot provide typed interaction responses.",
                    ),
                    budget_segment,
                )
            confirmation_pending = self._confirmation_pending(
                context,
                calls,
                batch,
                session=session,
                catalog=pending_batch.catalog,
                work_mode=pending_batch.work_mode,
                confirmation_index=confirmation_index,
                run_revision=phase_state.revision,
                provider_invocation_admitted_at=pending_batch.provider_invocation_admitted_at,
            )
            session = self._save(
                lease,
                session.model_copy(update={"pending": confirmation_pending}),
            )
            return (
                session,
                RunDirective(
                    kind=RunDirectiveKind.WAIT_FOR_CONFIRMATION,
                    pending_interaction=confirmation_pending.interaction,
                ),
                budget_segment,
            )

        loop = observe_tool_batch(session.tool_loop_guard, calls, batch.results, pending_batch.catalog)
        # Commit the native results, corrective message and any stop together.
        # Recovery can then give the same model turn without replaying a tool.
        session = self._append_tool_results(
            context,
            lease,
            session.model_copy(update={"pending": None, "tool_loop_guard": loop.state}),
            calls,
            batch.results,
            count_failures=not loop.interrupted,
        )
        if loop.interrupted:
            context.raise_if_cancelled()
            self._record_budget_event({
                "event": "agent.loop_guard", "run_id": context.run_state.run_id, "invocation_id": invocation_id,
                "outcome": "stopped" if loop.state.stopped else "review_requested",
                "reason": "exact_repeated_tool_call",
            })
            if loop.state.stopped:
                return session, self._tool_loop_stalled(), budget_segment
        return session, None, budget_segment

    def _sealed_formal_terminal(self, context: RunContext, session: AgentSession, invocation_id: str) -> AgentPendingTerminalResponse:
        if not _formal_input_is_isolated(context) or self._formal_terminal_provider is None:
            raise HubRuntimeError(HUB_AGENT_PROTOCOL_INVALID, "The formal seal delivery owner is unavailable.")
        item = self._formal_terminal_provider(context)
        if item is None or item.beichen_run_id != session.run_id:
            raise HubRuntimeError(HUB_AGENT_PROTOCOL_INVALID, "The formal seal belongs to no matching task.")
        return AgentPendingTerminalResponse(invocation_id=invocation_id, items=[item],
                                            emission_key=f"formal:{session.run_id}:sealed")

    def _project_output_items(
        self,
        output: ModelOutput,
        context: RunContext,
        assembly: PromptAssembly,
    ) -> tuple[HubResponseKind, list[HubResponseItem]]:
        if native_expression_reply_supported(context.root_event, target=context.trigger_event.reply_target):
            output = join_native_expression_body(output)
        shared_expression = (
            output.next_action == ModelNextAction.FINAL
            and shared_expression_reply_supported(context.root_event, context.trigger_event, run_id=context.run_state.run_id)
        )
        if self._meme_library is None:
            if shared_expression:
                output = join_native_expression_body(output, shared=True)
            return project_model_output_items(
                output, publish_progress_candidates=self.config.publish_progress_candidates,
            )
        return project_meme_output(
            output, self._meme_library,
            event=context.trigger_event,
            selection_key=f"model:{output.invocation_id}",
            producer_context=context,
            profile=assembly.snapshot.meme_profile,
            publish_progress_candidates=self.config.publish_progress_candidates,
            join_final_text_fragments=shared_expression,
        )

    def _publish_terminal_response(
        self,
        context: RunContext,
        pending: AgentPendingTerminalResponse,
    ) -> RunDirective:
        context.advance_phase(
            HubRunPhase.FINALIZING,
            current_invocation_id=pending.invocation_id,
        )
        items = list(pending.items)
        if any(isinstance(item, ResponseFormalTaskTerminalItem) for item in items) and not _formal_input_is_isolated(context):
            raise HubRuntimeError(HUB_AGENT_PROTOCOL_INVALID, "A formal seal cannot be published to a conversation channel.")
        if not items:
            if pending.text is None:
                raise AssertionError("terminal response payload disappeared")
            items = [ResponseTextItem(text=pending.text)]
        context.publish(
            HubResponseKind.FINAL,
            items,
            metadata=pending.metadata or None,
            emission_key=(
                pending.emission_key or f"tool:{pending.invocation_id}:terminal"
            ),
        )
        self._complete_model_result_child(context, pending.invocation_id, "projection")
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    def _resume_pending(
        self,
        context: RunContext,
        lease: AgentSessionLease,
        session: AgentSession,
        active_started: float,
    ) -> tuple[AgentSession, RunDirective | None]:
        pending = session.pending
        if pending is None:
            raise AssertionError("pending state disappeared")
        if isinstance(pending, AgentPendingToolBatch):
            raise AssertionError("tool batches resume through the execution path")
        if not self._supports_interaction_response(context.root_event):
            if isinstance(pending, AgentPendingConfirmation):
                self._capability_executor.resolve_confirmation_without_execution(
                    pending.initial_results,
                    confirmation_index=pending.confirmation_index,
                    code=HUB_AGENT_PROTOCOL_INVALID,
                    message=(
                        "The source cannot provide typed interaction responses."
                    ),
                    root_event=context.root_event,
                )
            return (
                session,
                self._fail(
                    HUB_AGENT_PROTOCOL_INVALID,
                    "This conversation cannot accept an interaction response.",
                    "The source cannot provide typed interaction responses.",
                ),
            )

        payload = context.trigger_event.payload
        if (
            not isinstance(payload, InteractionResponsePayload)
            or payload.interaction_id != pending.interaction.interaction_id
        ):
            kind = (
                RunDirectiveKind.WAIT_FOR_INPUT
                if isinstance(pending, AgentPendingInput)
                else RunDirectiveKind.WAIT_FOR_CONFIRMATION
            )
            return (
                session,
                RunDirective(
                    kind=kind,
                    pending_interaction=pending.interaction,
                ),
            )

        resume_update: dict[str, Any] = {"tool_loop_guard": AgentToolLoopGuard()}
        if (
            context.trigger_event.actor.kind == ActorKind.USER
            and context.trigger_event.session.session_id == context.root_event.session.session_id
            and payload.run_id == session.run_id
            and payload.interaction_kind == pending.interaction.kind
        ):
            resume_update["consecutive_public_progress_rounds"] = 0
            if session.pending_cadence_hint == "frequent_progress":
                resume_update["pending_cadence_hint"] = None
        session = session.model_copy(update=resume_update)
        if isinstance(pending, AgentPendingInput):
            transcript = list(session.transcript)
            pending_deliveries = list(session.pending_tool_result_deliveries)
            if pending.tool_call is not None and pending.tool_result is not None:
                transcript.extend(
                    tool_results_to_messages(
                        [pending.tool_call],
                        [pending.tool_result],
                        native_media_refs=native_expression_reply_supported(
                            context.root_event, target=context.trigger_event.reply_target),
                    )
                )
                pending_deliveries.append(
                    self._tool_result_delivery(
                        pending.tool_call,
                        pending.tool_result,
                    )
                )
            transcript.append(
                self._interaction_projection_message(context, pending.invocation_id)
            )
            return (
                self._save(
                    lease,
                    session.model_copy(
                        update={
                            "transcript": transcript,
                            "pending_tool_result_deliveries": pending_deliveries,
                            "pending": None,
                        }
                    ),
                ),
                None,
            )

        if isinstance(pending, AgentPendingModelConfirmation):
            transcript = [
                *session.transcript,
                self._interaction_projection_message(context, pending.invocation_id),
            ]
            return (
                self._save(
                    lease,
                    session.model_copy(
                        update={
                            "transcript": transcript,
                            "pending": None,
                        }
                    ),
                ),
                None,
            )

        if payload.decision != InteractionDecision.ACCEPTED:
            batch = self._capability_executor.resolve_confirmation_without_execution(
                pending.initial_results,
                confirmation_index=pending.confirmation_index,
                code=HUB_AGENT_CONFIRMATION_REJECTED,
                message=("The user rejected or cancelled the requested action."),
                root_event=context.root_event,
            )
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None}),
                pending.calls,
                batch.results,
                interaction_message=(self._interaction_projection_message(context, pending.invocation_id)
                                     if payload.decision_feedback is not None else None),
            )
            return session, None

        (
            scope_key,
            current_mode,
            current_control_mode,
            current_catalog,
            _current_sequence_catalog,
        ) = self._prompt_manager.resolve_capability_context(
            root_event=context.root_event,
            trigger_event=context.trigger_event,
            apply_requested_work_mode=False,
        )
        if (
            current_mode.definition.mode_id != pending.work_mode.definition.mode_id
            or current_control_mode != pending.catalog.control_mode
            or current_catalog.generation != pending.catalog.generation
            or current_catalog.catalog_hash != pending.catalog.catalog_hash
        ):
            batch = self._capability_executor.resolve_confirmation_without_execution(
                pending.initial_results,
                confirmation_index=pending.confirmation_index,
                code=HUB_AGENT_CONFIRMATION_EXPIRED,
                message=(
                    "The capability catalog or execution mode changed "
                    "before confirmation was applied."
                ),
                root_event=context.root_event,
            )
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None}),
                pending.calls,
                batch.results,
                interaction_message=(self._interaction_projection_message(context, pending.invocation_id)
                                     if payload.decision_feedback is not None else None),
            )
            return session, None

        target_call = pending.calls[pending.confirmation_index]
        target_result = pending.initial_results[pending.confirmation_index]
        host_plan = pending_host_command_plan(target_result)
        if host_plan is not None and pending.interaction.prompt != host_command_prompt(host_plan):
            raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED,
                "The displayed Windows command preview no longer matches the approval target.")
        if target_result.capability_id is None:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "The confirmation target did not resolve to a capability.",
            )
        public_web_conversation = (
            target_result.capability_id in {PUBLIC_WEB_CAPABILITY, PUBLIC_MEDIA_DISCOVER}
            and target_result.error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
        )
        if public_web_conversation:
            read_target = public_media_target if target_result.capability_id == PUBLIC_MEDIA_DISCOVER else canonical_public_web_url
            url = read_target(target_call.arguments.get("url"))
            if (url is None or pending.interaction.subject != PUBLIC_WEB_CONVERSATION_SUBJECT
                    or pending.interaction.prompt != public_web_approval_prompt(url, conversation=True)):
                raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED,
                    "The displayed public web scope did not match the approved prompt.")
        if target_result.capability_id == PUBLIC_MEDIA_DOWNLOAD:
            url = public_media_target(target_call.arguments.get("url"))
            if (url is None or target_result.error_code != PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION
                    or pending.interaction.subject != PUBLIC_MEDIA_DOWNLOAD_SUBJECT
                    or pending.interaction.prompt != public_media_download_prompt(url)):
                raise HubRuntimeError(HUB_AGENT_CONFIRMATION_EXPIRED,
                    "The displayed material import did not match the exact approval prompt.")
        if payload.decision_feedback is not None:
            candidate = None
            permitted = approved_followup_hashes(target_result.capability_id, target_call.arguments,
                                                 exact_host_plan=host_plan is not None)
            if permitted and pending.interaction.expires_at is not None and utc_now() < pending.interaction.expires_at:
                candidate = AgentApprovedToolFollowup(
                    response_event_id=context.trigger_event.event_id,
                    interaction_id=pending.interaction.interaction_id,
                    original_tool_call_id=target_call.tool_call_id,
                    capability_id=target_result.capability_id,
                    llm_name=target_call.tool_name,
                    arguments_hashes=permitted,
                    catalog_generation=pending.catalog.generation,
                    catalog_hash=pending.catalog.catalog_hash,
                    work_mode_id=pending.work_mode.definition.mode_id,
                    control_mode=pending.catalog.control_mode,
                    runtime_generation=context.generation,
                    run_revision=pending.run_revision,
                    expires_at=pending.interaction.expires_at,
                    host_command_plan_sha256=host_plan.digest if host_plan is not None else None,
                )
            guidance = (
                "To act, propose the same tool on its own with unchanged arguments. " if len(permitted) == 1 else
                "To act, propose the note default tool on its own with the same expected_revision; "
                "only the format may change (docx/ycnote). " if permitted else
                "This owner requires an independently approved exact plan; do not silently dispatch the old plan. "
            )
            batch = self._capability_executor.resolve_confirmation_without_execution(
                pending.initial_results,
                confirmation_index=pending.confirmation_index,
                code=HUB_AGENT_CONFIRMATION_APPROVED_FOLLOWUP,
                message="The user approved and added instructions. No effect has started. "
                        "Read the approval instructions before acting. " + guidance
                        + "A materially different operation still needs its usual authorization.",
                root_event=context.root_event,
            )
            session = self._append_tool_results(
                context, lease,
                session.model_copy(update={"pending": None, "approved_tool_followup": candidate}),
                pending.calls, batch.results,
                interaction_message=self._interaction_projection_message(context, pending.invocation_id),
            )
            return session, None
        grant = ConfirmationGrant(
            run_id=context.run_state.run_id,
            interaction_id=pending.interaction.interaction_id,
            tool_call_id=target_call.tool_call_id,
            capability_id=target_result.capability_id,
            arguments_hash=canonical_json_hash(target_call.arguments),
            catalog_generation=pending.catalog.generation,
            catalog_hash=pending.catalog.catalog_hash,
            work_mode_id=pending.work_mode.definition.mode_id,
            control_mode=pending.catalog.control_mode,
            session_id=context.root_event.session.session_id,
            # Retained for persisted-contract compatibility and audit only. The
            # one-shot grant is bound by the pending interaction and execution
            # fingerprint below; normal wait/queue/claim transitions advance the
            # run revision before a valid confirmation can be consumed.
            run_revision=pending.run_revision,
            host_command_plan_sha256=host_plan.digest if host_plan is not None else None,
            expires_at=pending.interaction.expires_at,
        )
        used = False

        def consume(request: ToolExecutionRequest) -> bool:
            nonlocal used
            if used:
                return False
            matches = (
                request.run_id == grant.run_id
                and request.tool_call_id == grant.tool_call_id
                and request.capability_id == grant.capability_id
                and request.arguments_hash == grant.arguments_hash
                and request.catalog_generation == grant.catalog_generation
                and request.catalog_hash == grant.catalog_hash
                and current_mode.definition.mode_id == grant.work_mode_id
                and current_control_mode == grant.control_mode
                and context.root_event.session.session_id == grant.session_id
                and payload.interaction_id == grant.interaction_id
            )
            if matches:
                used = True
            return matches

        invocation_id = pending.invocation_id
        tool_context = ToolExecutionContext(
            run_id=context.run_state.run_id,
            invocation_id=invocation_id,
            event_id=context.root_event.event_id,
            source=context.root_event.source,
            actor=context.root_event.actor,
            session=context.root_event.session,
            control_mode=current_control_mode,
            work_mode=current_mode,
            work_mode_scope_key=scope_key,
            catalog_snapshot=pending.catalog,
            reply_target=context.root_event.reply_target,
            cancellation_check=context.is_cancelled,
            logical_work_thread=context.logical_work_thread,
            effect_gate=context.begin_effect,
            confirmation_grant=grant,
            consume_confirmation_grant=consume,
            runtime_generation=context.generation,
            execution_context=context.root_event.execution,
            root_event=context.root_event,
            trigger_event=context.trigger_event,
            caller_binding=self._model_caller_binding(context, invocation_id),
            governance_caller_binding=_governance_caller_binding(context),
            public_web_conversation_confirmed=public_web_conversation,
            # The one-shot confirmation grant still authorizes execution; D3
            # only restores this provider invocation's frozen target projection.
            invocation_grants=self._invocation_grants(
                invocation_id,
                pending.calls,
            ),
            provider_invocation_admitted_at=pending.provider_invocation_admitted_at,
            allow_legacy_model_without_invocation_grant=(
                getattr(
                    self,
                    "_allow_legacy_model_without_invocation_grant",
                    False,
                )
            ),
        )
        self._assert_tool_context_thread(context, tool_context)
        context.advance_phase(
            HubRunPhase.EXECUTING_TOOL,
            current_invocation_id=invocation_id,
        )
        prepared_requests = self._capability_executor.reopen_confirmation_batch(
            pending.calls,
            confirmation_index=pending.confirmation_index,
            catalog=pending.catalog,
            context=tool_context,
        )
        batch = self._capability_executor.execute_ordered(
            pending.calls,
            catalog=pending.catalog,
            context=tool_context,
            prepared_requests=prepared_requests,
            prepared_from_index=pending.confirmation_index,
        )
        phase_state = context.advance_phase(
            HubRunPhase.PROCESSING_TOOL_RESULT,
            current_invocation_id=invocation_id,
        )
        context.raise_if_cancelled()
        if any(
            result.error_code == HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED
            for result in batch.results
        ):
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None}),
                pending.calls,
                batch.results,
            )
            directive = self._yield_at_safe_boundary(
                context,
                lease,
                session,
                active_started=active_started,
                output=None,
            )
            return session, directive
        self._publish_tool_attachments(context, invocation_id, batch.results)
        terminal = self._tool_terminal_directive(batch)
        if terminal is not None:
            session = self._append_tool_results(
                context,
                lease,
                session.model_copy(update={"pending": None}),
                pending.calls,
                batch.results,
            )
            self._record_workbench_send_outcome_unknown(context, invocation_id, batch.results)
            return session, terminal
        next_confirmation = self._confirmation_index(batch)
        if next_confirmation is not None:
            next_pending = self._confirmation_pending(
                context,
                pending.calls,
                batch,
                session=session,
                catalog=pending.catalog,
                work_mode=current_mode,
                confirmation_index=next_confirmation,
                run_revision=phase_state.revision,
                provider_invocation_admitted_at=pending.provider_invocation_admitted_at,
            )
            session = self._save(
                lease,
                session.model_copy(update={"pending": next_pending}),
            )
            return (
                session,
                RunDirective(
                    kind=RunDirectiveKind.WAIT_FOR_CONFIRMATION,
                    pending_interaction=next_pending.interaction,
                ),
            )

        session = self._append_tool_results(
            context,
            lease,
            session.model_copy(update={"pending": None}),
            pending.calls,
            batch.results,
            count_failures=True,
        )
        return session, None

    @staticmethod
    def _approved_followup_grant(
        context: RunContext, session: AgentSession, batch: AgentPendingToolBatch,
    ) -> ConfirmationGrant | None:
        binding = session.approved_tool_followup
        if binding is None or len(batch.calls) != 1 or context.is_cancelled():
            return None
        trigger = context.trigger_event
        payload = trigger.payload
        catalog = batch.catalog
        call = batch.calls[0]
        arguments_hash = canonical_json_hash(call.arguments)
        if (session.run_id != context.run_state.run_id or trigger.event_id != binding.response_event_id
                or not isinstance(payload, InteractionResponsePayload)
                or payload.run_id != session.run_id or payload.interaction_id != binding.interaction_id
                or payload.interaction_kind != InteractionKind.CONFIRMATION
                or payload.decision != InteractionDecision.ACCEPTED or payload.decision_feedback is None
                or context.generation != binding.runtime_generation or utc_now() >= binding.expires_at
                or call.tool_call_id == binding.original_tool_call_id or call.tool_name != binding.llm_name
                or arguments_hash not in binding.arguments_hashes
                or catalog.generation != binding.catalog_generation or catalog.catalog_hash != binding.catalog_hash
                or catalog.control_mode != binding.control_mode or catalog.work_mode_id != binding.work_mode_id
                or not any(item.capability_id == binding.capability_id and item.llm_name == call.tool_name
                           for item in catalog.capabilities)):
            return None
        return ConfirmationGrant(
            run_id=session.run_id, interaction_id=binding.interaction_id,
            tool_call_id=call.tool_call_id, capability_id=binding.capability_id,
            arguments_hash=arguments_hash, catalog_generation=binding.catalog_generation,
            catalog_hash=binding.catalog_hash, work_mode_id=binding.work_mode_id,
            control_mode=binding.control_mode, session_id=context.root_event.session.session_id,
            run_revision=binding.run_revision, host_command_plan_sha256=binding.host_command_plan_sha256,
            expires_at=binding.expires_at,
        )

    def _interaction_projection_message(
        self,
        context: RunContext,
        invocation_id: str,
    ) -> ChatMessage:
        information = context.model_visible_information
        if information is not None:
            return self._prompt_manager.to_model_information_message(
                information,
                source_event=context.trigger_event,
                run_id=context.run_state.run_id,
                invocation_id=invocation_id,
            )
        if self._allow_legacy_unprojected_input:
            return self._prompt_manager.to_model_user_message(
                context.trigger_event,
                run_id=context.run_state.run_id,
                invocation_id=invocation_id,
            )
        raise HubRuntimeError(
            HUB_AGENT_PROTOCOL_INVALID,
            "The interaction response has no approved model projection.",
        )

    def _handoff_to_later_input(
        self,
        context: RunContext,
        session: AgentSession,
        *,
        output: Any | None,
    ) -> bool:
        target = context.next_later_input()
        if target is None:
            return False
        target_run_id, target_event_id = target
        inherited_thread = context.inherit_later_input_work_thread(target_run_id)
        if (
            context.logical_work_thread is not None
            and inherited_thread != context.logical_work_thread
        ):
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "The same-path handoff did not preserve its logical work thread.",
            )
        invocation_id = (
            getattr(output, "invocation_id", None)
            or getattr(session.pending, "invocation_id", None)
            or new_invocation_id()
        )
        continuation = discard_unexecuted_tail_calls(session.transcript)
        prior_history = [project_history_documents(message) for message in session.prior_history]
        prior_history.append(
            self._current_projection_message(
                context,
                invocation_id=invocation_id,
            )
        )
        prior_history.extend(project_history_documents(message) for message in continuation)
        checkpoint = self._safe_boundary_checkpoint(
            context,
            session,
            output=output,
            reason="later_same_path_input",
        )
        scope_hash = _handoff_disclosure_scope_sha256(context)
        # History may cross a message boundary; a new user goal does not
        # inherit this Run's loop guard just because its path is the same.
        seeded = AgentSession(
            run_id=target_run_id,
            root_event_id=target_event_id,
            last_generation=context.generation,
            prior_history=prior_history,
            compaction_count=session.compaction_count,
            compacted_message_count=session.compacted_message_count,
            estimated_transcript_tokens=estimate_messages_tokens(prior_history),
            pending_tool_result_deliveries=(
                session.pending_tool_result_deliveries
            ),
            handoff_source_run_id=context.run_state.run_id,
            handoff_disclosure_scope_sha256=scope_hash,
            handoff_disclosure_work_thread=(
                context.logical_work_thread if inherited_thread is not None else None
            ),
            handoff_disclosure_receipt_ids=(
                self._handoff_disclosure_receipt_ids(context)
                if scope_hash is not None
                and context.logical_work_thread is not None
                and inherited_thread == context.logical_work_thread
                else ()
            ),
            safe_boundary_checkpoint=checkpoint,
        )
        self._sessions.seed_handoff(seeded)
        self._recorder.record_process_event(
            {
                "event": "agent.same_path_safe_boundary_handoff",
                "source_run_id": context.run_state.run_id,
                "target_run_id": target_run_id,
                "target_event_id": target_event_id,
                "source_invocation_id": invocation_id,
                "logical_work_thread_id": (
                    context.logical_work_thread.thread_id
                    if context.logical_work_thread is not None
                    else None
                ),
                "logical_work_thread_generation": (
                    context.logical_work_thread.generation
                    if context.logical_work_thread is not None
                    else None
                ),
            }
        )
        return True

    def _handoff_disclosure_receipt_ids(self, context: RunContext) -> tuple[str, ...]:
        repository = self._disclosure_repository
        thread = context.logical_work_thread
        if repository is None or thread is None:
            return ()
        _, _, _, catalog, _ = self._prompt_manager.resolve_capability_context(
            root_event=context.root_event,
            trigger_event=context.trigger_event,
            apply_requested_work_mode=False,
        )
        return repository.list_handoff_definition_receipt_ids(
            run_id=context.run_state.run_id,
            logical_work_thread=thread,
            catalog=catalog,
        )

    @staticmethod
    def _can_restore_handoff_disclosures(
        context: RunContext,
        session: AgentSession,
    ) -> bool:
        checkpoint = session.safe_boundary_checkpoint
        return bool(
            session.model_invocation_count == 0
            and session.handoff_source_run_id is not None
            and session.handoff_source_run_id != context.run_state.run_id
            and checkpoint is not None
            and checkpoint.reason == "later_same_path_input"
            and checkpoint.source_run_id == session.handoff_source_run_id
            and context.logical_work_thread is not None
            and session.handoff_disclosure_work_thread == context.logical_work_thread
            and session.handoff_disclosure_scope_sha256 is not None
            and session.handoff_disclosure_scope_sha256
            == _handoff_disclosure_scope_sha256(context)
        )

    def _yield_at_safe_boundary(
        self,
        context: RunContext,
        lease: AgentSessionLease,
        session: AgentSession,
        *,
        active_started: float,
        output: Any | None,
        reason: str | None = None,
        settled_model_invocation_id: str | None = None,
    ) -> RunDirective | None:
        selected_reason = reason or context.safe_boundary_reason()
        if selected_reason == "later_same_path_input":
            if not self._handoff_to_later_input(
                context,
                session,
                output=output,
            ):
                return None
            return RunDirective(
                kind=RunDirectiveKind.COMPLETE,
                safe_boundary_reason="later_same_path_input",
            )
        if selected_reason not in {
            "direct_user_interaction",
            "personality_model_switch",
            "formal_task_dependency",
            "managed_child_dependency",
        }:
            return None

        checkpoint = self._safe_boundary_checkpoint(
            context,
            session,
            output=output,
            reason=selected_reason,
        )
        pending = session.pending
        transcript = list(session.transcript)
        retire_tentative_model_result = (
            isinstance(pending, AgentPendingModelInvocation)
            and output is not None
            and settled_model_invocation_id is not None
            and pending.invocation_id == settled_model_invocation_id
            and getattr(output, "invocation_id", None) == settled_model_invocation_id
        )
        if retire_tentative_model_result:
            pending = None
            transcript = discard_unexecuted_tail_calls(transcript)
        update = {
            "pending": pending,
            "transcript": transcript,
            "safe_boundary_checkpoint": checkpoint,
            "active_elapsed_seconds": (
                session.active_elapsed_seconds + (time.monotonic() - active_started)
            ),
        }
        if retire_tentative_model_result:
            # This caller has settled provider deliveries and the invocation
            # budget. All other pending recovery/delivery obligations survive.
            update["model_result_recovery_required"] = False
        session = self._save(
            lease,
            session.model_copy(update=update),
        )
        self._recorder.record_process_event(
            {
                "event": (
                    "agent.direct_interaction_checkpoint"
                    if selected_reason == "direct_user_interaction"
                    else (
                        "agent.formal_task_dependency_checkpoint"
                        if selected_reason == "formal_task_dependency"
                        else "agent.personality_model_switch_checkpoint"
                    )
                ),
                "run_id": context.run_state.run_id,
                "source_invocation_id": (
                    getattr(output, "invocation_id", None)
                    or getattr(session.pending, "invocation_id", None)
                ),
            }
        )
        return RunDirective(
            kind=RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY,
            safe_boundary_reason=selected_reason,
        )

    def _current_projection_message(
        self,
        context: RunContext,
        *,
        invocation_id: str,
    ) -> ChatMessage:
        information = context.model_visible_information
        if information is not None:
            return self._prompt_manager.to_model_information_message(
                information,
                source_event=context.trigger_event,
                run_id=context.run_state.run_id,
                invocation_id=invocation_id,
                include_document_material=False,
            )
        if self._allow_legacy_unprojected_input:
            return self._prompt_manager.to_model_user_message(
                context.trigger_event,
                run_id=context.run_state.run_id,
                invocation_id=invocation_id,
                include_document_material=False,
            )
        raise HubRuntimeError(
            HUB_AGENT_PROTOCOL_INVALID,
            "The current input has no approved model projection.",
        )

    @staticmethod
    def _safe_boundary_checkpoint(
        context: RunContext,
        session: AgentSession,
        *,
        output: Any | None,
        reason: str,
    ) -> AgentSafeBoundaryCheckpoint:
        candidate_parts: list[str] = []
        tool_names: list[str] = []
        requested_action: str | None = None
        if output is not None:
            candidate_parts.extend(
                item.content
                for item in output.items
                if isinstance(item, AssistantMessageItem)
            )
            tool_names.extend(
                item.tool_name
                for item in output.items
                if isinstance(item, ToolCallItem)
            )
            requested_action = output.next_action.value
        elif isinstance(session.pending, AgentPendingTerminalResponse):
            candidate_parts.extend(
                str(getattr(item, "text"))
                for item in session.pending.items
                if isinstance(getattr(item, "text", None), str)
            )
            if session.pending.text is not None:
                candidate_parts.append(session.pending.text)
            requested_action = "publish_terminal_response"
        elif isinstance(session.pending, AgentPendingToolBatch):
            tool_names.extend(call.tool_name for call in session.pending.calls)
            requested_action = "execute_tools"
        candidate_text = "\n\n".join(candidate_parts).strip() or None
        if candidate_text is not None:
            candidate_text = candidate_text[:8_192]
        return AgentSafeBoundaryCheckpoint(
            source_run_id=context.run_state.run_id,
            source_event_id=context.trigger_event.event_id,
            reason=reason,
            candidate_text=candidate_text,
            proposed_tool_names=tuple(dict.fromkeys(tool_names))[:64],
            requested_action=requested_action,
        )

    def _wait_from_model_output(
        self,
        context: RunContext,
        lease: AgentSessionLease,
        session: AgentSession,
        output: Any,
    ) -> tuple[AgentSession, RunDirective]:
        assistant_items = [
            item
            for item in output.items
            if isinstance(item, (AssistantMessageItem, ToolCallItem))
        ]
        if assistant_items:
            assistant = model_output_to_assistant_message(output)
            session = self._save(
                lease,
                session.model_copy(
                    update={
                        "transcript": [
                            *session.transcript,
                            assistant,
                        ]
                    }
                ),
            )
        request = output.items[-1]
        if isinstance(request, InputRequestItem):
            pending = PendingInteraction(
                **self._interaction_expiry(),
                interaction_id=request.interaction_id,
                kind=InteractionKind.INPUT,
                requested_by_invocation_id=output.invocation_id,
                prompt=request.prompt,
                expected_format=request.expected_format,
                options=request.options,
                metadata=request.metadata,
            )
            state: Any = AgentPendingInput(
                interaction=pending,
                invocation_id=output.invocation_id,
            )
            kind = RunDirectiveKind.WAIT_FOR_INPUT
        elif isinstance(request, ConfirmationRequestItem):
            pending = PendingInteraction(
                **self._interaction_expiry(),
                interaction_id=request.interaction_id,
                kind=InteractionKind.CONFIRMATION,
                requested_by_invocation_id=output.invocation_id,
                prompt=request.prompt,
                subject=request.subject,
                metadata=request.metadata,
            )
            state = AgentPendingModelConfirmation(
                interaction=pending,
                invocation_id=output.invocation_id,
            )
            kind = RunDirectiveKind.WAIT_FOR_CONFIRMATION
        else:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "The model wait action did not contain an interaction request.",
            )
        session = self._save(
            lease,
            session.model_copy(update={"pending": state}),
        )
        return (
            session,
            RunDirective(
                kind=kind,
                pending_interaction=pending,
            ),
        )

    def _confirmation_pending(
        self,
        context: RunContext,
        calls: list[ToolCallItem],
        batch: ToolExecutionBatchResult,
        *,
        session: AgentSession,
        catalog: CapabilityCatalogSnapshot,
        work_mode: ResolvedWorkMode,
        confirmation_index: int,
        run_revision: int,
        provider_invocation_admitted_at: datetime | None = None,
    ) -> AgentPendingConfirmation:
        call = calls[confirmation_index]
        result = batch.results[confirmation_index]
        subject = result.confirmation_subject or result.capability_id or call.tool_name
        host_plan = pending_host_command_plan(result)
        registration_preview = None
        if result.error_code == HUB_SCHEDULE_AUTHORITY_CONFIRMATION_REQUIRED:
            registration_preview = result.confirmation_subject
            if not registration_preview:
                raise HubRuntimeError(HUB_AGENT_PROTOCOL_INVALID, "The exact schedule registration preview is missing.")
            subject = "登记北辰自由计划权限"
        if result.capability_id in {PUBLIC_WEB_CAPABILITY, PUBLIC_MEDIA_DISCOVER} and result.error_code in {
            PUBLIC_WEB_CONVERSATION_CONFIRMATION, PUBLIC_WEB_EXACT_CONFIRMATION,
        }:
            read_target = public_media_target if result.capability_id == PUBLIC_MEDIA_DISCOVER else canonical_public_web_url
            url = read_target(call.arguments.get("url"))
            if url is None:
                raise HubRuntimeError(HUB_AGENT_PROTOCOL_INVALID, "The canonical public web target is missing.")
            conversation = result.error_code == PUBLIC_WEB_CONVERSATION_CONFIRMATION
            subject = PUBLIC_WEB_CONVERSATION_SUBJECT if conversation else "读取公开网页正文"
            registration_preview = public_web_approval_prompt(url, conversation=conversation)
        if result.capability_id == PUBLIC_MEDIA_DOWNLOAD and result.error_code == PUBLIC_MEDIA_DOWNLOAD_CONFIRMATION:
            url = public_media_target(call.arguments.get("url"))
            if url is None:
                raise HubRuntimeError(HUB_AGENT_PROTOCOL_INVALID, "The exact public media target is missing.")
            subject = PUBLIC_MEDIA_DOWNLOAD_SUBJECT
            registration_preview = public_media_download_prompt(url)
        interaction = PendingInteraction(
            **self._interaction_expiry(),
            kind=InteractionKind.CONFIRMATION,
            requested_by_invocation_id=result.invocation_id,
            prompt=(host_command_prompt(host_plan) if host_plan is not None
                    else registration_preview
                    or _tool_confirmation_prompt(session, call, context.root_event, subject=subject)),
            subject=subject,
            metadata={
                "tool_call_id": call.tool_call_id,
                "capability_id": result.capability_id,
                "arguments_hash": canonical_json_hash(call.arguments),
                "catalog_generation": catalog.generation,
                "catalog_hash": catalog.catalog_hash,
                "work_mode_id": work_mode.definition.mode_id,
                "control_mode": catalog.control_mode.value,
                "session_id": context.root_event.session.session_id,
                "run_revision": run_revision,
                **({"execution": host_plan.execution, "command_preview_sha256": host_plan.digest}
                   if host_plan is not None else {}),
            },
        )
        return AgentPendingConfirmation(
            interaction=interaction,
            invocation_id=result.invocation_id,
            calls=calls,
            initial_results=batch.results,
            confirmation_index=confirmation_index,
            catalog=catalog,
            work_mode=work_mode,
            run_revision=run_revision,
            provider_invocation_admitted_at=provider_invocation_admitted_at,
        )

    def _interaction_expiry(self) -> dict[str, Any]:
        created_at = utc_now()
        return {
            "created_at": created_at,
            "expires_at": created_at
            + timedelta(seconds=self.config.interaction_timeout_seconds),
        }

    def _tool_context(
        self,
        context: RunContext,
        assembly: PromptAssembly,
        *,
        invocation_id: str,
    ) -> ToolExecutionContext:
        if assembly.snapshot.logical_work_thread != context.logical_work_thread:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "The frozen prompt and runtime context disagree on the logical work thread.",
            )
        tool_context = ToolExecutionContext(
            run_id=context.run_state.run_id,
            invocation_id=invocation_id,
            event_id=context.root_event.event_id,
            source=context.root_event.source,
            actor=context.root_event.actor,
            session=context.root_event.session,
            control_mode=assembly.capability_catalog.control_mode,
            work_mode=assembly.work_mode,
            work_mode_scope_key=work_mode_scope_key(context.root_event),
            catalog_snapshot=assembly.capability_catalog,
            reply_target=context.root_event.reply_target,
            cancellation_check=context.is_cancelled,
            logical_work_thread=assembly.snapshot.logical_work_thread,
            effect_gate=context.begin_effect,
            runtime_generation=context.generation,
            budget_owner_run_id=context.budget_owner_run_id,
            execution_context=context.root_event.execution,
            root_event=context.root_event,
            trigger_event=context.trigger_event,
            caller_binding=self._model_caller_binding(context, invocation_id),
            governance_caller_binding=_governance_caller_binding(context),
            monitoring_parent_invocation_id=(f"skill-child:{context.run_state.run_id}"
                                             if context.managed_child_binding is not None else None),
            allow_legacy_model_without_invocation_grant=(
                getattr(
                    self,
                    "_allow_legacy_model_without_invocation_grant",
                    False,
                )
            ),
        )
        self._assert_tool_context_thread(context, tool_context)
        return tool_context

    def _invocation_grants(
        self,
        invocation_id: str,
        calls: list[ToolCallItem],
    ) -> dict[str, Any] | None:
        repository = self._disclosure_repository
        if repository is None:
            return None
        grants = {}
        for llm_name in dict.fromkeys(call.tool_name for call in calls):
            grant = repository.lookup_invocation_grant(
                invocation_id=invocation_id,
                llm_name=llm_name,
            )
            if grant is not None:
                grants[llm_name] = grant
        return grants

    @staticmethod
    def _model_caller_binding(
        context: RunContext,
        invocation_id: str,
    ) -> ToolExecutionCallerBinding:
        thread = context.logical_work_thread
        return ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.MODEL,
            run_id=context.run_state.run_id,
            invocation_id=invocation_id,
            source_adapter=context.root_event.source.adapter,
            source_instance_id=context.root_event.source.instance_id,
            logical_thread_id=(thread.thread_id if thread is not None else None),
            logical_thread_generation=(
                thread.generation if thread is not None else None
            ),
            thread_bound=thread is not None,
        )

    @staticmethod
    def _assert_tool_context_thread(
        context: RunContext,
        tool_context: ToolExecutionContext,
    ) -> None:
        if tool_context.logical_work_thread != context.logical_work_thread:
            raise AssertionError(
                "Tool execution context did not retain the runtime-owned work thread."
            )

    @staticmethod
    def _request_input_index(
        batch: ToolExecutionBatchResult,
    ) -> int | None:
        for index, result in enumerate(batch.results):
            if result.capability_id == REQUEST_INPUT_CAPABILITY_ID:
                return index
        return None

    @staticmethod
    def _confirmation_index(
        batch: ToolExecutionBatchResult,
    ) -> int | None:
        for index, result in enumerate(batch.results):
            if result.status == ToolExecutionStatus.CONFIRMATION_REQUIRED:
                return index
        return None

    @staticmethod
    def _invalid_request_input_mix(
        calls: list[ToolCallItem],
        assembly: PromptAssembly,
    ) -> str | None:
        names = {
            item.llm_name: item.capability_id
            for item in assembly.capability_catalog.capabilities
        }
        request_input_calls = [
            call
            for call in calls
            if names.get(call.tool_name) == REQUEST_INPUT_CAPABILITY_ID
        ]
        if request_input_calls and len(calls) != 1:
            return (
                "beichen_request_input must be the only tool call in its model output."
            )
        return None

    def _prune_browser_capture_messages(
        self, context: RunContext, lease: AgentSessionLease, session: AgentSession, *,
        current_interaction_input: ChatMessage | None = None,
    ) -> AgentSession:
        # Both prompt freeze and later compaction consume this saved history.
        # Retire previous-turn documents without changing the screenshot owners.
        prior = [project_history_documents(message) for message in
                 fresh_browser_capture_model_messages(session.prior_history, capture_scope=None)]
        fresh_transcript = fresh_browser_capture_model_messages(
            session.transcript,
            capture_scope=_trusted_desktop_capture_scope(
                context.root_event.source.metadata.get("beichen_trusted_host_scope")
            ),
            local_document_run=(str(session.run_id), context.generation) if isinstance(context, RunContext) else None,
        )
        transcript = [message if message is current_interaction_input else project_history_documents(message)
                      for message in fresh_transcript]
        if prior == session.prior_history and transcript == session.transcript:
            return session
        return self._save(lease, session.model_copy(update={
            "prior_history": prior, "transcript": transcript,
        }))

    def _append_tool_results(
        self,
        context: RunContext,
        lease: AgentSessionLease,
        session: AgentSession,
        calls: list[ToolCallItem],
        results: list[ToolExecutionResult],
        *,
        count_failures: bool = False,
        interaction_message: ChatMessage | None = None,
    ) -> AgentSession:
        messages = tool_results_to_messages(calls, results, native_media_refs=native_expression_reply_supported(
            context.root_event, target=context.trigger_event.reply_target))
        pending_deliveries = [
            *session.pending_tool_result_deliveries,
            *[
                self._tool_result_delivery(call, result)
                for call, result in zip(calls, results, strict=True)
            ],
        ]
        capture_scope = _trusted_desktop_capture_scope(
            context.root_event.source.metadata.get("beichen_trusted_host_scope")
        )
        if capture_scope is not None:
            owner_id, workspace_id, desktop_worker_generation = capture_scope
            # A batch containing multiple visible CU calls did not let the model
            # judge fresh evidence between them. Do not hand it any action frame.
            ambiguous_cu_batch = sum(
                visible_computer_use_target(call.tool_name, call.arguments) is not None for call in calls
            ) > 1
            messages.extend(
                page_capture_model_messages(
                    results,
                    expected_owner_id=owner_id,
                    expected_workspace_id=workspace_id,
                    expected_generation=desktop_worker_generation,
                    browser_upload_root=self._browser_capture_upload_root,
                    browser_model_max_bytes=self._browser_capture_model_max_bytes,
                    local_document_run=(str(session.run_id), context.generation) if isinstance(context, RunContext) else None,
                    allow_computer_use_action=not ambiguous_cu_batch,
                )
            )
        if continuation := tool_error_continuation_message(results, calls=calls):
            messages.append(continuation)
        if interaction_message is not None:
            messages.append(interaction_message)
        update: dict[str, Any] = {
            "transcript": [*session.transcript, *messages],
            "pending_tool_result_deliveries": pending_deliveries,
        }
        # Legacy persisted sessions may carry the old ledger-gated material flag.
        # Frozen artifacts, not ledger writes, own the rereadable source material.
        update["formal_material_checkpoint_required"] = False
        if count_failures:
            update["consecutive_failed_tool_batches"] = self._failure_count(
                session, results
            )
        session = self._save(lease, session.model_copy(update=update))
        if getattr(context, "managed_child_binding", None) is not None:
            context.record_managed_child_evidence(ManagedChildRunEvidence(tool_receipts=tuple(results)))
        if count_failures:
            self._check_failure_limit(session)
        return session

    @staticmethod
    def _tool_result_delivery(
        call: ToolCallItem,
        result: ToolExecutionResult,
    ) -> AgentToolResultDelivery:
        if call.provider_call_id is None:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "A tool result could not be delivered without a provider call ID.",
            )
        if call.tool_call_id != result.tool_call_id:
            raise HubRuntimeError(
                HUB_AGENT_PROTOCOL_INVALID,
                "A tool result did not match its internal tool call ID.",
            )
        return AgentToolResultDelivery(
            execution_id=result.execution_id,
            source_run_id=result.run_id,
            source_invocation_id=result.invocation_id,
            provider_call_id=call.provider_call_id,
        )

    @staticmethod
    def _publish_tool_attachments(
        context: RunContext,
        invocation_id: str,
        results: list[ToolExecutionResult],
    ) -> None:
        items = project_tool_result_attachments(results)
        if not items:
            return
        signature = hashlib.sha256(
            "\0".join(item.attachment.attachment_id for item in items).encode("utf-8")
        ).hexdigest()[:16]
        emission_key = f"tool:{invocation_id}:attachments:{signature}"
        limited_items = limit_meme_output(items)
        try:
            context.publish(
                HubResponseKind.PROGRESS,
                limited_items,
                emission_key=emission_key,
            )
        except HubRuntimeError as exc:
            if limited_items is items or exc.code != HUB_RESPONSE_EMISSION_CONFLICT:
                raise
            # A pre-limit frozen emission must replay its exact original body.
            # The runtime rejects a mismatch before allocating or writing anything.
            context.publish(
                HubResponseKind.PROGRESS,
                items,
                emission_key=emission_key,
            )

    def _update_failure_counter(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
        batch: ToolExecutionBatchResult,
    ) -> AgentSession:
        count = self._failure_count(session, batch.results)
        if count != session.consecutive_failed_tool_batches:
            session = self._save(
                lease,
                session.model_copy(update={"consecutive_failed_tool_batches": count}),
            )
        self._check_failure_limit(session)
        return session

    @staticmethod
    def _failure_count(
        session: AgentSession, results: list[ToolExecutionResult]
    ) -> int:
        # A typed search failure is correction feedback, not a stalled task.
        # Other failures, including tool authorization and uncertain execution, still count.
        counted = [
            result for result in results
            if not (
                result.capability_id == "xsy.network.search"
                and result.status == ToolExecutionStatus.FAILED
                and (result.error_code or "").startswith("hub.search.")
            )
        ]
        if results and not counted:
            return session.consecutive_failed_tool_batches
        all_failed = bool(counted) and all(
            result.status != ToolExecutionStatus.SUCCEEDED for result in counted
        )
        return session.consecutive_failed_tool_batches + 1 if all_failed else 0

    def _check_failure_limit(self, session: AgentSession) -> None:
        if (
            session.consecutive_failed_tool_batches
            >= self.config.max_consecutive_failed_tool_batches
        ):
            raise HubRuntimeError(
                HUB_AGENT_TOOL_FAILURE_LIMIT,
                "Too many consecutive tool batches failed.",
            )

    def _record_workbench_send_outcome_unknown(
        self, context: RunContext, invocation_id: str, results: list[ToolExecutionResult]
    ) -> None:
        for result in results:
            if (
                result.capability_id != "beichen.workbench.control.send"
                or result.status != ToolExecutionStatus.UNCERTAIN
                or result.error_code != HUB_CAPABILITY_EXECUTION_UNCERTAIN
                or result.run_id != context.run_state.run_id
                or result.invocation_id != invocation_id
            ):
                continue
            try:
                self._recorder.record_error(
                    name="agent.workbench_send_outcome_unknown",
                    source_component="beichen.agent_runner",
                    run_id=result.run_id,
                    invocation_id=result.invocation_id,
                    event_id=context.trigger_event.event_id,
                    tool_call_id=result.tool_call_id,
                    payload={"execution_id": result.execution_id},
                )
            except Exception:
                # An unavailable diagnostic sink must not replace the stop decision.
                pass
            return

    def _tool_terminal_directive(
        self,
        batch: ToolExecutionBatchResult,
    ) -> RunDirective | None:
        statuses = {result.status for result in batch.results}
        if ToolExecutionStatus.UNCERTAIN in statuses:
            return self._fail(
                HUB_AGENT_PROTOCOL_INVALID,
                "A tool result could not be verified.",
                "A capability side effect may have occurred without durable trace.",
            )
        if ToolExecutionStatus.TIMED_OUT in statuses:
            return self._time_out(
                HUB_CAPABILITY_EXECUTION_TIMEOUT,
                "A tool execution timed out.",
                "The capability executor abandoned a timed-out handler.",
            )
        if ToolExecutionStatus.CANCELLED in statuses:
            return self._fail(
                HUB_AGENT_PROTOCOL_INVALID,
                "A tool execution was cancelled.",
                "The capability executor returned cancellation outside run shutdown.",
            )
        return None

    def _check_limits(
        self,
        session: AgentSession,
        active_started: float,
        *,
        shared_budget: BudgetSegment | None = None,
    ) -> RunDirective | None:
        model_count = session.model_invocation_count
        if shared_budget is not None:
            model_count = max(model_count, shared_budget.account.consumed.get(BudgetDimension.MODEL_INVOCATIONS, 0))
            shared_elapsed = sum(shared_budget.account.consumed.get(dimension, 0) for dimension in (
                BudgetDimension.ACTIVE_MILLISECONDS, BudgetDimension.TOOL_ACTIVE_MILLISECONDS,
            )) / 1_000
            if shared_elapsed >= self.config.max_active_seconds:
                return self._time_out(
                    HUB_AGENT_ACTIVE_TIME_EXCEEDED,
                    "The task used too much active execution time.",
                    "The original parent and managed children exhausted their shared active-time budget.",
                )
        if (
            self.config.max_model_invocations >= 0
            and model_count >= self.config.max_model_invocations
        ):
            return self._time_out(
                HUB_AGENT_MODEL_BUDGET_EXCEEDED,
                "The task used too many model calls.",
                "The configured model invocation budget was exhausted.",
            )
        if (
            active_limit := self._check_active_deadline(
                session,
                active_started,
            )
        ) is not None:
            return active_limit
        transcript_bytes = transcript_size_bytes(session.transcript)
        if transcript_bytes > self.config.max_transcript_bytes:
            return self._time_out(
                HUB_AGENT_TRANSCRIPT_LIMIT,
                "The task context grew too large.",
                "The autonomous transcript exceeded its configured byte limit.",
            )
        return None

    @staticmethod
    def _budget_renewal_context(
        segment: BudgetSegment,
        session: AgentSession,
        next_operation: str,
    ) -> BudgetRenewalContext:
        consumed = {
            dimension.value: amount
            for dimension, amount in segment.account.consumed.items()
        }
        return BudgetRenewalContext(
            progress_state={
                "account_id": segment.account.account_id,
                "run_id": segment.run_id,
                "account_revision": segment.account.revision,
                "consumed": consumed,
                "model_invocation_count": session.model_invocation_count,
                "tool_call_count": session.tool_call_count,
            },
            progress_summary=(
                f"Usage observation: {session.model_invocation_count} model "
                f"judgments and {session.tool_call_count} tool calls; next operation: "
                f"{next_operation}."
            ),
            requested_at=utc_now(),
        )

    @staticmethod
    def _ordinary_run_budget(context: RunContext, segment: BudgetSegment | None) -> bool:
        return (
            segment is not None
            and segment.account.owner_kind == BudgetOwnerKind.RUN
            and segment.account.owner_id == context.run_state.run_id
            and context.budget_owner_run_id is None
            and not context.is_auxiliary_attention()
            and not _formal_input_is_isolated(context)
        )

    def _lifecycle_budget_status(
        self, context: RunContext, session: AgentSession, segment: BudgetSegment | None, active_started: float,
    ) -> str | None:
        controller = self._budget_controller
        if controller is None or segment is None or not self._ordinary_run_budget(context, segment):
            return None
        try:
            observation = controller.observe(segment)
        except Exception:
            # Advisory only. The original reservation path still owns admission.
            observation = None
        status = render_run_budget_status(
            observation, model_headroom=controller.model_output_token_estimate,
            model_time_reservation=self._model_invocation_timeout_milliseconds,
            model_hard_remaining=(max(0, self.config.max_model_invocations - session.model_invocation_count)
                                  if self.config.max_model_invocations >= 0 else None),
            tool_hard_remaining=(max(0, self.config.max_tool_calls - session.tool_call_count)
                                 if self.config.max_tool_calls >= 0 else None),
            active_remaining_seconds=max(0, int(self.config.max_active_seconds - session.active_elapsed_seconds
                                                - (time.monotonic() - active_started))),
            planning_window=self.config.planning_prompt_remaining_invocations,
        )
        if session.handoff_source_run_id is not None and session.model_invocation_count == 0:
            status += "\n同路径先前上下文只是历史；不自动续做旧目标。按当前用户输入判断，不重放旧调用。"
        return status

    def _record_budget_review(
        self, context: RunContext, invocation_id: str, operation: str, outcome: BudgetReservationOutcome,
    ) -> None:
        decision = outcome.renewal_decision
        if decision is None or outcome.duplicate or not self._ordinary_run_budget(context, outcome.segment):
            return
        self._record_budget_event({
            "event": "agent.lifecycle_budget_renewal", "run_id": context.run_state.run_id,
            "invocation_id": invocation_id, "operation": operation, "outcome": decision.outcome.value,
            "reservation_outcome": outcome.kind.value, "reason_codes": list(decision.reason_codes),
            "account_revision": outcome.segment.account.revision,
        })

    def _record_budget_event(self, payload: dict[str, Any]) -> None:
        try:
            self._recorder.record_process_event({"component": "beichen.agent_runner", **payload})
        except Exception:
            # Diagnostics never change the reservation or stop decision.
            return

    @staticmethod
    def _tool_loop_stalled() -> RunDirective:
        return AgentRunner._fail(
            HUB_AGENT_TOOL_LOOP_STALLED,
            "The tool loop was stopped. The task is not complete.",
            "The host recorded a tool loop without verified progress.",
        )

    def _settle_model_budget(
        self,
        reservation: BudgetReservation | None,
        segment: BudgetSegment | None,
        *,
        invocation_id: str,
        estimated_request_tokens: int,
        active_milliseconds: int,
        output: Any | None,
        terminal_usage: Any | None = None,
        recovery_evidence: EvidenceReference | None = None,
    ) -> BudgetSegment | None:
        if self._budget_controller is None or reservation is None or segment is None:
            return segment
        usage = (
            output.usage
            if output is not None and output.usage is not None
            else terminal_usage
        )
        input_tokens = (
            usage.input_tokens
            if usage is not None and usage.input_tokens is not None
            else estimated_request_tokens
        )
        if usage is not None and usage.output_tokens is not None:
            output_tokens = usage.output_tokens
        elif output is not None:
            output_tokens = estimate_model_output_tokens(output)
        else:
            output_tokens = 0
        actual = {
            BudgetDimension.MODEL_INVOCATIONS: 1,
            BudgetDimension.MODEL_INPUT_TOKENS: max(0, input_tokens),
            BudgetDimension.MODEL_OUTPUT_TOKENS: max(0, output_tokens),
            BudgetDimension.ACTIVE_MILLISECONDS: max(1, active_milliseconds),
        }
        settled = (
            self._budget_controller.settle_recovered_model_invocation(
                segment, reservation, invocation_id=invocation_id, actual=actual, evidence=recovery_evidence,
            )
            if recovery_evidence is not None
            else self._budget_controller.settle(reservation, actual=actual)
        )
        return BudgetSegment(
            run_id=segment.run_id,
            account=settled.account,
            grant=segment.grant,
        )

    def _tool_batch_timeout_milliseconds(
        self,
        calls: tuple[ToolCallItem, ...] | list[ToolCallItem],
        catalog: CapabilityCatalogSnapshot,
    ) -> int:
        timeouts = {
            definition.llm_name: (
                definition.timeout_seconds or self._default_tool_timeout_seconds
            )
            for definition in catalog.capabilities
        }
        return max(
            1,
            int(
                sum(
                    timeouts.get(
                        call.tool_name,
                        self._default_tool_timeout_seconds,
                    )
                    for call in calls
                )
                * 1_000
            ),
        )

    @staticmethod
    def _budget_failure_directive(
        kind: BudgetReservationOutcomeKind,
        *,
        resource: str,
    ) -> RunDirective:
        code = (
            HUB_AGENT_TOOL_BUDGET_EXCEEDED
            if resource == "tool batch"
            else HUB_AGENT_MODEL_BUDGET_EXCEEDED
        )
        if kind == BudgetReservationOutcomeKind.REQUIRES_USER:
            public_message = "The next lifecycle budget segment requires review."
        elif kind == BudgetReservationOutcomeKind.FUSED:
            public_message = "The lifecycle budget was stopped by the safety fuse."
        else:
            public_message = "The lifecycle budget could not authorize more work."
        return AgentRunner._time_out(
            code,
            public_message,
            f"{resource} reservation ended with lifecycle outcome {kind.value}.",
        )

    def _budget_frozen_prompt(self, frozen: FrozenPromptContext) -> RequestContextBudget:
        return budget_request_context(
            fixed_messages=frozen.fixed_messages,
            transcript=[*frozen.prior_messages, *frozen.continuation_messages],
            tools=frozen.capability_catalog.tools,
            max_context_tokens=self.config.max_context_tokens,
            reserved_output_tokens=self.config.reserved_output_tokens,
            max_transcript_bytes=self.config.max_transcript_bytes,
            target_ratio=self.config.compaction_target_ratio,
        )

    def _compact_session_transcript(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
    ) -> AgentSession:
        transcript_budget = (
            self.config.max_context_tokens - self.config.reserved_output_tokens
        )
        if (
            estimate_messages_tokens(session.transcript) <= self.config.max_context_tokens
            and transcript_size_bytes(session.transcript) <= self.config.max_transcript_bytes
        ):
            result = TranscriptCompaction(
                session.transcript, estimate_messages_tokens(session.transcript)
            )
        else:
            result = compact_transcript(
                session.transcript,
                max_tokens=transcript_budget,
                max_bytes=self.config.max_transcript_bytes,
                target_ratio=self.config.compaction_target_ratio,
            )
        return self._apply_transcript_compaction(
            lease,
            session,
            result,
            context_token_budget=transcript_budget,
        )

    def _apply_transcript_compaction(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
        result: TranscriptCompaction,
        *,
        context_token_budget: int,
    ) -> AgentSession:
        if (
            result.messages == session.transcript
            and result.estimated_tokens == session.estimated_transcript_tokens
        ):
            return session
        update: dict[str, Any] = {
            "transcript": result.messages,
            "estimated_transcript_tokens": result.estimated_tokens,
        }
        if result.removed_messages:
            update.update(
                {
                    "compaction_count": session.compaction_count + 1,
                    "compacted_message_count": (
                        session.compacted_message_count + result.removed_messages
                    ),
                }
            )
            self._recorder.record_process_event(
                {
                    "event": "agent.transcript_compacted",
                    "run_id": session.run_id,
                    "removed_messages": result.removed_messages,
                    "retained_messages": len(result.messages),
                    "estimated_tokens": result.estimated_tokens,
                    "context_token_budget": context_token_budget,
                }
            )
        return self._save(lease, session.model_copy(update=update))

    def _apply_frozen_history_compaction(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
        *,
        context_token_budget: int,
    ) -> AgentSession:
        history = [*session.prior_history, *session.transcript]
        estimated_tokens = estimate_messages_tokens(history)
        # JSON envelopes and token rounding are not additive across the two lists.
        if (
            estimated_tokens <= context_token_budget
            and transcript_size_bytes(history) <= self.config.max_transcript_bytes
        ):
            if estimated_tokens == session.estimated_transcript_tokens:
                return session
            return self._save(
                lease,
                session.model_copy(
                    update={"estimated_transcript_tokens": estimated_tokens}
                ),
            )
        continuation = compact_transcript(
            session.transcript,
            max_tokens=max(1, context_token_budget),
            max_bytes=self.config.max_transcript_bytes,
            target_ratio=self.config.compaction_target_ratio,
        )
        remaining_tokens = max(
            1,
            context_token_budget - continuation.estimated_tokens,
        )
        remaining_bytes = max(
            1,
            self.config.max_transcript_bytes
            - transcript_size_bytes(continuation.messages),
        )
        prior = compact_transcript(
            session.prior_history,
            max_tokens=remaining_tokens,
            max_bytes=remaining_bytes,
            target_ratio=self.config.compaction_target_ratio,
        )
        estimated_tokens = estimate_messages_tokens(
            [*prior.messages, *continuation.messages]
        )
        removed_messages = prior.removed_messages + continuation.removed_messages
        if (
            prior.messages == session.prior_history
            and continuation.messages == session.transcript
            and estimated_tokens == session.estimated_transcript_tokens
        ):
            return session
        update: dict[str, Any] = {
            "prior_history": prior.messages,
            "transcript": continuation.messages,
            "estimated_transcript_tokens": estimated_tokens,
        }
        if removed_messages:
            update.update(
                {
                    "compaction_count": session.compaction_count + 1,
                    "compacted_message_count": (
                        session.compacted_message_count + removed_messages
                    ),
                }
            )
            self._recorder.record_process_event(
                {
                    "event": "agent.history_compacted",
                    "run_id": session.run_id,
                    "removed_prior_messages": prior.removed_messages,
                    "removed_continuation_messages": continuation.removed_messages,
                    "retained_prior_messages": len(prior.messages),
                    "retained_continuation_messages": len(
                        continuation.messages
                    ),
                    "estimated_tokens": estimated_tokens,
                    "context_token_budget": context_token_budget,
                }
            )
        return self._save(lease, session.model_copy(update=update))

    def _check_active_deadline(
        self,
        session: AgentSession,
        active_started: float,
    ) -> RunDirective | None:
        if (
            session.active_elapsed_seconds + (time.monotonic() - active_started)
            < self.config.max_active_seconds
        ):
            return None
        return self._time_out(
            HUB_AGENT_ACTIVE_TIME_EXCEEDED,
            "The task exceeded its active execution time.",
            "The configured active execution deadline was reached.",
        )

    def _pause_and_return(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
        active_started: float,
        directive: RunDirective,
    ) -> RunDirective:
        elapsed = time.monotonic() - active_started
        self._save(
            lease,
            session.model_copy(
                update={
                    "active_elapsed_seconds": (session.active_elapsed_seconds + elapsed)
                }
            ),
        )
        return directive

    def _protocol_failure(
        self,
        context: RunContext,
        lease: AgentSessionLease,
        session: AgentSession,
        detail: str,
        *,
        invocation_id: str | None = None,
    ) -> RunDirective:
        session = self._save(
            lease,
            session.model_copy(
                update={"protocol_failure_count": (session.protocol_failure_count + 1)}
            ),
        )
        self._recorder.record_error(
            name="agent.protocol_invalid",
            source_component="beichen.agent_runner",
            run_id=context.run_state.run_id,
            invocation_id=invocation_id,
            event_id=context.trigger_event.event_id,
            payload={"detail": detail},
        )
        self._sessions.delete(lease)
        return self._fail(
            HUB_AGENT_PROTOCOL_INVALID,
            "The model returned an invalid execution response.",
            detail,
        )

    def _save(
        self,
        lease: AgentSessionLease,
        session: AgentSession,
    ) -> AgentSession:
        if session.model_result_recovery_required and isinstance(session.pending, (
            AgentPendingToolBatch, AgentPendingInput, AgentPendingConfirmation, AgentPendingModelConfirmation,
        )):
            session = session.model_copy(update={"model_result_recovery_required": False})
        return self._sessions.save(lease, session)

    def _record_runner_error(
        self,
        context: RunContext,
        exc: Exception,
        session: AgentSession,
    ) -> None:
        try:
            self._recorder.record_error(
                name="agent.runner_failed",
                source_component="beichen.agent_runner",
                run_id=context.run_state.run_id,
                invocation_id=context.run_state.current_invocation_id,
                event_id=context.trigger_event.event_id,
                payload={
                    "exception_type": type(exc).__name__,
                    "exception_message": str(exc),
                    "session_revision": session.revision,
                },
            )
        except Exception:
            return

    @staticmethod
    def _model_failure_detail(invocation: Any) -> str:
        error = invocation.terminal_event.error
        if error is None:
            return "The model invocation ended in a failed state."
        return f"{error.code}: {error.message}"

    @staticmethod
    def _model_failure_diagnostic(
        invocation: Any,
    ) -> ModelFailureDiagnostic | None:
        try:
            return AgentRunner._build_model_failure_diagnostic(invocation)
        except Exception:
            # Diagnostics are observational. A malformed optional fact must not
            # replace the existing model-failure result with a new exception.
            return None

    @staticmethod
    def _build_model_failure_diagnostic(
        invocation: Any,
    ) -> ModelFailureDiagnostic | None:
        error = invocation.terminal_event.error
        if error is None:
            return None
        allowed_codes = {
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
        }
        allowed_modules = {"MANAGER", "MSG", "QUEUE", "REMOTE", "TASK"}
        if (
            error.code not in allowed_codes
            or error.module not in allowed_modules
            or error.module != error.code.split("-", 1)[0]
        ):
            return None

        def milliseconds(value: Any) -> int | None:
            if (
                isinstance(value, bool)
                or not isinstance(value, (int, float))
                or not math.isfinite(float(value))
                or value < 0
                or value > 86_400
            ):
                return None
            return round(float(value) * 1_000)

        event_types = {event.event_type for event in invocation.events}
        terminal = invocation.terminal_event
        if not 1 <= terminal.attempt <= 100:
            return None
        timeout_subtype = None
        error_details = getattr(error, "details", None)
        if error.code == "QUEUE-003" and isinstance(error_details, dict):
            candidate = error_details.get("timeout_subtype")
            if candidate in {
                "connect",
                "read",
                "write",
                "pool",
                "unknown",
                "total_budget",
            }:
                timeout_subtype = candidate
        return ModelFailureDiagnostic(
            error_code=error.code,
            error_module=error.module,
            llm_error_retryable=bool(error.retryable),
            llm_attempt=terminal.attempt,
            timeout_subtype=timeout_subtype,
            queue_milliseconds=milliseconds(terminal.timing.queue_seconds),
            total_milliseconds=milliseconds(terminal.timing.total_seconds),
            task_started_observed=LLMEventType.TASK_STARTED in event_types,
            stream_started_observed=LLMEventType.STREAM_STARTED in event_types,
            stream_delta_observed=LLMEventType.STREAM_DELTA in event_types,
            stream_reset_observed=LLMEventType.STREAM_RESET in event_types,
            task_progress_observed=LLMEventType.TASK_PROGRESS in event_types,
            task_failed_observed=LLMEventType.TASK_FAILED in event_types,
            event_history_truncated=invocation.dropped_event_count > 0,
        )

    @staticmethod
    def _fail(
        code: str,
        public_message: str,
        internal_message: str,
        *,
        model_failure_diagnostic: ModelFailureDiagnostic | None = None,
    ) -> RunDirective:
        return RunDirective(
            kind=RunDirectiveKind.FAIL,
            failure_code=code,
            public_message=public_message,
            internal_message=internal_message,
            model_failure_diagnostic=model_failure_diagnostic,
        )

    @staticmethod
    def _time_out(
        code: str,
        public_message: str,
        internal_message: str,
    ) -> RunDirective:
        return RunDirective(
            kind=RunDirectiveKind.TIME_OUT,
            failure_code=code,
            public_message=public_message,
            internal_message=internal_message,
        )


def _tool_execution_is_forbidden(context: RunContext) -> bool:
    return context.root_event.source.metadata.get("tool_policy") == "formal_no_tools"


def _formal_input_is_isolated(context: RunContext) -> bool:
    return (
        context.root_event.source.metadata.get("context_policy") == "formal_input_only"
    )
