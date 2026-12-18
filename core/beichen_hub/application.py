from __future__ import annotations

from .speech_delivery import submit_speech_failure

import hashlib
import json
import math
import os
import re
import threading
import time
import weakref
from copy import deepcopy
from collections.abc import Callable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import replace
from datetime import datetime
from functools import partial
from pathlib import Path
from typing import Any, Literal
from uuid import uuid4
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StrictBool,
    ValidationError,
    field_validator,
    model_validator,
)

from core.llm_core import (
    ChannelConfig,
    ChannelsConfig,
    ConfigStore,
    ConfigStoreError,
    LLMCoreRuntime,
    MediaSourceType,
    ModelSpec,
    Operation,
)
from core.llm_core.runtime import LLMCoreInFlightError

from .memes.service import MemeLibraryService
from .capabilities.memes import MemeCapabilityProvider
from .agent import AgentConfig, AgentConfigStore, AgentRunner
from .agent.request_builder import agent_route_output_limit
from .agent_tasks.maintenance import AgentTaskMaintenance
from core.automation import (
    AutomationExecutionMode,
    AutomationRegistry,
    AutomationTaskRegistration,
)
from core.automation.free_plan_script_port import (
    FreePlanScriptPort,
)
from .authz import BeichenAuthorizationCapabilityPolicy
from .recovery.self_repair_policy import active_self_repair_state, trusted_self_repair_event
from .xingshi_notice_policy import is_trusted_xingshi_notice
from .xingshi_boundary_pending import TaskBoundaryPendingRepository
from .automation_event_policy import (
    AUTOMATION_FAILURE_EVENT,
    AUTOMATION_REGISTRY_ACTOR,
    AUTOMATION_REGISTRY_INSTANCE,
    AUTOMATION_SOURCE_MODULE,
)
from .bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from .channel_mutations import ChannelRuntimeActivationError
from .capabilities import (
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityRegistry,
    DiagnosticsCapabilityProvider,
    EngineeringCapabilityProvider,
    EngineeringConfig,
    FoundationCapabilityProvider,
    GovernanceCallerBinding,
    CapabilityProvider,
    OutboundMessagingCapabilityProvider,
    SpeechCapabilityProvider,
    ToolExecutionContext,
)
from .capabilities.scoped_disclosure import ScopedDefinitionDisclosure
from .command_router import CommandRoutingProcessor
from .conversation_context import ConversationContext
from .conversation_history import ConversationHistoryStore
from .scheduling.capability_script_runner import CapabilityFreePlanScriptRunner
from .search_channels import BeichenSearchChannels
from .contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    HubRunStatus,
    InboundEvent,
    LogicalWorkThreadRef,
    OutboundIntent,
    ProtocolNodeType,
    RunId,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
    utc_now,
)
from .connectors import (
    ConnectorPackageRegistry,
    LocalCameraConnector,
    NapCatQQConnector,
    NapCatQQSettings,
    NapCatSettingsCorruptError,
    NapCatSettingsStore,
    NativeInteractionConnector,
    OneBotReverseWebSocketServer,
    StaticConnectorPackageProvider,
)
from .delivery import ResponseDeliveryService
from .framework_channel import FrameworkChannelService
from .framework_pdi import admission_ack_for
from .experience_journal import ExperienceJournalConfig, ExperienceJournalService
from .information_control import (
    GovernanceProjectionPort,
    IdentityProjectionPort,
    InformationControlService,
)
from .governance import HardPermission
from .llm_gateway import LLMCoreGateway
from .lifecycle_budget import RunBudgetController
from .logical_work_thread import (
    LogicalWorkThreadChildWorkRegistry,
    LogicalWorkThreadHostControl,
    RuntimeWorkThreadReleaseReadiness,
)
from .model_roles import ModelRoleSettings, ModelRoleStatus
from .personality_model import (
    PersonalityModelBinding,
    PersonalityModelControlService,
    PersonalityModelReadStatus,
    PersonalityModelTransition,
    SwitchFailure,
    SwitchOutcomeKind,
)
from .maintenance import (
    LLMCoreHealthMaintenance,
    LLMCoreMaintenanceConfig,
    ModuleHealthMaintenance,
    ModuleHealthMaintenanceConfig,
    ModuleHealthTarget,
    NotebookActiveNoteRevisionMaintenance,
    SystemEventJournalMaintenance,
)
from .prompting import (
    CompositeContextProvider,
    ContextProvider,
    CurrentContentAdapter,
    JsonPersonaStateStore,
    PromptConfigStore,
    PromptInspectionService,
    PromptManager,
    PromptingConfig,
)
from .outbound import (
    OutboundMessagingController,
    OutboundRecoveryEventSource,
    OutboundRouteRegistry,
)
from .prompting.vision_caption import ImageCaptionService
from .runtime import BeichenHubRuntime
from .runtime_config import HubConfigStore, HubRuntimeConfig
from .runtime_evidence import RuntimeEvidenceService
from .system_event_journal import _DEBUG_METADATA_KEYS
from .responsibility import ResponsibilityConfig, ResponsibilityConfigStore
from .sequence_protocol import (
    AbilityProtocolRegistry,
    CapabilityExecutorNodePort,
    FileAbilityProtocolProvider,
    ProtocolInterfaceFileStore,
    ProtocolInterfaceManager,
    ProtocolInterfaceRegistry,
    ProtocolPackageBuilder,
    ProtocolPackageStore,
    ProtocolRuntime,
    RuntimeAbilityProtocolProvider,
    SQLiteProtocolInvocationJournal,
    StandardProtocolFileProvider,
    StandardProtocolProviderAdapter,
)
from .sequence_protocol.monitoring_owner import SequenceProtocolMonitor
from .scheduling import (
    ScheduleEventSource,
    ScheduleService,
    SchedulerConfig,
)
from .scheduling.service import FREE_PLAN_REQUEST_AUTHORITY_PROMPT
from .contracts.schedule import ScheduleRegisteredAuthority
from .speech import BeichenSpeechService
from .state_store import (
    RuntimeStateConfig,
    RuntimeStateConfigStore,
    RuntimeStateService,
)
from .xingshi_graph import (
    ActiveStatusSnapshot,
    HostNotebookActiveStatusProvider,
    NotebookThreadLedgerAdapter,
    NotebookV3CapabilityProvider,
    SQLiteNotebookV3ContextProvider,
    XINGSHI_FORMAL_RUNTIME_BINDING_ID,
    XINGSHI_FORMAL_RUNTIME_NODE_IDS,
    XingshiCapabilityProvider,
    XingshiConfig,
    XingshiConfigStore,
    XingshiDesignWorkspace,
    XingshiGraphService,
)
from .xingshi_graph.design_store import (
    XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
)


class _CurrentBeichenScriptAuthorizer:
    def __init__(
        self,
        authorizer: Callable[[HardPermission], Any] | None,
    ) -> None:
        self._authorizer = authorizer

    def authorize(self, required_hard_permissions: frozenset[str]) -> bool:
        if not required_hard_permissions:
            # The capability owner reauthorizes the actual target action.
            # Merely running a valid frozen plan needs no extra admin switch.
            return True
        if self._authorizer is None:
            return False
        for raw_permission in sorted(required_hard_permissions):
            try:
                decision = self._authorizer(HardPermission(raw_permission))
            except (TypeError, ValueError):
                return False
            if isinstance(decision, bool):
                allowed = decision
            else:
                allowed = getattr(decision, "allowed", False) is True
            if not allowed:
                return False
        return True


def _sequence_tool_arguments(request: Any) -> dict[str, Any]:
    """Resolve only argument bindings declared by the published protocol node."""
    from .sequence_protocol.node_arguments import resolve_node_arguments
    return resolve_node_arguments(request.node, request.context)


def _managed_async_tool_contract(author: Any, skill_owner: Any, protocol_owner: Any,
                                 definition: Any, context: ToolExecutionContext,
                                 visited: frozenset[str] = frozenset()) -> Any:
    from .capabilities.tool_package_contracts import ToolBindingKind
    from .capabilities.tool_package_provider import OwnedToolBindingHandler
    from .sequence_protocol.managed_async_contract import ManagedAsyncNodeContract
    if definition.capability_id in visited or len(visited) >= 8:
        raise ValueError("the accepted async TOOL binding is recursive")
    candidate = author.registered_candidate(definition.capability_id)
    if candidate is None:
        return None
    inspected = author.inspect(candidate)
    from .capabilities.tool_package_contracts import ToolBinding
    binding = ToolBinding.model_validate(inspected["binding"])
    if binding.kind == ToolBindingKind.TOOL:
        target = next((item for item in context.catalog_snapshot.capabilities
                       if item.capability_id == binding.ref_id and item.definition_hash == binding.definition_hash), None)
        return (_managed_async_tool_contract(author, skill_owner, protocol_owner, target, context,
                    visited | {definition.capability_id}) if target is not None else None)
    owner = skill_owner if binding.kind == ToolBindingKind.SKILL else protocol_owner if binding.kind == ToolBindingKind.PROTOCOL else None
    if owner is None:
        return None
    if binding.kind == ToolBindingKind.PROTOCOL:
        input_schema, output_schema = author.accepted_node_contract(candidate, context, definition)
        return ManagedAsyncNodeContract("beichen.sequence_protocol", input_schema, output_schema)
    resolution = author.resolve_owned_binding(binding, context, binding_hash=inspected["binding_hash"])
    if not resolution.execution_admissible or not isinstance(resolution.handler, OwnedToolBindingHandler):
        raise ValueError("the exact async TOOL owner is not callable in this catalog")
    actual = resolution.handler.unwrap_owner_handler(owner, context)
    input_schema, output_schema = actual.node_contract()
    return ManagedAsyncNodeContract(
        "beichen.skill.agent_runner" if owner is skill_owner else "beichen.sequence_protocol",
        input_schema, output_schema,
    )


XingshiFormalComponentStatus = Literal[
    "healthy",
    "degraded",
    "failed",
    "starting",
    "stopped",
]


class XingshiFormalHealthUpdate(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    reporter_id: str = Field(min_length=1, max_length=128)
    observed_at_unix_ms: int = Field(ge=1)
    ttl_seconds: int = Field(ge=5, le=600)
    runtime_ready: bool
    worker_alive: bool
    scheduler_alive: bool
    postgres_ready: bool
    analysis_ready: bool
    backup_ready: bool
    analysis_tasks_ready: bool
    runtime_status: XingshiFormalComponentStatus
    worker_status: XingshiFormalComponentStatus
    scheduler_status: XingshiFormalComponentStatus
    postgres_status: XingshiFormalComponentStatus
    analysis_status: XingshiFormalComponentStatus
    message: str | None = Field(default=None, max_length=2_048)

    @field_validator("reporter_id")
    @classmethod
    def validate_reporter_id(cls, value: str) -> str:
        if any(not (character.isalnum() or character in "._:-") for character in value):
            raise ValueError("formal health reporter identifier is invalid")
        return value

    @model_validator(mode="after")
    def validate_task_readiness(self) -> "XingshiFormalHealthUpdate":
        ready_statuses = {"healthy", "degraded"}
        backup_dependencies_ready = (
            self.runtime_ready
            and self.worker_alive
            and self.scheduler_alive
            and self.postgres_ready
            and all(
                status in ready_statuses
                for status in (
                    self.runtime_status,
                    self.worker_status,
                    self.scheduler_status,
                    self.postgres_status,
                )
            )
        )
        if self.backup_ready != backup_dependencies_ready:
            raise ValueError("formal backup readiness is inconsistent")
        if self.analysis_tasks_ready != (
            backup_dependencies_ready
            and self.analysis_ready
            and self.analysis_status in ready_statuses
        ):
            raise ValueError("formal analysis readiness is inconsistent")
        return self


def _awaiting_xingshi_formal_health(
    *,
    expired: bool,
    report: XingshiFormalHealthUpdate | None = None,
    received_at_unix_ms: int | None = None,
    expires_at_unix_ms: int | None = None,
) -> dict[str, Any]:
    return {
        "status": "degraded" if expired else "awaiting_desktop_host",
        "runtime_ready": False,
        "worker_alive": False,
        "scheduler_alive": False,
        "postgres_ready": False,
        "analysis_ready": False,
        "backup_ready": False,
        "analysis_tasks_ready": False,
        "binding_status": (
            "desktop_heartbeat_expired" if expired else "desktop_host_required"
        ),
        "completion_semantics": "formal_business_receipt",
        "message": (
            "桌面宿主正式运行心跳已过期。"
            if expired
            else "等待桌面宿主返回正式运行心跳。"
        ),
        "reporter_id": report.reporter_id if report is not None else None,
        "observed_at_unix_ms": (
            report.observed_at_unix_ms if report is not None else None
        ),
        "received_at_unix_ms": received_at_unix_ms,
        "expires_at_unix_ms": expires_at_unix_ms,
        "ttl_seconds": report.ttl_seconds if report is not None else None,
        "stale": True,
        "component_status": {
            "runtime": "unknown",
            "worker": "unknown",
            "scheduler": "unknown",
            "postgres": "unknown",
            "analysis": "unknown",
        },
    }


def _project_xingshi_formal_task_health(
    formal_health: dict[str, Any],
    *,
    readiness_key: Literal["backup_ready", "analysis_tasks_ready"],
) -> dict[str, Any]:
    projected = dict(formal_health)
    component_status = projected.get("component_status")
    required_components = ["runtime", "worker", "scheduler", "postgres"]
    if readiness_key == "analysis_tasks_ready":
        required_components.append("analysis")
    statuses = (
        [component_status.get(component) for component in required_components]
        if isinstance(component_status, dict)
        else []
    )
    ready = (
        not bool(projected.get("stale", True))
        and bool(projected.get(readiness_key, False))
        and len(statuses) == len(required_components)
        and all(status in {"healthy", "degraded"} for status in statuses)
    )
    projected["readiness_key"] = readiness_key
    projected["task_ready"] = ready
    if ready:
        has_warning = any(status == "degraded" for status in statuses)
        projected["status"] = "degraded" if has_warning else "healthy"
        projected["binding_status"] = "ready"
        projected["task_state"] = "ready_with_warnings" if has_warning else "ready"
        return projected
    if (
        readiness_key == "analysis_tasks_ready"
        and bool(projected.get("backup_ready", False))
        and not bool(projected.get("stale", True))
        and isinstance(component_status, dict)
        and all(
            component_status.get(component) in {"healthy", "degraded"}
            for component in ("runtime", "worker", "scheduler", "postgres")
        )
    ):
        projected["status"] = "degraded"
        projected["binding_status"] = "waiting_for_analysis"
        projected["task_state"] = "waiting_for_analysis"
        projected["message"] = "等待正式分析模型可用。"
        return projected
    projected["task_state"] = "unavailable"
    return projected


def _normalize_xingshi_automation_tasks(
    tasks: list[dict[str, Any]],
    *,
    formal_health: dict[str, Any] | None = None,
) -> list[dict[str, Any]]:
    kept = [
        item
        for item in tasks
        if item.get("task_group_id") != "xingshi_graph"
        and not str(item.get("task_id", "")).startswith("xingshi.organizer.")
    ]
    formal_health = dict(
        formal_health or _awaiting_xingshi_formal_health(expired=False)
    )
    analysis_task_health = _project_xingshi_formal_task_health(
        formal_health,
        readiness_key="analysis_tasks_ready",
    )
    backup_task_health = _project_xingshi_formal_task_health(
        formal_health,
        readiness_key="backup_ready",
    )
    schedule = (
        (
            "daily_event",
            "daily_event",
            "每日事件整理",
            10,
            {"trigger_type": "daily", "hour": 0, "minute": 5},
        ),
        (
            "daily_cognition_and_temporary_knowledge",
            "daily_cognition_and_temporary_knowledge",
            "每日认知与临时知识整理",
            20,
            {"trigger_type": "daily", "hour": 0, "minute": 5},
        ),
        (
            "daily_relationship_and_organization",
            "daily_relationship_and_organization",
            "每日关系与社会组织整理",
            30,
            {"trigger_type": "daily", "hour": 0, "minute": 5},
        ),
        (
            "weekly",
            "weekly_journal",
            "周记整理",
            40,
            {"trigger_type": "weekly", "weekday": "monday", "hour": 0, "minute": 10},
        ),
        (
            "monthly",
            "monthly_journal",
            "月记整理",
            50,
            {"trigger_type": "monthly", "day_of_month": 1, "hour": 0, "minute": 20},
        ),
        (
            "yearly",
            "yearly_journal",
            "年记整理",
            60,
            {"trigger_type": "yearly", "month": 1, "day": 1, "hour": 0, "minute": 30},
        ),
        (
            "monthly_backup",
            "monthly_backup",
            "每月追加备份",
            90,
            {"trigger_type": "monthly", "day_of_month": 2, "hour": 2, "minute": 0},
        ),
    )
    formal_tasks: list[dict[str, Any]] = []
    for task_suffix, formal_kind, title, priority, trigger in schedule:
        formal_tasks.append(
            {
                "task_id": f"xingshi.organizer.{task_suffix}",
                "task_group_id": "xingshi_graph",
                "task_group_title": "星识云图",
                "module_id": "xingshi_graph",
                "module_name": "星识云图",
                "display_name": title,
                "name_zh": title,
                "name_en": {
                    "daily_event": "Daily Event Review",
                    "daily_cognition_and_temporary_knowledge": "Daily Cognition and Temporary Knowledge Review",
                    "daily_relationship_and_organization": "Daily Relationship and Organization Review",
                    "weekly_journal": "Weekly Journal Review",
                    "monthly_journal": "Monthly Journal Review",
                    "yearly_journal": "Yearly Journal Review",
                    "monthly_backup": "Monthly Incremental Backup",
                }[formal_kind],
                "task_type": "xingshi_formal_task",
                "formal_task_kind": formal_kind,
                "execution_mode": "automation_script",
                "make_up": True,
                "planner": "系统预置 / 星识云图",
                "content": f"{title}由星识云图正式整理器执行。",
                "goal": "保持星识云图正式记录与增量备份按自己的期间标记闭合。",
                "trigger": {
                    **trigger,
                    "timezone_policy": "workspace_iana_timezone",
                    "user_quiet_period_seconds": (
                        0 if formal_kind == "monthly_backup" else 900
                    ),
                    "priority": priority,
                    "catch_up_order": "oldest_period_then_priority",
                },
                "editable_settings": {},
                "controls": ["view", "edit_settings", "run_once"],
                "manual_run_supported": True,
                "health": dict(
                    backup_task_health
                    if formal_kind == "monthly_backup"
                    else analysis_task_health
                ),
            }
        )
    return [*kept, *formal_tasks]


class ConversationDebugSettings(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    cot_enabled: StrictBool = False


class XingshiDebugSettings(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    details_enabled: StrictBool = False


class Module01RuntimeSettings(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"
    revision: int = Field(default=0, ge=0)
    agent: AgentConfig
    responsibility: ResponsibilityConfig
    conversation_debug: ConversationDebugSettings = Field(
        default_factory=ConversationDebugSettings
    )
    xingshi_debug: XingshiDebugSettings = Field(default_factory=XingshiDebugSettings)

    @model_validator(mode="after")
    def validate_unlimited_lifecycle_rounds(self) -> "Module01RuntimeSettings":
        if self.agent.max_model_invocations != -1 or self.agent.max_tool_calls != -1:
            raise ValueError(
                "module01 runtime policy requires unlimited lifecycle round counters"
            )
        return self


class Module01RuntimeRevisionConflict(ValueError):
    pass


class _SharedHubSettingsState:
    def __init__(self, payload: dict[str, Any]) -> None:
        self.payload = payload


class RuntimeHubSettingsStore:
    DEFAULT_TIMEZONE = "Asia/Shanghai"
    MODULE01_AGENT_FIELDS = frozenset(
        {
            "max_active_seconds",
            "interaction_timeout_seconds",
            "max_consecutive_failed_tool_batches",
            "max_transcript_bytes",
            "max_context_tokens",
            "max_model_output_tokens",
            "reserved_output_tokens",
            "compaction_target_ratio",
        }
    )
    MODULE01_RESPONSIBILITY_FIELDS = frozenset(
        {
            "initial_model_invocations",
            "initial_model_input_tokens",
            "initial_model_output_tokens",
            "initial_tool_calls",
            "initial_tool_active_milliseconds",
            "initial_active_milliseconds",
            "initial_retries",
            "initial_proactive_contacts",
            "renewal_model_invocations",
            "renewal_model_input_tokens",
            "renewal_model_output_tokens",
            "renewal_tool_calls",
            "renewal_tool_active_milliseconds",
            "renewal_active_milliseconds",
            "renewal_retries",
            "renewal_proactive_contacts",
            "no_progress_review_windows",
            "crash_loop_fuse_count",
            "default_hard_limits",
            "default_wait_review_milliseconds",
        }
    )
    _PROCESS_LOCK = threading.RLock()
    _PROCESS_STATES: weakref.WeakValueDictionary[Path, _SharedHubSettingsState] = (
        weakref.WeakValueDictionary()
    )

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path).resolve()
        self._lock = self._PROCESS_LOCK
        with self._lock:
            state = self._PROCESS_STATES.get(self.path)
            if state is None:
                # The first live owner is an explicit open boundary. Peer stores
                # share its state; after the last owner is released, a new owner
                # reads the file again instead of retaining process-global history.
                state = _SharedHubSettingsState(self._read_from_disk())
                self._PROCESS_STATES[self.path] = state
            self._state = state

    @contextmanager
    def exclusive_access(self) -> Iterator[None]:
        with self._lock:
            yield

    def load_agent_config(self, base: AgentConfig) -> AgentConfig:
        with self._lock:
            return self._compatible_agent_config(self._read(), base)

    def load_ocr_default(self) -> str:
        from core.llm_core.ocr.registry import DEEPSEEK_OCR_MODEL_ID, PP_OCR_MODEL_ID

        with self._lock:
            value = self._state.payload.get("ocr_default_model_id")
            return DEEPSEEK_OCR_MODEL_ID if value == DEEPSEEK_OCR_MODEL_ID else PP_OCR_MODEL_ID

    def write_ocr_default(self, model_id: str) -> None:
        with self._lock:
            payload = self._read()
            payload["ocr_default_model_id"] = model_id
            self._write(payload)

    def load_module01_runtime(
        self,
        *,
        agent_base: AgentConfig | None = None,
        responsibility_base: ResponsibilityConfig | None = None,
    ) -> Module01RuntimeSettings:
        with self._lock:
            payload = self._read()
            return self._module01_runtime_from_payload(
                payload,
                agent_base=agent_base or AgentConfigStore().load(),
                responsibility_base=(
                    responsibility_base or ResponsibilityConfigStore().load()
                ),
            )

    def update_module01_runtime(
        self,
        *,
        expected_revision: int,
        agent_updates: Mapping[str, Any],
        responsibility_updates: Mapping[str, Any],
        conversation_debug_updates: Mapping[str, Any] | None = None,
        xingshi_debug_updates: Mapping[str, Any] | None = None,
        agent_base: AgentConfig | None = None,
        responsibility_base: ResponsibilityConfig | None = None,
    ) -> Module01RuntimeSettings:
        if isinstance(expected_revision, bool) or not isinstance(
            expected_revision, int
        ):
            raise ValueError("expected_revision must be an integer")
        unknown_agent = set(agent_updates) - self.MODULE01_AGENT_FIELDS
        if unknown_agent:
            raise ValueError(
                "unsupported module01 AgentConfig fields: "
                + ", ".join(sorted(unknown_agent))
            )
        unknown_responsibility = (
            set(responsibility_updates) - self.MODULE01_RESPONSIBILITY_FIELDS
        )
        if unknown_responsibility:
            raise ValueError(
                "unsupported module01 ResponsibilityConfig fields: "
                + ", ".join(sorted(unknown_responsibility))
            )
        debug_updates = dict(conversation_debug_updates or {})
        if set(debug_updates) - {"cot_enabled"}:
            raise ValueError("unsupported conversation debug fields")
        xingshi_updates = dict(xingshi_debug_updates or {})
        if set(xingshi_updates) - {"details_enabled"}:
            raise ValueError("unsupported xingshi debug fields")
        with self._lock:
            payload = self._read()
            current = self._module01_runtime_from_payload(
                payload,
                agent_base=agent_base or AgentConfigStore().load(),
                responsibility_base=(
                    responsibility_base or ResponsibilityConfigStore().load()
                ),
            )
            if current.revision != expected_revision:
                raise Module01RuntimeRevisionConflict(
                    "module01 runtime settings revision conflict: "
                    f"expected {expected_revision}, actual {current.revision}"
                )
            agent_payload = {
                **current.agent.model_dump(mode="json"),
                **dict(agent_updates),
                "max_model_invocations": -1,
                "max_tool_calls": -1,
            }
            responsibility_payload = {
                **current.responsibility.model_dump(mode="json"),
                **dict(responsibility_updates),
            }
            updated = Module01RuntimeSettings(
                revision=current.revision + 1,
                agent=AgentConfig.model_validate(agent_payload),
                responsibility=ResponsibilityConfig.model_validate(
                    responsibility_payload
                ),
                conversation_debug=ConversationDebugSettings.model_validate(
                    {
                        **current.conversation_debug.model_dump(mode="json"),
                        **debug_updates,
                    }
                ),
                xingshi_debug=XingshiDebugSettings.model_validate({
                    **current.xingshi_debug.model_dump(mode="json"), **xingshi_updates}),
            )
            payload["module01_runtime"] = updated.model_dump(mode="json")
            self._write(payload)
            return updated

    @staticmethod
    def _compatible_agent_config(
        payload: Mapping[str, Any],
        base: AgentConfig,
    ) -> AgentConfig:
        agent = payload.get("agent")
        if not isinstance(agent, dict):
            return base
        allowed = {
            "max_consecutive_failed_tool_batches",
            "max_transcript_bytes",
            "publish_progress_candidates",
            "tool_progress_notice_threshold",
            "silent_tool_round_notice_threshold",
            "public_progress_round_notice_threshold",
            "planning_prompt_remaining_invocations",
        }
        updates = {key: value for key, value in agent.items() if key in allowed}
        if not updates:
            return base
        return AgentConfig.model_validate(
            {**base.model_dump(mode="json"), **updates}
        )

    def _module01_runtime_from_payload(
        self,
        payload: Mapping[str, Any],
        *,
        agent_base: AgentConfig,
        responsibility_base: ResponsibilityConfig,
    ) -> Module01RuntimeSettings:
        compatible_agent = self._compatible_agent_config(payload, agent_base)
        compatible_agent = compatible_agent.model_copy(
            update={"max_model_invocations": -1, "max_tool_calls": -1}
        )
        section = payload.get("module01_runtime")
        if section is None:
            return Module01RuntimeSettings(
                agent=compatible_agent,
                responsibility=responsibility_base,
            )
        if not isinstance(section, dict):
            raise ValueError("module01_runtime must be an object")
        agent_payload = section.get("agent")
        responsibility_payload = section.get("responsibility")
        if not isinstance(agent_payload, dict):
            raise ValueError("module01_runtime.agent must be an object")
        if not isinstance(responsibility_payload, dict):
            raise ValueError("module01_runtime.responsibility must be an object")
        return Module01RuntimeSettings.model_validate(
            {
                "schema_version": section.get("schema_version"),
                "revision": section.get("revision"),
                "agent": {
                    **compatible_agent.model_dump(mode="json"),
                    **agent_payload,
                    "max_model_invocations": -1,
                    "max_tool_calls": -1,
                },
                "responsibility": {
                    **responsibility_base.model_dump(mode="json"),
                    **responsibility_payload,
                },
                "conversation_debug": section.get("conversation_debug", {}),
                "xingshi_debug": section.get("xingshi_debug", {}),
            }
        )

    def write_agent_config(self, config: AgentConfig) -> None:
        with self._lock:
            payload = self._read()
            payload["agent"] = config.model_dump(mode="json")
            self._write(payload)

    def load_time_settings(self) -> dict[str, Any]:
        with self._lock:
            payload = self._read()
            time_settings = payload.get("time")
            if not isinstance(time_settings, dict):
                timezone_name = self.DEFAULT_TIMEZONE
                locked_timezone = None
            else:
                timezone_name = str(
                    time_settings.get("timezone") or self.DEFAULT_TIMEZONE
                ).strip()
                locked_timezone_value = time_settings.get("locked_timezone")
                locked_timezone = (
                    str(locked_timezone_value).strip()
                    if locked_timezone_value is not None
                    else None
                )
            try:
                timezone_name = self._validated_timezone(timezone_name)
            except ValueError:
                timezone_name = self.DEFAULT_TIMEZONE
            if locked_timezone is not None:
                locked_timezone = self._validated_timezone(locked_timezone)
                if timezone_name != locked_timezone:
                    raise ValueError("xingshi.formal.timezone_history_locked")
            return {
                "timezone": timezone_name,
                "locked_timezone": locked_timezone,
                "default_timezone": self.DEFAULT_TIMEZONE,
                "now": datetime.now(ZoneInfo(timezone_name)).isoformat(),
            }

    def write_time_settings(self, timezone_name: str) -> None:
        with self._lock:
            timezone_name = self._validated_timezone(timezone_name)
            payload = self._read()
            time_settings = payload.get("time")
            locked_timezone = (
                time_settings.get("locked_timezone")
                if isinstance(time_settings, dict)
                else None
            )
            if locked_timezone is not None:
                locked_timezone = self._validated_timezone(str(locked_timezone))
                if timezone_name != locked_timezone:
                    raise ValueError("xingshi.formal.timezone_history_locked")
            payload["time"] = {
                "timezone": timezone_name,
                **(
                    {"locked_timezone": locked_timezone}
                    if locked_timezone is not None
                    else {}
                ),
            }
            self._write(payload)

    def lock_time_settings(self, timezone_name: str) -> None:
        with self._lock:
            timezone_name = self._validated_timezone(timezone_name)
            payload = self._read()
            time_settings = payload.get("time")
            locked_timezone = (
                time_settings.get("locked_timezone")
                if isinstance(time_settings, dict)
                else None
            )
            if locked_timezone is not None:
                locked_timezone = self._validated_timezone(str(locked_timezone))
                if timezone_name != locked_timezone:
                    raise ValueError("xingshi.formal.timezone_history_locked")
                return
            current_timezone = self.load_time_settings()["timezone"]
            if current_timezone != timezone_name:
                raise ValueError("xingshi.formal.timezone_lock_mismatch")
            payload["time"] = {
                "timezone": timezone_name,
                "locked_timezone": timezone_name,
            }
            self._write(payload)

    def recover_time_settings_from_history(self, timezone_name: str) -> None:
        with self._lock:
            timezone_name = self._validated_timezone(timezone_name)
            payload = self._read()
            time_settings = payload.get("time")
            locked_timezone_value = (
                time_settings.get("locked_timezone")
                if isinstance(time_settings, dict)
                else None
            )
            locked_timezone: str | None = None
            if (
                isinstance(locked_timezone_value, str)
                and locked_timezone_value
                and locked_timezone_value.strip() == locked_timezone_value
            ):
                try:
                    locked_timezone = self._validated_timezone(locked_timezone_value)
                except ValueError:
                    locked_timezone = None
            if locked_timezone is not None and locked_timezone != timezone_name:
                raise ValueError("xingshi.formal.timezone_history_locked")
            if (
                isinstance(time_settings, dict)
                and time_settings.get("timezone") == timezone_name
                and locked_timezone == timezone_name
            ):
                return
            payload["time"] = {
                "timezone": timezone_name,
                "locked_timezone": timezone_name,
            }
            self._write(payload)

    def load_appearance(self) -> dict[str, Any]:
        persona_store = getattr(self, "_appearance_persona_store", None)
        if persona_store is not None:
            appearance = persona_store.snapshot().appearance
            if appearance is not None:
                return appearance.model_dump(mode="json")
        return self.load_legacy_appearance()

    def load_legacy_appearance(self) -> dict[str, Any]:
        """Read the pre-governance fallback without taking another persona snapshot."""
        with self._lock:
            payload = self._read()
            appearance = payload.get("appearance")
            if not isinstance(appearance, dict):
                return {"ai_name": "北辰中枢", "avatar_data_url": None}
            ai_name = str(appearance.get("ai_name") or "").strip()[:32]
            avatar_data_url = appearance.get("avatar_data_url")
            if not isinstance(avatar_data_url, str) or not avatar_data_url.strip():
                avatar_value: str | None = None
            else:
                avatar_value = avatar_data_url.strip()[:2_000_000]
            return {
                "ai_name": ai_name or "北辰中枢",
                "avatar_data_url": avatar_value,
            }

    def bind_appearance_persona_store(self, store: JsonPersonaStateStore) -> None:
        self._appearance_persona_store = store

    def _validated_timezone(self, timezone_name: str) -> str:
        timezone_name = timezone_name.strip() or self.DEFAULT_TIMEZONE
        try:
            ZoneInfo(timezone_name)
        except ZoneInfoNotFoundError:
            raise ValueError(f"Unknown timezone: {timezone_name}")
        return timezone_name

    def _read(self) -> dict[str, Any]:
        with self._lock:
            return deepcopy(self._state.payload)

    def reload(self) -> None:
        """Explicitly accept a settings file changed by another process."""

        with self._lock:
            self._state.payload = self._read_from_disk()

    def _read_from_disk(self) -> dict[str, Any]:
        if not self.path.exists():
            return {}
        try:
            value = json.loads(self.path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            return {}
        return value if isinstance(value, dict) else {}

    def _write(self, payload: dict[str, Any]) -> None:
        with self._lock:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            temporary = self.path.with_name(f".{self.path.name}.{uuid4().hex}.tmp")
            try:
                with temporary.open("w", encoding="utf-8", newline="\n") as file:
                    json.dump(payload, file, ensure_ascii=False, indent=2)
                    file.write("\n")
                    file.flush()
                    os.fsync(file.fileno())
                os.replace(temporary, self.path)
                self._state.payload = deepcopy(payload)
            finally:
                temporary.unlink(missing_ok=True)


class _PersonalityCapacityProbe:
    def __init__(self, route_provider: Callable[[], list[dict[str, Any]]]) -> None:
        self._route_provider = route_provider

    def probe(self, binding: PersonalityModelBinding) -> int:
        route = next(
            (
                item
                for item in self._route_provider()
                if item.get("channel_id") == binding.channel_id
                and item.get("model_id") == binding.model_id
                and "chat" in item.get("operations", [])
            ),
            None,
        )
        if route is None or not route.get("selectable", False):
            raise ValueError("the selected personality route is not runnable")
        capacity = route.get("max_concurrent", 1)
        if isinstance(capacity, bool) or not isinstance(capacity, int):
            raise ValueError("the selected personality route has no valid capacity")
        return capacity


class _PersonalitySwitchBarrier:
    def __init__(self, runtime_provider: Callable[[], Any | None]) -> None:
        self._runtime_provider = runtime_provider
        self._lock = threading.RLock()
        self._prepared_generation: int | None = None

    def prepare(self, transition: PersonalityModelTransition) -> None:
        with self._lock:
            if self._prepared_generation is not None:
                raise RuntimeError("a personality model switch is already prepared")
            self._prepared_generation = transition.next_generation

    def drain(self, transition: PersonalityModelTransition) -> None:
        with self._lock:
            if self._prepared_generation != transition.next_generation:
                raise RuntimeError("personality model switch barrier is not prepared")
        runtime = self._runtime_provider()
        if runtime is not None:
            runtime.begin_personality_model_switch()

    def commit(self, transition: PersonalityModelTransition) -> None:
        self._release(transition.next_generation)

    def abort(
        self,
        transition: PersonalityModelTransition,
        failure: SwitchFailure,
    ) -> None:
        del failure
        self._release(transition.next_generation)

    def _release(self, generation: int) -> None:
        runtime = self._runtime_provider()
        try:
            if runtime is not None:
                runtime.finish_personality_model_switch()
        finally:
            with self._lock:
                if self._prepared_generation == generation:
                    self._prepared_generation = None


class _CognitionStateLifecycle:
    """Recover Run-owned state without taking ownership of the shared DB."""

    component_name = RuntimeStateService.component_name

    def __init__(self, state: RuntimeStateService, refresh_catalog: Callable[[], int]) -> None:
        self._state = state
        self._refresh_catalog = refresh_catalog

    def start(self) -> None:
        self._state.start_cognition()
        try:
            # Notebook declarations are present only after its owner opened.
            self._refresh_catalog()
        except Exception:
            self._state.stop_cognition()
            raise

    def stop(self) -> None:
        self._state.stop_cognition()

    def health(self) -> Mapping[str, Any]:
        return self._state.health()


class BeichenApplication:
    def __init__(
        self,
        *,
        project_root: str | Path | None = None,
        resource_root: str | Path | None = None,
        sovits_dependency_snapshot: str | None = None,
        core_config_dir: str | Path | None = None,
        channel_permit_root: Path | None = None,
        model_asset_root: Path | None = None,
        ocr_runtime_root: Path | None = None,
        hub_config: HubRuntimeConfig | None = None,
        runtime_state_config: RuntimeStateConfig | None = None,
        xingshi_config: XingshiConfig | None = None,
        prompting_config: PromptingConfig | None = None,
        capabilities_config: CapabilitiesConfig | None = None,
        engineering_config: EngineeringConfig | None = None,
        agent_config: AgentConfig | None = None,
        scheduler_config: SchedulerConfig | None = None,
        maintenance_config: LLMCoreMaintenanceConfig | None = None,
        core_runtime: Any | None = None,
        additional_capability_providers: tuple[CapabilityProvider, ...] = (),
        additional_context_providers: tuple[ContextProvider, ...] = (),
        native_conversation_history: Callable[[], ConversationHistoryStore | None] | None = None,
        notebook_active_status_provider: Callable[[Any], ActiveStatusSnapshot]
        | None = None,
        outbound_desktop_sender: Callable[
            [str, OutboundIntent], Mapping[str, Any]
        ]
        | None = None,
        connector_ingress_submitter: Callable[[Any], Any] | None = None,
        terminal_run_observer: Callable[[str], None] | None = None,
        process_observer: Callable[[dict[str, Any]], None] | None = None,
        live_body_observer: Callable[[dict], None] | None = None,
        logical_work_thread_child_readiness: Callable[
            [LogicalWorkThreadRef, tuple[RunId, ...]], tuple[str, ...]
        ]
        | None = None,
        identity_projection_port: IdentityProjectionPort | None = None,
        governance_projection_port: GovernanceProjectionPort | None = None,
        capability_effect_authorizer: Callable[
            [GovernanceCallerBinding, HardPermission], Any
        ]
        | None = None,
        beichen_effect_authorizer: Callable[[HardPermission], Any] | None = None,
        governance_requester_revalidator: Callable[[GovernanceCallerBinding], bool]
        | None = None,
        automatic_tool_approval: Callable[[ToolExecutionContext], bool] | None = None,
        tool_approval_authority: Callable[[ToolExecutionContext], Mapping[str, Any]] | None = None,
        native_host_command_operator: Callable[[ToolExecutionContext], bool] | None = None,
        schedule_authority_revalidator: Callable[[ScheduleRegisteredAuthority, HardPermission], bool] | None = None,
        schedule_authority_ready: Callable[[], bool] | None = None,
        recovery_state_provider: Callable[[], Mapping[str, object]] | None = None,
        scoped_disclosure: ScopedDefinitionDisclosure | None = None,
        project_skill_catalog: Path | None = None,
        project_skill_owner_person: str | None = None,
        history_original_owner: str | None = None,
    ) -> None:
        self.project_root = Path(
            project_root or Path(__file__).resolve().parents[2]
        ).resolve()
        from core.shared.official_cli_agents import OfficialCliAgents

        self.official_cli_agents = OfficialCliAgents.for_native_owner(
            self.project_root, person_id=project_skill_owner_person, project_catalog=project_skill_catalog,
        )
        from core.llm_core.local_deploy.sovits_contract import SovitsPaths
        from core.llm_core.local_deploy.sovits_runtime import SovitsStartupBinding

        sovits_resource_root = Path(resource_root or Path(__file__).resolve().parents[2])
        self.sovits_paths = SovitsPaths(
            self.project_root, sovits_resource_root,
            SovitsStartupBinding.read(sovits_dependency_snapshot, sovits_resource_root),
            model_asset_root=model_asset_root,
        )
        from .sovits_dependency_settings import SovitsDependencySettings
        from .sovits_importer import SovitsVoiceImporter

        self.sovits_dependency_settings = SovitsDependencySettings(self.sovits_paths)
        self.sovits_importer = SovitsVoiceImporter(self.sovits_paths, activate_voice=self._select_imported_sovits_voice)
        self._bootstrap_progress: BootstrapProgressSink | None = None
        self._shared_started: list[Any] = []
        self._shared_model_lock = threading.Lock()
        self._recovery_state_provider = recovery_state_provider
        self.hub_config = hub_config or HubConfigStore().load_runtime()
        state_config = runtime_state_config or RuntimeStateConfigStore().load()
        if not Path(state_config.data_directory).is_absolute():
            state_config = state_config.model_copy(
                update={
                    "data_directory": str(
                        self.project_root / state_config.data_directory
                    )
                }
            )
        graph_config = xingshi_config or XingshiConfigStore().load()
        if not Path(graph_config.data_directory).is_absolute():
            graph_config = graph_config.model_copy(
                update={
                    "data_directory": str(
                        self.project_root / graph_config.data_directory
                    )
                }
            )

        prompt_config = prompting_config or PromptConfigStore().load()
        self.hub_settings = RuntimeHubSettingsStore(
            self.project_root / "runtime_state" / "beichen_hub" / "hub_settings.json"
        )
        self.automation_settings_path = (
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "automation_settings.json"
        )
        self._automation_settings_lock = threading.RLock()
        self._xingshi_formal_health_lock = threading.RLock()
        self._xingshi_formal_health_report: XingshiFormalHealthUpdate | None = None
        self._xingshi_formal_health_received_at_unix_ms: int | None = None
        self._module01_runtime_lock = threading.RLock()
        self._module01_agent_base = agent_config or AgentConfigStore().load()
        self._module01_responsibility_base = ResponsibilityConfigStore().load()
        self._module01_runtime = self.hub_settings.load_module01_runtime(
            agent_base=self._module01_agent_base,
            responsibility_base=self._module01_responsibility_base,
        )
        resolved_agent_config = self._module01_runtime.agent
        self.runtime_evidence = RuntimeEvidenceService(config=graph_config)
        self.runtime_evidence.set_debug_enabled(self._module01_runtime.xingshi_debug.details_enabled)
        self._xingshi_debug_host_seen = False
        self._xingshi_debug_host_applied_revision: int | None = None
        self._xingshi_debug_host_ack_observed_at_unix_ms: int | None = None
        self._xingshi_debug_drop_counts: dict[str, int] = {}
        self.xingshi_graph = XingshiGraphService(
            config=graph_config,
            evidence_service=self.runtime_evidence,
        )
        self.xingshi_design_workspace = XingshiDesignWorkspace(
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "xingshi_design_workspace.json"
        )
        self.xingshi_design_workspace.register_runtime_binding(
            design_id=XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
            binding_id=XINGSHI_FORMAL_RUNTIME_BINDING_ID,
            node_ids=list(XINGSHI_FORMAL_RUNTIME_NODE_IDS),
            runtime_ready=True,
        )
        self.runtime_state = RuntimeStateService(
            config=state_config,
            responsibility_config=self._module01_runtime.responsibility,
            timezone_provider=self._information_timezone_name,
        )
        # M06 owns the only automatic-status truth for delegated work.  A
        # sidecar-provided host provider may still project governance votes,
        # but it must read local waiting tasks rather than host callbacks.
        active_status_provider = notebook_active_status_provider
        if isinstance(active_status_provider, HostNotebookActiveStatusProvider):
            active_status_provider.bind_waiting_task_reader(
                self.runtime_state.agent_tasks
            )
        elif active_status_provider is None:
            active_status_provider = HostNotebookActiveStatusProvider(
                waiting_task_reader=self.runtime_state.agent_tasks
            )
        self.thread_ledger_adapter = NotebookThreadLedgerAdapter(
            self.xingshi_graph.notebook_v3_repository
        )
        self.runtime_state.logical_work_threads.bind_ledger_port(
            self.thread_ledger_adapter
        )
        # Every production application binds the durable M01 child registry.
        # An optional external checker can add more host-specific blockers, but
        # it can never replace the persisted owner/thread/Run associations.
        self.runtime_state.logical_work_threads.bind_release_readiness_port(
            RuntimeWorkThreadReleaseReadiness(
                response_outbox=self.runtime_state.response_outbox,
                outbound_intents=self.runtime_state.outbound_intents,
                tool_executions=self.runtime_state.tool_executions,
                durable_child_work_checker=(
                    self.runtime_state.logical_work_thread_repository.child_work_blockers
                ),
                active_child_work_checker=logical_work_thread_child_readiness,
            )
        )
        self.work_thread_host_control = LogicalWorkThreadHostControl(
            self.runtime_state.logical_work_threads
        )
        self.work_thread_child_work_registry = LogicalWorkThreadChildWorkRegistry(
            self.runtime_state.logical_work_threads
        )
        self.experience_journal = ExperienceJournalService(
            config=ExperienceJournalConfig(
                data_directory=str(
                    self.project_root / "runtime_state" / "beichen_hub"
                )
            )
        )
        self.information_control = InformationControlService(
            self.runtime_state.information_control,
            self.experience_journal,
            identity_port=identity_projection_port,
            governance_port=governance_projection_port,
            adapter=self.runtime_state.information_adapter,
        )
        self.lifecycle_budget = RunBudgetController(
            self.runtime_state.responsibilities
        )
        self.outbound_routes = OutboundRouteRegistry()
        self.outbound_messaging = OutboundMessagingController(
            self.runtime_state.outbound_intents,
            self.outbound_routes,
            desktop_sender=outbound_desktop_sender,
        )
        self.outbound_recovery_events = OutboundRecoveryEventSource(
            self.runtime_state.outbound_intents.list_pending_terminal_events,
            self.outbound_messaging,
        )
        self.persona_store = JsonPersonaStateStore(
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "beichen_persona.json",
            max_personality_characters=(prompt_config.max_personality_characters),
            max_work_mode_prompt_characters=(
                prompt_config.max_work_mode_prompt_characters
            ),
        )
        self.hub_settings.bind_appearance_persona_store(self.persona_store)
        if core_runtime is None:
            local_llama_kwargs: dict[str, Any] = {}
            if model_asset_root is not None:
                from core.llm_core.local_deploy.llama_cpp import LocalLlamaPaths

                local_llama_kwargs["local_llama_paths"] = LocalLlamaPaths(
                    resource_root=self.sovits_paths.resource_root,
                    model_asset_root=model_asset_root,
                )
            self.llm_core_runtime = LLMCoreRuntime(
                core_config_dir,
                sovits_paths=self.sovits_paths,
                channels_default_available=True,
                process_observer=self.runtime_evidence.record_core_observation,
                channel_permit_root=channel_permit_root,
                ocr_owner=self._prepare_ocr_owner(ocr_runtime_root, model_asset_root, channel_permit_root),
                **local_llama_kwargs,
            )
        else:
            self.llm_core_runtime = core_runtime
        self.search_channels = BeichenSearchChannels(
            self.project_root / "runtime_state" / "beichen_hub" / "search_channels.json",
            channel_permit_root=channel_permit_root,
        )
        self.model_role_settings = ModelRoleSettings(
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "native_frontend.json",
            self.available_model_routes,
        )
        legacy_primary = self.model_role_settings.runnable_binding("primary_chat")
        self.personality_model = PersonalityModelControlService(
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "personality_model.json",
            capacity_probe=_PersonalityCapacityProbe(self.available_model_routes),
            switch_barrier=_PersonalitySwitchBarrier(
                lambda: getattr(self, "runtime", None)
            ),
            route_provider=self.available_model_routes,
        )
        if (
            self.personality_model.snapshot().status
            == PersonalityModelReadStatus.MISSING
            and legacy_primary is not None
        ):
            migration = self.personality_model.switch_model(
                PersonalityModelBinding(
                    channel_id=str(legacy_primary["channel_id"]),
                    model_id=str(legacy_primary["model_id"]),
                ),
                expected_revision=0,
            )
            if migration.kind not in {
                SwitchOutcomeKind.ACTIVATED,
                SwitchOutcomeKind.UNCHANGED,
            }:
                raise RuntimeError(
                    "The legacy primary personality model could not be migrated: "
                    f"{migration.kind.value}."
                )
        self.model_role_settings.bind_personality_model(self.personality_model)
        self.model_role_status = ModelRoleStatus(self.model_role_settings)
        self.llm_gateway = LLMCoreGateway(
            hub_config=self.hub_config,
            core_runtime=self.llm_core_runtime,
            recorder=self.xingshi_graph.recorder,
        )
        from .historical_attachments import HistoricalAttachments

        self.historical_attachments = HistoricalAttachments(
            owner=history_original_owner, data_root=self.project_root, state_directory=Path(state_config.data_directory),
            artifacts_root=self.llm_core_runtime.artifacts.artifact_dir,
            repository=self.runtime_state.run_repository, outbox=self.runtime_state.response_outbox,
            native_history=native_conversation_history or (lambda: None),
            information_repository=self.runtime_state.information_control,
            channel_path=self.runtime_state.information_adapter.channel_path,
            read_meme=lambda attachment: self.meme_library.read_outgoing(attachment),
            chart_path=lambda attachment: self.data_chart_service.outgoing_path(attachment),
        )
        self.vision_caption_service = ImageCaptionService(
            role_settings=self.model_role_settings,
            gateway=self.llm_gateway,
            history_attachment_reader=self.historical_attachments.original_image,
        )
        self.speech = BeichenSpeechService(
            gateway=self.llm_gateway,
            runtime=self.llm_core_runtime,
            data_root=self.project_root,
            role_settings=self.model_role_settings,
            role_status=self.model_role_status,
            sovits_cpu_timeout_seconds=90.0,
        )
        self.schedule_service = ScheduleService(
            self.runtime_state.schedules,
            request_policy_provider=self.free_plan_request_policy,
            native_operator=native_host_command_operator,
            authority_revalidator=schedule_authority_revalidator,
            find_run=self.runtime_state.run_repository.get,
            original_information=self.information_control.project_journaled_root,
        )
        self.response_delivery = ResponseDeliveryService(
            self.runtime_state.response_outbox
        )
        self.information_control.bind_delivered_source(
            lambda: self.response_delivery.iter_terminal(batch_size=1_000)
        )
        def observe_response_delivery(result: Any) -> None:
            self.information_control.record_response_delivery_result(result)
            self.historical_attachments.remember_delivered(result)
            if result.response is None or result.terminal_at is None:
                return
            try:
                self.work_thread_host_control.request_goal_completion_release_if_ready(
                    result.response.run_id
                )
            except Exception:
                # Delivery has already reached a durable terminal state. A later
                # terminal event or startup replay may retry the staged release.
                pass

        self.response_delivery.bind_result_observer(observe_response_delivery)
        self.native_connector = NativeInteractionConnector()
        self.framework_channel = FrameworkChannelService(
            self, data_root=self.project_root,
            submit_connector_event=connector_ingress_submitter,
        )
        self.camera_connector = LocalCameraConnector()
        self.napcat_settings = NapCatSettingsStore(
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "napcat_qq_settings.json",
            route_provider=self.available_model_routes,
            speech_health_provider=self.speech.health,
        )
        try:
            napcat_settings = self.napcat_settings.load()
            self._napcat_settings_startup_error: dict[str, str] | None = None
        except NapCatSettingsCorruptError as exc:
            # QQ is an optional external channel. Preserve the damaged file for
            # explicit repair while keeping the native channel available.
            napcat_settings = NapCatQQSettings()
            self._napcat_settings_startup_error = {
                "code": exc.code,
                "reason": exc.reason,
            }
        self.napcat_connector = NapCatQQConnector(settings=napcat_settings)
        def meme_channel_enabled(event: Any) -> bool:
            if getattr(event.actor.kind, "value", event.actor.kind) == "service":
                return False
            adapter = event.source.adapter
            if adapter in {"native_frontend", "yichen_native", "yichen_framework"}:
                return self.framework_channel.settings.load().meme_enabled
            if adapter == "napcat.qq.main":
                return self.napcat_settings.load().reply.meme_enabled
            return False

        self.meme_library = MemeLibraryService(self.project_root, channel_enabled=meme_channel_enabled)
        self.napcat_connector.meme_asset_reader = self.meme_library.read_outgoing
        self.napcat_connector.meme_enabled = lambda: self.napcat_settings.load().reply.meme_enabled
        self.onebot_server = OneBotReverseWebSocketServer(
            connector=self.napcat_connector,
            settings_store=self.napcat_settings,
            retain_conversation_originals=history_original_owner is not None and connector_ingress_submitter is not None,
            ingress_repository=self.runtime_state.connector_ingress,
            claim_responses=lambda **kwargs: self.runtime.claim_responses(**kwargs),
            save_response_preparation=lambda response_id, **kwargs: self.runtime.save_response_preparation(response_id, **kwargs),
            speech_failure_feedback=lambda response, error_code: submit_speech_failure(self.runtime, response, error_code),
            automatic_speech_enabled=lambda response: (
                self.runtime.get_run_record(response.run_id).root_event.metadata.get("automatic_speech_disabled") is not True
            ),
            is_response_cancelled=lambda response: (
                self.runtime.get_run(response.run_id).status == HubRunStatus.CANCELLED
            ),
            ack_response=lambda response_id, **kwargs: self.runtime.ack_response(
                response_id,
                **kwargs,
            ),
            nack_response=lambda response_id, **kwargs: self.runtime.nack_response(
                response_id,
                **kwargs,
            ),
            mark_response_publication_started=(
                lambda response_id, **kwargs: self.response_delivery.mark_publication_started(
                    response_id,
                    **kwargs,
                )
            ),
            mark_response_publication_uncertain=(
                lambda response_id, **kwargs: self.response_delivery.mark_publication_uncertain(
                    response_id,
                    **kwargs,
                )
            ),
            claim_outbound=lambda **kwargs: self.outbound_messaging.claim(**kwargs),
            begin_outbound=lambda intent_id, **kwargs: self.outbound_messaging.begin_sending(
                intent_id,
                **kwargs,
            ),
            fail_outbound_before_send=lambda intent_id, **kwargs: (
                self.outbound_messaging.fail_before_sending(intent_id, **kwargs)
            ),
            settle_outbound=lambda intent_id, **kwargs: self.outbound_messaging.settle_sending(
                intent_id,
                **kwargs,
            ),
            recorder=self.xingshi_graph.recorder,
            connector_ingress_submitter=connector_ingress_submitter,
            capture_model_snapshot=(self._capture_run_models if isinstance(self.llm_core_runtime, LLMCoreRuntime)
                                    and self.llm_core_runtime.config_store.channels_default_available else None),
            list_waiting_runs=lambda: self.runtime.list_waiting_run_records(),
            inspect_run_responses=lambda run_id: self.runtime.inspect_run_responses(
                run_id
            ),
            artifact_dir=self.llm_core_runtime.artifacts.artifact_dir,
            artifact_max_inline_bytes=(
                self.llm_core_runtime.runtime_config.media.max_inline_bytes
            ),
            transcribe_audio=lambda path, channel_id, model_id, *, _model_snapshot=None: (
                self.speech.transcribe_file(
                    path,
                    channel_id=channel_id,
                    model_id=model_id,
                    **({"_model_snapshot": _model_snapshot} if _model_snapshot is not None else {}),
                )
            ),
            synthesize_text=lambda text, channel_id, model_id, voice, audio_format, *, _model_snapshot=None: (
                self._synthesize_speech_path(
                    text,
                    channel_id=channel_id,
                    model_id=model_id,
                    voice=voice,
                    audio_format=audio_format,
                    **({"_model_snapshot": _model_snapshot} if _model_snapshot is not None else {}),
                )
            ),
            synthesis_delivery_timeout=self.speech.synthesis_delivery_timeout_seconds,
        )
        self.connector_packages = ConnectorPackageRegistry(
            providers=(
                StaticConnectorPackageProvider(
                    "builtins",
                    (
                        self.native_connector.manifest(),
                        self.framework_channel.connector.manifest(),
                        self.camera_connector.manifest(),
                        self.napcat_connector.manifest(),
                    ),
                ),
            )
        )
        self.sequence_package_root = (
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "sequence_protocol_packages"
        )
        self.sequence_file_protocols = FileAbilityProtocolProvider(
            self.sequence_package_root,
            provider_id="runtime_packages",
        )
        self.sequence_standard_protocols = StandardProtocolFileProvider(
            Path(__file__).resolve().parent / "sequence_protocol",
            provider_id="standard_protocols",
        )
        self.sequence_runtime_protocols = RuntimeAbilityProtocolProvider(
            "runtime_candidates"
        )
        from .sequence_protocol.management import ProtocolCompositionAuthor
        from .sequence_protocol.guidance import StandardGuidanceProvider
        from .sequence_protocol.data_chart_design import data_chart_protocol_provider
        from .sequence_protocol.media_reading import media_reading_protocol_provider
        from .sequence_protocol.note_organizing import note_organizing_protocol_provider

        self.sequence_protocol_author = ProtocolCompositionAuthor(
            self.project_root / "runtime_state" / "beichen_hub" / "sequence_standard_author",
            disclosures=self.runtime_state.capability_disclosures,
        )
        self.sequence_protocols = AbilityProtocolRegistry(
            providers=(
                self.sequence_file_protocols,
                StandardGuidanceProvider(),
                data_chart_protocol_provider(),
                media_reading_protocol_provider(),
                note_organizing_protocol_provider(),
                self.sequence_protocol_author,
                self.sequence_runtime_protocols,
            )
        )
        self.sequence_protocol_author.registry = self.sequence_protocols
        self.sequence_runtime = ProtocolRuntime(
            registry=self.sequence_protocols,
            artifact_root=self.project_root / "artifacts",
            require_script_parent_operation=True,
            invocation_journal=SQLiteProtocolInvocationJournal(
                self.project_root
                / "runtime_state"
                / "beichen_hub"
                / "sequence_protocol_invocations.sqlite3"
            ),
            monitoring=SequenceProtocolMonitor(
                self.project_root
                / "runtime_state"
                / "beichen_hub"
                / "sequence_protocol_monitoring.sqlite3"
            ),
        )
        self.sequence_interface_store = ProtocolInterfaceFileStore(
            self.project_root
            / "runtime_state"
            / "beichen_hub"
            / "sequence_protocol_interfaces.json",
            provider_id="runtime_interfaces",
        )
        self.sequence_interfaces = ProtocolInterfaceRegistry(
            providers=(self.sequence_interface_store,)
        )
        self.sequence_interface_manager = ProtocolInterfaceManager(
            registry=self.sequence_interfaces,
            file_store=self.sequence_interface_store,
            protocol_provider=self.sequence_protocols,
        )
        self.sequence_package_builder = ProtocolPackageBuilder()
        self.sequence_package_store = ProtocolPackageStore(
            self.sequence_package_root,
            builder=self.sequence_package_builder,
        )
        self.task_boundary_pending = TaskBoundaryPendingRepository(self.project_root)
        from .capabilities.tool_package_author import ToolPackageAuthor
        self.tool_package_author = ToolPackageAuthor(
            self.project_root / "runtime_state" / "beichen_hub" / "tool_packages",
            package_store=self.sequence_protocol_author.store,
            disclosures=self.runtime_state.capability_disclosures,
            artifact_root=self.project_root / "artifacts" / "tool_packages",
        )
        self.project_bound_skills = None
        if project_skill_catalog is not None and project_skill_owner_person is not None:
            from .sequence_protocol.project_bound_skills import ProjectBoundSkills, ProjectSkillDisclosure

            self.project_bound_skills = ProjectBoundSkills(self.tool_package_author,
                lambda: self.sequence_resources_access, project_skill_catalog, project_skill_owner_person)
            scoped_disclosure = ProjectSkillDisclosure(self.project_bound_skills, scoped_disclosure)

        self.prompt_manager = PromptManager(
            meme_library=self.meme_library,
            config=prompting_config,
            content_adapter=CurrentContentAdapter(native_data_root=self.project_root,
                qq_document_root=self.llm_core_runtime.artifacts.artifact_dir),
            persona_store=self.persona_store,
            context_retriever=CompositeContextProvider(
                providers=(
                    SQLiteNotebookV3ContextProvider(
                        self.xingshi_graph.notebook_v3_repository,
                        timezone_provider=lambda: self.hub_settings.load_time_settings()[
                            "timezone"
                        ],
                        active_status_provider=active_status_provider,
                        availability_provider=self._xingshi_thread_ledger_available,
                    ),
                    *additional_context_providers,
                ),
                max_fragments=prompt_config.max_context_fragments,
                max_characters=prompt_config.max_context_characters,
            ),
            sequence_protocol_provider=self.sequence_protocols,
            snapshot_repository=self.runtime_evidence.prompt_snapshots,
            assistant_name_provider=lambda: self.hub_settings.load_legacy_appearance()[
                "ai_name"
            ],
            image_captioner=self.vision_caption_service.caption_user_message,
            disclosure_repository=self.runtime_state.capability_disclosures,
            receipt_prerequisite_provider=(
                self.thread_ledger_adapter.receipt_prerequisite_state
            ),
            recovery_state_provider=recovery_state_provider,
            scoped_disclosure=scoped_disclosure,
            task_boundary_repository=self.task_boundary_pending,
        )
        self.prompt_inspection = PromptInspectionService(
            self.runtime_evidence.prompt_snapshots
        )

        foundation = FoundationCapabilityProvider(
            self.persona_store,
            schedule_service=self.schedule_service,
            ability_protocol_service=self.sequence_protocols,
            ability_protocol_runtime=self.sequence_runtime,
            disclosure_repository=self.runtime_state.capability_disclosures,
            agent_task_service=self.runtime_state.agent_tasks,
            ability_protocol_author=self.sequence_protocol_author,
            scoped_disclosure=scoped_disclosure,
            tool_package_author=self.tool_package_author,
        )
        speech_capabilities = SpeechCapabilityProvider(self.speech)
        from .capabilities.approval_review import ToolApprovalReviews, ToolApprovalReviewProvider
        from .capabilities.engineering.directory_access import EngineeringDirectoryAccess
        self.tool_approval_reviews = ToolApprovalReviews()
        self.engineering_directory_access = EngineeringDirectoryAccess(tool_approval_authority)
        engineering = EngineeringCapabilityProvider(
            config=engineering_config,
            project_root=str(self.project_root),
            workspace_root=str(self.project_root),
            additional_roots=lambda: self.napcat_settings.load().media.file_allowed_roots,
            artifact_root=str(self.llm_core_runtime.artifacts.artifact_dir),
            directory_access=self.engineering_directory_access,
            native_command_runtime=(Path(resource_root) if resource_root is not None else None,
                tuple(Path(path) for path in (core_config_dir, channel_permit_root, model_asset_root) if path is not None)),
        )
        from .managed_child import ManagedChildService
        from .sequence_protocol.managed_script_owner import ManagedScriptOwner, ManagedScriptNodePort
        from .sequence_protocol.managed_protocol_owner import ManagedProtocolOwner, ManagedProtocolNodePort
        from .sequence_protocol.managed_skill_owner import ManagedSkillOwner, ManagedSkillNodePort
        from .sequence_protocol.skill_resources import SkillResourceProvider
        from .sequence_protocol.managed_mcp_owner import ManagedMcpOwner
        from .sequence_protocol.managed_mcp_server_runtime import ManagedMcpServerRuntime
        from .sequence_protocol.managed_mcp_node import ManagedMcpNodePort
        from .sequence_protocol.owner_authorization import CurrentNodeActionAuthorizer
        from .sequence_protocol.budget_port import BudgetedNodeOwnerPort
        from .capabilities.tool_package_contracts import ToolBinding, ToolBindingKind
        from .sequence_protocol.protocol_pin import ProtocolVersionPin

        self.capability_policy = BeichenAuthorizationCapabilityPolicy(
            effect_authorizer=capability_effect_authorizer,
            beichen_effect_authorizer=beichen_effect_authorizer,
            requester_revalidator=governance_requester_revalidator,
            scheduled_effect_policy=self.schedule_service.evaluate_scheduled_effect,
            recovery_state_provider=recovery_state_provider,
        )
        engineering.bind_resource_policy(self.capability_policy)
        self.sequence_action_authorizer = CurrentNodeActionAuthorizer(self.capability_policy)
        self.managed_child_service = ManagedChildService(
            repository=self.runtime_state.run_repository,
            runtime_provider=lambda: self.runtime,
            logical_work_threads=self.runtime_state.logical_work_threads,
            budget_controller=self.lifecycle_budget,
        )
        self.managed_script_owner = ManagedScriptOwner(
            runner=engineering.runner,
            workspace_root=self.project_root / "runtime_state" / "beichen_hub" / "managed_scripts",
        )
        self.managed_protocol_owner = ManagedProtocolOwner(registry=self.sequence_protocols, runtime=self.sequence_runtime)
        from core.shared.project_bound_skill_wire import bound_skill_package

        def current_project_skill_use(definition, context):
            if not bound_skill_package(definition.package_id):
                return True
            return self.project_bound_skills is not None and self.project_bound_skills.allow_managed_use(
                definition, context, self.managed_child_service)

        self.managed_skill_owner = ManagedSkillOwner(service=self.managed_child_service, runtime=self.sequence_runtime,
                                                     current_use=current_project_skill_use)
        self.managed_mcp_owner = ManagedMcpOwner(
            workspace_root=self.project_root / "runtime_state" / "beichen_hub" / "managed_mcp",
            monitoring=self.sequence_runtime.monitoring,
            authorizer=self.sequence_action_authorizer,
            server_runtime=ManagedMcpServerRuntime(runner=engineering.runner),
        )
        resolver = self.tool_package_author.binding_resolver
        resolver.script_owner, resolver.protocol_owner = self.managed_script_owner, self.managed_protocol_owner
        resolver.skill_owner, resolver.mcp_owner = self.managed_skill_owner, self.managed_mcp_owner

        from .sequence_protocol.material_execution import (
            SequenceMaterialCapabilityProvider, resolve_node_binding, node_contract as material_node_contract,
        )
        sequence_materials = SequenceMaterialCapabilityProvider(self.tool_package_author, self.sequence_action_authorizer)

        def owned_node_binding(request: Any) -> Any:
            return resolve_node_binding(self.tool_package_author, request.node, request.owner_context)

        def async_tool_contract(definition: Any, context: ToolExecutionContext) -> Any:
            return _managed_async_tool_contract(self.tool_package_author, self.managed_skill_owner,
                                               self.managed_protocol_owner, definition, context)

        def node_contract(protocol: Any, node: Any, context: ToolExecutionContext) -> Any:
            if node.node_type == ProtocolNodeType.TOOL:
                definition = next(item for item in context.catalog_snapshot.capabilities if item.capability_id == node.interface_ref.ref_id)
                contract = async_tool_contract(definition, context)
                return (contract.input_schema, contract.output_schema) if contract else (definition.input_schema, definition.output_schema)
            binding = ToolBinding.model_validate(node.metadata["owner_binding"])
            if binding.kind == ToolBindingKind.PROTOCOL:
                return self.managed_protocol_owner.node_contract(ProtocolVersionPin(
                    ref_id=binding.ref_id, version=binding.version, definition_hash=binding.definition_hash))
            return material_node_contract(self.tool_package_author, node, context)

        self.sequence_protocol_author.node_contract_resolver = node_contract
        self._sequence_async_tool_contract = async_tool_contract
        self._sequence_owned_node_binding = owned_node_binding
        from .sequence_protocol.package_service import SequencePackageService
        from .sequence_protocol.package_capabilities import SequencePackageCapabilityProvider
        from .sequence_protocol.package_script_materials import script_materials

        def package_interfaces(context: Any) -> Any:
            from .contracts import ProtocolInterfaceCard
            if context is None:
                mode = self.persona_store.resolve_work_mode("native-sequence")
                tools = self.capability_registry.snapshot(mode, ControlMode.PROJECT).capabilities
            else:
                receipts = self.runtime_state.capability_disclosures.list_eligible_definition_receipts(
                    run_id=context.run_id, logical_work_thread=context.logical_work_thread,
                    work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
                    catalog_generation=context.catalog_snapshot.generation, catalog_hash=context.catalog_snapshot.catalog_hash,
                )
                hashes = {item.target_id: item.definition_hash for item in receipts if item.target_kind.value == "tool"}
                tools = [item for item in context.catalog_snapshot.capabilities if hashes.get(item.capability_id) == item.definition_hash]
            return self.sequence_interfaces.snapshot(include_on_request=True,
                extra_interfaces=[ProtocolInterfaceCard.from_capability(item) for item in tools])

        self.sequence_packages = SequencePackageService(
            store=self.sequence_protocol_author.store, project_root=self.project_root,
            protocols=self.sequence_protocols, interfaces=self.sequence_interfaces,
            interface_catalog=package_interfaces,
            registered_candidate=self.sequence_protocol_author.registered_candidate,
            script_materials_provider=lambda protocol, ref_id, prefix: script_materials(
                self.sequence_runtime.trusted_script_manifest, protocol, ref_id, prefix),
            tool_package_author=self.tool_package_author,
        )
        self.sequence_protocol_author.material_capture_provider = self.sequence_packages.capture
        sequence_packages = SequencePackageCapabilityProvider(self.sequence_packages)
        diagnostics = DiagnosticsCapabilityProvider(
            prompt_inspection=self.prompt_inspection,
            trace_repository=self.runtime_evidence,
            system_event_access=self.runtime_evidence,
            health_provider=self.health,
            persona_store=self.persona_store,
            capability_reload=lambda: self.capability_registry.reload(),
            prompt_reload=self.prompt_manager.reload,
            disabled_capability_ids=frozenset(),
        )
        xingshi_capabilities = XingshiCapabilityProvider(
            self.xingshi_design_workspace,
            search_provider=self.search_channels.search,
            system_event_access=self.runtime_evidence,
            workspace_availability_provider=(
                lambda: self.xingshi_design_workspace.health().get("status")
                == "healthy"
            ),
        )
        notebook_v3_capabilities = NotebookV3CapabilityProvider(
            self.xingshi_graph.notebook_v3_repository,
            availability_provider=self._xingshi_thread_ledger_available,
        )
        outbound_capabilities = OutboundMessagingCapabilityProvider(
            self.outbound_messaging,
            qq_targets=lambda: self.napcat_settings.load().outbound_targets,
            qq_available=self._qq_outbound_available,
            additional_routes=self.framework_channel.outbound_routes,
        )
        from .capabilities.disclosure_directory import CapabilityDisclosureDirectory
        from .capabilities.disclosure_directory_provider import CapabilityDirectoryProvider
        from .capabilities.external_cli import ExternalCliProvider
        from .capabilities.notes import NoteCapabilityProvider
        from .capabilities.ocr import AttachmentOcrCapabilityProvider
        from .data_chart_toolkit import DataChartCapabilityProvider
        from .data_chart_toolkit.service import DataChartService
        from .multimedia_toolkit import MultimediaCapabilityProvider
        from .multimedia_toolkit.cache import MATERIAL_CACHE_PATH

        self.tool_disclosure_directory = CapabilityDisclosureDirectory(self.runtime_state.capability_directory)
        self.data_chart_service = DataChartService(self.llm_core_runtime.artifacts.artifact_dir)
        multimedia = MultimediaCapabilityProvider(
            self.project_root / MATERIAL_CACHE_PATH, engineering.resolver, self.speech.transcribe_file,
            transcribe_local_file=partial(self.speech.transcribe_file, _require_local=True),
            model_image_max_bytes=self.llm_core_runtime.artifacts.settings.max_inline_bytes,
        )
        self.multimedia_service = multimedia.service
        self.note_capabilities = NoteCapabilityProvider(
            engineering.resolver, engineering.resource_policy, historical_inputs=self.historical_attachments,
            page_cache=multimedia.service.cache,
            model_image_max_bytes=self.llm_core_runtime.artifacts.settings.max_inline_bytes,
            response_artifact_root=self.llm_core_runtime.artifacts.artifact_dir,
        )
        self.capability_registry = CapabilityRegistry(
            providers=(
                foundation,
                speech_capabilities,
                diagnostics,
                engineering,
                ToolApprovalReviewProvider(self.tool_approval_reviews),
                sequence_packages,
                sequence_materials,
                SkillResourceProvider(self.tool_package_author, self.managed_skill_owner),
                self.tool_package_author,
                CapabilityDirectoryProvider(self.tool_disclosure_directory),
                xingshi_capabilities,
                notebook_v3_capabilities,
                outbound_capabilities,
                MemeCapabilityProvider(self.meme_library),
                DataChartCapabilityProvider(self.llm_core_runtime.artifacts.artifact_dir, service=self.data_chart_service),
                self.historical_attachments,
                self.note_capabilities,
                ExternalCliProvider(self.official_cli_agents, self.llm_core_runtime.artifacts),
                AttachmentOcrCapabilityProvider(self.llm_core_runtime, self.llm_gateway,
                                                model_id=lambda: self.ocr_default_model_id()),
                multimedia,
                *additional_capability_providers,
            ),
            persona_store=self.persona_store,
            config=capabilities_config,
            disclosure_directory=self.tool_disclosure_directory,
        )
        self.prompt_manager.tool_navigation_provider = self.capability_registry
        self.tool_package_author.registry = self.capability_registry
        from .sequence_protocol.resources_access import SequenceResourcesAccess, ToolGroupObservation

        self.sequence_resources_access = SequenceResourcesAccess(self.runtime_state, self.tool_package_author,
            self.sequence_protocols, self.capability_registry,
            browser_manifest=sovits_resource_root / 'tool_packages/browser.service/manifest.json')
        from .sequence_protocol.workbench_edits import WorkbenchSequenceEdits
        self.workbench_sequence_edits = WorkbenchSequenceEdits(self.tool_package_author, self.sequence_resources_access,
            protocol_author=self.sequence_protocol_author)
        self.prompt_manager.sequence_resources_access = self.sequence_resources_access
        self.prompt_manager.sequence_monitoring = self.sequence_runtime.monitoring
        self.prompt_manager.sequence_core_admin_enabled = _CurrentBeichenScriptAuthorizer(
            beichen_effect_authorizer).authorize
        self.capability_executor = CapabilityExecutor(
            registry=self.capability_registry,
            recorder=self.xingshi_graph.recorder,
            config=capabilities_config,
            policy=self.capability_policy,
            repository=self.runtime_state.tool_executions,
            recovery_state_provider=recovery_state_provider,
            automatic_tool_approval=automatic_tool_approval,
            host_command_approval_authority=tool_approval_authority,
            native_host_command_operator=native_host_command_operator,
            terminal_software_authorizer=lambda: _CurrentBeichenScriptAuthorizer(
                beichen_effect_authorizer).authorize(frozenset({HardPermission.PROCESS_CONTROL.value})),
            approval_reviews=self.tool_approval_reviews,
            execution_outcome_observer=self.engineering_directory_access.observe_result,
            tool_group_observer=ToolGroupObservation(self.sequence_resources_access,
                self.sequence_runtime.monitoring, self.runtime_state.tool_executions),
            protocol_continuation_validator=self.sequence_runtime.validate_continuation,
        )
        resolver.executor = self.capability_executor
        self.sequence_runtime.install_node_owner_port(
            ProtocolNodeType.TOOL,
            BudgetedNodeOwnerPort(CapabilityExecutorNodePort(
                executor=self.capability_executor,
                context_factory=lambda request: request.owner_context,
                argument_resolver=_sequence_tool_arguments,
                async_contract_resolver=async_tool_contract,
                continuation_validator=self.sequence_runtime.validate_continuation,
            ), self.lifecycle_budget),
        )
        managed_script_port = ManagedScriptNodePort(
            self.managed_script_owner, binding_resolver=owned_node_binding,
            authorizer=self.sequence_action_authorizer,
            invocation_journal=self.sequence_runtime.invocation_journal,
            argument_resolver=_sequence_tool_arguments,
        )
        from .sequence_protocol.script_gateway import TrustedScriptOwnerPort
        static_script_port = TrustedScriptOwnerPort(
            manifest=self.sequence_runtime.trusted_script_manifest,
            invocation_journal=self.sequence_runtime.invocation_journal,
            require_parent_operation=True,
        )
        from .sequence_protocol.managed_script_selector import ManagedScriptSelector
        self.sequence_runtime.install_node_owner_port(ProtocolNodeType.SCRIPT,
            ManagedScriptSelector(BudgetedNodeOwnerPort(managed_script_port, self.lifecycle_budget), static_script_port))
        self.sequence_runtime.install_node_owner_port(ProtocolNodeType.MCP,
            BudgetedNodeOwnerPort(ManagedMcpNodePort(self.managed_mcp_owner,
                binding_resolver=owned_node_binding, authorizer=self.sequence_action_authorizer,
                invocation_journal=self.sequence_runtime.invocation_journal,
                argument_resolver=_sequence_tool_arguments), self.lifecycle_budget))
        self.sequence_runtime.install_node_owner_port(ProtocolNodeType.SKILL,
            BudgetedNodeOwnerPort(ManagedSkillNodePort(owner=self.managed_skill_owner,
                binding_resolver=owned_node_binding, argument_resolver=_sequence_tool_arguments), self.lifecycle_budget))
        self.sequence_runtime.install_node_owner_port(ProtocolNodeType.PROTOCOL,
            BudgetedNodeOwnerPort(ManagedProtocolNodePort(owner=self.managed_protocol_owner,
                argument_resolver=_sequence_tool_arguments), self.lifecycle_budget))
        self.agent_runner = AgentRunner(
            meme_library=self.meme_library,
            managed_skill_observer=self.managed_skill_owner,
            conversation_context=ConversationContext(
                self.runtime_state.information_control,
                self.response_delivery.inspect,
                native_history=native_conversation_history,
                find_native_run=self.runtime_state.run_repository.find_by_deduplication_key,
                inspect_run_responses=self.response_delivery.inspect_run,
                describe_attachments=self.historical_attachments.describe,
            ),
            browser_capture_upload_root=self.project_root / "uploads",
            browser_capture_model_max_bytes=self.llm_core_runtime.artifacts.settings.max_inline_bytes,
            history_attachment_reader=self.historical_attachments.original_image,
            prompt_manager=self.prompt_manager,
            gateway=self.llm_gateway,
            capability_executor=self.capability_executor,
            disclosure_repository=self.runtime_state.capability_disclosures,
            recorder=self.xingshi_graph.recorder,
            thought_recorder=self.information_control,
            config=resolved_agent_config,
            session_repository=self.runtime_state.agent_sessions,
            primary_route_provider=self._primary_personality_route,
            budget_controller=self.lifecycle_budget,
            model_invocation_timeout_seconds=(
                self.hub_config.llm_invocation_timeout_seconds
            ),
            default_tool_timeout_seconds=(
                capabilities_config.default_timeout_seconds
                if capabilities_config is not None
                else 30.0
            ),
            model_role_status=self.model_role_status,
            interaction_response_supported=lambda event: event.source.adapter
            in {
                self.native_connector.runtime_adapter,
                self.napcat_connector.connector_id,
            },
        )
        self.processor = CommandRoutingProcessor(
            delegate=self.agent_runner,
            prompt_manager=self.prompt_manager,
            prompt_inspection=self.prompt_inspection,
        )
        self.free_plan_script_port = FreePlanScriptPort(
            runner=CapabilityFreePlanScriptRunner(
                registry=self.capability_registry,
                executor=self.capability_executor,
                persona_store=self.persona_store,
            ),
            authorizer=_CurrentBeichenScriptAuthorizer(
                beichen_effect_authorizer
            ),
        )
        self.scheduler = ScheduleEventSource(
            self.runtime_state.schedules,
            config=scheduler_config,
            recorder=self.xingshi_graph.recorder,
            script_runner=self.free_plan_script_port,
            find_run_by_deduplication_key=self.runtime_state.run_repository.find_by_deduplication_key,
            registered_wakeup_is_current=self.schedule_service.registered_wakeup_is_current,
            registered_wakeup_ready=schedule_authority_ready,
        )
        self.llm_core_maintenance = LLMCoreHealthMaintenance(
            self.llm_gateway,
            config=maintenance_config,
            recorder=self.xingshi_graph.recorder,
        )
        self.system_event_journal_maintenance = SystemEventJournalMaintenance(
            self.runtime_evidence.system_event_journal,
            retention_hours=graph_config.system_event_retention_hours,
            cleanup_hour=graph_config.system_event_cleanup_hour,
            prompt_snapshots=self.runtime_evidence.prompt_snapshots,
            prompt_snapshot_retention_days=graph_config.prompt_snapshot_retention_days,
        )
        self.notebook_active_note_revision_maintenance = (
            NotebookActiveNoteRevisionMaintenance(
                self.xingshi_graph.notebook_v3_repository,
            )
        )
        self.module_health_maintenance = ModuleHealthMaintenance(
            self._module_health_targets,
            config=ModuleHealthMaintenanceConfig(),
            recorder=self.xingshi_graph.recorder,
        )

        def owner_agent_task_context(
            run_id: RunId,
        ) -> tuple[SessionContext, ExecutionContext | None]:
            root_event = self.runtime_state.run_repository.get(run_id).root_event
            return root_event.session, root_event.execution

        self.agent_task_maintenance = AgentTaskMaintenance(
            self.runtime_state.agent_tasks,
            recorder=self.xingshi_graph.recorder,
            owner_context_provider=owner_agent_task_context,
            owner_release_retry=(
                self.work_thread_host_control.request_goal_completion_release_if_ready
            ),
            deferred_release_retry=(
                self.runtime_state.logical_work_threads.retry_deferred_release_for_thread
            ),
        )
        # The unified automation module is a catalogue and monitor only.  The
        # registered callbacks below continue to point at each owner module's
        # existing executor; no second scheduler is created here.
        self.automation_registry = AutomationRegistry(
            alert_sink=self._submit_automation_failure_alert,
        )
        self._register_system_automation_tasks()
        self.scheduler.bind_result_observer(
            lambda success, result: self.observe_automation_result(
                "schedule_event_source",
                success=success,
                summary=result,
            )
        )
        self.llm_core_maintenance.bind_result_observer(
            lambda success, result: self.observe_automation_result(
                "llm_core_health_maintenance",
                success=success,
                summary=result,
            )
        )
        self.system_event_journal_maintenance.bind_result_observer(
            lambda success, result: self.observe_automation_result(
                "system_event_journal_maintenance",
                success=success,
                summary=result,
            )
        )
        self.notebook_active_note_revision_maintenance.bind_result_observer(
            lambda success, result: self.observe_automation_result(
                "notebook_active_note_revision_maintenance",
                success=success,
                summary=result,
            )
        )
        self.module_health_maintenance.bind_result_observer(
            lambda success, result: self.observe_automation_result(
                "module_health_maintenance",
                success=success,
                summary=result,
            )
        )
        self.agent_task_maintenance.bind_result_observer(
            lambda success, result: self.observe_automation_result(
                "agent_task_maintenance",
                success=success,
                summary=result,
            )
        )
        self._apply_automation_settings()

        def observe_terminal_run(run_id: str) -> None:
            self.managed_skill_owner.observe_original_terminal(run_id)
            try:
                self.agent_runner.session_repository.mark_cleanup_if_unleased(
                    run_id
                )
            finally:
                try:
                    self.runtime_state.logical_work_threads.park_after_terminal_run(
                        run_id
                    )
                    child_owner_run_ids = (
                        self.runtime_state.logical_work_threads
                        .settle_managed_child_run_if_terminal(run_id)
                    )
                    run_status = self.runtime_state.run_repository.get(
                        run_id
                    ).state.status
                    if run_status == HubRunStatus.COMPLETED:
                        self.work_thread_host_control.request_goal_completion_release_if_ready(
                            run_id
                        )
                    else:
                        self.runtime_state.logical_work_threads.retry_release_after_terminal_event(
                            run_id
                        )
                    for owner_run_id in child_owner_run_ids:
                        if owner_run_id != run_id:
                            owner_status = self.runtime_state.run_repository.get(
                                owner_run_id
                            ).state.status
                            if owner_status == HubRunStatus.COMPLETED:
                                self.work_thread_host_control.request_goal_completion_release_if_ready(
                                    owner_run_id
                                )
                            else:
                                self.runtime_state.logical_work_threads.retry_release_after_terminal_event(
                                    owner_run_id
                                )
                except Exception:
                    # The durable M01 outbox and M02 tombstone are replayed during
                    # startup. Terminal observation must never make Run completion fail.
                    pass
                finally:
                    if terminal_run_observer is not None:
                        terminal_run_observer(run_id)

        def observe_process_event(payload: dict[str, Any]) -> None:
            if payload.get("event") == "run.submission_failed":
                try:
                    self.runtime_evidence.record_operational_event(
                        name="run.submission_failed",
                        severity="error",
                        source_component="beichen.coordinator",
                        payload={key: payload[key] for key in (
                            "run_id", "event_id", "stage", "exception_type", "error_code",
                            "diagnostic_stack_fingerprint", "origin_module",
                            "origin_function", "origin_line",
                        ) if key in payload},
                    )
                except BaseException:
                    # A log failure must not block the existing observer.
                    pass
            if process_observer is not None:
                process_observer(payload)

        self.runtime = BeichenHubRuntime(
            processor=self.processor,
            config=self.hub_config,
            repository=self.runtime_state.run_repository,
            native_response_delivery_closer=self.runtime_state.close_native_conversation,
            formal_task_scheduling=self.runtime_state.formal_task_scheduling,
            capture_model_snapshot=(self._capture_run_models if isinstance(self.llm_core_runtime, LLMCoreRuntime)
                                    and self.llm_core_runtime.config_store.channels_default_available else None),
            components=(
                self.experience_journal,
                self.xingshi_graph,
                self.xingshi_design_workspace,
                _CognitionStateLifecycle(self.runtime_state, self.capability_registry.reload),
                self.information_control,
                self.response_delivery,
                self.capability_executor,
                self.sequence_interfaces,
                self.connector_packages,
            ),
            event_sources=(
                self.llm_core_maintenance,
                self.system_event_journal_maintenance,
                self.notebook_active_note_revision_maintenance,
                self.module_health_maintenance,
                self.agent_task_maintenance,
                self.outbound_recovery_events,
                self.onebot_server,
                self.scheduler,
            ),
            optional_component_names=frozenset(
                {
                    self.xingshi_graph.component_name,
                    self.xingshi_design_workspace.component_name,
                }
            ),
            optional_event_source_names=frozenset(
                {
                    self.llm_core_maintenance.component_name,
                    self.system_event_journal_maintenance.component_name,
                    self.notebook_active_note_revision_maintenance.component_name,
                    self.module_health_maintenance.component_name,
                    self.onebot_server.component_name,
                    self.scheduler.component_name,
                }
            ),
            logical_work_threads_available=self._xingshi_thread_ledger_available,
            event_source_names_requiring_logical_work_threads=frozenset(
                {
                    self.agent_task_maintenance.component_name,
                    self.outbound_recovery_events.component_name,
                    self.onebot_server.component_name,
                    self.scheduler.component_name,
                }
            ),
            degraded_ingress_predicate=self._minimal_cognition_ingress_allowed,
            recorder=self.xingshi_graph.recorder,
            response_delivery=self.response_delivery,
            terminal_run_observer=observe_terminal_run,
            process_observer=observe_process_event,
            live_body_observer=live_body_observer,
            personality_capacity_provider=self._primary_personality_capacity,
            information_control=self.information_control,
            logical_work_threads=self.runtime_state.logical_work_threads,
            information_adapter=self.runtime_state.information_adapter,
        )
        self.runtime.configure_admission_acknowledgements(admission_ack_for)
        self.runtime.configure_workbench_feedback_admission(
            self.runtime_state.agent_task_repository
        )
        self.outbound_messaging.bind_terminal_event_sink(self.runtime.submit_event)
        self.outbound_messaging.bind_live_projection(
            self.runtime.live_conversation.reserve_outbound,
            self.runtime.live_conversation.settle_outbound,
        )

    def _information_timezone_name(self) -> str:
        """Return the frozen workspace timezone used by legacy source-time parsing."""

        settings = self.hub_settings.load_time_settings()
        return str(
            settings.get("locked_timezone")
            or settings.get("timezone")
            or "Etc/UTC"
        )

    @property
    def bootstrap_effects_gate_enforced(self) -> bool:
        return self.runtime.bootstrap_effects_gate_enforced

    def xingshi_module2_read_view(
        self,
        dataset: str,
        *,
        limit: int = 100,
        cursor: str | None = None,
    ) -> dict[str, Any]:
        """Versioned Native read projection for the current Module 2 stores."""

        allowed = {
            "formal_memory",
            "formal_memory_dialogue",
            "system_log",
            "daily_events",
            "weekly_journals",
            "monthly_journals",
            "yearly_journals",
            "cognition",
            "temporary_knowledge",
            "social_relationships",
            "social_organizations",
            "notebook",
            "governance_votes",
            "schedule_status",
        }
        if dataset not in allowed:
            raise ValueError("xingshi.module2.dataset_invalid")
        if isinstance(limit, bool) or not isinstance(limit, int) or not 1 <= limit <= 500:
            raise ValueError("xingshi.module2.limit_invalid")
        if cursor not in (None, ""):
            raise ValueError("xingshi.module2.cursor_unsupported")
        schema_version = "xingshi.module2.native_read_view.v1"
        if dataset == "notebook":
            try:
                fields = self.xingshi_graph.notebook_v3_repository.read_active_notes()
            except Exception as exc:
                return {
                    "schema_version": schema_version,
                    "dataset": dataset,
                    "state": "unavailable",
                    "entries": [],
                    "next_cursor": None,
                    "metadata": {
                        "storage_backend": "sqlite_notebook_only",
                        "failure_code": "xingshi.notebook.unavailable",
                        "error_type": type(exc).__name__,
                    },
                }
            sections = {field.field_key: [] for field in fields}
            for field in fields:
                if field.content:
                    sections[field.field_key].append(field.to_dict())
            return {
                "schema_version": schema_version,
                "dataset": dataset,
                "state": "available",
                "entries": [field.to_dict() for field in fields][:limit],
                "next_cursor": None,
                "metadata": {
                    "storage_backend": "sqlite_notebook_only",
                    "notebook_sections": sections,
                    "field_count": len(fields),
                },
            }
        if dataset == "schedule_status":
            return {
                "schema_version": schema_version,
                "dataset": dataset,
                "state": "unavailable",
                "reason_code": "xingshi.organizer.schedule.desktop_host_required",
                "entries": [],
                "next_cursor": None,
                "metadata": {
                    "formal_health": self.xingshi_formal_health(),
                    "provider": "xingshi_organizer_schedule_status",
                },
            }
        return {
            "schema_version": schema_version,
            "dataset": dataset,
            "state": "unavailable",
            "entries": [],
            "next_cursor": None,
            "metadata": {
                "failure_code": "xingshi.module2.read_unavailable.v1",
            },
        }

    def bind_bootstrap_contracts(
        self,
        effects_gate: BootstrapEffectsGate,
        progress: BootstrapProgressSink,
    ) -> None:
        self.runtime_evidence.bind_bootstrap_progress(progress)
        self.xingshi_graph.bind_bootstrap_progress(progress)
        self.runtime_state.bind_bootstrap_progress(progress)
        self.runtime.bind_bootstrap_contracts(effects_gate, progress)
        self._bootstrap_progress = progress

    def grant_bootstrap_effects(self, receipt_sha256: str) -> None:
        self.runtime.grant_bootstrap_effects(receipt_sha256)

    def _xingshi_thread_ledger_available(self) -> bool:
        return self.xingshi_graph.notebook_available

    def _minimal_cognition_ingress_allowed(self, event: InboundEvent) -> bool:
        if is_trusted_xingshi_notice(event):
            return True
        recovery = active_self_repair_state(self._recovery_state_provider)
        if recovery is not None and trusted_self_repair_event(
            event, str(recovery["activation_id"])
        ):
            return True
        return (
            event.source.adapter == self.native_connector.runtime_adapter
            and event.source.module_id == self.native_connector.connector_id
        )

    def prepare_shared_services(self) -> None:
        """Open the single catalog and Sequence owners, not the Run lifecycle."""
        if self._shared_started:
            return
        try:
            self.runtime_state.prepare_storage()
            for component in (self.capability_registry, self.sequence_protocols, self.sequence_runtime):
                if self._bootstrap_progress is not None:
                    self._bootstrap_progress.advance("application.shared.starting", component=component.component_name)
                component.start()
                self._shared_started.append(component)
            if self._bootstrap_progress is not None:
                self._bootstrap_progress.advance("application.shared.prepared")
        except Exception:
            self._stop_shared_services()
            raise

    def start(self) -> None:
        self.prepare_shared_services()
        try:
            self.start_cognition()
        except Exception:
            self._stop_shared_services()
            raise

    def start_shared_model_executor(self) -> None:
        with self._shared_model_lock:
            if self.llm_gateway not in self._shared_started:
                ocr_owner = getattr(self.llm_core_runtime, "ocr_owner", None)
                if ocr_owner is not None and ocr_owner not in self._shared_started:
                    ocr_owner.start()
                    self._shared_started.append(ocr_owner)
                self.llm_gateway.start()
                self._shared_started.append(self.llm_gateway)

    def _prepare_ocr_owner(self, runtime_root, model_root, permit_root):
        if runtime_root is None or model_root is None or permit_root is None:
            return None
        from core.llm_core.ocr.furnace import FurnaceOcrOwner
        from core.llm_core.ocr.registry import WorkbenchOcrRegistry

        return FurnaceOcrOwner(WorkbenchOcrRegistry(
            self.sovits_paths.resource_root, ocr_runtime_root=runtime_root, model_asset_root=model_root,
            credential_root=self.project_root / "runtime_state" / "llm_core" / "ocr_model_credentials",
            use_host_worker=True,
        ))

    def ocr_channel_rows(self) -> tuple[dict, ...]:
        from core.llm_core.ocr.registry import registered_ocr_channel_rows, unavailable_ocr_catalog

        owner = getattr(self.llm_core_runtime, "ocr_owner", None)
        return (owner.channel_rows() if owner is not None else registered_ocr_channel_rows(
            unavailable_ocr_catalog("llm.workbench.ocr.worker_runtime_missing")["models"],
        ))

    def ocr_default_model_id(self) -> str:
        return self.hub_settings.load_ocr_default()

    def ocr_model_settings(self, model_id: str | None = None) -> dict[str, Any]:
        from .errors import HubRuntimeError

        rows = self.ocr_channel_rows()
        if model_id is not None and model_id != self.ocr_default_model_id():
            if not any(row["routable"] and any(model["model_id"] == model_id for model in row["channel"]["models"])
                       for row in rows):
                raise HubRuntimeError("hub.ocr.model_unavailable", "当前 OCR 模型不可用。")
            self.hub_settings.write_ocr_default(model_id)
        return {"default_model_id": self.ocr_default_model_id(), "ocr_channels": rows}

    def start_cognition(self, *, shared_effects_receipt: str | None = None) -> None:
        if not self._shared_started:
            raise RuntimeError("shared services must be prepared before cognition")
        self.start_shared_model_executor()
        evidence_started = False
        try:
            if self._bootstrap_progress is not None:
                self._bootstrap_progress.advance(
                    "application.evidence.starting",
                    component=self.runtime_evidence.component_name,
                )
            self.runtime_evidence.start()
            evidence_started = True
            if self._bootstrap_progress is not None:
                self._bootstrap_progress.advance(
                    "application.evidence.ready",
                    component=self.runtime_evidence.component_name,
                )
            self.runtime.start(shared_effects_receipt=shared_effects_receipt)
            if self.sequence_runtime.monitoring is not None:
                self.sequence_runtime.monitoring.reconcile_original()
            if self._bootstrap_progress is not None:
                self._bootstrap_progress.advance("application.prepared")
        except Exception as startup_error:
            if evidence_started:
                try:
                    self._stop_runtime_evidence()
                except Exception as cleanup_error:
                    from .errors import HUB_XINGSHI_TRACE_WRITE_FAILED, HubRuntimeError

                    if isinstance(cleanup_error, HubRuntimeError) and cleanup_error.code == HUB_XINGSHI_TRACE_WRITE_FAILED:
                        startup_error.add_note(cleanup_error.message)
                    else:
                        startup_error.add_note(f"Beichen evidence cleanup failed: {type(cleanup_error).__name__}")
            raise

    def _stop_runtime_evidence(self) -> None:
        # Do not close the database underneath an accepted writer, or wait
        # again on a writer whose bounded drain already failed.
        self.llm_gateway.close_beichen_evidence()
        self.runtime_evidence.stop()

    def stop(self) -> None:
        runtime_error: Exception | None = None
        try:
            self.sovits_importer.stop()
        except Exception as exc:
            runtime_error = exc
        try:
            self.runtime.stop()
        except Exception as exc:
            if runtime_error is None:
                runtime_error = exc
        try:
            self._stop_runtime_evidence()
        except Exception as exc:
            if runtime_error is None:
                runtime_error = exc
        try:
            self._stop_shared_services()
        except Exception as exc:
            if runtime_error is None:
                runtime_error = exc
        if runtime_error is not None:
            raise runtime_error

    def _stop_shared_services(self) -> None:
        error: Exception | None = None
        for component in reversed(self._shared_started):
            try:
                component.stop()
            except Exception as exc:
                if error is None:
                    error = exc
        self._shared_started.clear()
        try:
            self.runtime_state.stop()
        except Exception as exc:
            if error is None:
                error = exc
        if error is not None:
            raise error

    def health(self) -> dict[str, Any]:
        if not hasattr(self, "runtime"):
            return {"status": "initializing"}
        snapshot = self.runtime.health().model_dump(mode="json")
        component_health = dict(snapshot["component_health"])
        for component in (self.capability_registry, self.sequence_protocols, self.sequence_runtime, self.llm_gateway):
            try:
                component_health[component.component_name] = dict(component.health())
            except Exception as exc:
                component_health[component.component_name] = {"status": "failed", "error": type(exc).__name__}
        component_health[self.runtime_evidence.component_name] = dict(
            self.runtime_evidence.health()
        )
        context_health = getattr(self.prompt_manager.context_retriever, "health", None)
        if callable(context_health):
            try:
                component_health["prompt_context"] = dict(context_health())
            except Exception as exc:
                component_health["prompt_context"] = {
                    "status": "degraded",
                    "error": type(exc).__name__,
                    "fail_open_for_conversation": True,
                }
        snapshot["component_health"] = component_health
        optional_components = {
            self.xingshi_graph.component_name,
            self.xingshi_design_workspace.component_name,
            self.llm_core_maintenance.component_name,
            self.system_event_journal_maintenance.component_name,
            self.notebook_active_note_revision_maintenance.component_name,
            self.module_health_maintenance.component_name,
            self.agent_task_maintenance.component_name,
            self.onebot_server.component_name,
            self.scheduler.component_name,
            "prompt_context",
        }
        critical_statuses = [
            value.get("status")
            for name, value in component_health.items()
            if name not in optional_components
            if isinstance(value, dict)
        ]
        optional_statuses = [
            value.get("status")
            for name, value in component_health.items()
            if name in optional_components
            if isinstance(value, dict)
        ]
        snapshot["status"] = (
            "failed"
            if "failed" in critical_statuses
            else "degraded"
            if "degraded" in critical_statuses
            or "failed" in optional_statuses
            or "degraded" in optional_statuses
            else "healthy"
            if snapshot["accepting_events"]
            else snapshot["lifecycle_status"]
        )
        return snapshot

    def update_xingshi_formal_health(
        self,
        report: XingshiFormalHealthUpdate,
    ) -> dict[str, Any]:
        received_at_unix_ms = int(time.time() * 1_000)
        if report.observed_at_unix_ms > received_at_unix_ms + 30_000:
            raise ValueError("xingshi.formal.health_observed_in_future")
        with self._xingshi_formal_health_lock:
            previous = self._xingshi_formal_health_report
            if (
                previous is not None
                and report.observed_at_unix_ms < previous.observed_at_unix_ms
            ):
                raise ValueError("xingshi.formal.health_observation_regressed")
            if (
                previous is not None
                and report.observed_at_unix_ms == previous.observed_at_unix_ms
                and report != previous
            ):
                raise ValueError("xingshi.formal.health_observation_conflict")
            self._xingshi_formal_health_report = report
            self._xingshi_formal_health_received_at_unix_ms = received_at_unix_ms
        expires_at_unix_ms = report.observed_at_unix_ms + report.ttl_seconds * 1_000
        return {
            "schema_version": 1,
            "accepted": True,
            "reporter_id": report.reporter_id,
            "observed_at_unix_ms": report.observed_at_unix_ms,
            "received_at_unix_ms": received_at_unix_ms,
            "expires_at_unix_ms": expires_at_unix_ms,
            "health": self.xingshi_formal_health(now_unix_ms=received_at_unix_ms),
        }

    def xingshi_formal_health(
        self,
        *,
        now_unix_ms: int | None = None,
    ) -> dict[str, Any]:
        now = int(time.time() * 1_000) if now_unix_ms is None else int(now_unix_ms)
        with self._xingshi_formal_health_lock:
            report = self._xingshi_formal_health_report
            received_at_unix_ms = self._xingshi_formal_health_received_at_unix_ms
        if report is None:
            return _awaiting_xingshi_formal_health(expired=False)
        expires_at_unix_ms = report.observed_at_unix_ms + report.ttl_seconds * 1_000
        if now > expires_at_unix_ms:
            return _awaiting_xingshi_formal_health(
                expired=True,
                report=report,
                received_at_unix_ms=received_at_unix_ms,
                expires_at_unix_ms=expires_at_unix_ms,
            )

        readiness = (
            report.runtime_ready,
            report.worker_alive,
            report.scheduler_alive,
            report.postgres_ready,
            report.analysis_ready,
            report.backup_ready,
            report.analysis_tasks_ready,
        )
        statuses = (
            report.runtime_status,
            report.worker_status,
            report.scheduler_status,
            report.postgres_status,
            report.analysis_status,
        )
        all_ready = all(readiness) and all(status == "healthy" for status in statuses)
        status = (
            "failed" if "failed" in statuses else "healthy" if all_ready else "degraded"
        )
        return {
            "status": status,
            "runtime_ready": report.runtime_ready,
            "worker_alive": report.worker_alive,
            "scheduler_alive": report.scheduler_alive,
            "postgres_ready": report.postgres_ready,
            "analysis_ready": report.analysis_ready,
            "backup_ready": report.backup_ready,
            "analysis_tasks_ready": report.analysis_tasks_ready,
            "binding_status": ("ready" if all_ready else "desktop_reported_unready"),
            "completion_semantics": "formal_business_receipt",
            "message": report.message,
            "reporter_id": report.reporter_id,
            "observed_at_unix_ms": report.observed_at_unix_ms,
            "received_at_unix_ms": received_at_unix_ms,
            "expires_at_unix_ms": expires_at_unix_ms,
            "ttl_seconds": report.ttl_seconds,
            "stale": False,
            "component_status": {
                "runtime": report.runtime_status,
                "worker": report.worker_status,
                "scheduler": report.scheduler_status,
                "postgres": report.postgres_status,
                "analysis": report.analysis_status,
            },
        }

    def automation_payload(
        self, *, board: str | None = None, page: int = 1, page_size: int = 20
    ) -> dict[str, Any]:
        if board not in {None, "system", "free"}:
            raise ValueError("Unknown automation board.")
        page_size = min(100, max(1, page_size))
        system_tasks = self._system_automation_tasks()
        scheduled_total = self.schedule_service.count()
        total = len(system_tasks) if board == "system" else scheduled_total
        page = min(max(1, page), max(1, (total + page_size - 1) // page_size))
        offset = (page - 1) * page_size
        scheduled_tasks = (
            [] if board == "system" else self.schedule_service.list(limit=page_size, offset=offset)
        )
        latest_occurrences = self.schedule_service.latest_occurrences(
            [task.schedule_id for task in scheduled_tasks]
        )
        scheduled_rows = [
            self._scheduled_task_payload(task, latest_occurrences.get(task.schedule_id))
            for task in scheduled_tasks
        ]
        system_rows = [] if board == "free" else system_tasks[offset:offset + page_size]
        return {
            "system_tasks": system_rows,
            "scheduled_tasks": scheduled_rows,
            "items": system_rows if board == "system" else scheduled_rows,
            "board": board, "total": total, "page": page, "page_size": page_size,
            "system_total": len(system_tasks), "scheduled_total": scheduled_total,
            "module_health": self.module_health_maintenance.health(),
            "automation_registry": self.automation_registry.health(),
            "free_plan_request_policy": self.free_plan_request_policy(),
            "guide": {
                "trigger_types": [
                    "interval",
                    "once",
                    "calendar",
                    "daily_after_hour",
                    "daily",
                    "weekly",
                    "monthly",
                    "yearly",
                ],
                "notes": (
                    "系统任务由所属模块执行；自由计划由自动化模块登记、计时、"
                    "记录和集中管理。页面不提供自由计划创建表单。"
                ),
                "creation_prompt": self.free_plan_request_policy()["prompt"],
                "creation_notes": [
                    "只允许北辰通过正式计划工具创建自由计划。",
                    "创建任务和实际到期执行时分别使用北辰当时的权限。",
                    "当前工作内部的临时计时或脚本不登记为自由计划。",
                    "显式不存在的日期拒绝创建；循环日期只在真实存在的周期生成。",
                    "选择补做时必须保存本计划自己的补做说明。",
                ],
            },
        }

    def update_automation_task(self, payload: dict[str, Any]) -> dict[str, Any]:
        task_id = str(payload["task_id"])
        settings = self._validated_automation_settings(
            task_id,
            dict(payload.get("settings") or {}),
        )
        with self._automation_settings_lock:
            previous = self._load_automation_settings(strict=True)
            previous_effective = next(
                dict(task["editable_settings"])
                for task in self._system_automation_tasks()
                if task["task_id"] == task_id
            )
            self._write_automation_settings({**previous, task_id: settings})
            try:
                self._set_automation_task_config(task_id, settings, restart=True)
            except Exception as activation_error:
                try:
                    self._write_automation_settings(previous)
                    self._set_automation_task_config(task_id, previous_effective, restart=True)
                except Exception as rollback_error:
                    raise ValueError(
                        "Task settings activation and recovery failed; reload the runtime."
                    ) from rollback_error
                raise ValueError(
                    "Task settings were not activated; the previous settings were restored."
                ) from activation_error
            # A changed owner setting starts a new failure streak.  The
            # registry only tracks explicit owner results; it never polls.
            self.automation_registry.reset_failures(task_id)
            return {**self.automation_payload(), "applied": True}

    def observe_automation_result(
        self,
        task_id: str,
        *,
        success: bool,
        summary: Mapping[str, Any] | str | None = None,
    ) -> dict[str, Any]:
        """Record an owner-reported result for the central health projection."""

        previous_failures = (self.automation_registry.failures.snapshot(task_id)["consecutive_failures"]
                             if success else 0)
        result = self.automation_registry.observe_result(
            task_id,
            success=success,
            summary=summary,
        )
        # The scheduler already records actual dispatches separately. A
        # successful health tick must not create a support log row.
        if not success or previous_failures or task_id == "system_event_journal_maintenance":
            metadata = {"task_name": task_id,
                        "status": "succeeded" if success else "failed",
                        "consecutive_failures": result["consecutive_failures"]}
            if isinstance(summary, Mapping):
                metadata["error_code"] = summary.get("error_code") or summary.get("code")
                metadata["exception_type"] = summary.get("exception_type") or summary.get("error")
                if isinstance(summary.get("deleted_files"), list):
                    metadata["deleted_count"] = len(summary["deleted_files"])
            self.runtime_evidence.record_operational_event(
                name="automation.owner_result", severity="info" if success else "error",
                source_component="beichen.automation", payload=metadata,
            )
        return result

    def _submit_automation_failure_alert(
        self,
        payload: Mapping[str, Any],
    ) -> None:
        task_id = str(payload["task_id"])
        alert_id = f"autofail_{uuid4().hex}"
        alert_payload = {**dict(payload), "alert_id": alert_id}
        digest = hashlib.sha256(alert_id.encode("ascii")).hexdigest()[:32]
        event = InboundEvent(
            event_id=f"evt_{digest}",
            deduplication_key=f"automation-failure:{task_id}:{alert_id}",
            event_type=EventType.SYSTEM_EVENT,
            occurred_at=utc_now(),
            source=SourceContext(
                adapter="beichen_internal",
                instance_id=AUTOMATION_REGISTRY_INSTANCE,
                module_id=AUTOMATION_SOURCE_MODULE,
                external_event_id=alert_id,
                metadata={
                    "trusted_internal_event": True,
                    "beichen_automation_task": True,
                },
            ),
            actor=ActorReference(
                kind=ActorKind.SERVICE,
                external_id=AUTOMATION_REGISTRY_ACTOR,
                display_name="北辰自动化任务监控",
            ),
            session=SessionContext(
                session_id="automation:maintenance-alerts",
                scope=SessionScope.INTERNAL,
                thread_id=task_id,
            ),
            reply_target=None,
            execution=ExecutionContext(control_mode=ControlMode.FULL_SYSTEM),
            payload=SystemEventPayload(
                event_name=AUTOMATION_FAILURE_EVENT,
                content=[
                    TextContentPart(
                        text=(
                            f"系统自动化任务 {task_id} 已连续失败至少六次。"
                            "请按当前全部模块代码和现行架构进行检修；不得使用旧保护"
                            "逻辑覆盖新代码。这里只请求检查，不会自动执行另一套修复。"
                        )
                    )
                ],
                data=alert_payload,
            ),
            metadata={
                "trusted_internal_event": True,
                "beichen_automation_task": True,
                "automation_failure_alert": True,
                "task_id": task_id,
            },
        )
        result = self.runtime.submit_event(event)
        if getattr(result, "accepted", True) is False:
            raise RuntimeError("automation failure alert was not accepted")

    @staticmethod
    def _validated_automation_settings(
        task_id: str,
        settings: dict[str, Any],
    ) -> dict[str, Any]:
        schemas: dict[str, dict[str, tuple[str, float | None, float | None]]] = {
            "schedule_event_source": {
                "poll_seconds": ("number", 0.001, None),
                "due_batch_size": ("integer", 1, 1000),
            },
            "llm_core_health_maintenance": {
                "enabled": ("boolean", None, None),
                "heartbeat_interval_seconds": ("number", 0.001, None),
                "repair_recheck_seconds": ("number", 0.001, None),
            },
            "system_event_journal_maintenance": {
                "check_interval_seconds": ("number", 0.001, None),
            },
            "module_health_maintenance": {
                "enabled": ("boolean", None, None),
                "heartbeat_interval_seconds": ("number", 0.001, None),
                "repair_enabled": ("boolean", None, None),
            },
        }
        schema = schemas.get(task_id)
        if schema is None:
            raise ValueError("automation task has no configurable runtime executor")
        if set(settings) != set(schema):
            raise ValueError("automation settings do not match the task schema")
        normalized: dict[str, Any] = {}
        for key, (kind, minimum, maximum) in schema.items():
            value = settings[key]
            if kind == "boolean":
                if not isinstance(value, bool):
                    raise ValueError(f"automation setting {key} must be boolean")
                normalized[key] = value
                continue
            if isinstance(value, bool) or not isinstance(value, (int, float)):
                raise ValueError(f"automation setting {key} must be numeric")
            if kind == "integer" and (
                not isinstance(value, int) or isinstance(value, bool)
            ):
                raise ValueError(f"automation setting {key} must be an integer")
            if minimum is not None and value < minimum:
                raise ValueError(f"automation setting {key} is below its minimum")
            if maximum is not None and value > maximum:
                raise ValueError(f"automation setting {key} exceeds its maximum")
            normalized[key] = value
        return normalized

    def run_automation_task_once(self, task_id: str) -> dict[str, Any]:
        if task_id == "llm_core_health_maintenance":
            return self.llm_core_maintenance.run_once()
        if task_id == "system_event_journal_maintenance":
            return self.system_event_journal_maintenance.run_once()
        if task_id == "notebook_active_note_revision_maintenance":
            return self.notebook_active_note_revision_maintenance.run_once()
        if task_id == "module_health_maintenance":
            return self.module_health_maintenance.run_once()
        if task_id == "agent_task_maintenance":
            return self.agent_task_maintenance.run_once()
        raise ValueError(f"automation task cannot be run manually: {task_id}")

    def _register_system_automation_tasks(self) -> None:
        """Register owner-backed system tasks once at application startup."""

        registry = self.automation_registry
        registry.register(
            AutomationTaskRegistration(
                task_id="schedule_event_source",
                name_zh="持久计划任务调度器",
                name_en="Scheduled Plan Dispatcher",
                module_id="automation",
                module_name="自动化任务",
                trigger={
                    "trigger_type": "interval",
                    "interval_seconds": self.scheduler.config.poll_seconds,
                    "due_batch_size": self.scheduler.config.due_batch_size,
                },
                execution_mode=AutomationExecutionMode.SCRIPT,
                make_up=False,
                planner="系统预置 / 自动化任务",
                content="检查自动化模块所属的自由计划是否到期，并把到期工作交给既有执行路径。",
                goal="集中计时和记录自由计划，不接管其他模块的业务执行。",
                task_type="system_script",
                code_ref="core/beichen_hub/scheduling/scheduler.py::ScheduleEventSource",
                controls=("view", "edit_settings"),
                settings_provider=lambda: {
                    "poll_seconds": self.scheduler.config.poll_seconds,
                    "due_batch_size": self.scheduler.config.due_batch_size,
                },
                health_provider=lambda: self.scheduler.health(),
                order=10,
            )
        )
        registry.register(
            AutomationTaskRegistration(
                task_id="llm_core_health_maintenance",
                name_zh="星核熔炉心跳检测与修复",
                name_en="LLM Core Health Maintenance",
                module_id="lifecycle_maintenance",
                module_name="生命周期维护",
                trigger={
                    "trigger_type": "interval",
                    "interval_seconds": self.llm_core_maintenance.config.heartbeat_interval_seconds,
                    "repair_recheck_seconds": self.llm_core_maintenance.config.repair_recheck_seconds,
                },
                execution_mode=AutomationExecutionMode.SCRIPT,
                make_up=False,
                planner="系统预置 / 生命周期维护",
                content="检测星核熔炉健康状态，并沿既有心跳维护器执行复检与修复。",
                goal="维持模型核心可用，不把维护逻辑迁移到统一自动化模块。",
                task_type="maintenance_script",
                code_ref="core/beichen_hub/maintenance/llm_core.py::LLMCoreHealthMaintenance",
                controls=("view", "edit_settings", "run_once"),
                settings_provider=lambda: {
                    "enabled": self.llm_core_maintenance.config.enabled,
                    "heartbeat_interval_seconds": self.llm_core_maintenance.config.heartbeat_interval_seconds,
                    "repair_recheck_seconds": self.llm_core_maintenance.config.repair_recheck_seconds,
                },
                health_provider=lambda: self.llm_core_maintenance.health(),
                order=20,
            )
        )
        registry.register(
            AutomationTaskRegistration(
                task_id="system_event_journal_maintenance",
                name_zh="系统事件日志每日清理",
                name_en="System Event Journal Maintenance",
                module_id="lifecycle_maintenance",
                module_name="生命周期维护",
                trigger={
                    "trigger_type": "utc_day_change",
                    "retention_days": 7,
                    "retention_hours": 168,
                    "retention_writable": False,
                    "check_interval_seconds": self.system_event_journal_maintenance.check_interval_seconds,
                },
                execution_mode=AutomationExecutionMode.SCRIPT,
                make_up=False,
                planner="系统预置 / 生命周期维护",
                content="按系统事件日志自身的保留策略执行每日清理。",
                goal="控制系统日志体量，不改变日志内容和业务记录。",
                task_type="maintenance_script",
                code_ref="core/beichen_hub/maintenance/system_events.py::SystemEventJournalMaintenance",
                controls=("view", "edit_settings", "run_once"),
                settings_provider=lambda: {
                    "check_interval_seconds": self.system_event_journal_maintenance.check_interval_seconds,
                },
                health_provider=lambda: self.system_event_journal_maintenance.health(),
                order=30,
            )
        )
        registry.register(
            AutomationTaskRegistration(
                task_id="notebook_active_note_revision_maintenance",
                name_zh="主动笔记修订快照每日清理",
                name_en="Active Note Revision Snapshot Maintenance",
                module_id="xingshi_graph",
                module_name="星识云图",
                trigger={
                    "trigger_type": "daily_after_hour",
                    "cleanup_hour": (
                        self.notebook_active_note_revision_maintenance.cleanup_hour
                    ),
                    "check_interval_seconds": (
                        self.notebook_active_note_revision_maintenance.check_interval_seconds
                    ),
                    "startup_run": True,
                },
                execution_mode=AutomationExecutionMode.SCRIPT,
                make_up=False,
                planner="系统预置 / 星识云图",
                content=(
                    "清理超过七天的主动笔记修订快照；实际删除会写入 "
                    "Notebook 追加备份链。"
                ),
                goal="控制可编辑主动笔记的短期快照体量，不影响当前笔记或反思。",
                task_type="maintenance_script",
                code_ref=(
                    "core/beichen_hub/maintenance/notebook_active_note_revisions.py::"
                    "NotebookActiveNoteRevisionMaintenance"
                ),
                controls=("view", "run_once"),
                settings_provider=lambda: {
                    "retention_days": (
                        self.notebook_active_note_revision_maintenance.retention_days
                    ),
                    "cleanup_hour": (
                        self.notebook_active_note_revision_maintenance.cleanup_hour
                    ),
                    "check_interval_seconds": (
                        self.notebook_active_note_revision_maintenance.check_interval_seconds
                    ),
                },
                health_provider=lambda: self.notebook_active_note_revision_maintenance.health(),
                order=35,
            )
        )
        registry.register(
            AutomationTaskRegistration(
                task_id="module_health_maintenance",
                name_zh="北辰模块低频心跳巡检",
                name_en="Beichen Module Health Maintenance",
                module_id="lifecycle_maintenance",
                module_name="生命周期维护",
                trigger={
                    "trigger_type": "interval",
                    "interval_seconds": self.module_health_maintenance.config.heartbeat_interval_seconds,
                },
                execution_mode=AutomationExecutionMode.SCRIPT,
                make_up=False,
                planner="系统预置 / 生命周期维护",
                content="按既有模块健康维护器巡检北辰运行模块。",
                goal="发现运行模块异常并留下检修线索，不建立第二套修复器。",
                task_type="maintenance_script",
                code_ref="core/beichen_hub/maintenance/module_health.py::ModuleHealthMaintenance",
                controls=("view", "edit_settings", "run_once"),
                settings_provider=lambda: {
                    "enabled": self.module_health_maintenance.config.enabled,
                    "heartbeat_interval_seconds": self.module_health_maintenance.config.heartbeat_interval_seconds,
                    "repair_enabled": self.module_health_maintenance.config.repair_enabled,
                },
                health_provider=lambda: self.module_health_maintenance.health(),
                order=40,
            )
        )
        registry.register(
            AutomationTaskRegistration(
                task_id="agent_task_maintenance",
                name_zh="智能体任务等待维护",
                name_en="Agent Task Wait Maintenance",
                module_id="llm_workbench_delegation",
                module_name="智能体任务对接",
                trigger={
                    "trigger_type": "interval",
                    "interval_seconds": (
                        self.agent_task_maintenance.config.poll_interval_seconds
                    ),
                },
                execution_mode=AutomationExecutionMode.SCRIPT,
                make_up=False,
                planner="系统预置 / 智能体任务对接",
                content=(
                    "检查北辰本地等待任务是否超时，并沿既有标准信息入口重试"
                    "已保留的任务反馈。"
                ),
                goal=(
                    "维护北辰自己的等待与反馈，不查询、轮询或取消 Workbench"
                    "的真实任务。"
                ),
                task_type="maintenance_script",
                code_ref=(
                    "core/beichen_hub/agent_tasks/maintenance.py::"
                    "AgentTaskMaintenance"
                ),
                controls=("view", "run_once"),
                health_provider=lambda: self.agent_task_maintenance.health(),
                order=50,
            )
        )
        for index, item in enumerate(
            _normalize_xingshi_automation_tasks(
                [],
                formal_health=self.xingshi_formal_health(),
            ),
            start=100,
        ):
            formal_kind = str(item.get("formal_task_kind", ""))
            readiness_key: Literal["backup_ready", "analysis_tasks_ready"] = (
                "backup_ready"
                if formal_kind == "monthly_backup"
                else "analysis_tasks_ready"
            )

            def formal_health(
                *,
                kind: str = formal_kind,
                key: Literal["backup_ready", "analysis_tasks_ready"] = readiness_key,
            ) -> dict[str, Any]:
                projected = _project_xingshi_formal_task_health(
                    self.xingshi_formal_health(),
                    readiness_key=key,
                )
                projected["completion_semantics"] = "formal_business_receipt"
                projected["formal_task_kind"] = kind
                return projected

            registration = AutomationTaskRegistration.from_mapping(
                item,
                health_provider=formal_health,
            )
            registry.register(replace(registration, order=index))

    def _system_automation_tasks(self) -> list[dict[str, Any]]:
        return self.automation_registry.snapshot()

    def _qq_outbound_available(self) -> bool:
        try:
            connected_clients = self.onebot_server.health().get("connected_clients")
        except Exception:
            return False
        return (
            isinstance(connected_clients, int)
            and not isinstance(connected_clients, bool)
            and connected_clients > 0
        )

    @staticmethod
    def _scheduled_task_payload(
        task: Any,
        latest_occurrence: Any | None = None,
    ) -> dict[str, Any]:
        kind_value = getattr(task, "kind", None)
        kind = (
            kind_value.value
            if hasattr(kind_value, "value")
            else str(kind_value or "once")
        )
        next_fire = getattr(task, "next_fire_at", None)
        run_at = getattr(task, "run_at", None)
        title = str(getattr(task, "title", "") or "")
        name_zh = str(getattr(task, "name_zh", None) or title)
        name_en = str(
            getattr(task, "name_en", None)
            or getattr(task, "english_name", None)
            or getattr(task, "schedule_id", "")
        )
        raw_content = getattr(task, "content", "")
        if isinstance(raw_content, str):
            content = raw_content
        else:
            content = "\n".join(
                getattr(part, "text", "")
                for part in raw_content
                if getattr(part, "text", None)
            )
        execution_mode_value = getattr(task, "execution_mode", None)
        execution_mode = (
            execution_mode_value.value
            if hasattr(execution_mode_value, "value")
            else str(execution_mode_value or "non_automation_script")
        )
        execution_mode_label = (
            "自动化脚本"
            if execution_mode in {"automation_script", "script", "automated_script"}
            else "非自动化脚本"
        )
        make_up = bool(
            getattr(task, "make_up", getattr(task, "catch_up", False))
        )
        planner_value = getattr(task, "planner", None)
        planner_name_value = getattr(task, "planner_display_name", None)
        if isinstance(planner_value, Mapping):
            planner = dict(planner_value)
            planner_display = str(
                planner.get("display_name")
                or planner.get("name")
                or "北辰中枢"
            )
        else:
            planner_display = str(planner_name_value or planner_value or "北辰中枢")
            planner = {
                "kind": str(planner_value or "beichen"),
                "display_name": planner_display,
            }
        goal = str(getattr(task, "goal", None) or "")
        trigger = {
            "trigger_type": kind,
            "run_at": run_at.isoformat() if run_at else None,
            "interval_seconds": getattr(task, "interval_seconds", None),
        }
        configured_trigger = getattr(task, "trigger", None)
        if isinstance(configured_trigger, Mapping):
            trigger.update(dict(configured_trigger))
        calendar_rule = getattr(task, "calendar_rule", None)
        if calendar_rule is not None:
            if hasattr(calendar_rule, "model_dump"):
                trigger["calendar_rule"] = calendar_rule.model_dump(mode="json")
            elif isinstance(calendar_rule, Mapping):
                trigger["calendar_rule"] = dict(calendar_rule)
        ownership = getattr(task, "ownership", None)
        ownership_value = (
            ownership.value if hasattr(ownership, "value") else str(ownership or "")
        )
        is_free_plan = bool(
            getattr(
                task,
                "is_free_plan",
                getattr(task, "free_plan", ownership_value != "system"),
            )
        )
        last_result = None
        if latest_occurrence is not None:
            occurrence_status = getattr(latest_occurrence, "status", None)
            run_status = getattr(latest_occurrence, "run_status", None)
            raw_receipt = getattr(latest_occurrence, "receipt", None)
            receipt = (
                {
                    key: raw_receipt[key]
                    for key in (
                        "receipt_type",
                        "status",
                        "reason_code",
                        "capability_id",
                        "execution_id",
                        "tool_status",
                    )
                    if key in raw_receipt
                }
                if isinstance(raw_receipt, Mapping)
                else None
            )
            last_result = {
                "occurrence_key": latest_occurrence.occurrence_key,
                "scheduled_for": latest_occurrence.scheduled_for.isoformat(),
                "status": getattr(occurrence_status, "value", occurrence_status),
                "run_id": latest_occurrence.run_id,
                "run_status": getattr(run_status, "value", run_status),
                "summary": latest_occurrence.result_summary,
                "receipt": receipt,
                "updated_at": latest_occurrence.updated_at.isoformat(),
            }
        registered = getattr(task, "registered_authority", None)
        return {
            "schedule_id": task.schedule_id,
            "title": title,
            "name_zh": name_zh,
            "name_en": name_en,
            "task_name": {"zh": name_zh, "en": name_en},
            "kind": kind,
            "status": getattr(getattr(task, "status", None), "value", getattr(task, "status", "active")),
            "next_fire_at": next_fire.isoformat() if next_fire else None,
            "run_at": run_at.isoformat() if run_at else None,
            "interval_seconds": getattr(task, "interval_seconds", None),
            "last_run_id": getattr(task, "last_run_id", None),
            "pending_coalesced": bool(getattr(task, "pending_coalesced", False)),
            "completion_semantics": (
                "capability_receipt"
                if execution_mode == "automation_script"
                else "conversation_run"
            ),
            "business_receipt": (
                last_result.get("receipt") if last_result is not None else None
            ),
            "content": content,
            "goal": goal,
            "content_and_goal": {"content": content, "goal": goal},
            "module_id": "automation",
            "module_name": "自动化任务",
            "owner_module_id": "automation",
            "owner_module_name": "自动化任务",
            "execution_time": trigger,
            "trigger": trigger,
            "execution_mode": execution_mode,
            "execution_mode_label": execution_mode_label,
            "make_up": make_up,
            "make_up_label": "是" if make_up else "否",
            "catch_up": make_up,
            "planner": planner,
            "planner_display": planner_display,
            **({"registered_permissions": list(registered.permissions)} if registered is not None else {}),
            "is_free_plan": is_free_plan,
            "notify_beichen": bool(getattr(task, "notify_beichen", False)),
            "notification_prompt": getattr(task, "notification_prompt", None),
            "make_up_instructions": getattr(task, "make_up_instructions", None),
            "last_result": last_result,
            "controls": ["view", "disable", "delete"] if is_free_plan else ["view"],
        }

    def free_plan_request_policy(self) -> dict[str, Any]:
        """Describe existing social authority, never a separate local gate."""

        return {"prompt": FREE_PLAN_REQUEST_AUTHORITY_PROMPT}

    def disable_schedule(self, schedule_id: str) -> dict[str, Any]:
        """Stop a free plan through the existing schedule service."""

        self.schedule_service.cancel(str(schedule_id))
        return self.automation_payload()

    def delete_schedule(self, schedule_id: str) -> dict[str, Any]:
        """Delete a free plan through the existing schedule service."""

        self.schedule_service.delete(str(schedule_id))
        return self.automation_payload()

    def _module_health_targets(self) -> tuple[ModuleHealthTarget, ...]:
        return (
            ModuleHealthTarget(
                self.runtime_evidence.component_name,
                "模块一运行证据（完整追踪与36小时系统镜像）",
                self.runtime_evidence.health,
            ),
            ModuleHealthTarget(
                "xingshi_graph",
                "星识云图记录服务",
                self.xingshi_graph.health,
                optional=True,
            ),
            ModuleHealthTarget(
                "runtime_state",
                "北辰运行状态库",
                self.runtime_state.health,
            ),
            ModuleHealthTarget(
                "llm_gateway",
                "星核熔炉网关",
                self.llm_gateway.health,
            ),
            ModuleHealthTarget(
                "capability_registry",
                "能力注册表",
                self.capability_registry.health,
                lambda: {
                    "action": "capability_registry.reload",
                    "generation": self.capability_registry.reload(),
                },
            ),
            ModuleHealthTarget(
                "scheduler",
                "持久计划任务调度器",
                self.scheduler.health,
            ),
            ModuleHealthTarget(
                "response_delivery",
                "响应投递队列",
                self.response_delivery.health,
            ),
            ModuleHealthTarget(
                "onebot_reverse_websocket",
                "OneBot 反向 WebSocket",
                self.onebot_server.health,
                optional=True,
            ),
        )

    def _load_automation_settings(self, *, strict: bool = False) -> dict[str, Any]:
        with self._automation_settings_lock:
            try:
                value = json.loads(
                    self.automation_settings_path.read_text(encoding="utf-8")
                )
            except FileNotFoundError:
                return {}
            except (OSError, json.JSONDecodeError) as error:
                if strict:
                    raise ValueError("Existing task settings could not be read; no changes were saved.") from error
                return {}
            if isinstance(value, dict):
                return value
            if strict:
                raise ValueError("Existing task settings are invalid; no changes were saved.")
            return {}

    def _write_automation_settings(self, value: dict[str, Any]) -> None:
        with self._automation_settings_lock:
            self.automation_settings_path.parent.mkdir(
                parents=True,
                exist_ok=True,
            )
            temporary = self.automation_settings_path.with_name(
                f".{self.automation_settings_path.name}.{uuid4().hex}.tmp"
            )
            try:
                with temporary.open(
                    "x",
                    encoding="utf-8",
                    newline="\n",
                ) as file:
                    json.dump(value, file, ensure_ascii=False, indent=2)
                    file.write("\n")
                    file.flush()
                    os.fsync(file.fileno())
                os.replace(temporary, self.automation_settings_path)
            finally:
                temporary.unlink(missing_ok=True)

    def _apply_automation_settings(self) -> None:
        for task_id, settings in self._load_automation_settings().items():
            if isinstance(settings, dict):
                self._set_automation_task_config(task_id, settings, restart=False)

    def _set_automation_task_config(
        self,
        task_id: str,
        settings: dict[str, Any],
        *,
        restart: bool,
    ) -> None:
        if task_id == "schedule_event_source":
            updates: dict[str, Any] = {}
            if "poll_seconds" in settings:
                updates["poll_seconds"] = float(settings["poll_seconds"])
            if "due_batch_size" in settings:
                updates["due_batch_size"] = int(settings["due_batch_size"])
            if updates:
                self.scheduler.config = self.scheduler.config.__class__.model_validate(
                    {
                        **self.scheduler.config.model_dump(mode="json"),
                        **updates,
                    }
                )
                if restart:
                    self.scheduler.stop()
                    self.scheduler.start(
                        submit_event=self.runtime.submit_event,
                        get_run=self.runtime.get_run,
                    )
            return
        if task_id == "llm_core_health_maintenance":
            updates = {}
            if "enabled" in settings:
                updates["enabled"] = bool(settings["enabled"])
            if "heartbeat_interval_seconds" in settings:
                updates["heartbeat_interval_seconds"] = float(
                    settings["heartbeat_interval_seconds"]
                )
            if "repair_recheck_seconds" in settings:
                updates["repair_recheck_seconds"] = float(
                    settings["repair_recheck_seconds"]
                )
            if updates:
                self.llm_core_maintenance.config = (
                    self.llm_core_maintenance.config.__class__.model_validate(
                        {
                            **self.llm_core_maintenance.config.model_dump(mode="json"),
                            **updates,
                        }
                    )
                )
                if restart:
                    self._restart_event_source_if_enabled(
                        self.llm_core_maintenance,
                        bool(self.llm_core_maintenance.config.enabled),
                    )
            return
        if task_id == "system_event_journal_maintenance":
            # Legacy saved 36h/hour overrides cannot change the fixed UTC policy.
            self.system_event_journal_maintenance.cleanup_hour = 0
            self.system_event_journal_maintenance.retention_hours = 168
            if "check_interval_seconds" in settings:
                self.system_event_journal_maintenance.check_interval_seconds = float(
                    settings["check_interval_seconds"]
                )
            if restart:
                self.system_event_journal_maintenance.stop()
                self.system_event_journal_maintenance.start(
                    submit_event=self.runtime.submit_event,
                    get_run=self.runtime.get_run,
                )
            return
        if task_id == "module_health_maintenance":
            updates = {}
            if "enabled" in settings:
                updates["enabled"] = bool(settings["enabled"])
            if "heartbeat_interval_seconds" in settings:
                updates["heartbeat_interval_seconds"] = float(
                    settings["heartbeat_interval_seconds"]
                )
            if "repair_enabled" in settings:
                updates["repair_enabled"] = bool(settings["repair_enabled"])
            if updates:
                current = self.module_health_maintenance.config
                self.module_health_maintenance.config = ModuleHealthMaintenanceConfig(
                    enabled=bool(updates.get("enabled", current.enabled)),
                    heartbeat_interval_seconds=float(
                        updates.get(
                            "heartbeat_interval_seconds",
                            current.heartbeat_interval_seconds,
                        )
                    ),
                    repair_enabled=bool(
                        updates.get(
                            "repair_enabled",
                            current.repair_enabled,
                        )
                    ),
                )
                if restart:
                    self._restart_event_source_if_enabled(
                        self.module_health_maintenance,
                        bool(self.module_health_maintenance.config.enabled),
                    )
            return
        if task_id in {
            "xingshi.organizer.daily_event",
            "xingshi.organizer.daily_cognition_and_temporary_knowledge",
            "xingshi.organizer.daily_relationship_and_organization",
            "xingshi.organizer.weekly",
            "xingshi.organizer.monthly",
            "xingshi.organizer.yearly",
            "xingshi.organizer.monthly_backup",
        }:
            return
        raise ValueError(f"unknown automation task: {task_id}")

    def _restart_event_source_if_enabled(self, source: Any, enabled: bool) -> None:
        source.stop()
        if enabled:
            source.start(
                submit_event=self.runtime.submit_event,
                get_run=self.runtime.get_run,
            )

    def available_model_routes(
        self,
        channels_config: ChannelsConfig | None = None,
    ) -> list[dict[str, Any]]:
        from core.llm_core.bundled_local_channel import is_bundled_reviewer

        channels = channels_config or self.llm_core_runtime.config_store.load_channels()
        result: list[dict[str, Any]] = []
        for channel in channels.channels:
            credential_ready = self._llm_channel_credential_ready(channel)
            credential_source = (
                "direct_api_key"
                if channel.api_key
                else "legacy_environment"
                if channel.credential_ref
                else "none"
            )
            for model in channel.models:
                if is_bundled_reviewer(adapter=channel.adapter, channel_id=channel.channel_id,
                                       provider_id=channel.provider_id, model_id=model.model_id):
                    continue
                selectable = channel.enabled and credential_ready
                result.append(
                    {
                        "channel_id": channel.channel_id,
                        "provider_id": channel.provider_id,
                        "adapter": channel.adapter,
                        "channel_role": channel.channel_role,
                        "enabled": channel.enabled,
                        "max_concurrent": channel.max_concurrent,
                        "credential_ready": credential_ready,
                        "credential_source": credential_source,
                        "activatable": credential_ready,
                        "selectable": selectable,
                        "unavailable_reason": (
                            None
                            if selectable
                            else "credential_missing"
                            if not credential_ready
                            else "channel_disabled"
                        ),
                        "model_id": model.model_id,
                        "provider_model": model.provider_model,
                        "operations": sorted(item.value for item in model.operations),
                        "capabilities": sorted(model.capabilities),
                        "default_parameters": dict(model.default_parameters),
                    }
                )
        return result

    def _primary_personality_capacity(self) -> int:
        snapshot = self.personality_model.read()
        if (
            snapshot.status != PersonalityModelReadStatus.READY
            or snapshot.effective_capacity is None
        ):
            return 1
        return snapshot.effective_capacity

    def _primary_personality_route(self) -> dict[str, Any] | None:
        snapshot = self.personality_model.read()
        if (
            snapshot.status != PersonalityModelReadStatus.READY
            or snapshot.state is None
        ):
            return None
        state = snapshot.state
        return {
            "enabled": True,
            "channel_id": state.binding.channel_id,
            "model_id": state.binding.model_id,
            "personality_generation": state.generation,
            "configuration_revision": state.revision,
        }

    def _capture_run_models(self):
        from types import MappingProxyType

        from core.llm_core.chat_image_policy import ChatImagePolicy
        from .errors import HUB_RUNTIME_NOT_RUNNING, HubRuntimeError
        from .processor import RunModelSnapshot

        store = self.llm_core_runtime.config_store
        try:
            store.require_channel_publication()
            routes = self.llm_core_runtime.capture_routes()
            roles = self.model_role_settings.get(for_chat_images=True)
            primary = self._primary_personality_route()
            store.require_channel_publication()
            registered = store.load_registered_channels()
            if registered.catalog_revision != routes.revision:
                raise ConfigStoreError("channel publication changed during Run admission")
        except (ConfigStoreError, OSError, ValueError) as exc:
            raise HubRuntimeError(HUB_RUNTIME_NOT_RUNNING, "The model catalog changed during Run admission.",
                                  retryable=True) from exc
        role_primary = roles["roles"].get("primary_chat")
        identity = lambda row: (row["channel_id"], row["model_id"]) if row is not None else None
        if identity(role_primary) != identity(primary):
            raise HubRuntimeError(HUB_RUNTIME_NOT_RUNNING, "The personality route changed during Run admission.",
                                  retryable=True)
        vision = roles["roles"].get("vision")
        # Preserve the user's role selection even if the route is unavailable.
        # Only an off role permits sending original images to the primary model.
        vision_route = vision if ChatImagePolicy.from_role(vision).registered_in(roles["routes"]) else None
        stt, tts = (roles["roles"].get(key) for key in ("stt", "tts"))
        keys = {(*identity(row), operation) for row, operation in ((primary, Operation.CHAT),
                (vision_route, Operation.IMAGE_UNDERSTANDING), (stt, Operation.SPEECH_TO_TEXT), (tts, Operation.TEXT_TO_SPEECH))
                if row is not None and row.get("enabled", True)}
        chat_route = next((
            (channel, model)
            for channel in registered.channels
            for model in channel.models
            if (channel.channel_id, model.model_id) == identity(primary)
        ), None)
        # These Chat Completions adapters transmit intact earlier arguments and
        # their tool result IDs; don't assume other transports expose that source.
        carries_tool_transcript = chat_route is not None and (
            chat_route[0].adapter in {"deepseek", "glm", "qwen", "openai", "volcengine"}
            and chat_route[0].options.get("api_variant") == "openai_chat_completions"
        )
        return RunModelSnapshot(MappingProxyType(primary) if primary is not None else None,
                                MappingProxyType(vision) if vision is not None else None,
                                routes.restricting(keys), MappingProxyType(stt) if stt is not None else None,
                                MappingProxyType(tts) if tts is not None else None,
                                chat_output_limit=agent_route_output_limit(*chat_route) if chat_route is not None else None,
                                chat_carries_tool_transcript=carries_tool_transcript)

    def _synthesize_speech_path(
        self,
        text: str,
        *,
        channel_id: str,
        model_id: str,
        voice: str | None,
        audio_format: str,
        _model_snapshot=None,
    ) -> str:
        media = self.speech.synthesize(
            text,
            channel_id=channel_id,
            model_id=model_id,
            voice=voice,
            audio_format=audio_format,
            **({"_model_snapshot": _model_snapshot} if _model_snapshot is not None else {}),
        )
        source = next(
            (item for item in media.sources if item.kind == MediaSourceType.LOCAL_PATH),
            None,
        )
        if source is None:
            raise ValueError("speech.local_output_unavailable")
        return source.value

    def activate_chat_route(self, channel_id: str, model_id: str) -> bool:
        """Compatibility wrapper for the former single-chat activation API."""
        return self.activate_model_routes(
            [
                {
                    "channel_id": channel_id,
                    "model_id": model_id,
                    "operation": Operation.CHAT.value,
                    "role": "primary_chat",
                }
            ]
        )

    def activate_model_routes(self, requirements: list[dict[str, Any]]) -> bool:
        """Validate every requested route, then enable all channels in one reload."""
        store = self.llm_core_runtime.config_store
        with store.channel_mutation_scope():
            return self._activate_model_routes(requirements)

    def _activate_model_routes(self, requirements: list[dict[str, Any]]) -> bool:
        from core.llm_core.bundled_local_channel import is_bundled_reviewer

        store = self.llm_core_runtime.config_store
        previous = store.load_registered_channels()
        effective = store.available_channels(previous) if store.channels_default_available else previous
        channels = {channel.channel_id: channel for channel in effective.channels}
        enable_ids: set[str] = set()
        for requirement in requirements:
            channel_id = str(requirement.get("channel_id") or "").strip()
            model_id = str(requirement.get("model_id") or "").strip()
            try:
                operation = Operation(str(requirement.get("operation") or ""))
            except ValueError:
                raise ValueError("The selected model operation is invalid.") from None
            channel = channels.get(channel_id)
            if channel is None:
                raise ValueError("The selected channel does not exist.")
            model = next(
                (item for item in channel.models if item.model_id == model_id),
                None,
            )
            if model is None or operation not in model.operations:
                raise ValueError(
                    f"The selected model does not support {operation.value}."
                )
            if is_bundled_reviewer(adapter=channel.adapter, channel_id=channel_id,
                                   provider_id=channel.provider_id, model_id=model_id):
                raise ValueError("The bundled local model is reserved for approval review.")
            if not self._llm_channel_credential_ready(channel):
                raise ValueError("The selected channel API Key is not available.")
            if not channel.enabled:
                enable_ids.add(channel_id)
        if not enable_ids:
            return False
        try:
            store.enable_channels(enable_ids, expected_revision=previous.catalog_revision)
        except ConfigStoreError as exc:
            raise ValueError(str(exc)) from exc
        self._reload_llm_core_or_rollback(previous)
        return True

    def _reload_llm_core_or_rollback(
        self,
        previous: ChannelsConfig,
        *,
        staged_management_revision: int | None = None,
    ) -> dict[str, Any]:
        store = self.llm_core_runtime.config_store
        canonical = isinstance(store, ConfigStore)
        revision = store.load_registered_channels().catalog_revision if canonical else None
        if staged_management_revision is not None and staged_management_revision != revision:
            raise ChannelRuntimeActivationError("The staged channel catalog changed before activation.", restored=False)
        try:
            if canonical and store.channels_default_available:
                return self.llm_core_runtime.refresh_channel_catalog()
            return self.llm_core_runtime.reload_repair()
        except Exception as activation_error:
            try:
                if canonical:
                    store.replace_channels(
                        previous, expected_revision=revision,
                        restore_management_receipts=staged_management_revision is not None,
                    )
                else:
                    store.replace_channels(previous)
                try:
                    if canonical and store.channels_default_available:
                        self.llm_core_runtime.refresh_channel_catalog()
                    else:
                        self.llm_core_runtime.reload_repair()
                except LLMCoreInFlightError:
                    # Another maintenance caller may have activated the staged
                    # catalog before rollback acquired the Core lifecycle lock.
                    observed = self.llm_core_runtime.channels_config
                    restored = (store.available_channels(previous) if canonical and store.channels_default_available
                                else previous)
                    if (observed.channels != restored.channels if canonical else observed != restored):
                        raise
            except Exception as rollback_error:
                raise ChannelRuntimeActivationError(
                    "The channel update failed and runtime recovery also failed; "
                    "the prior catalog could not be confirmed active. Reload the runtime.", restored=False,
                ) from rollback_error
            if isinstance(activation_error, LLMCoreInFlightError):
                raise ChannelRuntimeActivationError(
                    "LLM requests are still in flight. The prior channel catalog is active.", restored=True,
                ) from activation_error
            raise ChannelRuntimeActivationError(
                "The LLM runtime rejected the channel update; the prior catalog was restored.", restored=True,
            ) from activation_error

    def llm_channel_management_payload(self) -> dict[str, Any]:
        channels = self.llm_core_runtime.config_store.load_channels()
        templates = self.llm_core_runtime.config_store.load_channel_templates()
        sovits_dependencies = self.sovits_dependency_settings.read()
        return {
            "channels": [
                self._llm_channel_payload(channel, sovits_dependencies=sovits_dependencies) for channel in channels.channels
            ],
            "operations": [operation.value for operation in Operation if operation is not Operation.OCR],
            "templates": [
                self._llm_channel_payload(template, sovits_dependencies=sovits_dependencies) for template in templates
            ],
            "ocr_channels": self.ocr_channel_rows(),
            "routes": self.available_model_routes(channels),
            "runtime": self.llm_core_runtime.health_snapshot(check_sovits_runtime=False),
            "sovits_dependencies": sovits_dependencies,
        }

    def _select_imported_sovits_voice(self, voice_id: str, channel_id: str) -> None:
        from .local_model_management import LocalModelManagementError

        channel = next((item for item in self.llm_core_runtime.config_store.load_channels().channels
                        if item.channel_id == channel_id), None)
        if channel is None or channel.adapter != "gpt_sovits_minimal":
            raise LocalModelManagementError("model.selection_unavailable", "The native speech channel no longer exists. The installed weights were retained.")
        payload = channel.model_dump(mode="json")
        payload["original_channel_id"] = channel.channel_id
        payload["options"] = {**channel.options, "voice": voice_id}
        self.save_llm_channel(payload)
        selected = next((item for item in self.llm_core_runtime.config_store.load_channels().channels
                         if item.channel_id == channel_id), None)
        if selected is None or selected.options.get("voice") != voice_id:
            raise LocalModelManagementError("model.selection_readback_failed", "The weights were installed, but channel selection could not be confirmed.")

    def save_llm_channel(self, payload: dict[str, Any]) -> dict[str, Any]:
        with self.llm_core_runtime.config_store.channel_mutation_scope():
            return self._save_llm_channel(payload)

    def _save_llm_channel(self, payload: dict[str, Any]) -> dict[str, Any]:
        channel_id = str(payload.get("channel_id") or "").strip()
        if not channel_id:
            raise ValueError("channel_id is required")
        if "original_channel_id" in payload:
            original_channel_id = str(payload.get("original_channel_id") or "").strip()
        else:
            # Backward-compatible upsert for callers created before the
            # explicit create/update distinction was added.
            original_channel_id = channel_id
        store = self.llm_core_runtime.config_store
        previous_config = store.load_registered_channels()
        existing = {channel.channel_id: channel for channel in previous_config.channels}
        preserved = existing.get(original_channel_id) if original_channel_id else None
        if not original_channel_id and channel_id in existing:
            raise ValueError(f"channel already exists: {channel_id}")
        if preserved is not None and channel_id != original_channel_id:
            raise ValueError("channel_id cannot be changed by update")
        submitted_api_key = str(payload.get("api_key") or "").strip()
        api_key = submitted_api_key or (preserved.api_key if preserved else "")
        # A newly pasted key becomes the authoritative credential. Existing
        # environment references remain readable until that channel is edited.
        credential_ref = (
            ""
            if submitted_api_key
            else (preserved.credential_ref if preserved is not None else "")
        )
        if "auth_kind" in payload:
            auth_kind = str(payload.get("auth_kind") or "none").strip()
        elif preserved is not None:
            auth_kind = preserved.auth_kind
        else:
            auth_kind = "bearer" if api_key or credential_ref else "none"
        channel_role = str(
            payload.get("channel_role")
            or (preserved.channel_role if preserved is not None else "chat")
        ).strip()
        try:
            channel = ChannelConfig(
                channel_id=channel_id,
                provider_id=str(payload.get("provider_id") or "").strip(),
                adapter=str(payload.get("adapter") or "").strip(),
                channel_role=channel_role,
                enabled=bool(payload.get("enabled", False)),
                activation_explicit=bool(preserved and preserved.activation_explicit),
                native_web_search_enabled=(preserved.native_web_search_enabled if preserved is not None else False),
                base_url=str(payload.get("base_url") or ""),
                auth_kind=auth_kind,
                api_key=api_key,
                credential_ref=credential_ref,
                max_concurrent=int(payload.get("max_concurrent") or 1),
                headers=self._string_dict(payload.get("headers")),
                models=[
                    self._llm_model_spec(item) for item in payload.get("models") or []
                ],
                options=dict(payload.get("options") or {}),
            )
        except ValidationError as exc:
            details = "; ".join(
                f"{'.'.join(str(part) for part in error['loc'])}: {error['msg']}"
                for error in exc.errors(include_url=False, include_input=False)
            )
            raise ValueError(f"渠道配置无效：{details}") from None
        try:
            if preserved is None:
                store.add_channel(channel, expected_revision=previous_config.catalog_revision)
            else:
                store.update_channel(channel.channel_id, channel, expected_revision=previous_config.catalog_revision)
        except ConfigStoreError as exc:
            raise ValueError(str(exc)) from exc
        repair = self._reload_llm_core_or_rollback(previous_config)
        if preserved is not None:
            previous_models = {model.model_id for model in preserved.models}
            current_models = {model.model_id for model in channel.models}
            self._clear_removed_llm_route_references(
                {
                    (channel.channel_id, model_id)
                    for model_id in previous_models - current_models
                }
            )
        result = self.llm_channel_management_payload()
        result["repair"] = repair
        return result

    def delete_llm_channel(self, channel_id: str) -> dict[str, Any]:
        with self.llm_core_runtime.config_store.channel_mutation_scope():
            return self._delete_llm_channel(channel_id)

    def _delete_llm_channel(self, channel_id: str) -> dict[str, Any]:
        store = self.llm_core_runtime.config_store
        previous_config = store.load_registered_channels()
        removed = next(
            (
                channel
                for channel in previous_config.channels
                if channel.channel_id == channel_id
            ),
            None,
        )
        try:
            store.delete_channel(channel_id, expected_revision=previous_config.catalog_revision)
        except ConfigStoreError as exc:
            raise ValueError(str(exc)) from exc
        repair = self._reload_llm_core_or_rollback(previous_config)
        if removed is not None:
            self._clear_removed_llm_route_references(
                {(channel_id, model.model_id) for model in removed.models}
            )
        result = self.llm_channel_management_payload()
        result["repair"] = repair
        return result

    def _clear_removed_llm_route_references(
        self,
        routes: set[tuple[str, str]],
    ) -> None:
        self.personality_model.read(
            routes=self.available_model_routes(self.llm_core_runtime.channels_config)
        )
        if not routes:
            return
        self.model_role_settings.clear_routes(routes)

    def _llm_channel_payload(self, channel: ChannelConfig, *, sovits_dependencies: dict[str, Any] | None = None) -> dict[str, Any]:
        data = channel.model_dump(mode="json")
        if channel.adapter == "gpt_sovits_minimal":
            from core.llm_core.local_deploy.sovits_contract import DISPLAY_NAME, scan_voices
            data["display_name"] = DISPLAY_NAME
            data["local_voice_catalog"] = scan_voices(self.sovits_paths)
            data["local_runtime_binary_modes"] = sovits_dependencies["modes"] if sovits_dependencies else None
        data.pop("api_key", None)
        data["api_key_present"] = bool(channel.api_key)
        data["credential_ref_present"] = bool(channel.credential_ref)
        data["credential_ready"] = self._llm_channel_credential_ready(channel)
        data["credential_source"] = (
            "direct_api_key"
            if channel.api_key
            else "legacy_environment"
            if channel.credential_ref
            else "none"
        )
        return data

    @staticmethod
    def _llm_channel_credential_ready(channel: ChannelConfig) -> bool:
        if channel.auth_kind == "none":
            return True
        if channel.api_key:
            return True
        scheme, separator, location = channel.credential_ref.partition(":")
        return (
            separator == ":"
            and scheme == "env"
            and bool(location)
            and bool(os.environ.get(location))
        )

    @staticmethod
    def _llm_model_spec(payload: Any) -> ModelSpec:
        if not isinstance(payload, dict):
            raise ValueError("model item must be an object")
        operations = {Operation(str(item)) for item in payload.get("operations") or []}
        capabilities = {
            str(item).strip()
            for item in payload.get("capabilities") or []
            if str(item).strip()
        }
        if Operation.CHAT in operations and not capabilities:
            capabilities.add("tool_calling")
        return ModelSpec(
            model_id=str(payload.get("model_id") or "").strip(),
            provider_model=str(payload.get("provider_model") or "").strip(),
            operations=operations,
            capabilities=capabilities,
            default_parameters=dict(payload.get("default_parameters") or {}),
        )

    @staticmethod
    def _string_dict(value: Any) -> dict[str, str]:
        if value is None:
            return {}
        if not isinstance(value, dict):
            raise ValueError("headers must be an object")
        return {str(key): str(item) for key, item in value.items()}

    def module01_runtime_settings(self) -> Module01RuntimeSettings:
        with self._module01_runtime_lock:
            return self._module01_runtime

    def update_module01_runtime_policy(
        self,
        *,
        expected_revision: int,
        agent_updates: Mapping[str, Any],
        responsibility_updates: Mapping[str, Any],
        conversation_debug_updates: Mapping[str, Any] | None = None,
        xingshi_debug_updates: Mapping[str, Any] | None = None,
    ) -> Module01RuntimeSettings:
        with self._module01_runtime_lock:
            updated = self.hub_settings.update_module01_runtime(
                expected_revision=expected_revision,
                agent_updates=agent_updates,
                responsibility_updates=responsibility_updates,
                conversation_debug_updates=conversation_debug_updates,
                xingshi_debug_updates=xingshi_debug_updates,
                agent_base=self._module01_agent_base,
                responsibility_base=self._module01_responsibility_base,
            )
            if updated.agent != self._module01_runtime.agent:
                self.agent_runner.config = updated.agent
            if updated.responsibility != self._module01_runtime.responsibility:
                self.runtime_state.replace_responsibility_config(
                    updated.responsibility
                )
            self._module01_runtime = updated
            self.runtime_evidence.set_debug_enabled(updated.xingshi_debug.details_enabled)
            return updated

    def xingshi_debug_channel_settings(self) -> dict[str, Any]:
        with self._module01_runtime_lock:
            current = self._module01_runtime
            return {"schema_version": 1, "settings_revision": current.revision,
                    "details_enabled": self.runtime_evidence.debug_enabled}

    def xingshi_debug_sync_state(self) -> dict[str, Any]:
        with self._module01_runtime_lock:
            applied = self._xingshi_debug_host_applied_revision
            with self._xingshi_formal_health_lock:
                report = self._xingshi_formal_health_report
                received = self._xingshi_formal_health_received_at_unix_ms
            connected = (self._xingshi_debug_host_seen and report is not None and received is not None
                and report.worker_alive
                and report.observed_at_unix_ms == self._xingshi_debug_host_ack_observed_at_unix_ms
                and int(time.time() * 1000) < report.observed_at_unix_ms + report.ttl_seconds * 1000)
            status = "not_connected" if not connected else (
                "synced" if applied == self._module01_runtime.revision else "waiting")
            return {"host_applied_revision": applied, "host_sync": status,
                    "host_drop_counts": dict(self._xingshi_debug_drop_counts)}

    def process_xingshi_debug_channel(self, channel: Any) -> dict[str, Any]:
        with self._module01_runtime_lock:
            def drop(reason: str) -> None:
                self._xingshi_debug_drop_counts[reason] = self._xingshi_debug_drop_counts.get(reason, 0) + 1

            try:
                if type(channel) is not dict or set(channel) != {"schema_version", "applied_revision", "events"}:
                    raise ValueError("invalid debug channel envelope")
                if type(channel["schema_version"]) is not int or channel["schema_version"] != 1:
                    raise ValueError("invalid debug channel schema")
                applied = channel["applied_revision"]
                if applied is not None and (type(applied) is not int or applied < 0 or applied > self._module01_runtime.revision):
                    raise ValueError("invalid debug applied revision")
                events = channel["events"]
                if type(events) is not list or len(events) > 32:
                    raise ValueError("invalid debug batch")
                enabled = self.runtime_evidence.debug_enabled
                current_revision = self._module01_runtime.revision
                if events and (not enabled or applied != current_revision):
                    drop("disabled_batch" if not enabled else "stale_batch")
                    # Do not evaluate discarded bodies or claim they prove application.
                    return self.xingshi_debug_channel_settings()
                normalized = self._validated_xingshi_host_debug_events(events, applied)
                self._xingshi_debug_host_seen = True
                self._xingshi_debug_host_applied_revision = applied
                with self._xingshi_formal_health_lock:
                    report = self._xingshi_formal_health_report
                    self._xingshi_debug_host_ack_observed_at_unix_ms = report.observed_at_unix_ms if report is not None else None
                for event in normalized:
                    if not self.runtime_evidence.record_debug_event(name="xingshi.host.stage",
                            source_component="xingshi_formal_host", payload=event):
                        drop("queue_rejected")
            except (ValueError, TypeError, UnicodeError):
                drop("malformed_batch")
            except Exception:
                drop("debug_processing_failed")
            return self.xingshi_debug_channel_settings()

    @staticmethod
    def _validated_xingshi_host_debug_events(events: list, applied: int | None) -> list[dict[str, Any]]:
        flags = {"sources_exhausted", "finish_sealed", "business_committed", "ledger_cleanup"}
        numbers = {"elapsed_ms", "duration_ms", "input_bytes", "output_bytes", "count", "attempt",
            "sequence", "generation", "revision", "queue_depth", "row_count", "changed_count",
            "result_count", "source_count"}
        batch_bytes = len(json.dumps({"schema_version": 1, "applied_revision": applied, "events": []},
            separators=(",", ":")).encode("utf-8")) + max(0, len(events) - 1)
        normalized = []
        for event in events:
            if type(event) is not dict or len(event) > len(_DEBUG_METADATA_KEYS) + 1:
                raise ValueError("invalid debug event")
            if set(event) - (_DEBUG_METADATA_KEYS | {"detail"}) or "stage" not in event:
                raise ValueError("unsupported debug event fields")
            metadata = {}
            for key, value in event.items():
                target = "reason_code" if key == "detail" else key
                if target in metadata:
                    raise ValueError("conflicting reason codes")
                if value is not None:
                    if target in flags:
                        if type(value) is not bool:
                            raise ValueError("invalid debug flag")
                    elif target in numbers:
                        if type(value) not in {int, float} or not math.isfinite(value) or value < 0:
                            raise ValueError("invalid debug counter")
                    elif type(value) is not str or re.fullmatch(r"[a-zA-Z0-9_.:-]{1,128}", value) is None:
                        raise ValueError("debug metadata must be an identifier, not text")
                if target == "stage" and value is None:
                    raise ValueError("debug stage is required")
                metadata[target] = value
            event_bytes = len(json.dumps(event, separators=(",", ":")).encode("utf-8"))
            batch_bytes += event_bytes
            if event_bytes > 2048 or batch_bytes > 64 * 1024:
                raise ValueError("debug batch exceeds its budget")
            metadata["revision"] = applied
            normalized.append(metadata)
        return normalized

    def create_native_frontend(
        self,
        *,
        host: str = "127.0.0.1",
        port: int = 8765,
        access_token: str | None = None,
        embedded: bool = False,
        event_submitter: Callable[[Any], Any] | None = None,
    ):
        from .native_frontend import NativePseudoFrontend

        return NativePseudoFrontend(
            self,
            host=host,
            port=port,
            access_token=access_token,
            embedded=embedded,
            event_submitter=event_submitter,
        )
