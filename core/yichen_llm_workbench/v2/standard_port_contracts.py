from __future__ import annotations

import json
import re
from enum import StrEnum
from typing import Literal, TypeAlias

from pydantic import Field, JsonValue, field_validator, model_serializer, model_validator

from .budget import BudgetLimitVector, BudgetMode
from .config import (
    ChildModelSelectionPolicy,
    MAX_CONTEXT_WINDOW_TOKENS,
    MIN_CONTEXT_WINDOW_TOKENS,
    RoleModelDefaults,
    SettingEffectCategory,
)
from .contracts import (
    AcceptanceContract,
    AgentLogicalState,
    AgentSessionState,
    AssetBinding,
    BudgetVector,
    ChildDeliveryState,
    ChildResourceState,
    ChildWorkDisposition,
    CleanupContinuationState,
    ErrorEnvelope,
    MAX_TASK_BINDINGS,
    OwnerRef,
    ParentReviewDisposition,
    RequiredTrue,
    TaskFileBinding,
    TaskCancelDisposition,
    TaskLifecycleState,
    TaskLookupDisposition,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskPhase,
    TaskSubmitDisposition,
    TerminalDisposition,
    WorkbenchV2Contract,
    canonical_json_bytes,
    validate_delivery_text,
)
from .identity_contracts import DisplayLanguage, REFERENCE_PATTERN, SHA256_PATTERN
from .management_catalog import (
    ManagedCatalogApplyReceipt,
    ManagedCatalogMutation,
    ManagedCatalogSnapshot,
)
from .managed_runtime import ManagedRuntimeSnapshot
from .measurements import RemainingBudgetVector
from .model_options import PublicModelOptionCatalog
from .name_catalog import NameCatalogStatus
from .terminal_reports import TerminalReport, TerminalReportAckDisposition
from .standard_task_binding import StandardTaskProducerBinding
from .remote_component_task_provenance import RemoteComponentTaskProvenance


STANDARD_PORT_SCHEMA_VERSION: Literal["2.0"] = "2.0"
PUBLIC_TASK_REF_PATTERN = r"^task:[0-9a-f]{64}$"
PUBLIC_TERMINAL_REPORT_REF_PATTERN = r"^terminal-report:[0-9a-f]{64}$"
PUBLIC_ARTIFACT_REF_PATTERN = r"^artifact:[0-9a-f]{64}$"
PUBLIC_PROVENANCE_REF_PATTERN = r"^provenance:[0-9a-f]{64}$"
PUBLIC_CURSOR_PATTERN = r"^cursor:[0-9a-f]{64}:[0-9a-f]{64}$"
MAX_PUBLIC_RESULT_REFS = 256
MAX_CONTROL_MONITOR_ITEMS = 32

CONTROL_CATALOG_READ_AUTHORITY = "workbench.control.catalog.read"
CONTROL_SETTINGS_READ_AUTHORITY = "workbench.control.settings.read"
CONTROL_MODEL_OPTIONS_READ_AUTHORITY = "workbench.control.model-options.read"
CONTROL_SETTINGS_WRITE_AUTHORITY = "workbench.control.settings.write"
CONTROL_TASK_CANCEL_AUTHORITY = "workbench.control.task.cancel"
CONTROL_TASK_FUSE_AUTHORITY = "workbench.control.task.fuse"
CONTROL_DIAGNOSTICS_AUTHORITY = "workbench.control.diagnostics.read"
CONTROL_TASK_OBSERVATION_READ_AUTHORITY = "workbench.control.task-observation.read"
CONTROL_MANAGED_CATALOG_READ_AUTHORITY = "workbench.control.managed-catalog.read"
CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY = "workbench.control.managed-catalog.write"


def _validate_visible_text(value: str, *, field_name: str) -> str:
    if value != value.strip() or not value:
        raise ValueError(f"{field_name} must be non-blank and trimmed")
    if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value):
        raise ValueError(f"{field_name} contains control characters")
    return value


class StandardPortError(WorkbenchV2Contract):
    code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    message: str = Field(min_length=1, max_length=2_048)
    retryable: bool

    @field_validator("message")
    @classmethod
    def validate_message(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="message")

    @classmethod
    def from_internal(cls, error: ErrorEnvelope) -> "StandardPortError":
        public_errors = {
            "agent_name_pool_exhausted": (
                "agent_name_pool_exhausted",
                "No MainAgent display name is currently available.",
            ),
        }
        code, message = public_errors.get(
            error.code,
            (
                "task_operation_failed",
                "The Workbench could not complete the requested operation.",
            ),
        )
        return cls(
            code=code,
            message=message,
            retryable=error.retryable,
        )


class StandardPortFailure(RuntimeError):
    def __init__(self, error: StandardPortError) -> None:
        self.error = error
        super().__init__(error.message)


class StandardPortProtocolError(StandardPortFailure):
    pass


class StandardPortAuthorizationError(StandardPortFailure):
    pass


class StandardTaskCallerGrant(WorkbenchV2Contract):
    """Frozen management grant; authority exists only through registry evidence."""

    context_kind: Literal["standard_task_caller_grant"] = "standard_task_caller_grant"
    origin: TaskOriginEnvelope
    allowed_task_port_refs: tuple[str, ...] = Field(min_length=1, max_length=512)
    producer_binding: StandardTaskProducerBinding | None = None
    remote_provenance: RemoteComponentTaskProvenance | None = None

    @field_validator("allowed_task_port_refs")
    @classmethod
    def validate_port_refs(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if len(value) != len(set(value)):
            raise ValueError("allowed task-port refs must be unique")
        if any(re.fullmatch(REFERENCE_PATTERN, item) is None for item in value):
            raise ValueError("allowed task-port refs contain an invalid reference")
        return tuple(sorted(value))

    @model_validator(mode="after")
    def validate_remote_provenance(self):
        if self.remote_provenance is not None and (
            self.producer_binding is None
            or self.remote_provenance.component_id != self.producer_binding.component_id
            or self.remote_provenance.originating_instance_id != self.producer_binding.instance_id
        ):
            raise ValueError("remote provenance differs from its original producer")
        return self


class ControlDisclosureClass(StrEnum):
    WORKBENCH_OWNER = "workbench-owner"
    BEICHEN_FULL_CONTROL = "beichen-full-control"


class ControlTaskScope(StrEnum):
    OWNER = "owner"
    WORKBENCH_MANAGEMENT = "workbench-management"


class StandardControlCallerGrant(WorkbenchV2Contract):
    """Frozen control grant; authority exists only through registry evidence."""

    context_kind: Literal["standard_control_caller_grant"] = (
        "standard_control_caller_grant"
    )
    owner: OwnerRef
    caller_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    authentication_context_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    authenticated: RequiredTrue
    disclosure_class: ControlDisclosureClass
    task_scope: ControlTaskScope
    authority_refs: tuple[str, ...] = Field(min_length=1, max_length=64)

    @field_validator("authority_refs")
    @classmethod
    def validate_authorities(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if len(value) != len(set(value)):
            raise ValueError("control authority refs must be unique")
        if any(re.fullmatch(REFERENCE_PATTERN, item) is None for item in value):
            raise ValueError("control authority refs contain an invalid reference")
        return tuple(sorted(value))


class StandardTaskSubmitRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.submit"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    external_task_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    goal: str = Field(min_length=1, max_length=65_536)
    acceptance_contract: AcceptanceContract
    context: dict[str, JsonValue] = Field(default_factory=dict)
    task_files: tuple[TaskFileBinding, ...] = Field(
        default=(),
        max_length=MAX_TASK_BINDINGS,
    )
    asset_bindings: tuple[AssetBinding, ...] = Field(
        default=(),
        max_length=MAX_TASK_BINDINGS,
    )
    business_input: dict[str, JsonValue] = Field(default_factory=dict)

    @field_validator("caller_idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        if any(ord(character) < 33 or ord(character) > 126 for character in value):
            raise ValueError("caller idempotency key must contain visible ASCII")
        return value

    @field_validator("goal")
    @classmethod
    def validate_goal(cls, value: str) -> str:
        return validate_delivery_text(value, field_name="goal")

    @field_validator("context", "business_input", mode="before")
    @classmethod
    def copy_finite_json_object(cls, value: object, info) -> object:
        try:
            copied = json.loads(canonical_json_bytes(value))
        except (TypeError, ValueError) as error:
            raise ValueError(f"{info.field_name} must be a finite JSON object") from error
        if not isinstance(copied, dict):
            raise ValueError(f"{info.field_name} must be a JSON object")
        return copied



class StandardTaskGetRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.get"]
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)


class StandardTaskListRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.list"]
    lifecycle_states: tuple[TaskLifecycleState, ...] = Field(default=(), max_length=6)
    terminal_dispositions: tuple[TerminalDisposition, ...] = Field(
        default=(),
        max_length=4,
    )
    limit: int = Field(default=50, ge=1, le=200)
    cursor: str | None = Field(default=None, pattern=PUBLIC_CURSOR_PATTERN)

    @model_validator(mode="after")
    def validate_filters(self) -> "StandardTaskListRequest":
        if len(self.lifecycle_states) != len(set(self.lifecycle_states)):
            raise ValueError("lifecycle state filters must be unique")
        if len(self.terminal_dispositions) != len(set(self.terminal_dispositions)):
            raise ValueError("terminal disposition filters must be unique")
        return self


class StandardControlTaskObservationListRequest(WorkbenchV2Contract):
    """Read-only, management-scoped Task list for the desktop observer."""

    schema_version: Literal["2.0"]
    operation: Literal["llm.control.observation.task.list"]
    lifecycle_states: tuple[TaskLifecycleState, ...] = Field(default=(), max_length=6)
    terminal_dispositions: tuple[TerminalDisposition, ...] = Field(
        default=(),
        max_length=4,
    )
    limit: int = Field(default=50, ge=1, le=200)
    cursor: str | None = Field(default=None, pattern=PUBLIC_CURSOR_PATTERN)

    @model_validator(mode="after")
    def validate_filters(self) -> "StandardControlTaskObservationListRequest":
        if len(self.lifecycle_states) != len(set(self.lifecycle_states)):
            raise ValueError("lifecycle state filters must be unique")
        if len(self.terminal_dispositions) != len(set(self.terminal_dispositions)):
            raise ValueError("terminal disposition filters must be unique")
        return self


class StandardControlTaskObservationGetRequest(WorkbenchV2Contract):
    """Read one management-scoped Task without a caller-supplied identity."""

    schema_version: Literal["2.0"]
    operation: Literal["llm.control.observation.task.get"]
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)


class StandardControlTaskTranscriptRequest(WorkbenchV2Contract):
    """Read one safe, task-bound agent transcript page."""

    schema_version: Literal["2.0"]
    operation: Literal["llm.control.observation.task.transcript"]
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    cursor: str | None = Field(default=None, pattern=PUBLIC_CURSOR_PATTERN)
    limit: int = Field(default=50, ge=1, le=100)


class StandardTaskCancelRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.cancel"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    reason: str = Field(min_length=1, max_length=2_048)

    @field_validator("caller_idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        if any(ord(character) < 33 or ord(character) > 126 for character in value):
            raise ValueError("caller idempotency key must contain visible ASCII")
        return value

    @field_validator("reason")
    @classmethod
    def validate_reason(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="reason")


class StandardTaskTerminalReportPullRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.terminal-report.pull"]
    execution_ref: str | None = Field(
        default=None,
        pattern=PUBLIC_TASK_REF_PATTERN,
    )
    limit: int = Field(default=50, ge=1, le=50)


class StandardTaskTerminalReportAckRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.task.terminal-report.ack"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    report_ref: str = Field(pattern=PUBLIC_TERMINAL_REPORT_REF_PATTERN)
    disposition: TerminalReportAckDisposition
    reason: str | None = Field(default=None, max_length=4_096)

    @field_validator("caller_idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        if any(ord(character) < 33 or ord(character) > 126 for character in value):
            raise ValueError("caller idempotency key must contain visible ASCII")
        return value

    @field_validator("reason")
    @classmethod
    def validate_reason(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _validate_visible_text(value, field_name="reason")

    @model_validator(mode="after")
    def validate_acknowledgement(self) -> "StandardTaskTerminalReportAckRequest":
        if self.disposition is TerminalReportAckDisposition.ACCEPTED:
            if self.reason is not None:
                raise ValueError("accepted terminal report acknowledgement cannot carry a reason")
        elif self.reason is None:
            raise ValueError("dropped terminal report acknowledgement requires a reason")
        return self


StandardTaskRequest: TypeAlias = (
    StandardTaskSubmitRequest
    | StandardTaskGetRequest
    | StandardTaskListRequest
    | StandardTaskCancelRequest
    | StandardTaskTerminalReportPullRequest
    | StandardTaskTerminalReportAckRequest
)


class StandardTaskDisplaySnapshot(WorkbenchV2Contract):
    display_locale: DisplayLanguage
    display_name: str = Field(min_length=1, max_length=160)
    display_title: str = Field(min_length=1, max_length=768)

    @field_validator("display_name", "display_title")
    @classmethod
    def validate_display_text(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)


class StandardArtifactProjection(WorkbenchV2Contract):
    artifact_ref: str = Field(pattern=PUBLIC_ARTIFACT_REF_PATTERN)
    sha256: str = Field(pattern=SHA256_PATTERN)
    media_type: str = Field(min_length=3, max_length=160)
    size_bytes: int = Field(ge=0)


class StandardProvenanceProjection(WorkbenchV2Contract):
    provenance_ref: str = Field(pattern=PUBLIC_PROVENANCE_REF_PATTERN)
    source_kind: str = Field(min_length=1, max_length=64, pattern=REFERENCE_PATTERN)
    content_sha256: str = Field(pattern=SHA256_PATTERN)
    acquired_at_unix_ms: int = Field(ge=0)


class StandardTerminalErrorProjection(WorkbenchV2Contract):
    code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sanitized_summary: str = Field(min_length=1, max_length=2_048)
    retryable: bool

    @field_validator("sanitized_summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="sanitized_summary")


class StandardTaskSummary(WorkbenchV2Contract):
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    task_port_ref: str = Field(pattern=REFERENCE_PATTERN)
    lifecycle_state: TaskLifecycleState
    phase: TaskPhase | None
    terminal_disposition: TerminalDisposition | None
    display: StandardTaskDisplaySnapshot
    created_at_unix_ms: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)
    finalized_at_unix_ms: int | None = Field(default=None, ge=0)
    artifacts: tuple[StandardArtifactProjection, ...] = Field(
        default=(),
        max_length=MAX_PUBLIC_RESULT_REFS,
    )
    artifact_count: int = Field(default=0, ge=0)
    artifacts_truncated: bool = False
    provenance: tuple[StandardProvenanceProjection, ...] = Field(
        default=(),
        max_length=MAX_PUBLIC_RESULT_REFS,
    )
    provenance_count: int = Field(default=0, ge=0)
    provenance_truncated: bool = False
    errors: tuple[StandardTerminalErrorProjection, ...] = Field(
        default=(),
        max_length=MAX_PUBLIC_RESULT_REFS,
    )
    error_count: int = Field(default=0, ge=0)
    errors_truncated: bool = False

    @model_validator(mode="after")
    def validate_state(self) -> "StandardTaskSummary":
        terminal = self.lifecycle_state is TaskLifecycleState.TERMINAL
        if terminal:
            if (
                self.phase is not None
                or self.terminal_disposition is None
                or self.finalized_at_unix_ms is None
            ):
                raise ValueError("terminal public task requires final-only state")
        elif (
            self.phase is None
            or self.terminal_disposition is not None
            or self.finalized_at_unix_ms is not None
        ):
            raise ValueError("active public task cannot carry terminal state")
        for items, total, truncated, label in (
            (self.artifacts, self.artifact_count, self.artifacts_truncated, "artifacts"),
            (self.provenance, self.provenance_count, self.provenance_truncated, "provenance"),
            (self.errors, self.error_count, self.errors_truncated, "errors"),
        ):
            if total < len(items) or truncated != (total > len(items)):
                raise ValueError(f"public {label} truncation metadata is invalid")
        if self.updated_at_unix_ms < self.created_at_unix_ms:
            raise ValueError("public task update cannot precede creation")
        if (
            self.finalized_at_unix_ms is not None
            and self.finalized_at_unix_ms < self.created_at_unix_ms
        ):
            raise ValueError("public task finalization cannot precede creation")
        return self


class StandardObservedTaskSummary(StandardTaskSummary):
    """A public Task summary plus only its origin family for management views."""

    origin_kind: TaskOriginKind


class StandardTaskSubmitResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.task.submit.result"] = "llm.task.submit.result"
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    task_port_ref: str = Field(pattern=REFERENCE_PATTERN)
    disposition: TaskSubmitDisposition
    admitted: bool
    retryable: bool
    retry_after_unix_ms: int | None = Field(default=None, ge=0)
    execution_ref: str | None = Field(default=None, pattern=PUBLIC_TASK_REF_PATTERN)
    lifecycle_state: TaskLifecycleState | None
    display: StandardTaskDisplaySnapshot | None
    error: StandardPortError | None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardTaskSubmitResponse":
        if self.disposition is TaskSubmitDisposition.ADMITTED:
            if (
                not self.admitted
                or self.retryable
                or self.retry_after_unix_ms is not None
                or self.execution_ref is None
                or self.lifecycle_state is not TaskLifecycleState.QUEUED
                or self.display is None
                or self.error is not None
            ):
                raise ValueError("admitted public submit result is incomplete")
        elif (
            self.admitted
            or not self.retryable
            or self.retry_after_unix_ms is None
            or self.execution_ref is not None
            or self.lifecycle_state is not None
            or self.display is not None
            or self.error is None
        ):
            raise ValueError("unadmitted public submit result carries task state")
        return self


class StandardTaskGetResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.task.get.result"] = "llm.task.get.result"
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    disposition: TaskLookupDisposition
    task: StandardTaskSummary | None
    error: StandardPortError | None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardTaskGetResponse":
        if self.disposition is TaskLookupDisposition.NOT_FOUND:
            if self.task is not None or self.error is None:
                raise ValueError("not-found public lookup requires only an error")
        elif self.task is None or self.error is not None:
            raise ValueError("found public lookup requires only its task projection")
        return self


class StandardTaskListResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.task.list.result"] = "llm.task.list.result"
    tasks: tuple[StandardTaskSummary, ...] = Field(max_length=200)
    next_cursor: str | None = Field(default=None, pattern=PUBLIC_CURSOR_PATTERN)

    @model_validator(mode="after")
    def validate_results(self) -> "StandardTaskListResponse":
        refs = [item.execution_ref for item in self.tasks]
        if len(refs) != len(set(refs)):
            raise ValueError("public task list cannot contain duplicate executions")
        return self


class StandardTaskCancelResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.task.cancel.result"] = "llm.task.cancel.result"
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    disposition: TaskCancelDisposition
    lifecycle_state: TaskLifecycleState | None
    error: StandardPortError | None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardTaskCancelResponse":
        if self.disposition is TaskCancelDisposition.NOT_FOUND:
            if self.lifecycle_state is not None or self.error is None:
                raise ValueError("not-found public cancellation requires only an error")
        elif self.lifecycle_state is None or self.error is not None:
            raise ValueError("public cancellation state is incomplete")
        return self


class StandardTaskTerminalReportPullResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.task.terminal-report.pull.result"] = (
        "llm.task.terminal-report.pull.result"
    )
    reports: tuple[TerminalReport, ...] = Field(max_length=50)

    @model_validator(mode="after")
    def validate_reports(self) -> "StandardTaskTerminalReportPullResponse":
        report_refs = [item.report_ref for item in self.reports]
        if len(report_refs) != len(set(report_refs)):
            raise ValueError("terminal report pull cannot contain duplicate reports")
        if tuple(
            sorted(
                self.reports,
                key=lambda item: (item.finalized_at_unix_ms, item.report_ref),
            )
        ) != self.reports:
            raise ValueError("terminal report pull must use stable finalization order")
        return self


class StandardTaskTerminalReportAckResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.task.terminal-report.ack.result"] = (
        "llm.task.terminal-report.ack.result"
    )
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    report_ref: str = Field(pattern=PUBLIC_TERMINAL_REPORT_REF_PATTERN)
    disposition: TerminalReportAckDisposition
    acknowledged: bool
    acknowledged_at_unix_ms: int | None = Field(default=None, ge=0)
    error: StandardPortError | None

    @model_validator(mode="after")
    def validate_acknowledgement(
        self,
    ) -> "StandardTaskTerminalReportAckResponse":
        if self.acknowledged:
            if self.acknowledged_at_unix_ms is None or self.error is not None:
                raise ValueError("acknowledged terminal report response is incomplete")
        elif self.acknowledged_at_unix_ms is not None or self.error is None:
            raise ValueError("unacknowledged terminal report response requires an error")
        return self


StandardTaskResponse: TypeAlias = (
    StandardTaskSubmitResponse
    | StandardTaskGetResponse
    | StandardTaskListResponse
    | StandardTaskCancelResponse
    | StandardTaskTerminalReportPullResponse
    | StandardTaskTerminalReportAckResponse
)


class ControlCommandMode(StrEnum):
    READ = "read"
    MUTATE = "mutate"


class ControlRiskClass(StrEnum):
    LOW = "low"
    MODERATE = "moderate"
    HIGH = "high"
    EMERGENCY = "emergency"


class ControlEffectBoundary(StrEnum):
    NONE = "none"
    NEXT_TASK = SettingEffectCategory.NEXT_TASK.value
    NEXT_ACQUISITION = SettingEffectCategory.NEXT_ACQUISITION.value
    NEXT_CALL = SettingEffectCategory.NEXT_CALL.value
    IMMEDIATE_REVOKE = SettingEffectCategory.IMMEDIATE_REVOKE.value
    PROJECTION_ONLY = SettingEffectCategory.PROJECTION_ONLY.value
    ZERO_ACTIVE_REBUILD = "zero-active-rebuild"


class ControlCommandDescriptor(WorkbenchV2Contract):
    command_ref: str = Field(pattern=REFERENCE_PATTERN)
    command_version: str = Field(min_length=1, max_length=32)
    mode: ControlCommandMode
    risk: ControlRiskClass
    required_authority_ref: str = Field(pattern=REFERENCE_PATTERN)
    request_schema_ref: str = Field(pattern=REFERENCE_PATTERN)
    response_schema_ref: str = Field(pattern=REFERENCE_PATTERN)
    beichen_disclosure_eligible: bool
    writable_scope: tuple[str, ...] = Field(default=(), max_length=64)
    expected_settings_revision_required: bool
    effect_boundaries: tuple[ControlEffectBoundary, ...] = Field(min_length=1, max_length=6)
    available: bool

    @model_validator(mode="after")
    def validate_descriptor(self) -> "ControlCommandDescriptor":
        if len(self.effect_boundaries) != len(set(self.effect_boundaries)):
            raise ValueError("control effect boundaries must be unique")
        if self.mode is ControlCommandMode.READ and self.effect_boundaries != (
            ControlEffectBoundary.NONE,
        ):
            raise ValueError("read-only control command must have no effect boundary")
        if self.mode is ControlCommandMode.MUTATE and ControlEffectBoundary.NONE in self.effect_boundaries:
            raise ValueError("mutating control command cannot declare a no-effect boundary")
        if self.mode is ControlCommandMode.READ and self.writable_scope:
            raise ValueError("read-only control command cannot declare writable scope")
        return self


class StandardControlCatalogRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.catalog"]


class StandardControlSnapshotRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.snapshot"]


class StandardControlSettingsPatch(WorkbenchV2Contract):
    default_main_model_ref: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    default_approval_model_ref: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    role_default_model_refs: RoleModelDefaults | None = None
    allowed_child_model_refs: tuple[str, ...] | None = Field(default=None, max_length=4_096)
    child_model_selection_policy: ChildModelSelectionPolicy | None = None
    default_reasoning_option_ref: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    active_main_slots: int | None = Field(default=None, ge=1)
    child_slots_per_main: int | None = Field(default=None, ge=0)
    compression_target_tokens: int | None = Field(
        default=None,
        ge=MIN_CONTEXT_WINDOW_TOKENS,
        le=MAX_CONTEXT_WINDOW_TOKENS,
    )
    agent_name_display_locale: DisplayLanguage | None = None

    @model_validator(mode="after")
    def validate_patch(self) -> "StandardControlSettingsPatch":
        if not self.model_fields_set:
            raise ValueError("control settings patch cannot be empty")
        non_nullable = set(type(self).model_fields) - {"default_main_model_ref", "default_approval_model_ref"}
        if any(
            field in self.model_fields_set and getattr(self, field) is None
            for field in non_nullable
        ):
            raise ValueError("control settings patch contains an explicit null")
        return self

    @model_serializer(mode="wrap")
    def _serialize_patch(self, handler):
        payload = handler(self)
        if "default_approval_model_ref" not in self.model_fields_set:
            # Preserve durable command identities created before this field.
            payload.pop("default_approval_model_ref", None)
        return payload


class StandardControlApplyRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.apply"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    expected_settings_revision: int = Field(ge=1)
    patch: StandardControlSettingsPatch

    @field_validator("caller_idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="caller_idempotency_key")


class StandardControlTaskCancelRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.task.cancel"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    reason: str = Field(min_length=1, max_length=2_048)

    @field_validator("caller_idempotency_key", "reason")
    @classmethod
    def validate_visible_fields(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)


class StandardControlTaskFuseRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.task.fuse"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    reason: str = Field(min_length=1, max_length=2_048)

    @field_validator("caller_idempotency_key", "reason")
    @classmethod
    def validate_visible_fields(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)


class ControlDiagnosticView(StrEnum):
    HEALTH = "health"
    TASK_STATE = "task-state"
    ERROR_SUMMARY = "error-summary"


class StandardControlDiagnosticsRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.diagnostics"]
    view: ControlDiagnosticView
    execution_ref: str | None = Field(default=None, pattern=PUBLIC_TASK_REF_PATTERN)
    limit: int = Field(default=50, ge=1, le=200)

    @model_validator(mode="after")
    def validate_view_target(self) -> "StandardControlDiagnosticsRequest":
        if self.view is ControlDiagnosticView.HEALTH and self.execution_ref is not None:
            raise ValueError("health diagnostics cannot target one Task")
        if self.view is ControlDiagnosticView.TASK_STATE and self.execution_ref is None:
            raise ValueError("task-state diagnostics require a Task reference")
        return self


class StandardControlDiagnosticsCaptureRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.diagnostics.capture"]
    action: Literal["arm-next-task", "arm-task"]
    execution_ref: str | None = Field(default=None, pattern=PUBLIC_TASK_REF_PATTERN)
    window_ms: int = Field(ge=1, le=1_800_000)
    profile_mode: Literal["timing", "first-party-stacks"] = "timing"

    @model_validator(mode="after")
    def validate_capture_target(self) -> "StandardControlDiagnosticsCaptureRequest":
        if (self.action == "arm-task") != (self.execution_ref is not None):
            raise ValueError("timing capture action and Task reference do not match")
        if self.profile_mode == "first-party-stacks" and self.window_ms > 900_000:
            raise ValueError("stack timing capture window exceeds its bounded range")
        return self


class StandardControlManagedCatalogGetRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.managed-catalog.get"]


class StandardControlManagedCatalogReconfigureRequest(WorkbenchV2Contract):
    schema_version: Literal["2.0"]
    operation: Literal["llm.control.managed-catalog.reconfigure"]
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    expected_catalog_revision: int = Field(ge=1)
    mutation: ManagedCatalogMutation

    @field_validator("caller_idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="caller_idempotency_key")


StandardControlRequest: TypeAlias = (
    StandardControlCatalogRequest
    | StandardControlSnapshotRequest
    | StandardControlApplyRequest
    | StandardControlTaskCancelRequest
    | StandardControlTaskFuseRequest
    | StandardControlDiagnosticsRequest
    | StandardControlDiagnosticsCaptureRequest
    | StandardControlTaskObservationListRequest
    | StandardControlTaskObservationGetRequest
    | StandardControlTaskTranscriptRequest
    | StandardControlManagedCatalogGetRequest
    | StandardControlManagedCatalogReconfigureRequest
)


class StandardControlSettingsProjection(WorkbenchV2Contract):
    settings_revision: int = Field(ge=1)
    active_main_slots: int = Field(ge=1)
    child_slots_per_main: int = Field(ge=0)
    compression_target_tokens: int = Field(
        ge=MIN_CONTEXT_WINDOW_TOKENS,
        le=MAX_CONTEXT_WINDOW_TOKENS,
    )
    agent_name_display_locale: DisplayLanguage


class StandardControlModelSettingsProjection(WorkbenchV2Contract):
    default_main_model_ref: str | None = Field(default=None, pattern=REFERENCE_PATTERN)
    default_approval_model_ref: str | None = Field(
        default=None, pattern=REFERENCE_PATTERN, exclude_if=lambda value: value is None,
    )
    role_default_model_refs: RoleModelDefaults
    allowed_child_model_refs: tuple[str, ...] = Field(max_length=4_096)
    child_model_selection_policy: ChildModelSelectionPolicy
    default_reasoning_option_ref: str = Field(pattern=REFERENCE_PATTERN)


class StandardNameCatalogHealthProjection(WorkbenchV2Contract):
    catalog_revision: str = Field(min_length=1, max_length=96)
    default_locale: DisplayLanguage
    available_main_names: int = Field(ge=0)
    available_child_names: int = Field(ge=0)
    status: NameCatalogStatus


class StandardControlCatalogResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.catalog.result"] = "llm.control.catalog.result"
    catalog_revision: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    commands: tuple[ControlCommandDescriptor, ...]


class StandardControlSnapshotResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.snapshot.result"] = "llm.control.snapshot.result"
    settings: StandardControlSettingsProjection
    model_settings: StandardControlModelSettingsProjection | None
    model_options: PublicModelOptionCatalog | None
    name_catalog: StandardNameCatalogHealthProjection


class StandardControlCommandReceiptProjection(WorkbenchV2Contract):
    command_id: str = Field(
        min_length=80,
        max_length=80,
        pattern=r"^control-command:[0-9a-f]{64}$",
    )
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    domain_receipt_ref: str = Field(
        min_length=80,
        max_length=80,
        pattern=r"^control-receipt:[0-9a-f]{64}$",
    )
    replayed: bool
    recorded_at_unix_ms: int | None = Field(default=None, ge=0)
    committed_sequence: int | None = Field(default=None, ge=1)
    resulting_generation: int | None = Field(default=None, ge=0)


class ControlSettingsApplyDisposition(StrEnum):
    APPLIED = "applied"
    NO_CHANGE = "no-change"
    REPLAYED = "replayed"
    REJECTED = "rejected"


class StandardControlSettingChangeProjection(WorkbenchV2Contract):
    field_name: str = Field(min_length=1, max_length=96, pattern=REFERENCE_PATTERN)
    effect_boundary: ControlEffectBoundary


class StandardControlApplyResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.apply.result"] = "llm.control.apply.result"
    disposition: ControlSettingsApplyDisposition
    expected_settings_revision: int = Field(ge=1)
    previous_settings_revision: int | None = Field(default=None, ge=1)
    settings_revision: int = Field(ge=1)
    changes: tuple[StandardControlSettingChangeProjection, ...] = Field(
        default=(), max_length=64
    )
    receipt: StandardControlCommandReceiptProjection | None = None
    error: StandardPortError | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlApplyResponse":
        rejected = self.disposition is ControlSettingsApplyDisposition.REJECTED
        if rejected:
            if self.receipt is not None or self.previous_settings_revision is not None:
                raise ValueError("rejected settings response cannot claim a receipt")
            if self.changes or self.error is None:
                raise ValueError("rejected settings response requires only an error")
        elif (
            self.receipt is None
            or self.previous_settings_revision is None
            or self.error is not None
        ):
            raise ValueError("successful settings response is incomplete")
        return self


class ControlTaskCancelDisposition(StrEnum):
    CANCELLING = TaskCancelDisposition.CANCELLING.value
    ALREADY_CANCELLING = TaskCancelDisposition.ALREADY_CANCELLING.value
    ALREADY_TERMINAL = TaskCancelDisposition.ALREADY_TERMINAL.value
    NOT_FOUND = TaskCancelDisposition.NOT_FOUND.value
    REJECTED = "rejected"


class StandardControlTaskCancelResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.task.cancel.result"] = (
        "llm.control.task.cancel.result"
    )
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    disposition: ControlTaskCancelDisposition
    lifecycle_state: TaskLifecycleState | None = None
    receipt: StandardControlCommandReceiptProjection | None = None
    error: StandardPortError | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlTaskCancelResponse":
        if self.disposition in {
            ControlTaskCancelDisposition.NOT_FOUND,
            ControlTaskCancelDisposition.REJECTED,
        }:
            if self.lifecycle_state is not None or self.receipt is not None or self.error is None:
                raise ValueError("rejected cancellation requires only an error")
        elif self.disposition is ControlTaskCancelDisposition.ALREADY_TERMINAL:
            if (
                self.lifecycle_state is not TaskLifecycleState.TERMINAL
                or self.receipt is not None
                or self.error is not None
            ):
                raise ValueError("terminal cancellation must rely on FinalLedger")
        elif self.lifecycle_state is None or self.receipt is None or self.error is not None:
            raise ValueError("successful cancellation response is incomplete")
        return self


class ControlTaskFuseDisposition(StrEnum):
    ACTIVATED = "activated"
    REPLAYED = "replayed"
    ALREADY_FUSED = "already-fused"
    NOT_FOUND = "not-found"
    REJECTED = "rejected"
    ALREADY_TERMINAL = "already-terminal"


class StandardControlTaskFuseResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.task.fuse.result"] = (
        "llm.control.task.fuse.result"
    )
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    disposition: ControlTaskFuseDisposition
    lifecycle_state: TaskLifecycleState | None = None
    fuse_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    receipt: StandardControlCommandReceiptProjection | None = None
    error: StandardPortError | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlTaskFuseResponse":
        if self.disposition is ControlTaskFuseDisposition.ALREADY_TERMINAL:
            if (
                self.lifecycle_state is not TaskLifecycleState.TERMINAL
                or self.fuse_sha256 is not None
                or self.receipt is not None
                or self.error is not None
            ):
                raise ValueError("terminal fuse response must rely on FinalLedger")
            return self
        if self.disposition in {
            ControlTaskFuseDisposition.NOT_FOUND,
            ControlTaskFuseDisposition.REJECTED,
        }:
            if any(
                value is not None
                for value in (self.lifecycle_state, self.fuse_sha256, self.receipt)
            ) or self.error is None:
                raise ValueError("not-found fuse response requires only an error")
        elif (
            self.lifecycle_state is None
            or self.fuse_sha256 is None
            or self.receipt is None
            or self.error is not None
        ):
            raise ValueError("successful fuse response is incomplete")
        return self


class StandardControlHealthProjection(WorkbenchV2Contract):
    observed_at_unix_ms: int = Field(ge=0)
    settings_revision: int = Field(ge=1)
    scheduler_revision: int | None = Field(default=None, ge=0)
    queued_tasks: int = Field(ge=0)
    active_tasks: int = Field(ge=0)
    closing_tasks: int = Field(ge=0)
    live_tasks: int = Field(ge=0)
    terminal_tasks: int = Field(ge=0)
    pending_terminal_reports: int = Field(ge=0, le=2_147_483_647)
    pending_cleanup_tasks: int = Field(ge=0, le=2_147_483_647)
    provider_status: Literal["healthy", "stopped", "unavailable"]
    provider_running: bool
    provider_active_jobs: int = Field(ge=0)
    provider_max_active_jobs: int = Field(ge=0)


class StandardControlMainAgentProjection(WorkbenchV2Contract):
    agent_ref: str = Field(pattern=r"^agent:[0-9a-f]{64}$")
    display_locale: DisplayLanguage
    display_name: str = Field(min_length=1, max_length=160)
    logical_state: AgentLogicalState | None = None
    session_state: AgentSessionState | None = None


class StandardControlChildProjection(WorkbenchV2Contract):
    agent_ref: str = Field(pattern=r"^agent:[0-9a-f]{64}$")
    display_locale: DisplayLanguage
    display_name: str = Field(min_length=1, max_length=160)
    work_disposition: ChildWorkDisposition
    delivery_state: ChildDeliveryState
    resource_state: ChildResourceState
    parent_review: ParentReviewDisposition
    report_missing: bool
    updated_at_unix_ms: int | None = Field(default=None, ge=0)


class StandardControlBudgetProjection(WorkbenchV2Contract):
    source: Literal["b06", "final-ledger", "current-task"]
    mode: BudgetMode | None = None
    hard_limits: BudgetLimitVector | None = None
    soft_remaining: BudgetLimitVector | None = None
    total_known_consumed: BudgetLimitVector | None = None
    root_remaining: RemainingBudgetVector | None = None
    total_granted: BudgetVector | None = None
    total_refunded: BudgetVector | None = None
    grant_count: int | None = Field(default=None, ge=0)
    reservation_count: int | None = Field(default=None, ge=0)
    dispatch_count: int | None = Field(default=None, ge=0)
    settlement_count: int | None = Field(default=None, ge=0)
    unknown_liability_count: int | None = Field(default=None, ge=0)


class StandardControlLedgerProjection(WorkbenchV2Contract):
    source: Literal["task-ledger", "final-ledger"]
    last_sequence: int = Field(ge=0)
    budget_revision: int | None = Field(default=None, ge=0)
    finalization_barrier_sequence: int | None = Field(default=None, ge=0)


class StandardControlEffectAttemptProjection(WorkbenchV2Contract):
    """An effect-start fact, not a claim about an attempt's eventual outcome."""

    effect_ref: str = Field(pattern=r"^effect:[0-9a-f]{64}$")
    kind: Literal["provider", "tool"]
    start_state: Literal["authorized", "started"]
    authorized_sequence: int = Field(ge=2)
    authorized_at_unix_ms: int = Field(ge=0)
    started_sequence: int | None = Field(default=None, ge=2)
    started_at_unix_ms: int | None = Field(default=None, ge=0)

    @model_validator(mode="after")
    def validate_start_fact(self) -> "StandardControlEffectAttemptProjection":
        started = self.start_state == "started"
        if started != (self.started_sequence is not None) or started != (
            self.started_at_unix_ms is not None
        ):
            raise ValueError("effect start projection requires its canonical receipt")
        return self


WorkerFailureLocationField: TypeAlias = Literal[
    "schema_version",
    "goal",
    "canonical_goal",
    "acceptance_contract",
    "plan",
    "items",
    "criteria",
    "summary",
    "content",
    "registered_projection",
    "context_projection",
    "evidence_projection",
    "working_call_result_groups",
    "model_projection",
    "result",
    "work_product",
    "payload",
    "segments",
    "literal",
    "reference",
    "source",
    "source_authority_sha256",
    "text_sha256",
    "evidence_refs",
    "scoped_consultation_resolution",
    "field",
]


WorkerFailureIssueType: TypeAlias = Literal[
    "assertion_error",
    "bool_parsing",
    "bool_type",
    "dict_type",
    "extra_forbidden",
    "float_parsing",
    "float_type",
    "greater_than",
    "greater_than_equal",
    "int_parsing",
    "int_type",
    "json_invalid",
    "json_type",
    "less_than",
    "less_than_equal",
    "list_type",
    "literal_error",
    "missing",
    "model_type",
    "none_required",
    "string_pattern_mismatch",
    "string_too_long",
    "string_too_short",
    "string_type",
    "tuple_type",
    "validation_error",
    "value_error",
]


class StandardControlWorkerFailureIssue(WorkbenchV2Contract):
    location: tuple[WorkerFailureLocationField | int, ...] = Field(max_length=12)
    type: WorkerFailureIssueType

    @field_validator("location")
    @classmethod
    def validate_location(
        cls,
        value: tuple[WorkerFailureLocationField | int, ...],
    ) -> tuple[WorkerFailureLocationField | int, ...]:
        if any(type(part) is int and not 0 <= part <= 4096 for part in value):
            raise ValueError("worker failure issue location index is invalid")
        return value


class StandardControlWorkerFenceRejectionProjection(WorkbenchV2Contract):
    head_mismatch: bool | None = None
    generation_mismatch: bool | None = None
    identity_mismatch: bool | None = None
    deadline_expired: bool | None = None
    deadline_mismatch: bool | None = None
    session_state_invalid: bool | None = None
    expected_sequence: int | None = Field(default=None, ge=0)
    current_sequence: int | None = Field(default=None, ge=0)
    expected_generation: int | None = Field(default=None, ge=0)
    current_generation: int | None = Field(default=None, ge=0)
    observed_at_unix_ms: int | None = Field(default=None, ge=0)
    deadline_unix_ms: int | None = Field(default=None, ge=0)
    expected_deadline_unix_ms: int | None = Field(default=None, ge=0)


class StandardControlWorkerFailureProjection(WorkbenchV2Contract):
    stage: Literal["driver.worker.primary", "driver.worker.closure"]
    occurred_at_unix_ms: int = Field(ge=0)
    exception_type: Literal[
        "AssertionError",
        "OSError",
        "RuntimeError",
        "TimeoutError",
        "TypeError",
        "UnknownError",
        "ValidationError",
        "ValueError",
    ]
    validation_model: str | None = Field(
        default=None,
        pattern=r"^[A-Za-z0-9_.-]{1,128}$",
    )
    frame_owner: str = Field(
        pattern=(
            r"^(?:unknown|core\.yichen_llm_workbench\.v2"
            r"(?:\.[A-Za-z0-9_]+)*)$"
        )
    )
    frame_function: str = Field(pattern=r"^[A-Za-z0-9_.-]{1,128}$")
    frame_line: int = Field(ge=0, le=2_147_483_647)
    issues: tuple[StandardControlWorkerFailureIssue, ...] = Field(
        default=(), max_length=8
    )
    fence_rejection: StandardControlWorkerFenceRejectionProjection | None = None
    errno: int | None = None
    winerror: int | None = None

    @model_validator(mode="after")
    def validate_diagnostic(self) -> "StandardControlWorkerFailureProjection":
        if self.exception_type != "ValidationError" and (
            self.validation_model is not None or self.issues
        ):
            raise ValueError("non-validation worker failure exposes validation data")
        if self.validation_model is None and self.issues:
            raise ValueError("unknown validation model cannot expose issue locations")
        unknown_frame = self.frame_owner == "unknown"
        if unknown_frame != (
            self.frame_function == "unknown" and self.frame_line == 0
        ):
            raise ValueError("worker failure frame is partial")
        return self


class StandardControlTimingSpanProjection(WorkbenchV2Contract):
    sequence: int = Field(ge=1, le=64)
    stage: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    started_offset_ms: int = Field(ge=0, le=1_800_000)
    duration_ms: int = Field(ge=0, le=1_800_000)
    outcome: Literal["completed", "failed"]


class StandardControlTimingStageAggregateProjection(WorkbenchV2Contract):
    stage: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    count: int = Field(ge=1, le=2_147_483_647)
    failed_count: int = Field(ge=0, le=2_147_483_647)
    inclusive_wall_ms: int = Field(ge=0, le=9_223_372_036_854)
    thread_cpu_available: bool
    inclusive_thread_cpu_ms: int | None = Field(
        default=None, ge=0, le=9_223_372_036_854
    )
    self_thread_cpu_ms: int | None = Field(
        default=None, ge=0, le=9_223_372_036_854
    )

    @model_validator(mode="after")
    def validate_aggregate(self) -> "StandardControlTimingStageAggregateProjection":
        if self.failed_count > self.count:
            raise ValueError("failed timing spans cannot exceed all timing spans")
        cpu_values = (self.inclusive_thread_cpu_ms, self.self_thread_cpu_ms)
        if self.thread_cpu_available != all(value is not None for value in cpu_values):
            raise ValueError("timing stage CPU availability is inconsistent")
        if (
            self.self_thread_cpu_ms is not None
            and self.inclusive_thread_cpu_ms is not None
            and self.self_thread_cpu_ms > self.inclusive_thread_cpu_ms
        ):
            raise ValueError("timing stage self CPU cannot exceed inclusive CPU")
        return self


class StandardControlTimingCounterProjection(WorkbenchV2Contract):
    operation: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    count: int = Field(ge=1)
    total_ms: int = Field(ge=0)
    max_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_aggregate(self) -> "StandardControlTimingCounterProjection":
        if self.max_ms > self.total_ms:
            raise ValueError("timing counter maximum cannot exceed its total")
        return self


class StandardControlTimingProbeMetricProjection(WorkbenchV2Contract):
    operation: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    origin: Literal["business", "diagnostic"]
    subject_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    count: int = Field(ge=1, le=2_147_483_647)
    total_ms: int = Field(ge=0, le=1_800_000)
    max_ms: int = Field(ge=0, le=1_800_000)
    total_units: int = Field(ge=0, le=9_223_372_036_854_775_807)
    max_units: int = Field(ge=0, le=9_223_372_036_854_775_807)

    @model_validator(mode="after")
    def validate_aggregate(self) -> "StandardControlTimingProbeMetricProjection":
        if self.max_ms > self.total_ms or self.max_units > self.total_units:
            raise ValueError("probe metric maximum cannot exceed its total")
        return self


class StandardControlReleaseProbeProjection(WorkbenchV2Contract):
    sequence: int = Field(ge=1, le=16)
    resource: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    phase: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    outcome: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    offset_ms: int = Field(ge=0, le=1_800_000)


class StandardControlTimingTimelineEventProjection(WorkbenchV2Contract):
    sequence: int = Field(ge=1, le=2_147_483_647)
    stage: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    offset_ms: int = Field(ge=0, le=1_800_000)
    occurred_at_unix_ms: int = Field(ge=0)
    caller: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    attempt_ordinal: int | None = Field(default=None, ge=1, le=2_147_483_647)
    aggregate_count: int = Field(ge=1, le=2_147_483_647)
    outcome: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    block_reason_code: str | None = Field(
        default=None,
        pattern=r"^[a-z][a-z0-9_.-]{0,95}$",
    )


class StandardControlTimingTimelineStageCountProjection(WorkbenchV2Contract):
    stage: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    count: int = Field(ge=1, le=2_147_483_647)
    first_offset_ms: int = Field(ge=0, le=1_800_000)
    last_offset_ms: int = Field(ge=0, le=1_800_000)
    last_occurred_at_unix_ms: int = Field(ge=0)
    last_caller: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    last_outcome: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    last_block_reason_code: str | None = Field(
        default=None,
        pattern=r"^[a-z][a-z0-9_.-]{0,95}$",
    )

    @model_validator(mode="after")
    def validate_offsets(self) -> "StandardControlTimingTimelineStageCountProjection":
        if self.first_offset_ms > self.last_offset_ms:
            raise ValueError("timeline stage offsets are reversed")
        return self


class StandardControlTimingTimelineProjection(WorkbenchV2Contract):
    schema_version: Literal["1.0"]
    state: Literal["capturing", "complete", "expired"]
    started_at_unix_ms: int = Field(ge=0)
    completed_at_unix_ms: int | None = Field(default=None, ge=0)
    events: tuple[StandardControlTimingTimelineEventProjection, ...] = Field(
        default=(), max_length=128
    )
    stage_counts: tuple[StandardControlTimingTimelineStageCountProjection, ...] = Field(
        default=(), max_length=32
    )
    dropped_event_count: int = Field(ge=0, le=2_147_483_647)
    truncated: bool

    @model_validator(mode="after")
    def validate_timeline(self) -> "StandardControlTimingTimelineProjection":
        if (self.state == "capturing") != (self.completed_at_unix_ms is None):
            raise ValueError("timeline completion timestamp does not match capture state")
        if (
            self.completed_at_unix_ms is not None
            and self.completed_at_unix_ms < self.started_at_unix_ms
        ):
            raise ValueError("timeline cannot complete before it starts")
        if len({item.stage for item in self.stage_counts}) != len(self.stage_counts):
            raise ValueError("timeline stage counts cannot duplicate a stage")
        stages = {item.stage: item for item in self.stage_counts}
        previous_sequence = 0
        for event in self.events:
            if event.sequence <= previous_sequence:
                raise ValueError("timeline event sequence is not increasing")
            previous_sequence = event.sequence
            aggregate = stages.get(event.stage)
            if aggregate is None or event.aggregate_count > aggregate.count:
                raise ValueError("timeline event lacks its aggregate stage count")
            if event.occurred_at_unix_ms < self.started_at_unix_ms:
                raise ValueError("timeline event predates capture")
        if self.dropped_event_count > 0 and not self.truncated:
            raise ValueError("dropped timeline events require truncation")
        return self


class StandardControlStackFrameProjection(WorkbenchV2Contract):
    module: str = Field(pattern=r"^core\.yichen_llm_workbench\.v2(?:\.[A-Za-z0-9_]+)*$", max_length=128)
    function: str = Field(pattern=r"^[A-Za-z0-9_.-]{1,128}$")
    line: int = Field(ge=1, le=2_147_483_647)


class StandardControlStackGroupProjection(WorkbenchV2Contract):
    role: Literal["worker", "writer-lock-waiter", "writer-lock-holder", "holder-unobserved"]
    state: Literal["observed", "unknown", "unobserved"]
    frames: tuple[StandardControlStackFrameProjection, ...] = Field(max_length=8)
    sample_count: int = Field(ge=1, le=9216)
    first_offset_ms: int = Field(ge=0, le=900_000)
    last_offset_ms: int = Field(ge=0, le=900_000)
    estimated_wall_ms: int = Field(ge=0, le=900_000)

    @model_validator(mode="after")
    def validate_observation(self) -> "StandardControlStackGroupProjection":
        if (self.state == "observed") != bool(self.frames):
            raise ValueError("stack observation frames do not match state")
        if (self.role == "holder-unobserved") != (self.state == "unobserved"):
            raise ValueError("stack holder observation does not match role")
        if self.first_offset_ms > self.last_offset_ms:
            raise ValueError("stack observation offsets are reversed")
        return self


class StandardControlStackObservationProjection(WorkbenchV2Contract):
    role: Literal["worker", "writer-lock-waiter", "writer-lock-holder", "holder-unobserved"]
    state: Literal["observed", "unknown", "unobserved"]
    frames: tuple[StandardControlStackFrameProjection, ...] = Field(max_length=8)

    @model_validator(mode="after")
    def validate_observation(self) -> "StandardControlStackObservationProjection":
        if (self.state == "observed") != bool(self.frames):
            raise ValueError("stack observation frames do not match state")
        if (self.role == "holder-unobserved") != (self.state == "unobserved"):
            raise ValueError("stack holder observation does not match role")
        return self


class StandardControlStackSampleProjection(WorkbenchV2Contract):
    offset_ms: int = Field(ge=0, le=900_000)
    observations: tuple[StandardControlStackObservationProjection, ...] = Field(
        max_length=2
    )


class StandardControlStackProfileProjection(WorkbenchV2Contract):
    mode: Literal["first-party-stacks"]
    grouping: Literal["role-state-function-stack"] | None = None
    sample_interval_ms: Literal[100]
    sample_count: int = Field(ge=0, le=9216)
    represented_sample_count: int | None = Field(default=None, ge=0, le=9216)
    dropped_sample_count: int = Field(ge=0, le=27648)
    evicted_observation_count: int | None = Field(
        default=None, ge=0, le=27648
    )
    first_sample_offset_ms: int | None = Field(default=None, ge=0, le=900_000)
    last_sample_offset_ms: int | None = Field(default=None, ge=0, le=900_000)
    profile_truncated: bool
    head_samples: tuple[StandardControlStackSampleProjection, ...] = Field(
        default=(), max_length=8
    )
    tail_samples: tuple[StandardControlStackSampleProjection, ...] = Field(
        default=(), max_length=16
    )
    lock_links: tuple["StandardControlStackLockLinkProjection", ...] = Field(
        default=(), max_length=64
    )
    groups: tuple[StandardControlStackGroupProjection, ...] = Field(max_length=64)

    @model_validator(mode="after")
    def validate_samples(self) -> "StandardControlStackProfileProjection":
        if any(group.sample_count > self.sample_count for group in self.groups):
            raise ValueError("stack group exceeds capture samples")
        coverage = (
            self.represented_sample_count,
            self.evicted_observation_count,
            self.first_sample_offset_ms,
            self.last_sample_offset_ms,
        )
        if self.grouping is None:
            if any(value is not None for value in coverage):
                raise ValueError("legacy stack profile cannot partially expose coverage")
            return self
        if self.represented_sample_count is None or self.evicted_observation_count is None:
            raise ValueError("function-stack profile lacks bounded coverage counts")
        expected_represented = sum(
            group.sample_count
            for group in self.groups
            if group.role in {"worker", "writer-lock-waiter"}
        )
        if self.represented_sample_count != expected_represented:
            raise ValueError("represented samples disagree with retained worker groups")
        if self.evicted_observation_count > self.dropped_sample_count:
            raise ValueError("evicted observations exceed total profile data loss")
        if self.sample_count == 0:
            if self.first_sample_offset_ms is not None or self.last_sample_offset_ms is not None:
                raise ValueError("empty stack profile cannot expose sample offsets")
        elif (
            self.first_sample_offset_ms is None
            or self.last_sample_offset_ms is None
            or self.first_sample_offset_ms > self.last_sample_offset_ms
        ):
            raise ValueError("stack profile sample coverage is incomplete")
        if self.head_samples and self.head_samples[0].offset_ms != self.first_sample_offset_ms:
            raise ValueError("stack profile head does not begin at first sample")
        if self.tail_samples and self.tail_samples[-1].offset_ms != self.last_sample_offset_ms:
            raise ValueError("stack profile tail does not end at latest sample")
        return self


class StandardControlStackLockLinkProjection(WorkbenchV2Contract):
    waiter_operation: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    holder_operation: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    sample_count: int = Field(ge=1, le=2_147_483_647)


class StandardControlCanonicalJsonCallsiteProjection(WorkbenchV2Contract):
    origin: Literal["business", "diagnostic"]
    module: str = Field(
        pattern=r"^(?:external|core\.yichen_llm_workbench(?:\.[A-Za-z0-9_]+)*)$",
        max_length=128,
    )
    function: str = Field(pattern=r"^[A-Za-z0-9_.-]{1,128}$")
    line: int = Field(ge=1, le=2_147_483_647)
    count: int = Field(ge=1, le=2_147_483_647)
    total_output_bytes: int = Field(
        ge=0,
        le=9_223_372_036_854_775_807,
    )


class StandardControlTaskTimingProjection(WorkbenchV2Contract):
    state: Literal["capturing", "complete", "expired"]
    captured_at_unix_ms: int = Field(ge=0)
    completed_at_unix_ms: int | None = Field(default=None, ge=0)
    worker_wall_ms: int | None = Field(default=None, ge=0, le=1_800_000)
    worker_thread_cpu_ms: int | None = Field(default=None, ge=0, le=1_800_000)
    provider_submit_and_wait_wall_ms: int | None = Field(
        default=None, ge=0, le=1_800_000
    )
    unattributed_worker_wall_ms: int | None = Field(
        default=None, ge=0, le=1_800_000
    )
    spans: tuple[StandardControlTimingSpanProjection, ...] = Field(
        default=(), max_length=64
    )
    stage_aggregates: tuple[StandardControlTimingStageAggregateProjection, ...] = Field(
        default=(), max_length=64
    )
    stage_aggregates_truncated: bool = False
    counters: tuple[StandardControlTimingCounterProjection, ...] = Field(
        default=(), max_length=32
    )
    probe_metrics: tuple[StandardControlTimingProbeMetricProjection, ...] = Field(
        default=(), max_length=96
    )
    probe_global_truncated: bool = False
    probe_subject_truncated: bool = False
    canonical_json_callsites: tuple[
        StandardControlCanonicalJsonCallsiteProjection, ...
    ] = Field(default=(), max_length=512)
    canonical_json_callsites_truncated: bool = False
    release_probes: tuple[StandardControlReleaseProbeProjection, ...] = Field(
        default=(), max_length=16
    )
    timeline: StandardControlTimingTimelineProjection | None = None
    truncated: bool
    profile: StandardControlStackProfileProjection | None = None

    @model_validator(mode="after")
    def validate_order(self) -> "StandardControlTaskTimingProjection":
        if (self.state == "capturing") != (self.completed_at_unix_ms is None):
            raise ValueError("timing completion timestamp does not match capture state")
        if (
            self.completed_at_unix_ms is not None
            and self.completed_at_unix_ms < self.captured_at_unix_ms
        ):
            raise ValueError("timing capture cannot complete before it starts")
        if self.timeline is not None:
            if (
                self.timeline.state != self.state
                or self.timeline.started_at_unix_ms != self.captured_at_unix_ms
                or self.timeline.completed_at_unix_ms != self.completed_at_unix_ms
            ):
                raise ValueError("timeline does not match the timing capture boundary")
            if self.timeline.truncated and not self.truncated:
                raise ValueError("timeline truncation must propagate to the capture")
        wall_parts = (
            self.worker_wall_ms,
            self.provider_submit_and_wait_wall_ms,
            self.unattributed_worker_wall_ms,
        )
        if any(value is None for value in wall_parts):
            if any(value is not None for value in wall_parts):
                raise ValueError("worker wall-time accounting is partial")
            if self.worker_thread_cpu_ms is not None:
                raise ValueError("worker CPU time lacks its wall-time interval")
        else:
            assert self.worker_wall_ms is not None
            assert self.provider_submit_and_wait_wall_ms is not None
            assert self.unattributed_worker_wall_ms is not None
            if (
                self.provider_submit_and_wait_wall_ms
                + self.unattributed_worker_wall_ms
                != self.worker_wall_ms
            ):
                raise ValueError("worker wall-time accounting does not balance")
        sequences = tuple(item.sequence for item in self.spans)
        if sequences != tuple(sorted(set(sequences))):
            raise ValueError("timing spans must have unique ascending sequences")
        aggregate_stages = tuple(item.stage for item in self.stage_aggregates)
        if len(aggregate_stages) != len(set(aggregate_stages)):
            raise ValueError("timing stage aggregates must have unique stages")
        if self.stage_aggregates_truncated and not self.truncated:
            raise ValueError("timing stage truncation must propagate to the capture")
        operations = tuple(item.operation for item in self.counters)
        if len(operations) != len(set(operations)):
            raise ValueError("timing counters must have unique operations")
        probe_keys = tuple(
            (item.origin, item.operation, item.subject_sha256)
            for item in self.probe_metrics
        )
        if len(probe_keys) != len(set(probe_keys)):
            raise ValueError("timing probe metrics must have unique keys")
        global_metrics = tuple(
            item for item in self.probe_metrics if item.subject_sha256 is None
        )
        subject_metrics = tuple(
            item for item in self.probe_metrics if item.subject_sha256 is not None
        )
        if len(global_metrics) > 64 or len(subject_metrics) > 32:
            raise ValueError("timing probe metric tier exceeds its bound")
        if (
            self.probe_global_truncated or self.probe_subject_truncated
        ) and not self.truncated:
            raise ValueError("probe truncation must propagate to the capture")
        callsite_keys = tuple(
            (item.origin, item.module, item.function, item.line)
            for item in self.canonical_json_callsites
        )
        if len(callsite_keys) != len(set(callsite_keys)):
            raise ValueError("canonical JSON callsites must have unique coordinates")
        if self.canonical_json_callsites_truncated and not self.truncated:
            raise ValueError("canonical JSON callsite truncation must propagate")
        release_sequences = tuple(item.sequence for item in self.release_probes)
        if release_sequences != tuple(sorted(set(release_sequences))):
            raise ValueError("release probe sequences must be unique and ascending")
        return self


class StandardControlTaskProgressProjection(WorkbenchV2Contract):
    cycle_phase: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,95}$")
    latest_controller_yield: str | None = Field(
        default=None, pattern=r"^[a-z][a-z0-9_.-]{0,95}$"
    )
    latest_decoded_proposal_kind: Literal[
        "progress", "consultation", "terminal"
    ] | None = None
    latest_decoded_proposal_state: Literal["none", "pending", "applied"] = "none"
    blocked_head_sha256_prefix: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{16}$"
    )
    open_prepared_step_count: int = Field(ge=0, le=2_147_483_647)
    closed_step_count: int = Field(ge=0, le=2_147_483_647)
    provider_intent_count: int = Field(ge=0, le=2_147_483_647)
    provider_completed_count: int = Field(ge=0, le=2_147_483_647)
    provider_outcome_unknown_count: int = Field(ge=0, le=2_147_483_647)
    child_result_count: int = Field(ge=0, le=2_147_483_647)
    child_review_pending_count: int = Field(ge=0, le=2_147_483_647)
    child_reviewed_count: int = Field(ge=0, le=2_147_483_647)
    child_reconciled_count: int = Field(ge=0, le=2_147_483_647)
    plan_ready_count: int = Field(ge=0, le=2_147_483_647)
    plan_active_count: int = Field(ge=0, le=2_147_483_647)
    plan_eligible_count: int = Field(ge=0, le=2_147_483_647)

    @model_validator(mode="after")
    def validate_counts(self) -> "StandardControlTaskProgressProjection":
        if self.child_reviewed_count + self.child_review_pending_count < self.child_result_count:
            raise ValueError("Child review counts do not cover durable results")
        if self.child_reconciled_count > self.child_reviewed_count:
            raise ValueError("reconciled Child results exceed reviewed results")
        if self.provider_completed_count + self.provider_outcome_unknown_count > self.provider_intent_count:
            raise ValueError("provider terminal cursors exceed durable intents")
        return self


class StandardControlTaskStateProjection(WorkbenchV2Contract):
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    lifecycle_state: TaskLifecycleState
    phase: TaskPhase | None = None
    terminal_disposition: TerminalDisposition | None = None
    generation: int | None = Field(default=None, ge=0)
    cancel_requested: bool | None = None
    emergency_fused: bool
    consultation_open: bool
    child_assignments: int = Field(ge=0)
    child_results: int = Field(ge=0)
    updated_at_unix_ms: int = Field(ge=0)
    main_agent: StandardControlMainAgentProjection | None = None
    children: tuple[StandardControlChildProjection, ...] = Field(
        default=(), max_length=MAX_CONTROL_MONITOR_ITEMS
    )
    children_truncated: bool = False
    budget: StandardControlBudgetProjection | None = None
    ledger: StandardControlLedgerProjection | None = None
    cleanup_state: CleanupContinuationState | None = None
    recent_effect_attempts: tuple[StandardControlEffectAttemptProjection, ...] | None = (
        Field(default=None, max_length=MAX_CONTROL_MONITOR_ITEMS)
    )
    effect_attempt_count: int | None = Field(default=None, ge=0)
    effect_attempts_truncated: bool | None = None
    timing_capture: StandardControlTaskTimingProjection | None = None
    progress: StandardControlTaskProgressProjection | None = None
    worker_failures: tuple[StandardControlWorkerFailureProjection, ...] | None = (
        Field(default=None, max_length=2)
    )

    @model_validator(mode="after")
    def validate_terminal_shape(self) -> "StandardControlTaskStateProjection":
        terminal = self.lifecycle_state is TaskLifecycleState.TERMINAL
        if terminal != (self.terminal_disposition is not None):
            raise ValueError("diagnostic terminal state is incomplete")
        if terminal and self.phase is not None:
            raise ValueError("terminal diagnostic state cannot expose an active phase")
        if terminal and self.generation is not None:
            raise ValueError("terminal diagnostic state has no live generation")
        if terminal and self.cancel_requested is not None:
            raise ValueError("terminal diagnostic state has no live cancel intent")
        if not terminal and (
            self.phase is None
            or self.generation is None
            or self.cancel_requested is None
        ):
            raise ValueError("active diagnostic state requires a phase")
        if not terminal and self.cleanup_state is not None:
            raise ValueError("active diagnostic state cannot expose final cleanup")
        if self.children and self.child_assignments < len(self.children):
            raise ValueError("child monitor cannot exceed the assignment count")
        if self.main_agent is not None and self.children_truncated != (
            self.child_assignments > len(self.children)
        ):
            raise ValueError("child monitor truncation metadata is invalid")
        if self.recent_effect_attempts is None:
            if self.effect_attempt_count is not None or self.effect_attempts_truncated is not None:
                raise ValueError("unavailable effect history cannot claim counts")
        elif self.effect_attempt_count is None or (
            self.effect_attempt_count < len(self.recent_effect_attempts)
            or self.effect_attempts_truncated
            != (self.effect_attempt_count > len(self.recent_effect_attempts))
        ):
            raise ValueError("effect history truncation metadata is invalid")
        if self.worker_failures is not None:
            stages = tuple(item.stage for item in self.worker_failures)
            if len(stages) != len(set(stages)):
                raise ValueError("worker failure stages must be unique")
            if stages == ("driver.worker.closure", "driver.worker.primary"):
                raise ValueError("worker failure stages are out of order")
        return self


class StandardControlErrorSummaryProjection(WorkbenchV2Contract):
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    code: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    sanitized_summary: str = Field(min_length=1, max_length=2_048)
    retryable: bool

    @field_validator("sanitized_summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _validate_visible_text(value, field_name="sanitized_summary")


class StandardControlDiagnosticsResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.diagnostics.result"] = (
        "llm.control.diagnostics.result"
    )
    view: ControlDiagnosticView
    health: StandardControlHealthProjection | None = None
    task_state: StandardControlTaskStateProjection | None = None
    errors: tuple[StandardControlErrorSummaryProjection, ...] = Field(
        default=(), max_length=200
    )
    error: StandardPortError | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlDiagnosticsResponse":
        if self.error is not None:
            if self.health is not None or self.task_state is not None or self.errors:
                raise ValueError("failed diagnostics cannot include partial facts")
            return self
        if self.view is ControlDiagnosticView.HEALTH:
            if self.health is None or self.task_state is not None or self.errors:
                raise ValueError("health diagnostics response is incomplete")
        elif self.view is ControlDiagnosticView.TASK_STATE:
            if self.task_state is None or self.health is not None or self.errors:
                raise ValueError("task diagnostics response is incomplete")
        elif self.health is not None or self.task_state is not None:
            raise ValueError("error-summary diagnostics shape is invalid")
        return self


class StandardControlDiagnosticsCaptureResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.diagnostics.capture.result"] = (
        "llm.control.diagnostics.capture.result"
    )
    action: Literal["arm-next-task", "arm-task"] = "arm-next-task"
    state: Literal["armed", "active", "busy"]
    execution_ref: str | None = Field(default=None, pattern=PUBLIC_TASK_REF_PATTERN)
    window_ms: int = Field(ge=1, le=1_800_000)
    profile_mode: Literal["timing", "first-party-stacks"] = "timing"

    @model_validator(mode="after")
    def validate_capture_result(self) -> "StandardControlDiagnosticsCaptureResponse":
        if (self.action == "arm-task") != (self.execution_ref is not None):
            raise ValueError("timing capture result action and Task reference do not match")
        if self.action == "arm-next-task" and self.state == "active":
            raise ValueError("next-Task capture cannot report an active Task")
        if self.profile_mode == "first-party-stacks" and self.window_ms > 900_000:
            raise ValueError("stack timing capture window exceeds its bounded range")
        return self


class StandardControlTaskObservationListResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.observation.task.list.result"] = (
        "llm.control.observation.task.list.result"
    )
    tasks: tuple[StandardObservedTaskSummary, ...] = Field(max_length=200)
    next_cursor: str | None = Field(default=None, pattern=PUBLIC_CURSOR_PATTERN)

    @model_validator(mode="after")
    def validate_results(self) -> "StandardControlTaskObservationListResponse":
        refs = [item.execution_ref for item in self.tasks]
        if len(refs) != len(set(refs)):
            raise ValueError("observed task list cannot contain duplicate executions")
        return self


class StandardObservedTaskDelivery(WorkbenchV2Contract):
    state: Literal["pending", "accepted", "dropped"]
    acknowledged_at_unix_ms: int | None = Field(default=None, ge=0)
    reason: str | None = Field(default=None, max_length=2_048)
    result_summary: str = Field(max_length=4_096)
    result_summary_truncated: bool


class StandardControlTaskObservationGetResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.observation.task.get.result"] = (
        "llm.control.observation.task.get.result"
    )
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    disposition: TaskLookupDisposition
    task: StandardObservedTaskSummary | None
    observation: StandardControlTaskStateProjection | None
    observation_error: StandardPortError | None
    delivery: StandardObservedTaskDelivery | None = None
    delivery_error: StandardPortError | None = None
    error: StandardPortError | None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlTaskObservationGetResponse":
        if self.disposition is TaskLookupDisposition.NOT_FOUND:
            if (
                self.task is not None
                or self.observation is not None
                or self.observation_error is not None
                or self.delivery is not None
                or self.delivery_error is not None
                or self.error is None
            ):
                raise ValueError("not-found observation lookup requires only an error")
            return self
        if self.task is None or self.error is not None:
            raise ValueError("found observation lookup requires its task summary")
        if self.task.execution_ref != self.execution_ref:
            raise ValueError("observed task summary reference is inconsistent")
        if self.disposition is not TaskLookupDisposition.FINAL and (
            self.delivery is not None or self.delivery_error is not None
        ):
            raise ValueError("active task cannot have terminal delivery")
        if (self.observation is None) == (self.observation_error is None):
            raise ValueError("observation lookup requires state or its isolated error")
        if (
            self.observation is not None
            and self.observation.execution_ref != self.execution_ref
        ):
            raise ValueError("observed task state reference is inconsistent")
        return self


class TranscriptHistoryState(StrEnum):
    LIVE = "live"
    CLEANED = "cleaned"
    UNAVAILABLE = "unavailable"


class TranscriptEventKind(StrEnum):
    LIFECYCLE = "lifecycle"
    ASSISTANT = "assistant"
    PROVIDER = "provider"
    TOOL = "tool"
    CHILD = "child"
    ERROR = "error"
    TERMINAL = "terminal"
    HISTORY = "history"


class StandardTranscriptFact(WorkbenchV2Contract):
    key: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,63}$")
    value: str | int | bool

    @field_validator("value")
    @classmethod
    def validate_value(cls, value: str | int | bool) -> str | int | bool:
        if isinstance(value, str):
            if len(value) > 2_048:
                raise ValueError("transcript fact text is too long")
            return _validate_visible_text(value, field_name="value")
        return value


class StandardTranscriptEvent(WorkbenchV2Contract):
    event_id: str = Field(pattern=r"^event:[0-9a-f]{64}$")
    sequence: int = Field(ge=0)
    occurred_at_unix_ms: int = Field(ge=0)
    kind: TranscriptEventKind
    status: str = Field(pattern=r"^[a-z][a-z0-9_.-]{0,63}$")
    summary: str = Field(min_length=1, max_length=8_192)
    summary_truncated: bool
    facts: tuple[StandardTranscriptFact, ...] = Field(default=(), max_length=16)
    agent_ref: str | None = Field(default=None, pattern=r"^agent:[0-9a-f]{64}$")
    agent_name: str | None = Field(default=None, min_length=1, max_length=160)

    @field_validator("agent_name")
    @classmethod
    def validate_visible_text(cls, value: str | None, info) -> str | None:
        if value is None:
            return None
        return _validate_visible_text(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_agent(self) -> "StandardTranscriptEvent":
        if (self.agent_ref is None) != (self.agent_name is None):
            raise ValueError("transcript agent identity is partial")
        keys = [item.key for item in self.facts]
        if len(keys) != len(set(keys)):
            raise ValueError("transcript facts contain duplicate keys")
        values = {item.key: item.value for item in self.facts}
        chunked = {
            "runtime_generation",
            "turn_index",
            "content_kind",
            "chunk_index",
            "chunk_count",
        }.issubset(values)
        if chunked:
            if (
                self.kind not in {
                    TranscriptEventKind.ASSISTANT,
                    TranscriptEventKind.ERROR,
                }
                or type(values["runtime_generation"]) is not int
                or type(values["turn_index"]) is not int
                or not isinstance(values["content_kind"], str)
                or type(values["chunk_index"]) is not int
                or type(values["chunk_count"]) is not int
                or values["runtime_generation"] < 1
                or values["turn_index"] < 0
                or values["chunk_count"] < 1
                or not 0 <= values["chunk_index"] < values["chunk_count"]
                or not self.summary.strip()
                or any(
                    (ord(character) < 32 and character not in "\n\r\t")
                    or 127 <= ord(character) <= 159
                    for character in self.summary
                )
            ):
                raise ValueError("transcript chunk summary is invalid")
        else:
            _validate_visible_text(self.summary, field_name="summary")
        return self


TranscriptReadFailureLocationField: TypeAlias = Literal[
    "schema_version",
    "operation",
    "execution_ref",
    "execution_id",
    "disposition",
    "history_state",
    "events",
    "next_cursor",
    "head_event_id",
    "reset_required",
    "read_failure",
    "error",
    "event_id",
    "sequence",
    "occurred_at_unix_ms",
    "kind",
    "status",
    "summary",
    "summary_truncated",
    "facts",
    "agent_ref",
    "agent_name",
    "key",
    "value",
    "code",
    "message",
    "retryable",
    "source_sequence",
    "correction_ordinal",
    "failure_category",
    "repair_instruction",
    "field_hints",
    "outcome_kind",
    "failure_class",
    "identity",
    "identity_sha256",
    "step_id",
    "attempt_id",
    "failure_code",
    "field",
]


class StandardTranscriptReadFailureIssue(WorkbenchV2Contract):
    location: tuple[TranscriptReadFailureLocationField | int, ...] = Field(
        max_length=16
    )
    type: str = Field(pattern=r"^[a-z][a-z0-9_]{0,127}$")

    @field_validator("location")
    @classmethod
    def validate_location(
        cls,
        value: tuple[TranscriptReadFailureLocationField | int, ...],
    ) -> tuple[TranscriptReadFailureLocationField | int, ...]:
        if any(type(part) is int and part < 0 for part in value):
            raise ValueError("transcript read issue location index is invalid")
        return value


class StandardTranscriptReadFailure(WorkbenchV2Contract):
    stage: Literal["transcript.read"]
    exception_type: Literal[
        "B05Error",
        "ChildRuntimeError",
        "LifecycleError",
        "ProviderRuntimeError",
        "StoreError",
        "ToolGatewayError",
        "ValidationError",
        "ValueError",
    ]
    validation_model: Literal[
        "StandardTranscriptFact",
        "StandardTranscriptEvent",
        "StandardControlTaskTranscriptResponse",
        "ProviderTranscriptFact",
        "ProviderAttemptIdentity",
        "ProviderFailureReceipt",
    ] | None
    frame_owner: str = Field(
        pattern=(
            r"^(?:unknown|core\.yichen_llm_workbench\.v2"
            r"(?:\.[A-Za-z0-9_]+)*)$"
        )
    )
    frame_function: str = Field(pattern=r"^[A-Za-z0-9_.-]{1,128}$")
    frame_line: int = Field(ge=0, le=2_147_483_647)
    issues: tuple[StandardTranscriptReadFailureIssue, ...] = Field(
        default=(), max_length=8
    )

    @model_validator(mode="after")
    def validate_diagnostic(self) -> "StandardTranscriptReadFailure":
        if self.exception_type != "ValidationError" and (
            self.validation_model is not None or self.issues
        ):
            raise ValueError("non-validation transcript failure exposes validation data")
        if self.validation_model is None and self.issues:
            raise ValueError("unknown validation model cannot expose issue locations")
        unknown_frame = self.frame_owner == "unknown"
        if unknown_frame != (
            self.frame_function == "unknown" and self.frame_line == 0
        ):
            raise ValueError("transcript read failure frame is partial")
        return self


class StandardControlTaskTranscriptResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.observation.task.transcript.result"] = (
        "llm.control.observation.task.transcript.result"
    )
    execution_ref: str = Field(pattern=PUBLIC_TASK_REF_PATTERN)
    disposition: TaskLookupDisposition
    history_state: TranscriptHistoryState
    events: tuple[StandardTranscriptEvent, ...] = Field(max_length=100)
    next_cursor: str | None = Field(default=None, pattern=PUBLIC_CURSOR_PATTERN)
    head_event_id: str | None = Field(default=None, pattern=r"^event:[0-9a-f]{64}$")
    reset_required: bool
    error: StandardPortError | None
    read_failure: StandardTranscriptReadFailure | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlTaskTranscriptResponse":
        if self.disposition is TaskLookupDisposition.NOT_FOUND:
            if (
                self.history_state is not TranscriptHistoryState.UNAVAILABLE
                or self.events
                or self.next_cursor is not None
                or self.head_event_id is not None
                or self.reset_required
                or self.error is None
                or self.read_failure is not None
            ):
                raise ValueError("not-found transcript requires only an error")
            return self
        if self.history_state is TranscriptHistoryState.UNAVAILABLE:
            if (
                self.events
                or self.next_cursor is not None
                or self.head_event_id is not None
                or self.reset_required
                or self.error is None
            ):
                raise ValueError("unavailable transcript cannot claim partial history")
            if (
                self.read_failure is not None
                and self.error.code != "control_transcript_unavailable"
            ):
                raise ValueError("transcript read failure requires its unavailable error")
            return self
        if self.error is not None or self.read_failure is not None:
            raise ValueError("available transcript cannot include an error or read failure")
        if self.disposition is TaskLookupDisposition.ACTIVE:
            if self.history_state is not TranscriptHistoryState.LIVE:
                raise ValueError("active transcript must expose live history")
        elif self.history_state not in {
            TranscriptHistoryState.LIVE,
            TranscriptHistoryState.CLEANED,
        }:
            raise ValueError("final transcript history state is invalid")
        if not self.events and self.head_event_id is None:
            raise ValueError("available transcript requires a stable head")
        if self.events and self.head_event_id is None:
            raise ValueError("transcript events require a stable head")
        return self


class StandardControlManagedCatalogGetResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.managed-catalog.get.result"] = (
        "llm.control.managed-catalog.get.result"
    )
    catalog: ManagedCatalogSnapshot
    effective_runtime: ManagedRuntimeSnapshot | None = None
    runtime_registry_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )

    @model_validator(mode="after")
    def validate_runtime_projection(self) -> "StandardControlManagedCatalogGetResponse":
        if self.effective_runtime is None:
            if self.runtime_registry_sha256 is not None:
                raise ValueError(
                    "managed catalog response cannot claim a registry without a runtime"
                )
            return self
        if self.runtime_registry_sha256 is None:
            raise ValueError(
                "managed catalog runtime response requires the sealed registry digest"
            )
        if (
            self.effective_runtime.catalog_revision
            != self.catalog.catalog_revision
            or self.effective_runtime.catalog_sha256
            != self.catalog.catalog_sha256
        ):
            raise ValueError(
                "managed catalog response runtime belongs to another desired catalog"
            )
        return self


class ManagedCatalogReconfigurationDisposition(StrEnum):
    APPLIED = "applied"
    NO_CHANGE = "no-change"
    REPLAYED = "replayed"
    REBUILD_FAILED = "rebuild-failed"
    REJECTED = "rejected"


class StandardControlManagedCatalogReconfigureResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.managed-catalog.reconfigure.result"] = (
        "llm.control.managed-catalog.reconfigure.result"
    )
    disposition: ManagedCatalogReconfigurationDisposition
    expected_catalog_revision: int = Field(ge=1)
    catalog: ManagedCatalogSnapshot
    reconfiguration_ref: str | None = Field(
        default=None, pattern=r"^reconfiguration:[0-9a-f]{64}$"
    )
    receipt: ManagedCatalogApplyReceipt | None = None
    runtime_catalog_revision: int | None = Field(default=None, ge=1)
    runtime_catalog_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    runtime_registry_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    error: StandardPortError | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "StandardControlManagedCatalogReconfigureResponse":
        completed = self.disposition in {
            ManagedCatalogReconfigurationDisposition.APPLIED,
            ManagedCatalogReconfigurationDisposition.NO_CHANGE,
            ManagedCatalogReconfigurationDisposition.REPLAYED,
        }
        runtime = (
            self.runtime_catalog_revision,
            self.runtime_catalog_sha256,
            self.runtime_registry_sha256,
        )
        if completed:
            if (
                self.reconfiguration_ref is None
                or self.receipt is None
                or any(value is None for value in runtime)
                or self.error is not None
                or self.runtime_catalog_revision != self.catalog.catalog_revision
                or self.runtime_catalog_sha256 != self.catalog.catalog_sha256
            ):
                raise ValueError("completed catalog reconfiguration is incomplete")
        elif self.disposition is ManagedCatalogReconfigurationDisposition.REBUILD_FAILED:
            if (
                self.reconfiguration_ref is None
                or self.receipt is None
                or any(value is not None for value in runtime)
                or self.error is None
            ):
                raise ValueError("failed catalog rebuild has an invalid authority shape")
        elif (
            self.reconfiguration_ref is not None
            or self.receipt is not None
            or any(value is not None for value in runtime)
            or self.error is None
        ):
            raise ValueError("rejected catalog reconfiguration claims runtime authority")
        return self


class StandardControlUnavailableResponse(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = STANDARD_PORT_SCHEMA_VERSION
    operation: Literal["llm.control.unavailable.result"] = (
        "llm.control.unavailable.result"
    )
    command_ref: str = Field(pattern=REFERENCE_PATTERN)
    available: Literal[False] = False
    error: StandardPortError


StandardControlResponse: TypeAlias = (
    StandardControlCatalogResponse
    | StandardControlSnapshotResponse
    | StandardControlApplyResponse
    | StandardControlTaskCancelResponse
    | StandardControlTaskFuseResponse
    | StandardControlDiagnosticsResponse
    | StandardControlDiagnosticsCaptureResponse
    | StandardControlTaskObservationListResponse
    | StandardControlTaskObservationGetResponse
    | StandardControlTaskTranscriptResponse
    | StandardControlManagedCatalogGetResponse
    | StandardControlManagedCatalogReconfigureResponse
    | StandardControlUnavailableResponse
)


__all__ = [
    "CONTROL_CATALOG_READ_AUTHORITY",
    "CONTROL_DIAGNOSTICS_AUTHORITY",
    "CONTROL_MANAGED_CATALOG_READ_AUTHORITY",
    "CONTROL_MANAGED_CATALOG_WRITE_AUTHORITY",
    "CONTROL_MODEL_OPTIONS_READ_AUTHORITY",
    "CONTROL_SETTINGS_READ_AUTHORITY",
    "CONTROL_SETTINGS_WRITE_AUTHORITY",
    "CONTROL_TASK_CANCEL_AUTHORITY",
    "CONTROL_TASK_FUSE_AUTHORITY",
    "CONTROL_TASK_OBSERVATION_READ_AUTHORITY",
    "ControlCommandDescriptor",
    "ControlCommandMode",
    "ControlDiagnosticView",
    "ControlDisclosureClass",
    "ControlEffectBoundary",
    "ControlRiskClass",
    "ManagedCatalogReconfigurationDisposition",
    "ControlSettingsApplyDisposition",
    "ControlTaskCancelDisposition",
    "ControlTaskFuseDisposition",
    "ControlTaskScope",
    "MAX_CONTROL_MONITOR_ITEMS",
    "MAX_PUBLIC_RESULT_REFS",
    "PUBLIC_ARTIFACT_REF_PATTERN",
    "PUBLIC_CURSOR_PATTERN",
    "PUBLIC_PROVENANCE_REF_PATTERN",
    "PUBLIC_TASK_REF_PATTERN",
    "PUBLIC_TERMINAL_REPORT_REF_PATTERN",
    "StandardArtifactProjection",
    "StandardControlApplyRequest",
    "StandardControlApplyResponse",
    "StandardControlCatalogRequest",
    "StandardControlCatalogResponse",
    "StandardControlCallerGrant",
    "StandardControlCommandReceiptProjection",
    "StandardControlDiagnosticsRequest",
    "StandardControlDiagnosticsResponse",
    "StandardControlDiagnosticsCaptureRequest",
    "StandardControlDiagnosticsCaptureResponse",
    "StandardControlTaskObservationGetRequest",
    "StandardControlTaskObservationGetResponse",
    "StandardControlTaskObservationListRequest",
    "StandardControlTaskObservationListResponse",
    "StandardControlTaskTranscriptRequest",
    "StandardControlTaskTranscriptResponse",
    "StandardControlBudgetProjection",
    "StandardControlChildProjection",
    "StandardControlCanonicalJsonCallsiteProjection",
    "StandardControlEffectAttemptProjection",
    "StandardControlErrorSummaryProjection",
    "StandardControlHealthProjection",
    "StandardControlLedgerProjection",
    "StandardControlMainAgentProjection",
    "StandardControlManagedCatalogGetRequest",
    "StandardControlManagedCatalogGetResponse",
    "StandardControlManagedCatalogReconfigureRequest",
    "StandardControlManagedCatalogReconfigureResponse",
    "StandardControlModelSettingsProjection",
    "StandardControlRequest",
    "StandardControlResponse",
    "StandardControlSettingsPatch",
    "StandardControlSettingsProjection",
    "StandardControlSettingChangeProjection",
    "StandardControlSnapshotRequest",
    "StandardControlSnapshotResponse",
    "StandardControlTaskCancelRequest",
    "StandardControlTaskCancelResponse",
    "StandardControlTaskFuseRequest",
    "StandardControlTaskFuseResponse",
    "StandardControlTaskStateProjection",
    "StandardControlTaskProgressProjection",
    "StandardControlTaskTimingProjection",
    "StandardControlTimingCounterProjection",
    "StandardControlTimingProbeMetricProjection",
    "StandardControlReleaseProbeProjection",
    "StandardControlStackLockLinkProjection",
    "StandardControlTimingTimelineEventProjection",
    "StandardControlTimingTimelineProjection",
    "StandardControlTimingTimelineStageCountProjection",
    "StandardControlTimingSpanProjection",
    "StandardControlTimingStageAggregateProjection",
    "StandardControlWorkerFailureIssue",
    "StandardControlWorkerFailureProjection",
    "StandardControlWorkerFenceRejectionProjection",
    "StandardControlUnavailableResponse",
    "StandardNameCatalogHealthProjection",
    "StandardPortAuthorizationError",
    "StandardPortError",
    "StandardPortFailure",
    "StandardPortProtocolError",
    "StandardProvenanceProjection",
    "StandardTaskCancelRequest",
    "StandardTaskCancelResponse",
    "StandardTaskDisplaySnapshot",
    "StandardTaskGetRequest",
    "StandardTaskGetResponse",
    "StandardTaskListRequest",
    "StandardTaskListResponse",
    "StandardObservedTaskSummary",
    "StandardObservedTaskDelivery",
    "StandardTaskRequest",
    "StandardTaskResponse",
    "StandardTaskSubmitRequest",
    "StandardTaskSubmitResponse",
    "StandardTaskSummary",
    "StandardTaskTerminalReportAckRequest",
    "StandardTaskTerminalReportAckResponse",
    "StandardTaskTerminalReportPullRequest",
    "StandardTaskTerminalReportPullResponse",
    "StandardTerminalErrorProjection",
    "StandardTranscriptEvent",
    "StandardTranscriptFact",
    "StandardTranscriptReadFailure",
    "StandardTranscriptReadFailureIssue",
    "TranscriptEventKind",
    "TranscriptHistoryState",
    "WorkerFailureIssueType",
    "WorkerFailureLocationField",
    "TerminalReport",
    "TerminalReportAckDisposition",
    "StandardTaskCallerGrant",
]
