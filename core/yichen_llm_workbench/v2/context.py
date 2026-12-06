from __future__ import annotations

import hashlib
import json
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import Literal, Protocol, Self

from pydantic import Field, JsonValue, model_validator

from .admission import AdmissionSnapshot, AdmissionSnapshotPort
from .artifacts import (
    OUTPUT_PROJECTION_MEDIA_TYPE,
    ArtifactStorePort,
    ProjectedArtifactBundle,
    ProjectionSurface,
    validate_model_projection_payload,
)
from .compaction import (
    SEMANTIC_CHECKPOINT_KIND,
    AtomicContextExchange,
    AtomicExchangeKind,
    ChildContextSummary,
    ContextLimitSnapshot,
    SemanticCheckpointPayload,
    calculate_effective_context_target,
)
from .consultation import ConsultationResolutionEventData
from .contracts import (
    ArtifactRef,
    ChildDeliveryState,
    ChildResourceState,
    ChildWorkDisposition,
    ParentReviewDisposition,
    PlanItemState,
    PlanRevision,
    ProvenanceRef,
    StepToolDisclosureIntent,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
    _thaw_json_containers,
    _freeze_json_containers,
    _is_runtime_accepted_contract,
)
from .context_contracts import (
    ModelSafeChildAllocationGuidance,
    estimate_provider_neutral_context_tokens_from_size,
)
from .main_agent import (
    CanonicalPromptInput,
    FrozenProviderPrompt,
    ModelSafeContextProjection,
    ModelSafeProvenanceProjection,
    ModelSafeProviderPrompt,
    ModelSafeRegisteredProjection,
    ModelSafeToolDescriptorProjection,
    ModelSafeToolDisclosureProjection,
    PromptProjectionRequest,
    RegisteredPromptProjection,
    _AcceptedModelSafeWorkingGroup,
    _ProviderControlMetadataError,
    _canonical_text_lookup,
    _freeze_provider_prompt_parts,
    _project_model_safe_text,
    freeze_provider_prompt,
    validate_provider_control_metadata,
)
from .planning import require_autonomous_loop_plan
from .steps import (
    ContextProjectionRequest,
    FinalContextProjection,
    FrozenRouteSnapshot,
    FrozenStepToolAuthority,
    IMMUTABLE_PROMPT_MEDIA_TYPE,
    STEP_PROJECTION_PREPARED_MEDIA_TYPE,
    StepProjectionPreparedEventData,
    StepProjectionPreparedRecord,
    _remember_step_projection_authority,
    resolve_step_projection_authority,
    calculate_effective_context_limit,
)
from .store.records import CheckpointRecord


CONTEXT_SCHEMA_VERSION: Literal["1.0"] = "1.0"

_SHA256_PATTERN = r"^[0-9a-f]{64}$"
_REFERENCE_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$"


class ContextProjectionError(RuntimeError):
    pass


class ContextAuthorityError(ContextProjectionError):
    pass


class ContextProjectionTooLargeError(ContextProjectionError):
    """The selected Workbench width cannot fit the protected context prefix."""

    code = "llm.workbench.v2.context_projection_too_large"
    message = (
        "The selected Workbench context width is too small for the current task "
        "after automatic compaction. Choose a wider width or reduce the task "
        "context and retry."
    )
    retryable = True


class ContextArtifactCorruptionError(ContextProjectionError):
    pass


class TrustedPromptFragment(WorkbenchV2Contract):
    """Registered prompt material whose digest is fixed outside the caller."""

    schema_version: Literal["1.0"] = CONTEXT_SCHEMA_VERSION
    fragment_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    content: JsonValue
    content_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_fragment(self) -> Self:
        if canonical_sha256(self.content) != self.content_sha256:
            raise ValueError("trusted prompt fragment digest does not match")
        validate_model_projection_payload(self.content)
        return self


class PendingChildResultContext(WorkbenchV2Contract):
    """One unconsumed durable Child result bound to the B07 ledger cut."""

    schema_version: Literal["1.0"] = CONTEXT_SCHEMA_VERSION
    assignment_id: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_result_record_id: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_result_sha256: str = Field(pattern=_SHA256_PATTERN)
    committed_sequence: int = Field(ge=1)
    summary: ChildContextSummary

    @model_validator(mode="after")
    def validate_result_binding(self) -> Self:
        if self.summary.assignment_id != self.assignment_id:
            raise ValueError("pending Child summary belongs to another assignment")
        return self


class ChildAssignmentContext(WorkbenchV2Contract):
    """Bounded model-safe status for one B08 assignment at the B04 cut."""

    schema_version: Literal["1.0"] = CONTEXT_SCHEMA_VERSION
    assignment_id: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    child_name: str = Field(min_length=1, max_length=256)
    delegated_objective: str = Field(min_length=1, max_length=1_024)
    delegated_objective_sha256: str = Field(pattern=_SHA256_PATTERN)
    work_disposition: ChildWorkDisposition
    delivery_state: ChildDeliveryState
    resource_state: ChildResourceState
    parent_review: ParentReviewDisposition
    result_available: bool
    child_result_record_id: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    observed_sequence: int = Field(ge=1)
    assignment_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_result_status(self) -> Self:
        if self.result_available != (self.child_result_record_id is not None):
            raise ValueError("Child assignment result availability is inconsistent")
        if canonical_sha256(self.delegated_objective) != self.delegated_objective_sha256:
            raise ValueError("Child assignment objective digest does not match")
        return self


class ContextAuthoritySnapshot(WorkbenchV2Contract):
    """Trusted B04/B05/B03 facts accepted by the B07 projection boundary."""

    schema_version: Literal["1.0"] = CONTEXT_SCHEMA_VERSION
    source_authority_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    execution_id: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_deadline_unix_ms: int = Field(ge=0)
    admission_request_sha256: str = Field(pattern=_SHA256_PATTERN)
    latest_plan: PlanRevision
    active_plan_item_id: str = Field(min_length=1, max_length=192)
    authenticated_beichen_consultation_allowed: bool = False
    route: FrozenRouteSnapshot
    settings_revision: int = Field(ge=1)
    tool_policy_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    tool_policy_sha256: str = Field(pattern=_SHA256_PATTERN)
    projector_registry_sha256: str = Field(pattern=_SHA256_PATTERN)
    system_policy: TrustedPromptFragment
    task_policy: TrustedPromptFragment
    output_schema_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    output_schema_sha256: str = Field(pattern=_SHA256_PATTERN)
    projection_schema_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    projection_schema_sha256: str = Field(pattern=_SHA256_PATTERN)
    registered_projection_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    registered_projection_schema_sha256: str = Field(pattern=_SHA256_PATTERN)
    context_projection_ref: str = Field(
        min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    context_projection_schema_sha256: str = Field(pattern=_SHA256_PATTERN)
    context_revision: int = Field(ge=0)
    compaction_revision: int = Field(ge=0)
    semantic_checkpoint: CheckpointRecord | None = None
    atomic_exchanges: tuple[AtomicContextExchange, ...] = ()
    protected_provider_exchange_ids: tuple[str, ...] = ()
    pending_child_results: tuple[PendingChildResultContext, ...] = Field(
        default=(), max_length=1_024
    )
    child_assignments: tuple[ChildAssignmentContext, ...] = Field(
        default=(), max_length=1_024
    )
    artifact_refs: tuple[ArtifactRef, ...] = ()
    provenance_refs: tuple[ProvenanceRef, ...] = ()
    budget_projection: dict[str, JsonValue]
    scoped_consultation_resolution: ConsultationResolutionEventData | None = None
    frozen_open_step_projection: FinalContextProjection | None = None
    tool_authority: FrozenStepToolAuthority | None = None
    child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None

    @model_validator(mode="after")
    def validate_authority(self) -> Self:
        assignment_ids = tuple(item.assignment_id for item in self.child_assignments)
        if assignment_ids != tuple(sorted(set(assignment_ids))):
            raise ValueError("Child assignment context must be sorted and unique")
        if any(
            item.observed_sequence > self.b04_head_sequence
            for item in self.child_assignments
        ):
            raise ValueError("Child assignment context is outside the B04 fence")
        protected = self.protected_provider_exchange_ids
        provider_ids = {
            item.exchange_id for item in self.atomic_exchanges
            if item.exchange_kind is AtomicExchangeKind.PROVIDER
        }
        if protected != tuple(sorted(set(protected))) or not set(protected) <= provider_ids:
            raise ValueError("protected provider products are outside the context authority")
        plan = self.latest_plan
        require_autonomous_loop_plan(plan)
        if (
            plan.task_execution_id != self.execution_id
            or plan.generation_fence != self.generation
        ):
            raise ValueError("context plan belongs to another execution/generation")
        active = next(
            (item for item in plan.items if item.item_id == self.active_plan_item_id),
            None,
        )
        if active is None or active.state is not PlanItemState.ACTIVE:
            raise ValueError("context snapshot requires the latest active PlanItem")
        if self.settings_revision != self.route.settings_revision:
            raise ValueError("context settings revision differs from frozen route")
        checkpoint = self.semantic_checkpoint
        if checkpoint is not None and (
            checkpoint.ledger_id != self.execution_id
            or checkpoint.generation != self.generation
            or checkpoint.sequence > self.b04_head_sequence
            or checkpoint.checkpoint_kind != SEMANTIC_CHECKPOINT_KIND
        ):
            raise ValueError("semantic checkpoint is stale or outside the B04 fence")
        resolution = self.scoped_consultation_resolution
        if resolution is not None and (
            resolution.execution_id != self.execution_id
            or resolution.resumed_generation != self.generation
        ):
            raise ValueError("consultation resolution is outside the context scope")
        authority = self.tool_authority
        if authority is not None and (
            authority.execution_id != self.execution_id
            or authority.generation != self.generation
        ):
            raise ValueError("context tool authority is outside the frozen route")
        frozen = self.frozen_open_step_projection
        if frozen is not None:
            expected_request = _context_request_from_authority(self)
            if (
                frozen.request_sha256 != canonical_sha256(expected_request)
                or frozen.source_authority_ref != self.source_authority_ref
                or frozen.projection_schema_ref != self.projection_schema_ref
                or frozen.projection_schema_sha256 != self.projection_schema_sha256
                or frozen.execution_id != self.execution_id
                or frozen.generation != self.generation
                or frozen.b04_head_sequence != self.b04_head_sequence
                or frozen.b04_head_transaction_sha256
                != self.b04_head_transaction_sha256
                or frozen.plan_revision_id != self.latest_plan.plan_revision_id
                or frozen.plan_sha256 != canonical_sha256(self.latest_plan)
                or frozen.registered_projection_ref != self.registered_projection_ref
                or frozen.context_revision != self.context_revision
                or frozen.compaction_revision != self.compaction_revision
            ):
                raise ValueError(
                    "frozen open-Step projection is outside the authority fence"
                )
        artifact_keys = [
            (item.artifact_ref, item.sha256) for item in self.artifact_refs
        ]
        if len(set(artifact_keys)) != len(artifact_keys):
            raise ValueError("context artifact refs must be unique")
        provenance_keys = [item.provenance_ref for item in self.provenance_refs]
        if len(set(provenance_keys)) != len(provenance_keys):
            raise ValueError("context provenance refs must be unique")
        child_assignments = tuple(
            item.assignment_id for item in self.pending_child_results
        )
        if len(set(child_assignments)) != len(child_assignments):
            raise ValueError("pending Child context assignments must be unique")
        if any(
            item.committed_sequence > self.b04_head_sequence
            for item in self.pending_child_results
        ):
            raise ValueError("pending Child context is outside the B04 ledger cut")
        validate_model_projection_payload(self.budget_projection)
        return self


class ContextAuthorityPort(Protocol):
    """Reads trusted durable facts; it must not accept caller-authored prompt text."""

    def read_context_authority(
        self, execution_id: str
    ) -> ContextAuthoritySnapshot | None: ...


@dataclass(frozen=True, slots=True)
class _ProjectionAssembly:
    registered: RegisteredPromptProjection
    context: RegisteredPromptProjection
    artifact_refs: tuple[ArtifactRef, ...]
    context_limit: ContextLimitSnapshot
    serialized_prompt_utf8: str
    serialized_prompt_sha256: str
    estimated_input_tokens: int
    context_sha256: str
    compaction_sha256: str
    frozen_read: _FrozenPromptRead


@dataclass(frozen=True, slots=True)
class _PromptSemanticMaterial:
    """Validated prompt content independent from the moving B04/lease fence."""

    registered_content: ModelSafeRegisteredProjection
    context_content: ModelSafeContextProjection
    artifact_refs: tuple[ArtifactRef, ...]
    context_limit: ContextLimitSnapshot
    compaction_sha256: str
    frozen_read: _FrozenPromptRead
    estimated_input_tokens: int


@dataclass(frozen=True, slots=True)
class _PromptSemanticProjection:
    semantic_key: tuple[object, ...]
    material: _PromptSemanticMaterial


@dataclass(frozen=True, slots=True)
class _FrozenPromptRead:
    provider_prompt: ModelSafeProviderPrompt
    frozen_prompt: FrozenProviderPrompt
    registered: RegisteredPromptProjection
    context: RegisteredPromptProjection


class ContextArtifactService:
    """Builds B05's immutable final prompt from registered, durable facts only."""

    def __init__(
        self,
        *,
        admission: AdmissionSnapshotPort,
        authority: ContextAuthorityPort,
        artifact_store: ArtifactStorePort,
        fault_injector: Callable[[str], None] | None = None,
    ) -> None:
        self._admission = admission
        self._authority = authority
        self._artifact_store = artifact_store
        self._fault_injector = fault_injector

    def production_composition_ready(self, *, reader: object) -> bool:
        """Accept only the exact object graph minted by the v2 composer."""

        try:
            from .composition import _production_component_ready

            return _production_component_ready(
                self,
                role="context_service",
                reader=reader,
            )
        except (AttributeError, ImportError, TypeError, ValueError):
            return False

    def prepare_step_projection_intent(
        self,
        execution_id: str,
        *,
        active_plan_item_id: str,
        step_id: str,
        tool_disclosure_intent: StepToolDisclosureIntent = (
            StepToolDisclosureIntent.GENERIC
        ),
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None,
    ):
        prepare = getattr(
            self._authority,
            "prepare_step_projection_intent",
            None,
        )
        if not callable(prepare):
            raise ContextAuthorityError(
                "canonical Step projection intent authority is unavailable"
            )
        return prepare(
            execution_id,
            active_plan_item_id=active_plan_item_id,
            step_id=step_id,
            tool_disclosure_intent=tool_disclosure_intent,
            child_allocation_guidance=child_allocation_guidance,
        )

    def verify_step_projection_intent(self, candidate) -> bool:
        verify = getattr(
            self._authority,
            "verify_step_projection_intent",
            None,
        )
        if not callable(verify):
            return False
        try:
            return bool(verify(candidate))
        except Exception:
            return False

    def build_final_projection(
        self, request: ContextProjectionRequest
    ) -> FinalContextProjection:
        admission, facts = self._read_and_validate(request)
        return self._build_final_projection_from_validated(
            request,
            admission=admission,
            facts=facts,
        )

    def _build_final_projection_from_validated(
        self,
        request: ContextProjectionRequest,
        *,
        admission: AdmissionSnapshot,
        facts: ContextAuthoritySnapshot,
    ) -> FinalContextProjection:
        if facts.frozen_open_step_projection is not None:
            raise ContextAuthorityError(
                "initial final projection build cannot replace a frozen open Step"
            )
        assembly = self._assemble(request, admission, facts)
        if assembly.estimated_input_tokens > assembly.context_limit.effective_input_limit_tokens:
            raise ContextProjectionTooLargeError(
                "complete model-facing task state exceeds the effective context limit"
            )
        serialized = assembly.serialized_prompt_utf8.encode("utf-8")
        prompt_artifact = self._artifact_store.put_artifact(
            request.execution_id,
            serialized,
            media_type=IMMUTABLE_PROMPT_MEDIA_TYPE,
        )
        if (
            prompt_artifact.artifact_ref
            != f"artifact:{assembly.serialized_prompt_sha256}"
            or prompt_artifact.sha256 != assembly.serialized_prompt_sha256
            or prompt_artifact.size_bytes != len(serialized)
            or prompt_artifact.media_type != IMMUTABLE_PROMPT_MEDIA_TYPE
        ):
            raise ContextArtifactCorruptionError(
                "immutable provider prompt disagrees with its B03 write receipt"
            )
        self._inject_fault("final_prompt_committed")
        _read_frozen_prompt_artifact(
            artifact_store=self._artifact_store,
            request=_prompt_request(request),
            artifact=prompt_artifact,
            accepted_prompt=assembly.frozen_read.frozen_prompt,
        )
        result = self._projection_from_assembly(
            request=request,
            facts=facts,
            assembly=assembly,
            prompt_artifact=prompt_artifact,
        )
        cached = getattr(self._artifact_store, "_cached_live_value", None)
        if callable(cached):
            cached(
                request.execution_id,
                "context.frozen-provider-prompt.v1",
                _frozen_prompt_cache_key(request, _prompt_request(request), result),
                lambda: assembly.frozen_read,
                replace_namespace=True,
            )
        prune = getattr(self._artifact_store, "_prune_live_task_caches", None)
        if callable(prune):
            prune(
                request.execution_id,
                retained_artifacts=(prompt_artifact,),
                artifact_media_types=(IMMUTABLE_PROMPT_MEDIA_TYPE,),
            )
        self._inject_fault("final_projection_ready")
        return result

    @staticmethod
    def _projection_from_assembly(
        *,
        request: ContextProjectionRequest,
        facts: ContextAuthoritySnapshot,
        assembly: _ProjectionAssembly,
        prompt_artifact: ArtifactRef,
    ) -> FinalContextProjection:
        return FinalContextProjection(
            request_sha256=canonical_sha256(request),
            source_authority_ref=facts.source_authority_ref,
            projection_schema_ref=facts.projection_schema_ref,
            projection_schema_sha256=facts.projection_schema_sha256,
            execution_id=request.execution_id,
            generation=request.generation,
            b04_head_sequence=request.b04_head_sequence,
            b04_head_transaction_sha256=request.b04_head_transaction_sha256,
            plan_revision_id=request.plan_revision_id,
            plan_sha256=request.plan_sha256,
            registered_projection_ref=assembly.registered.projection_ref,
            registered_projection_sha256=assembly.registered.content_sha256,
            immutable_serialized_prompt_ref=prompt_artifact.artifact_ref,
            exact_serialized_bytes_sha256=prompt_artifact.sha256,
            exact_serialized_size_bytes=prompt_artifact.size_bytes,
            context_revision=facts.context_revision,
            compaction_revision=facts.compaction_revision,
            context_sha256=assembly.context_sha256,
            compaction_sha256=assembly.compaction_sha256,
            artifact_refs=assembly.artifact_refs,
        )

    def build_step_projection_prepared(
        self,
        request: ContextProjectionRequest,
        *,
        route: FrozenRouteSnapshot,
    ) -> StepProjectionPreparedEventData:
        _admission, frozen_facts = self._read_and_validate(request)
        if route != frozen_facts.route:
            raise ContextAuthorityError(
                "Step route differs from durable context authority"
            )
        projection = self._build_final_projection_from_validated(
            request,
            admission=_admission,
            facts=frozen_facts,
        )
        _admission, confirmed_facts = self._read_and_validate(request)
        if confirmed_facts != frozen_facts:
            raise ContextAuthorityError(
                "context authority changed while preparing the Step projection"
            )
        return self._record_step_projection(request, route=route, projection=projection)

    def build_step_preparation_candidate(self, intent):
        from .steps import context_projection_request_from_intent

        facts = self._authority.read_step_preparation_candidate(intent)
        admission = self._admission.read_admission_snapshot(intent.execution_id)
        if admission is None or admission.request_sha256 != intent.admission_request_sha256:
            raise ContextAuthorityError("Step preparation candidate admission changed")
        request = context_projection_request_from_intent(
            intent,
            committed_b04_sequence=intent.source_b04_head_sequence,
            committed_b04_transaction_sha256=intent.source_b04_head_transaction_sha256,
        )
        projection = self._build_final_projection_from_validated(
            request, admission=admission, facts=facts,
        )
        return self._record_step_projection(request, route=intent.route, projection=projection)

    def _record_step_projection(self, request, *, route, projection):
        effective = calculate_effective_context_limit(route)
        prompt_artifact = ArtifactRef(
            artifact_ref=projection.immutable_serialized_prompt_ref,
            sha256=projection.exact_serialized_bytes_sha256,
            media_type=IMMUTABLE_PROMPT_MEDIA_TYPE,
            size_bytes=projection.exact_serialized_size_bytes,
        )
        record = StepProjectionPreparedRecord.create(
            projection_request=request,
            projection=projection,
            route=route,
            effective_context=effective,
            canonical_prompt_artifact=prompt_artifact,
        )
        encoded = canonical_json_bytes(record)
        authority_artifact = self._artifact_store.put_artifact(
            request.execution_id,
            encoded,
            media_type=STEP_PROJECTION_PREPARED_MEDIA_TYPE,
        )
        encoded_sha256 = hashlib.sha256(encoded).hexdigest()
        if (
            authority_artifact.artifact_ref != f"artifact:{encoded_sha256}"
            or authority_artifact.sha256 != encoded_sha256
            or authority_artifact.size_bytes != len(encoded)
            or authority_artifact.media_type != STEP_PROJECTION_PREPARED_MEDIA_TYPE
        ):
            raise ContextArtifactCorruptionError(
                "Step projection authority disagrees with its B03 write receipt"
            )
        self._inject_fault("step_projection_authority_committed")
        candidate = StepProjectionPreparedEventData(
            prepared=record,
            authority_artifact=authority_artifact,
        )
        candidate = _remember_step_projection_authority(self._artifact_store, candidate)
        cached = getattr(self._artifact_store, "_cached_live_value", None)
        if callable(cached):
            cached(
                request.execution_id,
                "context.accepted-step-projection.v1",
                _prepared_candidate_cache_key(candidate),
                lambda: candidate,
                immutable=True,
                replace_namespace=True,
            )
        return candidate

    def verify_step_projection_prepared(
        self,
        candidate: StepProjectionPreparedEventData,
    ) -> bool:
        """Check the live fence; cold candidates additionally prove their artifacts."""

        try:
            record = candidate.prepared
            request = record.projection_request
            admission, facts = self._read_and_validate(request)
            if (
                (
                    facts.frozen_open_step_projection is not None
                    and facts.frozen_open_step_projection != record.projection
                )
                or record.route != facts.route
            ):
                return False
            cached = getattr(self._artifact_store, "_cached_live_value", None)
            if callable(cached):
                def accept_cold() -> StepProjectionPreparedEventData:
                    if not self._verify_prepared_artifacts(candidate, admission, facts):
                        raise ContextArtifactCorruptionError(
                            "Step projection candidate failed cold acceptance"
                        )
                    return candidate

                accepted = cached(
                    request.execution_id,
                    "context.accepted-step-projection.v1",
                    _prepared_candidate_cache_key(candidate),
                    accept_cold,
                    immutable=True,
                    replace_namespace=True,
                )
                # The event codec may produce an equal immutable copy. Compare
                # the complete value, never only caller-supplied artifact keys.
                if accepted is candidate or (
                    type(accepted) is type(candidate) and accepted == candidate
                ):
                    return True
            return self._verify_prepared_artifacts(candidate, admission, facts)
        except Exception:
            return False

    def _verify_prepared_artifacts(
        self,
        candidate: StepProjectionPreparedEventData,
        admission: AdmissionSnapshot,
        facts: ContextAuthoritySnapshot,
    ) -> bool:
        try:
            record = candidate.prepared
            request = record.projection_request
            prompt_artifact = record.canonical_prompt_artifact
            prompt_bytes = self._artifact_store.read_artifact(
                request.execution_id,
                prompt_artifact,
            )
            committed = facts.frozen_open_step_projection is not None
            if committed:
                serialized_sha256 = hashlib.sha256(prompt_bytes).hexdigest()
                if (
                    prompt_artifact.artifact_ref != f"artifact:{serialized_sha256}"
                    or prompt_artifact.sha256 != serialized_sha256
                    or prompt_artifact.size_bytes != len(prompt_bytes)
                    or prompt_artifact.media_type != IMMUTABLE_PROMPT_MEDIA_TYPE
                    or serialized_sha256
                    != record.projection.exact_serialized_bytes_sha256
                ):
                    return False
                expected_record = record
            else:
                assembly = self._assemble(request, admission, facts)
                serialized = assembly.serialized_prompt_utf8.encode("utf-8")
                if (
                    prompt_bytes != serialized
                    or prompt_artifact.artifact_ref
                    != f"artifact:{assembly.serialized_prompt_sha256}"
                    or prompt_artifact.sha256 != assembly.serialized_prompt_sha256
                    or prompt_artifact.size_bytes != len(serialized)
                    or prompt_artifact.media_type != IMMUTABLE_PROMPT_MEDIA_TYPE
                ):
                    return False
                projection = self._projection_from_assembly(
                    request=request,
                    facts=facts,
                    assembly=assembly,
                    prompt_artifact=prompt_artifact,
                )
                expected_record = StepProjectionPreparedRecord.create(
                    projection_request=request,
                    projection=projection,
                    route=record.route,
                    effective_context=calculate_effective_context_limit(record.route),
                    canonical_prompt_artifact=prompt_artifact,
                )
            accepted = resolve_step_projection_authority(
                self._artifact_store, request.execution_id, candidate.authority_artifact,
            )
            return accepted == candidate and accepted.prepared == expected_record
        except Exception:
            return False

    def read_registered_projection(
        self, request: PromptProjectionRequest
    ) -> RegisteredPromptProjection:
        full_request, admission, facts = self._expand_prompt_request(request)
        if facts.frozen_open_step_projection is not None:
            return self._read_cached_frozen_prompt(
                full_request, request, admission, facts
            ).registered
        return self._assemble(full_request, admission, facts).registered

    def read_context_projection(
        self, request: PromptProjectionRequest
    ) -> RegisteredPromptProjection:
        full_request, admission, facts = self._expand_prompt_request(request)
        if facts.frozen_open_step_projection is not None:
            frozen = self._read_cached_frozen_prompt(
                full_request, request, admission, facts
            )
            return frozen.context
        return self._assemble(full_request, admission, facts).context

    def read_frozen_provider_prompt(
        self,
        request: PromptProjectionRequest,
    ) -> FrozenProviderPrompt:
        """Read one frozen prompt through a single verified B07 authority snapshot."""

        full_request, admission, facts = self._expand_prompt_request(request)
        if facts.frozen_open_step_projection is None:
            raise ContextAuthorityError("frozen open-Step projection is unavailable")
        return self._read_cached_frozen_prompt(
            full_request,
            request,
            admission,
            facts,
        ).frozen_prompt

    def _read_cached_frozen_prompt(
        self,
        full_request: ContextProjectionRequest,
        prompt_request: PromptProjectionRequest,
        admission: AdmissionSnapshot,
        facts: ContextAuthoritySnapshot,
    ) -> _FrozenPromptRead:
        """Reuse one already verified immutable Step prompt within this epoch.

        ``_expand_prompt_request`` still establishes the current lifecycle and
        context authority before this lookup.  The cached value therefore only
        avoids reopening and rebuilding a prompt whose own immutable artifact
        and frozen Step authority cannot be changed by later task facts.
        """

        final = facts.frozen_open_step_projection
        if final is None:
            raise ContextAuthorityError("frozen open-Step projection is unavailable")
        key = _frozen_prompt_cache_key(full_request, prompt_request, final)

        def build() -> _FrozenPromptRead:
            # Cold inputs retain the complete legacy authority/artifact check.
            return self._read_frozen_prompt(
                full_request,
                prompt_request,
                admission,
                facts,
            )

        cached = getattr(self._artifact_store, "_cached_live_value", None)
        result = (
            build()
            if not callable(cached)
            else cached(
                full_request.execution_id,
                "context.frozen-provider-prompt.v1",
                key,
                build,
                replace_namespace=True,
            )
        )
        if type(result) is not _FrozenPromptRead:
            raise ContextArtifactCorruptionError(
                "live context cache contains a foreign frozen prompt"
            )
        return result

    def _read_frozen_prompt(
        self,
        full_request: ContextProjectionRequest,
        prompt_request: PromptProjectionRequest,
        admission: AdmissionSnapshot,
        facts: ContextAuthoritySnapshot,
    ) -> _FrozenPromptRead:
        final = facts.frozen_open_step_projection
        if final is None:
            raise ContextAuthorityError("frozen open-Step projection is unavailable")
        if (
            final.immutable_serialized_prompt_ref
            != f"artifact:{final.exact_serialized_bytes_sha256}"
        ):
            raise ContextArtifactCorruptionError(
                "frozen provider prompt is not B03 content-addressed"
            )
        artifact = ArtifactRef(
            artifact_ref=final.immutable_serialized_prompt_ref,
            sha256=final.exact_serialized_bytes_sha256,
            media_type=IMMUTABLE_PROMPT_MEDIA_TYPE,
            size_bytes=final.exact_serialized_size_bytes,
        )
        try:
            encoded = self._artifact_store.read_artifact(
                full_request.execution_id, artifact
            )
        except Exception as exc:
            raise ContextArtifactCorruptionError(
                "frozen provider prompt artifact is missing or corrupt"
            ) from exc
        if (
            len(encoded) != final.exact_serialized_size_bytes
            or hashlib.sha256(encoded).hexdigest()
            != final.exact_serialized_bytes_sha256
        ):
            raise ContextArtifactCorruptionError(
                "frozen provider prompt bytes disagree with Step evidence"
            )
        try:
            prompt = ModelSafeProviderPrompt.model_validate_json(encoded)
        except (TypeError, ValueError) as exc:
            raise ContextArtifactCorruptionError(
                "frozen provider prompt does not match ModelSafeProviderPrompt"
            ) from exc
        if canonical_json_bytes(prompt) != encoded:
            raise ContextArtifactCorruptionError(
                "frozen provider prompt bytes are not canonical"
            )
        _reject_private_context_authority(prompt, facts)
        safe_context = prompt.context_projection
        if safe_context is None:
            raise ContextArtifactCorruptionError(
                "frozen provider prompt omits its context projection"
            )
        registered = _registered_projection(full_request, prompt_request, facts)
        context = _bind_context_projection(
            full_request,
            prompt_request,
            facts,
            safe_context,
        )
        rebuilt = freeze_provider_prompt(
            CanonicalPromptInput(
                canonical_goal=admission.request.goal,
                acceptance_contract=admission.request.acceptance_contract,
                context=_thaw_json_containers(admission.request.context),
                task_files=admission.request.task_files,
                asset_bindings=admission.request.asset_bindings,
                business_input=_thaw_json_containers(admission.request.business_input),
                registered_projection=registered,
                plan_revision=facts.latest_plan,
                context_projection=context,
                evidence_refs=final.artifact_refs,
                child_allocation_guidance=facts.child_allocation_guidance,
                authenticated_beichen_consultation_allowed=(
                    facts.authenticated_beichen_consultation_allowed
                ),
                scoped_consultation_resolution=facts.scoped_consultation_resolution,
            )
        )
        if (
            rebuilt.serialized_prompt_utf8.encode("utf-8") != encoded
            or rebuilt.prompt_sha256 != final.exact_serialized_bytes_sha256
            or rebuilt.projection_request_sha256 != canonical_sha256(prompt_request)
            or rebuilt.execution_id != full_request.execution_id
            or rebuilt.generation != full_request.generation
            or rebuilt.b04_head_sequence != full_request.b04_head_sequence
            or rebuilt.b04_head_transaction_sha256
            != full_request.b04_head_transaction_sha256
            or rebuilt.plan_revision_id != full_request.plan_revision_id
            or rebuilt.plan_sha256 != full_request.plan_sha256
            or registered.content_sha256 != final.registered_projection_sha256
            or context.content_sha256 != final.context_sha256
        ):
            raise ContextArtifactCorruptionError(
                "frozen provider prompt lineage disagrees with trusted Step authority"
            )
        rebuilt = _read_frozen_prompt_artifact(
            artifact_store=self._artifact_store,
            request=prompt_request,
            artifact=artifact,
            accepted_prompt=rebuilt,
        )
        return _FrozenPromptRead(
            provider_prompt=prompt,
            frozen_prompt=rebuilt,
            registered=registered,
            context=context,
        )

    def _expand_prompt_request(
        self, request: PromptProjectionRequest
    ) -> tuple[ContextProjectionRequest, AdmissionSnapshot, ContextAuthoritySnapshot]:
        facts = self._authority.read_context_authority(request.execution_id)
        if facts is None:
            raise ContextAuthorityError("trusted context authority is unavailable")
        full_request = _context_request_from_authority(facts)
        expected = _prompt_request(full_request)
        if request != expected:
            raise ContextAuthorityError(
                "prompt projection request is outside the B07 fence"
            )
        admission = self._admission.read_admission_snapshot(request.execution_id)
        if admission is None:
            raise ContextAuthorityError("admission snapshot is unavailable")
        _validate_admission_and_plan(full_request, admission, facts)
        _validated_checkpoint_payload(facts)
        return full_request, admission, facts

    def _read_and_validate(
        self, request: ContextProjectionRequest
    ) -> tuple[AdmissionSnapshot, ContextAuthoritySnapshot]:
        admission = self._admission.read_admission_snapshot(request.execution_id)
        facts = self._authority.read_context_authority(request.execution_id)
        if admission is None or facts is None:
            raise ContextAuthorityError(
                "admission or trusted context authority is unavailable"
            )
        expected = _context_request_from_authority(facts)
        if request != expected:
            raise ContextAuthorityError(
                "final context request is outside the durable fence"
            )
        _validate_admission_and_plan(request, admission, facts)
        _validated_checkpoint_payload(facts)
        return admission, facts

    def _assemble(
        self,
        request: ContextProjectionRequest,
        admission: AdmissionSnapshot,
        facts: ContextAuthoritySnapshot,
    ) -> _ProjectionAssembly:
        return _read_projection_assembly(
            request=request,
            admission=admission,
            facts=facts,
            artifact_store=self._artifact_store,
        )

    def _inject_fault(self, stage: str) -> None:
        if self._fault_injector is not None:
            self._fault_injector(stage)


def _frozen_prompt_cache_key(
    full_request: ContextProjectionRequest,
    prompt_request: PromptProjectionRequest,
    final: FinalContextProjection,
) -> tuple[object, ...]:
    return (
        full_request.generation,
        full_request.b04_head_sequence,
        full_request.b04_head_transaction_sha256,
        full_request.plan_revision_id,
        full_request.plan_sha256,
        prompt_request.lease_id,
        prompt_request.admission_request_sha256,
        final.request_sha256,
        final.immutable_serialized_prompt_ref,
        final.exact_serialized_bytes_sha256,
        final.exact_serialized_size_bytes,
        final.registered_projection_sha256,
        final.context_sha256,
        final.compaction_sha256,
    )


def _prepared_candidate_cache_key(
    candidate: StepProjectionPreparedEventData,
) -> tuple[object, ...]:
    record = candidate.prepared
    request = record.projection_request
    return (
        request.generation,
        request.b04_head_sequence,
        request.b04_head_transaction_sha256,
        request.session_id,
        request.lease_id,
        request.plan_revision_id,
        request.plan_sha256,
        candidate.authority_artifact,
    )


def _context_request_from_authority(
    facts: ContextAuthoritySnapshot,
) -> ContextProjectionRequest:
    plan = facts.latest_plan
    route = facts.route
    tool_authority = facts.tool_authority
    active_item = next(
        item
        for item in plan.items
        if item.item_id == facts.active_plan_item_id
        and item.state is PlanItemState.ACTIVE
    )
    return ContextProjectionRequest(
        execution_id=facts.execution_id,
        generation=facts.generation,
        b04_head_sequence=facts.b04_head_sequence,
        b04_head_transaction_sha256=facts.b04_head_transaction_sha256,
        session_id=facts.session_id,
        lease_id=facts.lease_id,
        lease_deadline_unix_ms=facts.lease_deadline_unix_ms,
        plan_revision_id=plan.plan_revision_id,
        plan_revision=plan.revision,
        plan_sha256=canonical_sha256(plan),
        active_plan_item_id=facts.active_plan_item_id,
        admission_request_sha256=facts.admission_request_sha256,
        goal_sha256=plan.goal_sha256,
        acceptance_contract_sha256=plan.acceptance_contract_sha256,
        capability_envelope_sha256=route.capability.capability_envelope_sha256,
        tool_catalog_sha256=route.capability.tool_catalog_sha256,
        provider_ref=route.provider_ref,
        model_option_ref=route.model_option_ref,
        reasoning_option_ref=route.reasoning_option_ref,
        step_id=None if tool_authority is None else tool_authority.step_id,
        tool_disclosure_intent=active_item.tool_disclosure_intent,
        tool_authority=tool_authority,
        child_allocation_guidance=facts.child_allocation_guidance,
    )


def _prompt_request(request: ContextProjectionRequest) -> PromptProjectionRequest:
    return PromptProjectionRequest(
        execution_id=request.execution_id,
        generation=request.generation,
        b04_head_sequence=request.b04_head_sequence,
        b04_head_transaction_sha256=request.b04_head_transaction_sha256,
        lease_id=request.lease_id,
        admission_request_sha256=request.admission_request_sha256,
        goal_sha256=request.goal_sha256,
        acceptance_contract_sha256=request.acceptance_contract_sha256,
        plan_revision_id=request.plan_revision_id,
        plan_sha256=request.plan_sha256,
    )


def _validate_admission_and_plan(
    request: ContextProjectionRequest,
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
) -> None:
    plan = facts.latest_plan
    if (
        admission.execution_id != request.execution_id
        or admission.request_sha256 != request.admission_request_sha256
        or canonical_sha256(admission.request.goal) != request.goal_sha256
        or canonical_sha256(admission.request.acceptance_contract)
        != request.acceptance_contract_sha256
        or plan.goal_sha256 != request.goal_sha256
        or plan.acceptance_contract_sha256 != request.acceptance_contract_sha256
        or canonical_sha256(plan) != request.plan_sha256
    ):
        raise ContextAuthorityError("admission/goal/acceptance/plan authority is stale")
    if admission.request.acceptance_contract.output_schema_ref not in {
        None,
        facts.output_schema_ref,
    }:
        raise ContextAuthorityError("output schema differs from admission authority")


def _context_limit(facts: ContextAuthoritySnapshot) -> ContextLimitSnapshot:
    route = facts.route
    return calculate_effective_context_target(
        configured_target_tokens=route.configured_target_context_tokens,
    )


def _immutable_json_key(value: JsonValue) -> object:
    """Build an in-memory identity key without another JSON/hash round trip."""

    if isinstance(value, Mapping):
        return tuple(
            (str(key), _immutable_json_key(item))
            for key, item in sorted(value.items(), key=lambda pair: str(pair[0]))
        )
    if isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        return tuple(_immutable_json_key(item) for item in value)
    return value


def _prompt_material_lineage(
    facts: ContextAuthoritySnapshot,
    semantic_key: tuple[object, ...],
) -> tuple[object, ...]:
    return (
        facts.generation,
        facts.source_authority_ref,
        facts.admission_request_sha256,
        facts.context_revision,
        facts.projector_registry_sha256,
        facts.registered_projection_schema_sha256,
        facts.context_projection_schema_sha256,
        semantic_key,
    )


def _prompt_semantic_key(
    facts: ContextAuthoritySnapshot,
) -> tuple[object, ...]:
    authority = facts.tool_authority
    tool_key = None if authority is None else (
        authority.envelope_sha256,
        authority.disclosure_sha256,
    )
    checkpoint = facts.semantic_checkpoint
    resolution = facts.scoped_consultation_resolution
    guidance = facts.child_allocation_guidance
    return (
        facts.generation,
        facts.session_id,
        facts.lease_id,
        facts.admission_request_sha256,
        facts.latest_plan.plan_revision_id,
        facts.latest_plan.revision,
        facts.latest_plan.goal_sha256,
        facts.latest_plan.acceptance_contract_sha256,
        facts.active_plan_item_id,
        facts.authenticated_beichen_consultation_allowed,
        facts.settings_revision,
        facts.route.route_topology_revision,
        facts.route.provider_ref,
        facts.route.model_option_ref,
        facts.route.reasoning_option_ref,
        facts.route.private_route_fingerprint,
        facts.route.credential_ref,
        facts.route.credential_generation,
        facts.route.configured_target_context_tokens,
        facts.route.capability.capability_envelope_sha256,
        facts.route.capability.tool_catalog_sha256,
        facts.system_policy.fragment_ref,
        facts.system_policy.content_sha256,
        facts.task_policy.fragment_ref,
        facts.task_policy.content_sha256,
        facts.tool_policy_ref,
        facts.tool_policy_sha256,
        facts.projector_registry_sha256,
        facts.output_schema_ref,
        facts.output_schema_sha256,
        facts.projection_schema_ref,
        facts.projection_schema_sha256,
        facts.registered_projection_ref,
        facts.registered_projection_schema_sha256,
        facts.context_projection_ref,
        facts.context_projection_schema_sha256,
        facts.context_revision,
        facts.compaction_revision,
        None if checkpoint is None else checkpoint.payload_sha256,
        tool_key,
        tuple(
            (
                item.closed_sequence,
                item.exchange_id,
                item.call_sha256,
                item.result_sha256,
                item.terminal_state.value,
                item.projection_bundle.model.projection_sha256,
                _immutable_json_key(item.tool_feedback),
                tuple(
                    (ref.artifact_ref, ref.sha256, ref.media_type, ref.size_bytes)
                    for ref in item.artifact_refs
                ),
                tuple(
                    (ref.provenance_ref, ref.source_kind, ref.content_sha256)
                    for ref in item.provenance_refs
                ),
            )
            for item in facts.atomic_exchanges
        ),
        tuple(
            (
                item.assignment_id,
                item.child_result_sha256,
                item.committed_sequence,
            )
            for item in facts.pending_child_results
        ),
        tuple(
            (
                item.assignment_id,
                item.assignment_sha256,
                item.work_disposition.value,
                item.delivery_state.value,
                item.resource_state.value,
                item.parent_review.value,
                item.child_result_record_id,
                item.observed_sequence,
            )
            for item in facts.child_assignments
        ),
        tuple(
            (item.artifact_ref, item.sha256, item.media_type, item.size_bytes)
            for item in facts.artifact_refs
        ),
        tuple(
            (item.provenance_ref, item.source_kind, item.content_sha256)
            for item in facts.provenance_refs
        ),
        _immutable_json_key(facts.budget_projection),
        None if resolution is None else resolution.b04_resolution_sha256,
        None if guidance is None else _immutable_json_key(
            guidance.model_dump(mode="python")
        ),
    )


def _retire_compacted_history(facts, *, artifact_store) -> None:
    cached = getattr(artifact_store, "_cached_live_value", None)
    prune = getattr(artifact_store, "_prune_live_task_caches", None)
    if not callable(cached) or not callable(prune):
        return
    checkpoint = facts.semantic_checkpoint
    boundary = (
        facts.generation,
        None if checkpoint is None else checkpoint.payload_sha256,
    )
    marker = cached(
        facts.execution_id, "context.history-retention-boundary.v1", (),
        lambda: [boundary], immutable=True, replace_namespace=True,
    )
    if marker[0] == boundary:
        return
    # Active request owners keep their own references. Only reconstructible
    # cache entries are retired when a checkpoint supersedes visible history.
    prune(facts.execution_id, namespaces=(
        "context.accepted-working-group.v1",
        "context.accepted-model-projection.v1",
        "context.accepted-pending-child-projection.v1",
    ))
    marker[0] = boundary


def _build_prompt_semantic_material(
    *,
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
    artifact_store: ArtifactStorePort,
) -> _PromptSemanticMaterial:
    _retire_compacted_history(facts, artifact_store=artifact_store)
    checkpoint_projection, compaction_sha256 = _checkpoint_projection(
        facts,
        admission=admission,
    )
    working_groups = _complete_working_groups(
        _working_group_candidates(facts, artifact_store=artifact_store)
    )
    registered_content = _registered_content(facts)
    context_content = _context_content(
        facts,
        checkpoint_projection=checkpoint_projection,
        working_groups=working_groups,
        artifact_store=artifact_store,
    )
    artifact_refs = _lineage_artifacts(facts)
    context_limit = _context_limit(facts)
    request = _context_request_from_authority(facts)
    prompt_request = _prompt_request(request)
    frozen_read = _freeze_exact_prompt(
        admission,
        facts,
        _bind_registered_projection(request, prompt_request, facts, registered_content),
        _bind_context_projection(request, prompt_request, facts, context_content),
        artifact_refs,
    )
    estimated_input_tokens = estimate_provider_neutral_context_tokens_from_size(
        len(_model_facing_prompt_bytes(frozen_read.provider_prompt))
    )
    return _PromptSemanticMaterial(
        registered_content=registered_content,
        context_content=context_content,
        artifact_refs=artifact_refs,
        context_limit=context_limit,
        compaction_sha256=compaction_sha256,
        frozen_read=frozen_read,
        estimated_input_tokens=estimated_input_tokens,
    )


def _read_prompt_semantic_material(
    *,
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
    artifact_store: ArtifactStorePort,
    semantic_key: tuple[object, ...] | None = None,
) -> _PromptSemanticMaterial:
    _retire_compacted_history(facts, artifact_store=artifact_store)
    if semantic_key is None:
        semantic_key = _prompt_semantic_key(facts)

    def build(previous: object | None) -> _PromptSemanticProjection:
        if (
            type(previous) is _PromptSemanticProjection
            and previous.semantic_key == semantic_key
        ):
            return previous
        return _PromptSemanticProjection(
            semantic_key=semantic_key,
            material=_build_prompt_semantic_material(
                admission=admission,
                facts=facts,
                artifact_store=artifact_store,
            ),
        )

    project = getattr(artifact_store, "_project_live_value", None)
    projected = (
        build(None)
        if not callable(project)
        else project(
            facts.execution_id,
            "context.prompt-semantic-material.v1",
            _prompt_material_lineage(facts, semantic_key),
            head_sequence=facts.b04_head_sequence,
            head_transaction_sha256=facts.b04_head_transaction_sha256,
            builder=build,
        )
    )
    if type(projected) is not _PromptSemanticProjection:
        raise ContextArtifactCorruptionError(
            "live context projection contains foreign semantic material"
        )
    return projected.material


def _build_projection_assembly(
    *,
    request: ContextProjectionRequest,
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
    material: _PromptSemanticMaterial,
) -> _ProjectionAssembly:
    prompt_request = _prompt_request(request)
    del admission
    previous = material.frozen_read
    source = previous.frozen_prompt
    if (
        source.execution_id != request.execution_id
        or source.generation != request.generation
        or source.plan_revision_id != request.plan_revision_id
        or source.plan_sha256 != request.plan_sha256
    ):
        raise ContextAuthorityError("prepared prompt material belongs to another plan")
    request_sha256 = canonical_sha256(prompt_request)
    binding = {
        "execution_id": request.execution_id,
        "generation": request.generation,
        "b04_head_sequence": request.b04_head_sequence,
        "b04_head_transaction_sha256": request.b04_head_transaction_sha256,
        "plan_revision_id": request.plan_revision_id,
        "plan_sha256": request.plan_sha256,
    }
    # Only controller bindings move after the intent commits. The accepted model
    # payload, its canonical bytes and content digests remain the same objects.
    registered = RegisteredPromptProjection.model_construct(**{
        **previous.registered.__dict__, **binding, "request_sha256": request_sha256,
    })
    context_projection = RegisteredPromptProjection.model_construct(**{
        **previous.context.__dict__, **binding, "request_sha256": request_sha256,
    })
    frozen = source._rebind_controller_authority(
        **binding, projection_request_sha256=request_sha256,
    )
    frozen_read = _FrozenPromptRead(
        provider_prompt=previous.provider_prompt,
        frozen_prompt=frozen,
        registered=registered,
        context=context_projection,
    )
    return _ProjectionAssembly(
        registered=registered,
        context=context_projection,
        artifact_refs=material.artifact_refs,
        context_limit=material.context_limit,
        serialized_prompt_utf8=source.serialized_prompt_utf8,
        serialized_prompt_sha256=source.prompt_sha256,
        estimated_input_tokens=material.estimated_input_tokens,
        context_sha256=context_projection.content_sha256,
        compaction_sha256=material.compaction_sha256,
        frozen_read=frozen_read,
    )


def _read_projection_assembly(
    *,
    request: ContextProjectionRequest,
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
    artifact_store: ArtifactStorePort,
) -> _ProjectionAssembly:
    semantic_key = _prompt_semantic_key(facts)
    material = _read_prompt_semantic_material(
        admission=admission,
        facts=facts,
        artifact_store=artifact_store,
        semantic_key=semantic_key,
    )
    # Measurement, durable preparation and admission share the same payload.
    # Rebinding the private head does not reserialize or revalidate that payload.
    return _build_projection_assembly(
        request=request,
        admission=admission,
        facts=facts,
        material=material,
    )


def measure_complete_context_projection(
    *,
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
    artifact_store: ArtifactStorePort,
    include_compaction_source: bool = True,
) -> tuple[ContextLimitSnapshot, int, bytes]:
    """Measure the complete physical Main system-plus-user message input."""

    request = _context_request_from_authority(facts)
    _validate_admission_and_plan(request, admission, facts)
    assembly = _read_projection_assembly(
        request=request,
        admission=admission,
        facts=facts,
        artifact_store=artifact_store,
    )
    return (
        assembly.context_limit,
        assembly.estimated_input_tokens,
        _compaction_source_from_prompt(assembly.frozen_read.provider_prompt)
        if include_compaction_source else b"",
    )


def _read_frozen_prompt_artifact(
    *,
    artifact_store: ArtifactStorePort,
    request: PromptProjectionRequest,
    artifact: ArtifactRef,
    accepted_prompt: FrozenProviderPrompt | None = None,
) -> FrozenProviderPrompt:
    """Share one accepted prompt across issuance and output, only within its epoch."""
    encoded = artifact_store.read_artifact(request.execution_id, artifact)
    request_digest = canonical_sha256(request)
    bindings = {
        "projection_request_sha256": request_digest,
        "execution_id": request.execution_id,
        "generation": request.generation,
        "b04_head_sequence": request.b04_head_sequence,
        "b04_head_transaction_sha256": request.b04_head_transaction_sha256,
        "plan_revision_id": request.plan_revision_id,
        "plan_sha256": request.plan_sha256,
    }

    def build() -> FrozenProviderPrompt:
        if (
            artifact.media_type != IMMUTABLE_PROMPT_MEDIA_TYPE
            or artifact.artifact_ref != f"artifact:{artifact.sha256}"
            or len(encoded) != artifact.size_bytes
            or hashlib.sha256(encoded).hexdigest() != artifact.sha256
        ):
            raise ContextArtifactCorruptionError("provider prompt artifact digest conflicts")
        if (
            type(accepted_prompt) is FrozenProviderPrompt
            and _is_runtime_accepted_contract(accepted_prompt)
            and accepted_prompt.prompt_sha256 == artifact.sha256
            and accepted_prompt.serialized_prompt_utf8.encode("utf-8") == encoded
            and all(getattr(accepted_prompt, key) == value for key, value in bindings.items())
        ):
            accepted_prompt.accepted_model_safe_payload()
            return accepted_prompt
        return FrozenProviderPrompt(
            serialized_prompt_utf8=encoded.decode("utf-8", errors="strict"),
            prompt_sha256=artifact.sha256,
            **bindings,
        )

    cached = getattr(artifact_store, "_cached_live_value", None)
    prompt = build() if not callable(cached) else cached(
        request.execution_id,
        "context.accepted-provider-prompt-artifact.v1",
        (request_digest, artifact.artifact_ref, artifact.sha256,
         artifact.media_type, artifact.size_bytes, encoded),
        build,
        replace_namespace=True,
    )
    if type(prompt) is not FrozenProviderPrompt:
        raise ContextArtifactCorruptionError("live prompt cache contains a foreign value")
    return prompt


def _registered_projection(
    request: ContextProjectionRequest,
    prompt_request: PromptProjectionRequest,
    facts: ContextAuthoritySnapshot,
) -> RegisteredPromptProjection:
    return _bind_registered_projection(
        request,
        prompt_request,
        facts,
        _registered_content(facts),
    )


def _registered_content(
    facts: ContextAuthoritySnapshot,
) -> ModelSafeRegisteredProjection:
    authority = facts.tool_authority
    disclosed_descriptors: tuple[object, ...] | None = None
    if authority is not None:
        accepted = authority.runtime_disclosure
        if accepted is not None:
            disclosed_descriptors = tuple(
                getattr(accepted, "disclosed_descriptors")
            )
        elif authority.step_disclosure is not None:
            raw = authority.step_disclosure.get("disclosed_descriptors")
            if isinstance(raw, Sequence) and not isinstance(
                raw, (str, bytes, bytearray)
            ):
                disclosed_descriptors = tuple(raw)
        if disclosed_descriptors is None:
            raise ContextAuthorityError(
                "referenced Step tool disclosure was not accepted by its registry"
            )

    def descriptor_value(item: object, name: str) -> object:
        if isinstance(item, Mapping):
            return item[name]
        return getattr(item, name)

    def descriptor_projection(item: object) -> ModelSafeToolDescriptorProjection:
        accepted = _is_runtime_accepted_contract(item)
        if accepted:
            existing = item.__dict__.get("_model_safe_tool_descriptor")
            if existing is not None:
                return existing
        projected = ModelSafeToolDescriptorProjection(
            descriptor_ref=str(descriptor_value(item, "descriptor_ref")),
            name=str(descriptor_value(item, "display_name")),
            description=str(descriptor_value(item, "description")),
            input_schema=_thaw_json_containers(descriptor_value(item, "input_schema")),
        )
        if accepted:
            object.__setattr__(item, "_model_safe_tool_descriptor", projected)
        return projected

    return ModelSafeRegisteredProjection(
        system_policy=_thaw_json_containers(facts.system_policy.content),
        task_policy=_thaw_json_containers(facts.task_policy.content),
        disclosed_tool_refs=(
            () if authority is None else authority.descriptor_refs
        ),
        tool_disclosure=(
            None
            if disclosed_descriptors is None
            else ModelSafeToolDisclosureProjection(
                disclosure_sha256=authority.disclosure_sha256,
                descriptors=tuple(
                    descriptor_projection(item)
                    for item in disclosed_descriptors
                ),
            )
        ),
        tool_policy={
            "ref": facts.tool_policy_ref,
            "sha256": facts.tool_policy_sha256,
        },
        output_schema={
            "ref": facts.output_schema_ref,
            "sha256": facts.output_schema_sha256,
        },
    )


def _bind_registered_projection(
    request: ContextProjectionRequest,
    prompt_request: PromptProjectionRequest,
    facts: ContextAuthoritySnapshot,
    content: ModelSafeRegisteredProjection,
) -> RegisteredPromptProjection:
    return RegisteredPromptProjection.from_model_safe_content(
        content=content,
        source_authority_ref=facts.source_authority_ref,
        projection_ref=facts.registered_projection_ref,
        projection_schema_sha256=facts.registered_projection_schema_sha256,
        execution_id=request.execution_id,
        generation=request.generation,
        b04_head_sequence=request.b04_head_sequence,
        b04_head_transaction_sha256=request.b04_head_transaction_sha256,
        plan_revision_id=request.plan_revision_id,
        plan_sha256=request.plan_sha256,
        request_sha256=canonical_sha256(prompt_request),
    )


def _context_projection(
    request: ContextProjectionRequest,
    prompt_request: PromptProjectionRequest,
    facts: ContextAuthoritySnapshot,
    *,
    checkpoint_projection: dict[str, JsonValue] | None,
    working_groups: Sequence[dict[str, JsonValue]],
) -> RegisteredPromptProjection:
    content = _context_content(
        facts,
        checkpoint_projection=checkpoint_projection,
        working_groups=working_groups,
    )
    return _bind_context_projection(request, prompt_request, facts, content)


def _context_content(
    facts: ContextAuthoritySnapshot,
    *,
    checkpoint_projection: dict[str, JsonValue] | None,
    working_groups: Sequence[dict[str, JsonValue]],
    artifact_store: ArtifactStorePort | None = None,
) -> ModelSafeContextProjection:
    # Each authority fragment and artifact-backed working group was validated at
    # its ingress/cold-read boundary. Reuse those immutable values during assembly
    # instead of recursively rescanning provider-authored business prose.
    accepted_groups = tuple(
        _accept_working_group(facts, group, artifact_store=artifact_store)
        for group in working_groups
    )
    return ModelSafeContextProjection._from_accepted_groups(
        groups=accepted_groups,
        budget=_thaw_json_containers(facts.budget_projection),
        semantic_checkpoint=checkpoint_projection,
        child_assignments=tuple(
            item.model_dump(mode="json")
            for item in facts.child_assignments
        ),
        provenance_refs=tuple(
            ModelSafeProvenanceProjection(
                provenance_ref=item.provenance_ref,
                source_kind=item.source_kind,
                content_sha256=item.content_sha256,
            )
            for item in _lineage_provenance(facts)
        ),
    )


def _accept_working_group(facts, group, *, artifact_store):
    projection = group["result"]["model_projection"]
    content = projection["content"]
    metadata = {
        **group,
        "result": {**group["result"], "model_projection": {
            key: value for key, value in projection.items() if key != "content"
        }},
    }
    key = (facts.generation, _immutable_json_key(metadata), id(content))

    def build():
        # Keep the source alive alongside its identity key; identity reuse cannot
        # authorize different content after artifact invalidation.
        return content, _AcceptedModelSafeWorkingGroup(
            content=_thaw_json_containers(group),
        )

    cached = getattr(artifact_store, "_cached_live_value", None)
    accepted = build() if not callable(cached) else cached(
        facts.execution_id, "context.accepted-working-group.v1", key, build,
        immutable=True,
    )
    if (
        not isinstance(accepted, tuple) or len(accepted) != 2
        or accepted[0] is not content
        or type(accepted[1]) is not _AcceptedModelSafeWorkingGroup
        or not _is_runtime_accepted_contract(accepted[1])
    ):
        raise ContextArtifactCorruptionError("live history cache contains foreign content")
    return accepted[1]


def _bind_context_projection(
    request: ContextProjectionRequest,
    prompt_request: PromptProjectionRequest,
    facts: ContextAuthoritySnapshot,
    content: ModelSafeContextProjection,
) -> RegisteredPromptProjection:
    return RegisteredPromptProjection.from_model_safe_content(
        content=content,
        source_authority_ref=facts.source_authority_ref,
        projection_ref=facts.context_projection_ref,
        projection_schema_sha256=facts.context_projection_schema_sha256,
        execution_id=request.execution_id,
        generation=request.generation,
        b04_head_sequence=request.b04_head_sequence,
        b04_head_transaction_sha256=request.b04_head_transaction_sha256,
        plan_revision_id=request.plan_revision_id,
        plan_sha256=request.plan_sha256,
        request_sha256=canonical_sha256(prompt_request),
    )


def _freeze_exact_prompt(
    admission: AdmissionSnapshot,
    facts: ContextAuthoritySnapshot,
    registered: RegisteredPromptProjection,
    context: RegisteredPromptProjection,
    artifact_refs: tuple[ArtifactRef, ...],
) -> _FrozenPromptRead:
    try:
        provider_payload, prompt = _freeze_provider_prompt_parts(
            CanonicalPromptInput(
                canonical_goal=admission.request.goal,
                acceptance_contract=admission.request.acceptance_contract,
                context=_thaw_json_containers(admission.request.context),
                task_files=admission.request.task_files,
                asset_bindings=admission.request.asset_bindings,
                business_input=_thaw_json_containers(admission.request.business_input),
                registered_projection=registered,
                plan_revision=facts.latest_plan,
                context_projection=context,
                evidence_refs=artifact_refs,
                child_allocation_guidance=facts.child_allocation_guidance,
                authenticated_beichen_consultation_allowed=(
                    facts.authenticated_beichen_consultation_allowed
                ),
                scoped_consultation_resolution=facts.scoped_consultation_resolution,
            ),
            additional_forbidden_values=_private_context_authority_values(facts),
        )
    except _ProviderControlMetadataError as exc:
        raise ContextArtifactCorruptionError(
            "provider prompt contains private route or context authority values"
        ) from exc
    return _FrozenPromptRead(
        provider_prompt=provider_payload,
        frozen_prompt=prompt,
        registered=registered,
        context=context,
    )


def _model_facing_prompt_bytes(prompt: ModelSafeProviderPrompt) -> bytes:
    """Serialize the exact system-plus-user input issued to the provider."""

    from .managed_provider_wire import (
        ManagedProviderWireError,
        _build_wire_from_accepted_prompt,
    )

    try:
        wire = _build_wire_from_accepted_prompt(prompt)
    except (ManagedProviderWireError, UnicodeDecodeError) as error:
        raise ContextArtifactCorruptionError(
            "frozen provider prompt cannot produce model-facing task state"
        ) from error
    wire_payload = wire.model_dump(mode="json")
    return canonical_json_bytes({"messages": wire_payload["messages"]})


def _compaction_source_bytes(frozen_prompt_utf8: bytes) -> bytes:
    """Project only durable business memory for the compaction model.

    The ordinary provider wire contains execution instructions and a response
    protocol. Nesting that wire inside the compaction request gives the model two
    different jobs. Compaction instead receives the complete business task, the
    previous rolling note, and the typed business history added after it.
    """

    try:
        prompt = ModelSafeProviderPrompt.model_validate_json(frozen_prompt_utf8)
    except (UnicodeDecodeError, ValueError) as error:
        raise ContextArtifactCorruptionError(
            "frozen provider prompt cannot produce compaction source"
        ) from error
    return _compaction_source_from_prompt(prompt)


def _compaction_source_from_prompt(prompt: ModelSafeProviderPrompt) -> bytes:
    from .managed_provider_wire import ManagedProviderWireError, model_facing_task_state

    try:
        state = model_facing_task_state(prompt)
    except ManagedProviderWireError as error:
        raise ContextArtifactCorruptionError(
            "accepted provider prompt cannot produce compaction source"
        ) from error
    source: dict[str, JsonValue] = {
        "task": {
            "goal": state.goal,
            "acceptance": state.acceptance.model_dump(mode="json"),
            "context": _thaw_json_containers(state.context),
            "business_input": _thaw_json_containers(state.business_input),
            "task_files": [
                item.model_dump(mode="json") for item in state.task_files
            ],
            "assets": [item.model_dump(mode="json") for item in state.assets],
        },
        "previous_rolling_note": state.rolling_note,
        "new_business_history": [
            item.model_dump(mode="json") for item in state.history
        ],
        "consultation_resolution": (
            None
            if state.consultation_resolution is None
            else state.consultation_resolution.model_dump(mode="json")
        ),
    }
    return canonical_json_bytes(source)


def _private_context_authority_values(
    facts: ContextAuthoritySnapshot,
) -> set[str]:
    route = facts.route
    private_values = {
        facts.execution_id,
        facts.session_id,
        facts.lease_id,
        facts.source_authority_ref,
        facts.b04_head_transaction_sha256,
        facts.admission_request_sha256,
        facts.projector_registry_sha256,
        facts.projection_schema_ref,
        facts.projection_schema_sha256,
        facts.registered_projection_ref,
        facts.registered_projection_schema_sha256,
        facts.context_projection_ref,
        facts.context_projection_schema_sha256,
        route.provider_ref,
        route.model_option_ref,
        route.reasoning_option_ref,
        route.private_route_fingerprint,
        route.capability.capability_envelope_sha256,
        route.capability.tool_catalog_sha256,
    }
    if route.credential_ref is not None:
        private_values.add(route.credential_ref)
    for exchange in facts.atomic_exchanges:
        owner = exchange.projection_bundle.descriptor.owner
        private_values.update(
            {
                owner.task_execution_id,
                owner.identity.agent_id,
                owner.identity.english_name_key,
            }
        )
        if owner.parent_main_agent is not None:
            private_values.add(owner.parent_main_agent.agent_id)
    return private_values


def _reject_private_context_authority(
    payload: ModelSafeProviderPrompt,
    facts: ContextAuthoritySnapshot,
) -> None:
    try:
        validate_provider_control_metadata(
            payload,
            forbidden_values=_private_context_authority_values(facts),
        )
    except ValueError as exc:
        raise ContextArtifactCorruptionError(
            "provider prompt contains private route or context authority values"
        ) from exc


def _validated_checkpoint_payload(
    facts: ContextAuthoritySnapshot,
) -> SemanticCheckpointPayload | None:
    checkpoint = facts.semantic_checkpoint
    if checkpoint is None:
        return None
    try:
        payload = SemanticCheckpointPayload.model_validate_json(
            canonical_json_bytes(checkpoint.payload)
        )
    except (TypeError, ValueError) as exc:
        raise ContextArtifactCorruptionError(
            "semantic checkpoint payload is corrupt or unregistered"
        ) from exc
    if canonical_sha256(payload) != checkpoint.payload_sha256:
        raise ContextArtifactCorruptionError(
            "semantic checkpoint payload digest disagrees with B03"
        )
    if (
        checkpoint.ledger_id != facts.execution_id
        or checkpoint.generation != facts.generation
        or checkpoint.sequence > facts.b04_head_sequence
        or payload.state.context_revision != facts.context_revision
        or payload.state.checkpoint_revision != facts.compaction_revision
    ):
        raise ContextAuthorityError("semantic checkpoint lineage is stale")
    return payload


def _checkpoint_projection(
    facts: ContextAuthoritySnapshot,
    *,
    admission: AdmissionSnapshot,
) -> tuple[dict[str, JsonValue] | None, str]:
    payload = _validated_checkpoint_payload(facts)
    if payload is None:
        empty: dict[str, JsonValue] = {
            "checkpoint_kind": SEMANTIC_CHECKPOINT_KIND,
            "checkpoint_revision": facts.compaction_revision,
            "present": False,
        }
        return None, canonical_sha256(empty)
    state = payload.state
    protected = _canonical_text_lookup(
        admission.request.goal,
        admission.request.acceptance_contract,
    )

    def model_safe_text(value: str) -> JsonValue:
        return _project_model_safe_text(value, protected).model_dump(mode="json")

    projection: dict[str, JsonValue] = {
        "checkpoint_revision": state.checkpoint_revision,
        "rolling_note": model_safe_text(state.rolling_note),
    }
    validate_model_projection_payload(projection)
    return projection, facts.semantic_checkpoint.payload_sha256


def _working_group_candidates(
    facts: ContextAuthoritySnapshot,
    *,
    artifact_store: ArtifactStorePort,
) -> list[tuple[str, str, dict[str, JsonValue]]]:
    ordered: list[tuple[int, str, str, dict[str, JsonValue]]] = []
    checkpoint_sequence = (
        0 if facts.semantic_checkpoint is None else facts.semantic_checkpoint.sequence
    )
    for exchange in sorted(
        facts.atomic_exchanges,
        key=lambda item: (item.closed_sequence, item.exchange_id),
    ):
        if exchange.closed_sequence <= checkpoint_sequence:
            continue
        projection = _read_registered_model_projection(
            facts.execution_id,
            exchange.projection_bundle,
            artifact_store=artifact_store,
        )
        model_projection = exchange.projection_bundle.model
        model_projection_envelope: dict[str, JsonValue] = {
            "projection_ref": model_projection.artifact.artifact_ref,
            "projection_sha256": model_projection.projection_sha256,
        }
        group: dict[str, JsonValue] = {
            "exchange_id": exchange.exchange_id,
            "exchange_kind": exchange.exchange_kind.value,
            "call": {
                "call_ref": exchange.call_ref,
                "call_sha256": exchange.call_sha256,
            },
            "result": {
                "result_ref": exchange.result_ref,
                "result_sha256": exchange.result_sha256,
                "terminal_state": exchange.terminal_state.value,
                "receipt_ref": exchange.receipt_ref,
                "raw_content_sha256": exchange.raw_content_sha256,
                "model_projection": model_projection_envelope,
            },
            "call_result_atomic": True,
        }
        if exchange.tool_feedback is not None:
            group["result"]["tool_feedback"] = _thaw_json_containers(exchange.tool_feedback)
        # Projection content was verified once at its cold artifact boundary above.
        # Validate only the newly assembled controller metadata before reusing it.
        validate_model_projection_payload(group)
        model_projection_envelope["content"] = projection
        ordered.append(
            (
                exchange.closed_sequence,
                exchange.exchange_id,
                exchange.raw_content_sha256,
                group,
            )
        )
    for pending in facts.pending_child_results:
        if pending.committed_sequence <= checkpoint_sequence:
            continue
        summary = pending.summary
        projection_sha256, projection = _pending_child_model_projection(
            facts, pending, artifact_store=artifact_store,
        )
        projection_envelope: dict[str, JsonValue] = {
            "projection_ref": f"child-context:{pending.child_result_sha256}",
            "projection_sha256": projection_sha256,
        }
        group = {
            "exchange_id": f"child-result:{pending.assignment_id}",
            "exchange_kind": "child",
            "call": {
                "call_ref": pending.assignment_id,
                "call_sha256": canonical_sha256(
                    {"assignment_id": pending.assignment_id}
                ),
            },
            "result": {
                "result_ref": pending.child_result_record_id,
                "result_sha256": pending.child_result_sha256,
                "terminal_state": summary.terminal_state.value,
                "receipt_ref": (
                    summary.effect_receipt_refs[0]
                    if summary.effect_receipt_refs
                    else None
                ),
                "raw_content_sha256": pending.child_result_sha256,
                "model_projection": projection_envelope,
            },
            "call_result_atomic": True,
        }
        validate_model_projection_payload(group)
        projection_envelope["content"] = projection
        ordered.append(
            (
                pending.committed_sequence,
                group["exchange_id"],
                pending.child_result_sha256,
                group,
            )
        )
    ordered.sort(key=lambda item: (item[0], item[1]))
    return [(item[1], item[2], item[3]) for item in ordered]


def _pending_child_model_projection(
    facts: ContextAuthoritySnapshot,
    pending: PendingChildResultContext,
    *,
    artifact_store: ArtifactStorePort,
) -> tuple[str, Mapping[str, JsonValue]]:
    if (
        type(pending) is not PendingChildResultContext
        or not _is_runtime_accepted_contract(pending)
        or not _is_runtime_accepted_contract(pending.summary)
    ):
        pending = PendingChildResultContext.model_validate(
            pending.model_dump(mode="python"),
        )
    summary = pending.summary
    digest = canonical_sha256(summary)
    key = (
        facts.generation, pending.assignment_id, pending.child_result_record_id,
        pending.child_result_sha256, pending.committed_sequence, digest,
    )

    def build():
        return _freeze_json_containers(summary.model_dump(mode="json"))

    cached = getattr(artifact_store, "_cached_live_value", None)
    projection = build() if not callable(cached) else cached(
        facts.execution_id, "context.accepted-pending-child-projection.v1",
        key, build, immutable=True,
    )
    if not isinstance(projection, Mapping):
        raise ContextArtifactCorruptionError("live Child projection contains foreign content")
    return digest, projection


def _complete_working_groups(
    candidates: Sequence[tuple[str, str, dict[str, JsonValue]]],
) -> list[dict[str, JsonValue]]:
    return [group for _exchange_id, _raw_digest, group in candidates]


def _read_registered_model_projection(
    execution_id: str,
    bundle: ProjectedArtifactBundle,
    *,
    artifact_store: ArtifactStorePort,
) -> dict[str, JsonValue]:
    model_projection = bundle.model
    if (
        model_projection.surface is not ProjectionSurface.MODEL
        or model_projection.artifact.media_type != OUTPUT_PROJECTION_MEDIA_TYPE
        or model_projection.raw_artifact != bundle.descriptor.artifact
        or model_projection.projector_ref != bundle.descriptor.projector_ref
        or model_projection.projector_revision != bundle.descriptor.projector_revision
    ):
        raise ContextArtifactCorruptionError(
            "registered model projection binding is structurally invalid"
        )
    artifact = model_projection.artifact
    encoded = artifact_store.read_artifact(execution_id, artifact)

    def build():
        if (len(encoded) != artifact.size_bytes
                or hashlib.sha256(encoded).hexdigest() != artifact.sha256):
            raise ContextArtifactCorruptionError(
                "registered model projection failed artifact verification"
            )
        try:
            payload = json.loads(encoded)
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ContextArtifactCorruptionError(
                "registered model projection is not canonical JSON"
            ) from exc
        if not isinstance(payload, dict) or canonical_json_bytes(payload) != encoded:
            raise ContextArtifactCorruptionError(
                "registered model projection is not a canonical JSON object"
            )
        if payload != model_projection.payload:
            raise ContextArtifactCorruptionError(
                "registered model projection bytes disagree with durable bundle lineage"
            )
        return _freeze_json_containers(payload)

    cached = getattr(artifact_store, "_cached_live_value", None)
    return build() if not callable(cached) else cached(
        execution_id, "context.accepted-model-projection.v1",
        (canonical_sha256(model_projection), encoded), build, immutable=True,
    )


def _lineage_artifacts(
    facts: ContextAuthoritySnapshot,
) -> tuple[ArtifactRef, ...]:
    items: list[ArtifactRef] = list(facts.artifact_refs)
    if facts.semantic_checkpoint is not None:
        items.extend(facts.semantic_checkpoint.artifact_refs)
    for exchange in facts.atomic_exchanges:
        items.extend(exchange.artifact_refs)
    for pending in facts.pending_child_results:
        items.extend(pending.summary.artifact_refs)
    result: list[ArtifactRef] = []
    seen: set[tuple[str, str]] = set()
    for item in items:
        key = (item.artifact_ref, item.sha256)
        if key in seen:
            continue
        seen.add(key)
        result.append(item)
    return tuple(result)


def _lineage_provenance(
    facts: ContextAuthoritySnapshot,
) -> tuple[ProvenanceRef, ...]:
    items: list[ProvenanceRef] = list(facts.provenance_refs)
    for exchange in facts.atomic_exchanges:
        items.extend(exchange.provenance_refs)
    for pending in facts.pending_child_results:
        items.extend(pending.summary.provenance_refs)
    result: list[ProvenanceRef] = []
    seen: set[str] = set()
    for item in items:
        if item.provenance_ref in seen:
            continue
        seen.add(item.provenance_ref)
        result.append(item)
    return tuple(result)


__all__ = [
    "ChildAssignmentContext",
    "CONTEXT_SCHEMA_VERSION",
    "ContextArtifactCorruptionError",
    "ContextArtifactService",
    "ContextAuthorityError",
    "ContextAuthorityPort",
    "ContextAuthoritySnapshot",
    "ContextProjectionError",
    "ContextProjectionTooLargeError",
    "PendingChildResultContext",
    "TrustedPromptFragment",
    "measure_complete_context_projection",
]
