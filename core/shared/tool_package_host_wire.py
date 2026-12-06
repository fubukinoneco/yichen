"""Original native tool-host result envelope, with domain-specific payload types."""

from typing import Generic, Literal, TypeVar

from pydantic import BaseModel, ConfigDict, Field, JsonValue, model_serializer

from .effect_measurements import MeasuredBudgetVector, MeasurementProvenance


_Error = TypeVar("_Error")
_Artifact = TypeVar("_Artifact")


class ToolPackageHostWireResult(BaseModel, Generic[_Error, _Artifact]):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)

    attempt_ref: str = Field(min_length=1, max_length=192)
    result_ref: str = Field(min_length=1, max_length=192)
    status: Literal[
        "succeeded",
        "failed",
        "cancelled",
        "outcome_unknown",
    ]
    disposition: str = Field(min_length=1, max_length=192)
    executed: bool | None
    effect: bool | None
    effect_ref: str | None = Field(default=None, min_length=1, max_length=192)
    outcome_known: bool
    receipt_ref: str | None = Field(default=None, min_length=1, max_length=192)
    responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    measurement_responsibility_receipt_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    retryable: bool
    retry_after_unix_ms: int | None = Field(default=None, ge=0)
    result: JsonValue
    cumulative_usage: MeasuredBudgetVector
    measurement_provenance: tuple[MeasurementProvenance, ...] = Field(
        min_length=1,
        max_length=16,
    )
    error: _Error | None
    completed_at_unix_ms: int = Field(ge=0)
    canonical_artifact_commits: tuple[_Artifact, ...] = Field(default=(), max_length=16)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if not self.canonical_artifact_commits:
            data.pop("canonical_artifact_commits", None)
        return data
