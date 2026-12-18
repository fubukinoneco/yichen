from __future__ import annotations

import hashlib
import json
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Any, Protocol

from core.llm_core import ChatMessage, ContentPart as CoreContentPart, ToolDefinition
from core.shared.conversation_expression import EXPRESSION_HINT, SHARED_EXPRESSION_HINT

from ..capabilities.packages import visible_packages
from ..capabilities.disclosure_repository import CapabilityDisclosureRepository
from ..capabilities.scoped_disclosure import ScopedDefinitionDisclosure, contextual_definitions_allowed
from ..capture_evidence import trusted_desktop_capture_scope
from ..connectors.napcat import NAPCAT_CONNECTOR_ID, qq_reply_mention_actor
from ..connectors.native import native_expression_reply_supported
from ..conversation_expression import SHARED_SILENT_FINAL, shared_expression_reply_supported
from ..public_web import PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_TOOL, native_public_web_scope
from ..sequence_protocol.guidance import YICHEN_OPERATING_GUIDE_ID
from ..sequence_protocol.guidance_reader import LOCAL_EXPRESSION_GUIDE_PURPOSE
from ..vision_observer import VISION_OBSERVER_CAPABILITY_IDS, is_vision_observer_event, vision_observer_event_scope
from ..contracts import (
    AbilityProtocolCatalogSnapshot,
    ActorKind,
    AgentSafeBoundaryCheckpoint,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityDefinitionReceipt,
    CapabilityExposureMode,
    CapabilityInvocationGrant,
    CapabilityInvocationProjection,
    CapabilityInvocationTarget,
    CapabilityProtocolInvocationProjection,
    CapabilityProtocolInvocationTarget,
    CapabilityTargetKind,
    ContextQuery,
    ContextProviderObservation,
    ContextRetrievalResult,
    ControlMode,
    EventType,
    FrozenPromptContext,
    InboundEvent,
    InteractionResponsePayload,
    InvocationId,
    LogicalWorkThreadRef,
    ModelInvocationBinding,
    PromptAssembly,
    PromptModuleId,
    PromptSnapshot,
    RenderedPromptModule,
    ReplyPolicy,
    ResolvedWorkMode,
    RunId,
    SelectedContextFragment,
    SessionScope,
    new_invocation_id,
    utc_now,
)
from ..contracts.agent import AgentToolResultDelivery, CadenceHint
from ..contracts.capability import (
    MAX_TYPED_INVOCATION_SCHEMA_BYTES,
    build_protocol_invocation_projection,
    build_typed_invocation_projection,
    provider_tool_schema_bytes,
)
from ..errors import (
    HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
    HUB_PROMPT_SNAPSHOT_SAVE_FAILED,
    HubRuntimeError,
)
from ..information_control.contracts import InformationCategory, ModelVisibleInformation
from ..tool_failure_diagnostics import D3OmissionReason, MAX_D3_OMISSION_DETAILS
from ..xingshi_boundary_pending import TASK_BOUNDARY_PROVIDER, TaskBoundaryPendingRepository
from ..recovery.self_repair_policy import (
    RecoveryStateProvider,
    active_self_repair_state,
    is_self_repair_capability,
    self_repair_event_activation,
)
from .config import DEFAULT_MODULE_ORDER, PromptConfigStore, PromptingConfig
from .computer_use import computer_use_result_projection
from .content_adapter import CurrentContentAdapter, project_history_documents, project_tool_model_attachments
from .context import CompositeContextProvider, ContextRetriever
from .formal_profile import (
    FORMAL_MODULE_CONTENT,
    FORMAL_MODULE_ORDER,
    FORMAL_MODULE_SOURCES,
    FORMAL_SYSTEM_PROMPT,
)
from .modules import (
    FRAMEWORK_PROMPT,
    PERMISSION_PROMPT,
    EmptyToolNavigationProvider,
    EmptySequenceProtocolNavigationProvider,
    SequenceProtocolNavigationProvider,
    ToolNavigationProvider,
    render_memory_context,
    render_personality,
    render_task_context,
    render_tool_navigation,
)
from .modules.memory_context import render_current_time
from .modules.output_protocol import render_output_protocol
from .modules.tool_navigation import render_conversation_cadence
from .persona_store import JsonPersonaStateStore, PersonaStateStore
from .snapshot_store import (
    InMemoryPromptSnapshotRepository,
    PromptSnapshotRepository,
)


MODULE_TITLES = {
    PromptModuleId.PERSONALITY: "人格",
    PromptModuleId.FRAMEWORK: "框架",
    PromptModuleId.PERMISSION: "权限",
    PromptModuleId.TOOL_NAVIGATION: "工具导航",
    PromptModuleId.MEMORY_CONTEXT: "记忆上下文",
    PromptModuleId.TASK_CONTEXT: "任务上下文",
    PromptModuleId.OUTPUT_PROTOCOL: "输出协议",
}
CONVERSATION_CADENCE_SOURCE = "runtime:conversation_cadence"
_LATE_CLOCK_SOURCE = "runtime:late_context:current_time"

_AUXILIARY_FORBIDDEN_CAPABILITIES = {
    "beichen.personality.update",
    "beichen.module.reload",
    "beichen.xingshi.audit_cognition",
}
_AUXILIARY_FORBIDDEN_PREFIXES = (
    "beichen.admin.",
    "beichen.governance.",
    "beichen.root.",
)
_D3_OMISSION_PRIORITY = {
    D3OmissionReason.DEFINITION_INVALID: 0,
    D3OmissionReason.DEFINITION_EXPIRED: 1,
    D3OmissionReason.SAME_INVOCATION: 2,
    D3OmissionReason.TOOL_LIMIT: 3,
    D3OmissionReason.SCHEMA_LIMIT: 3,
    D3OmissionReason.PREREQUISITE_MISSING: 3,
}
_FORMAL_LONG_TASK_CAPABILITIES = frozenset(
    {
        "beichen.xingshi.formal_task.source",
        "beichen.xingshi.formal_task.cognition",
        "beichen.xingshi.formal_task.reflection",
        "beichen.xingshi.formal_task.stage",
        "beichen.xingshi.formal_task.review",
        "beichen.xingshi.formal_task.finish",
        "xsy.notebook.ledger_write",
        "xsy.notebook.ledger_query",
        "xsy.notebook.ledger_clear",
        "beichen.xingshi.query_business",
        "beichen.xingshi.get_business",
        "beichen.xingshi.get_cognition",
        "beichen.xingshi.audit_cognition",
    }
)


def work_mode_scope_key(event: InboundEvent) -> str:
    identity = {
        "adapter": event.source.adapter,
        "instance_id": event.source.instance_id,
        "session_id": event.session.session_id,
    }
    canonical = json.dumps(
        identity,
        ensure_ascii=True,
        sort_keys=True,
        separators=(",", ":"),
    )
    digest = hashlib.sha256(canonical.encode("utf-8")).hexdigest()
    return f"work-mode:{digest}"


def _represented_information_ids(
    current_source_id: str | None,
    prior_messages: Sequence[ChatMessage],
    continuation_messages: Sequence[ChatMessage],
) -> list[str]:
    return list(
        dict.fromkeys(
            source_id
            for source_id in (
                current_source_id,
                *(
                    message.context_source_information_id
                    for message in (*prior_messages, *continuation_messages)
                ),
            )
            if source_id is not None
        )
    )


def _is_public_human_conversation(
    root_event: InboundEvent,
    trigger_event: InboundEvent,
    run_id: RunId,
    current_information: ModelVisibleInformation | None,
) -> bool:
    reply_policy = root_event.source.metadata.get("reply_policy")
    if (
        root_event.event_type != EventType.MESSAGE
        or root_event.actor.kind != ActorKind.USER
        or root_event.reply_target is None
        or reply_policy in (ReplyPolicy.NO_REPLY, ReplyPolicy.SILENT_TASK)
        or root_event.session.scope not in {
            SessionScope.DIRECT,
            SessionScope.GROUP,
            SessionScope.CHANNEL,
            SessionScope.THREAD,
        }
    ):
        return False
    if any(
        event.metadata.get("beichen_agent_task_feedback") is True
        for event in (root_event, trigger_event)
    ):
        return False
    if current_information is not None and current_information.category not in {
        InformationCategory.HUMAN_MESSAGE,
        InformationCategory.INTERACTION_RESPONSE,
    }:
        return False
    if trigger_event.event_id == root_event.event_id:
        return True

    # An admitted interaction can inherit the root reply target even when the
    # connector would not reply to that same message outside the waiting Run.
    payload = trigger_event.payload
    return (
        isinstance(payload, InteractionResponsePayload)
        and payload.run_id == run_id
        and trigger_event.actor.kind == ActorKind.USER
        and trigger_event.session.session_id == root_event.session.session_id
    )


class ImageCaptioner(Protocol):
    def __call__(
        self, message: ChatMessage, *, run_id: RunId, invocation_id: InvocationId,
        observation_goal: str | None = None,
    ) -> ChatMessage: ...


class PromptManager:
    _MAX_D3_TOOLS_PER_INVOCATION = 8
    _MAX_D3_SCHEMA_BYTES = MAX_TYPED_INVOCATION_SCHEMA_BYTES

    def __init__(
        self,
        *,
        config: PromptingConfig | None = None,
        config_dir: str | Path | None = None,
        persona_store: PersonaStateStore | None = None,
        context_retriever: ContextRetriever | None = None,
        content_adapter: CurrentContentAdapter | None = None,
        tool_navigation_provider: ToolNavigationProvider | None = None,
        sequence_protocol_provider: (SequenceProtocolNavigationProvider | None) = None,
        snapshot_repository: PromptSnapshotRepository | None = None,
        assistant_name_provider: Callable[[], str] | None = None,
        image_captioner: ImageCaptioner | None = None,
        disclosure_repository: CapabilityDisclosureRepository | None = None,
        receipt_prerequisite_provider: (
            Callable[[str, LogicalWorkThreadRef | None], bool | None] | None
        ) = None,
        recovery_state_provider: RecoveryStateProvider | None = None,
        scoped_disclosure: ScopedDefinitionDisclosure | None = None,
        task_boundary_repository: TaskBoundaryPendingRepository | None = None,
        meme_library: Any | None = None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        self._fixed_config = config
        self._config_store = PromptConfigStore(config_dir)
        self.config = config or self._config_store.load()
        self.persona_store = persona_store or JsonPersonaStateStore(
            max_personality_characters=(self.config.max_personality_characters),
            max_work_mode_prompt_characters=(
                self.config.max_work_mode_prompt_characters
            ),
        )
        self.context_retriever = context_retriever or CompositeContextProvider(
            max_fragments=self.config.max_context_fragments,
            max_characters=self.config.max_context_characters,
        )
        self.content_adapter = content_adapter or CurrentContentAdapter()
        self.tool_navigation_provider = (
            tool_navigation_provider or EmptyToolNavigationProvider()
        )
        self.sequence_protocol_provider = (
            sequence_protocol_provider or EmptySequenceProtocolNavigationProvider()
        )
        self.snapshot_repository = (
            snapshot_repository or InMemoryPromptSnapshotRepository()
        )
        self._assistant_name_provider = assistant_name_provider or (lambda: "北辰中枢")
        self._image_captioner = image_captioner
        self._disclosure_repository = disclosure_repository
        self._receipt_prerequisite_provider = receipt_prerequisite_provider
        self._recovery_state_provider = recovery_state_provider
        self._scoped_disclosure = scoped_disclosure
        self._task_boundary_repository = task_boundary_repository
        self._meme_library = meme_library

    @property
    def disclosure_repository(self) -> CapabilityDisclosureRepository | None:
        """Durable D2/D3 store used by this prompt boundary, if configured."""

        return self._disclosure_repository

    def to_model_user_message(
        self,
        event: InboundEvent,
        *,
        run_id: RunId,
        invocation_id: InvocationId,
        include_document_material: bool = True,
    ) -> ChatMessage:
        message = self.content_adapter.to_user_message(event, include_document_material=include_document_material)
        if self._image_captioner is not None and any(part.type == "image" for part in message.content):
            message = self._image_captioner(
                message,
                run_id=run_id,
                invocation_id=invocation_id,
                observation_goal=self.content_adapter.caption_observation_goal(event),
            )
        return message

    def to_model_information_message(
        self,
        information: ModelVisibleInformation,
        *,
        source_event: InboundEvent,
        run_id: RunId,
        invocation_id: InvocationId,
        include_document_material: bool = True,
    ) -> ChatMessage:
        """Render only the already-approved model projection of an input."""

        message = self.content_adapter.to_projected_user_message(
            information,
            source_event=source_event,
            include_document_material=include_document_material,
        )
        if self._image_captioner is not None and any(part.type == "image" for part in message.content):
            message = self._image_captioner(
                message,
                run_id=run_id,
                invocation_id=invocation_id,
                observation_goal=self.content_adapter.caption_observation_goal(source_event, information),
            )
        return message

    def reload(self) -> PromptingConfig:
        if self._fixed_config is not None:
            self.config = self._fixed_config
        else:
            self.config = self._config_store.load()
        return self.config

    def assemble(
        self,
        *,
        root_event: InboundEvent,
        trigger_event: InboundEvent,
        run_id: RunId,
        invocation_id: InvocationId,
        logical_work_thread: LogicalWorkThreadRef | None = None,
        prior_messages: Sequence[ChatMessage] = (),
        continuation_messages: Sequence[ChatMessage] = (),
        current_information: ModelVisibleInformation | None = None,
        model_binding: ModelInvocationBinding | None = None,
        auxiliary_attention: bool = False,
        safe_boundary_checkpoint: AgentSafeBoundaryCheckpoint | None = None,
        apply_requested_work_mode: bool = True,
        model_invocation_count: int = 0,
        max_model_invocations: int = -1,
        tool_call_count: int = 0,
        tool_progress_notice_threshold: int = 15,
        planning_prompt_remaining_invocations: int = 3,
        pending_cadence_hint: CadenceHint | None = None,
        silent_tool_rounds: int = 0,
        consecutive_public_progress_rounds: int = 0,
        managed_child: bool = False,
        runtime_generation: int = 0,
        persist_snapshot: bool = True,
    ) -> PromptAssembly:
        frozen = self.freeze(
            root_event=root_event,
            trigger_event=trigger_event,
            run_id=run_id,
            logical_work_thread=logical_work_thread,
            invocation_id=invocation_id,
            prior_messages=prior_messages,
            continuation_messages=continuation_messages,
            current_information=current_information,
            model_binding=model_binding,
            auxiliary_attention=auxiliary_attention,
            safe_boundary_checkpoint=safe_boundary_checkpoint,
            apply_requested_work_mode=apply_requested_work_mode,
            model_invocation_count=model_invocation_count,
            max_model_invocations=max_model_invocations,
            tool_call_count=tool_call_count,
            tool_progress_notice_threshold=tool_progress_notice_threshold,
            planning_prompt_remaining_invocations=(
                planning_prompt_remaining_invocations
            ),
            pending_cadence_hint=pending_cadence_hint,
            silent_tool_rounds=silent_tool_rounds,
            consecutive_public_progress_rounds=consecutive_public_progress_rounds,
            managed_child=managed_child,
            runtime_generation=runtime_generation,
        )
        return self.assemble_frozen(
            frozen,
            persist_snapshot=persist_snapshot,
        )

    def freeze(
        self,
        *,
        root_event: InboundEvent,
        trigger_event: InboundEvent,
        run_id: RunId,
        invocation_id: InvocationId,
        logical_work_thread: LogicalWorkThreadRef | None = None,
        prior_messages: Sequence[ChatMessage] = (),
        continuation_messages: Sequence[ChatMessage] = (),
        current_information: ModelVisibleInformation | None = None,
        model_binding: ModelInvocationBinding | None = None,
        auxiliary_attention: bool = False,
        safe_boundary_checkpoint: AgentSafeBoundaryCheckpoint | None = None,
        apply_requested_work_mode: bool = True,
        model_invocation_count: int = 0,
        max_model_invocations: int = -1,
        tool_call_count: int = 0,
        tool_progress_notice_threshold: int = 15,
        planning_prompt_remaining_invocations: int = 3,
        pending_cadence_hint: CadenceHint | None = None,
        silent_tool_rounds: int = 0,
        consecutive_public_progress_rounds: int = 0,
        managed_child: bool = False,
        runtime_generation: int = 0,
        handoff_source_run_id: RunId | None = None,
        handoff_receipt_ids: tuple[str, ...] = (),
        lifecycle_budget_status: str | None = None,
        pending_tool_result_deliveries: Sequence[AgentToolResultDelivery] = (),
        include_root_document_material: bool = True,
        current_interaction_input: ChatMessage | None = None,
        resumed_root_information: ModelVisibleInformation | None = None,
    ) -> FrozenPromptContext:
        frozen_at = utc_now()
        (
            scope_key,
            work_mode,
            control_mode,
            capability_catalog,
            sequence_protocol_catalog,
        ) = self.resolve_capability_context(
            root_event=root_event,
            trigger_event=trigger_event,
            apply_requested_work_mode=apply_requested_work_mode,
            background=auxiliary_attention or managed_child,
        )
        unfiltered_capability_catalog = capability_catalog
        vision_observer = is_vision_observer_event(root_event)
        self_repair = active_self_repair_state(self._recovery_state_provider)
        event_activation = self_repair_event_activation(root_event)
        stale_self_repair = event_activation is not None and (
            self_repair is None or event_activation != self_repair["activation_id"]
        )
        if self_repair is not None or stale_self_repair:
            allowed = [
                item
                for item in capability_catalog.capabilities
                if not stale_self_repair and is_self_repair_capability(item)
            ]
            capability_catalog = CapabilityCatalogSnapshot.create(
                generation=capability_catalog.generation,
                work_mode_id=capability_catalog.work_mode_id,
                control_mode=capability_catalog.control_mode,
                capabilities=allowed,
                provider_capability_ids=[item.capability_id for item in allowed],
            )
        if self_repair is None and self._disclosure_repository is not None:
            capability_catalog = self._project_d0_provider_tools(capability_catalog)
        if auxiliary_attention:
            capability_catalog = self._filter_capabilities_for_auxiliary_attention(
                capability_catalog
            )
        # Self-repair is a runtime isolation state, not a speaker-role
        # permission.  Keep the fixed self-repair tools only and suppress
        # ordinary sequence protocols for every source equally.
        if sequence_protocol_catalog is not None and (
            self_repair is not None or stale_self_repair
        ):
            sequence_protocol_catalog = AbilityProtocolCatalogSnapshot.create(
                generation=sequence_protocol_catalog.generation,
                protocols=[],
                groups=[],
            )
        from core.resource_knowledge.tasks import knowledge_event_kind, task_capabilities

        knowledge_kind = knowledge_event_kind(root_event)
        formal_input_only = (
            trigger_event.source.metadata.get("context_policy") == "formal_input_only"
        )
        formal_tool_policy = trigger_event.source.metadata.get("tool_policy")
        formal_long_task = (
            formal_input_only and formal_tool_policy == "formal_long_task"
        )
        strict_formal_input_only = formal_input_only and not formal_long_task
        formal_no_tools = formal_tool_policy == "formal_no_tools" or (
            formal_input_only and not formal_long_task
        )
        contextual_capability_ids: frozenset[str] = frozenset()
        observed_tool_receipts: list[CapabilityDefinitionReceipt] = []
        if knowledge_kind is not None:
            allowed_ids = task_capabilities(knowledge_kind) if (
                self_repair is None and not stale_self_repair and not auxiliary_attention
            ) else frozenset()
            allowed = [item for item in unfiltered_capability_catalog.capabilities
                       if item.enabled and item.llm_callable and item.capability_id in allowed_ids]
            capability_catalog = self._bind_host_scoped_d3_tools(
                catalog=CapabilityCatalogSnapshot.create(
                    generation=unfiltered_capability_catalog.generation,
                    work_mode_id=unfiltered_capability_catalog.work_mode_id,
                    control_mode=unfiltered_capability_catalog.control_mode,
                    capabilities=allowed,
                    packages=visible_packages(allowed, unfiltered_capability_catalog.packages),
                    provider_capability_ids=[item.capability_id for item in allowed],
                ),
                run_id=run_id,
                invocation_id=invocation_id,
                logical_work_thread=logical_work_thread,
                work_mode=work_mode,
                control_mode=control_mode,
                model_binding=model_binding,
                runtime_generation=runtime_generation,
            )
            if sequence_protocol_catalog is not None:
                sequence_protocol_catalog = AbilityProtocolCatalogSnapshot.create(
                    generation=sequence_protocol_catalog.generation, protocols=[], groups=[],
                )
        elif formal_no_tools:
            capability_catalog = CapabilityCatalogSnapshot.create(
                generation=capability_catalog.generation,
                work_mode_id=capability_catalog.work_mode_id,
                control_mode=capability_catalog.control_mode,
                capabilities=[],
            )
            if sequence_protocol_catalog is not None:
                sequence_protocol_catalog = AbilityProtocolCatalogSnapshot.create(
                    generation=sequence_protocol_catalog.generation,
                    protocols=[],
                    groups=[],
                )
        elif formal_long_task:
            allowed_ids = _FORMAL_LONG_TASK_CAPABILITIES
            allowed = [
                item
                for item in unfiltered_capability_catalog.capabilities
                if item.capability_id in allowed_ids
            ]
            if {item.capability_id for item in allowed} != set(allowed_ids):
                capability_catalog = CapabilityCatalogSnapshot.create(
                    generation=unfiltered_capability_catalog.generation,
                    work_mode_id=unfiltered_capability_catalog.work_mode_id,
                    control_mode=unfiltered_capability_catalog.control_mode,
                    capabilities=[],
                )
            else:
                capability_catalog = CapabilityCatalogSnapshot.create(
                    generation=unfiltered_capability_catalog.generation,
                    work_mode_id=unfiltered_capability_catalog.work_mode_id,
                    control_mode=unfiltered_capability_catalog.control_mode,
                    capabilities=allowed,
                    packages=visible_packages(
                        allowed,
                        unfiltered_capability_catalog.packages,
                    ),
                    disclosure_directory=unfiltered_capability_catalog.disclosure_directory,
                    provider_capability_ids=[item.capability_id for item in allowed],
                )
                capability_catalog = self._bind_host_scoped_d3_tools(
                    catalog=capability_catalog,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    logical_work_thread=logical_work_thread,
                    work_mode=work_mode,
                    control_mode=control_mode,
                    model_binding=model_binding,
                    runtime_generation=runtime_generation,
                )
                from ..xingshi_graph.formal_task_capabilities import project_formal_task_tools

                task_kind = trigger_event.source.metadata.get("formal_task_kind")
                if task_kind is None:
                    capability_catalog = CapabilityCatalogSnapshot.create(
                        generation=capability_catalog.generation,
                        work_mode_id=capability_catalog.work_mode_id,
                        control_mode=capability_catalog.control_mode,
                        capabilities=[],
                    )
                else:
                    capability_catalog = project_formal_task_tools(capability_catalog, task_kind)
            if sequence_protocol_catalog is not None:
                sequence_protocol_catalog = AbilityProtocolCatalogSnapshot.create(
                    generation=sequence_protocol_catalog.generation,
                    protocols=[],
                    groups=[],
                )
        elif vision_observer:
            if self_repair is None and not stale_self_repair:
                capability_catalog = self._bind_host_scoped_d3_tools(
                    catalog=capability_catalog,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    logical_work_thread=logical_work_thread,
                    work_mode=work_mode,
                    control_mode=control_mode,
                    model_binding=model_binding,
                    runtime_generation=runtime_generation,
                )
        elif self_repair is None and not stale_self_repair:
            if not auxiliary_attention:
                contextual_capability_ids = contextual_definitions_allowed(
                    self._scoped_disclosure, definitions=capability_catalog.capabilities,
                    run_id=run_id, root_event=root_event,
                )
            if (
                handoff_source_run_id is not None
                and handoff_receipt_ids
                and logical_work_thread is not None
                and self._disclosure_repository is not None
                and not auxiliary_attention
            ):
                self._disclosure_repository.reissue_handoff_definition_receipts(
                    source_run_id=handoff_source_run_id,
                    run_id=run_id,
                    receipt_ids=handoff_receipt_ids,
                    logical_work_thread=logical_work_thread,
                    catalog=capability_catalog,
                )
            capability_catalog = self._bind_satisfied_prerequisite_d3_tools(
                catalog=capability_catalog,
                run_id=run_id,
                invocation_id=invocation_id,
                logical_work_thread=logical_work_thread,
                work_mode=work_mode,
                control_mode=control_mode,
                model_binding=model_binding,
                enabled=not auxiliary_attention,
                runtime_generation=runtime_generation,
            )
            capability_catalog = self._bind_d3_provider_tools(
                catalog=capability_catalog,
                run_id=run_id,
                invocation_id=invocation_id,
                logical_work_thread=logical_work_thread,
                work_mode=work_mode,
                control_mode=control_mode,
                model_binding=model_binding,
                enabled=not auxiliary_attention,
                runtime_generation=runtime_generation,
                contextual_capability_ids=contextual_capability_ids,
                observed_tool_receipts=observed_tool_receipts,
            )
        del scope_key
        if any(
            message.role == "system"
            for message in [*prior_messages, *continuation_messages]
        ):
            raise ValueError("history messages cannot contain a system message")
        model_priors = tuple(prior_messages)
        model_continuations = tuple(continuation_messages)
        history_projections: dict[int, tuple[ChatMessage, ChatMessage]] = {}
        query = ContextQuery(
            run_id=run_id,
            logical_work_thread=logical_work_thread,
            invocation_id=invocation_id,
            root_event_id=root_event.event_id,
            trigger_event_id=trigger_event.event_id,
            event_type=(
                current_information.category.value
                if current_information is not None
                else trigger_event.event_type.value
            ),
            source_adapter=(
                current_information.path.ingress_domain.value
                if current_information is not None
                else trigger_event.source.adapter
            ),
            source_instance_id=(
                current_information.path.stable_endpoint
                if current_information is not None
                else trigger_event.source.instance_id
            ),
            module_id=(
                None
                if current_information is not None
                else trigger_event.source.module_id
            ),
            actor_kind=(
                current_information.actor.kind.value
                if current_information is not None
                else trigger_event.actor.kind.value
            ),
            actor_external_id=(
                current_information.actor.channel_account_id
                if current_information is not None
                else trigger_event.actor.external_id
            ),
            session_id=(
                current_information.path.activity_scope
                if current_information is not None
                else trigger_event.session.session_id
            ),
            session_scope=(
                current_information.target.kind.value
                if current_information is not None
                else trigger_event.session.scope.value
            ),
            query_text=(
                self.content_adapter.projected_query_text(current_information)
                if current_information is not None
                else self.content_adapter.query_text(trigger_event)
            ),
            excluded_information_ids=_represented_information_ids(
                current_information.source_information_id
                if current_information is not None
                else None,
                prior_messages,
                continuation_messages,
            ),
        )
        late_live_sections: list[str] = []
        late_live_sources: list[str] = []
        if strict_formal_input_only:
            context = CompositeContextProvider(
                max_fragments=0,
                max_characters=0,
            ).retrieve(query)
            if prior_messages or (continuation_messages and not formal_long_task):
                raise ValueError(
                    "formal input isolation does not accept history messages"
                )
            formal_user_text = self.content_adapter.query_text(root_event)
            if not formal_user_text:
                raise ValueError("formal input isolation requires deterministic text")
            user_message = ChatMessage(
                role="user",
                content=[CoreContentPart(type="text", text=formal_user_text)],
            )
            rendered = FORMAL_MODULE_CONTENT
            sources = FORMAL_MODULE_SOURCES
            module_order = FORMAL_MODULE_ORDER
        else:
            cu_projection = None
            if (pending_tool_result_deliveries and not formal_no_tools and not auxiliary_attention and not managed_child
                    and self_repair is None and not stale_self_repair
                    and trusted_desktop_capture_scope(root_event.source.metadata.get("beichen_trusted_host_scope"))):
                cu_projection = computer_use_result_projection(
                    continuation_messages, pending_tool_result_deliveries, run_id=run_id,
                )

            def project_history(message: ChatMessage, *, continuing: bool = False) -> ChatMessage:
                if continuing and cu_projection is not None and message is cu_projection[0]:
                    history_projections[id(message)] = cu_projection
                    return cu_projection[1]
                if message.role != "user":
                    return message
                active_interaction = continuing and message is current_interaction_input
                projected = message if active_interaction else project_history_documents(message)
                projected = project_tool_model_attachments(projected, run_id=run_id)
                if self._image_captioner is not None:
                    projected = self._image_captioner(
                        projected, run_id=run_id, invocation_id=invocation_id, observation_goal=None,
                    )
                if projected is not message or active_interaction:
                    history_projections[id(message)] = (message, projected)
                return projected

            model_priors = tuple(map(project_history, prior_messages))
            model_continuations = tuple(project_history(message, continuing=True) for message in continuation_messages)
            context = (CompositeContextProvider(max_fragments=0, max_characters=0).retrieve(query)
                       if vision_observer or knowledge_kind is not None else self.context_retriever.retrieve(query))
            if not vision_observer and knowledge_kind is None and not auxiliary_attention and self_repair is None:
                context = self._with_task_boundaries(context, root_event)
            include_document_material = include_root_document_material and root_event.event_id == trigger_event.event_id
            # The trigger still owns retrieval and governance. Its answer is already
            # in the continuation; it must not replace the original user request.
            root_information = resumed_root_information if resumed_root_information is not None else current_information
            if root_information is not None:
                user_message = self.to_model_information_message(
                    root_information,
                    source_event=root_event,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    include_document_material=include_document_material,
                )
            else:
                user_message = self.to_model_user_message(
                    root_event,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    include_document_material=include_document_material,
                )
            persona_state = self.persona_store.snapshot()
            resources_access = getattr(self, 'sequence_resources_access', None)
            default_tools, default_protocols, monitoring_text = capability_catalog, sequence_protocol_catalog, ''
            if resources_access is not None and not vision_observer and knowledge_kind is None:
                from ..governance import HardPermission

                def empty_navigation():
                    return (CapabilityCatalogSnapshot.create(generation=capability_catalog.generation,
                        work_mode_id=capability_catalog.work_mode_id, control_mode=capability_catalog.control_mode,
                        capabilities=[item for item in capability_catalog.capabilities if item.foundational]), None)

                try:
                    revision = resources_access.visibility_revision()
                    default_tools = resources_access.default_tools(
                        capability_catalog, contextual_capability_ids=contextual_capability_ids)
                    default_protocols = resources_access.default_protocols(sequence_protocol_catalog)
                except Exception:
                    revision = None
                    default_tools, default_protocols = empty_navigation()
                monitor = getattr(self, 'sequence_monitoring', None)
                if (revision is not None and monitor is not None and not formal_input_only and not formal_no_tools
                        and not formal_long_task and not auxiliary_attention and self_repair is None and not stale_self_repair):
                    try:
                        from ..sequence_protocol.monitoring_control import project_dynamic_monitoring

                        def core_enabled():
                            try:
                                return self.sequence_core_admin_enabled(frozenset({HardPermission.SYSTEM_SETTINGS.value})) is True
                            except Exception:
                                return False  # No soft role or missing receipt authorizes a recommendation.

                        monitoring_text = project_dynamic_monitoring(monitor,
                            resources_access.prompt_monitoring_inventory(default_tools, default_protocols),
                            harness='beichen', core_admin=core_enabled)
                    except Exception:
                        pass  # Telemetry cannot interrupt the original model turn.
                try:
                    if revision is not None and (resources_access.visibility_revision() != revision
                            or resources_access.capabilities.generation != capability_catalog.generation
                            or (sequence_protocol_catalog is not None
                                and resources_access.protocols.generation != sequence_protocol_catalog.generation)):
                        monitoring_text = ''
                        default_tools, default_protocols = empty_navigation()
                except Exception:
                    monitoring_text = ''
                    default_tools, default_protocols = empty_navigation()
            public_conversation = (
                not formal_input_only
                and not formal_no_tools
                and not auxiliary_attention
                and not managed_child
                and self_repair is None
                and not stale_self_repair
                and _is_public_human_conversation(
                    root_event, trigger_event, run_id, current_information,
                )
            )
            conversation_cadence = bool(capability_catalog.tools) and public_conversation
            # Keep factual state live, but after the stable instructions and
            # retrieved context in the normal conversation layout.
            late_live_state = public_conversation and self.config.module_order == DEFAULT_MODULE_ORDER
            rendered = {
                PromptModuleId.PERSONALITY: render_personality(
                    persona_state.personality.replace(
                        "{{ASSISTANT_NAME}}",
                        (
                            persona_state.appearance.ai_name
                            if persona_state.appearance is not None
                            else self._assistant_name_provider()
                        ),
                    ),
                    work_mode.definition.prompt,
                ),
                PromptModuleId.FRAMEWORK: FRAMEWORK_PROMPT,
                PromptModuleId.PERMISSION: PERMISSION_PROMPT,
                PromptModuleId.TOOL_NAVIGATION: render_tool_navigation(
                    catalog=default_tools,
                    sequence_catalog=default_protocols,
                    modes=tuple(persona_state.work_modes),
                    current=work_mode,
                    contextual_capability_ids=contextual_capability_ids,
                    observed_tool_receipts=observed_tool_receipts,
                    model_invocation_count=model_invocation_count,
                    max_model_invocations=max_model_invocations,
                    tool_call_count=tool_call_count,
                    tool_progress_notice_threshold=(tool_progress_notice_threshold),
                    planning_prompt_remaining_invocations=(
                        planning_prompt_remaining_invocations
                    ),
                ),
                PromptModuleId.MEMORY_CONTEXT: render_memory_context(
                    context, fallback_time=frozen_at, include_current_time=not late_live_state,
                ),
                PromptModuleId.TASK_CONTEXT: render_task_context(
                    root_event=root_event,
                    trigger_event=trigger_event,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    work_mode_id=work_mode.definition.mode_id,
                    current_information=current_information,
                    auxiliary_attention=auxiliary_attention,
                    safe_boundary_checkpoint=safe_boundary_checkpoint,
                    event_evidence_last=late_live_state,
                ),
                PromptModuleId.OUTPUT_PROTOCOL: render_output_protocol(
                    conversation_cadence=conversation_cadence,
                ),
            }
            if self_repair is not None:
                rendered[PromptModuleId.TOOL_NAVIGATION] = (
                    "运行时已进入最小自修复状态，这本身已授权基础存储的固定探测与恢复步骤，"
                    "无需再次询问密码、管理员身份或用户口头同意。只使用本轮披露的两个工具。"
                    "先调用 xingshi_basic_store_probe，依据真实结果调用 "
                    "xingshi_basic_store_recover(effect_confirmed=true)；此参数仅是既有协议兼容字段，"
                    "不是要求再次授权。accepted 只表示异步受理，必须结束本轮，不能说恢复完成。"
                    "后续完成回执即使 state=failed 且 result=null，也必须先读取 task_settlement；"
                    "其中已记录的队列或模型取消效果仍然真实，不能据整体失败声称无副作用或重复"
                    "已提交的结算。成功回执的 result.outcome.status 必须为 succeeded，且"
                    " result.outcome.data 必须确认 "
                    "task_queue_settled=true、automatic_resume=false，并再次 "
                    "probe 核验；以任务和模型取消计数评估受影响工作，model_cancellation_gap_count"
                    " 非零时保留不确定性且不得自动重跑。北辰自行决定留待普通任务补做或下一周期，"
                    "但本受限回合只有这两个工具，不得当场重跑认知或声称认知已经恢复。"
                    "已完成历史、正式数据、水位和修复证据应保留；在正式写回、读回核验、队列结算"
                    "及缓存关闭完成前保留修复缓存。破坏性或不可自修时只形成计划；仅可在之后的"
                    "普通回合通过已经验证的核心管理员路由求助，没有映射就报告缺口，不猜身份或"
                    "地址。不得通过 SQL、文件替换、脚本或其他工具另建恢复流程。\n\n"
                    + rendered[PromptModuleId.TOOL_NAVIGATION]
                )
            if stale_self_repair:
                rendered[PromptModuleId.TOOL_NAVIGATION] = (
                    "本自修复任务对应的恢复激活已结束或已被替代。停止此任务，不执行任何恢复"
                    "或普通能力，不得将过期任务当作新的授权。"
                )
            if vision_observer and self_repair is None and not stale_self_repair:
                rendered[PromptModuleId.TOOL_NAVIGATION] = (
                    "本轮是只读观察，不是用户对话。只依据当前图像或有效转述判断目标；证据不足时保持静默。"
                    "确需提醒时，先用 beichen_outbound_list_routes 查询本次本机桌面路由，"
                    "再用 beichen_outbound_send_text 提醒一次；不要改发其他渠道。普通回复不会通知用户。"
                ) if capability_catalog.tools else "本轮是只读观察，通知能力不可用，保持静默。"
            sources = {
                PromptModuleId.PERSONALITY: [
                    "runtime:persona_state.personality",
                    f"runtime:work_mode:{work_mode.definition.mode_id}",
                ],
                PromptModuleId.FRAMEWORK: [
                    "code:prompting.modules.framework",
                ],
                PromptModuleId.PERMISSION: ["code:prompting.modules.permission"],
                PromptModuleId.TOOL_NAVIGATION: [
                    "runtime:tool_navigation",
                    "runtime:work_mode_catalog",
                    "runtime:sequence_protocol_catalog",
                ],
                PromptModuleId.MEMORY_CONTEXT: ["context:deterministic_retrieval"],
                PromptModuleId.TASK_CONTEXT: ["event:trusted_fields"],
                PromptModuleId.OUTPUT_PROTOCOL: [
                    "code:prompting.modules.output_protocol"
                ],
            }
            if self_repair is not None:
                sources[PromptModuleId.TOOL_NAVIGATION].append(
                    "runtime:authorized_self_repair"
                )
            if (
                not formal_input_only and not formal_no_tools and not auxiliary_attention and not managed_child
                and self_repair is None and not stale_self_repair
            ):
                local_expression = (
                    native_expression_reply_supported(root_event, target=trigger_event.reply_target)
                    and _is_public_human_conversation(root_event, trigger_event, run_id, current_information)
                )
                if local_expression or shared_expression_reply_supported(root_event, trigger_event, run_id=run_id):
                    expression = (EXPRESSION_HINT if local_expression else SHARED_EXPRESSION_HINT) + (
                        "\n只写在此易辰会话的公开终稿，不用于进度、工具参数或其他渠道消息。"
                        "简单内联图不必走作图序轨；需要实际 PNG 或附件时仍走原交付链。"
                    )
                    if not local_expression:
                        expression += (
                            "\n收到消息后按语境决定是否发言。只读不回时，最终正文只写 "
                            + SHARED_SILENT_FINAL + "，这会在内部结束本次处理。"
                        )
                        if root_event.session.scope == SessionScope.GROUP:
                            expression += "确需点名时用 @群内准确显示名 后接空格。"
                    if local_expression and any(
                        item.capability_id == PUBLIC_WEB_CAPABILITY and item.enabled and item.llm_callable
                        for item in capability_catalog.capabilities
                    ):
                        expression += (
                            f"\n需引用公开网页时，按需精读 {PUBLIC_WEB_CAPABILITY}，用 {PUBLIC_WEB_TOOL} 读取。"
                            "只引用本轮读到的正文，相关句末写 [[cite:原样的source_identity_ref]]；没有回执不标注。"
                        )
                    if "beichen.sequence.read_guide" in capability_catalog.provider_capability_ids:
                        expression += (
                            "\n确需其他表达类型的示例时，可用 beichen_sequence_read_guide 读取 "
                            f"guide_id={YICHEN_OPERATING_GUIDE_ID}、purpose={LOCAL_EXPRESSION_GUIDE_PURPOSE}；"
                            "简单表达不用先读。"
                        )
                    rendered[PromptModuleId.OUTPUT_PROTOCOL] += "\n\n" + expression
                    surface = "native" if local_expression else "shared"
                    sources[PromptModuleId.OUTPUT_PROTOCOL].append(f"runtime:channel:{surface}_conversation_expression")
            if (
                root_event.source.adapter == root_event.source.module_id == NAPCAT_CONNECTOR_ID
                and (qq_actor := qq_reply_mention_actor(trigger_event.reply_target)) is not None
                and not formal_input_only and not formal_no_tools and not auxiliary_attention and not managed_child
                and self_repair is None and not stale_self_repair
            ):
                rendered[PromptModuleId.OUTPUT_PROTOCOL] += (
                    "\n\n仅当确实需要通知当前发言人时，在本 QQ 群公开终稿开头写 "
                    f"[[@qq:{qq_actor}]]，接一个空格和正文。无须每次点名。"
                    "不用昵称、其他号码、全体、普通 @ 或 CQ 码冒充点名，不在引用、代码或进度中使用指令。"
                )
                sources[PromptModuleId.OUTPUT_PROTOCOL].append("runtime:channel:qq_group_mention")
            if monitoring_text:
                rendered[PromptModuleId.TOOL_NAVIGATION] += "\n\n" + monitoring_text
                sources[PromptModuleId.TOOL_NAVIGATION].append('runtime:sequence_monitoring')
            if (
                lifecycle_budget_status and capability_catalog.tools
                and not formal_input_only and not formal_no_tools and not auxiliary_attention
                and self_repair is None and not stale_self_repair
            ):
                if late_live_state:
                    late_live_sections.append(lifecycle_budget_status)
                    late_live_sources.append("runtime:lifecycle_budget")
                else:
                    rendered[PromptModuleId.TOOL_NAVIGATION] += "\n\n" + lifecycle_budget_status
                    sources[PromptModuleId.TOOL_NAVIGATION].append("runtime:lifecycle_budget")
            if conversation_cadence and pending_cadence_hint is not None:
                cadence_text = render_conversation_cadence(
                    pending_cadence_hint=pending_cadence_hint,
                    model_invocation_count=model_invocation_count,
                    silent_tool_rounds=silent_tool_rounds,
                    consecutive_public_progress_rounds=consecutive_public_progress_rounds,
                )
                if cadence_text:
                    if late_live_state:
                        late_live_sections.append(cadence_text)
                        late_live_sources.append(CONVERSATION_CADENCE_SOURCE)
                    else:
                        rendered[PromptModuleId.TOOL_NAVIGATION] += "\n\n" + cadence_text
                        sources[PromptModuleId.TOOL_NAVIGATION].append(CONVERSATION_CADENCE_SOURCE)
            if late_live_state:
                late_live_sections.append(render_current_time(context, fallback_time=frozen_at))
                late_live_sources.append(_LATE_CLOCK_SOURCE)
            module_order = tuple(self.config.module_order)

        meme_profile = None
        if (
            self._meme_library is not None
            and not vision_observer
            and not formal_input_only
            and not auxiliary_attention
            and self_repair is None
            and not stale_self_repair
        ):
            try:
                profile = self._meme_library.freeze_profile()
                meme_prompt = self._meme_library.prompt_for(
                    trigger_event, profile=profile,
                )
                if isinstance(meme_prompt, str) and meme_prompt.strip():
                    meme_profile = json.loads(json.dumps(profile))
                    rendered[PromptModuleId.OUTPUT_PROTOCOL] += "\n\n" + meme_prompt
                    sources[PromptModuleId.OUTPUT_PROTOCOL].append(
                        "runtime:meme_library:current_trigger",
                    )
            except Exception:
                # A catalog fault disables this optional projection only.
                meme_profile = None

        if late_live_sections:
            rendered[PromptModuleId.OUTPUT_PROTOCOL] += "\n\n" + "\n\n".join(late_live_sections)
            sources[PromptModuleId.OUTPUT_PROTOCOL].extend(late_live_sources)

        modules: list[RenderedPromptModule] = []
        for module_id in module_order:
            content = rendered[module_id]
            if not content.strip():
                continue
            order = len(modules)
            block = self._module_block(module_id, content)
            modules.append(
                RenderedPromptModule(
                    module_id=module_id,
                    title=MODULE_TITLES[module_id],
                    order=order,
                    enabled=True,
                    sources=sources[module_id],
                    rendered_content=content,
                    rendered_block=block,
                    content_hash=self._hash_text(content),
                )
            )

        system_prompt = "\n\n".join(module.rendered_block for module in modules)
        if strict_formal_input_only and system_prompt != FORMAL_SYSTEM_PROMPT:
            raise AssertionError("formal system prompt rendering drifted")
        fixed_messages = [
            ChatMessage(
                role="system",
                content=[CoreContentPart(type="text", text=system_prompt)],
            ),
            user_message,
        ]
        frozen = FrozenPromptContext(
            run_id=run_id,
            frozen_at=frozen_at,
            logical_work_thread=logical_work_thread,
            invocation_id=invocation_id,
            root_event_id=root_event.event_id,
            trigger_event_id=trigger_event.event_id,
            work_mode=work_mode,
            control_mode=control_mode,
            capability_catalog=capability_catalog,
            sequence_protocol_catalog=sequence_protocol_catalog,
            model_binding=model_binding,
            meme_profile=meme_profile,
            context=context,
            modules=modules,
            fixed_messages=fixed_messages,
            prior_messages=list(model_priors),
            continuation_messages=list(model_continuations),
            formal_input_only=strict_formal_input_only,
            formal_task_continuation=formal_long_task,
            auxiliary_attention=auxiliary_attention,
        )
        frozen._history_projections = history_projections
        return self._seal_frozen_context(frozen)

    def bind_compacted_history(
        self,
        frozen: FrozenPromptContext,
        prior_messages: Sequence[ChatMessage],
        continuation_messages: Sequence[ChatMessage],
    ) -> FrozenPromptContext:
        """Seal deterministic compaction into the same provider-frozen view."""

        def retain_projection(message: ChatMessage) -> ChatMessage:
            # Compaction keeps whole source messages. Keep the projection of
            # each retained message, not the uncaptioned attachment it replaced.
            original = frozen._history_projections.get(id(message))
            return (original[1] if original is not None and original[0] is message
                    else project_history_documents(message))

        model_priors = [retain_projection(message) for message in prior_messages]
        model_continuations = [retain_projection(message) for message in continuation_messages]
        if any(
            message.role == "system"
            for message in [*model_priors, *model_continuations]
        ):
            raise ValueError("history messages cannot contain a system message")
        if frozen.formal_input_only and model_priors:
            raise ValueError(
                "formal input isolation does not accept prior history messages"
            )
        if (
            frozen.formal_input_only
            and model_continuations
            and not frozen.formal_task_continuation
        ):
            raise ValueError(
                "formal input isolation does not accept continuation messages"
            )
        if (
            model_priors == frozen.prior_messages
            and model_continuations == frozen.continuation_messages
        ):
            return frozen
        updated = FrozenPromptContext.model_validate(
            frozen.model_copy(
                update={
                    "prior_messages": model_priors,
                    "continuation_messages": model_continuations,
                    "source_fingerprint": None,
                }
            )
        )
        if frozen.formal_input_only:
            return self._seal_frozen_context(updated)
        excluded_ids = _represented_information_ids(
            frozen.fixed_messages[1].context_source_information_id,
            model_priors,
            model_continuations,
        )
        if excluded_ids == frozen.context.query.excluded_information_ids:
            return self._seal_frozen_context(updated)
        context = frozen.context.model_copy(
            update={
                "query": frozen.context.query.model_copy(
                    update={"excluded_information_ids": excluded_ids}
                )
            }
        )
        return self._replace_context_rendering(updated, context)

    def drop_lowest_priority_context_fragment(
        self,
        frozen: FrozenPromptContext,
    ) -> FrozenPromptContext:
        """Remove one complete retrieved fragment and reseal the prompt.

        The AgentRunner uses this only when the fully rendered fixed prompt and
        tool catalog do not fit the model input budget.  A fragment is removed
        as one unit; its content is never sliced to make a request fit.
        """

        if frozen.formal_input_only or not frozen.context.selected:
            return frozen
        selected = list(frozen.context.selected)
        removed = selected.pop()
        context = frozen.context.model_copy(
            update={
                "selected": selected,
                "omitted_count": frozen.context.omitted_count + 1,
                "total_characters": max(
                    0,
                    frozen.context.total_characters - len(removed.fragment.content),
                ),
                "token_limit_reached": True,
            }
        )
        return self._replace_context_rendering(frozen, context)

    def trim_context_to_fit(
        self,
        frozen: FrozenPromptContext,
        fits: Callable[[Sequence[ChatMessage]], bool],
    ) -> FrozenPromptContext:
        if (
            frozen.formal_input_only
            or not frozen.context.selected
            or fits(frozen.fixed_messages)
        ):
            return frozen

        selected = frozen.context.selected
        retained_characters = [0]
        for item in selected:
            retained_characters.append(
                retained_characters[-1] + len(item.fragment.content)
            )

        def candidate(keep: int) -> tuple[ContextRetrievalResult, dict[PromptModuleId, tuple[str, str]], list[ChatMessage]]:
            context = frozen.context.model_copy(
                update={
                    "selected": selected[:keep],
                    "omitted_count": frozen.context.omitted_count + len(selected) - keep,
                    "total_characters": retained_characters[keep],
                    "token_limit_reached": True,
                }
            )
            blocks = self._context_blocks(frozen, context)
            return context, blocks, self._fixed_messages_with_context(frozen, blocks)

        # Every complete retrieved record adds bytes. Search the longest fitting
        # priority prefix, rather than rebuilding the full prompt per removal.
        low, high = 0, len(selected) - 1
        best = None
        while low <= high:
            keep = (low + high) // 2
            current = candidate(keep)
            if fits(current[2]):
                best = current
                low = keep + 1
            else:
                high = keep - 1
        context, blocks, _ = best if best is not None else candidate(0)
        return self._replace_context_rendering(frozen, context, blocks)

    def _context_blocks(
        self,
        frozen: FrozenPromptContext,
        context: ContextRetrievalResult,
    ) -> dict[PromptModuleId, tuple[str, str]]:
        clock_module = next((module for module in frozen.modules if _LATE_CLOCK_SOURCE in module.sources), None)
        replacements = {
            PromptModuleId.MEMORY_CONTEXT: render_memory_context(
                context, fallback_time=frozen.frozen_at, include_current_time=clock_module is None,
            ),
        }
        if clock_module is not None:
            old_clock = render_current_time(frozen.context, fallback_time=frozen.frozen_at)
            new_clock = render_current_time(context, fallback_time=frozen.frozen_at)
            if old_clock != new_clock:
                tail = "\n\n" + old_clock
                if not clock_module.rendered_content.endswith(tail):
                    raise ValueError("frozen live state is missing its current time")
                replacements[clock_module.module_id] = (
                    clock_module.rendered_content.removesuffix(tail) + "\n\n" + new_clock
                )
        return {module_id: (text, self._module_block(module_id, text)) for module_id, text in replacements.items()}

    @staticmethod
    def _fixed_messages_with_context(
        frozen: FrozenPromptContext,
        blocks: dict[PromptModuleId, tuple[str, str]],
    ) -> list[ChatMessage]:
        system = "\n\n".join(
            blocks[module.module_id][1] if module.module_id in blocks else module.rendered_block
            for module in frozen.modules
        )
        return [
            ChatMessage(role="system", content=[CoreContentPart(type="text", text=system)]),
            frozen.fixed_messages[1],
        ]

    def _replace_context_rendering(
        self,
        frozen: FrozenPromptContext,
        context: ContextRetrievalResult,
        blocks: dict[PromptModuleId, tuple[str, str]] | None = None,
    ) -> FrozenPromptContext:
        if not any(module.module_id == PromptModuleId.MEMORY_CONTEXT for module in frozen.modules):
            raise ValueError("frozen prompt does not contain a memory context module")
        if blocks is None:
            blocks = self._context_blocks(frozen, context)
        modules: list[RenderedPromptModule] = []
        for module in frozen.modules:
            replacement = blocks.get(module.module_id)
            if replacement is None:
                modules.append(module)
                continue
            content, block = replacement
            modules.append(
                module.model_copy(
                    update={
                        "rendered_content": content,
                        "rendered_block": block,
                        "content_hash": self._hash_text(content),
                    }
                )
            )
        return self._seal_frozen_context(
            FrozenPromptContext.model_validate(
                frozen.model_copy(
                    update={
                        "context": context,
                        "modules": modules,
                        "fixed_messages": self._fixed_messages_with_context(frozen, blocks),
                        "source_fingerprint": None,
                    }
                )
            )
        )

    def assemble_frozen(
        self,
        frozen: FrozenPromptContext,
        *,
        persist_snapshot: bool = True,
    ) -> PromptAssembly:
        messages = [
            frozen.fixed_messages[0],
            *frozen.prior_messages,
            frozen.fixed_messages[1],
            *frozen.continuation_messages,
        ]
        prompt_bundle_hash = self._hash_messages(messages)
        system_prompt = frozen.fixed_messages[0].content[0].text or ""
        snapshot = PromptSnapshot(
            run_id=frozen.run_id,
            logical_work_thread=frozen.logical_work_thread,
            invocation_id=frozen.invocation_id,
            root_event_id=frozen.root_event_id,
            trigger_event_id=frozen.trigger_event_id,
            work_mode_id=frozen.work_mode.definition.mode_id,
            control_mode=frozen.control_mode,
            capability_catalog=frozen.capability_catalog,
            sequence_protocol_catalog=frozen.sequence_protocol_catalog,
            model_binding=frozen.model_binding,
            meme_profile=frozen.meme_profile,
            context=frozen.context,
            context_capture_status="captured",
            modules=frozen.modules,
            system_prompt=system_prompt,
            messages=messages,
            system_prompt_hash=self._hash_text(system_prompt),
            messages_hash=prompt_bundle_hash,
            prompt_bundle_hash=prompt_bundle_hash,
            frozen_context_hash=frozen.source_fingerprint,
            frozen_at=frozen.frozen_at,
            auxiliary_attention=frozen.auxiliary_attention,
        )
        if persist_snapshot:
            try:
                self.snapshot_repository.save(snapshot)
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_PROMPT_SNAPSHOT_SAVE_FAILED,
                    "The prompt snapshot could not be saved.",
                ) from exc

        return PromptAssembly(
            snapshot=snapshot,
            context=frozen.context,
            work_mode=frozen.work_mode,
            capability_catalog=frozen.capability_catalog,
            sequence_protocol_catalog=frozen.sequence_protocol_catalog,
            messages=messages,
        )

    def _with_task_boundaries(
        self, context: ContextRetrievalResult, root_event: InboundEvent
    ) -> ContextRetrievalResult:
        repository = self._task_boundary_repository
        scope = root_event.source.metadata.get("beichen_trusted_host_scope")
        if repository is None or not isinstance(scope, dict):
            return context
        owner, workspace = scope.get("owner_id"), scope.get("workspace_id")
        if not all(isinstance(value, str) and value and len(value) <= 160 for value in (owner, workspace)):
            return context
        provider_order = max((item.provider_order for item in context.providers), default=-1) + 1
        try:
            fragments = repository.pending_fragments(
                owner, workspace,
                max_fragments=self.config.max_context_fragments,
                max_characters=self.config.max_context_characters,
            )
        except Exception as error:
            return context.model_copy(update={"providers": [
                *context.providers,
                ContextProviderObservation(
                    provider_order=provider_order, provider_id=TASK_BOUNDARY_PROVIDER,
                    status="degraded", failure_code=getattr(error, "code", type(error).__name__),
                ),
            ]})
        selected = [SelectedContextFragment(
            fragment=fragment, provider_order=provider_order, original_order=index,
        ) for index, fragment in enumerate(fragments)]
        used = sum(len(item.fragment.content) for item in selected)
        retained_existing = 0
        for item in context.selected:
            if len(selected) >= self.config.max_context_fragments:
                break
            if used + len(item.fragment.content) > self.config.max_context_characters:
                continue
            selected.append(item)
            used += len(item.fragment.content)
            retained_existing += 1
        return context.model_copy(update={
            "selected": selected,
            "providers": [*context.providers, ContextProviderObservation(
                provider_order=provider_order, provider_id=TASK_BOUNDARY_PROVIDER, status="ready",
            )],
            "total_characters": used,
            "omitted_count": context.omitted_count + len(context.selected) - retained_existing,
            "fragment_limit_reached": context.fragment_limit_reached or (
                len(selected) >= self.config.max_context_fragments and retained_existing < len(context.selected)
            ),
            "character_limit_reached": context.character_limit_reached or retained_existing < len(context.selected),
        })

    def acknowledge_model_context(
        self, assembly: PromptAssembly, actual_messages: Sequence[ChatMessage]
    ) -> int:
        """Called only after a normal provider invocation accepted its final input.

        Inspection, freezing, assembly and trimming deliberately have no receipt
        side effect. A changed or truncated system message cannot consume notices.
        """
        repository = self._task_boundary_repository
        if repository is None or assembly.snapshot.auxiliary_attention:
            return 0
        if not actual_messages or actual_messages[0] != assembly.messages[0]:
            return 0
        fragments = [
            item.fragment for item in assembly.context.selected
            if not item.truncated and item.fragment.provider_id == TASK_BOUNDARY_PROVIDER
            and item.fragment.category == "task_boundary_audit"
            and item.fragment.provenance == "host:task-boundary:durable"
        ]
        return repository.acknowledge_fragments(fragments, str(assembly.snapshot.invocation_id))

    def _seal_frozen_context(
        self,
        frozen: FrozenPromptContext,
    ) -> FrozenPromptContext:
        return frozen

    def resolve_capability_context(
        self,
        *,
        root_event: InboundEvent,
        trigger_event: InboundEvent,
        apply_requested_work_mode: bool = True,
        background: bool = False,
    ) -> tuple[
        str,
        ResolvedWorkMode,
        ControlMode,
        CapabilityCatalogSnapshot,
        AbilityProtocolCatalogSnapshot,
    ]:
        scope_key = work_mode_scope_key(root_event)
        requested_mode_id = (
            trigger_event.execution.work_mode_id
            if (apply_requested_work_mode and trigger_event.execution is not None)
            else None
        )
        work_mode = self.persona_store.resolve_work_mode(
            scope_key,
            requested_mode_id,
        )
        execution = root_event.execution or trigger_event.execution
        if execution is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
                "Prompt assembly requires an explicit control mode.",
            )
        control_mode = execution.control_mode
        if control_mode == ControlMode.FULL_SYSTEM:
            raise HubRuntimeError(
                HUB_CAPABILITY_CONTROL_MODE_UNSUPPORTED,
                "Full-system control is not available in the first stage.",
            )
        capability_catalog = self.tool_navigation_provider.snapshot(
            work_mode,
            control_mode,
        )
        sequence_protocol_catalog = self.sequence_protocol_provider.snapshot()
        from core.resource_knowledge.tasks import (
            CAPABILITY_PREFIX, CONVERSATION_STORE_OPERATIONS, STORAGE_PREFIX,
            knowledge_conversation_workspace, knowledge_event_kind,
        )

        if knowledge_event_kind(root_event) is None:
            conversation = (knowledge_conversation_workspace(root_event) is not None
                            and trigger_event.metadata.get("beichen_agent_task_feedback") is not True)
            allowed = [
                item for item in capability_catalog.capabilities
                if not item.capability_id.startswith(CAPABILITY_PREFIX)
                and (not item.capability_id.startswith(STORAGE_PREFIX)
                     or conversation and item.capability_id.removeprefix(STORAGE_PREFIX) in CONVERSATION_STORE_OPERATIONS)
            ]
        else:
            allowed = capability_catalog.capabilities
        # Apply the same channel projection on initial disclosure and approval resume.
        if (any(item.capability_id == PUBLIC_WEB_CAPABILITY for item in allowed)
                and (background or native_public_web_scope(root_event, trigger_event) is None)):
            allowed = [item for item in allowed if item.capability_id != PUBLIC_WEB_CAPABILITY]
        if allowed != capability_catalog.capabilities:
            kept_ids = {item.capability_id for item in allowed}
            capability_catalog = CapabilityCatalogSnapshot.create(
                generation=capability_catalog.generation, work_mode_id=capability_catalog.work_mode_id,
                control_mode=capability_catalog.control_mode, capabilities=allowed,
                packages=visible_packages(allowed, capability_catalog.packages),
                disclosure_directory=capability_catalog.disclosure_directory,
                provider_capability_ids=[item for item in capability_catalog.provider_capability_ids if item in kept_ids],
            )
        if is_vision_observer_event(root_event):
            allowed = [item for item in capability_catalog.capabilities if item.enabled and item.llm_callable
                       and item.capability_id in VISION_OBSERVER_CAPABILITY_IDS] if vision_observer_event_scope(root_event) is not None else []
            capability_catalog = CapabilityCatalogSnapshot.create(
                generation=capability_catalog.generation,
                work_mode_id=capability_catalog.work_mode_id,
                control_mode=capability_catalog.control_mode,
                capabilities=allowed,
                packages=visible_packages(allowed, capability_catalog.packages),
            )
            if sequence_protocol_catalog is not None:
                sequence_protocol_catalog = AbilityProtocolCatalogSnapshot.create(
                    generation=sequence_protocol_catalog.generation, protocols=[], groups=[],
                )
        return (
            scope_key,
            work_mode,
            control_mode,
            capability_catalog,
            sequence_protocol_catalog,
        )

    @staticmethod
    def _filter_capabilities_for_auxiliary_attention(
        catalog: CapabilityCatalogSnapshot,
    ) -> CapabilityCatalogSnapshot:
        allowed = [
            item
            for item in catalog.capabilities
            if item.capability_id not in _AUXILIARY_FORBIDDEN_CAPABILITIES
            and not item.capability_id.startswith(_AUXILIARY_FORBIDDEN_PREFIXES)
        ]
        if allowed == catalog.capabilities:
            return catalog
        return CapabilityCatalogSnapshot.create(
            generation=catalog.generation,
            work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode,
            capabilities=allowed,
            packages=visible_packages(allowed, catalog.packages),
            disclosure_directory=catalog.disclosure_directory,
            provider_capability_ids=[
                item
                for item in catalog.provider_capability_ids
                if any(definition.capability_id == item for definition in allowed)
            ],
        )

    @staticmethod
    def _project_d0_provider_tools(
        catalog: CapabilityCatalogSnapshot,
    ) -> CapabilityCatalogSnapshot:
        from ..capabilities.packages import (
            D0_CAPABILITY_IDS,
            DIRECT_INTERNAL_CAPABILITY_IDS,
        )

        d0_ids = [
            item.capability_id
            for item in catalog.capabilities
            if item.capability_id
            in (D0_CAPABILITY_IDS | DIRECT_INTERNAL_CAPABILITY_IDS)
        ]
        # External and test catalog providers predate staged disclosure and may
        # legitimately expose a small direct-only catalog.  A production
        # Beichen catalog always contains its D0 navigation entries; only that
        # catalog is reduced to D0 here.
        if not d0_ids:
            return catalog
        return CapabilityCatalogSnapshot.create(
            generation=catalog.generation,
            work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode,
            capabilities=list(catalog.capabilities),
            packages=list(catalog.packages),
            provider_capability_ids=d0_ids,
            disclosure_directory=catalog.disclosure_directory,
        )

    def _bind_d3_provider_tools(
        self,
        *,
        catalog: CapabilityCatalogSnapshot,
        run_id: RunId,
        invocation_id: InvocationId,
        logical_work_thread: LogicalWorkThreadRef | None,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
        model_binding: ModelInvocationBinding | None,
        enabled: bool,
        runtime_generation: int,
        contextual_capability_ids: frozenset[str] = frozenset(),
        observed_tool_receipts: list[CapabilityDefinitionReceipt] | None = None,
    ) -> CapabilityCatalogSnapshot:
        repository = self._disclosure_repository
        if repository is None or model_binding is None or not enabled:
            return catalog
        eligible = repository.list_eligible_definition_receipts(
            run_id=run_id,
            logical_work_thread=logical_work_thread,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash,
        )
        if observed_tool_receipts is not None:
            observed_tool_receipts.extend(eligible)
        by_id = {item.capability_id: item for item in catalog.capabilities}
        selected = set(catalog.provider_capability_ids)
        omission_candidates = dict(catalog.d3_omissions)

        def note_omission(definition: CapabilityDefinition, reason: D3OmissionReason) -> None:
            capability_id = definition.capability_id
            if capability_id in selected or not self._can_note_d3_omission(definition):
                return
            previous = omission_candidates.get(capability_id)
            if previous is None and len(omission_candidates) >= MAX_D3_OMISSION_DETAILS:
                return
            if previous is None or _D3_OMISSION_PRIORITY[reason] > _D3_OMISSION_PRIORITY[previous]:
                omission_candidates[capability_id] = reason

        promoted_definitions = [
            definition
            for capability_id in selected
            if (definition := by_id.get(capability_id)) is not None
            and not definition.foundational
        ]
        promoted = len(promoted_definitions)
        promoted_schema_bytes = sum(
            self._tool_schema_bytes(definition) for definition in promoted_definitions
        )
        invocation_projection: CapabilityInvocationProjection | None = None
        invoke_definition = by_id.get("beichen.yichen.invoke_tool")
        if invoke_definition is not None:
            existing_invoke = repository.lookup_invocation_grant(
                invocation_id=invocation_id,
                llm_name=invoke_definition.llm_name,
            )
            if existing_invoke is not None:
                if (
                    not isinstance(
                        existing_invoke.invocation_projection, CapabilityInvocationProjection
                    )
                    or not self._invocation_grant_matches(
                        existing_invoke,
                        definition=invoke_definition,
                        catalog=catalog,
                        run_id=run_id,
                        invocation_id=invocation_id,
                        logical_work_thread=logical_work_thread,
                        work_mode=work_mode,
                        control_mode=control_mode,
                        model_binding=model_binding,
                        runtime_generation=runtime_generation,
                    )
                ):
                    return catalog
                invocation_projection = existing_invoke.invocation_projection
            else:
                typed_receipts = tuple(
                    receipt for receipt in eligible if receipt.invocation_target is not None
                    and receipt.target_id == invoke_definition.capability_id
                )
                matching = tuple(receipt for receipt in typed_receipts
                                 if receipt.definition_hash == invoke_definition.definition_hash)
                if matching and all(receipt.origin_invocation_id == invocation_id for receipt in matching):
                    note_omission(invoke_definition, D3OmissionReason.SAME_INVOCATION)
                elif typed_receipts and not matching:
                    note_omission(invoke_definition, D3OmissionReason.DEFINITION_INVALID)
                elif matching and promoted >= self._MAX_D3_TOOLS_PER_INVOCATION:
                    note_omission(invoke_definition, D3OmissionReason.TOOL_LIMIT)
                if promoted < self._MAX_D3_TOOLS_PER_INVOCATION:
                    invocation_projection, source_receipt_id = self._typed_yichen_invocation_projection(
                        receipts=matching,
                        invocation_id=invocation_id,
                        definition=invoke_definition,
                        schema_budget=self._MAX_D3_SCHEMA_BYTES - promoted_schema_bytes,
                    )
                    if invocation_projection is not None and source_receipt_id is not None:
                        try:
                            grant = repository.issue_invocation_grant(
                                receipt_id=source_receipt_id,
                                invocation_id=invocation_id,
                                provider_id=model_binding.channel_id,
                                model_id=model_binding.model_id,
                                model_generation=runtime_generation,
                                configuration_revision=model_binding.configuration_revision or 0,
                                invocation_projection=invocation_projection,
                            )
                        except HubRuntimeError:
                            grant = repository.lookup_invocation_grant(
                                invocation_id=invocation_id,
                                llm_name=invoke_definition.llm_name,
                            )
                            if (
                                grant is None
                                or grant.invocation_projection != invocation_projection
                                or not self._invocation_grant_matches(
                                    grant,
                                    definition=invoke_definition,
                                    catalog=catalog,
                                    run_id=run_id,
                                    invocation_id=invocation_id,
                                    logical_work_thread=logical_work_thread,
                                    work_mode=work_mode,
                                    control_mode=control_mode,
                                    model_binding=model_binding,
                                    runtime_generation=runtime_generation,
                                )
                            ):
                                return catalog
                        invocation_projection = grant.invocation_projection
                    elif any(receipt.origin_invocation_id != invocation_id for receipt in matching):
                        # With an earlier exact candidate, the typed builder
                        # omits all targets only if none fit.
                        note_omission(invoke_definition, D3OmissionReason.SCHEMA_LIMIT)
            if invocation_projection is not None:
                selected.add(invoke_definition.capability_id)
                promoted += 1
                promoted_schema_bytes += self._provider_tool_bytes(
                    invocation_projection.provider_tool
                )
        protocol_projection: CapabilityProtocolInvocationProjection | None = None
        protocol_definition = by_id.get("beichen.sequence.run_protocol")
        if protocol_definition is not None:
            # Protocols share one adapter name, not one target authority. Its
            # provider schema and grant must freeze the same finite D2 set.
            if protocol_definition.capability_id in selected:
                selected.remove(protocol_definition.capability_id)
                if not protocol_definition.foundational:
                    promoted -= 1
                    promoted_schema_bytes -= self._tool_schema_bytes(protocol_definition)
            existing_protocol = repository.lookup_invocation_grant(
                invocation_id=invocation_id, llm_name=protocol_definition.llm_name
            )
            if existing_protocol is not None:
                if (
                    isinstance(
                        existing_protocol.invocation_projection,
                        CapabilityProtocolInvocationProjection,
                    )
                    and existing_protocol.invocation_projection.base_input_schema
                    == protocol_definition.input_schema
                    and self._invocation_grant_matches(
                        existing_protocol,
                        definition=protocol_definition,
                        catalog=catalog,
                        run_id=run_id,
                        invocation_id=invocation_id,
                        logical_work_thread=logical_work_thread,
                        work_mode=work_mode,
                        control_mode=control_mode,
                        model_binding=model_binding,
                        runtime_generation=runtime_generation,
                    )
                    and repository.protocol_invocation_grant_is_active(existing_protocol)
                ):
                    protocol_projection = existing_protocol.invocation_projection
            else:
                protocol_receipts = tuple(
                    receipt for receipt in eligible if receipt.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
                )
                pinned = tuple(receipt for receipt in protocol_receipts if receipt.protocol_pin is not None)
                has_earlier_receipt = any(receipt.origin_invocation_id != invocation_id for receipt in pinned)
                if pinned and not has_earlier_receipt:
                    note_omission(protocol_definition, D3OmissionReason.SAME_INVOCATION)
                elif protocol_receipts and not pinned:
                    note_omission(protocol_definition, D3OmissionReason.DEFINITION_INVALID)
                elif has_earlier_receipt and promoted >= self._MAX_D3_TOOLS_PER_INVOCATION:
                    note_omission(protocol_definition, D3OmissionReason.TOOL_LIMIT)
                if promoted < self._MAX_D3_TOOLS_PER_INVOCATION:
                    projection = self._protocol_invocation_projection(
                        receipts=protocol_receipts,
                        invocation_id=invocation_id,
                        definition=protocol_definition,
                        schema_budget=self._MAX_D3_SCHEMA_BYTES - promoted_schema_bytes,
                    )
                else:
                    projection = None
                if projection is None and has_earlier_receipt and promoted < self._MAX_D3_TOOLS_PER_INVOCATION:
                    note_omission(protocol_definition, D3OmissionReason.SCHEMA_LIMIT)
                if projection is not None:
                    try:
                        grant = repository.issue_invocation_grant(
                            receipt_id=projection.protocol_targets[0].definition_receipt_id,
                            invocation_id=invocation_id,
                            provider_id=model_binding.channel_id,
                            model_id=model_binding.model_id,
                            model_generation=runtime_generation,
                            configuration_revision=model_binding.configuration_revision or 0,
                            invocation_definition=protocol_definition,
                            invocation_projection=projection,
                        )
                    except HubRuntimeError:
                        grant = repository.lookup_invocation_grant(
                            invocation_id=invocation_id,
                            llm_name=protocol_definition.llm_name,
                        )
                        if (
                            grant is None
                            or grant.invocation_projection != projection
                            or not self._invocation_grant_matches(
                                grant,
                                definition=protocol_definition,
                                catalog=catalog,
                                run_id=run_id,
                                invocation_id=invocation_id,
                                logical_work_thread=logical_work_thread,
                                work_mode=work_mode,
                                control_mode=control_mode,
                                model_binding=model_binding,
                                runtime_generation=runtime_generation,
                            )
                            or not repository.protocol_invocation_grant_is_active(grant)
                        ):
                            grant = None
                    if grant is not None:
                        protocol_projection = grant.invocation_projection
            if protocol_projection is not None:
                selected.add(protocol_definition.capability_id)
                promoted += 1
                promoted_schema_bytes += self._provider_tool_bytes(
                    protocol_projection.provider_tool
                )
        for receipt in eligible:
            if receipt.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL:
                continue
            if receipt.invocation_target is not None:
                continue
            if receipt.target_id == "beichen.yichen.invoke_tool":
                # Pre-v23 receipts did not bind a concrete host target and
                # must never revive the old broad invocation schema.
                continue
            if receipt.target_id == "beichen.sequence.run_protocol":
                # Describing the broad adapter is not protocol disclosure.
                continue
            definition = by_id.get(receipt.target_id)
            if definition is None:
                continue
            if (
                definition.exposure_mode == CapabilityExposureMode.CONTEXTUAL
                and definition.capability_id not in contextual_capability_ids
            ):
                continue
            if definition.llm_name != receipt.llm_name or definition.definition_hash != receipt.definition_hash:
                note_omission(definition, D3OmissionReason.DEFINITION_INVALID)
                continue
            # Re-freezing the same invocation must not promote its own D2.
            if receipt.origin_invocation_id == invocation_id:
                note_omission(definition, D3OmissionReason.SAME_INVOCATION)
                continue
            if definition.prerequisite_kind is not None:
                prerequisite, verified = self._receipt_prerequisite_state(
                    definition.prerequisite_kind, logical_work_thread,
                )
                if prerequisite is False:
                    if verified:
                        note_omission(definition, D3OmissionReason.PREREQUISITE_MISSING)
                    continue
            if definition.capability_id in selected:
                continue
            schema_bytes = self._tool_schema_bytes(definition)
            if promoted >= self._MAX_D3_TOOLS_PER_INVOCATION:
                note_omission(definition, D3OmissionReason.TOOL_LIMIT)
                continue
            if promoted_schema_bytes + schema_bytes > self._MAX_D3_SCHEMA_BYTES:
                note_omission(definition, D3OmissionReason.SCHEMA_LIMIT)
                continue
            existing = repository.lookup_invocation_grant(
                invocation_id=invocation_id,
                llm_name=definition.llm_name,
            )
            if existing is not None:
                if not self._invocation_grant_matches(
                    existing,
                    definition=definition,
                    catalog=catalog,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    logical_work_thread=logical_work_thread,
                    work_mode=work_mode,
                    control_mode=control_mode,
                    model_binding=model_binding,
                    runtime_generation=runtime_generation,
                ):
                    return catalog
                selected.add(definition.capability_id)
                promoted += 1
                promoted_schema_bytes += schema_bytes
                continue
            if receipt.expires_at <= utc_now():
                # This is the observed receipt, not an inference from absence.
                note_omission(definition, D3OmissionReason.DEFINITION_EXPIRED)
                continue
            repository.issue_invocation_grant(
                receipt_id=receipt.receipt_id,
                invocation_id=invocation_id,
                provider_id=model_binding.channel_id,
                model_id=model_binding.model_id,
                model_generation=(runtime_generation),
                configuration_revision=(model_binding.configuration_revision or 0),
            )
            selected.add(definition.capability_id)
            promoted += 1
            promoted_schema_bytes += schema_bytes
        omissions = {key: reason for key, reason in omission_candidates.items() if key not in selected}
        if selected == set(catalog.provider_capability_ids) and omissions == catalog.d3_omissions:
            projected_catalog = catalog
        else:
            projected_catalog = CapabilityCatalogSnapshot.create(
                generation=catalog.generation,
                work_mode_id=catalog.work_mode_id,
                control_mode=catalog.control_mode,
                capabilities=list(catalog.capabilities),
                packages=list(catalog.packages),
                provider_capability_ids=sorted(selected),
                disclosure_directory=catalog.disclosure_directory,
                d3_omissions=omissions,
            )
        if invocation_projection is not None:
            projected_catalog = projected_catalog.with_provider_tool_projection(
                capability_id="beichen.yichen.invoke_tool",
                tool=invocation_projection.provider_tool,
            )
        if protocol_projection is not None:
            projected_catalog = projected_catalog.with_provider_tool_projection(
                capability_id=protocol_definition.capability_id,
                tool=protocol_projection.provider_tool,
            )
        return projected_catalog

    def _bind_satisfied_prerequisite_d3_tools(
        self,
        *,
        catalog: CapabilityCatalogSnapshot,
        run_id: RunId,
        invocation_id: InvocationId,
        logical_work_thread: LogicalWorkThreadRef | None,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
        model_binding: ModelInvocationBinding | None,
        enabled: bool,
        runtime_generation: int,
    ) -> CapabilityCatalogSnapshot:
        """Bind tools whose runtime-owned prerequisite already exists.

        A ledger task is durable across model invocations and physical Runs
        explicitly bound to the same logical work thread.  Its existence is
        therefore host evidence, not a model-authored shortcut.
        The host issues the ordinary D2 receipt and D3 grant here so the next
        invocation sees the real schemas needed to resume and close the task.
        """

        repository = self._disclosure_repository
        if (
            repository is None
            or model_binding is None
            or not enabled
            or self._receipt_prerequisite_provider is None
        ):
            return catalog
        selected = set(catalog.provider_capability_ids)
        omission_candidates = dict(catalog.d3_omissions)

        def note_omission(definition: CapabilityDefinition, reason: D3OmissionReason) -> None:
            if len(omission_candidates) < MAX_D3_OMISSION_DETAILS and self._can_note_d3_omission(definition):
                omission_candidates[definition.capability_id] = reason

        promoted = 0
        promoted_schema_bytes = 0
        for definition in catalog.capabilities:
            prerequisite_kind = definition.prerequisite_kind
            if prerequisite_kind is None:
                continue
            if definition.capability_id in selected:
                continue
            prerequisite, verified = self._receipt_prerequisite_state(prerequisite_kind, logical_work_thread)
            if prerequisite is not True:
                if prerequisite is False and verified:
                    note_omission(definition, D3OmissionReason.PREREQUISITE_MISSING)
                continue
            schema_bytes = self._tool_schema_bytes(definition)
            if promoted >= self._MAX_D3_TOOLS_PER_INVOCATION:
                note_omission(definition, D3OmissionReason.TOOL_LIMIT)
                continue
            if promoted_schema_bytes + schema_bytes > self._MAX_D3_SCHEMA_BYTES:
                note_omission(definition, D3OmissionReason.SCHEMA_LIMIT)
                continue
            existing = repository.lookup_invocation_grant(
                invocation_id=invocation_id,
                llm_name=definition.llm_name,
            )
            if existing is not None:
                if not self._invocation_grant_matches(
                    existing,
                    definition=definition,
                    catalog=catalog,
                    run_id=run_id,
                    invocation_id=invocation_id,
                    logical_work_thread=logical_work_thread,
                    work_mode=work_mode,
                    control_mode=control_mode,
                    model_binding=model_binding,
                    runtime_generation=runtime_generation,
                ):
                    return catalog
            else:
                receipt = repository.issue_definition_receipt(
                    definition=definition,
                    catalog_generation=catalog.generation,
                    catalog_hash=catalog.catalog_hash,
                    work_mode=work_mode,
                    control_mode=control_mode,
                    run_id=run_id,
                    # Runtime prerequisite evidence is a host-owned D2 stage;
                    # it must precede, rather than self-promote in, this D3
                    # provider invocation.
                    invocation_id=new_invocation_id(),
                    logical_work_thread=logical_work_thread,
                )
                try:
                    repository.issue_invocation_grant(
                        receipt_id=receipt.receipt_id,
                        invocation_id=invocation_id,
                        provider_id=model_binding.channel_id,
                        model_id=model_binding.model_id,
                        model_generation=runtime_generation,
                        configuration_revision=(
                            model_binding.configuration_revision or 0
                        ),
                    )
                except HubRuntimeError:
                    # Another freeze of the same provider invocation may have
                    # won the unique invocation/capability slot with its own
                    # equivalent D2 receipt. Only that exact authority is a
                    # valid idempotent convergence point.
                    concurrent = repository.lookup_invocation_grant(
                        invocation_id=invocation_id,
                        llm_name=definition.llm_name,
                    )
                    if concurrent is None or not self._invocation_grant_matches(
                        concurrent,
                        definition=definition,
                        catalog=catalog,
                        run_id=run_id,
                        invocation_id=invocation_id,
                        logical_work_thread=logical_work_thread,
                        work_mode=work_mode,
                        control_mode=control_mode,
                        model_binding=model_binding,
                        runtime_generation=runtime_generation,
                    ):
                        return catalog
            selected.add(definition.capability_id)
            promoted += 1
            promoted_schema_bytes += schema_bytes
        omissions = {key: reason for key, reason in omission_candidates.items() if key not in selected}
        if selected == set(catalog.provider_capability_ids) and omissions == catalog.d3_omissions:
            return catalog
        return CapabilityCatalogSnapshot.create(
            generation=catalog.generation,
            work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode,
            capabilities=list(catalog.capabilities),
            packages=list(catalog.packages),
            provider_capability_ids=sorted(selected),
            disclosure_directory=catalog.disclosure_directory,
            d3_omissions=omissions,
        )

    @staticmethod
    def _can_note_d3_omission(definition: CapabilityDefinition) -> bool:
        return (
            len(definition.capability_id) <= 128
            and not definition.foundational and definition.enabled and definition.llm_callable
            and (
                definition.exposure_mode in {
                    CapabilityExposureMode.DISCOVERABLE,
                    CapabilityExposureMode.CONTEXTUAL,
                    CapabilityExposureMode.RECEIPT_BOUND,
                }
                or definition.capability_id == "beichen.sequence.run_protocol"
            )
        )

    def _receipt_prerequisite_state(
        self,
        prerequisite_kind: str,
        logical_work_thread: LogicalWorkThreadRef | None,
    ) -> tuple[bool | None, bool]:
        """Return the prior gating value and whether it is verified evidence."""
        provider = self._receipt_prerequisite_provider
        if provider is None:
            return None, False
        try:
            state = provider(prerequisite_kind, logical_work_thread)
            return state, state is True or state is False
        except Exception:
            # Fail closed as before, without calling an unavailable check a
            # confirmed missing prerequisite.
            return False, False

    @staticmethod
    def _tool_schema_bytes(definition: CapabilityDefinition) -> int:
        return provider_tool_schema_bytes(definition.to_tool_definition())

    @staticmethod
    def _provider_tool_bytes(tool: ToolDefinition) -> int:
        return provider_tool_schema_bytes(tool)

    def _typed_yichen_invocation_projection(
        self,
        *,
        receipts: Sequence[CapabilityDefinitionReceipt],
        invocation_id: InvocationId,
        definition: CapabilityDefinition,
        schema_budget: int,
    ) -> tuple[CapabilityInvocationProjection | None, str | None]:
        newest_by_tool: dict[str, CapabilityDefinitionReceipt] = {}
        candidates = sorted(
            (
                receipt
                for receipt in receipts
                if receipt.invocation_target is not None
                and receipt.origin_invocation_id != invocation_id
                and receipt.target_id == definition.capability_id
                and receipt.definition_hash == definition.definition_hash
            ),
            key=lambda receipt: (receipt.issued_at, receipt.receipt_id),
            reverse=True,
        )
        for receipt in candidates:
            target = receipt.invocation_target
            assert target is not None
            newest_by_tool.setdefault(target.tool_id, receipt)

        selected: list[CapabilityInvocationTarget] = []
        selected_projection: CapabilityInvocationProjection | None = None
        source_receipt_id: str | None = None
        selected_catalog: tuple[int, str] | None = None
        for receipt in newest_by_tool.values():
            if len(selected) >= self._MAX_D3_TOOLS_PER_INVOCATION:
                break
            target = receipt.invocation_target
            assert target is not None
            target_catalog = (target.catalog_generation, target.catalog_hash)
            if selected_catalog is not None and target_catalog != selected_catalog:
                continue
            proposed_targets = sorted(
                [*selected, target], key=lambda item: item.tool_id
            )
            proposed_projection = build_typed_invocation_projection(
                definition=definition,
                targets=proposed_targets,
                schema_budget=schema_budget,
            )
            if proposed_projection is None:
                continue
            selected = proposed_targets
            selected_projection = proposed_projection
            source_receipt_id = source_receipt_id or receipt.receipt_id
            selected_catalog = selected_catalog or target_catalog
        if selected_projection is None or source_receipt_id is None:
            return None, None
        return selected_projection, source_receipt_id

    def _protocol_invocation_projection(
        self,
        *,
        receipts: Sequence[CapabilityDefinitionReceipt],
        invocation_id: InvocationId,
        definition: CapabilityDefinition,
        schema_budget: int,
    ) -> CapabilityProtocolInvocationProjection | None:
        newest: dict[str, CapabilityDefinitionReceipt] = {}
        for receipt in sorted(
            receipts, key=lambda item: (item.issued_at, item.receipt_id), reverse=True
        ):
            if (receipt.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
                    and receipt.protocol_pin is not None
                    and receipt.origin_invocation_id != invocation_id):
                newest.setdefault(receipt.target_id, receipt)
        selected: dict[str, CapabilityProtocolInvocationTarget] = {}
        projection: CapabilityProtocolInvocationProjection | None = None
        for candidate in receipts:
            receipt = newest.get(candidate.target_id)
            if receipt is None:
                continue
            if (
                receipt.target_kind != CapabilityTargetKind.ABILITY_PROTOCOL
                or receipt.protocol_pin is None
                or receipt.origin_invocation_id == invocation_id
                or receipt.target_id in selected
            ):
                continue
            if len(selected) >= self._MAX_D3_TOOLS_PER_INVOCATION:
                break
            target = CapabilityProtocolInvocationTarget(
                protocol_id=receipt.target_id,
                definition_receipt_id=receipt.receipt_id,
                protocol_pin=receipt.protocol_pin,
            )
            targets = sorted([*selected.values(), target], key=lambda item: item.protocol_id)
            proposed = build_protocol_invocation_projection(
                definition=definition, targets=targets, schema_budget=schema_budget
            )
            if proposed is None:
                continue
            # Fresh disclosure replaces an older content pin only for a new
            # provider invocation; retries retain their original frozen grant.
            selected[receipt.target_id] = target
            projection = proposed
        return projection

    @staticmethod
    def _invocation_grant_matches(
        grant: CapabilityInvocationGrant,
        *,
        definition: CapabilityDefinition,
        catalog: CapabilityCatalogSnapshot,
        run_id: RunId,
        invocation_id: InvocationId,
        logical_work_thread: LogicalWorkThreadRef | None,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
        model_binding: ModelInvocationBinding,
        runtime_generation: int,
    ) -> bool:
        thread_id = (
            logical_work_thread.thread_id if logical_work_thread is not None else None
        )
        thread_generation = (
            logical_work_thread.generation if logical_work_thread is not None else None
        )
        return (
            grant.capability_id == definition.capability_id
            and grant.llm_name == definition.llm_name
            and grant.definition_hash == definition.definition_hash
            and grant.catalog_generation == catalog.generation
            and grant.catalog_hash == catalog.catalog_hash
            and grant.work_mode_id == work_mode.definition.mode_id
            and grant.control_mode == control_mode
            and grant.run_id == run_id
            and grant.invocation_id == invocation_id
            and grant.logical_work_thread_id == thread_id
            and grant.logical_work_thread_generation == thread_generation
            and grant.provider_id == model_binding.channel_id
            and grant.model_id == model_binding.model_id
            and grant.model_generation == runtime_generation
            and grant.configuration_revision
            == (model_binding.configuration_revision or 0)
            and grant.used_count < grant.max_uses
            and grant.expires_at > utc_now()
        )

    def _bind_host_scoped_d3_tools(
        self,
        *,
        catalog: CapabilityCatalogSnapshot,
        run_id: RunId,
        invocation_id: InvocationId,
        logical_work_thread: LogicalWorkThreadRef | None,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
        model_binding: ModelInvocationBinding | None,
        runtime_generation: int,
    ) -> CapabilityCatalogSnapshot:
        repository = self._disclosure_repository
        if repository is None or model_binding is None:
            return CapabilityCatalogSnapshot.create(
                generation=catalog.generation,
                work_mode_id=catalog.work_mode_id,
                control_mode=catalog.control_mode,
                capabilities=[],
            )
        try:
            for definition in catalog.capabilities:
                if definition.foundational:
                    continue
                existing = repository.lookup_invocation_grant(
                    invocation_id=invocation_id,
                    llm_name=definition.llm_name,
                )
                if existing is not None:
                    if not self._invocation_grant_matches(
                        existing,
                        definition=definition,
                        catalog=catalog,
                        run_id=run_id,
                        invocation_id=invocation_id,
                        logical_work_thread=logical_work_thread,
                        work_mode=work_mode,
                        control_mode=control_mode,
                        model_binding=model_binding,
                        runtime_generation=runtime_generation,
                    ):
                        raise ValueError("host-scoped invocation grant scope drifted")
                    continue
                receipt = repository.issue_definition_receipt(
                    definition=definition,
                    catalog_generation=catalog.generation,
                    catalog_hash=catalog.catalog_hash,
                    work_mode=work_mode,
                    control_mode=control_mode,
                    run_id=run_id,
                    # The fixed host policy is a separate internal
                    # disclosure stage, never model-authored or model-visible;
                    # the provider invocation remains the later D3 consumer.
                    invocation_id=new_invocation_id(),
                    logical_work_thread=logical_work_thread,
                )
                repository.issue_invocation_grant(
                    receipt_id=receipt.receipt_id,
                    invocation_id=invocation_id,
                    provider_id=model_binding.channel_id,
                    model_id=model_binding.model_id,
                    model_generation=runtime_generation,
                    configuration_revision=(model_binding.configuration_revision or 0),
                )
        except Exception:
            return CapabilityCatalogSnapshot.create(
                generation=catalog.generation,
                work_mode_id=catalog.work_mode_id,
                control_mode=catalog.control_mode,
                capabilities=[],
            )
        return catalog

    @staticmethod
    def _module_block(
        module_id: PromptModuleId,
        content: str,
    ) -> str:
        return (
            f"=== BEGIN BEICHEN MODULE: {module_id.value} ===\n"
            f"{content}\n"
            f"=== END BEICHEN MODULE: {module_id.value} ==="
        )

    @staticmethod
    def _hash_text(content: str) -> str:
        return hashlib.sha256(content.encode("utf-8")).hexdigest()

    @staticmethod
    def _hash_messages(messages: list[ChatMessage]) -> str:
        return PromptManager._hash_json(
            [message.model_dump(mode="json") for message in messages]
        )

    @staticmethod
    def _hash_json(value: object) -> str:
        canonical = json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
        return hashlib.sha256(canonical.encode("utf-8")).hexdigest()
