from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Literal, Self

from pydantic import Field, JsonValue, ValidationInfo, model_serializer, model_validator

from ..artifacts import (
    ArtifactEncoding,
    ArtifactIngress,
    ArtifactIngressService,
    ArtifactSourceKind,
    ArtifactTerminalState,
    OutputProjectionPolicy,
    ProjectedArtifactBundle,
    prepare_artifact_payload,
    redact_source_uri,
    sanitize_projection_text,
)
from ..contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    BudgetVector,
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    ToolResultEnvelope,
    WorkbenchV2Contract,
)
from ..measurements import (
    BUDGET_DIMENSIONS,
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementState,
    add_known_usage,
)
from ..tool_artifacts import (
    CanonicalArtifactCommitReadback,
    canonical_tool_attachment_lineage,
    unique_tool_artifact_refs,
)
from .descriptors import (
    UnifiedToolDescriptor,
    canonical_tool_sha256 as canonical_sha256,
)


TOOL_RESULT_PROJECTION_SCHEMA_VERSION: Literal["1.0"] = "1.0"
SHA256_PATTERN = r"^[0-9a-f]{64}$"


@dataclass(frozen=True, slots=True)
class _ProjectionCreation:
    target: WorkbenchV2Contract


def tool_result_feedback(result: ToolResultEnvelope) -> dict[str, JsonValue]:
    """Model-visible control facts, separate from the tool's business payload."""
    error = result.error
    return {
        "status": result.attempt_state.value,
        "outcome_known": result.outcome_known,
        "executed": result.executed,
        "effect": result.effect,
        "retryable": result.retryable,
        "retry_after_unix_ms": result.retry_after_unix_ms,
        "error": None if error is None else {
            "code": sanitize_projection_text(error.code),
            "message": sanitize_projection_text(error.message)[:2048],
        },
    }


def default_tool_output_projection_policy() -> OutputProjectionPolicy:
    return OutputProjectionPolicy.create(
        policy_ref="projection-policy:workbench-tool-envelope.v1",
        policy_revision=1,
        model_max_bytes=32 * 1024,
        secondary_model_max_bytes=8 * 1024,
        ledger_max_bytes=12 * 1024,
        ui_max_bytes=12 * 1024,
        text_head_characters=12 * 1024,
        text_tail_characters=0,
    )


def tool_result_reservation_bytes(
    *,
    canonical_max_bytes: int,
    policy: OutputProjectionPolicy,
    backend_artifact_max_bytes: int = 0,
    backend_database_write_max_bytes: int = 0,
) -> dict[str, int]:
    for value in (
        canonical_max_bytes,
        backend_artifact_max_bytes,
        backend_database_write_max_bytes,
    ):
        if type(value) is not int or value < 0:
            raise ValueError("tool result reservation requires nonnegative byte bounds")
    # The existing gateway permits one unknown pair followed by its known
    # reconciliation, under one reservation. Equal artifact refs can cost less.
    return {
        "artifact_bytes": backend_artifact_max_bytes + 2 * canonical_max_bytes,
        "model_projection_bytes": 2 * policy.model_max_bytes,
        "ui_projection_bytes": 2 * policy.ui_max_bytes,
        "database_write_bytes": backend_database_write_max_bytes + 2 * policy.ledger_max_bytes,
    }


class CanonicalToolOutcome(WorkbenchV2Contract):
    """Terminal backend facts before the canonical artifact is committed."""

    schema_version: Literal["1.0"] = TOOL_RESULT_PROJECTION_SCHEMA_VERSION
    attempt_ref: str = Field(min_length=1, max_length=192)
    result_ref: str = Field(min_length=1, max_length=192)
    attempt_state: ToolAttemptState
    disposition: ToolExecutionDisposition
    executed: bool | None
    effect: bool | None
    effect_ref: str | None = Field(default=None, min_length=1, max_length=192)
    outcome_known: bool
    idempotency_key: str = Field(min_length=1, max_length=200)
    retryable: bool
    retry_after_unix_ms: int | None = Field(default=None, ge=0)
    receipt_ref: str | None = Field(default=None, min_length=1, max_length=192)
    responsibility_receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    payload: JsonValue
    media_type: str = Field(min_length=3, max_length=160)
    encoding: ArtifactEncoding
    cumulative_usage: MeasuredBudgetVector
    measurement_provenance: tuple[MeasurementProvenance, ...] = Field(
        min_length=1, max_length=16
    )
    error: ErrorEnvelope | None
    completed_at_unix_ms: int = Field(ge=0)
    outcome_sha256: str = Field(pattern=SHA256_PATTERN)
    canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = Field(default=(), max_length=16)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if not self.canonical_artifact_commits:
            data.pop("canonical_artifact_commits", None)
        return data

    @model_validator(mode="after")
    def validate_outcome(self, info: ValidationInfo) -> Self:
        if self.attempt_state not in {
            ToolAttemptState.REJECTED,
            ToolAttemptState.FAILED,
            ToolAttemptState.SUCCEEDED,
            ToolAttemptState.CANCELLED,
            ToolAttemptState.OUTCOME_UNKNOWN,
        }:
            raise ValueError("backend tool outcome must be terminal")
        if self.outcome_known:
            if self.responsibility_receipt_ref is not None:
                raise ValueError("known tool outcome cannot retain responsibility")
        elif (
            self.attempt_state is not ToolAttemptState.OUTCOME_UNKNOWN
            or self.responsibility_receipt_ref is None
            or self.receipt_ref != self.responsibility_receipt_ref
        ):
            raise ValueError(
                "unknown tool outcome requires one responsibility receipt"
            )
        unsigned = self.model_dump(mode="json", exclude={"outcome_sha256"})
        digest = canonical_sha256(unsigned)
        if type(info.context) is _ProjectionCreation and info.context.target is self:
            object.__setattr__(self, "outcome_sha256", digest)
        elif digest != self.outcome_sha256:
            raise ValueError("canonical tool outcome digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {
            "schema_version": TOOL_RESULT_PROJECTION_SCHEMA_VERSION,
            **values,
        }
        if not payload.get("canonical_artifact_commits"):
            payload.pop("canonical_artifact_commits", None)
        payload["outcome_sha256"] = "0" * 64
        target = cls.__new__(cls)
        return cls.__pydantic_validator__.validate_python(
            payload, self_instance=target, context=_ProjectionCreation(target),
        )


class ToolResultProjectionBinding(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_RESULT_PROJECTION_SCHEMA_VERSION
    canonical_artifact_ref: str = Field(min_length=1, max_length=192)
    canonical_artifact_sha256: str = Field(pattern=SHA256_PATTERN)
    canonical_size_bytes: int = Field(ge=0)
    model_projection_ref: str = Field(min_length=1, max_length=192)
    model_projection_sha256: str = Field(pattern=SHA256_PATTERN)
    ledger_projection_ref: str = Field(min_length=1, max_length=192)
    ledger_projection_sha256: str = Field(pattern=SHA256_PATTERN)
    ui_projection_ref: str = Field(min_length=1, max_length=192)
    ui_projection_sha256: str = Field(pattern=SHA256_PATTERN)
    provenance_ref: str = Field(min_length=1, max_length=192)
    provenance_sha256: str = Field(pattern=SHA256_PATTERN)
    bundle_sha256: str = Field(pattern=SHA256_PATTERN)
    binding_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding(self, info: ValidationInfo) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        digest = canonical_sha256(unsigned)
        if type(info.context) is _ProjectionCreation and info.context.target is self:
            object.__setattr__(self, "binding_sha256", digest)
        elif digest != self.binding_sha256:
            raise ValueError("tool projection binding digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        target = cls.__new__(cls)
        return cls.__pydantic_validator__.validate_python(
            {**values, "binding_sha256": "0" * 64},
            self_instance=target, context=_ProjectionCreation(target),
        )


class ProjectedToolResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_RESULT_PROJECTION_SCHEMA_VERSION
    result: ToolResultEnvelope
    lossless_measurement: MeasuredBudgetVector
    projection: ToolResultProjectionBinding
    artifact_bundle: ProjectedArtifactBundle
    compatibility_measured_cost_is_authority: Literal[False] = False
    projected_result_sha256: str = Field(pattern=SHA256_PATTERN)
    canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = Field(default=(), max_length=16)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if not self.canonical_artifact_commits:
            data.pop("canonical_artifact_commits", None)
        return data

    def context_artifact_refs(self) -> tuple[ArtifactRef, ...]:
        if not self.canonical_artifact_commits:
            return self.artifact_bundle.lineage_artifact_refs
        attachments, _ = canonical_tool_attachment_lineage(
            self.artifact_bundle.descriptor, self.canonical_artifact_commits
        )
        return unique_tool_artifact_refs((*self.artifact_bundle.lineage_artifact_refs, *attachments))

    def context_provenance_refs(self):
        _, provenance = canonical_tool_attachment_lineage(
            self.artifact_bundle.descriptor, self.canonical_artifact_commits
        )
        return (self.artifact_bundle.descriptor.provenance, *provenance)

    @model_validator(mode="after")
    def validate_projected_result(self, info: ValidationInfo) -> Self:
        bundle = self.artifact_bundle
        attachments, provenance = canonical_tool_attachment_lineage(
            bundle.descriptor, self.canonical_artifact_commits
        )
        if (
            self.result.measured_usage is None
            or self.result.measured_usage != self.lossless_measurement
        ):
            raise ValueError(
                "projected tool result lost its lossless measurement"
            )
        if (
            self.result.tool_attempt_id != bundle.descriptor.attempt_ref
            or self.projection.canonical_artifact_ref
            != bundle.descriptor.artifact.artifact_ref
            or self.projection.canonical_artifact_sha256
            != bundle.descriptor.artifact.sha256
            or self.projection.canonical_size_bytes
            != bundle.descriptor.artifact.size_bytes
            or self.projection.model_projection_ref
            != bundle.model.artifact.artifact_ref
            or self.projection.model_projection_sha256
            != bundle.model.projection_sha256
            or self.projection.ledger_projection_ref
            != bundle.ledger.artifact.artifact_ref
            or self.projection.ledger_projection_sha256
            != bundle.ledger.projection_sha256
            or self.projection.ui_projection_ref
            != bundle.ui_diagnostic.artifact.artifact_ref
            or self.projection.ui_projection_sha256
            != bundle.ui_diagnostic.projection_sha256
            or self.projection.provenance_ref
            != bundle.descriptor.provenance.provenance_ref
            or self.projection.provenance_sha256
            != canonical_sha256(bundle.descriptor.provenance)
            or self.projection.bundle_sha256 != bundle.bundle_sha256
            or self.result.artifacts != (bundle.descriptor.artifact, *attachments)
            or self.result.provenance != (bundle.descriptor.provenance, *provenance)
            or self.result.model_projection != bundle.model.payload
            or self.result.ledger_projection != bundle.ledger.payload
        ):
            raise ValueError("projected tool result has foreign artifact lineage")
        unsigned = self.model_dump(
            mode="json", exclude={"projected_result_sha256"}
        )
        digest = canonical_sha256(unsigned)
        if type(info.context) is _ProjectionCreation and info.context.target is self:
            object.__setattr__(self, "projected_result_sha256", digest)
        elif digest != self.projected_result_sha256:
            raise ValueError("projected tool result digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        target = cls.__new__(cls)
        return cls.__pydantic_validator__.validate_python(
            {**values, "projected_result_sha256": "0" * 64},
            self_instance=target, context=_ProjectionCreation(target),
        )


def _artifact_terminal_state(state: ToolAttemptState) -> ArtifactTerminalState:
    if state is ToolAttemptState.SUCCEEDED:
        return ArtifactTerminalState.SUCCEEDED
    if state is ToolAttemptState.CANCELLED:
        return ArtifactTerminalState.CANCELLED
    if state is ToolAttemptState.OUTCOME_UNKNOWN:
        return ArtifactTerminalState.OUTCOME_UNKNOWN
    return ArtifactTerminalState.FAILED


def _compatibility_known_lower_bound(
    measurement: MeasuredBudgetVector,
) -> BudgetVector:
    """B01 compatibility only; the returned vector is never usage authority."""

    values: dict[str, int] = {}
    for field in BudgetVector.model_fields:
        if field not in BUDGET_DIMENSIONS:
            continue
        item = getattr(measurement, field)
        if item.state is MeasurementState.KNOWN:
            assert item.value is not None
            values[field] = item.value
    return BudgetVector(**values)


def tool_projection_artifact_logical_usage(
    *,
    canonical_artifacts: tuple[ArtifactRef, ...],
    model_artifacts: tuple[ArtifactRef, ...],
    ui_artifacts: tuple[ArtifactRef, ...],
    ledger_artifacts: tuple[ArtifactRef, ...],
) -> dict[str, int]:
    """Measure already-verified products without metadata or meter recursion."""

    groups = {
        "artifact_bytes": canonical_artifacts,
        "model_projection_bytes": model_artifacts,
        "ui_projection_bytes": ui_artifacts,
        "database_write_bytes": ledger_artifacts,
    }
    increments: dict[str, int] = {}
    for dimension, artifacts in groups.items():
        unique: dict[str, ArtifactRef] = {}
        for artifact in artifacts:
            previous = unique.setdefault(artifact.artifact_ref, artifact)
            if previous != artifact:
                raise ValueError("projection usage has conflicting artifact facts")
        increments[dimension] = sum(item.size_bytes for item in unique.values())
    return increments


def tool_projection_logical_usage(
    bundle: ProjectedArtifactBundle,
    *,
    previous_bundle: ProjectedArtifactBundle | None = None,
    canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = (),
    previous_canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = (),
) -> dict[str, int]:
    """Charge each committed logical product once within an Attempt."""

    bundles = (bundle,) if previous_bundle is None else (previous_bundle, bundle)
    for item in bundles:
        if any(
            getattr(item.descriptor, name) != getattr(bundle.descriptor, name)
            for name in ("execution_id", "owner", "generation", "call_ref", "attempt_ref")
        ):
            raise ValueError("projection usage crossed an Attempt boundary")
    attachments, _ = canonical_tool_attachment_lineage(bundle.descriptor, canonical_artifact_commits)
    previous_attachments = ()
    if previous_canonical_artifact_commits:
        if previous_bundle is None:
            raise ValueError("previous attachments lack their original result")
        previous_attachments, _ = canonical_tool_attachment_lineage(
            previous_bundle.descriptor, previous_canonical_artifact_commits
        )
    return tool_projection_artifact_logical_usage(
        canonical_artifacts=(*tuple(item.descriptor.artifact for item in bundles), *attachments, *previous_attachments),
        model_artifacts=tuple(item.model.artifact for item in bundles),
        ui_artifacts=tuple(item.ui_diagnostic.artifact for item in bundles),
        ledger_artifacts=tuple(item.ledger.artifact for item in bundles),
    )


class ToolResultProjector:
    def __init__(
        self,
        artifact_service: ArtifactIngressService,
        *,
        source_kind_by_projector_ref: Mapping[str, ArtifactSourceKind] | None = None,
        source_uri_field_by_projector_ref: Mapping[str, str] | None = None,
    ) -> None:
        self._artifact_service = artifact_service
        self._source_kind_by_projector_ref = dict(
            source_kind_by_projector_ref or {}
        )
        self._source_uri_field_by_projector_ref = dict(
            source_uri_field_by_projector_ref or {}
        )

    def project(
        self,
        *,
        execution_id: str,
        owner: AgentExecutionOwner,
        generation: int,
        created_sequence: int,
        call_ref: str,
        descriptor: UnifiedToolDescriptor,
        outcome: CanonicalToolOutcome,
        previous_bundle: ProjectedArtifactBundle | None = None,
        previous_canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = (),
        include_projection_usage: bool = True,
    ) -> ProjectedToolResult:
        prepared = prepare_artifact_payload(
            outcome.payload,
            encoding=outcome.encoding,
        )
        canonical, content_sha256 = prepared.encoded, prepared.digest
        artifact_receipt_ref = (
            outcome.responsibility_receipt_ref
            if not outcome.outcome_known
            else outcome.receipt_ref
        )
        source_kind = self._source_kind_by_projector_ref.get(
            descriptor.output_projector_ref,
            ArtifactSourceKind.TOOL_RESULT,
        )
        source_uri = None
        source_uri_field = self._source_uri_field_by_projector_ref.get(
            descriptor.output_projector_ref
        )
        if source_uri_field is not None:
            if not isinstance(outcome.payload, Mapping):
                raise ValueError("web artifact source URI requires an object payload")
            value = outcome.payload.get(source_uri_field)
            if value is None:
                source_uri = None
            elif not isinstance(value, str):
                raise ValueError("web artifact payload lacks its source URI")
            else:
                source_uri = redact_source_uri(value)
        ingress = ArtifactIngress(
            execution_id=execution_id,
            owner=owner,
            source_kind=source_kind,
            generation=generation,
            created_sequence=created_sequence,
            call_ref=call_ref,
            attempt_ref=outcome.attempt_ref,
            result_ref=outcome.result_ref,
            terminal_state=_artifact_terminal_state(outcome.attempt_state),
            tool_descriptor_ref=descriptor.descriptor_ref,
            source_uri=source_uri,
            media_type=outcome.media_type,
            encoding=outcome.encoding,
            size_bytes=len(canonical),
            content_sha256=content_sha256,
            receipt_ref=artifact_receipt_ref,
            provenance_ref=f"tool-provenance:{outcome.result_ref}",
            projector_ref=descriptor.output_projector_ref,
            projector_revision=descriptor.output_projector_revision,
            acquired_at_unix_ms=outcome.completed_at_unix_ms,
        )
        bundle = self._artifact_service.ingest_and_project(
            ingress,
            prepared,
        )
        attachments, provenance = canonical_tool_attachment_lineage(
            bundle.descriptor, outcome.canonical_artifact_commits
        )
        for artifact in attachments:
            self._artifact_service._artifact_store.read_artifact(execution_id, artifact)
        measured_usage = outcome.cumulative_usage
        if include_projection_usage:
            measured_usage = add_known_usage(
                measured_usage,
                **tool_projection_logical_usage(
                    bundle, previous_bundle=previous_bundle,
                    canonical_artifact_commits=outcome.canonical_artifact_commits,
                    previous_canonical_artifact_commits=previous_canonical_artifact_commits,
                ),
            )
        result = ToolResultEnvelope(
            tool_attempt_id=outcome.attempt_ref,
            attempt_state=outcome.attempt_state,
            disposition=outcome.disposition,
            requested=True,
            executed=outcome.executed,
            effect=outcome.effect,
            effect_ref=outcome.effect_ref,
            outcome_known=outcome.outcome_known,
            idempotency_key=outcome.idempotency_key,
            retryable=outcome.retryable,
            retry_after_unix_ms=outcome.retry_after_unix_ms,
            measured_cost=_compatibility_known_lower_bound(
                measured_usage
            ),
            measured_usage=measured_usage,
            receipt_ref=outcome.receipt_ref,
            artifacts=(bundle.descriptor.artifact, *attachments),
            provenance=(bundle.descriptor.provenance, *provenance),
            ledger_projection=bundle.ledger.payload,
            model_projection=bundle.model.payload,
            error=outcome.error,
        )
        projection_values = {
            "schema_version": TOOL_RESULT_PROJECTION_SCHEMA_VERSION,
            "canonical_artifact_ref": bundle.descriptor.artifact.artifact_ref,
            "canonical_artifact_sha256": bundle.descriptor.artifact.sha256,
            "canonical_size_bytes": bundle.descriptor.artifact.size_bytes,
            "model_projection_ref": bundle.model.artifact.artifact_ref,
            "model_projection_sha256": bundle.model.projection_sha256,
            "ledger_projection_ref": bundle.ledger.artifact.artifact_ref,
            "ledger_projection_sha256": bundle.ledger.projection_sha256,
            "ui_projection_ref": bundle.ui_diagnostic.artifact.artifact_ref,
            "ui_projection_sha256": bundle.ui_diagnostic.projection_sha256,
            "provenance_ref": bundle.descriptor.provenance.provenance_ref,
            "provenance_sha256": canonical_sha256(bundle.descriptor.provenance),
            "bundle_sha256": bundle.bundle_sha256,
        }
        projection = ToolResultProjectionBinding.create(**projection_values)
        values = {
            "schema_version": TOOL_RESULT_PROJECTION_SCHEMA_VERSION,
            "result": result,
            "lossless_measurement": measured_usage,
            "projection": projection,
            "artifact_bundle": bundle,
            "compatibility_measured_cost_is_authority": False,
        }
        if outcome.canonical_artifact_commits:
            values["canonical_artifact_commits"] = outcome.canonical_artifact_commits
        return ProjectedToolResult.create(**values)


__all__ = [
    "CanonicalToolOutcome",
    "ProjectedToolResult",
    "ToolResultProjectionBinding",
    "ToolResultProjector",
    "tool_projection_logical_usage",
    "tool_projection_artifact_logical_usage",
]
