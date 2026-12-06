from __future__ import annotations

from ..accepted_domain_payload import accepted_domain_payload, remember_domain_payload

import hashlib
import json
from collections.abc import Mapping
from typing import Any, Literal, Self

from pydantic import Field, JsonValue, ValidationInfo, model_serializer, model_validator

from ..generated_digests import create_with_digests, set_or_check_digest

from ..artifacts import (
    OUTPUT_PROJECTION_MEDIA_TYPE,
    ArtifactDescriptor,
    ArtifactEncoding,
    ProjectedArtifactBundle,
    ProjectionArtifact,
    ProjectionSurface,
    canonicalize_artifact_payload,
    sanitize_projection_text,
    validate_model_projection_payload,
)
from ..contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    ToolResultEnvelope,
    WorkbenchV2Contract,
    canonical_json_bytes,
)
from ..lifecycle import EffectStartReceipt
from ..measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    UsageMeasurementBinding,
)
from ..store import LedgerEvent, TaskExecutionStore
from ..steps import FrozenStepToolAuthority, TASK_TOOL_CATALOG_MEDIA_TYPE
from ..tool_artifacts import (
    CanonicalArtifactCommitReadback,
    ToolAttachmentDelivery,
    canonical_tool_attachment_lineage,
    unique_tool_artifact_refs,
)
from .descriptors import canonical_tool_sha256 as canonical_sha256
from .registry import (
    StepToolDisclosure, TaskToolEnvelope, UnifiedToolRegistry,
    _AcceptedTaskToolCatalog, _AcceptedTaskToolCatalogCell, task_tool_catalog_cache_key,
)
from .result_projection import (
    ProjectedToolResult,
    ToolResultProjectionBinding,
)
from .tool_attempt_records import (
    SHA256_PATTERN,
    TOOL_GATEWAY_SCHEMA_VERSION,
    GatewayAttemptAuthority as _B09ToolAttemptAuthorityArtifact,
    GatewayAttemptPhase,
    GatewayAttemptRecord,
    NoExecutionEvidence,
    ToolAttemptSnapshotFact,
    ToolAuthorizationDecision,
    ToolBackendOutcome,
    ToolBackendRequest,
    ToolBudgetDispatchBinding,
    ToolBudgetReservationBinding,
    ToolBudgetReservationRefusalBinding,
    ToolCallResultPair,
    ToolCallAccounting,
    ToolEffectStartBindingVerification,
    ToolGatewayConflictError,
    ToolGatewayInvocation,
)


B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE = (
    "application/vnd.yichen.b09-tool-attempt-authority+json"
)
_B09_TOOL_ATTEMPT_AUTHORITY_CACHE_NAMESPACE = "tools.b09-attempt-authority.v1"


class _B09BackendOutcomeBinding(WorkbenchV2Contract):
    """Backend terminal metadata with canonical payload held by B07."""

    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    attempt_ref: str = Field(min_length=1, max_length=192)
    result_ref: str = Field(min_length=1, max_length=192)
    state: ToolAttemptState
    disposition: ToolExecutionDisposition
    executed: bool | None
    effect: bool | None
    effect_ref: str | None = Field(default=None, min_length=1, max_length=192)
    outcome_known: bool
    retryable: bool
    retry_after_unix_ms: int | None = Field(default=None, ge=0)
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
    payload_artifact: ArtifactRef
    media_type: str = Field(min_length=3, max_length=160)
    encoding: ArtifactEncoding
    cumulative_usage: MeasuredBudgetVector
    measurement_provenance: tuple[MeasurementProvenance, ...] = Field(
        min_length=1,
        max_length=16,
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
    def validate_binding(self) -> Self:
        if self.payload_artifact.media_type != self.media_type:
            raise ValueError("backend payload artifact media type changed")
        # Reuse the public terminal semantics without pretending that the
        # placeholder is the original outcome digest.
        ToolBackendOutcome.create(
            attempt_ref=self.attempt_ref,
            result_ref=self.result_ref,
            state=self.state,
            disposition=self.disposition,
            executed=self.executed,
            effect=self.effect,
            effect_ref=self.effect_ref,
            outcome_known=self.outcome_known,
            retryable=self.retryable,
            retry_after_unix_ms=self.retry_after_unix_ms,
            receipt_ref=self.receipt_ref,
            responsibility_receipt_ref=self.responsibility_receipt_ref,
            measurement_responsibility_receipt_ref=(
                self.measurement_responsibility_receipt_ref
            ),
            payload=None,
            media_type=self.media_type,
            encoding=self.encoding,
            cumulative_usage=self.cumulative_usage,
            measurement_provenance=self.measurement_provenance,
            error=self.error,
            completed_at_unix_ms=self.completed_at_unix_ms,
            canonical_artifact_commits=self.canonical_artifact_commits,
        )
        return self

    @classmethod
    def from_outcome(
        cls,
        outcome: ToolBackendOutcome,
        payload_artifact: ArtifactRef,
    ) -> Self:
        canonical = canonicalize_artifact_payload(
            outcome.payload,
            encoding=outcome.encoding,
        )
        digest = hashlib.sha256(canonical).hexdigest()
        if (
            payload_artifact.artifact_ref != f"artifact:{digest}"
            or payload_artifact.sha256 != digest
            or payload_artifact.size_bytes != len(canonical)
            or payload_artifact.media_type != outcome.media_type
        ):
            raise ToolGatewayConflictError(
                "backend outcome does not bind its canonical payload artifact"
            )
        values = outcome.model_dump(
            mode="python",
            round_trip=True,
            exclude={"schema_version", "payload"},
        )
        return cls(payload_artifact=payload_artifact, **values)

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
    ) -> ToolBackendOutcome:
        encoded = reader.read_artifact(execution_id, self.payload_artifact)
        if (
            len(encoded) != self.payload_artifact.size_bytes
            or hashlib.sha256(encoded).hexdigest() != self.payload_artifact.sha256
        ):
            raise ToolGatewayConflictError(
                "backend canonical payload artifact failed integrity verification"
            )
        if self.encoding is ArtifactEncoding.CANONICAL_JSON:
            try:
                payload: JsonValue = json.loads(encoded.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as error:
                raise ToolGatewayConflictError(
                    "backend canonical JSON artifact is unreadable"
                ) from error
        elif self.encoding is ArtifactEncoding.UTF8:
            try:
                payload = encoded.decode("utf-8")
            except UnicodeDecodeError as error:
                raise ToolGatewayConflictError(
                    "backend UTF-8 artifact is unreadable"
                ) from error
        else:
            raise ToolGatewayConflictError(
                "JSON tool outcome cannot hydrate a binary payload"
            )
        values = self.model_dump(
            mode="python",
            round_trip=True,
            exclude={"schema_version", "payload_artifact"},
        )
        return ToolBackendOutcome.model_validate({**values, "payload": payload})


class _B09ProjectionArtifactBinding(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    surface: ProjectionSurface
    artifact: ArtifactRef
    raw_artifact: ArtifactRef
    projector_ref: str = Field(min_length=1, max_length=192)
    projector_revision: int = Field(ge=1)
    policy_ref: str = Field(min_length=1, max_length=192)
    policy_sha256: str = Field(pattern=SHA256_PATTERN)
    projection_sha256: str = Field(pattern=SHA256_PATTERN)
    projection_size_bytes: int = Field(ge=0)
    secondary_projection: bool

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        if (
            self.artifact.sha256 != self.projection_sha256
            or self.artifact.size_bytes != self.projection_size_bytes
            or self.artifact.media_type != OUTPUT_PROJECTION_MEDIA_TYPE
            or self.artifact == self.raw_artifact
        ):
            raise ValueError("projection artifact binding is inconsistent")
        return self

    @classmethod
    def from_projection(cls, projection: ProjectionArtifact) -> Self:
        return cls.model_validate(
            projection.model_dump(
                mode="python",
                round_trip=True,
                exclude={"payload"},
            )
        )

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
    ) -> ProjectionArtifact:
        encoded = reader.read_artifact(execution_id, self.artifact)
        if (
            len(encoded) != self.projection_size_bytes
            or hashlib.sha256(encoded).hexdigest() != self.projection_sha256
        ):
            raise ToolGatewayConflictError(
                "tool projection artifact failed integrity verification"
            )
        try:
            payload = json.loads(encoded.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise ToolGatewayConflictError(
                "tool projection artifact is unreadable"
            ) from error
        if not isinstance(payload, dict):
            raise ToolGatewayConflictError(
                "tool projection artifact is not an object"
            )
        return ProjectionArtifact(
            **self.model_dump(
                mode="python",
                round_trip=True,
                exclude={"schema_version"},
            ),
            payload=payload,
        )


def _unique_b09_artifact_refs(
    artifacts: tuple[ArtifactRef, ...],
) -> tuple[ArtifactRef, ...]:
    unique: list[ArtifactRef] = []
    for artifact in artifacts:
        if artifact not in unique:
            unique.append(artifact)
    return tuple(unique)


class _B09ProjectedArtifactBundleBinding(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    descriptor: ArtifactDescriptor
    model: _B09ProjectionArtifactBinding
    ledger: _B09ProjectionArtifactBinding
    ui_diagnostic: _B09ProjectionArtifactBinding
    lineage_artifact_refs: tuple[ArtifactRef, ...] = Field(
        min_length=4,
        max_length=8,
    )
    call_result_atomic: Literal[True] = True
    bundle_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        surfaces = (self.model, self.ledger, self.ui_diagnostic)
        if tuple(item.surface for item in surfaces) != (
            ProjectionSurface.MODEL,
            ProjectionSurface.LEDGER,
            ProjectionSurface.UI_DIAGNOSTIC,
        ):
            raise ValueError("projection binding surfaces are incomplete")
        if any(item.raw_artifact != self.descriptor.artifact for item in surfaces):
            raise ValueError("projection binding points at another canonical artifact")
        if any(
            item.projector_ref != self.descriptor.projector_ref
            or item.projector_revision != self.descriptor.projector_revision
            for item in surfaces
        ):
            raise ValueError("projection binding projector changed")
        if len({(item.policy_ref, item.policy_sha256) for item in surfaces}) != 1:
            raise ValueError("projection binding policy changed")
        expected = _unique_b09_artifact_refs(
            (self.descriptor.artifact, *(item.artifact for item in surfaces))
        )
        if self.lineage_artifact_refs != expected:
            raise ValueError("projection binding lineage is incomplete")
        return self

    @classmethod
    def from_bundle(cls, bundle: ProjectedArtifactBundle) -> Self:
        return cls(
            descriptor=bundle.descriptor,
            model=_B09ProjectionArtifactBinding.from_projection(bundle.model),
            ledger=_B09ProjectionArtifactBinding.from_projection(bundle.ledger),
            ui_diagnostic=_B09ProjectionArtifactBinding.from_projection(
                bundle.ui_diagnostic
            ),
            lineage_artifact_refs=bundle.lineage_artifact_refs,
            call_result_atomic=True,
            bundle_sha256=bundle.bundle_sha256,
        )

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
    ) -> ProjectedArtifactBundle:
        return ProjectedArtifactBundle(
            descriptor=self.descriptor,
            model=self.model.hydrate(reader, execution_id),
            ledger=self.ledger.hydrate(reader, execution_id),
            ui_diagnostic=self.ui_diagnostic.hydrate(reader, execution_id),
            lineage_artifact_refs=self.lineage_artifact_refs,
            call_result_atomic=True,
            bundle_sha256=self.bundle_sha256,
        )


class _B09ProjectedToolResultBinding(WorkbenchV2Contract):
    """Projected result metadata; all three projection bodies stay in B07."""

    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    result: ToolResultEnvelope
    lossless_measurement: MeasuredBudgetVector
    projection: ToolResultProjectionBinding
    artifact_bundle: _B09ProjectedArtifactBundleBinding
    compatibility_measured_cost_is_authority: Literal[False] = False
    projected_result_sha256: str = Field(pattern=SHA256_PATTERN)
    canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = Field(default=(), max_length=16)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if not self.canonical_artifact_commits:
            data.pop("canonical_artifact_commits", None)
        return data

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        bundle = self.artifact_bundle
        attachments, provenance = canonical_tool_attachment_lineage(
            bundle.descriptor, self.canonical_artifact_commits
        )
        if self.result.model_projection or self.result.ledger_projection:
            raise ValueError("durable tool result inlined projection payloads")
        if (
            self.result.measured_usage != self.lossless_measurement
            or self.result.tool_attempt_id != bundle.descriptor.attempt_ref
            or self.result.artifacts != (bundle.descriptor.artifact, *attachments)
            or self.result.provenance != (bundle.descriptor.provenance, *provenance)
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
            or self.projection.bundle_sha256 != bundle.bundle_sha256
        ):
            raise ValueError("durable projected result binding is inconsistent")
        return self

    @classmethod
    def from_projected(cls, projected: ProjectedToolResult) -> Self:
        result_values = projected.result.model_dump(
            mode="python",
            round_trip=True,
        )
        result_values["model_projection"] = {}
        result_values["ledger_projection"] = {}
        return cls(
            result=ToolResultEnvelope.model_validate(result_values),
            lossless_measurement=projected.lossless_measurement,
            projection=projected.projection,
            artifact_bundle=_B09ProjectedArtifactBundleBinding.from_bundle(
                projected.artifact_bundle
            ),
            compatibility_measured_cost_is_authority=False,
            projected_result_sha256=projected.projected_result_sha256,
            canonical_artifact_commits=projected.canonical_artifact_commits,
        )

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
    ) -> ProjectedToolResult:
        bundle = self.artifact_bundle.hydrate(reader, execution_id)
        attachments, _ = canonical_tool_attachment_lineage(
            bundle.descriptor, self.canonical_artifact_commits
        )
        for artifact in attachments:
            reader.read_artifact(execution_id, artifact)
        result_values = self.result.model_dump(
            mode="python",
            round_trip=True,
        )
        result_values["model_projection"] = bundle.model.payload
        result_values["ledger_projection"] = bundle.ledger.payload
        result = ToolResultEnvelope.model_validate(result_values)
        return ProjectedToolResult(
            result=result,
            lossless_measurement=self.lossless_measurement,
            projection=self.projection,
            artifact_bundle=bundle,
            compatibility_measured_cost_is_authority=False,
            projected_result_sha256=self.projected_result_sha256,
            canonical_artifact_commits=self.canonical_artifact_commits,
        )

    def artifact_refs(self) -> tuple[ArtifactRef, ...]:
        if not self.canonical_artifact_commits:
            return self.artifact_bundle.lineage_artifact_refs
        attachments, _ = canonical_tool_attachment_lineage(
            self.artifact_bundle.descriptor, self.canonical_artifact_commits
        )
        return unique_tool_artifact_refs((*self.artifact_bundle.lineage_artifact_refs, *attachments))


class _B09ToolCallResultPairBinding(WorkbenchV2Contract):
    """Pair facts with a hash reference to the current projected result."""

    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    call_ref: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    projected_result_sha256: str = Field(pattern=SHA256_PATTERN)
    embedded_projected_result: _B09ProjectedToolResultBinding | None = None
    b04_effect_receipt_ref: str = Field(min_length=1, max_length=192)
    b04_effect_receipt_sha256: str = Field(pattern=SHA256_PATTERN)
    accounting: ToolCallAccounting
    no_execution_evidence: NoExecutionEvidence | None = None
    reconciliation_of_pair_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    pair_ref: str = Field(min_length=1, max_length=192)
    pair_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        measurement = getattr(self.accounting, "measurement_binding", None)
        if measurement is not None and (
            measurement.attempt_ref != self.attempt_ref
            or measurement.result_sha256 != self.projected_result_sha256
        ):
            raise ValueError("durable call/result pair binding is inconsistent")
        refusal = getattr(self.accounting, "refusal", None)
        if refusal is not None and refusal.attempt_ref != self.attempt_ref:
            raise ValueError("durable refusal pair belongs to another Attempt")
        if (
            self.embedded_projected_result is not None
            and self.embedded_projected_result.projected_result_sha256
            != self.projected_result_sha256
        ):
            raise ValueError("embedded projected result does not bind the pair")
        return self

    @classmethod
    def from_pair(
        cls,
        pair: ToolCallResultPair,
        current_projected: ProjectedToolResult,
    ) -> Self:
        pair_projected = pair.projected_result
        embedded = (
            None
            if pair_projected.projected_result_sha256
            == current_projected.projected_result_sha256
            else _B09ProjectedToolResultBinding.from_projected(pair_projected)
        )
        values = pair.model_dump(
            mode="python",
            round_trip=True,
            exclude={"projected_result"},
        )
        return cls(
            projected_result_sha256=pair_projected.projected_result_sha256,
            embedded_projected_result=embedded,
            **values,
        )

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
        current_projected: ProjectedToolResult,
    ) -> ToolCallResultPair:
        if self.embedded_projected_result is None:
            projected = current_projected
        else:
            projected = self.embedded_projected_result.hydrate(
                reader,
                execution_id,
            )
        if projected.projected_result_sha256 != self.projected_result_sha256:
            raise ToolGatewayConflictError(
                "durable call/result pair lost its projected result"
            )
        values = self.model_dump(
            mode="python",
            round_trip=True,
            exclude={
                "schema_version",
                "projected_result_sha256",
                "embedded_projected_result",
            },
        )
        return ToolCallResultPair(projected_result=projected, **values)

    def artifact_refs(self) -> tuple[ArtifactRef, ...]:
        if self.embedded_projected_result is None:
            return ()
        return self.embedded_projected_result.artifact_refs()


class _B09GatewayAttemptRecordBinding(WorkbenchV2Contract):
    """Compact durable form; hydration must reproduce the signed full record."""

    schema_version: Literal["2.0"] = "2.0"
    record_schema_version: Literal["1.0", "2.0"] = "1.0"
    invocation: ToolGatewayInvocation
    frozen_envelope: TaskToolEnvelope
    frozen_disclosure: StepToolDisclosure
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)
    phase: GatewayAttemptPhase
    b04_effect_receipt: EffectStartReceipt
    authorization: ToolAuthorizationDecision
    effect_start_verification: ToolEffectStartBindingVerification
    reservation: ToolBudgetReservationBinding | None = None
    reservation_refusal: ToolBudgetReservationRefusalBinding | None = None
    dispatch: ToolBudgetDispatchBinding | None = None
    backend_request: ToolBackendRequest | None = None
    backend_outcome: _B09BackendOutcomeBinding
    no_execution_evidence: NoExecutionEvidence | None = None
    projected_result: _B09ProjectedToolResultBinding
    measurement_binding: UsageMeasurementBinding | None = None
    call_result_pair: _B09ToolCallResultPairBinding | None = None
    previous_unknown_pair_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    attachment_delivery: ToolAttachmentDelivery | None = None
    updated_at_unix_ms: int = Field(ge=0)
    record_revision: int = Field(ge=1)
    record_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if self.record_schema_version == "1.0":
            data.pop("record_schema_version", None)
        if self.attachment_delivery is None:
            data.pop("attachment_delivery", None)
        return data

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        if (
            self.invocation.attempt_ref != self.backend_outcome.attempt_ref
            or self.invocation.attempt_ref
            != self.projected_result.result.tool_attempt_id
            or self.backend_outcome.payload_artifact
            != self.projected_result.artifact_bundle.descriptor.artifact
            or self.backend_outcome.state
            is not self.projected_result.result.attempt_state
        ):
            raise ValueError("compact tool Attempt output binding is inconsistent")
        if self.reservation_refusal is None:
            if (
                self.reservation is None
                or self.measurement_binding is None
                or self.measurement_binding.result_sha256
                != self.projected_result.projected_result_sha256
            ):
                raise ValueError("compact settled Attempt lacks accounting")
        elif (
            self.reservation is not None
            or self.measurement_binding is not None
            or self.reservation_refusal.attempt_ref
            != self.invocation.attempt_ref
        ):
            raise ValueError("compact refused Attempt invented execution accounting")
        if self.phase in {
            GatewayAttemptPhase.OUTCOME_UNKNOWN,
            GatewayAttemptPhase.TERMINAL,
        } and self.call_result_pair is None:
            raise ValueError("compact closed tool Attempt lacks its pair")
        return self

    @classmethod
    def from_record(cls, record: GatewayAttemptRecord) -> Self:
        outcome = record.backend_outcome
        projected = record.projected_result
        binding = record.measurement_binding
        if outcome is None or projected is None or (
            binding is None and record.reservation_refusal is None
        ):
            raise ToolGatewayConflictError(
                "compact tool Attempt lacks its authoritative output"
            )
        projected_binding = _B09ProjectedToolResultBinding.from_projected(projected)
        values = {
            name: getattr(record, name)
            for name in cls.model_fields
            if name not in {"schema_version", "backend_outcome", "projected_result", "call_result_pair"}
        }
        return cls(
            backend_outcome=_B09BackendOutcomeBinding.from_outcome(
                outcome,
                projected.artifact_bundle.descriptor.artifact,
            ),
            projected_result=projected_binding,
            call_result_pair=(
                None
                if record.call_result_pair is None
                else _B09ToolCallResultPairBinding.from_pair(
                    record.call_result_pair,
                    projected,
                )
            ),
            **values,
        )

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
    ) -> GatewayAttemptRecord:
        if self.attachment_delivery is not None:
            for artifact in self.attachment_delivery.artifact_refs():
                reader.read_artifact(execution_id, artifact)
        outcome = self.backend_outcome.hydrate(reader, execution_id)
        projected = self.projected_result.hydrate(reader, execution_id)
        pair = (
            None
            if self.call_result_pair is None
            else self.call_result_pair.hydrate(
                reader,
                execution_id,
                projected,
            )
        )
        values = self.model_dump(
            mode="python",
            round_trip=True,
            exclude={
                "schema_version",
                "backend_outcome",
                "projected_result",
                "call_result_pair",
            },
        )
        return GatewayAttemptRecord(
            backend_outcome=outcome,
            projected_result=projected,
            call_result_pair=pair,
            **values,
        )

    def artifact_refs(self) -> tuple[ArtifactRef, ...]:
        pair_refs = (
            ()
            if self.call_result_pair is None
            else self.call_result_pair.artifact_refs()
        )
        return _unique_b09_artifact_refs(
            (*self.projected_result.artifact_refs(), *pair_refs,
             *(self.attachment_delivery.artifact_refs() if self.attachment_delivery is not None else ()))
        )


class _B09CompactToolAttemptSnapshotFact(WorkbenchV2Contract):
    schema_version: Literal["2.0"] = "2.0"
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    expected_record_sha256: str = Field(pattern=SHA256_PATTERN)
    record: _B09GatewayAttemptRecordBinding
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.record.invocation.execution_id != self.execution_id
            or self.record.invocation.attempt_ref != self.attempt_ref
        ):
            raise ValueError("compact tool Attempt belongs to another execution")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("compact tool Attempt fact digest does not match")
        return self

    @classmethod
    def create(
        cls,
        *,
        execution_id: str,
        attempt_ref: str,
        expected_record_sha256: str,
        record: GatewayAttemptRecord,
    ) -> Self:
        compact = _B09GatewayAttemptRecordBinding.from_record(record)
        values: dict[str, Any] = {
            "schema_version": "2.0",
            "execution_id": execution_id,
            "attempt_ref": attempt_ref,
            "expected_record_sha256": expected_record_sha256,
            "record": compact.model_dump(mode="json"),
        }
        return cls(
            execution_id=execution_id,
            attempt_ref=attempt_ref,
            expected_record_sha256=expected_record_sha256,
            record=compact,
            fact_sha256=canonical_sha256(values),
        )


class _B09ReferencedGatewayAttemptRecordBinding(WorkbenchV2Contract):
    """Mutable v3 Attempt state; immutable authority stays in one B03 artifact."""

    schema_version: Literal["1.0", "2.0"] = "1.0"
    phase: GatewayAttemptPhase
    reservation: ToolBudgetReservationBinding | None = None
    reservation_refusal: ToolBudgetReservationRefusalBinding | None = None
    dispatch: ToolBudgetDispatchBinding | None = None
    backend_request: ToolBackendRequest | None = None
    backend_outcome: _B09BackendOutcomeBinding | None = None
    no_execution_evidence: NoExecutionEvidence | None = None
    projected_result: _B09ProjectedToolResultBinding | None = None
    measurement_binding: UsageMeasurementBinding | None = None
    call_result_pair: _B09ToolCallResultPairBinding | None = None
    previous_unknown_pair_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    attachment_delivery: ToolAttachmentDelivery | None = None
    updated_at_unix_ms: int = Field(ge=0)
    record_revision: int = Field(ge=1)
    record_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if self.attachment_delivery is None:
            data.pop("attachment_delivery", None)
        return data

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        if (self.backend_outcome is None) != (self.projected_result is None):
            raise ValueError("referenced tool Attempt output binding is incomplete")
        if self.call_result_pair is not None and self.projected_result is None:
            raise ValueError("referenced tool Attempt pair lacks its result")
        return self

    @classmethod
    def from_record(cls, record: GatewayAttemptRecord) -> Self:
        outcome = record.backend_outcome
        projected = record.projected_result
        if (outcome is None) != (projected is None):
            raise ToolGatewayConflictError(
                "referenced tool Attempt lacks an authoritative output binding"
            )
        projected_binding = (
            None
            if projected is None
            else _B09ProjectedToolResultBinding.from_projected(projected)
        )
        return cls(
            schema_version=record.record_schema_version,
            phase=record.phase,
            reservation=record.reservation,
            reservation_refusal=record.reservation_refusal,
            dispatch=record.dispatch,
            backend_request=record.backend_request,
            backend_outcome=(
                None
                if outcome is None or projected is None
                else _B09BackendOutcomeBinding.from_outcome(
                    outcome,
                    projected.artifact_bundle.descriptor.artifact,
                )
            ),
            no_execution_evidence=record.no_execution_evidence,
            projected_result=projected_binding,
            measurement_binding=record.measurement_binding,
            call_result_pair=(
                None
                if record.call_result_pair is None or projected is None
                else _B09ToolCallResultPairBinding.from_pair(
                    record.call_result_pair,
                    projected,
                )
            ),
            previous_unknown_pair_ref=record.previous_unknown_pair_ref,
            attachment_delivery=record.attachment_delivery,
            updated_at_unix_ms=record.updated_at_unix_ms,
            record_revision=record.record_revision,
            record_sha256=record.record_sha256,
        )

    def hydrate(
        self,
        reader: TaskExecutionStore,
        execution_id: str,
        authority: _B09ToolAttemptAuthorityArtifact,
    ) -> GatewayAttemptRecord:
        if self.attachment_delivery is not None:
            for artifact in self.attachment_delivery.artifact_refs():
                reader.read_artifact(execution_id, artifact)
        outcome = (
            None
            if self.backend_outcome is None
            else self.backend_outcome.hydrate(reader, execution_id)
        )
        projected = (
            None
            if self.projected_result is None
            else self.projected_result.hydrate(reader, execution_id)
        )
        if self.call_result_pair is not None and projected is None:
            raise ToolGatewayConflictError(
                "referenced tool Attempt pair lacks its hydrated result"
            )
        pair = (
            None
            if self.call_result_pair is None
            else self.call_result_pair.hydrate(reader, execution_id, projected)
        )
        return GatewayAttemptRecord._from_authority(
            authority,
            create_digest=False,
            record_schema_version=self.schema_version,
            phase=self.phase,
            reservation=self.reservation,
            reservation_refusal=self.reservation_refusal,
            dispatch=self.dispatch,
            backend_request=self.backend_request,
            backend_outcome=outcome,
            no_execution_evidence=self.no_execution_evidence,
            projected_result=projected,
            measurement_binding=self.measurement_binding,
            call_result_pair=pair,
            previous_unknown_pair_ref=self.previous_unknown_pair_ref,
            attachment_delivery=self.attachment_delivery,
            updated_at_unix_ms=self.updated_at_unix_ms,
            record_revision=self.record_revision,
            record_sha256=self.record_sha256,
        )

    def artifact_refs(self) -> tuple[ArtifactRef, ...]:
        projected_refs = (
            ()
            if self.projected_result is None
            else self.projected_result.artifact_refs()
        )
        pair_refs = (
            ()
            if self.call_result_pair is None
            else self.call_result_pair.artifact_refs()
        )
        attachment_refs = (
            ()
            if self.attachment_delivery is None
            else self.attachment_delivery.artifact_refs()
        )
        return _unique_b09_artifact_refs(
            (*projected_refs, *pair_refs, *attachment_refs)
        )


class _B09ReferencedToolAttemptSnapshotFact(WorkbenchV2Contract):
    """V3 B09 snapshot whose static authority is held once in B03 artifacts."""

    schema_version: Literal["3.0"] = "3.0"
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    expected_record_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    authority_artifact: ArtifactRef
    record: _B09ReferencedGatewayAttemptRecordBinding
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self, info: ValidationInfo) -> Self:
        if self.authority_artifact.media_type != B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
            raise ValueError("referenced tool Attempt authority media type conflicts")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        set_or_check_digest(
            self, info, "fact_sha256", canonical_sha256(unsigned),
            "referenced tool Attempt fact digest does not match",
        )
        return self

    @classmethod
    def create(
        cls,
        *,
        execution_id: str,
        attempt_ref: str,
        expected_record_sha256: str | None,
        authority_artifact: ArtifactRef,
        record: GatewayAttemptRecord,
    ) -> Self:
        dynamic = _B09ReferencedGatewayAttemptRecordBinding.from_record(record)
        return create_with_digests(
            cls,
            digest_fields=("fact_sha256",),
            execution_id=execution_id,
            attempt_ref=attempt_ref,
            expected_record_sha256=expected_record_sha256,
            authority_artifact=authority_artifact,
            record=dynamic,
        )

    def hydrate(
        self,
        *,
        store: TaskExecutionStore,
        execution_id: str,
        authority_cache: dict[
            tuple[str, str, str, int], _B09ToolAttemptAuthorityArtifact
        ] | None = None,
    ) -> GatewayAttemptRecord:
        authority = _read_b09_tool_attempt_authority(
            store=store,
            execution_id=execution_id,
            artifact=self.authority_artifact,
            authority_cache=authority_cache,
        )
        if (
            authority.execution_id != self.execution_id
            or authority.attempt_ref != self.attempt_ref
            or self.execution_id != execution_id
        ):
            raise ToolGatewayConflictError(
                "referenced tool Attempt authority belongs to another execution"
            )
        return self.record.hydrate(store, execution_id, authority)

    def artifact_refs(self) -> tuple[ArtifactRef, ...]:
        return _unique_b09_artifact_refs(
            (self.authority_artifact, *self.record.artifact_refs())
        )


_B09ToolAttemptSnapshotFact = (
    ToolAttemptSnapshotFact
    | _B09CompactToolAttemptSnapshotFact
    | _B09ReferencedToolAttemptSnapshotFact
)


class ToolTranscriptProjection(WorkbenchV2Contract):
    """Safe, bounded UI projection from one exact terminal B09 Attempt."""

    tool_name: str = Field(min_length=1, max_length=160)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    status: str = Field(min_length=1, max_length=64)
    detail_available: bool
    preview: str | None = Field(default=None, max_length=4_096)
    document_heading: str | None = Field(default=None, max_length=512)
    source_count: int | None = Field(default=None, ge=0)
    direct_read_limitation: str | None = Field(default=None, max_length=2_048)


def _transcript_projection_text(value: object, *, limit: int) -> str | None:
    if value is None:
        return None
    validate_model_projection_payload(value)
    if isinstance(value, str):
        text = value
    else:
        text = json.dumps(
            value,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        )
    text = sanitize_projection_text(text).strip()
    if not text:
        return None
    return text[:limit]


def index_compact_tool_transcript_events(
    *,
    task_store: TaskExecutionStore,
    execution_id: str,
) -> dict[str, tuple[LedgerEvent, ...]]:
    """Index compact B09 snapshot events without hydrating Attempt records."""

    indexed: dict[str, list[LedgerEvent]] = {}
    for transaction in task_store.read_transactions(execution_id):
        for event in transaction.events:
            if event.event_type != "b09.tool_attempt.snapshot":
                continue
            payload = event.payload
            attempt_ref = payload.get("attempt_ref")
            if (
                payload.get("execution_id") != execution_id
                or not isinstance(attempt_ref, str)
            ):
                continue
            indexed.setdefault(attempt_ref, []).append(event)
    return {key: tuple(value) for key, value in indexed.items()}


def read_compact_tool_transcript_projection(
    *,
    task_store: TaskExecutionStore,
    execution_id: str,
    attempt_ref: str,
    expected_owner: AgentExecutionOwner,
    expected_ui_artifact: ArtifactRef,
    expected_projected_result_sha256: str,
    expected_pair_sha256: str,
    indexed_events: tuple[LedgerEvent, ...] | None = None,
    _authority_cache: dict[
        tuple[str, str, str, int], _B09ToolAttemptAuthorityArtifact
    ] | None = None,
) -> ToolTranscriptProjection | None:
    """Read only the compact B09 UI binding for one B05-bound tool Attempt.

    Legacy snapshots and unknown projector shapes deliberately return no detail.
    The function never hydrates a GatewayAttemptRecord or canonical tool payload.
    """

    latest: (
        _B09CompactToolAttemptSnapshotFact
        | _B09ReferencedToolAttemptSnapshotFact
        | None
    ) = None
    referenced_authority_artifact: ArtifactRef | None = None
    events = (
        index_compact_tool_transcript_events(
            task_store=task_store,
            execution_id=execution_id,
        ).get(attempt_ref, ())
        if indexed_events is None
        else indexed_events
    )
    for event in events:
        payload = event.payload
        if (
            event.event_type != "b09.tool_attempt.snapshot"
            or payload.get("execution_id") != execution_id
            or payload.get("attempt_ref") != attempt_ref
        ):
            raise ToolGatewayConflictError(
                "tool transcript index contains a foreign Attempt"
            )
        if event.task_execution_id != execution_id or (
            event.agent_owner != expected_owner.identity.as_ref()
        ):
            raise ToolGatewayConflictError(
                "tool transcript Attempt owner binding conflicts"
            )
        schema_version = payload.get("schema_version")
        if schema_version not in {"2.0", "3.0"}:
            continue
        try:
            fact = _parse_b09_tool_attempt_fact(payload, source=event)
        except ValueError as error:
            raise ToolGatewayConflictError(
                "tool transcript compact fact is invalid"
            ) from error
        if isinstance(fact, _B09CompactToolAttemptSnapshotFact):
            invocation = fact.record.invocation
            if (
                invocation.owner != expected_owner
                or invocation.execution_id != execution_id
                or invocation.attempt_ref != attempt_ref
            ):
                raise ToolGatewayConflictError(
                    "tool transcript compact fact belongs to another owner"
                )
        elif (
            referenced_authority_artifact is not None
            and fact.authority_artifact != referenced_authority_artifact
        ):
            raise ToolGatewayConflictError(
                "tool transcript Attempt rewrote its authority artifact"
            )
        else:
            referenced_authority_artifact = fact.authority_artifact
        latest = fact
    if latest is None:
        return None

    record = latest.record
    projected = record.projected_result
    pair = record.call_result_pair
    if projected is None:
        return None
    if isinstance(latest, _B09CompactToolAttemptSnapshotFact):
        invocation = latest.record.invocation
        descriptor = latest.record.frozen_envelope.descriptor(
            invocation.descriptor_ref
        )
    else:
        authority = _read_b09_tool_attempt_authority(
            store=task_store,
            execution_id=execution_id,
            artifact=latest.authority_artifact,
            authority_cache=_authority_cache,
        )
        invocation = authority.invocation
        if (
            invocation.owner != expected_owner
            or authority.execution_id != execution_id
            or authority.attempt_ref != attempt_ref
        ):
            raise ToolGatewayConflictError(
                "tool transcript referenced authority belongs to another owner"
            )
        descriptor = authority.frozen_envelope.descriptor(
            invocation.descriptor_ref
        )
    ui = projected.artifact_bundle.ui_diagnostic
    if (
        projected.projected_result_sha256 != expected_projected_result_sha256
        or pair is None
        or pair.pair_sha256 != expected_pair_sha256
        or ui.artifact != expected_ui_artifact
    ):
        raise ToolGatewayConflictError(
            "tool transcript terminal binding conflicts"
        )
    encoded = task_store.read_artifact(execution_id, ui.artifact)
    if (
        len(encoded) != ui.projection_size_bytes
        or hashlib.sha256(encoded).hexdigest() != ui.projection_sha256
    ):
        raise ToolGatewayConflictError(
            "tool transcript UI projection failed integrity verification"
        )
    try:
        payload = json.loads(encoded.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ToolGatewayConflictError(
            "tool transcript UI projection is unreadable"
        ) from error
    if not isinstance(payload, dict) or payload.get("surface") != "ui_diagnostic":
        raise ToolGatewayConflictError(
            "tool transcript UI projection shape is invalid"
        )
    if descriptor is None:
        raise ToolGatewayConflictError("tool transcript descriptor is absent")
    status = payload.get("status")
    if not isinstance(status, str) or not status.strip():
        status = projected.result.attempt_state.value

    if descriptor.output_projector_ref == "workbench:v2:deterministic-envelope":
        if payload.get("projection_kind") == "deterministic_secondary":
            return ToolTranscriptProjection(
                tool_name=descriptor.display_name,
                descriptor_ref=descriptor.descriptor_ref,
                status=status[:64],
                detail_available=False,
            )
        return ToolTranscriptProjection(
            tool_name=descriptor.display_name,
            descriptor_ref=descriptor.descriptor_ref,
            status=status[:64],
            detail_available=True,
            preview=_transcript_projection_text(payload.get("preview"), limit=4_096),
        )
    if descriptor.output_projector_ref in {
        "workbench.web-open-projector.v1",
        "workbench.web-search-projector.v1",
    }:
        source_count = payload.get("source_count")
        return ToolTranscriptProjection(
            tool_name=descriptor.display_name,
            descriptor_ref=descriptor.descriptor_ref,
            status=status[:64],
            detail_available=True,
            document_heading=_transcript_projection_text(
                payload.get("document_heading"), limit=512
            ),
            source_count=(source_count if isinstance(source_count, int) and source_count >= 0 else None),
            direct_read_limitation=_transcript_projection_text(
                payload.get("direct_read_limitation"), limit=2_048
            ),
        )
    return ToolTranscriptProjection(
        tool_name=descriptor.display_name,
        descriptor_ref=descriptor.descriptor_ref,
        status=status[:64],
        detail_available=False,
    )


def _parse_b09_tool_attempt_fact(
    payload: Mapping[str, object],
    *, source: object | None = None,
) -> _B09ToolAttemptSnapshotFact:
    if source is not None and source.payload is payload:
        accepted = accepted_domain_payload(source, "b09.tool-attempt.snapshot")
        if accepted is not None:
            return accepted.envelope
    encoded = canonical_json_bytes(payload)
    if payload.get("schema_version") == "1.0":
        fact = ToolAttemptSnapshotFact.model_validate_json(encoded)
    elif payload.get("schema_version") == "2.0":
        fact = _B09CompactToolAttemptSnapshotFact.model_validate_json(encoded)
    elif payload.get("schema_version") == "3.0":
        fact = _B09ReferencedToolAttemptSnapshotFact.model_validate_json(encoded)
    else:
        raise ToolGatewayConflictError("tool Attempt fact schema is unsupported")
    if source is not None and source.payload is payload:
        remember_domain_payload(source, lineage="b09.tool-attempt.snapshot", envelope=fact, body=None)
    return fact


def _b09_authority_artifact_key(
    artifact: ArtifactRef,
) -> tuple[str, str, str, int]:
    return (
        artifact.artifact_ref,
        artifact.sha256,
        artifact.media_type,
        artifact.size_bytes,
    )


class _B09ReferencedAttemptAuthorityArtifact(WorkbenchV2Contract):
    """Attempt-local binding; descriptors live only in the frozen Task catalog."""

    schema_version: Literal["2.0"] = "2.0"
    execution_id: str
    attempt_ref: str
    invocation: ToolGatewayInvocation
    tool_authority: FrozenStepToolAuthority
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)
    b04_effect_receipt: EffectStartReceipt
    authorization: ToolAuthorizationDecision
    effect_start_verification: ToolEffectStartBindingVerification

    def hydrate(self, store, execution_id):
        reference = self.tool_authority.task_catalog_ref
        disclosure_ref = self.tool_authority.step_disclosure_ref
        if (self.execution_id != execution_id or reference is None or disclosure_ref is None
                or reference.execution_id != execution_id):
            raise ToolGatewayConflictError("referenced Attempt catalog belongs to another Task")

        def read_catalog():
            envelope = TaskToolEnvelope.model_validate_json(
                store.read_artifact(execution_id, reference.catalog_artifact),
            )
            if (envelope.execution_id != execution_id
                    or task_tool_catalog_cache_key(envelope) != task_tool_catalog_cache_key(reference)
                    or envelope.envelope_sha256 != reference.envelope_sha256):
                raise ToolGatewayConflictError("referenced Attempt catalog binding conflicts")
            return _AcceptedTaskToolCatalog(envelope, reference.catalog_artifact)

        catalog = _resolve_b09_task_catalog(store, execution_id, reference, read_catalog,
                                            reference.catalog_artifact)
        disclosure = UnifiedToolRegistry.accept_referenced_step_disclosure(
            envelope=catalog.envelope, reference=disclosure_ref,
        )
        return _B09ToolAttemptAuthorityArtifact(
            execution_id=self.execution_id, attempt_ref=self.attempt_ref,
            invocation=self.invocation, frozen_envelope=catalog.envelope,
            frozen_disclosure=disclosure, descriptor_sha256=self.descriptor_sha256,
            b04_effect_receipt=self.b04_effect_receipt, authorization=self.authorization,
            effect_start_verification=self.effect_start_verification,
        )


def _resolve_b09_task_catalog(store, execution_id, reference, builder, artifact=None):
    cached = getattr(store, "_cached_live_value", None)
    if not callable(cached):
        return builder()
    cell = cached(execution_id, "tool-authority.task-envelope.v2", "current",
                  _AcceptedTaskToolCatalogCell, immutable=True)
    if type(cell) is not _AcceptedTaskToolCatalogCell:
        raise ToolGatewayConflictError("Task catalog owner has another type")
    catalog = cell.resolve(key=task_tool_catalog_cache_key(reference),
                           artifact=artifact, builder=builder)
    if (catalog.envelope.execution_id != execution_id
            or catalog.envelope.envelope_sha256 != reference.envelope_sha256):
        raise ToolGatewayConflictError("Task catalog differs from frozen Attempt authority")
    return catalog


def _reference_b09_tool_attempt_authority(store, execution_id, authority):
    envelope = authority.frozen_envelope

    def persist_catalog():
        artifact = store.put_artifact(execution_id, canonical_json_bytes(envelope),
                                      media_type=TASK_TOOL_CATALOG_MEDIA_TYPE)
        return _AcceptedTaskToolCatalog(envelope, artifact)

    catalog = _resolve_b09_task_catalog(store, execution_id, envelope, persist_catalog)
    return _B09ReferencedAttemptAuthorityArtifact(
        execution_id=authority.execution_id, attempt_ref=authority.attempt_ref,
        invocation=authority.invocation,
        tool_authority=FrozenStepToolAuthority.from_runtime(
            task_envelope=catalog.envelope, step_disclosure=authority.frozen_disclosure,
            catalog_artifact=catalog.artifact,
        ),
        descriptor_sha256=authority.descriptor_sha256,
        b04_effect_receipt=authority.b04_effect_receipt, authorization=authority.authorization,
        effect_start_verification=authority.effect_start_verification,
    )


def _read_b09_tool_attempt_authority(
    *,
    store: TaskExecutionStore,
    execution_id: str,
    artifact: ArtifactRef,
    authority_cache: dict[
        tuple[str, str, str, int], _B09ToolAttemptAuthorityArtifact
    ] | None = None,
) -> _B09ToolAttemptAuthorityArtifact:
    if artifact.media_type != B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE:
        raise ToolGatewayConflictError(
            "referenced tool Attempt authority has another media type"
        )
    key = _b09_authority_artifact_key(artifact)
    cached = None if authority_cache is None else authority_cache.get(key)
    if cached is not None:
        if type(cached) is not _B09ToolAttemptAuthorityArtifact:
            raise ToolGatewayConflictError(
                "referenced tool Attempt authority cache has another type"
            )
        return cached

    def read_and_validate() -> _B09ToolAttemptAuthorityArtifact:
        try:
            encoded = store.read_artifact(execution_id, artifact)
            if json.loads(encoded).get("schema_version") == "2.0":
                return _B09ReferencedAttemptAuthorityArtifact.model_validate_json(encoded).hydrate(
                    store, execution_id,
                )
            return _B09ToolAttemptAuthorityArtifact.model_validate_json(
                encoded
            )
        except ValueError as error:
            raise ToolGatewayConflictError(
                "referenced tool Attempt authority is unreadable"
            ) from error

    cached_live_value = getattr(store, "_cached_live_value", None)
    authority = (
        read_and_validate()
        if not callable(cached_live_value)
        else cached_live_value(
            execution_id,
            _B09_TOOL_ATTEMPT_AUTHORITY_CACHE_NAMESPACE,
            artifact,
            read_and_validate,
            immutable=True,
        )
    )
    if type(authority) is not _B09ToolAttemptAuthorityArtifact:
        raise ToolGatewayConflictError(
            "referenced tool Attempt authority cache has another type"
        )
    if authority_cache is not None:
        authority_cache[key] = authority
    return authority


def _seed_b09_tool_attempt_authority(
    *,
    store: TaskExecutionStore,
    execution_id: str,
    artifact: ArtifactRef,
    authority: _B09ToolAttemptAuthorityArtifact,
) -> None:
    """Publish a just-written static body to the current epoch's immutable cache."""

    if (
        artifact.media_type != B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE
        or authority.execution_id != execution_id
    ):
        raise ToolGatewayConflictError(
            "referenced tool Attempt authority seed is inconsistent"
        )
    cached_live_value = getattr(store, "_cached_live_value", None)
    if not callable(cached_live_value):
        return
    cached = cached_live_value(
        execution_id,
        _B09_TOOL_ATTEMPT_AUTHORITY_CACHE_NAMESPACE,
        artifact,
        lambda: authority,
        immutable=True,
    )
    if type(cached) is not _B09ToolAttemptAuthorityArtifact:
        raise ToolGatewayConflictError(
            "referenced tool Attempt authority cache has another type"
        )


def _b09_referenced_authority_artifact(
    fact: _B09ToolAttemptSnapshotFact,
) -> ArtifactRef | None:
    return (
        fact.authority_artifact
        if isinstance(fact, _B09ReferencedToolAttemptSnapshotFact)
        else None
    )


def _hydrate_b09_tool_attempt_fact(
    fact: _B09ToolAttemptSnapshotFact,
    *,
    store: TaskExecutionStore,
    execution_id: str,
    authority_cache: dict[
        tuple[str, str, str, int], _B09ToolAttemptAuthorityArtifact
    ] | None = None,
    source: object | None = None,
) -> GatewayAttemptRecord:
    if source is not None:
        accepted = accepted_domain_payload(source, "b09.tool-attempt.snapshot")
        if accepted is not None and accepted.envelope is fact and accepted.body is not None:
            if accepted.body.invocation.execution_id != execution_id:
                raise ToolGatewayConflictError("accepted tool Attempt belongs to another Task")
            return accepted.body
    if isinstance(fact, ToolAttemptSnapshotFact):
        if fact.record.attachment_delivery is not None:
            for artifact in fact.record.attachment_delivery.artifact_refs():
                store.read_artifact(execution_id, artifact)
        return fact.record
    if isinstance(fact, _B09CompactToolAttemptSnapshotFact):
        return fact.record.hydrate(store, execution_id)
    return fact.hydrate(
        store=store,
        execution_id=execution_id,
        authority_cache=authority_cache,
    )


__all__ = [
    "B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE",
    "_B09CompactToolAttemptSnapshotFact",
    "_B09ReferencedToolAttemptSnapshotFact",
    "_B09ToolAttemptAuthorityArtifact",
    "_B09ToolAttemptSnapshotFact",
    "_b09_referenced_authority_artifact",
    "_hydrate_b09_tool_attempt_fact",
    "_parse_b09_tool_attempt_fact",
    "_read_b09_tool_attempt_authority",
    "_seed_b09_tool_attempt_authority",
    "ToolTranscriptProjection",
    "index_compact_tool_transcript_events",
    "read_compact_tool_transcript_projection",
]
