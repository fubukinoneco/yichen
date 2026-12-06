from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum
from typing import Annotated, Any, Literal, Self

from pydantic import Field, JsonValue, ValidationInfo, model_serializer, model_validator

from ..artifacts import ArtifactEncoding
from ..contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    WorkbenchV2Contract,
    canonical_json_bytes,
)
from ..lifecycle import EffectStartReceipt
from ..tool_artifacts import (
    CanonicalArtifactCommitReadback,
    ToolAttachmentDelivery,
    attachment_delivery_evidence_payload,
    attachment_delivery_facts,
)
from ..measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
    ToolBudgetSettlementBinding,
    UsageMeasurementBinding,
)
from .descriptors import canonical_tool_sha256 as canonical_sha256
from .registry import StepToolDisclosure, TaskToolEnvelope
from .result_projection import ProjectedToolResult


TOOL_GATEWAY_SCHEMA_VERSION: Literal["1.0"] = "1.0"
SHA256_PATTERN = r"^[0-9a-f]{64}$"
TOOL_ATTEMPT_SNAPSHOT_EVENT = "b09.tool_attempt.snapshot"


@dataclass(frozen=True, slots=True)
class _AttemptConstruction:
    create_digest: bool
    authority: GatewayAttemptAuthority | None = None


@dataclass(frozen=True, slots=True)
class _BackendDigestCreation:
    target: ToolBackendRequest | ToolBackendOutcome


_ATTEMPT_AUTHORITY_FIELDS = (
    "invocation", "frozen_envelope", "frozen_disclosure", "descriptor_sha256",
    "b04_effect_receipt", "authorization", "effect_start_verification",
)
_ATTEMPT_STATE_FIELDS = frozenset({
    "phase", "reservation", "reservation_refusal", "dispatch", "backend_request",
    "backend_outcome", "no_execution_evidence", "projected_result",
    "measurement_binding", "call_result_pair", "previous_unknown_pair_ref",
    "attachment_delivery",
})


class ToolGatewayError(RuntimeError):
    code = "llm.workbench.v2.tool_gateway_error"


class ToolGatewayDormantError(ToolGatewayError):
    code = "llm.workbench.v2.tool_gateway_dormant"


class ToolGatewayConflictError(ToolGatewayError):
    code = "llm.workbench.v2.tool_gateway_conflict"


class ToolGatewayInjectedCrash(ToolGatewayError):
    code = "llm.workbench.v2.tool_gateway_injected_crash"


class GatewayAttemptPhase(StrEnum):
    REQUESTED = "requested"
    RESERVATION_REFUSED = "reservation_refused"
    RESERVED = "reserved"
    DISPATCH_CLAIMED = "dispatch_claimed"
    EXECUTING = "executing"
    RESULT_COMMITTED = "result_committed"
    OUTCOME_UNKNOWN = "outcome_unknown"
    TERMINAL = "terminal"


class NoExecutionEvidenceKind(StrEnum):
    BUDGET_RESERVATION_REFUSED = "budget_reservation_refused"
    POLICY_REJECTED = "policy_rejected"
    CANCELLED_BEFORE_PHYSICAL_DISPATCH = (
        "cancelled_before_physical_dispatch"
    )
    BACKEND_FAILURE_BEFORE_PHYSICAL_DISPATCH = (
        "backend_failure_before_physical_dispatch"
    )
    BACKEND_CONFIRMED_NOT_STARTED = "backend_confirmed_not_started"


class ToolGatewayInvocation(WorkbenchV2Contract):
    """Controller-owned immutable call identity; no display name is a key."""

    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    owner: AgentExecutionOwner
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    call_ref: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    task_envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    step_disclosure_sha256: str = Field(pattern=SHA256_PATTERN)
    arguments: dict[str, JsonValue]
    source_artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=32)
    idempotency_key: str = Field(min_length=1, max_length=192)
    effect_intent_ref: str = Field(min_length=1, max_length=192)
    effect_intent_sha256: str = Field(pattern=SHA256_PATTERN)
    effect_authorization_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    requested_at_unix_ms: int = Field(ge=0)
    request_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_invocation(self) -> Self:
        if self.owner.task_execution_id != self.execution_id:
            raise ValueError("tool owner belongs to another TaskExecution")
        if self.source_artifacts != tuple(
            sorted(
                set(self.source_artifacts),
                key=lambda item: (
                    item.artifact_ref,
                    item.sha256,
                    item.media_type,
                    item.size_bytes,
                ),
            )
        ):
            raise ValueError("tool source artifact fence must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"request_sha256"})
        if canonical_sha256(unsigned) != self.request_sha256:
            raise ValueError("tool gateway invocation digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": TOOL_GATEWAY_SCHEMA_VERSION, **values}
        payload["source_artifacts"] = tuple(payload.get("source_artifacts", ()))
        payload["request_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ToolAuthorizationDecision(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    attempt_ref: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    allowed: bool
    policy_ref: str = Field(min_length=1, max_length=192)
    reason_code: str = Field(min_length=1, max_length=192)
    decision_receipt_ref: str = Field(min_length=1, max_length=192)
    decision_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_decision(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"decision_sha256"})
        if canonical_sha256(unsigned) != self.decision_sha256:
            raise ValueError("tool authorization decision digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": TOOL_GATEWAY_SCHEMA_VERSION, **values}
        payload["decision_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ToolBackendRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    call_ref: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)
    arguments: dict[str, JsonValue]
    source_artifacts: tuple[ArtifactRef, ...] = Field(default=(), max_length=32)
    idempotency_key: str = Field(min_length=1, max_length=192)
    effect_receipt_ref: str = Field(min_length=1, max_length=192)
    effect_receipt_sha256: str = Field(pattern=SHA256_PATTERN)
    timeout_ms: int = Field(ge=1, le=3_600_000)
    deadline_unix_ms: int = Field(ge=1)
    request_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_request(self, info: ValidationInfo) -> Self:
        if self.source_artifacts != tuple(
            sorted(
                set(self.source_artifacts),
                key=lambda item: (
                    item.artifact_ref,
                    item.sha256,
                    item.media_type,
                    item.size_bytes,
                ),
            )
        ):
            raise ValueError("tool source artifact fence must be sorted and unique")
        unsigned = self.model_dump(mode="json", exclude={"request_sha256"})
        digest = canonical_sha256(unsigned)
        if type(info.context) is _BackendDigestCreation and info.context.target is self:
            object.__setattr__(self, "request_sha256", digest)
        elif digest != self.request_sha256:
            raise ValueError("tool backend request digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": TOOL_GATEWAY_SCHEMA_VERSION, **values}
        payload.setdefault("source_artifacts", ())
        payload["request_sha256"] = "0" * 64
        target = cls.__new__(cls)
        return cls.__pydantic_validator__.validate_python(
            payload, self_instance=target, context=_BackendDigestCreation(target),
        )


class ToolBackendOutcome(WorkbenchV2Contract):
    """Trusted adapter output, including lossless cumulative measurement."""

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
    payload: JsonValue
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
    def validate_outcome(self, info: ValidationInfo) -> Self:
        if any(item.attempt_ref != self.attempt_ref for item in self.canonical_artifact_commits):
            raise ValueError("backend artifact commit belongs to another Attempt")
        if self.state not in {
            ToolAttemptState.REJECTED,
            ToolAttemptState.FAILED,
            ToolAttemptState.SUCCEEDED,
            ToolAttemptState.CANCELLED,
            ToolAttemptState.OUTCOME_UNKNOWN,
        }:
            raise ValueError("tool outcome state is not terminal")
        if self.state is ToolAttemptState.REJECTED and (
            self.executed is not False
            or self.effect is not False
            or not any(
                item.source_kind is MeasurementSourceKind.LOCAL_NO_EXECUTION
                for item in self.measurement_provenance
            )
        ):
            raise ValueError(
                "policy rejection requires trusted local no-execution evidence"
            )
        if self.state is ToolAttemptState.OUTCOME_UNKNOWN:
            if (
                self.outcome_known
                or self.executed is not None
                or self.effect is not None
                or self.responsibility_receipt_ref is None
                or self.receipt_ref != self.responsibility_receipt_ref
            ):
                raise ValueError("unknown backend outcome lacks responsibility")
        elif not self.outcome_known or self.responsibility_receipt_ref is not None:
            raise ValueError("known backend outcome has inconsistent ownership")
        if (
            self.state is ToolAttemptState.OUTCOME_UNKNOWN
            and self.measurement_responsibility_receipt_ref
            != self.responsibility_receipt_ref
        ):
            raise ValueError(
                "unknown outcome must retain one business/measurement owner"
            )
        measurement_unknown = bool(self.cumulative_usage.unknown_dimensions())
        if measurement_unknown != (
            self.measurement_responsibility_receipt_ref is not None
        ):
            raise ValueError(
                "unknown measurement dimensions require exact responsibility"
            )
        if any(
            item.attempt_ref != self.attempt_ref
            for item in self.measurement_provenance
        ):
            raise ValueError("backend measurement belongs to another Attempt")
        unsigned = self.model_dump(mode="json", exclude={"outcome_sha256"})
        digest = canonical_sha256(unsigned)
        if type(info.context) is _BackendDigestCreation and info.context.target is self:
            object.__setattr__(self, "outcome_sha256", digest)
        elif digest != self.outcome_sha256:
            raise ValueError("tool backend outcome digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": TOOL_GATEWAY_SCHEMA_VERSION, **values}
        if not payload.get("canonical_artifact_commits"):
            payload.pop("canonical_artifact_commits", None)
        payload["outcome_sha256"] = "0" * 64
        target = cls.__new__(cls)
        return cls.__pydantic_validator__.validate_python(
            payload, self_instance=target, context=_BackendDigestCreation(target),
        )


class ToolBudgetReservationBinding(WorkbenchV2Contract):
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=SHA256_PATTERN)


class ToolBudgetReservationRefusalBinding(WorkbenchV2Contract):
    """Opaque B06 refusal proof; no B09 caller can manufacture a reservation."""

    attempt_ref: str = Field(min_length=1, max_length=192)
    refusal_ref: str = Field(min_length=1, max_length=192)
    reason_code: Literal[
        "budget_mode_closed",
        "insufficient_soft_capacity",
        "root_capacity_unknown",
        "insufficient_root_capacity",
    ]
    retryable: bool
    reservation_request_sha256: str = Field(pattern=SHA256_PATTERN)
    task_envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)
    budget_policy_sha256: str = Field(pattern=SHA256_PATTERN)
    management_registry_sha256: str = Field(pattern=SHA256_PATTERN)
    profile_ref: str = Field(min_length=1, max_length=192)
    attempt_profile_sha256: str = Field(pattern=SHA256_PATTERN)
    b06_failure_sha256: str = Field(pattern=SHA256_PATTERN)
    refusal_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_refusal(self) -> Self:
        if self.retryable != (
            self.reason_code == "insufficient_soft_capacity"
        ):
            raise ValueError("only soft-capacity refusal can be retried")
        unsigned = self.model_dump(mode="json", exclude={"refusal_sha256"})
        if canonical_sha256(unsigned) != self.refusal_sha256:
            raise ValueError("tool reservation refusal digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = dict(values)
        payload["refusal_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


class ToolBudgetReservationGranted(WorkbenchV2Contract):
    kind: Literal["granted"] = "granted"
    reservation: ToolBudgetReservationBinding


class ToolBudgetReservationRefused(WorkbenchV2Contract):
    kind: Literal["refused"] = "refused"
    refusal: ToolBudgetReservationRefusalBinding


ToolBudgetReservationDecision = Annotated[
    ToolBudgetReservationGranted | ToolBudgetReservationRefused,
    Field(discriminator="kind"),
]


class ToolBudgetDispatchBinding(WorkbenchV2Contract):
    dispatch_ref: str = Field(min_length=1, max_length=192)
    dispatch_sha256: str = Field(pattern=SHA256_PATTERN)
    effect_receipt_ref: str = Field(min_length=1, max_length=192)


class NoExecutionEvidence(WorkbenchV2Contract):
    evidence_ref: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    evidence_kind: NoExecutionEvidenceKind
    reason_code: str = Field(min_length=1, max_length=192)
    authorization_decision_sha256: str = Field(pattern=SHA256_PATTERN)
    b04_effect_receipt_ref: str = Field(min_length=1, max_length=192)
    backend_outcome_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    reservation_refusal_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    created_at_unix_ms: int = Field(ge=0)
    evidence_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_evidence(self) -> Self:
        backend_confirmed = (
            self.evidence_kind
            is NoExecutionEvidenceKind.BACKEND_CONFIRMED_NOT_STARTED
        )
        reservation_refused = (
            self.evidence_kind
            is NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED
        )
        if backend_confirmed != (self.backend_outcome_sha256 is not None):
            raise ValueError(
                "no-execution evidence lacks its exact proof boundary"
            )
        if reservation_refused != (
            self.reservation_refusal_sha256 is not None
        ):
            raise ValueError(
                "budget-refusal evidence lacks its exact B06 proof"
            )
        unsigned = self.model_dump(mode="json", exclude={"evidence_sha256"})
        if canonical_sha256(unsigned) != self.evidence_sha256:
            raise ValueError("no-execution evidence digest does not match")
        return self


class ToolEffectStartBindingVerification(WorkbenchV2Contract):
    """Protected B04/B05 evidence authorizing one exact backend request."""

    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    verifier_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    descriptor_ref: str = Field(min_length=1, max_length=192)
    task_envelope_sha256: str = Field(pattern=SHA256_PATTERN)
    step_disclosure_sha256: str = Field(pattern=SHA256_PATTERN)
    arguments_sha256: str = Field(pattern=SHA256_PATTERN)
    tool_request_sha256: str = Field(pattern=SHA256_PATTERN)
    effect_intent_ref: str = Field(min_length=1, max_length=192)
    effect_intent_sha256: str = Field(pattern=SHA256_PATTERN)
    authorization_decision_sha256: str = Field(pattern=SHA256_PATTERN)
    authorization_payload_sha256: str = Field(pattern=SHA256_PATTERN)
    b04_effect_request_sha256: str = Field(pattern=SHA256_PATTERN)
    b04_effect_receipt_ref: str = Field(min_length=1, max_length=192)
    b04_effect_receipt_sha256: str = Field(pattern=SHA256_PATTERN)
    idempotency_key: str = Field(min_length=1, max_length=192)
    verification_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_verification(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("tool effect-start verification digest does not match")
        return self


class ToolSettledAccounting(WorkbenchV2Contract):
    kind: Literal["settled"] = "settled"
    measurement_binding: UsageMeasurementBinding
    settlement: ToolBudgetSettlementBinding

    @model_validator(mode="after")
    def validate_accounting(self) -> Self:
        if (
            self.settlement.reservation_id
            != self.measurement_binding.reservation_id
        ):
            raise ValueError("settlement belongs to another reservation")
        return self


class ToolReservationRefusedAccounting(WorkbenchV2Contract):
    kind: Literal["reservation_refused"] = "reservation_refused"
    refusal: ToolBudgetReservationRefusalBinding


ToolCallAccounting = Annotated[
    ToolSettledAccounting | ToolReservationRefusedAccounting,
    Field(discriminator="kind"),
]


class ToolCallResultPair(WorkbenchV2Contract):
    call_ref: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=SHA256_PATTERN)
    projected_result: ProjectedToolResult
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

    @property
    def measurement_binding(self) -> UsageMeasurementBinding | None:
        if isinstance(self.accounting, ToolSettledAccounting):
            return self.accounting.measurement_binding
        return None

    @property
    def settlement(self) -> ToolBudgetSettlementBinding | None:
        if isinstance(self.accounting, ToolSettledAccounting):
            return self.accounting.settlement
        return None

    @property
    def reservation_refusal(self) -> ToolBudgetReservationRefusalBinding | None:
        if isinstance(self.accounting, ToolReservationRefusedAccounting):
            return self.accounting.refusal
        return None

    @model_validator(mode="after")
    def validate_pair(self) -> Self:
        result = self.projected_result.result
        if result.tool_attempt_id != self.attempt_ref:
            raise ValueError("call/result pair does not close one exact Attempt")
        if isinstance(self.accounting, ToolSettledAccounting):
            if (
                self.accounting.measurement_binding.attempt_ref
                != self.attempt_ref
                or self.accounting.measurement_binding.result_sha256
                != self.projected_result.projected_result_sha256
            ):
                raise ValueError(
                    "settled call/result pair has foreign measurement facts"
                )
        elif (
            self.accounting.refusal.attempt_ref != self.attempt_ref
            or result.attempt_state is not ToolAttemptState.REJECTED
            or result.executed is not False
            or result.effect is not False
            or self.no_execution_evidence is None
            or self.no_execution_evidence.evidence_kind
            is not NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED
            or self.no_execution_evidence.reservation_refusal_sha256
            != self.accounting.refusal.refusal_sha256
            or self.reconciliation_of_pair_ref is not None
        ):
            raise ValueError("reservation-refused pair lacks exact refusal facts")
        if (result.executed is False) != (self.no_execution_evidence is not None):
            raise ValueError("no-execution evidence does not match terminal result")
        unsigned = self.model_dump(mode="json", exclude={"pair_sha256"})
        if canonical_sha256(unsigned) != self.pair_sha256:
            raise ValueError("tool call/result pair digest does not match")
        return self


class GatewayAttemptAuthority(WorkbenchV2Contract):
    """One accepted owner of an Attempt's unchanging execution authority."""

    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    invocation: ToolGatewayInvocation
    frozen_envelope: TaskToolEnvelope
    frozen_disclosure: StepToolDisclosure
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)
    b04_effect_receipt: EffectStartReceipt
    authorization: ToolAuthorizationDecision
    effect_start_verification: ToolEffectStartBindingVerification

    @model_validator(mode="after")
    def validate_authority(self) -> Self:
        descriptor = self.frozen_envelope.descriptor(self.invocation.descriptor_ref)
        if (
            self.execution_id != self.invocation.execution_id
            or self.attempt_ref != self.invocation.attempt_ref
            or self.frozen_envelope.execution_id != self.execution_id
            or self.frozen_envelope.generation != self.invocation.generation
            or self.frozen_envelope.envelope_sha256 != self.invocation.task_envelope_sha256
            or self.frozen_disclosure.execution_id != self.execution_id
            or self.frozen_disclosure.generation != self.invocation.generation
            or self.frozen_disclosure.step_id != self.invocation.step_id
            or self.frozen_disclosure.envelope_sha256 != self.frozen_envelope.envelope_sha256
            or self.frozen_disclosure.disclosure_sha256 != self.invocation.step_disclosure_sha256
            or descriptor is None
            or descriptor.descriptor_sha256 != self.descriptor_sha256
            or descriptor.descriptor_ref not in self.frozen_disclosure.descriptor_refs
            or self.effect_start_verification.execution_id != self.execution_id
            or self.effect_start_verification.attempt_ref != self.attempt_ref
            or self.effect_start_verification.b04_effect_receipt_sha256
            != canonical_sha256(self.b04_effect_receipt)
            or self.effect_start_verification.authorization_decision_sha256
            != self.authorization.decision_sha256
        ):
            raise ValueError("gateway Attempt authority snapshot is inconsistent")
        return self

    @classmethod
    def from_record(cls, record: GatewayAttemptRecord) -> Self:
        return record.authority


class GatewayAttemptRecord(WorkbenchV2Contract):
    record_schema_version: Literal["1.0", "2.0"] = "1.0"
    invocation: ToolGatewayInvocation
    frozen_envelope: TaskToolEnvelope
    frozen_disclosure: StepToolDisclosure
    descriptor_sha256: str = Field(pattern=SHA256_PATTERN)
    b04_effect_receipt: EffectStartReceipt
    authorization: ToolAuthorizationDecision
    effect_start_verification: ToolEffectStartBindingVerification
    phase: GatewayAttemptPhase
    reservation: ToolBudgetReservationBinding | None = None
    reservation_refusal: ToolBudgetReservationRefusalBinding | None = None
    dispatch: ToolBudgetDispatchBinding | None = None
    backend_request: ToolBackendRequest | None = None
    backend_outcome: ToolBackendOutcome | None = None
    no_execution_evidence: NoExecutionEvidence | None = None
    projected_result: ProjectedToolResult | None = None
    measurement_binding: UsageMeasurementBinding | None = None
    call_result_pair: ToolCallResultPair | None = None
    previous_unknown_pair_ref: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
    )
    attachment_delivery: ToolAttachmentDelivery | None = None
    updated_at_unix_ms: int = Field(ge=0)
    record_revision: int = Field(ge=1)
    record_sha256: str = Field(pattern=SHA256_PATTERN)

    @property
    def authority(self) -> GatewayAttemptAuthority:
        return self.__dict__["_runtime_attempt_authority"]

    @model_serializer(mode="wrap")
    def preserve_legacy_shape(self, handler):
        data = handler(self)
        if self.record_schema_version == "1.0":
            data.pop("record_schema_version", None)
        if self.attachment_delivery is None:
            data.pop("attachment_delivery", None)
        return data

    @model_validator(mode="after")
    def validate_record(self, info: ValidationInfo) -> Self:
        context = info.context
        authority = context.authority if type(context) is _AttemptConstruction else None
        if authority is None:
            authority = GatewayAttemptAuthority(
                execution_id=self.invocation.execution_id,
                attempt_ref=self.invocation.attempt_ref,
                **{name: getattr(self, name) for name in _ATTEMPT_AUTHORITY_FIELDS},
            )
        elif type(authority) is not GatewayAttemptAuthority or any(
            getattr(self, name) is not getattr(authority, name)
            and getattr(self, name) != getattr(authority, name)
            for name in _ATTEMPT_AUTHORITY_FIELDS
        ):
            raise ValueError("Attempt state belongs to another static authority")
        object.__setattr__(self, "_runtime_attempt_authority", authority)
        descriptor = self.frozen_envelope.descriptor(
            self.invocation.descriptor_ref
        )
        if self.phase is GatewayAttemptPhase.REQUESTED:
            if self.reservation is not None or self.reservation_refusal is not None:
                raise ValueError("requested Attempt already has a budget decision")
        elif (self.reservation is None) == (self.reservation_refusal is None):
            raise ValueError("advanced Attempt requires exactly one budget decision")
        if self.reservation_refusal is not None and (
            self.reservation_refusal.attempt_ref
            != self.invocation.attempt_ref
            or self.reservation_refusal.task_envelope_sha256
            != self.invocation.task_envelope_sha256
            or self.reservation_refusal.descriptor_sha256
            != self.descriptor_sha256
            or self.reservation_refusal.management_registry_sha256
            != self.frozen_envelope.management_registry_sha256
        ):
            raise ValueError("tool reservation refusal belongs to another authority")
        if self.phase is GatewayAttemptPhase.RESERVATION_REFUSED and (
            self.reservation_refusal is None
            or self.dispatch is not None
            or self.backend_request is not None
            or self.backend_outcome is not None
            or self.projected_result is not None
            or self.measurement_binding is not None
            or self.call_result_pair is not None
        ):
            raise ValueError("reservation-refused Attempt carries execution facts")
        if self.reservation_refusal is not None and (
            self.dispatch is not None
            or self.backend_request is not None
            or self.measurement_binding is not None
        ):
            raise ValueError("reservation-refused Attempt cannot claim execution accounting")
        if self.dispatch is not None and self.backend_request is None:
            raise ValueError("tool dispatch lacks its exact backend request")
        if self.phase in {
            GatewayAttemptPhase.RESULT_COMMITTED,
            GatewayAttemptPhase.OUTCOME_UNKNOWN,
            GatewayAttemptPhase.TERMINAL,
        } and (
            self.backend_outcome is None
            or self.projected_result is None
            or (
                self.reservation_refusal is None
                and self.measurement_binding is None
            )
        ):
            raise ValueError("terminalizing Attempt lacks result/measurement facts")
        if self.backend_outcome is not None and (
            self.backend_outcome.attempt_ref != self.invocation.attempt_ref
            or self.projected_result is not None
            and self.projected_result.result.attempt_state
            is not self.backend_outcome.state
        ):
            raise ValueError("gateway Attempt backend outcome is foreign")
        if self.phase in {
            GatewayAttemptPhase.OUTCOME_UNKNOWN,
            GatewayAttemptPhase.TERMINAL,
        } and self.call_result_pair is None:
            raise ValueError("closed tool Attempt lacks its durable call/result pair")
        if self.call_result_pair is not None:
            if self.reservation_refusal is not None:
                if self.call_result_pair.reservation_refusal != self.reservation_refusal:
                    raise ValueError("terminal pair lost its reservation refusal")
            elif self.call_result_pair.settlement is None:
                raise ValueError("reserved Attempt lacks settlement accounting")
        delivery = self.attachment_delivery
        if delivery is not None:
            if self.phase not in {
                GatewayAttemptPhase.EXECUTING, GatewayAttemptPhase.RESULT_COMMITTED,
                GatewayAttemptPhase.OUTCOME_UNKNOWN, GatewayAttemptPhase.TERMINAL,
            } or self.dispatch is None or self.backend_request is None or self.reservation is None:
                raise ValueError("attachment delivery lacks its physical Attempt claim")
            if any(proof.attempt_ref != self.invocation.attempt_ref for proof in delivery.readbacks()):
                raise ValueError("attachment delivery belongs to another Attempt")
            for item in delivery.acknowledgments:
                ack = item.ack
                if (
                    ack.attempt_ref != self.invocation.attempt_ref
                    or ack.idempotency_key != self.invocation.idempotency_key
                    or (ack.package_id, ack.package_version, ack.package_digest, ack.handler_ref)
                    != (descriptor.origin.package_id, descriptor.origin.package_version,
                        descriptor.origin.package_digest, descriptor.origin.package_handler_ref)
                ):
                    raise ValueError("attachment ACK names another frozen package or Attempt")
            if self.phase in {GatewayAttemptPhase.RESULT_COMMITTED, GatewayAttemptPhase.TERMINAL}:
                evidence = delivery.final_evidence_artifact
                if evidence is None and self.backend_outcome.canonical_artifact_commits != delivery.readbacks():
                    raise ValueError("Attempt result dropped its durable attachment readbacks")
                if not delivery.complete() and (
                    self.backend_outcome.state is not ToolAttemptState.OUTCOME_UNKNOWN
                    or not self.backend_outcome.cumulative_usage.unknown_dimensions()
                ):
                    raise ValueError("unfinished attachment delivery lost its unknown responsibility")
                if self.phase is GatewayAttemptPhase.TERMINAL and evidence is None:
                    payload = self.backend_outcome.model_dump(mode="json")["payload"]
                    if not isinstance(payload, dict) or payload.get("workbench_attachment_delivery") != attachment_delivery_facts(delivery):
                        raise ValueError("terminal result dropped its latest attachment delivery facts")
            evidence = delivery.final_evidence_artifact
            if evidence is not None:
                pair = self.call_result_pair
                if (
                    self.phase not in {GatewayAttemptPhase.OUTCOME_UNKNOWN, GatewayAttemptPhase.TERMINAL}
                    or pair is None or pair.settlement is None
                    or pair.settlement.terminal_state != "unknown_liability"
                    or pair.projected_result.lossless_measurement.artifact_bytes.value is not None
                    or self.backend_outcome.state is not ToolAttemptState.OUTCOME_UNKNOWN
                    or any(proof not in delivery.readbacks() for proof in self.backend_outcome.canonical_artifact_commits)
                ):
                    raise ValueError("terminal attachment evidence lacks its original unknown artifact liability")
                payload = attachment_delivery_evidence_payload(self)
                digest = canonical_sha256(payload)
                if (
                    evidence.artifact_ref != f"artifact:{digest}" or evidence.sha256 != digest
                    or evidence.media_type != "application/json"
                    or evidence.size_bytes != len(canonical_json_bytes(payload))
                ):
                    raise ValueError("terminal attachment evidence differs from its durable facts")
        excluded = {"record_sha256"}
        if self.record_schema_version == "2.0":
            excluded.update(_ATTEMPT_AUTHORITY_FIELDS)
        unsigned = self.model_dump(mode="json", exclude=excluded)
        if self.record_schema_version == "2.0":
            unsigned["authority_sha256"] = canonical_sha256(self.authority)
        digest = canonical_sha256(unsigned)
        if type(context) is _AttemptConstruction and context.create_digest:
            object.__setattr__(self, "record_sha256", digest)
        elif digest != self.record_sha256:
            raise ValueError("gateway Attempt record digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = dict(values)
        payload["record_schema_version"] = "2.0"
        payload.setdefault("reservation_refusal", None)
        if payload.get("attachment_delivery") is None:
            payload.pop("attachment_delivery", None)
        payload["record_sha256"] = "0" * 64
        return cls.model_validate(payload, context=_AttemptConstruction(create_digest=True))

    @classmethod
    def _from_authority(
        cls,
        authority: GatewayAttemptAuthority,
        *,
        create_digest: bool,
        **values: Any,
    ) -> Self:
        if any(name in values for name in _ATTEMPT_AUTHORITY_FIELDS):
            raise ValueError("Attempt state cannot replace its static authority")
        authority = GatewayAttemptAuthority.model_validate(authority)
        payload = {name: getattr(authority, name) for name in _ATTEMPT_AUTHORITY_FIELDS}
        payload.update(values)
        if create_digest:
            payload["record_schema_version"] = "2.0"
            payload["record_sha256"] = "0" * 64
        return cls.model_validate(
            payload,
            context=_AttemptConstruction(create_digest=create_digest, authority=authority),
        )

    def advance(self, *, updated_at_unix_ms: int, **updates: Any) -> Self:
        if not updates.keys() <= _ATTEMPT_STATE_FIELDS:
            raise ValueError("Attempt state update cannot replace its static authority")
        values = {
            name: getattr(self, name)
            for name in type(self).model_fields
            if name != "record_sha256" and name not in _ATTEMPT_AUTHORITY_FIELDS
        }
        values.update(updates)
        values["record_revision"] = self.record_revision + 1
        values["updated_at_unix_ms"] = updated_at_unix_ms
        return type(self)._from_authority(self.authority, create_digest=True, **values)


class ToolAttemptSnapshotFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = TOOL_GATEWAY_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    expected_record_sha256: str | None = Field(
        default=None,
        pattern=SHA256_PATTERN,
    )
    record: GatewayAttemptRecord
    fact_sha256: str = Field(pattern=SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fact(self) -> Self:
        if (
            self.record.invocation.execution_id != self.execution_id
            or self.record.invocation.attempt_ref != self.attempt_ref
        ):
            raise ValueError("tool Attempt snapshot belongs to another execution")
        unsigned = self.model_dump(mode="json", exclude={"fact_sha256"})
        if canonical_sha256(unsigned) != self.fact_sha256:
            raise ValueError("tool Attempt snapshot digest does not match")
        return self

    @classmethod
    def create(cls, **values: Any) -> Self:
        payload = {"schema_version": TOOL_GATEWAY_SCHEMA_VERSION, **values}
        payload["fact_sha256"] = canonical_sha256(payload)
        return cls.model_validate(payload)


__all__ = [
    "GatewayAttemptPhase",
    "GatewayAttemptRecord",
    "NoExecutionEvidence",
    "NoExecutionEvidenceKind",
    "SHA256_PATTERN",
    "TOOL_ATTEMPT_SNAPSHOT_EVENT",
    "TOOL_GATEWAY_SCHEMA_VERSION",
    "ToolAttemptSnapshotFact",
    "ToolAuthorizationDecision",
    "ToolBackendOutcome",
    "ToolBackendRequest",
    "ToolBudgetDispatchBinding",
    "ToolBudgetReservationBinding",
    "ToolCallResultPair",
    "ToolEffectStartBindingVerification",
    "ToolGatewayConflictError",
    "ToolGatewayDormantError",
    "ToolGatewayError",
    "ToolGatewayInjectedCrash",
    "ToolGatewayInvocation",
]
