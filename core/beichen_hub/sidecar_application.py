from __future__ import annotations

import base64
import hashlib
import json
import os
import re
import secrets
import shutil
import sqlite3
import stat
import threading
import time
from collections.abc import Callable
from contextlib import suppress
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import TYPE_CHECKING, Any, Literal
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

from pydantic import BaseModel, ConfigDict, Field, ValidationError, field_validator

from core.browser_security.local_document import LocalDocumentError, presentation_status
from core.llm_core import (
    ArtifactPolicy,
    ConfigStore,
    LLMRequest,
    MediaAsset,
    MediaSourceType,
    Operation,
)
from core.llm_core.channel_registry import ChannelRegistryError, channel_safety_projection, system_managed_channel
from core.llm_core.contracts import (
    ChannelConfig,
    ChannelsConfig,
    DebugConfig,
    NO_AUTH_ONLY_ADAPTERS,
    RejectedChannelRecord,
)
from core.resource_knowledge.tasks import CONVERSATION_STORE_OPERATIONS, KnowledgeError, knowledge_event_kind
from core.resource_knowledge.workspace import (
    FRAMEWORK_READS as KNOWLEDGE_FRAMEWORK_READS,
    OPERATIONS as KNOWLEDGE_OPERATIONS,
    KnowledgeWorkspaceOwner,
)

from core.beichen_hub.application import (
    BeichenApplication,
    XingshiFormalHealthUpdate,
)
from core.beichen_hub.automation_event_policy import is_trusted_automation_system_event
from core.beichen_hub.autonomous_tool_admission import (
    AUTONOMOUS_TOOL_CHECK_OPERATION,
    AUTONOMOUS_TOOL_EXECUTE_OPERATION,
    AUTONOMOUS_TOOL_TIMEOUT_SECONDS,
    AutonomousToolAdmissions,
    is_autonomous_tool_callback,
)
from core.beichen_hub.note_input import NATIVE_NOTE_RANGE_BYTES, NATIVE_NOTE_SIGNATURE
from core.beichen_hub.channel_management import CHANNEL_MANAGEMENT_OPERATIONS, BeichenChannelManagement
from core.beichen_hub.channel_mutations import BeichenChannelMutations
from core.beichen_hub.capture_evidence import (
    VISION_CAPTURE_MODE_METADATA,
    VISION_CAPTURE_MODES,
    VISION_OBSERVER_SCOPE_KEY,
    trusted_desktop_capture_scope,
)
from core.beichen_hub.vision_observer import (
    VISION_OBSERVER_SCOPE_INVALID, VISION_OBSERVER_SURFACE_ID, vision_observer_event_scope, vision_observer_requested,
)
from core.beichen_hub.bounded_call import BoundedBlockingCall, BlockingCallBusy
from core.beichen_hub.speech_delivery import is_speech_delivery_feedback, submit_speech_failure
from core.beichen_hub.agent_tasks.workbench_delivery import (
    WorkbenchFeedbackDelivery,
    deliver_workbench_feedback,
    has_pending_workbench_feedback,
)
from core.beichen_hub.settings_projection import (
    read_prompt_projection,
    read_desktop_work_mode,
    switch_desktop_work_mode,
)
from core.beichen_hub.bootstrap_contracts import (
    BootstrapEffectsGate,
    BootstrapProgressSink,
)
from core.beichen_hub.capabilities import YichenGatewayCapabilityProvider
from core.beichen_hub.tool_failure_diagnostics import filter_failure_metadata
from core.beichen_hub.system_event_vocabulary import PUBLIC_METADATA_VALUES
from core.beichen_hub.xingshi_migration.capabilities import XingshiMigrationCapabilityProvider
from core.beichen_hub.xingshi_migration.disclosure import MigrationScopedDisclosure
from core.beichen_hub.xingshi_migration.request import MIGRATION_REQUEST_OPERATION
from core.beichen_hub.xingshi_migration.native_target import TARGET_OPERATION, NativeMigrationTarget
from core.beichen_hub.xingshi_migration.service import MigrationTaskService
from core.beichen_hub.xingshi_migration.source import (
    LIBRARY_CAPTURE_OPERATION, LIBRARY_STATUS_OPERATION, NativeLibraryCaptures, capture_owned_json,
)
from core.beichen_hub.formal_task_scheduling import FormalTaskReference
from core.beichen_hub.browser_lifecycle_diagnostics import (
    browser_lifecycle_projection,
)
from core.beichen_hub.business_mutation_diagnostics import journal_mutation_projection
from core.beichen_hub.conversation_budget_diagnostics import conversation_budget_projection
from core.beichen_hub.connectors.napcat import NAPCAT_CONNECTOR_ID
from core.beichen_hub.conversation_citations import (
    confirmed_native_text, native_final_text_block, prove_native_public_citations,
)
from core.beichen_hub.conversation_context import conversation_source_event
from core.beichen_hub.conversation_history import (
    ConversationHistoryStore,
    ConversationHistoryStoreError,
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
    history_attachment,
    history_progress,
)
from core.beichen_hub.conversation_debug import (
    COT_MESSAGE_MAX_BYTES,
    COT_PAGE_MAX_BYTES,
    COT_TRACE_LIMIT,
    cot_debug_enabled,
    project_reasoning_records,
    supplement_history_message,
)
from core.beichen_hub.contracts import (
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    HubResponseKind,
    HubResponse,
    InboundEvent,
    HubRunPhase,
    HubRunState,
    HubRunStatus,
    EventType,
    InteractionDecision,
    InteractionInputModality,
    InteractionKind,
    LogicalWorkThreadRef,
    LogicalWorkThreadStatus,
    ModelFailureDiagnostic,
    OutboundIntent,
    OutputDeliveryModality,
    ResponseErrorItem,
    ResponseDeliveryStatus,
    ResponseTextItem,
    ResponseFormalTaskTerminalItem,
    SubmissionResult,
    SystemEventPayload,
    TextContentPart,
    TraceCategory,
    new_attachment_id,
    new_run_id,
)
from core.beichen_hub.outbound import DesktopOutboundPrePublicationError
from core.beichen_hub.errors import (
    HUB_AGENT_ACTIVE_TIME_EXCEEDED,
    HUB_AGENT_MODEL_FAILED,
    HUB_AGENT_MODEL_BUDGET_EXCEEDED,
    HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
    HUB_AGENT_PROTOCOL_INVALID,
    HUB_AGENT_TOOL_BUDGET_EXCEEDED,
    HUB_AGENT_TOOL_FAILURE_LIMIT,
    HUB_AGENT_TOOL_LOOP_STALLED,
    HUB_AGENT_TRANSCRIPT_LIMIT,
    HUB_CAPABILITY_EXECUTION_TIMEOUT,
    HUB_INPUT_QUEUE_FULL,
    HUB_LLM_CORE_RESTARTED,
    HUB_LLM_GATEWAY_NOT_RUNNING,
    HUB_LLM_GATEWAY_STOPPED,
    HUB_LLM_INVOCATION_TIMEOUT,
    HUB_LLM_ROUTER_FAILED,
    HUB_LLM_SUBMIT_FAILED,
    HUB_RESPONSE_DELIVERY_LEASE_MISMATCH,
    HUB_RESPONSE_OUTBOX_WRITE_FAILED,
    HUB_RESPONSE_QUEUE_FULL,
    HUB_PROCESSOR_FAILED,
    HUB_RUNTIME_DEGRADED_INGRESS_DENIED,
    HUB_RUNTIME_NOT_RUNNING,
    HUB_WORK_THREAD_LEDGER_NOT_READY,
    HUB_WORK_THREAD_NOT_FOUND,
    HUB_WORK_THREAD_RELEASE_DENIED,
    HUB_WORK_THREAD_STATE_CONFLICT,
    HubRuntimeError,
)
from core.beichen_hub.information_control import (
    ChannelPath,
    HostCurrentEffectAuthorizer,
    HostGovernanceProjectionPort,
    HostIdentityProjectionPort,
)
from core.beichen_hub.information_control.host_projection import (
    BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION,
    bound_owner_expectations,
)
from core.beichen_hub.information_control.state import InformationRecordStatus
from core.beichen_hub.governance import GovernanceCapabilityProvider, HardPermission
from core.beichen_hub.governance.content_apply import (
    CONTENT_APPLY_OPERATION,
    CONTENT_FREEZE_OPERATION,
    CONTENT_READ_OPERATION,
    ContentApplyOwner,
    ContentApplyTransportError,
    default_governance_candidate_root,
    parse_governance_apply_command,
)
from core.beichen_hub.native_frontend import NativeFrontendAdapter
from core.beichen_hub.native_text_stream import NativeTextStream
from core.beichen_hub.connectors.native import bind_native_expression_reply, native_expression_reply_supported
from core.beichen_hub.conversation_expression import native_expression_as_plain_text
from core.beichen_hub.prompting import DefaultAttachmentMaterializer
from core.beichen_hub.prompting.ai_avatar import (
    AiAvatarActionOutputFilter,
    AiAvatarOutputSegment,
)
from core.beichen_hub.recovery.cognition_cache import (
    COGNITION_RECOVERY_CACHE_ARM_OPERATION,
    COGNITION_RECOVERY_CACHE_BEGIN_DRAIN_OPERATION,
    COGNITION_RECOVERY_CACHE_CONFIRM_CLOSE_OPERATION,
    COGNITION_RECOVERY_CACHE_CONFIRM_REPLAY_OPERATION,
    COGNITION_RECOVERY_CACHE_STATUS_OPERATION,
    CognitionRecoveryCache,
    CognitionRecoveryCacheError,
    CognitionRecoveryContextProvider,
    FORMAL_QUARANTINE_TRIGGER,
    MANUAL_REPAIR_TRIGGER,
)
from core.beichen_hub.recovery.self_repair import (
    SelfRepairDispatcher,
)
from core.beichen_hub.recovery.self_repair_policy import trusted_self_repair_event
from core.beichen_hub.run_repository import NATIVE_CONVERSATION_INTERRUPTED
from core.beichen_hub.xingshi_notice_policy import (
    XINGSHI_NOTICE_OPERATION,
    XingshiNotice,
    build_xingshi_notice_event,
    is_trusted_xingshi_notice,
    is_trusted_xingshi_task_boundary,
    TASK_BOUNDARY_KINDS,
)
from core.beichen_hub.xingshi_boundary_pending import (
    DESKTOP_HISTORY_WORKSPACE,
    TaskBoundaryPendingError,
    task_boundary_history_session,
)
from core.beichen_hub.xingshi_graph.formal_artifact_maintenance import (
    FormalArtifactMaintenance,
    FormalArtifactRecoveryProbe,
)
from core.beichen_hub.xingshi_graph.execution import (
    BeichenNodeCapabilityExecutionAdapter,
    XingshiNodeExecutionRequest,
    XingshiNodeExecutionService,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    NotebookIncrementalBackupService,
    NotebookIncrementalRestoreService,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)
from core.beichen_hub.xingshi_graph.design_store import (
    XINGSHI_FORMAL_DEFAULT_DESIGN_ID,
)
from core.beichen_hub.xingshi_graph.context_provider import (
    HostCognitionContextProvider,
    HostFormalMemoryContextProvider,
    HostNotebookActiveStatusProvider,
)
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XINGSHI_FORMAL_ADAPTER,
    XINGSHI_FORMAL_INSTANCE,
    XingshiFormalArtifactStore,
    XingshiFormalJobRef,
    XingshiFormalProposalEnvelope,
    XingshiFormalPreparePayload,
    XingshiFormalSubmitPayload,
    XingshiFormalTransferChunk,
    XingshiFormalTransferRead,
    XingshiFormalTransferSeal,
    XingshiReflectionEvidenceBundle,
    XingshiReflectionDraftSubmitRequest,
    XingshiReflectionPrepareRequest,
    XingshiReflectionResult,
    XingshiReflectionTaskContext,
    XingshiReflectionTaskPreviewRequest,
    XingshiReflectionTargetRequest,
    build_formal_inbound_event,
    build_formal_prompt,
    build_frozen_reading_view,
    compact_formal_outcome_for_wire,
    formal_continuation_binding_sha256,
    formal_binding_snapshot,
    formal_input_sha256,
    materialize_formal_prepare_wire_payload,
    materialize_formal_submit_wire_payload,
    materialize_task_bound_reflection_result,
    prepare_formal_source,
    proposal_payload,
    target_journal_binding_sha256,
    validate_task_bound_reflection_draft,
    validate_formal_run_record,
)
from core.beichen_hub.xingshi_graph.formal_failure_diagnostics import (
    XingshiFormalFailureDiagnosticRequest,
    project_formal_failure_diagnostic,
)
from core.beichen_hub.audit_archive import AuditArchiveRequest, AuditArchiveService
from core.beichen_hub.sidecar import SidecarRoots, health_check
from core.beichen_hub.speech import (
    SpeechServiceError, safe_speech_preparation_error, speech_preparation_diagnostic,
)
from core.beichen_hub.sidecar_protocol import (
    SidecarHostGateway,
    SidecarHostGatewayError,
    SidecarRequest,
    SidecarResponder,
)

if TYPE_CHECKING:
    from core.beichen_hub.capabilities.provider import ToolExecutionContext
    from core.beichen_hub.contracts.schedule import ScheduleRegisteredAuthority
    from core.beichen_hub.scheduling.service import ScheduleService


def _resolve_autonomous_run_authority(
    schedule_service: ScheduleService, context: ToolExecutionContext,
) -> tuple[bool, dict[str, object] | None]:
    # Only the owner-side resolver knows what woke the Run. Downstream gets
    # its liveness and optionally the current native binding to compare.
    plan = schedule_service.resolve_autonomous_model_run(context)
    if plan is None:
        return False, None
    grant = plan.registered_authority
    return True, bound_owner_expectations(grant, HardPermission.WORKSPACE_WRITE) if grant is not None else None


CONVERSATION_OPERATION = "conversation.send"
CONVERSATION_SUBMIT_OPERATION = "conversation.submit"
CONVERSATION_POLL_OPERATION = "conversation.poll"
CONVERSATION_DIAGNOSTICS_OPERATION = "beichen.conversation.diagnostics"
CONVERSATION_TRACE_OPERATION = "beichen.conversation.trace"
WORKBENCH_TERMINAL_OPERATION = "beichen.workbench.terminal"
WORKBENCH_THREAD_RELEASE_DIAGNOSTICS_OPERATION = (
    "beichen.workbench.thread_release.diagnostics"
)
WORKBENCH_SUBMISSION_REJECTED_OPERATION = "beichen.workbench.submission_rejected"
CONNECTOR_INGRESS_HOST_INSTALL_OPERATION = "beichen.connector_ingress_host.install"
CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION = (
    "beichen.connector_ingress_host.authority_issue"
)
CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION = (
    "beichen.connector_ingress_host.authority_bind"
)
CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION = (
    "beichen.connector_ingress_host.authority_release"
)
CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION = (
    "beichen.connector_ingress_host.gateway_dispatch"
)
CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION = (
    "beichen.connector_ingress_host.governance_authorize_beichen"
)
CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA = "beichen_trusted_host_scope"
CONVERSATION_HISTORY_LIST_OPERATION = "conversation.history_list"
CONVERSATION_HISTORY_MESSAGES_OPERATION = "conversation.history_messages"
NATIVE_CONVERSATION_SESSION_OPERATIONS = frozenset({
    "conversation.session_list", "conversation.session_create", "conversation.session_rename",
    "conversation.session_close", "conversation.session_admit", "conversation.session_attachment_admit",
    "conversation.session_citations",
})
NATIVE_TTS_SILENT_SURFACE_IDS = frozenset({
    VISION_OBSERVER_SURFACE_ID, "desktop:agent-bridge",
})
FRONTEND_EMBED_INFO_OPERATION = "frontend.embed_info"
SETTINGS_PROMPT_READ_OPERATION = "settings.prompt.read"
SETTINGS_NOTEBOOK_READ_OPERATION = "settings.notebook.read"
SETTINGS_NOTEBOOK_SAVE_OPERATION = "settings.notebook.save"
SETTINGS_WORK_MODE_READ_OPERATION = "settings.work_mode.read"
SETTINGS_WORK_MODE_SWITCH_OPERATION = "settings.work_mode.switch"
SETTINGS_SOVITS_SELECT_OPERATION = "settings.sovits_import.select"
SETTINGS_SOVITS_START_OPERATION = "settings.sovits_import.start"
WORKBENCH_TASK_TOOL_NAMES = {
    "yichen.workbench.task_submit",
}
LLM_SUBMIT_OPERATION = "llm.submit"
LLM_POLL_OPERATION = "llm.poll"
LLM_CANCEL_OPERATION = "llm.cancel"
LLM_CHANNELS_OPERATION = "llm.channels"
LLM_ROLE_STATUS_OPERATION = "llm.role_status"
XINGSHI_NODE_EXECUTION_OPERATION = "xingshi.node.execute"
XINGSHI_FORMAL_BINDING_OPERATION = "xingshi.formal.binding"
BEICHEN_SELF_IDENTITY_NAME_OPERATION = "beichen.self_identity.display_name"
XINGSHI_FORMAL_HEALTH_UPDATE_OPERATION = "xingshi.formal.health.update"
XINGSHI_FORMAL_MEMORY_SOURCE_PAGE_OPERATION = "xingshi.formal.memory_source.page"
AUDIT_ARCHIVE_OPERATION = "xingshi.formal.audit_archive"
XINGSHI_FORMAL_MEMORY_SOURCE_READ_OPERATION = "xingshi.formal.memory_source.read"
REPAIR_EVIDENCE_IMPORT_OPERATION = "beichen.recovery.repair_evidence.import"
XINGSHI_FORMAL_NOTEBOOK_BACKUP_OPERATION = "xingshi.formal.notebook_backup"
XINGSHI_FORMAL_REFLECTION_TARGET_OPERATION = "xingshi.formal.reflection.target"
XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION = (
    "xingshi.formal.reflection.task_preview"
)
XINGSHI_FORMAL_REFLECTION_PREPARE_OPERATION = "xingshi.formal.reflection.prepare"
XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION = (
    "xingshi.formal.reflection.submit_draft"
)
XINGSHI_FORMAL_REFLECTION_GOVERNANCE_OPERATION = "xingshi.formal.reflection.governance"


def _reconcile_applied_reflection(application: Any, command: Any) -> None:
    authority_sha256 = hashlib.sha256(
        json.dumps(
            command.model_dump(mode="json"), sort_keys=True, separators=(",", ":")
        ).encode("utf-8")
    ).hexdigest()
    application.xingshi_graph.notebook_v3_repository.reconcile_reflection_proposal_application(
        proposal_id=command.proposal_id,
        candidate_sha256=command.candidate_sha256,
        approval_receipt_sha256=authority_sha256,
    )


XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION = "xingshi.organizer.activity.record"
XINGSHI_FORMAL_QUARANTINED = "xingshi.formal_quarantined"
XINGSHI_FORMAL_TIME_RESOLVE_OPERATION = "xingshi.formal.time.resolve"
XINGSHI_FORMAL_TIME_UPDATE_OPERATION = "xingshi.formal.time.update"
XINGSHI_FORMAL_TIME_LOCK_OPERATION = "xingshi.formal.time.lock"
XINGSHI_FORMAL_TIME_RECOVER_FROM_HISTORY_OPERATION = (
    "xingshi.formal.time.recover_from_history"
)
XINGSHI_FORMAL_PREPARE_OPERATION = "xingshi.formal.prepare"
XINGSHI_FORMAL_SUBMIT_OPERATION = "xingshi.formal.submit"
XINGSHI_FORMAL_POLL_OPERATION = "xingshi.formal.poll"
XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_OPERATION = (
    "xingshi.formal.failure_diagnostic"
)
XINGSHI_FORMAL_CANCEL_OPERATION = "xingshi.formal.cancel"
XINGSHI_FORMAL_ARTIFACT_PUT_CHUNK_OPERATION = "xingshi.formal.artifact.put_chunk"
XINGSHI_FORMAL_ARTIFACT_SEAL_OPERATION = "xingshi.formal.artifact.seal"
XINGSHI_FORMAL_ARTIFACT_READ_CHUNK_OPERATION = "xingshi.formal.artifact.read_chunk"
DESKTOP_OUTBOUND_PUBLISH_OPERATION = "yichen.outbound.desktop_publish"
SIDECAR_HOST_RUN_AUTHORITY_TTL_SECONDS = 600.0
MAX_SIDECAR_HOST_RUN_AUTHORITIES = 1_024
MAX_MESSAGE_BYTES = 32_768
MAX_CONVERSATION_ATTACHMENTS = 16
MAX_CONVERSATION_ATTACHMENT_BYTES = 64 * 1024 * 1024
MAX_CONVERSATION_TOTAL_ATTACHMENT_BYTES = 256 * 1024 * 1024
_CONVERSATION_DIAGNOSTICS_TRACE_LIMIT = 128
_CONVERSATION_DIAGNOSTICS_TOOL_LIMIT = 32
_WORKBENCH_SEND_OUTCOME_UNKNOWN_STAGE = "agent.workbench_send_outcome_unknown"
_CONVERSATION_DIAGNOSTICS_FAILURE_STAGES = frozenset(
    {
        "run.processor_failed",
        "agent.runner_failed",
        "agent.protocol_invalid",
        _WORKBENCH_SEND_OUTCOME_UNKNOWN_STAGE,
        "run.timed_out",
    }
)
_CONVERSATION_DIAGNOSTICS_EXCEPTION_TYPE_STAGES = frozenset(
    {"run.processor_failed", "agent.runner_failed"}
)


class _ConversationDiagnosticsRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    request_id: str = Field(min_length=1, max_length=128)
    flow: Literal["message", "interaction"]
    current_owner_person_id: str = Field(min_length=1, max_length=256)
    current_workspace_id: str = Field(min_length=1, max_length=256)
    current_worker_generation: int = Field(ge=1)

    @field_validator("request_id")
    @classmethod
    def validate_request_id(cls, value: str) -> str:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}", value):
            raise ValueError("conversation diagnostics request id is invalid")
        return value

    @field_validator("current_owner_person_id", "current_workspace_id")
    @classmethod
    def validate_scope_identifier(cls, value: str) -> str:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,255}", value):
            raise ValueError("conversation diagnostics scope is invalid")
        return value


class _ConversationTraceRequest(_ConversationDiagnosticsRequest):
    category: Literal["tools", "model", "prompts"]
    cursor: str | None = Field(default=None, min_length=1, max_length=2048)


class _NotebookMonthlyBackupRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    run_id: str = Field(min_length=1, max_length=160)
    workspace_id: str = Field(min_length=1, max_length=160)
    period_key: str
    postgres_manifest_sha256: str

    @field_validator("run_id", "workspace_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,159}", value):
            raise ValueError("notebook backup identifier is invalid")
        return value

    @field_validator("period_key")
    @classmethod
    def validate_period_key(cls, value: str) -> str:
        if not re.fullmatch(r"[0-9]{4}-(0[1-9]|1[0-2])", value):
            raise ValueError("notebook backup period is invalid")
        return value

    @field_validator("postgres_manifest_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not re.fullmatch(r"[0-9a-f]{64}", value):
            raise ValueError("notebook backup hash is invalid")
        return value


class _RepairEvidenceImportRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    current_owner_person_id: str = Field(min_length=1, max_length=256)
    sequence: int = Field(ge=1)
    evidence_id: str = Field(min_length=1, max_length=256)
    request_id: str = Field(min_length=1, max_length=256)
    person_id: str = Field(min_length=1, max_length=256)
    actor_external_id: str = Field(min_length=1, max_length=256)
    session_id: str = Field(min_length=1, max_length=256)
    source_instance_id: str = Field(min_length=1, max_length=256)
    activity_scope: str = Field(min_length=1, max_length=256)
    role: Literal["user", "assistant", "system"]
    kind: Literal["user_message", "assistant_message", "terminal"]
    text: str = Field(max_length=262_144)
    code: str | None = Field(default=None, max_length=256)
    occurred_at_unix_ms: int = Field(ge=0)

    @field_validator(
        "evidence_id",
        "request_id",
        "current_owner_person_id",
        "person_id",
        "actor_external_id",
        "session_id",
        "source_instance_id",
        "activity_scope",
    )
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,255}", value):
            raise ValueError("repair evidence identifier is invalid")
        return value

    @field_validator("code")
    @classmethod
    def validate_code(cls, value: str | None) -> str | None:
        if value is not None and not re.fullmatch(
            r"[A-Za-z0-9][A-Za-z0-9._:-]{0,255}", value
        ):
            raise ValueError("repair evidence code is invalid")
        return value


MAX_LLM_REQUEST_BYTES = 262_144
MAX_LLM_RESULT_BYTES = 1_048_576
BEICHEN_LLM_HTTP_TIMEOUT_SECONDS = 300.0
BEICHEN_LLM_TOTAL_TIMEOUT_SECONDS = 300.0
BEICHEN_LLM_MAX_RETRIES = 2
BEICHEN_LLM_RETRY_INTERVAL_SECONDS = 2.0
BEICHEN_LLM_MAX_RECONNECTS = 1
RESPONSE_POLL_SECONDS = 0.05
_CONVERSATION_PUBLIC_FAILURES: dict[str, tuple[str, bool]] = {
    HUB_AGENT_ACTIVE_TIME_EXCEEDED: ("beichen.agent_active_timed_out", True),
    HUB_AGENT_MODEL_BUDGET_EXCEEDED: ("beichen.agent_model_budget_exceeded", False),
    HUB_AGENT_MODEL_FAILED: ("beichen.agent_model_failed", False),
    HUB_AGENT_PROTOCOL_INVALID: ("beichen.agent_protocol_invalid", False),
    HUB_AGENT_TOOL_BUDGET_EXCEEDED: ("beichen.agent_tool_budget_exceeded", False),
    HUB_AGENT_TOOL_FAILURE_LIMIT: ("beichen.agent_tool_failure_limit", False),
    HUB_AGENT_TOOL_LOOP_STALLED: ("beichen.agent_tool_loop_stalled", False),
    HUB_AGENT_TRANSCRIPT_LIMIT: ("beichen.agent_transcript_limit", False),
    HUB_CAPABILITY_EXECUTION_TIMEOUT: ("beichen.tool_execution_timed_out", True),
    HUB_LLM_INVOCATION_TIMEOUT: ("beichen.model_invocation_timed_out", True),
    HUB_PROCESSOR_FAILED: ("beichen.conversation_failed", False),
}
_WORKBENCH_TERMINAL_HUB_FAILURES: dict[str, str] = {
    HUB_RUNTIME_NOT_RUNNING: "beichen.runtime_not_started",
    HUB_RUNTIME_DEGRADED_INGRESS_DENIED: (
        "beichen.runtime_degraded_ingress_denied"
    ),
    HUB_INPUT_QUEUE_FULL: "beichen.input_queue_full",
    HUB_WORK_THREAD_NOT_FOUND: "beichen.workbench_feedback_thread_not_found",
    HUB_WORK_THREAD_STATE_CONFLICT: "beichen.workbench_feedback_thread_conflict",
    HUB_WORK_THREAD_RELEASE_DENIED: "beichen.workbench_feedback_thread_conflict",
    HUB_WORK_THREAD_LEDGER_NOT_READY: "beichen.workbench_feedback_thread_conflict",
}
_WORKBENCH_TERMINAL_PUBLIC_FAILURES = frozenset(
    {
        "beichen.runtime_not_started",
        "beichen.agent_task_service_unavailable",
        "beichen.agent_task_not_found",
        "beichen.agent_task_conflict",
        "beichen.logical_work_threads_unavailable",
        "beichen.workbench_terminal_submit_failed",
    }
)
CURRENT_BUILTIN_LLM_CHANNEL_IDS = frozenset(
    {
        "local_stt",
        "local_tts",
        "gpt_sovits_minimal",
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_tts",
        "volcengine_stt",
        "volcengine_embedding",
        "qwen_tts",
        "qwen_stt",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
    }
)
LEGACY_BUILTIN_LLM_CHANNEL_IDENTITIES = {
    "local_qwen": frozenset({("local_qwen", "local_qwen")}),
    "local_speech": frozenset(
        {("local", "local_speech"), ("local_speech", "local_speech")}
    ),
    "deepseek_default": frozenset({("deepseek", "deepseek")}),
    "glm_default": frozenset({("glm", "glm")}),
    "openai_default": frozenset({("openai", "openai")}),
}
LEGACY_BUILTIN_LLM_ROUTE_REPLACEMENTS = {
    "local_speech": "local_stt",
}


class XingshiFormalTimeUpdate(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    timezone_name: str = Field(min_length=1, max_length=128)

    @field_validator("timezone_name")
    @classmethod
    def validate_timezone_name(cls, value: str) -> str:
        if value.strip() != value:
            raise ValueError("formal timezone name is invalid")
        return value


class XingshiFormalMemorySourcePageRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    cursor: int = Field(default=0, ge=0)
    limit: int = Field(default=10, ge=1, le=50)


class XingshiFormalMemorySourceReadRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    schema_version: Literal[1]
    entry_id: str = Field(min_length=1, max_length=128)
    sequence: int = Field(ge=1)
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    payload_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    payload_version: Literal["experience.envelope.canonical_json.v1"]
    offset: int = Field(default=0, ge=0)
    max_bytes: int = Field(default=262144, ge=4, le=262144)


def _owned_qq_speech_feedback_path(
    application: BeichenApplication, event: InboundEvent,
) -> ChannelPath:
    invalid = "sidecar.host_gateway_context_invalid"
    if (
        event.source.adapter != "napcat.qq.main"
        or not is_speech_delivery_feedback(event)
        or not isinstance(event.payload, SystemEventPayload)
        or event.direct_user_interaction
        or event.actor.display_name is not None
        or event.actor.metadata
        or event.raw_payload is not None
        or "standard_information" in event.metadata
    ):
        raise SidecarHostGatewayError(invalid)
    data = event.payload.data
    run_id = data.get("run_id")
    response_id = data.get("response_id")
    if (
        not isinstance(run_id, str)
        or not isinstance(response_id, str)
        or data.get("text_delivered") is not True
    ):
        raise SidecarHostGatewayError(invalid)
    try:
        origin_run = application.runtime_state.run_repository.get(run_id)
        delivery = application.runtime.inspect_response(response_id)
    except HubRuntimeError as error:
        raise SidecarHostGatewayError(invalid) from error
    origin = origin_run.root_event
    response = delivery.response
    speech_error = (delivery.prepared_delivery or {}).get("speech_error")
    if (
        delivery.status != ResponseDeliveryStatus.DELIVERED
        or response is None
        or response.response_id != response_id
        or response.run_id != run_id
        or response.reply_target != event.reply_target
        or response.reply_target.adapter != event.source.adapter
        or response.reply_target.instance_id != event.source.instance_id
        or not isinstance(speech_error, str)
        or not speech_error
        or speech_error != data.get("error_code")
        or origin_run.state.status == HubRunStatus.CANCELLED
        or is_speech_delivery_feedback(origin)
        or origin.source != event.source
        or origin.session != event.session
        or origin.execution != event.execution
    ):
        raise SidecarHostGatewayError(invalid)
    # The original admission, not feedback metadata, owns the normalized path.
    original = application.runtime_state.information_control.query(event_id=origin.event_id)
    if (
        original is None
        or original.run_id != run_id
        or original.status in {InformationRecordStatus.FAILED, InformationRecordStatus.CONFLICT}
        or original.channel_information is None
        or original.path_key != origin_run.scheduling_key
        or original.channel_information.path.path_key != origin_run.scheduling_key
    ):
        raise SidecarHostGatewayError(invalid)
    return original.channel_information.path


@dataclass(frozen=True, slots=True)
class _QQSpeechFeedbackContext:
    path: ChannelPath
    transport: dict[str, str]

    def project(self, payload: dict[str, object]) -> dict[str, object]:
        if any(payload.get(field) != value for field, value in self.transport.items()):
            return payload
        return {
            **payload,
            "source_adapter": self.path.ingress_domain.value,
            "source_instance_id": self.path.stable_endpoint,
            "session_id": self.path.activity_scope,
        }


class _SidecarYichenHostBridge:
    def __init__(
        self,
        gateway: SidecarHostGateway,
        recovery_cache: CognitionRecoveryCache | None = None,
    ) -> None:
        self._gateway = gateway
        self._recovery_cache = recovery_cache
        self._active_parent: str | None = None
        self._run_parents: dict[str, tuple[str, float]] = {}
        self._connector_ingress_parent: str | None = None
        self._connector_run_authorities: dict[str, tuple[str, float]] = {}
        self._qq_speech_feedback_contexts: dict[str, _QQSpeechFeedbackContext] = {}
        self._lock = threading.Lock()
        self._connector_ready = threading.Event()
        self._repair_binding_lock = threading.Lock()
        self._repair_event_provider: Any = None
        self._repair_result_observer: Any = None
        self._speech_feedback_path_provider: Callable[[InboundEvent], ChannelPath] | None = None
        self.autonomous_tools: AutonomousToolAdmissions | None = None
        self.knowledge_owner: KnowledgeWorkspaceOwner | None = None

    def bind_self_repair(
        self, event_provider: Any, result_observer: Any, *,
        speech_feedback_path_provider: Callable[[InboundEvent], ChannelPath] | None = None,
    ) -> None:
        self._repair_event_provider = event_provider
        self._repair_result_observer = result_observer
        self._speech_feedback_path_provider = speech_feedback_path_provider

    def _prune_expired_run_parents(self, now: float) -> None:
        self._run_parents = {
            run_id: binding
            for run_id, binding in self._run_parents.items()
            if binding[1] > now
        }
        self._connector_run_authorities = {
            run_id: binding
            for run_id, binding in self._connector_run_authorities.items()
            if binding[1] > now
        }
        self._qq_speech_feedback_contexts = {
            run_id: context
            for run_id, context in self._qq_speech_feedback_contexts.items()
            if run_id in self._connector_run_authorities
        }

    def install_connector_ingress(self, parent_request_id: str) -> None:
        if (
            not parent_request_id
            or len(parent_request_id) > 128
            or any(character.isspace() for character in parent_request_id)
        ):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        with self._lock:
            if self._connector_ingress_parent not in {None, parent_request_id}:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            self._connector_ingress_parent = parent_request_id
        self._connector_ready.set()

    def registered_authority_ready(self) -> bool:
        return self._connector_ready.is_set()

    def publish_activity(self, payload: dict[str, object]) -> None:
        with self._lock:
            parent = self._connector_ingress_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        self._gateway.request(parent_request_id=parent,
                              operation="beichen.activity.publish", payload=payload)

    def publish_live_body(self, payload: dict) -> None:
        with self._lock:
            parent = self._connector_ingress_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        self._gateway.request(parent_request_id=parent,
                              operation="beichen.conversation.live_publish", payload=payload)

    @staticmethod
    def _require_same_connector_owner(
        event: InboundEvent, trusted: InboundEvent, *, preserve_absence: bool = False,
    ) -> None:
        original = event.source.metadata.get(CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA)
        current = trusted.source.metadata.get(CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA)
        if isinstance(original, dict):
            if not isinstance(current, dict) or any(
                original.get(field) != current.get(field)
                for field in ("owner_id", "principal_id", "workspace_id")
            ):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        elif preserve_absence and (original is not None or current is not None):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")

    def _owned_run_event(self, run_id: str) -> InboundEvent | None:
        provider = self._repair_event_provider
        return provider(run_id) if provider is not None else None

    @staticmethod
    def _automation_has_no_interactive_parent(event: InboundEvent | None) -> bool:
        return event is not None and (
            event.event_type == EventType.SCHEDULED_TASK_TRIGGER or is_trusted_automation_system_event(event)
        )

    def _restore_owned_internal_authority(self, run_id: str, event: InboundEvent | None) -> None:
        if event is None:
            return
        cache = self._recovery_cache
        if knowledge_event_kind(event) is not None:
            # Dedicated knowledge tools hold a stricter native parent, not the active dialogue parent.
            raise SidecarHostGatewayError("knowledge.task_scope_unavailable")
        speech_feedback = is_speech_delivery_feedback(event)
        if not is_trusted_xingshi_notice(event) and not speech_feedback:
            state = cache.status() if cache is not None else {}
            if state.get("active") is not True or not trusted_self_repair_event(
                event, str(state.get("activation_id"))
            ):
                return
        with self._repair_binding_lock:
            with self._lock:
                self._prune_expired_run_parents(time.monotonic())
                if run_id in self._connector_run_authorities:
                    return
            # Hub owns crash resumption and can start before native ingress installs.
            # Wait only at this trusted effect boundary, never while holding Hub locks.
            if not self._connector_ready.wait(timeout=30):
                raise SidecarHostGatewayError(
                    "sidecar.host_gateway_context_unavailable"
                )

            def bind_existing(trusted: InboundEvent, bind: Any) -> SubmissionResult:
                if not (speech_feedback and event.source.adapter == "napcat.qq.main"):
                    self._require_same_connector_owner(event, trusted)
                submission = SubmissionResult(
                    event_id=event.event_id,
                    run_id=run_id,
                    accepted=True,
                    scheduled=True,
                    current_status=HubRunStatus.RUNNING,
                )
                bind(submission)
                return submission

            self.submit_connector_event(event, bind_existing)

    def submit_connector_event(
        self,
        event: InboundEvent,
        submit_event: Any,
        *,
        native_server_admission: object | None = None,
        native_pdi_admission: object | None = None,
        native_pdi_workbench_feedback: object | None = None,
        record_activity: bool = True,
    ) -> SubmissionResult:
        with self._lock:
            parent = self._connector_ingress_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        from .framework_pdi import PDI_RECEIVER_KEY, native_receiver
        source_metadata = dict(event.source.metadata)
        source_metadata.pop(PDI_RECEIVER_KEY, None)
        event = event.model_copy(update={"source": event.source.model_copy(update={"metadata": source_metadata})})
        issue_payload = {
            "event_id": event.event_id,
            "source_adapter": event.source.adapter,
            "source_instance_id": event.source.instance_id,
            "actor_external_id": event.actor.external_id,
            "session_id": event.session.session_id,
        }
        qq_feedback_context = None
        if event.source.adapter == "napcat.qq.main":
            from .information_control.adapters import LegacyInboundEventAdapter

            # Pin the same normalized path used by formal information, not a
            # path supplied later by a model/context request.
            if is_speech_delivery_feedback(event):
                path_provider = self._speech_feedback_path_provider
                if path_provider is None:
                    raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
                path = path_provider(event)
                qq_feedback_context = _QQSpeechFeedbackContext(path, {
                    "source_adapter": event.source.adapter,
                    "source_instance_id": event.source.instance_id,
                    "actor_kind": event.actor.kind.value,
                    "actor_external_id": event.actor.external_id,
                    "session_id": event.session.session_id,
                    "session_scope": event.session.scope.value,
                })
            else:
                path = LegacyInboundEventAdapter().channel_path(event)
            issue_payload["cognition_channel_path"] = path.model_dump(mode="json")
        if native_server_admission is not None:
            from .connectors.framework import _NativeServerAdmission
            if not isinstance(native_server_admission, _NativeServerAdmission):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            issue_payload["native_server_admission"] = {
                "proof_ref": native_server_admission.proof_ref,
                "message": native_server_admission.message.model_dump(mode="json"),
                "event": event.model_dump(mode="json"),
            }
        if native_pdi_admission is not None:
            from .connectors.framework import _NativePdiAdmission
            if native_server_admission is not None or not isinstance(native_pdi_admission, _NativePdiAdmission):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            issue_payload["native_pdi_admission"] = {
                "proof_ref": native_pdi_admission.proof_ref,
                "message": native_pdi_admission.message.model_dump(mode="json"),
                "event": event.model_dump(mode="json"),
            }
        if native_pdi_workbench_feedback is not None:
            from .connectors.framework import _NativePdiWorkbenchFeedbackAdmission
            if (native_server_admission is not None or native_pdi_admission is not None
                    or not isinstance(native_pdi_workbench_feedback,_NativePdiWorkbenchFeedbackAdmission)):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            issue_payload["native_pdi_workbench_feedback"]={
                "proof_ref":native_pdi_workbench_feedback.proof_ref,
                "task_id":native_pdi_workbench_feedback.task_id,
                "owner_run_id":native_pdi_workbench_feedback.owner_run_id,
                "owner_event":native_pdi_workbench_feedback.owner_event.model_dump(mode="json"),
                "event":event.model_dump(mode="json"),
            }
        issued = self._gateway.request(
            parent_request_id=parent,
            operation=CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
            payload=issue_payload,
        )
        token = issued.get("authority_token")
        expires_in_seconds = issued.get("expires_in_seconds")
        if (
            not isinstance(token, str)
            or not token
            or len(token) > 128
            or not isinstance(expires_in_seconds, (int, float))
            or isinstance(expires_in_seconds, bool)
            or not 0
            < float(expires_in_seconds)
            <= SIDECAR_HOST_RUN_AUTHORITY_TTL_SECONDS
        ):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        trusted_event = self._event_with_connector_host_scope(event, issued)
        if native_pdi_admission is not None or native_pdi_workbench_feedback is not None:
            receiver = native_receiver(issued.get(PDI_RECEIVER_KEY))
            trusted_event = trusted_event.model_copy(update={"source": trusted_event.source.model_copy(update={
                "metadata": {**trusted_event.source.metadata, PDI_RECEIVER_KEY: receiver}})})
        elif PDI_RECEIVER_KEY in issued:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")

        bound_run_id: str | None = None
        activity_recorded = False

        def record_direct_activity(run_id: str | None) -> None:
            nonlocal activity_recorded
            if not record_activity or not event.direct_user_interaction or activity_recorded:
                return
            recovery_cache = self._recovery_cache
            if recovery_cache is not None and recovery_cache.is_active():
                return
            occurred_at_unix_ms = int(event.occurred_at.timestamp() * 1000)
            try:
                if run_id is None:
                    self._record_user_activity(
                        parent,
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                else:
                    activity = self.request(
                        run_id,
                        XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
                        {
                            "schema_version": 1,
                            "occurred_at_unix_ms": occurred_at_unix_ms,
                        },
                    )
                    if activity != {
                        "recorded": True,
                        "occurred_at_unix_ms": occurred_at_unix_ms,
                    }:
                        raise SidecarHostGatewayError(
                            "sidecar.host_gateway_context_invalid"
                        )
            except SidecarHostGatewayError as error:
                if error.code != XINGSHI_FORMAL_QUARANTINED or recovery_cache is None:
                    raise
                recovery_cache.arm(
                    trigger=FORMAL_QUARANTINE_TRIGGER,
                    incident_id=f"activity-{event.event_id}",
                )
                return
            activity_recorded = True

        def bind(submission: SubmissionResult) -> None:
            nonlocal bound_run_id
            feedback_rebind=(native_pdi_workbench_feedback is not None and submission.current_status in {
                HubRunStatus.QUEUED,HubRunStatus.RUNNING,HubRunStatus.WAITING_FOR_INPUT,HubRunStatus.WAITING_FOR_CONFIRMATION})
            if not feedback_rebind and (submission.duplicate or not submission.scheduled):
                return
            run_id = str(submission.run_id)
            bind_payload = {"authority_token": token, "event_id": event.event_id, "run_id": run_id}
            if native_server_admission is not None:
                bind_payload["native_server_event"] = trusted_event.model_dump(mode="json")
            if native_pdi_admission is not None or native_pdi_workbench_feedback is not None:
                bind_payload["native_pdi_event"] = trusted_event.model_dump(mode="json")
            response = self._gateway.request(
                parent_request_id=parent,
                operation=CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
                payload=bind_payload,
            )
            if response.get("bound") is not True:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            with self._lock:
                now = time.monotonic()
                self._prune_expired_run_parents(now)
                self._connector_run_authorities[run_id] = (
                    token,
                    now + float(expires_in_seconds),
                )
                if qq_feedback_context is None:
                    self._qq_speech_feedback_contexts.pop(run_id, None)
                else:
                    self._qq_speech_feedback_contexts[run_id] = qq_feedback_context
            bound_run_id = run_id
            record_direct_activity(run_id)

        try:
            if qq_feedback_context is not None:
                # Headless QQ remains owner-local, and must not acquire a
                # desktop principal that was absent from its original Run.
                self._require_same_connector_owner(event, trusted_event, preserve_absence=True)
            submission = submit_event(trusted_event, bind)
        except Exception:
            self._release_connector_authority(parent, token, bound_run_id)
            raise
        if (
            submission.accepted
            and not activity_recorded
            and (submission.duplicate or not submission.scheduled)
        ):
            record_direct_activity(None)
        if bound_run_id is None and (submission.duplicate or not submission.scheduled):
            self._release_connector_authority(parent, token, None)
        return submission

    @staticmethod
    def _is_pdi_event(event:InboundEvent) -> bool:
        return event.source.adapter=="yichen_framework" and (
            "pdi_route" in event.metadata or str(event.source.external_event_id).startswith(("pdi-desktop:","pdi-desktop-v2:")))

    def pdi_execution_ready(self,event:InboundEvent,run_id:str) -> bool:
        if not self._is_pdi_event(event): return True
        with self._lock:
            binding=self._connector_run_authorities.get(run_id)
            return self._connector_ingress_parent is not None and binding is not None and binding[1]>time.monotonic()

    def rebind_pdi_run(self,record,admission) -> None:
        from .framework_pdi import admission_ack_for
        event=record.root_event
        original_key=admission_ack_for(event)
        if original_key is None: raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        def bind_existing(trusted,bind):
            if trusted!=event or admission_ack_for(trusted)!=original_key:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            result=SubmissionResult(event_id=event.event_id,run_id=record.state.run_id,accepted=True,
                scheduled=True,current_status=record.state.status)
            bind(result)
            return result
        self.submit_connector_event(event,bind_existing,native_pdi_admission=admission,record_activity=False)

    def rebind_pdi_workbench_feedback(self,record,admission) -> None:
        event=record.root_event
        def bind_existing(trusted,bind):
            if trusted!=event:raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            result=SubmissionResult(event_id=event.event_id,run_id=record.state.run_id,accepted=True,
                scheduled=True,current_status=record.state.status)
            bind(result)
            return result
        self.submit_connector_event(event,bind_existing,native_pdi_workbench_feedback=admission,record_activity=False)

    def verify_pdi_scope(self, reference: str) -> dict:
        with self._lock:
            parent = self._connector_ingress_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        response = self._gateway.request(parent_request_id=parent,
            operation=CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
            payload={"native_pdi_scope": {"proof_ref": reference}})
        from .framework_pdi import PDI_RECEIVER_KEY, native_receiver
        return native_receiver(response.get(PDI_RECEIVER_KEY))

    def record_active_user_activity(
        self,
        parent_request_id: str,
        *,
        occurred_at_unix_ms: int,
    ) -> None:
        with self._lock:
            if self._active_parent != parent_request_id:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        self._record_user_activity(
            parent_request_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def _record_user_activity(
        self,
        parent_request_id: str,
        *,
        occurred_at_unix_ms: int,
    ) -> None:
        result = self._gateway.request(
            parent_request_id=parent_request_id,
            operation=XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
            payload={
                "schema_version": 1,
                "occurred_at_unix_ms": occurred_at_unix_ms,
            },
        )
        if result != {
            "recorded": True,
            "occurred_at_unix_ms": occurred_at_unix_ms,
        }:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")

    @staticmethod
    def _event_with_connector_host_scope(
        event: InboundEvent,
        issued: dict[str, object],
    ) -> InboundEvent:
        host_scope = issued.get("host_scope")
        metadata = dict(event.source.metadata)
        metadata.pop(CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA, None)
        from .historical_attachments import HISTORY_OWNER_SCOPE

        metadata.pop(HISTORY_OWNER_SCOPE, None)
        history_scope = issued.get("history_owner_scope")
        if history_scope is not None:
            if (event.source.adapter != NAPCAT_CONNECTOR_ID or event.source.module_id != NAPCAT_CONNECTOR_ID
                    or not isinstance(history_scope, dict) or set(history_scope) != {"owner_id", "workspace_id"}
                    or not all(isinstance(value, str) and 0 < len(value) <= 256 for value in history_scope.values())):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            metadata[HISTORY_OWNER_SCOPE] = dict(history_scope)
        if host_scope is not None:
            if isinstance(host_scope, dict) and host_scope.get("scope_kind") == "xingshi_notice":
                metadata[CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA] = dict(host_scope)
                trusted = event.model_copy(
                    update={"source": event.source.model_copy(update={"metadata": metadata})}
                )
                if not is_trusted_xingshi_notice(trusted):
                    raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
                return trusted
            if not isinstance(host_scope, dict) or set(host_scope) != {
                "owner_id",
                "principal_id",
                "workspace_id",
                "desktop_session_id",
                "desktop_worker_generation",
            }:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            if (
                any(
                    not isinstance(host_scope.get(field), str) or not host_scope[field]
                    for field in (
                        "owner_id",
                        "principal_id",
                        "workspace_id",
                        "desktop_session_id",
                    )
                )
                or not isinstance(host_scope["desktop_worker_generation"], int)
                or isinstance(host_scope["desktop_worker_generation"], bool)
                or host_scope["desktop_worker_generation"] < 1
            ):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            metadata[CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA] = dict(host_scope)
        return event.model_copy(
            update={"source": event.source.model_copy(update={"metadata": metadata})}
        )

    def release_run(self, run_id: str) -> None:
        if self.autonomous_tools is not None:
            self.autonomous_tools.retire_run(run_id)
        with self._lock:
            binding = self._connector_run_authorities.pop(run_id, None)
            self._qq_speech_feedback_contexts.pop(run_id, None)
            parent = self._connector_ingress_parent
        if binding is None or parent is None:
            return
        token = binding[0]
        threading.Thread(
            target=self._release_connector_authority,
            args=(parent, token, run_id),
            name="beichen-connector-host-release",
            daemon=True,
        ).start()

    def _release_connector_authority(
        self,
        parent: str,
        token: str,
        run_id: str | None,
    ) -> None:
        try:
            self._gateway.request(
                parent_request_id=parent,
                operation=CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
                payload={"authority_token": token, "run_id": run_id},
            )
        except SidecarHostGatewayError:
            pass

    def begin(self, parent_request_id: str) -> None:
        with self._lock:
            if self._active_parent is not None:
                raise SidecarHostGatewayError("sidecar.host_gateway_busy")
            self._active_parent = parent_request_id

    def bind_run(self, run_id: str, parent_request_id: str) -> None:
        with self._lock:
            if self._active_parent != parent_request_id:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
            now = time.monotonic()
            self._prune_expired_run_parents(now)
            if (
                run_id not in self._run_parents
                and len(self._run_parents) >= MAX_SIDECAR_HOST_RUN_AUTHORITIES
            ):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_limit")
            self._run_parents[run_id] = (
                parent_request_id,
                now + SIDECAR_HOST_RUN_AUTHORITY_TTL_SECONDS,
            )

    def release(self, parent_request_id: str) -> None:
        """Release synchronous ownership while retaining bounded run authority."""
        with self._lock:
            if self._active_parent == parent_request_id:
                self._active_parent = None

    def retain(self, parent_request_id: str) -> None:
        """Renew only authority already owned by a live conversation consumer."""
        with self._lock:
            expires_at = time.monotonic() + SIDECAR_HOST_RUN_AUTHORITY_TTL_SECONDS
            self._run_parents = {
                run_id: (parent, expires_at if parent == parent_request_id else expiry)
                for run_id, (parent, expiry) in self._run_parents.items()
            }

    def end(self, parent_request_id: str) -> None:
        with self._lock:
            self._run_parents = {
                run_id: binding
                for run_id, binding in self._run_parents.items()
                if binding[0] != parent_request_id
            }
            if self._active_parent == parent_request_id:
                self._active_parent = None

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        if operation in {BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION, AUTONOMOUS_TOOL_EXECUTE_OPERATION}:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        if self.knowledge_owner is not None:
            try:
                knowledge_response = self.knowledge_owner.framework_request(run_id, operation, payload)
            except KnowledgeError as error:
                raise SidecarHostGatewayError(error.code) from error
            if knowledge_response is not None:
                return knowledge_response
        event = self._owned_run_event(run_id)
        self._restore_owned_internal_authority(run_id, event)
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            connector_binding = self._connector_run_authorities.get(run_id)
            qq_feedback_context = self._qq_speech_feedback_contexts.get(run_id)
            connector_parent = self._connector_ingress_parent
            binding = self._run_parents.get(run_id)
            parent = binding[0] if binding is not None else None
            if parent is None and not self._automation_has_no_interactive_parent(event):
                parent = self._active_parent
        if connector_binding is not None and connector_parent is not None:
            if operation == "xingshi.cognition.context" and qq_feedback_context is not None:
                # System feedback has no inbound M01 projection; only its exact
                # internal transport query needs the already bound channel path.
                payload = qq_feedback_context.project(payload)
            result = self._gateway.request(
                parent_request_id=connector_parent,
                operation=CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
                payload={
                    "authority_token": connector_binding[0],
                    "run_id": run_id,
                    "operation": operation,
                    "payload": payload,
                },
            )
            if self._repair_result_observer is not None:
                self._repair_result_observer(run_id, operation, result)
            return result
        if event is not None and self._is_pdi_event(event):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        result = self._gateway.request(
            parent_request_id=parent,
            operation=operation,
            payload=payload,
        )
        if self._repair_result_observer is not None:
            self._repair_result_observer(run_id, operation, result)
        return result

    def request_local_document_tool(self, run_id: str, operation: str,
                                    payload: dict[str, object]) -> dict[str, object]:
        if operation not in {"yichen.tools.prepare", "yichen.tools.invoke"}:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._run_parents.get(str(run_id))
            if binding is None or str(run_id) in self._connector_run_authorities:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        # Unlike the generic route, never use a different active request or
        # rebind a retired Run for a model-only local document operation.
        return self._gateway.request(parent_request_id=binding[0], operation=operation, payload=payload)

    def request_knowledge_host(self, parent_request_id: str, operation: str, payload: dict) -> dict:
        if operation not in {
            "resource.knowledge.sources", "resource.knowledge.prepare", "resource.knowledge.read",
            "resource.knowledge.list_full",
            "resource.knowledge.bind_run", "resource.knowledge.release", "xingshi.knowledge.list", "xingshi.knowledge.read",
            "xingshi.knowledge.write", "xingshi.knowledge.internalize",
        } | KNOWLEDGE_FRAMEWORK_READS:
            raise SidecarHostGatewayError("knowledge.operation_not_allowed")
        return self._gateway.request(parent_request_id=parent_request_id, operation=operation, payload=payload)

    def request_conversation_knowledge_host(self, context, operation: str, payload: dict) -> dict:
        if operation not in {"xingshi.knowledge." + action for action in CONVERSATION_STORE_OPERATIONS}:
            raise SidecarHostGatewayError("knowledge.operation_not_allowed")
        parent = self._bound_native_action_parent(context)
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return self._gateway.request(parent_request_id=parent, operation=operation, payload=payload)

    def read_project_skill_files(self, parent_run_id: str, packet: dict) -> dict:
        from core.shared.project_skill_file_wire import GATEWAY
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._run_parents.get(str(parent_run_id))
            if binding is None or str(parent_run_id) in self._connector_run_authorities:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return self._gateway.request(parent_request_id=binding[0], operation=GATEWAY, payload=packet, timeout_seconds=4)

    def request_workbench_control(self, run_id: str, payload: dict) -> dict:
        from core.shared.workbench_control_wire import BEICHEN_CONTROL_GATEWAY

        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._run_parents.get(str(run_id))
            if binding is None or str(run_id) in self._connector_run_authorities:
                raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return self._gateway.request(parent_request_id=binding[0], operation=BEICHEN_CONTROL_GATEWAY,
                                     payload=payload, timeout_seconds=7.0)

    def _autonomous_tool_parent(self, run_id: str) -> str | None:
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            if run_id in self._run_parents or run_id in self._connector_run_authorities:
                return None
            return self._connector_ingress_parent

    def can_use_autonomous_tool(self, context, tool_group: str, action: str) -> bool:
        return (self.autonomous_tools is not None and self._autonomous_tool_parent(context.run_id) is not None
                and self.autonomous_tools.can_admit(context, tool_group, action))

    def request_autonomous_tool(self, context, tool_group: str, command: dict[str, object]) -> dict[str, object]:
        owner = self.autonomous_tools
        parent = self._autonomous_tool_parent(context.run_id)
        if owner is None or parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        invocation_ref = owner.admit(context, tool_group, command)
        try:
            return self._gateway.request(
                parent_request_id=parent, operation=AUTONOMOUS_TOOL_EXECUTE_OPERATION,
                payload={"invocation_ref": invocation_ref}, timeout_seconds=AUTONOMOUS_TOOL_TIMEOUT_SECONDS,
            )
        finally:
            owner.release(invocation_ref)

    def _bound_native_action_parent(self, context) -> str | None:
        event = context.trigger_event or context.root_event
        parent = event.source.external_event_id if event is not None else None
        # No fallback to an unrelated current parent when a Run or pending
        # interaction was recovered from disk. Bind to this exact live action.
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            run_id = str(context.run_id)
            binding = self._run_parents.get(run_id)
            if parent is None or binding is None or parent != binding[0] or run_id in self._connector_run_authorities:
                return None
        return parent

    def verify_host_command_operator(self, context) -> bool:
        parent = self._bound_native_action_parent(context)
        if parent is None:
            return False
        result = self._gateway.request(parent_request_id=parent,
            operation="beichen.engineering.host_command_operator", payload={}, timeout_seconds=4.0)
        return set(result) == {"allowed"} and result["allowed"] is True

    def workbench_core_approver_facts(self, context) -> dict:
        parent = self._bound_native_action_parent(context)
        if parent is None:
            return {}
        return self._gateway.request(parent_request_id=parent,
            operation="beichen.governance.tool_approval_authority", payload={}, timeout_seconds=4.0)

    def can_read_public_web(self, context) -> bool:
        return self._bound_native_action_parent(context) is not None

    def public_web_policy_generation(self, context, url: str) -> int | None:
        from .public_web import PUBLIC_WEB_POLICY_OPERATION

        parent = self._bound_native_action_parent(context)
        if parent is None or context.is_cancelled():
            raise SidecarHostGatewayError("browser_service.public_read_scope_denied")
        result = self._gateway.request(parent_request_id=parent, operation=PUBLIC_WEB_POLICY_OPERATION,
                                       payload={"url": url}, timeout_seconds=4.0)
        generation = result.get("site_policy_generation")
        if set(result) == {"site_policy_generation"} and type(generation) is int and 0 <= generation < 2**64:
            return generation
        return None

    def _public_media_connector(self, context) -> tuple[str, str] | None:
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._connector_run_authorities.get(str(context.run_id))
            parent = self._connector_ingress_parent
            if binding is None or parent is None:
                return None
            return parent, binding[0]

    def can_check_public_media_policy(self, context, channel: str) -> bool:
        return channel in {"qq", "framework"} and self._public_media_connector(context) is not None

    def public_media_policy_generation(self, context, channel: str, url: str, purpose: str) -> int | None:
        from .public_media import PUBLIC_MEDIA_POLICY_OPERATION

        if context.is_cancelled() or purpose not in {"discover", "download"}:
            raise SidecarHostGatewayError("browser_service.public_read_scope_denied")
        payload = {"url": url, "purpose": purpose}
        if channel == "native" and (parent := self._bound_native_action_parent(context)) is not None:
            result = self._gateway.request(parent_request_id=parent, operation=PUBLIC_MEDIA_POLICY_OPERATION,
                                           payload=payload, timeout_seconds=4.0)
        elif channel in {"qq", "framework"} and (binding := self._public_media_connector(context)) is not None:
            result = self._gateway.request(parent_request_id=binding[0],
                operation=CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION, payload={
                    "authority_token": binding[1], "run_id": str(context.run_id),
                    "operation": PUBLIC_MEDIA_POLICY_OPERATION, "payload": payload,
                }, timeout_seconds=4.0)
        else:
            raise SidecarHostGatewayError("browser_service.public_read_scope_denied")
        generation = result.get("site_policy_generation")
        return generation if (set(result) == {"site_policy_generation"} and type(generation) is int
                              and 0 <= generation < 2**64) else None

    def read_public_web(self, context, url: str, *, expected_site_policy_generation: int | None = None) -> dict:
        parent = self._bound_native_action_parent(context)
        if parent is None or context.current_execution_id is None or context.is_cancelled():
            raise SidecarHostGatewayError("beichen.public_web_origin_unavailable")
        payload: dict[str, object] = {"url": url}
        if expected_site_policy_generation is not None:
            payload["expected_site_policy_generation"] = expected_site_policy_generation
        return self._gateway.request(parent_request_id=parent, operation="beichen.browser.public_read",
                                     payload=payload, timeout_seconds=15.0)

    def describe_local_borrowed_file(self, parent_request_id: str, attachment_id: str) -> dict[str, object]:
        try:
            return self._gateway.request(parent_request_id=parent_request_id,
                operation="beichen.local_attachment.describe", payload={"attachment_id": attachment_id},
                timeout_seconds=4.0)
        except SidecarHostGatewayError as error:
            raise ValueError("beichen.attachment_unavailable") from error

    def read_local_borrowed_text(self, context, path, start_line, max_lines, max_bytes):
        if context.is_cancelled():
            return None
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._run_parents.get(str(context.run_id))
        if binding is None:
            return None
        try:
            result = self._gateway.request(parent_request_id=binding[0], operation="beichen.local_attachment.read_text",
                payload={"path": path, "start_line": start_line, "max_lines": max_lines, "max_bytes": max_bytes},
                timeout_seconds=4.0)
        except SidecarHostGatewayError:
            return None
        read = result.get("read")
        if context.is_cancelled() or not isinstance(read, dict) or read.get("path") != path:
            return None
        return read

    def read_local_note_range(self, context, attachment, offset: int, length: int) -> bytes | None:
        if context.is_cancelled() or context.current_execution_id is None or not 0 <= length <= NATIVE_NOTE_RANGE_BYTES:
            return None
        parent = self._bound_native_action_parent(context)
        if parent is None:
            return None
        locator, = attachment.locators
        transfer = attachment.metadata.get("transfer_id")
        if not isinstance(transfer, str) or transfer != locator.metadata.get("transfer_id"):
            return None
        args = {"attachment_id": attachment.attachment_id, "transfer_id": transfer,
                "size_bytes": attachment.size_bytes, "offset": offset, "length": length}
        if locator.kind != AttachmentLocatorKind.NATIVE_BORROWED_FILE:
            signature = locator.metadata.get(NATIVE_NOTE_SIGNATURE)
            if not isinstance(signature, str) or re.fullmatch(r"[0-9a-f]{64}", signature) is None:
                return None
            args["cached_signature"] = signature
        try:
            result = self._gateway.request(parent_request_id=parent, operation="beichen.local_attachment.read_note_range",
                                           payload=args, timeout_seconds=4.0)
            if (context.is_cancelled() or set(result) != {"attachment_id", "offset", "bytes_base64"}
                    or result["attachment_id"] != attachment.attachment_id or type(result["offset"]) is not int
                    or result["offset"] != offset or not isinstance(encoded := result["bytes_base64"], str)
                    or len(encoded) != 4 * ((length + 2) // 3)):
                return None
            data = base64.b64decode(encoded, validate=True)
            return data if len(data) == length else None
        except (SidecarHostGatewayError, ValueError):
            return None

    def present_local_document(self, context, capture):
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._run_parents.get(str(context.run_id))
        if binding is None or context.current_execution_id is None or context.is_cancelled():
            return {"status": "unavailable"}
        operation_id = hashlib.sha256(("beichen-local-document.v1:" + str(context.current_execution_id))
                                      .encode("utf-8")).hexdigest()[:32]

        def request(action, payload):
            return self._gateway.request(parent_request_id=binding[0],
                operation="beichen.browser.document." + action, payload=payload, timeout_seconds=5.0)

        try:
            lookup = request("offer_receipt", {"operation_id": operation_id})
            if type(lookup) is not dict or set(lookup) != {"receipt"}:
                return {"status": "unknown"}
            if lookup["receipt"] is not None:
                return presentation_status(lookup["receipt"])
            if request("status", {}) != {"available": True}:
                return {"status": "unavailable"}
            parts = capture()
            if context.is_cancelled():
                return {"status": "unavailable"}
            staged = presentation_status(request("stage", {"operation_id": operation_id,
                                                           "top": parts[0], "resources": parts[1:]}))
            if context.is_cancelled() or capture() != parts:
                return {"status": "unavailable"}
            return presentation_status(request("commit", {"intent_id": staged["preview_intent_id"]}))
        except (SidecarHostGatewayError, LocalDocumentError):
            # Do not submit again if the exact native callback may have succeeded.
            return {"status": "unknown"}

    def request_beichen_service(
        self,
        permission: HardPermission,
    ) -> dict[str, object]:
        """Re-read the built-in Beichen principal at a delayed effect boundary."""

        if not isinstance(permission, HardPermission):
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        with self._lock:
            parent = self._connector_ingress_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return self._gateway.request(
            parent_request_id=parent,
            operation=CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
            payload={"permission": permission.value},
        )

    def request_bound_owner_authority(
        self,
        authority: ScheduleRegisteredAuthority,
        permission: HardPermission,
    ) -> dict[str, object]:
        """Revalidate a stored owner binding without creating an interactive principal."""
        if permission is not HardPermission.WORKSPACE_WRITE or permission.value not in authority.permissions:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_invalid")
        with self._lock:
            parent = self._connector_ingress_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return self._gateway.request(
            parent_request_id=parent,
            operation=BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION,
            payload=bound_owner_expectations(authority, permission),
            timeout_seconds=4.0,
        )

    def sequence_edit_issuer(self, kind, viewer, *, dispatch_id=None, phase=None):
        from core.shared.sequence_edit_wire import EditIssuer

        try:
            value = self._gateway.request(parent_request_id="beichen-sequence-edit-authority",
                operation="beichen.host.sequence_edit.issuer",
                payload={"kind": kind, "dispatch_id": dispatch_id, "phase": phase, "viewer": {
                    "owner_person_id": viewer.owner_person_id, "subject_id": viewer.subject_id,
                    "workspace_id": viewer.workspace_id, "identity_epoch": viewer.identity_epoch,
                }}, timeout_seconds=2.0)
            issuer = EditIssuer.model_validate(value)
            return issuer if issuer.kind == kind else None
        except (SidecarHostGatewayError, ValueError, TypeError):
            return None

    def query_meme_snapshot(self, run_id: str, payload: dict[str, object]) -> dict[str, object]:
        # A restarted Run need not manufacture a new native authority token to
        # finish the already-authorized durable marker. This endpoint cannot
        # create a marker or adopt a different request/source/producer.
        with self._lock:
            parent = self._connector_ingress_parent
            direct_parent = self._active_parent or (self._run_parents.get(run_id) or (None, 0))[0]
        if parent is None and direct_parent is None:
            # Hub crash resumption can run before native installs its existing
            # authenticated connector parent; wait at the same bounded barrier.
            if not self._connector_ready.wait(timeout=30):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
            with self._lock:
                parent = self._connector_ingress_parent
        if parent is None:
            return self.request(run_id, "beichen.memes.snapshot.query", payload)
        return self._gateway.request(parent_request_id=parent, operation="beichen.memes.snapshot.query", payload=payload)

    def query_generated_chart(self, run_id: str, payload: dict[str, object]) -> dict[str, object]:
        # Unlike task recovery, a receipt query needs the current authenticated
        # request parent and can only inspect this producer's existing marker.
        with self._lock:
            self._prune_expired_run_parents(time.monotonic())
            binding = self._run_parents.get(run_id)
            parent = binding[0] if binding is not None else None
            active_parent = self._active_parent
            connector_parent = self._connector_ingress_parent
            connector_bound = run_id in self._connector_run_authorities
        if parent is None and active_parent is not None and not self._automation_has_no_interactive_parent(
            self._owned_run_event(run_id)
        ):
            parent = active_parent
        if parent is None and connector_parent is not None and connector_bound:
            parent = connector_parent
        if parent is None:
            raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
        return self._gateway.request(parent_request_id=parent,
                                     operation="beichen.data_chart.generated.query", payload=payload)


class _HostAuthorityTerminalResponder:
    """Defer terminal publication until the application handler fully returns."""

    def __init__(
        self,
        responder: SidecarResponder,
        bridge: _SidecarYichenHostBridge | None,
        parent_request_id: str,
    ) -> None:
        self._responder = responder
        self._bridge = bridge
        self._parent_request_id = parent_request_id
        self._terminal: tuple[str, object, bool] | None = None
        self._published = False
        self._lock = threading.Lock()

    def event(self, event: str, payload: dict[str, object]) -> bool:
        with self._lock:
            if self._terminal is not None:
                return False
        return self._responder.event(event, payload)

    def complete(self, payload: dict[str, object]) -> bool:
        with self._lock:
            if self._terminal is not None:
                return False
            self._terminal = ("complete", payload, False)
            return True

    def fail(self, code: str, *, retryable: bool = False) -> bool:
        with self._lock:
            if self._terminal is not None:
                return False
            self._terminal = ("fail", code, retryable)
            return True

    def publish(self) -> bool:
        with self._lock:
            if self._published or self._terminal is None:
                return False
            terminal = self._terminal
            self._published = True
        bridge = self._bridge
        if bridge is not None:
            bridge.release(self._parent_request_id)
        kind, value, retryable = terminal
        if kind == "complete":
            if not isinstance(value, dict):
                raise AssertionError("terminal completion payload is invalid")
            return self._responder.complete(value)
        if not isinstance(value, str):
            raise AssertionError("terminal failure code is invalid")
        return self._responder.fail(value, retryable=retryable)


class SidecarApplicationRuntime:
    def __init__(self, roots: SidecarRoots, *, dependency_snapshot: str | None = None) -> None:
        self.roots = roots
        self._dependency_snapshot = dependency_snapshot
        self.application: BeichenApplication | None = None
        self._channel_management: BeichenChannelManagement | None = None
        self._channel_mutations: BeichenChannelMutations | None = None
        self._external_sequence_lock = threading.Lock()
        self._external_sequence_owner = None
        self._shared_mcp_broker = None
        self._shared_skill_materials = None
        self._external_sequence_closed = False
        self._shared_services_granted = False
        self._connector_event_submitter: Callable[..., Any] | None = None
        self.adapter: NativeFrontendAdapter | None = None
        self.frontend: Any | None = None
        self._frontend_started = False
        self.yichen_bridge: _SidecarYichenHostBridge | None = None
        self._knowledge_owner: KnowledgeWorkspaceOwner | None = None
        self._conversations: dict[str, tuple[Any, threading.Event, threading.Lock]] = {}
        self._conversations_lock = threading.Lock()
        self._speech_input_worker = BoundedBlockingCall("native-speech-input")
        self._speech_output_worker = BoundedBlockingCall("native-speech-output")
        self._speech_feedback_worker = BoundedBlockingCall("native-speech-feedback")
        self._speech_feedback_runs: dict[str, dict[str, Any]] = {}
        self._speech_feedback_lock = threading.Lock()
        self.xingshi_node_execution: XingshiNodeExecutionService | None = None
        self.xingshi_formal_artifacts: XingshiFormalArtifactStore | None = None
        self._formal_artifact_maintenance: FormalArtifactMaintenance | None = None
        self.xingshi_migration_tasks: MigrationTaskService | None = None
        self._migration_native_gateway: SidecarHostGateway | None = None
        self._migration_library_captures = NativeLibraryCaptures()
        self._migration_target = NativeMigrationTarget()
        self.conversation_history: ConversationHistoryStore | None = None
        self.cognition_recovery_cache: CognitionRecoveryCache | None = None
        self.self_repair_dispatcher: SelfRepairDispatcher | None = None
        self._bootstrap_effects_gate: BootstrapEffectsGate | None = None
        self._bootstrap_progress: BootstrapProgressSink | None = None
        self._native_conversation_reset_owner_id: str | None = None
        self._native_owner_person_id: str | None = None
        self._furnace_private_owner = None
        self._llm_invocations: dict[str, Any] = {}
        self._llm_invocations_lock = threading.Lock()
        self._notebook_backup_lock = threading.Lock()

    @property
    def bootstrap_effects_gate_enforced(self) -> bool:
        return self._bootstrap_effects_gate is not None

    def bind_bootstrap_contracts(
        self,
        effects_gate: BootstrapEffectsGate,
        progress: BootstrapProgressSink,
    ) -> None:
        effects_gate.require_closed()
        if (
            self.application is not None
            or self._bootstrap_effects_gate is not None
            or self._bootstrap_progress is not None
        ):
            raise RuntimeError("beichen.bootstrap_contracts_already_bound")
        self._bootstrap_effects_gate = effects_gate
        self._bootstrap_progress = progress

    def bind_native_owner_person(self, owner_id: str) -> None:
        gate = self._bootstrap_effects_gate
        if (self.application is not None or gate is None or self._native_owner_person_id is not None
                or not isinstance(owner_id, str) or not owner_id):
            raise RuntimeError("beichen.native_owner_binding_invalid")
        gate.require_closed()
        self._native_owner_person_id = owner_id

    def bind_native_conversation_reset_owner(self, owner_id: str) -> None:
        gate = self._bootstrap_effects_gate
        if (
            self.application is not None
            or gate is None
            or not isinstance(owner_id, str)
            or not owner_id
        ):
            raise RuntimeError("beichen.native_conversation_reset_invalid")
        gate.require_closed()
        self._native_conversation_reset_owner_id = owner_id

    def grant_bootstrap_effects(self, receipt_sha256: str) -> None:
        try:
            self.grant_shared_services(receipt_sha256)
            self._activate_cognition(receipt_sha256)
        except BaseException:
            if self._bootstrap_effects_gate is not None:
                self._bootstrap_effects_gate.cancel()
            raise

    def grant_shared_services(self, receipt_sha256: str) -> None:
        with self._external_sequence_lock:
            gate = self._bootstrap_effects_gate
            application = self.application
            if application is None or gate is None or self._external_sequence_closed:
                raise RuntimeError("beichen.bootstrap_contracts_unavailable")
            gate.grant(receipt_sha256)
        application.start_shared_model_executor()
        with self._external_sequence_lock:
            if (self.application is not application or self._external_sequence_closed
                    or gate.snapshot().state != "open"):
                raise RuntimeError("beichen.bootstrap_contracts_unavailable")
            self._shared_services_granted = True
            if self.yichen_bridge is not None:
                gate.publish_shared_services_ready()
        self._advance_start_progress("bootstrap.normal.shared_services_ready", "beichen_application")

    def _shared_services_ready_locked(self) -> bool:
        gate = self._bootstrap_effects_gate
        return (self._shared_services_granted and not self._external_sequence_closed
                and self.application is not None and self.yichen_bridge is not None
                and gate is not None and gate.snapshot().state == "open")

    def shared_services_ready(self) -> bool:
        with self._external_sequence_lock:
            return self._shared_services_ready_locked()

    def _activate_cognition(self, receipt_sha256: str) -> None:
        application = self.application
        effects_gate = self._bootstrap_effects_gate
        if application is None or effects_gate is None:
            raise RuntimeError("beichen.bootstrap_contracts_unavailable")
        effects_gate.require_open()
        if self._frontend_started:
            return
        self._prepare_cognition(shared_effects_receipt=receipt_sha256)
        self._advance_start_progress(
            "bootstrap.normal.effects_grant",
            "beichen_application",
        )
        try:
            application.grant_bootstrap_effects(receipt_sha256)
        except BaseException as exc:
            _annotate_start_failure(
                exc,
                diagnostic_code="beichen.application_effects_grant_failed",
                component_name="beichen_application",
                logical_path=None,
            )
            raise
        effects_gate.require_open()
        frontend = self.frontend
        if frontend is None:
            raise RuntimeError("beichen.frontend_unavailable")
        self._advance_start_progress(
            "bootstrap.normal.frontend_start",
            "native_frontend",
        )
        try:
            frontend.start()
        except BaseException as exc:
            _annotate_start_failure(
                exc,
                diagnostic_code="beichen.frontend_start_failed",
                component_name="native_frontend",
                logical_path=None,
            )
            with suppress(BaseException):
                frontend.stop()
            raise
        self._frontend_started = True
        self._dispatch_self_repair(resume=True)

    def _publish_desktop_outbound(
        self,
        bridge: _SidecarYichenHostBridge,
        run_id: str,
        intent: OutboundIntent,
    ) -> dict[str, Any]:
        history = self.conversation_history
        workspace_id = intent.physical_target.get("workspace_id")
        session_id = intent.physical_target.get("session_id")
        if intent.physical_target.get(VISION_OBSERVER_SCOPE_KEY) is True:
            runtime = self.application.runtime if self.application is not None else None
            record = runtime.get_run_record(run_id) if runtime is not None else None
            scope = vision_observer_event_scope(record.root_event if record is not None else None)
            if (scope is None or record.state.status != HubRunStatus.RUNNING or intent.origin_run_id != run_id
                    or (intent.owner_id, intent.principal_id, workspace_id, session_id) != (
                        scope["owner_id"], scope["principal_id"], scope["workspace_id"], scope["desktop_session_id"],
                    )):
                raise DesktopOutboundPrePublicationError("beichen.outbound.vision_observer_context_unavailable")
            # A private alert is not a history row. Settle only from the correlated native receipt.
            return bridge.request(run_id, DESKTOP_OUTBOUND_PUBLISH_OPERATION,
                                  {"intent_id": intent.intent_id, "session_id": session_id, "text": intent.text})
        if (
            history is None
            or not isinstance(workspace_id, str)
            or not workspace_id
            or not isinstance(session_id, str)
            or not session_id
        ):
            raise DesktopOutboundPrePublicationError(
                "beichen.outbound.desktop_history_unavailable"
            )
        try:
            message_id = history.record_outbound_assistant_message(
                workspace_id=DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
                # Native history is partitioned by its authenticated owner;
                # the channel principal remains the route authorization key.
                actor_id=intent.owner_id,
                session_id=session_id,
                intent_id=intent.intent_id,
                text=intent.text,
                created_at_unix_ms=int(intent.updated_at.timestamp() * 1000),
            )
        except (
            ConversationHistoryStoreError,
            TypeError,
            UnicodeError,
            ValueError,
        ) as error:
            raise DesktopOutboundPrePublicationError(
                "beichen.outbound.desktop_history_write_failed"
            ) from error

        try:
            bridge.request(
                run_id,
                DESKTOP_OUTBOUND_PUBLISH_OPERATION,
                {
                    "intent_id": intent.intent_id,
                    "session_id": session_id,
                    "text": intent.text,
                },
            )
        except SidecarHostGatewayError:
            pass
        # The durable conversation message is the desktop delivery. The host
        # result only describes a best-effort wake and is never its receipt.
        return {"accepted": True, "delivery_id": message_id}

    @staticmethod
    def _record_native_speech_event(
        application: BeichenApplication, name: str, payload: dict[str, Any], *, severity: str = "error",
    ) -> None:
        with suppress(Exception):
            application.runtime_evidence.record_operational_event(
                name=name, severity=severity, source_component="beichen.speech_delivery", payload=payload,
            )

    def _submit_native_speech_failure(
        self, application: BeichenApplication, response: HubResponse,
        error_code: str, history_payload: dict[str, Any],
    ) -> None:
        # The durable history and outbox ACK, not this optional follow-up, own
        # settlement of the original response.
        stage = "speech_feedback_submit"
        correlation = {"response_id": response.response_id, "run_id": response.run_id}
        try:
            submission = submit_speech_failure(application.runtime, response, error_code)
            if submission is None:
                return
            correlation.update(run_id=submission.run_id, event_id=submission.event_id)
            self._record_native_speech_event(application, "speech.feedback_submitted", correlation, severity="info")
            stage = "speech_feedback_follow"
            self._follow_native_speech_feedback(submission, history_payload)
        except Exception as error:
            self._record_native_speech_event(application, "speech.feedback_failed", {
                **correlation,
                "stage": stage,
                "exception_type": type(error).__name__,
                **({"error_code": error.code} if isinstance(error, (HubRuntimeError, SidecarHostGatewayError)) else {}),
            })

    def _follow_native_speech_feedback(self, submission, history_payload) -> None:
        if submission is None:
            return
        with self._speech_feedback_lock:
            self._speech_feedback_runs[str(submission.run_id)] = dict(history_payload)
        self._start_speech_feedback_delivery()

    def _start_speech_feedback_delivery(self) -> None:
        with self._speech_feedback_lock:
            if not self._speech_feedback_runs or self.application is None:
                return
        try:
            future = self._speech_feedback_worker.submit(self._deliver_speech_feedback)
        except BlockingCallBusy:
            return
        future.add_done_callback(lambda done: self._start_speech_feedback_delivery() if done.exception() is None else None)

    def _deliver_speech_feedback(self) -> None:
        # Only tracks already admitted Runs. The original outbox owns all pending outputs.
        while self.application is not None:
            application = self.application
            with self._speech_feedback_lock:
                pending = tuple(self._speech_feedback_runs.items())
            if not pending:
                return
            for run_id, scope in pending:
                deliveries = application.runtime.claim_responses(
                    adapter="native_frontend", instance_id="native-default",
                    consumer_id="native-speech-feedback", run_id=run_id, limit=1, lease_seconds=120,
                )
                for delivery in deliveries:
                    response = delivery.response
                    text = "\n".join(item.text for item in response.items if isinstance(item, ResponseTextItem))
                    attachments = [history_attachment(item.attachment.model_dump(mode="json")) for item in response.items if getattr(item, "attachment", None) is not None]
                    self.conversation_history.record_message(
                        workspace_id=scope["history_workspace_id"], actor_id=scope["actor_id"],
                        session_id=scope["session_id"], message_id=f"{response.response_id}:assistant",
                        request_id=response.response_id, role="assistant", text=text, attachments=attachments,
                    )
                    application.runtime.ack_response(response.response_id, consumer_id=delivery.consumer_id, lease_id=delivery.lease_id)
                    if self.yichen_bridge is not None:
                        with suppress(SidecarHostGatewayError):
                            self.yichen_bridge.request(run_id, "yichen.conversation.desktop_response_publish", {
                                "response_id": response.response_id, "session_id": scope["session_id"], "text": text,
                            })
                state = application.runtime.get_run(run_id)
                if (
                    state.status in {HubRunStatus.COMPLETED, HubRunStatus.CANCELLED, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}
                    and not deliveries
                    and not any(
                        item.status in {ResponseDeliveryStatus.PENDING, ResponseDeliveryStatus.LEASED}
                        for item in application.runtime.inspect_run_responses(run_id)
                    )
                ):
                    with self._speech_feedback_lock:
                        self._speech_feedback_runs.pop(run_id, None)
            time.sleep(RESPONSE_POLL_SECONDS)

    def start(self, host_gateway: SidecarHostGateway | None = None) -> None:
        from .activity_projection import CoalescedActivityPublisher
        from .capabilities.public_media import PublicMediaProvider
        from .capabilities.public_web import PublicWebProvider
        from .capabilities.workbench_control import WorkbenchControlCapabilityProvider
        from .sequence_protocol.project_file_reader import ProjectFileReader
        from .live_conversation import LiveBodyPublisher
        from core.resource_knowledge.capabilities import KnowledgeTaskCapabilities
        from .xingshi_graph.knowledge_capabilities import XingshiKnowledgeCapabilityProvider

        application: BeichenApplication | None = None
        activity_publisher: CoalescedActivityPublisher | None = None
        body_publisher: LiveBodyPublisher | None = None
        channel_mutations: BeichenChannelMutations | None = None
        bridge: _SidecarYichenHostBridge | None = None
        cognition_recovery_cache: CognitionRecoveryCache | None = None
        self_repair_dispatcher: SelfRepairDispatcher | None = None
        knowledge_owner: KnowledgeWorkspaceOwner | None = None
        start_component = "llm_config"
        start_diagnostic_code = "beichen.llm_config_start_failed"
        start_logical_path: str | None = "config/llm_core"
        try:
            self._advance_start_progress(
                "bootstrap.normal.llm_config",
                start_component,
            )
            core_config = _prepare_llm_config(self.roots)
            start_component = "cognition_recovery_cache"
            start_diagnostic_code = "beichen.cognition_recovery_cache_start_failed"
            start_logical_path = (
                "runtime_state/beichen_hub/recovery/cognition_recovery_cache.sqlite3"
            )
            self._advance_start_progress(
                "bootstrap.normal.cognition_recovery_cache",
                start_component,
            )
            cognition_recovery_cache = CognitionRecoveryCache(self.roots.data_root)
            bridge = (
                _SidecarYichenHostBridge(
                    host_gateway,
                    cognition_recovery_cache,
                )
                if host_gateway is not None
                else None
            )
            current_effect_authorizer = (
                HostCurrentEffectAuthorizer(bridge) if bridge is not None else None
            )
            if bridge is not None and self._native_owner_person_id is not None:
                knowledge_owner = KnowledgeWorkspaceOwner(
                    self.roots.data_root / "runtime_state" / "beichen_hub" / "resource_knowledge",
                    person_id=self._native_owner_person_id, application=lambda: application,
                    conversation_host=bridge.request_conversation_knowledge_host,
                )
                bridge.knowledge_owner = knowledge_owner
            if bridge is not None:
                body_publisher = LiveBodyPublisher(bridge.publish_live_body)
                activity_publisher = CoalescedActivityPublisher(
                    lambda: application.runtime.activity_snapshot() if application is not None else [],
                    bridge.publish_activity,
                )

            def submit_connector_event(event: InboundEvent, *, native_server_admission: object | None = None,
                                       native_pdi_admission: object | None = None,
                                       _admitted_model_snapshot=None, _on_model_accepted=None) -> SubmissionResult:
                if application is None or bridge is None:
                    raise SidecarHostGatewayError(
                        "sidecar.host_gateway_context_unavailable"
                    )

                def submit_scoped(trusted, accepted):
                    def bind(submission):
                        accepted(submission)
                        if submission.accepted and not submission.duplicate and trusted.source.adapter == NAPCAT_CONNECTOR_ID:
                            application.historical_attachments.remember_inbound(trusted)
                        if _on_model_accepted is not None:
                            _on_model_accepted(submission)

                    return application.runtime.submit_event_with_acceptance(
                        trusted, bind, _admitted_model_snapshot=_admitted_model_snapshot,
                    )

                submission = bridge.submit_connector_event(
                    event,
                    submit_scoped,
                    native_server_admission=native_server_admission,
                    native_pdi_admission=native_pdi_admission,
                )
                self._dispatch_self_repair()
                return submission

            def observe_terminal_run(run_id: str) -> None:
                try:
                    if self_repair_dispatcher is not None:
                        self_repair_dispatcher.observe_terminal(run_id)
                finally:
                    if bridge is not None:
                        bridge.release_run(run_id)
                    if knowledge_owner is not None:
                        knowledge_owner.observe_terminal(run_id)

            def agent_task_registry_provider() -> object | None:
                # The gateway creates the local Beichen wait before submitting
                # the external standard tool.  It must resolve the service only
                # after the application composition root is complete.
                if application is None:
                    return None
                runtime_state = getattr(application, "runtime_state", None)
                return getattr(runtime_state, "agent_tasks", None)

            def observe_formal_task(task: FormalTaskReference, context: Any) -> None:
                if application is not None:
                    application.runtime.register_formal_task_dependency(
                        context.run_id,
                        task,
                        generation=context.runtime_generation,
                    )

            def governance_content_apply_owner() -> ContentApplyOwner:
                if application is None:
                    raise ContentApplyTransportError(
                        "beichen.governance.content_apply_unavailable"
                    )
                return ContentApplyOwner(
                    candidate_root=default_governance_candidate_root(
                        self.roots.data_root
                    ),
                    persona_store=application.persona_store,
                    switch_barrier=application.runtime,
                    design_workspace=application.xingshi_design_workspace,
                    on_applied=lambda command: _reconcile_applied_reflection(
                        application, command
                    ),
                )

            start_component = "beichen_application"
            start_diagnostic_code = "beichen.application_construct_failed"
            start_logical_path = None
            self._advance_start_progress(
                "bootstrap.normal.application_construct",
                start_component,
            )
            from .sequence_protocol.workbench_edit_capability import WorkbenchEditGrantProvider

            application = BeichenApplication(
                project_root=self.roots.data_root,
                resource_root=self.roots.resource_root,
                native_conversation_history=lambda: self.conversation_history,
                project_skill_catalog=getattr(self.roots, "project_skill_catalog", None),
                project_skill_owner_person=self._native_owner_person_id,
                history_original_owner=self._native_owner_person_id,
                sovits_dependency_snapshot=self._dependency_snapshot,
                core_config_dir=core_config,
                channel_permit_root=self.roots.channel_permit_root,
                model_asset_root=self.roots.model_asset_root,
                ocr_runtime_root=self.roots.ocr_runtime_root,
                scoped_disclosure=MigrationScopedDisclosure(bridge) if bridge is not None else None,
                outbound_desktop_sender=(
                    (
                        lambda run_id, intent: self._publish_desktop_outbound(
                            bridge,
                            run_id,
                            intent,
                        )
                    )
                    if bridge is not None
                    else None
                ),
                additional_capability_providers=(
                    (
                        XingshiFormalTaskCapabilityProvider(
                            lambda: self.xingshi_formal_artifacts,
                            bridge,
                            notebook_repository_provider=lambda: (
                                application.xingshi_graph.notebook_v3_repository
                                if application is not None else None
                            ),
                        ),
                        XingshiMigrationCapabilityProvider(
                            bridge, lambda kind: capture_owned_json(application, kind)
                        ),
                        YichenGatewayCapabilityProvider(
                            bridge,
                            agent_task_registry_provider=(agent_task_registry_provider),
                            formal_task_observer=observe_formal_task,
                            disclosure_repository_provider=(
                                lambda: (
                                    application.runtime_state.capability_disclosures
                                    if application is not None
                                    else None
                                )
                            ),
                        ),
                        *((KnowledgeTaskCapabilities(knowledge_owner.book_for_tools),
                           XingshiKnowledgeCapabilityProvider(knowledge_owner.store_tool, configurable_fields=True))
                          if knowledge_owner is not None else ()),
                        WorkbenchControlCapabilityProvider(bridge,
                            current_effect_authorizer.authorize_beichen_tool if current_effect_authorizer is not None else None),
                        PublicWebProvider(bridge),
                        PublicMediaProvider(bridge, lambda: application.llm_core_runtime.artifacts,
                            authorize_qq_write=current_effect_authorizer.authorize_tool
                            if current_effect_authorizer is not None else None),
                        ProjectFileReader(lambda: application, bridge),
                        WorkbenchEditGrantProvider(
                            lambda: application.workbench_sequence_edits if application is not None else None,
                            bridge.sequence_edit_issuer, self.shared_services_ready,
                            lambda: application.runtime_state.run_repository if application is not None else None,
                        ),
                        GovernanceCapabilityProvider(
                            bridge,
                            content_apply_owner_provider=(
                                governance_content_apply_owner
                            ),
                        ),
                    )
                    if bridge is not None
                    else (
                        XingshiFormalTaskCapabilityProvider(
                            lambda: self.xingshi_formal_artifacts,
                            notebook_repository_provider=lambda: (
                                application.xingshi_graph.notebook_v3_repository
                                if application is not None else None
                            ),
                        ),
                    )
                ),
                additional_context_providers=(
                    (
                        CognitionRecoveryContextProvider(cognition_recovery_cache),
                        HostFormalMemoryContextProvider(
                            bridge,
                            recovery_active=cognition_recovery_cache.is_active,
                            local_dialogue_context=True,
                        ),
                        HostCognitionContextProvider(
                            bridge,
                            recovery_active=cognition_recovery_cache.is_active,
                        ),
                    )
                    if bridge is not None
                    else ()
                ),
                notebook_active_status_provider=(
                    HostNotebookActiveStatusProvider(bridge)
                    if bridge is not None
                    else None
                ),
                connector_ingress_submitter=(
                    submit_connector_event if bridge is not None else None
                ),
                terminal_run_observer=observe_terminal_run,
                process_observer=activity_publisher.notify if activity_publisher is not None else None,
                live_body_observer=body_publisher.enqueue if body_publisher is not None else None,
                identity_projection_port=(
                    HostIdentityProjectionPort(bridge) if bridge is not None else None
                ),
                governance_projection_port=(
                    HostGovernanceProjectionPort(bridge) if bridge is not None else None
                ),
                capability_effect_authorizer=(
                    current_effect_authorizer.authorize_tool
                    if current_effect_authorizer is not None
                    else None
                ),
                beichen_effect_authorizer=(
                    current_effect_authorizer.authorize_beichen_tool
                    if current_effect_authorizer is not None
                    else None
                ),
                schedule_authority_revalidator=(
                    current_effect_authorizer.authorize_bound_owner_tool
                    if current_effect_authorizer is not None
                    else None
                ),
                schedule_authority_ready=(bridge.registered_authority_ready if bridge is not None else None),
                governance_requester_revalidator=(
                    current_effect_authorizer.verify_requester
                    if current_effect_authorizer is not None
                    else None
                ),
                automatic_tool_approval=(
                    lambda context: bridge.request(
                        context.run_id,
                        "beichen.governance.tool_approval_settings",
                        {},
                    ).get("enabled") is True
                    if bridge is not None
                    else False
                ),
                tool_approval_authority=(
                    lambda context: bridge.request(context.run_id,
                        "beichen.governance.tool_approval_authority", {})
                    if bridge is not None else {}
                ),
                native_host_command_operator=(bridge.verify_host_command_operator if bridge is not None else None),
                recovery_state_provider=cognition_recovery_cache.status,
            )
            if bridge is not None:
                if self._native_owner_person_id is not None:
                    bridge.autonomous_tools = AutonomousToolAdmissions(
                        lambda context: _resolve_autonomous_run_authority(application.schedule_service, context),
                        application.runtime_state.tool_executions.owns_active_granted_execution,
                    )
                def freeze_meme_snapshot(request):
                    producer = request["producer"]
                    if producer is not None:
                        try:
                            return bridge.query_meme_snapshot(producer["run_id"], request)
                        except SidecarHostGatewayError as error:
                            if error.code != "beichen.memes.snapshot_not_found":
                                raise
                        return bridge.request(producer["run_id"], "beichen.memes.snapshot.freeze", request)
                    try:
                        return host_gateway.request(parent_request_id=request["draft_request_id"],
                                                    operation="beichen.memes.snapshot.query", payload=request)
                    except SidecarHostGatewayError as error:
                        if error.code != "beichen.memes.snapshot_not_found":
                            raise
                    return host_gateway.request(parent_request_id=request["draft_request_id"],
                                                operation="beichen.memes.snapshot.freeze", payload=request)
                application.meme_library.bind_native_snapshot_materializer(freeze_meme_snapshot)
                def freeze_generated_chart(request):
                    run_id = request["producer"]["run_id"]
                    try:
                        return bridge.query_generated_chart(run_id, request)
                    except SidecarHostGatewayError as error:
                        if error.code != "beichen.data_chart.generated_not_found":
                            raise
                    return bridge.request(run_id, "beichen.data_chart.generated.freeze", request)
                application.data_chart_service.bind_native_materializer(freeze_generated_chart)
                application.engineering_directory_access.bind_native_attachment_reader(bridge.read_local_borrowed_text)
                application.note_capabilities.bind_native_note_reader(bridge.read_local_note_range)
                application.framework_channel.bind_native_pdi_scope_verifier(bridge.verify_pdi_scope)
                def rebind_pdi_run(record,admission):
                    bridge.rebind_pdi_run(record,admission)
                    application.runtime.notify_execution_readiness()
                application.framework_channel.bind_native_pdi_run_rebinder(rebind_pdi_run)
                def rebind_pdi_feedback(record,admission):
                    bridge.rebind_pdi_workbench_feedback(record,admission)
                    application.runtime.notify_execution_readiness()
                application.framework_channel.bind_native_pdi_feedback_rebinder(rebind_pdi_feedback)
                def execution_ready(event, run_id):
                    if knowledge_event_kind(event) is not None:
                        return knowledge_owner is not None and knowledge_owner.execution_ready(event, run_id)
                    return bridge.pdi_execution_ready(event, run_id)

                application.runtime.bind_execution_readiness(execution_ready)
                self_repair_dispatcher = SelfRepairDispatcher(
                    cache=cognition_recovery_cache,
                    submit_event=lambda event: bridge.submit_connector_event(
                        event, application.runtime.submit_event_with_acceptance
                    ),
                    find_run=application.runtime_state.run_repository.find_by_deduplication_key,
                    get_run=application.runtime_state.run_repository.get,
                    model_route=lambda: _self_repair_chat_route(application),
                )
                bridge.bind_self_repair(
                    lambda run_id: application.runtime_state.run_repository.get(
                        run_id
                    ).root_event,
                    self_repair_dispatcher.observe_tool_result,
                    speech_feedback_path_provider=lambda event: _owned_qq_speech_feedback_path(
                        application, event,
                    ),
                )
            else:
                application.runtime.bind_execution_readiness(lambda event,run_id:
                    knowledge_event_kind(event) is None and not _SidecarYichenHostBridge._is_pdi_event(event))
            application.information_control.bind_final_information_observer(
                lambda information, event_id: _record_cognition_recovery_information(
                    cognition_recovery_cache,
                    information,
                    event_id,
                ),
                strict=True,
            )
            start_diagnostic_code = "beichen.shared_services_prepare_failed"
            self._advance_start_progress(
                "bootstrap.normal.shared_services_prepare",
                start_component,
            )
            if self._bootstrap_effects_gate is not None:
                if self._bootstrap_progress is None:
                    raise RuntimeError("beichen.bootstrap_contracts_unavailable")
                application.bind_bootstrap_contracts(
                    self._bootstrap_effects_gate,
                    self._bootstrap_progress,
                )
            if self._native_conversation_reset_owner_id is not None:
                application.runtime_state.bind_native_conversation_reset_owner(
                    self._native_conversation_reset_owner_id
                )
            elif self._native_owner_person_id is not None:
                # The new normal worker has no consumers from a previous process,
                # even if its numeric worker generation was reused on cold boot.
                application.runtime_state.bind_native_conversation_startup_owner(
                    self._native_owner_person_id
                )
            application.prepare_shared_services()
            if self.roots.channel_permit_root is not None:
                if host_gateway is None or self._bootstrap_effects_gate is None:
                    raise RuntimeError("beichen.channel_authority_supervisor_unavailable")
                store = application.llm_core_runtime.config_store
                channel_mutations = BeichenChannelMutations(host_gateway, store, application.search_channels,
                    publish_model_catalog=application.llm_core_runtime.refresh_channel_catalog)
                store.bind_channel_mutations(channel_mutations)
                application.search_channels.bind_channel_mutations(channel_mutations)
        except BaseException as exc:
            _annotate_start_failure(
                exc,
                diagnostic_code=start_diagnostic_code,
                component_name=start_component,
                logical_path=start_logical_path,
            )
            if application is not None:
                with suppress(BaseException):
                    application.stop()
            raise
        with self._external_sequence_lock:
            self.application = application
            self.yichen_bridge = bridge
            self._channel_mutations = channel_mutations
            self._external_sequence_closed = False
        self._connector_event_submitter = submit_connector_event if bridge is not None else None
        self._knowledge_owner = knowledge_owner
        self._migration_native_gateway = host_gateway
        self._activity_publisher = activity_publisher
        self._live_body_publisher = body_publisher
        self.cognition_recovery_cache = cognition_recovery_cache
        self.self_repair_dispatcher = self_repair_dispatcher
        if isinstance(host_gateway, SidecarHostGateway):
            host_gateway.set_failure_observer(lambda diagnostic: _record_host_gateway_failure(application, diagnostic))
        if self._bootstrap_effects_gate is None:
            try:
                self._prepare_cognition()
            except BaseException:
                with suppress(BaseException):
                    self.stop()
                raise

    def _prepare_cognition(self, *, shared_effects_receipt: str | None = None) -> None:
        application = self.application
        if application is None:
            raise RuntimeError("beichen.bootstrap_contracts_unavailable")
        frontend: Any | None = None
        channel_management: BeichenChannelManagement | None = None
        xingshi_formal_artifacts: XingshiFormalArtifactStore | None = None
        start_component = "beichen_application"
        start_diagnostic_code = "beichen.application_start_failed"
        start_logical_path: str | None = None
        try:
            self._advance_start_progress("bootstrap.normal.application_start", start_component)
            application.start_cognition(shared_effects_receipt=shared_effects_receipt)
            if self._knowledge_owner is not None:
                self._knowledge_owner.retire_previous_worker_runs()
            start_component = "native_frontend"
            start_diagnostic_code = "beichen.frontend_construct_failed"
            self._advance_start_progress(
                "bootstrap.normal.frontend_construct",
                start_component,
            )
            frontend = application.create_native_frontend(
                host="127.0.0.1",
                port=0,
                access_token=secrets.token_hex(32),
                embedded=True,
                event_submitter=self._connector_event_submitter,
            )
            if self.roots.channel_permit_root is not None:
                channel_management = BeichenChannelManagement(
                    application, frontend, self._channel_mutations, self._bootstrap_effects_gate,
                )
            if self._bootstrap_effects_gate is None:
                start_diagnostic_code = "beichen.frontend_start_failed"
                frontend.start()
            start_component = "native_frontend_adapter"
            start_diagnostic_code = "beichen.frontend_adapter_construct_failed"
            self._advance_start_progress(
                "bootstrap.normal.frontend_adapter",
                start_component,
            )
            adapter = NativeFrontendAdapter(application)
            start_component = "xingshi_node_execution"
            start_diagnostic_code = "beichen.xingshi_node_execution_construct_failed"
            self._advance_start_progress(
                "bootstrap.normal.xingshi_node_execution",
                start_component,
            )
            xingshi_node_execution = XingshiNodeExecutionService(
                application.xingshi_design_workspace,
                BeichenNodeCapabilityExecutionAdapter(
                    registry=application.capability_registry,
                    executor=application.capability_executor,
                    persona_store=application.persona_store,
                ),
            )
            start_component = "xingshi_formal_artifacts"
            start_diagnostic_code = "beichen.xingshi_formal_artifacts_construct_failed"
            start_logical_path = (
                "runtime_state/beichen_hub/xingshi_graph/formal_analysis"
            )
            self._advance_start_progress(
                "bootstrap.normal.xingshi_formal_artifacts",
                start_component,
            )
            xingshi_formal_artifacts = XingshiFormalArtifactStore(
                self.roots.data_root
                / "runtime_state"
                / "beichen_hub"
                / "xingshi_graph"
                / "formal_analysis"
            )
            start_component = "conversation_history"
            start_diagnostic_code = "beichen.conversation_history_start_failed"
            start_logical_path = (
                "runtime_state/beichen_hub/conversation_history.sqlite3"
            )
            self._advance_start_progress(
                "bootstrap.normal.conversation_history",
                start_component,
            )
            conversation_history = ConversationHistoryStore(
                self.roots.data_root,
                startup_progress=lambda stage: self._advance_start_progress(
                    stage,
                    "conversation_history",
                ),
            )
        except BaseException as exc:
            _annotate_start_failure(
                exc,
                diagnostic_code=start_diagnostic_code,
                component_name=start_component,
                logical_path=start_logical_path,
            )
            if frontend is not None:
                with suppress(BaseException):
                    frontend.stop()
            if xingshi_formal_artifacts is not None:
                with suppress(BaseException):
                    xingshi_formal_artifacts.close()
            raise
        self._channel_management = channel_management
        self.adapter = adapter
        self.frontend = frontend
        self._frontend_started = self._bootstrap_effects_gate is None
        bridge = self.yichen_bridge
        self.xingshi_migration_tasks = (
            MigrationTaskService(bridge, application.runtime)
            if bridge is not None else None
        )
        self.xingshi_node_execution = xingshi_node_execution
        self.xingshi_formal_artifacts = xingshi_formal_artifacts
        application.agent_runner.bind_formal_terminal_provider(
            lambda context: _formal_long_task_terminal_item(xingshi_formal_artifacts, context),
        )
        self.conversation_history = conversation_history
        artifact_maintenance = FormalArtifactMaintenance(
            xingshi_formal_artifacts.artifact_lifecycle,
            application.task_boundary_pending,
            FormalArtifactRecoveryProbe(
                lifecycle=xingshi_formal_artifacts.artifact_lifecycle,
                run_repository=application.runtime_state.run_repository,
                session_repository=application.runtime_state.agent_sessions,
                response_outbox=application.runtime_state.response_outbox,
                tool_executions=application.runtime_state.tool_executions,
                trace_repository=application.xingshi_graph.trace_repository,
            ),
            diagnostic=lambda code: _record_formal_artifact_diagnostic(application, code),
        )
        self._formal_artifact_maintenance = artifact_maintenance
        artifact_maintenance.start()

    def _dispatch_self_repair(
        self, *, resume: bool = False, readiness: bool = False
    ) -> bool:
        dispatcher = getattr(self, "self_repair_dispatcher", None)
        if dispatcher is None:
            return False
        try:
            gate = getattr(self, "_bootstrap_effects_gate", None)
            if gate is not None:
                gate.require_open()
            return dispatcher.dispatch(resume=resume, readiness=readiness)
        except Exception:
            # A missing configured channel leaves the existing manual repair path
            # available. Dispatch evidence and Hub admission are retained for retry.
            return False

    def _advance_start_progress(self, stage: str, component: str) -> None:
        progress = self._bootstrap_progress
        if progress is not None:
            progress.advance(stage, component=component)

    def stop(self) -> None:
        cleanup_error: BaseException | None = None
        if self._bootstrap_effects_gate is not None:
            self._bootstrap_effects_gate.cancel()
        knowledge_owner, self._knowledge_owner = self._knowledge_owner, None
        if knowledge_owner is not None:
            knowledge_owner.close()
        with self._external_sequence_lock:
            external = self._external_sequence_owner
            furnace = self._furnace_private_owner
            self._furnace_private_owner = None
            shared_mcp = self._shared_mcp_broker
            shared_skills = self._shared_skill_materials
            self._external_sequence_owner = None
            self._shared_mcp_broker = None
            self._shared_skill_materials = None
            self._external_sequence_closed = True
            self._shared_services_granted = False
        if furnace is not None:
            furnace.close()
        if shared_mcp is not None:
            shared_mcp.close()
        if shared_skills is not None:
            shared_skills.close()
        if external is not None:
            external.close()
        maintenance = getattr(self, "_formal_artifact_maintenance", None)
        if maintenance is not None:
            try:
                maintenance.stop()
            except BaseException as exc:
                cleanup_error = exc
        self._formal_artifact_maintenance = None
        artifacts = self.xingshi_formal_artifacts
        body_publisher = getattr(self, "_live_body_publisher", None)
        if body_publisher is not None:
            body_publisher.stop()
        self._live_body_publisher = None
        publisher = getattr(self, "_activity_publisher", None)
        if publisher is not None:
            publisher.stop()
        self._activity_publisher = None
        application = self.application
        frontend = self.frontend
        with self._conversations_lock:
            conversations = tuple(self._conversations.values())
            self._conversations.clear()
        for steps, cancelled, lock in conversations:
            cancelled.set()
            with lock:
                steps.close()
        self.application = None
        self._channel_management = None
        self._channel_mutations = None
        self._connector_event_submitter = None
        self.adapter = None
        self.frontend = None
        frontend_started = self._frontend_started
        self._frontend_started = False
        self.yichen_bridge = None
        if isinstance(self._migration_native_gateway, SidecarHostGateway):
            self._migration_native_gateway.set_failure_observer(None)
        self._migration_native_gateway = None
        self._migration_library_captures.close()
        self._migration_target.close()
        self.xingshi_migration_tasks = None
        self.xingshi_node_execution = None
        self.conversation_history = None
        self.cognition_recovery_cache = None
        self.self_repair_dispatcher = None
        with self._llm_invocations_lock:
            invocations = list(self._llm_invocations.values())
            self._llm_invocations.clear()
        for invocation in invocations:
            try:
                invocation.abandon()
            except BaseException as exc:
                if cleanup_error is None:
                    cleanup_error = exc
        if frontend is not None and frontend_started:
            try:
                frontend.stop()
            except BaseException as exc:
                if cleanup_error is None:
                    cleanup_error = exc
        if application is not None:
            try:
                application.stop()
            except BaseException as exc:
                if cleanup_error is None:
                    cleanup_error = exc
        # In-flight formal tools keep their store until the runtime has drained.
        if artifacts is not None:
            try:
                artifacts.close()
            except BaseException as exc:
                if cleanup_error is None:
                    cleanup_error = exc
        self.xingshi_formal_artifacts = None
        if cleanup_error is not None:
            raise cleanup_error

    def handle_workbench_sequence(self, request, responder, cancelled) -> None:
        from core.shared.sequence_edit_wire import EDIT_OPERATION
        from core.shared.sequence_mcp_wire import MCP_NATIVE_OPERATIONS
        from core.shared.sequence_skill_wire import SKILL_NATIVE_OPERATIONS

        if request.operation == EDIT_OPERATION:
            self._handle_workbench_sequence_edit(request, responder, cancelled)
            return

        if request.operation in SKILL_NATIVE_OPERATIONS:
            self._handle_workbench_skill_material(request, responder, cancelled)
            return

        if request.operation in MCP_NATIVE_OPERATIONS:
            self._handle_workbench_mcp(request, responder, cancelled)
            return
        from .sequence_protocol.external_contract import (
            SequenceAck, SequenceChunk, SequenceDiscover, SequenceLookup, SequenceSubmit,
        )
        from .sequence_protocol.external_owner import ExternalSequenceOwner
        from .sequence_protocol.external_availability import create_external_sequence_availability

        action = request.operation.removeprefix("host.workbench.sequence.")
        contract = {"discover": SequenceDiscover, "submit": SequenceSubmit,
                    "read": SequenceLookup, "cancel": SequenceLookup,
                    "chunk": SequenceChunk, "ack": SequenceAck}.get(action)
        if contract is None or cancelled.is_set():
            responder.complete({"state": "unavailable"})
            return
        try:
            value = contract.model_validate(request.payload)
        except ValueError:
            responder.complete({"state": "rejected", "code": "external_sequence.request_invalid"})
            return
        with self._external_sequence_lock:
            application = self.application
            owner = self._external_sequence_owner
            available = self._shared_services_ready_locked()
        if available and owner is None and action == "discover":
            assert application is not None
            access = create_external_sequence_availability(application.runtime_state, application.sequence_runtime.registry)
            candidate = ExternalSequenceOwner(
                application.sequence_runtime,
                application.data_chart_service,
                availability=lambda protocol, surface: self.shared_services_ready() and access(protocol, surface),
            )
            with self._external_sequence_lock:
                available = self.application is application and self._shared_services_ready_locked()
                if available and self._external_sequence_owner is None:
                    self._external_sequence_owner = candidate
                owner = self._external_sequence_owner if available else None
            if owner is not candidate:
                candidate.close()
        if not available or owner is None:
            responder.complete({"state": "unavailable"})
            return
        result = (owner.discover(value) if action == "discover" else owner.submit(value) if action == "submit"
                  else owner.chunk(value) if action == "chunk" else owner.acknowledge(value) if action == "ack"
                  else owner.lookup(value, cancel=action == "cancel"))
        responder.complete(result)

    def _handle_workbench_skill_material(self, request, responder, cancelled) -> None:
        from .sequence_protocol.shared_skill_materials import SharedSkillMaterials

        with self._external_sequence_lock:
            available = not cancelled.is_set() and self._shared_services_ready_locked()
            if available and self._shared_skill_materials is None:
                self._shared_skill_materials = SharedSkillMaterials(self.application)
            owner = self._shared_skill_materials if available else None
        responder.complete({"state": "unavailable"} if owner is None else
            owner.handle(request.operation.removeprefix("host.workbench.sequence."), request.payload, cancelled))

    def _handle_workbench_sequence_edit(self, request, responder, cancelled) -> None:
        from core.shared.sequence_edit_wire import WorkbenchEditPacket
        from .sequence_protocol.workbench_edits import CAPACITY, CHANGED, DENIED, ORIGINAL_OWNER_REQUIRED

        application, bridge, owner = self.application, self.yichen_bridge, self._native_owner_person_id

        def current():
            return (not cancelled.is_set() and self.application is application and self.yichen_bridge is bridge
                    and self._native_owner_person_id == owner and self.shared_services_ready())

        try:
            model = WorkbenchEditPacket.model_validate(request.payload)
            if application is None or bridge is None or owner != model.scope.owner_person_id or not current():
                raise ValueError("Sequence edit source not current")
            value = application.workbench_sequence_edits.workbench(model.action, model.arguments, model.scope,
                current=current, dispatch_id=model.dispatch_id,
                authorize_issuer=lambda kind, viewer, phase: bridge.sequence_edit_issuer(
                    kind, viewer, dispatch_id=model.dispatch_id, phase=phase))
        except HubRuntimeError as error:
            code = error.code
            value = {"state": "rejected", "code": code if code in {CAPACITY, CHANGED, DENIED, ORIGINAL_OWNER_REQUIRED} else CHANGED}
        except (ValueError, TypeError, RecursionError, UnicodeError, SyntaxError):
            value = {"state": "rejected", "code": DENIED}
        except (OSError, RuntimeError, sqlite3.Error):
            value = {"state": "outcome_unknown"}
        responder.complete(value)

    def _handle_workbench_mcp(self, request, responder, cancelled) -> None:
        from .sequence_protocol.shared_mcp_broker import SharedMcpBroker

        with self._external_sequence_lock:
            available = not cancelled.is_set() and self._shared_services_ready_locked()
            if available and self._shared_mcp_broker is None:
                self._shared_mcp_broker = SharedMcpBroker(self.application, self.yichen_bridge._gateway,
                    native_owner_person=self._native_owner_person_id)
            broker = self._shared_mcp_broker if available else None
        if broker is None:
            responder.complete({"state": "unavailable"})
            return
        responder.complete(broker.handle(request.operation.removeprefix("host.workbench.sequence."), request.payload))

    def handle_shared_channel_fence(self, request, responder, cancelled) -> None:
        if cancelled.is_set() or not self.shared_services_ready():
            responder.fail("beichen.channels.configuration_unavailable", retryable=True)
            return
        self._handle_channel_fence(request, responder, require_shared=True)

    def handle_furnace_private(self, request, responder, cancelled) -> None:
        from .furnace_private import FurnaceError, FurnacePrivateOwner
        from .llm_gateway import LLMGatewayStatus

        with self._external_sequence_lock:
            application = self.application
            if (cancelled.is_set() or not self._shared_services_ready_locked() or application is None
                    or self._channel_mutations is None or self._migration_native_gateway is None):
                responder.fail("furnace.unavailable", retryable=True)
                return
            owner = self._furnace_private_owner
            if owner is None:
                gateway = application.llm_gateway
                owner = self._furnace_private_owner = FurnacePrivateOwner(
                    application.llm_core_runtime, gateway, self._migration_native_gateway,
                    person=lambda: self._native_owner_person_id,
                    ready=lambda: self.shared_services_ready() and gateway.status == LLMGatewayStatus.RUNNING,
                    catalog_ready=self.shared_services_ready,
                    read_model_roles=lambda: application.model_role_settings.get(for_chat_images=True),
                    official_cli=getattr(application, "official_cli_agents", None),
                )
        try:
            responder.complete(owner.dispatch(request.operation, request.payload))
        except FurnaceError as error:
            responder.fail(error.code, retryable=error.retryable)
        except Exception:
            responder.fail("furnace.result_unknown", retryable=False)

    def _handle_channel_fence(self, request, responder, *, require_shared: bool = False) -> None:
        application = self.application
        if request.payload:
            responder.fail("beichen.channels.request_invalid")
        elif application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
        else:
            try:
                store = application.llm_core_runtime.config_store
                search = application.search_channels
                owner = self._channel_mutations
                publication = owner.current_publication() if owner is not None else {
                    **channel_safety_projection(store.load_registered_channels()),
                    **search.safety_projection(search.read_configuration()),
                }
                if require_shared and (owner is None or not self.shared_services_ready()):
                    raise RuntimeError("beichen.channels.configuration_unavailable")
                responder.complete(publication)
            except Exception:
                responder.fail("beichen.channels.configuration_unavailable", retryable=True)

    def handle_project_navigation(self, request, responder, *, generation, fence) -> None:
        from contextlib import contextmanager
        from .sequence_protocol.project_bound_skills import PACKET as BOUND_PACKET
        from .sequence_protocol.project_navigation_owner import PACKET, ProjectNavigationOwner

        application = self.application
        try:
            selector = request.payload.get("action") if isinstance(request.payload, dict) else None
            bound = isinstance(selector, str) and selector.startswith("bound_")
            packet = (BOUND_PACKET if bound else PACKET).validate_python(request.payload)

            @contextmanager
            def current_scope():
                with fence(), self._external_sequence_lock:
                    if (application is None or self.application is not application or self._external_sequence_closed
                            or packet.owner_person_id != self._native_owner_person_id
                            or packet.worker_generation != generation):
                        raise RuntimeError("Native project navigation scope expired")
                    yield

            with current_scope():
                owner = (application.project_bound_skills if bound else
                         ProjectNavigationOwner(application.tool_package_author, application.sequence_resources_access))
                if owner is None:
                    raise RuntimeError("Native project Skill authority unavailable")
            result = owner.dispatch(packet, current_scope)
            with current_scope():
                pass
        except Exception:
            # An unavailable read or acknowledgement is not proof of no effect.
            responder.fail("beichen.sequence.project_navigation_result_unknown", retryable=True)
            return
        responder.complete(result)

    def handle_sequence_repository(self, request, responder, cancelled, *, generation) -> None:
        from .sequence_protocol.repo_install import RepositorySequenceError, SequenceRepositoryOwner

        with self._external_sequence_lock:
            application = self.application
            if application is None or self._external_sequence_closed:
                responder.fail("beichen.sequence.repository_unavailable", retryable=False)
                return
            owner = getattr(self, "_sequence_repository_owner", None)
            if owner is None:
                owner = self._sequence_repository_owner = SequenceRepositoryOwner(application.sequence_protocol_author, generation)
        try:
            result = owner.dispatch(request.payload, cancelled=cancelled)
        except RepositorySequenceError as error:
            responder.fail(error.code, retryable=False)
            return
        except Exception:
            responder.fail("beichen.sequence.repository_result_unknown" if request.payload.get("phase") == "commit"
                           else "beichen.sequence.repository_material_invalid", retryable=False)
            return
        responder.complete(result)

    def handle(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        terminal_responder = _HostAuthorityTerminalResponder(
            responder,
            self.yichen_bridge,
            request.request_id,
        )
        try:
            self._dispatch_request(request, terminal_responder, cancelled)
        except Exception:
            if self.yichen_bridge is not None:
                self.yichen_bridge.release(request.request_id)
            raise
        terminal_responder.publish()

    def _dispatch_request(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        from .framework_channel import FRAMEWORK_OPERATIONS
        from .state_store.response_outbox import FrameworkResponseClaimBusy

        if request.operation == "beichen.channels.fence":
            self._handle_channel_fence(request, responder)
            return

        if request.operation in KNOWLEDGE_OPERATIONS:
            owner, bridge = self._knowledge_owner, self.yichen_bridge
            if owner is None or bridge is None or self.application is None:
                responder.fail("knowledge.beichen_runtime_unavailable", retryable=True)
                return
            try:
                responder.complete(owner.dispatch(
                    request.operation, request.payload,
                    lambda operation, payload: bridge.request_knowledge_host(request.request_id, operation, payload),
                    cancelled=cancelled.is_set,
                ))
            except (KnowledgeError, SidecarHostGatewayError) as exc:
                responder.fail(exc.code)
            return

        if request.operation in CHANNEL_MANAGEMENT_OPERATIONS:
            management = self._channel_management
            if management is None:
                responder.fail("beichen.channels.management_unavailable")
            else:
                try:
                    responder.complete(management.dispatch(request.operation, request.payload, cancelled))
                except (ChannelRegistryError, HubRuntimeError) as error:
                    responder.fail(error.code)
                except (OSError, RuntimeError, ValueError):
                    responder.fail("beichen.channels.configuration_unavailable", retryable=True)
            return

        if request.operation == TARGET_OPERATION:
            if self.application is None or self._migration_native_gateway is None:
                responder.fail("beichen.runtime_not_started", retryable=True)
                return
            try:
                responder.complete(self._migration_target.handle(application=self.application,
                    gateway=self._migration_native_gateway, request_id=request.request_id, payload=request.payload,
                    max_output_bytes=request.max_output_bytes,
                    persona_owner=(ContentApplyOwner(
                        candidate_root=default_governance_candidate_root(self.roots.data_root),
                        persona_store=self.application.persona_store, switch_barrier=self.application.runtime,
                        design_workspace=self.application.xingshi_design_workspace,
                    ) if request.payload.get("action") in {"finish_persona", "persona_readback"} else None)))
            except SidecarHostGatewayError as error:
                responder.fail(error.code)
            except (ValueError, TypeError, KeyError) as error:
                responder.fail("xingshi.migration.persona_active_mode_conflict"
                    if str(error) == "beichen.governance.active_work_mode_delete_forbidden"
                    else "xingshi.migration.target_adapter_required")
            except Exception:
                responder.fail("xingshi.migration.target_pending")
            return

        if request.operation in {LIBRARY_CAPTURE_OPERATION, LIBRARY_STATUS_OPERATION}:
            gateway = self._migration_native_gateway
            if self.application is None or gateway is None:
                responder.fail("beichen.runtime_not_started", retryable=True)
                return
            try:
                if request.operation == LIBRARY_STATUS_OPERATION:
                    responder.complete(self._migration_library_captures.status(request.payload))
                else:
                    responder.complete(self._migration_library_captures.begin(
                        application=self.application, gateway=gateway,
                        request_id=request.request_id, payload=request.payload))
            except SidecarHostGatewayError as error:
                responder.fail(error.code)
            except (ValueError, TypeError):
                responder.fail("xingshi.migration.source_invalid")
            except Exception:
                responder.fail("xingshi.migration.capture_failed")
            return

        if request.operation == MIGRATION_REQUEST_OPERATION:
            service = self.xingshi_migration_tasks
            if service is None:
                responder.fail("beichen.runtime_not_started", retryable=True)
            elif cancelled.is_set():
                responder.fail("xingshi.migration.cancelled")
            else:
                try:
                    responder.complete(service.submit(request.payload))
                except SidecarHostGatewayError as error:
                    responder.fail(error.code)
                except Exception:
                    responder.fail("xingshi.migration.task_admission_unavailable", retryable=True)
            return

        if request.operation in FRAMEWORK_OPERATIONS:
            application = self.application
            if application is None:
                responder.fail("beichen.runtime_not_started", retryable=True)
                return
            try:
                responder.complete(application.framework_channel.handle(request.operation, request.payload))
            except FrameworkResponseClaimBusy:
                if request.operation != "framework.responses.claim":
                    raise
                responder.fail("framework.response_claim_busy", retryable=True)
            except ValueError as error:
                code = str(error)
                responder.fail(code if code.startswith("framework.") and len(code) < 256 else "framework.request_invalid")
            return
        if request.operation == "system.health":
            self._handle_health(responder)
            return
        if request.operation == CONNECTOR_INGRESS_HOST_INSTALL_OPERATION:
            self._handle_connector_ingress_host_install(request, responder)
            return
        if request.operation == AUTONOMOUS_TOOL_CHECK_OPERATION:
            bridge = self.yichen_bridge
            owner = bridge.autonomous_tools if bridge is not None else None
            if owner is None or not is_autonomous_tool_callback(request.request_id):
                responder.fail("conversation.framework.beichen_control_denied")
                return
            try:
                responder.complete(owner.check(request.payload, cancelled=cancelled.is_set))
            except SidecarHostGatewayError as error:
                responder.fail(error.code)
            return
        if request.operation == XINGSHI_NOTICE_OPERATION:
            self._handle_xingshi_notice(request, responder)
            return
        if request.operation == WORKBENCH_TERMINAL_OPERATION:
            self._handle_workbench_terminal(request, responder)
            return
        if request.operation == WORKBENCH_THREAD_RELEASE_DIAGNOSTICS_OPERATION:
            self._handle_workbench_thread_release_diagnostics(request, responder)
            return
        if request.operation == WORKBENCH_SUBMISSION_REJECTED_OPERATION:
            self._handle_workbench_submission_rejected(request, responder)
            return
        if request.operation == CONVERSATION_OPERATION:
            self._handle_conversation(request, responder, cancelled)
            return
        if request.operation == CONVERSATION_SUBMIT_OPERATION:
            self._submit_conversation(request, responder, cancelled)
            return
        if request.operation == CONVERSATION_POLL_OPERATION:
            self._poll_conversation(request, responder)
            return
        if request.operation == "conversation.live_barrier":
            if request.payload or self.application is None:
                responder.fail("beichen.live_barrier_unavailable")
                return
            responder.complete({"sequence": self.application.runtime.live_conversation.barrier()})
            return
        if request.operation == CONVERSATION_DIAGNOSTICS_OPERATION:
            self._handle_conversation_diagnostics(request, responder)
            return
        if request.operation == CONVERSATION_TRACE_OPERATION:
            self._handle_conversation_diagnostics(request, responder, paged=True)
            return
        if request.operation == CONVERSATION_HISTORY_LIST_OPERATION:
            self._handle_conversation_history_list(request, responder)
            return
        if request.operation == CONVERSATION_HISTORY_MESSAGES_OPERATION:
            self._handle_conversation_history_messages(request, responder)
            return
        if request.operation in NATIVE_CONVERSATION_SESSION_OPERATIONS:
            self._handle_native_conversation_session(request, responder)
            return
        if request.operation == COGNITION_RECOVERY_CACHE_STATUS_OPERATION:
            self._handle_cognition_recovery_cache_status(request, responder)
            return
        if request.operation == REPAIR_EVIDENCE_IMPORT_OPERATION:
            self._handle_repair_evidence_import(request, responder)
            return
        if request.operation == COGNITION_RECOVERY_CACHE_ARM_OPERATION:
            self._handle_cognition_recovery_cache_arm(request, responder)
            return
        if request.operation == COGNITION_RECOVERY_CACHE_BEGIN_DRAIN_OPERATION:
            self._handle_cognition_recovery_cache_begin_drain(request, responder)
            return
        if request.operation == COGNITION_RECOVERY_CACHE_CONFIRM_REPLAY_OPERATION:
            self._handle_cognition_recovery_cache_confirm_replay(request, responder)
            return
        if request.operation == COGNITION_RECOVERY_CACHE_CONFIRM_CLOSE_OPERATION:
            self._handle_cognition_recovery_cache_confirm_close(request, responder)
            return
        if request.operation == FRONTEND_EMBED_INFO_OPERATION:
            self._handle_frontend_embed_info(request, responder)
            return
        if request.operation in {SETTINGS_SOVITS_SELECT_OPERATION, SETTINGS_SOVITS_START_OPERATION}:
            self._handle_sovits_local_import(request, responder, cancelled)
            return
        if request.operation in {"meme_library.query", "meme_library.prepare"}:
            self._handle_meme_picker(request, responder)
            return
        if request.operation in {
            SETTINGS_PROMPT_READ_OPERATION,
            SETTINGS_NOTEBOOK_READ_OPERATION,
            SETTINGS_NOTEBOOK_SAVE_OPERATION,
            SETTINGS_WORK_MODE_READ_OPERATION,
            SETTINGS_WORK_MODE_SWITCH_OPERATION,
        }:
            self._handle_settings_projection(request, responder)
            return
        if request.operation == "settings.sequence.skill_reveal":
            self._handle_sequence_skill_reveal(request, responder, cancelled)
            return
        if request.operation == "settings.plugin_channel_catalog.read":
            self._handle_plugin_channel_catalog(request, responder)
            return
        if request.operation in {"settings.sequence.monitoring.read", "settings.sequence.monitoring.rules",
                                  "settings.sequence.monitoring.caller_access"}:
            self._handle_sequence_monitoring_settings(request, responder, cancelled)
            return
        if request.operation == "settings.sequence.edit":
            self._handle_sequence_edit_settings(request, responder, cancelled)
            return
        if request.operation == LLM_SUBMIT_OPERATION:
            self._handle_llm_submit(request, responder)
            return
        if request.operation == LLM_POLL_OPERATION:
            self._handle_llm_poll(request, responder)
            return
        if request.operation == LLM_CANCEL_OPERATION:
            self._handle_llm_cancel(request, responder)
            return
        if request.operation == LLM_CHANNELS_OPERATION:
            self._handle_llm_channels(request, responder)
            return
        if request.operation == LLM_ROLE_STATUS_OPERATION:
            self._handle_llm_role_status(responder)
            return
        if request.operation == XINGSHI_NODE_EXECUTION_OPERATION:
            self._handle_xingshi_node_execution(request, responder, cancelled)
            return
        if request.operation == XINGSHI_FORMAL_BINDING_OPERATION:
            self._handle_xingshi_formal_binding(request, responder)
            return
        if request.operation == BEICHEN_SELF_IDENTITY_NAME_OPERATION:
            self._handle_beichen_self_identity_name(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_HEALTH_UPDATE_OPERATION:
            self._handle_xingshi_formal_health_update(request, responder)
            return
        if request.operation == AUDIT_ARCHIVE_OPERATION:
            self._handle_audit_archive(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_MEMORY_SOURCE_PAGE_OPERATION:
            self._handle_xingshi_formal_memory_source_page(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_MEMORY_SOURCE_READ_OPERATION:
            self._handle_xingshi_formal_memory_source_read(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_NOTEBOOK_BACKUP_OPERATION:
            self._handle_xingshi_formal_notebook_backup(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_REFLECTION_TARGET_OPERATION:
            self._handle_xingshi_formal_reflection_target(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_REFLECTION_TASK_PREVIEW_OPERATION:
            self._handle_xingshi_formal_reflection_task_preview(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_REFLECTION_PREPARE_OPERATION:
            self._handle_xingshi_formal_reflection_prepare(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_REFLECTION_SUBMIT_DRAFT_OPERATION:
            self._handle_xingshi_formal_reflection_submit_draft(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_REFLECTION_GOVERNANCE_OPERATION:
            self._handle_xingshi_formal_reflection_governance(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_TIME_RESOLVE_OPERATION:
            self._handle_xingshi_formal_time_resolve(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_TIME_UPDATE_OPERATION:
            self._handle_xingshi_formal_time_update(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_TIME_LOCK_OPERATION:
            self._handle_xingshi_formal_time_lock(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_TIME_RECOVER_FROM_HISTORY_OPERATION:
            self._handle_xingshi_formal_time_recover_from_history(
                request,
                responder,
            )
            return
        if request.operation == XINGSHI_FORMAL_PREPARE_OPERATION:
            self._handle_xingshi_formal_prepare(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_SUBMIT_OPERATION:
            self._handle_xingshi_formal_submit(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_POLL_OPERATION:
            self._handle_xingshi_formal_poll(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_FAILURE_DIAGNOSTIC_OPERATION:
            self._handle_xingshi_formal_failure_diagnostic(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_CANCEL_OPERATION:
            self._handle_xingshi_formal_cancel(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_ARTIFACT_PUT_CHUNK_OPERATION:
            self._handle_xingshi_formal_artifact_put_chunk(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_ARTIFACT_SEAL_OPERATION:
            self._handle_xingshi_formal_artifact_seal(request, responder)
            return
        if request.operation == XINGSHI_FORMAL_ARTIFACT_READ_CHUNK_OPERATION:
            self._handle_xingshi_formal_artifact_read_chunk(request, responder)
            return
        if request.operation == CONTENT_APPLY_OPERATION:
            self._handle_governance_content_apply(request, responder)
            return
        if request.operation == CONTENT_FREEZE_OPERATION:
            self._handle_governance_content_freeze(request, responder)
            return
        if request.operation == CONTENT_READ_OPERATION:
            self._handle_governance_content_read(request, responder)
            return
        responder.fail("sidecar.operation_unsupported")

    def _handle_governance_content_freeze(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        payload = request.payload
        kind = payload.get("kind")
        work_mode_title = None
        basic_persona = None
        if kind == "persona_update" and set(payload) == {"kind", "basic_persona"}:
            basic_persona = payload.get("basic_persona")
            personality = work_mode_id = work_mode_prompt = None
            if not isinstance(basic_persona, dict):
                responder.fail("beichen.governance.candidate_input_invalid.basic_persona.object_required")
                return
        elif kind == "persona_update" and set(payload) == {"kind", "personality"}:
            personality = payload.get("personality")
            work_mode_id = None
            work_mode_prompt = None
            if not isinstance(personality, str):
                responder.fail("beichen.governance.candidate_input_invalid")
                return
        elif kind == "work_mode_update" and set(payload) in (
            {"kind", "work_mode_id", "work_mode_prompt"},
            {"kind", "work_mode_id", "work_mode_prompt", "work_mode_title"},
        ):
            personality = None
            work_mode_id = payload.get("work_mode_id")
            work_mode_prompt = payload.get("work_mode_prompt")
            work_mode_title = payload.get("work_mode_title")
            if (
                not isinstance(work_mode_id, int)
                or not isinstance(work_mode_prompt, str)
                or (
                    work_mode_title is not None and not isinstance(work_mode_title, str)
                )
            ):
                responder.fail("beichen.governance.candidate_input_invalid")
                return
        else:
            responder.fail("beichen.governance.candidate_input_invalid")
            return
        try:
            owner = ContentApplyOwner(
                candidate_root=default_governance_candidate_root(self.roots.data_root),
                persona_store=application.persona_store,
                switch_barrier=application.runtime,
                design_workspace=application.xingshi_design_workspace,
            )
            frozen = owner.freeze_candidate(
                kind=kind,
                personality=personality,
                work_mode_id=work_mode_id,
                work_mode_prompt=work_mode_prompt,
                work_mode_title=work_mode_title,
                basic_persona=basic_persona,
            )
        except (TypeError, ValueError) as error:
            from .governance.content_apply import safe_candidate_error

            responder.fail(safe_candidate_error(error))
            return
        except OSError:
            responder.fail("beichen.governance.candidate_storage_unavailable")
            return
        responder.complete(frozen)

    def _handle_governance_content_read(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        payload = request.payload
        if set(payload) != {
            "candidate_ref",
            "candidate_sha256",
            "candidate_byte_length",
        }:
            responder.fail("beichen.governance.candidate_input_invalid")
            return
        try:
            owner = ContentApplyOwner(
                candidate_root=default_governance_candidate_root(self.roots.data_root),
                persona_store=application.persona_store,
                switch_barrier=application.runtime,
                design_workspace=application.xingshi_design_workspace,
            )
            content = owner.read_frozen_candidate(
                candidate_ref=payload["candidate_ref"],
                candidate_sha256=payload["candidate_sha256"],
                candidate_byte_length=payload["candidate_byte_length"],
            )
        except (KeyError, TypeError, ValueError):
            responder.fail("beichen.governance.candidate_read_unavailable")
            return
        responder.complete(content)

    def _handle_governance_content_apply(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            command = parse_governance_apply_command(request.payload)
            owner = ContentApplyOwner(
                candidate_root=default_governance_candidate_root(self.roots.data_root),
                persona_store=application.persona_store,
                switch_barrier=application.runtime,
                design_workspace=application.xingshi_design_workspace,
                on_applied=lambda command: _reconcile_applied_reflection(
                    application, command
                ),
            )
            receipt = owner.execute(command)
        except ContentApplyTransportError as error:
            responder.fail(error.code, retryable=error.retryable)
            return
        responder.complete(receipt.model_dump(mode="json"))

    def _handle_connector_ingress_host_install(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        bridge = self.yichen_bridge
        if bridge is None or set(request.payload) != {"parent_request_id"}:
            responder.fail("sidecar.host_gateway_context_invalid")
            return
        parent_request_id = request.payload.get("parent_request_id")
        if not isinstance(parent_request_id, str):
            responder.fail("sidecar.host_gateway_context_invalid")
            return
        try:
            bridge.install_connector_ingress(parent_request_id)
            publisher = getattr(self, "_activity_publisher", None)
            if publisher is not None:
                publisher.start()
            body_publisher = getattr(self, "_live_body_publisher", None)
            if body_publisher is not None:
                body_publisher.start()
        except SidecarHostGatewayError as error:
            responder.fail(str(error))
            return
        responder.complete({"installed": True})
        self._dispatch_self_repair(resume=True)

    def _handle_xingshi_notice(
        self, request: SidecarRequest, responder: SidecarResponder
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            notice = XingshiNotice.model_validate(request.payload)
        except ValueError:
            responder.fail("beichen.xingshi.notice_invalid")
            return
        try:
            bridge = self.yichen_bridge
            if bridge is None:
                responder.fail("sidecar.host_gateway_context_unavailable", retryable=True)
                return
            frozen_boundary_text = None
            if notice.kind in TASK_BOUNDARY_KINDS:
                existing = application.task_boundary_pending.existing_delivery_render(notice)
                if existing is not None:
                    frozen_boundary_text, text_hash = existing
                    if frozen_boundary_text is None:
                        history = self.conversation_history
                        if history is None:
                            raise TaskBoundaryPendingError("beichen.xingshi.boundary_history_unavailable")
                        frozen_boundary_text = history.system_message_text(
                            workspace_id=DESKTOP_HISTORY_WORKSPACE, actor_id=notice.actor_id,
                            session_id=task_boundary_history_session(notice.actor_id, notice.workspace_id),
                            message_id=f"xingshi-boundary:{notice.notice_id}",
                        )
                    if frozen_boundary_text is None or hashlib.sha256(frozen_boundary_text.encode("utf-8")).hexdigest() != text_hash:
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_frozen_history_missing")
            def submit_notice(event: InboundEvent, acceptance: Any) -> SubmissionResult:
                if notice.kind in TASK_BOUNDARY_KINDS:
                    scope = event.source.metadata.get(CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA)
                    if (
                        not is_trusted_xingshi_task_boundary(event)
                        or not isinstance(scope, dict)
                        or scope.get("owner_id") != notice.actor_id
                        or scope.get("workspace_id") != notice.workspace_id
                    ):
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_scope_invalid")
                    history = self.conversation_history
                    if history is None:
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_history_unavailable")
                    text = "\n".join(part.text for part in event.payload.content if isinstance(part, TextContentPart))
                    application.task_boundary_pending.prepare(notice, text, trusted_scope_validated=True)
                    frozen = application.task_boundary_pending.existing_delivery_render(notice)
                    if frozen is None:
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_frozen_history_missing")
                    retained_text, retained_hash = frozen
                    if retained_text is None:
                        retained_text = history.system_message_text(
                            workspace_id=DESKTOP_HISTORY_WORKSPACE, actor_id=notice.actor_id,
                            session_id=task_boundary_history_session(notice.actor_id, notice.workspace_id),
                            message_id=f"xingshi-boundary:{notice.notice_id}",
                        )
                    if retained_text is None or hashlib.sha256(retained_text.encode("utf-8")).hexdigest() != retained_hash:
                        raise TaskBoundaryPendingError("beichen.xingshi.boundary_frozen_history_missing")
                    # A concurrent first delivery may have frozen a prior rules
                    # version after our preflight read. Admit that exact payload.
                    if retained_text != text:
                        event = build_xingshi_notice_event(notice, frozen_boundary_text=retained_text).model_copy(
                            update={"source": event.source},
                        )
                    text = retained_text
                    history.record_message(
                        workspace_id=DESKTOP_HISTORY_WORKSPACE,
                        actor_id=notice.actor_id,
                        session_id=task_boundary_history_session(notice.actor_id, notice.workspace_id),
                        message_id=f"xingshi-boundary:{notice.notice_id}",
                        request_id=f"xingshi-boundary:{notice.notice_id}",
                        role="system", text=text, attachments=[],
                        blocks=[{"kind": "text", "text": text}],
                        created_at_unix_ms=notice.recorded_at_unix_ms,
                    )
                return application.runtime.submit_event_with_acceptance(event, acceptance)

            submission = bridge.submit_connector_event(
                build_xingshi_notice_event(notice, frozen_boundary_text=frozen_boundary_text),
                submit_notice,
            )
            if not submission.accepted:
                responder.fail("beichen.xingshi.notice_not_accepted", retryable=True)
                return
            if notice.kind in TASK_BOUNDARY_KINDS:
                application.task_boundary_pending.mark_ready(notice)
                if notice.kind == "task_boundary_end":
                    maintenance = getattr(self, "_formal_artifact_maintenance", None)
                    if maintenance is not None:
                        maintenance.record_admitted_completion(notice.notice_id)
                    elif self.xingshi_formal_artifacts is not None:
                        try:
                            for evidence in application.task_boundary_pending.completion_candidates(notice_id=notice.notice_id, limit=1):
                                self.xingshi_formal_artifacts.artifact_lifecycle.record_completion(evidence)
                        except Exception:
                            _record_formal_artifact_diagnostic(application,
                                "xingshi.formal.artifact_completion_registration_retry_required")
            if notice.kind == "repair_completed" and self.self_repair_dispatcher is not None:
                self.self_repair_dispatcher.acknowledge_completion(
                    notice.data, str(submission.run_id)
                )
        except (
            HubRuntimeError, CognitionRecoveryCacheError, SidecarHostGatewayError,
            ConversationHistoryStoreError, TaskBoundaryPendingError,
        ) as error:
            responder.fail(
                getattr(error, "code", "beichen.xingshi.notice_delivery_failed"),
                retryable=True,
            )
            return
        except ValueError:
            responder.fail("beichen.xingshi.notice_invalid")
            return
        responder.complete({
            "notice_id": notice.notice_id,
            "accepted": True,
            "duplicate": submission.duplicate,
            "notification_run_id": str(submission.run_id),
            "current_status": str(submission.current_status),
        })

    def _handle_workbench_submission_rejected(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        from .agent_tasks.workbench_rejection import (
            record_workbench_submission_rejection,
        )

        if self.application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        delivery: WorkbenchFeedbackDelivery | None = None
        try:
            rejection_payload=dict(request.payload)
            rejection_payload.pop("native_feedback_ref",None)
            receipt = record_workbench_submission_rejection(self.application,rejection_payload)
            task_service = _agent_task_service(self.application)
            if task_service is None:
                raise HubRuntimeError(
                    "beichen.agent_task_service_unavailable",
                    "Beichen agent task feedback service is unavailable.",
                    retryable=True,
                )
            task = task_service.get_task(receipt["local_task_id"])
            if task is None:
                raise HubRuntimeError(
                    "beichen.agent_task_not_found",
                    "The local Workbench task binding was not found.",
                    retryable=True,
                )
            if has_pending_workbench_feedback(task):
                delivery = self._deliver_workbench_feedback_with_host_authority(
                    request,
                    self.application,
                    task_service,
                    task,
                )
        except ValueError:
            responder.fail(
                "beichen.workbench_submission_rejection_invalid", retryable=False
            )
            return
        except SidecarHostGatewayError as error:
            responder.fail(
                (
                    "beichen.tool_gateway_busy"
                    if error.code == "sidecar.host_gateway_busy"
                    else "beichen.workbench_submission_rejection_delivery_failed"
                ),
                retryable=True,
            )
            return
        except HubRuntimeError as error:
            responder.fail(error.code, retryable=error.retryable)
            return
        except Exception:
            responder.fail(
                "beichen.workbench_submission_rejection_delivery_failed",
                retryable=True,
            )
            return
        if delivery is not None:
            receipt = {
                **receipt,
                "post_ack_release": delivery.post_ack_release.as_dict(),
            }
            if delivery.post_ack_release.status == "failed":
                _record_agent_task_delivery_event(
                    self.application,
                    name="agent_task.workbench_post_ack_release_failed",
                    severity="warning",
                    payload={
                        "task_id": receipt["local_task_id"],
                        "owner_run_id": getattr(task, "owner_run_id", None),
                        "error_code": delivery.post_ack_release.error_code,
                    },
                )
        responder.complete(receipt)

    def _handle_workbench_terminal(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = _validate_workbench_terminal_payload(request.payload)
            task_service = _agent_task_service(application)
            if task_service is None:
                raise HubRuntimeError(
                    "beichen.agent_task_service_unavailable",
                    "Beichen agent task feedback service is unavailable.",
                    retryable=True,
                )
            task = task_service.get_task(payload["local_task_id"])
            if task is None:
                raise HubRuntimeError(
                    "beichen.agent_task_not_found",
                    "The local Workbench task binding was not found.",
                    retryable=True,
                )
            if (
                task.owner_run_id != payload["owner_run_id"]
                or task.logical_work_thread_ref != payload["logical_work_thread_ref"]
            ):
                raise ValueError("Workbench terminal ownership does not match")
            task = task_service.settle_workbench_terminal(
                task.task_id,
                terminal_disposition=payload["terminal_disposition"],
                result_summary=payload["result_summary"],
                failure_summary=payload["failure_summary"],
                business_target_ref=payload["business_target_ref"],
                finished_at=payload["finished_at"],
            )
            delivery = self._deliver_workbench_feedback_with_host_authority(
                request,
                application,
                task_service,
                task,
            )
        except (ValidationError, ValueError):
            _record_agent_task_delivery_event(
                application,
                name="agent_task.workbench_terminal_rejected",
                severity="warning",
                payload={
                    "reason": "invalid_envelope",
                    "request_id": request.request_id,
                },
            )
            responder.fail("beichen.workbench_terminal_invalid")
            return
        except SidecarHostGatewayError as error:
            responder.fail(
                (
                    "beichen.tool_gateway_busy"
                    if error.code == "sidecar.host_gateway_busy"
                    else "beichen.workbench_terminal_submit_failed"
                ),
                retryable=True,
            )
            return
        except HubRuntimeError as error:
            responder.fail(
                _workbench_terminal_public_failure(error.code),
                retryable=error.retryable,
            )
            return
        except Exception:
            responder.fail("beichen.workbench_terminal_submit_failed", retryable=True)
            return
        if delivery.post_ack_release.status == "failed":
            _record_agent_task_delivery_event(
                application,
                name="agent_task.workbench_post_ack_release_failed",
                severity="warning",
                payload={
                    "task_id": payload["local_task_id"],
                    "owner_run_id": payload["owner_run_id"],
                    "error_code": delivery.post_ack_release.error_code,
                },
            )
        responder.complete(
            {
                "local_task_id": payload["local_task_id"],
                "report_ref": payload["report_ref"],
                "event_id": delivery.submission.event_id,
                "accepted": True,
                "post_ack_release": delivery.post_ack_release.as_dict(),
            }
        )

    def _handle_workbench_thread_release_diagnostics(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        payload = request.payload
        if application is None:
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.logical_work_threads_unavailable",
                )
            )
            return
        if (
            not isinstance(payload, dict)
            or set(payload)
            != {
                "schema_version",
                "local_task_id",
                "owner_run_id",
                "logical_work_thread_ref",
            }
            or payload.get("schema_version") != 1
            or not isinstance(payload.get("local_task_id"), str)
            or re.fullmatch(r"batk_[0-9a-f]{32}", payload["local_task_id"])
            is None
            or not isinstance(payload.get("owner_run_id"), str)
            or not payload["owner_run_id"]
            or len(payload["owner_run_id"]) > 128
        ):
            responder.fail("beichen.workbench_thread_diagnostics_invalid")
            return
        try:
            expected_ref = LogicalWorkThreadRef.model_validate(
                payload.get("logical_work_thread_ref")
            )
        except ValidationError:
            responder.fail("beichen.workbench_thread_diagnostics_invalid")
            return
        task_service = _agent_task_service(application)
        if task_service is None:
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.agent_task_service_unavailable",
                )
            )
            return
        try:
            task = task_service.get_task(payload["local_task_id"])
        except Exception:
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.agent_task_service_unavailable",
                )
            )
            return
        if task is None:
            responder.complete(
                _workbench_thread_release_projection(
                    "not_found", error_code="beichen.agent_task_not_found"
                )
            )
            return
        if (
            getattr(task, "owner_run_id", None) != payload["owner_run_id"]
            or getattr(task, "logical_work_thread_ref", None) != expected_ref
        ):
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.workbench_feedback_thread_conflict",
                )
            )
            return
        runtime_state = getattr(application, "runtime_state", None)
        threads = getattr(runtime_state, "logical_work_threads", None)
        read_thread = getattr(threads, "thread_for_run", None)
        if not callable(read_thread):
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.logical_work_threads_unavailable",
                )
            )
            return
        try:
            thread = read_thread(payload["owner_run_id"])
        except HubRuntimeError as error:
            responder.complete(
                _workbench_thread_release_projection(
                    "not_found" if error.code == HUB_WORK_THREAD_NOT_FOUND else "unavailable",
                    error_code=(
                        "beichen.workbench_feedback_thread_not_found"
                        if error.code == HUB_WORK_THREAD_NOT_FOUND
                        else "beichen.logical_work_threads_unavailable"
                    ),
                )
            )
            return
        except Exception:
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.logical_work_threads_unavailable",
                )
            )
            return
        if getattr(thread, "ref", None) != expected_ref:
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.workbench_feedback_thread_conflict",
                )
            )
            return
        status = getattr(getattr(thread, "status", None), "value", None)
        release_requested = getattr(thread, "release_requested", None)
        if status not in {item.value for item in LogicalWorkThreadStatus} or not isinstance(
            release_requested, bool
        ):
            responder.complete(
                _workbench_thread_release_projection(
                    "unavailable",
                    error_code="beichen.logical_work_threads_unavailable",
                )
            )
            return
        responder.complete(
            _workbench_thread_release_projection(
                "released"
                if status == LogicalWorkThreadStatus.RELEASED.value
                else "pending",
                thread_status=status,
                release_requested=release_requested,
            )
        )

    def _deliver_workbench_feedback_with_host_authority(
        self,
        request: SidecarRequest,
        application: Any,
        task_service: Any,
        task: Any,
    ) -> WorkbenchFeedbackDelivery:
        """Deliver feedback while preserving only the matching Desktop authority."""

        bridge = getattr(self, "yichen_bridge", None)
        from .agent_tasks.workbench_delivery import owner_event_for_task
        from .framework_pdi import admission_ack_for
        owner_event=owner_event_for_task(application,task)
        if owner_event is not None and admission_ack_for(owner_event) is not None:
            from .connectors.framework import _NativePdiWorkbenchFeedbackAdmission
            reference=request.payload.get("native_feedback_ref")
            if (bridge is None or not isinstance(reference,str) or len(reference)!=32
                    or any(c not in "0123456789abcdef" for c in reference)):
                raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
            admission=_NativePdiWorkbenchFeedbackAdmission(reference,task.task_id,task.owner_run_id,owner_event)
            def submit_pdi_feedback(event,check,accepted):
                def submit(trusted,bind):
                    def bound(result):
                        bind(result)
                        if accepted is not None: accepted(result)
                    return application.runtime.submit_event_with_acceptance(trusted,on_accepted=bound,
                        continuation_source_run_id=task.owner_run_id,_trusted_workbench_feedback=check)
                return bridge.submit_connector_event(event,submit,native_pdi_workbench_feedback=admission,record_activity=False)
            delivered=deliver_workbench_feedback(application,task_service,task,_pdi_submit=submit_pdi_feedback,_owner_event=owner_event)
            application.runtime.notify_execution_readiness()
            return delivered
        if bridge is not None:
            bridge.begin(request.request_id)
        keep_run_authority = False

        def bind_accepted_run(submission: SubmissionResult) -> None:
            nonlocal keep_run_authority
            if bridge is None or not (submission.accepted or submission.duplicate):
                return
            bridge.bind_run(str(submission.run_id), request.request_id)
            keep_run_authority = True

        try:
            return deliver_workbench_feedback(
                application,
                task_service,
                task,
                on_accepted=bind_accepted_run,
                _owner_event=owner_event,
            )
        finally:
            if bridge is not None:
                if keep_run_authority:
                    bridge.release(request.request_id)
                else:
                    bridge.end(request.request_id)

    def _handle_native_conversation_session(
        self, request: SidecarRequest, responder: SidecarResponder,
    ) -> None:
        store = self.conversation_history
        gate = self._bootstrap_effects_gate
        if store is None or gate is None:
            responder.fail("beichen.conversation_session_source_unavailable", retryable=True)
            return
        payload = request.payload
        # Only the authenticated native host pipe can submit this operation. Its
        # desktop controller injects the current owner and source, not the UI.
        owner = payload.get("actor_id")
        reset_owner = self._native_conversation_reset_owner_id
        if (payload.keys() != {"actor_id", "source_workspace_id", "worker_generation", "request"}
            or not _valid_identifier(owner) or (reset_owner is not None and reset_owner != owner)
            or type(payload["worker_generation"]) is not int
            or payload["worker_generation"] != gate.snapshot().worker_generation):
            responder.fail("beichen.conversation_session_denied")
            return
        try:
            gate.require_open()
            operation = request.operation.removeprefix("conversation.session_")
            data = payload["request"]
            scope = {"source_workspace_id": payload["source_workspace_id"], "actor_id": owner}
            if operation == "list":
                result = store.list_native_sessions(**scope, request=data)
            elif operation == "admit":
                if not isinstance(data, dict) or data.keys() != {"session_id"}:
                    raise ValueError("beichen.conversation_session_invalid")
                store.require_open_native_session(**scope, session_id=data["session_id"])
                result = {"admitted": True}
            elif operation == "attachment_admit":
                if not isinstance(data, dict) or data.keys() != {"session_id", "request_id", "attachment_id"}:
                    raise ValueError("beichen.conversation_session_invalid")
                store.require_native_message_attachment(**scope, **data)
                result = {"admitted": True}
            elif operation == "citations":
                if not isinstance(data, dict) or data.keys() != {"session_id", "request_id", "text_sha256"}:
                    raise ValueError("beichen.conversation_session_invalid")
                result = {"citations": store.native_public_citations(**scope, **data)}
            else:
                result = store.mutate_native_session(**scope, operation=operation, request=data)
                if operation == "close" and self.application is not None:
                    self.application.capability_executor.revoke_public_web_approval(
                        scope["actor_id"], scope["source_workspace_id"], result["session"]["session"]["conversation_id"],
                    )
                    self.application.historical_attachments.revoke_native_history(
                        scope["actor_id"], scope["source_workspace_id"], result["session"]["session"]["conversation_id"],
                    )
            responder.complete(result)
        except ConversationHistoryStoreError as error:
            if error.beichen_requires_repair:
                raise
            responder.fail("beichen.conversation_session_source_unavailable", retryable=error.retryable)
        except ValueError as error:
            responder.fail(str(error))
        except Exception:
            responder.fail("beichen.conversation_session_source_unavailable", retryable=True)

    def _handle_conversation_history_list(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        store = self.conversation_history
        if store is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            query = _validate_history_query(request.payload, include_session=False)
            responder.complete(store.list_sessions(**query))
        except ConversationHistoryStoreError as error:
            if error.beichen_requires_repair:
                raise
            responder.fail(error.code, retryable=error.retryable)
        except ValueError as error:
            responder.fail(str(error))
        except Exception:
            responder.fail("beichen.conversation_history_unavailable", retryable=True)

    def _handle_conversation_history_messages(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        store = self.conversation_history
        if store is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            query = _validate_history_query(request.payload, include_session=True)
            result = store.list_messages(**query)
            debug_query = {
                **query,
                "current_workspace_id": request.payload.get("current_workspace_id"),
            }
            responder.complete(_conversation_history_debug_view(self.application, debug_query, result))
        except ConversationHistoryStoreError as error:
            if error.beichen_requires_repair:
                raise
            responder.fail(error.code, retryable=error.retryable)
        except ValueError as error:
            responder.fail(str(error))
        except Exception:
            responder.fail("beichen.conversation_history_unavailable", retryable=True)

    def _handle_xingshi_node_execution(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        service = self.xingshi_node_execution
        if service is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        bridge = self.yichen_bridge
        if bridge is not None:
            try:
                bridge.begin(request.request_id)
            except SidecarHostGatewayError:
                responder.fail("beichen.tool_gateway_busy", retryable=True)
                return
        try:
            execution_request = XingshiNodeExecutionRequest.model_validate(
                request.payload
            )
            result = service.execute(
                execution_request,
                cancellation_check=cancelled.is_set,
            )
            responder.complete(result.model_dump(mode="json"))
        except ValidationError:
            responder.fail("xingshi.node_request_invalid")
        except Exception:
            responder.fail("xingshi.node_execution_failed", retryable=True)
        finally:
            if bridge is not None:
                bridge.end(request.request_id)

    def _handle_xingshi_formal_health_update(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            has_debug_channel = "debug_channel" in request.payload
            health_payload = {key: value for key, value in request.payload.items() if key != "debug_channel"}
            report = XingshiFormalHealthUpdate.model_validate(health_payload)
            result = application.update_xingshi_formal_health(report)
            if has_debug_channel:
                try:
                    result = {**result, "debug_channel": application.process_xingshi_debug_channel(request.payload["debug_channel"])}
                except Exception:
                    # Optional diagnostics never reject an accepted formal health report.
                    result = {**result, "debug_channel": application.xingshi_debug_channel_settings()}
            responder.complete(result)
            if report.postgres_ready:
                self._dispatch_self_repair(readiness=True)
        except ValidationError:
            responder.fail("xingshi.formal.health_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.health_request_invalid"
            )
        except Exception:
            responder.fail(
                "xingshi.formal.health_update_failed",
                retryable=True,
            )

    def _handle_audit_archive(self, request: SidecarRequest, responder: SidecarResponder) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            query = AuditArchiveRequest.model_validate(request.payload)
            # The owner comes from supervised bootstrap, not an actor string in
            # an archived event. Workspace/receipt authority is injected only by
            # the authenticated native controller over the existing transport.
            if (self._native_conversation_reset_owner_id != query.current_owner_person_id
                    or self._bootstrap_effects_gate is None
                    or self._bootstrap_effects_gate.snapshot().worker_generation != query.current_worker_generation):
                raise ValueError("audit_archive.scope_mismatch")
            self._bootstrap_effects_gate.require_open()
            service = AuditArchiveService(
                application.runtime_evidence.trace_database,
                application.runtime_state.information_control, application.experience_journal,
                owner_id=self._native_conversation_reset_owner_id, workspace_id=query.current_workspace_id,
            )
            responder.complete(service.handle(query))
        except ValidationError:
            responder.fail("audit_archive.request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(code if code.startswith("audit_archive.") and len(code) < 128 else "audit_archive.source_corrupt")
        except Exception:
            responder.fail("audit_archive.unavailable", retryable=True)

    def _handle_xingshi_formal_memory_source_page(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            page_request = XingshiFormalMemorySourcePageRequest.model_validate(
                request.payload
            )
            page = application.experience_journal.source_page(
                cursor=page_request.cursor,
                limit=page_request.limit,
            )
            responder.complete(
                {
                    "schema_version": 1,
                    "source": "m01_experience_journal",
                    "page": page.model_dump(mode="json"),
                }
            )
        except ValidationError:
            responder.fail("xingshi.formal.memory_source_request_invalid")
        except Exception:
            responder.fail(
                "xingshi.formal.memory_source_unavailable",
                retryable=True,
            )

    def _handle_xingshi_formal_memory_source_read(
        self, request: SidecarRequest, responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = XingshiFormalMemorySourceReadRequest.model_validate(request.payload)
            fragment = application.experience_journal.read_payload_fragment(
                **payload.model_dump(exclude={"schema_version"}),
            )
            responder.complete({
                "schema_version": 1, "source": "m01_experience_journal",
                "fragment": fragment.model_dump(mode="json"),
            })
        except (ValidationError, ValueError):
            responder.fail("xingshi.formal.memory_source_request_invalid")
        except HubRuntimeError as exc:
            responder.fail(exc.code, retryable=False)
        except Exception:
            responder.fail("xingshi.formal.memory_source_unavailable", retryable=True)

    def _handle_xingshi_formal_notebook_backup(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = _NotebookMonthlyBackupRequest.model_validate(request.payload)
            workspace_digest = hashlib.sha256(
                payload.workspace_id.encode("utf-8")
            ).hexdigest()[:24]
            backup_directory = (
                self.roots.data_root
                / "backups"
                / "xingshi_notebook_v3"
                / workspace_digest
            )
            with self._notebook_backup_lock:
                result = _run_idempotent_notebook_monthly_backup(
                    application.xingshi_graph.notebook_v3_repository,
                    backup_directory,
                    payload,
                    target_id=f"notebook_monthly_{workspace_digest}",
                )
            responder.complete(result)
        except ValidationError:
            responder.fail("xingshi.formal.notebook_backup_request_invalid")
        except (OSError, RuntimeError, ValueError):
            responder.fail("xingshi.formal.notebook_backup_failed")
        except Exception:
            responder.fail("xingshi.formal.notebook_backup_failed", retryable=True)

    def _handle_xingshi_formal_reflection_target(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = XingshiReflectionTargetRequest.model_validate(request.payload)
            receipt = application.xingshi_graph.notebook_v3_repository.inspect_reflection_target(
                payload.model_dump(mode="json")
            )
            responder.complete(receipt)
        except ValidationError:
            responder.fail("xingshi.formal.reflection_target_request_invalid")
        except ValueError as error:
            responder.fail(str(error))
        except RuntimeError as error:
            responder.fail(str(error))
        except Exception:
            responder.fail("xingshi.formal.reflection_target_failed", retryable=True)

    def _handle_xingshi_formal_reflection_task_preview(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = XingshiReflectionTaskPreviewRequest.model_validate(
                request.payload
            )
            receipt = application.xingshi_graph.notebook_v3_repository.inspect_reflection_task_preview(
                payload.model_dump(mode="json")
            )
            responder.complete(receipt)
        except ValidationError:
            responder.fail("xingshi.formal.reflection_preview_request_invalid")
        except (ValueError, RuntimeError) as error:
            responder.fail(str(error))
        except Exception:
            responder.fail("xingshi.formal.reflection_preview_failed", retryable=True)

    def _handle_xingshi_formal_reflection_prepare(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        artifacts = self.xingshi_formal_artifacts
        if application is None or artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = XingshiReflectionPrepareRequest.model_validate(request.payload)
            evidence = None
            if payload.evidence_artifact is not None:
                evidence_value = artifacts.load_transfer_json(
                    payload.evidence_artifact,
                    expected_kind="reflection_evidence_bundle",
                )
                evidence = XingshiReflectionEvidenceBundle.model_validate(
                    evidence_value
                ).model_dump(mode="json")
            request_value = payload.model_dump(
                mode="json", exclude={"evidence_artifact"}
            )
            receipt = (
                application.xingshi_graph.notebook_v3_repository.prepare_reflection(
                    request_value,
                    evidence_bundle=evidence,
                )
            )
            responder.complete(receipt)
        except ValidationError:
            responder.fail("xingshi.formal.reflection_prepare_request_invalid")
        except ValueError as error:
            responder.fail(str(error))
        except RuntimeError as error:
            responder.fail(str(error))
        except Exception:
            responder.fail("xingshi.formal.reflection_prepare_failed", retryable=True)

    def _handle_xingshi_formal_reflection_submit_draft(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        artifacts = self.xingshi_formal_artifacts
        if application is None or artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = XingshiReflectionDraftSubmitRequest.model_validate(
                request.payload
            )
            state = artifacts.load_formal_task_state(payload.beichen_run_id)
            if not isinstance(state, dict):
                raise ValueError("xingshi.formal.reflection_task_state_missing")
            binding = state.get("binding")
            finish = state.get("finish")
            proposal = finish.get("proposal") if isinstance(finish, dict) else None
            if not isinstance(binding, dict) or not isinstance(proposal, dict):
                raise ValueError("xingshi.formal.reflection_task_state_invalid")
            envelope = XingshiFormalProposalEnvelope.model_validate(proposal)
            if (
                envelope.self_reflection != payload.draft
                or binding.get("formal_task_kind")
                != "daily_cognition_and_temporary_knowledge"
                or binding.get("formal_step_kind")
                != "daily_cognition_and_temporary_knowledge"
                or envelope.run_id != binding.get("formal_run_id")
                or envelope.step_id != binding.get("formal_step_id")
                or envelope.source_manifest_sha256
                != binding.get("formal_source_manifest_sha256")
                or binding.get("formal_run_id") != payload.prepare_receipt.formal_run_id
                or binding.get("formal_step_id")
                != payload.prepare_receipt.formal_step_id
                or binding.get("formal_source_manifest_sha256")
                != payload.prepare_receipt.daily_source_manifest_sha256
            ):
                raise ValueError("xingshi.formal.self_reflection_binding_mismatch")
            materials = artifacts.material_resolver_from_verified_state(state)
            context_value = materials.reflection_context(payload.beichen_run_id)
            if not isinstance(context_value, dict):
                raise ValueError("xingshi.formal.self_reflection_input_missing")
            context = XingshiReflectionTaskContext.model_validate(context_value)
            validate_task_bound_reflection_draft(payload.draft, context=context)
            preview = context.preview
            prepare = payload.prepare_receipt
            replay = application.xingshi_graph.notebook_v3_repository.replay_reflection(
                prepare.execution_id
            )
            if (
                replay.get("prepare_receipt") != prepare.model_dump(mode="json")
                or prepare.formal_run_id != preview.formal_run_id
                or prepare.formal_step_id != preview.formal_step_id
                or prepare.daily_source_manifest_sha256
                != preview.daily_source_manifest_sha256
                or prepare.checked_at != preview.checked_at
                or prepare.daily_cutoff != preview.daily_cutoff
                or prepare.target != preview.target
            ):
                raise ValueError("xingshi.formal.self_reflection_binding_mismatch")
            if prepare.eligibility == "already_reviewed":
                # Another execution won exactly-once scoring after this task's
                # read-only preview. Close this execution without applying or
                # scoring its now-stale semantic draft.
                result = XingshiReflectionResult(
                    schema_version=1,
                    execution_id=prepare.execution_id,
                    prepare_receipt_sha256=prepare.receipt_sha256,
                    score=None,
                    rationale=payload.draft.rationale,
                    thought=payload.draft.thought,
                )
            else:
                result = materialize_task_bound_reflection_result(
                    payload.draft,
                    context=context,
                    prepare_receipt=prepare,
                    prompt_state=materials.header("reflection_prompt_state"),
                )
            result_value = result.model_dump(mode="json")
            if result.thought is None:
                result_value.pop("thought", None)
            artifact = artifacts.save_transfer_json("reflection_result", result_value)
            receipt = (
                application.xingshi_graph.notebook_v3_repository.commit_reflection(
                    result_value,
                    result_artifact_ref=artifact.artifact_ref,
                    result_artifact_sha256=artifact.artifact_sha256,
                )
            )
            responder.complete(receipt)
        except ValidationError:
            responder.fail("xingshi.formal.reflection_submit_draft_request_invalid")
        except (ValueError, RuntimeError) as error:
            responder.fail(str(error))
        except Exception:
            responder.fail(
                "xingshi.formal.reflection_submit_draft_failed", retryable=True
            )

    def _handle_xingshi_formal_reflection_governance(
        self, request: SidecarRequest, responder: SidecarResponder
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = request.payload
            repository = application.xingshi_graph.notebook_v3_repository
            if set(payload) == {"execution_id"}:
                owner = ContentApplyOwner(
                    candidate_root=default_governance_candidate_root(
                        self.roots.data_root
                    ),
                    persona_store=application.persona_store,
                    switch_barrier=application.runtime,
                )

                def freeze(document: dict[str, Any]) -> dict[str, Any]:
                    if document["target_kind"] == "persona_prompt":
                        return owner.freeze_candidate(
                            kind="persona_update",
                            personality=document["replacement_utf8"],
                            expected_prompt_sha256=document["expected_prompt_sha256"],
                        )
                    return owner.freeze_candidate(
                        kind="work_mode_update",
                        work_mode_id=int(document["target_id"]),
                        work_mode_prompt=document["replacement_utf8"],
                        expected_prompt_sha256=document["expected_prompt_sha256"],
                    )

                result = repository.prepare_reflection_governance_submission(
                    payload["execution_id"], freeze
                )
            elif set(payload) == {"execution_id", "proposal_id", "candidate_sha256"}:
                result = repository.record_reflection_governance_submission(**payload)
            else:
                raise ValueError("xingshi.formal.reflection_governance_request_invalid")
            responder.complete(result)
        except (ValueError, RuntimeError) as error:
            responder.fail(str(error))
        except Exception:
            responder.fail(
                "xingshi.formal.reflection_governance_failed", retryable=True
            )

    def _handle_xingshi_formal_time_resolve(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        if request.payload:
            responder.fail("xingshi.formal.time_request_invalid")
            return
        try:
            responder.complete(_resolved_xingshi_formal_time(application))
        except Exception:
            responder.fail("xingshi.formal.time_resolve_failed", retryable=True)

    def _handle_xingshi_formal_time_update(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            update = XingshiFormalTimeUpdate.model_validate(request.payload)
            application.hub_settings.write_time_settings(update.timezone_name)
            responder.complete(_resolved_xingshi_formal_time(application))
        except ValidationError:
            responder.fail("xingshi.formal.time_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code == "xingshi.formal.timezone_history_locked"
                else "xingshi.formal.time_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.time_update_failed", retryable=True)

    def _handle_xingshi_formal_time_lock(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            lock = XingshiFormalTimeUpdate.model_validate(request.payload)
            application.hub_settings.lock_time_settings(lock.timezone_name)
            responder.complete(_resolved_xingshi_formal_time(application))
        except ValidationError:
            responder.fail("xingshi.formal.time_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.time_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.time_lock_failed", retryable=True)

    def _handle_xingshi_formal_time_recover_from_history(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            recovery = XingshiFormalTimeUpdate.model_validate(request.payload)
            application.hub_settings.recover_time_settings_from_history(
                recovery.timezone_name
            )
            responder.complete(_recovered_xingshi_formal_time(application))
        except ValidationError:
            responder.fail("xingshi.formal.time_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code == "xingshi.formal.timezone_history_locked"
                else "xingshi.formal.time_request_invalid"
            )
        except Exception:
            responder.fail(
                "xingshi.formal.time_recovery_failed",
                retryable=True,
            )

    def _handle_xingshi_formal_prepare(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        artifacts = self.xingshi_formal_artifacts
        if application is None or artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = materialize_formal_prepare_wire_payload(
                request.payload,
                artifacts,
            )
            _validate_xingshi_formal_prepare_binding(application, payload)
            result = prepare_formal_source(
                None,
                artifacts,
                payload,
            )
            responder.complete(result)
        except ValidationError:
            responder.fail("xingshi.formal.prepare_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.prepare_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.prepare_failed", retryable=True)

    def _handle_xingshi_formal_artifact_put_chunk(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        artifacts = self.xingshi_formal_artifacts
        if artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            chunk = XingshiFormalTransferChunk.model_validate(request.payload)
            responder.complete(artifacts.put_transfer_chunk(chunk))
        except ValidationError:
            responder.fail("xingshi.formal.transfer_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.transfer_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.transfer_failed", retryable=True)

    def _handle_xingshi_formal_artifact_seal(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        artifacts = self.xingshi_formal_artifacts
        if artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            seal = XingshiFormalTransferSeal.model_validate(request.payload)
            descriptor = artifacts.seal_transfer_artifact(seal)
            responder.complete(descriptor.model_dump(mode="json"))
        except ValidationError:
            responder.fail("xingshi.formal.transfer_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.transfer_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.transfer_failed", retryable=True)

    def _handle_xingshi_formal_artifact_read_chunk(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        artifacts = self.xingshi_formal_artifacts
        if artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            read = XingshiFormalTransferRead.model_validate(request.payload)
            responder.complete(artifacts.read_transfer_chunk(read))
        except ValidationError:
            responder.fail("xingshi.formal.transfer_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.transfer_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.transfer_failed", retryable=True)

    def _handle_beichen_self_identity_name(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        if request.payload:
            responder.fail("beichen.self_identity_name_invalid")
            return
        try:
            name = application.hub_settings.load_appearance()["ai_name"]
            if not isinstance(name, str) or not name or name != name.strip() or len(name) > 32:
                raise ValueError("invalid name")
        except Exception:
            responder.fail("beichen.self_identity_name_unavailable", retryable=True)
            return
        responder.complete({"ai_name": name})

    def _handle_xingshi_formal_binding(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        if request.payload:
            responder.fail("xingshi.formal.binding_request_invalid")
            return
        try:
            graph = application.xingshi_design_workspace.published_graph_for_design(
                XINGSHI_FORMAL_DEFAULT_DESIGN_ID
            )
            responder.complete(formal_binding_snapshot(graph))
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.binding_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.binding_failed", retryable=True)

    def _handle_xingshi_formal_submit(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        artifacts = self.xingshi_formal_artifacts
        if application is None or artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        bridge = self.yichen_bridge
        if bridge is not None:
            try:
                bridge.begin(request.request_id)
            except SidecarHostGatewayError:
                responder.fail("beichen.tool_gateway_busy", retryable=True)
                return
        keep_run_authority = False
        try:
            payload = materialize_formal_submit_wire_payload(
                request.payload,
                artifacts,
            )
            _validate_xingshi_formal_route(application, payload)
            reflection_snapshot = (
                application.persona_store.snapshot()
                if (
                    payload.reflection_task_context is not None
                    and payload.reflection_task_context.eligibility == "due"
                )
                else None
            )
            reading_view, _, _ = build_frozen_reading_view(
                payload,
                artifacts,
                reflection_prompt_state=(
                    {
                        "personality": reflection_snapshot.personality,
                        "work_modes": [
                            {
                                "mode_id": mode.mode_id,
                                "title": mode.title,
                                "prompt": mode.prompt,
                            }
                            for mode in reflection_snapshot.work_modes
                        ],
                    }
                    if reflection_snapshot is not None
                    else None
                ),
            )
            reading_view_ref = artifacts.save_reading_view(reading_view)
            prompt = build_formal_prompt(payload, reading_view)
            input_sha256 = formal_input_sha256(payload, reading_view)
            continuation_binding_sha256 = formal_continuation_binding_sha256(
                payload,
                reading_view,
            )
            continuation_source_run_id = _validate_xingshi_formal_continuation(
                application,
                payload,
                continuation_binding_sha256=continuation_binding_sha256,
            )
            event = build_formal_inbound_event(
                payload,
                prompt=prompt,
                input_sha256=input_sha256,
                reading_view_sha256=str(reading_view["view_sha256"]),
                continuation_source_beichen_run_id=continuation_source_run_id,
            )

            def prepare_continuation_state(submission: Any) -> None:
                artifacts.register_admitted_formal_task_binding(str(submission.run_id), event.source.metadata)

            submission = application.runtime.submit_formal_event(
                event,
                task=FormalTaskReference(payload.run_id, payload.job_id),
                on_accepted=(
                    prepare_continuation_state
                    if event.source.metadata.get("tool_policy") == "formal_long_task"
                    else None
                ),
                continuation_source_run_id=continuation_source_run_id,
            )
            if bridge is not None:
                bridge.bind_run(str(submission.run_id), request.request_id)
                keep_run_authority = True
            responder.complete(
                {
                    "run_id": payload.run_id,
                    "job_id": payload.job_id,
                    "step_id": payload.step_id,
                    "attempt": payload.attempt,
                    "timezone_name": payload.timezone_name,
                    "window_start_unix_ms": payload.window_start_unix_ms,
                    "window_end_exclusive_unix_ms": (
                        payload.window_end_exclusive_unix_ms
                    ),
                    "generation": payload.generation,
                    "supersedes_run_id": payload.supersedes_run_id,
                    "supersession_kind": payload.supersession_kind,
                    "source_fingerprint_sha256": (payload.source_fingerprint_sha256),
                    "target_journal_binding_sha256": (
                        target_journal_binding_sha256(payload.target_journal_binding)
                    ),
                    "beichen_run_id": submission.run_id,
                    "input_sha256": input_sha256,
                    "source_manifest_sha256": (payload.source_manifest_sha256),
                    "p0_policy_id": payload.p0_policy_id,
                    "p0_receipt_sha256": payload.p0_receipt_sha256,
                    "reading_view_ref": reading_view_ref,
                    "state": submission.current_status.value,
                    "duplicate": submission.duplicate,
                    "route": {
                        "channel_id": payload.channel_id,
                        "model_id": payload.model_id,
                        "generation": payload.route_generation,
                        "frozen": True,
                    },
                    "output_contract_version": (payload.output_contract_version),
                }
            )
        except ValidationError:
            responder.fail("xingshi.formal.submit_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.submit_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.submit_failed", retryable=True)
        finally:
            if bridge is not None and not keep_run_authority:
                bridge.end(request.request_id)

    def _handle_xingshi_formal_poll(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        artifacts = self.xingshi_formal_artifacts
        if application is None or artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            job_ref = XingshiFormalJobRef.model_validate(request.payload)
            existing = artifacts.load_outcome(job_ref)
            if existing is not None:
                responder.complete(compact_formal_outcome_for_wire(artifacts, existing))
                return
            record = application.runtime_state.run_repository.get(
                job_ref.beichen_run_id
            )
            validate_formal_run_record(record, job_ref)
            source_metadata = record.root_event.source.metadata
            consumer_id = _xingshi_formal_consumer_id(job_ref)
            prepared = artifacts.load_prepared_outcome(job_ref)
            if prepared is not None:
                outcome = _recover_xingshi_formal_prepared_outcome(
                    application,
                    artifacts,
                    job_ref,
                    prepared,
                    consumer_id=consumer_id,
                )
                if outcome is not None:
                    responder.complete(
                        compact_formal_outcome_for_wire(artifacts, outcome)
                    )
                else:
                    responder.complete(
                        {
                            **job_ref.model_dump(mode="json"),
                            "state": "pending",
                            "output_kind": None,
                            "output": None,
                            "output_ref": None,
                            "output_sha256": None,
                            "error": None,
                            "beichen_status": record.state.status.value,
                            "delivery_phase": "ack_pending",
                        }
                    )
                return

            deliveries = _claim_xingshi_formal_responses(
                application,
                job_ref,
                consumer_id,
            )
            for delivery in deliveries:
                response = delivery.response
                if response.kind == HubResponseKind.PROGRESS:
                    application.runtime.ack_response(
                        response.response_id,
                        consumer_id=delivery.consumer_id,
                        lease_id=delivery.lease_id,
                    )
                    continue
                if response.kind == HubResponseKind.FINAL:
                    task_state = artifacts.load_formal_task_state(
                        str(job_ref.beichen_run_id)
                    )
                    finish = (
                        task_state.get("finish")
                        if isinstance(task_state, dict)
                        else None
                    )
                    try:
                        if source_metadata.get("tool_policy") != "formal_long_task":
                            raise ValueError("xingshi.formal.task_protocol_invalid")
                        output_model = _formal_long_task_finished_proposal(
                            finish,
                            job_ref=job_ref,
                            source_metadata=source_metadata,
                        )
                        _validate_formal_terminal_signal(response, finish, job_ref)
                        output_kind = "proposal"
                        contract_version = str(
                            source_metadata["formal_output_contract_version"]
                        )
                    except (ValidationError, ValueError) as error:
                        error_payload = _formal_long_task_terminal_error(error)
                        result = _xingshi_formal_response_result(
                            job_ref,
                            state="failed",
                            output_contract_version=source_metadata.get(
                                "formal_output_contract_version"
                            ),
                            response_id=response.response_id,
                            response_metadata=response.metadata,
                            error=error_payload,
                        )
                        prepared = artifacts.save_prepared_outcome(
                            job_ref,
                            result=result,
                            response_id=response.response_id,
                            consumer_id=delivery.consumer_id,
                            lease_id=delivery.lease_id,
                        )
                        outcome = _ack_and_finalize_xingshi_formal_outcome(
                            application,
                            artifacts,
                            job_ref,
                            prepared,
                        )
                        responder.complete(
                            compact_formal_outcome_for_wire(artifacts, outcome)
                        )
                        return
                    output, output_sha256 = proposal_payload(output_model)
                    output_ref, persisted_sha256 = artifacts.save_proposal_artifact(
                        job_ref, output
                    )
                    if output_sha256 != persisted_sha256:
                        raise ValueError("xingshi.formal.output_hash_mismatch")
                    result = _xingshi_formal_response_result(
                        job_ref,
                        state="succeeded",
                        output_kind=output_kind,
                        output_contract_version=contract_version,
                        output=output,
                        output_ref=output_ref,
                        output_sha256=output_sha256,
                        response_id=response.response_id,
                        response_metadata=response.metadata,
                    )
                    prepared = artifacts.save_prepared_outcome(
                        job_ref,
                        result=result,
                        response_id=response.response_id,
                        consumer_id=delivery.consumer_id,
                        lease_id=delivery.lease_id,
                    )
                    outcome = _ack_and_finalize_xingshi_formal_outcome(
                        application,
                        artifacts,
                        job_ref,
                        prepared,
                    )
                    responder.complete(
                        compact_formal_outcome_for_wire(artifacts, outcome)
                    )
                    return

                failure = _xingshi_formal_record_failure_disposition(
                    record,
                    response,
                )
                result = _xingshi_formal_response_result(
                    job_ref,
                    state="failed",
                    output_contract_version=source_metadata.get(
                        "formal_output_contract_version"
                    ),
                    response_id=response.response_id,
                    response_metadata=response.metadata,
                    error={
                        "code": failure.code,
                        "retryable": failure.step_retryable,
                    },
                )
                prepared = artifacts.save_prepared_outcome(
                    job_ref,
                    result=result,
                    response_id=response.response_id,
                    consumer_id=delivery.consumer_id,
                    lease_id=delivery.lease_id,
                )
                outcome = _ack_and_finalize_xingshi_formal_outcome(
                    application,
                    artifacts,
                    job_ref,
                    prepared,
                )
                responder.complete(compact_formal_outcome_for_wire(artifacts, outcome))
                return

            status = record.state.status
            if status in {
                HubRunStatus.FAILED,
                HubRunStatus.TIMED_OUT,
                HubRunStatus.CANCELLED,
            }:
                state = "cancelled" if status == HubRunStatus.CANCELLED else "failed"
                failure = _xingshi_formal_record_failure_disposition(record)
                outcome = artifacts.save_outcome(
                    job_ref,
                    {
                        "state": state,
                        "output_kind": None,
                        "output_contract_version": source_metadata.get(
                            "formal_output_contract_version"
                        ),
                        "output": None,
                        "output_ref": None,
                        "output_sha256": None,
                        "response_id": None,
                        "response_outbox": None,
                        "response_metadata": (
                            _xingshi_formal_terminal_response_metadata(record)
                        ),
                        "error": {
                            "code": failure.code,
                            "retryable": failure.step_retryable,
                        },
                    },
                )
                responder.complete(outcome)
                return
            responder.complete(
                {
                    **job_ref.model_dump(mode="json"),
                    "state": "pending",
                    "output_kind": None,
                    "output": None,
                    "output_ref": None,
                    "output_sha256": None,
                    "error": None,
                    "beichen_status": status.value,
                }
            )
        except ValidationError:
            responder.fail("xingshi.formal.poll_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.poll_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.poll_failed", retryable=True)

    def _handle_xingshi_formal_failure_diagnostic(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("xingshi.formal.failure_diagnostic_unavailable")
            return
        try:
            payload = XingshiFormalFailureDiagnosticRequest.model_validate(
                request.payload
            )
            record = application.runtime_state.run_repository.get(
                payload.job_ref.beichen_run_id
            )
            diagnostic = project_formal_failure_diagnostic(record, payload)
            responder.complete(diagnostic.model_dump(mode="json"))
        except Exception:
            # Missing records, corrupt bindings and invalid owner data are
            # deliberately indistinguishable at this read-only boundary.
            responder.fail("xingshi.formal.failure_diagnostic_unavailable")

    def _handle_xingshi_formal_cancel(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        artifacts = self.xingshi_formal_artifacts
        if application is None or artifacts is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = dict(request.payload)
            retry_continuation = payload.pop("retry_continuation", False)
            if not isinstance(retry_continuation, bool):
                raise ValueError("xingshi.formal.cancel_request_invalid")
            job_ref = XingshiFormalJobRef.model_validate(payload)
            existing = artifacts.load_outcome(job_ref)
            if existing is not None:
                responder.complete(existing)
                return
            record = application.runtime_state.run_repository.get(
                job_ref.beichen_run_id
            )
            validate_formal_run_record(record, job_ref)
            cancelled = application.runtime.cancel_run(
                job_ref.beichen_run_id,
                reason=(
                    "xingshi_formal_retry_continuation"
                    if retry_continuation
                    else "xingshi_formal_cancelled"
                ),
            )
            if retry_continuation and cancelled.status == HubRunStatus.CANCELLED:
                cancelled_record = application.runtime_state.run_repository.get(
                    job_ref.beichen_run_id
                )
                if (
                    cancelled_record.state.cancellation_reason
                    != "xingshi_formal_retry_continuation"
                ):
                    responder.fail("xingshi.formal.cancel_conflict")
                    return
            responder.complete(
                {
                    **job_ref.model_dump(mode="json"),
                    "state": (
                        "cancelled"
                        if cancelled.status == HubRunStatus.CANCELLED
                        else cancelled.status.value
                    ),
                }
            )
        except ValidationError:
            responder.fail("xingshi.formal.cancel_request_invalid")
        except ValueError as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("xingshi.formal.")
                else "xingshi.formal.cancel_request_invalid"
            )
        except Exception:
            responder.fail("xingshi.formal.cancel_failed", retryable=True)

    def _handle_llm_submit(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            payload = _validate_llm_submit_payload(request.payload)
            key = _llm_job_key(payload)
            with self._llm_invocations_lock:
                existing = self._llm_invocations.get(key)
            if existing is not None:
                responder.complete(
                    {
                        "job_id": payload["job_id"],
                        "step_id": payload["step_id"],
                        "llm_task_id": existing.llm_task_id or "pending",
                    }
                )
                return
            llm_request = LLMRequest.model_validate(
                {
                    "request_id": f"{payload['job_id']}.{payload['step_id']}",
                    "route": {
                        "channel_id": payload["channel_id"],
                        "model_id": payload["model_id"],
                    },
                    "operation": payload["operation"],
                    "stream": False,
                    "input": payload["input"],
                    "parameters": payload["parameters"],
                    "tools": [],
                    "metadata": {
                        "source": "yichen_job",
                        "job_id": payload["job_id"],
                        "step_id": payload["step_id"],
                    },
                }
            )
            handle = application.llm_gateway.submit(llm_request, run_id=new_run_id())
            with self._llm_invocations_lock:
                if key in self._llm_invocations:
                    handle.abandon()
                    handle = self._llm_invocations[key]
                else:
                    self._llm_invocations[key] = handle
            responder.complete(
                {
                    "job_id": payload["job_id"],
                    "step_id": payload["step_id"],
                    "llm_task_id": handle.llm_task_id or "pending",
                }
            )
        except Exception:
            responder.fail("llm.submit_failed", retryable=True)

    def _handle_llm_poll(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        try:
            payload = _validate_llm_job_ref(request.payload)
            key = _llm_job_key(payload)
            with self._llm_invocations_lock:
                handle = self._llm_invocations.get(key)
            if handle is None:
                responder.fail("llm.invocation_not_found")
                return
            if not handle.done:
                responder.complete(_llm_poll_payload(payload, "pending"))
                return
            result = handle.wait(timeout=0)
            with self._llm_invocations_lock:
                self._llm_invocations.pop(key, None)
            if str(result.outcome) == "completed":
                output = {
                    "data": result.terminal_event.data,
                    "artifacts": [
                        artifact.model_dump(mode="json")
                        for artifact in result.terminal_event.artifacts
                    ],
                    "usage": (
                        result.terminal_event.usage.model_dump(mode="json")
                        if result.terminal_event.usage is not None
                        else None
                    ),
                }
                if (
                    len(json.dumps(output, ensure_ascii=False).encode("utf-8"))
                    > MAX_LLM_RESULT_BYTES
                ):
                    responder.complete(
                        _llm_poll_payload(
                            payload,
                            "failed",
                            error=_llm_error(request, "llm.result_too_large", "never"),
                        )
                    )
                    return
                responder.complete(
                    _llm_poll_payload(payload, "succeeded", output=output)
                )
                return
            responder.complete(
                _llm_poll_payload(
                    payload,
                    "failed",
                    error=_llm_error(request, "llm.execution_failed", "manual"),
                )
            )
        except Exception:
            responder.fail("llm.poll_failed", retryable=True)

    def _handle_llm_cancel(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        try:
            payload = _validate_llm_job_ref(request.payload)
            key = _llm_job_key(payload)
            with self._llm_invocations_lock:
                handle = self._llm_invocations.pop(key, None)
            if handle is not None:
                handle.abandon()
            responder.complete(_llm_poll_payload(payload, "cancelled"))
        except Exception:
            responder.fail("llm.cancel_failed", retryable=True)

    def _handle_llm_channels(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if request.payload or application is None:
            responder.fail("llm.channels_unavailable", retryable=True)
            return
        runtime = application.llm_core_runtime
        health = runtime.health_snapshot()
        queue_channels = health["queue"]["channels"]
        records = runtime.queue_manager.snapshot()
        now_ms = int(time.time() * 1000)
        channels: list[dict[str, Any]] = []
        for definition in runtime.channels_config.channels:
            stats = queue_channels.get(definition.channel_id, {})
            active_ids = sorted(
                record.task_id
                for record in records
                if record.request.route.channel_id == definition.channel_id
                and str(record.status) == "running"
            )
            waiting = int(stats.get("queued", 0))
            provider_health = health["channels"].get(definition.channel_id, {})
            status_code = None
            if not definition.enabled:
                state = "blocked"
                status_code = "llm.channel.disabled"
            elif provider_health.get("status") == "unconfigured":
                state = "blocked"
                status_code = "llm.channel.unconfigured"
            elif int(stats.get("blocked", 0)) > 0:
                state = "blocked"
                status_code = "llm.channel.blocked"
            elif provider_health.get("status") == "error":
                state = "failed"
                status_code = "llm.channel.failed"
            elif active_ids:
                state = "running"
            elif waiting:
                state = "queued"
            else:
                state = "idle"
            channels.append(
                {
                    "definition": {
                        "channel_id": definition.channel_id,
                        "provider_id": definition.provider_id,
                        "adapter": f"llm.{definition.adapter.replace('_', '.')}",
                        "model_ids": sorted(
                            model.model_id for model in definition.models
                        ),
                        "max_concurrent": definition.max_concurrent,
                        "enabled": definition.enabled,
                    },
                    "state": state,
                    "active_job_ids": active_ids,
                    "waiting_jobs": waiting,
                    "estimated_remaining_ms": None,
                    "cooldown_until_unix_ms": None,
                    "status_code": status_code,
                    "observed_at_unix_ms": now_ms,
                }
            )
        responder.complete({"generation": health["generation"], "channels": channels})

    def _handle_sovits_local_import(self, request, responder, cancelled) -> None:
        from .local_model_management import LocalModelManagementError

        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        if cancelled.is_set():
            responder.fail("beichen.request_cancelled")
            return
        # The selected path arrives over the supervised native pipe, never HTTP.
        payload = request.payload
        importer = application.sovits_importer
        try:
            if request.operation == SETTINGS_SOVITS_SELECT_OPERATION and set(payload) == {"scope", "slot", "path"}:
                result = importer.select_local(payload["scope"], payload["slot"], payload["path"])
            elif request.operation == SETTINGS_SOVITS_START_OPERATION and set(payload) == {"scope", "selections", "channel_id", "reference"}:
                result = importer.begin_local(payload["scope"], payload["selections"], payload["channel_id"], payload["reference"])
            else:
                responder.fail("model.import_request_invalid")
                return
        except LocalModelManagementError as error:
            responder.fail(error.code)
            return
        except (OSError, ValueError):
            responder.fail("model.import_path_invalid")
            return
        responder.complete(result)

    def _handle_plugin_channel_catalog(self, request: SidecarRequest, responder: SidecarResponder) -> None:
        application = self.application
        if request.payload:
            responder.fail("beichen.settings_request_invalid")
            return
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        registry = application.connector_packages
        snapshot = registry.snapshot()
        health = registry.health()
        if health.get("status") != "healthy" or health.get("generation") != snapshot.generation:
            responder.fail("beichen.plugin_channel_catalog_unavailable", retryable=True)
            return
        # A control page needs the registered connector, not a live remote
        # connection. No settings, credentials or connector commands cross.
        channels = {item.connector_id: item.connector_version for item in snapshot.packages
                    if item.connector_type in {"chat_platform", "webhook", "hybrid"}}
        if len(channels) > 128:
            responder.fail("beichen.plugin_channel_catalog_unavailable")
            return
        responder.complete({"generation": snapshot.generation, "channels": channels})

    def _handle_sequence_monitoring_settings(self, request, responder, cancelled) -> None:
        from .sequence_protocol.monitoring_control import (
            CallerFlagsChange, MonitoringRuleChange, MonitoringSnapshotRequest, native_monitoring_snapshot,
        )
        from .sequence_protocol.resource_projection import ResourceProjectionSnapshotConflict

        application, bridge, owner = self.application, self.yichen_bridge, self._native_owner_person_id
        body = request.payload
        if (application is None or owner is None or type(body) is not dict
                or body.keys() != {"owner_person_id", "selection"} or body["owner_person_id"] != owner
                or bridge is None or cancelled.is_set()):
            responder.fail("beichen.sequence.monitoring_denied")
            return

        def current():
            return (not cancelled.is_set() and self.application is application
                    and self._native_owner_person_id == owner and self.yichen_bridge is bridge)

        try:
            if request.operation == "settings.sequence.monitoring.read":
                model = MonitoringSnapshotRequest.model_validate(body["selection"])
                result = native_monitoring_snapshot(application, model)
            elif request.operation == "settings.sequence.monitoring.rules":
                model = MonitoringRuleChange.model_validate(body["selection"])
                if not current():
                    responder.fail("beichen.sequence.monitoring_denied")
                    return
                record = application.sequence_runtime.monitoring.change_rules(model, authorize=current)
                result = {"rules": record.rules.model_dump(mode="json"), "rules_revision": record.revision}
            elif request.operation == "settings.sequence.monitoring.caller_access":
                model = CallerFlagsChange.model_validate(body["selection"])
                access = application.sequence_resources_access
                result = access.set_flags(operation_id=model.operation_id, actor_id=owner, caller="native_admin",
                    target=model.target, flags=model.flags, expected_revision=model.expected_revision,
                    changed_field=model.changed_field,
                    authorize=lambda actor, caller, target: (
                        actor == owner and caller == "native_admin" and current()))
            else:
                responder.fail("beichen.sequence.monitoring_denied")
                return
            if not current():
                responder.fail("beichen.sequence.monitoring_outcome_unknown")
                return
        except ResourceProjectionSnapshotConflict:
            responder.fail("beichen.sequence.monitoring_conflict" if current()
                           else "beichen.sequence.monitoring_outcome_unknown")
            return
        except HubRuntimeError as error:
            if error.code in {"HUB-SEQUENCE-MONITORING-CONFLICT", "HUB-SEQUENCE-CALLER-ACCESS-REVISION-CONFLICT"}:
                responder.fail("beichen.sequence.monitoring_conflict")
            elif error.code == "HUB-SEQUENCE-CALLER-ACCESS-DENIED":
                responder.fail("beichen.sequence.monitoring_denied")
            else:
                responder.fail("beichen.sequence.monitoring_unavailable")
            return
        except (OSError, TypeError, ValueError, RuntimeError):
            responder.fail("beichen.sequence.monitoring_unavailable")
            return
        responder.complete(result)

    def _handle_sequence_edit_settings(self, request, responder, cancelled) -> None:
        from core.shared.sequence_edit_wire import NativeEditPacket
        from .sequence_protocol.workbench_edits import DENIED

        application, bridge, owner = self.application, self.yichen_bridge, self._native_owner_person_id
        gate = self._bootstrap_effects_gate

        try:
            model = NativeEditPacket.model_validate(request.payload)

            def current():
                return (not cancelled.is_set() and self.application is application and self.yichen_bridge is bridge
                        and self._native_owner_person_id == owner and gate is self._bootstrap_effects_gate
                        and gate.snapshot().worker_generation == model.worker_generation and self.shared_services_ready())

            if (application is None or bridge is None or gate is None or model.viewer.owner_person_id != owner
                    or not current()):
                raise ValueError("Sequence edit management source not current")
            result = application.workbench_sequence_edits.administration(model.action, model.arguments,
                viewer=model.viewer, current=current, authorize_issuer=bridge.sequence_edit_issuer)
            if not current():
                responder.fail("beichen.sequence.edit_outcome_unknown")
                return
        except (HubRuntimeError, ValueError, TypeError, RuntimeError, OSError):
            responder.fail(DENIED)
            return
        responder.complete(result)

    def _handle_sequence_skill_reveal(self, request, responder, cancelled) -> None:
        from .sequence_protocol.resource_frontend import NativeSequenceResources

        application, bridge, owner = self.application, self.yichen_bridge, self._native_owner_person_id
        gate = self._bootstrap_effects_gate
        payload = request.payload

        def current():
            return (not cancelled.is_set() and self.application is application and bridge is not None
                    and self.yichen_bridge is bridge and self._native_owner_person_id == owner and gate is self._bootstrap_effects_gate
                    and gate.snapshot().worker_generation == payload["worker_generation"])

        if (application is None or owner is None or gate is None or type(payload) is not dict
                or payload.keys() != {"owner_person_id", "worker_generation", "selection"}
                or payload["owner_person_id"] != owner or type(payload["worker_generation"]) is not int
                or type(payload["selection"]) is not dict or not current()):
            responder.fail("beichen.sequence.skill_file_unavailable")
            return
        try:
            result = NativeSequenceResources(application).reveal_locator(payload["selection"])
            if not current():
                raise ValueError("Owner scope changed")
        except (ValueError, KeyError, TypeError, OSError, RuntimeError):
            responder.fail("beichen.sequence.skill_file_unavailable")
            return
        responder.complete(result)

    def _handle_settings_projection(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        payload = request.payload
        try:
            if request.operation == SETTINGS_PROMPT_READ_OPERATION:
                if set(payload) - {"section", "source", "work_mode_id"}:
                    raise ValueError("beichen.settings_request_invalid")
                result = read_prompt_projection(
                    application,
                    section=payload.get("section", "personality"),
                    source=payload.get("source", "latest"),
                    work_mode_id=payload.get("work_mode_id", 1),
                )
            elif request.operation == SETTINGS_WORK_MODE_READ_OPERATION:
                if payload:
                    raise ValueError("beichen.settings_request_invalid")
                result = read_desktop_work_mode(application)
            elif request.operation == SETTINGS_WORK_MODE_SWITCH_OPERATION:
                if (
                    set(payload) != {"target_work_mode_id", "modified_by"}
                    or not payload["modified_by"]
                ):
                    raise ValueError("beichen.settings_request_invalid")
                result = switch_desktop_work_mode(
                    application, payload["target_work_mode_id"]
                )
            else:
                repository = application.xingshi_graph.notebook_v3_repository
                row = None
                if request.operation == SETTINGS_NOTEBOOK_SAVE_OPERATION:
                    required = {
                        "field_key",
                        "content",
                        "expected_revision",
                        "modified_by",
                    }
                    if not required.issubset(payload) or set(payload) - required - {
                        "reason"
                    }:
                        raise ValueError("beichen.settings_request_invalid")
                    row = repository.set_active_note(
                        payload["field_key"],
                        content=payload["content"],
                        expected_revision=payload["expected_revision"],
                        modified_by=payload["modified_by"],
                        reason=payload.get("reason"),
                    )
                elif payload:
                    raise ValueError("beichen.settings_request_invalid")
                rows = [item.to_dict() for item in repository.read_active_notes()]
                result = {
                    "rows": rows,
                    "total": len(rows),
                    "prompt": read_prompt_projection(application, section="notebook"),
                }
                if row is not None:
                    result.update(applied=True, row=row.to_dict())
        except (ValueError, TypeError, KeyError):
            responder.fail("beichen.settings_request_invalid")
            return
        except RuntimeError as error:
            if str(error) == "notebook.active_note_revision_conflict":
                responder.fail("notebook.active_note_revision_conflict")
                return
            raise
        responder.complete(result)

    def _handle_meme_picker(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        from .memes.service import MemeLibraryError

        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        payload = request.payload
        try:
            if request.operation == "meme_library.query":
                if set(payload) - {"query", "limit"} or type(payload.get("limit", 12)) is not int or not 1 <= payload.get("limit", 12) <= 30:
                    raise MemeLibraryError("invalid_query", "查询参数无效")
                result = application.meme_library.query(
                    query=payload.get("query", ""), limit=payload.get("limit", 12), available_only=True,
                )
                result["items"] = [
                    {
                        "id": item["id"], "name": item["name"], "category": item["category"],
                        "tags": item["tags"], "small_error": item["small_error"],
                        "small": {
                            **{key: item["small"][key] for key in ("mime_type", "size_bytes", "width", "height")},
                            "animated": item["small"].get("frames", 1) > 1,
                        } if item["small"] is not None else None,
                    }
                    for item in result["items"]
                ]
            else:
                identity = payload.get("id")
                if set(payload) - {"id", "variant"} or not isinstance(identity, str) or not identity or len(identity) > 128:
                    raise MemeLibraryError("invalid_request", "图片编号无效")
                attachment = application.meme_library.prepare_attachment(identity, payload.get("variant", "small"),
                                                                          native_request_id=request.request_id)
                # This private sidecar response is consumed by Rust, which owns
                # the conversation snapshot and the public preview lease.
                result = {"attachment": attachment.model_dump(mode="json")}
        except MemeLibraryError as error:
            responder.fail("beichen.memes." + error.code)
            return
        except (OSError, RuntimeError):
            responder.fail("beichen.memes.unavailable", retryable=True)
            return
        responder.complete(result)

    def _handle_frontend_embed_info(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        frontend = self.frontend
        if request.payload or frontend is None:
            responder.fail("beichen.frontend_unavailable")
            return
        appearance = self.application.hub_settings.load_appearance()
        responder.complete(
            {
                "url": frontend.embed_url,
                "assistant_name": appearance["ai_name"],
                "assistant_avatar": appearance["avatar_data_url"],
            }
        )

    def _handle_health(self, responder: SidecarResponder) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        status = application.health().get("status")
        if status not in {"healthy", "degraded"}:
            responder.fail("beichen.runtime_unhealthy", retryable=True)
            return
        payload: dict[str, object] = {
            key: value for key, value in health_check(self.roots).items()
        }
        artifacts = self.xingshi_formal_artifacts
        if artifacts is not None:
            payload["xingshi_formal_transfer_maintenance"] = {
                "status": (
                    "degraded"
                    if artifacts.transfer_maintenance_error is not None
                    else "healthy"
                ),
                "error": artifacts.transfer_maintenance_error,
            }
        recovery_cache = self.cognition_recovery_cache
        if recovery_cache is not None:
            try:
                payload["cognition_recovery_cache"] = recovery_cache.status()
            except CognitionRecoveryCacheError:
                payload["cognition_recovery_cache"] = {"status": "unavailable"}
        responder.complete(payload)

    def agent_max_active_seconds(self) -> float | None:
        application = self.application
        if application is None:
            return None
        return float(application.agent_runner.config.max_active_seconds)

    def _handle_cognition_recovery_cache_status(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        cache = self.cognition_recovery_cache
        if request.payload or cache is None:
            responder.fail(
                "beichen.cognition_recovery_cache_unavailable",
                retryable=cache is None,
            )
            return
        try:
            responder.complete(cache.status())
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)

    def _handle_repair_evidence_import(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        application = self.application
        cache = self.cognition_recovery_cache
        if application is None or cache is None:
            responder.fail("beichen.repair_evidence_import_unavailable", retryable=True)
            return
        try:
            payload = _RepairEvidenceImportRequest.model_validate(request.payload)
            if payload.current_owner_person_id != payload.person_id:
                responder.fail("beichen.repair_evidence_owner_mismatch")
                return
            cache_was_active = cache.is_active()
            final = application.information_control.record_repair_evidence(
                sequence=payload.sequence,
                evidence_id=payload.evidence_id,
                request_id=payload.request_id,
                person_id=payload.person_id,
                session_id=payload.session_id,
                source_instance_id=payload.source_instance_id,
                activity_scope=payload.activity_scope,
                actor_external_id=payload.actor_external_id,
                role=payload.role,
                kind=payload.kind,
                text=payload.text,
                code=payload.code,
                occurred_at_unix_ms=payload.occurred_at_unix_ms,
            )
            activation_id = cache.find_linked_information(
                information_id=str(final.information_id),
                final_hash=str(final.final_hash),
            )
            if cache_was_active and activation_id is None:
                responder.fail(
                    "beichen.repair_evidence_cache_observation_failed",
                    retryable=True,
                )
                return
            responder.complete(
                {
                    "schema_version": 1,
                    "evidence_id": payload.evidence_id,
                    "sequence": payload.sequence,
                    "information_id": str(final.information_id),
                    "final_hash": str(final.final_hash),
                    "journal_source": "m01_experience_journal",
                    "recovery_cache_observed": activation_id is not None,
                    "recovery_cache_activation_id": activation_id,
                }
            )
        except ValidationError:
            responder.fail("beichen.repair_evidence_request_invalid")
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)
        except (HubRuntimeError, ValueError) as error:
            code = str(error)
            responder.fail(
                code
                if code.startswith("beichen.")
                else "beichen.repair_evidence_import_failed",
                retryable=True,
            )
        except Exception:
            responder.fail("beichen.repair_evidence_import_failed", retryable=True)

    def _handle_cognition_recovery_cache_arm(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        cache = self.cognition_recovery_cache
        payload = request.payload
        if cache is None:
            responder.fail(
                "beichen.cognition_recovery_cache_unavailable", retryable=True
            )
            return
        if (
            set(payload) != {"schema_version", "trigger", "incident_id"}
            or payload.get("schema_version") != 1
            or payload.get("trigger") != MANUAL_REPAIR_TRIGGER
            or not isinstance(payload.get("incident_id"), str)
        ):
            responder.fail("beichen.cognition_recovery_cache_arm_invalid")
            return
        try:
            responder.complete(
                cache.arm(
                    trigger=MANUAL_REPAIR_TRIGGER,
                    incident_id=str(payload["incident_id"]),
                )
            )
            self._dispatch_self_repair(resume=True)
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)

    def _handle_cognition_recovery_cache_begin_drain(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        cache = self.cognition_recovery_cache
        payload = request.payload
        if cache is None:
            responder.fail(
                "beichen.cognition_recovery_cache_unavailable", retryable=True
            )
            return
        if (
            set(payload)
            != {"schema_version", "activation_id", "after_sequence", "limit"}
            or payload.get("schema_version") != 1
            or not isinstance(payload.get("activation_id"), str)
        ):
            responder.fail("beichen.cognition_recovery_cache_drain_invalid")
            return
        try:
            responder.complete(
                cache.begin_drain(
                    activation_id=str(payload["activation_id"]),
                    after_sequence=payload["after_sequence"],  # type: ignore[arg-type]
                    limit=payload["limit"],  # type: ignore[arg-type]
                )
            )
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)

    def _handle_cognition_recovery_cache_confirm_close(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        cache = self.cognition_recovery_cache
        payload = request.payload
        if cache is None:
            responder.fail(
                "beichen.cognition_recovery_cache_unavailable", retryable=True
            )
            return
        if (
            set(payload)
            != {
                "schema_version",
                "activation_id",
                "expected_watermark",
                "confirmed_watermark",
                "owner_probe_receipt_id",
                "owner_readback_verified",
            }
            or payload.get("schema_version") != 1
            or not isinstance(payload.get("activation_id"), str)
        ):
            responder.fail("beichen.cognition_recovery_cache_confirmation_invalid")
            return
        try:
            responder.complete(
                cache.confirm_close(
                    activation_id=str(payload["activation_id"]),
                    expected_watermark=payload["expected_watermark"],  # type: ignore[arg-type]
                    confirmed_watermark=payload["confirmed_watermark"],  # type: ignore[arg-type]
                    owner_probe_receipt_id=str(payload["owner_probe_receipt_id"]),
                    owner_readback_verified=payload["owner_readback_verified"],  # type: ignore[arg-type]
                )
            )
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)

    def _handle_cognition_recovery_cache_confirm_replay(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
    ) -> None:
        cache = self.cognition_recovery_cache
        payload = request.payload
        if cache is None:
            responder.fail(
                "beichen.cognition_recovery_cache_unavailable", retryable=True
            )
            return
        if (
            set(payload) != {"schema_version", "activation_id", "confirmations"}
            or payload.get("schema_version") != 1
            or not isinstance(payload.get("activation_id"), str)
            or not isinstance(payload.get("confirmations"), list)
        ):
            responder.fail(
                "beichen.cognition_recovery_cache_replay_confirmation_invalid"
            )
            return
        try:
            responder.complete(
                cache.confirm_replay(
                    activation_id=str(payload["activation_id"]),
                    confirmations=payload["confirmations"],  # type: ignore[arg-type]
                )
            )
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)

    def _handle_llm_role_status(self, responder: SidecarResponder) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        responder.complete(
            application.model_role_status.snapshot(
                application.llm_core_runtime.health_snapshot()
            )
        )

    def _handle_conversation_diagnostics(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        *,
        paged: bool = False,
    ) -> None:
        application = self.application
        if application is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        try:
            query = (_ConversationTraceRequest if paged else _ConversationDiagnosticsRequest).model_validate(request.payload)
        except ValidationError:
            responder.fail("beichen.conversation_diagnostics_request_invalid")
            return
        deduplication_key = (
            f"{application.native_connector.connector_id}:"
            f"{'interaction:' if query.flow == 'interaction' else ''}"
            f"{query.request_id}"
        )
        try:
            record = application.runtime_state.run_repository.find_by_deduplication_key(
                deduplication_key
            )
        except Exception:
            responder.fail(
                "beichen.conversation_diagnostics_lookup_unavailable",
                retryable=True,
            )
            return
        if record is None:
            responder.complete(_conversation_trace_not_found(query.flow, query.category)
                if isinstance(query, _ConversationTraceRequest) else _conversation_diagnostics_not_found(query.flow))
            return
        source_event = conversation_source_event(
            record,
            request_id=query.request_id,
            flow=query.flow,
        )
        native = application.native_connector
        if source_event is None or not _conversation_diagnostics_scope_matches(
            source_event,
            current_owner_person_id=query.current_owner_person_id,
            current_workspace_id=query.current_workspace_id,
            source_adapter=native.runtime_adapter,
            source_instance_id=native.runtime_instance_id,
            connector_id=native.connector_id,
        ):
            # Mismatched and absent records share one result to avoid exposing
            # another owner's request IDs through this authenticated reader.
            responder.complete(_conversation_trace_not_found(query.flow, query.category)
                if isinstance(query, _ConversationTraceRequest) else _conversation_diagnostics_not_found(query.flow))
            return
        if isinstance(query, _ConversationTraceRequest):
            try:
                page = application.xingshi_graph.diagnostic_trace_page_for_run(
                    str(record.state.run_id), category=query.category, cursor=query.cursor,
                    scope=[query.current_owner_person_id, query.current_workspace_id,
                        query.request_id, query.flow])
            except ValueError:
                responder.fail("beichen.conversation_trace_cursor_invalid")
                return
            except Exception:
                responder.fail("beichen.conversation_diagnostics_trace_unavailable", retryable=True)
                return
            responder.complete({"schema_version": 1, "lookup_status": "found",
                "flow": query.flow, "category": query.category,
                "run_id": str(record.state.run_id), "page": page})
            return
        try:
            records = application.xingshi_graph.trace_for_run(
                str(record.state.run_id),
                limit=_CONVERSATION_DIAGNOSTICS_TRACE_LIMIT + 1,
            )
        except Exception:
            responder.fail(
                "beichen.conversation_diagnostics_trace_unavailable",
                retryable=True,
            )
            return
        projection = _conversation_diagnostics_projection(
                flow=query.flow,
                record=record,
                source_event=source_event,
                records=records,
                current_worker_generation=query.current_worker_generation,
            )
        projection['budget'] = conversation_budget_projection(application, str(record.state.run_id))
        responder.complete(projection)

    def _handle_conversation(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        # Repair/legacy callers drive the same bounded consumer, not another
        # conversation implementation. Normal desktop callers submit then poll.
        steps = self._conversation_steps(request, responder, cancelled)
        try:
            next(steps)
            while True:
                steps.send(responder)
                time.sleep(RESPONSE_POLL_SECONDS)
        except StopIteration:
            return

    def _submit_conversation(self, request, responder, cancelled) -> None:
        with self._conversations_lock:
            if request.request_id in self._conversations:
                responder.fail("sidecar.request_duplicate")
                return
            if len(self._conversations) >= MAX_SIDECAR_HOST_RUN_AUTHORITIES:
                responder.fail("sidecar.concurrency_limit_reached", retryable=True)
                return
            steps = self._conversation_steps(request, responder, cancelled)
            entry = (steps, cancelled, threading.Lock())
            self._conversations[request.request_id] = entry
        try:
            with entry[2]:
                submitted = next(steps)
            responder.complete(submitted)
        except StopIteration:
            with self._conversations_lock:
                self._conversations.pop(request.request_id, None)
        except BaseException:
            with self._conversations_lock:
                self._conversations.pop(request.request_id, None)
            steps.close()
            raise

    def _poll_conversation(self, request, responder) -> None:
        request_id = request.payload.get("request_id")
        with self._conversations_lock:
            entry = self._conversations.get(request_id)
        if entry is None:
            responder.fail("beichen.conversation_not_found")
            return
        steps, cancelled, lock = entry
        if not lock.acquire(blocking=False):
            responder.fail("beichen.conversation_poll_busy", retryable=True)
            return
        try:
            if self.yichen_bridge is not None:
                self.yichen_bridge.retain(request_id)
            if request.payload.get("cancelled") is True:
                cancelled.set()
            pending = steps.send(responder)
            # STT may first admit the Run during a poll, not the initial submit.
            # A live generator yield is never a terminal conversation result.
            responder.complete({"status": "pending", **pending})
        except StopIteration:
            with self._conversations_lock:
                self._conversations.pop(request_id, None)
        except BaseException:
            with self._conversations_lock:
                self._conversations.pop(request_id, None)
            steps.close()
            raise
        finally:
            lock.release()

    def _conversation_steps(self, request, responder, cancelled):
        from core.llm_core.runtime import LLMCoreRuntime

        application = self.application
        adapter = self.adapter
        if application is None or adapter is None:
            responder.fail("beichen.runtime_not_started", retryable=True)
            return
        bridge = self.yichen_bridge
        history = self.conversation_history
        history_payload: dict[str, Any] | None = None
        assistant_text: list[str] = []
        assistant_attachments: list[dict[str, Any]] = []
        assistant_progress: dict[str, dict[str, Any]] = {}
        assistant_blocks: list[dict[str, Any]] = []
        progress_sequence = 0
        conversation_succeeded = False
        response_history_written = False
        terminal_delivery_replayed = False
        fatal_history_failure: ConversationHistoryStoreError | None = None
        run_id: str | None = None
        native_closure_reason = "native_conversation_consumer_failed"
        speech_status: dict[str, Any] | None = None
        model_admission = None
        vision_observer = False
        visible_text: NativeTextStream | None = None
        native_text_streams = None
        recovery_cache = getattr(self, "cognition_recovery_cache", None)

        def record_user_history(text: str) -> None:
            if history is None:
                return
            try:
                history.record_message(
                    workspace_id=payload["history_workspace_id"],
                    actor_id=payload["actor_id"],
                    session_id=payload["session_id"],
                    message_id=f"{request.request_id}:user",
                    request_id=request.request_id,
                    role="user",
                    text=text,
                    attachments=[
                        history_attachment(item) for item in payload["attachments"]
                    ],
                )
            except ConversationHistoryStoreError as error:
                if error.beichen_requires_repair:
                    raise
                responder.event(
                    "status",
                    {
                        "kind": "status",
                        "status": "warning",
                        "phase": "status",
                        "text": "本次对话历史暂时无法保存",
                    },
                )
            except Exception:
                responder.event(
                    "status",
                    {
                        "kind": "status",
                        "status": "warning",
                        "phase": "status",
                        "text": "本次对话历史暂时无法保存",
                    },
                )

        def capture_progress(value: dict[str, Any]) -> None:
            nonlocal progress_sequence
            if value.get("kind") == "conversation_debug" or value.get("reasoning") is not None:
                return
            progress_sequence += 1
            progress = history_progress(
                value,
                fallback_item_id=f"status-{progress_sequence}",
            )
            if progress is not None:
                progress = _append_progress_block(assistant_blocks, progress)
                assistant_progress[str(progress["item_id"])] = progress

        def emit_visible_text(invocation_id: str | None = None) -> None:
            if visible_text is not None:
                for frame in visible_text.drain(invocation_id):
                    responder.event("delta", frame)

        def record_conversation_activity() -> None:
            if bridge is None:
                raise ValueError("xingshi.organizer.activity_host_unavailable")
            if recovery_cache is not None and recovery_cache.is_active():
                return
            try:
                bridge.record_active_user_activity(
                    request.request_id,
                    occurred_at_unix_ms=int(time.time() * 1000),
                )
            except SidecarHostGatewayError as error:
                if error.code != XINGSHI_FORMAL_QUARANTINED or recovery_cache is None:
                    raise
                recovery_cache.arm(
                    trigger=FORMAL_QUARANTINE_TRIGGER,
                    incident_id=f"activity-{request.request_id}",
                )
                responder.event(
                    "status",
                    {
                        "kind": "status",
                        "status": "warning",
                        "phase": "status",
                        "text": "正式认知系统已隔离，当前使用修复暂存上下文",
                    },
                )

        try:
            payload = _validate_conversation_payload(
                request.payload,
                allowed_root=self.roots.data_root,
                allow_vision_capture_modes=bridge is not None and request.operation == CONVERSATION_SUBMIT_OPERATION,
                allow_vision_observer=bridge is not None and request.operation == CONVERSATION_SUBMIT_OPERATION,
                reserve_vision_observer_surface=request.operation == CONVERSATION_SUBMIT_OPERATION,
                native_stream_owner=(self._native_owner_person_id if bridge is not None
                                     and request.operation == CONVERSATION_SUBMIT_OPERATION else None),
                describe_borrowed=(None if bridge is None or request.operation != "conversation.submit" else
                    lambda attachment_id: bridge.describe_local_borrowed_file(request.request_id, attachment_id)),
            )
            vision_observer = vision_observer_requested(payload["trusted_host_scope"])
            core = getattr(application, "llm_core_runtime", None)
            if (isinstance(core, LLMCoreRuntime) and core.config_store.channels_default_available
                    and (payload["speech_input"] or _native_tts_reply_policy_applies(payload))):
                answer = payload["interaction_response"]
                if answer is None:
                    model_admission = application._capture_run_models()
                elif answer["decision"] != InteractionDecision.CANCELLED:
                    _require_native_interaction(application, payload)
                    model_admission = application.runtime.admitted_model_snapshot(answer["run_id"])
                    if model_admission is None:
                        raise ValueError("beichen.model_route_unavailable")
            speech_options = {"_model_snapshot": model_admission} if model_admission is not None else {}
            internal_hints: list[tuple[str, str]] = []
            if payload["speech_input"]:
                speech_status = {
                    "kind": "status",
                    "item_id": "speech-transcription",
                    "status": "progress",
                    "phase": "status",
                    "text": "正在识别语音",
                }
                responder.event("status", speech_status)
                capture_progress(speech_status)
                voice_attachments = [
                    attachment
                    for attachment in payload["attachments"]
                    if attachment.metadata.get("capture_origin") == "desktop_microphone"
                ]
                transcripts: list[str] = []
                transcription_failure: SpeechServiceError | None = None
                for attachment in voice_attachments:
                    try:
                        preparation = self._speech_input_worker.submit(
                            application.speech.transcribe_file,
                            _local_attachment_path(attachment),
                            trusted_inside_data_root=True,
                            cancellation_check=cancelled.is_set,
                            **speech_options,
                        )
                        while not preparation.done():
                            if cancelled.is_set():
                                responder.fail("speech.inference_cancelled")
                                return
                            responder = yield {"status": "preparing", "phase": "speech_transcription"}
                        transcript_item = preparation.result()
                        if not isinstance(transcript_item, str):
                            raise SpeechServiceError("speech.transcription_invalid")
                        if not transcript_item.strip():
                            raise SpeechServiceError("speech.transcription_empty")
                    except Exception as error:
                        if cancelled.is_set():
                            responder.fail("speech.inference_cancelled")
                            return
                        code = error.code if isinstance(error, SpeechServiceError) else "speech.transcription_failed"
                        if transcription_failure is None:
                            transcription_failure = (error if isinstance(error, SpeechServiceError)
                                                     else SpeechServiceError(code, retryable=True))
                        internal_hints.append((code, "本次语音无法识别，请根据已有输入处理，不要编造转写内容。"))
                        continue
                    if cancelled.is_set():
                        raise SpeechServiceError("speech.inference_cancelled")
                    transcripts.append(transcript_item.strip())
                transcript = "\n".join(transcripts)
                payload["text"] = "\n".join(
                    item for item in (payload["text"].strip(), transcript) if item
                )
                visible_chat_attachments = [
                    attachment
                    for attachment in payload["attachments"]
                    if attachment not in voice_attachments
                ]
                # Page context is background, not a new message or a transcript.
                if not payload["text"].strip() and not visible_chat_attachments:
                    raise transcription_failure or SpeechServiceError("speech.transcription_empty")
                payload["input_modality"] = InteractionInputModality.VOICE
                speech_status = {
                    **speech_status,
                    "status": "warning" if internal_hints else "success",
                    "text": "部分语音无法识别" if internal_hints else "语音识别完成",
                }
                responder.event("status", speech_status)
                capture_progress(speech_status)
            else:
                visible_chat_attachments = payload["attachments"]
            if cancelled.is_set():
                responder.fail(
                    "speech.inference_cancelled"
                    if payload["speech_input"]
                    else "sidecar.request_cancelled"
                )
                return
            if bridge is not None:
                bridge.begin(request.request_id)
            payload["model_text"] = "\n\n".join(
                item
                for item in (payload["context_text"].strip(), payload["text"])
                if item.strip()
            )
            focus_span = _native_caption_focus_span(payload)
            caption_focus = {"caption_focus_span": focus_span} if focus_span is not None else {}
            payload["model_attachments"] = [
                *payload["context_attachments"],
                *visible_chat_attachments,
            ]
            route: dict[str, Any] | None = None
            if payload["interaction_response"] is None:
                if model_admission is not None and model_admission.primary is not None:
                    route = _select_admitted_chat_route(model_admission)
                else:
                    configured_route = application.model_role_settings.binding("primary_chat")
                    selected_route = application.model_role_settings.runnable_binding("primary_chat")
                    if configured_route is not None and selected_route is None:
                        raise ValueError("beichen.model_route_unavailable")
                    route = _select_chat_route(application, selected_route)
            if payload["text"].strip() or payload["attachments"]:
                history_payload = payload
            interaction_response = payload["interaction_response"]
            defer_activity_until_cancel = bool(
                interaction_response is not None
                and interaction_response["decision"] == InteractionDecision.CANCELLED
            )
            deduplication_key = (
                f"{application.native_connector.connector_id}:"
                f"{'interaction:' if interaction_response is not None else ''}"
                f"{request.request_id}"
            )
            duplicate_record = application.runtime_state.run_repository.find_by_deduplication_key(
                deduplication_key
            )
            if (
                duplicate_record is not None
                and duplicate_record.native_response_closed_reason == NATIVE_CONVERSATION_INTERRUPTED
            ):
                raise ValueError("beichen.conversation_interrupted_by_restart")
            if not vision_observer and not defer_activity_until_cancel and duplicate_record is None:
                record_conversation_activity()
        except SpeechServiceError as error:
            speech_status = {
                **(speech_status or {"kind": "status", "phase": "status"}),
                "status": "error",
                "text": _speech_error_text(error.code),
            }
            responder.event(
                "status",
                speech_status,
            )
            capture_progress(speech_status)
            responder.fail(error.code, retryable=error.retryable)
            if bridge is not None:
                bridge.end(request.request_id)
            return
        except ValueError as error:
            responder.fail(str(error))
            if bridge is not None:
                bridge.end(request.request_id)
            return
        except HubRuntimeError as error:
            responder.fail(error.code, retryable=error.retryable)
            if bridge is not None:
                bridge.end(request.request_id)
            return
        except SidecarHostGatewayError as error:
            _record_host_gateway_failure(
                application,
                {**error.diagnostic, "parent_request_id": request.request_id,
                 "operation": XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
                 "stage": "conversation.activity_record", "error_code": error.code,
                 "trace_id": request.trace.get("trace_id")},
            )
            responder.fail(
                "xingshi.organizer.activity_record_failed",
                retryable=True,
            )
            if bridge is not None:
                bridge.end(request.request_id)
            return
        except CognitionRecoveryCacheError as error:
            responder.fail(error.code, retryable=error.retryable)
            if bridge is not None:
                bridge.end(request.request_id)
            return
        try:
            trusted_scope = payload.get("trusted_host_scope")
            bind_on_admission = (
                bridge is not None and isinstance(trusted_scope, dict)
                and (request.operation == CONVERSATION_SUBMIT_OPERATION
                     or vision_observer or trusted_scope.get("host_command_operator") is True)
            )
            desktop_expression_delivery = (
                bind_on_admission and request.operation == CONVERSATION_SUBMIT_OPERATION
                and not vision_observer and _native_surface_id(payload) not in NATIVE_TTS_SILENT_SURFACE_IDS
            )
            if (desktop_expression_delivery and payload["native_visible_text_stream"] and self.shared_services_ready()
                    and (history_payload is not None or interaction_response is not None)):
                native_text_streams = application.llm_gateway.native_text_streams

            def visible_text_admitted() -> bool:
                return (not cancelled.is_set() and self.application is application and self.yichen_bridge is bridge
                        and self._native_owner_person_id == payload["actor_id"] and self.shared_services_ready())

            retain_on_admission = (not vision_observer and isinstance(trusted_scope, dict)
                                   and self._native_owner_person_id == payload["actor_id"] and bool(visible_chat_attachments))
            if bind_on_admission or retain_on_admission:
                def submit_bound_event(event, **options):
                    if desktop_expression_delivery:
                        event = bind_native_expression_reply(event)

                    def bind(accepted):
                        nonlocal visible_text
                        if bind_on_admission and (accepted.accepted or accepted.duplicate):
                            bridge.bind_run(str(accepted.run_id), request.request_id)
                        if retain_on_admission and accepted.accepted and not accepted.duplicate:
                            application.historical_attachments.remember_inbound(
                                event, visible_ids={item.attachment_id for item in visible_chat_attachments},
                            )
                        if (native_text_streams is not None and accepted.scheduled and not accepted.duplicate
                                and event.source.external_event_id == request.request_id):
                            visible_text = native_text_streams.open(request.request_id, str(accepted.run_id), visible_text_admitted)
                    return application.runtime.submit_event_with_acceptance(event, on_accepted=bind, **options)

                # Bind the exact native parent before the coordinator can execute the Run.
                adapter = NativeFrontendAdapter(application, event_submitter=submit_bound_event)
            thinking_status = {
                "kind": "status",
                "status": "progress",
                "phase": "thinking",
                "text": "正在思考",
            }
            if history is not None and history_payload is not None:
                record_user_history(payload["text"])
            page_context = {} if vision_observer else _page_context(payload["activity_context"])
            automatic_speech_requested = False
            if _native_tts_reply_policy_applies(payload):
                try:
                    automatic_speech_requested = application.framework_channel.settings.load().should_synthesize_reply(
                        payload.get("input_modality")
                    )
                except (OSError, ValueError):
                    policy_status = {
                        "kind": "status", "item_id": "speech-reply-policy", "status": "warning",
                        "phase": "status", "text": "语音回复设置暂不可用，本次保留文字回复",
                    }
                    responder.event("status", policy_status)
                    capture_progress(policy_status)
            speech_preparation_budget = (application.speech.synthesis_delivery_timeout_seconds(90, model_admission)
                                         if automatic_speech_requested else 90)
            ai_avatar_output = AiAvatarActionOutputFilter(
                page_context.get("ai_avatar_mode"),
                page_context.get("ai_avatar_control_profile"),
            )

            delivered_headers: list[dict[str, Any]] | None = None

            def delivered_header(value: dict[str, Any]) -> dict[str, Any]:
                nonlocal delivered_headers
                if not terminal_delivery_replayed and history is not None and history_payload is not None:
                    if delivered_headers is None:
                        delivered_headers = history.native_assistant_attachment_headers(
                            source_workspace_id=history_payload["workspace_id"], history_workspace_id=history_payload["history_workspace_id"],
                            actor_id=history_payload["actor_id"], session_id=history_payload["session_id"], request_id=request.request_id,
                        )
                    for index, header in enumerate(delivered_headers):
                        if header["attachment_id"] == value["attachment_id"]:
                            return delivered_headers.pop(index)
                return history_attachment(value)

            def emit_response_items(response: HubResponse, *, delivered_replay: bool = False) -> None:
                if any(
                    item.kind == "attachment"
                    and isinstance(item.attachment.metadata.get("meme"), dict)
                    for item in response.items
                ) and not application.framework_channel.settings.load().meme_enabled:
                    raise ValueError("beichen.memes.channel_disabled")
                response_has_text = False
                for item in response.items:
                    if response.kind == HubResponseKind.ERROR and isinstance(
                        item, ResponseErrorItem
                    ):
                        model_status = _conversation_model_failure_status(item, response.metadata)
                        if model_status is not None:
                            responder.event("status", model_status)
                            capture_progress(model_status)
                        public_code, _ = _public_conversation_error_failure(item)
                        item_payload = {"kind": "error", "code": public_code}
                    else:
                        item_payload = item.model_dump(mode="json")
                    if item_payload.get("kind") == "text":
                        if not response_has_text and assistant_text:
                            _emit_ai_avatar_output(responder, ai_avatar_output.feed("\n\n"),
                                                   assistant_text, assistant_blocks)
                        response_has_text = True
                        _emit_ai_avatar_output(
                            responder,
                            ai_avatar_output.feed(str(item_payload["text"])),
                            assistant_text,
                            assistant_blocks,
                        )
                        continue
                    if item_payload.get("kind") in {"attachment", "input_request", "confirmation_request"}:
                        _emit_ai_avatar_output(
                            responder, ai_avatar_output.flush(), assistant_text, assistant_blocks,
                        )
                    emitted = _emit_response_item(
                        responder,
                        item_payload,
                        artifact_manager=application.llm_core_runtime.artifacts,
                        meme_library=getattr(application, "meme_library", None),
                        data_chart_service=getattr(application, "data_chart_service", None),
                        run_id=response.run_id,
                        delivered_replay=delivered_replay,
                    )
                    if emitted is not None and emitted.get("kind") == "status":
                        capture_progress(emitted)
                    elif emitted is not None and emitted.get("kind") in {"attachment", "native_attachment_replay"}:
                        if emitted["kind"] == "native_attachment_replay":
                            attachment = delivered_header(item_payload["attachment"])
                        else:
                            attachment = history_attachment(emitted["attachment"])
                            meme = emitted["attachment"].get("metadata", {}).get("meme")
                            if isinstance(meme, dict):
                                attachment["metadata"] = {"meme": meme}
                        assistant_attachments.append(attachment)
                        assistant_blocks.append({
                            "kind": "attachment", "attachment_id": attachment["attachment_id"],
                        })
                    elif emitted is not None and emitted.get("kind") in {"input_request", "confirmation_request"}:
                        from .framework_content import contains_interaction_question, interaction_question_text

                        question = interaction_question_text(item)
                        if question is not None and not contains_interaction_question("".join(assistant_text), question):
                            _append_conversation_history_text(
                                ("\n\n" if assistant_text else "") + question,
                                assistant_text,
                                assistant_blocks,
                            )

            if interaction_response is None:
                if route is None:
                    raise AssertionError("conversation route disappeared")
                submitted = adapter.submit_message(
                    text=payload["model_text"],
                    channel_id=route["channel_id"],
                    model_id=route["model_id"],
                    session_id=payload["session_id"],
                    workspace_id=payload["workspace_id"],
                    actor_id=payload["actor_id"],
                    actor_name=payload["actor_name"],
                    work_mode_id=None,
                    page_context=page_context,
                    attachments=payload["model_attachments"],
                    external_event_id=request.request_id,
                    trusted_host_scope=payload["trusted_host_scope"],
                    input_modality=payload.get("input_modality"),
                    internal_hints=internal_hints,
                    **caption_focus,
                    **speech_options,
                )
            else:
                _require_native_interaction(application, payload)
                if interaction_response["decision"] == InteractionDecision.CANCELLED:
                    try:
                        record_conversation_activity()
                    except ValueError as error:
                        responder.fail(str(error))
                        return
                    except SidecarHostGatewayError:
                        responder.fail(
                            "xingshi.organizer.activity_record_failed",
                            retryable=True,
                        )
                        return
                    cancelled_state = application.runtime.cancel_run(
                        interaction_response["run_id"],
                        reason="native_interaction_cancelled",
                    )
                    if cancelled_state.status != HubRunStatus.CANCELLED:
                        raise ValueError("beichen.interaction_response_invalid")
                    record_user_history("取消任务")
                    conversation_succeeded = True
                    responder.complete(
                        {
                            "status": "cancelled",
                            "run_id": interaction_response["run_id"],
                        }
                    )
                    return
                if model_admission is not None and model_admission.primary is not None:
                    channel_id, model_id = model_admission.primary["channel_id"], model_admission.primary["model_id"]
                else:
                    personality_binding = application.personality_model.read().binding
                    if personality_binding is None:
                        raise ValueError("beichen.interaction_response_invalid")
                    channel_id, model_id = personality_binding.channel_id, personality_binding.model_id
                submitted = adapter.submit_interaction(
                    run_id=interaction_response["run_id"],
                    interaction_id=interaction_response["interaction_id"],
                    interaction_kind=interaction_response["kind"],
                    decision=interaction_response["decision"],
                    decision_feedback=interaction_response.get("decision_feedback"),
                    text=payload["model_text"],
                    channel_id=channel_id,
                    model_id=model_id,
                    session_id=payload["session_id"],
                    workspace_id=payload["workspace_id"],
                    actor_id=payload["actor_id"],
                    actor_name=payload["actor_name"],
                    work_mode_id=None,
                    page_context=page_context,
                    attachments=payload["model_attachments"],
                    external_event_id=request.request_id,
                    trusted_host_scope=payload["trusted_host_scope"],
                    input_modality=payload.get("input_modality"),
                    internal_hints=internal_hints,
                    **caption_focus,
                )
                if (
                    interaction_response["kind"] == InteractionKind.CONFIRMATION
                    and history_payload is None
                    and submitted.get("resumed") and not submitted.get("duplicate")
                ):
                    history_payload = payload
                    from .interaction_answers import native_decision_text

                    record_user_history(native_decision_text(
                        interaction_response["decision"], interaction_response.get("decision_feedback"),
                    ))
            run_id = str(submitted["run_id"])
            if submitted.get("accepted") and not submitted.get("duplicate"):
                scope = payload.get("trusted_host_scope")
                if isinstance(scope, dict) and payload["text"].strip():
                    application.runtime.live_conversation.publish(
                        "native", scope["workspace_id"], payload["session_id"],
                        f"{request.request_id}:user", payload["text"], "user", scope["owner_id"],
                    )
            if bridge is not None and not bind_on_admission:
                bridge.bind_run(run_id, request.request_id)
            def completed_payload():
                result = {"status": "completed", "run_id": run_id}
                reason = getattr(application.runtime.get_run(run_id), "completion_reason", None)
                if reason is not None:
                    result["completion_reason"] = reason
                return result
            responder = yield submitted
            if not vision_observer and bool(submitted.get("duplicate")):
                delivered = [
                    result.response
                    for result in application.runtime.inspect_run_responses(run_id)
                    if result.status == ResponseDeliveryStatus.DELIVERED
                    and result.response is not None
                ]
                delivered.sort(key=lambda response: response.sequence)
                delivered_terminal = next(
                    (
                        response
                        for response in reversed(delivered)
                        if response.kind
                        in {
                            HubResponseKind.FINAL,
                            HubResponseKind.ERROR,
                            HubResponseKind.INTERACTION,
                        }
                    ),
                    None,
                )
                # An acknowledged terminal owns the history, including progress
                # absent from the outbox's replay presentation.
                terminal_delivery_replayed = delivered_terminal is not None
                for response in delivered:
                    if delivered_terminal is None or response.sequence <= delivered_terminal.sequence:
                        emit_response_items(response, delivered_replay=True)
                        cached = getattr(application.runtime.inspect_response(response.response_id), "prepared_delivery", None) or {}
                        for attachment in cached.get("attachments", []):
                            _emit_response_item(responder, {"kind": "attachment", "attachment": attachment},
                                                artifact_manager=application.llm_core_runtime.artifacts, delivered_replay=True)
                            assistant_attachments.append(delivered_header(attachment))
                if delivered_terminal is not None:
                    _emit_ai_avatar_output(
                        responder,
                        ai_avatar_output.flush(),
                        assistant_text,
                        assistant_blocks,
                    )
                    if delivered_terminal.kind == HubResponseKind.FINAL:
                        conversation_succeeded = True
                        responder.complete(completed_payload())
                    elif delivered_terminal.kind == HubResponseKind.ERROR:
                        code, retryable = _public_conversation_response_failure(
                            delivered_terminal
                        )
                        responder.fail(code, retryable=retryable)
                    else:
                        conversation_succeeded = True
                        responder.complete(
                            {"status": "waiting_for_interaction", "run_id": run_id}
                        )
                    return
            consumer_id = f"sidecar-{request.request_id}"
            expression_root = (
                application.runtime.get_run_record(run_id).root_event
                if desktop_expression_delivery and automatic_speech_requested else None
            )
            deadline = time.monotonic() + application.agent_runner.config.max_active_seconds if vision_observer else None
            seen_progress_records: set[str] = set()
            cot_scope = {
                "workspace_id": payload["workspace_id"],
                "actor_id": payload["actor_id"],
                "session_id": payload["session_id"],
                "request_id": request.request_id,
            }
            next_progress_check = 0.0
            started = False
            terminal_publication_deadline = None
            while deadline is None or time.monotonic() < deadline:
                if cancelled.is_set():
                    if visible_text is not None:
                        visible_text.invalidate()
                        emit_visible_text()
                    native_closure_reason = "native_conversation_cancelled"
                    application.runtime.cancel_run(
                        run_id, reason="sidecar_request_cancelled"
                    )
                    responder.fail("sidecar.request_cancelled")
                    return
                now = time.monotonic()
                current = application.runtime.get_run(run_id)
                if vision_observer:
                    # Only the correlated outbound tool can publish an observer alert.
                    if current.status == HubRunStatus.COMPLETED:
                        conversation_succeeded = True
                        responder.complete(completed_payload())
                        return
                    if current.status == HubRunStatus.CANCELLED:
                        responder.fail("sidecar.request_cancelled")
                        return
                    if current.status in {HubRunStatus.WAITING_FOR_INPUT, HubRunStatus.WAITING_FOR_CONFIRMATION}:
                        responder.fail("beichen.conversation_vision_observer_interaction_unsupported")
                        return  # The conversation closure below cancels the parked Run.
                    if current.status in {HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}:
                        code, retryable = _public_conversation_run_failure(current)
                        responder.fail(code, retryable=retryable)
                        return
                    responder = yield {"status": "pending", "run_id": run_id, "current_status": current.status.value}
                    continue
                terminal_response_expected = False
                if current.status in {HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}:
                    retry_terminal = getattr(application.runtime, "retry_native_terminal_response", None)
                    if callable(retry_terminal):
                        terminal_response_expected = retry_terminal(run_id)
                if not started and current.status != HubRunStatus.QUEUED:
                    deadline = now + application.agent_runner.config.max_active_seconds
                    responder.event("status", thinking_status)
                    capture_progress(thinking_status)
                    started = True
                if now >= next_progress_check:
                    for progress in _emit_tool_progress(
                        application, run_id, responder, seen_progress_records,
                        cot_scope=cot_scope,
                    ):
                        capture_progress(progress)
                    next_progress_check = now + 0.2
                deliveries = application.runtime.claim_responses(
                    adapter="native_frontend",
                    instance_id="native-default",
                    consumer_id=consumer_id,
                    limit=1,
                    lease_seconds=max(120, speech_preparation_budget + 30),
                    run_id=run_id,
                )
                for delivery in deliveries:
                    response = delivery.response
                    speech_attachment = None
                    speech_error = None
                    output_modality = None
                    # Text items can split avatar commands mid-token, just as
                    # the visible output stream does; preserve their boundaries.
                    expressions = native_expression_reply_supported(expression_root, target=response.reply_target)
                    response_text = "".join(
                        native_expression_as_plain_text(item.text) if expressions else item.text
                        for item in response.items
                        if isinstance(item, ResponseTextItem)
                    )
                    speech_filter = AiAvatarActionOutputFilter(page_context.get("ai_avatar_mode"), page_context.get("ai_avatar_control_profile"))
                    response_text = "".join(segment.value for segment in [*speech_filter.feed(response_text), *speech_filter.flush()] if segment.kind == "text")
                    has_audio = any(
                        getattr(getattr(item, "attachment", None), "media_type", None) == AttachmentMediaType.AUDIO
                        for item in response.items
                    )
                    prepared = getattr(delivery, "prepared_delivery", None)
                    if prepared is not None:
                        cached_attachments = prepared.get("attachments", [])
                        speech_attachment = AttachmentReference.model_validate(cached_attachments[0]) if cached_attachments else None
                        if prepared.get("speech_error"):
                            speech_error = safe_speech_preparation_error(prepared["speech_error"])
                        if speech_attachment is not None:
                            output_modality = OutputDeliveryModality.TEXT_AND_VOICE
                    if prepared is None and automatic_speech_requested and response_text and not has_audio:
                        speech_status = {"kind": "status", "item_id": "speech-synthesis", "status": "progress", "phase": "status", "text": "正在生成语音"}
                        responder.event("status", speech_status)
                        capture_progress(speech_status)
                        preparation_started = time.monotonic()
                        preparation_deadline = preparation_started + speech_preparation_budget
                        speech_stage = "speech_delivery_queue"
                        stop_synthesis = threading.Event()
                        try:
                            while True:
                                if time.monotonic() >= preparation_deadline:
                                    raise SpeechServiceError("speech.inference_timed_out")
                                try:
                                    synthesis = self._speech_output_worker.submit(
                                        application.speech.synthesize, response_text,
                                        voice=payload["speech_voice_id"],
                                        cancellation_check=lambda stop=stop_synthesis: cancelled.is_set() or stop.is_set(),
                                        **speech_options,
                                    )
                                    break
                                except BlockingCallBusy:
                                    if cancelled.is_set():
                                        raise SpeechServiceError("speech.inference_cancelled")
                                    if time.monotonic() >= preparation_deadline:
                                        raise SpeechServiceError("speech.inference_timed_out")
                                    responder = yield {"status": "pending", "run_id": run_id}
                            speech_stage = "speech_delivery_wait"
                            while not synthesis.done():
                                if cancelled.is_set():
                                    raise SpeechServiceError("speech.inference_cancelled")
                                if time.monotonic() >= preparation_deadline:
                                    raise SpeechServiceError("speech.inference_timed_out")
                                responder = yield {"status": "pending", "run_id": run_id}
                            media_asset = synthesis.result()
                            speech_stage = "speech_output_artifact"
                            speech_attachment = _attachment_from_media_asset(media_asset)
                            output_modality = OutputDeliveryModality.TEXT_AND_VOICE
                        except Exception as error:
                            if cancelled.is_set():
                                application.runtime.cancel_run(run_id, reason="sidecar_request_cancelled")
                                responder.fail("speech.inference_cancelled")
                                return
                            diagnostic = speech_preparation_diagnostic(
                                error, stage=speech_stage, started_at=preparation_started,
                                text_chars=len(response_text), fallback_code="speech.synthesis_failed",
                            )
                            speech_error = diagnostic["error_code"]
                            self._record_native_speech_event(application, "speech.synthesis_failed", {
                                **diagnostic, "run_id": run_id, "response_id": response.response_id,
                            })
                        finally:
                            stop_synthesis.set()
                        speech_status = {**speech_status, "status": "warning" if speech_error else "success", "text": _speech_output_error_text(speech_error) if speech_error else "语音生成完成"}
                        responder.event("status", speech_status)
                        capture_progress(speech_status)
                        application.runtime.save_response_preparation(
                            response.response_id, consumer_id=delivery.consumer_id, lease_id=delivery.lease_id,
                            prepared_delivery={"attachments": [speech_attachment.model_dump(mode="json")] if speech_attachment is not None else [], "speech_error": speech_error},
                        )
                    response_text_start = len(assistant_text)
                    emit_response_items(response)
                    if speech_attachment is not None:
                        _emit_response_item(responder, {"kind": "attachment", "attachment": speech_attachment.model_dump(mode="json")}, artifact_manager=application.llm_core_runtime.artifacts)
                        assistant_attachments.append(history_attachment(speech_attachment.model_dump(mode="json")))
                    if response.kind in {HubResponseKind.FINAL, HubResponseKind.ERROR, HubResponseKind.INTERACTION}:
                        _emit_ai_avatar_output(responder, ai_avatar_output.flush(), assistant_text, assistant_blocks)
                    if history is not None and history_payload is not None:
                        response_progress = list(assistant_progress.values())
                        if response.kind in {HubResponseKind.FINAL, HubResponseKind.INTERACTION, HubResponseKind.ERROR}:
                            terminal_state = "failed" if response.kind == HubResponseKind.ERROR else "completed"
                            response_progress = [
                                {**item, "state": terminal_state} if item.get("state") == "running" else item
                                for item in response_progress
                            ]
                        history.record_message(
                            workspace_id=history_payload["history_workspace_id"], actor_id=history_payload["actor_id"],
                            session_id=history_payload["session_id"], message_id=f"{request.request_id}:assistant",
                            request_id=request.request_id, role="assistant", text="".join(assistant_text), attachments=assistant_attachments,
                            progress=response_progress, blocks=assistant_blocks,
                            update_existing=True,
                        )
                        response_history_written = True
                    acknowledgement = application.runtime.ack_response(
                        response.response_id, consumer_id=delivery.consumer_id, lease_id=delivery.lease_id,
                        output_modality=output_modality,
                    )
                    if speech_error is not None and response_history_written and history_payload is not None:
                        self._submit_native_speech_failure(application, response, speech_error, history_payload)
                    if response.kind == HubResponseKind.FINAL:
                        if (desktop_expression_delivery and history is not None and history_payload is not None
                                and history_payload["history_workspace_id"] == DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
                                and getattr(acknowledgement, "status", None) == ResponseDeliveryStatus.DELIVERED
                                and trusted_scope.get("host_command_operator") is True and visible_text_admitted()):
                            final_text = confirmed_native_text("".join(assistant_text[response_text_start:]))
                            if (final_text is not None and "[[cite:" in final_text
                                    and native_final_text_block(assistant_blocks) == final_text):
                                try:
                                    scope = tuple(trusted_scope[key] for key in (
                                        "owner_id", "principal_id", "workspace_id", "desktop_session_id",
                                        "desktop_worker_generation",
                                    ))
                                    citations = prove_native_public_citations(
                                        application, delivery, request_id=request.request_id,
                                        expected_scope=scope, final_text=final_text,
                                    )
                                    if citations and visible_text_admitted():
                                        history.record_native_public_citations(
                                            source_workspace_id=scope[2], actor_id=scope[0], session_id=scope[3],
                                            request_id=request.request_id, delivered_text=final_text, citations=citations,
                                        )
                                except Exception:
                                    # A missing proof never turns an already delivered answer into a failure.
                                    pass
                        for progress in _emit_tool_progress(
                            application, run_id, responder, seen_progress_records,
                            cot_scope=cot_scope,
                        ):
                            capture_progress(progress)
                        conversation_succeeded = True
                        responder.complete(completed_payload())
                        return
                    if response.kind == HubResponseKind.ERROR:
                        for progress in _emit_tool_progress(
                            application, run_id, responder, seen_progress_records,
                            cot_scope=cot_scope,
                        ):
                            capture_progress(progress)
                        code, retryable = _public_conversation_response_failure(
                            response
                        )
                        responder.fail(code, retryable=retryable)
                        return
                    if response.kind == HubResponseKind.INTERACTION:
                        for progress in _emit_tool_progress(
                            application, run_id, responder, seen_progress_records,
                            cot_scope=cot_scope,
                        ):
                            capture_progress(progress)
                        conversation_succeeded = True
                        responder.complete(
                            {"status": "waiting_for_interaction", "run_id": run_id}
                        )
                        return
                state = application.runtime.get_run(run_id)
                if state.status == HubRunStatus.COMPLETED:
                    # A normal native final is synchronously enqueued before the
                    # coordinator marks its Run completed.  Inspect once so a
                    # final deferred behind earlier response frames is still
                    # streamed, while a legitimate internal-only completion can
                    # close the native request without inventing a timeout.
                    has_native_terminal_response = any(
                        result.response is not None
                        and result.response.reply_target.adapter == "native_frontend"
                        and result.response.reply_target.instance_id
                        == "native-default"
                        and result.response.kind
                        in {
                            HubResponseKind.FINAL,
                            HubResponseKind.ERROR,
                            HubResponseKind.INTERACTION,
                        }
                        for result in application.runtime.inspect_run_responses(
                            run_id
                        )
                    )
                    if not has_native_terminal_response:
                        _emit_ai_avatar_output(
                            responder,
                            ai_avatar_output.flush(),
                            assistant_text,
                            assistant_blocks,
                        )
                        conversation_succeeded = True
                        if getattr(state, "completion_reason", None) == "later_same_path_input":
                            progress = {"kind": "status", "item_id": f"{request.request_id}:handoff",
                                        "status": "success", "phase": "status", "text": "已接续"}
                            responder.event("status", progress)
                            capture_progress(progress)
                        responder.complete(completed_payload())
                        return
                if state.status == HubRunStatus.CANCELLED:
                    if visible_text is not None:
                        visible_text.invalidate()
                        emit_visible_text()
                    responder.fail("sidecar.request_cancelled")
                    return
                if state.status in {
                    HubRunStatus.FAILED,
                    HubRunStatus.TIMED_OUT,
                }:
                    if not terminal_response_expected:
                        retry_terminal = getattr(application.runtime, "retry_native_terminal_response", None)
                        if callable(retry_terminal):
                            terminal_response_expected = retry_terminal(run_id)
                    if terminal_response_expected:
                        has_pending_error = any(
                            result.response is not None
                            and result.response.kind == HubResponseKind.ERROR
                            and result.response.reply_target.adapter == "native_frontend"
                            and result.response.reply_target.instance_id == "native-default"
                            and result.status in {
                                ResponseDeliveryStatus.PENDING,
                                ResponseDeliveryStatus.LEASED,
                            }
                            for result in application.runtime.inspect_run_responses(run_id)
                        )
                        if has_pending_error:
                            terminal_publication_deadline = None
                        else:
                            if terminal_publication_deadline is None:
                                terminal_publication_deadline = now + application.runtime.config.response_publish_timeout_seconds
                            if time.monotonic() >= terminal_publication_deadline:
                                terminal_response_expected = False
                    if not terminal_response_expected:
                        if visible_text is not None:
                            visible_text.invalidate()
                            emit_visible_text()
                        code, retryable = _public_conversation_run_failure(state)
                        responder.fail(code, retryable=retryable)
                        return
                if visible_text is not None:
                    if state.status in {HubRunStatus.QUEUED, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT}:
                        visible_text.invalidate()
                    emit_visible_text(state.current_invocation_id if state.status == HubRunStatus.RUNNING
                                      and state.phase == HubRunPhase.CALLING_MODEL else None)
                responder = yield {"status": "pending", "run_id": run_id,
                                   "current_status": state.status.value}

            native_closure_reason = "native_conversation_timed_out"
            application.runtime.cancel_run(run_id, reason="sidecar_request_timed_out")
            responder.fail("beichen.conversation_timed_out", retryable=True)
        except SidecarHostGatewayError:
            responder.fail("beichen.tool_gateway_unavailable", retryable=True)
        except ConversationHistoryStoreError as error:
            if error.beichen_requires_repair:
                fatal_history_failure = error
                raise
            responder.fail(error.code, retryable=error.retryable)
        except Exception:
            responder.fail("beichen.conversation_submit_failed", retryable=True)
        finally:
            if visible_text is not None:
                native_text_streams.close(visible_text)
            close_native = getattr(application.runtime, "close_native_conversation", None)
            if run_id is not None and not conversation_succeeded and callable(close_native):
                close_native(run_id, reason_code=native_closure_reason)
            terminal_history_failure: ConversationHistoryStoreError | None = None
            terminal_progress_state = (
                "completed" if conversation_succeeded else "failed"
            )
            persisted_progress = [
                (
                    {**item, "state": terminal_progress_state}
                    if item.get("state") == "running"
                    else item
                )
                for item in assistant_progress.values()
            ]
            for progress in persisted_progress:
                _append_progress_block(assistant_blocks, progress)
            if (
                fatal_history_failure is None
                and not terminal_delivery_replayed
                and history is not None
                and history_payload is not None
                and (assistant_text or assistant_attachments or persisted_progress)
            ):
                try:
                    history.record_message(
                        workspace_id=history_payload["history_workspace_id"],
                        actor_id=history_payload["actor_id"],
                        session_id=history_payload["session_id"],
                        message_id=f"{request.request_id}:assistant",
                        request_id=request.request_id,
                        role="assistant",
                        text="".join(assistant_text),
                        attachments=assistant_attachments,
                        progress=persisted_progress,
                        blocks=assistant_blocks,
                        update_existing=True,
                    )
                except ConversationHistoryStoreError as error:
                    if error.beichen_requires_repair:
                        terminal_history_failure = error
                    else:
                        responder.event(
                            "status",
                            {
                                "kind": "status",
                                "status": "warning",
                                "phase": "status",
                                "text": "回复已生成，但历史记录保存失败",
                            },
                        )
                except Exception:
                    responder.event(
                        "status",
                        {
                            "kind": "status",
                            "status": "warning",
                            "phase": "status",
                            "text": "回复已生成，但历史记录保存失败",
                        },
                    )
            if bridge is not None:
                bridge.end(request.request_id)
            if terminal_history_failure is not None:
                raise terminal_history_failure
            self._dispatch_self_repair()


def _agent_task_service(application: Any) -> Any | None:
    """Find the composed Module 6 service without coupling to its storage port."""

    runtime_state = getattr(application, "runtime_state", None)
    for owner in (runtime_state, application):
        if owner is None:
            continue
        for name in ("agent_tasks", "agent_task_service"):
            service = getattr(owner, name, None)
            if service is not None and callable(getattr(service, "get_task", None)):
                return service
    return None


def _workbench_thread_release_projection(
    status: Literal["pending", "released", "not_found", "unavailable"],
    *,
    thread_status: str | None = None,
    release_requested: bool | None = None,
    error_code: str | None = None,
) -> dict[str, object]:
    return {
        "schema_version": 1,
        "status": status,
        "thread_status": thread_status,
        "release_requested": release_requested,
        "error_code": error_code,
        "observed_at_unix_ms": int(time.time() * 1000),
        "source": "live_sidecar_runtime",
    }


def _record_cognition_recovery_information(
    cache: CognitionRecoveryCache,
    information: Any,
    event_id: str,
) -> None:
    if not cache.is_active():
        return
    direction = getattr(getattr(information, "direction", None), "value", None)
    actor_kind = getattr(getattr(information, "actor", None), "kind", None)
    actor_kind_value = getattr(actor_kind, "value", actor_kind)
    repair_evidence = _project_repair_evidence_for_recovery_cache(information)
    if repair_evidence is not None:
        role = repair_evidence["role"]
        source_instance_id = repair_evidence["source_instance_id"]
        activity_scope = repair_evidence["activity_scope"]
        actor_external_id = repair_evidence["actor_external_id"]
        request_id = repair_evidence["request_id"]
        text_parts = [repair_evidence["text"]]
        attachments: list[dict[str, Any]] = []
    elif direction == "inbound" and actor_kind_value == "human":
        role = "user"
        source_instance_id = str(information.path.stable_endpoint)
        activity_scope = str(information.path.activity_scope)
        actor_external_id = str(information.actor.channel_account_id)
        request_id = event_id
        text_parts = []
        attachments = []
    elif direction == "outbound" and actor_kind_value == "beichen":
        role = "assistant"
        scope = cache.scope_for_source_event(event_id)
        if scope is None:
            return
        source_instance_id = scope["source_instance_id"]
        activity_scope = scope["activity_scope"]
        actor_external_id = scope["actor_external_id"]
        request_id = scope["request_id"]
        text_parts = []
        attachments = []
    else:
        return
    if repair_evidence is None:
        for part in information.content:
            kind = getattr(part, "kind", None)
            if kind == "text":
                text_parts.append(str(part.text))
            elif kind == "attachment":
                attachments.append(part.model_dump(mode="json"))
    runtime = getattr(information, "runtime", None)
    run_id = getattr(runtime, "run_id", None)
    boundary = (
        information.received_at
        or information.sent_at
        or information.observed_at
        or information.standardized_at
    )
    recorded = cache.record_message(
        source_instance_id=source_instance_id,
        activity_scope=activity_scope,
        actor_external_id=actor_external_id,
        request_id=request_id,
        role=role,
        text="\n".join(text_parts),
        attachments=attachments,
        source_event_id=event_id,
        source_information_id=str(information.information_id),
        source_revision=str(information.source_revision),
        source_final_hash=str(information.final_hash),
        experience_order=int(information.experience_order),
        run_id=str(run_id) if run_id is not None else None,
        created_at_unix_ms=int(boundary.timestamp() * 1000),
    )
    if (
        not recorded
        and cache.find_linked_information(
            information_id=str(information.information_id),
            final_hash=str(information.final_hash),
        )
        is None
    ):
        raise CognitionRecoveryCacheError(
            "beichen.cognition_recovery_cache_observation_lost",
            retryable=True,
        )


def _project_repair_evidence_for_recovery_cache(
    information: Any,
) -> dict[str, str] | None:
    category = getattr(getattr(information, "category", None), "value", None)
    direction = getattr(getattr(information, "direction", None), "value", None)
    actor = getattr(information, "actor", None)
    actor_kind = getattr(getattr(actor, "kind", None), "value", None)
    if (
        category != "repair_event"
        or direction != "internal"
        or actor_kind != "system_component"
        or getattr(actor, "channel_account_id", None) != "beichen.recovery.repair_shell"
    ):
        return None
    content = tuple(getattr(information, "content", ()))
    if len(content) != 1:
        return None
    part = content[0]
    if (
        getattr(part, "kind", None) != "structured"
        or getattr(part, "content_type", None) != "beichen.recovery.repair_evidence"
        or not isinstance(getattr(part, "data", None), dict)
    ):
        return None
    data = part.data
    role = data.get("role")
    request_id = data.get("request_id")
    text = data.get("text")
    person_id = data.get("person_id")
    source_instance_id = data.get("source_instance_id")
    activity_scope = data.get("activity_scope")
    actor_external_id = data.get("actor_external_id", person_id)
    if (
        role not in {"user", "assistant", "system"}
        or not all(
            isinstance(value, str) and value.strip()
            for value in (
                request_id,
                person_id,
                source_instance_id,
                activity_scope,
                actor_external_id,
            )
        )
        or not isinstance(text, str)
    ):
        return None
    code = data.get("code")
    if not text.strip() and isinstance(code, str) and code.strip():
        text = f"修复过程记录：{code.strip()}"
    return {
        "role": role,
        "request_id": request_id,
        "text": text,
        "source_instance_id": source_instance_id,
        "activity_scope": activity_scope,
        "actor_external_id": actor_external_id,
    }


def _validate_workbench_terminal_payload(
    value: dict[str, Any],
) -> dict[str, Any]:
    required = {
        "local_task_id",
        "report_ref",
        "execution_ref",
        "terminal_disposition",
        "business_target_ref",
        "logical_work_thread_ref",
        "owner_run_id",
        "finished_at_unix_ms",
    }
    optional = {"result_summary", "failure_summary", "native_feedback_ref"}
    if not isinstance(value, dict) or not required <= set(value) <= required | optional:
        raise ValueError("Workbench terminal payload shape is invalid")
    reference=value.get("native_feedback_ref")
    if reference is not None and (not isinstance(reference,str) or len(reference)!=32
            or any(c not in "0123456789abcdef" for c in reference)):
        raise ValueError("Workbench terminal native reference is invalid")
    bounded_text = {
        "local_task_id": 128,
        "report_ref": 192,
        "execution_ref": 192,
        "owner_run_id": 128,
    }
    for field, limit in bounded_text.items():
        item = value.get(field)
        if not isinstance(item, str) or not item.strip() or len(item) > limit:
            raise ValueError(f"Workbench terminal {field} is invalid")
    disposition = value.get("terminal_disposition")
    if disposition not in {"completed", "failed", "blocked", "cancelled"}:
        raise ValueError("Workbench terminal disposition is invalid")
    result_summary = value.get("result_summary")
    failure_summary = value.get("failure_summary")
    if result_summary is not None and (
        not isinstance(result_summary, str) or len(result_summary) > 8192
    ):
        raise ValueError("Workbench terminal result summary is invalid")
    if failure_summary is not None and (
        not isinstance(failure_summary, str) or len(failure_summary) > 8192
    ):
        raise ValueError("Workbench terminal failure summary is invalid")
    if disposition == "completed":
        if not isinstance(result_summary, str) or failure_summary is not None:
            raise ValueError("Completed Workbench terminal summary is invalid")
    elif result_summary is not None:
        raise ValueError("Non-completed Workbench terminal result is invalid")
    target = value.get("business_target_ref")
    if target is not None and (
        not isinstance(target, str) or not target.strip() or len(target) > 512
    ):
        raise ValueError("Workbench terminal target is invalid")
    finished_ms = value.get("finished_at_unix_ms")
    if (
        isinstance(finished_ms, bool)
        or not isinstance(finished_ms, int)
        or finished_ms < 0
    ):
        raise ValueError("Workbench terminal time is invalid")
    logical_ref = LogicalWorkThreadRef.model_validate(
        value.get("logical_work_thread_ref")
    )
    return {
        **value,
        "result_summary": result_summary,
        "failure_summary": failure_summary,
        "business_target_ref": target,
        "logical_work_thread_ref": logical_ref,
        "finished_at": datetime.fromtimestamp(
            finished_ms / 1000,
            tz=timezone.utc,
        ),
    }


def _workbench_terminal_public_failure(code: str) -> str:
    """Project internal Hub failures to the sidecar's stable namespace."""

    mapped = _WORKBENCH_TERMINAL_HUB_FAILURES.get(code)
    if mapped is not None:
        return mapped
    if code in _WORKBENCH_TERMINAL_PUBLIC_FAILURES:
        return code
    return "beichen.workbench_terminal_submit_failed"


def _record_formal_artifact_diagnostic(application: Any, code: str) -> None:
    evidence = getattr(application, "runtime_evidence", None)
    record = getattr(getattr(evidence, "system_event_journal", None), "record_operational_event", None)
    if callable(record):
        try:
            record(name="xingshi.formal.artifact_maintenance.failed", severity="warning",
                source_component="beichen_hub.formal_artifact_maintenance", payload={"error_code": code})
        except Exception:
            pass


def _record_host_gateway_failure(application: Any, diagnostic: dict[str, object]) -> None:
    evidence = getattr(application, "runtime_evidence", None)
    record = getattr(getattr(evidence, "system_event_journal", None), "record_operational_event", None)
    if not callable(record):
        return
    payload: dict[str, object] = {"exception_type": "SidecarHostGatewayError"}
    for field in ("operation", "stage", "error_code"):
        value = diagnostic.get(field)
        if isinstance(value, str) and re.fullmatch(r"[a-z0-9_]+(?:\.[a-z0-9_]+)+", value):
            payload[field] = value
    for field in ("parent_request_id", "gateway_request_id"):
        value = diagnostic.get(field)
        if isinstance(value, str) and re.fullmatch(r"[!-~]{1,128}", value):
            payload[field] = value
    trace_id = diagnostic.get("trace_id")
    if isinstance(trace_id, str) and re.fullmatch(r"[0-9a-f]{32}", trace_id):
        payload["trace_id"] = trace_id
    try:
        record(name="sidecar.host_gateway.failed", severity="error",
               source_component="beichen_hub.sidecar.host_gateway", payload=payload)
    except Exception:
        return


def _record_agent_task_delivery_event(
    application: Any,
    *,
    name: str,
    severity: str,
    payload: dict[str, Any],
) -> None:
    evidence = getattr(application, "runtime_evidence", None)
    journal = getattr(evidence, "system_event_journal", None)
    record = getattr(journal, "record_operational_event", None)
    if not callable(record):
        return
    try:
        record(
            name=name,
            severity=severity,
            source_component="beichen_hub.agent_tasks.feedback",
            payload=payload,
        )
    except Exception:
        # Journaling is diagnostic only; it must not turn a valid delivery into
        # an endless transport retry.
        return


def _conversation_model_failure_status(
    item: ResponseErrorItem, metadata: dict[str, Any],
) -> dict[str, str] | None:
    if item.code != HUB_AGENT_MODEL_FAILED or "model_failure_diagnostic" not in metadata:
        return None
    try:
        diagnostic = ModelFailureDiagnostic.model_validate(metadata["model_failure_diagnostic"])
    except ValidationError:
        return None
    from core.llm_core.debug import ERROR_CODES

    code = diagnostic.error_code
    label = "模型任务已取消" if code == "TASK-CANCELLED" else ERROR_CODES.get(code)
    if label is None:
        return None
    return {
        "kind": "status", "status": "error", "phase": "status", "item_id": "model-failure",
        "text": f"模型调用失败：{label}（{code}）",
    }


def _public_conversation_response_failure(
    response: HubResponse,
) -> tuple[str, bool]:
    error = next(
        (item for item in response.items if isinstance(item, ResponseErrorItem)),
        None,
    )
    if error is None:
        return "beichen.conversation_failed", False
    return _public_conversation_error_failure(error)


def _public_conversation_error_failure(
    error: ResponseErrorItem,
) -> tuple[str, bool]:
    public = _CONVERSATION_PUBLIC_FAILURES.get(error.code)
    if public is None:
        return "beichen.conversation_failed", False
    return public[0], error.retryable


def _public_conversation_run_failure(state: HubRunState) -> tuple[str, bool]:
    public = (
        _CONVERSATION_PUBLIC_FAILURES.get(state.failure_code)
        if state.failure_code is not None
        else None
    )
    if public is not None:
        return public
    if state.status == HubRunStatus.TIMED_OUT:
        return "beichen.conversation_timed_out", True
    return "beichen.conversation_failed", False


def _resolved_xingshi_formal_time(
    application: BeichenApplication,
) -> dict[str, object]:
    settings = application.hub_settings.load_time_settings()
    timezone_name = settings.get("timezone")
    if not isinstance(timezone_name, str) or not timezone_name:
        raise ValueError("xingshi.formal.time_settings_invalid")
    return {
        "schema_version": 1,
        "timezone_name": timezone_name,
    }


def _recovered_xingshi_formal_time(
    application: BeichenApplication,
) -> dict[str, object]:
    settings = application.hub_settings.load_time_settings()
    timezone_name = settings.get("timezone")
    locked_timezone = settings.get("locked_timezone")
    if (
        not isinstance(timezone_name, str)
        or not timezone_name
        or locked_timezone != timezone_name
    ):
        raise ValueError("xingshi.formal.time_settings_invalid")
    return {
        "schema_version": 1,
        "timezone_name": timezone_name,
        "locked": True,
    }


def _annotate_start_failure(
    exc: BaseException,
    *,
    diagnostic_code: str,
    component_name: str,
    logical_path: str | None,
) -> None:
    try:
        existing_code = getattr(exc, "beichen_diagnostic_code", None)
        if not _valid_start_diagnostic_code(existing_code):
            setattr(exc, "beichen_diagnostic_code", diagnostic_code)
        existing_component = getattr(exc, "beichen_start_component", None)
        if not _valid_start_component(existing_component):
            setattr(exc, "beichen_start_component", component_name)
        existing_path = getattr(exc, "beichen_logical_path", None)
        if logical_path is not None and not _valid_start_logical_path(existing_path):
            setattr(exc, "beichen_logical_path", logical_path)
    except BaseException:
        # Failure annotation must never replace the original startup exception.
        return


def _valid_start_diagnostic_code(value: object) -> bool:
    if not isinstance(value, str) or not 0 < len(value) <= 128 or not value.isascii():
        return False
    segments = value.split(".")
    return len(segments) >= 2 and all(
        segment
        and "a" <= segment[0] <= "z"
        and all(
            "a" <= character <= "z" or character.isdigit() or character == "_"
            for character in segment[1:]
        )
        for segment in segments
    )


def _valid_start_component(value: object) -> bool:
    return (
        isinstance(value, str)
        and 0 < len(value) <= 128
        and value[0].isalnum()
        and value.isascii()
        and all(character.isalnum() or character in "._-" for character in value)
    )


def _valid_start_logical_path(value: object) -> bool:
    if not isinstance(value, str):
        return False
    normalized = value.replace("\\", "/")
    return (
        0 < len(normalized.encode("utf-8")) <= 1024
        and not normalized.startswith("/")
        and ":" not in normalized
        and not any(part == ".." for part in normalized.split("/"))
        and not any(
            ord(character) < 32 or ord(character) == 127 for character in normalized
        )
    )


def _prepare_llm_config(roots: SidecarRoots) -> Path:
    source = roots.resource_root / "core" / "llm_core" / "config"
    target = roots.data_root / "config" / "llm_core"
    if not target.is_dir():
        target.parent.mkdir(parents=True, exist_ok=True)
        temporary = target.with_name(f".{target.name}.{uuid4().hex}.tmp")
        try:
            shutil.copytree(source, temporary)
            os.replace(temporary, target)
        except FileExistsError:
            if not target.is_dir():
                raise
        finally:
            shutil.rmtree(temporary, ignore_errors=True)
    # On supervised boot the native recovery owner has already closed
    # Workbench admission. No normal-generation pause callback is issued
    # while the canonical generation is still being prepared.
    store = ConfigStore(target, channel_permit_root=roots.channel_permit_root)
    previous = None
    if roots.channel_permit_root is not None:
        try:
            previous = store.load_registered_channels()
        except (OSError, ValueError):
            pass  # The existing startup reconcile handles legacy malformed rows.
    migrated_channel_ids, removed_channel_ids = _read_channel_catalog_repairs(target)
    retired_channel_ids = _reconcile_llm_channel_catalog(
        source,
        target,
        channel_id_replacements=migrated_channel_ids,
        removed_channel_ids=removed_channel_ids,
    )
    if previous is not None:
        with store.channel_transaction():
            current = store.load_registered_channels()
            if current.channels != previous.channels:
                updated = store.next_channels(previous, current.channels).model_copy(update={
                    "rejected_channels": current.rejected_channels,
                    "migration_records": current.migration_records,
                })
                store.write_channel_transaction(updated)
    from core.llm_core.bundled_local_channel import bootstrap_bundled_local_channel
    from core.llm_core.channel_registry import ChannelRegistry

    # The supervised canonical owner is the only publisher shared with Workbench.
    if roots.channel_permit_root is not None:
        bootstrap_bundled_local_channel(
            ChannelRegistry(store), resource_root=roots.resource_root, model_asset_root=roots.model_asset_root,
        )
    active_channel_ids = {
        str(channel.get("channel_id"))
        for channel in json.loads(
            (target / "channels.json").read_text(encoding="utf-8")
        ).get("channels", [])
        if isinstance(channel, dict)
    }
    active_migrations = {
        legacy_id: migrated_id
        for legacy_id, migrated_id in migrated_channel_ids.items()
        if migrated_id in active_channel_ids
    }
    inactive_removed_ids = removed_channel_ids - active_channel_ids
    _clear_retired_builtin_route_references(
        roots.data_root,
        retired_channel_ids
        | frozenset(migrated_channel_ids)
        | frozenset(inactive_removed_ids),
        active_migrations,
    )
    _configure_llm_runtime(target, roots.data_root)
    return target


def _speech_error_text(code: str) -> str:
    return {
        "speech.stt_disabled": "语音识别已在星核熔炉中关闭。",
        "speech.tts_disabled": "语音合成已在星核熔炉中关闭。",
        "speech.inference_cancelled": "语音处理已取消。",
        "speech.inference_timed_out": "语音处理超时，请检查本地模型状态后重试。",
        "speech.audio_invalid": "录音文件无效，请重新录制。",
        "speech.audio_unavailable": "录音文件暂时不可用，请重新录制。",
        "speech.transcription_empty": "语音未识别出内容，请改用文字或重新录制。",
    }.get(code, "语音处理失败，请检查星核熔炉中的模型状态。")


def _speech_output_error_text(code: str) -> str:
    reason = {
        "SOVITS-MODEL-MISSING": "未安装所选SoVITS音色模型，请添加准备完成的模型包。",
        "SOVITS-VOICE-DUPLICATE": "SoVITS音色ID重复，请保留一个对应模型包。",
        "SOVITS-MODE-NOT-PREPARED": "所选SoVITS推理档位未准备完成，请选择可用档位。",
        "SOVITS-PACKAGE-INCOMPLETE": "SoVITS模型包资料不完整，请检查模型、分词器和参考文件。",
        "SOVITS-REFERENCE-MISSING": "SoVITS缺少参考音频及对应文本，请在渠道中补齐。",
        "SOVITS-RUNTIME-MISSING": "未安装SoVITS隔离推理运行时。",
    }.get(code)
    return reason + "文字回复不受影响。" if reason else "语音生成失败，文字回复不受影响"


def _reconcile_llm_channel_catalog(
    source: Path,
    target: Path,
    *,
    channel_id_replacements: dict[str, str] | None = None,
    removed_channel_ids: set[str] | None = None,
) -> frozenset[str]:
    source_path = source / "channels.json"
    target_path = target / "channels.json"
    source_payload = json.loads(source_path.read_text(encoding="utf-8"))
    target_payload = json.loads(target_path.read_text(encoding="utf-8"))
    if not isinstance(source_payload, dict) or not isinstance(target_payload, dict):
        raise ValueError("beichen.llm_channels_config_invalid")
    source_channels = source_payload.get("channels")
    target_channels = target_payload.get("channels")
    if not isinstance(source_channels, list) or not isinstance(target_channels, list):
        raise ValueError("beichen.llm_channels_config_invalid")

    source_by_id: dict[str, dict[str, Any]] = {}
    for channel in source_channels:
        if not isinstance(channel, dict):
            raise ValueError("beichen.llm_channels_config_invalid")
        channel_id = channel.get("channel_id")
        if not isinstance(channel_id, str) or not channel_id.strip():
            raise ValueError("beichen.llm_channels_config_invalid")
        if channel_id in source_by_id:
            raise ValueError("beichen.llm_channels_config_invalid")
        source_by_id[channel_id] = channel

    source_ids = set(source_by_id)
    current_catalog = CURRENT_BUILTIN_LLM_CHANNEL_IDS <= source_ids
    retained_target: list[dict[str, Any]] = []
    target_by_id: dict[str, dict[str, Any]] = {}
    replacement_candidates: dict[str, dict[str, Any]] = {}
    discovered_replacements: dict[str, str] = {}
    rejected_channels: list[dict[str, Any]] = []
    discovered_removed_ids: set[str] = set()
    original_ids: set[str] = set()
    reserved_ids = {
        channel_id
        for channel in target_channels
        if isinstance(channel, dict)
        and isinstance((channel_id := channel.get("channel_id")), str)
        and _valid_channel_id(channel_id)
    }
    reserved_ids.update(source_ids)
    for channel in target_channels:
        if not isinstance(channel, dict):
            rejected_channels.append(
                {"reason": "channel_not_an_object", "channel": None}
            )
            continue
        original_channel_id = channel.get("channel_id")
        if not isinstance(original_channel_id, str) or not original_channel_id.strip():
            rejected_channels.append(
                {
                    "reason": "channel_id_missing",
                    "channel": _sanitize_rejected_channel(channel),
                }
            )
            continue
        if original_channel_id in original_ids:
            rejected_channels.append(
                {
                    "reason": "channel_id_duplicate",
                    "channel": _sanitize_rejected_channel(channel),
                }
            )
            continue
        original_ids.add(original_channel_id)
        if _contains_unicode_surrogate(original_channel_id):
            rejected_channels.append(
                {
                    "reason": "channel_id_invalid_unicode",
                    "channel": _sanitize_rejected_channel(channel),
                }
            )
            discovered_removed_ids.add(original_channel_id)
            continue

        replacement_id = LEGACY_BUILTIN_LLM_ROUTE_REPLACEMENTS.get(original_channel_id)
        managed_speech_candidate = (
            (
                original_channel_id == "local_placeholder"
                and str(channel.get("provider_id")) == "local"
                and str(channel.get("adapter")) == "local_placeholder"
            )
            or (
                original_channel_id in {"local_stt", "local_tts"}
                and str(channel.get("provider_id")) == "local"
                and str(channel.get("adapter")) == "local_placeholder"
            )
            or (
                original_channel_id == "local_speech"
                and _is_legacy_builtin_channel(channel)
            )
            or (
                replacement_id == "local_placeholder"
                and _is_legacy_builtin_channel(channel)
            )
        )
        copied = json.loads(json.dumps(channel, ensure_ascii=True))
        sanitized = (
            _sanitize_managed_local_speech_candidate(copied)
            if managed_speech_candidate
            else _normalize_persisted_api_key_candidate(copied)
        )
        if _contains_unicode_surrogate(sanitized):
            rejected_channels.append(
                {
                    "reason": "channel_config_invalid",
                    "channel": _sanitize_rejected_channel(
                        {
                            **sanitized,
                            "channel_id": original_channel_id,
                        }
                    ),
                }
            )
            if original_channel_id not in source_ids:
                discovered_removed_ids.add(original_channel_id)
            continue
        if replacement_id is not None and _is_legacy_builtin_channel(channel):
            replacement_candidates.setdefault(
                replacement_id,
                sanitized,
            )
        if managed_speech_candidate and original_channel_id == "local_placeholder":
            replacement_candidates.setdefault("local_stt", sanitized)
            replacement_candidates.setdefault("local_tts", sanitized)

        channel_id = original_channel_id
        migrated = False
        if not _valid_channel_id(channel_id):
            channel_id = _migrated_channel_id(
                sanitized,
                original_channel_id,
                reserved_ids,
            )
            sanitized["channel_id"] = channel_id
            reserved_ids.add(channel_id)
            migrated = True

        legacy_builtin = _is_legacy_builtin_channel(channel)
        if current_catalog and original_channel_id not in source_ids and legacy_builtin:
            continue
        if (
            current_catalog
            and original_channel_id == "local_placeholder"
            and original_channel_id not in source_ids
        ):
            continue
        try:
            if not managed_speech_candidate:
                sanitized = _canonical_channel_config(sanitized)
        except ValidationError:
            # A bad persisted custom channel must not prevent the Beichen frontend
            # from starting. Built-in channels fall back to the packaged profile;
            # custom channels are recorded separately.
            rejected_channels.append(
                {
                    "reason": "channel_config_invalid",
                    "channel": _sanitize_rejected_channel(
                        {
                            **sanitized,
                            "channel_id": original_channel_id,
                        }
                    ),
                }
            )
            if original_channel_id not in source_ids:
                discovered_removed_ids.add(original_channel_id)
            continue
        if channel_id in target_by_id:
            rejected_channels.append(
                {
                    "reason": "channel_id_collision",
                    "channel": _sanitize_rejected_channel(sanitized),
                }
            )
            continue
        if migrated and channel_id_replacements is not None:
            channel_id_replacements[original_channel_id] = channel_id
        if migrated:
            discovered_replacements[original_channel_id] = channel_id
        retained_target.append(sanitized)
        target_by_id[channel_id] = sanitized

    reconciled: list[dict[str, Any]] = []
    generations = target_payload.get("channel_generations")
    generations = generations if isinstance(generations, dict) else {}
    deleted_builtin_ids: set[str] = set()
    for channel_id, source_channel in source_by_id.items():
        # A known absent registration is an owner's deletion, not a missing
        # template. Do not hide malformed existing rows or new built-ins.
        generation = generations.get(channel_id)
        if (type(generation) is int and generation > 0 and channel_id not in original_ids
                and channel_id not in target_by_id
                and not system_managed_channel(channel_id, str(source_channel.get("adapter")))):
            deleted_builtin_ids.add(channel_id)
            continue
        configured = target_by_id.get(channel_id) or replacement_candidates.get(
            channel_id
        )
        if channel_id in {"local_stt", "local_tts"}:
            reconciled.append(
                _reconcile_managed_local_speech_channel(source_channel, configured)
            )
            continue
        if channel_id in {"volcengine_tts", "volcengine_stt"}:
            reconciled.append(
                _reconcile_builtin_volcengine_speech_channel(
                    source_channel,
                    configured,
                )
            )
            continue
        if configured is not None:
            reconciled.append(configured)
            continue
        copied = json.loads(json.dumps(source_channel, ensure_ascii=False))
        reconciled.append(copied)
    reconciled.extend(
        channel
        for channel in retained_target
        if str(channel["channel_id"]) not in source_ids
    )
    present_ids = {str(channel["channel_id"]) for channel in reconciled}

    if removed_channel_ids is not None:
        removed_channel_ids.update(discovered_removed_ids | deleted_builtin_ids)
    if discovered_replacements or discovered_removed_ids:
        _write_channel_catalog_repairs(
            target,
            discovered_replacements,
            discovered_removed_ids,
        )
    catalog_payload: dict[str, Any] = {
        "schema_version": target_payload.get("schema_version", "1.0"),
        "channels": reconciled,
    }
    # Catalog recovery can normalize rows, but the revision and receipt
    # belong to the existing owner, including when the rows are unchanged.
    for field in ("catalog_revision", "credential_generations", "channel_generations", "channel_authority_generations",
                  "management_receipts", "migration_records"):
        if field in target_payload:
            catalog_payload[field] = target_payload[field]
    merged_rejected = _merge_rejected_llm_channels(
        target_payload.get("rejected_channels"),
        rejected_channels,
    )
    if merged_rejected:
        catalog_payload["rejected_channels"] = merged_rejected
    try:
        canonical_payload = ChannelsConfig.model_validate(catalog_payload).model_dump(
            mode="json"
        )
    except ValidationError as error:
        raise ValueError("beichen.llm_channels_config_invalid") from error
    _sort_channel_model_sets(canonical_payload["channels"])
    if canonical_payload != target_payload:
        _write_json_atomically(target_path, canonical_payload)

    if not current_catalog:
        return frozenset(discovered_removed_ids | deleted_builtin_ids)
    return frozenset(
        {
            channel_id
            for channel_id in LEGACY_BUILTIN_LLM_CHANNEL_IDENTITIES
            if channel_id not in source_ids and channel_id not in present_ids
        }
        | discovered_removed_ids
        | deleted_builtin_ids
    )


def _valid_channel_id(value: str) -> bool:
    return 1 <= len(value) <= 128 and all("\x21" <= char <= "\x7e" for char in value)


def _contains_unicode_surrogate(value: Any) -> bool:
    if isinstance(value, str):
        return any(0xD800 <= ord(char) <= 0xDFFF for char in value)
    if isinstance(value, dict):
        return any(
            _contains_unicode_surrogate(key) or _contains_unicode_surrogate(item)
            for key, item in value.items()
        )
    if isinstance(value, (list, tuple, set)):
        return any(_contains_unicode_surrogate(item) for item in value)
    return False


def _canonical_channel_config(channel: dict[str, Any]) -> dict[str, Any]:
    canonical = ChannelConfig.model_validate(channel).model_dump(mode="json")
    _sort_channel_model_sets([canonical])
    return canonical


def _sort_channel_model_sets(channels: list[dict[str, Any]]) -> None:
    for channel in channels:
        models = channel.get("models")
        if not isinstance(models, list):
            continue
        for model in models:
            if not isinstance(model, dict):
                continue
            for key in ("operations", "capabilities"):
                values = model.get(key)
                if isinstance(values, list):
                    model[key] = sorted(str(value) for value in values)


def _migrated_channel_id(
    channel: dict[str, Any],
    legacy_channel_id: str,
    reserved_ids: set[str],
) -> str:
    raw_stem = str(channel.get("provider_id") or channel.get("adapter") or "channel")
    stem = "".join(
        char.lower() if char.isascii() and char.isalnum() else "-" for char in raw_stem
    ).strip("-")
    stem = stem[:48] or "channel"
    digest = hashlib.sha256(legacy_channel_id.encode("utf-8")).hexdigest()[:12]
    base = f"migrated-{stem}-{digest}"
    candidate = base
    suffix = 2
    while candidate in reserved_ids:
        candidate = f"{base[: 128 - len(str(suffix)) - 1]}-{suffix}"
        suffix += 1
    return candidate


def _sanitize_rejected_channel(channel: dict[str, Any]) -> dict[str, Any]:
    base_url = ""
    raw_base_url = channel.get("base_url")
    if isinstance(raw_base_url, str):
        try:
            parsed = urlsplit(raw_base_url)
            if (
                parsed.scheme in {"http", "https", "ws", "wss"}
                and parsed.hostname
                and not _contains_unicode_surrogate(parsed.scheme)
                and not _contains_unicode_surrogate(parsed.hostname)
            ):
                hostname = parsed.hostname
                if ":" in hostname:
                    hostname = f"[{hostname}]"
                netloc = hostname
                if parsed.port is not None:
                    netloc = f"{hostname}:{parsed.port}"
                base_url = urlunsplit((parsed.scheme, netloc, "", "", ""))
        except ValueError:
            pass

    models: list[dict[str, Any]] = []
    raw_models = channel.get("models")
    if isinstance(raw_models, list):
        for model in raw_models:
            if not isinstance(model, dict):
                continue
            summary: dict[str, Any] = {}
            for key in ("model_id", "provider_model"):
                value = _bounded_rejected_text(model.get(key), 256)
                if value is not None:
                    summary[key] = value
            for key in ("operations", "capabilities"):
                value = model.get(key)
                if isinstance(value, (list, tuple, set)):
                    summary[key] = []
                    for item in list(value)[:128]:
                        bounded = _bounded_rejected_text(item, 128)
                        if bounded is not None:
                            summary[key].append(bounded)
            models.append(summary)
            if len(models) >= 128:
                break
    auth_kind = channel.get("auth_kind")
    if auth_kind not in {"none", "bearer"}:
        auth_kind = None
    max_concurrent = channel.get("max_concurrent")
    if (
        not isinstance(max_concurrent, int)
        or isinstance(max_concurrent, bool)
        or not 1 <= max_concurrent <= 32
    ):
        max_concurrent = None
    return {
        "channel_id": _bounded_rejected_text(channel.get("channel_id"), 128),
        "provider_id": _bounded_rejected_text(channel.get("provider_id"), 128),
        "adapter": _bounded_rejected_text(channel.get("adapter"), 124),
        "enabled": False,
        "base_url": base_url,
        "auth_kind": auth_kind,
        "max_concurrent": max_concurrent,
        "models": models,
    }


def _bounded_rejected_text(value: Any, limit: int) -> str | None:
    return (
        value[:limit]
        if isinstance(value, str) and not _contains_unicode_surrogate(value)
        else None
    )


def _merge_rejected_llm_channels(
    existing: Any,
    rejected_channels: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    candidates = (
        [item for item in existing if isinstance(item, dict)]
        if isinstance(existing, list)
        else []
    )
    candidates.extend(rejected_channels)
    merged: list[dict[str, Any]] = []
    fingerprints: set[str] = set()
    for item in candidates:
        if _contains_unicode_surrogate(item):
            continue
        try:
            canonical = RejectedChannelRecord.model_validate(item).model_dump(
                mode="json"
            )
        except ValidationError:
            continue
        fingerprint = json.dumps(canonical, ensure_ascii=False, sort_keys=True)
        if fingerprint in fingerprints:
            continue
        merged.append(canonical)
        fingerprints.add(fingerprint)
    if len(merged) > 256:
        merged = merged[-256:]
    return merged


def _read_channel_catalog_repairs(
    target: Path,
) -> tuple[dict[str, str], set[str]]:
    payload = _read_optional_json_object(target / "channel_id_migrations.json")
    if payload is None:
        return {}, set()
    raw_replacements = payload.get("replacements")
    replacements = {
        legacy_id: migrated_id
        for legacy_id, migrated_id in (
            raw_replacements.items() if isinstance(raw_replacements, dict) else ()
        )
        if isinstance(legacy_id, str)
        and bool(legacy_id.strip())
        and isinstance(migrated_id, str)
        and _valid_recorded_channel_id_migration(legacy_id, migrated_id)
    }
    raw_removed = payload.get("removed_channel_ids")
    removed = (
        {
            channel_id
            for channel_id in raw_removed or []
            if isinstance(channel_id, str) and bool(channel_id.strip())
        }
        if isinstance(raw_removed, list)
        else set()
    )
    return replacements, removed


def _valid_recorded_channel_id_migration(
    legacy_channel_id: str,
    migrated_channel_id: str,
) -> bool:
    if (
        _contains_unicode_surrogate(legacy_channel_id)
        or _valid_channel_id(legacy_channel_id)
        or not _valid_channel_id(migrated_channel_id)
    ):
        return False
    digest = hashlib.sha256(legacy_channel_id.encode("utf-8")).hexdigest()[:12]
    marker = f"-{digest}"
    if (
        not migrated_channel_id.startswith("migrated-")
        or marker not in migrated_channel_id
    ):
        return False
    prefix, suffix = migrated_channel_id.rsplit(marker, 1)
    if not prefix.removeprefix("migrated-"):
        return False
    return suffix == "" or (
        suffix.startswith("-") and suffix[1:].isdigit() and int(suffix[1:]) >= 2
    )


def _write_channel_catalog_repairs(
    target: Path,
    replacements: dict[str, str],
    removed_channel_ids: set[str],
) -> None:
    merged_replacements, merged_removed = _read_channel_catalog_repairs(target)
    merged_replacements.update(replacements)
    merged_removed.update(removed_channel_ids)
    _write_json_atomically(
        target / "channel_id_migrations.json",
        {
            "schema_version": "1.0",
            "replacements": merged_replacements,
            "removed_channel_ids": sorted(merged_removed),
        },
        ensure_ascii=True,
    )


def _reconcile_managed_local_speech_channel(
    source_channel: dict[str, Any],
    configured: dict[str, Any] | None,
) -> dict[str, Any]:
    """Keep the packaged speech profile authoritative while retaining safe choices."""

    reconciled = json.loads(json.dumps(source_channel, ensure_ascii=False))
    reconciled.pop("api_key", None)
    if configured is None:
        return reconciled

    enabled = configured.get("enabled")
    if isinstance(enabled, bool):
        reconciled["enabled"] = enabled

    configured_options = configured.get("options")
    options = reconciled.get("options")
    if isinstance(configured_options, dict) and isinstance(options, dict):
        num_threads = configured_options.get("num_threads")
        if isinstance(num_threads, int) and not isinstance(num_threads, bool):
            if 1 <= num_threads <= 64:
                options["num_threads"] = num_threads
        idle_seconds = configured_options.get("idle_unload_seconds")
        if isinstance(idle_seconds, (int, float)) and not isinstance(
            idle_seconds, bool
        ):
            if 0 <= idle_seconds <= 86_400:
                options["idle_unload_seconds"] = idle_seconds
    return reconciled


def _reconcile_builtin_volcengine_speech_channel(
    source_channel: dict[str, Any],
    configured: dict[str, Any] | None,
) -> dict[str, Any]:
    """Keep packaged Volcano speech endpoints authoritative while retaining user config.

    The built-in volcengine_tts / volcengine_stt channels must use the official
    WebSocket addresses shipped with the package. User-owned settings such as the
    API key, enabled flag, models and channel-level voice are preserved.
    """

    reconciled = json.loads(json.dumps(source_channel, ensure_ascii=False))
    reconciled.pop("credential_ref", None)
    if configured is None:
        return reconciled
    for key in (
        "enabled",
        "api_key",
        "auth_kind",
        "headers",
        "max_concurrent",
        "models",
    ):
        if key in configured:
            reconciled[key] = configured[key]
    credential_ref = configured.get("credential_ref")
    if (
        isinstance(credential_ref, str)
        and credential_ref
        and not configured.get("api_key")
    ):
        reconciled["credential_ref"] = credential_ref
    configured_options = configured.get("options")
    options = reconciled.get("options")
    if isinstance(configured_options, dict) and isinstance(options, dict):
        voice = configured_options.get("voice")
        if isinstance(voice, str) and voice.strip():
            options["voice"] = voice.strip()
    return reconciled


def _sanitize_managed_local_speech_candidate(
    channel: dict[str, Any],
) -> dict[str, Any]:
    sanitized = dict(channel)
    sanitized.pop("api_key", None)
    sanitized["auth_kind"] = "none"
    sanitized["credential_ref"] = ""
    return sanitized


def _normalize_persisted_api_key_candidate(
    channel: dict[str, Any],
) -> dict[str, Any]:
    api_key = channel.get("api_key")
    if not isinstance(api_key, str) or not api_key:
        return channel
    sanitized = dict(channel)
    adapter = str(sanitized.get("adapter") or "")
    if adapter not in NO_AUTH_ONLY_ADAPTERS:
        sanitized["auth_kind"] = "bearer"
        sanitized["credential_ref"] = ""
    return sanitized


def _is_legacy_builtin_channel(channel: dict[str, Any]) -> bool:
    channel_id = channel.get("channel_id")
    identities = LEGACY_BUILTIN_LLM_CHANNEL_IDENTITIES.get(str(channel_id))
    if identities is None:
        return False
    identity = (str(channel.get("provider_id")), str(channel.get("adapter")))
    return identity in identities


def _clear_retired_builtin_route_references(
    data_root: Path,
    retired_channel_ids: frozenset[str],
    additional_replacements: dict[str, str] | None = None,
) -> None:
    if not retired_channel_ids and not additional_replacements:
        return
    replacements = {
        channel_id: replacement
        for channel_id, replacement in LEGACY_BUILTIN_LLM_ROUTE_REPLACEMENTS.items()
        if channel_id in retired_channel_ids
    }
    replacements.update(additional_replacements or {})
    affected_channel_ids = retired_channel_ids | frozenset(
        (additional_replacements or {}).keys()
    )
    cleared_channel_ids = affected_channel_ids - replacements.keys()
    state_root = data_root / "runtime_state" / "beichen_hub"
    _clear_native_frontend_routes(
        state_root / "native_frontend.json",
        cleared_channel_ids,
        replacements,
    )
    _clear_napcat_routes(
        state_root / "napcat_qq_settings.json",
        cleared_channel_ids,
        replacements,
    )
    _clear_xingshi_workspace_routes(
        state_root / "xingshi_design_workspace.json",
        cleared_channel_ids,
        replacements,
    )


def _clear_native_frontend_routes(
    path: Path,
    retired_channel_ids: frozenset[str],
    replacements: dict[str, str] | None = None,
) -> None:
    payload = _read_optional_json_object(path)
    if payload is None:
        return
    replacements = replacements or {}
    changed = _replace_route_pair(payload, replacements)
    changed = _clear_route_pair(payload, retired_channel_ids) or changed
    selected = payload.get("selected")
    if isinstance(selected, dict):
        changed = _replace_route_pair(selected, replacements) or changed
    if isinstance(selected, dict) and selected.get("channel_id") in retired_channel_ids:
        payload["selected"] = None
        changed = True
    roles = payload.get("roles")
    if isinstance(roles, dict):
        if "fallback_chat" in roles:
            roles.pop("fallback_chat", None)
            changed = True
        for role, binding in tuple(roles.items()):
            if isinstance(binding, dict):
                if binding.get("channel_id") == "local_speech":
                    binding["channel_id"] = (
                        "local_tts"
                        if binding.get("model_id") == "vits_aishell3_zh_int8"
                        else "local_stt"
                    )
                    changed = True
                changed = _replace_route_pair(binding, replacements) or changed
            if (
                isinstance(binding, dict)
                and binding.get("channel_id") in retired_channel_ids
            ):
                roles[role] = None
                changed = True
    if changed:
        _write_json_atomically(path, payload, ensure_ascii=True)


def _clear_napcat_routes(
    path: Path,
    retired_channel_ids: frozenset[str],
    replacements: dict[str, str] | None = None,
) -> None:
    payload = _read_optional_json_object(path)
    if payload is None:
        return
    settings = payload.get("settings")
    if not isinstance(settings, dict):
        settings = payload
    replacements = replacements or {}
    changed = _replace_route_pair(settings, replacements)
    changed = _clear_route_pair(settings, retired_channel_ids) or changed
    speech = settings.get("speech")
    if isinstance(speech, dict):
        for prefix in ("stt", "tts"):
            channel_key = f"{prefix}_channel_id"
            replacement = replacements.get(str(speech.get(channel_key)))
            if replacement is not None:
                speech[channel_key] = replacement
                changed = True
            if speech.get(channel_key) not in retired_channel_ids:
                continue
            speech[channel_key] = None
            speech[f"{prefix}_model_id"] = None
            speech[f"{prefix}_enabled"] = False
            changed = True
    if changed:
        _write_json_atomically(path, payload, ensure_ascii=True)


def _clear_xingshi_workspace_routes(
    path: Path,
    retired_channel_ids: frozenset[str],
    replacements: dict[str, str] | None = None,
) -> None:
    payload = _read_optional_json_object(path)
    if payload is None:
        return
    if _clear_nested_llm_routes(payload, retired_channel_ids, replacements or {}):
        _write_json_atomically(path, payload, ensure_ascii=True)


def _clear_nested_llm_routes(
    value: Any,
    retired_channel_ids: frozenset[str],
    replacements: dict[str, str] | None = None,
) -> bool:
    replacements = replacements or {}
    changed = False
    if isinstance(value, dict):
        for key, nested in tuple(value.items()):
            if key == "llm_route" and isinstance(nested, dict):
                changed = _replace_route_pair(nested, replacements) or changed
            if (
                key == "llm_route"
                and isinstance(nested, dict)
                and nested.get("channel_id") in retired_channel_ids
            ):
                value[key] = None
                changed = True
                continue
            changed = (
                _clear_nested_llm_routes(nested, retired_channel_ids, replacements)
                or changed
            )
    elif isinstance(value, list):
        for nested in value:
            changed = (
                _clear_nested_llm_routes(nested, retired_channel_ids, replacements)
                or changed
            )
    return changed


def _replace_route_pair(
    value: dict[str, Any],
    replacements: dict[str, str],
) -> bool:
    replacement = replacements.get(str(value.get("channel_id")))
    if replacement is None:
        return False
    value["channel_id"] = replacement
    return True


def _clear_route_pair(
    value: dict[str, Any],
    retired_channel_ids: frozenset[str],
) -> bool:
    if value.get("channel_id") not in retired_channel_ids:
        return False
    value["channel_id"] = None
    value["model_id"] = None
    return True


def _read_optional_json_object(path: Path) -> dict[str, Any] | None:
    if not path.is_file():
        return None
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    return payload if isinstance(payload, dict) else None


def _write_json_atomically(
    path: Path,
    payload: dict[str, Any],
    *,
    ensure_ascii: bool = False,
) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{uuid4().hex}.tmp")
    try:
        with temporary.open("w", encoding="utf-8", newline="\n") as file:
            json.dump(payload, file, ensure_ascii=ensure_ascii, indent=2)
            file.write("\n")
            file.flush()
            os.fsync(file.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def _configure_llm_runtime(config_dir: Path, data_root: Path) -> None:
    from .multimedia_toolkit.cache import MATERIAL_CACHE_PATH

    uploads = (data_root / "uploads").resolve()
    artifacts = (data_root / "artifacts").resolve()
    favorites = (data_root / "favorites").resolve()
    cache_roots = []
    for name in ("conversation-receive-cache", "submitted-media"):
        expected = data_root.resolve() / name
        resolved = expected.resolve()
        if resolved != expected or expected.is_symlink() or (expected.exists() and not expected.is_dir()):
            raise ValueError("beichen.conversation_cache_root_invalid")
        if expected.exists() and getattr(expected.lstat(), "st_file_attributes", 0) & 0x400:
            raise ValueError("beichen.conversation_cache_root_invalid")
        cache_roots.append(str(expected))
    # Only the current user's exact cache is available to the model media encoder.
    media_cache = data_root.resolve()
    for part in MATERIAL_CACHE_PATH.parts:
        media_cache /= part
        try:
            info = media_cache.lstat()
        except FileNotFoundError:
            info = None
        if (
            media_cache.resolve() != media_cache
            or info is not None and (
                not stat.S_ISDIR(info.st_mode)
                or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            )
        ):
            raise ValueError("beichen.multimedia_cache_root_invalid")
    cache_roots.append(str(media_cache))
    uploads.mkdir(parents=True, exist_ok=True)
    artifacts.mkdir(parents=True, exist_ok=True)
    favorites.mkdir(parents=True, exist_ok=True)
    runtime_path = config_dir / "runtime.json"
    payload = json.loads(runtime_path.read_text(encoding="utf-8"))
    if not isinstance(payload, dict):
        raise ValueError("beichen.llm_runtime_config_invalid")
    raw_media = payload.get("media")
    media = dict(raw_media) if isinstance(raw_media, dict) else {}
    media["allowed_local_roots"] = [
        str(uploads),
        str(artifacts),
        str(favorites),
        *cache_roots,
    ]
    media["artifact_dir"] = str(artifacts)
    payload["media"] = media
    raw_retry = payload.get("retry")
    retry = dict(raw_retry) if isinstance(raw_retry, dict) else {}
    retry["timeout_is_hard_ceiling"] = True
    retry["timeout_is_fixed_budget"] = True
    retry["timeout_seconds"] = _bounded_positive_number(
        retry.get("timeout_seconds"),
        BEICHEN_LLM_HTTP_TIMEOUT_SECONDS,
    )
    retry["total_timeout_seconds"] = _bounded_positive_number(
        retry.get("total_timeout_seconds"),
        BEICHEN_LLM_TOTAL_TIMEOUT_SECONDS,
    )
    retry["max_retries"] = _bounded_nonnegative_integer(
        retry.get("max_retries"),
        BEICHEN_LLM_MAX_RETRIES,
    )
    retry["retry_interval_seconds"] = _bounded_nonnegative_number(
        retry.get("retry_interval_seconds"),
        BEICHEN_LLM_RETRY_INTERVAL_SECONDS,
    )
    retry["max_reconnects"] = _bounded_nonnegative_integer(
        retry.get("max_reconnects"),
        BEICHEN_LLM_MAX_RECONNECTS,
    )
    payload["retry"] = retry
    _write_json_atomically(runtime_path, payload)
    debug_path = config_dir / "debug.json"
    debug_payload = json.loads(debug_path.read_text(encoding="utf-8"))
    log_path = DebugConfig.model_validate(debug_payload).jsonl_path
    if log_path and not Path(log_path).is_absolute():
        # The managed sidecar's CWD is its sealed runtime, not its Data root.
        root = data_root.resolve()
        destination = (root / log_path).resolve()
        if not destination.is_relative_to(root):
            raise ValueError("beichen.llm_debug_path_outside_data")
        debug_payload["jsonl_path"] = str(destination)
        _write_json_atomically(debug_path, debug_payload)


def _bounded_positive_number(value: object, ceiling: float) -> float:
    if (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and 0 < float(value) <= ceiling
    ):
        return float(value)
    return ceiling


def _bounded_nonnegative_number(value: object, ceiling: float) -> float:
    if (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and 0 <= float(value) <= ceiling
    ):
        return float(value)
    return ceiling


def _bounded_nonnegative_integer(value: object, ceiling: int) -> int:
    if isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= ceiling:
        return value
    return ceiling


def _native_caption_focus_span(payload: dict[str, Any]) -> tuple[int, int] | None:
    context = payload["context_text"].strip()
    if payload["text"].strip():
        return (len(context) + 2, len(payload["model_text"].rstrip())) if context else None
    projection = payload["activity_context"].get("projection")
    surface = projection.get("surface") if isinstance(projection, dict) else None
    if not isinstance(surface, dict) or surface.get("surface_id") != VISION_OBSERVER_SURFACE_ID:
        # An attachment-only turn can still have UI context, but has no user question.
        return (0, 0) if context else None
    # An active poll without a verified image and exact goal never forwards its full prompt.
    fields = projection.get("fields")
    if (
        surface.get("kind") != "system_surface"
        or not isinstance(fields, list)
        or payload["trusted_host_scope"] is None
        or not any(VISION_CAPTURE_MODE_METADATA in item.metadata for item in payload["context_attachments"])
    ):
        return (0, 0)
    bounds: dict[str, int] = {}
    for field in fields[:32]:
        if not isinstance(field, dict):
            continue
        key = field.get("key")
        if key not in ("vision_control.observation_start", "vision_control.observation_end"):
            continue
        value = field.get("value")
        if (
            key in bounds or field.get("source") != "system" or field.get("committed_revision") is not None
            or not isinstance(value, dict) or value.get("type") != "integer" or type(value.get("value")) is not int
        ):
            return (0, 0)
        bounds[key] = value["value"]
    start = bounds.get("vision_control.observation_start", -1)
    end = bounds.get("vision_control.observation_end", -1)
    return (start, end) if 0 < start < end < len(context) else (0, 0)


def _native_surface_id(payload: dict[str, Any]) -> str | None:
    projection = payload["activity_context"].get("projection")
    surface = projection.get("surface") if isinstance(projection, dict) else None
    surface_id = surface.get("surface_id") if isinstance(surface, dict) else None
    return surface_id if isinstance(surface_id, str) else None


def _native_tts_reply_policy_applies(payload: dict[str, Any]) -> bool:
    """Apply interactive reply preferences, never background/context-only requests."""
    return _native_surface_id(payload) not in NATIVE_TTS_SILENT_SURFACE_IDS and bool(
        payload["text"].strip() or payload["attachments"],
    )


def _require_native_interaction(application, payload) -> None:
    interaction = payload["interaction_response"]
    record = application.runtime.get_run_record(interaction["run_id"])
    pending = record.state.pending_interaction
    expected = {InteractionKind.INPUT: HubRunStatus.WAITING_FOR_INPUT,
                InteractionKind.CONFIRMATION: HubRunStatus.WAITING_FOR_CONFIRMATION}[interaction["kind"]]
    actor_id = (payload["trusted_host_scope"]["principal_id"] if payload["trusted_host_scope"] is not None
                else payload["actor_id"])
    if (record.root_event.actor.external_id != actor_id
            or record.root_event.session.session_id != payload["session_id"]
            or _conversation_source_workspace_id(record.root_event) != payload["workspace_id"]
            or record.state.status != expected or pending is None or pending.interaction_id != interaction["interaction_id"]
            or pending.kind != interaction["kind"]
            or pending.expires_at is not None and pending.expires_at.timestamp() <= time.time()):
        raise ValueError("beichen.interaction_response_invalid")


def _validate_conversation_payload(
    payload: dict[str, object],
    *,
    allowed_root: Path | None = None,
    describe_borrowed=None,
    allow_vision_capture_modes: bool = False,
    allow_vision_observer: bool = False,
    reserve_vision_observer_surface: bool = False,
    native_stream_owner: str | None = None,
) -> dict[str, Any]:
    required = {
        "text",
        "session_id",
        "actor_id",
        "actor_name",
        "workspace_id",
        "activity_context",
    }
    allowed = required | {
        "attachments",
        "beichen_trusted_host_scope",
        "context_text",
        "context_attachments",
        "vision_capture_modes",
        "speech_input",
        "speech_output",
        "speech_voice_id",
        "interaction_response",
        "history_workspace_id",
        "native_visible_text_stream",
    }
    if not required.issubset(payload) or not set(payload).issubset(allowed):
        raise ValueError("beichen.conversation_payload_invalid")
    text = payload.get("text")
    session_id = payload.get("session_id")
    actor_id = payload.get("actor_id")
    actor_name = payload.get("actor_name")
    workspace_id = payload.get("workspace_id")
    history_workspace_id = payload.get("history_workspace_id")
    activity_context = payload.get("activity_context")
    raw_attachments = payload.get("attachments", [])
    context_text = payload.get("context_text", "")
    raw_context_attachments = payload.get("context_attachments", [])
    speech_input = payload.get("speech_input", False)
    speech_output = payload.get("speech_output", False)
    speech_voice_id = payload.get("speech_voice_id")
    interaction_response = _validate_conversation_interaction_response(
        payload.get("interaction_response")
    )
    if not isinstance(text, str) or not isinstance(context_text, str):
        raise ValueError("beichen.message_invalid")
    try:
        text_size = len(text.encode("utf-8"))
        context_text_size = len(context_text.encode("utf-8"))
    except UnicodeError as exc:
        raise ValueError("beichen.message_invalid") from exc
    separator_size = 2 if text.strip() and context_text.strip() else 0
    if text_size + context_text_size + separator_size > MAX_MESSAGE_BYTES:
        raise ValueError("beichen.message_invalid")
    if not isinstance(raw_attachments, list) or not isinstance(
        raw_context_attachments, list
    ):
        raise ValueError("beichen.attachments_invalid")
    if (
        len(raw_attachments) + len(raw_context_attachments)
        > MAX_CONVERSATION_ATTACHMENTS
    ):
        raise ValueError("beichen.attachments_invalid")
    visible_attachment_count = len(raw_attachments)
    if (
        not _valid_identifier(session_id)
        or not _valid_identifier(actor_id)
        or not _valid_identifier(workspace_id)
        or not isinstance(actor_name, str)
        or not actor_name.strip()
        or len(actor_name) > 128
        or _contains_unicode_surrogate(actor_name)
        or any(ord(character) < 32 or ord(character) == 127 for character in actor_name)
    ):
        raise ValueError("beichen.conversation_identity_invalid")
    if not isinstance(activity_context, dict):
        raise ValueError("beichen.activity_context_invalid")
    trusted_host_scope = _validate_native_trusted_host_scope(
        payload.get("beichen_trusted_host_scope"),
        actor_id=actor_id,
        workspace_id=workspace_id,
        session_id=session_id,
        allow_vision_observer=allow_vision_observer,
    )
    vision_observer = vision_observer_requested(trusted_host_scope)
    projection = activity_context.get("projection")
    surface = projection.get("surface") if isinstance(projection, dict) else None
    observer_surface = isinstance(surface, dict) and surface.get("surface_id") == VISION_OBSERVER_SURFACE_ID
    if (reserve_vision_observer_surface or allow_vision_observer) and observer_surface and not vision_observer:
        raise ValueError(VISION_OBSERVER_SCOPE_INVALID)
    native_visible_text_stream = payload.get("native_visible_text_stream") is True
    if "native_visible_text_stream" in payload and (
        not native_visible_text_stream or actor_id != native_stream_owner or trusted_host_scope is None
        or trusted_host_scope.get("host_command_operator") is not True or vision_observer or observer_surface
        or history_workspace_id != DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
        or isinstance(surface, dict) and surface.get("surface_id") == "desktop:agent-bridge"
        or interaction_response is not None and interaction_response["decision"] == InteractionDecision.CANCELLED
    ):
        raise ValueError("beichen.conversation_visible_text_scope_invalid")
    if vision_observer:
        if (
            text != "" or raw_attachments or len(raw_context_attachments) != 1 or not context_text.strip()
            or speech_input is not False or speech_output is not False or speech_voice_id is not None
            or interaction_response is not None or not isinstance(projection, dict)
            or not isinstance(surface, dict) or surface.get("kind") != "system_surface"
            or not observer_surface
            or not isinstance(projection.get("fields"), list) or len(projection["fields"]) != 2
        ):
            raise ValueError(VISION_OBSERVER_SCOPE_INVALID)
    combined_attachments = _validate_conversation_attachments(
        [*raw_attachments, *raw_context_attachments], allowed_root=allowed_root,
        describe_borrowed=describe_borrowed if trusted_host_scope is not None else None,
        allow_native_note_signature=describe_borrowed is not None and trusted_host_scope is not None and not vision_observer,
    )
    if "vision_capture_modes" in payload:
        modes = payload["vision_capture_modes"]
        staged_png_ids = {
            item.attachment_id for item in combined_attachments
            if item.media_type == AttachmentMediaType.IMAGE and item.mime_type == "image/png"
            and item.locators[0].kind == AttachmentLocatorKind.LOCAL_PATH
        }
        if (
            not allow_vision_capture_modes
            or trusted_host_scope is None
            or interaction_response is not None
            or not isinstance(modes, dict)
            or not set(modes) <= staged_png_ids
            or any(not isinstance(mode, str) or mode not in VISION_CAPTURE_MODES for mode in modes.values())
        ):
            raise ValueError("beichen.conversation_vision_capture_invalid")
        combined_attachments = [
            item.model_copy(update={"metadata": {**item.metadata, VISION_CAPTURE_MODE_METADATA: modes[item.attachment_id]}})
            if item.attachment_id in modes else item
            for item in combined_attachments
        ]
    attachments = combined_attachments[:visible_attachment_count]
    context_attachments = combined_attachments[visible_attachment_count:]
    if not isinstance(speech_input, bool) or not isinstance(speech_output, bool):
        raise ValueError("beichen.speech_flags_invalid")
    if speech_voice_id is not None and (
        not isinstance(speech_voice_id, str)
        or not speech_voice_id.strip()
        or len(speech_voice_id) > 128
        or any(
            ord(character) < 32 or ord(character) == 127
            for character in speech_voice_id
        )
    ):
        raise ValueError("beichen.speech_voice_invalid")
    if speech_input and not any(
        attachment.metadata.get("capture_origin") == "desktop_microphone"
        for attachment in attachments
    ):
        raise ValueError("beichen.speech_attachment_required")
    if (
        not text.strip()
        and not attachments
        and not context_text.strip()
        and not context_attachments
        and interaction_response is None
    ):
        raise ValueError("beichen.message_invalid")
    if interaction_response is not None:
        no_message_content = (
            not text.strip()
            and not attachments
            and not context_text.strip()
            and not context_attachments
            and not speech_input
            and not speech_output
            and speech_voice_id is None
        )
        if (
            interaction_response["kind"] == InteractionKind.CONFIRMATION
            or interaction_response["decision"] == InteractionDecision.CANCELLED
        ) and not no_message_content:
            raise ValueError("beichen.interaction_response_invalid")
        if (
            interaction_response["kind"] == InteractionKind.INPUT
            and interaction_response["decision"] is None
            and no_message_content
        ):
            raise ValueError("beichen.interaction_response_invalid")
    if history_workspace_id is None:
        history_workspace_id = workspace_id
    elif (
        history_workspace_id != DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
        or trusted_host_scope is None
    ):
        raise ValueError("beichen.conversation_history_scope_invalid")
    validated = {
        "text": text,
        "context_text": context_text,
        "session_id": session_id,
        "actor_id": actor_id,
        "actor_name": actor_name,
        "workspace_id": workspace_id,
        "history_workspace_id": history_workspace_id,
        "activity_context": activity_context,
        "attachments": attachments,
        "context_attachments": context_attachments,
        "speech_input": speech_input,
        "speech_output": speech_output,
        "speech_voice_id": speech_voice_id.strip() if speech_voice_id else None,
        "interaction_response": interaction_response,
        "trusted_host_scope": trusted_host_scope,
        "native_visible_text_stream": native_visible_text_stream,
    }
    if vision_observer:
        capture = context_attachments[0]
        locator = capture.locators[0]
        if (
            capture.media_type != AttachmentMediaType.IMAGE or capture.mime_type != "image/png"
            or locator.kind != AttachmentLocatorKind.LOCAL_PATH or not locator.temporary
            or payload.get("vision_capture_modes") != {capture.attachment_id: "vision_only"}
            or _native_caption_focus_span(validated) == (0, 0)
        ):
            raise ValueError(VISION_OBSERVER_SCOPE_INVALID)
        try:
            with Path(locator.value).open("rb") as stream:
                if stream.read(8) != b"\x89PNG\r\n\x1a\n":
                    raise ValueError(VISION_OBSERVER_SCOPE_INVALID)
        except OSError as error:
            raise ValueError(VISION_OBSERVER_SCOPE_INVALID) from error
    return validated


def _validate_native_trusted_host_scope(
    value: object,
    *,
    actor_id: str,
    workspace_id: str,
    session_id: str,
    allow_vision_observer: bool = False,
) -> dict[str, object] | None:
    if value is None:
        return None
    if not isinstance(value, dict) or trusted_desktop_capture_scope(value, allow_vision_observer=allow_vision_observer) is None:
        raise ValueError("beichen.conversation_host_scope_invalid")
    generation = value.get("desktop_worker_generation")
    if (
        value.get("owner_id") != actor_id
        or not isinstance(value.get("principal_id"), str)
        or not value["principal_id"].strip()
        or len(value["principal_id"]) > 256
        or value.get("workspace_id") != workspace_id
        or value.get("desktop_session_id") != session_id
        or not isinstance(generation, int)
        or isinstance(generation, bool)
        or generation < 1
    ):
        raise ValueError("beichen.conversation_host_scope_invalid")
    return dict(value)


def _validate_conversation_interaction_response(
    value: object,
) -> dict[str, Any] | None:
    if value is None:
        return None
    required = {"run_id", "interaction_id", "kind"}
    allowed = {*required, "decision", "decision_feedback"}
    if (
        not isinstance(value, dict)
        or not required.issubset(value)
        or not set(value).issubset(allowed)
    ):
        raise ValueError("beichen.interaction_response_invalid")
    run_id = value.get("run_id")
    interaction_id = value.get("interaction_id")
    try:
        kind = InteractionKind(value.get("kind"))
    except (TypeError, ValueError) as exc:
        raise ValueError("beichen.interaction_response_invalid") from exc
    raw_decision = value.get("decision")
    try:
        decision = (
            InteractionDecision(raw_decision) if raw_decision is not None else None
        )
        from .interaction_answers import validate_decision_feedback

        decision_feedback = validate_decision_feedback(value.get("decision_feedback"), decision)
    except (TypeError, ValueError) as exc:
        raise ValueError("beichen.interaction_response_invalid") from exc
    if (
        not _valid_identifier(run_id)
        or not _valid_identifier(interaction_id)
        or (
            kind == InteractionKind.INPUT
            and decision not in {None, InteractionDecision.CANCELLED}
        )
        or (kind == InteractionKind.CONFIRMATION and decision is None)
    ):
        raise ValueError("beichen.interaction_response_invalid")
    return {
        "run_id": run_id,
        "interaction_id": interaction_id,
        "kind": kind,
        "decision": decision,
        **({"decision_feedback": decision_feedback} if decision_feedback is not None else {}),
    }


def _conversation_source_workspace_id(event: InboundEvent) -> str | None:
    """Recover the workspace bound by the original native ingress envelope."""

    metadata = event.source.metadata
    candidates: list[object] = [metadata.get("workspace_id")]
    nested_source = metadata.get("source")
    if isinstance(nested_source, dict):
        nested_metadata = nested_source.get("metadata")
        if isinstance(nested_metadata, dict):
            candidates.append(nested_metadata.get("workspace_id"))
    standard_information = event.metadata.get("standard_information")
    if isinstance(standard_information, dict):
        standard_source = standard_information.get("source")
        if isinstance(standard_source, dict):
            standard_metadata = standard_source.get("metadata")
            if isinstance(standard_metadata, dict):
                candidates.append(standard_metadata.get("workspace_id"))
    resolved = {
        candidate
        for candidate in candidates
        if isinstance(candidate, str) and candidate.strip()
    }
    if len(resolved) != 1:
        return None
    return next(iter(resolved))


def _conversation_trace_not_found(flow: str, category: str) -> dict[str, object]:
    return {"schema_version": 1, "lookup_status": "not_found", "flow": flow,
        "category": category, "run_id": None, "page": None}


def _conversation_diagnostics_not_found(flow: str) -> dict[str, object]:
    return {
        "schema_version": 2,
        "lookup_status": "not_found",
        "flow": flow,
        "run_id": None,
        "run_status": None,
        "source": {
            "adapter_status": "unavailable",
            "instance_status": "unavailable",
            "stored_worker_generation": None,
            "current_worker_generation": None,
            "generation_match": None,
            "generation_policy": "historical_same_owner",
        },
        "trace": {
            "read_status": "unavailable",
            "record_limit": _CONVERSATION_DIAGNOSTICS_TRACE_LIMIT,
            "records_read": 0,
            "truncated": None,
            "tool_records_returned": 0,
            "tool_records_truncated": None,
        },
        "tools": [],
        "browser_lifecycle": [],
        "journal_mutations": [],
    }


def _conversation_diagnostics_scope_matches(
    event: InboundEvent,
    *,
    current_owner_person_id: str,
    current_workspace_id: str,
    source_adapter: str,
    source_instance_id: str,
    connector_id: str,
) -> bool:
    host_scope = event.source.metadata.get(
        CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA
    )
    return (
        event.source.adapter == source_adapter
        and event.source.instance_id == source_instance_id
        and event.source.module_id == connector_id
        and _conversation_source_workspace_id(event) == current_workspace_id
        and isinstance(host_scope, dict)
        and host_scope.get("owner_id") == current_owner_person_id
        and host_scope.get("workspace_id") == current_workspace_id
        and host_scope.get("desktop_session_id") == event.session.session_id
        and isinstance(host_scope.get("desktop_worker_generation"), int)
        and not isinstance(host_scope.get("desktop_worker_generation"), bool)
        and int(host_scope["desktop_worker_generation"]) >= 1
    )


def _conversation_diagnostics_projection(
    *,
    flow: str,
    record: Any,
    source_event: InboundEvent,
    current_worker_generation: int,
    records: tuple[Any, ...],
) -> dict[str, object]:
    trace_truncated = len(records) > _CONVERSATION_DIAGNOSTICS_TRACE_LIMIT
    selected = list(records[:_CONVERSATION_DIAGNOSTICS_TRACE_LIMIT])
    selected.reverse()
    tool_records = [
        item
        for item in selected
        if item.category in {TraceCategory.TOOL_CALL, TraceCategory.TOOL_RESULT}
    ]
    tool_records_truncated = (
        len(tool_records) > _CONVERSATION_DIAGNOSTICS_TOOL_LIMIT
    )
    tool_records = tool_records[-_CONVERSATION_DIAGNOSTICS_TOOL_LIMIT :]
    tools_by_call: dict[str, dict[str, object]] = {}
    attempt_ordinals: dict[str, int] = {}
    for item in tool_records:
        payload = item.payload if isinstance(item.payload, dict) else {}
        tool_call_id = item.tool_call_id
        if not isinstance(tool_call_id, str) or not tool_call_id:
            continue
        execution_id = payload.get("execution_id")
        attempt_key = (
            execution_id
            if isinstance(execution_id, str)
            and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}", execution_id)
            else f"tool_call:{tool_call_id}"
        )
        entry = tools_by_call.setdefault(
            attempt_key,
            {
                "attempt_ordinal": len(tools_by_call) + 1,
                "tool_name": None,
                "tool_id": None,
                "request_record_count": 0,
                "result_record_count": 0,
                "replayed": False,
                "result_status": None,
                "error_code": None,
                "safe_field_paths": [],
            },
        )
        attempt_ordinals[attempt_key] = int(entry["attempt_ordinal"])
        tool_name = _conversation_diagnostics_safe_name(payload.get("llm_name"))
        if tool_name is not None:
            entry["tool_name"] = tool_name
        if item.category == TraceCategory.TOOL_CALL:
            entry["request_record_count"] = int(entry["request_record_count"]) + 1
            entry["replayed"] = bool(entry["replayed"]) or (
                item.name == "tool.execution.replayed"
            )
            entry["tool_id"] = (
                _conversation_diagnostics_safe_tool_id(payload.get("tool_id"))
                or _conversation_diagnostics_wrapped_tool_id(
                    tool_name,
                    payload.get("arguments"),
                )
            )
        elif item.category == TraceCategory.TOOL_RESULT:
            entry["result_record_count"] = int(entry["result_record_count"]) + 1
            # The formal trace reader returns newest rows first. Reversing the
            # bounded page above means later recorded results win here, while
            # distinct execution IDs remain distinct attempts.
            entry["result_status"] = _conversation_diagnostics_result_status(
                payload.get("status")
            )
            entry["error_code"] = _conversation_diagnostics_error_code(
                payload.get("error_code")
            )
            entry["safe_field_paths"] = (
                _conversation_diagnostics_direct_safe_field_paths(
                    payload.get("safe_field_paths")
                )
                or _conversation_diagnostics_safe_field_paths(payload.get("output"))
            )
    host_scope = source_event.source.metadata[
        CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA
    ]
    assert isinstance(host_scope, dict)
    stored_generation = int(host_scope["desktop_worker_generation"])
    status = getattr(record.state.status, "value", None)
    projection: dict[str, object] = {
        "schema_version": 2,
        "lookup_status": "found",
        "flow": flow,
        "run_id": str(record.state.run_id),
        "run_status": (
            status
            if isinstance(status, str)
            and re.fullmatch(r"[a-z][a-z0-9_]{0,63}", status)
            else None
        ),
        "source": {
            "adapter_status": "matched",
            "instance_status": "matched",
            "stored_worker_generation": stored_generation,
            "current_worker_generation": current_worker_generation,
            "generation_match": stored_generation == current_worker_generation,
            "generation_policy": "historical_same_owner",
        },
        "trace": {
            "read_status": "available",
            "record_limit": _CONVERSATION_DIAGNOSTICS_TRACE_LIMIT,
            "records_read": len(selected),
            "truncated": trace_truncated,
            "tool_records_returned": len(tool_records),
            "tool_records_truncated": tool_records_truncated,
        },
        "tools": list(tools_by_call.values()),
        "browser_lifecycle": browser_lifecycle_projection(
            tool_records, attempt_ordinals
        ),
        "journal_mutations": journal_mutation_projection(tool_records, attempt_ordinals,
            run_id=str(record.state.run_id), history_truncated=trace_truncated or tool_records_truncated),
        "progress": _conversation_diagnostics_progress(
            selected, tool_records, attempt_ordinals, run_id=str(record.state.run_id),
            history_truncated=trace_truncated or tool_records_truncated,
        ),
    }
    failure = _conversation_diagnostics_failure_projection(
        record=record,
        records=selected,
        trace_truncated=trace_truncated,
    )
    if failure is not None:
        projection["failure"] = failure
    return projection


def _conversation_diagnostics_progress(
    records: list[Any], tool_records: list[Any], ordinals: dict[str, int],
    *, run_id: str, history_truncated: bool,
) -> dict[str, object]:
    """Project recorded references and counters, never reconstruct lost payloads."""
    def reference(value: object) -> str | None:
        if not isinstance(value, str) or not 1 <= len(value) <= 160:
            return None
        return hashlib.sha256(value.encode("utf-8")).hexdigest()

    def number(value: object) -> int | None:
        return value if type(value) is int and 0 <= value <= 9_007_199_254_740_991 else None

    model_records = [item for item in records if str(item.run_id) == run_id
        and item.category in {TraceCategory.LLM_REQUEST, TraceCategory.LLM_EVENT, TraceCategory.MODEL_OUTPUT}]
    model_observations = []
    for item in model_records[-32:]:
        payload = item.payload if isinstance(item.payload, dict) else {}
        usage = payload.get("usage")
        usage = usage if isinstance(usage, dict) else {}
        model_observations.append({
            "category": item.category.value,
            "invocation_ref_sha256": reference(item.invocation_id),
            "snapshot_ref_sha256": reference(item.snapshot_id),
            "parameters_sha256": _conversation_diagnostics_sha256(payload.get("parameters_sha256")),
            "result_sha256": _conversation_diagnostics_sha256(payload.get("result_sha256")),
            **{key: number(payload.get(key)) for key in ("attempt", "sequence", "message_count", "tool_count")},
            **{key: number(usage.get(key)) for key in ("input_tokens", "output_tokens", "total_tokens")},
        })
    tools: dict[int, dict[str, object]] = {}
    for item in tool_records:
        if str(item.run_id) != run_id:
            continue
        payload = item.payload if isinstance(item.payload, dict) else {}
        execution_id = payload.get("execution_id")
        key = execution_id if isinstance(execution_id, str) and execution_id in ordinals else f"tool_call:{item.tool_call_id}"
        ordinal = ordinals.get(key)
        if ordinal is None:
            continue
        entry = tools.setdefault(ordinal, {"attempt_ordinal": ordinal,
            "execution_ref_sha256": reference(execution_id),
            "invocation_ref_sha256": reference(item.invocation_id),
            "arguments_sha256": None, "result_sha256": None, "result_bytes": None})
        if item.category == TraceCategory.TOOL_CALL:
            entry["arguments_sha256"] = _conversation_diagnostics_sha256(payload.get("arguments_hash"))
        elif item.category == TraceCategory.TOOL_RESULT:
            entry["result_sha256"] = _conversation_diagnostics_sha256(payload.get("result_sha256"))
            entry["result_bytes"] = number(payload.get("result_bytes"))
    return {"schema_version": 1, "hash_source": "original_recorded_hash_only",
        "semantic_progress": "unknown", "history_truncated": history_truncated,
        "model_records_truncated": len(model_records) > 32,
        "model_observations": model_observations, "tools": list(tools.values())}


def _conversation_diagnostics_failure_projection(
    *,
    record: Any,
    records: list[Any],
    trace_truncated: bool,
) -> dict[str, object] | None:
    status = getattr(record.state.status, "value", None)
    if status not in {"failed", "timed_out"}:
        return None

    failure_code = _conversation_diagnostics_error_code(
        getattr(record.state, "failure_code", None)
    )
    failure_records = [
        item for item in records if item.category == TraceCategory.ERROR
    ]
    stage_record = next(
        (
            item
            for item in failure_records
            if item.name in _CONVERSATION_DIAGNOSTICS_FAILURE_STAGES
            and (
                item.name != _WORKBENCH_SEND_OUTCOME_UNKNOWN_STAGE
                or (
                    status == "failed"
                    and failure_code == HUB_AGENT_PROTOCOL_INVALID
                    and item.source_component == "beichen.agent_runner"
                    and item.run_id == record.state.run_id
                    and item.invocation_id is not None
                    and item.invocation_id == record.state.current_invocation_id
                )
            )
        ),
        None,
    )
    stage = stage_record.name if stage_record is not None else None
    exception_type = None
    exception_type_filtered = False
    if stage_record is not None and isinstance(stage_record.payload, dict):
        raw_exception_type = stage_record.payload.get("exception_type")
        if stage in _CONVERSATION_DIAGNOSTICS_EXCEPTION_TYPE_STAGES:
            exception_type = _conversation_diagnostics_exception_type(
                raw_exception_type
            )
            exception_type_filtered = (
                raw_exception_type is not None and exception_type is None
            )
        else:
            exception_type_filtered = raw_exception_type is not None

    stage_payload = (
        stage_record.payload
        if stage_record is not None and isinstance(stage_record.payload, dict)
        else {}
    )
    origin_expected = stage == "run.processor_failed"
    diagnostic_code = (
        _conversation_diagnostics_error_code(stage_payload.get("diagnostic_code"))
        if origin_expected
        else None
    )
    failure_component = (
        _conversation_diagnostics_component(stage_payload.get("failure_component"))
        if origin_expected
        else None
    )
    structured_stage = (
        _conversation_diagnostics_error_code(stage_payload.get("failure_stage"))
        if origin_expected
        else None
    )
    stack_fingerprint = (
        _conversation_diagnostics_sha256(
            stage_payload.get("diagnostic_stack_fingerprint")
        )
        if origin_expected
        else None
    )
    origin = (
        _conversation_diagnostics_origin(stage_payload.get("origin"))
        if origin_expected
        else None
    )
    origin_gap = (
        "first_party_origin_unavailable"
        if origin_expected and origin is None
        else None
    )
    structured_evidence_filtered = any(
        raw is not None and safe is None
        for raw, safe in (
            (stage_payload.get("diagnostic_code"), diagnostic_code),
            (stage_payload.get("failure_component"), failure_component),
            (stage_payload.get("failure_stage"), structured_stage),
            (
                stage_payload.get("diagnostic_stack_fingerprint"),
                stack_fingerprint,
            ),
            (stage_payload.get("origin"), origin),
        )
    )
    recorder_incomplete = stage_payload.get("diagnostic_evidence_incomplete") is True

    if failure_code is None:
        root_cause_gap = "failure_code_unavailable"
    elif stage is None:
        root_cause_gap = "failure_stage_unavailable"
    elif stage == _WORKBENCH_SEND_OUTCOME_UNKNOWN_STAGE:
        root_cause_gap = "structured_root_cause_unavailable"
    elif (
        failure_code == "HUB-PROCESSOR-FAILED"
        and stage == "run.processor_failed"
        and diagnostic_code is None
    ):
        # The processor boundary records an exception class and a free-form
        # message, but no structured downstream cause code. Never parse the
        # message to manufacture one.
        root_cause_gap = "structured_root_cause_unavailable"
    else:
        root_cause_gap = None

    return {
        "failure_code": failure_code,
        "stage": stage,
        "exception_type": exception_type,
        "diagnostic_code": diagnostic_code,
        "component": failure_component,
        "structured_stage": structured_stage,
        "diagnostic_stack_fingerprint": stack_fingerprint,
        "origin": origin,
        "origin_gap": origin_gap,
        "failure_record_count": len(failure_records),
        "truncated": trace_truncated,
        "incomplete": (
            trace_truncated
            or root_cause_gap is not None
            or origin_gap is not None
            or exception_type_filtered
            or structured_evidence_filtered
            or recorder_incomplete
        ),
        "root_cause_gap": root_cause_gap,
    }


def _conversation_diagnostics_safe_name(value: object) -> str | None:
    if isinstance(value, str) and re.fullmatch(
        r"[A-Za-z0-9_][A-Za-z0-9_.:-]{0,127}", value
    ):
        return value
    return None


def _conversation_diagnostics_wrapped_tool_id(
    tool_name: str | None,
    arguments: object,
) -> str | None:
    if tool_name != "yichen_invoke_tool" or not isinstance(arguments, dict):
        return None
    call = arguments.get("call")
    if not isinstance(call, dict):
        return None
    tool_id = call.get("tool_id")
    if isinstance(tool_id, str) and re.fullmatch(
        r"[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+", tool_id
    ) and len(tool_id) <= 128:
        return tool_id
    return None


def _conversation_diagnostics_safe_tool_id(value: object) -> str | None:
    if isinstance(value, str) and re.fullmatch(
        r"[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+", value
    ) and len(value) <= 128:
        return value
    return None


def _conversation_diagnostics_direct_safe_field_paths(value: object) -> list[str]:
    if not isinstance(value, list):
        return []
    return [
        item
        for item in value
        if isinstance(item, str)
        and len(item) <= 256
        and re.fullmatch(r"/[A-Za-z0-9_~*/.\-]*", item)
    ][:16]


def _conversation_diagnostics_result_status(value: object) -> str | None:
    allowed = {
        "succeeded",
        "failed",
        "denied",
        "confirmation_required",
        "timed_out",
        "cancelled",
        "skipped",
        "uncertain",
    }
    return value if isinstance(value, str) and value in allowed else None


def _conversation_diagnostics_error_code(value: object) -> str | None:
    if (
        isinstance(value, str)
        and len(value) <= 128
        and (
            re.fullmatch(r"[a-z0-9_]+(?:\.[a-z0-9_]+)+", value)
            or re.fullmatch(r"HUB(?:-[A-Z0-9]+)+", value)
        )
    ):
        return value
    return None


def _conversation_diagnostics_exception_type(value: object) -> str | None:
    if isinstance(value, str) and re.fullmatch(
        r"[A-Za-z_][A-Za-z0-9_]{0,127}", value
    ):
        return value
    return None


def _conversation_diagnostics_component(value: object) -> str | None:
    if isinstance(value, str) and re.fullmatch(
        r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", value
    ):
        return value
    return None


def _conversation_diagnostics_sha256(value: object) -> str | None:
    if isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value):
        return value
    return None


def _conversation_diagnostics_origin(value: object) -> dict[str, object] | None:
    if not isinstance(value, dict) or set(value) != {
        "module_basename",
        "function",
        "line",
    }:
        return None
    module_basename = value.get("module_basename")
    function = value.get("function")
    line = value.get("line")
    if (
        not isinstance(module_basename, str)
        or re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]{0,122}\.py", module_basename)
        is None
        or not isinstance(function, str)
        or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,127}", function) is None
        or not isinstance(line, int)
        or isinstance(line, bool)
        or not 1 <= line <= 2_147_483_647
    ):
        return None
    return {
        "module_basename": module_basename,
        "function": function,
        "line": line,
    }


def _conversation_diagnostics_safe_field_paths(value: object) -> list[str]:
    if not isinstance(value, dict):
        return []
    paths: list[str] = []
    for hint_name in ("disclosed_schema_hint", "invocation_schema_hint"):
        hint = value.get(hint_name)
        path = hint.get("path") if isinstance(hint, dict) else None
        if (
            isinstance(path, str)
            and len(path) <= 256
            and re.fullmatch(r"/[A-Za-z0-9_~*/.\-]*", path)
        ):
            paths.append(path)
    return paths


def _local_attachment_path(attachment: AttachmentReference) -> Path:
    for locator in attachment.locators:
        if locator.kind == AttachmentLocatorKind.LOCAL_PATH:
            return Path(locator.value)
    raise ValueError("beichen.speech_attachment_unavailable")


def _attachment_from_media_asset(media: MediaAsset) -> AttachmentReference:
    locators: list[AttachmentLocator] = []
    size_bytes: int | None = None
    mime_type: str | None = None
    source_kind = {
        MediaSourceType.LOCAL_PATH: AttachmentLocatorKind.LOCAL_PATH,
        MediaSourceType.URL: AttachmentLocatorKind.URL,
        MediaSourceType.BASE64: AttachmentLocatorKind.BASE64,
        MediaSourceType.PROVIDER_FILE: AttachmentLocatorKind.PROVIDER,
    }
    for source in media.sources:
        kind = source_kind.get(source.kind)
        if kind is None:
            continue
        if mime_type is None:
            mime_type = source.mime_type
        locators.append(
            AttachmentLocator(
                kind=kind,
                value=source.value,
                provider=source.provider
                if kind == AttachmentLocatorKind.PROVIDER
                else None,
                temporary=source.temporary,
            )
        )
        if kind == AttachmentLocatorKind.LOCAL_PATH:
            try:
                size_bytes = Path(source.value).stat().st_size
            except OSError:
                pass
    if not locators:
        raise ValueError("beichen.speech_attachment_unavailable")
    return AttachmentReference(
        attachment_id=new_attachment_id(),
        media_type=AttachmentMediaType(media.media_type),
        filename=media.filename,
        mime_type=mime_type,
        size_bytes=size_bytes,
        locators=locators,
        metadata=media.metadata,
    )


def _conversation_debug_source(
    application: Any,
    record: Any,
    *,
    query: dict[str, Any],
    request_id: str,
) -> InboundEvent | None:
    native = getattr(application, "native_connector", None)
    if native is None:
        return None
    workspace_id = (
        query.get("current_workspace_id")
        if query["workspace_id"] == DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID
        else query["workspace_id"]
    )
    if not _valid_identifier(workspace_id):
        return None
    for flow in ("message", "interaction"):
        source = conversation_source_event(record, request_id=request_id, flow=flow)
        if (
            source is not None
            and source.session.session_id == query["session_id"]
            and _conversation_diagnostics_scope_matches(
                source,
                current_owner_person_id=query["actor_id"],
                current_workspace_id=workspace_id,
                source_adapter=native.runtime_adapter,
                source_instance_id=native.runtime_instance_id,
                connector_id=native.connector_id,
            )
        ):
            return source
    return None


def _conversation_reasoning_for_source(
    records: tuple[Any, ...], record: Any, source: InboundEvent,
) -> list[Any]:
    later_interactions = [
        event.received_at for event in record.interaction_events
        if event.received_at > source.received_at
    ]
    return project_reasoning_records(
        records,
        run_id=str(record.state.run_id),
        root_event_id=str(record.root_event.event_id),
        after=source.received_at,
        before=min(later_interactions) if later_interactions else None,
    )


def _conversation_history_debug_view(
    application: Any, query: dict[str, Any], result: dict[str, Any],
) -> dict[str, Any]:
    enabled = cot_debug_enabled(application)
    projected = {**result, "cot_enabled": enabled, "cot_truncated": False}
    if not enabled:
        return projected
    remaining = COT_PAGE_MAX_BYTES
    messages = []
    for message in result["messages"]:
        if message.get("role") != "assistant":
            messages.append(message)
            continue
        candidates = []
        request_id = message["request_id"]
        try:
            for flow in ("message", "interaction"):
                key = (
                    f"{application.native_connector.connector_id}:"
                    f"{'interaction:' if flow == 'interaction' else ''}{request_id}"
                )
                record = application.runtime_state.run_repository.find_by_deduplication_key(key)
                if record is None:
                    continue
                source = _conversation_debug_source(
                    application, record, query=query, request_id=request_id,
                )
                if source is None:
                    continue
                records = application.xingshi_graph.trace_for_run(
                    str(record.state.run_id), limit=COT_TRACE_LIMIT + 1,
                )
                projected["cot_truncated"] |= len(records) > COT_TRACE_LIMIT
                candidates = _conversation_reasoning_for_source(
                    records[:COT_TRACE_LIMIT], record, source,
                )
                break
        except Exception:
            # Debug evidence is optional; a failed read must not discard the conversation.
            projected["cot_truncated"] = True
        supplemented, used, truncated = supplement_history_message(
            message, candidates, byte_budget=remaining,
        )
        remaining -= used
        projected["cot_truncated"] |= truncated
        messages.append(supplemented)
    projected["messages"] = messages
    return projected


def _validate_history_query(
    payload: dict[str, object],
    *,
    include_session: bool,
) -> dict[str, Any]:
    expected = {"workspace_id", "actor_id", "cursor"}
    if include_session:
        expected.add("session_id")
    optional = {"current_workspace_id"} if include_session else set()
    if not expected.issubset(payload) or set(payload) - expected - optional:
        raise ValueError("beichen.conversation_history_query_invalid")
    if "current_workspace_id" in payload and not _valid_identifier(payload["current_workspace_id"]):
        raise ValueError("beichen.conversation_history_query_invalid")
    workspace_id = payload.get("workspace_id")
    actor_id = payload.get("actor_id")
    session_id = payload.get("session_id")
    cursor = payload.get("cursor")
    if (
        not _valid_identifier(workspace_id)
        or not _valid_identifier(actor_id)
        or (include_session and not _valid_identifier(session_id))
        or (
            cursor is not None
            and (not isinstance(cursor, int) or isinstance(cursor, bool) or cursor < 1)
        )
    ):
        raise ValueError("beichen.conversation_history_query_invalid")
    result: dict[str, Any] = {
        "workspace_id": workspace_id,
        "actor_id": actor_id,
        "cursor": cursor,
    }
    if include_session:
        result["session_id"] = session_id
    return result


def _validate_conversation_attachments(
    value: object,
    *,
    allowed_root: Path | None,
    describe_borrowed=None,
    allow_native_note_signature: bool = False,
) -> list[AttachmentReference]:
    from .framework_content import public_metadata
    if not isinstance(value, list) or len(value) > MAX_CONVERSATION_ATTACHMENTS:
        raise ValueError("beichen.attachments_invalid")
    root = allowed_root.resolve() if allowed_root is not None else None
    attachments: list[AttachmentReference] = []
    identifiers: set[str] = set()
    transfer_identifiers: set[str] = set()
    total_bytes = 0
    required_fields = {
        "attachment_id",
        "transfer_id",
        "display_name",
        "media_kind",
        "mime_type",
        "size_bytes",
        "temporary",
    }
    for item in value:
        if not isinstance(item, dict) or not required_fields.issubset(item):
            raise ValueError("beichen.attachment_invalid")
        borrowed = item.get("source_kind") == "native_borrowed_file"
        if borrowed:
            if set(item) != required_fields | {"source_kind"} or not callable(describe_borrowed):
                raise ValueError("beichen.attachment_unavailable")
        elif ("local_path" not in item or not set(item).issubset(required_fields | {
                "local_path", "capture_origin", "metadata", NATIVE_NOTE_SIGNATURE})):
            raise ValueError("beichen.attachment_invalid")
        attachment_id = item.get("attachment_id")
        transfer_id = item.get("transfer_id")
        display_name = item.get("display_name")
        media_kind = item.get("media_kind")
        mime_type = item.get("mime_type")
        size_bytes = item.get("size_bytes")
        temporary = item.get("temporary")
        local_path = item.get("local_path")
        capture_origin = item.get("capture_origin")
        image_metadata = public_metadata(item.get("metadata", {}))
        note_signature = item.get(NATIVE_NOTE_SIGNATURE)
        if NATIVE_NOTE_SIGNATURE in item and (
            not allow_native_note_signature or media_kind not in {"file", "image"}
            or not isinstance(note_signature, str) or re.fullmatch(r"[0-9a-f]{64}", note_signature) is None
        ):
            raise ValueError("beichen.attachment_invalid")
        if image_metadata and media_kind != "image":
            raise ValueError("beichen.attachment_invalid")
        if (
            not _valid_identifier(attachment_id)
            or not _valid_attachment_id(attachment_id)
            or not _valid_identifier(transfer_id)
            or attachment_id in identifiers
            or transfer_id in transfer_identifiers
            or not isinstance(display_name, str)
            or not display_name.strip()
            or len(display_name.encode("utf-8")) > 255
            or any(character in display_name for character in ("\0", "/", "\\"))
            or media_kind not in {"image", "audio", "video", "file"}
            or not isinstance(size_bytes, int)
            or isinstance(size_bytes, bool)
            or not 0 <= size_bytes <= MAX_CONVERSATION_ATTACHMENT_BYTES
            or not isinstance(temporary, bool)
            or (borrowed and (not temporary or size_bytes <= 10 * 1024 * 1024))
            or (not borrowed and (not isinstance(local_path, str) or not local_path))
            or capture_origin not in {None, "desktop_microphone"}
            or (capture_origin == "desktop_microphone" and media_kind != "audio")
            or (
                mime_type is not None
                and (
                    not isinstance(mime_type, str)
                    or not mime_type
                    or len(mime_type) > 127
                    or not mime_type.isascii()
                    or any(character.isspace() for character in mime_type)
                    or "/" not in mime_type
                )
            )
        ):
            raise ValueError("beichen.attachment_invalid")
        assert isinstance(attachment_id, str)
        assert isinstance(display_name, str)
        assert isinstance(media_kind, str)
        assert isinstance(size_bytes, int) and not isinstance(size_bytes, bool)
        assert isinstance(temporary, bool)
        if borrowed:
            description = describe_borrowed(attachment_id)
            resolved = description.get("path") if isinstance(description, dict) else None
            if (not isinstance(resolved, str) or not Path(resolved).is_absolute() or len(resolved) > 32_768
                    or _contains_unicode_surrogate(resolved) or any(ord(char) < 32 for char in resolved)
                    or description.get("size_bytes") != size_bytes):
                raise ValueError("beichen.attachment_unavailable")
        else:
            assert isinstance(local_path, str)
            try:
                resolved = Path(local_path).resolve(strict=True)
                actual_size = resolved.stat().st_size
            except OSError as exc:
                raise ValueError("beichen.attachment_unavailable") from exc
            if (not resolved.is_file() or actual_size != size_bytes
                    or (root is not None and resolved != root and root not in resolved.parents)):
                raise ValueError("beichen.attachment_unavailable")
        total_bytes += size_bytes
        if total_bytes > MAX_CONVERSATION_TOTAL_ATTACHMENT_BYTES:
            raise ValueError("beichen.attachments_invalid")
        identifiers.add(attachment_id)
        assert isinstance(transfer_id, str)
        transfer_identifiers.add(transfer_id)
        attachments.append(
            AttachmentReference(
                attachment_id=attachment_id,
                media_type=AttachmentMediaType(media_kind),
                filename=display_name,
                mime_type=mime_type,
                size_bytes=size_bytes,
                locators=[
                    AttachmentLocator(
                        kind=AttachmentLocatorKind.NATIVE_BORROWED_FILE if borrowed else AttachmentLocatorKind.LOCAL_PATH,
                        value=str(resolved),
                        temporary=temporary,
                        metadata={"transfer_id": transfer_id,
                                  **({NATIVE_NOTE_SIGNATURE: note_signature} if note_signature is not None else {})},
                    )
                ],
                metadata={
                    "transfer_id": transfer_id,
                    **image_metadata,
                    **(
                        {"capture_origin": capture_origin}
                        if capture_origin is not None
                        else {}
                    ),
                },
            )
        )
    return attachments


def _validate_llm_submit_payload(payload: dict[str, object]) -> dict[str, Any]:
    expected = {
        "job_id",
        "step_id",
        "channel_id",
        "model_id",
        "operation",
        "input",
        "parameters",
    }
    if set(payload) != expected:
        raise ValueError("llm.request_invalid")
    if (
        len(json.dumps(payload, ensure_ascii=False).encode("utf-8"))
        > MAX_LLM_REQUEST_BYTES
    ):
        raise ValueError("llm.request_too_large")
    for field in ("job_id", "step_id", "channel_id", "model_id"):
        if not _valid_identifier(payload.get(field)):
            raise ValueError("llm.request_invalid")
    operation = payload.get("operation")
    if not isinstance(operation, str) or operation not in {
        item.value for item in Operation if item is not Operation.OCR
    }:
        raise ValueError("llm.operation_invalid")
    if not isinstance(payload.get("input"), dict) or not isinstance(
        payload.get("parameters"), dict
    ):
        raise ValueError("llm.request_invalid")
    return dict(payload)


def _validate_llm_job_ref(payload: dict[str, object]) -> dict[str, str]:
    if set(payload) != {"job_id", "step_id"}:
        raise ValueError("llm.job_ref_invalid")
    job_id = payload.get("job_id")
    step_id = payload.get("step_id")
    if not _valid_identifier(job_id) or not _valid_identifier(step_id):
        raise ValueError("llm.job_ref_invalid")
    return {"job_id": str(job_id), "step_id": str(step_id)}


def _validate_xingshi_formal_route(
    application: BeichenApplication,
    payload: XingshiFormalSubmitPayload,
) -> None:
    health = application.llm_core_runtime.health_snapshot()
    if int(health["generation"]) != payload.route_generation:
        raise ValueError("xingshi.formal.route_generation_changed")
    selected = _select_chat_route(
        application,
        {
            "channel_id": payload.channel_id,
            "model_id": payload.model_id,
        },
    )
    if (
        selected["channel_id"] != payload.channel_id
        or selected["model_id"] != payload.model_id
    ):
        raise ValueError("xingshi.formal.model_route_unavailable")
    graph = application.xingshi_design_workspace.published_graph_for_design(
        XINGSHI_FORMAL_DEFAULT_DESIGN_ID
    )
    binding = formal_binding_snapshot(graph)
    if (
        not binding["runtime_ready"]
        or binding["graph_hash"] != payload.graph_hash
        or binding["binding_version"] != payload.binding_version
        or binding["prompt_bundle_hash"] != payload.prompt_bundle_hash
    ):
        raise ValueError("xingshi.formal.default_binding_changed")


def _validate_xingshi_formal_prepare_binding(
    application: BeichenApplication,
    payload: XingshiFormalPreparePayload,
) -> None:
    route_generation = int(payload.route["generation"])
    health = application.llm_core_runtime.health_snapshot()
    if int(health["generation"]) != route_generation:
        raise ValueError("xingshi.formal.route_generation_changed")
    selected = _select_chat_route(
        application,
        {
            "channel_id": payload.route["channel_id"],
            "model_id": payload.route["model_id"],
        },
    )
    if (
        selected["channel_id"] != payload.route["channel_id"]
        or selected["model_id"] != payload.route["model_id"]
    ):
        raise ValueError("xingshi.formal.model_route_unavailable")
    graph = application.xingshi_design_workspace.published_graph_for_design(
        XINGSHI_FORMAL_DEFAULT_DESIGN_ID
    )
    binding = formal_binding_snapshot(graph)
    if (
        not binding["runtime_ready"]
        or binding["graph_id"] != payload.graph_id
        or binding["graph_hash"] != payload.graph_hash
        or binding["binding_version"] != payload.binding_version
        or binding["prompt_bundle_hash"] != payload.prompt_bundle_hash
        or binding["output_contract_version"] != payload.output_contract_version
    ):
        raise ValueError("xingshi.formal.default_binding_changed")


def _sidecar_canonical_json(value: Any) -> str:
    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    )


def _sidecar_is_sha256(value: Any) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def _sidecar_write_once_json(path: Path, value: dict[str, Any]) -> None:
    raw = (_sidecar_canonical_json(value) + "\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        with path.open("xb") as handle:
            handle.write(raw)
            handle.flush()
            os.fsync(handle.fileno())
    except FileExistsError:
        if path.read_bytes() != raw:
            raise RuntimeError("notebook.backup_operation_conflict")


def _run_idempotent_notebook_monthly_backup(
    repository: Any,
    backup_directory: Path,
    payload: _NotebookMonthlyBackupRequest,
    *,
    target_id: str,
) -> dict[str, Any]:
    request_value = payload.model_dump(mode="json")
    intent_path = backup_directory / "run_intents" / f"{payload.run_id}.json"
    receipt_path = backup_directory / "run_receipts" / f"{payload.run_id}.json"
    if receipt_path.is_file():
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
        _validate_notebook_monthly_backup_receipt(
            receipt,
            request_value=request_value,
            backup_directory=backup_directory,
        )
        return receipt

    if intent_path.is_file():
        intent = json.loads(intent_path.read_text(encoding="utf-8"))
        body = {key: value for key, value in intent.items() if key != "intent_sha256"}
        if (
            not isinstance(intent, dict)
            or intent.get("intent_sha256")
            != hashlib.sha256(_sidecar_canonical_json(body).encode("utf-8")).hexdigest()
            or body.get("request") != request_value
            or body.get("target_id") != target_id
        ):
            raise RuntimeError("notebook.backup_operation_conflict")
    else:
        last_seq, cursor_revision = repository.backup_cursor(target_id)
        cutoff = repository.current_change_seq()
        body = {
            "schema_version": 1,
            "request": request_value,
            "target_id": target_id,
            "last_change_seq": last_seq,
            "cursor_revision": cursor_revision,
            "cutoff_change_seq": cutoff,
        }
        intent = {
            **body,
            "intent_sha256": hashlib.sha256(
                _sidecar_canonical_json(body).encode("utf-8")
            ).hexdigest(),
        }
        _sidecar_write_once_json(intent_path, intent)

    last_seq = int(intent["last_change_seq"])
    cutoff = int(intent["cutoff_change_seq"])
    service = NotebookIncrementalBackupService(
        repository,
        backup_directory,
        target_id=target_id,
    )
    backup = service.run(cutoff_change_seq=cutoff)
    if backup["status"] == "noop" and cutoff > last_seq:
        segment_name = f"notebook_delta_{last_seq + 1:020d}_{cutoff:020d}.jsonl"
        segment_path = backup_directory / segment_name
        manifest_path = segment_path.with_suffix(".manifest.json")
        if not segment_path.is_file() or not manifest_path.is_file():
            raise RuntimeError("notebook.backup_recovery_segment_missing")
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        if (
            manifest.get("schema_version") != 1
            or manifest.get("target_id") != target_id
            or manifest.get("from_change_seq") != last_seq + 1
            or manifest.get("to_change_seq") != cutoff
            or manifest.get("segment_file") != segment_name
            or hashlib.sha256(segment_path.read_bytes()).hexdigest()
            != manifest.get("segment_sha256")
        ):
            raise RuntimeError("notebook.backup_recovery_segment_invalid")
        backup = {
            "status": "completed",
            **manifest,
            "segment_path": str(segment_path),
            "manifest_path": str(manifest_path),
            **NotebookIncrementalRestoreService(backup_directory).inspect_chain(
                expected_target_id=target_id
            ),
        }
    status = str(backup["status"])
    if status == "noop":
        if cutoff != last_seq or int(backup["entry_count"]) != 0:
            raise RuntimeError("notebook.backup_noop_invalid")
        segment_file = None
        segment_sha256 = None
        manifest_file = None
        manifest_sha256 = None
        from_change_seq = last_seq
    elif status == "completed":
        segment_path = Path(str(backup["segment_path"])).resolve()
        manifest_path = Path(str(backup["manifest_path"])).resolve()
        if (
            segment_path.parent != backup_directory.resolve()
            or manifest_path.parent != backup_directory.resolve()
            or not segment_path.is_file()
            or not manifest_path.is_file()
            or hashlib.sha256(segment_path.read_bytes()).hexdigest()
            != backup["segment_sha256"]
        ):
            raise RuntimeError("notebook.backup_segment_verification_failed")
        segment_file = segment_path.name
        segment_sha256 = str(backup["segment_sha256"])
        manifest_file = manifest_path.name
        manifest_sha256 = hashlib.sha256(manifest_path.read_bytes()).hexdigest()
        from_change_seq = int(backup["from_change_seq"])
    else:
        raise RuntimeError("notebook.backup_status_invalid")
    body = {
        **request_value,
        "verified": True,
        "status": status,
        "target_id": target_id,
        "from_change_seq": from_change_seq,
        "to_change_seq": cutoff,
        "entry_count": int(backup["entry_count"]),
        "chain_sha256": str(backup["chain_sha256"]),
        "segment_count": int(backup["segment_count"]),
        "segment_file": segment_file,
        "segment_sha256": segment_sha256,
        "manifest_file": manifest_file,
        "manifest_sha256": manifest_sha256,
    }
    receipt = {
        **body,
        "receipt_sha256": hashlib.sha256(
            _sidecar_canonical_json(body).encode("utf-8")
        ).hexdigest(),
    }
    _sidecar_write_once_json(receipt_path, receipt)
    return receipt


def _validate_notebook_monthly_backup_receipt(
    receipt: Any,
    *,
    request_value: dict[str, Any],
    backup_directory: Path,
) -> None:
    expected_keys = {
        *request_value,
        "verified",
        "status",
        "target_id",
        "from_change_seq",
        "to_change_seq",
        "entry_count",
        "chain_sha256",
        "segment_count",
        "segment_file",
        "segment_sha256",
        "manifest_file",
        "manifest_sha256",
        "receipt_sha256",
    }
    if not isinstance(receipt, dict) or set(receipt) != expected_keys:
        raise RuntimeError("notebook.backup_receipt_invalid")
    body = {key: value for key, value in receipt.items() if key != "receipt_sha256"}
    if (
        any(receipt.get(key) != value for key, value in request_value.items())
        or receipt.get("verified") is not True
        or receipt.get("status") not in {"completed", "noop"}
        or not _sidecar_is_sha256(receipt.get("chain_sha256"))
        or isinstance(receipt.get("segment_count"), bool)
        or not isinstance(receipt.get("segment_count"), int)
        or receipt["segment_count"] < 0
        or receipt.get("receipt_sha256")
        != hashlib.sha256(_sidecar_canonical_json(body).encode("utf-8")).hexdigest()
    ):
        raise RuntimeError("notebook.backup_receipt_invalid")
    if receipt["status"] == "noop":
        if (
            receipt["from_change_seq"] != receipt["to_change_seq"]
            or receipt["entry_count"] != 0
            or any(
                receipt[key] is not None
                for key in (
                    "segment_file",
                    "segment_sha256",
                    "manifest_file",
                    "manifest_sha256",
                )
            )
        ):
            raise RuntimeError("notebook.backup_receipt_invalid")
        return
    if receipt["segment_count"] < 1:
        raise RuntimeError("notebook.backup_receipt_invalid")
    segment_path = backup_directory / str(receipt["segment_file"])
    manifest_path = backup_directory / str(receipt["manifest_file"])
    if (
        segment_path.parent.resolve() != backup_directory.resolve()
        or manifest_path.parent.resolve() != backup_directory.resolve()
        or not segment_path.is_file()
        or not manifest_path.is_file()
        or hashlib.sha256(segment_path.read_bytes()).hexdigest()
        != receipt["segment_sha256"]
        or hashlib.sha256(manifest_path.read_bytes()).hexdigest()
        != receipt["manifest_sha256"]
    ):
        raise RuntimeError("notebook.backup_receipt_artifact_invalid")


_XINGSHI_FORMAL_RETRYABLE_FAILURE_CODES = {
    HUB_AGENT_MODEL_FAILED,
    HUB_INPUT_QUEUE_FULL,
    HUB_LLM_CORE_RESTARTED,
    HUB_LLM_GATEWAY_NOT_RUNNING,
    HUB_LLM_GATEWAY_STOPPED,
    HUB_LLM_INVOCATION_TIMEOUT,
    HUB_LLM_ROUTER_FAILED,
    HUB_LLM_SUBMIT_FAILED,
    HUB_RESPONSE_OUTBOX_WRITE_FAILED,
    HUB_RESPONSE_QUEUE_FULL,
}


@dataclass(frozen=True, slots=True)
class _XingshiFormalFailureDisposition:
    code: str
    step_retryable: bool
    continuable: bool


def _xingshi_formal_failure_disposition(
    status: HubRunStatus,
    failure_code: str,
) -> _XingshiFormalFailureDisposition:
    """Classify one physical formal attempt without authorizing a new chain."""

    step_retryable = status == HubRunStatus.TIMED_OUT or (
        status == HubRunStatus.FAILED
        and failure_code in _XINGSHI_FORMAL_RETRYABLE_FAILURE_CODES
    )
    continuable = step_retryable or (
        status == HubRunStatus.FAILED
        and failure_code == HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
    )
    return _XingshiFormalFailureDisposition(
        code=failure_code,
        step_retryable=step_retryable,
        continuable=continuable,
    )


def _xingshi_formal_response_error_code(response: Any) -> str:
    if response.kind == HubResponseKind.INTERACTION:
        return "xingshi.formal.interaction_forbidden"
    if response.kind == HubResponseKind.ERROR:
        for item in response.items:
            code = getattr(item, "code", None)
            if isinstance(code, str) and code:
                return code
        return "xingshi.formal.model_error"
    return "xingshi.formal.output_contract_invalid"


def _xingshi_formal_terminal_error_code(record: Any) -> str:
    """Keep the terminal cause available when timed-out RunState omits it."""

    state = record.state
    if state.failure_code:
        return state.failure_code
    if state.cancellation_reason:
        return state.cancellation_reason
    intent = record.terminal_response_intent
    if intent is not None and intent.kind == HubResponseKind.ERROR:
        return _xingshi_formal_response_error_code(intent)
    return "xingshi.formal.execution_failed"


def _xingshi_formal_record_failure_disposition(
    record: Any,
    response: Any | None = None,
) -> _XingshiFormalFailureDisposition:
    status = record.state.status
    if status in {
        HubRunStatus.FAILED,
        HubRunStatus.TIMED_OUT,
        HubRunStatus.CANCELLED,
    }:
        code = _xingshi_formal_terminal_error_code(record)
    elif response is not None:
        code = _xingshi_formal_response_error_code(response)
    else:
        code = "xingshi.formal.execution_failed"
    return _xingshi_formal_failure_disposition(status, code)


def _xingshi_formal_terminal_response_metadata(record: Any) -> dict[str, Any]:
    intent = record.terminal_response_intent
    metadata = getattr(intent, "metadata", None)
    return dict(metadata) if isinstance(metadata, dict) else {}


def _validate_xingshi_formal_continuation(
    application: BeichenApplication,
    payload: XingshiFormalSubmitPayload,
    *,
    continuation_binding_sha256: str,
) -> str | None:
    source_run_id = payload.continuation_source_beichen_run_id
    if source_run_id is None:
        return None
    try:
        record = application.runtime_state.run_repository.get(source_run_id)
    except Exception as exc:
        raise ValueError("xingshi.formal.continuation_source_invalid") from exc

    event = record.root_event
    metadata = event.source.metadata
    source_attempt = metadata.get("formal_attempt")
    expected_identity = {
        "adapter": XINGSHI_FORMAL_ADAPTER,
        "instance_id": XINGSHI_FORMAL_INSTANCE,
        "workspace_id": payload.workspace_id,
        "job_id": payload.job_id,
        "run_id": payload.run_id,
        "step_id": payload.step_id,
        "generation": payload.generation,
        "continuation_binding_sha256": continuation_binding_sha256,
    }
    actual_identity = {
        "adapter": event.source.adapter,
        "instance_id": event.source.instance_id,
        "workspace_id": metadata.get("workspace_id"),
        "job_id": metadata.get("formal_job_id"),
        "run_id": metadata.get("formal_run_id"),
        "step_id": metadata.get("formal_step_id"),
        "generation": metadata.get("formal_generation"),
        "continuation_binding_sha256": metadata.get(
            "formal_continuation_binding_sha256"
        ),
    }
    failure = _xingshi_formal_record_failure_disposition(record)
    continuable_terminal = failure.continuable or (
        record.state.status == HubRunStatus.CANCELLED
        and record.state.cancellation_reason == "xingshi_formal_retry_continuation"
    )
    if (
        actual_identity != expected_identity
        or not isinstance(source_attempt, int)
        or source_attempt >= payload.attempt
        or not continuable_terminal
    ):
        raise ValueError("xingshi.formal.continuation_source_invalid")
    return source_run_id


def _xingshi_formal_consumer_id(
    job_ref: XingshiFormalJobRef,
) -> str:
    digest = hashlib.sha256(
        json.dumps(
            job_ref.model_dump(mode="json"),
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    ).hexdigest()[:32]
    return f"xingshi-formal-{digest}"


def _claim_xingshi_formal_responses(
    application: BeichenApplication,
    job_ref: XingshiFormalJobRef,
    consumer_id: str,
) -> Any:
    return application.runtime.claim_responses(
        adapter=XINGSHI_FORMAL_ADAPTER,
        instance_id=XINGSHI_FORMAL_INSTANCE,
        consumer_id=consumer_id,
        limit=20,
        lease_seconds=5,
        run_id=job_ref.beichen_run_id,
    )


def _xingshi_formal_response_result(
    job_ref: XingshiFormalJobRef,
    *,
    state: str,
    output_contract_version: Any,
    response_id: str,
    response_metadata: dict[str, Any],
    output_kind: str | None = None,
    output: dict[str, Any] | None = None,
    output_ref: str | None = None,
    output_sha256: str | None = None,
    error: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        **job_ref.model_dump(mode="json"),
        "state": state,
        "output_kind": output_kind,
        "output_contract_version": output_contract_version,
        "output": output,
        "output_ref": output_ref,
        "output_sha256": output_sha256,
        "response_id": response_id,
        "response_outbox": None,
        "response_metadata": response_metadata,
        "error": error,
    }


def _ack_and_finalize_xingshi_formal_outcome(
    application: BeichenApplication,
    artifacts: XingshiFormalArtifactStore,
    job_ref: XingshiFormalJobRef,
    prepared: dict[str, Any],
) -> dict[str, Any]:
    intent = prepared["ack_intent"]
    ack = application.runtime.ack_response(
        intent["response_id"],
        consumer_id=intent["consumer_id"],
        lease_id=intent["lease_id"],
    )
    artifacts.save_ack_receipt(
        job_ref,
        ack.model_dump(mode="json"),
    )
    return artifacts.finalize_prepared_outcome(job_ref)


def _recover_xingshi_formal_prepared_outcome(
    application: BeichenApplication,
    artifacts: XingshiFormalArtifactStore,
    job_ref: XingshiFormalJobRef,
    prepared: dict[str, Any],
    *,
    consumer_id: str,
) -> dict[str, Any] | None:
    ack_receipt = artifacts.load_ack_receipt(job_ref)
    if ack_receipt is not None:
        return artifacts.finalize_prepared_outcome(job_ref)

    intent = prepared["ack_intent"]
    response_id = str(intent["response_id"])
    inspected = application.runtime.inspect_response(response_id)
    if inspected.status == ResponseDeliveryStatus.DELIVERED:
        artifacts.save_ack_receipt(
            job_ref,
            inspected.model_dump(mode="json"),
        )
        return artifacts.finalize_prepared_outcome(job_ref)
    if inspected.status == ResponseDeliveryStatus.DEAD_LETTER:
        raise ValueError("xingshi.formal.response_delivery_invalid")

    if inspected.status == ResponseDeliveryStatus.LEASED:
        try:
            ack = application.runtime.ack_response(
                response_id,
                consumer_id=str(intent["consumer_id"]),
                lease_id=str(intent["lease_id"]),
            )
        except HubRuntimeError as error:
            if error.code != HUB_RESPONSE_DELIVERY_LEASE_MISMATCH:
                raise
        else:
            artifacts.save_ack_receipt(
                job_ref,
                ack.model_dump(mode="json"),
            )
            return artifacts.finalize_prepared_outcome(job_ref)

    deliveries = _claim_xingshi_formal_responses(
        application,
        job_ref,
        consumer_id,
    )
    for delivery in deliveries:
        if delivery.response.kind == HubResponseKind.PROGRESS:
            application.runtime.ack_response(
                delivery.response.response_id,
                consumer_id=delivery.consumer_id,
                lease_id=delivery.lease_id,
            )
            continue
        if delivery.response.response_id != response_id:
            continue
        ack = application.runtime.ack_response(
            response_id,
            consumer_id=delivery.consumer_id,
            lease_id=delivery.lease_id,
        )
        artifacts.save_ack_receipt(
            job_ref,
            ack.model_dump(mode="json"),
        )
        return artifacts.finalize_prepared_outcome(job_ref)
    return None


def _formal_long_task_terminal_item(
    artifacts: XingshiFormalArtifactStore, context: Any,
) -> ResponseFormalTaskTerminalItem:
    metadata = context.root_event.source.metadata
    run_id = str(context.run_state.run_id)
    state = artifacts.load_formal_task_state(run_id)
    if (not isinstance(state, dict)
            or state.get("binding") != artifacts._formal_task_binding(run_id, metadata)):
        raise ValueError("xingshi.formal.proposal_binding_mismatch")
    finish = state.get("finish")
    if not isinstance(finish, dict) or not isinstance(finish.get("proposal"), dict):
        raise ValueError("xingshi.formal.long_task_finish_missing")
    # The store validated the immutable proposal and binding on load. Old seals
    # have no precomputed digest; compute it only at this delivery boundary.
    digest = finish.get("proposal_sha256") or hashlib.sha256(
        json.dumps(finish["proposal"], ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    return ResponseFormalTaskTerminalItem(
        beichen_run_id=run_id, formal_run_id=metadata["formal_run_id"],
        formal_step_id=metadata["formal_step_id"], proposal_sha256=digest,
    )


def _validate_formal_terminal_signal(
    response: HubResponse, finish: Any, job_ref: XingshiFormalJobRef,
) -> None:
    signals = [item for item in response.items if isinstance(item, ResponseFormalTaskTerminalItem)]
    if not signals:
        return  # Existing natural-report terminal records remain readable.
    if (len(signals) != 1 or not isinstance(finish, dict)
            or signals[0].beichen_run_id != job_ref.beichen_run_id
            or signals[0].formal_run_id != job_ref.run_id
            or signals[0].formal_step_id != job_ref.step_id):
        raise ValueError("xingshi.formal.proposal_binding_mismatch")
    digest = finish.get("proposal_sha256") or hashlib.sha256(
        json.dumps(finish["proposal"], ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    if signals[0].proposal_sha256 != digest:
        raise ValueError("xingshi.formal.proposal_binding_mismatch")


def _formal_long_task_finished_proposal(
    finish: Any,
    *,
    job_ref: XingshiFormalJobRef,
    source_metadata: dict[str, Any],
) -> XingshiFormalProposalEnvelope:
    """Validate only the persisted tool result after the Agent has gone final."""

    if not isinstance(finish, dict):
        raise ValueError("xingshi.formal.long_task_finish_missing")
    if "proposal" not in finish or finish["proposal"] is None:
        raise ValueError("xingshi.formal.long_task_proposal_missing")
    proposal = finish["proposal"]
    if not isinstance(proposal, dict):
        raise ValueError("xingshi.formal.long_task_proposal_invalid")
    try:
        output = XingshiFormalProposalEnvelope.model_validate(proposal)
    except ValidationError:
        raise ValueError("xingshi.formal.long_task_proposal_invalid") from None
    if (
        output.run_id != job_ref.run_id
        or output.step_id != job_ref.step_id
        or output.source_manifest_sha256
        != source_metadata.get("formal_source_manifest_sha256")
    ):
        raise ValueError("xingshi.formal.proposal_binding_mismatch")
    return output


def _formal_long_task_terminal_error(error: Exception) -> dict[str, Any]:
    code = str(error)
    if not code.startswith("xingshi.formal."):
        code = "xingshi.formal.long_task_proposal_invalid"
    return {
        "code": code,
        "validation_error_code": code,
        "retryable": False,
    }


def _llm_job_key(payload: dict[str, Any]) -> str:
    return f"{payload['job_id']}\0{payload['step_id']}"


def _llm_poll_payload(
    payload: dict[str, Any],
    state: str,
    *,
    output: dict[str, Any] | None = None,
    error: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "job_id": payload["job_id"],
        "step_id": payload["step_id"],
        "state": state,
        "output": output,
        "error": error,
    }


def _llm_error(
    request: SidecarRequest,
    code: str,
    retryability: str,
) -> dict[str, Any]:
    trace_id = request.trace.get("trace_id")
    if not isinstance(trace_id, str):
        trace_id = "0" * 32
    category = "dependency_unavailable" if retryability == "automatic" else "internal"
    return {
        "code": code,
        "category": category,
        "message_key": f"error.{code}",
        "retryability": retryability,
        "severity": "error",
        "trace_id": trace_id,
    }


def _self_repair_chat_route(application: BeichenApplication) -> dict[str, Any]:
    selected = application.model_role_settings.runnable_binding("primary_chat")
    if selected is None:
        raise ValueError("beichen.model_route_unavailable")
    route = _select_chat_route(application, selected)
    if (route["channel_id"], route["model_id"]) != (
        selected["channel_id"],
        selected["model_id"],
    ):
        raise ValueError("beichen.model_route_unavailable")
    return route


def _select_chat_route(
    application: BeichenApplication,
    selected_route: dict[str, Any] | None = None,
) -> dict[str, Any]:
    channels = application.llm_core_runtime.channels_config.channels
    selectable_chat_routes = {
        (route.get("channel_id"), route.get("model_id"))
        for route in application.available_model_routes()
        if route.get("selectable") is True
        and Operation.CHAT.value in route.get("operations", [])
    }
    candidates: list[dict[str, Any]] = []
    for channel in channels:
        for model in channel.models:
            if (channel.channel_id, model.model_id) in selectable_chat_routes:
                candidates.append(
                    {
                        "channel_id": channel.channel_id,
                        "model_id": model.model_id,
                        "adapter": channel.adapter,
                        "provider_id": channel.provider_id,
                        "capabilities": set(model.capabilities),
                    }
                )
    if not candidates:
        raise ValueError("beichen.model_route_unavailable")
    if isinstance(selected_route, dict):
        selected_channel = selected_route.get("channel_id")
        selected_model = selected_route.get("model_id")
        selected = next(
            (
                route
                for route in candidates
                if route["channel_id"] == selected_channel
                and route["model_id"] == selected_model
            ),
            None,
        )
        if selected is not None:
            return selected
    return candidates[0]


def _select_admitted_chat_route(admission):
    channel_id, model_id = admission.primary["channel_id"], admission.primary["model_id"]
    version = admission.routes._routes.get((channel_id, model_id, Operation.CHAT)) if admission.routes is not None else None
    if version is None:
        raise ValueError("beichen.model_route_unavailable")
    channel = version.channel
    model = next(item for item in channel.models if item.model_id == model_id)
    return {"channel_id": channel_id, "model_id": model_id, "adapter": channel.adapter,
            "provider_id": channel.provider_id, "capabilities": set(model.capabilities)}


def _page_context(activity_context: dict[str, object]) -> dict[str, object]:
    """Project only opted-in page data; object authorizations are never content."""

    projection = activity_context.get("projection")
    if not isinstance(projection, dict):
        return {}
    surface = projection.get("surface")
    if not isinstance(surface, dict):
        return {}

    fields = projection.get("fields")
    page_enabled = isinstance(fields, list) and any(
        isinstance(field, dict)
        and field.get("key") == "yichen.page_info.enabled"
        and isinstance(field.get("value"), dict)
        and field["value"].get("type") == "boolean"
        and field["value"].get("value") is True
        for field in fields[:32]
    )
    context: dict[str, object] = {}
    if page_enabled:
        context.update({
            "page_info_enabled": True,
            "page_name": _bounded_context_text(surface.get("title"), 256),
            "page_path": _bounded_context_text(surface.get("surface_id"), 256),
        })
    field_aliases = {
        "activity.module": "activity_module",
        "activity.windows": "desktop_windows",
        "ai_avatar.mode": "ai_avatar_mode",
        "ai_avatar.control_profile": "ai_avatar_control_profile",
    }
    registry_fields: dict[str, object] = {}
    if isinstance(fields, list):
        for field in fields[:32]:
            if not isinstance(field, dict):
                continue
            field_key = field.get("key")
            alias = field_aliases.get(field_key) if isinstance(field_key, str) else None
            value = field.get("value")
            if not isinstance(value, dict):
                continue
            if isinstance(field_key, str) and field_key.startswith(
                "capability_registry."
            ):
                registry_fields[field_key.removeprefix("capability_registry.")] = (
                    value.get("value")
                )
                continue
            if alias is None:
                continue
            if not page_enabled and not alias.startswith("ai_avatar_"):
                continue
            text = _bounded_context_text(
                value.get("value"),
                768 if alias == "desktop_windows" else 128,
            )
            if text:
                context[alias] = text

    person_id = registry_fields.get("person_id")
    workspace_id = registry_fields.get("workspace_id")
    generation = registry_fields.get("generation")
    catalog_hash = registry_fields.get("catalog_hash")
    availability = registry_fields.get("availability")
    content = registry_fields.get("content")
    if (
        isinstance(person_id, str)
        and person_id
        and len(person_id.encode("utf-8")) <= 256
        and isinstance(workspace_id, str)
        and workspace_id
        and len(workspace_id.encode("utf-8")) <= 256
        and isinstance(generation, int)
        and not isinstance(generation, bool)
        and generation >= 0
        and isinstance(catalog_hash, str)
        and len(catalog_hash) == 64
        and all(character in "0123456789abcdef" for character in catalog_hash)
        and availability in {"available", "unavailable"}
        and (
            availability == "unavailable"
            or (
                isinstance(content, str)
                and bool(content.strip())
                and len(content.encode("utf-8")) <= 262_144
            )
        )
    ):
        context["capability_registry"] = {
            "person_id": person_id,
            "workspace_id": workspace_id,
            "generation": generation,
            "catalog_hash": catalog_hash,
            "availability": availability,
            "content": content if availability == "available" else None,
        }

    if not page_enabled:
        return context

    summary = "; ".join(
        str(context[key]) for key in ("activity_module", "desktop_windows") if context.get(key)
    )
    if summary:
        context["activity_summary"] = summary
    return {key: value for key, value in context.items() if value}


def _bounded_context_text(value: object, limit: int) -> str:
    if not isinstance(value, str):
        return ""
    normalized = " ".join(value.split())
    if not normalized or len(normalized.encode("utf-8")) > limit:
        return ""
    return normalized


def _emit_response_item(
    responder: SidecarResponder,
    item: dict[str, Any],
    *,
    artifact_manager: Any | None = None,
    meme_library: Any | None = None,
    data_chart_service: Any | None = None,
    run_id: str | None = None,
    delivered_replay: bool = False,
) -> dict[str, Any] | None:
    kind = item.get("kind")
    if kind == "text":
        payload = {"kind": "text", "text": str(item["text"])}
        responder.event("delta", payload)
        return payload
    elif kind == "status":
        payload = {
            "kind": "status",
            "text": str(item["text"]),
            "status": item["status"],
            "phase": item.get("phase", "status"),
            "tool_name": item.get("tool_name"),
            "tool_call_id": item.get("tool_call_id"),
        }
        responder.event("status", payload)
        return payload
    elif kind == "attachment" and isinstance(item.get("attachment"), dict):
        value = item["attachment"]
        metadata = value.get("metadata", {})
        if metadata.get("_native_generated_chart_v1") is not None:
            if data_chart_service is None:
                raise ValueError("beichen.data_chart.source_owner_unavailable")
            frozen = AttachmentReference.model_validate(value)
            data_chart_service.outgoing_path(frozen)
            attachment = frozen.model_dump(mode="json")
        elif meme_library is not None and isinstance(metadata.get("meme"), dict):
            frozen = AttachmentReference.model_validate(value)
            # Library snapshots are not model artifacts. Keep their exact
            # owner/path and let the existing Rust archive import the bytes.
            meme_library.outgoing_path(frozen)
            attachment = frozen.model_dump(mode="json")
        elif delivered_replay and "meme" not in metadata and "_native_generated_chart_v1" not in metadata:
            # An acknowledged outbox item can recall an existing desktop handle, not its old source.
            payload = {"kind": "native_attachment_replay", "attachment_id": value["attachment_id"]}
            responder.event("delta", payload)
            return payload
        else:
            attachment = _materialize_response_attachment(
                value,
                artifact_manager=artifact_manager,
            )
        payload = {"kind": "attachment", "attachment": attachment}
        responder.event("delta", payload)
        return payload
    elif kind in {"input_request", "confirmation_request"}:
        expires_at_unix_ms = _interaction_expiry_unix_ms(item.get("expires_at"))
        payload = {
            "kind": kind,
            "run_id": str(run_id or ""),
            "interaction_id": str(item.get("interaction_id") or ""),
            "prompt": str(item.get("prompt") or ""),
            "subject": item.get("subject"),
            "expected_format": item.get("expected_format"),
            **({"options": item["options"]} if kind == "input_request" and item.get("options") else {}),
            "expires_at_unix_ms": expires_at_unix_ms,
            "metadata": item.get("metadata") or {},
        }
        responder.event("status", payload)
        return payload
    elif kind == "error":
        responder.event(
            "status",
            {"kind": "error", "code": str(item.get("code") or "beichen.error")},
        )
        return {"kind": "error", "code": str(item.get("code") or "beichen.error")}
    return None


def _interaction_expiry_unix_ms(value: Any) -> int | None:
    if value is None:
        return None
    if isinstance(value, datetime):
        parsed = value
    elif isinstance(value, str):
        try:
            parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        except ValueError as exc:
            raise ValueError("beichen.interaction_payload_invalid") from exc
    else:
        raise ValueError("beichen.interaction_payload_invalid")
    if parsed.tzinfo is None:
        raise ValueError("beichen.interaction_payload_invalid")
    expires_at_unix_ms = int(parsed.timestamp() * 1000)
    if expires_at_unix_ms <= 0:
        raise ValueError("beichen.interaction_payload_invalid")
    return expires_at_unix_ms


def _emit_ai_avatar_output(
    responder: SidecarResponder,
    segments: tuple[AiAvatarOutputSegment, ...],
    assistant_text: list[str],
    assistant_blocks: list[dict[str, Any]],
) -> None:
    for segment in segments:
        if segment.kind == "text":
            payload = {"kind": "text", "text": segment.value}
            responder.event("delta", payload)
            _append_conversation_history_text(segment.value, assistant_text, assistant_blocks)
        elif segment.kind == "action":
            responder.event(
                "status",
                {
                    "kind": "ai_avatar_action",
                    "text": segment.value,
                },
            )


def _append_conversation_history_text(
    text: str,
    assistant_text: list[str],
    assistant_blocks: list[dict[str, Any]],
) -> None:
    assistant_text.append(text)
    if assistant_blocks and assistant_blocks[-1].get("kind") == "text":
        assistant_blocks[-1]["text"] += text
    else:
        assistant_blocks.append({"kind": "text", "text": text})


def _emit_tool_progress(
    application: BeichenApplication,
    run_id: str,
    responder: SidecarResponder,
    seen: set[str],
    *,
    cot_scope: dict[str, Any] | None = None,
) -> list[dict[str, Any]]:
    emitted: list[dict[str, Any]] = []
    cot_enabled = cot_debug_enabled(application) if cot_scope is not None else False
    if cot_scope is not None:
        config_key = f"cot-config:{cot_enabled}"
        if config_key not in seen:
            had_config = any(item.startswith("cot-config:") for item in seen)
            seen.difference_update(item for item in tuple(seen) if item.startswith("cot-"))
            seen.add(config_key)
            cot_scope["_cot_bytes"] = 0
            if cot_enabled or had_config:
                responder.event("status", {"kind": "conversation_debug", "cot_enabled": cot_enabled})
    records = application.xingshi_graph.trace_for_run(run_id, limit=100)
    reasoning_by_invocation = {}
    if cot_enabled and cot_scope is not None:
        try:
            record = application.runtime.get_run_record(run_id)
            source = _conversation_debug_source(
                application, record, query=cot_scope, request_id=cot_scope["request_id"],
            )
            candidates = (
                _conversation_reasoning_for_source(records, record, source)
                if source is not None else []
            )
            for candidate in candidates:
                item = candidate.progress
                reasoning_by_invocation[item["reasoning"]["invocation_id"]] = item
        except Exception:
            # Keep the normal progress path independent of supplemental debug reads.
            pass
    for record in reversed(records):
        if record.category.value == "model_output" and cot_scope is not None:
            item = reasoning_by_invocation.get(record.invocation_id)
            key = f"cot-{item['item_id']}" if item is not None else ""
            if item is not None and key not in seen:
                size = len(json.dumps(item, ensure_ascii=False).encode("utf-8"))
                used = cot_scope.get("_cot_bytes", 0)
                if used + size <= COT_MESSAGE_MAX_BYTES:
                    cot_scope["_cot_bytes"] = used + size
                    seen.add(key)
                    responder.event("status", {
                        "kind": "status", "phase": "thinking", "status": "success",
                        "item_id": item["item_id"], "text": item["label"],
                        "reasoning": item["reasoning"],
                    })
        if record.trace_record_id in seen:
            continue
        if (
            record.category.value == "runtime_event"
            and record.name == "agent.context_budget"
        ):
            seen.add(record.trace_record_id)
            payload = record.payload if isinstance(record.payload, dict) else {}
            count = _non_negative_int(payload.get("tool_call_count"))
            limit = _non_negative_int(payload.get("tool_call_limit"))
            remaining = _non_negative_int(payload.get("remaining_input_tokens"))
            if count is None or remaining is None:
                continue
            tool_usage = f"{count} / {limit}" if limit is not None else str(count)
            progress = {
                "kind": "status",
                "phase": "budget",
                "status": "notice",
                "item_id": "agent-budget",
                "text": (f"本次运行工具调用 {tool_usage}，当前请求上下文估算余量 {remaining:,} tokens"),
            }
            responder.event("status", progress)
            emitted.append(progress)
            continue
        if record.category.value not in {"tool_call", "tool_result"}:
            continue
        seen.add(record.trace_record_id)
        payload = record.payload if isinstance(record.payload, dict) else {}
        tool_name = payload.get("llm_name")
        tool_call_id = record.tool_call_id
        if not isinstance(tool_name, str) or not tool_name or tool_call_id is None:
            continue
        is_result = record.category.value == "tool_result"
        raw_status = payload.get("status")
        succeeded = raw_status == "succeeded"
        tool_arguments = payload.get("arguments")
        progress = {
            "kind": "status",
            "phase": "tool_result" if is_result else "tool_call",
            "status": (
                "success"
                if is_result and succeeded
                else "warning"
                if is_result
                else "progress"
            ),
            "text": (_tool_result_status_text(tool_name, payload)
                     if is_result else f"正在调用工具：{tool_name}"),
            "tool_name": tool_name,
            "tool_call_id": str(tool_call_id),
        }
        if not is_result and isinstance(tool_arguments, dict):
            subagent_task = _workbench_subagent_task(tool_name, tool_arguments)
            if subagent_task:
                progress["subagent_task"] = subagent_task
        responder.event("status", progress)
        emitted.append(progress)
    return emitted


def _tool_result_status_text(tool_name: str, payload: dict[str, Any]) -> str:
    labels = {
        "succeeded": "工具已完成", "failed": "工具未完成", "denied": "工具调用被拒绝",
        "confirmation_required": "工具等待确认", "timed_out": "工具等待超时",
        "cancelled": "工具已取消", "skipped": "工具未执行", "uncertain": "工具结果待核实",
    }
    status = payload.get("status")
    status = status if isinstance(status, str) else ""
    text = f"{labels.get(status, '工具状态未知')}：{tool_name}"
    if status == "succeeded":
        return text
    facts = filter_failure_metadata(payload)
    details = [str(facts[key]) for key in ("failure_stage", "failure_reason", "archive_reason")
               if key in facts]
    code = payload.get("error_code")
    if isinstance(code, str) and code in PUBLIC_METADATA_VALUES["error_code"]:
        details.insert(0, code)
    return text + ("（" + "；".join(details) + "）" if details else "")


def _non_negative_int(value: object) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        return None
    return value


def _append_progress_block(
    blocks: list[dict[str, Any]],
    progress: dict[str, Any],
) -> dict[str, Any]:
    item_id = str(progress.get("item_id") or "")
    for block in reversed(blocks):
        if (
            block.get("kind") == "progress"
            and str(block.get("progress", {}).get("item_id") or "") == item_id
        ):
            previous = block["progress"]
            # A result replaces the call's state, not its proven dispatch metadata.
            if (
                item_id
                and progress.get("kind") == "tool_result"
                and previous.get("kind") in {"tool_call", "tool_result"}
                and previous.get("detail")
                and previous.get("detail") == progress.get("detail")
                and not progress.get("subagent_task")
                and previous.get("subagent_task")
            ):
                progress = {**progress, "subagent_task": previous["subagent_task"]}
            block["progress"] = progress
            return progress
    blocks.append({"kind": "progress", "progress": progress})
    return progress


def _workbench_subagent_task(
    tool_name: str,
    arguments: dict[str, Any],
) -> str | None:
    if tool_name == "yichen_invoke_tool" and isinstance(arguments.get("call"), dict):
        call = arguments["call"]
        if call.get("tool_id") != "yichen.workbench.task_submit" or not isinstance(
            call.get("arguments"), dict
        ):
            return None
        nested = call["arguments"]
        goal = nested.get("goal")
        return goal.strip()[:4096] if isinstance(goal, str) and goal.strip() else None
    if tool_name in WORKBENCH_TASK_TOOL_NAMES:
        goal = arguments.get("goal")
        if isinstance(goal, str) and goal.strip():
            return goal.strip()[:4096]
        return None
    return None


def _materialize_response_attachment(
    value: dict[str, Any],
    *,
    artifact_manager: Any | None,
) -> dict[str, Any]:
    if artifact_manager is None:
        return value
    attachment = AttachmentReference.model_validate(value)
    media = DefaultAttachmentMaterializer().materialize(attachment)
    safe_sources = [
        source
        for source in media.sources
        if source.kind
        in {
            MediaSourceType.LOCAL_PATH,
            MediaSourceType.BASE64,
            MediaSourceType.URL,
        }
    ]
    if not safe_sources:
        raise ValueError("beichen.attachment_source_unsupported")
    materialized = artifact_manager.materialize(
        media.model_copy(update={"sources": safe_sources}),
        ArtifactPolicy.DOWNLOAD,
    )
    source = artifact_manager.choose_source(
        materialized,
        {MediaSourceType.LOCAL_PATH},
    )
    path = artifact_manager.validate_local_path(source.value)
    if path.stat().st_size > MAX_CONVERSATION_ATTACHMENT_BYTES:
        raise ValueError("beichen.attachment_too_large")
    local = AttachmentLocator(
        kind=AttachmentLocatorKind.LOCAL_PATH,
        value=str(path),
        temporary=True,
        metadata={"source_attachment_id": attachment.attachment_id},
    )
    return attachment.model_copy(
        update={
            "size_bytes": path.stat().st_size,
            "locators": [local],
        }
    ).model_dump(mode="json")


def _valid_identifier(value: object) -> bool:
    return (
        isinstance(value, str)
        and 1 <= len(value) <= 128
        and value.isascii()
        and not any(character.isspace() for character in value)
    )


def _valid_attachment_id(value: object) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 36
        and value.startswith("att_")
        and all(character in "0123456789abcdef" for character in value[4:])
    )
