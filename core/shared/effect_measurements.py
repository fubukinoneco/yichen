"""Measurement wire models shared by the original execution owners."""

from __future__ import annotations

import hashlib
import json
from enum import StrEnum
from typing import Any, ClassVar, Literal, Mapping, Self

from pydantic import BaseModel, ConfigDict, Field, ValidationInfo, model_serializer, model_validator

from .generated_digests import set_or_check_digest


class MeasurementContract(BaseModel):
    """B01/B06-neutral immutable contract base.

    Both sidecars use these wire values without importing one another.
    """

    model_config = ConfigDict(
        extra="forbid",
        frozen=True,
        strict=True,
        validate_default=True,
    )

    def model_copy(
        self,
        *,
        update: Mapping[str, Any] | None = None,
        deep: bool = False,
    ) -> Self:
        del deep
        payload = self.model_dump(mode="python", round_trip=True)
        if update:
            payload.update(update)
        return type(self).model_validate(payload)


def _json_ready(value: object) -> object:
    if isinstance(value, BaseModel):
        return value.model_dump(mode="json")
    if isinstance(value, Mapping):
        return {str(key): _json_ready(item) for key, item in value.items()}
    if isinstance(value, (tuple, list)):
        return [_json_ready(item) for item in value]
    return value


def _canonical_sha256(value: BaseModel | object) -> str:
    payload = _json_ready(value)
    encoded = json.dumps(
        payload,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(encoded).hexdigest()


MEASUREMENT_SCHEMA_VERSION: Literal["1.0"] = "1.0"
SHA256_PATTERN = r"^[0-9a-f]{64}$"

BUDGET_DIMENSIONS = (
    "input_tokens",
    "output_tokens",
    "context_resident_tokens",
    "total_tokens",
    "model_cost_microunits",
    "wall_time_ms",
    "active_time_ms",
    "tool_cost_units",
    "search_queries",
    "page_reads",
    "site_rate_units",
    "model_retries",
    "tool_retries",
    "protocol_corrections",
    "main_lease_ms",
    "child_lease_ms",
    "artifact_bytes",
    "model_projection_bytes",
    "ui_projection_bytes",
    "step_working_set_bytes",
    "database_write_bytes",
)

PROVIDER_TOKEN_OBSERVATION_DIMENSIONS = (
    "input_tokens",
    "output_tokens",
    "context_resident_tokens",
    "total_tokens",
)
PROVIDER_OBSERVATION_DIMENSIONS = (
    *PROVIDER_TOKEN_OBSERVATION_DIMENSIONS,
    "model_cost_microunits",
)
FRAMEWORK_BUDGET_DIMENSIONS = tuple(
    dimension
    for dimension in BUDGET_DIMENSIONS
    if dimension not in PROVIDER_OBSERVATION_DIMENSIONS
)


EFFECT_ONLY_BUDGET_DIMENSIONS = (
    "tool_cost_units",
    "search_queries",
    "page_reads",
    "site_rate_units",
    "tool_retries",
    "child_lease_ms",
)


class MeasurementState(StrEnum):
    KNOWN = "known"
    UNREPORTED = "unreported"
    UNKNOWN = "unknown"


class BudgetMeasurement(MeasurementContract):
    state: MeasurementState
    value: int | None = Field(default=None, ge=0)

    @model_validator(mode="after")
    def validate_state(self) -> Self:
        if (self.state is MeasurementState.KNOWN) != (self.value is not None):
            raise ValueError(
                "known measurements require a value; unknown ones forbid it"
            )
        return self

    @classmethod
    def known(cls, value: int) -> Self:
        return cls(state=MeasurementState.KNOWN, value=value)

    @classmethod
    def unknown(cls) -> Self:
        return cls(state=MeasurementState.UNKNOWN, value=None)

    @classmethod
    def unreported(cls) -> Self:
        return cls(state=MeasurementState.UNREPORTED, value=None)


class ExplicitBudgetMeasurementVector(MeasurementContract):
    """Every budget dimension is present and explicitly known or unknown."""

    _allows_unreported: ClassVar[bool] = False

    input_tokens: BudgetMeasurement = Field(
        default_factory=lambda: BudgetMeasurement.known(0)
    )
    output_tokens: BudgetMeasurement = Field(
        default_factory=lambda: BudgetMeasurement.known(0)
    )
    context_resident_tokens: BudgetMeasurement = Field(
        default_factory=lambda: BudgetMeasurement.known(0)
    )
    total_tokens: BudgetMeasurement = Field(
        default_factory=lambda: BudgetMeasurement.known(0)
    )
    model_cost_microunits: BudgetMeasurement = Field(
        default_factory=lambda: BudgetMeasurement.known(0)
    )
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

    @model_serializer(mode="wrap")
    def serialize_legacy_provider_observations(self, handler):
        payload = handler(self)
        for field in PROVIDER_OBSERVATION_DIMENSIONS:
            if field not in self.model_fields_set:
                payload.pop(field, None)
        return payload

    @model_validator(mode="after")
    def validate_unreported_scope(self) -> Self:
        if not self._allows_unreported and any(
            getattr(self, field).state is MeasurementState.UNREPORTED
            for field in BUDGET_DIMENSIONS
        ):
            raise ValueError(
                "unreported measurements are reserved for provider observations"
            )
        return self

    @classmethod
    def known_zero(cls, **values: int) -> Self:
        unknown = set(values) - set(BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(f"unknown budget dimensions: {sorted(unknown)}")
        return cls(
            **{
                field: BudgetMeasurement.known(values.get(field, 0))
                for field in BUDGET_DIMENSIONS
            }
        )

    @classmethod
    def from_known(cls, **values: int) -> Self:
        unknown = set(values) - set(BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(f"unknown budget dimensions: {sorted(unknown)}")
        return cls(
            **{
                field: (
                    BudgetMeasurement.known(values[field])
                    if field in values
                    else BudgetMeasurement.unknown()
                )
                for field in BUDGET_DIMENSIONS
            }
        )

    @classmethod
    def unknown_all(cls) -> Self:
        return cls(
            **{
                field: BudgetMeasurement.unknown()
                for field in BUDGET_DIMENSIONS
            }
        )

    def unknown_dimensions(self) -> tuple[str, ...]:
        return tuple(
            field
            for field in BUDGET_DIMENSIONS
            if getattr(self, field).state is MeasurementState.UNKNOWN
        )

    def known_values(self) -> dict[str, int]:
        values: dict[str, int] = {}
        for field in BUDGET_DIMENSIONS:
            measurement = getattr(self, field)
            if measurement.state is MeasurementState.KNOWN:
                assert measurement.value is not None
                values[field] = measurement.value
        return values


class MeasuredBudgetVector(ExplicitBudgetMeasurementVector):
    """Usage facts; unreported provider telemetry is not an execution liability."""

    _allows_unreported: ClassVar[bool] = True

    @classmethod
    def from_framework_usage(cls, **values: int) -> Self:
        """Create a fresh framework-owned measurement without provider fields."""

        unknown = set(values) - set(FRAMEWORK_BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(
                f"provider or unknown framework dimensions: {sorted(unknown)}"
            )
        return cls(
            **{
                field: BudgetMeasurement.known(values.get(field, 0))
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    @classmethod
    def from_provider_observation(
        cls,
        *,
        physically_started: bool,
        **values: int,
    ) -> Self:
        unknown = set(values) - set(BUDGET_DIMENSIONS)
        if unknown:
            raise ValueError(f"unknown budget dimensions: {sorted(unknown)}")
        optional_provider_dimensions = {
            *PROVIDER_OBSERVATION_DIMENSIONS,
        }
        return cls(
            **{
                field: (
                    BudgetMeasurement.known(values[field])
                    if field in values
                    else (
                        BudgetMeasurement.unreported()
                        if physically_started
                        and field in optional_provider_dimensions
                        else BudgetMeasurement.unknown()
                    )
                )
                for field in BUDGET_DIMENSIONS
            }
        )

    def unknown_dimensions(self) -> tuple[str, ...]:
        """Return only unknowns that can create Workbench budget liability.

        Provider token and cost fields are retained as receipt observations, but
        never make a Workbench reservation, fuse, or Child terminal state
        unknown.  Callers that need to inspect the raw receipt can still read
        the individual provider measurements directly.
        """

        return tuple(
            field
            for field in FRAMEWORK_BUDGET_DIMENSIONS
            if getattr(self, field).state is MeasurementState.UNKNOWN
        )

    def known_values(self) -> dict[str, int]:
        """Project receipt facts into the only values active budgets may carry."""

        values: dict[str, int] = {}
        for field in FRAMEWORK_BUDGET_DIMENSIONS:
            measurement = getattr(self, field)
            if measurement.state is MeasurementState.KNOWN:
                assert measurement.value is not None
                values[field] = measurement.value
        return values

    def unreported_dimensions(self) -> tuple[str, ...]:
        return tuple(
            field
            for field in BUDGET_DIMENSIONS
            if getattr(self, field).state is MeasurementState.UNREPORTED
        )

    @model_validator(mode="after")
    def validate_token_measurement(self) -> Self:
        allowed_unreported = set(PROVIDER_OBSERVATION_DIMENSIONS)
        forbidden = tuple(
            field
            for field in BUDGET_DIMENSIONS
            if getattr(self, field).state is MeasurementState.UNREPORTED
            and field not in allowed_unreported
        )
        if forbidden:
            raise ValueError(
                "unreported measurements exceed provider-observation dimensions"
            )
        input_tokens = self.input_tokens
        output_tokens = self.output_tokens
        total_tokens = self.total_tokens
        if all(
            item.state is MeasurementState.KNOWN
            for item in (input_tokens, output_tokens, total_tokens)
        ):
            assert input_tokens.value is not None
            assert output_tokens.value is not None
            assert total_tokens.value is not None
            if total_tokens.value != input_tokens.value + output_tokens.value:
                raise ValueError(
                    "known total token usage must equal input plus output"
                )
        return self


class MeasurementSourceKind(StrEnum):
    PROVIDER_RECEIPT = "provider_receipt"
    TOOL_RECEIPT = "tool_receipt"
    PACKAGE_HOST_RECEIPT = "package_host_receipt"
    MCP_RECEIPT = "mcp_receipt"
    TOOL_PROJECTION = "tool_projection"
    LOCAL_NO_EXECUTION = "local_no_execution"
    RECONCILIATION = "reconciliation"


class MeasurementProvenance(MeasurementContract):
    schema_version: Literal["1.0"] = MEASUREMENT_SCHEMA_VERSION
    authority_ref: str = Field(min_length=1, max_length=192)
    source_kind: MeasurementSourceKind
    source_receipt_ref: str = Field(min_length=1, max_length=192)
    source_receipt_sha256: str = Field(pattern=SHA256_PATTERN)
    attempt_ref: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    method_ref: str = Field(min_length=1, max_length=192)
    measured_at_unix_ms: int = Field(ge=0)
    cumulative: Literal[True] = True
    provenance_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"provenance_sha256"})
        set_or_check_digest(
            self, info, "provenance_sha256", _canonical_sha256(unsigned),
            "measurement provenance digest does not match",
        )
        return self
