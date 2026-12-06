from __future__ import annotations

from datetime import datetime
from enum import StrEnum

from pydantic import Field, field_validator, model_validator

from .common import (
    ContractModel,
    LogicalWorkThreadId,
    RunId,
    ensure_utc,
    new_logical_work_thread_id,
    utc_now,
)


class LogicalWorkThreadStatus(StrEnum):
    """M01-owned lifecycle for one durable unit of Beichen work."""

    THREAD_CREATING = "THREAD_CREATING"
    READY = "READY"
    ACTIVE = "ACTIVE"
    PARKED = "PARKED"
    CLOSING = "CLOSING"
    RELEASED = "RELEASED"


class LedgerLifecycleOperation(StrEnum):
    CREATE = "create"
    DESTROY = "destroy"


class LedgerLifecycleOutboxStatus(StrEnum):
    PENDING = "pending"
    ACKNOWLEDGED = "acknowledged"


class LogicalWorkThreadTerminalKind(StrEnum):
    """Host-authorized terminal outcomes for a released work thread."""

    GOAL_COMPLETED = "goal_completed"
    AUTHORIZED_CANCELLATION = "authorized_cancellation"
    HANDOFF_COMPLETED = "handoff_completed"


class LogicalWorkThreadChildWorkKind(StrEnum):
    """Durable work owned by a logical work thread but executed elsewhere."""

    WORKBENCH_CALLBACK = "workbench_callback"
    MANAGED_RUN = "managed_run"


class LogicalWorkThreadChildWorkStatus(StrEnum):
    """A non-terminal child always blocks logical thread release."""

    REGISTERED = "registered"
    ACTIVE = "active"
    TERMINAL = "terminal"

    @property
    def terminal(self) -> bool:
        return self == LogicalWorkThreadChildWorkStatus.TERMINAL


class LogicalWorkThreadRef(ContractModel):
    """The immutable identity M01 passes to M02; it is never a Run or lane id."""

    thread_id: LogicalWorkThreadId = Field(
        default_factory=new_logical_work_thread_id
    )
    generation: int = Field(default=1, ge=1)


class LogicalWorkThreadRecord(ContractModel):
    ref: LogicalWorkThreadRef
    status: LogicalWorkThreadStatus
    creation_pending: bool
    release_requested: bool = False
    created_by_run_id: RunId
    ledger_ready_receipt_id: str | None = Field(default=None, min_length=1)
    ledger_ready_revision: int | None = Field(default=None, ge=0)
    ledger_destroy_receipt_id: str | None = Field(default=None, min_length=1)
    ledger_destroy_revision: int | None = Field(default=None, ge=0)
    closing_fence: str | None = Field(default=None, min_length=1, max_length=512)
    release_reason: str | None = Field(default=None, min_length=1)
    revision: int = Field(ge=1)
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class LogicalWorkThreadTerminalProof(ContractModel):
    """A durable host-issued authorization to release one work-thread ledger.

    This is intentionally not a model-produced assertion. M01 persists the
    proof before it may be referenced by a destroy command, and M02 merely
    retains the immutable proof identity in its tombstone.
    """

    proof_id: str = Field(min_length=1, max_length=160)
    ref: LogicalWorkThreadRef
    source_run_id: RunId
    terminal_kind: LogicalWorkThreadTerminalKind
    host_receipt_id: str = Field(min_length=1, max_length=512)
    handoff_target_ref: LogicalWorkThreadRef | None = None
    handoff_acceptance_receipt_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=512,
    )
    issued_at: datetime = Field(default_factory=utc_now)

    @field_validator("issued_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_handoff_contract(self) -> "LogicalWorkThreadTerminalProof":
        handoff_fields = (
            self.handoff_target_ref,
            self.handoff_acceptance_receipt_id,
        )
        if self.terminal_kind == LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED:
            if any(value is None for value in handoff_fields):
                raise ValueError(
                    "handoff terminal proofs require a target and acceptance receipt"
                )
            if self.handoff_target_ref == self.ref:
                raise ValueError("a work thread cannot hand off to itself")
            return self
        if any(value is not None for value in handoff_fields):
            raise ValueError("only handoff terminal proofs may carry handoff data")
        return self


class LogicalWorkThreadTerminalAuthorization(ContractModel):
    """Durable host fact from which M01 alone may derive a terminal proof."""

    authorization_id: str = Field(min_length=1, max_length=160)
    ref: LogicalWorkThreadRef
    source_run_id: RunId
    source_run_status: str = Field(min_length=1, max_length=32)
    source_run_revision: int = Field(ge=0)
    terminal_kind: LogicalWorkThreadTerminalKind
    host_receipt_id: str = Field(min_length=1, max_length=512)
    cancellation_reason: str | None = Field(default=None, min_length=1, max_length=2048)
    handoff_target_ref: LogicalWorkThreadRef | None = None
    handoff_target_run_id: RunId | None = None
    handoff_target_ledger_ready_receipt_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=512,
    )
    handoff_acceptance_receipt_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=512,
    )
    proof_id: str | None = Field(default=None, min_length=1, max_length=160)
    issued_at: datetime = Field(default_factory=utc_now)
    consumed_at: datetime | None = None

    @field_validator("issued_at", "consumed_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return None if value is None else ensure_utc(value)

    @model_validator(mode="after")
    def validate_authorization_contract(
        self,
    ) -> "LogicalWorkThreadTerminalAuthorization":
        handoff_fields = (
            self.handoff_target_ref,
            self.handoff_target_run_id,
            self.handoff_target_ledger_ready_receipt_id,
            self.handoff_acceptance_receipt_id,
        )
        if self.terminal_kind == LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED:
            if any(value is None for value in handoff_fields):
                raise ValueError(
                    "handoff terminal authorizations require a target Run and receipt"
                )
            if self.handoff_target_ref == self.ref:
                raise ValueError("a work thread cannot hand off to itself")
        elif any(value is not None for value in handoff_fields):
            raise ValueError("only handoff authorizations may carry handoff data")
        if self.terminal_kind == LogicalWorkThreadTerminalKind.AUTHORIZED_CANCELLATION:
            if self.source_run_status != "cancelled" or not self.cancellation_reason:
                raise ValueError(
                    "cancellation authorization requires a cancelled Run and reason"
                )
        elif self.cancellation_reason is not None:
            raise ValueError("only cancellation authorizations may carry a reason")
        return self


class LogicalWorkThreadChildWork(ContractModel):
    """One durable child ownership link used by the release readiness gate."""

    child_work_id: str = Field(min_length=1, max_length=160)
    ref: LogicalWorkThreadRef
    owner_run_id: RunId
    kind: LogicalWorkThreadChildWorkKind
    child_key: str = Field(min_length=1, max_length=256)
    status: LogicalWorkThreadChildWorkStatus
    managed_run_id: RunId | None = None
    registered_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)
    terminal_at: datetime | None = None
    revision: int = Field(ge=1)

    @field_validator("registered_at", "updated_at", "terminal_at")
    @classmethod
    def validate_child_time(cls, value: datetime | None) -> datetime | None:
        return None if value is None else ensure_utc(value)

    @model_validator(mode="after")
    def validate_child_contract(self) -> "LogicalWorkThreadChildWork":
        if self.kind == LogicalWorkThreadChildWorkKind.MANAGED_RUN:
            if self.managed_run_id is None or self.child_key != self.managed_run_id:
                raise ValueError("managed child work must retain its child Run id")
        elif self.managed_run_id is not None:
            raise ValueError("only managed child work may carry a child Run id")
        if self.status.terminal != (self.terminal_at is not None):
            raise ValueError("child terminal state and timestamp must agree")
        return self


class LedgerLifecycleOutbox(ContractModel):
    """An idempotent M01 command that M02 may consume synchronously or later.

    A create command has no destruction preconditions.  A destroy command is a
    single immutable compare-and-swap intent: M02 must use the expected ledger
    revision to enter closing, retain the fence in its tombstone, and return the
    post-closing (tombstone) revision in its receipt.
    """

    outbox_id: str = Field(min_length=1, max_length=160)
    ref: LogicalWorkThreadRef
    operation: LedgerLifecycleOperation
    source_run_id: RunId
    idempotency_key: str = Field(min_length=1, max_length=512)
    status: LedgerLifecycleOutboxStatus = LedgerLifecycleOutboxStatus.PENDING
    delivery_attempt_count: int = Field(default=0, ge=0)
    last_delivery_error: str | None = Field(default=None, min_length=1)
    receipt_id: str | None = Field(default=None, min_length=1)
    expected_ledger_revision: int | None = Field(default=None, ge=0)
    fencing_token: str | None = Field(default=None, min_length=1, max_length=512)
    terminal_kind: LogicalWorkThreadTerminalKind | None = None
    terminal_proof_id: str | None = Field(default=None, min_length=1, max_length=160)
    terminal_proof_receipt_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=512,
    )
    terminal_proof_source_run_id: RunId | None = None
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_operation_contract(self) -> "LedgerLifecycleOutbox":
        destroy_fields = (
            self.expected_ledger_revision,
            self.fencing_token,
            self.terminal_kind,
            self.terminal_proof_id,
            self.terminal_proof_receipt_id,
            self.terminal_proof_source_run_id,
        )
        if self.operation == LedgerLifecycleOperation.CREATE:
            if any(value is not None for value in destroy_fields):
                raise ValueError(
                    "create ledger commands cannot carry destroy preconditions"
                )
            return self
        if any(value is None for value in destroy_fields):
            raise ValueError(
                "destroy ledger commands require revision, fence, and a host terminal proof"
            )
        if self.source_run_id != self.terminal_proof_source_run_id:
            raise ValueError(
                "destroy ledger commands must be sourced by their terminal proof Run"
            )
        return self


class LedgerReadyReceipt(ContractModel):
    outbox_id: str = Field(min_length=1, max_length=160)
    ref: LogicalWorkThreadRef
    receipt_id: str = Field(min_length=1, max_length=512)
    ledger_revision: int = Field(ge=0)
    accepted_at: datetime = Field(default_factory=utc_now)

    @field_validator("accepted_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class LedgerDestroyReceipt(ContractModel):
    outbox_id: str = Field(min_length=1, max_length=160)
    ref: LogicalWorkThreadRef
    receipt_id: str = Field(min_length=1, max_length=512)
    ledger_revision: int = Field(ge=0)
    ledger_empty: bool
    fencing_token: str = Field(min_length=1, max_length=512)
    terminal_kind: LogicalWorkThreadTerminalKind
    terminal_proof_id: str = Field(min_length=1, max_length=160)
    terminal_proof_receipt_id: str = Field(min_length=1, max_length=512)
    terminal_proof_source_run_id: RunId
    destroyed_at: datetime = Field(default_factory=utc_now)

    @field_validator("destroyed_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)
