from __future__ import annotations

import json
from collections.abc import Mapping
from enum import StrEnum
from typing import TYPE_CHECKING, Any, Literal, Protocol

from pydantic import Field, JsonValue, field_validator, model_serializer, model_validator

from .context_contracts import ContextLimitSnapshot
from .contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    ArtifactRef,
    BudgetVector,
    ChildAllocationProposal,
    ChildResultRecord,
    ChildTerminalMeasurementMethodRef,
    ChildWorkDisposition,
    ProvenanceRef,
    ToolEffectSummary,
    WorkbenchV2Contract,
    _LegacyCompatibleChildBudgetVector,
    _coerce_child_terminal_budget,
    _framework_child_budget,
    _serialize_legacy_child_provider_budgets,
    _validate_legacy_child_provider_budgets,
    canonical_json_bytes,
    canonical_sha256,
    validate_child_terminal_measurement,
)
from .identity_contracts import (
    REFERENCE_PATTERN,
    SHA256_PATTERN,
    AgentIdentity,
    AgentIdentityRef,
    AgentKind,
)
from .measurements import MeasuredBudgetVector

if TYPE_CHECKING:
    from .budget import FuseRecord
    from .contracts import ChildAssignment
    from .lifecycle import LifecycleView
    from .store import TaskExecutionStore


B08_SCHEMA_VERSION: Literal["1.0"] = "1.0"
CHILD_TURN_PROTOCOL_INSTRUCTION = (
    "Return exactly one JSON object and no prose, markdown, code fence, or extra "
    "fields. Use exactly one of these four shapes: "
    "{\"action\":\"continue\",\"message\":\"Brief progress and next step.\"}; "
    "{\"action\":\"tool_call\",\"tool_call\":{\"tool_ref\":\"exact.authorized.ref\","
    "\"arguments\":{}}}; "
    "{\"action\":\"complete\",\"result\":\"Final result as a string.\"}; "
    "{\"action\":\"fail\",\"error\":\"Why the assignment cannot be completed.\"}. "
    "message, result, and error must be non-empty JSON strings."
)

CHILD_ASSIGNMENT_SYSTEM_INSTRUCTION = (
    "Execute only this finite Child assignment. Work continuously until it is complete "
    "or cannot be completed, then return the result to the parent. You have no "
    "delegation, consultation, or task-control authority. "
    f"{CHILD_TURN_PROTOCOL_INSTRUCTION}"
)


class ChildModelArtifactHandle(WorkbenchV2Contract):
    """The business-visible part of an internally bound artifact."""

    artifact_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    media_type: str = Field(min_length=3, max_length=160)
    size_bytes: int = Field(ge=0)

    @classmethod
    def from_artifact_ref(cls, artifact: ArtifactRef) -> "ChildModelArtifactHandle":
        return cls(
            artifact_ref=artifact.artifact_ref,
            media_type=artifact.media_type,
            size_bytes=artifact.size_bytes,
        )


class ChildModelToolDescriptor(WorkbenchV2Contract):
    """Only the registered tool material a Child model needs to call it."""

    descriptor_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    input_schema: dict[str, JsonValue]


class ChildModelInputPayload(WorkbenchV2Contract):
    """Lean assignment state sent to the Child model.

    Integrity digests stay in the Child ledger. The model receives only the
    objective, completion contract, usable artifact handles, and frozen tool
    descriptors.
    """

    delegated_objective: str = Field(min_length=1, max_length=65_536)
    completion_contract: AcceptanceContract
    input_artifacts: tuple[ChildModelArtifactHandle, ...] = Field(
        default=(), max_length=512
    )
    tools: tuple[ChildModelToolDescriptor, ...] = ()

    @model_validator(mode="after")
    def validate_tools(self) -> "ChildModelInputPayload":
        refs = tuple(item.descriptor_ref for item in self.tools)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("Child model tool descriptors must be sorted and unique")
        return self


class ChildTurnAction(StrEnum):
    """The small protocol the Child model owns for one autonomous turn."""

    CONTINUE = "continue"
    TOOL_CALL = "tool_call"
    COMPLETE = "complete"
    FAIL = "fail"


class ChildToolCall(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    tool_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    arguments: dict[str, JsonValue] = Field(default_factory=dict)


class ChildToolIntent(WorkbenchV2Contract):
    """One framework-owned Child tool action, durable before B09 dispatch."""

    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    runtime_generation: int = Field(ge=1)
    task_generation: int = Field(ge=1)
    turn_index: int = Field(ge=0)
    child_identity: AgentIdentity
    step_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    attempt_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    call: ChildToolCall
    capability_subset: tuple[str, ...] = Field(default=(), max_length=512)
    input_artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    requested_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_child_tool_intent(self) -> "ChildToolIntent":
        if (
            self.child_identity.agent_kind is not AgentKind.CHILD
            or self.call.tool_ref not in self.capability_subset
            or tuple(sorted(set(self.capability_subset))) != self.capability_subset
        ):
            raise ValueError("Child tool intent exceeds its assignment authority")
        return self


class ChildTurn(WorkbenchV2Contract):
    """One model-owned decision; the framework only executes its decision."""

    schema_version: Literal["1.0"] = "1.0"
    action: ChildTurnAction
    message: str | None = Field(default=None, max_length=65_536)
    result: str | None = Field(default=None, max_length=65_536)
    tool_call: ChildToolCall | None = None
    error: str | None = Field(default=None, max_length=65_536)

    @model_validator(mode="after")
    def validate_action_payload(self) -> "ChildTurn":
        if self.action is ChildTurnAction.CONTINUE:
            if not self.message or not self.message.strip():
                raise ValueError("continue Child turn requires a message")
            if self.result is not None or self.tool_call is not None or self.error is not None:
                raise ValueError("continue Child turn has an incompatible payload")
        elif self.action is ChildTurnAction.TOOL_CALL:
            if self.tool_call is None:
                raise ValueError("tool_call Child turn requires tool_call")
            if self.result is not None or self.error is not None:
                raise ValueError("tool_call Child turn has an incompatible payload")
        elif self.action is ChildTurnAction.COMPLETE:
            if not self.result or not self.result.strip():
                raise ValueError("complete Child turn requires a result")
            if self.tool_call is not None or self.error is not None:
                raise ValueError("complete Child turn has an incompatible payload")
        elif self.action is ChildTurnAction.FAIL:
            if not self.error or not self.error.strip():
                raise ValueError("fail Child turn requires an error")
            if self.tool_call is not None or self.result is not None:
                raise ValueError("fail Child turn has an incompatible payload")
        return self


class ChildTurnProtocolError(ValueError):
    """A recoverable structural error returned to the same Child turn."""

    code = "child_turn_protocol_invalid"

    def __init__(self, message: str = "Child response does not match the turn protocol"):
        super().__init__(message)


def parse_child_turn(value: object) -> ChildTurn:
    """Decode one exact Child action or return a correction to the same Child."""

    candidate: object = value
    if isinstance(candidate, Mapping):
        data = candidate.get("data", candidate)
        if isinstance(data, Mapping):
            if "action" in data:
                candidate = dict(data)
            else:
                for key in ("text", "content", "message", "result"):
                    if isinstance(data.get(key), str):
                        candidate = data[key]
                        break
                else:
                    raise ChildTurnProtocolError()
        else:
            candidate = data

    if isinstance(candidate, ChildTurn):
        return candidate
    if isinstance(candidate, str):
        text = candidate.strip()
        if not text:
            raise ChildTurnProtocolError("Child response is empty")
        try:
            decoded = json.loads(text)
        except (TypeError, ValueError, json.JSONDecodeError) as error:
            raise ChildTurnProtocolError() from error
        candidate = decoded

    if not isinstance(candidate, Mapping):
        raise ChildTurnProtocolError()
    payload = dict(candidate)
    if isinstance(payload.get("action"), str):
        try:
            payload["action"] = ChildTurnAction(payload["action"])
        except ValueError as error:
            raise ChildTurnProtocolError() from error
    try:
        return ChildTurn.model_validate(payload)
    except (TypeError, ValueError) as error:
        raise ChildTurnProtocolError() from error


def child_turn_correction_message(error: ChildTurnProtocolError) -> str:
    """Return a concise model-facing correction, not a framework semantic plan."""

    del error
    return (
        "The previous response was structurally invalid. "
        f"{CHILD_TURN_PROTOCOL_INSTRUCTION}"
    )


class ChildToolExecutionPort(Protocol):
    """Production adapter for the Task's existing B09 gateway."""

    def execute(
        self,
        *,
        intent: ChildToolIntent,
    ) -> JsonValue: ...


class ChildTurnTranscript(WorkbenchV2Contract):
    """Durable, provider-neutral transcript entry for Child recovery."""

    schema_version: Literal["1.0"] = "1.0"
    turn_index: int = Field(ge=0)
    request_job_id: str = Field(min_length=1, max_length=128)
    request_step_id: str = Field(min_length=1, max_length=128)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    request_messages: tuple[dict[str, str], ...] = Field(default=(), max_length=512)
    response_text: str = Field(default="", max_length=65_536)
    action: ChildTurnAction | None = None
    tool_ref: str | None = Field(default=None, max_length=192)
    tool_result: JsonValue | None = None
    correction: str | None = Field(default=None, max_length=65_536)

    @model_validator(mode="after")
    def validate_messages(self) -> "ChildTurnTranscript":
        for message in self.request_messages:
            if message.get("role") not in {"system", "user", "assistant", "tool"}:
                raise ValueError("Child transcript message role is invalid")
        if self.correction is not None and self.action is not None:
            raise ValueError("Child transcript cannot be both correction and action")
        return self


_CHILD_ASSIGNMENT_MESSAGES_DEFINITION_SHA256 = canonical_sha256(
    {
        "input_kind": "child_assignment_messages.v4",
        "outer_object_keys": ["messages"],
        "message_roles": ["system", "user"],
        "system_instruction": CHILD_ASSIGNMENT_SYSTEM_INSTRUCTION,
        "user_payload_schema": ChildModelInputPayload.model_json_schema(),
    }
)


def child_assignment_messages_definition_sha256() -> str:
    return _CHILD_ASSIGNMENT_MESSAGES_DEFINITION_SHA256


def build_child_assignment_messages(
    payload: ChildModelInputPayload,
) -> dict[str, object]:
    if type(payload) is not ChildModelInputPayload:
        raise TypeError("Child assignment model input must be controller-typed")
    return {
        "messages": [
            {"role": "system", "content": CHILD_ASSIGNMENT_SYSTEM_INSTRUCTION},
            {
                "role": "user",
                "content": canonical_json_bytes(payload).decode("utf-8"),
            },
        ]
    }


def validate_child_assignment_messages(serialized: bytes) -> list[dict[str, str]]:
    if type(serialized) is not bytes:
        raise ValueError("Child assignment messages require immutable bytes")
    try:
        outer = json.loads(serialized.decode("utf-8", errors="strict"))
        messages = outer.get("messages") if isinstance(outer, dict) else None
        if (
            not isinstance(outer, dict)
            or set(outer) != {"messages"}
            or not isinstance(messages, list)
            or len(messages) != 2
            or any(
                not isinstance(message, dict)
                or set(message) != {"role", "content"}
                or not isinstance(message["content"], str)
                for message in messages
            )
            or messages[1]["role"] != "user"
            or canonical_json_bytes(outer) != serialized
        ):
            raise ValueError("Child assignment message envelope is not canonical")
        if messages[0] != {
            "role": "system",
            "content": CHILD_ASSIGNMENT_SYSTEM_INSTRUCTION,
        }:
            raise ValueError("Child assignment system instruction is not registered")
        payload = ChildModelInputPayload.model_validate_json(
            messages[1]["content"]
        )
        if canonical_json_bytes(payload).decode("utf-8") != messages[1]["content"]:
            raise ValueError("Child assignment user payload is not canonical")
    except (TypeError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ValueError("Child assignment messages are invalid") from error
    return [dict(message) for message in messages]


class ChildRuntimeObservationState(StrEnum):
    ACTIVE = "active"
    RECOVERABLE = "recoverable"
    MISSING = "missing"
    TERMINAL = "terminal"


class ChildCompletionSource(StrEnum):
    CHILD_RUNTIME = "child_runtime"
    RUNTIME_OBSERVATION = "controller_runtime_observation"
    PARENT_CANCELLATION = "controller_parent_cancellation"
    DETACHED_BUDGET_EXHAUSTED = "controller_detached_budget_exhausted"
    WORKBENCH_RESTART_DISCARD = "controller_workbench_restart_discard"
    LAUNCH_ABORTED = "controller_launch_aborted"


class ChildRuntimeLaunchAbortReason(StrEnum):
    OUTPUT_AUTHORIZATION_INVALID = "output_authorization_invalid"
    AUTHORIZATION_EXPIRED = "authorization_expired"
    MAIN_SESSION_CHANGED = "main_session_changed"
    PLAN_SUPERSEDED = "plan_superseded"
    TASK_NOT_ACTIVE = "task_not_active"
    PARENT_CANCELLED = "parent_cancelled"


class ChildBudgetCompensationDisposition(StrEnum):
    NOT_RESERVED = "not_reserved"
    COMPENSATED = "compensated"


class ChildSpawnRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    proposed_by: AgentExecutionOwner
    allocation: ChildAllocationProposal
    capability_subset: tuple[str, ...] = Field(default=(), max_length=512)
    input_artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    proposed_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_parent_proposal(self) -> "ChildSpawnRequest":
        if self.proposed_by.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("only a MainAgent may propose Child work")
        if self.proposed_by.task_execution_id != self.task_execution_id:
            raise ValueError("Child proposal belongs to another TaskExecution")
        if len(set(self.capability_subset)) != len(self.capability_subset):
            raise ValueError("Child capability subset must be unique")
        if self.capability_subset != self.allocation.capability_subset:
            raise ValueError(
                "Child request capabilities must equal the approved allocation subset"
            )
        return self

    @property
    def request_sha256(self) -> str:
        return canonical_sha256(self)


class ChildSpawnAuthorization(WorkbenchV2Contract):
    """Opaque issuer-authenticated authority for one Main Child proposal."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    main_owner: AgentExecutionOwner
    main_session_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    main_lease_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    lease_owner_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    generation: int = Field(ge=1)
    lease_deadline_unix_ms: int = Field(ge=0)
    issued_at_unix_ms: int = Field(ge=0)
    authorization_mac_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_main_lease(self) -> "ChildSpawnAuthorization":
        if self.main_owner.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("Child spawn authorization requires a MainAgent owner")
        if self.main_owner.task_execution_id != self.task_execution_id:
            raise ValueError("Child spawn authorization belongs to another task")
        if self.issued_at_unix_ms >= self.lease_deadline_unix_ms:
            raise ValueError("Child spawn authorization requires a live Main lease")
        return self

    @property
    def authenticated_payload(self) -> dict[str, object]:
        return self.model_dump(
            mode="json",
            exclude={"authorization_mac_sha256"},
        )


class ChildResultConsumeAuthorization(WorkbenchV2Contract):
    """One current-Main lease authorization for one semantic inbox consume."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    review: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    main_owner: AgentExecutionOwner
    main_session_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    main_lease_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    lease_owner_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    generation: int = Field(ge=1)
    predecessor_sequence: int = Field(ge=1)
    predecessor_sha256: str = Field(pattern=SHA256_PATTERN)
    lease_deadline_unix_ms: int = Field(ge=0)
    issued_at_unix_ms: int = Field(ge=0)
    authorization_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    authorization_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_authorization(self) -> "ChildResultConsumeAuthorization":
        if (
            self.main_owner.identity.agent_kind is not AgentKind.MAIN
            or self.main_owner.task_execution_id != self.task_execution_id
            or self.issued_at_unix_ms >= self.lease_deadline_unix_ms
        ):
            raise ValueError("Child consume authorization lacks a live Main lease")
        unsigned = self.model_dump(mode="json", exclude={"authorization_sha256"})
        if canonical_sha256(unsigned) != self.authorization_sha256:
            raise ValueError("Child consume authorization digest does not match")
        return self


class ChildFuseReconciliationAuthorization(WorkbenchV2Contract):
    """Exact B06 fuse evidence consumed by the independent B08 reconciler."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    generation: int = Field(ge=1)
    predecessor_sequence: int = Field(ge=1)
    predecessor_sha256: str = Field(pattern=SHA256_PATTERN)
    fuse_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    fuse_sha256: str = Field(pattern=SHA256_PATTERN)
    authorized_at_unix_ms: int = Field(ge=0)


class ChildModelRoute(WorkbenchV2Contract):
    model_option_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)


class ChildInputEnvelope(WorkbenchV2Contract):
    """Pre-acquisition input bounded by Workbench context authority."""

    request_sha256: str = Field(pattern=SHA256_PATTERN)
    generation: int = Field(ge=1)
    admission_task_settings_sha256: str = Field(pattern=SHA256_PATTERN)
    settings_revision: int = Field(ge=1)
    model_option_ref: str = Field(min_length=1, max_length=192)
    provider_ref: str = Field(min_length=1, max_length=192)
    private_route_fingerprint: str = Field(pattern=SHA256_PATTERN)
    physical_route_sha256: str = Field(pattern=SHA256_PATTERN)
    context_limit: ContextLimitSnapshot
    tools: tuple[ChildModelToolDescriptor, ...] = ()

    @model_validator(mode="after")
    def validate_tools(self) -> "ChildInputEnvelope":
        refs = tuple(item.descriptor_ref for item in self.tools)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("Child input tools must be sorted and unique")
        return self

class ChildSlotReservation(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    slot_index: int = Field(ge=0)
    slot_limit: int = Field(ge=1)
    route: ChildModelRoute
    capability_subset_sha256: str = Field(pattern=SHA256_PATTERN)
    spawn_request_sha256: str = Field(pattern=SHA256_PATTERN)
    reserved_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_slot(self) -> "ChildSlotReservation":
        if self.slot_index >= self.slot_limit:
            raise ValueError("Child slot index exceeds the configured limit")
        return self


class ChildBudgetReservation(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation_sha256: str = Field(pattern=SHA256_PATTERN)
    granted: BudgetVector
    reserved_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_grant(self) -> "ChildBudgetReservation":
        if self.granted.is_zero():
            raise ValueError("Child budget reservation must be non-zero")
        return self


class ChildDurableSourceHead(WorkbenchV2Contract):
    """Exact durable watermark used to invalidate stale Child barrier evidence."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    sequence: int = Field(ge=0)
    head_sha256: str = Field(pattern=SHA256_PATTERN)


class ChildBudgetReservationFailure(WorkbenchV2Contract):
    """Immutable B06 receipt proving one exact Child reserve attempt failed."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    parent_main: AgentExecutionOwner
    child: AgentExecutionOwner
    requested: BudgetVector
    reservation_idempotency_key: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    failure_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    source_head: ChildDurableSourceHead
    failed_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_failure(self) -> "ChildBudgetReservationFailure":
        if (
            self.parent_main.task_execution_id != self.task_execution_id
            or self.child.task_execution_id != self.task_execution_id
            or self.child.assignment_id != self.assignment_id
            or self.requested.is_zero()
        ):
            raise ValueError("Child budget failure binds another request or owner")
        return self


class ChildBudgetCompensation(WorkbenchV2Contract):
    """Authoritative B06-side disposition for an unpublished Child tranche."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    reservation_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    disposition: ChildBudgetCompensationDisposition
    compensation_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    budget_state_sha256: str = Field(pattern=SHA256_PATTERN)
    budget_state_revision: int = Field(ge=0)
    budget_closed: Literal[True] = True
    compensated_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_disposition(self) -> "ChildBudgetCompensation":
        has_reservation = self.reservation_id is not None
        if (
            has_reservation != (self.reservation_sha256 is not None)
            or has_reservation
            != (self.disposition is ChildBudgetCompensationDisposition.COMPENSATED)
        ):
            raise ValueError(
                "only a compensated unpublished tranche carries a reservation"
            )
        return self


class ChildDispatchReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    dispatch_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    dispatched_at_unix_ms: int = Field(ge=0)


class ChildRuntimeContext(WorkbenchV2Contract):
    """The complete Child surface. It intentionally exposes no delegation ports."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    parent_main_agent: AgentIdentityRef
    child_identity: AgentIdentity
    delegated_objective: str = Field(min_length=1, max_length=16_384)
    completion_contract: AcceptanceContract
    input_artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    capability_subset: tuple[str, ...] = Field(default=(), max_length=512)
    model_option_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    budget_reservation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    input_envelope: ChildInputEnvelope | None = None

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.input_envelope is None:
            payload.pop("input_envelope", None)
        return payload

    @model_validator(mode="after")
    def validate_context(self) -> "ChildRuntimeContext":
        if self.child_identity.agent_kind is not AgentKind.CHILD:
            raise ValueError("Child runtime context requires a ChildAgent identity")
        if (
            self.parent_main_agent.agent_authority_namespace
            != self.child_identity.agent_authority_namespace
        ):
            raise ValueError("Child runtime context authority is inconsistent")
        if len(set(self.capability_subset)) != len(self.capability_subset):
            raise ValueError("Child runtime capabilities must be unique")
        if (
            self.input_envelope is not None
            and self.input_envelope.model_option_ref != self.model_option_ref
        ):
            raise ValueError("Child input envelope belongs to another model")
        if self.input_envelope is not None and tuple(
            item.descriptor_ref for item in self.input_envelope.tools
        ) != tuple(sorted(self.capability_subset)):
            raise ValueError("Child input tools differ from framework authority")
        return self


class ChildRuntimeLaunchRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    context: ChildRuntimeContext
    generation: int = Field(ge=1)
    launch_idempotency_key: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    requested_at_unix_ms: int = Field(ge=0)


class ChildRuntimeLease(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    child_identity: AgentIdentity
    session_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    generation: int = Field(ge=1)
    launch_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    launch_request_sha256: str = Field(pattern=SHA256_PATTERN)
    launch_idempotency_key: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    requested_at_unix_ms: int = Field(ge=0)
    launched_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_launch_timing(self) -> "ChildRuntimeLease":
        if self.launched_at_unix_ms < self.requested_at_unix_ms:
            raise ValueError("Child runtime launch predates its request")
        return self


class ChildRuntimeObservation(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    state: ChildRuntimeObservationState
    generation: int = Field(ge=1)
    session_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    observation_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    observed_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_observation(self) -> "ChildRuntimeObservation":
        if self.state is ChildRuntimeObservationState.ACTIVE and self.session_id is None:
            raise ValueError("active Child runtime observation requires a session")
        return self


class ChildRuntimeCleanupReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    generation: int = Field(ge=0)
    session_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cleanup_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    runtime_absent: bool
    outcome_known: bool
    responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cleaned_at_unix_ms: int = Field(ge=0)
    measured_usage: MeasuredBudgetVector | None = None
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None = None

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.measured_usage is None:
            payload.pop("measured_usage", None)
            payload.pop("measurement_method_ref", None)
        return payload

    @model_validator(mode="after")
    def validate_cleanup(self) -> "ChildRuntimeCleanupReceipt":
        validate_child_terminal_measurement(
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
        )
        if (self.generation == 0) != (self.session_id is None):
            raise ValueError(
                "runtime cleanup generation and session must describe one lease"
            )
        if (
            not self.outcome_known
            or (self.measured_usage is not None and self.measured_usage.unknown_dimensions())
        ) and self.responsibility_receipt_ref is None:
            raise ValueError("unknown cleanup outcome requires a responsibility receipt")
        return self


class ChildRuntimeLaunchAbortReceipt(WorkbenchV2Contract):
    """Durable proof that a published Child never crossed physical start."""

    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    attempted_generation: int = Field(ge=1)
    launch_abort_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    launch_request_sha256: str = Field(pattern=SHA256_PATTERN)
    claimed_fact_sha256: str = Field(pattern=SHA256_PATTERN)
    spawn_request_sha256: str = Field(pattern=SHA256_PATTERN)
    spawn_intent_sha256: str = Field(pattern=SHA256_PATTERN)
    authorization_sha256: str = Field(pattern=SHA256_PATTERN)
    reason: ChildRuntimeLaunchAbortReason
    observed_head_sequence: int = Field(ge=1)
    observed_head_transaction_sha256: str = Field(pattern=SHA256_PATTERN)
    provider_effect_absent: Literal[True] = True
    outcome_known: Literal[True] = True
    aborted_at_unix_ms: int = Field(ge=0)
    receipt_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_receipt(self) -> "ChildRuntimeLaunchAbortReceipt":
        unsigned = self.model_dump(mode="json", exclude={"receipt_sha256"})
        if canonical_sha256(unsigned) != self.receipt_sha256:
            raise ValueError("Child launch-abort receipt digest does not match")
        return self


class ChildRuntimeLaunchNotExecutedError(RuntimeError):
    """Carries the exact durable receipt for a pre-physical-start closure."""

    code = "llm.workbench.v2.child_launch_not_executed"

    def __init__(self, receipt: ChildRuntimeLaunchAbortReceipt) -> None:
        if type(receipt) is not ChildRuntimeLaunchAbortReceipt:
            raise TypeError("launch-not-executed requires an exact abort receipt")
        super().__init__(
            f"Child launch did not execute: {receipt.reason.value}"
        )
        self.receipt = receipt


class ChildRuntimeCancelReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    generation: int = Field(ge=0)
    session_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cancel_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    outcome_known: bool
    responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cancelled_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_cancel(self) -> "ChildRuntimeCancelReceipt":
        if (self.generation == 0) != (self.session_id is None):
            raise ValueError(
                "runtime cancellation generation and session must describe one lease"
            )
        if not self.outcome_known and self.responsibility_receipt_ref is None:
            raise ValueError("unknown cancellation requires a responsibility receipt")
        return self


class ChildCompletionReport(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    child_identity: AgentIdentity
    runtime_generation: int = Field(ge=0)
    runtime_session_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    completion_source: ChildCompletionSource
    source_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    terminal_disposition: ChildWorkDisposition
    report_missing: bool = False
    conclusion_summary: str = Field(min_length=1, max_length=32_768)
    parent_plan_recommendations: tuple[str, ...] = Field(default=(), max_length=256)
    evidence: tuple[ProvenanceRef, ...] = Field(default=(), max_length=512)
    artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    budget_consumed: _LegacyCompatibleChildBudgetVector = Field(
        default_factory=_LegacyCompatibleChildBudgetVector
    )
    budget_refunded: _LegacyCompatibleChildBudgetVector = Field(
        default_factory=_LegacyCompatibleChildBudgetVector
    )
    unresolved_items: tuple[str, ...] = Field(default=(), max_length=256)
    effects: tuple[ToolEffectSummary, ...] = Field(default=(), max_length=512)
    outcome_unknown: bool = False
    responsibility_receipt_refs: tuple[str, ...] = Field(default=(), max_length=512)
    reported_at_unix_ms: int = Field(ge=0)
    measured_usage: MeasuredBudgetVector | None = None
    measurement_method_ref: ChildTerminalMeasurementMethodRef | None = None

    @field_validator("budget_consumed", "budget_refunded", mode="before")
    @classmethod
    def accept_framework_budget(cls, value: Any):
        return _coerce_child_terminal_budget(value)

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.measured_usage is None:
            payload.pop("measured_usage", None)
            payload.pop("measurement_method_ref", None)
        return _serialize_legacy_child_provider_budgets(
            payload=payload,
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
            budgets={
                "budget_consumed": self.budget_consumed,
                "budget_refunded": self.budget_refunded,
            },
        )

    @model_validator(mode="after")
    def validate_terminal_report(self) -> "ChildCompletionReport":
        validate_child_terminal_measurement(
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
            budget_consumed=self.budget_consumed,
            budget_refunded=self.budget_refunded,
        )
        _validate_legacy_child_provider_budgets(
            measured_usage=self.measured_usage,
            measurement_method_ref=self.measurement_method_ref,
            budget_consumed=self.budget_consumed,
            budget_refunded=self.budget_refunded,
        )
        if self.measured_usage is not None:
            if _framework_child_budget(self.budget_consumed) != BudgetVector(
                **self.measured_usage.known_values()
            ):
                raise ValueError("Child report budget is not its known measurement projection")
            if self.measured_usage.unknown_dimensions() and not self.responsibility_receipt_refs:
                raise ValueError("unknown Child usage requires responsibility")
        if self.child_identity.agent_kind is not AgentKind.CHILD:
            raise ValueError("Child completion report requires a ChildAgent identity")
        if self.terminal_disposition not in {
            ChildWorkDisposition.COMPLETED,
            ChildWorkDisposition.FAILED,
            ChildWorkDisposition.CANCELLED,
            ChildWorkDisposition.LOST,
        }:
            raise ValueError("Child completion report must be terminal")
        if (self.runtime_generation == 0) != (self.runtime_session_id is None):
            raise ValueError(
                "Child completion generation and session must describe one runtime lease"
            )
        if (self.terminal_disposition is ChildWorkDisposition.LOST) != self.report_missing:
            raise ValueError("only a lost Child report may be missing")
        if self.completion_source is ChildCompletionSource.CHILD_RUNTIME:
            if self.terminal_disposition not in {
                ChildWorkDisposition.COMPLETED,
                ChildWorkDisposition.FAILED,
            }:
                raise ValueError(
                    "Child runtime reports may only complete or fail their assignment"
                )
        elif self.completion_source is ChildCompletionSource.RUNTIME_OBSERVATION:
            if (
                self.terminal_disposition is not ChildWorkDisposition.LOST
                or not self.outcome_unknown
                or self.source_receipt_ref not in self.responsibility_receipt_refs
            ):
                raise ValueError(
                    "runtime-observation reports require a lost unknown outcome receipt"
                )
        elif self.completion_source is ChildCompletionSource.LAUNCH_ABORTED:
            if (
                self.runtime_generation != 0
                or self.runtime_session_id is not None
                or self.terminal_disposition
                not in {
                    ChildWorkDisposition.FAILED,
                    ChildWorkDisposition.CANCELLED,
                }
                or self.report_missing
                or self.outcome_unknown
                or self.responsibility_receipt_refs
            ):
                raise ValueError(
                    "launch-aborted reports require a known not-executed terminal state"
                )
        elif self.completion_source in {
            ChildCompletionSource.PARENT_CANCELLATION,
            ChildCompletionSource.DETACHED_BUDGET_EXHAUSTED,
            ChildCompletionSource.WORKBENCH_RESTART_DISCARD,
        } and self.terminal_disposition is ChildWorkDisposition.CANCELLED:
            if (
                self.report_missing
                or self.outcome_unknown
                or self.responsibility_receipt_refs
            ):
                raise ValueError(
                    "known parent cancellation cannot retain unknown responsibility"
                )
        elif self.completion_source in {
            ChildCompletionSource.PARENT_CANCELLATION,
            ChildCompletionSource.DETACHED_BUDGET_EXHAUSTED,
            ChildCompletionSource.WORKBENCH_RESTART_DISCARD,
        } and self.terminal_disposition is ChildWorkDisposition.LOST:
            if not self.report_missing or not self.outcome_unknown:
                raise ValueError(
                    "unknown parent cancellation requires a lost missing report"
                )
        else:
            raise ValueError("parent cancellation reports must be cancelled or lost")
        if len(set(self.responsibility_receipt_refs)) != len(
            self.responsibility_receipt_refs
        ):
            raise ValueError("Child responsibility receipts must be unique")
        if self.outcome_unknown and not self.responsibility_receipt_refs:
            raise ValueError("outcome_unknown requires a responsibility receipt")
        if any(not effect.outcome_known for effect in self.effects) and not self.outcome_unknown:
            raise ValueError("unknown effects require outcome_unknown")
        if any(effect.owner.task_execution_id != self.task_execution_id for effect in self.effects):
            raise ValueError("Child completion effects belong to another task")
        return self

    @property
    def report_sha256(self) -> str:
        return canonical_sha256(self)


class ChildBudgetClosure(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    settlement_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    cleanup_receipt_refs: tuple[str, ...] = Field(min_length=1, max_length=64)
    outcome_unknown: bool
    responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    closed_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_closure(self) -> "ChildBudgetClosure":
        if len(set(self.cleanup_receipt_refs)) != len(self.cleanup_receipt_refs):
            raise ValueError("Child cleanup receipts must be unique")
        if self.outcome_unknown and self.responsibility_receipt_ref is None:
            raise ValueError("unknown Child budget closure requires responsibility")
        return self


class ChildCompletionReceipt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    child_result_record_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    result_sha256: str = Field(pattern=SHA256_PATTERN)
    resources_released: Literal[True]
    name_released: bool
    budget_closed: bool
    delivery_pending: bool


class ChildWaitOutcome(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B08_SCHEMA_VERSION
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    timed_out: bool
    terminal: bool
    child_result_record_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )


class ChildRuntimePort(Protocol):
    def ensure_launched(self, request: ChildRuntimeLaunchRequest) -> ChildRuntimeLease: ...

    def abort_unstarted(
        self,
        request: ChildRuntimeLaunchRequest,
    ) -> ChildRuntimeLaunchAbortReceipt | None: ...

    def verify_launch(
        self,
        request: ChildRuntimeLaunchRequest,
        lease: ChildRuntimeLease,
    ) -> bool: ...

    def verify_launch_abort(
        self,
        receipt: ChildRuntimeLaunchAbortReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
    ) -> bool: ...

    def verify_dispatch(
        self,
        lease: ChildRuntimeLease,
        receipt: ChildDispatchReceipt,
    ) -> bool: ...

    def verify_completion(self, report: ChildCompletionReport) -> bool: ...

    def verify_observation(
        self,
        observation: ChildRuntimeObservation,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> bool: ...

    def verify_cleanup(
        self,
        receipt: ChildRuntimeCleanupReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> bool: ...

    def verify_cancel(
        self,
        receipt: ChildRuntimeCancelReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> bool: ...

    def observe(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> ChildRuntimeObservation: ...

    def terminal_report(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> ChildCompletionReport | None: ...

    def cleanup(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> ChildRuntimeCleanupReceipt: ...

    def cancel(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
        session_id: str | None,
    ) -> ChildRuntimeCancelReceipt: ...


class ChildTranchePort(Protocol):
    def reserve(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetVector,
        idempotency_key: str,
        reserved_at_unix_ms: int,
    ) -> ChildBudgetReservation: ...

    def record_dispatch(
        self,
        *,
        reservation: ChildBudgetReservation,
        runtime_lease: ChildRuntimeLease,
        idempotency_key: str,
    ) -> ChildDispatchReceipt: ...

    def reservation_for_assignment(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
    ) -> ChildBudgetReservation | None: ...

    def reservation_failure_for_assignment(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetVector,
        idempotency_key: str,
    ) -> ChildBudgetReservationFailure | None: ...

    def verify_reservation_failure(
        self,
        *,
        failure: ChildBudgetReservationFailure,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetVector,
        idempotency_key: str,
    ) -> bool: ...

    def source_head(
        self,
        *,
        task_execution_id: str,
    ) -> ChildDurableSourceHead: ...

    def compensate_unpublished(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        reservation: ChildBudgetReservation | None,
        reservation_idempotency_key: str,
        compensation_intent_ref: str,
        reason: str,
        idempotency_key: str,
        compensated_at_unix_ms: int,
    ) -> ChildBudgetCompensation: ...

    def close(
        self,
        *,
        reservation: ChildBudgetReservation,
        report: ChildCompletionReport,
        child_result_record_id: str,
        child_result_sha256: str,
        cleanup: ChildRuntimeCleanupReceipt,
        idempotency_key: str,
    ) -> ChildBudgetClosure: ...

    def is_closed(self, *, task_execution_id: str, assignment_id: str) -> bool: ...

    def verify_dispatch(
        self,
        *,
        reservation: ChildBudgetReservation,
        runtime_lease: ChildRuntimeLease,
        receipt: ChildDispatchReceipt,
    ) -> bool: ...

    def verify_closure(
        self,
        *,
        closure: ChildBudgetClosure,
        reservation: ChildBudgetReservation,
        report: ChildCompletionReport,
        result: ChildResultRecord,
        cleanup: ChildRuntimeCleanupReceipt,
    ) -> bool: ...

    def verify_compensation(
        self,
        *,
        compensation: ChildBudgetCompensation,
        reservation: ChildBudgetReservation | None,
        assignment_id: str,
    ) -> bool: ...

    def verify_fuse(
        self,
        *,
        task_execution_id: str,
        fuse: "FuseRecord",
    ) -> bool: ...


class ChildAuthorizationVerifierPort(Protocol):
    def verify_spawn_authorization(
        self,
        *,
        request: ChildSpawnRequest,
        authorization: ChildSpawnAuthorization,
        view: "LifecycleView",
        trusted_now_unix_ms: int,
    ) -> bool: ...

    def verify_consume_authorization(
        self,
        *,
        authorization: ChildResultConsumeAuthorization,
        view: "LifecycleView",
        assignment: "ChildAssignment",
        trusted_now_unix_ms: int,
    ) -> bool: ...


class ChildCurrentTimeAuthorityPort(Protocol):
    """Non-caller-controlled wall time read independently at security boundaries."""

    def read_current_time_unix_ms(self, task_execution_id: str) -> int: ...


class ChildArtifactAuthorityPort(Protocol):
    task_store: "TaskExecutionStore"
    data_root: object

    def verify_report(self, report: ChildCompletionReport) -> bool: ...


__all__ = [
    "B08_SCHEMA_VERSION",
    "ChildBudgetCompensation",
    "ChildBudgetCompensationDisposition",
    "ChildBudgetClosure",
    "ChildBudgetReservation",
    "ChildBudgetReservationFailure",
    "ChildDurableSourceHead",
    "ChildCompletionReceipt",
    "ChildCompletionReport",
    "ChildCompletionSource",
    "ChildDispatchReceipt",
    "ChildModelArtifactHandle",
    "ChildModelInputPayload",
    "ChildModelToolDescriptor",
    "ChildToolCall",
    "ChildToolExecutionPort",
    "ChildToolIntent",
    "ChildTurn",
    "ChildTurnAction",
    "ChildTurnProtocolError",
    "ChildTurnTranscript",
    "ChildArtifactAuthorityPort",
    "ChildAuthorizationVerifierPort",
    "ChildCurrentTimeAuthorityPort",
    "ChildFuseReconciliationAuthorization",
    "ChildModelRoute",
    "ChildInputEnvelope",
    "ChildRuntimeCancelReceipt",
    "ChildRuntimeCleanupReceipt",
    "ChildRuntimeLaunchAbortReason",
    "ChildRuntimeLaunchAbortReceipt",
    "ChildRuntimeLaunchNotExecutedError",
    "ChildRuntimeContext",
    "ChildRuntimeLaunchRequest",
    "ChildRuntimeLease",
    "ChildRuntimeObservation",
    "ChildRuntimeObservationState",
    "ChildRuntimePort",
    "ChildResultConsumeAuthorization",
    "ChildSlotReservation",
    "ChildSpawnAuthorization",
    "ChildSpawnRequest",
    "ChildTranchePort",
    "ChildWaitOutcome",
    "child_turn_correction_message",
    "parse_child_turn",
]
