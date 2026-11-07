from __future__ import annotations

import hashlib
import threading
import weakref
from collections.abc import Callable, Mapping, Sequence
from enum import StrEnum
from typing import Literal, Protocol, Self, cast

from pydantic import (
    ConfigDict,
    Field,
    ValidationInfo,
    field_validator,
    model_serializer,
    model_validator,
)

from .admission import AdmissionSnapshotPort
from .generated_digests import create_with_digests, set_or_check_digest
from .artifacts import (
    validate_model_projection_json_schema,
    validate_model_projection_payload,
)
from .consultation import (
    CONSULTATION_ABORTED_EVENT,
    CONSULTATION_OUTBOX_EVENT,
    CONSULTATION_PREPARED_EVENT,
    CONSULTATION_RESOLUTION_EVENT,
    ConsultationController,
    ConsultationAbortedEventData,
    ConsultationDraft,
    ConsultationOutboxEventData,
    ConsultationPreparedEventData,
    ConsultationResolutionEventData,
    ConsultationResolutionKind,
    ConsultationPreparationState,
    consultation_preparation_state,
    unresolved_consultation_facts,
)
from .contracts import (
    AcceptanceContract,
    AgentSessionState,
    AssetBinding,
    ArtifactRef,
    JsonValue,
    PlanRevision,
    PlanItemState,
    ProvenanceSourceKind,
    StepToolDisclosureIntent,
    StepOutcome,
    TaskLifecycleState,
    TaskFileBinding,
    TaskOriginKind,
    TaskPhase,
    TerminalDisposition,
    WorkbenchV2Contract,
    validate_delivery_text,
    canonical_json_bytes,
    canonical_sha256,
    _is_runtime_accepted_contract,
    _thaw_json_containers,
)
from .context_contracts import (
    ModelSafeChildAllocationGuidance,
    ModelSafeChildCandidateChoice,
)
from .leases import (
    LeaseFence,
    _fence,
    _main_session_checkpoint,
    _same_lease_identity,
    _verify_lease_renewal_suffix,
)
from .lifecycle import (
    _domain_fact_record,
    DomainEventRecord,
    DomainMutationFact,
    FinalizationBlockedError,
    LifecycleView,
    PerTaskMutationProposal,
)
from .planning import (
    B05_AUTHORITY_REF,
    B05ConflictError,
    B05CorruptionError,
    B05DomainReader,
    B05DormantError,
    B05EventBodyCodec,
    B05EventCodec,
    B05FencedWriter,
    B05FoldState,
    B05ProposalError,
    PLAN_COMMITTED_EVENT,
    PROPOSAL_APPLIED_EVENT,
    PROGRESS_COMMITTED_EVENT,
    PlanCommittedEventData,
    PlanningController,
    ProgressCommittedEventData,
    ProgressProposal,
    ProposalApplicationKind,
    ProposalApplicationRequest,
    ProposalAppliedEventData,
    _initial_plan,
    advance_fold_for_fact,
    basis_from_view,
    eligible_plan_item_ids,
    require_autonomous_loop_plan,
    latest_plan_revision,
    proposal_applied_body,
)
from .provider_work_products import validate_provider_work_product_projection
from .steps import (
    STEP_CLOSED_EVENT,
    STEP_CURSOR_EVENT,
    STEP_PROJECTION_INTENT_EVENT,
    STEP_PROJECTION_PREPARED_EVENT,
    STEP_PROJECTION_PREPARED_BODY_CODEC,
    STEP_PREPARED_EVENT,
    STEP_PREPARED_BODY_CODEC,
    CursorKind,
    PreparedStepSnapshot,
    StepClosedEventData,
    StepController,
    StepCursorEventData,
    StepProjectionIntentEventData,
    StepProjectionPreparedEventData,
    StepPreparedEventData,
    StepExecutionCursor,
    ToolInvocationRequest,
    context_projection_request_from_intent,
    open_prepared_steps,
    projection_intent_items,
    projection_authority_matches_item,
    projection_authority_source_sequence,
    step_prepared_event_artifact_refs,
    b05_event_artifact_dependencies,
)
from .timing_diagnostics import (
    diagnostic_span,
    record_probe_metric,
    record_timeline_event,
)


MAIN_ACTIVATED_EVENT = "b05.main.activated"
TERMINAL_PROPOSED_EVENT = "b05.terminal.proposed"
FINALIZATION_READY_EVENT = "b05.finalization.ready"
PROVIDER_PROPOSAL_DECODED_EVENT = "b05.provider.proposal_decoded"
_B05_UNIT_TEST_PROJECTION_ISSUER = object()


class MainActivatedEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str
    admission_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    goal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    acceptance_contract_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    generation: int = Field(ge=1)
    session_id: str
    lease_id: str
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    main_agent_owner_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class AcceptanceEvidenceProposal(WorkbenchV2Contract):
    acceptance_criterion_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    evidence_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    review_note: str = Field(min_length=1, max_length=8_192)


class TerminalProposal(WorkbenchV2Contract):
    """Untrusted terminal suggestion; the controller derives every fence/fact."""

    schema_version: Literal["1.0"] = "1.0"
    disposition: TerminalDisposition
    summary: str = Field(min_length=1, max_length=16_384)
    acceptance_review: tuple[AcceptanceEvidenceProposal, ...] = Field(
        min_length=1, max_length=256
    )
    overall_evidence_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    self_review: str = Field(min_length=1, max_length=16_384)
    residual_risks: tuple[str, ...] = Field(default=(), max_length=256)

    @field_validator("summary", "self_review")
    @classmethod
    def validate_text(cls, value: str, info) -> str:
        if info.field_name == "summary":
            return validate_delivery_text(value, field_name="summary")
        if value != value.strip() or not value:
            raise ValueError("terminal proposal text must be non-blank and trimmed")
        return value

    @model_validator(mode="after")
    def validate_reviews(self) -> Self:
        digests = tuple(
            item.acceptance_criterion_sha256 for item in self.acceptance_review
        )
        if len(set(digests)) != len(digests):
            raise ValueError("terminal acceptance review contains duplicates")
        return self


class FinalizationReadyEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    terminal_proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    generation: int = Field(ge=1)
    b04_barrier_evidence_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    no_open_step: Literal[True]
    no_open_consultation: Literal[True]
    acceptance_lineage_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    terminal_policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class AcceptanceLineageProof(WorkbenchV2Contract):
    acceptance_criterion_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    completed_plan_item_ids: tuple[str, ...] = Field(default=(), max_length=512)
    closed_step_ids: tuple[str, ...] = Field(min_length=1, max_length=512)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)


class FinalEvidenceVerification(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    verifier_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    terminal_proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    acceptance_proofs: tuple[AcceptanceLineageProof, ...] = Field(
        min_length=1, max_length=256
    )
    verified_artifact_refs: tuple[ArtifactRef, ...] = Field(
        default=(), max_length=512
    )
    verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_verification(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("final evidence verification digest does not match")
        return self


class TerminalPolicyVerification(WorkbenchV2Contract):
    schema_version: Literal["1.0", "2.0"] = "2.0"
    verifier_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    terminal_proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    self_review_structure_valid: Literal[True] | None = None
    forbidden_outcomes_evaluation: Literal["agent_self_review_only"] | None = None
    # V1 records used these names for structural checks.  They remain readable,
    # but new records must not present an Agent's self-review as business proof.
    self_review_verified: Literal[True] | None = None
    forbidden_outcomes_absent: Literal[True] | None = None
    disposition_allowed: Literal[True]
    verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_serializer(mode="wrap")
    def serialize_versioned_shape(self, handler):
        payload = handler(self)
        for key in (
            "self_review_structure_valid",
            "forbidden_outcomes_evaluation",
            "self_review_verified",
            "forbidden_outcomes_absent",
        ):
            if payload.get(key) is None:
                payload.pop(key, None)
        return payload

    @model_validator(mode="after")
    def validate_verification(self) -> Self:
        legacy = self.schema_version == "1.0"
        if legacy:
            if (
                self.self_review_verified is not True
                or self.forbidden_outcomes_absent is not True
                or self.self_review_structure_valid is not None
                or self.forbidden_outcomes_evaluation is not None
            ):
                raise ValueError("legacy terminal policy verification shape is invalid")
        elif (
            self.self_review_structure_valid is not True
            or self.forbidden_outcomes_evaluation != "agent_self_review_only"
            or self.self_review_verified is not None
            or self.forbidden_outcomes_absent is not None
        ):
            raise ValueError("terminal policy verification facts are incomplete")
        unsigned = self.model_dump(
            mode="json",
            exclude={"verification_sha256"},
            exclude_none=True,
        )
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("terminal policy verification digest does not match")
        return self


class TerminalProposedEventData(WorkbenchV2Contract):
    proposal: TerminalProposal
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    generation: int = Field(ge=1)
    evidence_set_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    lineage_verification: FinalEvidenceVerification
    terminal_policy_verification: TerminalPolicyVerification
    lineage_verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    terminal_policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_attestations(self) -> Self:
        if (
            canonical_sha256(self.proposal) != self.proposal_sha256
            or self.lineage_verification.verification_sha256
            != self.lineage_verification_sha256
            or self.terminal_policy_verification.verification_sha256
            != self.terminal_policy_sha256
        ):
            raise ValueError("terminal proposal attestations do not match")
        return self


class FinalEvidenceLineageVerifier(Protocol):
    def verify_final_evidence(
        self,
        *,
        execution_id: str,
        generation: int,
        plan: PlanRevision,
        state: B05FoldState,
        terminal: TerminalProposal,
    ) -> FinalEvidenceVerification: ...


class TerminalPolicyVerifier(Protocol):
    def verify_terminal_policy(
        self,
        *,
        execution_id: str,
        acceptance: AcceptanceContract,
        terminal: TerminalProposal,
        evidence: FinalEvidenceVerification,
    ) -> TerminalPolicyVerification: ...


def _registered_projection_input_schemas(
    content: Mapping[str, object],
) -> tuple[Mapping[str, object], ...]:
    """Locate schemas only inside the exact registered projection shape."""

    if set(content) != {
        "schema_version",
        "system_policy",
        "task_policy",
        "disclosed_tool_refs",
        "tool_disclosure",
        "tool_policy",
        "output_schema",
    }:
        return ()
    disclosure = content.get("tool_disclosure")
    if disclosure is None:
        return ()
    if not isinstance(disclosure, Mapping) or set(disclosure) != {
        "disclosure_sha256",
        "descriptors",
    }:
        return ()
    descriptors = disclosure.get("descriptors")
    if not isinstance(descriptors, Sequence) or isinstance(
        descriptors, (str, bytes, bytearray)
    ):
        return ()
    schemas: list[Mapping[str, object]] = []
    for descriptor in descriptors:
        if not isinstance(descriptor, Mapping) or set(descriptor) != {
            "descriptor_ref",
            "name",
            "description",
            "input_schema",
        }:
            return ()
        schema = descriptor.get("input_schema")
        if not isinstance(schema, Mapping):
            return ()
        schemas.append(schema)
    return tuple(schemas)


_MODEL_SAFE_PROJECTION_CONTEXT = object()


class RegisteredPromptProjection(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    source_authority_ref: str = Field(min_length=1, max_length=192)
    projection_ref: str = Field(min_length=1, max_length=192)
    projection_schema_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    content: dict[str, JsonValue]
    content_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_content(self, info: ValidationInfo) -> Self:
        trusted = (
            info.context.get("model_safe_projection")
            if isinstance(info.context, Mapping)
            else None
        )
        if (
            isinstance(trusted, tuple)
            and len(trusted) == 3
            and trusted[0] is _MODEL_SAFE_PROJECTION_CONTEXT
            and trusted[1] == self.content
            and trusted[2] == self.content_sha256
        ):
            return self
        encoded = canonical_json_bytes(self.content)
        if hashlib.sha256(encoded).hexdigest() != self.content_sha256:
            raise ValueError("registered prompt projection digest does not match")
        if set(self.content) == set(ModelSafeContextProjection.model_fields):
            ModelSafeContextProjection.model_validate_json(encoded)
            return self
        validate_model_projection_payload(
            self.content,
            registered_json_schemas=_registered_projection_input_schemas(
                self.content
            ),
        )
        return self

    @classmethod
    def from_model_safe_content(
        cls,
        *,
        content: object,
        **bindings: object,
    ) -> Self:
        if type(content) not in {
            ModelSafeRegisteredProjection,
            ModelSafeContextProjection,
        }:
            raise TypeError("registered projection requires typed model-safe content")
        plain_content = content.model_dump(mode="json")
        content_sha256 = canonical_sha256(plain_content)
        projection = cls.model_validate(
            {
                **bindings,
                "content": plain_content,
                "content_sha256": content_sha256,
            },
            context={
                "model_safe_projection": (
                    _MODEL_SAFE_PROJECTION_CONTEXT,
                    plain_content,
                    content_sha256,
                )
            },
        )
        object.__setattr__(projection, "_model_safe_content", (projection.content, content))
        return projection

    def accepted_model_safe_content(self, content_type):
        bound = self.__dict__.get("_model_safe_content")
        if bound is not None and bound[0] is self.content and type(bound[1]) is content_type:
            return bound[1]
        return None


class PromptProjectionRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    lease_id: str = Field(min_length=1, max_length=192)
    admission_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    goal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    acceptance_contract_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class TrustedPromptRegistryPort(Protocol):
    def read_registered_projection(
        self, request: PromptProjectionRequest
    ) -> RegisteredPromptProjection: ...


class TrustedPromptContextPort(Protocol):
    def read_context_projection(
        self, request: PromptProjectionRequest
    ) -> RegisteredPromptProjection | None: ...


class ModelSafeInlineText(WorkbenchV2Contract):
    kind: Literal["inline_text"] = "inline_text"
    text: str = Field(min_length=1, max_length=65_536)


class ModelSafeCanonicalTextRef(WorkbenchV2Contract):
    kind: Literal["canonical_text_ref"] = "canonical_text_ref"
    source: Literal[
        "canonical_goal",
        "acceptance_summary",
        "acceptance_criterion",
        "acceptance_forbidden_outcome",
    ]
    source_index: int | None = Field(default=None, ge=0, le=255)
    text_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_source_index(self) -> Self:
        indexed = self.source in {
            "acceptance_criterion",
            "acceptance_forbidden_outcome",
        }
        if indexed != (self.source_index is not None):
            raise ValueError("canonical text ref index does not match its source")
        return self


ModelSafeTextSegment = ModelSafeInlineText | ModelSafeCanonicalTextRef


class ModelSafeCompositeText(WorkbenchV2Contract):
    kind: Literal["composite_text"] = "composite_text"
    segments: tuple[ModelSafeTextSegment, ...] = Field(min_length=2, max_length=32_768)


ModelSafeText = ModelSafeTextSegment | ModelSafeCompositeText


class ModelSafePlanItemProjection(WorkbenchV2Contract):
    item_id: str = Field(min_length=1, max_length=192)
    objective: ModelSafeText
    acceptance_criteria: tuple[ModelSafeText, ...] = Field(min_length=1, max_length=128)
    depends_on: tuple[str, ...] = Field(default=(), max_length=512)
    state: PlanItemState
    delegation_candidate: bool
    tool_disclosure_intent: StepToolDisclosureIntent = (
        StepToolDisclosureIntent.GENERIC
    )


class ModelSafePlanAcceptanceCoverage(WorkbenchV2Contract):
    acceptance_criterion_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_item_ids: tuple[str, ...] = Field(min_length=1, max_length=512)
    evidence_requirement_ids: tuple[str, ...] = Field(max_length=512)


class ModelSafePlanUnknownProjection(WorkbenchV2Contract):
    unknown_id: str = Field(min_length=1, max_length=192)
    description: ModelSafeText
    related_plan_item_ids: tuple[str, ...] = Field(max_length=512)
    blocking: bool


class ModelSafeEvidenceRequirementProjection(WorkbenchV2Contract):
    requirement_id: str = Field(min_length=1, max_length=192)
    description: ModelSafeText
    required_for_plan_item_ids: tuple[str, ...] = Field(min_length=1, max_length=512)
    minimum_independent_sources: int = Field(ge=1, le=64)


class ModelSafeParallelPlanGroup(WorkbenchV2Contract):
    group_id: str = Field(min_length=1, max_length=192)
    plan_item_ids: tuple[str, ...] = Field(min_length=2, max_length=512)


class ModelSafePlanProjection(WorkbenchV2Contract):
    """Plan semantics for the model, without controller or Agent identity."""

    schema_version: Literal["1.0"] = "1.0"
    source_plan_revision_id: str = Field(min_length=1, max_length=192)
    source_plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    goal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    acceptance_contract_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    reason: ModelSafeText
    items: tuple[ModelSafePlanItemProjection, ...] = Field(min_length=1, max_length=512)
    goal_coverage_item_ids: tuple[str, ...] = Field(min_length=1, max_length=512)
    acceptance_coverage: tuple[ModelSafePlanAcceptanceCoverage, ...] = Field(
        min_length=1, max_length=256
    )
    unknowns: tuple[ModelSafePlanUnknownProjection, ...] = Field(max_length=512)
    evidence_requirements: tuple[ModelSafeEvidenceRequirementProjection, ...] = Field(
        max_length=512
    )
    parallel_groups: tuple[ModelSafeParallelPlanGroup, ...] = Field(max_length=512)
    child_candidate_item_ids: tuple[str, ...] = Field(max_length=512)
    stop_conditions: tuple[ModelSafeText, ...] = Field(min_length=1, max_length=128)


class ModelSafeDigestBinding(WorkbenchV2Contract):
    ref: str = Field(min_length=1, max_length=192)
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class ModelSafeToolDescriptorProjection(WorkbenchV2Contract):
    """Provider-visible descriptor fields; execution authority stays private."""

    descriptor_ref: str = Field(min_length=1, max_length=192)
    name: str = Field(min_length=1, max_length=128)
    description: str = Field(min_length=1, max_length=4_096)
    input_schema: dict[str, JsonValue]

    @field_validator("input_schema", mode="before")
    @classmethod
    def validate_registered_schema_refs(cls, value: object) -> object:
        validate_model_projection_json_schema(value)
        return value


class ModelSafeToolDisclosureProjection(WorkbenchV2Contract):
    disclosure_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    descriptors: tuple[ModelSafeToolDescriptorProjection, ...] = ()

    @model_validator(mode="after")
    def validate_refs(self) -> Self:
        refs = tuple(item.descriptor_ref for item in self.descriptors)
        if refs != tuple(sorted(set(refs))):
            raise ValueError("model-safe tool descriptors must be sorted and unique")
        return self


class ModelSafeRegisteredProjection(WorkbenchV2Contract):
    """Only registered material that is intentionally disclosed to the model."""

    schema_version: Literal["1.0"] = "1.0"
    system_policy: JsonValue
    task_policy: JsonValue
    disclosed_tool_refs: tuple[str, ...]
    tool_disclosure: ModelSafeToolDisclosureProjection | None = None
    tool_policy: ModelSafeDigestBinding
    output_schema: ModelSafeDigestBinding

    @model_validator(mode="after")
    def validate_model_safety(self) -> Self:
        if self.disclosed_tool_refs != tuple(sorted(set(self.disclosed_tool_refs))):
            raise ValueError("model-safe disclosed tool refs must be sorted and unique")
        descriptor_refs = (
            ()
            if self.tool_disclosure is None
            else tuple(
                item.descriptor_ref for item in self.tool_disclosure.descriptors
            )
        )
        if self.disclosed_tool_refs != descriptor_refs:
            raise ValueError(
                "model-safe disclosed tool refs must match the Step disclosure"
            )
        safe_metadata: dict[str, object] = {
            "schema_version": self.schema_version,
            "system_policy": self.system_policy,
            "task_policy": self.task_policy,
            "disclosed_tool_refs": list(self.disclosed_tool_refs),
            "tool_disclosure": (
                None
                if self.tool_disclosure is None
                else {
                    "disclosure_sha256": self.tool_disclosure.disclosure_sha256,
                    "descriptors": [
                        {
                            "descriptor_ref": item.descriptor_ref,
                            "name": item.name,
                            "description": item.description,
                        }
                        for item in self.tool_disclosure.descriptors
                    ],
                }
            ),
            "tool_policy": self.tool_policy.model_dump(mode="json"),
            "output_schema": self.output_schema.model_dump(mode="json"),
        }
        validate_model_projection_payload(safe_metadata)
        return self


class ModelSafeProvenanceProjection(WorkbenchV2Contract):
    provenance_ref: str = Field(min_length=1, max_length=192)
    source_kind: ProvenanceSourceKind
    content_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


def _validate_model_safe_working_group(group: Mapping[str, JsonValue]) -> None:
    controlled = _thaw_json_containers(group)
    result = controlled.get("result")
    projection = result.get("model_projection") if isinstance(result, dict) else None
    projection_sha256 = (
        projection.get("projection_sha256") if isinstance(projection, dict) else None
    )
    content = projection.pop("content", None) if isinstance(projection, dict) else None
    validate_model_projection_payload(controlled)
    if content is not None and canonical_sha256(content) != projection_sha256:
        raise ValueError("model projection digest conflicts")
    if group.get("exchange_kind") == "provider":
        validate_provider_work_product_projection(content)
    else:
        validate_model_projection_payload(content)


class _AcceptedModelSafeWorkingGroup(WorkbenchV2Contract):
    content: dict[str, JsonValue]

    @model_validator(mode="after")
    def validate_safety(self) -> Self:
        _validate_model_safe_working_group(self.content)
        return self


_ACCEPTED_CONTEXT_GROUPS = object()


def _accepted_context_groups(info: ValidationInfo):
    accepted = info.context.get("accepted_context_groups") if isinstance(info.context, Mapping) else None
    if (
        isinstance(accepted, tuple) and len(accepted) == 2
        and accepted[0] is _ACCEPTED_CONTEXT_GROUPS
        and isinstance(accepted[1], tuple)
        and all(type(item) is _AcceptedModelSafeWorkingGroup
                and _is_runtime_accepted_contract(item) for item in accepted[1])
    ):
        return accepted[1]
    return None


class ModelSafeContextProjection(WorkbenchV2Contract):
    """Durable working facts without B04/request/route authority metadata."""

    schema_version: Literal["1.0"] = "1.0"
    budget: dict[str, JsonValue]
    semantic_checkpoint: dict[str, JsonValue] | None = None
    child_assignments: tuple[dict[str, JsonValue], ...] = ()
    working_call_result_groups: tuple[dict[str, JsonValue], ...] = ()
    provenance_refs: tuple[ModelSafeProvenanceProjection, ...] = ()

    @field_validator("working_call_result_groups", mode="wrap")
    @classmethod
    def reuse_accepted_groups(cls, value, handler, info: ValidationInfo):
        accepted = _accepted_context_groups(info)
        if (
            accepted is not None and isinstance(value, tuple)
            and len(value) == len(accepted)
            and all(group is item.content for group, item in zip(value, accepted))
        ):
            return value
        # A wrap validator receives decoded JSON arrays as lists. Restore only
        # JSON's tuple representation; Python inputs retain strict tuple checks.
        if info.mode == "json" and isinstance(value, list):
            value = tuple(value)
        return handler(value)

    @classmethod
    def _from_accepted_groups(cls, *, groups: tuple[_AcceptedModelSafeWorkingGroup, ...], **values) -> Self:
        return cls.model_validate(
            {**values, "working_call_result_groups": tuple(item.content for item in groups)},
            context={"accepted_context_groups": (_ACCEPTED_CONTEXT_GROUPS, groups)},
        )

    @model_validator(mode="after")
    def validate_model_safety(self, info: ValidationInfo) -> Self:
        validate_model_projection_payload(
            {
                "schema_version": self.schema_version,
                "budget": self.budget,
                "semantic_checkpoint": self.semantic_checkpoint,
                "child_assignments": self.child_assignments,
                "provenance_refs": tuple(
                    item.model_dump(mode="json") for item in self.provenance_refs
                ),
            }
        )
        accepted = _accepted_context_groups(info)
        if not (
            accepted is not None and len(accepted) == len(self.working_call_result_groups)
            and all(group is item.content for group, item in zip(self.working_call_result_groups, accepted))
        ):
            for group in self.working_call_result_groups:
                _validate_model_safe_working_group(group)
        else:
            object.__setattr__(self, "_accepted_working_group_owners", accepted)
        return self


class ModelSafeConsultationProjection(WorkbenchV2Contract):
    kind: ConsultationResolutionKind
    resolution: ModelSafeText
    answer_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")


_AUTONOMOUS_STEP_INSTRUCTION = (
    "Own the complete frozen Task as one continuous long-running agent. Decide your "
    "own plan and next action from the full goal, acceptance contract, durable "
    "context, available external tools, and Child results. Return progress to "
    "continue thinking or working, include a tool call or Child allocations when "
    "you choose to execute them, request consultation only when genuinely blocked "
    "and authorized, or return terminal when your own self-review says the Task is "
    "finished. When the Task names a managed file or table, use the disclosed write "
    "tool yourself, verify the written content, and then report completion."
)

ProviderProposalKind = Literal["progress", "terminal", "consultation"]


class ModelSafeProviderStepDirective(WorkbenchV2Contract):
    active_plan_item_id: str = Field(min_length=1, max_length=192)
    consultation_origin_authorized: bool = False
    instruction: str = Field(min_length=1, max_length=2_048)

    @model_validator(mode="after")
    def validate_derivation(self) -> Self:
        if self.instruction != _AUTONOMOUS_STEP_INSTRUCTION:
            raise ValueError("provider Step instruction is not the autonomous contract")
        return self


def provider_step_allowed_proposal_kinds(
    directive: ModelSafeProviderStepDirective,
) -> tuple[ProviderProposalKind, ...]:
    """Return the exact proposal union frozen for one provider Step."""

    allowed: tuple[ProviderProposalKind, ...] = ("progress", "terminal")
    if directive.consultation_origin_authorized:
        return (*allowed, "consultation")
    return allowed


class ModelSafeTaskFileBinding(WorkbenchV2Contract):
    """Provider-visible view of one managed input file.

    `display_name` is renamed because that control-plane key is reserved for
    Agent identity metadata in model projections. The file label itself is
    still delivered in full.
    """

    file_ref: str = Field(min_length=1, max_length=192)
    sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    media_type: str = Field(min_length=3, max_length=160)
    size_bytes: int = Field(ge=0)
    name: str = Field(min_length=1, max_length=260)

    @classmethod
    def from_task_file(cls, binding: TaskFileBinding) -> "ModelSafeTaskFileBinding":
        return cls(
            file_ref=binding.file_ref,
            sha256=binding.sha256,
            media_type=binding.media_type,
            size_bytes=binding.size_bytes,
            name=binding.display_name,
        )


class ModelSafeProviderPrompt(WorkbenchV2Contract):
    """The complete and only object serialized into provider-visible bytes."""

    model_config = ConfigDict(allow_inf_nan=False)

    schema_version: Literal["1.0"] = "1.0"
    canonical_goal: str = Field(min_length=1, max_length=65_536)
    acceptance_contract: AcceptanceContract
    context: dict[str, JsonValue] = Field(default_factory=dict)
    task_files: tuple[ModelSafeTaskFileBinding, ...] = Field(
        default=(), max_length=256
    )
    asset_bindings: tuple[AssetBinding, ...] = Field(default=(), max_length=256)
    business_input: dict[str, JsonValue] = Field(default_factory=dict)
    plan: ModelSafePlanProjection
    step_directive: ModelSafeProviderStepDirective
    registered_projection: ModelSafeRegisteredProjection
    context_projection: ModelSafeContextProjection | None = None
    evidence_refs: tuple[ArtifactRef, ...] = ()
    child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None
    scoped_consultation_resolution: ModelSafeConsultationProjection | None = None

    @model_validator(mode="after")
    def validate_payload(self) -> Self:
        if self.plan.goal_sha256 != canonical_sha256(
            self.canonical_goal
        ) or self.plan.acceptance_contract_sha256 != canonical_sha256(
            self.acceptance_contract
        ):
            raise ValueError("model-safe plan authority is inconsistent")
        active = tuple(item.item_id for item in self.plan.items if item.state is PlanItemState.ACTIVE)
        if active != (self.step_directive.active_plan_item_id,):
            raise ValueError("provider Step directive does not name the active PlanItem")
        protected = _canonical_text_lookup(
            self.canonical_goal, self.acceptance_contract
        )
        guidance = self.child_allocation_guidance
        if guidance is not None:
            by_id = {item.item_id: item for item in self.plan.items}
            for choice in guidance.candidates:
                item = by_id.get(choice.candidate_ref)
                if (
                    item is None
                    or not item.delegation_candidate
                    or choice.candidate_ref not in self.plan.child_candidate_item_ids
                    or item.state not in {PlanItemState.CANDIDATE, PlanItemState.READY}
                    or canonical_sha256(
                        _resolve_model_safe_text(item.objective, protected)
                    )
                    != choice.objective_sha256
                ):
                    raise ValueError("Child guidance names an ineligible PlanItem")
        _validate_projected_texts(
            self.plan, self.scoped_consultation_resolution, protected
        )
        def reject_untyped_copy(value: object) -> None:
            if isinstance(value, Mapping):
                for key, nested in value.items():
                    if key == "assistant_turn":
                        continue
                    reject_untyped_copy(nested)
            elif isinstance(value, (list, tuple)):
                for nested in value:
                    reject_untyped_copy(nested)
            elif isinstance(value, str) and any(text in value for text in protected):
                raise ValueError(
                    "canonical prompt text is duplicated outside its authority"
                )

        reject_untyped_copy(self.registered_projection.model_dump(mode="json"))
        if self.context_projection is not None:
            reject_untyped_copy(self.context_projection.model_dump(mode="json"))
        reject_untyped_copy(
            [item.model_dump(mode="json") for item in self.evidence_refs]
        )
        validate_model_projection_payload(
            self.model_dump(
                mode="json",
                exclude={"registered_projection", "context_projection"},
            )
        )
        return self


def _checkpoint_control_metadata(
    checkpoint: dict[str, JsonValue] | None,
) -> dict[str, JsonValue] | None:
    if checkpoint is None:
        return None
    return {
        key: value for key, value in checkpoint.items() if key != "rolling_note"
    }


def provider_control_metadata(payload: ModelSafeProviderPrompt) -> dict[str, JsonValue]:
    """Return only controller/projector metadata slots, never business text bodies."""

    result: dict[str, JsonValue] = {
        "registered_projection": payload.registered_projection.model_dump(mode="json"),
        "evidence_refs": [
            item.model_dump(mode="json") for item in payload.evidence_refs
        ],
    }
    context = payload.context_projection
    if context is None:
        result["context_projection"] = None
        return result
    context_dump = context.model_dump(mode="json")
    groups: list[JsonValue] = []
    for group in context_dump["working_call_result_groups"]:
        copied = _thaw_json_containers(group)
        group_result = copied.get("result")
        if isinstance(group_result, dict):
            projection = group_result.get("model_projection")
            if isinstance(projection, dict):
                projection.pop("content", None)
        groups.append(copied)
    result["context_projection"] = {
        "budget": context_dump["budget"],
        "semantic_checkpoint": _checkpoint_control_metadata(
            context_dump["semantic_checkpoint"]
        ),
        "working_call_result_groups": groups,
        "provenance_refs": context_dump["provenance_refs"],
    }
    return result


class _ProviderControlMetadataError(ValueError):
    pass


_PRIVATE_VALUE_CATEGORIES = frozenset(
    {"agent-identity", "request-authority", "step-route"}
)


def _control_metadata_path_probes(path: tuple[str, ...]) -> tuple[str, ...]:
    """Split one complete safe coordinate across bounded probe operation names."""

    tokens = path or ("root",)
    prefix = "provider.private-path."
    max_chunk_length = 95 - len(prefix) - len("p000.")
    chunks: list[str] = []
    current = ""
    for token in tokens:
        candidate = token if not current else f"{current}.{token}"
        if current and len(candidate) > max_chunk_length:
            chunks.append(current)
            current = token
        else:
            current = candidate
    if current:
        chunks.append(current)
    return tuple(
        f"{prefix}p{index:03d}.{chunk}"
        for index, chunk in enumerate(chunks, start=1)
    )


def validate_provider_control_metadata(
    payload: ModelSafeProviderPrompt,
    *,
    forbidden_values: set[str],
    forbidden_value_categories: Mapping[str, str | Sequence[str]] | None = None,
) -> None:
    """Reject private authority values only in non-business projection slots."""

    categories = forbidden_value_categories or {}

    def visit(value: object, path: tuple[str, ...]) -> None:
        if isinstance(value, Mapping):
            for index, (key, nested) in enumerate(value.items()):
                fixed_schema_slot = not path or (
                    len(path) == 1
                    and path[0] in {"registered_projection", "context_projection"}
                )
                token = str(key) if fixed_schema_slot else f"k{index}"
                visit(nested, (*path, token))
            return
        if isinstance(value, (list, tuple)):
            for index, nested in enumerate(value):
                visit(nested, (*path, f"i{index}"))
            return
        if isinstance(value, str):
            matches = tuple(
                private
                for private in forbidden_values
                if private and private in value
            )
            if not matches:
                return
            for operation in _control_metadata_path_probes(path):
                record_probe_metric(operation, units=len(path))
            signatures: set[tuple[str, str, int]] = set()
            for private in matches:
                raw_categories = categories.get(private, "request-authority")
                candidate_categories = (
                    (raw_categories,)
                    if isinstance(raw_categories, str)
                    else tuple(raw_categories)
                )
                for category in candidate_categories:
                    safe_category = (
                        category
                        if category in _PRIVATE_VALUE_CATEGORIES
                        else "request-authority"
                    )
                    signatures.add(
                        (
                            safe_category,
                            "exact" if private == value else "substring",
                            len(private),
                        )
                    )
            for category, mode, match_length in sorted(signatures):
                record_probe_metric(
                    f"provider.private-signature.{category}.{mode}.n{match_length}",
                    units=match_length,
                )
            raise _ProviderControlMetadataError(
                "provider prompt metadata contains private control or Agent identity values"
            )

    visit(provider_control_metadata(payload), ())


class CanonicalPromptInput(WorkbenchV2Contract):
    """Complete frozen Task plus controller inputs for one provider turn."""

    schema_version: Literal["1.0"] = "1.0"
    canonical_goal: str = Field(min_length=1, max_length=65_536)
    acceptance_contract: AcceptanceContract
    context: dict[str, JsonValue] = Field(default_factory=dict)
    task_files: tuple[TaskFileBinding, ...] = Field(default=(), max_length=256)
    asset_bindings: tuple[AssetBinding, ...] = Field(default=(), max_length=256)
    business_input: dict[str, JsonValue] = Field(default_factory=dict)
    registered_projection: RegisteredPromptProjection
    plan_revision: PlanRevision
    context_projection: RegisteredPromptProjection | None = None
    evidence_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None
    authenticated_beichen_consultation_allowed: bool = False
    scoped_consultation_resolution: ConsultationResolutionEventData | None = None

    @model_validator(mode="after")
    def validate_authority_bindings(self) -> Self:
        plan_sha256 = canonical_sha256(self.plan_revision)
        projection = self.registered_projection
        if (
            self.plan_revision.goal_sha256 != canonical_sha256(self.canonical_goal)
            or self.plan_revision.acceptance_contract_sha256
            != canonical_sha256(self.acceptance_contract)
            or projection.plan_revision_id != self.plan_revision.plan_revision_id
            or projection.plan_sha256 != plan_sha256
        ):
            raise ValueError("prompt goal/acceptance/plan authority is inconsistent")
        if self.context_projection is not None:
            context = self.context_projection
            if (
                context.execution_id != projection.execution_id
                or context.generation != projection.generation
                or context.b04_head_sequence != projection.b04_head_sequence
                or context.b04_head_transaction_sha256
                != projection.b04_head_transaction_sha256
                or context.plan_revision_id != projection.plan_revision_id
                or context.plan_sha256 != projection.plan_sha256
                or context.request_sha256 != projection.request_sha256
            ):
                raise ValueError("prompt context projection authority is inconsistent")
        resolution = self.scoped_consultation_resolution
        if resolution is not None and (
            resolution.execution_id != projection.execution_id
            or resolution.resumed_generation != projection.generation
        ):
            raise ValueError("consultation resolution is outside the prompt scope")
        return self


_MODEL_SAFE_PROVIDER_PROMPT_CONTEXT = object()


class FrozenProviderPrompt(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    serialized_prompt_utf8: str
    prompt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    projection_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_digest(self, info: ValidationInfo) -> Self:
        encoded = self.serialized_prompt_utf8.encode("utf-8")
        if hashlib.sha256(encoded).hexdigest() != self.prompt_sha256:
            raise ValueError("provider prompt digest does not match")
        trusted = (
            info.context.get("model_safe_provider_prompt")
            if isinstance(info.context, Mapping)
            else None
        )
        if (
            isinstance(trusted, tuple)
            and len(trusted) == 3
            and trusted[0] is _MODEL_SAFE_PROVIDER_PROMPT_CONTEXT
            and type(trusted[1]) is ModelSafeProviderPrompt
            and trusted[2] == encoded
        ):
            payload = trusted[1]
            canonical_payload = True
        else:
            try:
                payload = ModelSafeProviderPrompt.model_validate_json(encoded)
            except (TypeError, ValueError) as exc:
                raise ValueError("provider prompt is not model-safe") from exc
            canonical_payload = canonical_json_bytes(payload) == encoded
        if not canonical_payload:
            raise ValueError("provider prompt bytes are not canonical")
        if (
            payload.plan.source_plan_revision_id != self.plan_revision_id
            or payload.plan.source_plan_sha256 != self.plan_sha256
        ):
            raise ValueError("provider prompt plan control binding does not match")
        validate_provider_control_metadata(
            payload,
            forbidden_values={
                self.execution_id,
                self.b04_head_transaction_sha256,
                self.projection_request_sha256,
            },
            forbidden_value_categories={
                self.execution_id: "request-authority",
                self.b04_head_transaction_sha256: "request-authority",
                self.projection_request_sha256: "request-authority",
            },
        )
        object.__setattr__(self, "_accepted_prompt_payload", (
            self.serialized_prompt_utf8, self.prompt_sha256, payload,
        ))
        return self

    def accepted_model_safe_payload(self) -> ModelSafeProviderPrompt:
        """Reuse the exact accepted encoding; constructed/external values stay cold."""
        accepted = self.__dict__.get("_accepted_prompt_payload")
        if (
            _is_runtime_accepted_contract(self)
            and isinstance(accepted, tuple)
            and len(accepted) == 3
            and accepted[0] is self.serialized_prompt_utf8
            and accepted[1] == self.prompt_sha256
            and type(accepted[2]) is ModelSafeProviderPrompt
            and _is_runtime_accepted_contract(accepted[2])
        ):
            return accepted[2]
        validated = type(self).model_validate({
            name: getattr(self, name) for name in type(self).model_fields
        })
        return validated.accepted_model_safe_payload()

    def _rebind_controller_authority(self, **bindings: object) -> Self:
        payload = self.accepted_model_safe_payload()
        return type(self).model_validate(
            {**{name: getattr(self, name) for name in type(self).model_fields}, **bindings},
            context={"model_safe_provider_prompt": (
                _MODEL_SAFE_PROVIDER_PROMPT_CONTEXT,
                payload,
                self.serialized_prompt_utf8.encode("utf-8"),
            )},
        )

    @classmethod
    def from_model_safe_payload(
        cls,
        payload: ModelSafeProviderPrompt,
        *,
        projection_request_sha256: str,
        execution_id: str,
        generation: int,
        b04_head_sequence: int,
        b04_head_transaction_sha256: str,
        plan_revision_id: str,
        plan_sha256: str,
    ) -> Self:
        if type(payload) is not ModelSafeProviderPrompt:
            raise TypeError("frozen provider prompt requires typed model-safe payload")
        if not _is_runtime_accepted_contract(payload):
            payload = ModelSafeProviderPrompt.model_validate_json(canonical_json_bytes(payload))
        encoded = canonical_json_bytes(payload)
        return cls.model_validate(
            {
                "serialized_prompt_utf8": encoded.decode("utf-8"),
                "prompt_sha256": hashlib.sha256(encoded).hexdigest(),
                "projection_request_sha256": projection_request_sha256,
                "execution_id": execution_id,
                "generation": generation,
                "b04_head_sequence": b04_head_sequence,
                "b04_head_transaction_sha256": b04_head_transaction_sha256,
                "plan_revision_id": plan_revision_id,
                "plan_sha256": plan_sha256,
            },
            context={
                "model_safe_provider_prompt": (
                    _MODEL_SAFE_PROVIDER_PROMPT_CONTEXT,
                    payload,
                    encoded,
                )
            },
        )


def _canonical_text_lookup(
    canonical_goal: str,
    acceptance: AcceptanceContract,
) -> dict[str, tuple[str, int | None]]:
    result: dict[str, tuple[str, int | None]] = {
        canonical_goal: ("canonical_goal", None),
    }
    result.setdefault(acceptance.summary, ("acceptance_summary", None))
    for index, criterion in enumerate(acceptance.criteria):
        result.setdefault(criterion, ("acceptance_criterion", index))
    for index, outcome in enumerate(acceptance.forbidden_outcomes):
        result.setdefault(outcome, ("acceptance_forbidden_outcome", index))
    return result


def _project_model_safe_text(
    value: str,
    protected: Mapping[str, tuple[str, int | None]],
) -> ModelSafeText:
    matches: list[tuple[int, int, int, str, tuple[str, int | None]]] = []
    ordered = tuple(protected.items())
    cursor = 0
    while cursor < len(value):
        candidates = tuple(
            (position, -len(text), order, text, source)
            for order, (text, source) in enumerate(ordered)
            if (position := value.find(text, cursor)) >= 0
        )
        if not candidates:
            break
        position, negative_length, order, text, source = min(candidates)
        matches.append((position, negative_length, order, text, source))
        cursor = position + len(text)
    if not matches:
        return ModelSafeInlineText(text=value)
    segments: list[ModelSafeTextSegment] = []
    cursor = 0
    for position, _negative_length, _order, text, source in matches:
        if position > cursor:
            segments.append(ModelSafeInlineText(text=value[cursor:position]))
        source_kind, source_index = source
        segments.append(
            ModelSafeCanonicalTextRef(
                source=source_kind,
                source_index=source_index,
                text_sha256=canonical_sha256(text),
            )
        )
        cursor = position + len(text)
    if cursor < len(value):
        segments.append(ModelSafeInlineText(text=value[cursor:]))
    if len(segments) == 1:
        return segments[0]
    return ModelSafeCompositeText(segments=tuple(segments))


def _model_safe_plan_projection(
    plan: PlanRevision,
    *,
    canonical_goal: str,
    acceptance: AcceptanceContract,
) -> ModelSafePlanProjection:
    protected = _canonical_text_lookup(canonical_goal, acceptance)
    return ModelSafePlanProjection(
        source_plan_revision_id=plan.plan_revision_id,
        source_plan_sha256=canonical_sha256(plan),
        goal_sha256=plan.goal_sha256,
        acceptance_contract_sha256=plan.acceptance_contract_sha256,
        reason=_project_model_safe_text(plan.reason, protected),
        items=tuple(
            ModelSafePlanItemProjection(
                item_id=item.item_id,
                objective=_project_model_safe_text(item.objective, protected),
                acceptance_criteria=tuple(
                    _project_model_safe_text(criterion, protected)
                    for criterion in item.acceptance_criteria
                ),
                depends_on=item.depends_on,
                state=item.state,
                delegation_candidate=item.delegation_candidate,
                tool_disclosure_intent=item.tool_disclosure_intent,
            )
            for item in plan.items
        ),
        goal_coverage_item_ids=plan.goal_coverage_item_ids,
        acceptance_coverage=tuple(
            ModelSafePlanAcceptanceCoverage(
                acceptance_criterion_sha256=item.acceptance_criterion_sha256,
                plan_item_ids=item.plan_item_ids,
                evidence_requirement_ids=item.evidence_requirement_ids,
            )
            for item in plan.acceptance_coverage
        ),
        unknowns=tuple(
            ModelSafePlanUnknownProjection(
                unknown_id=item.unknown_id,
                description=_project_model_safe_text(item.description, protected),
                related_plan_item_ids=item.related_plan_item_ids,
                blocking=item.blocking,
            )
            for item in plan.unknowns
        ),
        evidence_requirements=tuple(
            ModelSafeEvidenceRequirementProjection(
                requirement_id=item.requirement_id,
                description=_project_model_safe_text(item.description, protected),
                required_for_plan_item_ids=item.required_for_plan_item_ids,
                minimum_independent_sources=item.minimum_independent_sources,
            )
            for item in plan.evidence_requirements
        ),
        parallel_groups=tuple(
            ModelSafeParallelPlanGroup(
                group_id=item.group_id,
                plan_item_ids=item.plan_item_ids,
            )
            for item in plan.parallel_groups
        ),
        child_candidate_item_ids=plan.child_candidate_item_ids,
        stop_conditions=tuple(
            _project_model_safe_text(item, protected) for item in plan.stop_conditions
        ),
    )


def _model_safe_consultation_projection(
    resolution: ConsultationResolutionEventData | None,
    *,
    protected: Mapping[str, tuple[str, int | None]],
) -> ModelSafeConsultationProjection | None:
    if resolution is None:
        return None
    return ModelSafeConsultationProjection(
        kind=resolution.kind,
        resolution=_project_model_safe_text(
            resolution.scoped_resolution_summary, protected
        ),
        answer_sha256=resolution.answer_sha256,
    )


def _active_step_tool_disclosure_intent(
    plan: PlanRevision,
    *,
    plan_item_id: str,
) -> StepToolDisclosureIntent:
    matches = tuple(
        item
        for item in plan.items
        if item.item_id == plan_item_id and item.state is PlanItemState.ACTIVE
    )
    if len(matches) != 1:
        raise B05CorruptionError(
            "Step preparation lacks one exact active durable PlanItem"
        )
    return matches[0].tool_disclosure_intent


def _validate_projected_texts(
    plan: ModelSafePlanProjection,
    consultation: ModelSafeConsultationProjection | None,
    protected: Mapping[str, tuple[str, int | None]],
) -> None:
    projections: list[ModelSafeText] = [plan.reason, *plan.stop_conditions]
    for item in plan.items:
        projections.extend((item.objective, *item.acceptance_criteria))
    projections.extend(item.description for item in plan.unknowns)
    projections.extend(item.description for item in plan.evidence_requirements)
    if consultation is not None:
        projections.append(consultation.resolution)
    for projection in projections:
        _resolve_model_safe_text(projection, protected)


def _resolve_model_safe_text(
    projection: ModelSafeText,
    protected: Mapping[str, tuple[str, int | None]],
) -> str:
    segments = (
        projection.segments
        if isinstance(projection, ModelSafeCompositeText)
        else (projection,)
    )
    resolved = []
    for segment in segments:
        if isinstance(segment, ModelSafeInlineText):
            if any(text in segment.text for text in protected):
                raise ValueError(
                    "canonical prompt text must use a typed digest ref"
                )
            resolved.append(segment.text)
            continue
        matches = tuple(
            text
            for text, source in protected.items()
            if source == (segment.source, segment.source_index)
        )
        if len(matches) != 1:
            raise ValueError("canonical text ref does not exist in prompt authority")
        source_text = matches[0]
        if segment.text_sha256 != canonical_sha256(source_text):
            raise ValueError("canonical text ref digest is inconsistent")
        resolved.append(source_text)
    return "".join(resolved)


def _provider_step_evidence_candidate_indexes(
    prompt_input: CanonicalPromptInput,
) -> tuple[int, ...]:
    refs = prompt_input.evidence_refs
    if not refs:
        return ()
    identities = {
        (item.artifact_ref, item.sha256)
        for item in refs
    }
    projected: set[tuple[str, str]] = set()
    context = prompt_input.context_projection
    content = None if context is None else context.content
    groups = content.get("working_call_result_groups") if isinstance(content, Mapping) else None
    if isinstance(groups, (list, tuple)):
        for group in groups:
            result = group.get("result") if isinstance(group, Mapping) else None
            projection = (
                result.get("model_projection") if isinstance(result, Mapping) else None
            )
            projection_content = (
                projection.get("content") if isinstance(projection, Mapping) else None
            )
            canonical = (
                projection_content.get("result")
                if isinstance(projection_content, Mapping)
                else None
            )
            artifact_ref = canonical.get("artifact_ref") if isinstance(canonical, Mapping) else None
            content_sha256 = canonical.get("content_sha256") if isinstance(canonical, Mapping) else None
            if (
                isinstance(artifact_ref, str)
                and isinstance(content_sha256, str)
                and (artifact_ref, content_sha256) in identities
            ):
                projected.add((artifact_ref, content_sha256))
    candidates = projected or identities
    return tuple(
        index
        for index, item in enumerate(refs)
        if (item.artifact_ref, item.sha256) in candidates
    )


def _model_safe_provider_step_directive(
    prompt_input: CanonicalPromptInput,
) -> ModelSafeProviderStepDirective:
    require_autonomous_loop_plan(prompt_input.plan_revision)
    active = tuple(
        item.item_id
        for item in prompt_input.plan_revision.items
        if item.state is PlanItemState.ACTIVE
    )
    if len(active) != 1:
        raise ValueError("provider prompt requires one exact active PlanItem")
    return ModelSafeProviderStepDirective(
        active_plan_item_id=active[0],
        consultation_origin_authorized=(
            prompt_input.authenticated_beichen_consultation_allowed
        ),
        instruction=_AUTONOMOUS_STEP_INSTRUCTION,
    )


def _reuse_model_safe_context_projection(
    content: Mapping[str, JsonValue],
) -> ModelSafeContextProjection:
    """Rehydrate content already accepted by RegisteredPromptProjection."""

    if set(content) != set(ModelSafeContextProjection.model_fields):
        # Sparse legacy projections still need typed validation and defaults.
        return ModelSafeContextProjection.model_validate_json(
            canonical_json_bytes(content)
        )
    return ModelSafeContextProjection.model_construct(
        schema_version=content["schema_version"],
        budget=cast(dict[str, JsonValue], content["budget"]),
        semantic_checkpoint=cast(
            dict[str, JsonValue] | None, content["semantic_checkpoint"]
        ),
        child_assignments=tuple(
            cast(Sequence[dict[str, JsonValue]], content["child_assignments"])
        ),
        working_call_result_groups=tuple(
            cast(
                Sequence[dict[str, JsonValue]],
                content["working_call_result_groups"],
            )
        ),
        provenance_refs=tuple(
            ModelSafeProvenanceProjection(
                provenance_ref=cast(str, item["provenance_ref"]),
                source_kind=ProvenanceSourceKind(
                    cast(str, item["source_kind"])
                ),
                content_sha256=cast(str, item["content_sha256"]),
            )
            for item in cast(
                Sequence[dict[str, JsonValue]], content["provenance_refs"]
            )
        ),
    )


def model_safe_provider_prompt(
    prompt_input: CanonicalPromptInput,
) -> ModelSafeProviderPrompt:
    protected = _canonical_text_lookup(
        prompt_input.canonical_goal, prompt_input.acceptance_contract
    )
    return ModelSafeProviderPrompt(
        canonical_goal=prompt_input.canonical_goal,
        acceptance_contract=prompt_input.acceptance_contract,
        context=_thaw_json_containers(prompt_input.context),
        task_files=tuple(
            ModelSafeTaskFileBinding.from_task_file(item)
            for item in prompt_input.task_files
        ),
        asset_bindings=prompt_input.asset_bindings,
        business_input=_thaw_json_containers(prompt_input.business_input),
        plan=_model_safe_plan_projection(
            prompt_input.plan_revision,
            canonical_goal=prompt_input.canonical_goal,
            acceptance=prompt_input.acceptance_contract,
        ),
        step_directive=_model_safe_provider_step_directive(
            prompt_input,
        ),
        registered_projection=(
            prompt_input.registered_projection.accepted_model_safe_content(ModelSafeRegisteredProjection)
            or ModelSafeRegisteredProjection.model_validate_json(
                canonical_json_bytes(prompt_input.registered_projection.content)
            )
        ),
        context_projection=(
            None
            if prompt_input.context_projection is None
            else (
                prompt_input.context_projection.accepted_model_safe_content(ModelSafeContextProjection)
                or _reuse_model_safe_context_projection(prompt_input.context_projection.content)
            )
        ),
        evidence_refs=prompt_input.evidence_refs,
        child_allocation_guidance=prompt_input.child_allocation_guidance,
        scoped_consultation_resolution=_model_safe_consultation_projection(
            prompt_input.scoped_consultation_resolution,
            protected=protected,
        ),
    )


def _reject_prompt_control_values(
    provider_payload: ModelSafeProviderPrompt,
    prompt_input: CanonicalPromptInput,
) -> None:
    projection = prompt_input.registered_projection
    context = prompt_input.context_projection
    identity = prompt_input.plan_revision.proposed_by.identity
    # Name keys are ordinary words, not private identifiers. Their schema field
    # is excluded at projection ingress; substring matching would reject catalog prose.
    private_values = {
        projection.execution_id,
        projection.b04_head_transaction_sha256,
        projection.request_sha256,
        projection.source_authority_ref,
        projection.projection_ref,
        projection.projection_schema_sha256,
        identity.agent_id,
    }
    if context is not None:
        private_values.update(
            {
                context.b04_head_transaction_sha256,
                context.request_sha256,
                context.source_authority_ref,
                context.projection_ref,
                context.projection_schema_sha256,
            }
        )
    parent = prompt_input.plan_revision.proposed_by.parent_main_agent
    if parent is not None:
        private_values.add(parent.agent_id)
    category_sets: dict[str, set[str]] = {}

    def add_category(value: str, category: str) -> None:
        category_sets.setdefault(value, set()).add(category)

    for value in (
        projection.execution_id,
        projection.b04_head_transaction_sha256,
        projection.request_sha256,
        projection.source_authority_ref,
        projection.projection_ref,
        projection.projection_schema_sha256,
    ):
        add_category(value, "request-authority")
    add_category(identity.agent_id, "agent-identity")
    if context is not None:
        for value in (
            context.b04_head_transaction_sha256,
            context.request_sha256,
            context.source_authority_ref,
            context.projection_ref,
            context.projection_schema_sha256,
        ):
            add_category(value, "request-authority")
    if parent is not None:
        add_category(parent.agent_id, "agent-identity")
    validate_provider_control_metadata(
        provider_payload,
        forbidden_values=private_values,
        forbidden_value_categories={
            value: tuple(sorted(value_categories))
            for value, value_categories in category_sets.items()
        },
    )


def freeze_provider_prompt(
    prompt_input: CanonicalPromptInput,
    *,
    additional_forbidden_values: set[str] | None = None,
) -> FrozenProviderPrompt:
    return _freeze_provider_prompt_parts(
        prompt_input,
        additional_forbidden_values=additional_forbidden_values,
    )[1]


def _freeze_provider_prompt_parts(
    prompt_input: CanonicalPromptInput,
    *,
    additional_forbidden_values: set[str] | None = None,
) -> tuple[ModelSafeProviderPrompt, FrozenProviderPrompt]:
    """Accept the payload once and retain it alongside its frozen transport bytes."""

    require_autonomous_loop_plan(prompt_input.plan_revision)
    provider_payload = model_safe_provider_prompt(prompt_input)
    _reject_prompt_control_values(provider_payload, prompt_input)
    if additional_forbidden_values:
        validate_provider_control_metadata(
            provider_payload,
            forbidden_values=additional_forbidden_values,
        )
    projection = prompt_input.registered_projection
    frozen = FrozenProviderPrompt.from_model_safe_payload(
        provider_payload,
        projection_request_sha256=projection.request_sha256,
        execution_id=projection.execution_id,
        generation=projection.generation,
        b04_head_sequence=projection.b04_head_sequence,
        b04_head_transaction_sha256=projection.b04_head_transaction_sha256,
        plan_revision_id=projection.plan_revision_id,
        plan_sha256=projection.plan_sha256,
    )
    return provider_payload, frozen


ModelProposal = ProgressProposal | TerminalProposal | ConsultationDraft


class DecodedProviderProposal(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    step_id: str = Field(min_length=1, max_length=192)
    provider_attempt_id: str = Field(min_length=1, max_length=192)
    provider_receipt_ref: str = Field(min_length=1, max_length=192)
    provider_result_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_step_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    prompt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    proposal: ModelProposal
    progress: ProgressProposal
    step_outcome: StepOutcome
    decoder_ref: str = Field(min_length=1, max_length=192)
    decode_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_decode(self, info: ValidationInfo) -> Self:
        if self.progress.tool_call is not None and type(self.proposal) is not ProgressProposal:
            raise ValueError(
                "only a progress proposal may carry a tool call in its Step closure"
            )
        unsigned = self.model_dump(mode="json", exclude={"decode_sha256"})
        set_or_check_digest(
            self, info, "decode_sha256", canonical_sha256(unsigned),
            "provider proposal decode digest does not match",
        )
        return self


class CanonicalProviderResultProof(WorkbenchV2Contract):
    """Artifact-first proof consumed by the proposal projection boundary."""

    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    provider_attempt_id: str = Field(min_length=1, max_length=192)
    provider_receipt_ref: str = Field(min_length=1, max_length=192)
    provider_terminal_receipt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    provider_result_artifact: ArtifactRef
    provider_result_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    provider_result_envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_step_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    prompt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    canonical_result: dict[str, JsonValue]
    proof_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    def _bind_accepted_managed_payload(self, payload: WorkbenchV2Contract) -> None:
        from .managed_provider_wire import _accepted_payload_json

        output = self.canonical_result.get("provider_output")
        if (
            not _is_runtime_accepted_contract(self)
            or not _is_runtime_accepted_contract(payload)
            or not isinstance(output, Mapping)
            or output.get("data") != _accepted_payload_json(payload)
        ):
            raise ValueError("typed provider payload differs from the proven result")
        object.__setattr__(self, "_accepted_managed_payload", (self.canonical_result, payload))

    @model_validator(mode="after")
    def validate_proof(self) -> Self:
        identity = self.canonical_result.get("identity")
        if (
            not isinstance(identity, Mapping)
            or identity.get("execution_id") != self.execution_id
            or identity.get("step_id") != self.step_id
            or identity.get("attempt_id") != self.provider_attempt_id
            or self.canonical_result.get("prompt_sha256") != self.prompt_sha256
            or self.canonical_result.get("envelope_sha256")
            != self.provider_result_envelope_sha256
            or self.canonical_result.get("outcome_kind") != "succeeded"
            or self.provider_result_artifact.media_type
            != "application/vnd.yichen.provider-result+json"
            or self.provider_result_artifact.sha256 != self.provider_result_sha256
            or self.provider_result_artifact.artifact_ref
            != f"artifact:{self.provider_result_sha256}"
            or hashlib.sha256(canonical_json_bytes(self.canonical_result)).hexdigest()
            != self.provider_result_sha256
        ):
            raise ValueError("canonical provider result proof conflicts with its artifact")
        unsigned = self.model_dump(mode="json", exclude={"proof_sha256"})
        if canonical_sha256(unsigned) != self.proof_sha256:
            raise ValueError("canonical provider result proof digest does not match")
        return self


class ProviderProposalProjection(WorkbenchV2Contract):
    """Authority-free schema projection; the controller binds durable identity."""

    schema_version: Literal["1.0"] = "1.0"
    proposal: ModelProposal
    progress: ProgressProposal
    step_outcome: StepOutcome
    decoder_ref: str = Field(min_length=1, max_length=192)

    @model_validator(mode="after")
    def validate_tool_call_owner(self) -> Self:
        if self.progress.tool_call is not None and type(self.proposal) is not ProgressProposal:
            raise ValueError(
                "only a progress proposal may carry a tool call in its Step closure"
            )
        return self


class CanonicalProviderResultProofPort(Protocol):
    def prove_canonical_result(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
    ) -> CanonicalProviderResultProof: ...


class CanonicalProviderProposalProjectionDecoder(Protocol):
    """Explicit non-production decoder seam used by focused controller tests."""

    def project_canonical_result(
        self,
        *,
        proof: CanonicalProviderResultProof,
        prompt: FrozenProviderPrompt,
    ) -> ProviderProposalProjection: ...


_MANAGED_PROVIDER_PROPOSAL_DECODER_REF = (
    "workbench.provider-proposal.canonical-json.v1"
)


def _decode_managed_provider_proposal(
    *,
    proof: CanonicalProviderResultProof,
    prompt: FrozenProviderPrompt,
) -> ProviderProposalProjection:
    if (
        type(proof) is not CanonicalProviderResultProof
        or type(prompt) is not FrozenProviderPrompt
        or proof.execution_id != prompt.execution_id
        or proof.prompt_sha256 != prompt.prompt_sha256
    ):
        raise B05CorruptionError(
            "managed provider proposal lacks its exact prompt/result binding"
        )
    provider_output = proof.canonical_result.get("provider_output")
    if not isinstance(provider_output, Mapping) or "data" not in provider_output:
        raise B05CorruptionError(
            "managed provider proposal result has no canonical data payload"
        )
    raw_payload = provider_output["data"]
    try:
        if not isinstance(raw_payload, Mapping):
            raise ValueError("provider proposal data is not an object")
        payload = raw_payload
        if not isinstance(payload, Mapping) or set(payload) != {
            "schema_version",
            "proposal_kind",
            "proposal",
            "progress",
            "step_outcome",
        }:
            raise ValueError("provider proposal payload has a foreign shape")
        if payload["schema_version"] != "1.0":
            raise ValueError("provider proposal schema is unsupported")
        from .managed_provider_wire import _accept_canonical_payload

        accepted = proof.__dict__.get("_accepted_managed_payload")
        if (
            _is_runtime_accepted_contract(proof) and isinstance(accepted, tuple)
            and accepted[0] is proof.canonical_result
            and _is_runtime_accepted_contract(accepted[1])
        ):
            typed = accepted[1]
        else:
            typed = _accept_canonical_payload(_thaw_json_containers(payload))
            proof._bind_accepted_managed_payload(typed)
        proposal, progress, step_outcome = typed.proposal, typed.progress, typed.step_outcome
        if isinstance(proposal, ProgressProposal) and proposal != progress:
            raise ValueError("progress proposal conflicts with its Step closure")
        if progress.tool_call is not None and type(proposal) is not ProgressProposal:
            raise ValueError(
                "non-progress proposals cannot smuggle a tool call in closure progress"
            )
        return ProviderProposalProjection(
            proposal=proposal,
            progress=progress,
            step_outcome=step_outcome,
            decoder_ref=_MANAGED_PROVIDER_PROPOSAL_DECODER_REF,
        )
    except B05CorruptionError:
        raise
    except (KeyError, TypeError, ValueError) as error:
        raise B05CorruptionError(
            "canonical provider result does not contain one managed typed proposal"
        ) from error


def _build_managed_provider_proposal_decoder_broker():
    lock = threading.RLock()
    owners: weakref.WeakKeyDictionary[
        object,
        tuple[weakref.ReferenceType[object], weakref.ReferenceType[object]],
    ] = weakref.WeakKeyDictionary()

    class ManagedCanonicalProviderProposalDecoder:
        __slots__ = ("__weakref__",)

        def project_canonical_result(
            self,
            *,
            proof: CanonicalProviderResultProof,
            prompt: FrozenProviderPrompt,
        ) -> ProviderProposalProjection:
            if not exact(self):
                raise B05DormantError(
                    "managed provider proposal decoder is not kernel-owned"
                )
            return _decode_managed_provider_proposal(proof=proof, prompt=prompt)

        def __copy__(self):
            raise TypeError("managed provider proposal decoder cannot be copied")

        def __deepcopy__(self, memo):
            del memo
            raise TypeError("managed provider proposal decoder cannot be copied")

        def __reduce__(self):
            raise TypeError("managed provider proposal decoder cannot be serialized")

    def issue(*, kernel: object, proof_port: object) -> object:
        from .kernel import _kernel_can_issue_provider_projector

        if not _kernel_can_issue_provider_projector(kernel, proof_port=proof_port):
            raise B05DormantError(
                "managed provider proposal decoder requires the activating kernel"
            )
        decoder = ManagedCanonicalProviderProposalDecoder()
        with lock:
            owners[decoder] = (weakref.ref(kernel), weakref.ref(proof_port))
        return decoder

    def exact(
        decoder: object,
        *,
        kernel: object | None = None,
        proof_port: object | None = None,
    ) -> bool:
        with lock:
            refs = owners.get(decoder)
        if refs is None:
            return False
        owner = refs[0]()
        port = refs[1]()
        return bool(
            owner is not None
            and port is not None
            and (kernel is None or owner is kernel)
            and (proof_port is None or port is proof_port)
        )

    def revoke_kernel(kernel: object) -> None:
        with lock:
            for decoder, refs in tuple(owners.items()):
                if refs[0]() is kernel:
                    owners.pop(decoder, None)

    return issue, exact, revoke_kernel


(
    _issue_managed_provider_proposal_decoder,
    _managed_provider_proposal_decoder_is_exact,
    _revoke_managed_provider_proposal_decoders_for_kernel,
) = _build_managed_provider_proposal_decoder_broker()
del _build_managed_provider_proposal_decoder_broker


_CANONICAL_PROVIDER_PROJECTOR_CAPABILITY = object()
_ISSUED_CANONICAL_PROVIDER_PROJECTORS: weakref.WeakSet[object] = weakref.WeakSet()


class CanonicalProviderProposalProjector:
    """Only bridge from a verified canonical result artifact to a typed proposal."""

    __slots__ = (
        "_decoder",
        "_decoder_method",
        "_kernel",
        "_proof_port",
        "_production",
        "_sealed",
        "__weakref__",
    )

    def __init__(
        self,
        *,
        proof_port: CanonicalProviderResultProofPort,
        decoder: CanonicalProviderProposalProjectionDecoder,
        production: bool,
        kernel: object | None,
        _capability: object,
    ) -> None:
        object.__setattr__(self, "_sealed", False)
        decoder_method = getattr(type(decoder), "project_canonical_result", None)
        if (
            _capability is not _CANONICAL_PROVIDER_PROJECTOR_CAPABILITY
            or not callable(getattr(proof_port, "prove_canonical_result", None))
            or not callable(decoder_method)
            or "project_canonical_result" in getattr(decoder, "__dict__", {})
        ):
            raise B05DormantError(
                "canonical provider proposal projector issuer is not trusted"
            )
        if production:
            from .kernel import _kernel_can_issue_provider_projector

            if not _kernel_can_issue_provider_projector(
                kernel,
                proof_port=proof_port,
            ) or not _managed_provider_proposal_decoder_is_exact(
                decoder,
                kernel=kernel,
                proof_port=proof_port,
            ):
                raise B05DormantError(
                    "production proposal projector requires the activating unique kernel"
                )
        elif kernel is not None or _managed_provider_proposal_decoder_is_exact(decoder):
            raise B05DormantError(
                "test proposal projector cannot acquire production kernel ownership"
            )
        self._proof_port = proof_port
        self._decoder = decoder
        self._decoder_method = decoder_method
        self._production = bool(production)
        self._kernel = kernel
        object.__setattr__(self, "_sealed", True)
        _ISSUED_CANONICAL_PROVIDER_PROJECTORS.add(self)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise B05DormantError("canonical provider proposal projector is sealed")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("canonical provider proposal projector cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("canonical provider proposal projector cannot be copied")

    def __reduce__(self):
        raise TypeError("canonical provider proposal projector cannot be serialized")

    def project_durable_result(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
        prompt: FrozenProviderPrompt,
    ) -> DecodedProviderProposal:
        self._assert_identity()
        proof = self._proof_port.prove_canonical_result(
            prepared=prepared,
            cursor=cursor,
        )
        if type(proof) is not CanonicalProviderResultProof:
            raise B05CorruptionError("provider result proof has a foreign type")
        projection = self._decoder_method(
            self._decoder,
            proof=proof,
            prompt=prompt,
        )
        if type(projection) is not ProviderProposalProjection:
            raise B05CorruptionError("provider proposal projection has a foreign type")
        values = {
            "schema_version": "1.0",
            "step_id": proof.step_id,
            "provider_attempt_id": proof.provider_attempt_id,
            "provider_receipt_ref": proof.provider_receipt_ref,
            "provider_result_sha256": proof.provider_result_sha256,
            "frozen_step_sha256": proof.frozen_step_sha256,
            "prompt_sha256": proof.prompt_sha256,
            "proposal": projection.proposal,
            "progress": projection.progress,
            "step_outcome": projection.step_outcome,
            "decoder_ref": projection.decoder_ref,
        }
        return create_with_digests(
            DecodedProviderProposal,
            digest_fields=("decode_sha256",),
            **values,
        )

    def _assert_identity(self) -> None:
        if (
            self not in _ISSUED_CANONICAL_PROVIDER_PROJECTORS
            or getattr(type(self._decoder), "project_canonical_result", None)
            is not self._decoder_method
            or (
                self._production
                and (
                    not _canonical_provider_projector_is_kernel_owned(self)
                    or not _managed_provider_proposal_decoder_is_exact(
                        self._decoder,
                        kernel=self._kernel,
                        proof_port=self._proof_port,
                    )
                )
            )
        ):
            raise B05DormantError(
                "canonical provider proposal projector identity drifted"
            )

    def read_terminal_receipt(self, *, prepared, cursor):
        self._assert_identity()
        read = getattr(self._proof_port, "read_terminal_receipt", None)
        if not callable(read):
            if not self._production:
                return None
            raise B05DormantError("provider terminal authority is not composed")
        from .provider_runtime import ProviderAttemptTerminalReceipt

        terminal = read(prepared=prepared, cursor=cursor)
        if type(terminal) is not ProviderAttemptTerminalReceipt:
            raise B05CorruptionError("provider terminal receipt has a foreign type")
        return terminal


def _issue_canonical_provider_proposal_projector(
    *,
    proof_port: CanonicalProviderResultProofPort,
    decoder: CanonicalProviderProposalProjectionDecoder | None,
    production: bool,
    kernel: object | None = None,
) -> CanonicalProviderProposalProjector:
    if production:
        if decoder is not None:
            raise B05DormantError(
                "production proposal decoder is selected only by the unique kernel"
            )
        decoder = _issue_managed_provider_proposal_decoder(
            kernel=kernel,
            proof_port=proof_port,
        )
    elif decoder is None:
        raise B05DormantError("test proposal projector requires an explicit decoder")
    return CanonicalProviderProposalProjector(
        proof_port=proof_port,
        decoder=decoder,
        production=production,
        kernel=kernel,
        _capability=_CANONICAL_PROVIDER_PROJECTOR_CAPABILITY,
    )


def build_test_canonical_provider_proposal_projector(
    *,
    proof_port: CanonicalProviderResultProofPort,
    decoder: CanonicalProviderProposalProjectionDecoder,
) -> CanonicalProviderProposalProjector:
    """Explicit proof-aware unit-test seam; it never acquires production status."""

    return _issue_canonical_provider_proposal_projector(
        proof_port=proof_port,
        decoder=decoder,
        production=False,
        kernel=None,
    )


def _canonical_provider_projector_is_issued(
    value: object,
    *,
    production: bool | None = None,
) -> bool:
    return bool(
        type(value) is CanonicalProviderProposalProjector
        and value in _ISSUED_CANONICAL_PROVIDER_PROJECTORS
        and (production is None or value._production is production)
        and (
            not value._production
            or _canonical_provider_projector_is_kernel_owned(value)
        )
    )


def _revoke_canonical_provider_projectors_for_kernel(kernel: object) -> None:
    """Compensate projectors minted by an activation that never published."""

    for projector in tuple(_ISSUED_CANONICAL_PROVIDER_PROJECTORS):
        if getattr(projector, "_kernel", None) is kernel:
            _ISSUED_CANONICAL_PROVIDER_PROJECTORS.discard(projector)
    _revoke_managed_provider_proposal_decoders_for_kernel(kernel)


def _preflight_canonical_provider_projector_terminal_retirement(
    kernel: object,
    projector: object,
    *,
    retirement_capability: object,
) -> None:
    validate = getattr(
        kernel,
        "_validate_terminal_retirement_capability",
        None,
    )
    if not callable(validate):
        raise B05DormantError(
            "provider projector retirement lacks kernel authority"
        )
    validate(retirement_capability, component="provider")
    proof_port = getattr(projector, "_proof_port", None)
    decoder = getattr(projector, "_decoder", None)
    if (
        type(projector) is not CanonicalProviderProposalProjector
        or projector not in _ISSUED_CANONICAL_PROVIDER_PROJECTORS
        or getattr(projector, "_kernel", None) is not kernel
        or getattr(kernel, "_proposal_projector", None) is not projector
        or proof_port
        is not getattr(
            getattr(kernel, "_provider_binding", None),
            "provider_executor",
            None,
        )
        or not _managed_provider_proposal_decoder_is_exact(
            decoder,
            kernel=kernel,
            proof_port=proof_port,
        )
    ):
        raise B05DormantError(
            "provider projector terminal ownership is foreign or incomplete"
        )


def _retire_canonical_provider_projector_for_kernel(
    kernel: object,
    projector: object,
    *,
    retirement_capability: object,
) -> None:
    """Withdraw the exact terminal provider projector without activation rollback."""

    _preflight_canonical_provider_projector_terminal_retirement(
        kernel,
        projector,
        retirement_capability=retirement_capability,
    )
    _ISSUED_CANONICAL_PROVIDER_PROJECTORS.discard(projector)
    _revoke_managed_provider_proposal_decoders_for_kernel(kernel)


def _canonical_provider_projector_is_kernel_owned(value: object) -> bool:
    kernel = getattr(value, "_kernel", None)
    return bool(
        type(value) is CanonicalProviderProposalProjector
        and getattr(kernel, "_proposal_projector", None) is value
        and getattr(getattr(kernel, "_provider_binding", None), "provider_executor", None)
        is value._proof_port
    )


class ProviderProposalDecodedEventData(WorkbenchV2Contract):
    proposal_id: str = Field(min_length=1, max_length=192)
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    source_step_id: str = Field(min_length=1, max_length=192)
    source_attempt_id: str = Field(min_length=1, max_length=192)
    decoded: DecodedProviderProposal

    @model_validator(mode="after")
    def validate_controller_identity(self) -> Self:
        if (
            self.proposal_sha256 != canonical_sha256(self.decoded.proposal)
            or self.source_step_id != self.decoded.step_id
            or self.source_attempt_id != self.decoded.provider_attempt_id
            or self.proposal_id
            != _stable_ref(
                "proposal",
                self.decoded.step_id,
                self.decoded.provider_attempt_id,
                self.decoded.decode_sha256,
            )
        ):
            raise ValueError("decoded proposal controller identity conflicts")
        return self


class FinalizationLifecyclePort(Protocol):
    def assert_finalization_allowed(
        self,
        execution_id: str,
        *,
        allow_unclosed_children: bool = False,
    ) -> LifecycleView: ...

    def request_agent_terminal_abort(
        self,
        execution_id: str,
        *,
        terminal: TerminalProposal,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView: ...

    def enter_finalizing(
        self,
        execution_id: str,
        *,
        command_id: str,
        occurred_at_unix_ms: int,
        allow_unclosed_children: bool = False,
    ) -> LifecycleView: ...


class ControllerYieldKind(StrEnum):
    CONTINUE = "continue"
    WAITING_FOR_BEICHEN = "waiting_for_beichen"
    PROVIDER_INTENT_DURABLE = "provider_intent_durable"
    PROVIDER_RESULT_DURABLE = "provider_result_durable"
    TOOL_INTENT_DURABLE = "tool_intent_durable"
    TOOL_RESULT_DURABLE = "tool_result_durable"
    PROGRESS_PROPOSED = "progress_proposed"
    FINALIZING = "finalizing"
    CANCELLING = "cancelling"
    DORMANT = "dormant"


class ControllerYield(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    kind: ControllerYieldKind
    execution_id: str
    detail_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


def b05_event_registry() -> dict[str, type[WorkbenchV2Contract] | B05EventBodyCodec]:
    """The sole explicit schema-1.0 event registry for the B05 aggregate."""

    from .proposal_persistence import PROGRESS_BODY_CODEC, decoded_proposal_body_codec

    return {
        MAIN_ACTIVATED_EVENT: MainActivatedEventData,
        PLAN_COMMITTED_EVENT: PlanCommittedEventData,
        STEP_PROJECTION_INTENT_EVENT: StepProjectionIntentEventData,
        STEP_PROJECTION_PREPARED_EVENT: STEP_PROJECTION_PREPARED_BODY_CODEC,
        STEP_PREPARED_EVENT: STEP_PREPARED_BODY_CODEC,
        STEP_CURSOR_EVENT: StepCursorEventData,
        STEP_CLOSED_EVENT: StepClosedEventData,
        PROGRESS_COMMITTED_EVENT: PROGRESS_BODY_CODEC,
        PROVIDER_PROPOSAL_DECODED_EVENT: decoded_proposal_body_codec(ProviderProposalDecodedEventData),
        PROPOSAL_APPLIED_EVENT: ProposalAppliedEventData,
        TERMINAL_PROPOSED_EVENT: TerminalProposedEventData,
        FINALIZATION_READY_EVENT: FinalizationReadyEventData,
        CONSULTATION_PREPARED_EVENT: ConsultationPreparedEventData,
        CONSULTATION_OUTBOX_EVENT: ConsultationOutboxEventData,
        CONSULTATION_RESOLUTION_EVENT: ConsultationResolutionEventData,
        CONSULTATION_ABORTED_EVENT: ConsultationAbortedEventData,
    }


def _synthetic_record(
    *,
    fact: DomainMutationFact,
    view: LifecycleView,
    event_index: int,
) -> DomainEventRecord:
    return _domain_fact_record(
        fact,
        transaction_sequence=view.head_sequence + 1,
        transaction_sha256="0" * 64,
        generation=view.generation,
        event_index=event_index,
        event_id=f"b05-verify-{view.head_sequence + 1}-{event_index}",
        occurred_at_unix_ms=max(
            view.task_execution.updated_at_unix_ms,
            int(fact.payload.get("basis", {}).get("previous_head_sequence", 0)),
        ),
    )


_PLAN_TRANSITION_METADATA = {
    "plan_revision_id",
    "proposed_by",
    "generation_fence",
    "revision",
    "previous_plan_revision_id",
    "reason",
    "committed_sequence",
    "committed_at_unix_ms",
}


def _plan_work_payload(plan: PlanRevision, *, include_items: bool = True) -> dict:
    excluded = set(_PLAN_TRANSITION_METADATA)
    if not include_items:
        excluded.add("items")
    return plan.model_dump(mode="json", exclude=excluded)


def _same_plan_item_except_state(left, right) -> bool:
    return left.model_dump(mode="json", exclude={"state"}) == right.model_dump(
        mode="json", exclude={"state"}
    )


def _expected_progress_items(
    predecessor: PlanRevision,
    progress: ProgressCommittedEventData,
) -> tuple:
    require_autonomous_loop_plan(predecessor)
    item = predecessor.items[0]
    if item.item_id != progress.plan_item_id or item.state is not PlanItemState.ACTIVE:
        raise B05CorruptionError("autonomous progress does not close its sentinel")
    return (
        item.model_copy(update={"state": PlanItemState(progress.controller_item_state)}),
    )


class B05DomainVerifier:
    """Fail-closed B04 domain verifier for every B05 fact transition."""

    def __init__(
        self,
        *,
        reader: B05DomainReader | None,
        codec: B05EventCodec | None,
        projection_service: object | None = None,
        authority_ref: str = B05_AUTHORITY_REF,
        _unit_test_projection_facts: object | None = None,
    ) -> None:
        self._reader = reader
        self._codec = codec
        self._projection_service = projection_service
        self._authority_ref = authority_ref
        self._unit_test_projection_facts = (
            _unit_test_projection_facts is _B05_UNIT_TEST_PROJECTION_ISSUER
            and authority_ref != B05_AUTHORITY_REF
        )

    @classmethod
    def for_unit_tests(
        cls,
        *,
        reader: B05DomainReader,
        codec: B05EventCodec,
        authority_ref: str,
        projection_service: object | None = None,
    ) -> B05DomainVerifier:
        if authority_ref == B05_AUTHORITY_REF:
            raise ValueError("unit-test B05 authority must not use the production ref")
        return cls(
            reader=reader,
            codec=codec,
            projection_service=projection_service,
            authority_ref=authority_ref,
            _unit_test_projection_facts=_B05_UNIT_TEST_PROJECTION_ISSUER,
        )

    @property
    def production_projection_composed(self) -> bool:
        """True only for the exact same-root B05/B07 composition."""

        try:
            from .composition import _production_component_ready

            return _production_component_ready(
                self,
                role="b05_verifier",
                reader=self._reader,
            )
        except (AttributeError, ImportError, TypeError, ValueError):
            return False

    def __call__(self, proposal: PerTaskMutationProposal, view: LifecycleView) -> bool:
        if self._reader is None or self._codec is None:
            return False
        if proposal.authority_ref != self._authority_ref or not proposal.facts:
            return False
        try:
            stream = self._reader.read_domain_events(
                view.execution_id, event_types=None
            )
            if (
                stream.head_sequence != view.head_sequence
                or stream.head_transaction_sha256 != view.head_transaction_sha256
                or stream.generation != view.generation
            ):
                return False
            current = self._codec.fold_read_stream(self._reader, stream)
            appended = []
            previous_sha = current.head_event_sha256
            revision = current.aggregate_revision
            for index, fact in enumerate(proposal.facts):
                item = self._codec.decode_record(
                    _synthetic_record(fact=fact, view=view, event_index=index),
                    prior_event_sources=(current.decoded_events, appended),
                    artifact_store=getattr(self._reader, "task_store", self._reader),
                )
                envelope = item.envelope
                basis = envelope.basis
                if (
                    envelope.aggregate_revision != revision + 1
                    or envelope.previous_event_sha256 != previous_sha
                    or basis.execution_id != view.execution_id
                    or basis.previous_head_sequence != view.head_sequence
                    or basis.previous_head_transaction_sha256
                    != view.head_transaction_sha256
                    or basis.generation != view.generation
                    or basis.main_agent_owner_sha256
                    != canonical_sha256(view.main_agent.identity.as_ref())
                ):
                    return False
                session = view.current_session
                if (
                    session is None
                    or basis.session_id != session.session_id
                    or basis.lease_id != session.lease_id
                    or basis.lease_owner_ref != session.lease_owner_ref
                ):
                    return False
                if isinstance(item.body, PlanCommittedEventData) and (
                    item.body.predecessor.b04_head_sequence
                    != basis.previous_head_sequence
                    or item.body.predecessor.b04_head_transaction_sha256
                    != basis.previous_head_transaction_sha256
                    or item.body.predecessor.generation != basis.generation
                    or item.body.predecessor.lease_id != basis.lease_id
                ):
                    return False
                if isinstance(item.body, MainActivatedEventData) and (
                    item.body.session_id != basis.session_id
                    or item.body.lease_id != basis.lease_id
                    or item.body.main_agent_owner_sha256
                    != basis.main_agent_owner_sha256
                    or item.body.goal_sha256
                    != canonical_sha256(view.task_execution.goal)
                    or item.body.acceptance_contract_sha256
                    != canonical_sha256(view.task_execution.acceptance_contract)
                ):
                    return False
                if (
                    isinstance(item.body, StepCursorEventData)
                    and item.body.cursor.kind.value == "recovery_claim"
                    and (
                        item.body.cursor.recovery_session_id != basis.session_id
                        or item.body.cursor.recovery_generation != basis.generation
                    )
                ):
                    return False
                appended.append(item)
                previous_sha = envelope.event_sha256
                revision += 1
            self._validate_semantics(
                proposal,
                view,
                current,
                tuple(appended),
            )
        except (
            AssertionError,
            KeyError,
            TypeError,
            ValueError,
            B05ConflictError,
            B05CorruptionError,
            B05ProposalError,
        ):
            return False
        return True

    def _validate_semantics(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
        prior_state: B05FoldState,
        appended: tuple,
    ) -> None:
        # ``fold_read_stream`` has already validated the immutable prior prefix.
        # Semantic validation must inspect it, not ask Pydantic to rebuild and
        # revalidate every historical envelope for each appended fact.
        prior = prior_state.decoded_events
        events = (*prior, *appended)
        prior_bodies = tuple(item.body for item in prior)
        appended_bodies = tuple(item.body for item in appended)
        all_bodies = tuple(item.body for item in events)
        task = view.task_execution
        from .step_preparation_phase import PREPARATION_OPERATION, current_preparation_candidate

        preparation_phase = None
        if proposal.operation == PREPARATION_OPERATION:
            preparation_phase = current_preparation_candidate(self._reader, view.execution_id)
            if (
                preparation_phase is None
                or tuple(preparation_phase.b05_facts) != proposal.facts
                or preparation_phase.view != view
                or tuple(item.record.event_type for item in appended) not in {
                    (STEP_PROJECTION_INTENT_EVENT, STEP_PROJECTION_PREPARED_EVENT),
                    (STEP_PROJECTION_INTENT_EVENT, STEP_PROJECTION_PREPARED_EVENT, STEP_PREPARED_EVENT),
                }
            ):
                raise ValueError("preparation phase is foreign or has an invalid event shape")
        unresolved_consultations = unresolved_consultation_facts(prior_state, view)
        if unresolved_consultations and any(
            isinstance(
                body,
                (
                    PlanCommittedEventData,
                    StepProjectionIntentEventData,
                    StepProjectionPreparedEventData,
                    StepPreparedEventData,
                    TerminalProposedEventData,
                    FinalizationReadyEventData,
                ),
            )
            for body in appended_bodies
        ):
            raise ValueError(
                "unresolved consultation blocks plan, Step, and finalization facts"
            )

        prior_pending = pending_decoded_proposals(prior_state)
        appended_decodes = tuple(
            body
            for body in appended_bodies
            if isinstance(body, ProviderProposalDecodedEventData)
        )
        seen_proposal_ids: set[str] = set()
        seen_sources: set[tuple[str, str]] = set()
        seen_results: set[tuple[str, str]] = set()
        seen_digests: set[tuple[str, str]] = set()
        for decoded_body in appended_decodes:
            source = (
                decoded_body.source_step_id,
                decoded_body.source_attempt_id,
            )
            result = (
                decoded_body.decoded.provider_receipt_ref,
                decoded_body.decoded.provider_result_sha256,
            )
            digests = (
                decoded_body.proposal_sha256,
                decoded_body.decoded.decode_sha256,
            )
            if (
                decoded_body.proposal_id in seen_proposal_ids
                or source in seen_sources
                or result in seen_results
                or digests in seen_digests
            ):
                raise ValueError(
                    "provider proposal decode is duplicated or conflicts in one mutation"
                )
            seen_proposal_ids.add(decoded_body.proposal_id)
            seen_sources.add(source)
            seen_results.add(result)
            seen_digests.add(digests)
        if len(appended_decodes) > 1:
            raise ValueError("one mutation cannot decode multiple provider proposals")
        appended_applications = tuple(
            body
            for body in appended_bodies
            if isinstance(body, ProposalAppliedEventData)
        )
        application_ids = tuple(
            body.application.proposal_id for body in appended_applications
        )
        if len(set(application_ids)) != len(application_ids):
            raise ValueError("proposal was applied more than once in one mutation")
        closes_pending_source = bool(
            prior_pending
            and any(
                isinstance(body, StepClosedEventData)
                and body.step.step_id == prior_pending[0].source_step_id
                for body in appended_bodies
            )
        )
        applies_oldest_pending = bool(
            prior_pending
            and any(
                body.application.proposal_id == prior_pending[0].proposal_id
                for body in appended_applications
            )
        )
        if prior_pending:
            if any(
                isinstance(
                    body,
                    (
                        StepProjectionIntentEventData,
                        StepProjectionPreparedEventData,
                        StepPreparedEventData,
                    ),
                )
                for body in appended_bodies
            ):
                raise ValueError("unconsumed proposal blocks the next Step")
            if (
                any(
                    isinstance(
                        body,
                        (
                            ConsultationPreparedEventData,
                            TerminalProposedEventData,
                            FinalizationReadyEventData,
                        ),
                    )
                    for body in appended_bodies
                )
                and not applies_oldest_pending
            ):
                raise ValueError("proposal action bypasses durable consumption")
            if any(
                isinstance(body, PlanCommittedEventData) for body in appended_bodies
            ) and not (closes_pending_source or applies_oldest_pending):
                raise ValueError("plan mutation bypasses durable proposal consumption")

        appended_plan_events = tuple(
            item for item in appended if isinstance(item.body, PlanCommittedEventData)
        )
        if len(appended_plan_events) > 1:
            raise ValueError("one mutation cannot commit multiple PlanRevisions")
        if appended_plan_events:
            plan_event = appended_plan_events[0]
            plan_body = plan_event.body
            successor = plan_body.plan
            previous_plans = tuple(
                item.plan
                for item in prior_bodies
                if isinstance(item, PlanCommittedEventData)
            )
            close_events = tuple(
                item for item in appended if isinstance(item.body, StepClosedEventData)
            )
            progress_events = tuple(
                item
                for item in appended
                if isinstance(item.body, ProgressCommittedEventData)
            )
            if not previous_plans:
                initial = _initial_plan(
                    task,
                    command_id=plan_event.envelope.command_id,
                    sequence=successor.committed_sequence,
                    occurred_at_unix_ms=successor.committed_at_unix_ms,
                )
                legacy_initial = initial.model_copy(update={
                    "items": tuple(
                        item.model_copy(update={"state": PlanItemState.READY})
                        for item in initial.items
                    ),
                })
                if (
                    successor.revision != 1
                    or plan_body.predecessor.revision != 0
                    or plan_body.predecessor.plan_revision_id is not None
                    or plan_body.proposal_sha256 is not None
                    or close_events
                    or progress_events
                    or successor not in (initial, legacy_initial)
                ):
                    raise ValueError("initial PlanRevision fact shape conflicts")
                transition_kind = "initial"
            else:
                predecessor = previous_plans[-1]
                if (
                    successor.revision != predecessor.revision + 1
                    or successor.previous_plan_revision_id
                    != predecessor.plan_revision_id
                    or plan_body.predecessor.revision != predecessor.revision
                    or plan_body.predecessor.plan_revision_id
                    != predecessor.plan_revision_id
                    or plan_body.predecessor.plan_sha256
                    != canonical_sha256(predecessor)
                ):
                    raise ValueError("PlanRevision predecessor transition conflicts")
                open_steps = open_prepared_steps(prior_state)
                active_items = tuple(
                    item
                    for item in predecessor.items
                    if item.state is PlanItemState.ACTIVE
                )
                same_work = _plan_work_payload(successor) == _plan_work_payload(
                    predecessor
                )
                same_non_item_work = _plan_work_payload(
                    successor, include_items=False
                ) == _plan_work_payload(predecessor, include_items=False)

                if open_steps:
                    if (
                        len(open_steps) != 1
                        or len(active_items) != 1
                        or len(close_events) != 1
                        or len(progress_events) != 1
                    ):
                        raise ValueError(
                            "open Step permits only one atomic progress transition"
                        )
                    closed_event = close_events[0]
                    progress_event = progress_events[0]
                    closed = closed_event.body
                    progress = progress_event.body
                    prepared = open_steps[0]
                    fact_order = tuple(
                        item.envelope.aggregate_revision for item in appended
                    )
                    if (
                        not (
                            closed_event.envelope.aggregate_revision
                            < progress_event.envelope.aggregate_revision
                            < plan_event.envelope.aggregate_revision
                        )
                        or len(set(fact_order)) != len(fact_order)
                        or closed.step.step_id != prepared.step.step_id
                        or closed.active_plan_item_id != active_items[0].item_id
                        or closed.new_plan_revision_id != successor.plan_revision_id
                        or progress.step_id != prepared.step.step_id
                        or progress.plan_item_id != active_items[0].item_id
                        or progress.predecessor_plan_revision_id
                        != predecessor.plan_revision_id
                        or progress.predecessor_plan_sha256
                        != canonical_sha256(predecessor)
                        or progress.predecessor_plan_revision != predecessor.revision
                        or progress.new_plan_revision_id != successor.plan_revision_id
                        or plan_body.proposal_sha256 != progress.proposal_sha256
                        or not same_non_item_work
                        or successor.items
                        != _expected_progress_items(predecessor, progress)
                        or successor.plan_revision_id
                        != _stable_ref(
                            "plan",
                            task.execution_id,
                            predecessor.revision + 1,
                            predecessor.plan_revision_id,
                            "progress",
                            prepared.step.step_id,
                            plan_event.envelope.command_payload_sha256,
                        )
                        or successor.reason
                        != (
                            "Controller committed the model-owned autonomous terminal "
                            "decision."
                            if progress.controller_item_state
                            == PlanItemState.COMPLETED.value
                            else "Controller committed the autonomous Agent turn and "
                            "preserved its continuation."
                        )
                    ):
                        raise ValueError("Step progress PlanRevision diff conflicts")
                    transition_kind = "progress"
                elif active_items:
                    if (
                        len(active_items) != 1
                        or close_events
                        or progress_events
                        or plan_body.proposal_sha256 is not None
                        or predecessor.generation_fence >= view.generation
                        or not same_work
                        or successor.plan_revision_id
                        != _stable_ref(
                            "plan",
                            task.execution_id,
                            predecessor.revision + 1,
                            predecessor.plan_revision_id,
                            "generation-rebind",
                            view.generation,
                        )
                        or successor.reason
                        != "Controller rebound the active pre-Step plan after MainSession resume."
                    ):
                        raise ValueError(
                            "active PlanItem permits only a strict generation rebind"
                        )
                    transition_kind = "generation_rebind"
                elif (
                    predecessor.generation_fence < view.generation
                    and not close_events
                    and not progress_events
                    and plan_body.proposal_sha256 is None
                    and same_work
                    and successor.plan_revision_id
                    == _stable_ref(
                        "plan",
                        task.execution_id,
                        predecessor.revision + 1,
                        predecessor.plan_revision_id,
                        "generation-rebind",
                        view.generation,
                    )
                    and successor.reason
                    == "Controller rebound the idle plan after MainSession resume."
                ):
                    transition_kind = "generation_rebind"
                elif (
                    predecessor.generation_fence == view.generation
                    and not close_events
                    and not progress_events
                    and plan_body.proposal_sha256 is None
                    and same_non_item_work
                    and len(successor.items) == len(predecessor.items)
                ):
                    changed_items = tuple(
                        (before, after)
                        for before, after in zip(
                            predecessor.items, successor.items, strict=True
                        )
                        if before != after
                    )
                    if (
                        len(changed_items) != 1
                        or changed_items[0][0].state is not PlanItemState.READY
                        or changed_items[0][1].state is not PlanItemState.ACTIVE
                        or not _same_plan_item_except_state(*changed_items[0])
                        or not all(
                            next(
                                item
                                for item in predecessor.items
                                if item.item_id == dependency
                            ).state
                            is PlanItemState.COMPLETED
                            for dependency in changed_items[0][0].depends_on
                        )
                        or successor.plan_revision_id
                        != _stable_ref(
                            "plan",
                            task.execution_id,
                            predecessor.revision + 1,
                            predecessor.plan_revision_id,
                            "activate",
                            changed_items[0][0].item_id,
                            view.generation,
                            plan_event.envelope.command_id,
                        )
                        or successor.reason
                        != "Controller activated the next dependency-eligible PlanItem."
                    ):
                        raise ValueError("PlanItem activation diff conflicts")
                    transition_kind = "activation"
                else:
                    raise ValueError("unsupported durable agent protocol")

            required_authority = {
                "initial": ("b05.plan.commit", TaskPhase.PLANNING),
                "activation": ("b05.plan.activate_item", TaskPhase.EXECUTING),
                "generation_rebind": (
                    "b05.plan.rebind_generation",
                    TaskPhase.PLANNING,
                ),
                "progress": ("b05.step.close_progress", TaskPhase.EXECUTING),
            }[transition_kind]
            if (
                proposal.operation != required_authority[0]
                or proposal.task_phase is not required_authority[1]
            ):
                raise ValueError(
                    "mutation operation cannot widen its fact-derived transition authority"
                )

        elif any(isinstance(item, StepClosedEventData) for item in appended_bodies):
            # A running autonomous plan is stable across turns. The Step and
            # progress, not a synthetic plan revision, delimit each new turn.
            predecessor = latest_plan_revision(prior_state)
            require_autonomous_loop_plan(predecessor)
            opened = open_prepared_steps(prior_state)
            closes = tuple(item for item in appended if isinstance(item.body, StepClosedEventData))
            progresses = tuple(item for item in appended if isinstance(item.body, ProgressCommittedEventData))
            if len(opened) != 1 or len(closes) != 1 or len(progresses) != 1:
                raise ValueError("stable-plan close requires one open Step and progress")
            closed, progress = closes[0].body, progresses[0].body
            if (
                proposal.operation != "b05.step.close_progress"
                or proposal.task_phase is not TaskPhase.EXECUTING
                or proposal.current_plan_revision_id != predecessor.plan_revision_id
                or task.current_plan_revision_id != predecessor.plan_revision_id
                or predecessor.generation_fence != view.generation
                or predecessor.items[0].state is not PlanItemState.ACTIVE
                or closed.step.step_id != opened[0].step.step_id
                or closed.active_plan_item_id != predecessor.items[0].item_id
                or closed.new_plan_revision_id != predecessor.plan_revision_id
                or progress.step_id != closed.step.step_id
                or progress.plan_item_id != closed.active_plan_item_id
                or progress.new_plan_revision_id != predecessor.plan_revision_id
                or progress.controller_item_state != PlanItemState.ACTIVE.value
                or _expected_progress_items(predecessor, progress) != predecessor.items
                or closes[0].envelope.aggregate_revision >= progresses[0].envelope.aggregate_revision
            ):
                raise ValueError("stable-plan progress changes the business plan or Step binding")

        for body in appended_bodies:
            if isinstance(body, MainActivatedEventData):
                if (
                    body.execution_id != view.execution_id
                    or body.generation != view.generation
                    or body.b04_head_sequence != view.head_sequence
                    or body.b04_head_transaction_sha256 != view.head_transaction_sha256
                ):
                    raise ValueError("main activation fence conflicts")
            elif isinstance(body, PlanCommittedEventData):
                body.plan.validate_for_commit(task_execution=task)
                require_autonomous_loop_plan(body.plan)
                if (
                    body.plan.committed_sequence != view.head_sequence + 1
                    or body.predecessor.b04_head_sequence != view.head_sequence
                    or body.predecessor.b04_head_transaction_sha256
                    != view.head_transaction_sha256
                    or body.predecessor.generation != view.generation
                    or proposal.current_plan_revision_id != body.plan.plan_revision_id
                ):
                    raise ValueError("plan commit controller fence conflicts")
                previous_plans = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                )
                if body.plan.revision == 1:
                    if previous_plans or body.predecessor.plan_revision_id is not None:
                        raise ValueError("initial plan has a predecessor")
                else:
                    if not previous_plans or previous_plans[-1].plan_revision_id != (
                        body.predecessor.plan_revision_id
                    ):
                        raise ValueError(
                            "replacement predecessor is not the B05 plan head"
                        )
                    if (
                        canonical_sha256(previous_plans[-1])
                        != body.predecessor.plan_sha256
                    ):
                        raise ValueError("replacement predecessor digest conflicts")
            elif isinstance(body, StepProjectionIntentEventData):
                service = self._projection_service
                if preparation_phase is not None:
                    if (service is not preparation_phase.controller._context
                            or body != preparation_phase.intent
                            or not self.production_projection_composed):
                        raise ValueError("preparation intent is outside its B07 owner")
                elif self._unit_test_projection_facts:
                    verifier = getattr(
                        service,
                        "verify_step_projection_intent",
                        None,
                    )
                    if callable(verifier) and not verifier(body):
                        raise ValueError(
                            "Step projection intent lacks the test route/policy binding"
                        )
                else:
                    verifier = getattr(
                        service,
                        "verify_step_projection_intent",
                        None,
                    )
                    if (
                        not self.production_projection_composed
                        or not callable(verifier)
                        or not verifier(body)
                    ):
                        raise ValueError(
                            "Step projection intent lacks the production route/policy binding"
                        )
                prior_plans = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                )
                active_item = (
                    next(
                        (
                            item
                            for item in prior_plans[-1].items
                            if item.item_id == body.active_plan_item_id
                        ),
                        None,
                    )
                    if prior_plans
                    else None
                )
                session = view.current_session
                prior_same_logical = projection_intent_items(
                    prior_state,
                    execution_id=view.execution_id,
                    generation=view.generation,
                    plan_revision_id=body.plan_revision_id,
                    active_plan_item_id=body.active_plan_item_id,
                )
                if (
                    (preparation_phase is None and len(appended_bodies) != 1)
                    or (preparation_phase is None and proposal.operation != STEP_PROJECTION_INTENT_EVENT)
                    or proposal.task_phase is not TaskPhase.EXECUTING
                    or prior_same_logical
                    or open_prepared_steps(prior_state)
                    or not prior_plans
                    or prior_plans[-1].plan_revision_id != body.plan_revision_id
                    or prior_plans[-1].revision != body.plan_revision
                    or canonical_sha256(prior_plans[-1]) != body.plan_sha256
                    or body.goal_sha256 != prior_plans[-1].goal_sha256
                    or body.acceptance_contract_sha256
                    != prior_plans[-1].acceptance_contract_sha256
                    or active_item is None
                    or active_item.state is not PlanItemState.ACTIVE
                    or body.execution_id != view.execution_id
                    or body.generation != view.generation
                    or not _verify_lease_renewal_suffix(
                        self._reader,
                        execution_id=view.execution_id,
                        predecessor_sequence=body.source_b04_head_sequence,
                        predecessor_sha256=body.source_b04_head_transaction_sha256,
                        successor=view,
                    )
                    or body.plan_revision_id != task.current_plan_revision_id
                    or session is None
                    or body.session_id != session.session_id
                    or body.lease_id != session.lease_id
                    or session.lease_deadline_unix_ms is None
                    or body.lease_deadline_unix_ms
                    > session.lease_deadline_unix_ms
                ):
                    raise ValueError(
                        "Step projection intent controller fence conflicts"
                    )
            elif isinstance(body, StepProjectionPreparedEventData):
                service = self._projection_service
                if preparation_phase is not None:
                    if (service is not preparation_phase.controller._context
                            or body != preparation_phase.projection
                            or not self.production_projection_composed):
                        raise ValueError("preparation projection is outside its B07 owner")
                elif self._unit_test_projection_facts:
                    if service is not None and not service.verify_step_projection_prepared(
                        body
                    ):
                        raise ValueError(
                            "Step projection authority lacks the test B07/B03 binding"
                        )
                else:
                    if (
                        not self.production_projection_composed
                        or service is None
                        or not service.verify_step_projection_prepared(body)
                    ):
                        raise ValueError(
                            "Step projection authority lacks the production B07/B03 binding"
                        )
                if (
                    (preparation_phase is None and len(appended_bodies) != 1)
                    or (preparation_phase is None and proposal.operation != STEP_PROJECTION_PREPARED_EVENT)
                    or proposal.task_phase is not TaskPhase.EXECUTING
                ):
                    raise ValueError(
                        "Step projection authority must be one dedicated mutation"
                    )
                record = body.prepared
                request = record.projection_request
                prior_plans = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                )
                active_item = (
                    next(
                        (
                            item
                            for item in prior_plans[-1].items
                            if item.item_id == request.active_plan_item_id
                        ),
                        None,
                    )
                    if prior_plans
                    else None
                )
                prior_same_logical = tuple(
                    item
                    for item in prior_bodies
                    if isinstance(item, StepProjectionPreparedEventData)
                    and item.prepared.projection_prepared_ref
                    == record.projection_prepared_ref
                )
                appended_item = next(item for item in appended if item.body == body)
                session = view.current_session
                prior_intents = projection_intent_items(
                    prior_state,
                    execution_id=view.execution_id,
                    generation=view.generation,
                    plan_revision_id=request.plan_revision_id,
                    active_plan_item_id=request.active_plan_item_id,
                    step_id=request.step_id,
                )
                if preparation_phase is not None:
                    prior_intents = tuple(item for item in appended
                                          if isinstance(item.body, StepProjectionIntentEventData))
                if not self._unit_test_projection_facts:
                    if len(prior_intents) != 1:
                        raise ValueError(
                            "production Step projection lacks one durable intent"
                        )
                    intent_item = prior_intents[0]
                    intent = intent_item.body
                    if (
                        request != context_projection_request_from_intent(
                            intent,
                            committed_b04_sequence=(intent.source_b04_head_sequence
                                                    if preparation_phase is not None
                                                    else intent_item.record.transaction_sequence),
                            committed_b04_transaction_sha256=(intent.source_b04_head_transaction_sha256
                                                              if preparation_phase is not None
                                                              else intent_item.record.transaction_sha256),
                        )
                        or intent.route != record.route
                    ):
                        raise ValueError(
                            "production Step projection differs from its durable intent"
                        )
                if (
                    prior_same_logical
                    or open_prepared_steps(prior_state)
                    or not prior_plans
                    or prior_plans[-1].plan_revision_id != request.plan_revision_id
                    or canonical_sha256(prior_plans[-1]) != request.plan_sha256
                    or active_item is None
                    or active_item.state is not PlanItemState.ACTIVE
                    or request.execution_id != view.execution_id
                    or request.generation != view.generation
                    or not _verify_lease_renewal_suffix(
                        self._reader,
                        execution_id=view.execution_id,
                        predecessor_sequence=request.b04_head_sequence,
                        predecessor_sha256=request.b04_head_transaction_sha256,
                        successor=view,
                    )
                    or request.plan_revision_id != task.current_plan_revision_id
                    or session is None
                    or request.session_id != session.session_id
                    or request.lease_id != session.lease_id
                    or session.lease_deadline_unix_ms is None
                    or request.lease_deadline_unix_ms > session.lease_deadline_unix_ms
                    or appended_item.record.artifact_refs
                    != step_prepared_event_artifact_refs(appended_item)
                ):
                    raise ValueError(
                        "Step projection authority controller fence conflicts"
                    )
            elif isinstance(body, StepPreparedEventData):
                open_ids = {
                    item.prepared.step.step_id
                    for item in prior_bodies
                    if isinstance(item, StepPreparedEventData)
                } - {
                    item.step.step_id
                    for item in prior_bodies
                    if isinstance(item, StepClosedEventData)
                }
                if open_ids:
                    raise ValueError("one-open-Step invariant violated")
                prepared = body.prepared
                authority = prepared.projection_prepared_authority
                authority_events = tuple(
                    item
                    for item in (appended if preparation_phase is not None else prior)
                    if isinstance(item.body, StepProjectionPreparedEventData)
                    and item.body.prepared.projection_prepared_ref
                    == authority.projection_prepared_ref
                )
                prepared_event_item = next(
                    item for item in appended if item.body == body
                )
                prior_plans = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                )
                recovered_before_rebind = bool(
                    prior_plans
                    and prepared.activation.generation < view.generation
                    and prior_plans[-1].generation_fence
                    == prepared.activation.generation
                )
                if (
                    not prior_plans
                    or prepared.activation.b04_head_sequence != view.head_sequence
                    or prepared.activation.b04_head_transaction_sha256
                    != view.head_transaction_sha256
                    or (
                        prepared.activation.generation != view.generation
                        and not recovered_before_rebind
                    )
                    or prepared.step.plan_revision_id != task.current_plan_revision_id
                    or prepared.activation.plan_revision_id
                    != prior_plans[-1].plan_revision_id
                    or prepared.activation.plan_sha256
                    != canonical_sha256(prior_plans[-1])
                    or len(authority_events) != 1
                    or authority_events[0].body != prepared.projection_prepared
                    or not projection_authority_matches_item(authority, authority_events[0])
                    or prepared.budget_request.b04_head_sequence
                    < projection_authority_source_sequence(authority)
                    or prepared.budget_request.b04_head_sequence > view.head_sequence
                    or prepared_event_item.record.artifact_refs
                    != step_prepared_event_artifact_refs(prepared_event_item)
                    or (preparation_phase is None and proposal.operation != STEP_PREPARED_EVENT)
                    or proposal.task_phase is not TaskPhase.EXECUTING
                ):
                    raise ValueError("prepared Step controller fence conflicts")
            elif isinstance(body, StepCursorEventData):
                prepared_by_id = {
                    item.prepared.step.step_id: item.prepared
                    for item in all_bodies
                    if isinstance(item, StepPreparedEventData)
                }
                prepared = prepared_by_id.get(body.cursor.step_id)
                if (
                    prepared is None
                    or body.cursor.frozen_step_sha256 != prepared.frozen_snapshot_sha256
                ):
                    raise ValueError("Step cursor lacks its frozen Step")
                cursors = tuple(
                    item.cursor
                    for item in all_bodies
                    if isinstance(item, StepCursorEventData)
                    and item.cursor.step_id == body.cursor.step_id
                )
                if cursors[-1] != body.cursor or body.cursor.cursor_revision != len(
                    cursors
                ):
                    raise ValueError("Step cursor revision jumped")
                earlier = cursors[:-1]
                if body.cursor.kind in {
                    CursorKind.PROVIDER_COMPLETED,
                    CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                } and not any(
                    cursor.kind is CursorKind.PROVIDER_INTENT
                    and cursor.attempt_id == body.cursor.attempt_id
                    and cursor.request_sha256 == body.cursor.request_sha256
                    for cursor in earlier
                ):
                    raise ValueError("provider outcome lacks its durable intent")
                if body.cursor.kind in {
                    CursorKind.TOOL_COMPLETED,
                    CursorKind.TOOL_OUTCOME_UNKNOWN,
                } and not any(
                    cursor.kind is CursorKind.TOOL_INTENT
                    and cursor.attempt_id == body.cursor.attempt_id
                    and cursor.request_sha256 == body.cursor.request_sha256
                    for cursor in earlier
                ):
                    raise ValueError("tool outcome lacks its durable intent")
                terminal_kinds = {
                    CursorKind.PROVIDER_COMPLETED,
                    CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                    CursorKind.TOOL_COMPLETED,
                    CursorKind.TOOL_OUTCOME_UNKNOWN,
                }
                if body.cursor.kind in terminal_kinds and any(
                    cursor.kind in terminal_kinds
                    and cursor.attempt_id == body.cursor.attempt_id
                    for cursor in earlier
                ):
                    raise ValueError("Attempt has multiple terminal cursor facts")
                if body.cursor.kind in terminal_kinds:
                    protected = tuple(
                        receipt
                        for receipt in view.effect_start_receipts
                        if receipt.idempotency_key == body.cursor.attempt_id
                        and canonical_sha256(receipt)
                        == body.cursor.effect_start_receipt_sha256
                        and receipt.sink_claim.sink_claim_ref
                        == body.cursor.effect_start_sink_claim_ref
                    )
                    if len(protected) != 1:
                        raise ValueError(
                            "provider/tool outcome lacks one protected B04 effect-start receipt"
                        )
            elif isinstance(body, StepClosedEventData):
                prepared_ids = {
                    item.prepared.step.step_id
                    for item in prior_bodies
                    if isinstance(item, StepPreparedEventData)
                }
                closed_ids = {
                    item.step.step_id
                    for item in prior_bodies
                    if isinstance(item, StepClosedEventData)
                }
                if body.step.step_id not in prepared_ids - closed_ids:
                    raise ValueError("Step close does not own the unique open Step")
                provider_outcomes = tuple(
                    item.cursor
                    for item in prior_bodies
                    if isinstance(item, StepCursorEventData)
                    and item.cursor.step_id == body.step.step_id
                    and item.cursor.kind
                    in {
                        CursorKind.PROVIDER_COMPLETED,
                        CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                    }
                )
                if (
                    len(provider_outcomes) != 1
                    or provider_outcomes[0].receipt_ref != body.provider_receipt_ref
                ):
                    raise ValueError("Step close lacks its durable provider outcome")
                tool_outcomes = tuple(
                    item.cursor
                    for item in prior_bodies
                    if isinstance(item, StepCursorEventData)
                    and item.cursor.step_id == body.step.step_id
                    and item.cursor.kind
                    in {CursorKind.TOOL_COMPLETED, CursorKind.TOOL_OUTCOME_UNKNOWN}
                )
                if (
                    tuple(item.receipt_ref for item in tool_outcomes)
                    != body.tool_receipt_refs
                ):
                    raise ValueError("Step close tool receipt lineage conflicts")
                progress_matches = tuple(
                    item
                    for item in appended_bodies
                    if isinstance(item, ProgressCommittedEventData)
                    and item.step_id == body.step.step_id
                    and item.plan_item_id == body.active_plan_item_id
                    and item.new_plan_revision_id == body.new_plan_revision_id
                    and item.closure_verification_sha256
                    == body.closure_verification_sha256
                )
                plan_matches = tuple(
                    item
                    for item in appended_bodies
                    if isinstance(item, PlanCommittedEventData)
                    and item.plan.plan_revision_id == body.new_plan_revision_id
                )
                stable_plan = (
                    len(progress_matches) == 1
                    and progress_matches[0].predecessor_plan_revision_id
                    == body.new_plan_revision_id
                    and not appended_plan_events
                )
                if len(progress_matches) != 1 or (len(plan_matches) != 1 and not stable_plan):
                    raise ValueError(
                        "Step close must atomically commit progress and any changed plan"
                    )
            elif isinstance(body, ProgressCommittedEventData):
                closed_matches = tuple(
                    item
                    for item in appended_bodies
                    if isinstance(item, StepClosedEventData)
                    and item.step.step_id == body.step_id
                    and item.active_plan_item_id == body.plan_item_id
                )
                plan_matches = tuple(
                    item
                    for item in appended_bodies
                    if isinstance(item, PlanCommittedEventData)
                    and item.plan.plan_revision_id == body.new_plan_revision_id
                )
                predecessor_matches = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                    and item.plan.plan_revision_id == body.predecessor_plan_revision_id
                )
                if (
                    len(closed_matches) != 1
                    or len(plan_matches) > 1
                    or len(predecessor_matches) != 1
                ):
                    raise ValueError("progress lacks its atomic Step/Plan transition")
                predecessor = predecessor_matches[0]
                if (
                    body.predecessor_plan_revision != predecessor.revision
                    or body.predecessor_plan_sha256 != canonical_sha256(predecessor)
                ):
                    raise ValueError("progress predecessor PlanRevision conflicts")
                if plan_matches:
                    plan_match = plan_matches[0]
                    if (
                        plan_match.predecessor.plan_revision_id != predecessor.plan_revision_id
                        or plan_match.predecessor.plan_sha256 != body.predecessor_plan_sha256
                        or plan_match.predecessor.revision != predecessor.revision
                        or plan_match.plan.previous_plan_revision_id != predecessor.plan_revision_id
                    ):
                        raise ValueError("progress predecessor PlanRevision conflicts")
                    resulting_plan = plan_match.plan
                else:
                    if body.new_plan_revision_id != predecessor.plan_revision_id:
                        raise ValueError("progress lacks its changed PlanRevision")
                    resulting_plan = predecessor
                transitioned = next(
                    (
                        item
                        for item in resulting_plan.items
                        if item.item_id == body.plan_item_id
                    ),
                    None,
                )
                if (
                    transitioned is None
                    or transitioned.state.value != body.controller_item_state
                ):
                    raise ValueError(
                        "progress controller state conflicts with PlanRevision"
                    )
            elif isinstance(body, ProviderProposalDecodedEventData):
                if prior_pending:
                    raise ValueError("an earlier durable proposal is still unconsumed")
                provider_matches = tuple(
                    item.cursor
                    for item in prior_bodies
                    if isinstance(item, StepCursorEventData)
                    and item.cursor.step_id == body.decoded.step_id
                    and item.cursor.attempt_id == body.decoded.provider_attempt_id
                    and item.cursor.kind is CursorKind.PROVIDER_COMPLETED
                )
                if (
                    len(provider_matches) != 1
                    or provider_matches[0].receipt_ref
                    != body.decoded.provider_receipt_ref
                    or provider_matches[0].result_sha256
                    != body.decoded.provider_result_sha256
                ):
                    raise ValueError("typed proposal lacks a durable provider result")
                if any(
                    isinstance(item, ProviderProposalDecodedEventData)
                    and (
                        item.proposal_id == body.proposal_id
                        or item.source_attempt_id == body.source_attempt_id
                    )
                    for item in prior_bodies
                ):
                    raise ValueError("provider result has multiple typed proposals")
            elif isinstance(body, ProposalAppliedEventData):
                if not prior_pending:
                    raise ValueError("proposal application lacks an unconsumed decode")
                decoded_event = prior_pending[0]
                application = body.application
                expected_application = proposal_application_request(decoded_event)
                if application != expected_application:
                    raise ValueError(
                        "proposal application does not consume the oldest exact decode"
                    )
                if any(
                    isinstance(item, ProposalAppliedEventData)
                    and item.application.proposal_id == application.proposal_id
                    for item in prior_bodies
                ):
                    raise ValueError("proposal was applied more than once")
                action_events = tuple(
                    item
                    for item in appended
                    if item.envelope.command_id == application.action_command_id
                    and item.envelope.aggregate_revision
                    < next(
                        candidate.envelope.aggregate_revision
                        for candidate in appended
                        if candidate.body == body
                    )
                )
                decoded_proposal = decoded_event.decoded.proposal
                if application.application_kind is ProposalApplicationKind.PROGRESS:
                    matches = tuple(
                        item.body
                        for item in action_events
                        if isinstance(item.body, ProgressCommittedEventData)
                        and item.body.step_id == application.source_step_id
                        and item.body.proposal_sha256 == application.proposal_sha256
                    )
                elif (
                    application.application_kind is ProposalApplicationKind.CONSULTATION
                ):
                    matches = tuple(
                        item.body
                        for item in action_events
                        if isinstance(item.body, ConsultationPreparedEventData)
                        and item.body.draft_sha256 == application.proposal_sha256
                    )
                else:
                    matches = tuple(
                        item.body
                        for item in action_events
                        if isinstance(item.body, TerminalProposedEventData)
                        and item.body.proposal_sha256 == application.proposal_sha256
                    )
                if (
                    _proposal_application_kind(decoded_proposal)
                    is not application.application_kind
                    or len(matches) != 1
                    or body.result_sha256 != canonical_sha256(matches[0])
                ):
                    raise ValueError("proposal application result lineage conflicts")
            elif isinstance(body, ConsultationPreparedEventData):
                body.request.validate_for_open(task_execution=task)
                unresolved = (
                    {
                        item.request.request_id
                        for item in prior_bodies
                        if isinstance(item, ConsultationPreparedEventData)
                    }
                    - {
                        item.request_id
                        for item in prior_bodies
                        if isinstance(item, ConsultationResolutionEventData)
                    }
                    - {
                        item.request_id
                        for item in prior_bodies
                        if isinstance(item, ConsultationAbortedEventData)
                    }
                )
                if unresolved:
                    raise ValueError("one-open-consultation invariant violated")
                open_step_ids = {
                    item.prepared.step.step_id
                    for item in prior_bodies
                    if isinstance(item, StepPreparedEventData)
                } - {
                    item.step.step_id
                    for item in prior_bodies
                    if isinstance(item, StepClosedEventData)
                }
                prior_plans = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                )
                if (
                    open_step_ids
                    or not prior_plans
                    or body.checkpoint.source_sequence != view.head_sequence + 1
                    or body.checkpoint.generation != view.generation
                    or body.checkpoint.plan_revision_id != task.current_plan_revision_id
                    or body.checkpoint.plan_sha256 != canonical_sha256(prior_plans[-1])
                ):
                    raise ValueError("consultation checkpoint fence conflicts")
            elif isinstance(body, ConsultationOutboxEventData):
                prepared_ids = {
                    item.request.request_id
                    for item in appended_bodies
                    if isinstance(item, ConsultationPreparedEventData)
                } | {
                    item.request.request_id
                    for item in prior_bodies
                    if isinstance(item, ConsultationPreparedEventData)
                }
                if body.record.request_id not in prepared_ids:
                    raise ValueError("consultation outbox lacks a prepared request")
                earlier_records = tuple(
                    item.record
                    for item in prior_bodies
                    if isinstance(item, ConsultationOutboxEventData)
                    and item.record.request_id == body.record.request_id
                )
                if earlier_records:
                    previous = earlier_records[-1]
                    if (
                        previous.state.value == "suppressed"
                        or body.record.state.value == "pending"
                    ):
                        raise ValueError("consultation outbox state regressed")
            elif isinstance(body, ConsultationAbortedEventData):
                prepared_ids = {
                    item.request.request_id
                    for item in prior_bodies
                    if isinstance(item, ConsultationPreparedEventData)
                }
                if (
                    body.request_id not in prepared_ids
                    or body.execution_id != view.execution_id
                    or body.generation != view.generation
                    or (
                        view.open_consultation is not None
                        and view.open_consultation.request_id == body.request_id
                    )
                ):
                    raise ValueError("consultation abort conflicts with B04 authority")
            elif isinstance(body, ConsultationResolutionEventData):
                if view.open_consultation is not None:
                    raise ValueError(
                        "consultation resolution conflicts with open B04 state"
                    )
                if body.resumed_generation != view.generation:
                    raise ValueError("consultation resolution generation conflicts")
                suppressed = tuple(
                    item.record
                    for item in appended_bodies
                    if isinstance(item, ConsultationOutboxEventData)
                    and item.record.request_id == body.request_id
                    and item.record.state.value == "suppressed"
                )
                if len(suppressed) != 1:
                    raise ValueError("consultation resolution must suppress its outbox")
            elif isinstance(body, TerminalProposedEventData):
                _validate_terminal_proposal(
                    body.proposal,
                    acceptance=task.acceptance_contract,
                )
                if (
                    body.generation != view.generation
                    or body.plan_revision_id != task.current_plan_revision_id
                ):
                    raise ValueError("terminal proposal fence conflicts")
                prior_plans = tuple(
                    item.plan
                    for item in prior_bodies
                    if isinstance(item, PlanCommittedEventData)
                )
                if (
                    not prior_plans
                    or body.plan_sha256 != canonical_sha256(prior_plans[-1])
                    or view.open_consultation is not None
                ):
                    raise ValueError("terminal proposal lacks a closed durable plan")
                verified_artifacts = _validate_final_lineage(
                    state=prior_state,
                    view=view,
                    plan=prior_plans[-1],
                    terminal=body.proposal,
                    evidence=body.lineage_verification,
                    policy=body.terminal_policy_verification,
                )
                terminal_events = tuple(
                    item for item in appended if item.body == body
                )
                if (
                    len(terminal_events) != 1
                    or terminal_events[0].record.artifact_refs != verified_artifacts
                    or body.evidence_set_sha256
                    != canonical_sha256(
                        [item.model_dump(mode="json") for item in verified_artifacts]
                    )
                ):
                    raise ValueError("terminal proposal artifact attestation conflicts")
            elif isinstance(body, FinalizationReadyEventData):
                terminal_bodies = tuple(
                    item
                    for item in all_bodies
                    if isinstance(item, TerminalProposedEventData)
                )
                terminal_by_digest = {
                    canonical_sha256(item.proposal): item for item in terminal_bodies
                }
                terminal = terminal_by_digest.get(body.terminal_proposal_sha256)
                if (
                    terminal is None
                    or body.generation != view.generation
                    or body.plan_revision_id != task.current_plan_revision_id
                    or body.acceptance_lineage_sha256
                    != terminal.lineage_verification_sha256
                    or body.terminal_policy_sha256 != terminal.terminal_policy_sha256
                    or body.b04_barrier_evidence_sha256
                    != canonical_sha256(
                        [item.model_dump(mode="json") for item in view.barrier_evidence]
                    )
                    or view.open_consultation is not None
                ):
                    raise ValueError(
                        "finalization readiness lacks its terminal proposal"
                    )
            else:
                raise ValueError("unhandled registered B05 event body")

        prepared_appended = tuple(
            item
            for item in appended_bodies
            if isinstance(item, ConsultationPreparedEventData)
        )
        if prepared_appended:
            outbox_ids = {
                item.record.request_id
                for item in appended_bodies
                if isinstance(item, ConsultationOutboxEventData)
                and item.record.state.value == "pending"
            }
            if any(
                item.request.request_id not in outbox_ids for item in prepared_appended
            ):
                raise ValueError(
                    "consultation preparation must atomically persist its outbox"
                )
        aborted_appended = tuple(
            item
            for item in appended_bodies
            if isinstance(item, ConsultationAbortedEventData)
        )
        if aborted_appended:
            suppressed_ids = {
                item.record.request_id
                for item in appended_bodies
                if isinstance(item, ConsultationOutboxEventData)
                and item.record.state.value == "suppressed"
            }
            if any(item.request_id not in suppressed_ids for item in aborted_appended):
                raise ValueError(
                    "consultation abort must atomically suppress its outbox"
                )


def _validate_terminal_proposal(
    proposal: TerminalProposal, *, acceptance: AcceptanceContract
) -> None:
    expected = {canonical_sha256(item) for item in acceptance.criteria}
    actual = {item.acceptance_criterion_sha256 for item in proposal.acceptance_review}
    if actual != expected:
        raise B05ProposalError(
            "terminal proposal does not review every frozen criterion"
        )


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}-{canonical_sha256([str(item) for item in parts])[:48]}"


def _proposal_application_kind(proposal: ModelProposal) -> ProposalApplicationKind:
    if isinstance(proposal, ProgressProposal):
        return ProposalApplicationKind.PROGRESS
    if isinstance(proposal, ConsultationDraft):
        return ProposalApplicationKind.CONSULTATION
    if isinstance(proposal, TerminalProposal):
        return ProposalApplicationKind.TERMINAL
    raise B05CorruptionError("decoded proposal type has no controller application")


def proposal_application_request(
    decoded: ProviderProposalDecodedEventData,
) -> ProposalApplicationRequest:
    kind = _proposal_application_kind(decoded.decoded.proposal)
    unsigned = {
        "schema_version": "1.0",
        "proposal_id": decoded.proposal_id,
        "proposal_sha256": decoded.proposal_sha256,
        "source_step_id": decoded.source_step_id,
        "source_attempt_id": decoded.source_attempt_id,
        "application_kind": kind.value,
        "action_command_id": _stable_ref(
            "command", decoded.proposal_id, f"apply-{kind.value}"
        ),
    }
    return ProposalApplicationRequest(
        proposal_id=decoded.proposal_id,
        proposal_sha256=decoded.proposal_sha256,
        source_step_id=decoded.source_step_id,
        source_attempt_id=decoded.source_attempt_id,
        application_kind=kind,
        action_command_id=unsigned["action_command_id"],
        request_sha256=canonical_sha256(unsigned),
    )


def pending_decoded_proposals(
    state: B05FoldState,
) -> tuple[ProviderProposalDecodedEventData, ...]:
    decoded = tuple(
        item.body
        for item in state.decoded_events
        if isinstance(item.body, ProviderProposalDecodedEventData)
    )
    if len({item.proposal_id for item in decoded}) != len(decoded):
        raise B05CorruptionError("decoded proposal identity is not unique")
    applied = tuple(
        item.body
        for item in state.decoded_events
        if isinstance(item.body, ProposalAppliedEventData)
    )
    applied_ids = tuple(item.application.proposal_id for item in applied)
    if len(set(applied_ids)) != len(applied_ids):
        raise B05CorruptionError("proposal has multiple application receipts")
    decoded_ids = {item.proposal_id for item in decoded}
    if not set(applied_ids) <= decoded_ids:
        raise B05CorruptionError("proposal application lacks its durable decode")
    return tuple(item for item in decoded if item.proposal_id not in set(applied_ids))


def _artifact_key(artifact: ArtifactRef) -> str:
    return canonical_sha256(artifact)


def _adopt_successor_lease_fence(
    previous: LeaseFence,
    successor: LifecycleView,
) -> LeaseFence:
    current = _fence(successor)
    if (
        not _same_lease_identity(previous, current)
        or current.ledger_sequence < previous.ledger_sequence
        or current.lease_deadline_unix_ms < previous.lease_deadline_unix_ms
    ):
        raise B05ConflictError(
            "Main controller successor changed or regressed its lease fence"
        )
    return current


def _validate_final_lineage(
    *,
    state: B05FoldState,
    view: LifecycleView,
    plan: PlanRevision,
    terminal: TerminalProposal,
    evidence: FinalEvidenceVerification,
    policy: TerminalPolicyVerification,
) -> tuple[ArtifactRef, ...]:
    require_autonomous_loop_plan(plan)
    if (
        evidence.execution_id != view.execution_id
        or evidence.generation != view.generation
        or evidence.plan_revision_id != plan.plan_revision_id
        or evidence.plan_sha256 != canonical_sha256(plan)
        or evidence.terminal_proposal_sha256 != canonical_sha256(terminal)
        or policy.execution_id != view.execution_id
        or policy.terminal_proposal_sha256 != canonical_sha256(terminal)
    ):
        raise B05CorruptionError("terminal verifiers returned foreign authority")
    closed = tuple(
        item.body for item in state.decoded_events
        if isinstance(item.body, StepClosedEventData)
    )
    if not closed:
        raise B05ConflictError("zero-Step plans cannot become finalization-ready")
    if plan.items[0].state is not PlanItemState.COMPLETED:
        raise B05ConflictError("autonomous sentinel is not controller-completed")
    closed_by_id = {item.step.step_id: item for item in closed}
    if len(closed_by_id) != len(closed):
        raise B05CorruptionError("Step closure lineage contains duplicate identities")
    durable_artifacts = {
        _artifact_key(artifact): artifact
        for event in state.decoded_events
        for artifact in b05_event_artifact_dependencies(event)
    }
    proof_by_criterion = {
        item.acceptance_criterion_sha256: item for item in evidence.acceptance_proofs
    }
    expected_criteria = {
        item.acceptance_criterion_sha256 for item in plan.acceptance_coverage
    }
    review_by_criterion = {
        item.acceptance_criterion_sha256: item for item in terminal.acceptance_review
    }
    if set(proof_by_criterion) != expected_criteria:
        raise B05CorruptionError("evidence verifier did not prove every criterion")
    verified_keys = {_artifact_key(item) for item in evidence.verified_artifact_refs}
    referenced_keys = {
        _artifact_key(item)
        for review in terminal.acceptance_review
        for item in review.evidence_refs
    } | {_artifact_key(item) for item in terminal.overall_evidence_refs}
    if verified_keys != referenced_keys or not verified_keys <= set(durable_artifacts):
        raise B05CorruptionError(
            "autonomous terminal ArtifactRefs lack durable physical authority"
        )
    for criterion, proof in proof_by_criterion.items():
        review = review_by_criterion.get(criterion)
        if (
            review is None
            or not proof.closed_step_ids
            or any(step_id not in closed_by_id for step_id in proof.closed_step_ids)
            or {_artifact_key(item) for item in proof.artifact_refs}
            != {_artifact_key(item) for item in review.evidence_refs}
        ):
            raise B05CorruptionError(
                "autonomous terminal physical verification is inconsistent"
            )
    return tuple(evidence.verified_artifact_refs)


class MainAgentController:
    """B05 controller skeleton. It has no chat, steering, pause, or terminal writer API."""

    def __init__(
        self,
        *,
        admission: AdmissionSnapshotPort | None,
        domain_reader: B05DomainReader | None,
        writer: B05FencedWriter | None,
        codec: B05EventCodec | None,
        planning: PlanningController | None,
        steps: StepController | None,
        consultation: ConsultationController | None,
        finalization: FinalizationLifecyclePort | None,
        proposal_decoder: CanonicalProviderProposalProjector | None,
        prompt_registry: TrustedPromptRegistryPort | None,
        prompt_context: TrustedPromptContextPort | None,
        evidence_lineage: FinalEvidenceLineageVerifier | None,
        terminal_policy: TerminalPolicyVerifier | None,
        child_allocation_guidance: Callable[..., ModelSafeChildAllocationGuidance | None]
        | None = None,
        authority_ref: str = B05_AUTHORITY_REF,
    ) -> None:
        self._admission = admission
        self._reader = domain_reader
        self._writer = writer
        self._codec = codec
        self._planning = planning
        self._steps = steps
        self._consultation = consultation
        self._finalization = finalization
        if proposal_decoder is not None and not _canonical_provider_projector_is_issued(
            proposal_decoder
        ):
            raise B05DormantError(
                "proposal decoding requires an issued canonical result projector"
            )
        self._proposal_decoder = proposal_decoder
        self._prompt_registry = prompt_registry
        self._prompt_context = prompt_context
        self._child_allocation_guidance = child_allocation_guidance
        self._evidence_lineage = evidence_lineage
        self._terminal_policy = terminal_policy
        self._authority_ref = authority_ref

    def _core(
        self,
    ) -> tuple[AdmissionSnapshotPort, B05DomainReader, B05FencedWriter, B05EventCodec]:
        if (
            self._admission is None
            or self._reader is None
            or self._writer is None
            or self._codec is None
        ):
            raise B05DormantError("B05 MainAgent adapters are not fully composed")
        return self._admission, self._reader, self._writer, self._codec

    def activate(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> MainActivatedEventData:
        admission, reader, writer, codec = self._core()
        semantic = canonical_sha256(
            {"operation": "main_activate", "execution_id": execution_id}
        )
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=MAIN_ACTIVATED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, MainActivatedEventData)
            return replay
        snapshot = admission.read_admission_snapshot(execution_id)
        if snapshot is None:
            raise B05DormantError("frozen admission snapshot is unavailable")
        view = reader.read_lifecycle_view(execution_id)
        task = view.task_execution
        if task.lifecycle_state is not TaskLifecycleState.ACTIVE:
            raise B05ConflictError("MainAgent activation requires active B04 ownership")
        if (
            snapshot.request.goal != task.goal
            or snapshot.request.acceptance_contract != task.acceptance_contract
            or task.admission_task_settings_sha256
            != snapshot.task_settings_snapshot.snapshot_sha256
        ):
            raise B05CorruptionError(
                "admission and B04 task/settings facts disagree"
            )
        body = MainActivatedEventData(
            execution_id=execution_id,
            admission_request_sha256=snapshot.request_sha256,
            goal_sha256=canonical_sha256(task.goal),
            acceptance_contract_sha256=canonical_sha256(task.acceptance_contract),
            generation=view.generation,
            session_id=lease_fence.session_id,
            lease_id=lease_fence.lease_id,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            main_agent_owner_sha256=canonical_sha256(task.main_agent_identity.as_ref()),
        )
        fact = codec.make_fact(
            event_type=MAIN_ACTIVATED_EVENT,
            body=body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
        )
        writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.main.activate",
                task_phase=TaskPhase.PLANNING,
                facts=(fact,),
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        return body

    def resume(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> ConsultationResolutionEventData | None:
        _admission, reader, _writer, codec = self._core()
        if self._consultation is None:
            raise B05DormantError("consultation controller is not composed")
        state = codec.read_fold(reader, execution_id)
        view = reader.read_lifecycle_view(execution_id)
        unresolved = unresolved_consultation_facts(state, view)
        if not unresolved:
            return None
        if view.task_execution.lifecycle_state in {
            TaskLifecycleState.WAITING_FOR_BEICHEN,
            TaskLifecycleState.QUEUED,
        }:
            return None
        return self._consultation.record_resolution_after_resume(
            execution_id,
            request_id=unresolved[-1].request.request_id,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def recover_session(
        self,
        prepared: PreparedStepSnapshot,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ):
        if self._steps is None:
            raise B05DormantError("Step controller is not composed")
        return self._steps.recover_step(
            prepared,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    @staticmethod
    def _validate_prompt_projection(
        projection: RegisteredPromptProjection,
        request: PromptProjectionRequest,
    ) -> None:
        if (
            projection.request_sha256 != canonical_sha256(request)
            or projection.execution_id != request.execution_id
            or projection.generation != request.generation
            or projection.b04_head_sequence != request.b04_head_sequence
            or projection.b04_head_transaction_sha256
            != request.b04_head_transaction_sha256
            or projection.plan_revision_id != request.plan_revision_id
            or projection.plan_sha256 != request.plan_sha256
        ):
            raise B05CorruptionError(
                "trusted prompt projection is for another frozen request"
            )

    def _build_provider_prompt(
        self,
        execution_id: str,
        *,
        prepared: PreparedStepSnapshot,
    ) -> FrozenProviderPrompt:
        admission, reader, _writer, codec = self._core()
        if self._prompt_registry is None or self._prompt_context is None:
            raise B05DormantError(
                "trusted B07 prompt registry/context ports are not composed"
            )
        snapshot = admission.read_admission_snapshot(execution_id)
        if snapshot is None:
            raise B05DormantError("frozen admission snapshot is unavailable")
        state = codec.read_fold(reader, execution_id)
        lifecycle_view = reader.read_lifecycle_view(execution_id)
        plan = latest_plan_revision(state)
        if (
            snapshot.execution_id != execution_id
            or plan.plan_revision_id != prepared.activation.plan_revision_id
            or canonical_sha256(plan) != prepared.activation.plan_sha256
            or snapshot.request_sha256 != prepared.activation.admission_request_sha256
        ):
            raise B05ConflictError("provider prompt admission/plan lineage is stale")
        projection_basis = prepared.projection_request
        request = PromptProjectionRequest(
            execution_id=projection_basis.execution_id,
            generation=projection_basis.generation,
            b04_head_sequence=projection_basis.b04_head_sequence,
            b04_head_transaction_sha256=(projection_basis.b04_head_transaction_sha256),
            lease_id=projection_basis.lease_id,
            admission_request_sha256=projection_basis.admission_request_sha256,
            goal_sha256=projection_basis.goal_sha256,
            acceptance_contract_sha256=(projection_basis.acceptance_contract_sha256),
            plan_revision_id=projection_basis.plan_revision_id,
            plan_sha256=projection_basis.plan_sha256,
        )
        read_frozen_prompt = getattr(
            self._prompt_context,
            "read_frozen_provider_prompt",
            None,
        )
        if callable(read_frozen_prompt) and self._prompt_context is self._prompt_registry:
            prompt = read_frozen_prompt(request)
        else:
            registered = self._prompt_registry.read_registered_projection(request)
            context = self._prompt_context.read_context_projection(request)
            self._validate_prompt_projection(registered, request)
            if context is not None:
                self._validate_prompt_projection(context, request)
            resolutions = tuple(
                item.body
                for item in state.decoded_events
                if isinstance(item.body, ConsultationResolutionEventData)
            )
            prompt_input = CanonicalPromptInput(
                canonical_goal=snapshot.request.goal,
                acceptance_contract=snapshot.request.acceptance_contract,
                context=_thaw_json_containers(snapshot.request.context),
                task_files=snapshot.request.task_files,
                asset_bindings=snapshot.request.asset_bindings,
                business_input=_thaw_json_containers(snapshot.request.business_input),
                registered_projection=registered,
                plan_revision=plan,
                context_projection=context,
                evidence_refs=prepared.projection.artifact_refs,
                child_allocation_guidance=(
                    prepared.projection_request.child_allocation_guidance
                ),
                authenticated_beichen_consultation_allowed=(
                    lifecycle_view.task_execution.origin.origin_kind
                    is TaskOriginKind.BEICHEN
                    and lifecycle_view.task_execution.origin.beichen_consultation_allowed
                ),
                scoped_consultation_resolution=resolutions[-1] if resolutions else None,
            )
            prompt = freeze_provider_prompt(prompt_input)
        private_step_values = {
            prepared.activation.session_id,
            prepared.activation.lease_id,
            prepared.activation.main_agent_owner_sha256,
            prepared.activation.admission_request_sha256,
            prepared.route.provider_ref,
            prepared.route.model_option_ref,
            prepared.route.reasoning_option_ref,
            prepared.route.private_route_fingerprint,
            prepared.route.capability.capability_envelope_sha256,
            prepared.route.capability.tool_catalog_sha256,
        }
        try:
            validate_provider_control_metadata(
                prompt.accepted_model_safe_payload(),
                forbidden_values=private_step_values,
                forbidden_value_categories={
                    value: "step-route" for value in private_step_values
                },
            )
        except ValueError as exc:
            raise B05CorruptionError(
                "provider prompt contains private Step route or authority values"
            ) from exc
        if (
            prompt.prompt_sha256 != prepared.projection.exact_serialized_bytes_sha256
            or len(prompt.serialized_prompt_utf8.encode("utf-8"))
            != prepared.projection.exact_serialized_size_bytes
        ):
            raise B05CorruptionError(
                "B07 exact serialized prompt differs from the controller allowlist"
            )
        return prompt

    def _decode_provider_result(
        self,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> DecodedProviderProposal:
        _admission, reader, writer, codec = self._core()
        if self._proposal_decoder is None:
            raise B05DormantError("typed provider proposal decoder is not composed")
        if (
            cursor.kind is not CursorKind.PROVIDER_COMPLETED
            or cursor.receipt_ref is None
            or cursor.result_sha256 is None
        ):
            raise B05ConflictError(
                "only a durable known provider result can be decoded"
            )
        state = codec.read_fold(reader, prepared.activation.execution_id)
        durable_matches = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.attempt_id == cursor.attempt_id
            and item.body.cursor.kind is CursorKind.PROVIDER_COMPLETED
        )
        if len(durable_matches) != 1 or durable_matches[0] != cursor:
            raise B05ConflictError("provider cursor is not the durable Attempt result")
        existing = tuple(
            item.body
            for item in state.decoded_events
            if isinstance(item.body, ProviderProposalDecodedEventData)
            and item.body.decoded.provider_attempt_id == cursor.attempt_id
        )
        if len(existing) > 1:
            raise B05CorruptionError("provider Attempt has multiple typed decodes")
        if existing:
            return existing[0].decoded
        if pending_decoded_proposals(state):
            raise B05ConflictError(
                "an earlier durable proposal must be applied before another decode"
            )
        decode_cut = reader.read_lifecycle_view(prepared.activation.execution_id)
        basis_from_view(decode_cut, lease_fence)
        with diagnostic_span("provider_result.prompt.build", caller="main"):
            prompt = self._build_provider_prompt(
                prepared.activation.execution_id, prepared=prepared
            )
        with diagnostic_span("provider_result.decode", caller="main"):
            decoded = self._proposal_decoder.project_durable_result(
                prepared=prepared,
                cursor=cursor,
                prompt=prompt,
            )
        if (
            decoded.step_id != prepared.step.step_id
            or decoded.provider_attempt_id != cursor.attempt_id
            or decoded.provider_receipt_ref != cursor.receipt_ref
            or decoded.provider_result_sha256 != cursor.result_sha256
            or decoded.frozen_step_sha256 != prepared.frozen_snapshot_sha256
            or decoded.prompt_sha256 != prompt.prompt_sha256
        ):
            raise B05CorruptionError(
                "typed provider decode is not bound to its durable result"
            )
        _main_session_checkpoint(prepared.activation.execution_id)
        view = reader.read_lifecycle_view(prepared.activation.execution_id)
        refreshed_fence = _fence(view)
        if (
            not _verify_lease_renewal_suffix(
                reader,
                execution_id=prepared.activation.execution_id,
                predecessor_sequence=decode_cut.head_sequence,
                predecessor_sha256=decode_cut.head_transaction_sha256,
                successor=view,
            )
            or not _same_lease_identity(lease_fence, refreshed_fence)
        ):
            raise B05ConflictError(
                "provider decode changed business authority or lost its Main owner"
            )
        lease_fence = refreshed_fence
        occurred_at_unix_ms = max(
            occurred_at_unix_ms,
            view.task_execution.updated_at_unix_ms,
        )
        semantic = canonical_sha256(
            {
                "operation": "decode_provider_result",
                "step_id": prepared.step.step_id,
                "attempt_id": cursor.attempt_id,
                "result_sha256": cursor.result_sha256,
            }
        )
        decoded_body = ProviderProposalDecodedEventData(
            proposal_id=_stable_ref(
                "proposal",
                decoded.step_id,
                decoded.provider_attempt_id,
                decoded.decode_sha256,
            ),
            proposal_sha256=canonical_sha256(decoded.proposal),
            source_step_id=decoded.step_id,
            source_attempt_id=decoded.provider_attempt_id,
            decoded=decoded,
        )
        fact = codec.make_fact(
            event_type=PROVIDER_PROPOSAL_DECODED_EVENT,
            body=decoded_body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
        )
        with diagnostic_span("provider_result.proposal.durable_write", caller="main"):
            writer.apply_fenced_domain_mutation(
                prepared.activation.execution_id,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                proposal=PerTaskMutationProposal(
                    authority_ref=self._authority_ref,
                    operation="b05.provider.proposal_decoded",
                    task_phase=TaskPhase.REVIEWING,
                    facts=(fact,),
                    occurred_at_unix_ms=occurred_at_unix_ms,
                ),
                observed_wall_clock_unix_ms=occurred_at_unix_ms,
            )
        return decoded

    def request_finalization(
        self,
        execution_id: str,
        terminal: TerminalProposal,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        return self._request_finalization(
            execution_id,
            terminal,
            application=None,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def apply_decoded_terminal(
        self,
        execution_id: str,
        terminal: TerminalProposal,
        *,
        application: ProposalApplicationRequest,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        return self._request_finalization(
            execution_id,
            terminal,
            application=application,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def _request_finalization(
        self,
        execution_id: str,
        terminal: TerminalProposal,
        *,
        application: ProposalApplicationRequest | None,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        admission_port, reader, writer, codec = self._core()

        def maintain_finalization_lease(
            predecessor: LifecycleView,
        ) -> LifecycleView:
            nonlocal lease_fence, occurred_at_unix_ms
            checkpointed = _main_session_checkpoint(
                execution_id,
                generation=lease_fence.generation,
            )
            successor = reader.read_lifecycle_view(execution_id)
            successor_fence = _adopt_successor_lease_fence(
                lease_fence,
                successor,
            )
            if (
                checkpointed is not None
                and checkpointed != successor_fence
            ) or not _verify_lease_renewal_suffix(
                reader,
                execution_id=execution_id,
                predecessor_sequence=predecessor.head_sequence,
                predecessor_sha256=predecessor.head_transaction_sha256,
                successor=successor,
            ):
                raise B05ConflictError(
                    "finalization lease maintenance crossed business authority"
                )
            lease_fence = successor_fence
            occurred_at_unix_ms = max(
                occurred_at_unix_ms,
                successor.task_execution.updated_at_unix_ms,
            )
            return successor

        if (
            self._finalization is None
            or self._evidence_lineage is None
            or self._terminal_policy is None
        ):
            raise B05DormantError(
                "B04/B07/B09 finalization evidence adapters are not composed"
            )
        semantic = canonical_sha256(
            {
                "operation": "request_finalization",
                "execution_id": execution_id,
                "terminal": terminal.model_dump(mode="json"),
            }
        )
        state = codec.read_fold(reader, execution_id)
        ready_replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=FINALIZATION_READY_EVENT,
        )
        if ready_replay is None:
            pending = pending_decoded_proposals(state)
            if pending and application is None:
                raise B05ConflictError(
                    "unconsumed durable proposal blocks direct finalization"
                )
            if application is not None and (
                not pending
                or proposal_application_request(pending[0]) != application
                or application.application_kind is not ProposalApplicationKind.TERMINAL
                or application.proposal_sha256 != canonical_sha256(terminal)
                or application.action_command_id != command_id
            ):
                raise B05CorruptionError(
                    "decoded terminal application identity conflicts"
                )
            admission = admission_port.read_admission_snapshot(execution_id)
            if admission is None:
                raise B05DormantError("frozen admission snapshot is unavailable")
            current = reader.read_lifecycle_view(execution_id)
            plan_revision = latest_plan_revision(state)
            _validate_terminal_proposal(
                terminal, acceptance=admission.request.acceptance_contract
            )
            if open_prepared_steps(state):
                raise B05ConflictError("open Step blocks finalization readiness")
            if unresolved_consultation_facts(state, current):
                raise B05ConflictError(
                    "unresolved consultation blocks finalization readiness"
                )
            if not any(
                isinstance(item.body, StepClosedEventData)
                for item in state.decoded_events
            ):
                raise B05ConflictError(
                    "zero-Step plans cannot become finalization-ready"
                )
            if (
                admission.execution_id != execution_id
                or admission.request.goal != current.task_execution.goal
                or admission.request.acceptance_contract
                != current.task_execution.acceptance_contract
                or plan_revision.plan_revision_id
                != current.task_execution.current_plan_revision_id
                or plan_revision.generation_fence != current.generation
            ):
                raise B05ConflictError(
                    "finalization admission/plan/generation fence is stale"
                )
            basis_from_view(current, lease_fence)
            session = current.current_session
            if (
                lease_owner_ref != lease_fence.lease_owner_ref
                or session is None
                or session.state
                not in {
                    AgentSessionState.LEASED,
                    AgentSessionState.RUNNING,
                    AgentSessionState.RELEASING,
                }
                or session.session_id != lease_fence.session_id
                or session.lease_id != lease_fence.lease_id
                or session.lease_owner_ref != lease_fence.lease_owner_ref
                or session.generation != lease_fence.generation
                or session.lease_generation != lease_fence.generation
                or session.lease_deadline_unix_ms
                != lease_fence.lease_deadline_unix_ms
                or occurred_at_unix_ms >= lease_fence.lease_deadline_unix_ms
            ):
                raise B05ConflictError("finalization writer lease is stale")
            current = maintain_finalization_lease(current)
            try:
                refreshed = self._finalization.assert_finalization_allowed(
                    execution_id,
                    allow_unclosed_children=(
                        terminal.disposition is TerminalDisposition.COMPLETED
                    ),
                )
            except FinalizationBlockedError:
                if terminal.disposition not in {
                    TerminalDisposition.FAILED,
                    TerminalDisposition.BLOCKED,
                }:
                    raise
                return self._finalization.request_agent_terminal_abort(
                    execution_id,
                    terminal=terminal,
                    command_id=command_id,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                )
            session = refreshed.current_session
            if (
                refreshed.execution_id != lease_fence.task_execution_id
                or refreshed.task_execution.lifecycle_state
                is not TaskLifecycleState.ACTIVE
                or refreshed.generation != lease_fence.generation
                or session is None
                or session.state
                not in {
                    AgentSessionState.LEASED,
                    AgentSessionState.RUNNING,
                    AgentSessionState.RELEASING,
                }
                or session.session_id != lease_fence.session_id
                or session.lease_id != lease_fence.lease_id
                or session.lease_owner_ref != lease_fence.lease_owner_ref
                or session.generation != lease_fence.generation
                or session.lease_generation != lease_fence.generation
                or session.lease_deadline_unix_ms
                != lease_fence.lease_deadline_unix_ms
            ):
                raise B05ConflictError(
                    "finalization writer lease changed during barrier refresh"
                )
            refreshed = maintain_finalization_lease(refreshed)
            state = codec.read_fold(reader, execution_id)
            current = reader.read_lifecycle_view(execution_id)
            plan_revision = latest_plan_revision(state)
            if pending_decoded_proposals(state) != pending:
                raise B05ConflictError(
                    "finalization proposal identity changed during barrier refresh"
                )
            _validate_terminal_proposal(
                terminal, acceptance=admission.request.acceptance_contract
            )
            if open_prepared_steps(state):
                raise B05ConflictError("open Step blocks finalization readiness")
            if unresolved_consultation_facts(state, current):
                raise B05ConflictError(
                    "unresolved consultation blocks finalization readiness"
                )
            if (
                current.task_execution.lifecycle_state
                is not TaskLifecycleState.ACTIVE
                or current.head_transaction_sha256
                != refreshed.head_transaction_sha256
                or admission.execution_id != execution_id
                or admission.request.goal != current.task_execution.goal
                or admission.request.acceptance_contract
                != current.task_execution.acceptance_contract
                or plan_revision.plan_revision_id
                != current.task_execution.current_plan_revision_id
                or plan_revision.generation_fence != current.generation
            ):
                raise B05ConflictError(
                    "finalization state changed during barrier refresh"
                )
            evidence = self._evidence_lineage.verify_final_evidence(
                execution_id=execution_id,
                generation=current.generation,
                plan=plan_revision,
                state=state,
                terminal=terminal,
            )
            current = maintain_finalization_lease(current)
            policy = self._terminal_policy.verify_terminal_policy(
                execution_id=execution_id,
                acceptance=admission.request.acceptance_contract,
                terminal=terminal,
                evidence=evidence,
            )
            artifact_refs = _validate_final_lineage(
                state=state,
                view=current,
                plan=plan_revision,
                terminal=terminal,
                evidence=evidence,
                policy=policy,
            )
            view = maintain_finalization_lease(current)
            refreshed_state = codec.read_fold(reader, execution_id)
            if (
                view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
                or view.task_execution.current_plan_revision_id
                != plan_revision.plan_revision_id
                or plan_revision.generation_fence != view.generation
                or refreshed_state.decoded_events != state.decoded_events
            ):
                raise B05ConflictError("finalization plan/generation fence is stale")
            state = refreshed_state
            terminal_data = TerminalProposedEventData(
                proposal=terminal,
                proposal_sha256=canonical_sha256(terminal),
                plan_revision_id=plan_revision.plan_revision_id,
                plan_sha256=canonical_sha256(plan_revision),
                generation=view.generation,
                evidence_set_sha256=canonical_sha256(
                    [item.model_dump(mode="json") for item in artifact_refs]
                ),
                lineage_verification=evidence,
                terminal_policy_verification=policy,
                lineage_verification_sha256=evidence.verification_sha256,
                terminal_policy_sha256=policy.verification_sha256,
            )
            barrier_digest = canonical_sha256(
                [item.model_dump(mode="json") for item in view.barrier_evidence]
            )
            ready = FinalizationReadyEventData(
                terminal_proposal_sha256=canonical_sha256(terminal),
                plan_revision_id=plan_revision.plan_revision_id,
                plan_sha256=canonical_sha256(plan_revision),
                generation=view.generation,
                b04_barrier_evidence_sha256=barrier_digest,
                no_open_step=True,
                no_open_consultation=True,
                acceptance_lineage_sha256=evidence.verification_sha256,
                terminal_policy_sha256=policy.verification_sha256,
            )
            terminal_fact = codec.make_fact(
                event_type=TERMINAL_PROPOSED_EVENT,
                body=terminal_data,
                command_id=command_id,
                command_payload_sha256=semantic,
                basis=basis_from_view(view, lease_fence),
                previous_state=state,
                artifact_refs=artifact_refs,
            )
            intermediate = advance_fold_for_fact(
                state, terminal_fact, generation=view.generation
            )
            ready_fact = codec.make_fact(
                event_type=FINALIZATION_READY_EVENT,
                body=ready,
                command_id=command_id,
                command_payload_sha256=semantic,
                basis=basis_from_view(view, lease_fence),
                previous_state=intermediate,
                artifact_refs=artifact_refs,
            )
            facts = (terminal_fact, ready_fact)
            if application is not None:
                application_state = advance_fold_for_fact(
                    intermediate, ready_fact, generation=view.generation
                )
                application_fact = codec.make_fact(
                    event_type=PROPOSAL_APPLIED_EVENT,
                    body=proposal_applied_body(
                        application,
                        result_sha256=canonical_sha256(terminal_data),
                    ),
                    command_id=command_id,
                    command_payload_sha256=semantic,
                    basis=basis_from_view(view, lease_fence),
                    previous_state=application_state,
                    artifact_refs=artifact_refs,
                )
                facts = (terminal_fact, ready_fact, application_fact)
            writer.apply_fenced_domain_mutation(
                execution_id,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                proposal=PerTaskMutationProposal(
                    authority_ref=self._authority_ref,
                    operation="b05.finalization.ready",
                    task_phase=TaskPhase.RECONCILING,
                    facts=facts,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                ),
                observed_wall_clock_unix_ms=occurred_at_unix_ms,
            )
            record_timeline_event(
                "main.terminal-proposal-durable",
                caller="main",
                outcome="completed",
                critical=True,
            )
        else:
            assert isinstance(ready_replay, FinalizationReadyEventData)
            if application is not None:
                applied_replay = codec.replay_body(
                    state,
                    command_id=command_id,
                    command_payload_sha256=semantic,
                    event_type=PROPOSAL_APPLIED_EVENT,
                )
                if not isinstance(applied_replay, ProposalAppliedEventData):
                    raise B05CorruptionError(
                        "decoded terminal replay lacks its application receipt"
                    )
        return self._finalization.enter_finalizing(
            execution_id,
            command_id=_stable_ref("command", command_id, "enter-finalizing"),
            occurred_at_unix_ms=occurred_at_unix_ms,
            allow_unclosed_children=(
                terminal.disposition is TerminalDisposition.COMPLETED
            ),
        )

    def run_until_yield(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
        max_controller_cycles: int = 8,
    ) -> ControllerYield:
        """Auto-continue non-chat controller turns until an external boundary."""

        if max_controller_cycles < 1:
            raise ValueError("controller cycle bound must be positive")
        _admission, reader, _writer, codec = self._core()
        for cycle in range(max_controller_cycles):
            view = reader.read_lifecycle_view(execution_id)
            state = codec.read_fold(reader, execution_id)
            ready_events = tuple(
                item
                for item in state.decoded_events
                if isinstance(item.body, FinalizationReadyEventData)
            )

            unresolved = unresolved_consultation_facts(state, view)
            prepared_obligations = tuple(
                item
                for item in unresolved
                if consultation_preparation_state(
                    state, view, request_id=item.request.request_id
                )
                is ConsultationPreparationState.PREPARED
            )
            if prepared_obligations:
                if len(prepared_obligations) != 1:
                    raise B05CorruptionError(
                        "multiple PREPARED consultation obligations are unresolved"
                    )
                if self._consultation is None:
                    raise B05DormantError("consultation recovery is not composed")
                recovered = self._consultation.recover_prepared_consultation(
                    execution_id,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    command_id=_stable_ref(
                        "command",
                        prepared_obligations[0].request.request_id,
                        "recover-prepared",
                    ),
                    occurred_at_unix_ms=occurred_at_unix_ms,
                )
                if recovered is None:
                    raise B05CorruptionError(
                        "PREPARED consultation disappeared during recovery"
                    )
                if recovered.state is ConsultationPreparationState.WAITING_COMMITTED:
                    return ControllerYield(
                        kind=ControllerYieldKind.WAITING_FOR_BEICHEN,
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(recovered),
                    )
                if recovered.state is ConsultationPreparationState.PREPARED:
                    raise B05ConflictError(
                        "PREPARED consultation remains an unresolved obligation"
                    )
                refreshed = reader.read_lifecycle_view(execution_id)
                if (
                    refreshed.task_execution.lifecycle_state
                    is TaskLifecycleState.ACTIVE
                ):
                    lease_fence = _adopt_successor_lease_fence(
                        lease_fence, refreshed
                    )
                    continue
                view = refreshed
                state = codec.read_fold(reader, execution_id)
                unresolved = unresolved_consultation_facts(state, view)

            if (
                view.task_execution.lifecycle_state
                is TaskLifecycleState.WAITING_FOR_BEICHEN
            ):
                return ControllerYield(
                    kind=ControllerYieldKind.WAITING_FOR_BEICHEN,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256(view.open_consultation),
                )
            if (
                view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
                and not ready_events
            ):
                return ControllerYield(
                    kind=ControllerYieldKind.CANCELLING,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256("cancelling"),
                )
            if view.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING:
                return ControllerYield(
                    kind=ControllerYieldKind.FINALIZING,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256(view.head_transaction_sha256),
                )
            if unresolved:
                resolution = self.resume(
                    execution_id,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    command_id=_stable_ref(
                        "command",
                        unresolved[0].request.request_id,
                        "record-resolution",
                    ),
                    occurred_at_unix_ms=occurred_at_unix_ms,
                )
                if resolution is None:
                    raise B05ConflictError(
                        "unresolved consultation blocks ordinary controller work"
                    )
                refreshed = reader.read_lifecycle_view(execution_id)
                lease_fence = _adopt_successor_lease_fence(
                    lease_fence, refreshed
                )
                continue

            if ready_events:
                if self._finalization is None:
                    raise B05DormantError("finalization lifecycle is not composed")
                ready = ready_events[-1].body
                terminal_events = tuple(
                    item.body
                    for item in state.decoded_events
                    if isinstance(item.body, TerminalProposedEventData)
                    and canonical_sha256(item.body.proposal)
                    == ready.terminal_proposal_sha256
                )
                if len(terminal_events) != 1:
                    raise B05CorruptionError(
                        "finalization readiness lacks one terminal proposal"
                    )
                result = self._finalization.enter_finalizing(
                    execution_id,
                    command_id=_stable_ref(
                        "command",
                        ready_events[-1].envelope.command_id,
                        "enter-finalizing",
                    ),
                    occurred_at_unix_ms=occurred_at_unix_ms,
                    allow_unclosed_children=(
                        terminal_events[0].proposal.disposition
                        is TerminalDisposition.COMPLETED
                    ),
                )
                return ControllerYield(
                    kind=ControllerYieldKind.FINALIZING,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256(result.head_transaction_sha256),
                )

            pending = pending_decoded_proposals(state)
            if len(pending) > 1:
                raise B05CorruptionError(
                    "more than one decoded proposal awaits controller application"
                )
            open_steps = open_prepared_steps(state)
            if pending:
                if self._steps is None:
                    raise B05DormantError("Step controller is not composed")
                decoded_event = pending[0]
                decoded = decoded_event.decoded
                application = proposal_application_request(decoded_event)
                matching_open = tuple(
                    item
                    for item in open_steps
                    if item.step.step_id == decoded_event.source_step_id
                )
                if open_steps and len(matching_open) != 1:
                    raise B05CorruptionError(
                        "unconsumed proposal conflicts with another open Step"
                    )
                if matching_open:
                    if (
                        isinstance(decoded.proposal, ProgressProposal)
                        and decoded.proposal != decoded.progress
                    ):
                        raise B05CorruptionError(
                            "progress decode conflicts with its closure proposal"
                        )
                    prepared = matching_open[0]
                    tool_call = decoded.progress.tool_call
                    tool_cursors = tuple(
                        item.body.cursor
                        for item in state.decoded_events
                        if isinstance(item.body, StepCursorEventData)
                        and item.body.cursor.step_id == prepared.step.step_id
                        and item.body.cursor.kind
                        in {
                            CursorKind.TOOL_INTENT,
                            CursorKind.TOOL_COMPLETED,
                            CursorKind.TOOL_OUTCOME_UNKNOWN,
                        }
                    )
                    tool_intents = tuple(
                        item
                        for item in tool_cursors
                        if item.kind is CursorKind.TOOL_INTENT
                    )
                    if tool_call is None and tool_intents:
                        raise B05CorruptionError(
                            "durable tool intent lacks its decoded tool proposal"
                        )
                    if tool_call is not None:
                        request = ToolInvocationRequest(
                            step_id=prepared.step.step_id,
                            tool_ref=tool_call.descriptor_ref,
                            arguments=_thaw_json_containers(tool_call.arguments),
                        )
                        if len(tool_intents) > 1:
                            raise B05CorruptionError(
                                "one Step cannot own multiple tool Attempts"
                            )
                        if not tool_intents:
                            cursor = self._steps.tool_intent(
                                prepared,
                                request,
                                lease_fence=lease_fence,
                                lease_owner_ref=lease_owner_ref,
                                command_id=_stable_ref(
                                    "command",
                                    decoded_event.proposal_id,
                                    "tool-intent",
                                ),
                                occurred_at_unix_ms=occurred_at_unix_ms,
                            )
                            return ControllerYield(
                                kind=ControllerYieldKind.TOOL_INTENT_DURABLE,
                                execution_id=execution_id,
                                detail_sha256=canonical_sha256(cursor),
                            )
                        intent = tool_intents[0]
                        if intent.request_sha256 != canonical_sha256(request):
                            raise B05CorruptionError(
                                "decoded tool request changed after durable intent"
                            )
                        terminals = tuple(
                            item
                            for item in tool_cursors
                            if item.attempt_id == intent.attempt_id
                            and item.kind
                            in {
                                CursorKind.TOOL_COMPLETED,
                                CursorKind.TOOL_OUTCOME_UNKNOWN,
                            }
                        )
                        latest_terminal = terminals[-1] if terminals else None
                        if latest_terminal is None:
                            cursor = self._steps.reconcile_or_dispatch_tool(
                                prepared,
                                request,
                                lease_fence=lease_fence,
                                lease_owner_ref=lease_owner_ref,
                                command_id=_stable_ref(
                                    "command",
                                    decoded_event.proposal_id,
                                    "tool-result",
                                    (
                                        "initial"
                                        if latest_terminal is None
                                        else canonical_sha256(latest_terminal)
                                    ),
                                ),
                                occurred_at_unix_ms=occurred_at_unix_ms,
                            )
                            return ControllerYield(
                                kind=(
                                    ControllerYieldKind.CANCELLING
                                    if reader.read_lifecycle_view(execution_id)
                                    .task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
                                    else ControllerYieldKind.TOOL_RESULT_DURABLE
                                ),
                                execution_id=execution_id,
                                detail_sha256=canonical_sha256(cursor),
                            )
                    close_command = (
                        application.action_command_id
                        if application.application_kind
                        is ProposalApplicationKind.PROGRESS
                        else _stable_ref(
                            "command", decoded_event.proposal_id, "close-progress"
                        )
                    )
                    closed = self._steps.close_step(
                        matching_open[0],
                        outcome=decoded.step_outcome,
                        proposal=decoded.progress,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=close_command,
                        occurred_at_unix_ms=occurred_at_unix_ms,
                        proposal_application=(
                            application
                            if application.application_kind
                            is ProposalApplicationKind.PROGRESS
                            else None
                        ),
                        terminal_completion=(
                            isinstance(decoded.proposal, TerminalProposal)
                        ),
                    )
                    refreshed = reader.read_lifecycle_view(execution_id)
                    lease_fence = _adopt_successor_lease_fence(
                        lease_fence, refreshed
                    )
                    if (
                        application.application_kind
                        is ProposalApplicationKind.PROGRESS
                        or decoded.progress.child_result_reviews
                    ):
                        return ControllerYield(
                            kind=ControllerYieldKind.PROGRESS_PROPOSED,
                            execution_id=execution_id,
                            detail_sha256=canonical_sha256(closed.progress),
                        )
                    state = codec.read_fold(reader, execution_id)
                closed_sources = tuple(
                    item.body
                    for item in state.decoded_events
                    if isinstance(item.body, StepClosedEventData)
                    and item.body.step.step_id == decoded_event.source_step_id
                )
                if len(closed_sources) != 1:
                    raise B05CorruptionError(
                        "proposal application lacks its durable closed source Step"
                    )
                proposal = decoded.proposal
                if isinstance(proposal, ConsultationDraft):
                    if self._consultation is None:
                        raise B05DormantError("consultation controller is not composed")
                    request = self._consultation.apply_decoded_consultation(
                        execution_id,
                        proposal,
                        application=application,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=application.action_command_id,
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    return ControllerYield(
                        kind=(
                            ControllerYieldKind.WAITING_FOR_BEICHEN
                            if request.state
                            is ConsultationPreparationState.WAITING_COMMITTED
                            else ControllerYieldKind.CONTINUE
                        ),
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(request),
                    )
                if isinstance(proposal, TerminalProposal):
                    result = self.apply_decoded_terminal(
                        execution_id,
                        proposal,
                        application=application,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=application.action_command_id,
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    return ControllerYield(
                        kind=(
                            ControllerYieldKind.CANCELLING
                            if result.task_execution.lifecycle_state
                            is TaskLifecycleState.CANCELLING
                            else ControllerYieldKind.FINALIZING
                        ),
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(result.head_transaction_sha256),
                    )
                raise B05CorruptionError(
                    "decoded proposal application type is unsupported"
                )

            if open_steps:
                if self._steps is None:
                    raise B05DormantError("Step controller is not composed")
                prepared = open_steps[-1]
                cursor_bodies = tuple(
                    item.body.cursor
                    for item in state.decoded_events
                    if isinstance(item.body, StepCursorEventData)
                    and item.body.cursor.step_id == prepared.step.step_id
                )
                recovery_claims = tuple(
                    cursor
                    for cursor in cursor_bodies
                    if cursor.kind is CursorKind.RECOVERY_CLAIM
                )
                if prepared.activation.generation != view.generation and not (
                    recovery_claims
                    and recovery_claims[-1].recovery_generation == view.generation
                    and recovery_claims[-1].recovery_session_id
                    == lease_fence.session_id
                ):
                    self._steps.recover_step(
                        prepared,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=_stable_ref(
                            command_id,
                            cycle,
                            "claim-recovered-step",
                        ),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    refreshed = reader.read_lifecycle_view(execution_id)
                    lease_fence = _adopt_successor_lease_fence(
                        lease_fence, refreshed
                    )
                    continue
                if self._steps.ensure_tool_runtime(prepared):
                    return ControllerYield(
                        kind=ControllerYieldKind.CONTINUE,
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(
                            {
                                "step_id": prepared.step.step_id,
                                "tool_runtime": "published",
                            }
                        ),
                    )
                if not cursor_bodies:
                    cursor = self._steps.provider_intent(
                        prepared,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=_stable_ref(command_id, cycle, "provider-intent"),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    return ControllerYield(
                        kind=ControllerYieldKind.PROVIDER_INTENT_DURABLE,
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(cursor),
                    )
                provider_intents = tuple(
                    cursor
                    for cursor in cursor_bodies
                    if cursor.kind is CursorKind.PROVIDER_INTENT
                )
                if not provider_intents:
                    cursor = self._steps.provider_intent(
                        prepared,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=_stable_ref(
                            command_id, cycle, "provider-intent-after-recovery"
                        ),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    return ControllerYield(
                        kind=ControllerYieldKind.PROVIDER_INTENT_DURABLE,
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(cursor),
                    )
                provider_attempt_id = provider_intents[-1].attempt_id
                provider_terminals = tuple(
                    cursor
                    for cursor in cursor_bodies
                    if cursor.attempt_id == provider_attempt_id
                    and cursor.kind
                    in {
                        CursorKind.PROVIDER_COMPLETED,
                        CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                    }
                )
                if len(provider_terminals) > 1:
                    raise B05CorruptionError("provider Attempt has multiple outcomes")
                if not provider_terminals:
                    cursor = self._steps.reconcile_or_dispatch_provider(
                        prepared,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=_stable_ref(command_id, cycle, "provider-result"),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    return ControllerYield(
                        kind=(
                            ControllerYieldKind.CANCELLING
                            if reader.read_lifecycle_view(execution_id)
                            .task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
                            else ControllerYieldKind.PROVIDER_RESULT_DURABLE
                        ),
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(cursor),
                    )
                provider_cursor = provider_terminals[0]
                if provider_cursor.kind is CursorKind.PROVIDER_OUTCOME_UNKNOWN:
                    close_terminal = getattr(
                        self._finalization, "close_provider_terminal", None
                    )
                    if not callable(close_terminal):
                        raise B05DormantError(
                            "provider terminal controller closure is not composed"
                        )
                    return close_terminal(
                        prepared=prepared,
                        cursor=provider_cursor,
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                if self._proposal_decoder is not None:
                    terminal = self._proposal_decoder.read_terminal_receipt(
                        prepared=prepared, cursor=provider_cursor
                    )
                    if terminal is not None and terminal.outcome_kind.value != "succeeded":
                        close_terminal = getattr(
                            self._finalization, "close_provider_terminal", None
                        )
                        if not callable(close_terminal):
                            raise B05DormantError(
                                "provider terminal controller closure is not composed"
                            )
                        return close_terminal(
                            prepared=prepared,
                            cursor=provider_cursor,
                            occurred_at_unix_ms=occurred_at_unix_ms,
                        )
                self._decode_provider_result(
                    prepared,
                    provider_cursor,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    command_id=_stable_ref(command_id, cycle, "typed-decode"),
                    occurred_at_unix_ms=occurred_at_unix_ms,
                )
                refreshed = reader.read_lifecycle_view(execution_id)
                lease_fence = _adopt_successor_lease_fence(
                    lease_fence, refreshed
                )
                continue
            else:
                if self._planning is None or self._steps is None:
                    raise B05DormantError("planning/Step controllers are not composed")
                plan_revision = latest_plan_revision(state)
                recovery = self._steps.recover_incomplete_step_grant(
                    execution_id,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                )
                if recovery is not None:
                    refreshed = reader.read_lifecycle_view(execution_id)
                    lease_fence = _adopt_successor_lease_fence(
                        lease_fence, refreshed
                    )
                    continue
                if plan_revision.generation_fence != view.generation:
                    self._planning.rebind_plan_generation(
                        execution_id,
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=_stable_ref(
                            command_id, cycle, "rebind-plan-generation"
                        ),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    refreshed = reader.read_lifecycle_view(execution_id)
                    lease_fence = _adopt_successor_lease_fence(
                        lease_fence, refreshed
                    )
                    continue
                eligible = eligible_plan_item_ids(plan_revision)
                if not eligible:
                    # The driver owns the existing no-eligible-item closeout.
                    return ControllerYield(
                        kind=ControllerYieldKind.CONTINUE,
                        execution_id=execution_id,
                        detail_sha256=canonical_sha256(plan_revision),
                    )
                if not any(
                    item.state is PlanItemState.ACTIVE for item in plan_revision.items
                ):
                    plan_revision = self._planning.activate_plan_item(
                        execution_id,
                        plan_item_ref=eligible[0],
                        lease_fence=lease_fence,
                        lease_owner_ref=lease_owner_ref,
                        command_id=_stable_ref(command_id, cycle, "activate-item"),
                        occurred_at_unix_ms=occurred_at_unix_ms,
                    )
                    refreshed = reader.read_lifecycle_view(execution_id)
                    lease_fence = _adopt_successor_lease_fence(
                        lease_fence, refreshed
                    )
                child_guidance = (
                    None
                    if self._child_allocation_guidance is None
                    else self._child_allocation_guidance(
                        execution_id=execution_id,
                        plan=plan_revision,
                        active_plan_item_id=eligible[0],
                    )
                )
                prepared = self._steps.prepare_step(
                    execution_id,
                    plan_item_ref=eligible[0],
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    command_id=_stable_ref(command_id, cycle, "prepare-step"),
                    occurred_at_unix_ms=occurred_at_unix_ms,
                    tool_disclosure_intent=_active_step_tool_disclosure_intent(
                        plan_revision,
                        plan_item_id=eligible[0],
                    ),
                    child_allocation_guidance=child_guidance,
                )
                return ControllerYield(
                    kind=ControllerYieldKind.CONTINUE,
                    execution_id=execution_id,
                    detail_sha256=canonical_sha256(prepared),
                )
        return ControllerYield(
            kind=ControllerYieldKind.CONTINUE,
            execution_id=execution_id,
            detail_sha256=canonical_sha256(
                {"max_controller_cycles": max_controller_cycles}
            ),
        )


__all__ = [
    "AcceptanceEvidenceProposal",
    "AcceptanceLineageProof",
    "B05DomainVerifier",
    "CanonicalProviderProposalProjector",
    "CanonicalProviderProposalProjectionDecoder",
    "CanonicalProviderResultProof",
    "CanonicalProviderResultProofPort",
    "CanonicalPromptInput",
    "ControllerYield",
    "ControllerYieldKind",
    "FINALIZATION_READY_EVENT",
    "PROVIDER_PROPOSAL_DECODED_EVENT",
    "DecodedProviderProposal",
    "FinalEvidenceLineageVerifier",
    "FinalEvidenceVerification",
    "FinalizationLifecyclePort",
    "FinalizationReadyEventData",
    "FrozenProviderPrompt",
    "MAIN_ACTIVATED_EVENT",
    "MainActivatedEventData",
    "MainAgentController",
    "ModelSafeChildAllocationGuidance",
    "ModelSafeChildCandidateChoice",
    "ModelSafeCanonicalTextRef",
    "ModelSafeCompositeText",
    "ModelSafeConsultationProjection",
    "ModelSafeContextProjection",
    "ModelSafeInlineText",
    "ModelSafePlanProjection",
    "ModelSafeProviderPrompt",
    "ModelSafeProviderStepDirective",
    "ModelSafeRegisteredProjection",
    "ModelSafeToolDescriptorProjection",
    "ModelSafeToolDisclosureProjection",
    "ModelProposal",
    "ProgressProposal",
    "PromptProjectionRequest",
    "ProviderProposalProjection",
    "ProviderProposalDecodedEventData",
    "RegisteredPromptProjection",
    "TERMINAL_PROPOSED_EVENT",
    "TerminalProposal",
    "TerminalPolicyVerification",
    "TerminalPolicyVerifier",
    "TerminalProposedEventData",
    "b05_event_registry",
    "build_test_canonical_provider_proposal_projector",
    "freeze_provider_prompt",
    "model_safe_provider_prompt",
    "provider_control_metadata",
    "TrustedPromptContextPort",
    "TrustedPromptRegistryPort",
    "validate_provider_control_metadata",
]
