from __future__ import annotations

import hashlib
import logging
import time
from collections.abc import Callable, Mapping
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from enum import StrEnum
from types import MappingProxyType
from typing import TYPE_CHECKING, Any, Iterator, Literal, Protocol

from pydantic import BaseModel, Field, JsonValue, ValidationInfo, model_serializer, model_validator

if TYPE_CHECKING:
    from .step_result_phase import ProviderStepAccountingCandidate

from .admission import AdmissionSnapshot, AdmissionSnapshotPort
from .accepted_domain_payload import accepted_domain_payload, remember_domain_payload
from .artifacts import ArtifactStorePort
from .contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    BudgetDecision,
    BudgetVector,
    ChildAllocationProposal,
    ContinuationProposal,
    FrameworkBudgetProjection,
    FrameworkBudgetVector,
    FrameworkRemainingBudgetVector,
    StepOutcome,
    TaskLifecycleState,
    RequiredTrue,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .identity_contracts import AgentKind, REFERENCE_PATTERN
from .generated_digests import create_with_digests, set_or_check_digest
from .leases import (
    LeaseFence,
    _main_session_fenced_verification_scope,
    _main_session_fenced_verification_is_active,
    _verify_lease_renewal_suffix,
)
from .lifecycle import (
    _domain_fact_record,
    DomainEventRecord,
    DomainEventView,
    DomainMutationFact,
    LifecycleAuthorizationError,
    LifecycleConflictError,
    LifecycleView,
    PerTaskMutationProposal,
)
from .measurements import (
    EFFECT_ONLY_BUDGET_DIMENSIONS,
    FRAMEWORK_BUDGET_DIMENSIONS,
    BudgetMeasurement,
    ExplicitBudgetMeasurementVector,
    MeasuredBudgetVector,
    MeasurementContract,
    MeasurementProvenance,
    MeasurementSourceKind,
    MeasurementState,
    RemainingBudgetVector,
    UsageMeasurementBinding,
    UsageMeasurementBindingVerification,
)
from .progress import (
    PROGRESS_ASSESSMENT_EVENT,
    PROGRESS_OBSERVATION_EVENT,
    ProgressAssessment,
    ProgressAssessmentRecorded,
    ProgressDisposition,
    ProgressEvaluator,
    ProgressFailureClass,
    ProgressObservation,
    ProgressObservationBindingVerification,
    ProgressObservationRecorded,
    progress_event_registry,
)
from .planning import (
    B05DomainReader,
    B05EventCodec,
    ProgressProposal,
    latest_plan_revision,
)
from .steps import (
    CursorKind,
    ContinuationBudgetRequest,
    IncompleteStepGrantSnapshot,
    IncompleteStepGrantState,
    ProgressBudgetDecision,
    PreparedStepSnapshot,
    StepBudgetPredecessorFence,
    StepBudgetGrant,
    StepBudgetRequest,
    StepBudgetSettlementBinding,
    StepCursorEventData,
    StepClosureVerification,
    StepExecutionCursor,
    StepPreparedEventData,
    StepProjectionPreparedAuthorityRef,
    StepProjectionIntentEventData,
    StepProjectionAuthorityRef,
    StepPreparationPhaseAuthorityRef,
    projection_authority_matches_item,
    StepProjectionPreparedEventData,
    StepReservationLimits,
    UnpreparedStepGrantSettlement,
    UnpreparedStepGrantSettlementRequest,
    calculate_effective_context_limit,
    context_projection_request_from_intent,
    open_prepared_steps,
    projection_intent_items,
    step_budget_request_from_projection_prepared,
    step_prepared_event_artifact_refs,
    resolve_step_projection_authority,
)
from .context import ContextArtifactService
from .main_agent import B05DomainVerifier


B06_SCHEMA_VERSION: Literal["1.0"] = "1.0"
B06_AUTHORITY_REF = "workbench:v2:budget-governor"
B09_TOOL_USAGE_MEASUREMENT_VERIFIER_REF = (
    "workbench:v2:tool-usage-measurement-verifier"
)
ADMINISTRATIVE_FUSE_CONTROLLER_REF = "workbench:v2:control-emergency-fuse"
ROOT_OPENED_EVENT = "b06.budget.root_opened"
STEP_GRANT_EVENT = "b06.budget.step_grant_decided"
CONTINUATION_DECISION_EVENT = "b06.budget.continuation_decided"
RESERVATION_CREATED_EVENT = "b06.budget.reservation_created"
DISPATCH_RECORDED_EVENT = "b06.budget.dispatch_recorded"
USAGE_RECORDED_EVENT = "b06.budget.usage_recorded"
SETTLEMENT_RECORDED_EVENT = "b06.budget.settlement_recorded"
UNPUBLISHED_CHILD_COMPENSATED_EVENT = "b06.budget.unpublished_child_compensated"
CHILD_TRANCHE_RESERVATION_FAILED_EVENT = (
    "b06.budget.child_tranche_reservation_failed"
)
ATTEMPT_RESERVATION_FAILED_EVENT = "b06.budget.attempt_reservation_failed"
FUSE_ACTIVATED_EVENT = "b06.budget.fuse_activated"
UNPREPARED_STEP_GRANT_RECOVERY_AUTHORITY_REF = (
    "workbench:v2:unprepared-step-grant-recovery"
)
_SHA256_PATTERN = r"^[0-9a-f]{64}$"

_EFFECT_ONLY_DIMENSIONS = EFFECT_ONLY_BUDGET_DIMENSIONS


def _json_ready(value: object) -> JsonValue:
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json")
    if isinstance(value, Mapping):
        return {str(key): _json_ready(item) for key, item in value.items()}
    if isinstance(value, (tuple, list)):
        return [_json_ready(item) for item in value]
    if isinstance(value, StrEnum):
        return value.value
    if value is None or isinstance(value, (str, bool, int, float)):
        return value
    raise TypeError(f"value is not canonical JSON: {type(value).__name__}")


def _fields_sha256(values: Mapping[str, object]) -> str:
    return canonical_sha256(_json_ready(values))


def _is_unprepared_step_recovery_binding(
    binding: UsageMeasurementBinding | None,
) -> bool:
    return bool(
        binding is not None
        and binding.authority_ref == UNPREPARED_STEP_GRANT_RECOVERY_AUTHORITY_REF
        and binding.no_execution_evidence_ref is not None
        and binding.dispatch_ref is None
        and binding.effect_receipt_ref is None
    )


def _post_dispatch_not_started_binding_matches(
    *,
    disposition: SettlementDisposition,
    binding: UsageMeasurementBinding | None,
    dispatch: object | None,
) -> bool:
    return bool(
        disposition in _NOT_EXECUTED_DISPOSITIONS
        and binding is not None
        and dispatch is not None
        and binding.no_execution_evidence_ref is not None
        and binding.dispatch_ref == getattr(dispatch, "dispatch_ref", None)
        and binding.dispatch_sha256 == getattr(dispatch, "dispatch_sha256", None)
        and binding.effect_receipt_ref
        == getattr(dispatch, "effect_authorization_receipt_ref", None)
    )


def _is_verified_post_dispatch_not_started(
    *,
    disposition: SettlementDisposition,
    binding: UsageMeasurementBinding | None,
    verification: UsageMeasurementBindingVerification,
    dispatch: object | None,
) -> bool:
    return bool(
        _post_dispatch_not_started_binding_matches(
            disposition=disposition,
            binding=binding,
            dispatch=dispatch,
        )
        and verification.verifier_ref
        == B09_TOOL_USAGE_MEASUREMENT_VERIFIER_REF
        and binding is not None
        and verification.matches(binding)
    )


def _is_verified_provider_terminal_measurement(
    *,
    binding: UsageMeasurementBinding | None,
    verification: UsageMeasurementBindingVerification,
    reservation: BudgetReservation,
    dispatch: BudgetDispatchRecord | None,
) -> bool:
    from .provider_runtime import PROVIDER_ACCOUNTING_AUTHORITY_REF

    return bool(
        binding is not None
        and dispatch is not None
        and reservation.kind is ReservationKind.STEP
        and binding.authority_ref == PROVIDER_ACCOUNTING_AUTHORITY_REF
        and verification.verifier_ref == PROVIDER_ACCOUNTING_AUTHORITY_REF
        and verification.matches(binding)
        and binding.execution_id == reservation.execution_id
        and binding.reservation_id == reservation.reservation_id
        and binding.reservation_sha256 == reservation.reservation_sha256
        and binding.generation == reservation.generation
        and dispatch.binding_verification.effect_kind == "provider"
        and dispatch.binding_verification.authorized_generation == binding.generation
        and dispatch.binding_verification.reservation_sha256
        == reservation.reservation_sha256
        and dispatch.binding_verification.attempt_ref == binding.attempt_ref
        and binding.dispatch_ref == dispatch.dispatch_ref
        and binding.dispatch_sha256 == dispatch.dispatch_sha256
        and binding.effect_receipt_ref == dispatch.effect_authorization_receipt_ref
        and binding.no_execution_evidence_ref is None
        and all(
            item.authority_ref == PROVIDER_ACCOUNTING_AUTHORITY_REF
            and item.source_kind is MeasurementSourceKind.PROVIDER_RECEIPT
            and item.generation == binding.generation
            for item in binding.provenance
        )
    )


class B06Error(RuntimeError):
    code = "llm.workbench.v2.budget_error"


class B06DormantError(B06Error):
    code = "llm.workbench.v2.budget_dormant"


class B06ConflictError(B06Error):
    code = "llm.workbench.v2.budget_conflict"


class B06CorruptionError(B06Error):
    code = "llm.workbench.v2.budget_corruption"


class B06ChildTrancheRejectedError(B06ConflictError):
    code = "llm.workbench.v2.child_tranche_rejected"

    def __init__(self, failure: "ChildTrancheReservationFailureRecord") -> None:
        self.failure = failure
        super().__init__(f"Child tranche was durably rejected: {failure.reason.value}")


class B06AttemptReservationRejectedError(B06ConflictError):
    """Expected capacity refusal whose immutable B06 fact is already committed."""

    code = "llm.workbench.v2.attempt_reservation_rejected"

    def __init__(self, failure: "AttemptReservationFailureRecord") -> None:
        self.failure = failure
        super().__init__(
            f"Attempt reservation was durably rejected: {failure.reason.value}"
        )


class BudgetLimitVector(WorkbenchV2Contract):
    """Management-owned authorization and reservation limits."""

    wall_time_ms: int = Field(ge=0)
    active_time_ms: int = Field(ge=0)
    tool_cost_units: int = Field(ge=0)
    search_queries: int = Field(ge=0)
    page_reads: int = Field(ge=0)
    site_rate_units: int = Field(ge=0)
    model_retries: int = Field(ge=0)
    tool_retries: int = Field(ge=0)
    protocol_corrections: int = Field(ge=0)
    main_lease_ms: int = Field(ge=0)
    child_lease_ms: int = Field(ge=0)
    artifact_bytes: int = Field(ge=0)
    model_projection_bytes: int = Field(ge=0)
    ui_projection_bytes: int = Field(ge=0)
    step_working_set_bytes: int = Field(ge=0)
    database_write_bytes: int = Field(ge=0)

    @classmethod
    def zero(cls) -> "BudgetLimitVector":
        return cls(**dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 0))

    @classmethod
    def from_overrides(cls, **values: int) -> "BudgetLimitVector":
        unknown = set(values) - set(FRAMEWORK_BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(
                f"unknown or provider budget dimensions: {sorted(unknown)}"
            )
        payload = {
            field: values.get(field, 0) for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
        return cls(**payload)

    def is_zero(self) -> bool:
        return all(
            getattr(self, field) == 0 for field in FRAMEWORK_BUDGET_DIMENSIONS
        )


def _values(vector: BudgetLimitVector) -> dict[str, int]:
    return {
        field: getattr(vector, field) for field in FRAMEWORK_BUDGET_DIMENSIONS
    }


def _vector(values: Mapping[str, int]) -> BudgetLimitVector:
    return BudgetLimitVector(
        **{field: values[field] for field in FRAMEWORK_BUDGET_DIMENSIONS}
    )


def _add(left: BudgetLimitVector, right: BudgetLimitVector) -> BudgetLimitVector:
    return _vector(
        {
            field: getattr(left, field) + getattr(right, field)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _subtract(
    left: BudgetLimitVector,
    right: BudgetLimitVector,
    *,
    clamp: bool = False,
) -> BudgetLimitVector:
    values = {
        field: getattr(left, field) - getattr(right, field)
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    }
    if not clamp and any(value < 0 for value in values.values()):
        raise B06ConflictError("budget vector underflow")
    return _vector(
        {field: max(0, value) for field, value in values.items()}
    )


def _minimum(*vectors: BudgetLimitVector) -> BudgetLimitVector:
    return _vector(
        {
            field: min(getattr(vector, field) for vector in vectors)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _maximum(*vectors: BudgetLimitVector) -> BudgetLimitVector:
    return _vector(
        {
            field: max(getattr(vector, field) for vector in vectors)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def framework_only_step_reservation(
    template: BudgetLimitVector,
) -> BudgetLimitVector:
    """Project one management template into the only Step reservation shape."""

    if type(template) is not BudgetLimitVector:
        raise TypeError("Step reservation projection requires BudgetLimitVector")
    return template


def _less_equal(left: BudgetLimitVector, right: BudgetLimitVector) -> bool:
    return all(
        getattr(left, field) <= getattr(right, field)
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    )


def _remaining_known(vector: BudgetLimitVector) -> RemainingBudgetVector:
    return RemainingBudgetVector(
        **{
            field: BudgetMeasurement.known(getattr(vector, field))
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _known_lower_bound(vector: ExplicitBudgetMeasurementVector) -> BudgetLimitVector:
    return _vector(
        {
            field: (
                getattr(vector, field).value
                if getattr(vector, field).state is MeasurementState.KNOWN
                else 0
            )
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _budget_vector_to_limits(vector: BudgetVector) -> BudgetLimitVector:
    """Narrow B01 adapter; provider telemetry never creates authorization."""

    return BudgetLimitVector(
        wall_time_ms=vector.wall_time_ms,
        active_time_ms=vector.active_time_ms,
        tool_cost_units=vector.tool_cost_units,
        search_queries=vector.search_queries,
        page_reads=vector.page_reads,
        site_rate_units=vector.site_rate_units,
        model_retries=vector.model_retries,
        tool_retries=vector.tool_retries,
        protocol_corrections=vector.protocol_corrections,
        main_lease_ms=0,
        child_lease_ms=vector.child_lease_ms,
        artifact_bytes=vector.artifact_bytes,
        model_projection_bytes=vector.model_projection_bytes,
        ui_projection_bytes=0,
        step_working_set_bytes=vector.step_working_set_bytes,
        database_write_bytes=vector.database_write_bytes,
    )


def deterministic_child_tranche_from_step_limit(
    limit: BudgetLimitVector,
) -> BudgetVector:
    """Project one controller-owned Child tranche from one Step cap."""

    if type(limit) is not BudgetLimitVector:
        raise TypeError("Child tranche projection requires one exact Step limit")
    values = {
        field: getattr(limit, field)
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    }
    values.update(
        main_lease_ms=0,
        child_lease_ms=max(limit.child_lease_ms, limit.main_lease_ms),
        ui_projection_bytes=0,
    )
    return BudgetVector(**values)


def aggregate_child_tranches(
    tranches: tuple[BudgetVector, ...],
) -> BudgetLimitVector:
    """Aggregate already-approved Child tranches without creating authority."""

    if any(type(item) is not BudgetVector for item in tranches):
        raise TypeError("Child tranche aggregate contains a foreign vector")
    total = BudgetLimitVector.zero()
    for tranche in tranches:
        total = _add(total, _budget_vector_to_limits(tranche))
    return total


def aggregate_child_tranche_capacity(
    tranche: BudgetVector,
    *,
    count: int,
) -> BudgetLimitVector:
    """Scale one deterministic Child tranche for a managed slot capacity."""

    if (
        type(tranche) is not BudgetVector
        or type(count) is not int
        or count < 0
    ):
        raise TypeError("Child tranche capacity requires typed non-negative inputs")
    one = _budget_vector_to_limits(tranche)
    return BudgetLimitVector(
        **{
            field: getattr(one, field) * count
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def normalize_child_continuation_request(
    *,
    model_requested: BudgetVector,
    approved_child_tranches: tuple[BudgetVector, ...],
    current_soft: BudgetLimitVector,
) -> BudgetVector:
    """Request only missing parent authorization for approved Children."""

    if (
        type(model_requested) is not BudgetVector
        or type(current_soft) is not BudgetLimitVector
    ):
        raise TypeError("Child continuation normalization requires typed budget facts")
    aggregate = aggregate_child_tranches(approved_child_tranches)
    missing = _subtract(aggregate, current_soft, clamp=True)
    requested = _maximum(_budget_vector_to_limits(model_requested), missing)
    return BudgetVector(**_values(requested))


def child_allocation_capacity(
    *,
    tranche: BudgetVector,
    current_soft: BudgetLimitVector,
    root_remaining: RemainingBudgetVector,
    maximum_continuation: BudgetLimitVector,
    maximum_count: int,
) -> int:
    """Bound one Step's Child disclosure by the parent continuation path."""

    if (
        type(tranche) is not BudgetVector
        or type(current_soft) is not BudgetLimitVector
        or type(root_remaining) is not RemainingBudgetVector
        or type(maximum_continuation) is not BudgetLimitVector
        or type(maximum_count) is not int
        or maximum_count < 0
    ):
        raise TypeError("Child allocation capacity requires typed budget authority")
    known_root = _known_remaining_limits(root_remaining)
    if known_root is None or maximum_count == 0:
        return 0
    one = _budget_vector_to_limits(tranche)
    available = _minimum(
        known_root,
        _add(current_soft, maximum_continuation),
    )
    capacities = tuple(
        getattr(available, field) // value
        for field in FRAMEWORK_BUDGET_DIMENSIONS
        if (value := getattr(one, field)) > 0
    )
    return min((maximum_count, *capacities)) if capacities else 0


def framework_only_step_reservation_limits(
    template: BudgetLimitVector,
) -> StepReservationLimits:
    vector = framework_only_step_reservation(template)
    return StepReservationLimits(
        **{
            "schema_version": "1.0",
            **{
                field: getattr(vector, field)
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            },
        }
    )


class ToolAttemptReservationProfile(WorkbenchV2Contract):
    """Management-owned reservation shape for one exact frozen descriptor."""

    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    profile_ref: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    descriptor_sha256: str = Field(pattern=_SHA256_PATTERN)
    cost_class_ref: str = Field(min_length=1, max_length=192)
    rate_scope_ref: str = Field(min_length=1, max_length=192)
    retry_policy_ref: str = Field(min_length=1, max_length=192)
    timeout_ms: int = Field(ge=1, le=3_600_000)
    reservation: BudgetLimitVector
    profile_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_profile(self, info: ValidationInfo) -> "ToolAttemptReservationProfile":
        if self.reservation.is_zero():
            raise ValueError("Tool Attempt reservation profile must be non-zero")
        if (
            self.reservation.wall_time_ms < self.timeout_ms
            or self.reservation.active_time_ms < self.timeout_ms
        ):
            raise ValueError("Tool Attempt profile does not cover descriptor timeout")
        unsigned = self.model_dump(mode="json", exclude={"profile_sha256"})
        set_or_check_digest(
            self, info, "profile_sha256", canonical_sha256(unsigned),
            "Tool Attempt reservation profile digest does not match",
        )
        return self

    @classmethod
    def create(cls, **values: object) -> "ToolAttemptReservationProfile":
        return create_with_digests(cls, digest_fields=("profile_sha256",), **values)


class BudgetPolicySnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    policy_ref: str = Field(min_length=1, max_length=192)
    settings_revision: int = Field(ge=1)
    admission_task_settings_sha256: str = Field(pattern=_SHA256_PATTERN)
    hard_limits: BudgetLimitVector
    initial_soft_tranche: BudgetLimitVector
    maximum_step_attempt_reservation: BudgetLimitVector
    maximum_continuation_tranche: BudgetLimitVector
    closure_tranche: BudgetLimitVector
    minimum_marginal_value_bps: int = Field(ge=0, le=10_000)
    soft_warning_remaining_bps: int = Field(ge=0, le=10_000)
    fuse_on_unknown_dimensions: tuple[str, ...] = Field(max_length=64)
    management_tool_registry_sha256: str | None = Field(
        default=None,
        pattern=_SHA256_PATTERN,
    )
    tool_attempt_profiles: tuple[ToolAttemptReservationProfile, ...] = Field(
        default=(),
        max_length=4_096,
    )
    policy_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_policy(self, info: ValidationInfo) -> "BudgetPolicySnapshot":
        if not _less_equal(self.initial_soft_tranche, self.hard_limits):
            raise ValueError("initial soft tranche exceeds the hard envelope")
        if not _less_equal(self.maximum_continuation_tranche, self.hard_limits):
            raise ValueError("continuation tranche exceeds the hard envelope")
        if not _less_equal(self.maximum_step_attempt_reservation, self.hard_limits):
            raise ValueError("Step Attempt reservation exceeds the hard envelope")
        if not _less_equal(self.closure_tranche, self.hard_limits):
            raise ValueError("closure tranche exceeds the hard envelope")
        if (
            self.initial_soft_tranche.is_zero()
            or self.maximum_step_attempt_reservation.is_zero()
            or self.closure_tranche.is_zero()
        ):
            raise ValueError(
                "initial, Step Attempt, and closure tranches must be non-zero"
            )
        if len(set(self.fuse_on_unknown_dimensions)) != len(
            self.fuse_on_unknown_dimensions
        ) or set(self.fuse_on_unknown_dimensions) - set(
            FRAMEWORK_BUDGET_DIMENSIONS
        ):
            raise ValueError("fuse unknown-dimension policy is invalid")
        refs = tuple(item.descriptor_ref for item in self.tool_attempt_profiles)
        if refs != tuple(sorted(set(refs))):
            raise ValueError(
                "Tool Attempt profiles must be sorted by unique descriptor ref"
            )
        if bool(self.tool_attempt_profiles) != bool(
            self.management_tool_registry_sha256
        ):
            raise ValueError(
                "Tool Attempt profiles require one management registry authority"
            )
        if any(
            not _less_equal(item.reservation, self.hard_limits)
            for item in self.tool_attempt_profiles
        ):
            raise ValueError("Tool Attempt profile exceeds the root hard envelope")
        if any(
            not _less_equal(item.reservation, self.initial_soft_tranche)
            for item in self.tool_attempt_profiles
        ):
            raise ValueError(
                "Tool Attempt profile cannot fit the initial soft tranche"
            )
        if any(
            not _less_equal(
                item.reservation,
                self.maximum_continuation_tranche,
            )
            for item in self.tool_attempt_profiles
        ):
            raise ValueError(
                "Tool Attempt profile cannot fit a continuation soft tranche"
            )
        unsigned = self.model_dump(mode="json", exclude={"policy_sha256"})
        set_or_check_digest(
            self, info, "policy_sha256", canonical_sha256(unsigned),
            "budget policy snapshot digest does not match",
        )
        return self

    @classmethod
    def create(
        cls,
        *,
        policy_ref: str,
        settings_revision: int,
        admission_task_settings_sha256: str,
        hard_limits: BudgetLimitVector,
        initial_soft_tranche: BudgetLimitVector,
        maximum_step_attempt_reservation: BudgetLimitVector,
        maximum_continuation_tranche: BudgetLimitVector,
        closure_tranche: BudgetLimitVector,
        minimum_marginal_value_bps: int,
        soft_warning_remaining_bps: int,
        fuse_on_unknown_dimensions: tuple[str, ...],
        management_tool_registry_sha256: str | None = None,
        tool_attempt_profiles: tuple[ToolAttemptReservationProfile, ...] = (),
    ) -> "BudgetPolicySnapshot":
        values = {
            "schema_version": B06_SCHEMA_VERSION,
            "policy_ref": policy_ref,
            "settings_revision": settings_revision,
            "admission_task_settings_sha256": admission_task_settings_sha256,
            "hard_limits": hard_limits,
            "initial_soft_tranche": initial_soft_tranche,
            "maximum_step_attempt_reservation": maximum_step_attempt_reservation,
            "maximum_continuation_tranche": maximum_continuation_tranche,
            "closure_tranche": closure_tranche,
            "minimum_marginal_value_bps": minimum_marginal_value_bps,
            "soft_warning_remaining_bps": soft_warning_remaining_bps,
            "fuse_on_unknown_dimensions": fuse_on_unknown_dimensions,
            "management_tool_registry_sha256": management_tool_registry_sha256,
            "tool_attempt_profiles": tuple(
                sorted(tool_attempt_profiles, key=lambda item: item.descriptor_ref)
            ),
        }
        return create_with_digests(cls, digest_fields=("policy_sha256",), **values)

    def materialize_for_admission(
        self,
        admission: AdmissionSnapshot,
    ) -> "BudgetPolicySnapshot":
        settings = admission.task_settings_snapshot
        return BudgetPolicySnapshot.create(
            policy_ref=self.policy_ref,
            settings_revision=settings.settings_revision,
            admission_task_settings_sha256=settings.snapshot_sha256,
            hard_limits=self.hard_limits,
            initial_soft_tranche=self.initial_soft_tranche,
            maximum_step_attempt_reservation=(
                self.maximum_step_attempt_reservation
            ),
            maximum_continuation_tranche=self.maximum_continuation_tranche,
            closure_tranche=self.closure_tranche,
            minimum_marginal_value_bps=self.minimum_marginal_value_bps,
            soft_warning_remaining_bps=self.soft_warning_remaining_bps,
            fuse_on_unknown_dimensions=self.fuse_on_unknown_dimensions,
            management_tool_registry_sha256=(
                self.management_tool_registry_sha256
            ),
            tool_attempt_profiles=self.tool_attempt_profiles,
        )

    def tool_attempt_profile(
        self,
        descriptor_ref: str,
    ) -> ToolAttemptReservationProfile | None:
        return next(
            (
                item
                for item in self.tool_attempt_profiles
                if item.descriptor_ref == descriptor_ref
            ),
            None,
        )


def validate_child_enabled_budget_policy(
    policy: BudgetPolicySnapshot,
    *,
    child_slots_per_main: int,
) -> BudgetPolicySnapshot:
    """Fail management before a disclosed Child tranche can be impossible."""

    if (
        type(policy) is not BudgetPolicySnapshot
        or type(child_slots_per_main) is not int
        or child_slots_per_main < 0
    ):
        raise TypeError("Child budget policy validation requires typed inputs")
    if child_slots_per_main == 0:
        return policy
    tranche = aggregate_child_tranche_capacity(
        deterministic_child_tranche_from_step_limit(
            policy.maximum_step_attempt_reservation
        ),
        count=child_slots_per_main,
    )
    if not _less_equal(tranche, policy.hard_limits):
        raise B06ConflictError(
            "managed Child slot capacity exceeds the root hard envelope"
        )
    if not _less_equal(tranche, policy.maximum_continuation_tranche):
        raise B06ConflictError(
            "managed Child slot capacity exceeds one parent continuation grant"
        )
    return policy


class BudgetPolicyResolver(Protocol):
    def resolve_policy(
        self, *, execution_id: str, main_agent_owner_sha256: str
    ) -> BudgetPolicySnapshot | None: ...


@dataclass(frozen=True, slots=True)
class _AdmissionBudgetPolicySource:
    request_sha256: str
    task_settings_sha256: str
    settings_revision: int
    task_generation: int
    lifecycle_generation: int
    main_agent_owner_sha256: str
    template_policy_ref: str
    template_policy_sha256: str


@dataclass(frozen=True, slots=True)
class _AdmissionBudgetPolicyProjection:
    source: _AdmissionBudgetPolicySource
    policy: BudgetPolicySnapshot


class StaticBudgetPolicyResolver:
    """A sealed policy template, admission-derived when used in production."""

    __slots__ = ("_policy", "_admission", "_lifecycle", "_sealed")

    def __init__(
        self,
        policy: BudgetPolicySnapshot,
        *,
        admission: AdmissionSnapshotPort | None = None,
        lifecycle: object | None = None,
    ) -> None:
        if (admission is None) != (lifecycle is None):
            raise B06ConflictError(
                "budget admission and lifecycle authorities must be bound together"
            )
        self._sealed = False
        self._policy = policy
        self._admission = admission
        self._lifecycle = lifecycle
        self._sealed = True

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise B06ConflictError("static budget policy resolver is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("static budget policy resolver cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("static budget policy resolver cannot be copied")

    def __reduce__(self):
        raise TypeError("static budget policy resolver cannot be serialized")

    def management_policy(self) -> BudgetPolicySnapshot:
        """Return the immutable policy used for management-time validation."""

        return self._policy

    def resolve_policy(
        self, *, execution_id: str, main_agent_owner_sha256: str
    ) -> BudgetPolicySnapshot | None:
        if self._admission is None or self._lifecycle is None:
            return self._policy
        snapshot = self._admission.read_admission_snapshot(execution_id)
        if snapshot is None:
            return None
        view = self._lifecycle.read_lifecycle_view(execution_id)
        task = view.task_execution
        expected_owner_sha256 = canonical_sha256(task.main_agent_identity.as_ref())
        settings = snapshot.task_settings_snapshot
        if (
            snapshot.execution_id != execution_id
            or task.execution_id != execution_id
            or snapshot.request.task_port_ref != task.task_port_ref
            or task.admission_task_settings_sha256 != settings.snapshot_sha256
            or main_agent_owner_sha256 != expected_owner_sha256
        ):
            return None
        source = _AdmissionBudgetPolicySource(
            request_sha256=snapshot.request_sha256,
            task_settings_sha256=settings.snapshot_sha256,
            settings_revision=settings.settings_revision,
            task_generation=task.generation,
            lifecycle_generation=view.generation,
            main_agent_owner_sha256=expected_owner_sha256,
            template_policy_ref=self._policy.policy_ref,
            template_policy_sha256=self._policy.policy_sha256,
        )

        def materialize(previous: object | None) -> object:
            if (
                type(previous) is _AdmissionBudgetPolicyProjection
                and previous.source == source
            ):
                return previous
            return _AdmissionBudgetPolicyProjection(
                source=source,
                policy=self._policy.materialize_for_admission(snapshot),
            )

        project_live_value = getattr(self._lifecycle, "_project_live_value", None)
        if not callable(project_live_value):
            projected = materialize(None)
        else:
            projected = project_live_value(
                execution_id,
                "b06.admission-budget-policy",
                (self._policy.policy_ref, self._policy.policy_sha256),
                head_sequence=view.head_sequence,
                head_transaction_sha256=view.head_transaction_sha256,
                builder=materialize,
            )
        if (
            type(projected) is not _AdmissionBudgetPolicyProjection
            or projected.source != source
        ):
            raise B06CorruptionError(
                "live admission budget policy projection is invalid"
            )
        return projected.policy


class BudgetEnvelope(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    root_budget_id: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    main_agent_owner_sha256: str = Field(pattern=_SHA256_PATTERN)
    policy: BudgetPolicySnapshot
    created_at_unix_ms: int = Field(ge=0)
    created_by_controller: RequiredTrue
    hard_envelope_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self) -> "BudgetEnvelope":
        expected = canonical_sha256(
            {
                "root_budget_id": self.root_budget_id,
                "execution_id": self.execution_id,
                "main_agent_owner_sha256": self.main_agent_owner_sha256,
                "policy_sha256": self.policy.policy_sha256,
                "hard_limits": self.policy.hard_limits.model_dump(mode="json"),
            }
        )
        if expected != self.hard_envelope_sha256:
            raise ValueError("hard budget envelope digest does not match")
        return self


class BudgetMode(StrEnum):
    ACTIVE = "active"
    CLOSURE_ONLY = "closure_only"
    FUSED = "fused"


class FuseTriggerKind(StrEnum):
    BUDGET_CONDITION = "budget_condition"
    CONTROL_EMERGENCY = "control_emergency"


class AdministrativeFuseDisposition(StrEnum):
    ACTIVATED = "activated"
    REPLAYED = "replayed"
    ALREADY_FUSED = "already_fused"


class ReservationKind(StrEnum):
    STEP = "step"
    ATTEMPT = "attempt"
    CHILD_TRANCHE = "child_tranche"


class ChildTrancheReservationFailureReason(StrEnum):
    BUDGET_MODE_CLOSED = "budget_mode_closed"
    INSUFFICIENT_SOFT_TRANCHE = "insufficient_soft_tranche"
    ROOT_REMAINING_UNKNOWN = "root_remaining_unknown"
    INSUFFICIENT_ROOT_REMAINING = "insufficient_root_remaining"


class AttemptReservationFailureReason(StrEnum):
    BUDGET_MODE_CLOSED = "budget_mode_closed"
    ROOT_REMAINING_UNKNOWN = "root_remaining_unknown"
    INSUFFICIENT_ROOT_REMAINING = "insufficient_root_remaining"
    INSUFFICIENT_SOFT_TRANCHE = "insufficient_soft_tranche"


class ReservationTerminalState(StrEnum):
    ACTIVE = "active"
    SETTLED = "settled"
    UNKNOWN_LIABILITY = "unknown_liability"


class SettlementDisposition(StrEnum):
    SUCCEEDED = "succeeded"
    POLICY_REJECTED_NOT_EXECUTED = "policy_rejected_not_executed"
    FAILED_NOT_EXECUTED = "failed_not_executed"
    CANCELLED_NOT_EXECUTED = "cancelled_not_executed"
    EXECUTED_NO_EFFECT = "executed_no_effect"
    FAILED = "failed"
    CANCELLED = "cancelled"
    OUTCOME_UNKNOWN = "outcome_unknown"
    RECONCILED = "reconciled"


_NOT_EXECUTED_DISPOSITIONS = frozenset(
    {
        SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
        SettlementDisposition.FAILED_NOT_EXECUTED,
        SettlementDisposition.CANCELLED_NOT_EXECUTED,
    }
)


class RootGrantRecord(WorkbenchV2Contract):
    grant_id: str = Field(min_length=1, max_length=192)
    granted_tranche: BudgetLimitVector
    root_remaining_after: RemainingBudgetVector
    governor_sequence: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    committed_at_unix_ms: int = Field(ge=0)
    grant_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> "RootGrantRecord":
        unsigned = self.model_dump(mode="json", exclude={"grant_sha256"})
        set_or_check_digest(
            self, info, "grant_sha256", canonical_sha256(unsigned),
            "root grant digest does not match",
        )
        return self


class BudgetReservation(WorkbenchV2Contract):
    reservation_id: str = Field(min_length=1, max_length=192)
    stable_key: str = Field(min_length=1, max_length=384)
    kind: ReservationKind
    execution_id: str = Field(min_length=1, max_length=192)
    reserved_by: AgentExecutionOwner
    consumer: AgentExecutionOwner
    generation: int = Field(ge=1)
    subject_ref: str = Field(min_length=1, max_length=192)
    assignment_id: str | None = Field(default=None, min_length=1, max_length=192)
    parent_reservation_id: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    reserved: BudgetLimitVector
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    closure_authorized: bool
    created_at_unix_ms: int = Field(ge=0)
    created_by_controller: RequiredTrue
    reservation_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_reservation(self, info: ValidationInfo) -> "BudgetReservation":
        if self.reserved.is_zero():
            raise ValueError("budget reservation must be non-zero")
        if self.reserved_by.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("only the root Main controller can reserve budget")
        if (
            self.reserved_by.task_execution_id != self.execution_id
            or self.consumer.task_execution_id != self.execution_id
        ):
            raise ValueError("budget reservation owners belong to another task")
        if self.kind is ReservationKind.CHILD_TRANCHE:
            if (
                self.consumer.identity.agent_kind is not AgentKind.CHILD
                or self.assignment_id is None
                or self.consumer.parent_main_agent != self.reserved_by.identity.as_ref()
                or self.consumer.assignment_id != self.assignment_id
            ):
                raise ValueError(
                    "child tranche requires a child consumer and assignment"
                )
        elif self.assignment_id is not None and (
            self.consumer.identity.agent_kind is not AgentKind.CHILD
        ):
            raise ValueError("only child consumption can bind an assignment")
        unsigned = self.model_dump(mode="json", exclude={"reservation_sha256"})
        set_or_check_digest(
            self, info, "reservation_sha256", canonical_sha256(unsigned),
            "budget reservation digest does not match",
        )
        return self


class StepGrantBindingVerification(WorkbenchV2Contract):
    authority_ref: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_deadline_unix_ms: int = Field(ge=0)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=_SHA256_PATTERN)
    active_plan_item_id: str = Field(min_length=1, max_length=192)
    projection_prepared_authority: StepProjectionAuthorityRef
    final_projection_ref: str = Field(min_length=1, max_length=192)
    final_projection_sha256: str = Field(pattern=_SHA256_PATTERN)
    exact_serialized_bytes_sha256: str = Field(pattern=_SHA256_PATTERN)
    exact_serialized_size_bytes: int = Field(ge=0)
    effective_input_limit_tokens: int = Field(ge=0)
    route_settings_revision: int | None = Field(default=None, ge=1)
    route_admission_task_settings_sha256: str | None = Field(
        default=None,
        pattern=_SHA256_PATTERN,
    )
    verification_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> "StepGrantBindingVerification":
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        set_or_check_digest(
            self, info, "verification_sha256", canonical_sha256(unsigned),
            "Step grant binding verification digest does not match",
        )
        return self


class ContinuationReviewBindingVerification(WorkbenchV2Contract):
    authority_ref: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    predecessor_plan_revision_id: str = Field(min_length=1, max_length=192)
    predecessor_plan_sha256: str = Field(pattern=_SHA256_PATTERN)
    predecessor_plan_revision: int = Field(ge=1)
    settlement_binding_sha256: str = Field(pattern=_SHA256_PATTERN)
    verification_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> "ContinuationReviewBindingVerification":
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        set_or_check_digest(
            self, info, "verification_sha256", canonical_sha256(unsigned),
            "continuation review verification digest does not match",
        )
        return self


class StepGrantDecisionRecord(WorkbenchV2Contract):
    decision_ref: str = Field(min_length=1, max_length=192)
    logical_step_key: str = Field(min_length=1, max_length=384)
    request: StepBudgetRequest
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    idempotency_key: str = Field(min_length=1, max_length=384)
    binding_verification: StepGrantBindingVerification
    decision: BudgetDecision
    granted_input_tokens: int = Field(ge=0)
    reservation_id: str | None = Field(default=None, min_length=1, max_length=192)
    root_remaining_after: RemainingBudgetVector
    governor_sequence: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    committed_at_unix_ms: int = Field(ge=0)
    decision_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_decision(self, info: ValidationInfo) -> "StepGrantDecisionRecord":
        if canonical_sha256(self.request) != self.request_sha256:
            raise ValueError("Step grant request digest does not match")
        verification = self.binding_verification
        if (
            verification.request_sha256 != self.request_sha256
            or verification.execution_id != self.request.execution_id
            or verification.generation != self.request.generation
            or verification.b04_head_sequence != self.request.b04_head_sequence
            or verification.b04_head_transaction_sha256
            != self.request.b04_head_transaction_sha256
            or verification.session_id != self.request.session_id
            or verification.lease_id != self.request.lease_id
            or verification.lease_deadline_unix_ms
            != self.request.lease_deadline_unix_ms
            or verification.plan_revision_id != self.request.plan_revision_id
            or verification.plan_sha256 != self.request.plan_sha256
            or verification.active_plan_item_id != self.request.active_plan_item_id
            or verification.projection_prepared_authority
            != self.request.projection_prepared_authority
            or verification.final_projection_ref != self.request.final_projection_ref
            or verification.final_projection_sha256
            != self.request.final_projection_sha256
            or verification.exact_serialized_bytes_sha256
            != self.request.exact_serialized_bytes_sha256
            or verification.exact_serialized_size_bytes
            != self.request.exact_serialized_size_bytes
            or verification.effective_input_limit_tokens
            != self.request.effective_input_limit_tokens
            or verification.route_settings_revision != self.settings_revision
            or verification.route_admission_task_settings_sha256 is None
        ):
            raise ValueError(
                "Step grant verification does not exactly echo its request/settings"
            )
        granted = self.decision in {BudgetDecision.APPROVED, BudgetDecision.REDUCED}
        if granted != (self.reservation_id is not None):
            raise ValueError("Step grant decision and reservation disagree")
        if not granted and self.granted_input_tokens != 0:
            raise ValueError("refused or fused Step decision grants tokens")
        if self.decision is BudgetDecision.APPROVED and (
            self.granted_input_tokens != self.request.effective_input_limit_tokens
        ):
            raise ValueError("approved Step grant must preserve the effective limit")
        if self.decision is BudgetDecision.REDUCED and not (
            0 <= self.granted_input_tokens < self.request.effective_input_limit_tokens
        ):
            raise ValueError(
                "reduced Step grant must strictly reduce the effective limit"
            )
        unsigned = self.model_dump(mode="json", exclude={"decision_sha256"})
        set_or_check_digest(
            self, info, "decision_sha256", canonical_sha256(unsigned),
            "Step grant decision digest does not match",
        )
        return self


class ContinuationDecisionRecord(WorkbenchV2Contract):
    decision_ref: str = Field(min_length=1, max_length=192)
    review_request: ContinuationBudgetRequest
    review_request_sha256: str = Field(pattern=_SHA256_PATTERN)
    binding_verification: ContinuationReviewBindingVerification
    continuation: ContinuationProposal
    continuation_sha256: str = Field(pattern=_SHA256_PATTERN)
    progress_assessment_ref: str = Field(min_length=1, max_length=192)
    progress_assessment_sha256: str = Field(pattern=_SHA256_PATTERN)
    step_settlement_ref: str = Field(min_length=1, max_length=192)
    step_settlement_sha256: str = Field(pattern=_SHA256_PATTERN)
    decision: BudgetDecision | Literal["retained"]
    granted_tranche: BudgetLimitVector
    closure_tranche: BudgetLimitVector
    step_closure_authorized: bool
    closure_step_id: str = Field(min_length=1, max_length=192)
    soft_remaining_after: BudgetLimitVector
    root_remaining_after: RemainingBudgetVector
    governor_sequence: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    decision_reason: str = Field(min_length=1, max_length=8_192)
    committed_at_unix_ms: int = Field(ge=0)
    decision_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_decision(self, info: ValidationInfo) -> "ContinuationDecisionRecord":
        if (
            canonical_sha256(self.review_request) != self.review_request_sha256
            or self.binding_verification.request_sha256 != self.review_request_sha256
            or self.binding_verification.execution_id
            != self.review_request.execution_id
            or self.binding_verification.generation != self.review_request.generation
            or self.binding_verification.b04_head_sequence
            != self.review_request.b04_head_sequence
            or self.binding_verification.b04_head_transaction_sha256
            != self.review_request.b04_head_transaction_sha256
            or self.binding_verification.session_id != self.review_request.session_id
            or self.binding_verification.lease_id != self.review_request.lease_id
            or self.binding_verification.step_id != self.review_request.step_id
            or self.binding_verification.plan_item_id
            != self.review_request.plan_item_id
            or self.binding_verification.predecessor_plan_revision_id
            != self.review_request.predecessor_plan_revision_id
            or self.binding_verification.predecessor_plan_sha256
            != self.review_request.predecessor_plan_sha256
            or self.binding_verification.predecessor_plan_revision
            != self.review_request.predecessor_plan_revision
            or self.binding_verification.settlement_binding_sha256
            != self.review_request.settlement.binding_sha256
            or self.review_request.continuation != self.continuation
            or canonical_sha256(self.continuation) != self.continuation_sha256
            or self.progress_assessment_ref
            != self.review_request.settlement.progress_assessment_ref
            or self.progress_assessment_sha256
            != self.review_request.settlement.progress_assessment_sha256
            or self.step_settlement_ref != self.review_request.settlement.settlement_ref
            or self.step_settlement_sha256
            != self.review_request.settlement.settlement_sha256
            or not self.step_closure_authorized
            or self.closure_step_id != self.review_request.step_id
        ):
            raise ValueError("continuation decision request digest does not match")
        if self.decision in {BudgetDecision.APPROVED, BudgetDecision.REDUCED}:
            if not self.closure_tranche.is_zero():
                raise ValueError("approved continuation cannot carry closure budget")
            requested = _budget_vector_to_limits(self.continuation.requested_tranche)
            if self.granted_tranche.is_zero() or not _less_equal(
                self.granted_tranche, requested
            ):
                raise ValueError(
                    "continuation grant must be non-zero and within request"
                )
            if self.decision is BudgetDecision.APPROVED and (
                self.granted_tranche != requested
            ):
                raise ValueError("approved continuation must grant the exact request")
            if self.decision is BudgetDecision.REDUCED and (
                self.granted_tranche == requested
            ):
                raise ValueError(
                    "reduced continuation must strictly reduce the request"
                )
        elif self.decision == "retained":
            if (
                not self.continuation.requested_tranche.is_zero()
                or not self.granted_tranche.is_zero()
                or not self.closure_tranche.is_zero()
                or (
                    self.continuation.completed_plan_item_ids
                    and self.continuation.completed_plan_item_ids
                    != (self.review_request.plan_item_id,)
                )
            ):
                raise ValueError(
                    "retained continuation requires an exact Step and no new budget"
                )
        elif self.decision is BudgetDecision.REFUSED:
            if not self.granted_tranche.is_zero() or self.closure_tranche.is_zero():
                raise ValueError("refusal requires only a bounded closure tranche")
        elif not self.granted_tranche.is_zero() or not self.closure_tranche.is_zero():
            raise ValueError("fused continuation cannot grant budget")
        unsigned = self.model_dump(mode="json", exclude={"decision_sha256"})
        set_or_check_digest(
            self, info, "decision_sha256", canonical_sha256(unsigned),
            "continuation decision digest does not match",
        )
        return self


class DispatchBindingVerification(WorkbenchV2Contract):
    authority_ref: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=_SHA256_PATTERN)
    effect_receipt_ref: str = Field(min_length=1, max_length=192)
    authorization_payload_sha256: str = Field(pattern=_SHA256_PATTERN)
    effect_request_sha256: str = Field(pattern=_SHA256_PATTERN)
    effect_kind: Literal["provider", "tool", "child_assignment"]
    effect_owner_sha256: str = Field(pattern=_SHA256_PATTERN)
    effect_subject_ref: str = Field(min_length=1, max_length=192)
    effect_intent_ref: str = Field(min_length=1, max_length=192)
    effect_intent_sha256: str = Field(pattern=_SHA256_PATTERN)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    authorized_generation: int = Field(ge=1)
    effect_started_sequence: int = Field(ge=2)
    verification_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self) -> "DispatchBindingVerification":
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("dispatch binding verification digest does not match")
        if (
            self.effect_kind in {"provider", "tool"}
            and self.effect_subject_ref != self.step_id
        ):
            raise ValueError("provider/tool effect subject must be the durable Step")
        return self


class BudgetDispatchRecord(WorkbenchV2Contract):
    dispatch_ref: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    effect_authorization_receipt_ref: str = Field(min_length=1, max_length=192)
    binding_verification: DispatchBindingVerification
    dispatched_at_unix_ms: int = Field(ge=0)
    dispatch_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> "BudgetDispatchRecord":
        if (
            self.binding_verification.reservation_id != self.reservation_id
            or self.binding_verification.effect_receipt_ref
            != self.effect_authorization_receipt_ref
        ):
            raise ValueError("dispatch binding verification does not match the record")
        unsigned = self.model_dump(mode="json", exclude={"dispatch_sha256"})
        set_or_check_digest(
            self, info, "dispatch_sha256", canonical_sha256(unsigned),
            "budget dispatch digest does not match",
        )
        return self


class BudgetUsageRecord(WorkbenchV2Contract):
    observation_ref: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    cumulative_usage: MeasuredBudgetVector
    known_delta: BudgetLimitVector
    unknown_dimensions_after: tuple[str, ...] = Field(max_length=64)
    reservation_overage_dimensions: tuple[str, ...] = Field(
        default=(),
        max_length=64,
    )
    usage_receipt_ref: str = Field(min_length=1, max_length=192)
    measurement_binding: UsageMeasurementBinding | None = None
    measurement_verification: UsageMeasurementBindingVerification
    observed_at_unix_ms: int = Field(ge=0)
    usage_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> "BudgetUsageRecord":
        if len(set(self.unknown_dimensions_after)) != len(
            self.unknown_dimensions_after
        ) or set(self.unknown_dimensions_after) - set(
            FRAMEWORK_BUDGET_DIMENSIONS
        ):
            raise ValueError("usage unknown dimension set is invalid")
        if (
            tuple(sorted(set(self.reservation_overage_dimensions)))
            != self.reservation_overage_dimensions
            or set(self.reservation_overage_dimensions)
            - set(FRAMEWORK_BUDGET_DIMENSIONS)
        ):
            raise ValueError("usage reservation overage dimensions are invalid")
        if (
            self.measurement_verification.reservation_id != self.reservation_id
            or self.measurement_verification.cumulative_usage_sha256
            != canonical_sha256(self.cumulative_usage)
        ):
            raise ValueError("budget usage measurement verification conflicts")
        if self.measurement_binding is not None:
            if (
                self.measurement_binding.reservation_id != self.reservation_id
                or self.measurement_binding.cumulative_usage != self.cumulative_usage
                or not self.measurement_verification.matches(self.measurement_binding)
            ):
                raise ValueError("budget usage measurement binding conflicts")
        unsigned = self.model_dump(mode="json", exclude={"usage_sha256"})
        set_or_check_digest(
            self, info, "usage_sha256", canonical_sha256(unsigned),
            "budget usage digest does not match",
        )
        return self


class BudgetSettlementRecord(WorkbenchV2Contract):
    settlement_ref: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    disposition: SettlementDisposition
    cumulative_usage: MeasuredBudgetVector
    usage_receipt_ref: str = Field(min_length=1, max_length=192)
    measurement_binding: UsageMeasurementBinding | None = None
    measurement_verification: UsageMeasurementBindingVerification
    released_unused: BudgetLimitVector
    reservation_overage_dimensions: tuple[str, ...] = Field(
        default=(),
        max_length=64,
    )
    terminal_state: ReservationTerminalState
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    progress_assessment_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    reconciliation_of: str | None = Field(default=None, min_length=1, max_length=192)
    settled_at_unix_ms: int = Field(ge=0)
    settlement_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_settlement(self, info: ValidationInfo) -> "BudgetSettlementRecord":
        if (
            tuple(sorted(set(self.reservation_overage_dimensions)))
            != self.reservation_overage_dimensions
            or set(self.reservation_overage_dimensions)
            - set(FRAMEWORK_BUDGET_DIMENSIONS)
        ):
            raise ValueError("settlement reservation overage dimensions are invalid")
        if (
            self.measurement_verification.reservation_id != self.reservation_id
            or self.measurement_verification.cumulative_usage_sha256
            != canonical_sha256(self.cumulative_usage)
        ):
            raise ValueError("budget settlement measurement verification conflicts")
        if self.measurement_binding is not None:
            if (
                self.measurement_binding.reservation_id != self.reservation_id
                or self.measurement_binding.cumulative_usage != self.cumulative_usage
                or not self.measurement_verification.matches(self.measurement_binding)
            ):
                raise ValueError("budget settlement measurement binding conflicts")
        unknown = self.cumulative_usage.unknown_dimensions()
        liability = self.disposition is SettlementDisposition.OUTCOME_UNKNOWN or bool(
            unknown
        )
        if liability:
            if (
                self.terminal_state is not ReservationTerminalState.UNKNOWN_LIABILITY
                or self.responsibility_receipt_ref is None
                or not self.released_unused.is_zero()
            ):
                raise ValueError(
                    "unknown settlement must retain liability and responsibility"
                )
        elif self.terminal_state is not ReservationTerminalState.SETTLED:
            raise ValueError("known terminal usage must settle the reservation")
        if self.disposition is SettlementDisposition.RECONCILED:
            if self.reconciliation_of is None or liability:
                raise ValueError("reconciliation requires a prior unknown settlement")
        elif self.reconciliation_of is not None:
            raise ValueError("only reconciliation can name a prior settlement")
        unsigned = self.model_dump(mode="json", exclude={"settlement_sha256"})
        set_or_check_digest(
            self, info, "settlement_sha256", canonical_sha256(unsigned),
            "budget settlement digest does not match",
        )
        return self


class FuseRecord(WorkbenchV2Contract):
    fuse_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    reason: str = Field(min_length=1, max_length=8_192)
    triggering_dimensions: tuple[str, ...] = Field(max_length=64)
    root_remaining_at_fuse: RemainingBudgetVector | None
    activated_at_unix_ms: int = Field(ge=0)
    activated_by_controller: RequiredTrue
    # Old durable B06 records predate this discriminator.  `None` is accepted
    # only for that exact, complete budget-condition shape and its old digest.
    trigger_kind: FuseTriggerKind | None = None
    fuse_sha256: str = Field(pattern=_SHA256_PATTERN)

    @property
    def effective_trigger_kind(self) -> FuseTriggerKind:
        return self.trigger_kind or FuseTriggerKind.BUDGET_CONDITION

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if self.trigger_kind is None:
            data.pop("trigger_kind", None)
        return data

    @model_validator(mode="after")
    def validate_fuse(self, info: ValidationInfo) -> "FuseRecord":
        dimensions = self.triggering_dimensions
        valid_dimensions = not (
            len(set(dimensions)) != len(dimensions)
            or set(dimensions) - set(FRAMEWORK_BUDGET_DIMENSIONS)
        )
        legacy = self.trigger_kind is None
        if legacy:
            if (
                "trigger_kind" in self.model_fields_set
                or not dimensions
                or self.root_remaining_at_fuse is None
                or not valid_dimensions
            ):
                raise ValueError("legacy fuse shape is incomplete or mixed")
            unsigned = self.model_dump(
                mode="json",
                exclude={"fuse_sha256", "trigger_kind"},
            )
        elif self.trigger_kind is FuseTriggerKind.BUDGET_CONDITION:
            if (
                not dimensions
                or self.root_remaining_at_fuse is None
                or not valid_dimensions
            ):
                raise ValueError("budget-condition fuse shape is invalid")
            unsigned = self.model_dump(mode="json", exclude={"fuse_sha256"})
        elif self.trigger_kind is FuseTriggerKind.CONTROL_EMERGENCY:
            if dimensions or self.root_remaining_at_fuse is not None:
                raise ValueError("control-emergency fuse must not claim budget inputs")
            unsigned = self.model_dump(mode="json", exclude={"fuse_sha256"})
        else:
            raise ValueError("fuse trigger kind is invalid")
        set_or_check_digest(
            self, info, "fuse_sha256", canonical_sha256(unsigned),
            "fuse digest does not match",
        )
        return self


class RootOpenedEventData(WorkbenchV2Contract):
    envelope: BudgetEnvelope
    initial_grant: RootGrantRecord


class StepGrantEventData(WorkbenchV2Contract):
    decision: StepGrantDecisionRecord
    reservation: BudgetReservation | None


class ContinuationDecisionEventData(WorkbenchV2Contract):
    decision: ContinuationDecisionRecord


class ReservationCreatedEventData(WorkbenchV2Contract):
    reservation: BudgetReservation


class DispatchRecordedEventData(WorkbenchV2Contract):
    dispatch: BudgetDispatchRecord


class UsageRecordedEventData(WorkbenchV2Contract):
    usage: BudgetUsageRecord


class SettlementRecordedEventData(WorkbenchV2Contract):
    settlement: BudgetSettlementRecord
    child_evidence: ChildTerminalEvidence | None = None
    child_verification: ChildClosureVerification | None = None

    @model_validator(mode="after")
    def validate_child_evidence(self) -> "SettlementRecordedEventData":
        if (self.child_evidence is None) != (self.child_verification is None):
            raise ValueError("child evidence and verification must travel together")
        if self.child_evidence is not None and (
            self.child_evidence.reservation_id != self.settlement.reservation_id
            or self.child_verification is None
            or self.child_verification.evidence_sha256
            != self.child_evidence.evidence_sha256
        ):
            raise ValueError("child settlement evidence binding conflicts")
        return self


class FuseActivatedEventData(WorkbenchV2Contract):
    fuse: FuseRecord


def b06_event_registry() -> dict[str, type[WorkbenchV2Contract]]:
    registry: dict[str, type[WorkbenchV2Contract]] = {
        ROOT_OPENED_EVENT: RootOpenedEventData,
        STEP_GRANT_EVENT: StepGrantEventData,
        CONTINUATION_DECISION_EVENT: ContinuationDecisionEventData,
        RESERVATION_CREATED_EVENT: ReservationCreatedEventData,
        DISPATCH_RECORDED_EVENT: DispatchRecordedEventData,
        USAGE_RECORDED_EVENT: UsageRecordedEventData,
        SETTLEMENT_RECORDED_EVENT: SettlementRecordedEventData,
        UNPUBLISHED_CHILD_COMPENSATED_EVENT: (
            UnpublishedChildTrancheCompensatedEventData
        ),
        CHILD_TRANCHE_RESERVATION_FAILED_EVENT: (
            ChildTrancheReservationFailedEventData
        ),
        ATTEMPT_RESERVATION_FAILED_EVENT: AttemptReservationFailedEventData,
        FUSE_ACTIVATED_EVENT: FuseActivatedEventData,
    }
    registry.update(progress_event_registry())
    return registry


class B06DomainReader(Protocol):
    def read_lifecycle_view(self, execution_id: str) -> LifecycleView: ...

    def read_domain_events(
        self,
        execution_id: str,
        *,
        event_types: tuple[str, ...] | None = None,
    ) -> DomainEventView: ...


class B06FencedWriter(Protocol):
    def apply_fenced_domain_mutation(
        self,
        execution_id: str,
        *,
        expected_head_transaction_sha256: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        proposal: PerTaskMutationProposal,
        observed_wall_clock_unix_ms: int | None = None,
    ) -> LifecycleView: ...


class B06EventBasis(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192)
    previous_head_sequence: int = Field(ge=1)
    previous_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    generation: int = Field(ge=1)
    main_agent_owner_sha256: str = Field(pattern=_SHA256_PATTERN)
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_owner_ref: str = Field(min_length=1, max_length=192)


class B06ControllerEventBasis(WorkbenchV2Contract):
    """Lifecycle-owned B06 basis for an administrative one-way fuse.

    Unlike ordinary B06 mutations, this path intentionally has no Main lease:
    it must safely stop queued and consultation-waiting tasks too.
    """

    basis_kind: Literal["controller"] = "controller"
    execution_id: str = Field(min_length=1, max_length=192)
    previous_head_sequence: int = Field(ge=1)
    previous_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    previous_generation: int = Field(ge=0)
    resulting_generation: int = Field(ge=0)
    main_agent_owner_sha256: str = Field(pattern=_SHA256_PATTERN)
    controller_ref: Literal[ADMINISTRATIVE_FUSE_CONTROLLER_REF] = (
        ADMINISTRATIVE_FUSE_CONTROLLER_REF
    )

    @model_validator(mode="after")
    def validate_generation_transition(self) -> "B06ControllerEventBasis":
        if self.resulting_generation not in {
            self.previous_generation,
            self.previous_generation + 1,
        }:
            raise ValueError("controller B06 generation transition is invalid")
        return self

    @property
    def generation(self) -> int:
        """Common B06 read view: the event's committed generation."""

        return self.resulting_generation


class B06EventEnvelope(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    event_type: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^b06(?:\.[a-z0-9]+)+(?:[_-][a-z0-9]+)*$",
    )
    aggregate_revision: int = Field(ge=1)
    previous_event_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    command_id: str = Field(min_length=1, max_length=192)
    command_payload_sha256: str = Field(pattern=_SHA256_PATTERN)
    basis: B06EventBasis | B06ControllerEventBasis
    body: dict[str, JsonValue]
    body_sha256: str = Field(pattern=_SHA256_PATTERN)
    artifact_refs_sha256: str = Field(pattern=_SHA256_PATTERN)
    event_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digests(self, info: ValidationInfo) -> "B06EventEnvelope":
        set_or_check_digest(
            self, info, "body_sha256", canonical_sha256(self.body),
            "B06 event body digest does not match",
        )
        unsigned = self.model_dump(mode="json", exclude={"event_sha256"})
        set_or_check_digest(
            self, info, "event_sha256", canonical_sha256(unsigned),
            "B06 event digest does not match",
        )
        if (self.aggregate_revision == 1) != (self.previous_event_sha256 is None):
            raise ValueError("only the first B06 event omits its predecessor hash")
        return self


class DecodedB06Event(WorkbenchV2Contract):
    record: DomainEventRecord
    envelope: B06EventEnvelope
    body: (
        RootOpenedEventData
        | StepGrantEventData
        | ContinuationDecisionEventData
        | ReservationCreatedEventData
        | DispatchRecordedEventData
        | UsageRecordedEventData
        | SettlementRecordedEventData
        | UnpublishedChildTrancheCompensatedEventData
        | ChildTrancheReservationFailedEventData
        | AttemptReservationFailedEventData
        | FuseActivatedEventData
        | ProgressObservationRecorded
        | ProgressAssessmentRecorded
    )


class B06FoldState(WorkbenchV2Contract):
    execution_id: str
    aggregate_revision: int = Field(default=0, ge=0)
    head_event_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    main_agent_owner_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    generation: int = Field(default=0, ge=0)
    decoded_events: tuple[DecodedB06Event, ...] = Field(default=(), max_length=100_000)


class B06EventCodec:
    """Strict schema/version registry and chained B06 domain codec."""

    def __init__(self, registry: Mapping[str, type[WorkbenchV2Contract]]) -> None:
        self._sealed = False
        if not registry:
            raise B06DormantError("B06 event registry is not composed")
        if any(not key.startswith("b06.") for key in registry):
            raise ValueError("B06 registry contains a foreign event type")
        self._registry = MappingProxyType(dict(registry))
        self._registry_lineage = tuple(sorted(self._registry.items()))
        self._sealed = True

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise B06CorruptionError("B06 event codec is sealed")
        object.__setattr__(self, name, value)

    @property
    def event_types(self) -> tuple[str, ...]:
        return tuple(sorted(self._registry))

    def make_fact(
        self,
        *,
        event_type: str,
        body: WorkbenchV2Contract,
        command_id: str,
        command_payload_sha256: str,
        basis: B06EventBasis | B06ControllerEventBasis,
        previous_state: B06FoldState,
        artifact_refs: tuple[ArtifactRef, ...] = (),
    ) -> DomainMutationFact:
        expected = self._registry.get(event_type)
        if expected is None:
            raise B06CorruptionError(f"unknown B06 event type: {event_type}")
        if type(body) is not expected:
            raise B06CorruptionError("B06 event body type does not match registry")
        if previous_state.execution_id != basis.execution_id:
            raise B06ConflictError("B06 fold belongs to another TaskExecution")
        accepted_body = expected.model_validate(body)
        body_payload = accepted_body.model_dump(mode="json")
        payload: dict[str, JsonValue] = {
            "schema_version": B06_SCHEMA_VERSION,
            "event_type": event_type,
            "aggregate_revision": previous_state.aggregate_revision + 1,
            "previous_event_sha256": previous_state.head_event_sha256,
            "command_id": command_id,
            "command_payload_sha256": command_payload_sha256,
            "basis": basis.model_dump(mode="json"),
            "body": body_payload,
            "artifact_refs_sha256": canonical_sha256(
                [item.model_dump(mode="json") for item in artifact_refs]
            ),
        }
        envelope = create_with_digests(
            B06EventEnvelope,
            digest_fields=("body_sha256", "event_sha256"),
            **payload,
        )
        fact = DomainMutationFact(
            event_type=event_type,
            payload=envelope.model_dump(mode="json"),
            artifact_refs=artifact_refs,
        )
        remember_domain_payload(
            fact, lineage=(type(self), self._registry_lineage),
            envelope=envelope, body=accepted_body,
        )
        return fact

    def decode_record(self, record: DomainEventRecord) -> DecodedB06Event:
        if type(record) is not DomainEventRecord:
            raise B06CorruptionError("B06 fold record type is not exact")
        if not record.event_type.startswith("b06."):
            raise B06CorruptionError("foreign event entered the B06 fold")
        accepted = accepted_domain_payload(record, (type(self), self._registry_lineage))
        if accepted is not None:
            return DecodedB06Event(
                record=record, envelope=accepted.envelope, body=accepted.body,
            )
        payload_bytes = canonical_json_bytes(record.payload)
        if hashlib.sha256(payload_bytes).hexdigest() != record.payload_sha256:
            raise B06CorruptionError("B04 payload digest is corrupt")
        try:
            envelope = B06EventEnvelope.model_validate_json(
                payload_bytes
            )
        except ValueError as exc:
            raise B06CorruptionError("invalid B06 schema-1.0 event envelope") from exc
        if envelope.event_type != record.event_type:
            raise B06CorruptionError("B06 inner and outer event types conflict")
        body_type = self._registry.get(record.event_type)
        if body_type is None:
            raise B06CorruptionError(
                f"unknown B06 event type/version: {record.event_type}/1.0"
            )
        if envelope.artifact_refs_sha256 != canonical_sha256(
            [item.model_dump(mode="json") for item in record.artifact_refs]
        ):
            raise B06CorruptionError("B06 artifact reference digest is corrupt")
        try:
            body = body_type.model_validate_json(canonical_json_bytes(envelope.body))
        except ValueError as exc:
            raise B06CorruptionError("invalid registered B06 event body") from exc
        return DecodedB06Event(record=record, envelope=envelope, body=body)

    def fold(self, stream: DomainEventView) -> B06FoldState:
        return self._fold_verified_suffix(
            B06FoldState(execution_id=stream.execution_id), stream
        )

    def _fold_verified_suffix(
        self, prefix: B06FoldState, stream: DomainEventView
    ) -> B06FoldState:
        return self._fold_decoded_suffix(
            prefix, stream, tuple(self.decode_record(record) for record in stream.events),
        )

    def _fold_decoded_suffix(
        self, prefix: B06FoldState, stream: DomainEventView,
        suffix: tuple[DecodedB06Event, ...],
    ) -> B06FoldState:
        if prefix.execution_id != stream.execution_id:
            raise B06CorruptionError("B06 verified prefix belongs to another Task")
        aggregate_revision = prefix.aggregate_revision
        head_event_sha256 = prefix.head_event_sha256
        main_agent_owner_sha256 = prefix.main_agent_owner_sha256
        generation = prefix.generation
        decoded = list(prefix.decoded_events)
        for record, item in zip(stream.events, suffix, strict=True):
            if item.record is not record:
                raise B06CorruptionError("B06 accepted suffix belongs to another record")
            envelope = item.envelope
            expected_revision = aggregate_revision + 1
            if envelope.aggregate_revision != expected_revision:
                raise B06CorruptionError("B06 aggregate revision jumped")
            if envelope.previous_event_sha256 != head_event_sha256:
                raise B06CorruptionError("B06 event digest chain is broken")
            if envelope.basis.execution_id != stream.execution_id:
                raise B06CorruptionError("B06 event belongs to another TaskExecution")
            if envelope.basis.previous_head_sequence != record.transaction_sequence - 1:
                raise B06CorruptionError("B06 event basis head sequence conflicts")
            if envelope.basis.generation != record.generation:
                raise B06CorruptionError("B06 event generation conflicts")
            if isinstance(envelope.basis, B06ControllerEventBasis) and (
                envelope.basis.previous_generation < generation
            ):
                raise B06CorruptionError(
                    "controller B06 basis regressed before the prior B06 generation"
                )
            if main_agent_owner_sha256 not in {
                None,
                envelope.basis.main_agent_owner_sha256,
            }:
                raise B06CorruptionError("B06 root Main owner changed")
            if generation > envelope.basis.generation:
                raise B06CorruptionError("B06 generation regressed")
            decoded.append(item)
            aggregate_revision = expected_revision
            head_event_sha256 = envelope.event_sha256
            main_agent_owner_sha256 = envelope.basis.main_agent_owner_sha256
            generation = envelope.basis.generation
        if len(decoded) > 100_000:
            raise B06CorruptionError("B06 fold exceeds its event limit")
        if stream.generation < generation:
            raise B06CorruptionError("B04 stream generation regressed behind B06")
        return B06FoldState.model_construct(
            execution_id=stream.execution_id,
            aggregate_revision=aggregate_revision,
            head_event_sha256=head_event_sha256,
            main_agent_owner_sha256=main_agent_owner_sha256,
            generation=stream.generation,
            decoded_events=tuple(decoded),
        )

    def read_fold(self, reader: B06DomainReader, execution_id: str) -> B06FoldState:
        stream = reader.read_domain_events(execution_id, event_types=None)
        if type(self) is B06EventCodec and callable(getattr(reader, "_project_live_value", None)):
            fold, _state = _read_budget_projection(
                reader, self, BudgetLedgerProjector(), stream,
            )
            return fold
        records = tuple(
            item for item in stream.events if item.event_type.startswith("b06.")
        )
        return self.fold(
            DomainEventView(
                execution_id=stream.execution_id,
                head_sequence=stream.head_sequence,
                head_transaction_sha256=stream.head_transaction_sha256,
                generation=stream.generation,
                events=records,
            )
        )

    def replay_bodies(
        self,
        state: B06FoldState,
        *,
        command_id: str,
        command_payload_sha256: str,
    ) -> tuple[WorkbenchV2Contract, ...] | None:
        events = tuple(
            item
            for item in state.decoded_events
            if item.envelope.command_id == command_id
        )
        if not events:
            return None
        if any(
            item.envelope.command_payload_sha256 != command_payload_sha256
            for item in events
        ):
            raise B06ConflictError("B06 command id is bound to another payload")
        return tuple(item.body for item in events)

    def advance_chain(self, state: B06FoldState, fact: DomainMutationFact) -> B06FoldState:
        accepted = accepted_domain_payload(fact, (type(self), self._registry_lineage))
        envelope = accepted.envelope if accepted is not None else (
            B06EventEnvelope.model_validate_json(canonical_json_bytes(fact.payload))
        )
        return B06FoldState.model_construct(
            execution_id=state.execution_id,
            aggregate_revision=envelope.aggregate_revision,
            head_event_sha256=envelope.event_sha256,
            main_agent_owner_sha256=envelope.basis.main_agent_owner_sha256,
            generation=envelope.basis.generation,
            decoded_events=state.decoded_events,
        )


class BudgetMutationBinding(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    lease_id: str = Field(min_length=1, max_length=192)


class ToolAttemptReservationAuthorityBinding(WorkbenchV2Contract):
    """Controller proof joining one B09 request to its Task-frozen profile."""

    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    authority_ref: Literal["workbench:v2:tool-attempt-reservation"] = (
        "workbench:v2:tool-attempt-reservation"
    )
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    attempt_ref: str = Field(min_length=1, max_length=192)
    task_envelope_sha256: str = Field(pattern=_SHA256_PATTERN)
    management_registry_sha256: str = Field(pattern=_SHA256_PATTERN)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    descriptor_sha256: str = Field(pattern=_SHA256_PATTERN)
    cost_class_ref: str = Field(min_length=1, max_length=192)
    rate_scope_ref: str = Field(min_length=1, max_length=192)
    retry_policy_ref: str = Field(min_length=1, max_length=192)
    timeout_ms: int = Field(ge=1, le=3_600_000)
    budget_policy_sha256: str = Field(pattern=_SHA256_PATTERN)
    profile_ref: str = Field(min_length=1, max_length=192)
    profile_sha256: str = Field(pattern=_SHA256_PATTERN)
    requested_sha256: str = Field(pattern=_SHA256_PATTERN)
    b04_effect_receipt_ref: str = Field(min_length=1, max_length=192)
    b04_effect_receipt_sha256: str = Field(pattern=_SHA256_PATTERN)
    binding_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding(self, info: ValidationInfo) -> "ToolAttemptReservationAuthorityBinding":
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        set_or_check_digest(
            self, info, "binding_sha256", canonical_sha256(unsigned),
            "Tool Attempt reservation authority digest does not match",
        )
        return self

    @classmethod
    def create(
        cls,
        **values: object,
    ) -> "ToolAttemptReservationAuthorityBinding":
        return create_with_digests(cls, digest_fields=("binding_sha256",), **values)


class AttemptReservationRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    reserved_by: AgentExecutionOwner
    consumer: AgentExecutionOwner
    attempt_id: str = Field(min_length=1, max_length=192)
    assignment_id: str | None = Field(default=None, min_length=1, max_length=192)
    parent_reservation_id: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    requested: BudgetLimitVector
    caller_idempotency_key: str = Field(min_length=1, max_length=200)
    tool_authority: ToolAttemptReservationAuthorityBinding | None = None

    @model_validator(mode="after")
    def validate_request(self) -> "AttemptReservationRequest":
        if self.requested.is_zero():
            raise ValueError("Attempt reservation request must be non-zero")
        if self.reserved_by.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("only Main may request a root Attempt reservation")
        if (
            self.reserved_by.task_execution_id != self.binding.execution_id
            or self.consumer.task_execution_id != self.binding.execution_id
        ):
            raise ValueError("Attempt reservation owner belongs to another task")
        if (
            self.consumer.identity.agent_kind is not AgentKind.MAIN
            or self.assignment_id is not None
            or self.parent_reservation_id is not None
        ):
            raise ValueError(
                "B06 exposes Child assignment tranches only; B08 owns Child Attempts"
            )
        authority = self.tool_authority
        if authority is not None and (
            authority.execution_id != self.binding.execution_id
            or authority.generation != self.binding.generation
            or authority.attempt_ref != self.attempt_id
            or authority.requested_sha256 != canonical_sha256(self.requested)
        ):
            raise ValueError("Tool Attempt reservation authority is foreign")
        return self


class AttemptReservationFailureRecord(WorkbenchV2Contract):
    """Immutable B06 fact for one expected Main Tool Attempt capacity refusal."""

    failure_ref: str = Field(min_length=1, max_length=192)
    request: AttemptReservationRequest
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    stable_key: str = Field(min_length=1, max_length=192)
    reason: AttemptReservationFailureReason
    source_budget_revision_before: int = Field(ge=1)
    source_budget_head_sha256_before: str = Field(pattern=_SHA256_PATTERN)
    failed_at_unix_ms: int = Field(ge=0)
    failure_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_failure(self, info: ValidationInfo) -> "AttemptReservationFailureRecord":
        expected_stable_key = _stable_ref(
            "b06-attempt-key",
            self.request.binding.execution_id,
            self.request.attempt_id,
        )
        expected_failure_ref = _stable_ref(
            "b06-attempt-reserve-failure",
            expected_stable_key,
            self.request_sha256,
        )
        if (
            canonical_sha256(self.request) != self.request_sha256
            or self.stable_key != expected_stable_key
            or self.failure_ref != expected_failure_ref
        ):
            raise ValueError("Attempt reservation failure identity conflicts")
        unsigned = self.model_dump(mode="json", exclude={"failure_sha256"})
        set_or_check_digest(
            self, info, "failure_sha256", canonical_sha256(unsigned),
            "Attempt reservation failure digest does not match",
        )
        return self


class AttemptReservationFailedEventData(WorkbenchV2Contract):
    failure: AttemptReservationFailureRecord


class ChildTrancheRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    parent_main: AgentExecutionOwner
    child: AgentExecutionOwner
    assignment_id: str = Field(min_length=1, max_length=192)
    requested: BudgetLimitVector
    caller_idempotency_key: str = Field(min_length=1, max_length=200)

    @model_validator(mode="after")
    def validate_request(self) -> "ChildTrancheRequest":
        if self.requested.is_zero():
            raise ValueError("Child tranche request must be non-zero")
        if self.parent_main.identity.agent_kind is not AgentKind.MAIN:
            raise ValueError("Child tranche must be reserved by Main")
        if self.child.identity.agent_kind is not AgentKind.CHILD:
            raise ValueError("Child tranche consumer must be Child")
        if (
            self.parent_main.task_execution_id != self.binding.execution_id
            or self.child.task_execution_id != self.binding.execution_id
            or self.child.assignment_id != self.assignment_id
        ):
            raise ValueError("Child tranche binding is inconsistent")
        return self


class ChildTrancheReservationFailureRecord(WorkbenchV2Contract):
    """Immutable B06 fact for one exact, controller-proven reserve rejection."""

    failure_ref: str = Field(min_length=1, max_length=192)
    request: ChildTrancheRequest
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    stable_key: str = Field(min_length=1, max_length=192)
    reason: ChildTrancheReservationFailureReason
    source_budget_revision_before: int = Field(ge=1)
    source_budget_head_sha256_before: str = Field(pattern=_SHA256_PATTERN)
    failed_at_unix_ms: int = Field(ge=0)
    failure_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_failure(self, info: ValidationInfo) -> "ChildTrancheReservationFailureRecord":
        expected_stable_key = _stable_ref(
            "b06-child-key",
            self.request.binding.execution_id,
            self.request.assignment_id,
        )
        expected_failure_ref = _stable_ref(
            "b06-child-reserve-failure",
            expected_stable_key,
            self.request_sha256,
        )
        if (
            canonical_sha256(self.request) != self.request_sha256
            or self.stable_key != expected_stable_key
            or self.failure_ref != expected_failure_ref
        ):
            raise ValueError("Child tranche reserve failure identity conflicts")
        unsigned = self.model_dump(mode="json", exclude={"failure_sha256"})
        set_or_check_digest(
            self, info, "failure_sha256", canonical_sha256(unsigned),
            "Child tranche reserve failure digest does not match",
        )
        return self


class ChildTrancheReservationFailedEventData(WorkbenchV2Contract):
    failure: ChildTrancheReservationFailureRecord


class UnpublishedChildTrancheCompensationRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    assignment_id: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    compensation_intent_ref: str = Field(min_length=1, max_length=192)
    reason: str = Field(min_length=1, max_length=192)
    caller_idempotency_key: str = Field(min_length=1, max_length=200)


class UnpublishedChildTrancheCompensationVerification(WorkbenchV2Contract):
    authority_ref: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=_SHA256_PATTERN)
    assignment_id: str = Field(min_length=1, max_length=192)
    compensation_intent_ref: str = Field(min_length=1, max_length=192)
    compensation_intent_payload_sha256: str = Field(pattern=_SHA256_PATTERN)
    compensation_intent_ledger_sequence: int = Field(ge=1)
    compensation_intent_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    identity_reservation_id: str = Field(min_length=1, max_length=192)
    identity_reservation_sha256: str = Field(pattern=_SHA256_PATTERN)
    assignment_absent: Literal[True] = True
    dispatch_absent: Literal[True] = True
    usage_absent: Literal[True] = True
    verification_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(
        self,
    ) -> "UnpublishedChildTrancheCompensationVerification":
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError(
                "unpublished Child tranche verification digest does not match"
            )
        return self


class UnpublishedChildTrancheCompensationRecord(WorkbenchV2Contract):
    compensation_ref: str = Field(min_length=1, max_length=192)
    request: UnpublishedChildTrancheCompensationRequest
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    verification: UnpublishedChildTrancheCompensationVerification
    released_unused: BudgetLimitVector
    compensated_at_unix_ms: int = Field(ge=0)
    compensation_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_compensation(self, info: ValidationInfo) -> "UnpublishedChildTrancheCompensationRecord":
        if (
            canonical_sha256(self.request) != self.request_sha256
            or self.verification.request_sha256 != self.request_sha256
            or self.verification.reservation_id != self.request.reservation_id
            or self.verification.assignment_id != self.request.assignment_id
            or self.verification.compensation_intent_ref
            != self.request.compensation_intent_ref
        ):
            raise ValueError("unpublished Child tranche compensation binding conflicts")
        unsigned = self.model_dump(mode="json", exclude={"compensation_sha256"})
        set_or_check_digest(
            self, info, "compensation_sha256", canonical_sha256(unsigned),
            "unpublished Child tranche compensation digest does not match",
        )
        return self


class UnpublishedChildTrancheCompensatedEventData(WorkbenchV2Contract):
    compensation: UnpublishedChildTrancheCompensationRecord


class DispatchAccountingRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    reservation_id: str = Field(min_length=1, max_length=192)
    effect_authorization_receipt_ref: str = Field(min_length=1, max_length=192)
    caller_idempotency_key: str = Field(min_length=1, max_length=200)


class UsageAccountingRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    reservation_id: str = Field(min_length=1, max_length=192)
    observation_ref: str = Field(min_length=1, max_length=192)
    cumulative_usage: MeasuredBudgetVector
    usage_receipt_ref: str = Field(min_length=1, max_length=192)
    measurement_binding: UsageMeasurementBinding | None = None
    caller_idempotency_key: str = Field(min_length=1, max_length=200)


class SettlementRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    reservation_id: str = Field(min_length=1, max_length=192)
    settlement_ref: str = Field(min_length=1, max_length=192)
    disposition: SettlementDisposition
    cumulative_usage: MeasuredBudgetVector
    usage_receipt_ref: str = Field(min_length=1, max_length=192)
    measurement_binding: UsageMeasurementBinding | None = None
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    progress_assessment_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    reconciliation_of: str | None = Field(default=None, min_length=1, max_length=192)
    caller_idempotency_key: str = Field(min_length=1, max_length=200)

    @model_validator(mode="after")
    def validate_request(self) -> "SettlementRequest":
        unknown = self.cumulative_usage.unknown_dimensions()
        if (
            self.disposition is SettlementDisposition.OUTCOME_UNKNOWN or unknown
        ) and self.responsibility_receipt_ref is None:
            raise ValueError("unknown settlement requires a responsibility receipt")
        if self.disposition is SettlementDisposition.RECONCILED:
            if (
                self.reconciliation_of is None
                or unknown
                or self.progress_assessment_ref is None
            ):
                raise ValueError(
                    "reconciliation requires known usage and prior settlement"
                )
        elif self.reconciliation_of is not None:
            raise ValueError("only reconciliation can name a prior settlement")
        if (
            self.disposition is SettlementDisposition.EXECUTED_NO_EFFECT
            and self.progress_assessment_ref is None
        ):
            raise ValueError("settlement disposition requires a progress assessment")
        # A no-progress NOT_EXECUTED request is only structurally representable
        # here.  The governor admits it solely for the typed B08 Child closure
        # path (or the existing exact unprepared-Step recovery path).
        return self


class ChildTerminalEvidence(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    assignment_id: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    child_result_record_ref: str = Field(min_length=1, max_length=192)
    child_result_sha256: str = Field(pattern=_SHA256_PATTERN)
    resource_released_receipt_ref: str = Field(min_length=1, max_length=192)
    cleanup_receipt_refs: tuple[str, ...] = Field(min_length=1, max_length=64)
    evidence_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_evidence(self) -> "ChildTerminalEvidence":
        if len(set(self.cleanup_receipt_refs)) != len(self.cleanup_receipt_refs):
            raise ValueError("child cleanup receipt refs must be unique")
        unsigned = self.model_dump(mode="json", exclude={"evidence_sha256"})
        if canonical_sha256(unsigned) != self.evidence_sha256:
            raise ValueError("child terminal evidence digest does not match")
        return self


class ChildClosureVerification(WorkbenchV2Contract):
    authority_ref: str = Field(min_length=1, max_length=192)
    evidence_sha256: str = Field(pattern=_SHA256_PATTERN)
    reservation_sha256: str = Field(pattern=_SHA256_PATTERN)
    verified_terminal_and_cleanup: RequiredTrue
    verification_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_verification(self) -> "ChildClosureVerification":
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("child closure verification digest does not match")
        return self


class ChildClosureVerifier(Protocol):
    def verify_child_closure(
        self,
        *,
        evidence: ChildTerminalEvidence,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> ChildClosureVerification | None: ...


class UnpublishedChildTrancheVerifier(Protocol):
    def verify_unpublished_child_tranche_compensation(
        self,
        *,
        request: UnpublishedChildTrancheCompensationRequest,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> UnpublishedChildTrancheCompensationVerification | None: ...


class ChildSettlementRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    settlement: SettlementRequest
    evidence: ChildTerminalEvidence
    verification: ChildClosureVerification


class ReservationSnapshot(WorkbenchV2Contract):
    reservation: BudgetReservation
    dispatch: BudgetDispatchRecord | None
    last_usage: MeasuredBudgetVector | None
    accounted_known: BudgetLimitVector
    unknown_dimensions: tuple[str, ...] = Field(max_length=64)
    retained_liability: BudgetLimitVector
    terminal_state: ReservationTerminalState
    settlement: BudgetSettlementRecord | None
    unpublished_child_compensation: UnpublishedChildTrancheCompensationRecord | None = (
        None
    )


class BudgetLedgerState(WorkbenchV2Contract):
    execution_id: str = Field(min_length=1, max_length=192)
    envelope: BudgetEnvelope | None
    mode: BudgetMode
    soft_remaining: BudgetLimitVector
    total_known_consumed: BudgetLimitVector
    root_remaining: RemainingBudgetVector
    reservations: tuple[ReservationSnapshot, ...] = Field(
        default=(), max_length=100_000
    )
    child_tranche_reservation_failures: tuple[
        ChildTrancheReservationFailureRecord, ...
    ] = Field(default=(), max_length=100_000)
    attempt_reservation_failures: tuple[
        AttemptReservationFailureRecord, ...
    ] = Field(default=(), max_length=100_000)
    step_decisions: tuple[StepGrantDecisionRecord, ...] = Field(
        default=(), max_length=100_000
    )
    continuation_decisions: tuple[ContinuationDecisionRecord, ...] = Field(
        default=(), max_length=100_000
    )
    progress_observations: tuple[ProgressObservation, ...] = Field(
        default=(), max_length=100_000
    )
    progress_assessments: tuple[ProgressAssessment, ...] = Field(
        default=(), max_length=100_000
    )
    fuse: FuseRecord | None
    closure_step_id: str | None = Field(default=None, min_length=1, max_length=192)
    aggregate_revision: int = Field(ge=0)
    head_event_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    generation: int = Field(ge=0)

    def reservation(self, reservation_id: str) -> ReservationSnapshot | None:
        return next(
            (
                item
                for item in self.reservations
                if item.reservation.reservation_id == reservation_id
            ),
            None,
        )


def framework_budget_projection_from_state(
    state: BudgetLedgerState,
) -> FrameworkBudgetProjection:
    """Project the canonical B06 state without provider telemetry dimensions."""

    envelope = state.envelope
    if envelope is None:
        raise B06ConflictError("framework budget projection requires a root envelope")
    liability_refs = tuple(
        sorted(
            {
                snapshot.settlement.responsibility_receipt_ref
                for snapshot in state.reservations
                if snapshot.settlement is not None
                and snapshot.settlement.responsibility_receipt_ref is not None
            }
        )
    )
    return FrameworkBudgetProjection(
        source="b06",
        mode=state.mode.value,
        hard_envelope_sha256=envelope.hard_envelope_sha256,
        hard_limits=FrameworkBudgetVector.from_budget(envelope.policy.hard_limits),
        soft_remaining=FrameworkBudgetVector.from_budget(state.soft_remaining),
        total_consumed=FrameworkBudgetVector.from_budget(
            state.total_known_consumed
        ),
        remaining=FrameworkRemainingBudgetVector.from_budget(state.root_remaining),
        grant_count=(
            1
            + sum(
                not decision.granted_tranche.is_zero()
                or not decision.closure_tranche.is_zero()
                for decision in state.continuation_decisions
            )
        ),
        reservation_count=len(state.reservations),
        dispatch_count=sum(
            snapshot.dispatch is not None for snapshot in state.reservations
        ),
        settlement_count=sum(
            snapshot.settlement is not None for snapshot in state.reservations
        ),
        unknown_liability_refs=liability_refs,
        emergency_fused=state.fuse is not None,
        canonical_budget_state_sha256=canonical_sha256(state),
    )


def _usage_delta(
    prior: MeasuredBudgetVector | None,
    current: MeasuredBudgetVector,
) -> tuple[BudgetLimitVector, tuple[str, ...]]:
    delta: dict[str, int] = {}
    unknown: list[str] = []
    for field in FRAMEWORK_BUDGET_DIMENSIONS:
        new = getattr(current, field)
        old = getattr(prior, field) if prior is not None else None
        if new.state is MeasurementState.UNKNOWN:
            if old is not None and old.state is MeasurementState.KNOWN:
                raise B06ConflictError(
                    "usage measurement regressed from known to unknown"
                )
            delta[field] = 0
            unknown.append(field)
            continue
        if new.state is MeasurementState.UNREPORTED:
            if old is not None and old.state is MeasurementState.KNOWN:
                raise B06ConflictError(
                    "usage observation regressed from known to unreported"
                )
            delta[field] = 0
            continue
        assert new.value is not None
        if old is None or old.state is not MeasurementState.KNOWN:
            delta[field] = new.value
        else:
            assert old.value is not None
            if new.value < old.value:
                raise B06ConflictError("cumulative usage regressed")
            delta[field] = new.value - old.value
    return _vector(delta), tuple(unknown)


def _tool_liability_is_reserved(snapshot: ReservationSnapshot) -> bool:
    return (
        snapshot.reservation.kind is ReservationKind.ATTEMPT
        and snapshot.dispatch is not None
        and snapshot.dispatch.binding_verification.effect_kind == "tool"
    )


def _root_remaining(
    *,
    hard: BudgetLimitVector,
    consumed: BudgetLimitVector,
    reservations: Mapping[str, ReservationSnapshot],
) -> RemainingBudgetVector:
    liability = BudgetLimitVector.zero()
    unknown: set[str] = set()
    for snapshot in reservations.values():
        liability = _add(liability, snapshot.retained_liability)
        if (snapshot.terminal_state is not ReservationTerminalState.SETTLED
                and not _tool_liability_is_reserved(snapshot)):
            unknown.update(snapshot.unknown_dimensions)
        # A tool's unresolved usage keeps its reserved liability charged above.
        # It must not turn unrelated model/child budgets into unknown amounts.
    committed = _add(consumed, liability)
    payload: dict[str, BudgetMeasurement] = {}
    for field in FRAMEWORK_BUDGET_DIMENSIONS:
        if field in unknown:
            payload[field] = BudgetMeasurement.unknown()
        else:
            payload[field] = BudgetMeasurement.known(
                max(0, getattr(hard, field) - getattr(committed, field))
            )
    return RemainingBudgetVector(**payload)


def _known_remaining_limits(
    remaining: RemainingBudgetVector,
) -> BudgetLimitVector | None:
    if any(
        getattr(remaining, field).state is MeasurementState.UNKNOWN
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    ):
        return None
    return _vector(
        {
            field: getattr(remaining, field).value
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _child_tranche_reservation_failure_reason(
    *,
    requested: BudgetLimitVector,
    envelope: BudgetEnvelope,
    mode: BudgetMode,
    soft: BudgetLimitVector,
    consumed: BudgetLimitVector,
    reservations: Mapping[str, ReservationSnapshot],
) -> ChildTrancheReservationFailureReason | None:
    if mode is not BudgetMode.ACTIVE:
        return ChildTrancheReservationFailureReason.BUDGET_MODE_CLOSED
    if not _less_equal(requested, soft):
        return ChildTrancheReservationFailureReason.INSUFFICIENT_SOFT_TRANCHE
    remaining = _root_remaining(
        hard=envelope.policy.hard_limits,
        consumed=consumed,
        reservations=reservations,
    )
    known = _known_remaining_limits(remaining)
    if known is None:
        return ChildTrancheReservationFailureReason.ROOT_REMAINING_UNKNOWN
    if not _less_equal(requested, known):
        return ChildTrancheReservationFailureReason.INSUFFICIENT_ROOT_REMAINING
    return None


def _attempt_reservation_failure_reason(
    *,
    requested: BudgetLimitVector,
    envelope: BudgetEnvelope,
    mode: BudgetMode,
    soft: BudgetLimitVector,
    consumed: BudgetLimitVector,
    reservations: Mapping[str, ReservationSnapshot],
) -> AttemptReservationFailureReason | None:
    if mode is not BudgetMode.ACTIVE:
        return AttemptReservationFailureReason.BUDGET_MODE_CLOSED
    remaining = _root_remaining(
        hard=envelope.policy.hard_limits,
        consumed=consumed,
        reservations=reservations,
    )
    known = _known_remaining_limits(remaining)
    if known is None:
        return AttemptReservationFailureReason.ROOT_REMAINING_UNKNOWN
    if not _less_equal(requested, known):
        return AttemptReservationFailureReason.INSUFFICIENT_ROOT_REMAINING
    if not _less_equal(requested, soft):
        return AttemptReservationFailureReason.INSUFFICIENT_SOFT_TRANCHE
    return None


def _tool_attempt_authority_matches_policy(
    request: AttemptReservationRequest,
    envelope: BudgetEnvelope,
) -> bool:
    authority = request.tool_authority
    if authority is None:
        # Once a Task freezes Tool profiles, every root ATTEMPT is a Tool
        # Attempt and must prove its exact descriptor/profile authority.  A
        # future non-Tool Attempt needs its own explicit reservation kind and
        # verifier instead of sharing this path without an authority.
        return not envelope.policy.tool_attempt_profiles
    policy = envelope.policy
    profile = policy.tool_attempt_profile(authority.descriptor_ref)
    return bool(
        profile is not None
        and policy.management_tool_registry_sha256
        == authority.management_registry_sha256
        and policy.policy_sha256 == authority.budget_policy_sha256
        and profile.profile_ref == authority.profile_ref
        and profile.profile_sha256 == authority.profile_sha256
        and profile.descriptor_sha256 == authority.descriptor_sha256
        and profile.cost_class_ref == authority.cost_class_ref
        and profile.rate_scope_ref == authority.rate_scope_ref
        and profile.retry_policy_ref == authority.retry_policy_ref
        and profile.timeout_ms == authority.timeout_ms
        and profile.reservation == request.requested
        and canonical_sha256(request.requested) == authority.requested_sha256
    )


def _step_input_capacity(
    *,
    effective_input_tokens: int,
    template: BudgetLimitVector,
    soft: BudgetLimitVector,
    root: BudgetLimitVector,
) -> int:
    fixed_dimensions = FRAMEWORK_BUDGET_DIMENSIONS
    if any(
        getattr(template, field) > getattr(soft, field)
        or getattr(template, field) > getattr(root, field)
        for field in fixed_dimensions
    ):
        return 0
    return max(0, effective_input_tokens)


def _artifact_digests(artifacts: tuple[ArtifactRef, ...]) -> tuple[str, ...]:
    return tuple(canonical_sha256(item) for item in artifacts)


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}-{canonical_sha256([str(item) for item in parts])[:48]}"


def _step_grant_identity(
    *,
    execution_id: str,
    generation: int,
    plan_revision_id: str,
    active_plan_item_id: str,
    projection_prepared_ref: str | None = None,
) -> tuple[str, str, str]:
    logical_key = _stable_ref(
        "b06-step-key",
        execution_id,
        generation,
        plan_revision_id,
        active_plan_item_id,
        *((projection_prepared_ref,) if projection_prepared_ref is not None else ()),
    )
    return (
        logical_key,
        _stable_ref("b06-step-decision", logical_key),
        _stable_ref("b06-step-reservation", logical_key),
    )


def _assert_exact_step_grant_identity(
    decision: StepGrantDecisionRecord,
    reservation: BudgetReservation | None,
    *,
    envelope: B06EventEnvelope | None = None,
) -> None:
    request = decision.request
    logical_key, decision_ref, reservation_id = _step_grant_identity(
        execution_id=request.execution_id,
        generation=request.generation,
        plan_revision_id=request.plan_revision_id,
        active_plan_item_id=request.active_plan_item_id,
        projection_prepared_ref=(
            request.projection_prepared_authority.projection_prepared_ref
        ),
    )
    if decision.logical_step_key != logical_key:
        # Historical grants used the plan revision as their per-turn identity.
        logical_key, decision_ref, reservation_id = _step_grant_identity(
            execution_id=request.execution_id,
            generation=request.generation,
            plan_revision_id=request.plan_revision_id,
            active_plan_item_id=request.active_plan_item_id,
        )
    request_sha256 = canonical_sha256(request)
    if (
        decision.logical_step_key != logical_key
        or decision.decision_ref != decision_ref
        or decision.idempotency_key != logical_key
        or decision.request_sha256 != request_sha256
    ):
        raise B06CorruptionError("Step grant deterministic identity conflicts")
    if envelope is not None and (
        envelope.command_id
        != _stable_ref(
            "b06-command",
            "budget.step-grant",
            request.execution_id,
            logical_key,
        )
        or envelope.command_payload_sha256 != request_sha256
        or decision.governor_sequence != envelope.aggregate_revision
    ):
        raise B06CorruptionError("Step grant command identity conflicts")
    granted = decision.decision in {BudgetDecision.APPROVED, BudgetDecision.REDUCED}
    if not granted:
        if decision.reservation_id is not None or reservation is not None:
            raise B06CorruptionError("refused Step carries a deterministic reservation")
        return
    if reservation is None or (
        decision.reservation_id != reservation_id
        or reservation.reservation_id != reservation_id
        or reservation.stable_key != logical_key
        or reservation.request_sha256 != request_sha256
        or reservation.execution_id != request.execution_id
        or reservation.generation != request.generation
        or reservation.subject_ref != request.active_plan_item_id
    ):
        raise B06CorruptionError("Step reservation deterministic identity conflicts")


def _unprepared_step_recovery_measurement_binding(
    *,
    reservation: BudgetReservation,
    authority: StepProjectionAuthorityRef,
    generation: int,
    measured_at_unix_ms: int,
) -> UsageMeasurementBinding:
    cumulative_usage = MeasuredBudgetVector.known_zero()
    evidence_values = {
        "authority_ref": UNPREPARED_STEP_GRANT_RECOVERY_AUTHORITY_REF,
        "execution_id": reservation.execution_id,
        "reservation_id": reservation.reservation_id,
        "reservation_sha256": reservation.reservation_sha256,
        "projection_prepared_ref": authority.projection_prepared_ref,
        "projection_event_sha256": (
            canonical_sha256(authority)
            if isinstance(authority, StepPreparationPhaseAuthorityRef)
            else authority.event_sha256
        ),
        "recovery_generation": generation,
        "effect_dispatched": False,
    }
    evidence_ref = _stable_ref(
        "b06-unprepared-step-evidence",
        reservation.reservation_id,
        canonical_sha256(authority)
        if isinstance(authority, StepPreparationPhaseAuthorityRef)
        else authority.event_sha256,
    )
    evidence_sha256 = _fields_sha256(evidence_values)
    result_ref = _stable_ref(
        "b06-unprepared-step-result",
        reservation.reservation_id,
        generation,
    )
    result_sha256 = canonical_sha256(
        {
            "result_ref": result_ref,
            "disposition": SettlementDisposition.CANCELLED_NOT_EXECUTED,
            "cumulative_usage": cumulative_usage.model_dump(mode="json"),
            "evidence_sha256": evidence_sha256,
        }
    )
    provenance_values = {
        "schema_version": "1.0",
        "authority_ref": UNPREPARED_STEP_GRANT_RECOVERY_AUTHORITY_REF,
        "source_kind": MeasurementSourceKind.LOCAL_NO_EXECUTION,
        "source_receipt_ref": evidence_ref,
        "source_receipt_sha256": evidence_sha256,
        "attempt_ref": authority.projection_prepared_ref,
        "generation": generation,
        "method_ref": "b06.unprepared-step-grant.zero-use-v1",
        "measured_at_unix_ms": measured_at_unix_ms,
        "cumulative": True,
    }
    provenance = create_with_digests(
        MeasurementProvenance, digest_fields=("provenance_sha256",),
        **provenance_values,
    )
    values = {
        "schema_version": "1.0",
        "authority_ref": UNPREPARED_STEP_GRANT_RECOVERY_AUTHORITY_REF,
        "execution_id": reservation.execution_id,
        "generation": generation,
        "reservation_id": reservation.reservation_id,
        "reservation_sha256": reservation.reservation_sha256,
        "dispatch_ref": None,
        "dispatch_sha256": None,
        "effect_receipt_ref": None,
        "effect_receipt_sha256": None,
        "attempt_ref": authority.projection_prepared_ref,
        "result_ref": result_ref,
        "result_sha256": result_sha256,
        "cumulative_usage": cumulative_usage,
        "provenance": (provenance,),
        "no_execution_evidence_ref": evidence_ref,
        "no_execution_evidence_sha256": evidence_sha256,
        "responsibility_receipt_ref": None,
    }
    return create_with_digests(
        UsageMeasurementBinding, digest_fields=("binding_sha256",),
        **values,
    )


def _effect_started_before_budget_barrier(
    *,
    fold: B06FoldState,
    state: BudgetLedgerState,
    verification: DispatchBindingVerification,
) -> bool:
    barrier_sequences: list[int] = []
    closure_step_ids: set[str] = set()
    for item in fold.decoded_events:
        if isinstance(item.body, FuseActivatedEventData):
            barrier_sequences.append(item.record.transaction_sequence)
        elif (
            isinstance(item.body, SettlementRecordedEventData)
            and item.body.settlement.terminal_state
            is ReservationTerminalState.UNKNOWN_LIABILITY
        ):
            barrier_sequences.append(item.record.transaction_sequence)
        elif (
            isinstance(item.body, ContinuationDecisionEventData)
            and item.body.decision.decision is BudgetDecision.REFUSED
        ):
            barrier_sequences.append(item.record.transaction_sequence)
            if item.body.decision.closure_step_id is not None:
                closure_step_ids.add(item.body.decision.closure_step_id)
    if not barrier_sequences:
        return False
    if closure_step_ids and (
        len(closure_step_ids) != 1
        or state.closure_step_id not in closure_step_ids
        or verification.step_id != state.closure_step_id
    ):
        return False
    return verification.effect_started_sequence < min(barrier_sequences)


def _replace_reservation(
    reservations: dict[str, ReservationSnapshot], snapshot: ReservationSnapshot
) -> None:
    reservations[snapshot.reservation.reservation_id] = snapshot


@dataclass(frozen=True, slots=True)
class _BudgetProjectionCursor:
    """Immutable continuation state for the live B06 projection.

    The public ledger state deliberately exposes only business state.  These
    indexes are the semantic fold's private state, so advancing a verified
    suffix never has to rediscover uniqueness facts by replaying the prefix.
    """

    fold: B06FoldState
    state: BudgetLedgerState
    source_event_count: int
    source_tail: DomainEventRecord | None
    observation_refs: frozenset[str]
    usage_refs: frozenset[str]
    dispatch_refs: frozenset[str]
    settlement_refs: frozenset[str]
    stable_reservation_keys: frozenset[str]
    failed_child_stable_keys: frozenset[str]
    failed_attempt_stable_keys: frozenset[str]
    logical_step_keys: frozenset[str]
    continuation_refs: frozenset[str]
    continuation_proposal_ids: frozenset[str]
    continuation_sha256s: frozenset[str]
    continuation_assessment_refs: frozenset[str]
    attempt_overage_dimensions: frozenset[str]


class BudgetLedgerProjector:
    """Pure semantic fold over the already chain-verified B06 stream."""

    def __init__(self, progress_evaluator: ProgressEvaluator | None = None) -> None:
        self._progress = progress_evaluator or ProgressEvaluator()
        self._projection_lineage = (
            (BudgetLedgerProjector, ProgressEvaluator)
            if type(self) is BudgetLedgerProjector and progress_evaluator is None else self
        )

    def project(self, fold: B06FoldState) -> BudgetLedgerState:
        return self._project_cursor(fold=fold, previous=None).state

    def advance(
        self,
        *,
        previous: _BudgetProjectionCursor | None,
        fold: B06FoldState,
    ) -> _BudgetProjectionCursor:
        """Project only the verified B06 suffix following ``previous``."""

        return self._project_cursor(fold=fold, previous=previous)

    def _project_cursor(
        self,
        *,
        fold: B06FoldState,
        previous: _BudgetProjectionCursor | None,
    ) -> _BudgetProjectionCursor:
        if previous is None:
            start_index = 0
            envelope: BudgetEnvelope | None = None
            mode = BudgetMode.ACTIVE
            soft = BudgetLimitVector.zero()
            consumed = BudgetLimitVector.zero()
            reservations: dict[str, ReservationSnapshot] = {}
            child_tranche_failures: list[ChildTrancheReservationFailureRecord] = []
            attempt_failures: list[AttemptReservationFailureRecord] = []
            step_decisions: list[StepGrantDecisionRecord] = []
            continuation_decisions: list[ContinuationDecisionRecord] = []
            observations: list[ProgressObservation] = []
            assessments: list[ProgressAssessment] = []
            fuse: FuseRecord | None = None
            closure_step_id: str | None = None
            observation_refs: set[str] = set()
            usage_refs: set[str] = set()
            dispatch_refs: set[str] = set()
            settlement_refs: set[str] = set()
            stable_reservation_keys: set[str] = set()
            failed_child_stable_keys: set[str] = set()
            failed_attempt_stable_keys: set[str] = set()
            logical_step_keys: set[str] = set()
            continuation_refs: set[str] = set()
            continuation_proposal_ids: set[str] = set()
            continuation_sha256s: set[str] = set()
            continuation_assessment_refs: set[str] = set()
            attempt_overage_dimensions: set[str] = set()
        else:
            prior_fold = previous.fold
            prior_state = previous.state
            start_index = prior_fold.aggregate_revision
            if (
                prior_fold.execution_id != fold.execution_id
                or start_index > fold.aggregate_revision
                or (
                    start_index > 0
                    and (
                        len(fold.decoded_events) < start_index
                        or fold.decoded_events[start_index - 1]
                        is not prior_fold.decoded_events[-1]
                    )
                )
                or prior_state.aggregate_revision != start_index
                or prior_state.head_event_sha256 != prior_fold.head_event_sha256
            ):
                raise B06CorruptionError(
                    "B06 projection continuation is not a verified stream prefix"
                )
            envelope = prior_state.envelope
            mode = prior_state.mode
            soft = prior_state.soft_remaining
            consumed = prior_state.total_known_consumed
            reservations = {
                item.reservation.reservation_id: item
                for item in prior_state.reservations
            }
            child_tranche_failures = list(
                prior_state.child_tranche_reservation_failures
            )
            attempt_failures = list(prior_state.attempt_reservation_failures)
            step_decisions = list(prior_state.step_decisions)
            continuation_decisions = list(prior_state.continuation_decisions)
            observations = list(prior_state.progress_observations)
            assessments = list(prior_state.progress_assessments)
            fuse = prior_state.fuse
            closure_step_id = prior_state.closure_step_id
            observation_refs = set(previous.observation_refs)
            usage_refs = set(previous.usage_refs)
            dispatch_refs = set(previous.dispatch_refs)
            settlement_refs = set(previous.settlement_refs)
            stable_reservation_keys = set(previous.stable_reservation_keys)
            failed_child_stable_keys = set(previous.failed_child_stable_keys)
            failed_attempt_stable_keys = set(previous.failed_attempt_stable_keys)
            logical_step_keys = set(previous.logical_step_keys)
            continuation_refs = set(previous.continuation_refs)
            continuation_proposal_ids = set(previous.continuation_proposal_ids)
            continuation_sha256s = set(previous.continuation_sha256s)
            continuation_assessment_refs = set(
                previous.continuation_assessment_refs
            )
            attempt_overage_dimensions = set(previous.attempt_overage_dimensions)

        for event_index in range(start_index, len(fold.decoded_events)):
            item = fold.decoded_events[event_index]
            body = item.body
            sequence = item.envelope.aggregate_revision
            basis = item.envelope.basis
            if isinstance(basis, B06ControllerEventBasis) and not (
                isinstance(body, FuseActivatedEventData)
                and body.fuse.effective_trigger_kind
                is FuseTriggerKind.CONTROL_EMERGENCY
            ):
                raise B06CorruptionError(
                    "controller B06 basis may only activate a control emergency fuse"
                )
            if isinstance(body, RootOpenedEventData):
                if (
                    envelope is not None
                    or fuse is not None
                    or not isinstance(basis, B06EventBasis)
                ):
                    raise B06CorruptionError(
                        "TaskExecution has multiple root envelopes"
                    )
                envelope = body.envelope
                if (
                    envelope.execution_id != fold.execution_id
                    or envelope.main_agent_owner_sha256 != basis.main_agent_owner_sha256
                    or body.initial_grant.granted_tranche
                    != envelope.policy.initial_soft_tranche
                    or body.initial_grant.governor_sequence != sequence
                    or body.initial_grant.settings_revision
                    != envelope.policy.settings_revision
                    or body.initial_grant.root_remaining_after
                    != _remaining_known(envelope.policy.hard_limits)
                ):
                    raise B06CorruptionError("root envelope/grant binding is invalid")
                soft = body.initial_grant.granted_tranche
                continue

            if envelope is None:
                if (
                    isinstance(body, FuseActivatedEventData)
                    and isinstance(basis, B06ControllerEventBasis)
                    and body.fuse.effective_trigger_kind
                    is FuseTriggerKind.CONTROL_EMERGENCY
                    and fuse is None
                    and body.fuse.execution_id == fold.execution_id
                    and body.fuse.triggering_dimensions == ()
                    and body.fuse.root_remaining_at_fuse is None
                ):
                    fuse = body.fuse
                    mode = BudgetMode.FUSED
                    continue
                raise B06CorruptionError("B06 event predates the unique root envelope")

            if isinstance(body, ProgressObservationRecorded):
                observation = body.observation
                verification = body.binding_verification
                if (
                    observation.execution_id != fold.execution_id
                    or observation.generation != basis.generation
                    or observation.observation_id in observation_refs
                    or verification.b04_head_sequence != basis.previous_head_sequence
                    or verification.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or verification.main_agent_owner_sha256
                    != basis.main_agent_owner_sha256
                    or verification.session_id != basis.session_id
                    or verification.lease_id != basis.lease_id
                ):
                    raise B06CorruptionError("progress observation identity conflicts")
                observation_refs.add(observation.observation_id)
                observations.append(observation)
                continue

            if isinstance(body, ProgressAssessmentRecorded):
                assessment = body.assessment
                candidates = tuple(
                    row
                    for row in observations
                    if row.observation_id == assessment.observation_id
                )
                if len(candidates) != 1:
                    raise B06CorruptionError(
                        "progress assessment lacks one observation"
                    )
                observation = candidates[0]
                expected = self._progress.assess(
                    observation,
                    history=tuple(
                        row
                        for row in observations
                        if row.observation_id != observation.observation_id
                    ),
                )
                if assessment != expected or any(
                    row.assessment_id == assessment.assessment_id for row in assessments
                ):
                    raise B06CorruptionError("progress assessment is not factual")
                assessments.append(assessment)
                continue

            if isinstance(body, ChildTrancheReservationFailedEventData):
                failure = body.failure
                request = failure.request
                expected_reason = _child_tranche_reservation_failure_reason(
                    requested=request.requested,
                    envelope=envelope,
                    mode=mode,
                    soft=soft,
                    consumed=consumed,
                    reservations=reservations,
                )
                if (
                    request.binding.execution_id != fold.execution_id
                    or request.binding.generation != basis.generation
                    or request.binding.b04_head_sequence
                    != basis.previous_head_sequence
                    or request.binding.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or request.binding.lease_id != basis.lease_id
                    or canonical_sha256(request.parent_main.identity.as_ref())
                    != envelope.main_agent_owner_sha256
                    or request.child.parent_main_agent
                    != request.parent_main.identity.as_ref()
                    or failure.source_budget_revision_before != sequence - 1
                    or failure.source_budget_head_sha256_before
                    != (item.envelope.previous_event_sha256 or "0" * 64)
                    or expected_reason is None
                    or failure.reason is not expected_reason
                    or failure.stable_key in stable_reservation_keys
                    or failure.stable_key in failed_child_stable_keys
                ):
                    raise B06CorruptionError(
                        "Child tranche reserve failure is not an exact known fact"
                    )
                failed_child_stable_keys.add(failure.stable_key)
                child_tranche_failures.append(failure)
                continue

            if isinstance(body, AttemptReservationFailedEventData):
                failure = body.failure
                request = failure.request
                expected_reason = _attempt_reservation_failure_reason(
                    requested=request.requested,
                    envelope=envelope,
                    mode=mode,
                    soft=soft,
                    consumed=consumed,
                    reservations=reservations,
                )
                if (
                    request.binding.execution_id != fold.execution_id
                    or request.binding.generation != basis.generation
                    or request.binding.b04_head_sequence
                    != basis.previous_head_sequence
                    or request.binding.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or request.binding.lease_id != basis.lease_id
                    or canonical_sha256(request.reserved_by.identity.as_ref())
                    != envelope.main_agent_owner_sha256
                    or request.consumer != request.reserved_by
                    or not _tool_attempt_authority_matches_policy(request, envelope)
                    or failure.source_budget_revision_before != sequence - 1
                    or failure.source_budget_head_sha256_before
                    != (item.envelope.previous_event_sha256 or "0" * 64)
                    or expected_reason is None
                    or failure.reason is not expected_reason
                    or failure.stable_key in stable_reservation_keys
                    or failure.stable_key in failed_attempt_stable_keys
                ):
                    raise B06CorruptionError(
                        "Attempt reservation failure is not an exact known fact"
                    )
                failed_attempt_stable_keys.add(failure.stable_key)
                attempt_failures.append(failure)
                continue

            if isinstance(body, ReservationCreatedEventData):
                reservation = body.reservation
                if (
                    reservation.stable_key in stable_reservation_keys
                    or reservation.stable_key in failed_child_stable_keys
                    or reservation.stable_key in failed_attempt_stable_keys
                ):
                    raise B06CorruptionError("reservation stable key was reused")
                if (
                    reservation.generation != basis.generation
                    or canonical_sha256(reservation.reserved_by.identity.as_ref())
                    != envelope.main_agent_owner_sha256
                ):
                    raise B06CorruptionError("reservation generation conflicts")
                self._assert_reservation_allowed(
                    reservation=reservation,
                    envelope=envelope,
                    mode=mode,
                    soft=soft,
                    consumed=consumed,
                    reservations=reservations,
                )
                soft = _subtract(soft, reservation.reserved)
                snapshot = ReservationSnapshot(
                    reservation=reservation,
                    dispatch=None,
                    last_usage=None,
                    accounted_known=BudgetLimitVector.zero(),
                    unknown_dimensions=(),
                    retained_liability=reservation.reserved,
                    terminal_state=ReservationTerminalState.ACTIVE,
                    settlement=None,
                )
                _replace_reservation(reservations, snapshot)
                stable_reservation_keys.add(reservation.stable_key)
                continue

            if isinstance(body, StepGrantEventData):
                decision = body.decision
                if (
                    decision.logical_step_key in logical_step_keys
                    or decision.governor_sequence != sequence
                ):
                    raise B06CorruptionError("Step grant sequence/key conflicts")
                _assert_exact_step_grant_identity(
                    decision,
                    body.reservation,
                    envelope=item.envelope,
                )
                if (
                    decision.request.execution_id != fold.execution_id
                    or decision.request.generation != basis.generation
                    or decision.request.b04_head_sequence
                    != basis.previous_head_sequence
                    or decision.request.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or decision.request.lease_id != basis.lease_id
                    or decision.binding_verification.session_id != basis.session_id
                    or decision.binding_verification.route_settings_revision
                    != envelope.policy.settings_revision
                    or decision.binding_verification.route_admission_task_settings_sha256
                    != envelope.policy.admission_task_settings_sha256
                ):
                    raise B06CorruptionError(
                        "Step grant exact B04/Task-settings binding conflicts"
                    )
                granted = decision.decision in {
                    BudgetDecision.APPROVED,
                    BudgetDecision.REDUCED,
                }
                remaining_before = _root_remaining(
                    hard=envelope.policy.hard_limits,
                    consumed=consumed,
                    reservations=reservations,
                )
                known_remaining = _known_remaining_limits(remaining_before)
                maximum = 0
                if mode is BudgetMode.ACTIVE and known_remaining is not None:
                    maximum = _step_input_capacity(
                        effective_input_tokens=(
                            decision.request.effective_input_limit_tokens
                        ),
                        template=envelope.policy.maximum_step_attempt_reservation,
                        soft=soft,
                        root=known_remaining,
                    )
                expected_granted = maximum if maximum > 0 else 0
                expected_decision = (
                    BudgetDecision.EMERGENCY_FUSED
                    if mode is BudgetMode.FUSED
                    else (
                        BudgetDecision.REFUSED
                        if expected_granted == 0
                        else (
                            BudgetDecision.APPROVED
                            if expected_granted
                            == decision.request.effective_input_limit_tokens
                            else BudgetDecision.REDUCED
                        )
                    )
                )
                if (
                    decision.decision is not expected_decision
                    or decision.granted_input_tokens != expected_granted
                ):
                    raise B06CorruptionError(
                        "Step grant does not match proven capacity"
                    )
                if granted:
                    if body.reservation is None:
                        raise B06CorruptionError("granted Step lacks its reservation")
                    if any(
                        snapshot.reservation.kind is ReservationKind.STEP
                        and snapshot.terminal_state is ReservationTerminalState.ACTIVE
                        for snapshot in reservations.values()
                    ):
                        raise B06CorruptionError(
                            "multiple active Step reservations are not allowed"
                        )
                    reservation = body.reservation
                    if reservation.reservation_id != decision.reservation_id:
                        raise B06CorruptionError("Step decision reservation conflicts")
                    expected_reservation = framework_only_step_reservation(
                        envelope.policy.maximum_step_attempt_reservation,
                    )
                    if (
                        reservation.kind is not ReservationKind.STEP
                        or reservation.reserved != expected_reservation
                        or reservation.subject_ref
                        != decision.request.active_plan_item_id
                        or reservation.request_sha256 != decision.request_sha256
                        or canonical_sha256(reservation.reserved_by.identity.as_ref())
                        != envelope.main_agent_owner_sha256
                        or reservation.closure_authorized
                        != (mode is BudgetMode.CLOSURE_ONLY)
                    ):
                        raise B06CorruptionError(
                            "Step reservation is not the exact grant"
                        )
                    if reservation.stable_key in stable_reservation_keys:
                        raise B06CorruptionError(
                            "Step reservation stable key was reused"
                        )
                    self._assert_reservation_allowed(
                        reservation=reservation,
                        envelope=envelope,
                        mode=mode,
                        soft=soft,
                        consumed=consumed,
                        reservations=reservations,
                    )
                    soft = _subtract(soft, reservation.reserved)
                    _replace_reservation(
                        reservations,
                        ReservationSnapshot(
                            reservation=reservation,
                            dispatch=None,
                            last_usage=None,
                            accounted_known=BudgetLimitVector.zero(),
                            unknown_dimensions=(),
                            retained_liability=reservation.reserved,
                            terminal_state=ReservationTerminalState.ACTIVE,
                            settlement=None,
                        ),
                    )
                    stable_reservation_keys.add(reservation.stable_key)
                elif body.reservation is not None:
                    raise B06CorruptionError("refused Step carries a reservation")
                expected_remaining = _root_remaining(
                    hard=envelope.policy.hard_limits,
                    consumed=consumed,
                    reservations=reservations,
                )
                if decision.root_remaining_after != expected_remaining:
                    raise B06CorruptionError(
                        "Step grant root remaining projection drifted"
                    )
                if mode is BudgetMode.FUSED and (
                    decision.decision is not BudgetDecision.EMERGENCY_FUSED
                ):
                    raise B06CorruptionError("fused root approved/refused a fresh Step")
                if mode is not BudgetMode.FUSED and (
                    decision.decision is BudgetDecision.EMERGENCY_FUSED
                ):
                    raise B06CorruptionError("Step claims an absent emergency fuse")
                logical_step_keys.add(decision.logical_step_key)
                step_decisions.append(decision)
                continue

            if isinstance(
                body,
                UnpublishedChildTrancheCompensatedEventData,
            ):
                compensation = body.compensation
                request = compensation.request
                snapshot = reservations.get(request.reservation_id)
                if (
                    snapshot is None
                    or snapshot.reservation.kind is not ReservationKind.CHILD_TRANCHE
                    or snapshot.reservation.assignment_id != request.assignment_id
                    or snapshot.reservation.subject_ref != request.assignment_id
                    or snapshot.terminal_state is not ReservationTerminalState.ACTIVE
                    or snapshot.dispatch is not None
                    or snapshot.last_usage is not None
                    or not snapshot.accounted_known.is_zero()
                    or snapshot.unknown_dimensions
                    or snapshot.settlement is not None
                    or snapshot.unpublished_child_compensation is not None
                    or compensation.released_unused != snapshot.retained_liability
                    or compensation.released_unused != snapshot.reservation.reserved
                    or request.binding.execution_id != fold.execution_id
                    or request.binding.generation != basis.generation
                    or request.binding.b04_head_sequence != basis.previous_head_sequence
                    or request.binding.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or request.binding.lease_id != basis.lease_id
                    or compensation.verification.execution_id != fold.execution_id
                    or compensation.verification.generation != basis.generation
                    or compensation.verification.reservation_sha256
                    != snapshot.reservation.reservation_sha256
                ):
                    raise B06CorruptionError(
                        "unpublished Child compensation is not exact and unused"
                    )
                if mode is BudgetMode.ACTIVE:
                    soft = _add(soft, compensation.released_unused)
                _replace_reservation(
                    reservations,
                    snapshot.model_copy(
                        update={
                            "retained_liability": BudgetLimitVector.zero(),
                            "terminal_state": ReservationTerminalState.SETTLED,
                            "unpublished_child_compensation": compensation,
                        }
                    ),
                )
                continue

            if isinstance(body, DispatchRecordedEventData):
                dispatch = body.dispatch
                snapshot = reservations.get(dispatch.reservation_id)
                if (
                    snapshot is None
                    or snapshot.dispatch is not None
                    or dispatch.dispatch_ref in dispatch_refs
                    or snapshot.terminal_state is not ReservationTerminalState.ACTIVE
                ):
                    raise B06CorruptionError(
                        "budget dispatch does not own an open reservation"
                    )
                verification = dispatch.binding_verification
                if (
                    verification.reservation_sha256
                    != snapshot.reservation.reservation_sha256
                    or verification.effect_owner_sha256
                    != canonical_sha256(snapshot.reservation.reserved_by)
                    or verification.authorized_generation
                    != snapshot.reservation.generation
                    or (
                        snapshot.reservation.kind is ReservationKind.STEP
                        and (
                            verification.plan_item_id
                            != snapshot.reservation.subject_ref
                            or verification.effect_subject_ref != verification.step_id
                        )
                    )
                    or (
                        snapshot.reservation.kind is ReservationKind.ATTEMPT
                        and (
                            verification.attempt_ref != snapshot.reservation.subject_ref
                            or verification.effect_subject_ref != verification.step_id
                        )
                    )
                    or (
                        snapshot.reservation.kind is ReservationKind.CHILD_TRANCHE
                        and verification.effect_subject_ref
                        != snapshot.reservation.subject_ref
                    )
                ):
                    raise B06CorruptionError(
                        "dispatch verification belongs to another reservation/effect"
                    )
                dispatch_refs.add(dispatch.dispatch_ref)
                _replace_reservation(
                    reservations,
                    snapshot.model_copy(update={"dispatch": dispatch}),
                )
                continue

            if isinstance(body, UsageRecordedEventData):
                usage = body.usage
                snapshot = reservations.get(usage.reservation_id)
                if snapshot is None or usage.observation_ref in usage_refs:
                    raise B06CorruptionError(
                        "usage observation reservation/ref conflicts"
                    )
                if usage.measurement_verification.generation != basis.generation and (
                    usage.measurement_verification.generation > basis.generation
                    or not _is_verified_provider_terminal_measurement(
                        binding=usage.measurement_binding,
                        verification=usage.measurement_verification,
                        reservation=snapshot.reservation,
                        dispatch=snapshot.dispatch,
                    )
                ):
                    raise B06CorruptionError("usage belongs to another effect generation")
                if snapshot.terminal_state is ReservationTerminalState.SETTLED:
                    raise B06CorruptionError("settled reservation received more usage")
                if snapshot.dispatch is None:
                    next_body = (
                        fold.decoded_events[event_index + 1].body
                        if event_index + 1 < len(fold.decoded_events)
                        else None
                    )
                    if (
                        not isinstance(next_body, SettlementRecordedEventData)
                        or next_body.settlement.reservation_id != usage.reservation_id
                        or next_body.settlement.disposition
                        not in _NOT_EXECUTED_DISPOSITIONS
                    ):
                        raise B06CorruptionError(
                            "executed usage lacks a durable bound dispatch receipt"
                        )
                if (
                    snapshot.terminal_state
                    is ReservationTerminalState.UNKNOWN_LIABILITY
                ):
                    next_body = (
                        fold.decoded_events[event_index + 1].body
                        if event_index + 1 < len(fold.decoded_events)
                        else None
                    )
                    if (
                        not isinstance(next_body, SettlementRecordedEventData)
                        or next_body.settlement.reservation_id != usage.reservation_id
                        or next_body.settlement.disposition
                        is not SettlementDisposition.RECONCILED
                    ):
                        raise B06CorruptionError(
                            "unknown usage may change only inside terminal reconciliation"
                        )
                delta, unknown = _usage_delta(
                    snapshot.last_usage, usage.cumulative_usage
                )
                if (
                    delta != usage.known_delta
                    or unknown != usage.unknown_dimensions_after
                ):
                    raise B06CorruptionError("usage delta/unknown projection is false")
                prior_liability = snapshot.retained_liability
                accounted = _add(snapshot.accounted_known, delta)
                liability = _vector(
                    {
                        field: max(
                            0,
                            getattr(snapshot.reservation.reserved, field)
                            - getattr(accounted, field),
                        )
                        for field in FRAMEWORK_BUDGET_DIMENSIONS
                    }
                )
                overage = _vector(
                    {
                        field: max(
                            0,
                            getattr(delta, field) - getattr(prior_liability, field),
                        )
                        for field in FRAMEWORK_BUDGET_DIMENSIONS
                    }
                )
                expected_attempt_overage = tuple(
                    sorted(
                        field
                        for field in FRAMEWORK_BUDGET_DIMENSIONS
                        if snapshot.reservation.kind is ReservationKind.ATTEMPT
                        and getattr(accounted, field)
                        > getattr(snapshot.reservation.reserved, field)
                    )
                )
                if (
                    usage.reservation_overage_dimensions
                    != expected_attempt_overage
                ):
                    raise B06CorruptionError(
                        "usage Tool Attempt overage projection is false"
                    )
                attempt_overage_dimensions.update(expected_attempt_overage)
                consumed = _add(consumed, delta)
                soft = _subtract(soft, overage, clamp=True)
                usage_refs.add(usage.observation_ref)
                _replace_reservation(
                    reservations,
                    snapshot.model_copy(
                        update={
                            "last_usage": usage.cumulative_usage,
                            "accounted_known": accounted,
                            "unknown_dimensions": unknown,
                            "retained_liability": liability,
                        }
                    ),
                )
                continue

            if isinstance(body, SettlementRecordedEventData):
                settlement = body.settlement
                unprepared_step_recovery = (
                    settlement.disposition
                    is SettlementDisposition.CANCELLED_NOT_EXECUTED
                    and _is_unprepared_step_recovery_binding(
                        settlement.measurement_binding
                    )
                    and settlement.progress_assessment_ref is None
                )
                snapshot = reservations.get(settlement.reservation_id)
                if snapshot is None or settlement.settlement_ref in settlement_refs:
                    raise B06CorruptionError("settlement reservation/ref conflicts")
                if (
                    unprepared_step_recovery
                    and snapshot.reservation.kind is not ReservationKind.STEP
                ):
                    raise B06CorruptionError(
                        "unprepared Step recovery targeted another reservation kind"
                    )
                if snapshot.last_usage != settlement.cumulative_usage:
                    raise B06CorruptionError(
                        "settlement is not bound to cumulative usage"
                    )
                expected_settlement_overage = tuple(
                    sorted(
                        field
                        for field in FRAMEWORK_BUDGET_DIMENSIONS
                        if snapshot.reservation.kind is ReservationKind.ATTEMPT
                        and getattr(snapshot.accounted_known, field)
                        > getattr(snapshot.reservation.reserved, field)
                    )
                )
                if (
                    settlement.reservation_overage_dimensions
                    != expected_settlement_overage
                ):
                    raise B06CorruptionError(
                        "settlement Tool Attempt overage projection is false"
                    )
                if (
                    settlement.disposition not in _NOT_EXECUTED_DISPOSITIONS
                    and snapshot.dispatch is None
                ):
                    raise B06CorruptionError(
                        "executed/unknown settlement lacks a durable bound dispatch"
                    )
                if (
                    settlement.disposition in _NOT_EXECUTED_DISPOSITIONS
                    and snapshot.dispatch is not None
                    and not _is_verified_post_dispatch_not_started(
                        disposition=settlement.disposition,
                        binding=settlement.measurement_binding,
                        verification=settlement.measurement_verification,
                        dispatch=snapshot.dispatch,
                    )
                ):
                    raise B06CorruptionError(
                        "post-dispatch not-executed settlement lacks exact "
                        "B09 verification"
                    )
                if settlement.disposition in _NOT_EXECUTED_DISPOSITIONS and any(
                    getattr(settlement.cumulative_usage, field).state
                    is not MeasurementState.KNOWN
                    or getattr(settlement.cumulative_usage, field).value != 0
                    for field in _EFFECT_ONLY_DIMENSIONS
                ):
                    raise B06CorruptionError(
                        "not-executed settlement claims effect-only cost"
                    )
                if settlement.disposition is SettlementDisposition.RECONCILED:
                    if (
                        snapshot.terminal_state
                        is not ReservationTerminalState.UNKNOWN_LIABILITY
                        or snapshot.settlement is None
                        or settlement.reconciliation_of
                        != snapshot.settlement.settlement_ref
                        or settlement.progress_assessment_ref
                        != snapshot.settlement.progress_assessment_ref
                    ):
                        raise B06CorruptionError(
                            "unknown liability reconciliation conflicts"
                        )
                elif snapshot.settlement is not None:
                    raise B06CorruptionError(
                        "reservation has multiple terminal settlements"
                    )
                progress = next(
                    (
                        row
                        for row in assessments
                        if row.assessment_id == settlement.progress_assessment_ref
                    ),
                    None,
                )
                b08_child_not_executed = bool(
                    settlement.disposition
                    in {
                        SettlementDisposition.CANCELLED_NOT_EXECUTED,
                        SettlementDisposition.FAILED_NOT_EXECUTED,
                    }
                    and snapshot.reservation.kind
                    is ReservationKind.CHILD_TRANCHE
                    and progress is None
                    and body.child_evidence is not None
                    and body.child_verification is not None
                    and body.child_evidence.evidence_sha256
                    == body.child_verification.evidence_sha256
                    and body.child_verification.verified_terminal_and_cleanup
                    and settlement.measurement_verification.verifier_ref
                    == "workbench:v2:b08-child-usage"
                )
                if (
                    settlement.disposition in _NOT_EXECUTED_DISPOSITIONS
                    and progress is None
                    and not b08_child_not_executed
                    and not unprepared_step_recovery
                ):
                    raise B06CorruptionError(
                        "not-executed settlement lacks progress or exact Child closure"
                    )
                if progress is not None:
                    observation = next(
                        (
                            row
                            for row in observations
                            if row.observation_id == progress.observation_id
                        ),
                        None,
                    )
                    if observation is None:
                        raise B06CorruptionError(
                            "settlement progress lacks its verified observation"
                        )
                    if (
                        snapshot.reservation.kind is ReservationKind.ATTEMPT
                        and observation.attempt_ref != snapshot.reservation.subject_ref
                    ) or (
                        snapshot.reservation.kind is ReservationKind.STEP
                        and observation.plan_item_id != snapshot.reservation.subject_ref
                    ):
                        raise B06CorruptionError(
                            "settlement progress belongs to another reservation"
                        )
                    if snapshot.dispatch is not None:
                        dispatch_binding = snapshot.dispatch.binding_verification
                        if (
                            observation.step_id != dispatch_binding.step_id
                            or observation.plan_item_id != dispatch_binding.plan_item_id
                            or observation.attempt_ref != dispatch_binding.attempt_ref
                        ):
                            raise B06CorruptionError(
                                "settlement progress belongs to another dispatched effect"
                            )
                if settlement.disposition in (
                    _NOT_EXECUTED_DISPOSITIONS
                    | {SettlementDisposition.EXECUTED_NO_EFFECT}
                ) and (
                    (
                        progress is None
                        and not unprepared_step_recovery
                        and not b08_child_not_executed
                    )
                    or (progress is not None and progress.factual_progress)
                ):
                    raise B06CorruptionError(
                        "not-executed/no-effect must record zero progress"
                    )
                if settlement.disposition in _NOT_EXECUTED_DISPOSITIONS and (
                    (
                        progress is None
                        and not unprepared_step_recovery
                        and not b08_child_not_executed
                    )
                    or (progress is not None and progress.executed is not False)
                ):
                    raise B06CorruptionError("not-executed settlement falsely executed")
                if (
                    settlement.disposition
                    is SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED
                    and progress is not None
                    and progress.failure_class
                    is not ProgressFailureClass.POLICY_REJECTED
                ):
                    raise B06CorruptionError(
                        "policy rejection lacks its exact failure assessment"
                    )
                if (
                    settlement.disposition
                    is SettlementDisposition.CANCELLED_NOT_EXECUTED
                    and progress is not None
                    and progress.failure_class is not ProgressFailureClass.CANCELLED
                ):
                    raise B06CorruptionError(
                        "pre-dispatch cancellation lacks its exact assessment"
                    )
                if (
                    settlement.disposition is SettlementDisposition.FAILED_NOT_EXECUTED
                    and progress is not None
                    and progress.failure_class
                    in {
                        ProgressFailureClass.NONE,
                        ProgressFailureClass.POLICY_REJECTED,
                        ProgressFailureClass.CANCELLED,
                        ProgressFailureClass.OUTCOME_UNKNOWN,
                    }
                ):
                    raise B06CorruptionError(
                        "pre-dispatch failure assessment is not classified"
                    )
                if (
                    settlement.disposition is SettlementDisposition.EXECUTED_NO_EFFECT
                    and (progress is None or progress.executed is not True)
                ):
                    raise B06CorruptionError(
                        "executed-no-effect settlement was not executed"
                    )
                b08_child_unknown = bool(
                    settlement.disposition
                    is SettlementDisposition.OUTCOME_UNKNOWN
                    and snapshot.reservation.kind
                    is ReservationKind.CHILD_TRANCHE
                    and progress is None
                    and body.child_evidence is not None
                    and body.child_verification is not None
                    and body.child_evidence.evidence_sha256
                    == body.child_verification.evidence_sha256
                    and body.child_verification.verified_terminal_and_cleanup
                    and settlement.measurement_verification.verifier_ref
                    == "workbench:v2:b08-child-usage"
                )
                if (
                    settlement.disposition
                    is SettlementDisposition.OUTCOME_UNKNOWN
                    and not b08_child_unknown
                    and not (
                        progress is None
                        and _is_verified_provider_terminal_measurement(
                            binding=settlement.measurement_binding,
                            verification=settlement.measurement_verification,
                            reservation=snapshot.reservation,
                            dispatch=snapshot.dispatch,
                        )
                    )
                    and (
                        progress is None
                        or progress.disposition
                        is not ProgressDisposition.OUTCOME_UNKNOWN
                        or progress.outcome_known
                    )
                ):
                    raise B06CorruptionError(
                        "unknown settlement must preserve unknown progress"
                    )
                expected_release = (
                    BudgetLimitVector.zero()
                    if settlement.terminal_state
                    is ReservationTerminalState.UNKNOWN_LIABILITY
                    else snapshot.retained_liability
                )
                if settlement.released_unused != expected_release:
                    raise B06CorruptionError("settlement released false unused budget")
                if snapshot.reservation.kind is ReservationKind.CHILD_TRANCHE:
                    if body.child_evidence is None or body.child_verification is None:
                        raise B06CorruptionError(
                            "Child tranche lacks terminal cleanup evidence"
                        )
                elif body.child_evidence is not None:
                    raise B06CorruptionError(
                        "non-Child settlement carries Child evidence"
                    )
                if (
                    settlement.terminal_state is ReservationTerminalState.SETTLED
                    and mode is BudgetMode.ACTIVE
                ):
                    soft = _add(soft, settlement.released_unused)
                settlement_refs.add(settlement.settlement_ref)
                _replace_reservation(
                    reservations,
                    snapshot.model_copy(
                        update={
                            "retained_liability": (
                                BudgetLimitVector.zero()
                                if settlement.terminal_state
                                is ReservationTerminalState.SETTLED
                                else snapshot.retained_liability
                            ),
                            "terminal_state": settlement.terminal_state,
                            "settlement": settlement,
                        }
                    ),
                )
                continue

            if isinstance(body, FuseActivatedEventData):
                if fuse is not None:
                    raise B06CorruptionError("emergency fuse was activated twice")
                fuse = body.fuse
                if fuse.execution_id != fold.execution_id:
                    raise B06CorruptionError("fuse belongs to another TaskExecution")
                if fuse.effective_trigger_kind is FuseTriggerKind.CONTROL_EMERGENCY:
                    if (
                        not isinstance(basis, B06ControllerEventBasis)
                        or fuse.triggering_dimensions != ()
                        or fuse.root_remaining_at_fuse is not None
                    ):
                        raise B06CorruptionError(
                            "control emergency fuse claims budget or lease authority"
                        )
                elif fuse.effective_trigger_kind is FuseTriggerKind.BUDGET_CONDITION:
                    expected_remaining = _root_remaining(
                        hard=envelope.policy.hard_limits,
                        consumed=consumed,
                        reservations=reservations,
                    )
                    if (
                        not isinstance(basis, B06EventBasis)
                        or fuse.root_remaining_at_fuse != expected_remaining
                    ):
                        raise B06CorruptionError("fuse root projection conflicts")
                else:
                    raise B06CorruptionError("fuse trigger kind is invalid")
                mode = BudgetMode.FUSED
                continue

            if isinstance(body, ContinuationDecisionEventData):
                decision = body.decision
                if (
                    decision.decision_ref in continuation_refs
                    or decision.continuation.proposal_id in continuation_proposal_ids
                    or decision.continuation_sha256 in continuation_sha256s
                    or decision.progress_assessment_ref in continuation_assessment_refs
                    or decision.governor_sequence != sequence
                    or decision.settings_revision != envelope.policy.settings_revision
                    or decision.continuation.task_execution_id != fold.execution_id
                    or decision.continuation.generation != basis.generation
                    or decision.continuation.proposed_by.identity.agent_kind
                    is not AgentKind.MAIN
                    or canonical_sha256(
                        decision.continuation.proposed_by.identity.as_ref()
                    )
                    != envelope.main_agent_owner_sha256
                    or decision.review_request.b04_head_sequence
                    != basis.previous_head_sequence
                    or decision.review_request.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or decision.review_request.generation != basis.generation
                    or decision.review_request.session_id != basis.session_id
                    or decision.review_request.lease_id != basis.lease_id
                ):
                    raise B06CorruptionError("continuation identity/sequence conflicts")
                assessment = next(
                    (
                        row
                        for row in assessments
                        if row.assessment_id == decision.progress_assessment_ref
                    ),
                    None,
                )
                if (
                    assessment is None
                    or assessment.assessment_sha256
                    != decision.progress_assessment_sha256
                    or _artifact_digests(decision.continuation.new_evidence)
                    != _artifact_digests(assessment.verified_evidence_refs)
                    or assessment.step_id != decision.review_request.step_id
                    or assessment.plan_item_id != decision.review_request.plan_item_id
                ):
                    raise B06CorruptionError(
                        "continuation is not bound to factual progress"
                    )
                settlement_binding = decision.review_request.settlement
                settlement_snapshot = reservations.get(
                    settlement_binding.reservation_id
                )
                if (
                    settlement_snapshot is None
                    or settlement_snapshot.reservation.kind is not ReservationKind.STEP
                    or settlement_snapshot.reservation.subject_ref
                    != assessment.plan_item_id
                    or settlement_snapshot.reservation.reservation_sha256
                    != settlement_binding.reservation_sha256
                    or settlement_snapshot.terminal_state
                    is not ReservationTerminalState.SETTLED
                    or settlement_snapshot.settlement is None
                    or settlement_snapshot.settlement.settlement_ref
                    != settlement_binding.settlement_ref
                    or settlement_snapshot.settlement.settlement_sha256
                    != settlement_binding.settlement_sha256
                    or settlement_snapshot.settlement.progress_assessment_ref
                    != assessment.assessment_id
                ):
                    raise B06CorruptionError(
                        "continuation lacks its exact settled Step reservation"
                    )
                remaining = _root_remaining(
                    hard=envelope.policy.hard_limits,
                    consumed=consumed,
                    reservations=reservations,
                )
                if decision.root_remaining_after != remaining:
                    raise B06CorruptionError(
                        "continuation root remaining projection drifted"
                    )
                eligible = self._continuation_has_value(
                    assessment,
                    envelope.policy.minimum_marginal_value_bps,
                    child_allocations=decision.continuation.child_allocations,
                )
                requested = _budget_vector_to_limits(
                    decision.continuation.requested_tranche
                )
                known_remaining = _known_remaining_limits(remaining)
                maximum_grant = (
                    BudgetLimitVector.zero()
                    if known_remaining is None
                    else _minimum(
                        requested,
                        envelope.policy.maximum_continuation_tranche,
                        known_remaining,
                    )
                )
                expected_closure = (
                    BudgetLimitVector.zero()
                    if known_remaining is None
                    else _minimum(envelope.policy.closure_tranche, known_remaining)
                )
                if mode is BudgetMode.FUSED:
                    if (
                        decision.decision is not BudgetDecision.EMERGENCY_FUSED
                        or decision.soft_remaining_after != soft
                        or not decision.granted_tranche.is_zero()
                        or not decision.closure_tranche.is_zero()
                        or decision.closure_step_id != assessment.step_id
                        or not decision.step_closure_authorized
                    ):
                        raise B06CorruptionError("fused root accepted continuation")
                elif mode is BudgetMode.CLOSURE_ONLY:
                    raise B06CorruptionError(
                        "bounded closure cannot be renewed by another continuation"
                    )
                elif decision.decision == "retained":
                    if (
                        not self._continuation_can_retain(
                            assessment=assessment,
                            requested=decision.continuation.requested_tranche,
                            mode=mode,
                            policy=envelope.policy,
                            soft=soft,
                            root=known_remaining,
                        )
                        or assessment.generation != decision.continuation.generation
                        or (
                            decision.continuation.completed_plan_item_ids
                            and decision.continuation.completed_plan_item_ids
                            != (assessment.plan_item_id,)
                        )
                        or decision.soft_remaining_after != soft
                        or not decision.granted_tranche.is_zero()
                        or not decision.closure_tranche.is_zero()
                        or decision.closure_step_id != assessment.step_id
                        or not decision.step_closure_authorized
                    ):
                        raise B06CorruptionError(
                            "retained continuation lacks usable existing Step capacity"
                        )
                elif decision.decision in {
                    BudgetDecision.APPROVED,
                    BudgetDecision.REDUCED,
                }:
                    expected_kind = (
                        BudgetDecision.APPROVED
                        if maximum_grant == requested
                        else BudgetDecision.REDUCED
                    )
                    if (
                        not eligible
                        or maximum_grant.is_zero()
                        or decision.decision is not expected_kind
                        or decision.granted_tranche != maximum_grant
                        or not _less_equal(
                            decision.granted_tranche,
                            envelope.policy.maximum_continuation_tranche,
                        )
                        or not decision.closure_tranche.is_zero()
                        or decision.closure_step_id != assessment.step_id
                        or not decision.step_closure_authorized
                    ):
                        raise B06CorruptionError("low-value continuation was approved")
                    soft = _add(soft, decision.granted_tranche)
                    if soft != decision.soft_remaining_after:
                        raise B06CorruptionError(
                            "continuation soft tranche projection drifted"
                        )
                elif decision.decision is BudgetDecision.REFUSED:
                    if (
                        (eligible and not maximum_grant.is_zero())
                        or expected_closure.is_zero()
                        or decision.closure_tranche != expected_closure
                        or decision.closure_step_id != assessment.step_id
                        or not decision.step_closure_authorized
                    ):
                        raise B06CorruptionError(
                            "valuable continuation was refused without cause"
                        )
                    soft = decision.closure_tranche
                    mode = BudgetMode.CLOSURE_ONLY
                    closure_step_id = decision.closure_step_id
                    if soft != decision.soft_remaining_after:
                        raise B06CorruptionError("closure tranche projection drifted")
                else:
                    raise B06CorruptionError("continuation claims an absent fuse")
                continuation_refs.add(decision.decision_ref)
                continuation_proposal_ids.add(decision.continuation.proposal_id)
                continuation_sha256s.add(decision.continuation_sha256)
                continuation_assessment_refs.add(decision.progress_assessment_ref)
                continuation_decisions.append(decision)
                continue

            raise B06CorruptionError(f"unhandled B06 body: {type(body).__name__}")

        if envelope is None:
            root_remaining = RemainingBudgetVector.unknown_all()
        else:
            root_remaining = _root_remaining(
                hard=envelope.policy.hard_limits,
                consumed=consumed,
                reservations=reservations,
            )
            committed = _add(
                consumed,
                self._liability_total(reservations),
            )
            exceeded = tuple(
                field
                for field in FRAMEWORK_BUDGET_DIMENSIONS
                if getattr(committed, field)
                > getattr(envelope.policy.hard_limits, field)
            )
            critical_unknown = tuple(
                field
                for field in envelope.policy.fuse_on_unknown_dimensions
                if field in root_remaining.unknown_dimensions()
            )
            if (
                exceeded
                or critical_unknown
                or attempt_overage_dimensions
            ) and fuse is None:
                raise B06CorruptionError(
                    "hard/unknown/Tool-Attempt-overage condition lacks durable fuse"
                )

        state = BudgetLedgerState.model_construct(
            execution_id=fold.execution_id,
            envelope=envelope,
            mode=mode,
            soft_remaining=soft,
            total_known_consumed=consumed,
            root_remaining=root_remaining,
            reservations=tuple(reservations.values()),
            child_tranche_reservation_failures=tuple(child_tranche_failures),
            attempt_reservation_failures=tuple(attempt_failures),
            step_decisions=tuple(step_decisions),
            continuation_decisions=tuple(continuation_decisions),
            progress_observations=tuple(observations),
            progress_assessments=tuple(assessments),
            fuse=fuse,
            closure_step_id=closure_step_id,
            aggregate_revision=fold.aggregate_revision,
            head_event_sha256=fold.head_event_sha256,
            generation=fold.generation,
        )
        return _BudgetProjectionCursor(
            fold=fold,
            state=state,
            source_event_count=0,
            source_tail=None,
            observation_refs=frozenset(observation_refs),
            usage_refs=frozenset(usage_refs),
            dispatch_refs=frozenset(dispatch_refs),
            settlement_refs=frozenset(settlement_refs),
            stable_reservation_keys=frozenset(stable_reservation_keys),
            failed_child_stable_keys=frozenset(failed_child_stable_keys),
            failed_attempt_stable_keys=frozenset(failed_attempt_stable_keys),
            logical_step_keys=frozenset(logical_step_keys),
            continuation_refs=frozenset(continuation_refs),
            continuation_proposal_ids=frozenset(continuation_proposal_ids),
            continuation_sha256s=frozenset(continuation_sha256s),
            continuation_assessment_refs=frozenset(
                continuation_assessment_refs
            ),
            attempt_overage_dimensions=frozenset(attempt_overage_dimensions),
        )

    @staticmethod
    def _liability_total(
        reservations: Mapping[str, ReservationSnapshot],
    ) -> BudgetLimitVector:
        total = BudgetLimitVector.zero()
        for snapshot in reservations.values():
            total = _add(total, snapshot.retained_liability)
        return total

    @staticmethod
    def _continuation_has_fatal_failure(assessment: ProgressAssessment) -> bool:
        return assessment.failure_class in {
            ProgressFailureClass.CREDENTIAL,
            ProgressFailureClass.POLICY_REJECTED,
            ProgressFailureClass.PERMANENT,
            ProgressFailureClass.PROTOCOL,
            ProgressFailureClass.CANCELLED,
            ProgressFailureClass.OUTCOME_UNKNOWN,
        }

    @staticmethod
    def _continuation_has_value(
        assessment: ProgressAssessment,
        minimum_bps: int,
        *,
        child_allocations: tuple[ChildAllocationProposal, ...] = (),
    ) -> bool:
        fatal = BudgetLedgerProjector._continuation_has_fatal_failure(assessment)
        return not fatal and (
            bool(child_allocations)
            or assessment.marginal_value_bps >= minimum_bps
            or assessment.disposition is ProgressDisposition.JUSTIFIED_RETRY
        )

    @staticmethod
    def _continuation_can_retain(
        *,
        assessment: ProgressAssessment,
        requested: BudgetVector,
        mode: BudgetMode,
        policy: BudgetPolicySnapshot,
        soft: BudgetLimitVector,
        root: BudgetLimitVector | None,
    ) -> bool:
        if (
            mode is not BudgetMode.ACTIVE
            or not requested.is_zero()
            or BudgetLedgerProjector._continuation_has_fatal_failure(assessment)
            or root is None
        ):
            return False
        # This proves some policy-sized admission capacity, not the next exact prompt.
        template = policy.maximum_step_attempt_reservation
        return _step_input_capacity(
            # The exact Workbench context width is frozen only when the next
            # Step is prepared; this branch needs only a non-zero probe.
            effective_input_tokens=1,
            template=template,
            soft=soft,
            root=root,
        ) > 0

    @staticmethod
    def _assert_reservation_allowed(
        *,
        reservation: BudgetReservation,
        envelope: BudgetEnvelope,
        mode: BudgetMode,
        soft: BudgetLimitVector,
        consumed: BudgetLimitVector,
        reservations: Mapping[str, ReservationSnapshot],
    ) -> None:
        if mode is BudgetMode.FUSED:
            raise B06CorruptionError("emergency fuse forbids fresh reservations")
        if mode is BudgetMode.CLOSURE_ONLY:
            raise B06CorruptionError(
                "closure tranche cannot authorize a fresh Step or effect"
            )
        if not _less_equal(reservation.reserved, soft):
            raise B06CorruptionError("reservation exceeds the current soft tranche")
        remaining = _root_remaining(
            hard=envelope.policy.hard_limits,
            consumed=consumed,
            reservations=reservations,
        )
        known = _known_remaining_limits(remaining)
        if known is None or not _less_equal(reservation.reserved, known):
            raise B06CorruptionError(
                "reservation exceeds or cannot prove root remaining"
            )
        if reservation.consumer.identity.agent_kind is AgentKind.CHILD:
            if reservation.kind is ReservationKind.ATTEMPT:
                parent = reservations.get(reservation.parent_reservation_id or "")
                if (
                    parent is None
                    or parent.reservation.kind is not ReservationKind.CHILD_TRANCHE
                    or parent.reservation.assignment_id != reservation.assignment_id
                    or not _less_equal(reservation.reserved, parent.retained_liability)
                ):
                    raise B06CorruptionError("Child Attempt escapes its parent tranche")


SettlementRecordedEventData.model_rebuild()
UnpublishedChildTrancheCompensatedEventData.model_rebuild()
ChildTrancheReservationFailedEventData.model_rebuild()
AttemptReservationFailedEventData.model_rebuild()
ReservationSnapshot.model_rebuild()
BudgetLedgerState.model_rebuild()
DecodedB06Event.model_rebuild()


def _read_budget_projection(
    reader: B06DomainReader,
    codec: B06EventCodec,
    projector: BudgetLedgerProjector,
    stream: DomainEventView,
    *,
    _include_cursor: bool = False,
    _namespace: str = "lifecycle.b06-current-state.v2",
) -> tuple[B06FoldState, BudgetLedgerState] | _BudgetProjectionCursor:
    lineage = (
        (B06EventCodec, codec._registry_lineage, projector._projection_lineage)
        if type(codec) is B06EventCodec and type(projector) is BudgetLedgerProjector
        else (codec, projector)
    )
    binding = {
        "lineage": lineage,
        "head_sequence": stream.head_sequence,
        "head_transaction_sha256": stream.head_transaction_sha256,
        "generation": stream.generation,
    }
    read_cached = getattr(reader, "_read_scope_b06_projection", None)
    if callable(read_cached) and not _include_cursor:
        cached = read_cached(stream.execution_id, **binding)
        if cached is not None:
            if (
                type(cached) is not tuple
                or len(cached) != 2
                or type(cached[0]) is not B06FoldState
                or type(cached[1]) is not BudgetLedgerState
                or cached[0].execution_id != stream.execution_id
                or cached[0].generation != stream.generation
                or cached[0].aggregate_revision != cached[1].aggregate_revision
            ):
                raise B06CorruptionError("read scope contains an invalid B06 projection")
            return cached
    def build_cursor(previous: object | None) -> _BudgetProjectionCursor:
        if previous is not None and type(previous) is not _BudgetProjectionCursor:
            raise B06CorruptionError("live B06 projection cell contains a foreign value")
        prior = previous
        source_start = 0
        if prior is not None:
            source_start = prior.source_event_count
            if (
                source_start > len(stream.events)
                or (
                    source_start > 0
                    and stream.events[source_start - 1] is not prior.source_tail
                )
            ):
                raise B06CorruptionError(
                    "live B06 projection source is not a monotonic event prefix"
                )
        suffix = tuple(
            item
            for item in stream.events[source_start:]
            if item.event_type.startswith("b06.")
        )
        if prior is not None and not suffix:
            fold_values = dict(prior.fold.__dict__)
            fold_values["generation"] = stream.generation
            fold = B06FoldState.model_construct(**fold_values)
            if stream.generation == prior.state.generation:
                state = prior.state
            else:
                state_values = dict(prior.state.__dict__)
                state_values["generation"] = stream.generation
                state = BudgetLedgerState.model_construct(**state_values)
            return _BudgetProjectionCursor(
                fold=fold,
                state=state,
                source_event_count=len(stream.events),
                source_tail=(stream.events[-1] if stream.events else None),
                observation_refs=prior.observation_refs,
                usage_refs=prior.usage_refs,
                dispatch_refs=prior.dispatch_refs,
                settlement_refs=prior.settlement_refs,
                stable_reservation_keys=prior.stable_reservation_keys,
                failed_child_stable_keys=prior.failed_child_stable_keys,
                failed_attempt_stable_keys=prior.failed_attempt_stable_keys,
                logical_step_keys=prior.logical_step_keys,
                continuation_refs=prior.continuation_refs,
                continuation_proposal_ids=prior.continuation_proposal_ids,
                continuation_sha256s=prior.continuation_sha256s,
                continuation_assessment_refs=prior.continuation_assessment_refs,
                attempt_overage_dimensions=prior.attempt_overage_dimensions,
            )
        if prior is None:
            fold = codec.fold(
                DomainEventView(
                    execution_id=stream.execution_id,
                    head_sequence=stream.head_sequence,
                    head_transaction_sha256=stream.head_transaction_sha256,
                    generation=stream.generation,
                    events=suffix,
                )
            )
        else:
            fold = codec._fold_verified_suffix(
                prior.fold,
                DomainEventView(
                    execution_id=stream.execution_id,
                    head_sequence=stream.head_sequence,
                    head_transaction_sha256=stream.head_transaction_sha256,
                    generation=stream.generation,
                    events=suffix,
                ),
            )
        projected = projector.advance(previous=prior, fold=fold)
        return _BudgetProjectionCursor(
            fold=projected.fold,
            state=projected.state,
            source_event_count=len(stream.events),
            source_tail=(stream.events[-1] if stream.events else None),
            observation_refs=projected.observation_refs,
            usage_refs=projected.usage_refs,
            dispatch_refs=projected.dispatch_refs,
            settlement_refs=projected.settlement_refs,
            stable_reservation_keys=projected.stable_reservation_keys,
            failed_child_stable_keys=projected.failed_child_stable_keys,
            failed_attempt_stable_keys=projected.failed_attempt_stable_keys,
            logical_step_keys=projected.logical_step_keys,
            continuation_refs=projected.continuation_refs,
            continuation_proposal_ids=projected.continuation_proposal_ids,
            continuation_sha256s=projected.continuation_sha256s,
            continuation_assessment_refs=projected.continuation_assessment_refs,
            attempt_overage_dimensions=projected.attempt_overage_dimensions,
        )

    live_project = getattr(reader, "_project_live_value", None)
    if callable(live_project):
        cursor = live_project(
            stream.execution_id,
            _namespace,
            lineage,
            head_sequence=stream.head_sequence,
            head_transaction_sha256=stream.head_transaction_sha256,
            builder=build_cursor,
        )
        if type(cursor) is not _BudgetProjectionCursor:
            raise B06CorruptionError("live B06 projection returned a foreign value")
    else:
        cursor = build_cursor(None)
    if _include_cursor:
        return cursor
    result = (cursor.fold, cursor.state)
    cache = getattr(reader, "_cache_read_scope_b06_projection", None)
    if callable(cache):
        cache(stream.execution_id, **binding, projection=result)
    return result


class ProgressObservationRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    observation: ProgressObservation
    caller_idempotency_key: str = Field(min_length=1, max_length=200)

    @model_validator(mode="after")
    def validate_binding(self) -> "ProgressObservationRequest":
        if (
            self.observation.execution_id != self.binding.execution_id
            or self.observation.generation != self.binding.generation
        ):
            raise ValueError("progress observation belongs to another execution fence")
        return self


class EmergencyFuseRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    binding: BudgetMutationBinding
    reason: str = Field(min_length=1, max_length=8_192)
    triggering_dimensions: tuple[str, ...] = Field(min_length=1, max_length=64)
    caller_idempotency_key: str = Field(min_length=1, max_length=200)

    @model_validator(mode="after")
    def validate_dimensions(self) -> "EmergencyFuseRequest":
        if len(set(self.triggering_dimensions)) != len(
            self.triggering_dimensions
        ) or set(self.triggering_dimensions) - set(FRAMEWORK_BUDGET_DIMENSIONS):
            raise ValueError("emergency fuse dimensions are invalid")
        return self


class AdministrativeFuseRequest(WorkbenchV2Contract):
    """Controller command for the B06 emergency stop, not a budget condition."""

    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    command_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    reason: str = Field(min_length=1, max_length=8_192)
    requested_by: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    occurred_at_unix_ms: int = Field(ge=0)

    @property
    def semantic_payload(self) -> dict[str, JsonValue]:
        """The durable command identity deliberately excludes its audit time."""

        return {
            "execution_id": self.execution_id,
            "command_id": self.command_id,
            "reason": self.reason,
            "requested_by": self.requested_by,
        }

    @property
    def request_sha256(self) -> str:
        return canonical_sha256(self.semantic_payload)


class AdministrativeFuseResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    disposition: AdministrativeFuseDisposition
    execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    command_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    request_sha256: str = Field(pattern=_SHA256_PATTERN)
    fuse: FuseRecord
    ledger_head_sequence: int = Field(ge=1)
    ledger_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    resulting_generation: int = Field(ge=0)
    resulting_lifecycle_state: TaskLifecycleState


class StepGrantBindingVerifier(Protocol):
    """B03/B05 composition port for the exact projection and active item."""

    def verify_step_budget_request(
        self, *, request: StepBudgetRequest, view: LifecycleView
    ) -> StepGrantBindingVerification | None: ...


class DurableStepGrantBindingVerifier:
    """Independently attests B06 input from B05 authority and B03 bytes."""

    def __init__(
        self,
        *,
        reader: B05DomainReader | None,
        codec: B05EventCodec | None,
        artifact_store: ArtifactStorePort | None,
        context_service: ContextArtifactService | None = None,
        b05_verifier: B05DomainVerifier | None = None,
        authority_ref: str = "workbench:v2:durable-step-grant-binding",
    ) -> None:
        self._reader = reader
        self._codec = codec
        self._artifact_store = artifact_store
        self._context_service = context_service
        self._b05_verifier = b05_verifier
        self._authority_ref = authority_ref

    def production_composition_ready(self, *, b06_reader: object) -> bool:
        """True only for the exact same-root B05/B06/B07 composition."""

        try:
            from .composition import _production_component_ready

            return _production_component_ready(
                self,
                role="step_binding_verifier",
                reader=b06_reader,
            )
        except (AttributeError, ImportError, TypeError, ValueError):
            return False

    def verify_step_budget_request(
        self, *, request: StepBudgetRequest, view: LifecycleView
    ) -> StepGrantBindingVerification | None:
        reader = self._reader
        codec = self._codec
        artifact_store = self._artifact_store
        stage = "composition"
        projection_source_sequence = None
        projection_commit_predecessor_sequence = None

        def reject(error: Exception | None = None) -> None:
            session = view.current_session
            logging.getLogger(__name__).warning(
                "Step budget binding rejected stage=%s request_generation=%s "
                "current_generation=%s request_head=%s current_head=%s "
                "projection_source_head=%s projection_commit_predecessor=%s "
                "same_session=%s same_lease=%s request_deadline=%s current_deadline=%s "
                "exception_type=%s",
                stage, request.generation, view.generation,
                request.b04_head_sequence, view.head_sequence,
                projection_source_sequence, projection_commit_predecessor_sequence,
                session is not None and request.session_id == session.session_id,
                session is not None and request.lease_id == session.lease_id,
                request.lease_deadline_unix_ms,
                session.lease_deadline_unix_ms if session is not None else None,
                type(error).__name__ if error is not None else None,
            )
            return None

        if (
            reader is None
            or codec is None
            or artifact_store is None
        ):
            return reject()
        try:
            stage = "current_fence"
            session = view.current_session
            if (
                request.execution_id != view.execution_id
                or request.generation != view.generation
                or request.b04_head_sequence != view.head_sequence
                or request.b04_head_transaction_sha256 != view.head_transaction_sha256
                or session is None
                or request.session_id != session.session_id
                or request.lease_id != session.lease_id
                or session.lease_deadline_unix_ms is None
                or request.lease_deadline_unix_ms > session.lease_deadline_unix_ms
                or view.task_execution.current_plan_revision_id
                != request.plan_revision_id
            ):
                return reject()
            stage = "projection_authority"
            state = codec.read_fold(reader, request.execution_id)
            authority = request.projection_prepared_authority
            from .step_preparation_phase import current_preparation_candidate

            phase = current_preparation_candidate(reader, request.execution_id)
            phase_local = isinstance(authority, StepPreparationPhaseAuthorityRef)
            if phase_local and (phase is None or authority != phase.authority):
                return reject()
            matches = tuple(
                item
                for item in (phase.b05_items if phase_local else state.decoded_events)
                if isinstance(item.body, StepProjectionPreparedEventData)
                and item.body.prepared.projection_prepared_ref
                == authority.projection_prepared_ref
            )
            if len(matches) != 1:
                return reject()
            item = matches[0]
            prepared = item.body
            record = prepared.prepared
            projection_request = record.projection_request
            projection = record.projection
            route = record.route
            if (
                authority.record_sha256 != record.record_sha256
                or authority.authority_artifact != prepared.authority_artifact
                or not projection_authority_matches_item(authority, item)
                or (not phase_local and authority.committed_b04_sequence > request.b04_head_sequence)
                or item.record.generation != request.generation
                or item.envelope.basis.generation != projection_request.generation
                or item.envelope.basis.session_id != projection_request.session_id
                or item.envelope.basis.lease_id != projection_request.lease_id
                or item.record.artifact_refs != step_prepared_event_artifact_refs(item)
                or projection_request.session_id != request.session_id
                or projection_request.lease_id != request.lease_id
            ):
                return reject()
            projection_source_sequence = projection_request.b04_head_sequence
            basis = item.envelope.basis
            projection_commit_predecessor_sequence = basis.previous_head_sequence
            stage = "projection_intent"
            if self._b05_verifier is not None and not self._b05_verifier._unit_test_projection_facts:
                intents = tuple(item for item in phase.b05_items if isinstance(
                    item.body, StepProjectionIntentEventData
                )) if phase_local else projection_intent_items(
                    state, execution_id=request.execution_id, generation=request.generation,
                    plan_revision_id=request.plan_revision_id,
                    active_plan_item_id=request.active_plan_item_id,
                    step_id=projection_request.step_id,
                )
                if len(intents) != 1:
                    return reject()
                intent = intents[0]
                if (
                    projection_request != context_projection_request_from_intent(
                        intent.body,
                        committed_b04_sequence=(intent.body.source_b04_head_sequence if phase_local
                                                else intent.record.transaction_sequence),
                        committed_b04_transaction_sha256=(intent.body.source_b04_head_transaction_sha256
                                                          if phase_local else intent.record.transaction_sha256),
                    )
                    or route != intent.body.route
                ):
                    return reject()
            stage = "projection_commit_suffix"
            if (
                basis.previous_head_sequence != projection_request.b04_head_sequence
                or basis.previous_head_transaction_sha256
                != projection_request.b04_head_transaction_sha256
            ):
                transactions = reader.task_store.read_transactions(request.execution_id)
                predecessor = reader._view_from_transactions(
                    request.execution_id, transactions[:basis.previous_head_sequence],
                )
                if (
                    predecessor.head_sequence != basis.previous_head_sequence
                    or predecessor.head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or not _verify_lease_renewal_suffix(
                        reader, execution_id=request.execution_id,
                        predecessor_sequence=projection_request.b04_head_sequence,
                        predecessor_sha256=projection_request.b04_head_transaction_sha256,
                        successor=predecessor,
                    )
                ):
                    return reject()
            stage = "projection_grant_suffix"
            if not phase_local and not _verify_lease_renewal_suffix(
                reader, execution_id=request.execution_id,
                predecessor_sequence=item.record.transaction_sequence,
                predecessor_sha256=item.record.transaction_sha256,
                successor=view,
            ):
                return reject()
            stage = "plan_binding"
            plan = latest_plan_revision(state)
            active_item = next(
                (
                    plan_item
                    for plan_item in plan.items
                    if plan_item.item_id
                    == record.projection_request.active_plan_item_id
                ),
                None,
            )
            if (
                plan.plan_revision_id != request.plan_revision_id
                or canonical_sha256(plan) != request.plan_sha256
                or active_item is None
                or active_item.state.value != "active"
                or projection_request.tool_disclosure_intent
                is not active_item.tool_disclosure_intent
            ):
                return reject()
            stage = "tool_binding"
            tool_authority = projection_request.tool_authority
            if (
                tool_authority is not None
                and tool_authority.allowed_descriptor_refs
                != route.capability.allowed_tool_refs
            ):
                return reject()
            disclosed_descriptor_refs = (
                () if tool_authority is None else tool_authority.descriptor_refs
            )

            stage = "authority_artifact"
            if resolve_step_projection_authority(
                artifact_store, request.execution_id, prepared.authority_artifact,
            ) != prepared:
                return reject()
            stage = "prompt_artifact"
            prompt_ref = record.canonical_prompt_artifact
            from .context import _prompt_request, _read_frozen_prompt_artifact

            frozen_prompt = _read_frozen_prompt_artifact(
                artifact_store=artifact_store,
                request=_prompt_request(projection_request),
                artifact=prompt_ref,
            )
            prompt = frozen_prompt.accepted_model_safe_payload()
            context_projection_sha256 = (
                canonical_sha256(prompt.context_projection)
                if prompt.context_projection is not None
                else canonical_sha256(None)
            )
            stage = "prompt_binding"
            if (
                prompt.plan.source_plan_revision_id
                != projection_request.plan_revision_id
                or prompt.plan.source_plan_sha256 != projection_request.plan_sha256
                or prompt.plan.goal_sha256 != projection_request.goal_sha256
                or prompt.plan.acceptance_contract_sha256
                != projection_request.acceptance_contract_sha256
                or not any(
                    plan_item.item_id == projection_request.active_plan_item_id
                    and plan_item.state.value == "active"
                    and plan_item.tool_disclosure_intent
                    is projection_request.tool_disclosure_intent
                    for plan_item in prompt.plan.items
                )
                or prompt.registered_projection.disclosed_tool_refs
                != disclosed_descriptor_refs
                or canonical_sha256(prompt.registered_projection)
                != projection.registered_projection_sha256
                or context_projection_sha256 != projection.context_sha256
                or prompt.evidence_refs != projection.artifact_refs
            ):
                return reject()
            stage = "effective_context"
            effective = calculate_effective_context_limit(
                route,
            )
            stage = "expected_request"
            expected_request = step_budget_request_from_projection_prepared(
                prepared,
                authority,
                b04_head_sequence=view.head_sequence,
                b04_head_transaction_sha256=view.head_transaction_sha256,
            )
            stage = "projection_evidence"
            if (
                request != expected_request
                or effective != record.effective_context
                or projection.exact_serialized_bytes_sha256
                != frozen_prompt.prompt_sha256
                or projection.exact_serialized_size_bytes != prompt_ref.size_bytes
                or request.final_projection_sha256 != canonical_sha256(projection)
            ):
                return reject()
            values = {
                "authority_ref": self._authority_ref,
                "request_sha256": canonical_sha256(request),
                "execution_id": request.execution_id,
                "generation": request.generation,
                "b04_head_sequence": request.b04_head_sequence,
                "b04_head_transaction_sha256": (request.b04_head_transaction_sha256),
                "session_id": request.session_id,
                "lease_id": request.lease_id,
                "lease_deadline_unix_ms": request.lease_deadline_unix_ms,
                "plan_revision_id": request.plan_revision_id,
                "plan_sha256": request.plan_sha256,
                "active_plan_item_id": request.active_plan_item_id,
                "projection_prepared_authority": authority,
                "final_projection_ref": request.final_projection_ref,
                "final_projection_sha256": request.final_projection_sha256,
                "exact_serialized_bytes_sha256": (
                    request.exact_serialized_bytes_sha256
                ),
                "exact_serialized_size_bytes": request.exact_serialized_size_bytes,
                "effective_input_limit_tokens": (request.effective_input_limit_tokens),
                "route_settings_revision": route.settings_revision,
                "route_admission_task_settings_sha256": (
                    route.admission_task_settings_sha256
                ),
            }
            return create_with_digests(
                StepGrantBindingVerification, digest_fields=("verification_sha256",),
                **values,
            )
        except Exception as error:
            return reject(error)

    def verify_unprepared_step_recovery_measurement(
        self,
        *,
        measurement_binding: UsageMeasurementBinding | None,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
        _allow_nonproduction_test_authority: bool = False,
    ) -> UsageMeasurementBindingVerification | None:
        reader = self._reader
        codec = self._codec
        if (
            reader is None
            or codec is None
            or not (
                self.production_composition_ready(b06_reader=reader)
                or _allow_nonproduction_test_authority
            )
            or not _is_unprepared_step_recovery_binding(measurement_binding)
            or measurement_binding is None
            or reservation.kind is not ReservationKind.STEP
            or dispatch is not None
            or responsibility_receipt_ref is not None
            or disposition not in {None, SettlementDisposition.CANCELLED_NOT_EXECUTED}
            or cumulative_usage != MeasuredBudgetVector.known_zero()
        ):
            return None
        try:
            state = codec.read_fold(reader, view.execution_id)
            matches = []
            for item in state.decoded_events:
                if not isinstance(item.body, StepProjectionPreparedEventData):
                    continue
                body = item.body
                request = body.prepared.projection_request
                authority = StepProjectionPreparedAuthorityRef(
                    projection_prepared_ref=(body.prepared.projection_prepared_ref),
                    record_sha256=body.prepared.record_sha256,
                    authority_artifact=body.authority_artifact,
                    committed_b04_sequence=item.record.transaction_sequence,
                    committed_b04_transaction_sha256=(item.record.transaction_sha256),
                    event_sha256=item.envelope.event_sha256,
                )
                phase_prepared = tuple(
                    entry.body.prepared for entry in state.decoded_events
                    if isinstance(entry.body, StepPreparedEventData)
                    and entry.body.prepared.projection_prepared == body
                    and isinstance(entry.body.prepared.projection_prepared_authority,
                                   StepPreparationPhaseAuthorityRef)
                )
                if len(phase_prepared) > 1:
                    return None
                if phase_prepared:
                    authority = phase_prepared[0].projection_prepared_authority
                expected_request = step_budget_request_from_projection_prepared(
                    body,
                    authority,
                    b04_head_sequence=(authority.predecessor_b04_sequence
                                       if phase_prepared else item.record.transaction_sequence),
                    b04_head_transaction_sha256=(authority.predecessor_b04_transaction_sha256
                                                 if phase_prepared else item.record.transaction_sha256),
                )
                if (
                    request.execution_id == reservation.execution_id
                    and request.generation == reservation.generation
                    and request.active_plan_item_id == reservation.subject_ref
                    and canonical_sha256(expected_request) == reservation.request_sha256
                ):
                    matches.append((item, authority))
            if len(matches) != 1:
                return None
            item, authority = matches[0]
            prepared_matches = tuple(
                event.body.prepared
                for event in state.decoded_events
                if isinstance(event.body, StepPreparedEventData)
                and (
                    event.body.prepared.projection_prepared_authority == authority
                    or event.body.prepared.budget_grant.reservation_id
                    == reservation.reservation_id
                )
            )
            if len(prepared_matches) > 1:
                return None
            if prepared_matches:
                prepared = prepared_matches[0]
                open_matches = tuple(
                    item
                    for item in open_prepared_steps(state)
                    if item.step.step_id == prepared.step.step_id
                )
                cursors = tuple(
                    event.body.cursor
                    for event in state.decoded_events
                    if isinstance(event.body, StepCursorEventData)
                    and event.body.cursor.step_id == prepared.step.step_id
                )
                if (
                    view.task_execution.lifecycle_state
                    is not TaskLifecycleState.CANCELLING
                    or open_matches != (prepared,)
                    or prepared.projection_prepared_authority != authority
                    or prepared.budget_grant.reservation_id
                    != reservation.reservation_id
                    or prepared.budget_grant.reservation_sha256
                    != reservation.reservation_sha256
                    or any(
                        cursor.kind
                        not in {
                            CursorKind.PROVIDER_INTENT,
                            CursorKind.RECOVERY_CLAIM,
                        }
                        for cursor in cursors
                    )
                    or any(
                        authorization.kind in {"provider", "tool"}
                        and getattr(
                            authorization.request,
                            "subject_ref",
                            None,
                        )
                        == prepared.step.step_id
                        for authorization in view.effect_start_authorizations
                    )
                ):
                    return None
            provenance = measurement_binding.provenance
            if len(provenance) != 1:
                return None
            expected_binding = _unprepared_step_recovery_measurement_binding(
                reservation=reservation,
                authority=authority,
                generation=view.generation,
                measured_at_unix_ms=provenance[0].measured_at_unix_ms,
            )
            if (
                measurement_binding != expected_binding
                or measurement_binding.execution_id != view.execution_id
                or measurement_binding.generation != view.generation
                or usage_receipt_ref
                != expected_binding.provenance[0].source_receipt_ref
                or item.record.generation != reservation.generation
            ):
                return None
            values = {
                "schema_version": "1.0",
                "verifier_ref": (f"{self._authority_ref}:unprepared-step-recovery"),
                "binding_sha256": expected_binding.binding_sha256,
                "execution_id": view.execution_id,
                "generation": view.generation,
                "reservation_id": reservation.reservation_id,
                "reservation_sha256": reservation.reservation_sha256,
                "dispatch_ref": None,
                "dispatch_sha256": None,
                "effect_receipt_ref": None,
                "attempt_ref": expected_binding.attempt_ref,
                "result_ref": expected_binding.result_ref,
                "result_sha256": expected_binding.result_sha256,
                "cumulative_usage_sha256": canonical_sha256(cumulative_usage),
                "measurement_provenance_sha256": canonical_sha256(
                    [item.model_dump(mode="json") for item in provenance]
                ),
                "no_execution_evidence_ref": (
                    expected_binding.no_execution_evidence_ref
                ),
                "responsibility_receipt_ref": None,
            }
            return create_with_digests(
                UsageMeasurementBindingVerification, digest_fields=("verification_sha256",),
                **values,
            )
        except Exception:
            return None


class ContinuationReviewBindingVerifier(Protocol):
    """B05 port attesting one exact open-Step continuation review request."""

    def verify_continuation_review_request(
        self, *, request: ContinuationBudgetRequest, view: LifecycleView
    ) -> ContinuationReviewBindingVerification | None: ...


class B05ContinuationReviewBindingVerifier:
    """Read-only B05 attestation for an exact continuation review request."""

    def __init__(
        self,
        *,
        reader: B05DomainReader | None,
        codec: B05EventCodec | None,
        authority_ref: str = "workbench:v2:b05-continuation-binding",
    ) -> None:
        self._reader = reader
        self._codec = codec
        self._authority_ref = authority_ref

    def verify_continuation_review_request(
        self, *, request: ContinuationBudgetRequest, view: LifecycleView
    ) -> ContinuationReviewBindingVerification | None:
        reader = self._reader
        codec = self._codec
        session = view.current_session
        if (
            reader is None
            or codec is None
            or request.execution_id != view.execution_id
            or request.generation != view.generation
            or request.b04_head_sequence != view.head_sequence
            or request.b04_head_transaction_sha256 != view.head_transaction_sha256
            or session is None
            or request.session_id != session.session_id
            or request.lease_id != session.lease_id
        ):
            return None
        try:
            state = codec.read_fold(reader, request.execution_id)
            predecessor = latest_plan_revision(state)
            open_steps = open_prepared_steps(state)
        except (RuntimeError, ValueError):
            return None
        if len(open_steps) != 1:
            return None
        prepared = open_steps[0]
        grant = prepared.budget_grant
        recovery_bound = prepared.step.generation == request.generation or any(
            isinstance(item.body, StepCursorEventData)
            and item.body.cursor.kind is CursorKind.RECOVERY_CLAIM
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.recovery_generation == request.generation
            and item.body.cursor.recovery_session_id == request.session_id
            for item in state.decoded_events
        )
        if (
            not recovery_bound
            or view.task_execution.current_plan_revision_id
            != predecessor.plan_revision_id
            or request.predecessor_plan_revision_id != predecessor.plan_revision_id
            or request.predecessor_plan_sha256 != canonical_sha256(predecessor)
            or request.predecessor_plan_revision != predecessor.revision
            or request.step_id != prepared.step.step_id
            or request.plan_item_id != prepared.activation.active_plan_item_id
            or request.settlement.reservation_id != grant.reservation_id
            or request.settlement.reservation_sha256 != grant.reservation_sha256
        ):
            return None
        values = {
            "authority_ref": self._authority_ref,
            "request_sha256": canonical_sha256(request),
            "execution_id": request.execution_id,
            "generation": request.generation,
            "b04_head_sequence": request.b04_head_sequence,
            "b04_head_transaction_sha256": request.b04_head_transaction_sha256,
            "session_id": request.session_id,
            "lease_id": request.lease_id,
            "step_id": request.step_id,
            "plan_item_id": request.plan_item_id,
            "predecessor_plan_revision_id": request.predecessor_plan_revision_id,
            "predecessor_plan_sha256": request.predecessor_plan_sha256,
            "predecessor_plan_revision": request.predecessor_plan_revision,
            "settlement_binding_sha256": request.settlement.binding_sha256,
        }
        return create_with_digests(
            ContinuationReviewBindingVerification, digest_fields=("verification_sha256",),
            **values,
        )


class ProviderStepAccountingEvidence(WorkbenchV2Contract):
    """One provider Attempt's controller-verifiable B06 close input."""

    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    observation: ProgressObservation
    disposition: SettlementDisposition
    cumulative_usage: MeasuredBudgetVector
    usage_receipt_ref: str = Field(min_length=1, max_length=192)
    measurement_binding: UsageMeasurementBinding
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )

    @model_validator(mode="after")
    def validate_evidence(self) -> "ProviderStepAccountingEvidence":
        binding = self.measurement_binding
        liability = bool(self.cumulative_usage.unknown_dimensions()) or (
            self.disposition is SettlementDisposition.OUTCOME_UNKNOWN
        )
        if (
            binding.attempt_ref != self.observation.attempt_ref
            or binding.execution_id != self.observation.execution_id
            or binding.generation != self.observation.generation
            or binding.cumulative_usage != self.cumulative_usage
            or self.usage_receipt_ref
            not in {item.source_receipt_ref for item in binding.provenance}
            or binding.responsibility_receipt_ref
            != self.responsibility_receipt_ref
            or liability != (self.responsibility_receipt_ref is not None)
        ):
            raise ValueError("provider Step accounting evidence is not exact")
        return self


class ProviderStepAccountingCommit(WorkbenchV2Contract):
    """B06-owned proof that one provider Step reached a durable budget state."""

    schema_version: Literal["1.0"] = B06_SCHEMA_VERSION
    assessment: ProgressAssessment
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=_SHA256_PATTERN)
    dispatch_ref: str = Field(min_length=1, max_length=192)
    dispatch_sha256: str = Field(pattern=_SHA256_PATTERN)
    observation_ref: str = Field(min_length=1, max_length=192)
    observation_sha256: str = Field(pattern=_SHA256_PATTERN)
    settlement_ref: str = Field(min_length=1, max_length=192)
    settlement_sha256: str = Field(pattern=_SHA256_PATTERN)
    settlement_disposition: SettlementDisposition
    terminal_state: ReservationTerminalState
    unknown_dimensions: tuple[str, ...] = Field(max_length=64)
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    predecessor_head_sequence: int = Field(ge=1)
    predecessor_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    successor_head_sequence: int = Field(ge=1)
    successor_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    commit_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_commit(self, info: ValidationInfo) -> "ProviderStepAccountingCommit":
        liability = (
            self.settlement_disposition is SettlementDisposition.OUTCOME_UNKNOWN
            or bool(self.unknown_dimensions)
        )
        if (
            self.observation_ref != self.assessment.observation_id
            or self.observation_sha256 != self.assessment.observation_sha256
            or len(set(self.unknown_dimensions)) != len(self.unknown_dimensions)
            or set(self.unknown_dimensions) - set(FRAMEWORK_BUDGET_DIMENSIONS)
            or self.successor_head_sequence < self.predecessor_head_sequence
            or (
                self.successor_head_sequence == self.predecessor_head_sequence
                and self.successor_head_transaction_sha256
                != self.predecessor_head_transaction_sha256
            )
            or liability
            != (self.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY)
            or liability != (self.responsibility_receipt_ref is not None)
        ):
            raise ValueError("provider Step accounting commit is not exact")
        unsigned = self.model_dump(mode="json", exclude={"commit_sha256"})
        set_or_check_digest(
            self, info, "commit_sha256", canonical_sha256(unsigned),
            "provider Step accounting commit digest does not match",
        )
        return self


class ProviderStepAccountingAuthority(Protocol):
    """Kernel-owned provider facts used by the root B06 single writer."""

    data_root: object

    def build_step_accounting_evidence(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        verification: StepClosureVerification,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
    ) -> ProviderStepAccountingEvidence: ...

    def build_terminal_step_accounting_evidence(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
    ) -> ProviderStepAccountingEvidence: ...

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None: ...

    def verify_progress_observation(
        self, *, observation: ProgressObservation, view: LifecycleView
    ) -> ProgressObservationBindingVerification | None: ...

    def verify_usage_measurement(
        self,
        *,
        measurement_binding: UsageMeasurementBinding | None,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
    ) -> UsageMeasurementBindingVerification | None: ...


class DispatchBindingVerifier(Protocol):
    """Future B05/B09 port joining a reservation to one B04 effect receipt."""

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None: ...


class ProgressObservationBindingVerifier(Protocol):
    """B05/B07/B09 port attesting progress to durable Step/receipt/artifacts."""

    def verify_progress_observation(
        self, *, observation: ProgressObservation, view: LifecycleView
    ) -> ProgressObservationBindingVerification | None: ...


class UsageMeasurementBindingVerifier(Protocol):
    """B05-A3/B09 authority for cumulative provider/tool measurements."""

    def verify_usage_measurement(
        self,
        *,
        measurement_binding: UsageMeasurementBinding | None,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
    ) -> UsageMeasurementBindingVerification | None: ...


def binding_from_view(view: LifecycleView) -> BudgetMutationBinding:
    session = view.current_session
    if session is None or session.lease_id is None:
        raise B06ConflictError("B06 mutation requires the current leased Main session")
    return BudgetMutationBinding(
        execution_id=view.execution_id,
        generation=view.generation,
        b04_head_sequence=view.head_sequence,
        b04_head_transaction_sha256=view.head_transaction_sha256,
        lease_id=session.lease_id,
    )


def _basis_and_fence(view: LifecycleView) -> tuple[B06EventBasis, LeaseFence]:
    session = view.current_session
    if (
        view.generation < 1
        or session is None
        or session.lease_id is None
        or session.lease_owner_ref is None
        or session.lease_deadline_unix_ms is None
        or session.generation != view.generation
        or session.lease_generation != view.generation
    ):
        raise B06ConflictError("B06 writer lacks a live current-generation lease")
    owner_sha256 = canonical_sha256(view.main_agent.identity.as_ref())
    basis = B06EventBasis(
        execution_id=view.execution_id,
        previous_head_sequence=view.head_sequence,
        previous_head_transaction_sha256=view.head_transaction_sha256,
        generation=view.generation,
        main_agent_owner_sha256=owner_sha256,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
    )
    fence = LeaseFence(
        task_execution_id=view.execution_id,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
        generation=view.generation,
        ledger_sequence=view.head_sequence,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
    )
    return basis, fence


def _synthetic_b06_record(
    *,
    fact: DomainMutationFact,
    view: LifecycleView,
    event_index: int,
    generation: int | None = None,
) -> DomainEventRecord:
    record_generation = view.generation if generation is None else generation
    return _domain_fact_record(
        fact,
        transaction_sequence=view.head_sequence + 1,
        transaction_sha256="0" * 64,
        generation=record_generation,
        event_index=event_index,
        event_id=f"b06-verify-{view.head_sequence + 1}-{event_index}",
        occurred_at_unix_ms=view.task_execution.updated_at_unix_ms,
    )


_OPERATION_FACT_SHAPES: dict[str, tuple[tuple[str, ...], ...]] = {
    "budget.initialize": ((ROOT_OPENED_EVENT,),),
    "budget.progress": ((PROGRESS_OBSERVATION_EVENT, PROGRESS_ASSESSMENT_EVENT),),
    "budget.step-grant": ((STEP_GRANT_EVENT,),),
    "budget.continuation": (
        (CONTINUATION_DECISION_EVENT,),
        (FUSE_ACTIVATED_EVENT, CONTINUATION_DECISION_EVENT),
    ),
    "budget.reserve-attempt": (
        (RESERVATION_CREATED_EVENT,),
        (ATTEMPT_RESERVATION_FAILED_EVENT,),
    ),
    "budget.reserve-child": ((RESERVATION_CREATED_EVENT,),),
    "budget.reserve-child-failed": ((CHILD_TRANCHE_RESERVATION_FAILED_EVENT,),),
    "budget.compensate-unpublished-child": ((UNPUBLISHED_CHILD_COMPENSATED_EVENT,),),
    "budget.dispatch": ((DISPATCH_RECORDED_EVENT,),),
    "budget.usage": (
        (USAGE_RECORDED_EVENT,),
        (USAGE_RECORDED_EVENT, FUSE_ACTIVATED_EVENT),
    ),
    "budget.settle": (
        (USAGE_RECORDED_EVENT, SETTLEMENT_RECORDED_EVENT),
        (
            USAGE_RECORDED_EVENT,
            SETTLEMENT_RECORDED_EVENT,
            FUSE_ACTIVATED_EVENT,
        ),
    ),
    "budget.fuse": ((FUSE_ACTIVATED_EVENT,),),
    "budget.administrative-fuse": ((FUSE_ACTIVATED_EVENT,),),
}


class _B08BudgetAuthorityExtension:
    """Sealed B08 authorities added without rewriting the B05/B06 root."""

    __slots__ = (
        "child_closure",
        "dispatch",
        "task_store",
        "unpublished_child",
        "usage",
        "_sealed",
    )

    def __init__(
        self,
        *,
        task_store: object,
        child_closure: ChildClosureVerifier,
        unpublished_child: UnpublishedChildTrancheVerifier,
        dispatch: DispatchBindingVerifier,
        usage: UsageMeasurementBindingVerifier,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        object.__setattr__(self, "task_store", task_store)
        object.__setattr__(self, "child_closure", child_closure)
        object.__setattr__(self, "unpublished_child", unpublished_child)
        object.__setattr__(self, "dispatch", dispatch)
        object.__setattr__(self, "usage", usage)
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise B06CorruptionError("B08 budget authority extension is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("B08 budget authority extension cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("B08 budget authority extension cannot be copied")

    def __reduce__(self):
        raise TypeError("B08 budget authority extension cannot be serialized")

    def ready(self, *, reader: object) -> bool:
        try:
            from .delegation import (
                B08ChildClosureVerifier,
                B08ChildUsageMeasurementVerifier,
                B08DispatchBindingVerifier,
                B08UnpublishedChildTrancheVerifier,
            )

            task_store = self.task_store
            return bool(
                self._sealed
                and getattr(reader, "task_store", None) is task_store
                and type(self.child_closure) is B08ChildClosureVerifier
                and type(self.unpublished_child)
                is B08UnpublishedChildTrancheVerifier
                and type(self.dispatch) is B08DispatchBindingVerifier
                and type(self.usage) is B08ChildUsageMeasurementVerifier
                and self.child_closure.task_store is task_store
                and self.unpublished_child.task_store is task_store
                and self.dispatch.task_store is task_store
                and self.usage.task_store is task_store
            )
        except (AttributeError, ImportError, TypeError, ValueError):
            return False


class _B06VerificationScope:
    """One-call, non-durable authority proof map for an exact B06 snapshot."""

    __slots__ = (
        "verifier",
        "view",
        "fold",
        "state",
        "cursor",
        "trusted_policy",
        "_phase",
        "_proposal",
        "_results",
        "accepted_cursor",
    )

    def __init__(
        self,
        verifier: "B06DomainVerifier",
        view: LifecycleView,
        fold: B06FoldState,
        state: BudgetLedgerState,
        cursor: _BudgetProjectionCursor,
        trusted_policy: BudgetPolicySnapshot,
    ) -> None:
        if (
            fold.execution_id != view.execution_id
            or state.execution_id != view.execution_id
            or fold.generation != view.generation
            or state.generation != view.generation
            or fold.aggregate_revision != state.aggregate_revision
            or fold.head_event_sha256 != state.head_event_sha256
            or cursor.fold != fold
            or cursor.state != state
        ):
            raise B06ConflictError("B06 verification pin is not one exact snapshot")
        self.verifier = verifier
        self.view = view
        self.fold = fold
        self.state = state
        self.cursor = cursor
        self.trusted_policy = trusted_policy
        self._phase = "record"
        self._proposal: PerTaskMutationProposal | None = None
        self._results: dict[
            str, list[tuple[tuple[tuple[str, type, object], ...], object]]
        ] = {}
        self.accepted_cursor: _BudgetProjectionCursor | None = None

    def __reduce__(self):
        raise TypeError("B06 verification scope cannot be serialized")

    @staticmethod
    def _arguments(
        arguments: Mapping[str, object],
    ) -> tuple[tuple[str, type, object], ...]:
        # The scope owns immutable typed arguments, not a serialized surrogate.
        # Include runtime types so equal JSON shapes cannot share authority.
        for value in arguments.values():
            if not isinstance(value, (
                WorkbenchV2Contract, MeasurementContract, str, int, bool, type(None),
            )):
                raise TypeError("B06 verification arguments must be immutable typed values")
        return tuple(
            (name, type(value), value) for name, value in sorted(arguments.items())
        )

    def resolve(
        self,
        *,
        kind: str,
        arguments: Mapping[str, object],
        operation: Callable[[], object],
    ) -> object | None:
        bound_arguments = self._arguments(arguments)
        entries = self._results.get(kind, ())
        prior = next((item for item in entries if item[0] == bound_arguments), None)
        if self._phase == "record":
            result = operation()
            if prior is not None and prior[1] != result:
                raise B06ConflictError(
                    "B06 authority changed one verification within a commit"
                )
            if prior is None:
                self._results.setdefault(kind, []).append((bound_arguments, result))
            return result
        if self._phase != "replay":
            return None
        return prior[1] if prior is not None else None

    def freeze(self, proposal: PerTaskMutationProposal) -> None:
        if self._phase != "record":
            raise B06ConflictError("B06 verification scope was already frozen")
        self._proposal = proposal
        self._phase = "replay"

    def accepts(
        self,
        *,
        verifier: "B06DomainVerifier",
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return bool(
            self._phase == "replay"
            and self.verifier is verifier
            and self.view == view
            and self._proposal is proposal
        )


_active_b06_verification_scope: ContextVar[_B06VerificationScope | None] = (
    ContextVar("workbench_b06_verification_scope", default=None)
)


class B06DomainVerifier:
    """Pure, fail-closed B04 verifier for the root governor event stream."""

    def __init__(
        self,
        *,
        reader: B06DomainReader | None,
        codec: B06EventCodec | None,
        projector: BudgetLedgerProjector | None,
        policy_resolver: BudgetPolicyResolver | None,
        step_binding_verifier: StepGrantBindingVerifier | None = None,
        continuation_binding_verifier: ContinuationReviewBindingVerifier | None = None,
        dispatch_binding_verifier: DispatchBindingVerifier | None = None,
        progress_binding_verifier: ProgressObservationBindingVerifier | None = None,
        usage_measurement_verifier: UsageMeasurementBindingVerifier | None = None,
        child_closure_verifier: ChildClosureVerifier | None = None,
        unpublished_child_tranche_verifier: UnpublishedChildTrancheVerifier
        | None = None,
        authority_ref: str = B06_AUTHORITY_REF,
        _allow_nonproduction_step_binding: bool = False,
    ) -> None:
        self._reader = reader
        self._codec = codec
        self._projector = projector
        self._policy_resolver = policy_resolver
        self._step_binding_verifier = step_binding_verifier
        self._continuation_binding_verifier = continuation_binding_verifier
        self._dispatch_binding_verifier = dispatch_binding_verifier
        self._progress_binding_verifier = progress_binding_verifier
        self._usage_measurement_verifier = usage_measurement_verifier
        self._provider_accounting_verifier: ProviderStepAccountingAuthority | None = (
            None
        )
        self._child_closure_verifier = child_closure_verifier
        self._unpublished_child_tranche_verifier = unpublished_child_tranche_verifier
        self._b08_extension: _B08BudgetAuthorityExtension | None = None
        self._authority_ref = authority_ref
        if _allow_nonproduction_step_binding and authority_ref == B06_AUTHORITY_REF:
            raise ValueError(
                "non-production Step binding cannot use the production B06 authority"
            )
        self._allow_nonproduction_step_binding = _allow_nonproduction_step_binding

    @contextmanager
    def _record_verification_scope(
        self,
        view: LifecycleView,
        fold: B06FoldState,
        state: BudgetLedgerState,
        trusted_policy: BudgetPolicySnapshot,
        cursor: _BudgetProjectionCursor | None = None,
    ) -> Iterator[_B06VerificationScope]:
        if _active_b06_verification_scope.get() is not None:
            raise B06ConflictError("nested B06 verification scope is not allowed")
        if cursor is None:
            if self._projector is None:
                raise B06DormantError("B06 projector composition is absent")
            cursor = self._projector.advance(previous=None, fold=fold)
        scope = _B06VerificationScope(
            self, view, fold, state, cursor, trusted_policy
        )
        token = _active_b06_verification_scope.set(scope)
        try:
            yield scope
        finally:
            _active_b06_verification_scope.reset(token)

    @contextmanager
    def _replay_verification_scope(
        self,
        scope: _B06VerificationScope,
    ) -> Iterator[None]:
        if (
            _active_b06_verification_scope.get() is not None
            or scope.verifier is not self
        ):
            raise B06ConflictError("B06 replay scope authority is invalid")
        token = _active_b06_verification_scope.set(scope)
        try:
            yield
        finally:
            _active_b06_verification_scope.reset(token)

    def _scoped_verification(
        self,
        *,
        kind: str,
        view: LifecycleView,
        arguments: Mapping[str, object],
        operation: Callable[[], object],
    ) -> Any:
        scope = _active_b06_verification_scope.get()
        if scope is None:
            return operation()
        if scope.verifier is not self or scope.view != view:
            return None
        return scope.resolve(
            kind=kind,
            arguments=arguments,
            operation=operation,
        )

    @property
    def composed(self) -> bool:
        return all(
            item is not None
            for item in (
                self._reader,
                self._codec,
                self._projector,
                self._policy_resolver,
            )
        )

    @property
    def has_step_binding_verifier(self) -> bool:
        return self._step_binding_verifier is not None

    @property
    def has_production_step_binding_verifier(self) -> bool:
        verifier = self._step_binding_verifier
        if type(verifier) is not DurableStepGrantBindingVerifier:
            return False
        try:
            from .composition import _production_component_ready

            return _production_component_ready(
                self,
                role="b06_verifier",
                reader=self._reader,
            ) and verifier.production_composition_ready(b06_reader=self._reader)
        except (AttributeError, ImportError, TypeError, ValueError):
            return False

    @property
    def has_accepted_step_binding_verifier(self) -> bool:
        return bool(
            self.has_production_step_binding_verifier
            or (
                self._allow_nonproduction_step_binding
                and self._authority_ref != B06_AUTHORITY_REF
                and self._step_binding_verifier is not None
            )
        )

    @property
    def production_composed(self) -> bool:
        return self.composed and self.has_production_step_binding_verifier

    @property
    def has_child_closure_verifier(self) -> bool:
        return bool(
            self._child_closure_verifier is not None
            or self._b08_authority("child_closure") is not None
        )

    @property
    def has_unpublished_child_tranche_verifier(self) -> bool:
        return bool(
            self._unpublished_child_tranche_verifier is not None
            or self._b08_authority("unpublished_child") is not None
        )

    @property
    def has_continuation_binding_verifier(self) -> bool:
        return self._continuation_binding_verifier is not None

    @property
    def has_dispatch_binding_verifier(self) -> bool:
        return bool(
            self._dispatch_binding_verifier is not None
            or self._provider_accounting_verifier is not None
            or self._b08_authority("dispatch") is not None
        )

    @property
    def has_progress_binding_verifier(self) -> bool:
        return bool(
            self._progress_binding_verifier is not None
            or self._provider_accounting_verifier is not None
        )

    @property
    def has_usage_measurement_verifier(self) -> bool:
        return bool(
            self._usage_measurement_verifier is not None
            or self._provider_accounting_verifier is not None
            or self._b08_authority("usage") is not None
        )

    def _b08_authority(self, name: str) -> object | None:
        extension = self._b08_extension
        if extension is None or not extension.ready(reader=self._reader):
            return None
        return getattr(extension, name, None)

    def verify_step_binding(
        self, *, request: StepBudgetRequest, view: LifecycleView
    ) -> StepGrantBindingVerification | None:
        verifier = self._step_binding_verifier
        if verifier is None:
            return None
        if not self.has_accepted_step_binding_verifier:
            return None
        return self._scoped_verification(
            kind="step-binding",
            view=view,
            arguments={"request": request},
            operation=lambda: verifier.verify_step_budget_request(
                request=request,
                view=view,
            ),
        )

    def verify_continuation_binding(
        self, *, request: ContinuationBudgetRequest, view: LifecycleView
    ) -> ContinuationReviewBindingVerification | None:
        verifier = self._continuation_binding_verifier
        if verifier is None:
            return None
        return self._scoped_verification(
            kind="continuation-binding",
            view=view,
            arguments={"request": request},
            operation=lambda: verifier.verify_continuation_review_request(
                request=request,
                view=view,
            ),
        )

    def verify_child_closure(
        self,
        *,
        evidence: ChildTerminalEvidence,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> ChildClosureVerification | None:
        verifier = self._child_closure_verifier or self._b08_authority(
            "child_closure"
        )
        if verifier is None:
            return None
        return self._scoped_verification(
            kind="child-closure",
            view=view,
            arguments={"evidence": evidence, "reservation": reservation},
            operation=lambda: verifier.verify_child_closure(
                evidence=evidence,
                reservation=reservation,
                view=view,
            ),
        )

    def verify_unpublished_child_tranche_compensation(
        self,
        *,
        request: UnpublishedChildTrancheCompensationRequest,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> UnpublishedChildTrancheCompensationVerification | None:
        verifier = self._unpublished_child_tranche_verifier or self._b08_authority(
            "unpublished_child"
        )
        if verifier is None:
            return None
        return self._scoped_verification(
            kind="unpublished-child-compensation",
            view=view,
            arguments={"request": request, "reservation": reservation},
            operation=lambda: verifier.verify_unpublished_child_tranche_compensation(
                request=request,
                reservation=reservation,
                view=view,
            ),
        )

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None:
        if reservation.kind is ReservationKind.CHILD_TRANCHE:
            verifier = self._b08_authority("dispatch")
        elif reservation.kind is ReservationKind.STEP:
            verifier = self._provider_accounting_verifier
            if (
                verifier is None
                and self._allow_nonproduction_step_binding
                and self._authority_ref != B06_AUTHORITY_REF
            ):
                verifier = self._dispatch_binding_verifier
        else:
            verifier = self._dispatch_binding_verifier
        if verifier is None:
            return None
        return self._scoped_verification(
            kind="dispatch-binding",
            view=view,
            arguments={
                "effect_receipt_ref": effect_receipt_ref,
                "reservation": reservation,
            },
            operation=lambda: verifier.verify_dispatch_binding(
                effect_receipt_ref=effect_receipt_ref,
                reservation=reservation,
                view=view,
            ),
        )

    def verify_progress_observation(
        self, *, observation: ProgressObservation, view: LifecycleView
    ) -> ProgressObservationBindingVerification | None:
        def verify() -> ProgressObservationBindingVerification | None:
            verifications = tuple(
                result
                for verifier in (
                    self._provider_accounting_verifier,
                    self._progress_binding_verifier,
                )
                if verifier is not None
                for result in (
                    verifier.verify_progress_observation(
                        observation=observation,
                        view=view,
                    ),
                )
                if result is not None
            )
            return verifications[0] if len(verifications) == 1 else None

        return self._scoped_verification(
            kind="progress-binding",
            view=view,
            arguments={"observation": observation},
            operation=verify,
        )

    def verify_usage_measurement(
        self,
        *,
        measurement_binding: UsageMeasurementBinding | None,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch: BudgetDispatchRecord | None,
        view: LifecycleView,
    ) -> UsageMeasurementBindingVerification | None:
        if _is_unprepared_step_recovery_binding(measurement_binding):
            verifier = self._step_binding_verifier
            if (
                type(verifier) is not DurableStepGrantBindingVerifier
                or not (
                    self.has_production_step_binding_verifier
                    or (
                        self._allow_nonproduction_step_binding
                        and self._authority_ref != B06_AUTHORITY_REF
                    )
                )
            ):
                return None
            return self._scoped_verification(
                kind="unprepared-step-usage",
                view=view,
                arguments={
                    "measurement_binding": measurement_binding,
                    "cumulative_usage": cumulative_usage,
                    "usage_receipt_ref": usage_receipt_ref,
                    "responsibility_receipt_ref": responsibility_receipt_ref,
                    "disposition": disposition,
                    "reservation": reservation,
                    "dispatch": dispatch,
                },
                operation=lambda: verifier.verify_unprepared_step_recovery_measurement(
                    measurement_binding=measurement_binding,
                    cumulative_usage=cumulative_usage,
                    usage_receipt_ref=usage_receipt_ref,
                    responsibility_receipt_ref=responsibility_receipt_ref,
                    disposition=disposition,
                    reservation=reservation,
                    dispatch=dispatch,
                    view=view,
                    _allow_nonproduction_test_authority=(
                        self._allow_nonproduction_step_binding
                        and self._authority_ref != B06_AUTHORITY_REF
                    ),
                ),
            )
        if reservation.kind is ReservationKind.CHILD_TRANCHE:
            verifier = self._b08_authority("usage")
        elif reservation.kind is ReservationKind.STEP:
            verifier = self._provider_accounting_verifier
            if (
                verifier is None
                and self._allow_nonproduction_step_binding
                and self._authority_ref != B06_AUTHORITY_REF
            ):
                verifier = self._usage_measurement_verifier
        else:
            verifier = self._usage_measurement_verifier
        if verifier is None:
            return None
        return self._scoped_verification(
            kind="usage-measurement",
            view=view,
            arguments={
                "measurement_binding": measurement_binding,
                "cumulative_usage": cumulative_usage,
                "usage_receipt_ref": usage_receipt_ref,
                "responsibility_receipt_ref": responsibility_receipt_ref,
                "disposition": disposition,
                "reservation": reservation,
                "dispatch": dispatch,
            },
            operation=lambda: verifier.verify_usage_measurement(
                measurement_binding=measurement_binding,
                cumulative_usage=cumulative_usage,
                usage_receipt_ref=usage_receipt_ref,
                responsibility_receipt_ref=responsibility_receipt_ref,
                disposition=disposition,
                reservation=reservation,
                dispatch=dispatch,
                view=view,
            ),
        )

    def _is_exact_b08_known_not_executed_child_settlement(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        """Identify the one B08 closure allowed after its Main lease expires.

        The caller must first run the full concrete B06 verifier.  This
        predicate only narrows that already-verified mutation to an exact
        no-dispatch Child tranche settlement carrying durable B08 terminal and
        cleanup evidence.
        """

        try:
            if (
                proposal.authority_ref != B06_AUTHORITY_REF
                or proposal.operation != "budget.settle"
                or tuple(fact.event_type for fact in proposal.facts)
                != (USAGE_RECORDED_EVENT, SETTLEMENT_RECORDED_EVENT)
                or self._reader is None
                or self._codec is None
                or self._projector is None
            ):
                return False
            stream = self._reader.read_domain_events(
                view.execution_id,
                event_types=None,
            )
            current_cursor = _read_budget_projection(
                self._reader,
                self._codec,
                self._projector,
                stream,
                _include_cursor=True,
            )
            if type(current_cursor) is not _BudgetProjectionCursor:
                return False
            prior = current_cursor.state
            decoded = tuple(
                self._codec.decode_record(
                    _synthetic_b06_record(
                        fact=fact,
                        view=view,
                        event_index=index,
                    )
                )
                for index, fact in enumerate(proposal.facts)
            )
            usage_body = decoded[0].body
            settlement_body = decoded[1].body
            if (
                type(usage_body) is not UsageRecordedEventData
                or type(settlement_body) is not SettlementRecordedEventData
            ):
                return False
            settlement = settlement_body.settlement
            reservation = prior.reservation(settlement.reservation_id)
            evidence = settlement_body.child_evidence
            verification = settlement_body.child_verification
            return bool(
                reservation is not None
                and reservation.reservation.kind is ReservationKind.CHILD_TRANCHE
                and reservation.dispatch is None
                and reservation.terminal_state is ReservationTerminalState.ACTIVE
                and settlement.disposition
                in {
                    SettlementDisposition.CANCELLED_NOT_EXECUTED,
                    SettlementDisposition.FAILED_NOT_EXECUTED,
                }
                and settlement.progress_assessment_ref is None
                and settlement.measurement_verification.verifier_ref
                == "workbench:v2:b08-child-usage"
                and usage_body.usage.measurement_verification.verifier_ref
                == "workbench:v2:b08-child-usage"
                and evidence is not None
                and verification is not None
                and evidence.execution_id == view.execution_id
                and evidence.assignment_id
                == reservation.reservation.assignment_id
                and evidence.reservation_id
                == reservation.reservation.reservation_id
                and verification.evidence_sha256 == evidence.evidence_sha256
                and verification.verified_terminal_and_cleanup
            )
        except (
            AttributeError,
            KeyError,
            RuntimeError,
            TypeError,
            ValueError,
        ):
            return False

    def prepare_administrative_fuse(
        self,
        *,
        request: AdministrativeFuseRequest,
        view: LifecycleView,
        resulting_generation: int,
    ) -> tuple[FuseRecord, DomainMutationFact | None]:
        """Build the one controller-owned B06 fuse under B04's writer lock.

        The lifecycle controller invokes this only while it owns the canonical
        task mutation session.  A normal B06 lease is deliberately absent:
        an administrative stop must also work before dispatch and while an
        already-released Main is awaiting Beichen.
        """

        if not self.composed or (
            self._authority_ref == B06_AUTHORITY_REF
            and not self.production_composed
        ):
            raise B06DormantError("B06 administrative fuse composition is absent")
        if (
            request.execution_id != view.execution_id
            or resulting_generation not in {view.generation, view.generation + 1}
        ):
            raise B06ConflictError(
                "administrative fuse request is not bound to the current task"
            )
        assert self._reader is not None
        assert self._codec is not None
        assert self._projector is not None
        stream = self._reader.read_domain_events(view.execution_id, event_types=None)
        if (
            stream.head_sequence != view.head_sequence
            or stream.head_transaction_sha256 != view.head_transaction_sha256
            or stream.generation != view.generation
        ):
            raise B06ConflictError("administrative fuse B04 head changed")
        current_cursor = _read_budget_projection(
            self._reader,
            self._codec,
            self._projector,
            stream,
            _include_cursor=True,
        )
        if type(current_cursor) is not _BudgetProjectionCursor:
            raise B06CorruptionError("B06 current-state cursor is unavailable")
        fold = current_cursor.fold
        # A B06 fact with this command but without B04's receipt could only
        # have been torn or forged; ordinary replay is intercepted by B04.
        if self._codec.replay_bodies(
            fold,
            command_id=request.command_id,
            command_payload_sha256=request.request_sha256,
        ) is not None:
            raise B06CorruptionError(
                "administrative fuse fact lacks its lifecycle command receipt"
            )
        state = current_cursor.state
        if state.fuse is not None:
            return state.fuse, None

        owner_sha256 = canonical_sha256(view.main_agent.identity.as_ref())
        basis = B06ControllerEventBasis(
            execution_id=view.execution_id,
            previous_head_sequence=view.head_sequence,
            previous_head_transaction_sha256=view.head_transaction_sha256,
            previous_generation=view.generation,
            resulting_generation=resulting_generation,
            main_agent_owner_sha256=owner_sha256,
        )
        values = {
            "fuse_ref": _stable_ref(
                "b06-control-fuse",
                view.execution_id,
                request.command_id,
                request.request_sha256,
            ),
            "execution_id": view.execution_id,
            "reason": request.reason,
            "triggering_dimensions": (),
            "root_remaining_at_fuse": None,
            "activated_at_unix_ms": request.occurred_at_unix_ms,
            "activated_by_controller": True,
            "trigger_kind": FuseTriggerKind.CONTROL_EMERGENCY,
        }
        fuse = create_with_digests(FuseRecord, digest_fields=("fuse_sha256",), **values)
        fact = self._codec.make_fact(
            event_type=FUSE_ACTIVATED_EVENT,
            body=FuseActivatedEventData(fuse=fuse),
            command_id=request.command_id,
            command_payload_sha256=request.request_sha256,
            basis=basis,
            previous_state=fold,
        )
        record = _synthetic_b06_record(
            fact=fact,
            view=view,
            event_index=0,
            generation=resulting_generation,
        )
        decoded = self._codec.decode_record(record)
        if (
            decoded.envelope.basis != basis
            or type(decoded.body) is not FuseActivatedEventData
            or decoded.body.fuse != fuse
            or not isinstance(decoded.envelope.basis, B06ControllerEventBasis)
            or decoded.envelope.basis.previous_generation != view.generation
            or decoded.envelope.basis.resulting_generation != resulting_generation
        ):
            raise B06CorruptionError("administrative fuse fact is not canonical")
        combined = self._codec._fold_verified_suffix(
            fold,
            DomainEventView(
                execution_id=view.execution_id,
                head_sequence=view.head_sequence + 1,
                head_transaction_sha256="0" * 64,
                generation=resulting_generation,
                events=(record,),
            ),
        )
        projected = self._projector.advance(
            previous=current_cursor,
            fold=combined,
        ).state
        if (
            projected.mode is not BudgetMode.FUSED
            or projected.fuse != fuse
            or projected.envelope != state.envelope
        ):
            raise B06CorruptionError("administrative fuse projection is invalid")
        return fuse, fact

    def __call__(self, proposal: PerTaskMutationProposal, view: LifecycleView) -> bool:
        if not self.composed or (
            self._authority_ref == B06_AUTHORITY_REF and not self.production_composed
        ):
            return False
        scope = _active_b06_verification_scope.get()
        if scope is not None:
            if not scope.accepts(verifier=self, proposal=proposal, view=view):
                return False
        elif _main_session_fenced_verification_is_active():
            # A production writer must never fall back to expensive authority
            # reads after it has entered its fenced verification phase.
            return False
        if (
            proposal.authority_ref != self._authority_ref
            or proposal.task_phase is not None
            or proposal.current_plan_revision_id is not None
            or not proposal.facts
        ):
            return False
        expected_shapes = _OPERATION_FACT_SHAPES.get(proposal.operation)
        actual_shape = tuple(fact.event_type for fact in proposal.facts)
        if expected_shapes is None or actual_shape not in expected_shapes:
            return False
        assert self._reader is not None
        assert self._codec is not None
        assert self._projector is not None
        assert self._policy_resolver is not None
        try:
            if scope is not None:
                current = scope.fold
                prior_projected = scope.state
                prior_cursor = scope.cursor
            else:
                stream = self._reader.read_domain_events(
                    view.execution_id, event_types=None
                )
                if (
                    stream.head_sequence != view.head_sequence
                    or stream.head_transaction_sha256
                    != view.head_transaction_sha256
                    or stream.generation != view.generation
                ):
                    return False
                prior_cursor = _read_budget_projection(
                    self._reader,
                    self._codec,
                    self._projector,
                    stream,
                    _include_cursor=True,
                )
                if type(prior_cursor) is not _BudgetProjectionCursor:
                    return False
                current = prior_cursor.fold
                prior_projected = prior_cursor.state
            appended: list[DomainEventRecord] = []
            accepted: list[DecodedB06Event] = []
            command_ids: set[str] = set()
            command_payloads: set[str] = set()
            previous_sha = current.head_event_sha256
            revision = current.aggregate_revision
            basis_expected, _ = _basis_and_fence(view)
            for index, fact in enumerate(proposal.facts):
                record = _synthetic_b06_record(fact=fact, view=view, event_index=index)
                decoded = self._codec.decode_record(record)
                envelope = decoded.envelope
                if (
                    envelope.aggregate_revision != revision + 1
                    or envelope.previous_event_sha256 != previous_sha
                    or envelope.basis != basis_expected
                ):
                    return False
                command_ids.add(envelope.command_id)
                command_payloads.add(envelope.command_payload_sha256)
                appended.append(record)
                accepted.append(decoded)
                revision += 1
                previous_sha = envelope.event_sha256
            if len(command_ids) != 1 or len(command_payloads) != 1:
                return False
            for decoded in accepted:
                if not isinstance(decoded.body, StepGrantEventData):
                    continue
                decision = decoded.body.decision
                _assert_exact_step_grant_identity(
                    decision,
                    decoded.body.reservation,
                    envelope=decoded.envelope,
                )
                prior_envelope = prior_projected.envelope
                if (
                    prior_envelope is None
                    or decision.binding_verification.route_settings_revision is None
                    or decision.binding_verification.route_settings_revision
                    != prior_envelope.policy.settings_revision
                    or decision.binding_verification.route_admission_task_settings_sha256
                    is None
                    or decision.binding_verification.route_admission_task_settings_sha256
                    != prior_envelope.policy.admission_task_settings_sha256
                    or decision.settings_revision
                    != prior_envelope.policy.settings_revision
                ):
                    return False
                if decision.decision in {
                    BudgetDecision.APPROVED,
                    BudgetDecision.REDUCED,
                } and any(
                    snapshot.reservation.kind is ReservationKind.STEP
                    and snapshot.terminal_state is ReservationTerminalState.ACTIVE
                    for snapshot in prior_projected.reservations
                ):
                    return False
            combined = self._codec._fold_decoded_suffix(
                current,
                DomainEventView(
                    execution_id=view.execution_id,
                    head_sequence=view.head_sequence + 1,
                    head_transaction_sha256="0" * 64,
                    generation=view.generation,
                    events=tuple(appended),
                ),
                tuple(accepted),
            )
            accepted_cursor = self._projector.advance(
                previous=prior_cursor,
                fold=combined,
            )
            projected = accepted_cursor.state
            envelope = projected.envelope
            if envelope is None:
                return False
            expected_owner_sha256 = canonical_sha256(view.main_agent.identity.as_ref())
            trusted_policy = (
                scope.trusted_policy
                if scope is not None
                else self._policy_resolver.resolve_policy(
                    execution_id=view.execution_id,
                    main_agent_owner_sha256=expected_owner_sha256,
                )
            )
            if (
                trusted_policy is None
                or envelope.main_agent_owner_sha256 != expected_owner_sha256
                or envelope.policy != trusted_policy
            ):
                return False
            expected_main = AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            for snapshot in projected.reservations:
                reservation = snapshot.reservation
                if reservation.reserved_by != expected_main:
                    return False
                if (
                    reservation.kind
                    in {
                        ReservationKind.STEP,
                        ReservationKind.ATTEMPT,
                    }
                    and reservation.consumer != expected_main
                ):
                    return False
                if reservation.kind is ReservationKind.CHILD_TRANCHE and (
                    reservation.consumer.parent_main_agent
                    != view.main_agent.identity.as_ref()
                ):
                    return False
            for decision in projected.continuation_decisions:
                if decision.continuation.proposed_by != expected_main:
                    return False
            atomic_settlement_usage: BudgetUsageRecord | None = None
            atomic_settlement: BudgetSettlementRecord | None = None
            if proposal.operation == "budget.settle":
                usage_body = accepted[0].body
                settlement_body = accepted[1].body
                if (
                    type(usage_body) is not UsageRecordedEventData
                    or type(settlement_body) is not SettlementRecordedEventData
                ):
                    return False
                atomic_settlement_usage = usage_body.usage
                atomic_settlement = settlement_body.settlement
                if (
                    atomic_settlement_usage.reservation_id
                    != atomic_settlement.reservation_id
                    or atomic_settlement_usage.cumulative_usage
                    != atomic_settlement.cumulative_usage
                    or atomic_settlement_usage.usage_receipt_ref
                    != atomic_settlement.usage_receipt_ref
                    or atomic_settlement_usage.measurement_binding
                    != atomic_settlement.measurement_binding
                    or atomic_settlement_usage.measurement_verification
                    != atomic_settlement.measurement_verification
                ):
                    return False
            for _fact, decoded in zip(proposal.facts, accepted, strict=True):
                record = decoded.record
                if isinstance(decoded.body, DispatchRecordedEventData):
                    dispatch = decoded.body.dispatch
                    prior = prior_projected.reservation(dispatch.reservation_id)
                    if prior is None:
                        return False
                    verification = self.verify_dispatch_binding(
                        effect_receipt_ref=(dispatch.effect_authorization_receipt_ref),
                        reservation=prior.reservation,
                        view=view,
                    )
                    if (
                        verification is None
                        or verification != dispatch.binding_verification
                        or verification.reservation_sha256
                        != prior.reservation.reservation_sha256
                        or verification.authorized_generation
                        != prior.reservation.generation
                    ):
                        return False
                    has_unknown_liability = any(
                        item.terminal_state
                        is ReservationTerminalState.UNKNOWN_LIABILITY
                        and not _tool_liability_is_reserved(item)
                        for item in prior_projected.reservations
                    )
                    if (
                        prior_projected.mode is not BudgetMode.ACTIVE
                        or has_unknown_liability
                    ) and not _effect_started_before_budget_barrier(
                        fold=current,
                        state=prior_projected,
                        verification=verification,
                    ):
                        return False
                if isinstance(decoded.body, StepGrantEventData):
                    if not self.has_accepted_step_binding_verifier:
                        return False
                    decision = decoded.body.decision
                    request = decision.request
                    _assert_exact_step_grant_identity(
                        decision,
                        decoded.body.reservation,
                        envelope=decoded.envelope,
                    )
                    prior_envelope = prior_projected.envelope
                    if prior_envelope is None:
                        return False
                    if (
                        decision.binding_verification.route_settings_revision is None
                        or decision.binding_verification.route_settings_revision
                        != prior_envelope.policy.settings_revision
                        or decision.settings_revision
                        != prior_envelope.policy.settings_revision
                    ):
                        return False
                    if decision.decision in {
                        BudgetDecision.APPROVED,
                        BudgetDecision.REDUCED,
                    } and any(
                        snapshot.reservation.kind is ReservationKind.STEP
                        and snapshot.terminal_state is ReservationTerminalState.ACTIVE
                        for snapshot in prior_projected.reservations
                    ):
                        return False
                    verification = self.verify_step_binding(request=request, view=view)
                    if (
                        verification is None
                        or verification != decoded.body.decision.binding_verification
                    ):
                        return False
                if isinstance(decoded.body, ContinuationDecisionEventData):
                    request = decoded.body.decision.review_request
                    verification = self.verify_continuation_binding(
                        request=request,
                        view=view,
                    )
                    if (
                        verification is None
                        or verification != decoded.body.decision.binding_verification
                    ):
                        return False
                if isinstance(decoded.body, ProgressObservationRecorded):
                    progress_verification = self.verify_progress_observation(
                        observation=decoded.body.observation,
                        view=view,
                    )
                    if (
                        progress_verification is None
                        or progress_verification != decoded.body.binding_verification
                        or progress_verification.b04_head_sequence != view.head_sequence
                        or progress_verification.b04_head_transaction_sha256
                        != view.head_transaction_sha256
                        or progress_verification.session_id != basis_expected.session_id
                        or progress_verification.lease_id != basis_expected.lease_id
                        or progress_verification.main_agent_owner_sha256
                        != canonical_sha256(view.main_agent.identity.as_ref())
                        or progress_verification.plan_revision_id
                        != view.task_execution.current_plan_revision_id
                    ):
                        return False
                if isinstance(decoded.body, UsageRecordedEventData):
                    usage = decoded.body.usage
                    prior = prior_projected.reservation(usage.reservation_id)
                    if prior is None:
                        return False
                    if atomic_settlement_usage is not None:
                        if usage != atomic_settlement_usage:
                            return False
                        continue
                    measurement_verification = self.verify_usage_measurement(
                        measurement_binding=usage.measurement_binding,
                        cumulative_usage=usage.cumulative_usage,
                        usage_receipt_ref=usage.usage_receipt_ref,
                        responsibility_receipt_ref=None,
                        disposition=None,
                        reservation=prior.reservation,
                        dispatch=prior.dispatch,
                        view=view,
                    )
                    if (
                        measurement_verification is None
                        or measurement_verification != usage.measurement_verification
                    ):
                        return False
                if isinstance(
                    decoded.body,
                    UnpublishedChildTrancheCompensatedEventData,
                ):
                    compensation = decoded.body.compensation
                    prior = prior_projected.reservation(
                        compensation.request.reservation_id
                    )
                    if prior is None:
                        return False
                    verification = self.verify_unpublished_child_tranche_compensation(
                        request=compensation.request,
                        reservation=prior.reservation,
                        view=view,
                    )
                    if (
                        verification is None
                        or verification != compensation.verification
                        or prior.dispatch is not None
                        or prior.last_usage is not None
                        or prior.terminal_state is not ReservationTerminalState.ACTIVE
                    ):
                        return False
                if isinstance(decoded.body, SettlementRecordedEventData):
                    data = decoded.body
                    if (
                        atomic_settlement is not None
                        and data.settlement != atomic_settlement
                    ):
                        return False
                    prior = prior_projected.reservation(data.settlement.reservation_id)
                    if prior is None:
                        return False
                    measurement_verification = self.verify_usage_measurement(
                        measurement_binding=data.settlement.measurement_binding,
                        cumulative_usage=data.settlement.cumulative_usage,
                        usage_receipt_ref=data.settlement.usage_receipt_ref,
                        responsibility_receipt_ref=(
                            data.settlement.responsibility_receipt_ref
                        ),
                        disposition=data.settlement.disposition,
                        reservation=prior.reservation,
                        dispatch=prior.dispatch,
                        view=view,
                    )
                    if (
                        measurement_verification is None
                        or measurement_verification
                        != data.settlement.measurement_verification
                    ):
                        return False
                    if data.child_evidence is None:
                        continue
                    verification = self.verify_child_closure(
                        evidence=data.child_evidence,
                        reservation=prior.reservation,
                        view=view,
                    )
                    if verification is None or verification != data.child_verification:
                        return False
        except (
            AssertionError,
            KeyError,
            TypeError,
            ValueError,
            RuntimeError,
        ):
            return False
        if scope is not None:
            scope.accepted_cursor = accepted_cursor
        return True


class BudgetGovernor:
    """Root-only B06 controller and B05 BudgetPort/ProgressBudgetPort adapter."""

    def __init__(
        self,
        *,
        reader: B06DomainReader | None,
        writer: B06FencedWriter | None,
        codec: B06EventCodec | None,
        projector: BudgetLedgerProjector | None,
        policy_resolver: BudgetPolicyResolver | None,
        production_verifier: B06DomainVerifier | None,
        clock: Callable[[], int] | None = None,
        authority_ref: str = B06_AUTHORITY_REF,
    ) -> None:
        self._reader = reader
        self._writer = writer
        self._codec = codec
        self._projector = projector
        self._policy_resolver = policy_resolver
        self._production_verifier = production_verifier
        self._clock = clock or (lambda: time.time_ns() // 1_000_000)
        self._authority_ref = authority_ref

    def _bind_provider_accounting_authority(
        self,
        *,
        kernel: object,
        authority: ProviderStepAccountingAuthority,
    ) -> None:
        """Bind the exact kernel-owned provider as the STEP accounting source."""

        self._require_composed()
        verifier = self._production_verifier
        reader = self._reader
        try:
            from .provider_runtime import _provider_executor_is_kernel_owned

            task_store = getattr(reader, "task_store", None)
            valid = bool(
                verifier is not None
                and getattr(kernel, "composition", None) is not None
                and kernel.composition.budget_governor is self
                and getattr(authority, "_production_kernel", None) is kernel
                and _provider_executor_is_kernel_owned(authority)
                and task_store is not None
                and getattr(authority, "data_root", None) == task_store.data_root
            )
        except (AttributeError, ImportError, TypeError, ValueError):
            valid = False
        if not valid or verifier is None:
            raise B06DormantError(
                "provider accounting authority lacks unique-kernel ownership"
            )
        existing = verifier._provider_accounting_verifier
        if existing is not None and existing is not authority:
            raise B06ConflictError("provider accounting authority is already bound")
        verifier._provider_accounting_verifier = authority

    def _ensure_provider_dispatch(
        self,
        *,
        execution_id: str,
        reservation_id: str,
        effect_receipt_ref: str,
        attempt_ref: str,
        allow_create: bool = True,
    ) -> BudgetDispatchRecord:
        """Record once, or verify the exact replayed pre-physical dispatch."""

        self._require_composed()
        verifier = self._production_verifier
        if verifier is None or verifier._provider_accounting_verifier is None:
            raise B06DormantError("provider STEP accounting is not composed")
        state = self.read_state(execution_id)
        snapshot = state.reservation(reservation_id)
        if (
            snapshot is None
            or snapshot.reservation.kind is not ReservationKind.STEP
            or snapshot.reservation.execution_id != execution_id
        ):
            raise B06ConflictError("provider dispatch lacks its STEP reservation")
        view = self._reader.read_lifecycle_view(execution_id)  # type: ignore[union-attr]
        if snapshot.dispatch is not None:
            verification = verifier.verify_dispatch_binding(
                effect_receipt_ref=effect_receipt_ref,
                reservation=snapshot.reservation,
                view=view,
            )
            if (
                verification is None
                or verification != snapshot.dispatch.binding_verification
                or verification.attempt_ref != attempt_ref
            ):
                raise B06CorruptionError(
                    "provider replayed dispatch conflicts with B06"
                )
            return snapshot.dispatch
        if not allow_create:
            raise B06CorruptionError(
                "physical provider Attempt predates its B06 dispatch receipt"
            )
        return self.record_dispatch(
            DispatchAccountingRequest(
                binding=binding_from_view(view),
                reservation_id=reservation_id,
                effect_authorization_receipt_ref=effect_receipt_ref,
                caller_idempotency_key=_stable_ref(
                    "provider-budget-dispatch", reservation_id, attempt_ref
                ),
            )
        )

    def verify_provider_dispatch_successor(
        self,
        *,
        prepared: PreparedStepSnapshot,
        attempt_ref: str,
        prior_head_sequence: int,
        prior_head_transaction_sha256: str,
        successor_head_sequence: int,
        successor_head_transaction_sha256: str,
        session_id: str,
        lease_id: str,
        lease_owner_ref: str,
    ) -> bool:
        """Attest that exactly one provider dispatch transaction advanced B04."""

        try:
            self._require_composed()
            reader = self._reader
            codec = self._codec
            if reader is None or codec is None:
                return False
            execution_id = prepared.activation.execution_id
            reservation_id = prepared.budget_grant.reservation_id
            view = reader.read_lifecycle_view(execution_id)
            session = view.current_session
            state = self.read_state(execution_id)
            snapshot = (
                state.reservation(reservation_id)
                if reservation_id is not None
                else None
            )
            if snapshot is None or snapshot.dispatch is None:
                return False
            dispatch = snapshot.dispatch
            verification = dispatch.binding_verification
            if (
                successor_head_sequence != prior_head_sequence + 1
                or view.head_sequence != successor_head_sequence
                or view.head_transaction_sha256
                != successor_head_transaction_sha256
                or view.generation != prepared.step.generation
                or view.task_execution.current_plan_revision_id
                != prepared.activation.plan_revision_id
                or session is None
                or session.session_id != session_id
                or session.lease_id != lease_id
                or session.lease_owner_ref != lease_owner_ref
                or session.lease_generation != prepared.step.generation
                or snapshot.reservation.reservation_sha256
                != prepared.budget_grant.reservation_sha256
                or verification.authorized_generation != view.generation
                or verification.step_id != prepared.step.step_id
                or verification.plan_item_id
                != prepared.activation.active_plan_item_id
                or verification.attempt_ref != attempt_ref
                or verification.effect_started_sequence > prior_head_sequence
            ):
                return False
            stream = reader.read_domain_events(execution_id, event_types=None)
            successor_records = tuple(
                item
                for item in stream.events
                if item.transaction_sequence == successor_head_sequence
            )
            if len(successor_records) != 1:
                return False
            record = successor_records[0]
            decoded = codec.decode_record(record)
            return bool(
                record.event_index == 0
                and record.event_type == DISPATCH_RECORDED_EVENT
                and record.transaction_sha256
                == successor_head_transaction_sha256
                and record.generation == prepared.step.generation
                and isinstance(decoded.body, DispatchRecordedEventData)
                and decoded.body.dispatch == dispatch
                and decoded.envelope.basis.previous_head_sequence
                == prior_head_sequence
                and decoded.envelope.basis.previous_head_transaction_sha256
                == prior_head_transaction_sha256
                and decoded.envelope.basis.execution_id == execution_id
                and decoded.envelope.basis.generation == prepared.step.generation
                and decoded.envelope.basis.session_id == session_id
                and decoded.envelope.basis.lease_id == lease_id
                and decoded.envelope.basis.lease_owner_ref == lease_owner_ref
            )
        except (
            AssertionError,
            AttributeError,
            KeyError,
            TypeError,
            ValueError,
            RuntimeError,
        ):
            return False

    def account_provider_step(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        verification: StepClosureVerification,
        predecessor_head_sequence: int,
        predecessor_head_transaction_sha256: str,
    ) -> ProviderStepAccountingCommit | ProviderStepAccountingCandidate:
        """Accept verified progress and usage into the fixed result candidate."""

        from .step_result_phase import active_result_candidate

        if (self._authority_ref == B06_AUTHORITY_REF
                and active_result_candidate(self, prepared.activation.execution_id) is None):
            raise B06DormantError("ordinary provider accounting requires its fixed result phase")

        result = self._account_provider_step(
            prepared=prepared, provider_cursor=provider_cursor, outcome=outcome,
            proposal=proposal, verification=verification,
            predecessor_head_sequence=predecessor_head_sequence,
            predecessor_head_transaction_sha256=predecessor_head_transaction_sha256,
        )
        from .step_result_phase import ProviderStepAccountingCandidate

        assert isinstance(result, (ProviderStepAccountingCommit, ProviderStepAccountingCandidate))
        return result

    def account_provider_terminal(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        predecessor_head_sequence: int,
        predecessor_head_transaction_sha256: str,
    ) -> BudgetSettlementRecord:
        """Settle controller-owned terminal facts without inventing a proposal."""

        result = self._account_provider_step(
            prepared=prepared, provider_cursor=provider_cursor,
            outcome=None, proposal=None, verification=None,
            predecessor_head_sequence=predecessor_head_sequence,
            predecessor_head_transaction_sha256=predecessor_head_transaction_sha256,
        )
        assert isinstance(result, BudgetSettlementRecord)
        return result

    def _account_provider_step(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        outcome: StepOutcome | None,
        proposal: ProgressProposal | None,
        verification: StepClosureVerification | None,
        predecessor_head_sequence: int,
        predecessor_head_transaction_sha256: str,
    ) -> ProviderStepAccountingCommit | ProviderStepAccountingCandidate | BudgetSettlementRecord:

        self._require_composed()
        domain_verifier = self._production_verifier
        authority = (
            domain_verifier._provider_accounting_verifier
            if domain_verifier is not None
            else None
        )
        reservation_id = prepared.budget_grant.reservation_id
        execution_id = prepared.activation.execution_id
        if authority is None or reservation_id is None:
            raise B06DormantError("provider STEP accounting is not composed")
        predecessor_view, _predecessor_fold, state = self._read_projection(execution_id)
        if (
            predecessor_view.head_sequence != predecessor_head_sequence
            or predecessor_view.head_transaction_sha256
            != predecessor_head_transaction_sha256
        ):
            raise B06ConflictError(
                "provider accounting predecessor is not the current B04 head"
            )
        snapshot = state.reservation(reservation_id)
        if (
            snapshot is None
            or snapshot.reservation.kind is not ReservationKind.STEP
            or snapshot.reservation.subject_ref
            != prepared.activation.active_plan_item_id
            or snapshot.reservation.reservation_sha256
            != prepared.budget_grant.reservation_sha256
        ):
            raise B06ConflictError("provider result lacks its frozen STEP reservation")
        if verification is None:
            evidence = authority.build_terminal_step_accounting_evidence(
                prepared=prepared, provider_cursor=provider_cursor,
                reservation=snapshot.reservation, dispatch=snapshot.dispatch,
            )
            verified_evidence_refs = ()
            unresolved_after = prepared.step.unresolved_item_refs
        else:
            assert outcome is not None and proposal is not None
            evidence = authority.build_step_accounting_evidence(
                prepared=prepared,
                provider_cursor=provider_cursor,
                outcome=outcome,
                proposal=proposal,
                verification=verification,
                reservation=snapshot.reservation,
                dispatch=snapshot.dispatch,
            )
            verified_evidence_refs = verification.verified_evidence_refs
            unresolved_after = verification.verified_unresolved_item_refs
        observation = evidence.observation
        if (
            observation.execution_id != execution_id
            or observation.generation != prepared.step.generation
            or observation.step_id != prepared.step.step_id
            or observation.plan_item_id != prepared.activation.active_plan_item_id
            or observation.attempt_ref != provider_cursor.attempt_id
            or observation.receipt_ref != (
                evidence.usage_receipt_ref if verification is None
                else provider_cursor.receipt_ref
            )
            or observation.verified_evidence_refs
            != verified_evidence_refs
            or observation.unresolved_after
            != unresolved_after
            or evidence.measurement_binding.reservation_id != reservation_id
            or evidence.measurement_binding.reservation_sha256
            != snapshot.reservation.reservation_sha256
        ):
            raise B06CorruptionError("provider accounting authority returned foreign facts")

        assessment = next(
            (
                item
                for item in state.progress_assessments
                if item.observation_id == observation.observation_id
            ),
            None,
        )
        # Terminal receipt accounting is not a new unit of work.  Its immutable
        # Attempt generation can predate the current settlement writer's lease.
        if assessment is None and (verification is not None or snapshot.dispatch is None):
            view = self._reader.read_lifecycle_view(execution_id)  # type: ignore[union-attr]
            assessment = self.record_progress_observation(
                ProgressObservationRequest(
                    binding=binding_from_view(view),
                    observation=observation,
                    caller_idempotency_key=observation.observation_id,
                )
            )
        elif assessment is not None:
            recorded = next(
                (
                    item
                    for item in state.progress_observations
                    if item.observation_id == observation.observation_id
                ),
                None,
            )
            if (
                recorded is None
                or assessment.observation_sha256 != canonical_sha256(observation)
                or canonical_sha256(recorded) != canonical_sha256(observation)
            ):
                raise B06CorruptionError(
                    "provider progress accounting replay conflicts"
                )

        assessment_ref = assessment.assessment_id if assessment is not None else None
        state = self.read_state(execution_id)
        snapshot = state.reservation(reservation_id)
        if snapshot is None:
            raise B06CorruptionError("provider STEP reservation disappeared")
        if snapshot.settlement is not None:
            settlement = snapshot.settlement
            if (
                settlement.disposition is not evidence.disposition
                or settlement.cumulative_usage != evidence.cumulative_usage
                or settlement.usage_receipt_ref != evidence.usage_receipt_ref
                or settlement.measurement_binding != evidence.measurement_binding
                or settlement.responsibility_receipt_ref
                != evidence.responsibility_receipt_ref
                or settlement.progress_assessment_ref != assessment_ref
            ):
                raise B06CorruptionError(
                    "provider STEP settlement replay conflicts"
                )
        else:
            view = self._reader.read_lifecycle_view(execution_id)  # type: ignore[union-attr]
            settlement = self.settle_reservation(
                SettlementRequest(
                    binding=binding_from_view(view),
                    reservation_id=reservation_id,
                    settlement_ref=_stable_ref(
                        "provider-step-settlement",
                        reservation_id,
                        provider_cursor.attempt_id,
                    ),
                    disposition=evidence.disposition,
                    cumulative_usage=evidence.cumulative_usage,
                    usage_receipt_ref=evidence.usage_receipt_ref,
                    measurement_binding=evidence.measurement_binding,
                    responsibility_receipt_ref=(
                        evidence.responsibility_receipt_ref
                    ),
                    progress_assessment_ref=assessment_ref,
                    caller_idempotency_key=_stable_ref(
                        "provider-step-accounting",
                        reservation_id,
                        provider_cursor.attempt_id,
                    ),
                )
            )
        if settlement.progress_assessment_ref != assessment_ref:
            raise B06CorruptionError("provider STEP settlement lost its progress fact")
        successor_view, _successor_fold, final_state = self._read_projection(
            execution_id
        )
        final_snapshot = final_state.reservation(reservation_id)
        recorded_observation = next(
            (
                item
                for item in final_state.progress_observations
                if assessment is not None
                and item.observation_id == assessment.observation_id
            ),
            None,
        )
        recorded_assessment = next(
            (
                item
                for item in final_state.progress_assessments
                if item.assessment_id == assessment_ref
            ),
            None,
        )
        if (
            final_snapshot is None
            or (verification is not None and final_snapshot.dispatch is None)
            or final_snapshot.last_usage is None
            or final_snapshot.settlement is None
            or (
                assessment is not None
                and (
                    recorded_observation is None
                    or recorded_assessment != assessment
                    or canonical_sha256(recorded_observation)
                    != assessment.observation_sha256
                )
            )
            or final_snapshot.reservation.reservation_sha256
            != prepared.budget_grant.reservation_sha256
            or (
                final_snapshot.dispatch is not None
                and final_snapshot.dispatch.binding_verification.attempt_ref
                != provider_cursor.attempt_id
            )
            or final_snapshot.last_usage
            != final_snapshot.settlement.cumulative_usage
            or final_snapshot.settlement.progress_assessment_ref
            != assessment_ref
            or final_snapshot.terminal_state
            is not final_snapshot.settlement.terminal_state
            or final_snapshot.unknown_dimensions
            != final_snapshot.settlement.cumulative_usage.unknown_dimensions()
        ):
            raise B06CorruptionError(
                "provider STEP accounting final projection is incomplete"
            )
        if verification is None:
            return final_snapshot.settlement
        assert assessment is not None
        dispatch = final_snapshot.dispatch
        assert dispatch is not None
        settlement = final_snapshot.settlement
        from .step_result_phase import active_result_candidate

        candidate = active_result_candidate(self, execution_id)
        if candidate is not None:
            return candidate.confirm_accounting(
                prepared=prepared, assessment=assessment, settlement=settlement,
            )
        values = {
            "schema_version": "1.0",
            "assessment": assessment,
            "reservation_id": reservation_id,
            "reservation_sha256": final_snapshot.reservation.reservation_sha256,
            "dispatch_ref": dispatch.dispatch_ref,
            "dispatch_sha256": dispatch.dispatch_sha256,
            "observation_ref": recorded_observation.observation_id,
            "observation_sha256": canonical_sha256(recorded_observation),
            "settlement_ref": settlement.settlement_ref,
            "settlement_sha256": settlement.settlement_sha256,
            "settlement_disposition": settlement.disposition,
            "terminal_state": final_snapshot.terminal_state,
            "unknown_dimensions": final_snapshot.unknown_dimensions,
            "responsibility_receipt_ref": settlement.responsibility_receipt_ref,
            "predecessor_head_sequence": predecessor_head_sequence,
            "predecessor_head_transaction_sha256": (
                predecessor_head_transaction_sha256
            ),
            "successor_head_sequence": successor_view.head_sequence,
            "successor_head_transaction_sha256": (
                successor_view.head_transaction_sha256
            ),
        }
        return create_with_digests(
            ProviderStepAccountingCommit, digest_fields=("commit_sha256",),
            **values,
        )

    def _bind_b08_authorities(
        self,
        *,
        composition_capability: object,
        child_closure_verifier: ChildClosureVerifier,
        unpublished_child_tranche_verifier: UnpublishedChildTrancheVerifier,
        dispatch_binding_verifier: DispatchBindingVerifier,
        usage_measurement_verifier: UsageMeasurementBindingVerifier,
    ) -> None:
        """Install the one production B08 extension under the lifecycle capability."""

        self._require_composed()
        verifier = self._production_verifier
        reader = self._reader
        if verifier is None or reader is None:
            raise B06DormantError("B06 production authority is unavailable")
        try:
            reader._validate_child_controller_composition_capability(
                composition_capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise B06DormantError(
                "B08 budget authorities lack the production lifecycle capability"
            ) from exc
        if not getattr(composition_capability, "_production", False):
            raise B06DormantError(
                "B08 budget authorities lack a production composition capability"
            )
        if verifier._b08_extension is not None:
            raise B06ConflictError("B08 budget authorities are already bound")
        task_store = getattr(reader, "task_store", None)
        extension = _B08BudgetAuthorityExtension(
            task_store=task_store,
            child_closure=child_closure_verifier,
            unpublished_child=unpublished_child_tranche_verifier,
            dispatch=dispatch_binding_verifier,
            usage=usage_measurement_verifier,
        )
        if not extension.ready(reader=reader):
            raise B06DormantError(
                "B08 budget authorities do not share the canonical production root"
            )
        verifier._b08_extension = extension

    def _rollback_b08_authorities(
        self,
        *,
        composition_capability: object,
        child_closure_verifier: ChildClosureVerifier,
        unpublished_child_tranche_verifier: UnpublishedChildTrancheVerifier,
        dispatch_binding_verifier: DispatchBindingVerifier,
        usage_measurement_verifier: UsageMeasurementBindingVerifier,
    ) -> None:
        """Remove the exact B08 extension during failed kernel activation."""

        self._require_composed()
        verifier = self._production_verifier
        reader = self._reader
        if verifier is None or reader is None:
            raise B06DormantError("B06 production authority is unavailable")
        try:
            reader._validate_child_controller_composition_capability(
                composition_capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise B06DormantError(
                "B08 rollback lacks the production lifecycle capability"
            ) from exc
        extension = verifier._b08_extension
        if (
            extension is None
            or extension.child_closure is not child_closure_verifier
            or extension.unpublished_child
            is not unpublished_child_tranche_verifier
            or extension.dispatch is not dispatch_binding_verifier
            or extension.usage is not usage_measurement_verifier
        ):
            raise B06ConflictError("B08 rollback authority is foreign")
        verifier._b08_extension = None

    def _retire_b08_authorities(
        self,
        *,
        kernel: object,
        retirement_capability: object,
        composition_capability: object,
        child_closure_verifier: ChildClosureVerifier,
        unpublished_child_tranche_verifier: UnpublishedChildTrancheVerifier,
        dispatch_binding_verifier: DispatchBindingVerifier,
        usage_measurement_verifier: UsageMeasurementBindingVerifier,
    ) -> None:
        """Withdraw the exact B08 extension during terminal kernel retirement."""

        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise B06DormantError("B08 retirement lacks kernel authority")
        validate(retirement_capability, component="child")
        self._require_composed()
        verifier = self._production_verifier
        reader = self._reader
        if (
            verifier is None
            or reader is None
            or getattr(getattr(kernel, "composition", None), "budget_governor", None)
            is not self
        ):
            raise B06DormantError("B08 retirement lacks its production owner")
        try:
            reader._validate_child_controller_composition_capability(
                composition_capability
            )
        except (AttributeError, RuntimeError, TypeError, ValueError) as exc:
            raise B06DormantError(
                "B08 retirement lacks the production lifecycle capability"
            ) from exc
        extension = verifier._b08_extension
        if (
            extension is None
            or extension.child_closure is not child_closure_verifier
            or extension.unpublished_child
            is not unpublished_child_tranche_verifier
            or extension.dispatch is not dispatch_binding_verifier
            or extension.usage is not usage_measurement_verifier
            or not extension.ready(reader=reader)
        ):
            raise B06ConflictError("B08 retirement authority is foreign")
        verifier._b08_extension = None

    def _require_composed(self) -> None:
        production_binding_ready = True
        if self._authority_ref == B06_AUTHORITY_REF:
            try:
                from .composition import _production_component_ready

                production_binding_ready = _production_component_ready(
                    self,
                    role="budget_governor",
                    reader=self._reader,
                )
            except (AttributeError, ImportError, TypeError, ValueError):
                production_binding_ready = False
        if (
            self._reader is None
            or self._writer is None
            or self._codec is None
            or self._projector is None
            or self._policy_resolver is None
            or self._production_verifier is None
            or not self._production_verifier.composed
            or self._production_verifier._authority_ref != self._authority_ref
            or (
                self._authority_ref == B06_AUTHORITY_REF
                and (
                    not self._production_verifier.production_composed
                    or not production_binding_ready
                )
            )
        ):
            raise B06DormantError(
                "B06 production writer/verifier composition is absent"
            )

    def _read_projection(
        self, execution_id: str
    ) -> tuple[LifecycleView, B06FoldState, BudgetLedgerState]:
        from .step_result_phase import active_result_candidate
        from .step_preparation_phase import active_preparation_candidate

        candidate = active_result_candidate(self, execution_id) or active_preparation_candidate(self, execution_id)
        if candidate is not None:
            return candidate.view, candidate.cursor.fold, candidate.cursor.state
        if self._reader is None or self._codec is None or self._projector is None:
            raise B06DormantError("B06 reader/codec/projector composition is absent")
        for _ in range(2):
            view = self._reader.read_lifecycle_view(execution_id)
            stream = self._reader.read_domain_events(execution_id, event_types=None)
            if (
                stream.head_sequence == view.head_sequence
                and stream.head_transaction_sha256 == view.head_transaction_sha256
                and stream.generation == view.generation
            ):
                fold, state = _read_budget_projection(
                    self._reader, self._codec, self._projector, stream
                )
                return view, fold, state
        raise B06ConflictError("B04 lifecycle/domain heads changed while reading B06")

    def _read_projection_cursor(
        self, execution_id: str
    ) -> tuple[LifecycleView, _BudgetProjectionCursor]:
        from .step_result_phase import active_result_candidate
        from .step_preparation_phase import active_preparation_candidate

        candidate = active_result_candidate(self, execution_id) or active_preparation_candidate(self, execution_id)
        if candidate is not None:
            return candidate.view, candidate.cursor
        if self._reader is None or self._codec is None or self._projector is None:
            raise B06DormantError("B06 reader/codec/projector composition is absent")
        for _ in range(2):
            view = self._reader.read_lifecycle_view(execution_id)
            stream = self._reader.read_domain_events(execution_id, event_types=None)
            if (
                stream.head_sequence == view.head_sequence
                and stream.head_transaction_sha256 == view.head_transaction_sha256
                and stream.generation == view.generation
            ):
                cursor = _read_budget_projection(
                    self._reader,
                    self._codec,
                    self._projector,
                    stream,
                    _include_cursor=True,
                )
                if type(cursor) is not _BudgetProjectionCursor:
                    raise B06CorruptionError("B06 current-state cursor is unavailable")
                return view, cursor
        raise B06ConflictError("B04 lifecycle/domain heads changed while reading B06")

    def _snapshot(
        self, execution_id: str
    ) -> tuple[
        LifecycleView, B06FoldState, BudgetLedgerState, B06EventBasis, LeaseFence
    ]:
        view, fold, state = self._read_projection(execution_id)
        basis, fence = _basis_and_fence(view)
        return view, fold, state, basis, fence

    def read_state(self, execution_id: str) -> BudgetLedgerState:
        return self._read_projection(execution_id)[2]

    @staticmethod
    def _assert_binding(binding: BudgetMutationBinding, view: LifecycleView) -> None:
        current = binding_from_view(view)
        if binding != current:
            raise B06ConflictError(
                "B06 request does not bind the exact current B04 head"
            )

    @staticmethod
    def _command_id(*, operation: str, execution_id: str, idempotency_key: str) -> str:
        return _stable_ref("b06-command", operation, execution_id, idempotency_key)

    def _commit(
        self,
        *,
        execution_id: str,
        operation: str,
        idempotency_key: str,
        request_payload: WorkbenchV2Contract | dict[str, JsonValue],
        build: Callable[
            [LifecycleView, BudgetLedgerState],
            tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...],
        ],
    ) -> tuple[WorkbenchV2Contract, ...]:
        self._require_composed()
        assert self._codec is not None
        assert self._writer is not None
        assert self._production_verifier is not None
        command_id = self._command_id(
            operation=operation,
            execution_id=execution_id,
            idempotency_key=idempotency_key,
        )
        payload_sha256 = canonical_sha256(request_payload)
        view, cursor = self._read_projection_cursor(execution_id)
        fold = cursor.fold
        state = cursor.state
        basis, fence = _basis_and_fence(view)
        replay = self._codec.replay_bodies(
            fold,
            command_id=command_id,
            command_payload_sha256=payload_sha256,
        )
        if replay is not None:
            return replay
        assert self._policy_resolver is not None
        trusted_policy = self._policy_resolver.resolve_policy(
            execution_id=view.execution_id,
            main_agent_owner_sha256=canonical_sha256(
                view.main_agent.identity.as_ref()
            ),
        )
        if trusted_policy is None:
            raise B06ConflictError("B06 frozen policy cannot be resolved")
        with _main_session_fenced_verification_scope():
            with self._production_verifier._record_verification_scope(
                view,
                fold,
                state,
                trusted_policy,
                cursor,
            ) as scope:
                events: tuple[
                    tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...
                ] = build(view, state)
        if not events:
            raise B06CorruptionError("B06 controller built an empty mutation")
        facts: list[DomainMutationFact] = []
        chain = fold
        for event_type, body, artifact_refs in events:
            fact = self._codec.make_fact(
                event_type=event_type,
                body=body,
                command_id=command_id,
                command_payload_sha256=payload_sha256,
                basis=basis,
                previous_state=chain,
                artifact_refs=artifact_refs,
            )
            facts.append(fact)
            chain = self._codec.advance_chain(chain, fact)
        now = self._now()
        proposal = PerTaskMutationProposal(
            authority_ref=self._authority_ref,
            operation=operation,
            facts=tuple(facts),
            occurred_at_unix_ms=now,
        )
        scope.freeze(proposal)
        from .step_result_phase import active_result_candidate
        from .step_preparation_phase import active_preparation_candidate

        candidate = active_result_candidate(self, execution_id) or active_preparation_candidate(self, execution_id)
        if candidate is not None:
            candidate.accept_budget_operation(proposal, scope)
            return tuple(body for _event_type, body, _artifact_refs in events)
        try:
            with self._production_verifier._replay_verification_scope(scope):
                committed_view = self._writer.apply_fenced_domain_mutation(
                    execution_id,
                    expected_head_transaction_sha256=view.head_transaction_sha256,
                    lease_fence=fence,
                    lease_owner_ref=basis.lease_owner_ref,
                    command_id=command_id,
                    proposal=proposal,
                    observed_wall_clock_unix_ms=now,
                )
            if (
                committed_view.execution_id != execution_id
                or committed_view.head_sequence != view.head_sequence + 1
                or committed_view.head_transaction_sha256
                == view.head_transaction_sha256
                or committed_view.generation != view.generation
            ):
                raise B06CorruptionError(
                    "B06 writer returned an invalid committed lifecycle view"
                )
        except LifecycleAuthorizationError as exc:
            if exc.args == ("per-task mutation verifier rejected proposal",):
                raise B06CorruptionError(
                    "B06 production verifier rejected controller facts"
                ) from exc
            raise B06DormantError(
                "B04 has no active B06 production verifier composition"
            ) from exc
        except LifecycleConflictError as exc:
            replay = self._replay_after_uncertain_commit(
                execution_id=execution_id,
                command_id=command_id,
                payload_sha256=payload_sha256,
            )
            if replay is not None:
                return replay
            raise B06ConflictError("B06 fenced mutation lost a B04 race") from exc
        except Exception:
            replay = self._replay_after_uncertain_commit(
                execution_id=execution_id,
                command_id=command_id,
                payload_sha256=payload_sha256,
            )
            if replay is not None:
                return replay
            raise
        # The fenced writer's normal return is the durable commit boundary.  The
        # bodies were already chain- and semantics-verified in this exact scope;
        # rereading the ledger here would turn every known success into crash
        # recovery and replay the just-accepted history.
        return tuple(body for _event_type, body, _artifact_refs in events)

    def _replay_after_uncertain_commit(
        self, *, execution_id: str, command_id: str, payload_sha256: str
    ) -> tuple[WorkbenchV2Contract, ...] | None:
        if self._codec is None:
            return None
        try:
            _, fold, _, _, _ = self._snapshot(execution_id)
        except B06Error:
            return None
        return self._codec.replay_bodies(
            fold,
            command_id=command_id,
            command_payload_sha256=payload_sha256,
        )

    def _now(self) -> int:
        value = self._clock()
        if type(value) is not int or value < 0:
            raise ValueError("B06 trusted clock must return a non-negative integer")
        return value

    def initialize_root(self, execution_id: str) -> BudgetEnvelope:
        self._require_composed()
        _, _, existing, _, _ = self._snapshot(execution_id)
        if existing.envelope is not None:
            return existing.envelope

        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            if state.envelope is not None:
                raise B06ConflictError("root budget envelope already exists")
            assert self._policy_resolver is not None
            owner_sha256 = canonical_sha256(view.main_agent.identity.as_ref())
            policy = self._policy_resolver.resolve_policy(
                execution_id=view.execution_id,
                main_agent_owner_sha256=owner_sha256,
            )
            if policy is None:
                raise B06DormantError("root budget policy snapshot is unavailable")
            root_id = _stable_ref("b06-root", execution_id, owner_sha256)
            now = self._now()
            envelope_values = {
                "schema_version": B06_SCHEMA_VERSION,
                "root_budget_id": root_id,
                "execution_id": execution_id,
                "main_agent_owner_sha256": owner_sha256,
                "policy": policy,
                "created_at_unix_ms": now,
                "created_by_controller": True,
            }
            hard_sha256 = canonical_sha256(
                {
                    "root_budget_id": root_id,
                    "execution_id": execution_id,
                    "main_agent_owner_sha256": owner_sha256,
                    "policy_sha256": policy.policy_sha256,
                    "hard_limits": policy.hard_limits.model_dump(mode="json"),
                }
            )
            envelope = BudgetEnvelope(
                **envelope_values,
                hard_envelope_sha256=hard_sha256,
            )
            grant_values = {
                "grant_id": _stable_ref("b06-initial-grant", root_id),
                "granted_tranche": policy.initial_soft_tranche,
                "root_remaining_after": _remaining_known(policy.hard_limits),
                "governor_sequence": state.aggregate_revision + 1,
                "settings_revision": policy.settings_revision,
                "committed_at_unix_ms": now,
            }
            grant = create_with_digests(
                RootGrantRecord, digest_fields=("grant_sha256",),
                **grant_values,
            )
            return (
                (
                    ROOT_OPENED_EVENT,
                    RootOpenedEventData(envelope=envelope, initial_grant=grant),
                    (),
                ),
            )

        bodies = self._commit(
            execution_id=execution_id,
            operation="budget.initialize",
            idempotency_key="root-envelope",
            request_payload={"execution_id": execution_id},
            build=build,
        )
        roots = tuple(item for item in bodies if isinstance(item, RootOpenedEventData))
        if len(roots) != 1:
            raise B06CorruptionError("root initialization replay is ambiguous")
        return roots[0].envelope

    def record_progress_observation(
        self, request: ProgressObservationRequest
    ) -> ProgressAssessment:
        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            if state.envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            matches = tuple(
                item
                for item in state.progress_observations
                if item.observation_id == request.observation.observation_id
            )
            if matches:
                raise B06ConflictError("progress observation stable key already exists")
            verifier = self._production_verifier
            if verifier is None or not verifier.has_progress_binding_verifier:
                raise B06DormantError(
                    "B05/B07/B09 progress fact binding verifier is not composed"
                )
            binding_verification = verifier.verify_progress_observation(
                observation=request.observation,
                view=view,
            )
            if binding_verification is None:
                raise B06ConflictError(
                    "progress observation lacks durable Step/receipt/artifact lineage"
                )
            if (
                binding_verification.main_agent_owner_sha256
                != canonical_sha256(view.main_agent.identity.as_ref())
                or binding_verification.plan_revision_id
                != view.task_execution.current_plan_revision_id
            ):
                raise B06ConflictError(
                    "progress observation belongs to another Main/plan"
                )
            evaluator = ProgressEvaluator()
            assessment = evaluator.assess(
                request.observation,
                history=state.progress_observations,
            )
            observation_body = ProgressObservationRecorded(
                observation=request.observation,
                observation_sha256=canonical_sha256(request.observation),
                binding_verification=binding_verification,
            )
            assessment_body = ProgressAssessmentRecorded(
                assessment=assessment,
                assessment_sha256=canonical_sha256(assessment),
            )
            artifacts = request.observation.verified_evidence_refs
            return (
                (PROGRESS_OBSERVATION_EVENT, observation_body, artifacts),
                (PROGRESS_ASSESSMENT_EVENT, assessment_body, artifacts),
            )

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.progress",
            idempotency_key=request.observation.observation_id,
            request_payload=request,
            build=build,
        )
        assessments = tuple(
            item.assessment
            for item in bodies
            if isinstance(item, ProgressAssessmentRecorded)
        )
        if len(assessments) != 1:
            raise B06CorruptionError("progress recording replay is ambiguous")
        return assessments[0]

    def assessment_for_step(
        self, execution_id: str, step_id: str
    ) -> ProgressAssessment | None:
        assessments = self.read_state(execution_id).progress_assessments
        return next(
            (item for item in reversed(assessments) if item.step_id == step_id),
            None,
        )

    def assessments_for_execution(
        self, execution_id: str
    ) -> tuple[ProgressAssessment, ...]:
        return self.read_state(execution_id).progress_assessments

    def grant_step(self, request: StepBudgetRequest) -> StepBudgetGrant:
        request_sha256 = canonical_sha256(request)
        existing = self.durable_step_grant(
            execution_id=request.execution_id,
            generation=request.generation,
            plan_revision_id=request.plan_revision_id,
            active_plan_item_id=request.active_plan_item_id,
            projection_prepared_ref=(
                request.projection_prepared_authority.projection_prepared_ref
            ),
        )
        if existing is not None:
            if existing.request_sha256 != request_sha256:
                raise B06ConflictError("logical Step grant replay payload conflicts")
            return existing
        logical_key, decision_ref, deterministic_reservation_id = (
            _step_grant_identity(
                execution_id=request.execution_id,
                generation=request.generation,
                plan_revision_id=request.plan_revision_id,
                active_plan_item_id=request.active_plan_item_id,
                projection_prepared_ref=(
                    request.projection_prepared_authority.projection_prepared_ref
                ),
            )
        )

        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            binding = BudgetMutationBinding(
                execution_id=request.execution_id,
                generation=request.generation,
                b04_head_sequence=request.b04_head_sequence,
                b04_head_transaction_sha256=request.b04_head_transaction_sha256,
                lease_id=request.lease_id,
            )
            self._assert_binding(binding, view)
            if request.effective_input_limit_tokens <= 0:
                raise B06ConflictError("Step effective context limit must be positive")
            if view.task_execution.current_plan_revision_id != request.plan_revision_id:
                raise B06ConflictError("Step request does not target the current plan")
            verifier = self._production_verifier
            if verifier is None or not verifier.has_accepted_step_binding_verifier:
                raise B06DormantError(
                    "B03/B05 production Step projection verifier is not composed"
                )
            binding_verification = verifier.verify_step_binding(
                request=request, view=view
            )
            if binding_verification is None:
                raise B06ConflictError("Step projection/item binding was not verified")
            envelope = state.envelope
            if envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            if (
                binding_verification.route_settings_revision is None
                or binding_verification.route_settings_revision
                != envelope.policy.settings_revision
                or binding_verification.route_admission_task_settings_sha256 is None
                or binding_verification.route_admission_task_settings_sha256
                != envelope.policy.admission_task_settings_sha256
            ):
                raise B06ConflictError(
                    "frozen Step route and B06 policy Task settings authority differs"
                )
            if any(
                item.logical_step_key == logical_key for item in state.step_decisions
            ):
                raise B06ConflictError("logical Step already has a budget decision")
            if any(
                snapshot.reservation.kind is ReservationKind.STEP
                and snapshot.terminal_state is ReservationTerminalState.ACTIVE
                for snapshot in state.reservations
            ):
                raise B06ConflictError(
                    "an earlier Step reservation must be recovered or settled "
                    "before another grant"
                )
            known_remaining = _known_remaining_limits(state.root_remaining)
            maximum = 0
            if state.mode is BudgetMode.ACTIVE and known_remaining is not None:
                maximum = _step_input_capacity(
                    effective_input_tokens=request.effective_input_limit_tokens,
                    template=envelope.policy.maximum_step_attempt_reservation,
                    soft=state.soft_remaining,
                    root=known_remaining,
                )
            granted_tokens = maximum if maximum > 0 else 0
            if state.mode is BudgetMode.FUSED:
                decision_kind = BudgetDecision.EMERGENCY_FUSED
            elif granted_tokens == 0:
                decision_kind = BudgetDecision.REFUSED
            elif granted_tokens == request.effective_input_limit_tokens:
                decision_kind = BudgetDecision.APPROVED
            else:
                decision_kind = BudgetDecision.REDUCED
            now = self._now()
            reservation: BudgetReservation | None = None
            root_after = state.root_remaining
            reservation_id: str | None = None
            if decision_kind in {BudgetDecision.APPROVED, BudgetDecision.REDUCED}:
                reserved = framework_only_step_reservation(
                    envelope.policy.maximum_step_attempt_reservation,
                )
                reservation_id = deterministic_reservation_id
                owner = AgentExecutionOwner(
                    task_execution_id=view.execution_id,
                    identity=view.main_agent.identity,
                )
                reservation_values = {
                    "reservation_id": reservation_id,
                    "stable_key": logical_key,
                    "kind": ReservationKind.STEP,
                    "execution_id": view.execution_id,
                    "reserved_by": owner,
                    "consumer": owner,
                    "generation": view.generation,
                    "subject_ref": request.active_plan_item_id,
                    "assignment_id": None,
                    "parent_reservation_id": None,
                    "reserved": reserved,
                    "request_sha256": request_sha256,
                    "closure_authorized": state.mode is BudgetMode.CLOSURE_ONLY,
                    "created_at_unix_ms": now,
                    "created_by_controller": True,
                }
                reservation = create_with_digests(
                    BudgetReservation, digest_fields=("reservation_sha256",),
                    **reservation_values,
                )
                assert known_remaining is not None
                root_after = _remaining_known(_subtract(known_remaining, reserved))
            decision_values = {
                "decision_ref": decision_ref,
                "logical_step_key": logical_key,
                "request": request,
                "request_sha256": request_sha256,
                "idempotency_key": logical_key,
                "binding_verification": binding_verification,
                "decision": decision_kind,
                "granted_input_tokens": granted_tokens,
                "reservation_id": reservation_id,
                "root_remaining_after": root_after,
                "governor_sequence": state.aggregate_revision + 1,
                "settings_revision": envelope.policy.settings_revision,
                "committed_at_unix_ms": now,
            }
            decision = create_with_digests(
                StepGrantDecisionRecord, digest_fields=("decision_sha256",),
                **decision_values,
            )
            return (
                (
                    STEP_GRANT_EVENT,
                    StepGrantEventData(decision=decision, reservation=reservation),
                    (),
                ),
            )

        bodies = self._commit(
            execution_id=request.execution_id,
            operation="budget.step-grant",
            idempotency_key=logical_key,
            request_payload=request,
            build=build,
        )
        decisions = tuple(
            item for item in bodies if isinstance(item, StepGrantEventData)
        )
        if len(decisions) != 1:
            raise B06CorruptionError("Step grant replay is ambiguous")
        return self._narrow_step_grant(
            decisions[0].decision,
            decisions[0].reservation,
        )

    def durable_step_grant(
        self,
        *,
        execution_id: str,
        generation: int,
        plan_revision_id: str,
        active_plan_item_id: str,
        projection_prepared_ref: str | None = None,
    ) -> StepBudgetGrant | None:
        state = self.read_state(execution_id)
        matches = tuple(
            item
            for item in state.step_decisions
            if item.request.execution_id == execution_id
            and item.request.generation == generation
            and item.request.plan_revision_id == plan_revision_id
            and item.request.active_plan_item_id == active_plan_item_id
            and (
                projection_prepared_ref is None
                or item.request.projection_prepared_authority.projection_prepared_ref
                == projection_prepared_ref
            )
        )
        if not matches:
            return None
        if len(matches) != 1:
            raise B06CorruptionError(
                "logical Step has multiple durable budget decisions"
            )
        decision = matches[0]
        reservation = None
        if decision.reservation_id is not None:
            snapshot = state.reservation(decision.reservation_id)
            if snapshot is None:
                raise B06CorruptionError("durable Step grant lost its reservation")
            reservation = snapshot.reservation
        return self._narrow_step_grant(decision, reservation)

    def incomplete_step_grant(
        self,
        *,
        execution_id: str,
        generation: int,
        plan_revision_id: str,
        active_plan_item_id: str,
        projection_prepared_ref: str | None = None,
    ) -> IncompleteStepGrantSnapshot | None:
        grant = self.durable_step_grant(
            execution_id=execution_id,
            generation=generation,
            plan_revision_id=plan_revision_id,
            active_plan_item_id=active_plan_item_id,
            projection_prepared_ref=projection_prepared_ref,
        )
        if grant is None or grant.reservation_id is None:
            return None
        state = self.read_state(execution_id)
        decisions = tuple(
            item
            for item in state.step_decisions
            if item.decision_ref == grant.grant_id
        )
        if len(decisions) != 1:
            raise B06CorruptionError(
                "durable Step grant lost its exact decision binding"
            )
        decision = decisions[0]
        snapshot = state.reservation(grant.reservation_id)
        if snapshot is None:
            raise B06CorruptionError("durable Step grant lost its recovery state")
        settlement = snapshot.settlement
        if snapshot.terminal_state is ReservationTerminalState.ACTIVE:
            state_value = (
                IncompleteStepGrantState.UNKNOWN_LIABILITY
                if snapshot.dispatch is not None or snapshot.last_usage is not None
                else IncompleteStepGrantState.ACTIVE
            )
        elif snapshot.terminal_state is ReservationTerminalState.SETTLED:
            state_value = IncompleteStepGrantState.SETTLED
        else:
            state_value = IncompleteStepGrantState.UNKNOWN_LIABILITY
        return IncompleteStepGrantSnapshot(
            grant=grant,
            state=state_value,
            route_settings_revision=(
                decision.binding_verification.route_settings_revision
            ),
            route_admission_task_settings_sha256=(
                decision.binding_verification.route_admission_task_settings_sha256
            ),
            settlement_ref=(settlement.settlement_ref if settlement else None),
            settlement_sha256=(settlement.settlement_sha256 if settlement else None),
        )

    def settle_unprepared_step_grant(
        self,
        request: UnpreparedStepGrantSettlementRequest,
    ) -> UnpreparedStepGrantSettlement:
        self._require_composed()
        view, _fold, state = self._read_projection(request.execution_id)
        session = view.current_session
        decisions = tuple(
            item
            for item in state.step_decisions
            if item.decision_ref == request.grant.grant_id
        )
        if len(decisions) != 1:
            raise B06ConflictError(
                "unprepared Step recovery grant is not uniquely durable"
            )
        decision = decisions[0]
        reservation_id = request.grant.reservation_id
        if reservation_id is None:
            raise B06ConflictError("unprepared Step recovery grant was refused")
        snapshot = state.reservation(reservation_id)
        if (
            snapshot is None
            or snapshot.reservation.reservation_sha256
            != request.grant.reservation_sha256
            or self._narrow_step_grant(decision, snapshot.reservation) != request.grant
        ):
            raise B06ConflictError(
                "unprepared Step recovery conflicts with durable grant/effect facts"
            )
        prior_settlement = snapshot.settlement
        if snapshot.terminal_state is not ReservationTerminalState.ACTIVE:
            if (
                snapshot.terminal_state is not ReservationTerminalState.SETTLED
                or prior_settlement is None
                or prior_settlement.settlement_ref != request.settlement_ref
                or prior_settlement.disposition
                is not SettlementDisposition.CANCELLED_NOT_EXECUTED
                or not _is_unprepared_step_recovery_binding(
                    prior_settlement.measurement_binding
                )
                or snapshot.last_usage != prior_settlement.cumulative_usage
            ):
                raise B06ConflictError(
                    "unprepared Step grant already has another terminal disposition"
                )
            return UnpreparedStepGrantSettlement(
                grant_id=request.grant.grant_id,
                reservation_id=reservation_id,
                settlement_ref=prior_settlement.settlement_ref,
                settlement_sha256=prior_settlement.settlement_sha256,
                cumulative_usage_sha256=canonical_sha256(
                    prior_settlement.cumulative_usage
                ),
            )
        if (
            request.generation != view.generation
            or request.b04_head_sequence != view.head_sequence
            or request.b04_head_transaction_sha256 != view.head_transaction_sha256
            or session is None
            or request.session_id != session.session_id
            or request.lease_id != session.lease_id
        ):
            raise B06ConflictError(
                "unprepared Step recovery lacks the current B04 session fence"
            )
        if snapshot.dispatch is not None or snapshot.last_usage is not None:
            raise B06ConflictError(
                "unprepared Step recovery conflicts with durable effect/usage facts"
            )
        measurement = _unprepared_step_recovery_measurement_binding(
            reservation=snapshot.reservation,
            authority=request.grant.projection_prepared_authority,
            generation=view.generation,
            measured_at_unix_ms=self._now(),
        )
        settlement = self.settle_reservation(
            SettlementRequest(
                binding=BudgetMutationBinding(
                    execution_id=view.execution_id,
                    generation=view.generation,
                    b04_head_sequence=view.head_sequence,
                    b04_head_transaction_sha256=(view.head_transaction_sha256),
                    lease_id=session.lease_id,
                ),
                reservation_id=reservation_id,
                settlement_ref=request.settlement_ref,
                disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
                cumulative_usage=measurement.cumulative_usage,
                usage_receipt_ref=(measurement.provenance[0].source_receipt_ref),
                measurement_binding=measurement,
                caller_idempotency_key=request.settlement_ref,
            )
        )
        return UnpreparedStepGrantSettlement(
            grant_id=request.grant.grant_id,
            reservation_id=reservation_id,
            settlement_ref=settlement.settlement_ref,
            settlement_sha256=settlement.settlement_sha256,
            cumulative_usage_sha256=canonical_sha256(settlement.cumulative_usage),
        )

    @staticmethod
    def _narrow_step_grant(
        decision: StepGrantDecisionRecord,
        reservation: BudgetReservation | None,
    ) -> StepBudgetGrant:
        request = decision.request
        predecessor = StepBudgetPredecessorFence(
            execution_id=request.execution_id,
            generation=request.generation,
            b04_head_sequence=request.b04_head_sequence,
            b04_head_transaction_sha256=request.b04_head_transaction_sha256,
            session_id=request.session_id,
            lease_id=request.lease_id,
            lease_deadline_unix_ms=request.lease_deadline_unix_ms,
            plan_revision_id=request.plan_revision_id,
            plan_sha256=request.plan_sha256,
            active_plan_item_id=request.active_plan_item_id,
        )
        values = {
            "schema_version": "1.0",
            "grant_id": decision.decision_ref,
            "request_sha256": decision.request_sha256,
            "request_predecessor": predecessor,
            "projection_prepared_authority": (request.projection_prepared_authority),
            "final_projection_ref": request.final_projection_ref,
            "final_projection_sha256": request.final_projection_sha256,
            "exact_serialized_bytes_sha256": (request.exact_serialized_bytes_sha256),
            "exact_serialized_size_bytes": request.exact_serialized_size_bytes,
            "effective_input_limit_tokens": request.effective_input_limit_tokens,
            "granted_input_tokens": decision.granted_input_tokens,
            "decision": decision.decision,
            "reservation_id": decision.reservation_id,
            "reservation_sha256": (
                reservation.reservation_sha256 if reservation is not None else None
            ),
            "reservation_limits": (
                framework_only_step_reservation_limits(reservation.reserved)
                if reservation is not None
                else None
            ),
            "governor_sequence": decision.governor_sequence,
            "settings_revision": decision.settings_revision,
            "root_remaining_sha256": canonical_sha256(decision.root_remaining_after),
            "decision_sha256": decision.decision_sha256,
        }
        return StepBudgetGrant._from_request(
            request,
            **values,
        )

    def bind_step_settlement(
        self,
        *,
        execution_id: str,
        step_id: str,
        plan_item_id: str,
        reservation_id: str,
        progress_assessment_ref: str,
        progress_assessment_sha256: str,
    ) -> StepBudgetSettlementBinding:
        state = self.read_state(execution_id)
        assessment = next(
            (
                item
                for item in state.progress_assessments
                if item.assessment_id == progress_assessment_ref
            ),
            None,
        )
        snapshot = state.reservation(reservation_id)
        if (
            assessment is None
            or assessment.assessment_sha256 != progress_assessment_sha256
            or assessment.step_id != step_id
            or assessment.plan_item_id != plan_item_id
            or snapshot is None
            or snapshot.reservation.kind is not ReservationKind.STEP
            or snapshot.reservation.subject_ref != plan_item_id
            or snapshot.terminal_state is not ReservationTerminalState.SETTLED
            or snapshot.settlement is None
            or snapshot.settlement.progress_assessment_ref != progress_assessment_ref
        ):
            raise B06ConflictError(
                "Step continuation requires one exact settled reservation/assessment"
            )
        values = {
            "schema_version": "1.0",
            "authority_ref": self._authority_ref,
            "execution_id": execution_id,
            "step_id": step_id,
            "plan_item_id": plan_item_id,
            "reservation_id": reservation_id,
            "reservation_sha256": snapshot.reservation.reservation_sha256,
            "progress_assessment_ref": assessment.assessment_id,
            "progress_assessment_sha256": assessment.assessment_sha256,
            "settlement_ref": snapshot.settlement.settlement_ref,
            "settlement_sha256": snapshot.settlement.settlement_sha256,
        }
        return create_with_digests(
            StepBudgetSettlementBinding, digest_fields=("binding_sha256",),
            **values,
        )

    def review_continuation(
        self, request: ContinuationBudgetRequest
    ) -> ProgressBudgetDecision:
        continuation = request.continuation
        request_sha256 = canonical_sha256(request)
        continuation_sha256 = canonical_sha256(continuation)

        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            envelope = state.envelope
            if envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            expected_owner = AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            binding = BudgetMutationBinding(
                execution_id=request.execution_id,
                generation=request.generation,
                b04_head_sequence=request.b04_head_sequence,
                b04_head_transaction_sha256=request.b04_head_transaction_sha256,
                lease_id=request.lease_id,
            )
            self._assert_binding(binding, view)
            session = view.current_session
            if (
                request.execution_id != view.execution_id
                or session is None
                or request.session_id != session.session_id
                or request.lease_id != session.lease_id
                or continuation.task_execution_id != view.execution_id
                or continuation.generation != view.generation
                or continuation.proposed_by != expected_owner
                or request.predecessor_plan_revision_id
                != view.task_execution.current_plan_revision_id
                or continuation.plan_revision_id != request.predecessor_plan_revision_id
            ):
                raise B06ConflictError(
                    "continuation does not bind current Main/generation/plan"
                )
            verifier = self._production_verifier
            if verifier is None or not verifier.has_continuation_binding_verifier:
                raise B06DormantError(
                    "B05 continuation review binding verifier is not composed"
                )
            binding_verification = verifier.verify_continuation_binding(
                request=request,
                view=view,
            )
            if binding_verification is None:
                raise B06ConflictError(
                    "open Step/predecessor continuation binding was not verified"
                )
            if state.mode is BudgetMode.CLOSURE_ONLY:
                raise B06ConflictError(
                    "bounded closure cannot be renewed by another continuation"
                )
            if any(
                item.continuation.proposal_id == continuation.proposal_id
                or item.continuation_sha256 == continuation_sha256
                for item in state.continuation_decisions
            ):
                raise B06ConflictError("continuation proposal was already decided")
            assessment = next(
                (
                    item
                    for item in state.progress_assessments
                    if item.assessment_id == request.settlement.progress_assessment_ref
                ),
                None,
            )
            consumed_assessments = {
                item.progress_assessment_ref for item in state.continuation_decisions
            }
            settlement_snapshot = state.reservation(request.settlement.reservation_id)
            if (
                assessment is None
                or assessment.assessment_id in consumed_assessments
                or assessment.assessment_sha256
                != request.settlement.progress_assessment_sha256
                or assessment.generation != continuation.generation
                or assessment.step_id != request.step_id
                or assessment.plan_item_id != request.plan_item_id
                or _artifact_digests(assessment.verified_evidence_refs)
                != _artifact_digests(continuation.new_evidence)
                or (
                    continuation.completed_plan_item_ids
                    and continuation.completed_plan_item_ids
                    != (assessment.plan_item_id,)
                )
                or settlement_snapshot is None
                or settlement_snapshot.reservation.kind is not ReservationKind.STEP
                or settlement_snapshot.reservation.subject_ref != request.plan_item_id
                or settlement_snapshot.reservation.reservation_sha256
                != request.settlement.reservation_sha256
                or settlement_snapshot.terminal_state
                is not ReservationTerminalState.SETTLED
                or settlement_snapshot.settlement is None
                or settlement_snapshot.settlement.settlement_ref
                != request.settlement.settlement_ref
                or settlement_snapshot.settlement.settlement_sha256
                != request.settlement.settlement_sha256
                or settlement_snapshot.settlement.progress_assessment_ref
                != assessment.assessment_id
            ):
                raise B06ConflictError(
                    "continuation lacks its exact unconsumed settled Step assessment"
                )
            requested = _budget_vector_to_limits(continuation.requested_tranche)
            known_remaining = _known_remaining_limits(state.root_remaining)
            grant = (
                BudgetLimitVector.zero()
                if known_remaining is None
                else _minimum(
                    requested,
                    envelope.policy.maximum_continuation_tranche,
                    known_remaining,
                )
            )
            closure = (
                BudgetLimitVector.zero()
                if known_remaining is None
                else _minimum(envelope.policy.closure_tranche, known_remaining)
            )
            eligible = BudgetLedgerProjector._continuation_has_value(
                assessment,
                envelope.policy.minimum_marginal_value_bps,
                child_allocations=continuation.child_allocations,
            )
            child_allocation_authorized = bool(
                continuation.child_allocations
            ) and not BudgetLedgerProjector._continuation_has_fatal_failure(
                assessment
            )
            append_fuse = False
            closure_step_id = assessment.step_id
            decision_kind: BudgetDecision | Literal["retained"]
            if state.mode is BudgetMode.FUSED:
                decision_kind = BudgetDecision.EMERGENCY_FUSED
                grant = BudgetLimitVector.zero()
                closure = BudgetLimitVector.zero()
                soft_after = state.soft_remaining
                reason = "root emergency fuse is already active"
            elif BudgetLedgerProjector._continuation_can_retain(
                assessment=assessment,
                requested=continuation.requested_tranche,
                mode=state.mode,
                policy=envelope.policy,
                soft=state.soft_remaining,
                root=known_remaining,
            ):
                decision_kind = "retained"
                grant = BudgetLimitVector.zero()
                closure = BudgetLimitVector.zero()
                soft_after = state.soft_remaining
                reason = (
                    "existing soft tranche remains usable without an incremental grant; "
                    "a fresh exact Step grant is still required"
                )
            elif (eligible or child_allocation_authorized) and not grant.is_zero():
                decision_kind = (
                    BudgetDecision.APPROVED
                    if grant == requested
                    else BudgetDecision.REDUCED
                )
                closure = BudgetLimitVector.zero()
                soft_after = _add(state.soft_remaining, grant)
                reason = (
                    "controller-approved Child allocations require their frozen tranche"
                    if child_allocation_authorized and not eligible
                    else "controller-verified marginal progress supports continuation"
                )
            elif not closure.is_zero():
                decision_kind = BudgetDecision.REFUSED
                grant = BudgetLimitVector.zero()
                closure_step_id = assessment.step_id
                soft_after = closure
                reason = (
                    "continuation value is insufficient or root capacity cannot fund it; "
                    "only bounded closure is authorized"
                )
            else:
                decision_kind = BudgetDecision.EMERGENCY_FUSED
                grant = BudgetLimitVector.zero()
                closure = BudgetLimitVector.zero()
                soft_after = state.soft_remaining
                append_fuse = True
                reason = (
                    "root capacity/measurement cannot prove a bounded closure tranche"
                )
            now = self._now()
            events: list[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]]] = []
            if append_fuse:
                fuse = self._make_fuse(
                    execution_id=view.execution_id,
                    reason=reason,
                    triggering_dimensions=(
                        state.root_remaining.unknown_dimensions()
                        or tuple(
                            field
                            for field in FRAMEWORK_BUDGET_DIMENSIONS
                            if getattr(state.root_remaining, field).value == 0
                        )
                        or ("wall_time_ms",)
                    ),
                    remaining=state.root_remaining,
                    now=now,
                )
                events.append(
                    (FUSE_ACTIVATED_EVENT, FuseActivatedEventData(fuse=fuse), ())
                )
            decision_values = {
                "decision_ref": _stable_ref(
                    "b06-continuation-decision",
                    continuation.proposal_id,
                    continuation_sha256,
                ),
                "review_request": request,
                "review_request_sha256": request_sha256,
                "binding_verification": binding_verification,
                "continuation": continuation,
                "continuation_sha256": continuation_sha256,
                "progress_assessment_ref": assessment.assessment_id,
                "progress_assessment_sha256": assessment.assessment_sha256,
                "step_settlement_ref": request.settlement.settlement_ref,
                "step_settlement_sha256": request.settlement.settlement_sha256,
                "decision": decision_kind,
                "granted_tranche": grant,
                "closure_tranche": closure,
                "step_closure_authorized": True,
                "closure_step_id": closure_step_id,
                "soft_remaining_after": soft_after,
                "root_remaining_after": state.root_remaining,
                "governor_sequence": state.aggregate_revision + len(events) + 1,
                "settings_revision": envelope.policy.settings_revision,
                "decision_reason": reason,
                "committed_at_unix_ms": now,
            }
            decision = create_with_digests(
                ContinuationDecisionRecord, digest_fields=("decision_sha256",),
                **decision_values,
            )
            events.append(
                (
                    CONTINUATION_DECISION_EVENT,
                    ContinuationDecisionEventData(decision=decision),
                    continuation.new_evidence,
                )
            )
            return tuple(events)

        bodies = self._commit(
            execution_id=request.execution_id,
            operation="budget.continuation",
            idempotency_key=continuation.proposal_id,
            request_payload=request,
            build=build,
        )
        decisions = tuple(
            item.decision
            for item in bodies
            if isinstance(item, ContinuationDecisionEventData)
        )
        if len(decisions) != 1:
            raise B06CorruptionError("continuation replay is ambiguous")
        return self._narrow_progress_decision(decisions[0])

    def durable_continuation_decision(
        self, execution_id: str, proposal_id: str
    ) -> ProgressBudgetDecision | None:
        record = self.durable_continuation_record(execution_id, proposal_id)
        return None if record is None else self._narrow_progress_decision(record)

    def durable_continuation_record(
        self, execution_id: str, proposal_id: str
    ) -> ContinuationDecisionRecord | None:
        return next(
            (
                item
                for item in reversed(
                    self.read_state(execution_id).continuation_decisions
                )
                if item.continuation.proposal_id == proposal_id
            ),
            None,
        )

    def _narrow_progress_decision(
        self, decision: ContinuationDecisionRecord
    ) -> ProgressBudgetDecision:
        values = {
            "schema_version": "1.0",
            "authority_ref": self._authority_ref,
            "request": decision.review_request,
            "request_sha256": decision.review_request_sha256,
            "continuation_sha256": decision.continuation_sha256,
            "decision": decision.decision,
            "continuation_authorized": decision.decision
            in {BudgetDecision.APPROVED, BudgetDecision.REDUCED, "retained"},
            "step_closure_authorized": decision.step_closure_authorized,
            "closure_step_id": decision.closure_step_id,
            "progress_assessment_ref": decision.progress_assessment_ref,
            "progress_assessment_sha256": decision.progress_assessment_sha256,
            "decision_ref": decision.decision_ref,
            "settlement_ref": decision.step_settlement_ref,
            "settlement_sha256": decision.step_settlement_sha256,
            "granted_tranche_sha256": canonical_sha256(decision.granted_tranche),
            "closure_tranche_sha256": canonical_sha256(decision.closure_tranche),
            "governor_sequence": decision.governor_sequence,
            "settings_revision": decision.settings_revision,
            "root_remaining_sha256": canonical_sha256(decision.root_remaining_after),
            "decision_sha256": decision.decision_sha256,
        }
        return create_with_digests(
            ProgressBudgetDecision, digest_fields=("response_sha256",),
            **values,
        )

    def reserve_attempt(self, request: AttemptReservationRequest) -> BudgetReservation:
        request_sha256 = canonical_sha256(request)
        stable_key = _stable_ref(
            "b06-attempt-key",
            request.binding.execution_id,
            request.attempt_id,
        )

        def build(
            view: LifecycleView,
            state: BudgetLedgerState,
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            envelope = state.envelope
            if envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            expected_main = AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            if request.reserved_by != expected_main or request.consumer != expected_main:
                raise B06ConflictError("Attempt reservation binds another root Main")
            if not _tool_attempt_authority_matches_policy(request, envelope):
                raise B06ConflictError(
                    "Attempt reservation differs from its Task-frozen Tool profile"
                )
            if any(
                item.reservation.stable_key == stable_key
                for item in state.reservations
            ) or any(
                item.stable_key == stable_key
                for item in state.attempt_reservation_failures
            ):
                raise B06ConflictError("Attempt reservation stable key already exists")
            reason = _attempt_reservation_failure_reason(
                requested=request.requested,
                envelope=envelope,
                mode=state.mode,
                soft=state.soft_remaining,
                consumed=state.total_known_consumed,
                reservations={
                    item.reservation.reservation_id: item
                    for item in state.reservations
                },
            )
            now = self._now()
            if reason is not None:
                values = {
                    "failure_ref": _stable_ref(
                        "b06-attempt-reserve-failure",
                        stable_key,
                        request_sha256,
                    ),
                    "request": request,
                    "request_sha256": request_sha256,
                    "stable_key": stable_key,
                    "reason": reason,
                    "source_budget_revision_before": state.aggregate_revision,
                    "source_budget_head_sha256_before": (
                        state.head_event_sha256 or "0" * 64
                    ),
                    "failed_at_unix_ms": now,
                }
                failure = create_with_digests(
                    AttemptReservationFailureRecord, digest_fields=("failure_sha256",),
                    **values,
                )
                return (
                    (
                        ATTEMPT_RESERVATION_FAILED_EVENT,
                        AttemptReservationFailedEventData(failure=failure),
                        (),
                    ),
                )
            reservation_values = {
                "reservation_id": _stable_ref("b06-reservation", stable_key),
                "stable_key": stable_key,
                "kind": ReservationKind.ATTEMPT,
                "execution_id": request.binding.execution_id,
                "reserved_by": request.reserved_by,
                "consumer": request.consumer,
                "generation": view.generation,
                "subject_ref": request.attempt_id,
                "assignment_id": None,
                "parent_reservation_id": None,
                "reserved": request.requested,
                "request_sha256": request_sha256,
                "closure_authorized": False,
                "created_at_unix_ms": now,
                "created_by_controller": True,
            }
            reservation = create_with_digests(
                BudgetReservation, digest_fields=("reservation_sha256",),
                **reservation_values,
            )
            return (
                (
                    RESERVATION_CREATED_EVENT,
                    ReservationCreatedEventData(reservation=reservation),
                    (),
                ),
            )

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.reserve-attempt",
            idempotency_key=request.attempt_id,
            request_payload=request,
            build=build,
        )
        reservations = tuple(
            item.reservation
            for item in bodies
            if isinstance(item, ReservationCreatedEventData)
        )
        failures = tuple(
            item.failure
            for item in bodies
            if isinstance(item, AttemptReservationFailedEventData)
        )
        if len(reservations) == 1 and not failures:
            return reservations[0]
        if len(failures) == 1 and not reservations:
            raise B06AttemptReservationRejectedError(failures[0])
        raise B06CorruptionError("Attempt reservation replay is ambiguous")

    def attempt_reservation_failure(
        self,
        *,
        execution_id: str,
        attempt_id: str,
    ) -> AttemptReservationFailureRecord | None:
        matches = tuple(
            item
            for item in self.read_state(execution_id).attempt_reservation_failures
            if item.request.attempt_id == attempt_id
        )
        if len(matches) > 1:
            raise B06CorruptionError(
                "Attempt has multiple durable reservation refusal facts"
            )
        return matches[0] if matches else None

    def reserve_child_tranche(self, request: ChildTrancheRequest) -> BudgetReservation:
        existing_failure = self.child_tranche_reservation_failure(
            execution_id=request.binding.execution_id,
            parent_main=request.parent_main,
            child=request.child,
            assignment_id=request.assignment_id,
            requested=request.requested,
            idempotency_key=request.caller_idempotency_key,
        )
        if existing_failure is not None:
            raise B06ChildTrancheRejectedError(existing_failure)

        _view, _fold, state, _basis, _fence = self._snapshot(
            request.binding.execution_id
        )
        if state.envelope is not None:
            reason = _child_tranche_reservation_failure_reason(
                requested=request.requested,
                envelope=state.envelope,
                mode=state.mode,
                soft=state.soft_remaining,
                consumed=state.total_known_consumed,
                reservations={
                    item.reservation.reservation_id: item
                    for item in state.reservations
                },
            )
            if reason is not None:
                request_sha256 = canonical_sha256(request)
                stable_key = _stable_ref(
                    "b06-child-key",
                    request.binding.execution_id,
                    request.assignment_id,
                )

                def build_failure(
                    view: LifecycleView,
                    current: BudgetLedgerState,
                ) -> tuple[
                    tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...
                ]:
                    self._assert_binding(request.binding, view)
                    if current.envelope is None:
                        raise B06ConflictError(
                            "root budget envelope is not initialized"
                        )
                    expected_main = AgentExecutionOwner(
                        task_execution_id=view.execution_id,
                        identity=view.main_agent.identity,
                    )
                    if (
                        request.parent_main != expected_main
                        or request.child.parent_main_agent
                        != view.main_agent.identity.as_ref()
                        or request.child.assignment_id != request.assignment_id
                    ):
                        raise B06ConflictError(
                            "Child tranche rejection binds another owner"
                        )
                    current_reason = _child_tranche_reservation_failure_reason(
                        requested=request.requested,
                        envelope=current.envelope,
                        mode=current.mode,
                        soft=current.soft_remaining,
                        consumed=current.total_known_consumed,
                        reservations={
                            item.reservation.reservation_id: item
                            for item in current.reservations
                        },
                    )
                    if current_reason is None:
                        raise B06ConflictError(
                            "Child tranche is no longer a known rejection"
                        )
                    values = {
                        "failure_ref": _stable_ref(
                            "b06-child-reserve-failure",
                            stable_key,
                            request_sha256,
                        ),
                        "request": request,
                        "request_sha256": request_sha256,
                        "stable_key": stable_key,
                        "reason": current_reason,
                        "source_budget_revision_before": current.aggregate_revision,
                        "source_budget_head_sha256_before": (
                            current.head_event_sha256 or "0" * 64
                        ),
                        "failed_at_unix_ms": self._now(),
                    }
                    failure = create_with_digests(
                        ChildTrancheReservationFailureRecord, digest_fields=("failure_sha256",),
                        **values,
                    )
                    return (
                        (
                            CHILD_TRANCHE_RESERVATION_FAILED_EVENT,
                            ChildTrancheReservationFailedEventData(failure=failure),
                            (),
                        ),
                    )

                bodies = self._commit(
                    execution_id=request.binding.execution_id,
                    operation="budget.reserve-child-failed",
                    idempotency_key=request.assignment_id,
                    request_payload=request,
                    build=build_failure,
                )
                failures = tuple(
                    item.failure
                    for item in bodies
                    if isinstance(item, ChildTrancheReservationFailedEventData)
                )
                if len(failures) != 1:
                    raise B06CorruptionError(
                        "Child tranche failure replay is ambiguous"
                    )
                raise B06ChildTrancheRejectedError(failures[0])
        return self._reserve(
            execution_id=request.binding.execution_id,
            operation="budget.reserve-child",
            idempotency_key=request.assignment_id,
            request_payload=request,
            binding=request.binding,
            reserved_by=request.parent_main,
            consumer=request.child,
            kind=ReservationKind.CHILD_TRANCHE,
            stable_key=_stable_ref(
                "b06-child-key",
                request.binding.execution_id,
                request.assignment_id,
            ),
            subject_ref=request.assignment_id,
            assignment_id=request.assignment_id,
            requested=request.requested,
            closure_authorized=False,
        )

    def child_tranche_reservation_failure(
        self,
        *,
        execution_id: str,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetLimitVector,
        idempotency_key: str,
    ) -> ChildTrancheReservationFailureRecord | None:
        state = self.read_state(execution_id)
        matches = tuple(
            item
            for item in state.child_tranche_reservation_failures
            if item.request.assignment_id == assignment_id
        )
        if len(matches) > 1:
            raise B06CorruptionError(
                "Child tranche has multiple failed-reserve facts"
            )
        if not matches:
            return None
        failure = matches[0]
        request = failure.request
        if (
            request.binding.execution_id != execution_id
            or request.parent_main != parent_main
            or request.child != child
            or request.assignment_id != assignment_id
            or request.requested != requested
            or request.caller_idempotency_key != idempotency_key
        ):
            raise B06ConflictError(
                "Child tranche failure belongs to another exact reserve request"
            )
        return failure

    def compensate_unpublished_child_tranche(
        self,
        request: UnpublishedChildTrancheCompensationRequest,
    ) -> UnpublishedChildTrancheCompensationRecord:
        def build(
            view: LifecycleView,
            state: BudgetLedgerState,
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            snapshot = state.reservation(request.reservation_id)
            if (
                snapshot is None
                or snapshot.reservation.kind is not ReservationKind.CHILD_TRANCHE
                or snapshot.reservation.assignment_id != request.assignment_id
                or snapshot.reservation.subject_ref != request.assignment_id
                or snapshot.terminal_state is not ReservationTerminalState.ACTIVE
                or snapshot.dispatch is not None
                or snapshot.last_usage is not None
                or not snapshot.accounted_known.is_zero()
                or snapshot.unknown_dimensions
                or snapshot.settlement is not None
                or snapshot.unpublished_child_compensation is not None
            ):
                raise B06ConflictError(
                    "only an unused unpublished Child tranche may be compensated"
                )
            verifier = self._production_verifier
            if verifier is None or not verifier.has_unpublished_child_tranche_verifier:
                raise B06DormantError(
                    "B08 unpublished Child tranche verifier is not composed"
                )
            verification = verifier.verify_unpublished_child_tranche_compensation(
                request=request,
                reservation=snapshot.reservation,
                view=view,
            )
            if verification is None:
                raise B06ConflictError(
                    "B08 unpublished Child compensation evidence was rejected"
                )
            now = self._now()
            values = {
                "compensation_ref": _stable_ref(
                    "b06-child-unpublished-compensation",
                    request.binding.execution_id,
                    request.assignment_id,
                ),
                "request": request,
                "request_sha256": canonical_sha256(request),
                "verification": verification,
                "released_unused": snapshot.retained_liability,
                "compensated_at_unix_ms": now,
            }
            compensation = create_with_digests(
                UnpublishedChildTrancheCompensationRecord, digest_fields=("compensation_sha256",),
                **values,
            )
            return (
                (
                    UNPUBLISHED_CHILD_COMPENSATED_EVENT,
                    UnpublishedChildTrancheCompensatedEventData(
                        compensation=compensation
                    ),
                    (),
                ),
            )

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.compensate-unpublished-child",
            idempotency_key=request.caller_idempotency_key,
            request_payload=request,
            build=build,
        )
        compensations = tuple(
            item.compensation
            for item in bodies
            if isinstance(item, UnpublishedChildTrancheCompensatedEventData)
        )
        if len(compensations) != 1:
            raise B06CorruptionError(
                "unpublished Child compensation replay is ambiguous"
            )
        return compensations[0]

    def _reserve(
        self,
        *,
        execution_id: str,
        operation: str,
        idempotency_key: str,
        request_payload: WorkbenchV2Contract,
        binding: BudgetMutationBinding,
        reserved_by: AgentExecutionOwner,
        consumer: AgentExecutionOwner,
        kind: ReservationKind,
        stable_key: str,
        subject_ref: str,
        assignment_id: str | None,
        requested: BudgetLimitVector,
        closure_authorized: bool,
    ) -> BudgetReservation:
        request_sha256 = canonical_sha256(request_payload)

        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(binding, view)
            if state.envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            if any(
                item.reservation.stable_key == stable_key for item in state.reservations
            ):
                raise B06ConflictError("reservation stable key already exists")
            expected_main = AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            if reserved_by != expected_main:
                raise B06ConflictError("reservation is not owned by root Main")
            if kind is ReservationKind.ATTEMPT and consumer != expected_main:
                raise B06ConflictError("B06 does not schedule Child Attempts")
            if kind is ReservationKind.CHILD_TRANCHE and (
                consumer.parent_main_agent != view.main_agent.identity.as_ref()
                or consumer.assignment_id != assignment_id
            ):
                raise B06ConflictError("Child tranche does not bind its root Main")
            now = self._now()
            values = {
                "reservation_id": _stable_ref("b06-reservation", stable_key),
                "stable_key": stable_key,
                "kind": kind,
                "execution_id": execution_id,
                "reserved_by": reserved_by,
                "consumer": consumer,
                "generation": view.generation,
                "subject_ref": subject_ref,
                "assignment_id": assignment_id,
                "parent_reservation_id": None,
                "reserved": requested,
                "request_sha256": request_sha256,
                "closure_authorized": closure_authorized,
                "created_at_unix_ms": now,
                "created_by_controller": True,
            }
            reservation = create_with_digests(
                BudgetReservation, digest_fields=("reservation_sha256",),
                **values,
            )
            return (
                (
                    RESERVATION_CREATED_EVENT,
                    ReservationCreatedEventData(reservation=reservation),
                    (),
                ),
            )

        bodies = self._commit(
            execution_id=execution_id,
            operation=operation,
            idempotency_key=idempotency_key,
            request_payload=request_payload,
            build=build,
        )
        reservations = tuple(
            item.reservation
            for item in bodies
            if isinstance(item, ReservationCreatedEventData)
        )
        if len(reservations) != 1:
            raise B06CorruptionError("reservation replay is ambiguous")
        return reservations[0]

    def record_dispatch(
        self, request: DispatchAccountingRequest
    ) -> BudgetDispatchRecord:
        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            snapshot = state.reservation(request.reservation_id)
            if snapshot is None:
                raise B06ConflictError("dispatch reservation does not exist")
            if snapshot.dispatch is not None:
                raise B06ConflictError("reservation already has a dispatch receipt")
            if snapshot.terminal_state is not ReservationTerminalState.ACTIVE:
                raise B06ConflictError("terminal reservation cannot be dispatched")
            verifier = self._production_verifier
            if verifier is None or not verifier.has_dispatch_binding_verifier:
                raise B06DormantError(
                    "B05/B09 dispatch-to-effect binding verifier is not composed"
                )
            binding_verification = verifier.verify_dispatch_binding(
                effect_receipt_ref=request.effect_authorization_receipt_ref,
                reservation=snapshot.reservation,
                view=view,
            )
            if binding_verification is None:
                raise B06ConflictError(
                    "dispatch receipt does not bind this exact reservation/effect"
                )
            if (
                binding_verification.reservation_sha256
                != snapshot.reservation.reservation_sha256
                or binding_verification.effect_owner_sha256
                != canonical_sha256(snapshot.reservation.reserved_by)
                or binding_verification.authorized_generation
                != snapshot.reservation.generation
                or (
                    snapshot.reservation.kind is ReservationKind.STEP
                    and (
                        binding_verification.plan_item_id
                        != snapshot.reservation.subject_ref
                        or binding_verification.effect_subject_ref
                        != binding_verification.step_id
                    )
                )
                or (
                    snapshot.reservation.kind is ReservationKind.ATTEMPT
                    and (
                        binding_verification.attempt_ref
                        != snapshot.reservation.subject_ref
                        or binding_verification.effect_subject_ref
                        != binding_verification.step_id
                    )
                )
                or (
                    snapshot.reservation.kind is ReservationKind.CHILD_TRANCHE
                    and binding_verification.effect_subject_ref
                    != snapshot.reservation.subject_ref
                )
            ):
                raise B06ConflictError(
                    "dispatch verification belongs to another generation/reservation"
                )
            has_unknown_liability = any(
                item.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY
                and not _tool_liability_is_reserved(item)
                for item in state.reservations
            )
            if state.mode is not BudgetMode.ACTIVE or has_unknown_liability:
                assert self._codec is not None
                assert self._reader is not None
                fold = self._codec.read_fold(self._reader, view.execution_id)
                if not _effect_started_before_budget_barrier(
                    fold=fold,
                    state=state,
                    verification=binding_verification,
                ):
                    raise B06ConflictError(
                        "closure/fuse permits accounting only for the bound "
                        "already-started effect"
                    )
            now = self._now()
            values = {
                "dispatch_ref": _stable_ref(
                    "b06-dispatch",
                    request.reservation_id,
                    request.effect_authorization_receipt_ref,
                ),
                "reservation_id": request.reservation_id,
                "effect_authorization_receipt_ref": (
                    request.effect_authorization_receipt_ref
                ),
                "binding_verification": binding_verification,
                "dispatched_at_unix_ms": now,
            }
            dispatch = create_with_digests(
                BudgetDispatchRecord, digest_fields=("dispatch_sha256",),
                **values,
            )
            return (
                (
                    DISPATCH_RECORDED_EVENT,
                    DispatchRecordedEventData(dispatch=dispatch),
                    (),
                ),
            )

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.dispatch",
            idempotency_key=request.caller_idempotency_key,
            request_payload=request,
            build=build,
        )
        dispatches = tuple(
            item.dispatch
            for item in bodies
            if isinstance(item, DispatchRecordedEventData)
        )
        if len(dispatches) != 1:
            raise B06CorruptionError("dispatch replay is ambiguous")
        return dispatches[0]

    @staticmethod
    def _project_usage(
        *,
        state: BudgetLedgerState,
        snapshot: ReservationSnapshot,
        usage: MeasuredBudgetVector,
    ) -> tuple[
        BudgetLimitVector,
        tuple[str, ...],
        ReservationSnapshot,
        BudgetLimitVector,
        RemainingBudgetVector,
    ]:
        if snapshot.terminal_state is ReservationTerminalState.SETTLED:
            raise B06ConflictError("settled reservation cannot receive usage")
        delta, unknown = _usage_delta(snapshot.last_usage, usage)
        accounted = _add(snapshot.accounted_known, delta)
        liability = _vector(
            {
                field: max(
                    0,
                    getattr(snapshot.reservation.reserved, field)
                    - getattr(accounted, field),
                )
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )
        updated = snapshot.model_copy(
            update={
                "last_usage": usage,
                "accounted_known": accounted,
                "unknown_dimensions": unknown,
                "retained_liability": liability,
            }
        )
        consumed = _add(state.total_known_consumed, delta)
        reservations = {
            item.reservation.reservation_id: item for item in state.reservations
        }
        reservations[snapshot.reservation.reservation_id] = updated
        assert state.envelope is not None
        remaining = _root_remaining(
            hard=state.envelope.policy.hard_limits,
            consumed=consumed,
            reservations=reservations,
        )
        return delta, unknown, updated, consumed, remaining

    @staticmethod
    def _fuse_dimensions(
        *,
        envelope: BudgetEnvelope,
        consumed: BudgetLimitVector,
        reservations: Mapping[str, ReservationSnapshot],
        remaining: RemainingBudgetVector,
        attempt_overage_dimensions: tuple[str, ...] = (),
    ) -> tuple[str, ...]:
        committed = _add(
            consumed,
            BudgetLedgerProjector._liability_total(reservations),
        )
        exceeded = tuple(
            field
            for field in FRAMEWORK_BUDGET_DIMENSIONS
            if getattr(committed, field) > getattr(envelope.policy.hard_limits, field)
        )
        critical_unknown = tuple(
            field
            for field in envelope.policy.fuse_on_unknown_dimensions
            if field in remaining.unknown_dimensions()
        )
        result = exceeded + tuple(
            field for field in critical_unknown if field not in exceeded
        )
        return result + tuple(
            field for field in attempt_overage_dimensions if field not in result
        )

    @staticmethod
    def _attempt_overage_dimensions(
        *,
        snapshot: ReservationSnapshot,
        usage: MeasuredBudgetVector,
    ) -> tuple[str, ...]:
        if snapshot.reservation.kind is not ReservationKind.ATTEMPT:
            return ()
        delta, _unknown = _usage_delta(snapshot.last_usage, usage)
        accounted = _add(snapshot.accounted_known, delta)
        return tuple(
            sorted(
                field
                for field in FRAMEWORK_BUDGET_DIMENSIONS
                if getattr(accounted, field)
                > getattr(snapshot.reservation.reserved, field)
            )
        )

    @staticmethod
    def _make_usage_record(
        *,
        request: UsageAccountingRequest,
        prior: MeasuredBudgetVector | None,
        reservation_overage_dimensions: tuple[str, ...],
        measurement_verification: UsageMeasurementBindingVerification,
        now: int,
    ) -> BudgetUsageRecord:
        delta, unknown = _usage_delta(prior, request.cumulative_usage)
        values = {
            "observation_ref": request.observation_ref,
            "reservation_id": request.reservation_id,
            "cumulative_usage": request.cumulative_usage,
            "known_delta": delta,
            "unknown_dimensions_after": unknown,
            "reservation_overage_dimensions": reservation_overage_dimensions,
            "usage_receipt_ref": request.usage_receipt_ref,
            "measurement_binding": request.measurement_binding,
            "measurement_verification": measurement_verification,
            "observed_at_unix_ms": now,
        }
        return create_with_digests(
            BudgetUsageRecord, digest_fields=("usage_sha256",),
            **values,
        )

    def _verify_usage_measurement(
        self,
        *,
        view: LifecycleView,
        snapshot: ReservationSnapshot,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        measurement_binding: UsageMeasurementBinding | None,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
    ) -> UsageMeasurementBindingVerification:
        verifier = self._production_verifier
        recovery_binding = _is_unprepared_step_recovery_binding(measurement_binding)
        if (
            verifier is None
            or (recovery_binding and not verifier.has_accepted_step_binding_verifier)
            or (not recovery_binding and not verifier.has_usage_measurement_verifier)
        ):
            raise B06DormantError(
                "B05-A3/B09 usage measurement authority is not composed"
            )
        verification = verifier.verify_usage_measurement(
            measurement_binding=measurement_binding,
            cumulative_usage=cumulative_usage,
            usage_receipt_ref=usage_receipt_ref,
            responsibility_receipt_ref=responsibility_receipt_ref,
            disposition=disposition,
            reservation=snapshot.reservation,
            dispatch=snapshot.dispatch,
            view=view,
        )
        if verification is None:
            raise B06ConflictError("usage measurement evidence was not verified")
        effect_generation = (
            snapshot.reservation.generation
            if _is_verified_provider_terminal_measurement(
                binding=measurement_binding,
                verification=verification,
                reservation=snapshot.reservation,
                dispatch=snapshot.dispatch,
            )
            else view.generation
        )
        if (
            verification.execution_id != view.execution_id
            or verification.generation != effect_generation
            or effect_generation > view.generation
            or verification.reservation_id != snapshot.reservation.reservation_id
            or verification.reservation_sha256
            != snapshot.reservation.reservation_sha256
            or verification.cumulative_usage_sha256
            != canonical_sha256(cumulative_usage)
            or (
                disposition is not None
                and verification.responsibility_receipt_ref
                != responsibility_receipt_ref
            )
        ):
            raise B06ConflictError(
                "usage measurement verification belongs to another effect"
            )
        if snapshot.dispatch is None:
            if (
                verification.dispatch_ref is not None
                or verification.dispatch_sha256 is not None
            ):
                raise B06ConflictError(
                    "not-dispatched measurement invented a dispatch binding"
                )
        elif (
            verification.dispatch_ref != snapshot.dispatch.dispatch_ref
            or verification.dispatch_sha256 != snapshot.dispatch.dispatch_sha256
            or verification.effect_receipt_ref
            != snapshot.dispatch.effect_authorization_receipt_ref
        ):
            raise B06ConflictError(
                "usage measurement does not bind the exact dispatch receipt"
            )
        if measurement_binding is not None:
            if (
                not verification.matches(measurement_binding)
                or measurement_binding.execution_id != view.execution_id
                or measurement_binding.generation != effect_generation
                or measurement_binding.reservation_id
                != snapshot.reservation.reservation_id
                or measurement_binding.reservation_sha256
                != snapshot.reservation.reservation_sha256
                or measurement_binding.cumulative_usage != cumulative_usage
                or not any(
                    item.source_receipt_ref == usage_receipt_ref
                    for item in measurement_binding.provenance
                )
            ):
                raise B06ConflictError(
                    "typed usage measurement binding was altered or is foreign"
                )
        return verification

    def record_usage(self, request: UsageAccountingRequest) -> BudgetUsageRecord:
        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            if state.envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            snapshot = state.reservation(request.reservation_id)
            if snapshot is None:
                raise B06ConflictError("usage reservation does not exist")
            if snapshot.terminal_state is not ReservationTerminalState.ACTIVE:
                raise B06ConflictError(
                    "terminal unknown usage must be reconciled atomically"
                )
            if snapshot.dispatch is None:
                raise B06ConflictError(
                    "standalone usage requires a durable bound dispatch"
                )
            measurement_verification = self._verify_usage_measurement(
                view=view,
                snapshot=snapshot,
                cumulative_usage=request.cumulative_usage,
                usage_receipt_ref=request.usage_receipt_ref,
                measurement_binding=request.measurement_binding,
                responsibility_receipt_ref=None,
                disposition=None,
            )
            now = self._now()
            attempt_overage = self._attempt_overage_dimensions(
                snapshot=snapshot,
                usage=request.cumulative_usage,
            )
            usage_record = self._make_usage_record(
                request=request,
                prior=snapshot.last_usage,
                reservation_overage_dimensions=attempt_overage,
                measurement_verification=measurement_verification,
                now=now,
            )
            _, _, updated, consumed, remaining = self._project_usage(
                state=state,
                snapshot=snapshot,
                usage=request.cumulative_usage,
            )
            reservations = {
                item.reservation.reservation_id: item for item in state.reservations
            }
            reservations[request.reservation_id] = updated
            triggering = self._fuse_dimensions(
                envelope=state.envelope,
                consumed=consumed,
                reservations=reservations,
                remaining=remaining,
                attempt_overage_dimensions=attempt_overage,
            )
            events: list[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]]] = [
                (USAGE_RECORDED_EVENT, UsageRecordedEventData(usage=usage_record), ())
            ]
            if triggering and state.fuse is None:
                fuse = self._make_fuse(
                    execution_id=view.execution_id,
                    reason=(
                        "Tool Attempt exceeded its frozen reservation profile"
                        if attempt_overage
                        else "usage reached an emergency hard/unknown condition"
                    ),
                    triggering_dimensions=triggering,
                    remaining=remaining,
                    now=now,
                )
                events.append(
                    (FUSE_ACTIVATED_EVENT, FuseActivatedEventData(fuse=fuse), ())
                )
            return tuple(events)

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.usage",
            idempotency_key=request.observation_ref,
            request_payload=request,
            build=build,
        )
        usages = tuple(
            item.usage for item in bodies if isinstance(item, UsageRecordedEventData)
        )
        if len(usages) != 1:
            raise B06CorruptionError("usage replay is ambiguous")
        return usages[0]

    def settle_reservation(self, request: SettlementRequest) -> BudgetSettlementRecord:
        return self._settle(request=request, child=None)

    def settle_child_tranche(
        self, request: ChildSettlementRequest
    ) -> BudgetSettlementRecord:
        return self._settle(request=request.settlement, child=request)

    def _settle(
        self,
        *,
        request: SettlementRequest,
        child: ChildSettlementRequest | None,
    ) -> BudgetSettlementRecord:
        request_payload: WorkbenchV2Contract = child or request

        def build(
            view: LifecycleView, state: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            envelope = state.envelope
            if envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            snapshot = state.reservation(request.reservation_id)
            if snapshot is None:
                raise B06ConflictError("settlement reservation does not exist")
            is_child = snapshot.reservation.kind is ReservationKind.CHILD_TRANCHE
            if is_child != (child is not None):
                raise B06ConflictError(
                    "Child tranche settlement requires the B08 evidence port"
                )
            if (
                request.disposition not in _NOT_EXECUTED_DISPOSITIONS
                and snapshot.dispatch is None
            ):
                raise B06ConflictError(
                    "executed/unknown settlement requires a bound dispatch receipt"
                )
            post_dispatch_not_started_binding = (
                _post_dispatch_not_started_binding_matches(
                    disposition=request.disposition,
                    binding=request.measurement_binding,
                    dispatch=snapshot.dispatch,
                )
            )
            if (
                request.disposition in _NOT_EXECUTED_DISPOSITIONS
                and snapshot.dispatch is not None
                and not post_dispatch_not_started_binding
            ):
                raise B06ConflictError(
                    "post-dispatch not-executed settlement lacks exact measurement evidence"
                )
            if request.disposition in _NOT_EXECUTED_DISPOSITIONS and any(
                getattr(request.cumulative_usage, field).state
                is not MeasurementState.KNOWN
                or getattr(request.cumulative_usage, field).value != 0
                for field in _EFFECT_ONLY_DIMENSIONS
            ):
                raise B06ConflictError(
                    "not-executed settlement cannot claim effect-only usage"
                )
            if request.disposition is SettlementDisposition.RECONCILED:
                if (
                    snapshot.terminal_state
                    is not ReservationTerminalState.UNKNOWN_LIABILITY
                    or snapshot.settlement is None
                    or request.reconciliation_of != snapshot.settlement.settlement_ref
                    or request.progress_assessment_ref
                    != snapshot.settlement.progress_assessment_ref
                ):
                    raise B06ConflictError(
                        "reconciliation does not own prior liability"
                    )
            elif snapshot.terminal_state is not ReservationTerminalState.ACTIVE:
                raise B06ConflictError("reservation already has a terminal settlement")
            progress = next(
                (
                    row
                    for row in state.progress_assessments
                    if row.assessment_id == request.progress_assessment_ref
                ),
                None,
            )
            if request.progress_assessment_ref is not None and progress is None:
                raise B06ConflictError(
                    "settlement progress assessment is not controller-verified"
                )
            typed_child_not_executed = bool(
                request.disposition
                in {
                    SettlementDisposition.CANCELLED_NOT_EXECUTED,
                    SettlementDisposition.FAILED_NOT_EXECUTED,
                }
                and child is not None
                and progress is None
            )
            unprepared_step_recovery = bool(
                request.disposition
                is SettlementDisposition.CANCELLED_NOT_EXECUTED
                and _is_unprepared_step_recovery_binding(
                    request.measurement_binding
                )
                and progress is None
            )
            if (
                request.disposition in _NOT_EXECUTED_DISPOSITIONS
                and progress is None
                and not typed_child_not_executed
                and not unprepared_step_recovery
            ):
                raise B06ConflictError(
                    "not-executed settlement lacks progress or typed Child closure"
                )
            if progress is not None:
                observation = next(
                    (
                        row
                        for row in state.progress_observations
                        if row.observation_id == progress.observation_id
                    ),
                    None,
                )
                if observation is None:
                    raise B06ConflictError(
                        "settlement progress lacks its verified observation"
                    )
                if (
                    snapshot.reservation.kind is ReservationKind.ATTEMPT
                    and observation.attempt_ref != snapshot.reservation.subject_ref
                ) or (
                    snapshot.reservation.kind is ReservationKind.STEP
                    and observation.plan_item_id != snapshot.reservation.subject_ref
                ):
                    raise B06ConflictError(
                        "settlement progress belongs to another reservation"
                    )
                if snapshot.dispatch is not None:
                    dispatch_binding = snapshot.dispatch.binding_verification
                    if (
                        observation.step_id != dispatch_binding.step_id
                        or observation.plan_item_id != dispatch_binding.plan_item_id
                        or observation.attempt_ref != dispatch_binding.attempt_ref
                    ):
                        raise B06ConflictError(
                            "settlement progress belongs to another dispatched effect"
                        )
                if (
                    request.disposition
                    is SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED
                    and progress.failure_class
                    is not ProgressFailureClass.POLICY_REJECTED
                ):
                    raise B06ConflictError(
                        "policy rejection lacks its exact failure assessment"
                    )
                if (
                    request.disposition is SettlementDisposition.CANCELLED_NOT_EXECUTED
                    and progress.failure_class is not ProgressFailureClass.CANCELLED
                ):
                    raise B06ConflictError(
                        "pre-dispatch cancellation lacks its exact assessment"
                    )
                if (
                    request.disposition is SettlementDisposition.FAILED_NOT_EXECUTED
                    and progress.failure_class
                    in {
                        ProgressFailureClass.NONE,
                        ProgressFailureClass.POLICY_REJECTED,
                        ProgressFailureClass.CANCELLED,
                        ProgressFailureClass.OUTCOME_UNKNOWN,
                    }
                ):
                    raise B06ConflictError(
                        "pre-dispatch failure assessment is not classified"
                    )
            child_evidence: ChildTerminalEvidence | None = None
            child_verification: ChildClosureVerification | None = None
            if child is not None:
                verifier = self._production_verifier
                if verifier is None or not verifier.has_child_closure_verifier:
                    raise B06DormantError("B08 Child closure verifier is not composed")
                expected = verifier.verify_child_closure(
                    evidence=child.evidence,
                    reservation=snapshot.reservation,
                    view=view,
                )
                if expected is None or expected != child.verification:
                    raise B06ConflictError(
                        "Child terminal/cleanup evidence was not verified"
                    )
                if (
                    child.evidence.execution_id != view.execution_id
                    or child.evidence.assignment_id
                    != snapshot.reservation.assignment_id
                    or child.evidence.reservation_id != request.reservation_id
                ):
                    raise B06ConflictError("Child closure evidence binding conflicts")
                child_evidence = child.evidence
                child_verification = child.verification
            now = self._now()
            usage_request = UsageAccountingRequest(
                binding=request.binding,
                reservation_id=request.reservation_id,
                observation_ref=_stable_ref(
                    "b06-settlement-usage", request.settlement_ref
                ),
                cumulative_usage=request.cumulative_usage,
                usage_receipt_ref=request.usage_receipt_ref,
                measurement_binding=request.measurement_binding,
                caller_idempotency_key=request.caller_idempotency_key,
            )
            settlement_measurement_verification = self._verify_usage_measurement(
                view=view,
                snapshot=snapshot,
                cumulative_usage=request.cumulative_usage,
                usage_receipt_ref=request.usage_receipt_ref,
                measurement_binding=request.measurement_binding,
                responsibility_receipt_ref=request.responsibility_receipt_ref,
                disposition=request.disposition,
            )
            # Settlement purpose is the strict superset: it proves the same
            # measurement and additionally binds disposition/responsibility.
            # The atomic UsageRecorded fact therefore carries the same proof.
            usage_measurement_verification = settlement_measurement_verification
            if (
                request.disposition is SettlementDisposition.OUTCOME_UNKNOWN
                and progress is None
                and child is None
                and not _is_verified_provider_terminal_measurement(
                    binding=request.measurement_binding,
                    verification=settlement_measurement_verification,
                    reservation=snapshot.reservation,
                    dispatch=snapshot.dispatch,
                )
            ):
                raise B06ConflictError(
                    "unknown settlement requires progress or a verified provider terminal"
                )
            if post_dispatch_not_started_binding and not (
                _is_verified_post_dispatch_not_started(
                    disposition=request.disposition,
                    binding=request.measurement_binding,
                    verification=settlement_measurement_verification,
                    dispatch=snapshot.dispatch,
                )
            ):
                raise B06ConflictError(
                    "post-dispatch not-executed settlement lacks exact "
                    "B09 verification"
                )
            usage_record = self._make_usage_record(
                request=usage_request,
                prior=snapshot.last_usage,
                reservation_overage_dimensions=(
                    self._attempt_overage_dimensions(
                        snapshot=snapshot,
                        usage=request.cumulative_usage,
                    )
                ),
                measurement_verification=usage_measurement_verification,
                now=now,
            )
            attempt_overage = usage_record.reservation_overage_dimensions
            _, unknown, updated, consumed, _ = self._project_usage(
                state=state,
                snapshot=snapshot,
                usage=request.cumulative_usage,
            )
            liability = (
                request.disposition is SettlementDisposition.OUTCOME_UNKNOWN
                or bool(unknown)
            )
            terminal = (
                ReservationTerminalState.UNKNOWN_LIABILITY
                if liability
                else ReservationTerminalState.SETTLED
            )
            released = (
                BudgetLimitVector.zero() if liability else updated.retained_liability
            )
            settlement_values = {
                "settlement_ref": request.settlement_ref,
                "reservation_id": request.reservation_id,
                "disposition": request.disposition,
                "cumulative_usage": request.cumulative_usage,
                "usage_receipt_ref": request.usage_receipt_ref,
                "measurement_binding": request.measurement_binding,
                "measurement_verification": (settlement_measurement_verification),
                "released_unused": released,
                "reservation_overage_dimensions": attempt_overage,
                "terminal_state": terminal,
                "responsibility_receipt_ref": request.responsibility_receipt_ref,
                "progress_assessment_ref": request.progress_assessment_ref,
                "reconciliation_of": request.reconciliation_of,
                "settled_at_unix_ms": now,
            }
            settlement = create_with_digests(
                BudgetSettlementRecord, digest_fields=("settlement_sha256",),
                **settlement_values,
            )
            terminal_snapshot = updated.model_copy(
                update={
                    "retained_liability": (
                        BudgetLimitVector.zero()
                        if terminal is ReservationTerminalState.SETTLED
                        else updated.retained_liability
                    ),
                    "terminal_state": terminal,
                    "settlement": settlement,
                }
            )
            reservations = {
                item.reservation.reservation_id: item for item in state.reservations
            }
            reservations[request.reservation_id] = terminal_snapshot
            remaining = _root_remaining(
                hard=envelope.policy.hard_limits,
                consumed=consumed,
                reservations=reservations,
            )
            triggering = self._fuse_dimensions(
                envelope=envelope,
                consumed=consumed,
                reservations=reservations,
                remaining=remaining,
                attempt_overage_dimensions=attempt_overage,
            )
            events: list[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]]] = [
                (USAGE_RECORDED_EVENT, UsageRecordedEventData(usage=usage_record), ()),
                (
                    SETTLEMENT_RECORDED_EVENT,
                    SettlementRecordedEventData(
                        settlement=settlement,
                        child_evidence=child_evidence,
                        child_verification=child_verification,
                    ),
                    (),
                ),
            ]
            if triggering and state.fuse is None:
                fuse = self._make_fuse(
                    execution_id=view.execution_id,
                    reason=(
                        "Tool Attempt exceeded its frozen reservation profile"
                        if attempt_overage
                        else "settlement reached an emergency hard/unknown condition"
                    ),
                    triggering_dimensions=triggering,
                    remaining=remaining,
                    now=now,
                )
                events.append(
                    (FUSE_ACTIVATED_EVENT, FuseActivatedEventData(fuse=fuse), ())
                )
            return tuple(events)

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.settle",
            idempotency_key=request.settlement_ref,
            request_payload=request_payload,
            build=build,
        )
        settlements = tuple(
            item.settlement
            for item in bodies
            if isinstance(item, SettlementRecordedEventData)
        )
        if len(settlements) != 1:
            raise B06CorruptionError("settlement replay is ambiguous")
        return settlements[0]

    def activate_administrative_fuse(
        self,
        request: AdministrativeFuseRequest,
    ) -> AdministrativeFuseResult:
        """Atomically fuse B06 and cancel B04 through the lifecycle writer.

        This is intentionally separate from `activate_emergency_fuse`: it has
        no B05/lease binding and does not claim a budget-triggering dimension.
        """

        self._require_composed()
        if type(request) is not AdministrativeFuseRequest:
            raise TypeError("administrative fuse requires its exact request contract")
        reader = self._reader
        codec = self._codec
        if reader is None or codec is None or self._production_verifier is None:
            raise B06DormantError("B06 administrative fuse composition is absent")
        from .lifecycle import _B06_ADMINISTRATIVE_FUSE_CAPABILITY

        apply = getattr(reader, "_activate_administrative_b06_fuse", None)
        if not callable(apply):
            raise B06DormantError(
                "B04 lifecycle writer lacks administrative B06 fuse support"
            )
        committed_view, fresh_commit, emitted_fuse = apply(
            _capability=_B06_ADMINISTRATIVE_FUSE_CAPABILITY,
            request=request,
            verifier=self._production_verifier,
            authority_ref=self._authority_ref,
        )
        _current_view, fold, state = self._read_projection(request.execution_id)
        if state.fuse is None:
            raise B06CorruptionError(
                "administrative lifecycle command committed without a B06 fuse"
            )
        replay = codec.replay_bodies(
            fold,
            command_id=request.command_id,
            command_payload_sha256=request.request_sha256,
        )
        if emitted_fuse:
            matches = tuple(
                item.fuse
                for item in replay or ()
                if type(item) is FuseActivatedEventData
            )
            if len(matches) != 1 or matches[0] != state.fuse:
                raise B06CorruptionError(
                    "administrative fuse command did not retain its canonical fact"
                )
            disposition = AdministrativeFuseDisposition.ACTIVATED
        elif fresh_commit:
            disposition = AdministrativeFuseDisposition.ALREADY_FUSED
        else:
            # B04 intercepted the exact durable command receipt before the
            # mutation builder ran. This remains a replay even when the first
            # command encountered another fuse and therefore emitted no B06
            # fact of its own.
            disposition = AdministrativeFuseDisposition.REPLAYED
        return AdministrativeFuseResult(
            disposition=disposition,
            execution_id=request.execution_id,
            command_id=request.command_id,
            request_sha256=request.request_sha256,
            fuse=state.fuse,
            ledger_head_sequence=committed_view.head_sequence,
            ledger_head_transaction_sha256=committed_view.head_transaction_sha256,
            resulting_generation=committed_view.generation,
            resulting_lifecycle_state=(
                committed_view.task_execution.lifecycle_state
            ),
        )

    def activate_emergency_fuse(self, request: EmergencyFuseRequest) -> FuseRecord:
        _, _, state, _, _ = self._snapshot(request.binding.execution_id)
        if state.fuse is not None:
            return state.fuse

        def build(
            view: LifecycleView, current: BudgetLedgerState
        ) -> tuple[tuple[str, WorkbenchV2Contract, tuple[ArtifactRef, ...]], ...]:
            self._assert_binding(request.binding, view)
            if current.envelope is None:
                raise B06ConflictError("root budget envelope is not initialized")
            if current.fuse is not None:
                raise B06ConflictError("emergency fuse is already active")
            fuse = self._make_fuse(
                execution_id=view.execution_id,
                reason=request.reason,
                triggering_dimensions=request.triggering_dimensions,
                remaining=current.root_remaining,
                now=self._now(),
            )
            return ((FUSE_ACTIVATED_EVENT, FuseActivatedEventData(fuse=fuse), ()),)

        bodies = self._commit(
            execution_id=request.binding.execution_id,
            operation="budget.fuse",
            idempotency_key=request.caller_idempotency_key,
            request_payload=request,
            build=build,
        )
        fuses = tuple(
            item.fuse for item in bodies if isinstance(item, FuseActivatedEventData)
        )
        if len(fuses) != 1:
            raise B06CorruptionError("fuse replay is ambiguous")
        return fuses[0]

    @staticmethod
    def _make_fuse(
        *,
        execution_id: str,
        reason: str,
        triggering_dimensions: tuple[str, ...],
        remaining: RemainingBudgetVector,
        now: int,
    ) -> FuseRecord:
        values = {
            "fuse_ref": _stable_ref(
                "b06-fuse", execution_id, reason, canonical_sha256(remaining)
            ),
            "execution_id": execution_id,
            "reason": reason,
            "triggering_dimensions": triggering_dimensions,
            "root_remaining_at_fuse": remaining,
            "activated_at_unix_ms": now,
            "activated_by_controller": True,
            "trigger_kind": FuseTriggerKind.BUDGET_CONDITION,
        }
        return create_with_digests(
            FuseRecord, digest_fields=("fuse_sha256",),
            **values,
        )

    def reconciled_progress_assessment_refs(self, execution_id: str) -> tuple[str, ...]:
        state = self.read_state(execution_id)
        return tuple(
            snapshot.settlement.progress_assessment_ref
            for snapshot in state.reservations
            if snapshot.settlement is not None
            and snapshot.settlement.disposition is SettlementDisposition.RECONCILED
            and snapshot.settlement.progress_assessment_ref is not None
        )

    def open_budget_liability_refs(self, execution_id: str) -> tuple[str, ...]:
        return tuple(
            snapshot.reservation.reservation_id
            for snapshot in self.read_state(execution_id).reservations
            if snapshot.terminal_state is not ReservationTerminalState.SETTLED
        )
