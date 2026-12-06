from __future__ import annotations

import json
from typing import Any

from jsonschema import Draft202012Validator
from pydantic import Field, model_validator

from .capability import ToolExecutionResult, canonical_json_hash
from .common import ContractModel, ExecutionId, InvocationId, RunId
from .run import HubRunStatus
from .work_thread import LogicalWorkThreadRef


class ManagedSkillChildRequest(ContractModel):
    """Bounded business input; runtime authority is deliberately absent."""

    request_id: str = Field(min_length=1, max_length=256)
    binding_ref: str = Field(min_length=1, max_length=256)
    version: str = Field(min_length=1, max_length=128)
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    instructions: str = Field(min_length=1, max_length=65_536)
    materials: dict[str, str] = Field(default_factory=dict, max_length=64)
    input_value: dict[str, Any] = Field(default_factory=dict)
    input_schema: dict[str, Any]
    output_schema: dict[str, Any]
    parent_protocol_invocation_id: str = Field(min_length=1, max_length=256)
    node_id: str = Field(min_length=1, max_length=256)
    node_attempt: int = Field(ge=1, le=10_000)
    # Only the original typed Skill owner attaches this immutable locator.
    skill_candidate_id: str | None = Field(default=None, pattern=r"^tool_[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_input(self) -> "ManagedSkillChildRequest":
        for schema in (self.input_schema, self.output_schema):
            Draft202012Validator.check_schema(schema)
        Draft202012Validator(self.input_schema).validate(self.input_value)
        encoded = json.dumps(self._fingerprint_body(), ensure_ascii=False).encode("utf-8")
        if len(encoded) > 196_608:
            raise ValueError("managed Skill input exceeds its bounded text profile")
        return self

    def fingerprint(self) -> str:
        return canonical_json_hash(self._fingerprint_body())

    def _fingerprint_body(self) -> dict[str, Any]:
        return self.model_dump(mode="json", exclude={"skill_candidate_id"} if self.skill_candidate_id is None else set())


class ManagedChildBinding(ContractModel):
    """Host-only binding persisted atomically with the actual child Run."""

    request: ManagedSkillChildRequest
    correlation_id: str = Field(min_length=1, max_length=256)
    parent_run_id: RunId
    parent_invocation_id: InvocationId
    parent_execution_id: ExecutionId
    admitted_generation: int = Field(ge=1)
    budget_owner_run_id: RunId
    parent_work_thread: LogicalWorkThreadRef | None = None
    principal_id: str | None = None
    permission_group_id: str | None = None
    governance_revision: int | None = Field(default=None, ge=1)

    @model_validator(mode="after")
    def validate_person(self) -> "ManagedChildBinding":
        present = tuple(value is not None for value in (
            self.principal_id, self.permission_group_id, self.governance_revision,
        ))
        if any(present) and not all(present):
            raise ValueError("managed caller identity must be a complete original binding")
        return self


class ManagedChildModelReceipt(ContractModel):
    invocation_id: InvocationId
    budget_reservation_id: str | None = None
    channel_id: str = Field(min_length=1)
    model_id: str = Field(min_length=1)
    usage: dict[str, int] = Field(default_factory=dict)
    final_text: str | None = Field(default=None, max_length=65_536)


class ManagedChildRunEvidence(ContractModel):
    model_receipts: tuple[ManagedChildModelReceipt, ...] = Field(default_factory=tuple, max_length=256)
    tool_receipts: tuple[ToolExecutionResult, ...] = Field(default_factory=tuple, max_length=512)

    def merge(self, other: "ManagedChildRunEvidence") -> "ManagedChildRunEvidence":
        models = {item.invocation_id: item for item in self.model_receipts}
        tools = {item.execution_id: item for item in self.tool_receipts}
        for target, incoming, identity in (
            (models, other.model_receipts, "invocation_id"),
            (tools, other.tool_receipts, "execution_id"),
        ):
            for item in incoming:
                key = getattr(item, identity)
                if key in target and target[key] != item:
                    raise ValueError("managed child receipt identity was reused with different evidence")
                target[key] = item
        return ManagedChildRunEvidence(model_receipts=tuple(models.values()), tool_receipts=tuple(tools.values()))


class ManagedChildAdmission(ContractModel):
    request_id: str
    correlation_id: str
    parent_run_id: RunId
    parent_execution_id: ExecutionId
    child_run_id: RunId
    logical_work_thread: LogicalWorkThreadRef | None = None
    current_status: HubRunStatus
    duplicate: bool = False


class ManagedChildTerminalReceipt(ContractModel):
    receipt_id: str
    request_id: str
    correlation_id: str
    parent_run_id: RunId
    parent_execution_id: ExecutionId
    child_run_id: RunId
    child_revision: int = Field(ge=0)
    actual_status: HubRunStatus
    outcome: str
    output: Any = None
    error: str | None = None
    model_receipts: tuple[ManagedChildModelReceipt, ...] = ()
    tool_receipts: tuple[ToolExecutionResult, ...] = ()
    usage: dict[str, int] = Field(default_factory=dict)
