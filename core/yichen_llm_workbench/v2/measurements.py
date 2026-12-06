from __future__ import annotations

from typing import Literal, Self

from pydantic import Field, ValidationInfo, model_validator

from core.shared.effect_measurements import (
    BUDGET_DIMENSIONS, EFFECT_ONLY_BUDGET_DIMENSIONS, FRAMEWORK_BUDGET_DIMENSIONS,
    MEASUREMENT_SCHEMA_VERSION, PROVIDER_OBSERVATION_DIMENSIONS, PROVIDER_TOKEN_OBSERVATION_DIMENSIONS,
    SHA256_PATTERN, BudgetMeasurement, ExplicitBudgetMeasurementVector, MeasuredBudgetVector,
    MeasurementContract, MeasurementProvenance, MeasurementSourceKind, MeasurementState, _canonical_sha256,
)

from .generated_digests import set_or_check_digest


class RemainingBudgetVector(MeasurementContract):
    """The framework-only remaining-capacity shape persisted by B06."""

    wall_time_ms: BudgetMeasurement
    active_time_ms: BudgetMeasurement
    tool_cost_units: BudgetMeasurement
    search_queries: BudgetMeasurement
    page_reads: BudgetMeasurement
    site_rate_units: BudgetMeasurement
    model_retries: BudgetMeasurement
    tool_retries: BudgetMeasurement
    protocol_corrections: BudgetMeasurement
    main_lease_ms: BudgetMeasurement
    child_lease_ms: BudgetMeasurement
    artifact_bytes: BudgetMeasurement
    model_projection_bytes: BudgetMeasurement
    ui_projection_bytes: BudgetMeasurement
    step_working_set_bytes: BudgetMeasurement
    database_write_bytes: BudgetMeasurement

    @model_validator(mode="after")
    def validate_measurements(self) -> Self:
        if any(
            getattr(self, field).state is MeasurementState.UNREPORTED
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        ):
            raise ValueError("remaining capacity cannot contain unreported measurements")
        return self

    @classmethod
    def known_zero(cls, **values: int) -> Self:
        unknown = set(values) - set(FRAMEWORK_BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(
                f"unknown or provider remaining dimensions: {sorted(unknown)}"
            )
        return cls(
            **{
                field: BudgetMeasurement.known(values.get(field, 0))
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    @classmethod
    def from_known(cls, **values: int) -> Self:
        unknown = set(values) - set(FRAMEWORK_BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(
                f"unknown or provider remaining dimensions: {sorted(unknown)}"
            )
        return cls(
            **{
                field: (
                    BudgetMeasurement.known(values[field])
                    if field in values
                    else BudgetMeasurement.unknown()
                )
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    @classmethod
    def unknown_all(cls) -> Self:
        return cls(
            **{
                field: BudgetMeasurement.unknown()
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    def unknown_dimensions(self) -> tuple[str, ...]:
        return tuple(
            field
            for field in FRAMEWORK_BUDGET_DIMENSIONS
            if getattr(self, field).state is MeasurementState.UNKNOWN
        )

    def known_values(self) -> dict[str, int]:
        values: dict[str, int] = {}
        for field in FRAMEWORK_BUDGET_DIMENSIONS:
            measurement = getattr(self, field)
            if measurement.state is MeasurementState.KNOWN:
                assert measurement.value is not None
                values[field] = measurement.value
        return values


class UsageMeasurementBinding(MeasurementContract):
    """Lossless evidence joining one cumulative measurement to its effect facts."""

    schema_version: Literal["1.0"] = MEASUREMENT_SCHEMA_VERSION
    authority_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=SHA256_PATTERN)
    dispatch_ref: str | None = Field(default=None, min_length=1, max_length=192)
    dispatch_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    effect_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    effect_receipt_sha256: str | None = Field(
        default=None, pattern=SHA256_PATTERN
    )
    attempt_ref: str = Field(min_length=1, max_length=192)
    result_ref: str = Field(min_length=1, max_length=192)
    result_sha256: str = Field(pattern=SHA256_PATTERN)
    cumulative_usage: MeasuredBudgetVector
    provenance: tuple[MeasurementProvenance, ...] = Field(
        min_length=1, max_length=17
    )
    no_execution_evidence_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    no_execution_evidence_sha256: str | None = Field(
        default=None, pattern=SHA256_PATTERN
    )
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    binding_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding(self, info: ValidationInfo) -> Self:
        projection_sources = tuple(
            item
            for item in self.provenance
            if item.source_kind is MeasurementSourceKind.TOOL_PROJECTION
        )
        if len(projection_sources) > 1 or (
            len(self.provenance) > 16 and len(projection_sources) != 1
        ):
            raise ValueError("measurement allows at most 16 backend and one projection source")
        if projection_sources and self.provenance[-1] != projection_sources[0]:
            raise ValueError("controller projection provenance must follow backend sources")
        dispatch_pair = (self.dispatch_ref, self.dispatch_sha256)
        effect_pair = (self.effect_receipt_ref, self.effect_receipt_sha256)
        no_execution_pair = (
            self.no_execution_evidence_ref,
            self.no_execution_evidence_sha256,
        )
        if (dispatch_pair[0] is None) != (dispatch_pair[1] is None):
            raise ValueError("measurement dispatch reference/digest must be paired")
        if (effect_pair[0] is None) != (effect_pair[1] is None):
            raise ValueError("measurement effect receipt reference/digest must be paired")
        if (no_execution_pair[0] is None) != (no_execution_pair[1] is None):
            raise ValueError("no-execution evidence reference/digest must be paired")
        not_executed = self.no_execution_evidence_ref is not None
        if not_executed:
            if any(
                getattr(self.cumulative_usage, field).state
                is not MeasurementState.KNOWN
                or getattr(self.cumulative_usage, field).value != 0
                for field in EFFECT_ONLY_BUDGET_DIMENSIONS
            ):
                raise ValueError(
                    "no-execution evidence requires explicit zero effect usage"
                )
            local_no_execution = any(
                item.source_kind is MeasurementSourceKind.LOCAL_NO_EXECUTION
                for item in self.provenance
            )
            if self.dispatch_ref is None and not local_no_execution:
                raise ValueError(
                    "pre-dispatch no-execution requires local durable provenance"
                )
            # Dispatch accounting can precede the physical execution claim.
            # The authority verifies local no-execution against that durable phase.
            if self.dispatch_ref is not None and self.effect_receipt_ref is None:
                raise ValueError(
                    "post-dispatch no-execution requires an effect receipt"
                )
        elif self.dispatch_ref is None or self.effect_receipt_ref is None:
            raise ValueError(
                "executed or unknown measurement requires dispatch and effect receipt"
            )
        if any(
            item.attempt_ref != self.attempt_ref
            or item.generation != self.generation
            for item in self.provenance
        ):
            raise ValueError("measurement provenance belongs to another Attempt")
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        set_or_check_digest(
            self, info, "binding_sha256", _canonical_sha256(unsigned),
            "usage measurement binding digest does not match",
        )
        return self


class UsageMeasurementBindingVerification(MeasurementContract):
    """Verifier output persisted by B06 and recomputed by its domain verifier."""

    schema_version: Literal["1.0"] = MEASUREMENT_SCHEMA_VERSION
    verifier_ref: str = Field(min_length=1, max_length=192)
    binding_sha256: str = Field(pattern=SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=SHA256_PATTERN)
    dispatch_ref: str | None = Field(default=None, min_length=1, max_length=192)
    dispatch_sha256: str | None = Field(default=None, pattern=SHA256_PATTERN)
    effect_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    attempt_ref: str = Field(min_length=1, max_length=192)
    result_ref: str = Field(min_length=1, max_length=192)
    result_sha256: str = Field(pattern=SHA256_PATTERN)
    cumulative_usage_sha256: str = Field(pattern=SHA256_PATTERN)
    measurement_provenance_sha256: str = Field(pattern=SHA256_PATTERN)
    no_execution_evidence_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    verification_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_verification(self, info: ValidationInfo) -> Self:
        if (self.dispatch_ref is None) != (self.dispatch_sha256 is None):
            raise ValueError("verified dispatch reference/digest must be paired")
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        set_or_check_digest(
            self, info, "verification_sha256", _canonical_sha256(unsigned),
            "usage measurement verification digest does not match",
        )
        return self

    def matches(self, binding: UsageMeasurementBinding) -> bool:
        return (
            self.binding_sha256 == binding.binding_sha256
            and self.execution_id == binding.execution_id
            and self.generation == binding.generation
            and self.reservation_id == binding.reservation_id
            and self.reservation_sha256 == binding.reservation_sha256
            and self.dispatch_ref == binding.dispatch_ref
            and self.dispatch_sha256 == binding.dispatch_sha256
            and self.effect_receipt_ref == binding.effect_receipt_ref
            and self.attempt_ref == binding.attempt_ref
            and self.result_ref == binding.result_ref
            and self.result_sha256 == binding.result_sha256
            and self.cumulative_usage_sha256
            == _canonical_sha256(binding.cumulative_usage)
            and self.measurement_provenance_sha256
            == _canonical_sha256(binding.provenance)
            and self.no_execution_evidence_ref
            == binding.no_execution_evidence_ref
            and self.responsibility_receipt_ref
            == binding.responsibility_receipt_ref
        )


class ToolBudgetSettlementBinding(MeasurementContract):
    schema_version: Literal["1.0"] = MEASUREMENT_SCHEMA_VERSION
    reservation_id: str = Field(min_length=1, max_length=192)
    settlement_ref: str = Field(min_length=1, max_length=192)
    settlement_sha256: str = Field(pattern=SHA256_PATTERN)
    measurement_verification: UsageMeasurementBindingVerification
    terminal_state: Literal["settled", "unknown_liability"]
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    reconciliation_of: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    progress_assessment_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    binding_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_settlement(self, info: ValidationInfo) -> Self:
        if self.measurement_verification.reservation_id != self.reservation_id:
            raise ValueError("tool settlement belongs to another reservation")
        if self.terminal_state == "unknown_liability":
            if self.responsibility_receipt_ref is None:
                raise ValueError("unknown liability requires responsibility ownership")
        elif self.responsibility_receipt_ref is not None and self.reconciliation_of is None:
            raise ValueError(
                "settled measurement cannot retain an unresolved responsibility"
            )
        if self.reconciliation_of is not None and self.terminal_state != "settled":
            raise ValueError("reconciliation must close the prior liability")
        if self.terminal_state == "unknown_liability" and self.progress_assessment_ref is None:
            raise ValueError("unknown liability requires a progress assessment")
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        set_or_check_digest(
            self, info, "binding_sha256", _canonical_sha256(unsigned),
            "tool budget settlement binding digest does not match",
        )
        return self


def add_known_usage(
    cumulative: MeasuredBudgetVector,
    **increments: int,
) -> MeasuredBudgetVector:
    """Add gateway-known costs without replacing unknown provider totals by zero."""

    unknown = set(increments) - set(BUDGET_DIMENSIONS)
    if unknown:
        raise ValueError(f"unknown budget dimensions: {sorted(unknown)}")
    payload: dict[str, BudgetMeasurement] = {}
    for field in BUDGET_DIMENSIONS:
        measurement = getattr(cumulative, field)
        increment = increments.get(field, 0)
        if measurement.state is MeasurementState.UNKNOWN:
            payload[field] = BudgetMeasurement.unknown()
        elif measurement.state is MeasurementState.UNREPORTED:
            payload[field] = BudgetMeasurement.unreported()
        else:
            assert measurement.value is not None
            payload[field] = BudgetMeasurement.known(measurement.value + increment)
    return MeasuredBudgetVector(**payload)


__all__ = [
    "BUDGET_DIMENSIONS",
    "EFFECT_ONLY_BUDGET_DIMENSIONS",
    "BudgetMeasurement",
    "ExplicitBudgetMeasurementVector",
    "MeasuredBudgetVector",
    "MeasurementProvenance",
    "MeasurementSourceKind",
    "MeasurementState",
    "PROVIDER_OBSERVATION_DIMENSIONS",
    "PROVIDER_TOKEN_OBSERVATION_DIMENSIONS",
    "RemainingBudgetVector",
    "ToolBudgetSettlementBinding",
    "UsageMeasurementBinding",
    "UsageMeasurementBindingVerification",
    "add_known_usage",
]
