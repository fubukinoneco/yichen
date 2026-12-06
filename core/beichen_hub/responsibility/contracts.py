from __future__ import annotations

import json
from datetime import datetime
from enum import StrEnum
from typing import Annotated, Any, Literal
from uuid import uuid4

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StringConstraints,
    field_validator,
    model_validator,
)

from ..contracts.common import RunId, ensure_json_serializable, ensure_utc, utc_now


ResponsibilityId = Annotated[
    str, StringConstraints(pattern=r"^respbl_[0-9a-f]{32}$")
]
GoalId = Annotated[str, StringConstraints(pattern=r"^goal_[0-9a-f]{32}$")]
CheckpointId = Annotated[
    str, StringConstraints(pattern=r"^chk_[0-9a-f]{32}$")
]
ResponsibilityWaitId = Annotated[
    str, StringConstraints(pattern=r"^rwait_[0-9a-f]{32}$")
]
BudgetAccountId = Annotated[
    str, StringConstraints(pattern=r"^budget_[0-9a-f]{32}$")
]
BudgetGrantId = Annotated[
    str, StringConstraints(pattern=r"^grant_[0-9a-f]{32}$")
]
BudgetReservationId = Annotated[
    str, StringConstraints(pattern=r"^reserve_[0-9a-f]{32}$")
]
BudgetRenewalId = Annotated[
    str, StringConstraints(pattern=r"^renew_[0-9a-f]{32}$")
]
BudgetAdoptionId = Annotated[
    str, StringConstraints(pattern=r"^adopt_[0-9a-f]{32}$")
]
ResponsibilityCandidateId = Annotated[
    str, StringConstraints(pattern=r"^rcand_[0-9a-f]{32}$")
]
ResponsibilityCommandId = Annotated[
    str, StringConstraints(pattern=r"^rcmd_[0-9a-f]{32}$")
]
ResponsibilityConflictId = Annotated[
    str, StringConstraints(pattern=r"^rconf_[0-9a-f]{32}$")
]


def _new_id(prefix: str) -> str:
    return f"{prefix}_{uuid4().hex}"


def new_responsibility_id() -> ResponsibilityId:
    return _new_id("respbl")


def new_goal_id() -> GoalId:
    return _new_id("goal")


def new_checkpoint_id() -> CheckpointId:
    return _new_id("chk")


def new_responsibility_wait_id() -> ResponsibilityWaitId:
    return _new_id("rwait")


def new_budget_account_id() -> BudgetAccountId:
    return _new_id("budget")


def new_budget_grant_id() -> BudgetGrantId:
    return _new_id("grant")


def new_budget_reservation_id() -> BudgetReservationId:
    return _new_id("reserve")


def new_budget_renewal_id() -> BudgetRenewalId:
    return _new_id("renew")


def new_budget_adoption_id() -> BudgetAdoptionId:
    return _new_id("adopt")


def new_responsibility_candidate_id() -> ResponsibilityCandidateId:
    return _new_id("rcand")


def new_responsibility_command_id() -> ResponsibilityCommandId:
    return _new_id("rcmd")


def new_responsibility_conflict_id() -> ResponsibilityConflictId:
    return _new_id("rconf")


class ResponsibilityModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = "1.0"


class ResponsibilityStatus(StrEnum):
    ACTIVE = "active"
    WAITING_FOR_USER = "waiting_for_user"
    WAITING_FOR_TIME = "waiting_for_time"
    WAITING_FOR_EXTERNAL = "waiting_for_external"
    PAUSED = "paused"
    BLOCKED = "blocked"
    COMPLETED = "completed"
    SUPERSEDED = "superseded"
    CANCELLED = "cancelled"

    @property
    def terminal(self) -> bool:
        return self in {
            ResponsibilityStatus.COMPLETED,
            ResponsibilityStatus.SUPERSEDED,
            ResponsibilityStatus.CANCELLED,
        }


class ResponsibilityWaitKind(StrEnum):
    USER = "user"
    TIME = "time"
    EXTERNAL = "external"


class EffectState(StrEnum):
    OPEN = "open"
    CLOSED = "closed"
    UNCERTAIN = "uncertain"


class BudgetDimension(StrEnum):
    MODEL_INVOCATIONS = "model_invocations"
    MODEL_INPUT_TOKENS = "model_input_tokens"
    MODEL_OUTPUT_TOKENS = "model_output_tokens"
    COST_MICROUNITS = "cost_microunits"
    TOOL_CALLS = "tool_calls"
    TOOL_ACTIVE_MILLISECONDS = "tool_active_milliseconds"
    ACTIVE_MILLISECONDS = "active_milliseconds"
    RETRIES = "retries"
    PROACTIVE_CONTACTS = "proactive_contacts"


class BudgetOwnerKind(StrEnum):
    RESPONSIBILITY = "responsibility"
    RUN = "run"


class BudgetMeteringState(StrEnum):
    METERED = "metered"
    PARTIALLY_METERED = "partially_metered"
    NOT_METERED = "not_metered"


class BudgetReservationState(StrEnum):
    RESERVED = "reserved"
    SETTLED = "settled"
    RELEASED = "released"
    UNCERTAIN = "uncertain"


class BudgetRenewalOutcome(StrEnum):
    APPROVED = "approved"
    PARTIALLY_APPROVED = "partially_approved"
    REJECTED = "rejected"
    REQUIRES_USER = "requires_user"
    FUSED = "fused"


class MigrationCandidateStatus(StrEnum):
    PENDING_REVIEW = "pending_review"
    ACCEPTED = "accepted"
    REJECTED = "rejected"


class StableObjectReference(ResponsibilityModel):
    owner_module: str = Field(min_length=1, max_length=128)
    reference_kind: str = Field(min_length=1, max_length=128)
    reference_id: str = Field(min_length=1, max_length=512)
    version_id: str | None = Field(default=None, min_length=1, max_length=256)

    def identity(self) -> tuple[str, str, str, str | None]:
        return (
            self.owner_module,
            self.reference_kind,
            self.reference_id,
            self.version_id,
        )


class EvidenceReference(StableObjectReference):
    content_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    reader_capability: str = Field(min_length=1, max_length=256)


class SuccessCriterion(ResponsibilityModel):
    criterion_id: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
    statement: str = Field(min_length=1, max_length=4_096)
    evidence_required: bool = True
    user_acceptance_required: bool = False

    @field_validator("statement")
    @classmethod
    def validate_statement(cls, value: str) -> str:
        if value != value.strip():
            raise ValueError("criterion statement cannot have outer whitespace")
        return value


class GoalRevision(ResponsibilityModel):
    goal_id: GoalId = Field(default_factory=new_goal_id)
    responsibility_id: ResponsibilityId
    revision: int = Field(ge=1)
    summary: str = Field(min_length=1, max_length=4_096)
    criteria: tuple[SuccessCriterion, ...] = Field(min_length=1, max_length=128)
    source_references: tuple[StableObjectReference, ...] = Field(
        default=(), max_length=64
    )
    authorization_reference: StableObjectReference | None = None
    change_reason: str | None = Field(default=None, min_length=1, max_length=2_048)
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_goal(self) -> "GoalRevision":
        criterion_ids = [criterion.criterion_id for criterion in self.criteria]
        if len(criterion_ids) != len(set(criterion_ids)):
            raise ValueError("goal criterion IDs must be unique")
        return self


class EffectReference(ResponsibilityModel):
    effect: StableObjectReference
    state: EffectState
    observed_at: datetime = Field(default_factory=utc_now)
    observation_reference: EvidenceReference | None = None

    @field_validator("observed_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_observation(self) -> "EffectReference":
        if self.state == EffectState.CLOSED and self.observation_reference is None:
            raise ValueError("a closed effect requires observation evidence")
        return self


class ResponsibilitySnapshot(ResponsibilityModel):
    responsibility_id: ResponsibilityId = Field(default_factory=new_responsibility_id)
    revision: int = Field(default=1, ge=1)
    status: ResponsibilityStatus = ResponsibilityStatus.ACTIVE
    title: str = Field(min_length=1, max_length=512)
    summary: str = Field(min_length=1, max_length=4_096)
    goal_id: GoalId
    goal_revision: int = Field(ge=1)
    latest_checkpoint_id: CheckpointId | None = None
    checkpoint_sequence: int = Field(default=0, ge=0)
    active_wait_id: ResponsibilityWaitId | None = None
    active_run_id: RunId | None = None
    budget_account_id: BudgetAccountId
    parent_responsibility_id: ResponsibilityId | None = None
    source_references: tuple[StableObjectReference, ...] = Field(
        default=(), max_length=64
    )
    effects: tuple[EffectReference, ...] = Field(default=(), max_length=64)
    state_reason: str | None = Field(default=None, min_length=1, max_length=4_096)
    successor_responsibility_id: ResponsibilityId | None = None
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)
    terminal_at: datetime | None = None

    @field_validator("created_at", "updated_at", "terminal_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_snapshot(self) -> "ResponsibilitySnapshot":
        if self.updated_at < self.created_at:
            raise ValueError("responsibility update time cannot move backwards")
        if self.checkpoint_sequence == 0 and self.latest_checkpoint_id is not None:
            raise ValueError("a responsibility without checkpoint history cannot cite one")
        waiting_status = {
            ResponsibilityStatus.WAITING_FOR_USER,
            ResponsibilityStatus.WAITING_FOR_TIME,
            ResponsibilityStatus.WAITING_FOR_EXTERNAL,
        }
        if (self.status in waiting_status) != (self.active_wait_id is not None):
            raise ValueError("waiting state and active wait reference must align")
        if self.status.terminal != (self.terminal_at is not None):
            raise ValueError("terminal state and terminal time must align")
        if self.status != ResponsibilityStatus.ACTIVE and self.active_run_id is not None:
            raise ValueError("only an active responsibility may own an active Run")
        if self.status == ResponsibilityStatus.SUPERSEDED:
            if self.successor_responsibility_id is None:
                raise ValueError("superseded responsibility requires a successor")
        elif self.successor_responsibility_id is not None:
            raise ValueError("successor is valid only for superseded state")
        effect_ids = [effect.effect.identity() for effect in self.effects]
        if len(effect_ids) != len(set(effect_ids)):
            raise ValueError("responsibility effect references must be unique")
        return self

    @property
    def has_unclosed_effects(self) -> bool:
        return any(
            effect.state in {EffectState.OPEN, EffectState.UNCERTAIN}
            for effect in self.effects
        )


class CriterionProgress(ResponsibilityModel):
    criterion_id: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
    summary: str = Field(min_length=1, max_length=2_048)
    evidence_references: tuple[EvidenceReference, ...] = Field(
        default=(), max_length=64
    )


class ResponsibilityCheckpoint(ResponsibilityModel):
    checkpoint_id: CheckpointId = Field(default_factory=new_checkpoint_id)
    responsibility_id: ResponsibilityId
    sequence: int = Field(ge=1)
    goal_revision: int = Field(ge=1)
    run_id: RunId | None = None
    summary: str = Field(min_length=1, max_length=4_096)
    progress: tuple[str, ...] = Field(default=(), max_length=64)
    criterion_progress: tuple[CriterionProgress, ...] = Field(
        default=(), max_length=128
    )
    evidence_references: tuple[EvidenceReference, ...] = Field(
        default=(), max_length=64
    )
    open_questions: tuple[str, ...] = Field(default=(), max_length=64)
    next_steps: tuple[str, ...] = Field(default=(), max_length=64)
    operation_fingerprints: tuple[str, ...] = Field(default=(), max_length=128)
    progress_signature: str = Field(pattern=r"^[0-9a-f]{64}$")
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("progress", "open_questions", "next_steps")
    @classmethod
    def validate_text_items(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if any(not item or item != item.strip() or len(item) > 2_048 for item in value):
            raise ValueError("checkpoint text items must be bounded and normalized")
        return value

    @field_validator("operation_fingerprints")
    @classmethod
    def validate_fingerprints(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if any(len(item) != 64 or any(ch not in "0123456789abcdef" for ch in item) for item in value):
            raise ValueError("operation fingerprints must be sha256 values")
        if len(value) != len(set(value)):
            raise ValueError("operation fingerprints must be unique")
        return value

    def utf8_size(self) -> int:
        return len(
            json.dumps(
                self.model_dump(mode="json"),
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        )


class ResponsibilityWait(ResponsibilityModel):
    wait_id: ResponsibilityWaitId = Field(default_factory=new_responsibility_wait_id)
    responsibility_id: ResponsibilityId
    responsibility_revision: int = Field(ge=1)
    kind: ResponsibilityWaitKind
    owner_module: str = Field(min_length=1, max_length=128)
    subject_reference: StableObjectReference | None = None
    expected_receipt_kind: str = Field(min_length=1, max_length=128)
    resume_summary: str = Field(min_length=1, max_length=2_048)
    checkpoint_id: CheckpointId
    run_id: RunId | None = None
    user_message: str | None = Field(default=None, min_length=1, max_length=2_048)
    not_before: datetime | None = None
    expires_at: datetime | None = None
    review_at: datetime | None = None
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("not_before", "expires_at", "review_at", "created_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_wait(self) -> "ResponsibilityWait":
        if self.expires_at is not None and self.expires_at <= self.created_at:
            raise ValueError("wait expiry must be later than creation")
        if (
            self.not_before is not None
            and self.expires_at is not None
            and self.expires_at <= self.not_before
        ):
            raise ValueError("wait expiry must be later than not-before")
        if self.kind == ResponsibilityWaitKind.TIME and self.not_before is None:
            raise ValueError("time wait requires not_before")
        return self


class ResponsibilityWaitClosure(ResponsibilityModel):
    wait_id: ResponsibilityWaitId
    responsibility_id: ResponsibilityId
    receipt_kind: str = Field(min_length=1, max_length=128)
    subject_reference: StableObjectReference | None = None
    receipt_reference: EvidenceReference
    closed_at: datetime = Field(default_factory=utc_now)

    @field_validator("closed_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponsibilityRunLink(ResponsibilityModel):
    responsibility_id: ResponsibilityId
    run_id: RunId
    start_checkpoint_id: CheckpointId | None = None
    grant_id: BudgetGrantId
    linked_at: datetime = Field(default_factory=utc_now)

    @field_validator("linked_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponsibilityRunClosure(ResponsibilityModel):
    responsibility_id: ResponsibilityId
    run_id: RunId
    terminal_status: str = Field(min_length=1, max_length=64)
    end_checkpoint_id: CheckpointId
    unresolved_effects: tuple[EffectReference, ...] = Field(default=(), max_length=64)
    closed_at: datetime = Field(default_factory=utc_now)

    @field_validator("closed_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


BudgetVector = dict[BudgetDimension, int]


def validate_budget_vector(
    value: BudgetVector,
    *,
    allow_zero: bool,
    field_name: str,
) -> BudgetVector:
    if not value:
        raise ValueError(f"{field_name} cannot be empty")
    minimum = 0 if allow_zero else 1
    if any(isinstance(amount, bool) or amount < minimum for amount in value.values()):
        raise ValueError(f"{field_name} contains an invalid amount")
    return value


class BudgetAccountSnapshot(ResponsibilityModel):
    account_id: BudgetAccountId = Field(default_factory=new_budget_account_id)
    owner_kind: BudgetOwnerKind
    owner_id: str = Field(min_length=1, max_length=128)
    revision: int = Field(default=1, ge=1)
    metering_state: BudgetMeteringState = BudgetMeteringState.PARTIALLY_METERED
    hard_limits: BudgetVector = Field(default_factory=dict)
    granted: BudgetVector = Field(default_factory=dict)
    reserved: BudgetVector = Field(default_factory=dict)
    consumed: BudgetVector = Field(default_factory=dict)
    overrun: BudgetVector = Field(default_factory=dict)
    no_progress_windows: int = Field(default=0, ge=0)
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("hard_limits", "granted", "reserved", "consumed", "overrun")
    @classmethod
    def validate_vectors(cls, value: BudgetVector, info: Any) -> BudgetVector:
        if not value:
            return value
        return validate_budget_vector(
            value,
            allow_zero=True,
            field_name=info.field_name,
        )

    @model_validator(mode="after")
    def validate_account(self) -> "BudgetAccountSnapshot":
        if self.updated_at < self.created_at:
            raise ValueError("budget update time cannot move backwards")
        dimensions = (
            set(self.hard_limits)
            | set(self.granted)
            | set(self.reserved)
            | set(self.consumed)
            | set(self.overrun)
        )
        for dimension in dimensions:
            granted = self.granted.get(dimension, 0)
            use = self.reserved.get(dimension, 0) + self.consumed.get(dimension, 0)
            expected_overrun = max(0, use - granted)
            if self.overrun.get(dimension, 0) != expected_overrun:
                raise ValueError("budget overrun must exactly describe use beyond grant")
            hard = self.hard_limits.get(dimension)
            if hard is not None and granted > hard:
                raise ValueError("granted budget cannot exceed its hard limit")
        return self


class BudgetGrant(ResponsibilityModel):
    grant_id: BudgetGrantId = Field(default_factory=new_budget_grant_id)
    account_id: BudgetAccountId
    run_id: RunId
    amounts: BudgetVector
    reason: str = Field(min_length=1, max_length=2_048)
    renewal_id: BudgetRenewalId | None = None
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("amounts")
    @classmethod
    def validate_amounts(cls, value: BudgetVector) -> BudgetVector:
        return validate_budget_vector(value, allow_zero=False, field_name="amounts")

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class BudgetReservation(ResponsibilityModel):
    reservation_id: BudgetReservationId = Field(
        default_factory=new_budget_reservation_id
    )
    account_id: BudgetAccountId
    grant_id: BudgetGrantId
    run_id: RunId
    operation_fingerprint: str = Field(pattern=r"^[0-9a-f]{64}$")
    requested: BudgetVector
    status: BudgetReservationState = BudgetReservationState.RESERVED
    actual: BudgetVector = Field(default_factory=dict)
    reconciliation_reference: EvidenceReference | None = None
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("requested")
    @classmethod
    def validate_requested(cls, value: BudgetVector) -> BudgetVector:
        return validate_budget_vector(value, allow_zero=False, field_name="requested")

    @field_validator("actual")
    @classmethod
    def validate_actual(cls, value: BudgetVector) -> BudgetVector:
        if not value:
            return value
        return validate_budget_vector(value, allow_zero=True, field_name="actual")

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_reservation(self) -> "BudgetReservation":
        if self.updated_at < self.created_at:
            raise ValueError("reservation update time cannot move backwards")
        if self.status != BudgetReservationState.SETTLED and self.actual:
            raise ValueError("only a settled reservation may contain actual usage")
        if (
            self.reconciliation_reference is not None
            and self.status
            not in {BudgetReservationState.SETTLED, BudgetReservationState.RELEASED}
        ):
            raise ValueError("only a reconciled reservation may cite reconciliation evidence")
        return self


class BudgetRenewalRequest(ResponsibilityModel):
    renewal_id: BudgetRenewalId = Field(default_factory=new_budget_renewal_id)
    account_id: BudgetAccountId
    run_id: RunId
    checkpoint_id: CheckpointId | None = None
    requested: BudgetVector
    progress_signature: str = Field(pattern=r"^[0-9a-f]{64}$")
    progress_summary: str = Field(min_length=1, max_length=4_096)
    evidence_references: tuple[EvidenceReference, ...] = Field(
        default=(), max_length=64
    )
    alternatives: tuple[str, ...] = Field(default=(), max_length=32)
    requires_user_approval: bool = False
    has_uncertain_effect: bool = False
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("requested")
    @classmethod
    def validate_requested(cls, value: BudgetVector) -> BudgetVector:
        return validate_budget_vector(value, allow_zero=False, field_name="requested")

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class BudgetRenewalDecision(ResponsibilityModel):
    renewal_id: BudgetRenewalId
    outcome: BudgetRenewalOutcome
    approved: BudgetVector = Field(default_factory=dict)
    reason_codes: tuple[str, ...] = Field(min_length=1, max_length=32)
    decided_at: datetime = Field(default_factory=utc_now)

    @field_validator("approved")
    @classmethod
    def validate_approved(cls, value: BudgetVector) -> BudgetVector:
        if not value:
            return value
        return validate_budget_vector(value, allow_zero=False, field_name="approved")

    @field_validator("decided_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_decision(self) -> "BudgetRenewalDecision":
        grants = {
            BudgetRenewalOutcome.APPROVED,
            BudgetRenewalOutcome.PARTIALLY_APPROVED,
        }
        if (self.outcome in grants) != bool(self.approved):
            raise ValueError("renewal outcome and approved budget must align")
        return self


class BudgetRenewalRecord(ResponsibilityModel):
    request: BudgetRenewalRequest
    decision: BudgetRenewalDecision
    grant_id: BudgetGrantId | None = None


class RunBudgetObservation(ResponsibilityModel):
    """Advisory account balance and usage attributed to the supplied grant."""

    account: BudgetAccountSnapshot
    grant_available: BudgetVector
    account_available: BudgetVector
    last_renewal: BudgetRenewalOutcome | None = None
    uncertain_reservation: bool = False


class BudgetLedgerEntry(ResponsibilityModel):
    entry_id: int = Field(ge=1)
    account_id: BudgetAccountId
    run_id: RunId
    reservation_id: BudgetReservationId | None = None
    entry_kind: str = Field(min_length=1, max_length=128)
    dimension: BudgetDimension
    amount: int
    command_id: ResponsibilityCommandId
    created_at: datetime

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class BudgetAdoptionReceipt(ResponsibilityModel):
    adoption_id: BudgetAdoptionId = Field(default_factory=new_budget_adoption_id)
    run_id: RunId
    source_account_id: BudgetAccountId
    responsibility_id: ResponsibilityId
    target_account_id: BudgetAccountId
    transferred_consumed: BudgetVector
    source_revision: int = Field(ge=1)
    target_previous_revision: int = Field(ge=1)
    target_new_revision: int = Field(ge=2)
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("transferred_consumed")
    @classmethod
    def validate_consumed(cls, value: BudgetVector) -> BudgetVector:
        if not value:
            return value
        return validate_budget_vector(
            value,
            allow_zero=True,
            field_name="transferred_consumed",
        )

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class CriterionSatisfaction(ResponsibilityModel):
    criterion_id: str = Field(pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
    summary: str = Field(min_length=1, max_length=2_048)
    evidence_references: tuple[EvidenceReference, ...] = Field(
        default=(), max_length=64
    )
    user_acceptance_reference: EvidenceReference | None = None


class CompletionProposal(ResponsibilityModel):
    responsibility_id: ResponsibilityId
    expected_revision: int = Field(ge=1)
    checkpoint_id: CheckpointId
    goal_revision: int = Field(ge=1)
    satisfactions: tuple[CriterionSatisfaction, ...] = Field(
        min_length=1, max_length=128
    )
    summary: str = Field(min_length=1, max_length=4_096)


class BlockedProposal(ResponsibilityModel):
    responsibility_id: ResponsibilityId
    expected_revision: int = Field(ge=1)
    checkpoint_id: CheckpointId
    blocker: str = Field(min_length=1, max_length=4_096)
    attempted_paths: tuple[str, ...] = Field(min_length=1, max_length=64)
    evidence_references: tuple[EvidenceReference, ...] = Field(
        min_length=1, max_length=64
    )
    resume_condition: str = Field(min_length=1, max_length=4_096)
    user_explanation: str = Field(min_length=1, max_length=4_096)


class ResponsibilityCommandReceipt(ResponsibilityModel):
    command_id: ResponsibilityCommandId = Field(
        default_factory=new_responsibility_command_id
    )
    producer_id: str = Field(min_length=1, max_length=128)
    idempotency_key: str = Field(min_length=1, max_length=512)
    command_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    operation: str = Field(min_length=1, max_length=128)
    responsibility_id: ResponsibilityId | None = None
    previous_revision: int | None = Field(default=None, ge=0)
    new_revision: int | None = Field(default=None, ge=1)
    result_reference: StableObjectReference | None = None
    committed_at: datetime = Field(default_factory=utc_now)

    @field_validator("committed_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponsibilityConflict(ResponsibilityModel):
    conflict_id: ResponsibilityConflictId = Field(
        default_factory=new_responsibility_conflict_id
    )
    producer_id: str = Field(min_length=1, max_length=128)
    idempotency_key: str = Field(min_length=1, max_length=512)
    original_command_id: ResponsibilityCommandId
    original_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    attempted_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    observed_at: datetime = Field(default_factory=utc_now)

    @field_validator("observed_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponsibilityMutationResult(ResponsibilityModel):
    snapshot: ResponsibilitySnapshot | None = None
    receipt: ResponsibilityCommandReceipt
    duplicate: bool = False


class BudgetMutationResult(ResponsibilityModel):
    account: BudgetAccountSnapshot
    receipt: ResponsibilityCommandReceipt
    duplicate: bool = False
    grant: BudgetGrant | None = None
    reservation: BudgetReservation | None = None
    renewal_decision: BudgetRenewalDecision | None = None
    adoption: BudgetAdoptionReceipt | None = None


class ResponsibilityRevisionRecord(ResponsibilityModel):
    responsibility_id: ResponsibilityId
    revision: int = Field(ge=1)
    operation: str = Field(min_length=1, max_length=128)
    snapshot: ResponsibilitySnapshot
    details: dict[str, Any] = Field(default_factory=dict)
    created_at: datetime

    @field_validator("created_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponsibilityMigrationCandidate(ResponsibilityModel):
    candidate_id: ResponsibilityCandidateId = Field(
        default_factory=new_responsibility_candidate_id
    )
    source_reference: StableObjectReference
    reason: str = Field(min_length=1, max_length=4_096)
    proposed_title: str = Field(min_length=1, max_length=512)
    proposed_goal: str = Field(min_length=1, max_length=4_096)
    status: MigrationCandidateStatus = MigrationCandidateStatus.PENDING_REVIEW
    review_reference: StableObjectReference | None = None
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_candidate(self) -> "ResponsibilityMigrationCandidate":
        if self.updated_at < self.created_at:
            raise ValueError("candidate update time cannot move backwards")
        reviewed = self.status != MigrationCandidateStatus.PENDING_REVIEW
        if reviewed != (self.review_reference is not None):
            raise ValueError("candidate status and review reference must align")
        return self


class ResponsibilityMigrationMutationResult(ResponsibilityModel):
    candidate: ResponsibilityMigrationCandidate
    receipt: ResponsibilityCommandReceipt
    duplicate: bool = False


class ResponsibilityDamageDescriptor(ResponsibilityModel):
    responsibility_id: str = Field(min_length=1, max_length=128)
    status_hint: str | None = Field(default=None, max_length=64)
    revision_hint: int | None = Field(default=None, ge=0)
    expected_payload_hash: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{64}$"
    )
    error_code: str
    error_summary: str = Field(min_length=1, max_length=2_048)


class ResponsibilityPage(ResponsibilityModel):
    items: tuple[ResponsibilitySnapshot | ResponsibilityDamageDescriptor, ...]
    next_cursor: str | None = None
    has_more: bool


class ResponsibilityRecoverySnapshot(ResponsibilityModel):
    runnable: tuple[ResponsibilityId, ...] = ()
    active_runs: tuple[ResponsibilityId, ...] = ()
    waiting: tuple[ResponsibilityId, ...] = ()
    satisfied_waits: tuple[ResponsibilityWaitId, ...] = ()
    expired_waits: tuple[ResponsibilityWaitId, ...] = ()
    review_due_waits: tuple[ResponsibilityWaitId, ...] = ()
    paused: tuple[ResponsibilityId, ...] = ()
    blocked: tuple[ResponsibilityId, ...] = ()
    active_run_mismatches: tuple[ResponsibilityId, ...] = ()
    uncertain_reservations: tuple[BudgetReservationId, ...] = ()
    budget_overrun_accounts: tuple[BudgetAccountId, ...] = ()
    damaged_budget_records: tuple[str, ...] = ()
    damaged: tuple[str, ...] = ()
    inspected_at: datetime = Field(default_factory=utc_now)

    @field_validator("inspected_at")
    @classmethod
    def validate_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponsibilityHealth(ResponsibilityModel):
    status: Literal["healthy", "degraded", "stopped"]
    recovery: ResponsibilityRecoverySnapshot | None = None
    last_error: str | None = None


def json_safe_metadata(value: dict[str, Any]) -> dict[str, Any]:
    return ensure_json_serializable(value, field_name="metadata")
