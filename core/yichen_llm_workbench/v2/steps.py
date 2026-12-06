from __future__ import annotations

from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from enum import StrEnum
import hashlib
import json
from typing import Annotated, Literal, Protocol, Self

from pydantic import Field, PrivateAttr, ValidationInfo, field_validator, model_validator

from .admission import AdmissionSnapshotPort
from .config import materialize_compression_target_tokens
from .generated_digests import _DigestCreation, create_with_digests, set_or_check_digest
from .context_contracts import (
    PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF,
    ModelSafeChildAllocationGuidance,
)
from .contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    BudgetDecision,
    BudgetVector,
    ChildAllocationProposal,
    ContinuationProposal,
    JsonValue,
    PlanItemState,
    PlanRevision,
    ProposalFailureClass,
    StepToolDisclosureIntent,
    Step,
    StepOutcome,
    StepState,
    TaskExecution,
    TaskLifecycleState,
    TaskPhase,
    ToolAttemptState,
    ToolResultEnvelope,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
)
from .measurements import (
    ToolBudgetSettlementBinding,
    UsageMeasurementBinding,
    UsageMeasurementBindingVerification,
)
from .model_options import CHANNEL_CREDENTIAL_REF_PATTERN
from .leases import (
    LeaseFence,
    _current_main_session_owner,
    _fence,
    _main_session_checkpoint,
    _main_session_checkpoint_scope,
    _same_lease_identity,
    _verify_lease_renewal_suffix,
)
from .lifecycle import (
    DomainEventView,
    EffectLeaseFence,
    EffectStartFencePort,
    EffectStartReceipt,
    EffectStartVerificationContext,
    LifecycleView,
    PerTaskMutationProposal,
    ProviderEffectStartRequest,
    ToolEffectStartRequest,
    _effect_start_callback_allows_warm_reader,
)
from .planning import (
    B05StepBudgetRefused,
    B05_AUTHORITY_REF,
    B05ConflictError,
    B05CorruptionError,
    B05DomainReader,
    B05DormantError,
    B05EventBodyCodec,
    B05EventBodyDecodeContext,
    B05EventCodec,
    B05FencedWriter,
    B05FoldState,
    B05ProposalError,
    CrossDomainObligationGate,
    PLAN_COMMITTED_EVENT,
    PROPOSAL_APPLIED_EVENT,
    PROGRESS_COMMITTED_EVENT,
    PlanCommittedEventData,
    PlanPredecessorFence,
    ProgressCommittedEventData,
    ProgressProposal,
    ProposalApplicationKind,
    ProposalApplicationRequest,
    ProposalAppliedEventData,
    advance_fold_for_fact,
    basis_from_view,
    is_autonomous_loop_plan,
    latest_plan_revision,
    proposal_applied_body,
)
from .timing_diagnostics import timed


STEP_PROJECTION_INTENT_EVENT = "b05.step.projection_intent"
STEP_PROJECTION_PREPARED_EVENT = "b05.step.projection_prepared"
STEP_PREPARED_EVENT = "b05.step.prepared"
STEP_PREPARED_COMPACT_BODY_REF = "workbench:v2:b05-step-prepared-compact"
STEP_PREPARED_REFERENCE_BODY_REF = "workbench:v2:b05-step-prepared-reference"
STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF = (
    "workbench:v2:b05-step-projection-prepared-reference"
)
STEP_CURSOR_EVENT = "b05.step.cursor"
STEP_CLOSED_EVENT = "b05.step.closed"
STEP_PROJECTION_PREPARED_AUTHORITY_REF = "workbench:v2:step-projection-prepared"
STEP_PROJECTION_PREPARED_MEDIA_TYPE = (
    "application/vnd.yichen.step-projection-prepared+json"
)
IMMUTABLE_PROMPT_MEDIA_TYPE = "application/vnd.yichen.provider-prompt+json"
B05_PROVIDER_EFFECT_AUTHORITY_REF = "b05.main-agent.provider-effect"
B05_TOOL_EFFECT_AUTHORITY_REF = "b05.main-agent.tool-effect"


class TaskActivationSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision: int = Field(ge=1)
    active_plan_item_id: str = Field(min_length=1, max_length=192)
    main_agent_owner_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    admission_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class CapabilityDisclosureSnapshot(WorkbenchV2Contract):
    """Management-frozen Task capability, distinct from a Step disclosure.

    ``disclosed_tool_refs`` remains a wire-compatible legacy projection field.
    New route construction must put its authority in ``allowed_tool_refs`` and
    leave the legacy field empty; the exact model-visible set is held by the
    durable ``FrozenStepToolAuthority`` for an individual Step.
    """

    schema_version: Literal["1.0"] = "1.0"
    capability_envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    tool_catalog_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    allowed_tool_refs: tuple[str, ...] = Field(default=(), max_length=1024)
    disclosed_tool_refs: tuple[str, ...] = Field(default=(), max_length=1024)
    disclosure_revision: int = Field(ge=1)

    @model_validator(mode="before")
    @classmethod
    def materialize_legacy_allowed_refs(cls, value: object) -> object:
        """Read old route snapshots as their former all-disclosed capability."""

        if not isinstance(value, Mapping):
            return value
        materialized = dict(value)
        if "allowed_tool_refs" not in materialized:
            materialized["allowed_tool_refs"] = materialized.get(
                "disclosed_tool_refs", ()
            )
        # ``model_validate_json`` supplies JSON arrays here.  This validator
        # deliberately preserves strict contracts, so normalize only the two
        # canonical array representations before pydantic validates tuples.
        for field_name in ("allowed_tool_refs", "disclosed_tool_refs"):
            field_value = materialized.get(field_name)
            if isinstance(field_value, list):
                materialized[field_name] = tuple(field_value)
        return materialized

    @model_validator(mode="after")
    def validate_tools(self) -> Self:
        if len(set(self.allowed_tool_refs)) != len(self.allowed_tool_refs):
            raise ValueError("allowed tool refs must be unique")
        if len(set(self.disclosed_tool_refs)) != len(self.disclosed_tool_refs):
            raise ValueError("legacy disclosed tool refs must be unique")
        if not set(self.disclosed_tool_refs) <= set(self.allowed_tool_refs):
            raise ValueError("legacy disclosed refs exceed the frozen allowed subset")
        return self


class FrozenRouteSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    route_topology_revision: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    admission_task_settings_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    model_option_ref: str = Field(min_length=1, max_length=192)
    reasoning_option_ref: str = Field(min_length=1, max_length=192)
    provider_ref: str = Field(min_length=1, max_length=192)
    private_route_fingerprint: str = Field(pattern=r"^[0-9a-f]{64}$")
    credential_ref: str | None = Field(
        default=None,
        pattern=CHANNEL_CREDENTIAL_REF_PATTERN,
    )
    credential_generation: int = Field(default=0, ge=0)
    configured_target_context_tokens: int = Field(
        default_factory=lambda: materialize_compression_target_tokens(None),
        ge=1,
    )
    capability: CapabilityDisclosureSnapshot

    @field_validator("configured_target_context_tokens", mode="before")
    @classmethod
    def materialize_default_context_target(cls, value: object) -> object:
        del cls
        return materialize_compression_target_tokens(value)

    @model_validator(mode="after")
    def validate_route_authority(self) -> Self:
        if self.credential_ref is None and self.credential_generation != 0:
            raise ValueError(
                "credential_generation requires an exact route credential_ref"
            )
        if self.credential_ref is not None and self.credential_generation < 1:
            raise ValueError(
                "credential-bound routes require a positive credential_generation"
            )
        return self

    def materialize_for_task_settings(
        self,
        *,
        settings_revision: int,
        admission_task_settings_sha256: str,
        reasoning_option_ref: str,
        configured_target_context_tokens: int,
    ) -> Self:
        return self.model_copy(
            update={
                "settings_revision": settings_revision,
                "admission_task_settings_sha256": (
                    admission_task_settings_sha256
                ),
                "reasoning_option_ref": reasoning_option_ref,
                "configured_target_context_tokens": (
                    configured_target_context_tokens
                ),
            },
        )


TASK_TOOL_CATALOG_MEDIA_TYPE = (
    "application/vnd.yichen.workbench.task-tool-envelope+json"
)


class FrozenTaskToolCatalogRef(WorkbenchV2Contract):
    """Reference to one Task's immutable subset of the sealed tool registry."""

    management_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    descriptor_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    allowed_capability_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    allowed_permission_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    policy_ref: str = Field(min_length=1, max_length=192)
    frozen_at_unix_ms: int = Field(ge=0)
    envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    catalog_artifact: ArtifactRef

    @model_validator(mode="after")
    def validate_refs(self) -> Self:
        for values in (
            self.descriptor_refs,
            self.allowed_capability_refs,
            self.allowed_permission_refs,
        ):
            if values != tuple(sorted(set(values))):
                raise ValueError("frozen Task tool catalog refs must be sorted and unique")
        artifact = self.catalog_artifact
        if (
            artifact.artifact_ref != f"artifact:{artifact.sha256}"
            or artifact.media_type != TASK_TOOL_CATALOG_MEDIA_TYPE
            or artifact.size_bytes < 1
        ):
            raise ValueError("frozen Task tool catalog artifact is invalid")
        return self


class FrozenStepToolDisclosureRef(WorkbenchV2Contract):
    """Step-local disclosure and dynamic fence over a referenced Task catalog."""

    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    descriptor_refs: tuple[str, ...] = Field(default=(), max_length=1_024)
    disclosure_revision: int = Field(ge=1)
    policy_receipt_ref: str = Field(min_length=1, max_length=192)
    disclosed_at_unix_ms: int = Field(ge=0)
    disclosure_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_refs(self) -> Self:
        if self.descriptor_refs != tuple(sorted(set(self.descriptor_refs))):
            raise ValueError("frozen Step disclosure refs must be sorted and unique")
        return self


class FrozenStepToolAuthority(WorkbenchV2Contract):
    """Durable Step fence over either a legacy inline or referenced catalog."""

    schema_version: Literal["1.0", "2.0"] = "1.0"
    task_envelope: dict[str, JsonValue] | None = None
    step_disclosure: dict[str, JsonValue] | None = None
    task_catalog_ref: FrozenTaskToolCatalogRef | None = None
    step_disclosure_ref: FrozenStepToolDisclosureRef | None = None

    _runtime_envelope: object | None = PrivateAttr(default=None)
    _runtime_disclosure: object | None = PrivateAttr(default=None)

    @model_validator(mode="after")
    def validate_authority(self) -> Self:
        if self.schema_version == "2.0":
            catalog = self.task_catalog_ref
            disclosure_ref = self.step_disclosure_ref
            if (
                self.task_envelope is not None
                or self.step_disclosure is not None
                or catalog is None
                or disclosure_ref is None
                or disclosure_ref.execution_id != catalog.execution_id
                or disclosure_ref.generation != catalog.generation
                or disclosure_ref.envelope_sha256 != catalog.envelope_sha256
                or not set(disclosure_ref.descriptor_refs) <= set(catalog.descriptor_refs)
            ):
                raise ValueError("referenced Step tool authority fence differs")
            return self
        if (
            self.task_catalog_ref is not None
            or self.step_disclosure_ref is not None
            or self.task_envelope is None
            or self.step_disclosure is None
        ):
            raise ValueError("legacy Step tool authority is incomplete")
        envelope = self.task_envelope
        disclosure = self.step_disclosure
        try:
            execution_id = envelope["execution_id"]
            generation = envelope["generation"]
            envelope_sha256 = envelope["envelope_sha256"]
            descriptors = envelope["descriptors"]
            disclosure_sha256 = disclosure["disclosure_sha256"]
            disclosed_descriptors = disclosure["disclosed_descriptors"]
        except (KeyError, TypeError) as error:
            raise ValueError("frozen Step tool authority is incomplete") from error
        if (
            type(execution_id) is not str
            or not execution_id
            or type(generation) is not int
            or generation < 1
            or type(envelope_sha256) is not str
            or type(disclosure_sha256) is not str
            or not isinstance(descriptors, Sequence)
            or isinstance(descriptors, (str, bytes, bytearray))
            or not isinstance(disclosed_descriptors, Sequence)
            or isinstance(disclosed_descriptors, (str, bytes, bytearray))
        ):
            raise ValueError("frozen Step tool authority has invalid control fields")
        unsigned_envelope = {
            key: value for key, value in envelope.items() if key != "envelope_sha256"
        }
        unsigned_disclosure = {
            key: value
            for key, value in disclosure.items()
            if key != "disclosure_sha256"
        }
        if (
            canonical_sha256(unsigned_envelope) != envelope_sha256
            or canonical_sha256(unsigned_disclosure) != disclosure_sha256
            or disclosure.get("execution_id") != execution_id
            or disclosure.get("generation") != generation
            or disclosure.get("envelope_sha256") != envelope_sha256
            or type(disclosure.get("step_id")) is not str
            or not disclosure.get("step_id")
        ):
            raise ValueError("frozen Step tool authority digest or fence differs")

        envelope_by_ref: dict[str, Mapping[str, object]] = {}
        for descriptor in descriptors:
            if not isinstance(descriptor, Mapping):
                raise ValueError("task envelope contains a non-object descriptor")
            descriptor_ref = descriptor.get("descriptor_ref")
            if type(descriptor_ref) is not str or not descriptor_ref:
                raise ValueError("task envelope descriptor ref is invalid")
            if descriptor_ref in envelope_by_ref:
                raise ValueError("task envelope descriptor refs must be unique")
            envelope_by_ref[descriptor_ref] = descriptor
        envelope_refs = tuple(envelope_by_ref)
        if envelope_refs != tuple(sorted(envelope_refs)):
            raise ValueError("task envelope descriptor refs must be sorted")

        disclosed_refs: list[str] = []
        for descriptor in disclosed_descriptors:
            if not isinstance(descriptor, Mapping):
                raise ValueError("Step disclosure contains a non-object descriptor")
            descriptor_ref = descriptor.get("descriptor_ref")
            if type(descriptor_ref) is not str or not descriptor_ref:
                raise ValueError("Step disclosure descriptor ref is invalid")
            frozen = envelope_by_ref.get(descriptor_ref)
            if frozen is None or canonical_sha256(frozen) != canonical_sha256(descriptor):
                raise ValueError("Step disclosure differs from the task envelope")
            disclosed_refs.append(descriptor_ref)
        if tuple(disclosed_refs) != tuple(sorted(set(disclosed_refs))):
            raise ValueError("Step disclosure refs must be sorted and unique")
        return self

    @classmethod
    def from_runtime(
        cls,
        *,
        task_envelope: object,
        step_disclosure: object,
        catalog_artifact: ArtifactRef,
    ) -> Self:
        catalog = FrozenTaskToolCatalogRef(
            management_registry_sha256=str(
                getattr(task_envelope, "management_registry_sha256")
            ),
            execution_id=str(getattr(task_envelope, "execution_id")),
            generation=int(getattr(task_envelope, "generation")),
            descriptor_refs=tuple(getattr(task_envelope, "descriptor_refs")),
            allowed_capability_refs=tuple(
                getattr(task_envelope, "allowed_capability_refs")
            ),
            allowed_permission_refs=tuple(
                getattr(task_envelope, "allowed_permission_refs")
            ),
            policy_ref=str(getattr(task_envelope, "policy_ref")),
            frozen_at_unix_ms=int(getattr(task_envelope, "frozen_at_unix_ms")),
            envelope_sha256=str(getattr(task_envelope, "envelope_sha256")),
            catalog_artifact=catalog_artifact,
        )
        disclosure_ref = FrozenStepToolDisclosureRef(
            execution_id=str(getattr(step_disclosure, "execution_id")),
            generation=int(getattr(step_disclosure, "generation")),
            step_id=str(getattr(step_disclosure, "step_id")),
            envelope_sha256=str(getattr(step_disclosure, "envelope_sha256")),
            descriptor_refs=tuple(getattr(step_disclosure, "descriptor_refs")),
            disclosure_revision=int(
                getattr(step_disclosure, "disclosure_revision")
            ),
            policy_receipt_ref=str(
                getattr(step_disclosure, "policy_receipt_ref")
            ),
            disclosed_at_unix_ms=int(
                getattr(step_disclosure, "disclosed_at_unix_ms")
            ),
            disclosure_sha256=str(getattr(step_disclosure, "disclosure_sha256")),
        )
        authority = cls(
            schema_version="2.0",
            task_catalog_ref=catalog,
            step_disclosure_ref=disclosure_ref,
        )
        authority.bind_runtime_authority(task_envelope, step_disclosure)
        return authority

    def bind_runtime_authority(
        self,
        task_envelope: object,
        step_disclosure: object,
    ) -> None:
        """Attach strictly accepted resident objects; never part of durable wire data."""

        if (
            str(getattr(task_envelope, "execution_id", "")) != self.execution_id
            or int(getattr(task_envelope, "generation", 0)) != self.generation
            or str(getattr(task_envelope, "envelope_sha256", ""))
            != self.envelope_sha256
            or str(getattr(step_disclosure, "step_id", "")) != self.step_id
            or str(getattr(step_disclosure, "disclosure_sha256", ""))
            != self.disclosure_sha256
        ):
            raise ValueError("accepted runtime tool authority differs from its durable ref")
        object.__setattr__(self, "_runtime_envelope", task_envelope)
        object.__setattr__(self, "_runtime_disclosure", step_disclosure)

    @property
    def runtime_envelope(self) -> object | None:
        return self._runtime_envelope

    @property
    def runtime_disclosure(self) -> object | None:
        return self._runtime_disclosure

    @property
    def execution_id(self) -> str:
        if self.task_catalog_ref is not None:
            return self.task_catalog_ref.execution_id
        assert self.task_envelope is not None
        return str(self.task_envelope["execution_id"])

    @property
    def generation(self) -> int:
        if self.task_catalog_ref is not None:
            return self.task_catalog_ref.generation
        assert self.task_envelope is not None
        return int(self.task_envelope["generation"])

    @property
    def step_id(self) -> str:
        if self.step_disclosure_ref is not None:
            return self.step_disclosure_ref.step_id
        assert self.step_disclosure is not None
        return str(self.step_disclosure["step_id"])

    @property
    def envelope_sha256(self) -> str:
        if self.task_catalog_ref is not None:
            return self.task_catalog_ref.envelope_sha256
        assert self.task_envelope is not None
        return str(self.task_envelope["envelope_sha256"])

    @property
    def disclosure_sha256(self) -> str:
        if self.step_disclosure_ref is not None:
            return self.step_disclosure_ref.disclosure_sha256
        assert self.step_disclosure is not None
        return str(self.step_disclosure["disclosure_sha256"])

    @property
    def descriptor_refs(self) -> tuple[str, ...]:
        if self.step_disclosure_ref is not None:
            return self.step_disclosure_ref.descriptor_refs
        assert self.step_disclosure is not None
        descriptors = self.step_disclosure["disclosed_descriptors"]
        assert isinstance(descriptors, Sequence)
        return tuple(str(item["descriptor_ref"]) for item in descriptors)

    @property
    def allowed_descriptor_refs(self) -> tuple[str, ...]:
        if self.task_catalog_ref is not None:
            return self.task_catalog_ref.descriptor_refs
        assert self.task_envelope is not None
        descriptors = self.task_envelope["descriptors"]
        assert isinstance(descriptors, Sequence)
        return tuple(str(item["descriptor_ref"]) for item in descriptors)


class ContextProjectionRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_deadline_unix_ms: int = Field(ge=0)
    plan_revision_id: str
    plan_revision: int = Field(ge=1)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    active_plan_item_id: str
    admission_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    goal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    acceptance_contract_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    capability_envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    tool_catalog_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    provider_ref: str
    model_option_ref: str
    reasoning_option_ref: str
    step_id: str | None = Field(default=None, min_length=1, max_length=192)
    tool_disclosure_intent: StepToolDisclosureIntent = (
        StepToolDisclosureIntent.GENERIC
    )
    tool_authority: FrozenStepToolAuthority | None = None
    child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None

    @model_validator(mode="after")
    def validate_tool_authority(self) -> Self:
        authority = self.tool_authority
        if authority is None:
            return self
        if (
            self.step_id is None
            or authority.execution_id != self.execution_id
            or authority.generation != self.generation
            or authority.step_id != self.step_id
        ):
            raise ValueError("tool authority is outside the context projection fence")
        return self


class FinalContextProjection(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    source_authority_ref: str = Field(min_length=1, max_length=192)
    projection_schema_ref: str = Field(min_length=1, max_length=192)
    projection_schema_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    registered_projection_ref: str = Field(min_length=1, max_length=192)
    registered_projection_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    immutable_serialized_prompt_ref: str = Field(min_length=1, max_length=192)
    exact_serialized_bytes_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    exact_serialized_size_bytes: int = Field(ge=0)
    context_revision: int = Field(ge=0)
    compaction_revision: int = Field(ge=0)
    context_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    compaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)


class ContextArtifactPort(Protocol):
    """Future B07 adapter; it owns final provider-neutral prompt projection."""

    def build_final_projection(
        self, request: ContextProjectionRequest
    ) -> FinalContextProjection: ...

    def build_step_projection_prepared(
        self,
        request: ContextProjectionRequest,
        *,
        route: FrozenRouteSnapshot,
    ) -> StepProjectionPreparedEventData: ...


class RouteCapabilityPort(Protocol):
    """Controller-visible route selection plus exact capability disclosure."""

    def freeze_route(
        self,
        *,
        task_execution: TaskExecution,
        plan_revision: PlanRevision,
        active_plan_item_id: str,
    ) -> FrozenRouteSnapshot: ...


class StepProjectionPolicyBaseline(WorkbenchV2Contract):
    """Management-frozen B07 policy facts, before prompt bytes are built."""

    schema_version: Literal["1.0"] = "1.0"
    settings_revision: int = Field(ge=1)
    admission_task_settings_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    tool_policy_ref: str = Field(min_length=1, max_length=192)
    tool_policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    system_policy_ref: str = Field(min_length=1, max_length=192)
    system_policy_content: JsonValue
    system_policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    task_policy_ref: str = Field(min_length=1, max_length=192)
    task_policy_content: JsonValue
    task_policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    output_schema_ref: str = Field(min_length=1, max_length=192)
    output_schema_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    projection_schema_ref: str = Field(min_length=1, max_length=192)
    projection_schema_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    registered_projection_ref: str = Field(min_length=1, max_length=192)
    registered_projection_schema_sha256: str = Field(
        pattern=r"^[0-9a-f]{64}$"
    )
    context_projection_ref: str = Field(min_length=1, max_length=192)
    context_projection_schema_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    context_revision: int = Field(ge=0)
    baseline_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_baseline(self) -> Self:
        if (
            canonical_sha256(self.system_policy_content)
            != self.system_policy_sha256
            or canonical_sha256(self.task_policy_content)
            != self.task_policy_sha256
        ):
            raise ValueError("Step projection policy content digest does not match")
        unsigned = self.model_dump(mode="json", exclude={"baseline_sha256"})
        if canonical_sha256(unsigned) != self.baseline_sha256:
            raise ValueError("Step projection policy baseline digest does not match")
        return self

    @classmethod
    def create(cls, **values) -> Self:
        draft = cls.model_construct(
            schema_version="1.0",
            baseline_sha256="0" * 64,
            **values,
        )
        payload = draft.model_dump(mode="json", round_trip=True)
        unsigned = {
            key: value for key, value in payload.items()
            if key != "baseline_sha256"
        }
        payload["baseline_sha256"] = canonical_sha256(unsigned)
        return cls.model_validate_json(
            canonical_json_bytes(payload)
        )


class StepProjectionIntentEventData(WorkbenchV2Contract):
    """Controller-only durable authority required before the first B07 write."""

    schema_version: Literal["1.0"] = "1.0"
    authority_ref: Literal["workbench:v2:step-projection-intent"] = (
        "workbench:v2:step-projection-intent"
    )
    intent_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    source_b04_head_sequence: int = Field(ge=1)
    source_b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_deadline_unix_ms: int = Field(ge=0)
    admission_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_revision: int = Field(ge=1)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    goal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    acceptance_contract_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    active_plan_item_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    tool_disclosure_intent: StepToolDisclosureIntent = (
        StepToolDisclosureIntent.GENERIC
    )
    child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None
    compaction_revision: int = Field(ge=0)
    route: FrozenRouteSnapshot
    policy: StepProjectionPolicyBaseline
    tool_authority: FrozenStepToolAuthority
    route_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    policy_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    management_tool_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    projector_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    intent_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_intent(self, info: ValidationInfo) -> Self:
        if (
            self.policy.settings_revision != self.route.settings_revision
            or self.policy.admission_task_settings_sha256
            != self.route.admission_task_settings_sha256
        ):
            raise ValueError("Step projection intent Task settings authority differs")
        if (
            self.tool_authority.execution_id != self.execution_id
            or self.tool_authority.generation != self.generation
            or self.tool_authority.step_id != self.step_id
        ):
            raise ValueError("Step projection intent tool authority is foreign")
        expected_ref = _stable_ref(
            "step-projection-intent",
            self.execution_id,
            self.generation,
            self.plan_revision_id,
            self.active_plan_item_id,
            self.step_id,
        )
        if self.intent_ref != expected_ref and self.intent_ref != _stable_ref(
            "step-projection-intent",
            self.execution_id,
            self.generation,
            self.plan_revision_id,
            self.active_plan_item_id,
        ):
            raise ValueError("Step projection intent ref is not controller-stable")
        unsigned = self.model_dump(mode="json", exclude={"intent_sha256"})
        set_or_check_digest(self, info, "intent_sha256", canonical_sha256(unsigned),
                            "Step projection intent digest does not match")
        return self

    @classmethod
    def create(cls, **values) -> Self:
        return create_with_digests(cls, digest_fields=("intent_sha256",), **values)


class StepProjectionIntentAuthorityPort(Protocol):
    """Workbench-owned route/policy authority; callers provide no prompt facts."""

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
    ) -> StepProjectionIntentEventData: ...

    def verify_step_projection_intent(
        self,
        candidate: StepProjectionIntentEventData,
    ) -> bool: ...


class EffectiveContextLimitSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    provider_neutral_estimator_ref: Literal[
        "workbench.context-token-estimate.utf8-bytes-div3.v1"
    ] = PROVIDER_NEUTRAL_CONTEXT_ESTIMATOR_REF
    configured_target_tokens: int = Field(ge=1)
    selected_context_limit_tokens: int = Field(ge=1)
    effective_input_limit_tokens: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_arithmetic(self) -> Self:
        if self.selected_context_limit_tokens != self.configured_target_tokens:
            raise ValueError("effective context limit differs from Workbench target")
        if self.effective_input_limit_tokens != self.selected_context_limit_tokens:
            raise ValueError("effective input limit differs from the selected width")
        return self


def calculate_effective_context_limit(
    route: FrozenRouteSnapshot,
) -> EffectiveContextLimitSnapshot:
    selected = route.configured_target_context_tokens
    return EffectiveContextLimitSnapshot(
        configured_target_tokens=route.configured_target_context_tokens,
        selected_context_limit_tokens=selected,
        effective_input_limit_tokens=selected,
    )


def step_projection_prepared_ref(
    request: ContextProjectionRequest, *, legacy_plan_scoped: bool = False,
) -> str:
    return _stable_ref(
        "step-projection-prepared",
        request.execution_id,
        request.generation,
        request.plan_revision_id,
        request.active_plan_item_id,
        *((request.step_id,) if request.step_id is not None and not legacy_plan_scoped else ()),
    )


class StepProjectionPreparedRecord(WorkbenchV2Contract):
    """Frozen pre-B06 authority for one logical Step projection."""

    schema_version: Literal["1.0"] = "1.0"
    authority_ref: Literal["workbench:v2:step-projection-prepared"] = (
        STEP_PROJECTION_PREPARED_AUTHORITY_REF
    )
    projection_prepared_ref: str = Field(min_length=1, max_length=192)
    projection_request: ContextProjectionRequest
    projection: FinalContextProjection
    route: FrozenRouteSnapshot
    effective_context: EffectiveContextLimitSnapshot
    canonical_prompt_artifact: ArtifactRef
    record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @classmethod
    def create(
        cls,
        *,
        projection_request: ContextProjectionRequest,
        projection: FinalContextProjection,
        route: FrozenRouteSnapshot,
        effective_context: EffectiveContextLimitSnapshot,
        canonical_prompt_artifact: ArtifactRef,
    ) -> Self:
        values = {
            "schema_version": "1.0",
            "authority_ref": STEP_PROJECTION_PREPARED_AUTHORITY_REF,
            "projection_prepared_ref": step_projection_prepared_ref(projection_request),
            "projection_request": projection_request,
            "projection": projection,
            "route": route,
            "effective_context": effective_context,
            "canonical_prompt_artifact": canonical_prompt_artifact,
        }
        return create_with_digests(cls, digest_fields=("record_sha256",), **values)

    @model_validator(mode="after")
    def validate_record(self, info: ValidationInfo) -> Self:
        request = self.projection_request
        projection = self.projection
        route = self.route
        prompt = self.canonical_prompt_artifact
        if (
            self.projection_prepared_ref != step_projection_prepared_ref(request)
            and self.projection_prepared_ref
            != step_projection_prepared_ref(request, legacy_plan_scoped=True)
        ):
            raise ValueError("Step projection authority logical identity conflicts")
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
            raise ValueError("Step projection authority request lineage conflicts")
        if (
            request.provider_ref != route.provider_ref
            or request.model_option_ref != route.model_option_ref
            or request.reasoning_option_ref != route.reasoning_option_ref
            or request.capability_envelope_sha256
            != route.capability.capability_envelope_sha256
            or request.tool_catalog_sha256 != route.capability.tool_catalog_sha256
        ):
            raise ValueError("Step projection authority route/capability conflicts")
        if self.effective_context != calculate_effective_context_limit(route):
            raise ValueError("Step projection authority effective limit conflicts")
        if (
            prompt.artifact_ref != projection.immutable_serialized_prompt_ref
            or prompt.artifact_ref != f"artifact:{prompt.sha256}"
            or prompt.sha256 != projection.exact_serialized_bytes_sha256
            or prompt.size_bytes != projection.exact_serialized_size_bytes
            or prompt.media_type != IMMUTABLE_PROMPT_MEDIA_TYPE
        ):
            raise ValueError("Step projection authority prompt ArtifactRef conflicts")
        unsigned = self.model_dump(mode="json", exclude={"record_sha256"})
        set_or_check_digest(self, info, "record_sha256", canonical_sha256(unsigned),
                            "Step projection authority record digest conflicts")
        return self


class StepProjectionPreparedEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    prepared: StepProjectionPreparedRecord
    authority_artifact: ArtifactRef

    @model_validator(mode="after")
    def validate_artifact(self) -> Self:
        encoded = canonical_json_bytes(self.prepared)
        digest = hashlib.sha256(encoded).hexdigest()
        if (
            self.authority_artifact.artifact_ref != f"artifact:{digest}"
            or self.authority_artifact.sha256 != digest
            or self.authority_artifact.size_bytes != len(encoded)
            or self.authority_artifact.media_type != STEP_PROJECTION_PREPARED_MEDIA_TYPE
        ):
            raise ValueError("Step projection authority artifact conflicts")
        return self


class StepProjectionPreparedAuthorityRef(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    projection_prepared_ref: str = Field(min_length=1, max_length=192)
    record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    authority_artifact: ArtifactRef
    committed_b04_sequence: int = Field(ge=1)
    committed_b04_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    event_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class StepPreparationPhaseAuthorityRef(WorkbenchV2Contract):
    """Content binding inside one preparation commit, never a physical receipt."""

    schema_version: Literal["2.0"] = "2.0"
    phase_id: str = Field(min_length=1, max_length=192)
    predecessor_b04_sequence: int = Field(ge=1)
    predecessor_b04_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    intent_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    projection_prepared_ref: str = Field(min_length=1, max_length=192)
    record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    authority_artifact: ArtifactRef


StepProjectionAuthorityRef = (
    StepProjectionPreparedAuthorityRef | StepPreparationPhaseAuthorityRef
)


def projection_authority_source_sequence(authority: StepProjectionAuthorityRef) -> int:
    if isinstance(authority, StepPreparationPhaseAuthorityRef):
        return authority.predecessor_b04_sequence
    return authority.committed_b04_sequence


def projection_authority_matches_item(authority: StepProjectionAuthorityRef, item) -> bool:
    body = item.body
    if (
        not isinstance(body, StepProjectionPreparedEventData)
        or authority.projection_prepared_ref != body.prepared.projection_prepared_ref
        or authority.record_sha256 != body.prepared.record_sha256
        or authority.authority_artifact != body.authority_artifact
    ):
        return False
    if isinstance(authority, StepPreparationPhaseAuthorityRef):
        basis = item.envelope.basis
        return (
            authority.predecessor_b04_sequence == basis.previous_head_sequence
            and authority.predecessor_b04_transaction_sha256
            == basis.previous_head_transaction_sha256
            and item.record.transaction_sequence == basis.previous_head_sequence + 1
            and authority.phase_id == "step-preparation-" + canonical_sha256([
                body.prepared.projection_request.execution_id,
                body.prepared.projection_request.step_id,
                basis.previous_head_transaction_sha256,
                authority.intent_sha256,
                body.prepared.record_sha256,
            ])[:48]
        )
    return (
        authority.committed_b04_sequence == item.record.transaction_sequence
        and authority.committed_b04_transaction_sha256 == item.record.transaction_sha256
        and authority.event_sha256 == item.envelope.event_sha256
    )


def _projection_authority_value(artifact_store, execution_id, artifact, builder):
    cached = getattr(artifact_store, "_cached_live_value", None)
    if not callable(cached):
        return builder()
    return cached(
        execution_id, "steps.projection-authority.v1", artifact, builder,
        immutable=True,
    )


def _remember_step_projection_authority(
    artifact_store: object, candidate: StepProjectionPreparedEventData,
) -> StepProjectionPreparedEventData:
    """Publish only after B03 has acknowledged these exact generated bytes."""
    return _projection_authority_value(
        artifact_store, candidate.prepared.projection_request.execution_id,
        candidate.authority_artifact, lambda: candidate,
    )


def resolve_step_projection_authority(
    artifact_store: object,
    execution_id: str,
    artifact: ArtifactRef,
) -> StepProjectionPreparedEventData:
    """Accept one immutable B03 authority in the owning store's live epoch."""
    def accept() -> StepProjectionPreparedEventData:
        read = getattr(artifact_store, "read_artifact", None)
        if not callable(read):
            raise ValueError("Step projection authority artifact reader is unavailable")
        try:
            encoded = read(execution_id, artifact)
        except Exception as exc:
            raise ValueError("Step projection authority artifact is unreadable") from exc
        if (
            artifact.media_type != STEP_PROJECTION_PREPARED_MEDIA_TYPE
            or len(encoded) != artifact.size_bytes
            or hashlib.sha256(encoded).hexdigest() != artifact.sha256
            or artifact.artifact_ref != f"artifact:{artifact.sha256}"
        ):
            raise ValueError("Step projection authority artifact bytes conflict")
        record = StepProjectionPreparedRecord.model_validate_json(encoded)
        if record.projection_request.execution_id != execution_id:
            raise ValueError("Step projection authority artifact is foreign")
        # The event contract also checks the canonical encoding against this
        # descriptor, and marks the immutable candidate as accepted for reuse.
        return StepProjectionPreparedEventData(
            prepared=record, authority_artifact=artifact,
        )

    return _projection_authority_value(artifact_store, execution_id, artifact, accept)


def step_projection_artifact_refs(
    prepared: StepProjectionPreparedEventData,
) -> tuple[ArtifactRef, ...]:
    refs = (
        prepared.authority_artifact,
        prepared.prepared.canonical_prompt_artifact,
        *prepared.prepared.projection.artifact_refs,
    )
    result: list[ArtifactRef] = []
    seen: set[tuple[str, str]] = set()
    for item in refs:
        key = (item.artifact_ref, item.sha256)
        if key not in seen:
            seen.add(key)
            result.append(item)
    return tuple(result)


class ReferencedStepProjectionPreparedEventData(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    body_ref: Literal[STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF] = (
        STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF
    )
    projection_prepared_ref: str = Field(min_length=1, max_length=192)
    record_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    artifact_ref_ids: tuple[str, ...] = Field(max_length=512)


def _encode_projection_prepared_body(body: WorkbenchV2Contract) -> WorkbenchV2Contract:
    if type(body) is not StepProjectionPreparedEventData:
        raise TypeError("Step projection body codec received another runtime type")
    return ReferencedStepProjectionPreparedEventData(
        projection_prepared_ref=body.prepared.projection_prepared_ref,
        record_sha256=body.prepared.record_sha256,
        artifact_ref_ids=tuple(ref.artifact_ref for ref in step_projection_artifact_refs(body)),
    )


def _decode_projection_prepared_body(
    encoded: bytes, context: B05EventBodyDecodeContext,
) -> WorkbenchV2Contract:
    payload = json.loads(encoded)
    if not isinstance(payload, dict):
        raise ValueError("Step projection body is not an object")
    if payload.get("body_ref") != STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF:
        return StepProjectionPreparedEventData.model_validate_json(encoded)
    reference = ReferencedStepProjectionPreparedEventData.model_validate_json(encoded)
    if len(context.record.artifact_refs) != 1:
        raise ValueError("Step projection reference requires one authority artifact")
    candidate = resolve_step_projection_authority(
        context.artifact_store, context.execution_id,
        context.record.artifact_refs[0],
    )
    record = candidate.prepared
    if (
        record.projection_prepared_ref != reference.projection_prepared_ref
        or record.record_sha256 != reference.record_sha256
        or record.projection_request.generation != context.record.generation
        or reference.artifact_ref_ids != tuple(
            ref.artifact_ref for ref in step_projection_artifact_refs(candidate)
        )
    ):
        raise ValueError("Step projection reference authority conflicts")
    return candidate


STEP_PROJECTION_PREPARED_BODY_CODEC = B05EventBodyCodec(
    runtime_type=StepProjectionPreparedEventData,
    wire_type=ReferencedStepProjectionPreparedEventData,
    encode_body=_encode_projection_prepared_body,
    decode_body=_decode_projection_prepared_body,
    wire_schema_ref="workbench:v2:b05-step-projection-prepared-reference:1.0",
)


def step_prepared_event_artifact_refs(item) -> tuple[ArtifactRef, ...]:
    """Exact persisted refs for each supported prepared wire version."""
    wire = item.envelope.body
    if item.record.event_type == STEP_PROJECTION_PREPARED_EVENT:
        if wire.get("body_ref") == STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF:
            return (item.body.authority_artifact,)
        return step_projection_artifact_refs(item.body)
    if (
        wire.get("body_ref") == STEP_PREPARED_REFERENCE_BODY_REF
        and wire.get("schema_version") == "2.0"
    ):
        return ()
    return step_projection_artifact_refs(item.body.prepared.projection_prepared)


def b05_event_artifact_dependencies(item) -> tuple[ArtifactRef, ...]:
    """Complete artifact provenance from an accepted B05 event, not its wire index."""
    if type(item.body) is StepProjectionPreparedEventData:
        return step_projection_artifact_refs(item.body)
    if type(item.body) is StepPreparedEventData:
        return step_projection_artifact_refs(item.body.prepared.projection_prepared)
    return item.record.artifact_refs


class StepBudgetRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_deadline_unix_ms: int = Field(ge=0)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    active_plan_item_id: str = Field(min_length=1, max_length=192)
    projection_prepared_authority: StepProjectionAuthorityRef
    final_projection_ref: str = Field(min_length=1, max_length=192)
    final_projection_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    exact_serialized_bytes_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    exact_serialized_size_bytes: int = Field(ge=0)
    effective_input_limit_tokens: int = Field(ge=0)


def step_budget_request_from_projection_prepared(
    prepared: StepProjectionPreparedEventData,
    authority: StepProjectionAuthorityRef,
    *,
    b04_head_sequence: int,
    b04_head_transaction_sha256: str,
) -> StepBudgetRequest:
    record = prepared.prepared
    request = record.projection_request
    projection = record.projection
    if (
        authority.projection_prepared_ref != record.projection_prepared_ref
        or authority.record_sha256 != record.record_sha256
        or authority.authority_artifact != prepared.authority_artifact
    ):
        raise B05CorruptionError("Step projection authority reference conflicts")
    return StepBudgetRequest(
        execution_id=request.execution_id,
        generation=request.generation,
        b04_head_sequence=b04_head_sequence,
        b04_head_transaction_sha256=b04_head_transaction_sha256,
        session_id=request.session_id,
        lease_id=request.lease_id,
        lease_deadline_unix_ms=request.lease_deadline_unix_ms,
        plan_revision_id=request.plan_revision_id,
        plan_sha256=request.plan_sha256,
        active_plan_item_id=request.active_plan_item_id,
        projection_prepared_authority=authority,
        final_projection_ref=projection.immutable_serialized_prompt_ref,
        final_projection_sha256=canonical_sha256(projection),
        exact_serialized_bytes_sha256=projection.exact_serialized_bytes_sha256,
        exact_serialized_size_bytes=projection.exact_serialized_size_bytes,
        effective_input_limit_tokens=(
            record.effective_context.effective_input_limit_tokens
        ),
    )


class StepBudgetPredecessorFence(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    lease_deadline_unix_ms: int = Field(ge=0)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    active_plan_item_id: str = Field(min_length=1, max_length=192)


class StepReservationLimits(WorkbenchV2Contract):
    """Workbench-owned execution limits; provider telemetry is not authority."""

    schema_version: Literal["1.0"] = "1.0"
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

@dataclass(frozen=True, slots=True)
class _StepGrantCreation(_DigestCreation):
    request: StepBudgetRequest


class StepBudgetGrant(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    grant_id: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    request_predecessor: StepBudgetPredecessorFence
    projection_prepared_authority: StepProjectionAuthorityRef
    final_projection_ref: str = Field(min_length=1, max_length=192)
    final_projection_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    exact_serialized_bytes_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    exact_serialized_size_bytes: int = Field(ge=0)
    effective_input_limit_tokens: int = Field(ge=0)
    granted_input_tokens: int = Field(ge=0)
    decision: BudgetDecision
    reservation_id: str | None = Field(default=None, min_length=1, max_length=192)
    reservation_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    reservation_limits: StepReservationLimits | None = None

    governor_sequence: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    root_remaining_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    decision_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    grant_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_grant_digest(self, info: ValidationInfo) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"grant_sha256"})
        set_or_check_digest(
            self, info, "grant_sha256", canonical_sha256(unsigned),
            "budget grant digest does not match",
        )
        request_values = dict(
            execution_id=self.request_predecessor.execution_id,
            generation=self.request_predecessor.generation,
            b04_head_sequence=self.request_predecessor.b04_head_sequence,
            b04_head_transaction_sha256=(
                self.request_predecessor.b04_head_transaction_sha256
            ),
            session_id=self.request_predecessor.session_id,
            lease_id=self.request_predecessor.lease_id,
            lease_deadline_unix_ms=(self.request_predecessor.lease_deadline_unix_ms),
            plan_revision_id=self.request_predecessor.plan_revision_id,
            plan_sha256=self.request_predecessor.plan_sha256,
            active_plan_item_id=self.request_predecessor.active_plan_item_id,
            projection_prepared_authority=self.projection_prepared_authority,
            final_projection_ref=self.final_projection_ref,
            final_projection_sha256=self.final_projection_sha256,
            exact_serialized_bytes_sha256=self.exact_serialized_bytes_sha256,
            exact_serialized_size_bytes=self.exact_serialized_size_bytes,
            effective_input_limit_tokens=self.effective_input_limit_tokens,
        )
        context = info.context
        if isinstance(context, _StepGrantCreation) and context.target is self:
            request = context.request
            if any(getattr(request, name) != value for name, value in request_values.items()):
                raise ValueError("budget grant does not echo its exact predecessor request")
        else:
            request = StepBudgetRequest(**request_values)
        if canonical_sha256(request) != self.request_sha256:
            raise ValueError("budget grant does not echo its exact predecessor request")
        permits_execution = self.decision in {
            BudgetDecision.APPROVED,
            BudgetDecision.REDUCED,
        }
        has_reservation = (
            self.reservation_id is not None
            and self.reservation_sha256 is not None
            and self.reservation_limits is not None
        )
        if permits_execution != has_reservation:
            raise ValueError(
                "budget decision and exact reservation projection disagree"
            )
        if not permits_execution and self.granted_input_tokens != 0:
            raise ValueError("refused or fused budget grant cannot grant input tokens")
        if self.decision is BudgetDecision.APPROVED and (
            self.granted_input_tokens != self.effective_input_limit_tokens
        ):
            raise ValueError("approved budget grant must preserve the effective limit")
        if self.decision is BudgetDecision.REDUCED and not (
            0 <= self.granted_input_tokens < self.effective_input_limit_tokens
        ):
            raise ValueError("reduced budget grant must strictly reduce the limit")
        return self

    @classmethod
    def _from_request(cls, request: StepBudgetRequest, **values) -> Self:
        request = StepBudgetRequest.model_validate(request)
        target = cls.__new__(cls)
        return cls.__pydantic_validator__.validate_python(
            {**values, "grant_sha256": "0" * 64},
            self_instance=target,
            context=_StepGrantCreation(target, frozenset({"grant_sha256"}), request),
        )

    @property
    def allows_step_execution(self) -> bool:
        return self.decision in {BudgetDecision.APPROVED, BudgetDecision.REDUCED}


def step_budget_request_from_grant(grant: StepBudgetGrant) -> StepBudgetRequest:
    predecessor = grant.request_predecessor
    return StepBudgetRequest(
        execution_id=predecessor.execution_id,
        generation=predecessor.generation,
        b04_head_sequence=predecessor.b04_head_sequence,
        b04_head_transaction_sha256=predecessor.b04_head_transaction_sha256,
        session_id=predecessor.session_id,
        lease_id=predecessor.lease_id,
        lease_deadline_unix_ms=predecessor.lease_deadline_unix_ms,
        plan_revision_id=predecessor.plan_revision_id,
        plan_sha256=predecessor.plan_sha256,
        active_plan_item_id=predecessor.active_plan_item_id,
        projection_prepared_authority=grant.projection_prepared_authority,
        final_projection_ref=grant.final_projection_ref,
        final_projection_sha256=grant.final_projection_sha256,
        exact_serialized_bytes_sha256=grant.exact_serialized_bytes_sha256,
        exact_serialized_size_bytes=grant.exact_serialized_size_bytes,
        effective_input_limit_tokens=grant.effective_input_limit_tokens,
    )


class IncompleteStepGrantState(StrEnum):
    ACTIVE = "active"
    SETTLED = "settled"
    UNKNOWN_LIABILITY = "unknown_liability"


class IncompleteStepGrantSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    grant: StepBudgetGrant
    state: IncompleteStepGrantState
    route_settings_revision: int | None = Field(default=None, ge=1)
    route_admission_task_settings_sha256: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    settlement_ref: str | None = Field(default=None, min_length=1, max_length=192)
    settlement_sha256: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )

    @model_validator(mode="after")
    def validate_terminal_binding(self) -> Self:
        has_ref = self.settlement_ref is not None
        has_digest = self.settlement_sha256 is not None
        if has_ref != has_digest:
            raise ValueError("incomplete Step grant settlement binding is partial")
        if self.state is IncompleteStepGrantState.ACTIVE and has_ref:
            raise ValueError("active incomplete Step grant cannot carry a settlement")
        if self.state is IncompleteStepGrantState.SETTLED and not has_ref:
            raise ValueError("settled incomplete Step grant lacks its settlement")
        return self


class UnpreparedStepGrantSettlementRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    grant: StepBudgetGrant
    settlement_ref: str = Field(min_length=1, max_length=192)

    @model_validator(mode="after")
    def validate_grant(self) -> Self:
        predecessor = self.grant.request_predecessor
        if (
            predecessor.execution_id != self.execution_id
            or self.grant.reservation_id is None
            or self.grant.reservation_sha256 is None
            or self.generation < predecessor.generation
        ):
            raise ValueError("unprepared Step settlement targets a foreign grant")
        return self


class UnpreparedStepGrantSettlement(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    grant_id: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    settlement_ref: str = Field(min_length=1, max_length=192)
    settlement_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    disposition: Literal["cancelled_not_executed"] = "cancelled_not_executed"
    terminal_state: Literal["settled"] = "settled"
    cumulative_usage_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class BudgetPort(Protocol):
    """Future B06 exact-projection grant port."""

    def durable_step_grant(
        self,
        *,
        execution_id: str,
        generation: int,
        plan_revision_id: str,
        active_plan_item_id: str,
        projection_prepared_ref: str | None = None,
    ) -> StepBudgetGrant | None: ...

    def grant_step(self, request: StepBudgetRequest) -> StepBudgetGrant: ...

    def incomplete_step_grant(
        self,
        *,
        execution_id: str,
        generation: int,
        plan_revision_id: str,
        active_plan_item_id: str,
        projection_prepared_ref: str | None = None,
    ) -> IncompleteStepGrantSnapshot | None: ...

    def settle_unprepared_step_grant(
        self,
        request: UnpreparedStepGrantSettlementRequest,
    ) -> UnpreparedStepGrantSettlement: ...

    def verify_provider_dispatch_successor(
        self,
        *,
        prepared: "PreparedStepSnapshot",
        attempt_ref: str,
        prior_head_sequence: int,
        prior_head_transaction_sha256: str,
        successor_head_sequence: int,
        successor_head_transaction_sha256: str,
        session_id: str,
        lease_id: str,
        lease_owner_ref: str,
    ) -> bool: ...


class ChildExecutionPort(Protocol):
    """Future B08 child orchestration seam; B05 does not schedule children itself."""

    def assert_assignment_allowed(
        self, *, execution_id: str, plan_item_id: str, generation: int
    ) -> None: ...


class PreparedStepSnapshot(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    activation: TaskActivationSnapshot
    step: Step
    projection_prepared: StepProjectionPreparedEventData
    projection_prepared_authority: StepProjectionAuthorityRef
    route: FrozenRouteSnapshot
    projection_request: ContextProjectionRequest
    projection: FinalContextProjection
    effective_context: EffectiveContextLimitSnapshot
    budget_request: StepBudgetRequest
    budget_grant: StepBudgetGrant
    provider_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_snapshot_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_snapshot(self, info: ValidationInfo) -> Self:
        if self.step.step_id == "":
            raise ValueError("prepared Step identity is missing")
        if (
            self.step.owner.task_execution_id != self.activation.execution_id
            or self.step.plan_revision_id != self.activation.plan_revision_id
            or self.step.session_id != self.activation.session_id
            or self.step.generation != self.activation.generation
        ):
            raise ValueError("prepared Step conflicts with its activation snapshot")
        if (
            self.step.model_option_ref != self.route.model_option_ref
            or self.step.reasoning_option_ref != self.route.reasoning_option_ref
            or self.step.settings_revision != self.route.settings_revision
            or self.step.private_route_fingerprint
            != self.route.private_route_fingerprint
            or self.step.tool_catalog_sha256
            != self.route.capability.tool_catalog_sha256
            or self.step.capability_envelope_sha256
            != self.route.capability.capability_envelope_sha256
            or self.step.context_revision != self.projection.context_revision
            or self.step.compaction_revision != self.projection.compaction_revision
            or self.step.budget_grant_id != self.budget_grant.grant_id
            or self.budget_grant.settings_revision != self.route.settings_revision
        ):
            raise ValueError("prepared Step did not freeze route/context/grant facts")
        if (
            self.projection_request.step_id is not None
            and self.projection_request.step_id != self.step.step_id
        ):
            raise ValueError("prepared Step differs from its projected Step identity")
        authority_record = self.projection_prepared.prepared
        authority = self.projection_prepared_authority
        if (
            authority_record.route != self.route
            or authority_record.projection_request != self.projection_request
            or authority_record.projection != self.projection
            or authority_record.effective_context != self.effective_context
            or authority.projection_prepared_ref
            != authority_record.projection_prepared_ref
            or authority.record_sha256 != authority_record.record_sha256
            or authority.authority_artifact
            != self.projection_prepared.authority_artifact
            or self.budget_request.projection_prepared_authority != authority
            or self.budget_grant.projection_prepared_authority != authority
        ):
            raise ValueError("prepared Step lost its projection authority record")
        if (
            self.projection.request_sha256 != canonical_sha256(self.projection_request)
            or self.projection.execution_id != self.projection_request.execution_id
            or self.projection.generation != self.projection_request.generation
            or self.projection.b04_head_sequence
            != self.projection_request.b04_head_sequence
            or self.projection.b04_head_transaction_sha256
            != self.projection_request.b04_head_transaction_sha256
            or self.projection.plan_revision_id
            != self.projection_request.plan_revision_id
            or self.projection.plan_sha256 != self.projection_request.plan_sha256
            or self.projection_request.execution_id != self.activation.execution_id
            or self.projection_request.generation != self.activation.generation
            or self.projection_request.plan_revision_id
            != self.activation.plan_revision_id
            or self.projection_request.plan_sha256 != self.activation.plan_sha256
            or self.projection_request.active_plan_item_id
            != self.activation.active_plan_item_id
            or self.projection_request.admission_request_sha256
            != self.activation.admission_request_sha256
        ):
            raise ValueError("prepared Step projection request is not exactly fenced")
        predecessor = self.budget_grant.request_predecessor
        if (
            self.budget_request.execution_id != self.activation.execution_id
            or self.budget_request.generation != self.activation.generation
            or self.budget_request.session_id != self.activation.session_id
            or self.budget_request.lease_id != self.activation.lease_id
            or self.budget_request.plan_revision_id != self.activation.plan_revision_id
            or self.budget_request.plan_sha256 != self.activation.plan_sha256
            or self.budget_request.active_plan_item_id
            != self.activation.active_plan_item_id
            or self.budget_request.b04_head_sequence < projection_authority_source_sequence(authority)
            or self.activation.b04_head_sequence < self.budget_request.b04_head_sequence
            or predecessor.execution_id != self.budget_request.execution_id
            or predecessor.generation != self.budget_request.generation
            or predecessor.b04_head_sequence != self.budget_request.b04_head_sequence
            or predecessor.b04_head_transaction_sha256
            != self.budget_request.b04_head_transaction_sha256
            or predecessor.session_id != self.budget_request.session_id
            or predecessor.lease_id != self.budget_request.lease_id
            or predecessor.lease_deadline_unix_ms
            != self.budget_request.lease_deadline_unix_ms
            or predecessor.plan_revision_id != self.budget_request.plan_revision_id
            or predecessor.plan_sha256 != self.budget_request.plan_sha256
            or predecessor.active_plan_item_id
            != self.budget_request.active_plan_item_id
            or self.budget_request.final_projection_ref
            != self.projection.immutable_serialized_prompt_ref
            or self.budget_request.final_projection_sha256
            != canonical_sha256(self.projection)
            or self.budget_request.exact_serialized_bytes_sha256
            != self.projection.exact_serialized_bytes_sha256
            or self.budget_request.exact_serialized_size_bytes
            != self.projection.exact_serialized_size_bytes
            or self.budget_request.effective_input_limit_tokens
            != self.effective_context.effective_input_limit_tokens
            or self.budget_grant.final_projection_sha256
            != canonical_sha256(self.projection)
            or not self.budget_grant.allows_step_execution
        ):
            raise ValueError(
                "prepared Step budget grant authority is not exactly fenced"
            )
        if self.budget_grant.request_sha256 != canonical_sha256(self.budget_request):
            raise ValueError("prepared Step budget grant request is not exactly bound")
        provider_request_sha256 = canonical_sha256(
            {
                "projection_sha256": canonical_sha256(self.projection),
                "route_sha256": canonical_sha256(self.route),
                "grant_sha256": self.budget_grant.grant_sha256,
            }
        )
        set_or_check_digest(self, info, "provider_request_sha256", provider_request_sha256,
                            "prepared Step provider request digest is not exact")
        unsigned = self.model_dump(mode="json", exclude={"frozen_snapshot_sha256"})
        set_or_check_digest(self, info, "frozen_snapshot_sha256", canonical_sha256(unsigned),
                            "prepared Step snapshot digest does not match")
        return self


class StepPreparedEventData(WorkbenchV2Contract):
    prepared: PreparedStepSnapshot


class CompactPreparedStepSnapshot(WorkbenchV2Contract):
    """Persisted B05 projection authority without its four runtime mirrors."""

    activation: TaskActivationSnapshot
    step: Step
    projection_prepared: StepProjectionPreparedEventData
    projection_prepared_authority: StepProjectionAuthorityRef
    budget_request: StepBudgetRequest
    budget_grant: StepBudgetGrant
    provider_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_snapshot_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @classmethod
    def from_runtime(cls, snapshot: PreparedStepSnapshot) -> Self:
        return cls(
            activation=snapshot.activation,
            step=snapshot.step,
            projection_prepared=snapshot.projection_prepared,
            projection_prepared_authority=snapshot.projection_prepared_authority,
            budget_request=snapshot.budget_request,
            budget_grant=snapshot.budget_grant,
            provider_request_sha256=snapshot.provider_request_sha256,
            frozen_snapshot_sha256=snapshot.frozen_snapshot_sha256,
        )

    def hydrate(self) -> PreparedStepSnapshot:
        authority_record = self.projection_prepared.prepared
        return PreparedStepSnapshot(
            activation=self.activation,
            step=self.step,
            projection_prepared=self.projection_prepared,
            projection_prepared_authority=self.projection_prepared_authority,
            route=authority_record.route,
            projection_request=authority_record.projection_request,
            projection=authority_record.projection,
            effective_context=authority_record.effective_context,
            budget_request=self.budget_request,
            budget_grant=self.budget_grant,
            provider_request_sha256=self.provider_request_sha256,
            frozen_snapshot_sha256=self.frozen_snapshot_sha256,
        )


class CompactStepPreparedEventData(WorkbenchV2Contract):
    """Versioned B05 body used only for newly persisted StepPrepared facts."""

    schema_version: Literal["1.0"] = "1.0"
    body_ref: Literal[STEP_PREPARED_COMPACT_BODY_REF] = (
        STEP_PREPARED_COMPACT_BODY_REF
    )
    prepared: CompactPreparedStepSnapshot

    @classmethod
    def from_runtime(cls, body: StepPreparedEventData) -> Self:
        return cls(
            schema_version="1.0",
            body_ref=STEP_PREPARED_COMPACT_BODY_REF,
            prepared=CompactPreparedStepSnapshot.from_runtime(body.prepared),
        )

    def hydrate(self) -> StepPreparedEventData:
        return StepPreparedEventData(prepared=self.prepared.hydrate())


class ReferencedPreparedStepSnapshot(WorkbenchV2Contract):
    """Persisted Step snapshot referencing its earlier projection authority."""

    activation: TaskActivationSnapshot
    step: Step
    projection_prepared_authority: StepProjectionAuthorityRef
    budget_request: StepBudgetRequest
    budget_grant: StepBudgetGrant
    provider_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_snapshot_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @classmethod
    def from_runtime(cls, snapshot: PreparedStepSnapshot) -> Self:
        return cls(
            activation=snapshot.activation,
            step=snapshot.step,
            projection_prepared_authority=snapshot.projection_prepared_authority,
            budget_request=snapshot.budget_request,
            budget_grant=snapshot.budget_grant,
            provider_request_sha256=snapshot.provider_request_sha256,
            frozen_snapshot_sha256=snapshot.frozen_snapshot_sha256,
        )

    def hydrate(
        self, context: B05EventBodyDecodeContext,
        *, reference_version: str = "1.0", artifact_ref_ids: tuple[str, ...] | None = None,
    ) -> StepPreparedEventData:
        authority = self.projection_prepared_authority
        candidates = (
            context.preparation_phase_predecessors()
            if isinstance(authority, StepPreparationPhaseAuthorityRef)
            else context.prior_events_at_sequence(authority.committed_b04_sequence)
        )
        if not candidates:
            raise ValueError("StepPrepared projection predecessor is missing")
        matching = tuple(
            item
            for item in candidates
            if item.record.event_type == STEP_PROJECTION_PREPARED_EVENT
        )
        if not matching:
            raise ValueError("StepPrepared projection predecessor has a foreign type")
        if len(matching) != 1:
            raise ValueError("StepPrepared projection predecessor is ambiguous")
        predecessor = matching[0]
        projection_prepared = predecessor.body
        if type(projection_prepared) is not StepProjectionPreparedEventData:
            raise ValueError("StepPrepared projection predecessor body is invalid")
        prepared_record = projection_prepared.prepared
        expected_artifact_refs = step_projection_artifact_refs(projection_prepared)
        if (
            not projection_authority_matches_item(authority, predecessor)
            or predecessor.envelope.event_type
            != STEP_PROJECTION_PREPARED_EVENT
            or prepared_record.projection_prepared_ref
            != authority.projection_prepared_ref
            or prepared_record.record_sha256 != authority.record_sha256
            or projection_prepared.authority_artifact
            != authority.authority_artifact
            or predecessor.record.artifact_refs != step_prepared_event_artifact_refs(predecessor)
            or context.record.artifact_refs != (
                () if reference_version == "2.0" else expected_artifact_refs
            )
            or (reference_version == "2.0" and artifact_ref_ids != tuple(
                ref.artifact_ref for ref in expected_artifact_refs
            ))
        ):
            raise ValueError("StepPrepared projection predecessor authority conflicts")
        if isinstance(authority, StepPreparationPhaseAuthorityRef):
            intents = tuple(
                item for item in candidates
                if isinstance(item.body, StepProjectionIntentEventData)
            )
            if len(intents) != 1 or canonical_sha256(intents[0].body) != authority.intent_sha256:
                raise ValueError("StepPrepared phase intent authority conflicts")
        snapshot = PreparedStepSnapshot(
            activation=self.activation,
            step=self.step,
            projection_prepared=projection_prepared,
            projection_prepared_authority=authority,
            route=prepared_record.route,
            projection_request=prepared_record.projection_request,
            projection=prepared_record.projection,
            effective_context=prepared_record.effective_context,
            budget_request=self.budget_request,
            budget_grant=self.budget_grant,
            provider_request_sha256=self.provider_request_sha256,
            frozen_snapshot_sha256=self.frozen_snapshot_sha256,
        )
        return StepPreparedEventData(prepared=snapshot)


class ReferencedStepPreparedEventData(WorkbenchV2Contract):
    """Reference-only body used for newly persisted StepPrepared facts."""

    schema_version: Literal["1.0", "2.0"] = "2.0"
    body_ref: Literal[STEP_PREPARED_REFERENCE_BODY_REF] = (
        STEP_PREPARED_REFERENCE_BODY_REF
    )
    prepared: ReferencedPreparedStepSnapshot
    artifact_ref_ids: tuple[str, ...] | None = Field(default=None, max_length=512)

    @model_validator(mode="after")
    def validate_reference_version(self) -> Self:
        if (self.schema_version == "2.0") != (self.artifact_ref_ids is not None):
            raise ValueError("StepPrepared artifact index differs from its wire version")
        return self

    @classmethod
    def from_runtime(cls, body: StepPreparedEventData) -> Self:
        return cls(
            schema_version="2.0",
            body_ref=STEP_PREPARED_REFERENCE_BODY_REF,
            prepared=ReferencedPreparedStepSnapshot.from_runtime(body.prepared),
            artifact_ref_ids=tuple(
                ref.artifact_ref
                for ref in step_projection_artifact_refs(body.prepared.projection_prepared)
            ),
        )


def _encode_step_prepared_body(
    body: WorkbenchV2Contract,
) -> WorkbenchV2Contract:
    if type(body) is not StepPreparedEventData:
        raise TypeError("StepPrepared body codec received another runtime type")
    return ReferencedStepPreparedEventData.from_runtime(body)


def _decode_step_prepared_body(
    encoded: bytes,
    context: B05EventBodyDecodeContext,
) -> WorkbenchV2Contract:
    try:
        payload = json.loads(encoded)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ValueError("StepPrepared B05 body is not JSON") from exc
    if not isinstance(payload, dict):
        raise ValueError("StepPrepared B05 body is not an object")
    if payload.get("body_ref") == STEP_PREPARED_REFERENCE_BODY_REF:
        reference = ReferencedStepPreparedEventData.model_validate_json(encoded)
        return reference.prepared.hydrate(
            context, reference_version=reference.schema_version,
            artifact_ref_ids=reference.artifact_ref_ids,
        )
    if payload.get("body_ref") == STEP_PREPARED_COMPACT_BODY_REF:
        return CompactStepPreparedEventData.model_validate_json(encoded).hydrate()
    # Historical full bodies stay byte-for-byte ledger-compatible.
    return StepPreparedEventData.model_validate_json(encoded)


STEP_PREPARED_BODY_CODEC = B05EventBodyCodec(
    runtime_type=StepPreparedEventData,
    wire_type=ReferencedStepPreparedEventData,
    encode_body=_encode_step_prepared_body,
    decode_body=_decode_step_prepared_body,
    wire_schema_ref="workbench:v2:b05-step-prepared-reference:2.0",
)


class CursorKind(StrEnum):
    PROVIDER_INTENT = "provider_intent"
    PROVIDER_COMPLETED = "provider_completed"
    PROVIDER_OUTCOME_UNKNOWN = "provider_outcome_unknown"
    TOOL_INTENT = "tool_intent"
    TOOL_COMPLETED = "tool_completed"
    TOOL_OUTCOME_UNKNOWN = "tool_outcome_unknown"
    RECOVERY_CLAIM = "recovery_claim"


class StepExecutionCursor(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    step_id: str = Field(min_length=1, max_length=192)
    cursor_revision: int = Field(ge=1)
    kind: CursorKind
    attempt_id: str = Field(min_length=1, max_length=192)
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_step_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    receipt_ref: str | None = Field(default=None, min_length=1, max_length=192)
    result_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    effect_start_receipt_sha256: str | None = Field(
        default=None, pattern=r"^[0-9a-f]{64}$"
    )
    effect_start_sink_claim_ref: str | None = Field(
        default=None, min_length=1, max_length=192
    )
    outcome_known: bool
    recovery_session_id: str | None = Field(default=None, min_length=1, max_length=192)
    recovery_generation: int | None = Field(default=None, ge=1)
    tool_terminal_binding: ToolTerminalCursorBinding | None = None

    @model_validator(mode="after")
    def validate_cursor(self) -> Self:
        result_kinds = {
            CursorKind.PROVIDER_COMPLETED,
            CursorKind.PROVIDER_OUTCOME_UNKNOWN,
            CursorKind.TOOL_COMPLETED,
            CursorKind.TOOL_OUTCOME_UNKNOWN,
        }
        if self.kind in result_kinds:
            if self.receipt_ref is None:
                raise ValueError("provider/tool terminal cursor requires a receipt")
            if (
                self.effect_start_receipt_sha256 is None
                or self.effect_start_sink_claim_ref is None
            ):
                raise ValueError(
                    "provider/tool terminal cursor requires a protected effect-start receipt"
                )
            if self.kind in {
                CursorKind.PROVIDER_COMPLETED,
                CursorKind.TOOL_COMPLETED,
            }:
                if not self.outcome_known or self.result_sha256 is None:
                    raise ValueError("known terminal cursor requires a result digest")
            elif self.outcome_known or (
                self.result_sha256 is not None and self.tool_terminal_binding is None
            ):
                raise ValueError(
                    "unknown outcome cursor cannot invent an untyped result"
                )
        elif (
            self.outcome_known
            or self.receipt_ref is not None
            or self.result_sha256 is not None
            or self.effect_start_receipt_sha256 is not None
            or self.effect_start_sink_claim_ref is not None
        ):
            raise ValueError(
                "intent/recovery cursor cannot claim a result or effect receipt"
            )
        if self.kind is CursorKind.RECOVERY_CLAIM:
            if self.recovery_session_id is None or self.recovery_generation is None:
                raise ValueError("recovery cursor requires current recovery ownership")
        elif (
            self.recovery_session_id is not None or self.recovery_generation is not None
        ):
            raise ValueError("only a recovery cursor carries recovery ownership")
        if self.tool_terminal_binding is not None:
            binding = self.tool_terminal_binding
            if (
                self.kind
                not in {
                    CursorKind.TOOL_COMPLETED,
                    CursorKind.TOOL_OUTCOME_UNKNOWN,
                }
                or binding.attempt_ref != self.attempt_id
                or binding.call_result_pair_sha256 != self.result_sha256
                or binding.b04_effect_receipt_ref != self.receipt_ref
                or binding.b04_effect_receipt_sha256 != self.effect_start_receipt_sha256
                or (
                    self.kind is CursorKind.TOOL_COMPLETED
                    and not binding.result.outcome_known
                )
                or (
                    self.kind is CursorKind.TOOL_OUTCOME_UNKNOWN
                    and (
                        binding.settlement is None
                        or binding.settlement.terminal_state != "unknown_liability"
                        or binding.result.outcome_known
                    )
                )
            ):
                raise ValueError("typed tool cursor binding is inconsistent")
        elif self.kind in {
            CursorKind.TOOL_COMPLETED,
            CursorKind.TOOL_OUTCOME_UNKNOWN,
        }:
            # Legacy B09 adapters remain decodable, but production composition
            # requires the typed binding and is reported dormant without it.
            pass
        return self


class StepCursorEventData(WorkbenchV2Contract):
    cursor: StepExecutionCursor


class ProviderReconcileState(StrEnum):
    NOT_STARTED = "not_started"
    COMPLETED = "completed"
    OUTCOME_UNKNOWN = "outcome_unknown"


class ProviderExecutionResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    attempt_id: str
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    state: Literal["completed", "outcome_unknown"]
    receipt_ref: str
    result_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_result(self) -> Self:
        if (self.state == "completed") != (self.result_sha256 is not None):
            raise ValueError("provider result known/unknown facts conflict")
        return self


class ProviderReconcileResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    state: ProviderReconcileState
    result: ProviderExecutionResult | None = None

    @model_validator(mode="after")
    def validate_state(self) -> Self:
        if self.state is ProviderReconcileState.NOT_STARTED:
            if self.result is not None:
                raise ValueError(
                    "not-started provider reconcile cannot contain a result"
                )
        elif self.result is None or self.result.state != self.state.value:
            raise ValueError("provider reconcile state conflicts with its result")
        return self


class ProviderAtomicExecutor(Protocol):
    """Read-only reconciliation side of the provider Attempt owner."""

    def reconcile(
        self, *, prepared: PreparedStepSnapshot, attempt_id: str
    ) -> ProviderReconcileResult: ...

    def dispatch_claimed(
        self,
        *,
        prepared: PreparedStepSnapshot,
        attempt_id: str,
        claim: EffectStartReceipt,
    ) -> ProviderExecutionResult: ...


class DispatchRevocationPort(Protocol):
    def assert_provider_dispatch_allowed(
        self, *, execution_id: str, provider_ref: str, credential_generation: int
    ) -> None: ...

    def assert_tool_dispatch_allowed(
        self, *, execution_id: str, tool_ref: str
    ) -> None: ...


class ToolInvocationRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    step_id: str
    tool_ref: str
    arguments: dict[str, JsonValue]


class ToolReservationRefusalCursorBinding(WorkbenchV2Contract):
    attempt_ref: str = Field(min_length=1, max_length=192)
    refusal_ref: str = Field(min_length=1, max_length=192)
    reason_code: Literal[
        "budget_mode_closed",
        "insufficient_soft_capacity",
        "root_capacity_unknown",
        "insufficient_root_capacity",
    ]
    retryable: bool
    reservation_request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    task_envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    descriptor_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    budget_policy_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    management_registry_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    profile_ref: str = Field(min_length=1, max_length=192)
    attempt_profile_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    b06_failure_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    refusal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")


class ToolTerminalSettledAccounting(WorkbenchV2Contract):
    kind: Literal["settled"] = "settled"
    measurement_binding: UsageMeasurementBinding
    measurement_verification: UsageMeasurementBindingVerification
    settlement: ToolBudgetSettlementBinding

    @model_validator(mode="after")
    def validate_accounting(self) -> Self:
        if (
            not self.measurement_verification.matches(self.measurement_binding)
            or self.settlement.measurement_verification
            != self.measurement_verification
            or self.settlement.reservation_id
            != self.measurement_binding.reservation_id
        ):
            raise ValueError("tool terminal settlement accounting conflicts")
        return self


class ToolTerminalReservationRefusedAccounting(WorkbenchV2Contract):
    kind: Literal["reservation_refused"] = "reservation_refused"
    refusal: ToolReservationRefusalCursorBinding


ToolTerminalAccounting = Annotated[
    ToolTerminalSettledAccounting | ToolTerminalReservationRefusedAccounting,
    Field(discriminator="kind"),
]


class ToolTerminalCursorBinding(WorkbenchV2Contract):
    """B05-A3 terminal evidence; settlement facts are controller-owned."""

    schema_version: Literal["1.0"] = "1.0"
    attempt_ref: str = Field(min_length=1, max_length=192)
    result: ToolResultEnvelope
    result_envelope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    projected_result_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    canonical_artifact: ArtifactRef
    model_projection_artifact: ArtifactRef
    ledger_projection_artifact: ArtifactRef
    ui_projection_artifact: ArtifactRef
    b04_effect_receipt_ref: str = Field(min_length=1, max_length=192)
    b04_effect_receipt_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    accounting: ToolTerminalAccounting
    call_result_pair_ref: str = Field(min_length=1, max_length=192)
    call_result_pair_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    binding_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @property
    def measurement_binding(self) -> UsageMeasurementBinding | None:
        if isinstance(self.accounting, ToolTerminalSettledAccounting):
            return self.accounting.measurement_binding
        return None

    @property
    def measurement_verification(
        self,
    ) -> UsageMeasurementBindingVerification | None:
        if isinstance(self.accounting, ToolTerminalSettledAccounting):
            return self.accounting.measurement_verification
        return None

    @property
    def settlement(self) -> ToolBudgetSettlementBinding | None:
        if isinstance(self.accounting, ToolTerminalSettledAccounting):
            return self.accounting.settlement
        return None

    @property
    def reservation_refusal(self) -> ToolReservationRefusalCursorBinding | None:
        if isinstance(
            self.accounting,
            ToolTerminalReservationRefusedAccounting,
        ):
            return self.accounting.refusal
        return None

    @model_validator(mode="after")
    def validate_binding(self) -> Self:
        if (
            self.result.tool_attempt_id != self.attempt_ref
            or canonical_sha256(self.result) != self.result_envelope_sha256
            or self.canonical_artifact not in self.result.artifacts
        ):
            raise ValueError("tool terminal evidence lineage is inconsistent")
        if isinstance(self.accounting, ToolTerminalSettledAccounting):
            if (
                self.accounting.measurement_binding.attempt_ref
                != self.attempt_ref
                or self.accounting.measurement_binding.result_sha256
                != self.projected_result_sha256
                or (
                    self.result.attempt_state is ToolAttemptState.OUTCOME_UNKNOWN
                    and self.accounting.settlement.terminal_state
                    != "unknown_liability"
                )
            ):
                raise ValueError("tool terminal settlement lineage is inconsistent")
        elif (
            self.accounting.refusal.attempt_ref != self.attempt_ref
            or self.result.attempt_state is not ToolAttemptState.REJECTED
            or self.result.executed is not False
            or self.result.effect is not False
        ):
            raise ValueError("tool terminal refusal lineage is inconsistent")
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        if canonical_sha256(unsigned) != self.binding_sha256:
            raise ValueError("tool terminal cursor binding digest does not match")
        return self


class ToolExecutionResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    attempt_id: str
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    state: Literal["completed", "outcome_unknown"]
    receipt_ref: str
    result_sha256: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    terminal_binding: ToolTerminalCursorBinding | None = None

    @model_validator(mode="after")
    def validate_result(self) -> Self:
        if self.terminal_binding is None:
            if (self.state == "completed") != (self.result_sha256 is not None):
                raise ValueError("tool result known/unknown facts conflict")
        else:
            binding = self.terminal_binding
            completed = binding.result.outcome_known
            if (
                binding.attempt_ref != self.attempt_id
                or binding.b04_effect_receipt_ref != self.receipt_ref
                or self.result_sha256 != binding.call_result_pair_sha256
                or (self.state == "completed") != completed
            ):
                raise ValueError("typed tool execution result binding conflicts")
        return self


class ToolReconcileResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    state: ProviderReconcileState
    result: ToolExecutionResult | None = None

    @model_validator(mode="after")
    def validate_state(self) -> Self:
        if self.state is ProviderReconcileState.NOT_STARTED:
            if self.result is not None:
                raise ValueError("not-started tool reconcile cannot contain a result")
        elif self.result is None or self.result.state != self.state.value:
            raise ValueError("tool reconcile state conflicts with its result")
        return self


class ToolExecutionPort(Protocol):
    """Read-only B09 reconciliation seam."""

    def reconcile(self, *, attempt_id: str) -> ToolReconcileResult: ...

    def dispatch_claimed(
        self,
        *,
        request: ToolInvocationRequest,
        attempt_id: str,
        claim: EffectStartReceipt,
    ) -> ToolExecutionResult: ...


class StepClosedEventData(WorkbenchV2Contract):
    step: Step
    active_plan_item_id: str
    evidence_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    unresolved_item_refs: tuple[str, ...] = Field(default=(), max_length=512)
    provider_receipt_ref: str = Field(min_length=1, max_length=192)
    tool_receipt_refs: tuple[str, ...] = Field(default=(), max_length=512)
    closure_verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    new_plan_revision_id: str = Field(min_length=1, max_length=192)

    @model_validator(mode="after")
    def validate_closed(self) -> Self:
        if self.step.state is not StepState.CLOSED:
            raise ValueError("Step closed event requires a closed B01 Step")
        return self


class StepClosureVerification(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    verifier_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    frozen_step_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    outcome: StepOutcome
    provider_receipt_ref: str = Field(min_length=1, max_length=192)
    tool_receipt_refs: tuple[str, ...] = Field(default=(), max_length=512)
    verified_evidence_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    verified_unresolved_item_refs: tuple[str, ...] = Field(default=(), max_length=512)
    verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_verification(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("Step closure verification digest does not match")
        return self


class StepOutcomeEvidenceVerifier(Protocol):
    def verify_closure(
        self,
        *,
        prepared: PreparedStepSnapshot,
        provider_cursor: StepExecutionCursor,
        tool_cursors: tuple[StepExecutionCursor, ...],
        outcome: StepOutcome,
        proposal: ProgressProposal,
    ) -> StepClosureVerification: ...


class StepProgressPolicyDecision(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    policy_ref: str = Field(min_length=1, max_length=192)
    plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    proposal_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    verification_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    outcome: StepOutcome
    controller_item_state: Literal["active", "ready", "completed", "blocked", "abandoned"]
    failure_class: ProposalFailureClass
    normalized_next_actions: tuple[str, ...] = Field(default=(), max_length=256)
    normalized_stop_conditions: tuple[str, ...] = Field(default=(), max_length=128)
    normalized_requested_tranche: BudgetVector
    approved_child_allocations: tuple[ChildAllocationProposal, ...] = Field(
        default=(), max_length=64
    )
    progress_assessment_ref: str = Field(min_length=1, max_length=192)
    progress_assessment_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    decision_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_decision(self) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"decision_sha256"})
        if canonical_sha256(unsigned) != self.decision_sha256:
            raise ValueError("Step progress policy decision digest does not match")
        return self


class StepProgressPolicyPort(Protocol):
    def decide_progress(
        self,
        *,
        plan: PlanRevision,
        prepared: PreparedStepSnapshot,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        verification: StepClosureVerification,
    ) -> StepProgressPolicyDecision: ...


class StepBudgetSettlementBinding(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    authority_ref: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    reservation_id: str = Field(min_length=1, max_length=192)
    reservation_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    progress_assessment_ref: str = Field(min_length=1, max_length=192)
    progress_assessment_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    settlement_ref: str = Field(min_length=1, max_length=192)
    settlement_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    binding_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_binding_digest(self, info: ValidationInfo) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"binding_sha256"})
        set_or_check_digest(
            self, info, "binding_sha256", canonical_sha256(unsigned),
            "Step budget settlement binding digest does not match",
        )
        return self


class ContinuationBudgetRequest(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    predecessor_plan_revision_id: str = Field(min_length=1, max_length=192)
    predecessor_plan_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    predecessor_plan_revision: int = Field(ge=1)
    settlement: StepBudgetSettlementBinding
    continuation: ContinuationProposal

    @model_validator(mode="after")
    def validate_exact_request(self) -> Self:
        if (
            self.continuation.task_execution_id != self.execution_id
            or self.continuation.generation != self.generation
            or self.continuation.plan_revision_id != self.predecessor_plan_revision_id
            or self.settlement.execution_id != self.execution_id
            or self.settlement.step_id != self.step_id
            or self.settlement.plan_item_id != self.plan_item_id
        ):
            raise ValueError("continuation request facts do not share one exact Step")
        return self


class ProgressBudgetDecision(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    authority_ref: str = Field(min_length=1, max_length=192)
    request: ContinuationBudgetRequest
    request_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    continuation_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    decision: BudgetDecision | Literal["retained"]
    continuation_authorized: bool
    step_closure_authorized: bool
    closure_step_id: str | None = Field(default=None, min_length=1, max_length=192)
    progress_assessment_ref: str = Field(min_length=1, max_length=192)
    progress_assessment_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    decision_ref: str = Field(min_length=1, max_length=192)
    settlement_ref: str = Field(min_length=1, max_length=192)
    settlement_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    granted_tranche_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    closure_tranche_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    governor_sequence: int = Field(ge=1)
    settings_revision: int = Field(ge=1)
    root_remaining_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    decision_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    response_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_decision(self, info: ValidationInfo) -> Self:
        unsigned = self.model_dump(mode="json", exclude={"response_sha256"})
        set_or_check_digest(
            self, info, "response_sha256", canonical_sha256(unsigned),
            "progress budget response digest does not match",
        )
        if (
            canonical_sha256(self.request) != self.request_sha256
            or canonical_sha256(self.request.continuation) != self.continuation_sha256
            or self.progress_assessment_ref
            != self.request.settlement.progress_assessment_ref
            or self.progress_assessment_sha256
            != self.request.settlement.progress_assessment_sha256
            or self.settlement_ref != self.request.settlement.settlement_ref
            or self.settlement_sha256 != self.request.settlement.settlement_sha256
        ):
            raise ValueError("progress budget decision does not echo its exact request")
        expected_continuation = self.decision in {
            BudgetDecision.APPROVED,
            BudgetDecision.REDUCED,
            "retained",
        }
        if self.continuation_authorized != expected_continuation:
            raise ValueError("continuation authorization conflicts with decision enum")
        if self.decision == "retained" and (
            not self.request.continuation.requested_tranche.is_zero()
            or not self.step_closure_authorized
            or self.closure_step_id != self.request.step_id
        ):
            raise ValueError("retained continuation requires its exact zero-request Step")
        if self.step_closure_authorized != (self.closure_step_id is not None):
            raise ValueError("Step closure authorization lacks an exact Step")
        return self


class ProgressBudgetPort(Protocol):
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
    ) -> object: ...

    def bind_step_settlement(
        self,
        *,
        execution_id: str,
        step_id: str,
        plan_item_id: str,
        reservation_id: str,
        progress_assessment_ref: str,
        progress_assessment_sha256: str,
    ) -> StepBudgetSettlementBinding: ...

    def review_continuation(
        self, request: ContinuationBudgetRequest
    ) -> ProgressBudgetDecision: ...

    def durable_continuation_decision(
        self, execution_id: str, proposal_id: str
    ) -> ProgressBudgetDecision | None: ...


class StepCloseResult(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    step: Step
    progress: ProgressCommittedEventData
    plan: PlanRevision

    @model_validator(mode="after")
    def validate_result(self) -> Self:
        if (
            self.step.state is not StepState.CLOSED
            or self.progress.step_id != self.step.step_id
            or self.progress.new_plan_revision_id != self.plan.plan_revision_id
        ):
            raise ValueError("Step close result is internally inconsistent")
        return self


def _replayed_close_plan(
    state: B05FoldState,
    closed: StepClosedEventData,
    progress: ProgressCommittedEventData,
    committed: WorkbenchV2Contract | None,
) -> PlanRevision:
    if isinstance(committed, PlanCommittedEventData):
        plan = committed.plan
    else:
        matches = tuple(
            item.body.plan
            for item in state.decoded_events
            if isinstance(item.body, PlanCommittedEventData)
            and item.body.plan.plan_revision_id == progress.new_plan_revision_id
        )
        if (
            committed is not None
            or len(matches) != 1
            or progress.predecessor_plan_revision_id != progress.new_plan_revision_id
            or progress.controller_item_state != "active"
        ):
            raise B05CorruptionError("Step close replay lacks its exact durable plan")
        plan = matches[0]
        if (
            not is_autonomous_loop_plan(plan)
            or plan.items[0].state is not PlanItemState.ACTIVE
            or plan.items[0].item_id != progress.plan_item_id
            or plan.revision != progress.predecessor_plan_revision
            or canonical_sha256(plan) != progress.predecessor_plan_sha256
        ):
            raise B05CorruptionError("Step close replay changed its retained plan")
    if (
        closed.new_plan_revision_id != plan.plan_revision_id
        or progress.new_plan_revision_id != plan.plan_revision_id
    ):
        raise B05CorruptionError("Step close replay plan identity conflicts")
    return plan


def _stable_ref(prefix: str, *parts: object) -> str:
    return f"{prefix}-{canonical_sha256([str(item) for item in parts])[:48]}"


def _owner(task: TaskExecution) -> AgentExecutionOwner:
    return AgentExecutionOwner(
        task_execution_id=task.execution_id,
        identity=task.main_agent_identity,
    )


def _prepared_events(state: B05FoldState) -> tuple[PreparedStepSnapshot, ...]:
    return tuple(
        item.body.prepared
        for item in state.decoded_events
        if isinstance(item.body, StepPreparedEventData)
    )


def projection_intent_items(
    state: B05FoldState,
    *,
    execution_id: str,
    generation: int,
    plan_revision_id: str,
    active_plan_item_id: str,
    step_id: str | None = None,
):
    """Find one pending preparation, or exact historical Step lineage."""

    materialized = {item.step.step_id for item in _prepared_events(state)}
    return tuple(
        item
        for item in state.decoded_events
        if isinstance(item.body, StepProjectionIntentEventData)
        and item.body.execution_id == execution_id
        and item.body.generation == generation
        and item.body.plan_revision_id == plan_revision_id
        and item.body.active_plan_item_id == active_plan_item_id
        and (
            item.body.step_id == step_id
            if step_id is not None
            else item.body.step_id not in materialized
        )
    )


def context_projection_request_from_intent(
    intent: StepProjectionIntentEventData,
    *,
    committed_b04_sequence: int,
    committed_b04_transaction_sha256: str,
) -> ContextProjectionRequest:
    route = intent.route
    return ContextProjectionRequest(
        execution_id=intent.execution_id,
        generation=intent.generation,
        b04_head_sequence=committed_b04_sequence,
        b04_head_transaction_sha256=committed_b04_transaction_sha256,
        session_id=intent.session_id,
        lease_id=intent.lease_id,
        lease_deadline_unix_ms=intent.lease_deadline_unix_ms,
        plan_revision_id=intent.plan_revision_id,
        plan_revision=intent.plan_revision,
        plan_sha256=intent.plan_sha256,
        active_plan_item_id=intent.active_plan_item_id,
        admission_request_sha256=intent.admission_request_sha256,
        goal_sha256=intent.goal_sha256,
        acceptance_contract_sha256=intent.acceptance_contract_sha256,
        capability_envelope_sha256=route.capability.capability_envelope_sha256,
        tool_catalog_sha256=route.capability.tool_catalog_sha256,
        provider_ref=route.provider_ref,
        model_option_ref=route.model_option_ref,
        reasoning_option_ref=route.reasoning_option_ref,
        step_id=intent.step_id,
        tool_disclosure_intent=intent.tool_disclosure_intent,
        tool_authority=intent.tool_authority,
        child_allocation_guidance=intent.child_allocation_guidance,
    )


def _projection_prepared_items(
    state: B05FoldState,
    *,
    execution_id: str,
    generation: int,
    plan_revision_id: str,
    active_plan_item_id: str,
):
    """Only an unmaterialized projection can authorize the next Step."""

    materialized = {
        item.projection_prepared_authority for item in _prepared_events(state)
    }
    return tuple(
        item
        for item in state.decoded_events
        if isinstance(item.body, StepProjectionPreparedEventData)
        and item.body.prepared.projection_request.execution_id == execution_id
        and item.body.prepared.projection_request.generation == generation
        and item.body.prepared.projection_request.plan_revision_id == plan_revision_id
        and item.body.prepared.projection_request.active_plan_item_id
        == active_plan_item_id
        and not any(projection_authority_matches_item(authority, item) for authority in materialized)
    )


def _projection_authority_from_item(item) -> StepProjectionPreparedAuthorityRef:
    body = item.body
    if not isinstance(body, StepProjectionPreparedEventData):
        raise B05CorruptionError("B05 event is not StepProjectionPrepared")
    return StepProjectionPreparedAuthorityRef(
        projection_prepared_ref=body.prepared.projection_prepared_ref,
        record_sha256=body.prepared.record_sha256,
        authority_artifact=body.authority_artifact,
        committed_b04_sequence=item.record.transaction_sequence,
        committed_b04_transaction_sha256=item.record.transaction_sha256,
        event_sha256=item.envelope.event_sha256,
    )


def _unmaterialized_projection_items(state: B05FoldState):
    materialized = {
        item.projection_prepared_authority for item in _prepared_events(state)
    }
    return tuple(
        item
        for item in state.decoded_events
        if isinstance(item.body, StepProjectionPreparedEventData)
        and not any(projection_authority_matches_item(authority, item) for authority in materialized)
    )


def _closed_step_ids(state: B05FoldState) -> frozenset[str]:
    return frozenset(
        item.body.step.step_id
        for item in state.decoded_events
        if isinstance(item.body, StepClosedEventData)
    )


def open_prepared_steps(state: B05FoldState) -> tuple[PreparedStepSnapshot, ...]:
    closed = _closed_step_ids(state)
    return tuple(
        item for item in _prepared_events(state) if item.step.step_id not in closed
    )


def _require_open_prepared(state: B05FoldState, prepared: PreparedStepSnapshot) -> None:
    matches = tuple(
        item
        for item in open_prepared_steps(state)
        if item.step.step_id == prepared.step.step_id
    )
    if len(matches) != 1 or matches[0] != prepared:
        raise B05ConflictError("caller Step snapshot is not the durable open Step")


def latest_cursor(
    state: B05FoldState, *, step_id: str, attempt_id: str | None = None
) -> StepExecutionCursor | None:
    cursors = [
        item.body.cursor
        for item in state.decoded_events
        if isinstance(item.body, StepCursorEventData)
        and item.body.cursor.step_id == step_id
        and (attempt_id is None or item.body.cursor.attempt_id == attempt_id)
    ]
    return cursors[-1] if cursors else None


class StepEffectIntentVerifier:
    """Prove a provider/tool start from the immutable same-head B04 context."""

    def __init__(
        self,
        *,
        codec: B05EventCodec,
        kind: Literal["provider", "tool"],
        reader: B05DomainReader | None = None,
    ) -> None:
        self._codec = codec
        self._kind = kind
        self._reader = reader

    @property
    def domain_event_types(self) -> tuple[str, ...]:
        """The B04 registration must expose the complete B05 digest chain."""

        return self._codec.event_types

    def __call__(
        self,
        request: ProviderEffectStartRequest | ToolEffectStartRequest,
        context: EffectStartVerificationContext,
    ) -> bool:
        try:
            view = context.lifecycle_view
            if (
                request.kind != self._kind
                or request.task_execution_id != context.domain_events.execution_id
                or request.task_execution_id != view.execution_id
                or request.expected_head_sequence != context.head_sequence
                or request.expected_head_transaction_sha256
                != context.head_transaction_sha256
                or request.expected_generation != context.generation
                or view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            ):
                return False
            reader = self._reader
            if (
                reader is not None
                and _effect_start_callback_allows_warm_reader(reader, context)
            ):
                state = self._codec.fold_read_stream(
                    reader,
                    context.domain_events,
                )
            else:
                b05_events = tuple(
                    item
                    for item in context.domain_events.events
                    if item.event_type.startswith("b05.")
                )
                state = self._codec.fold(
                    DomainEventView(
                        execution_id=context.domain_events.execution_id,
                        head_sequence=context.domain_events.head_sequence,
                        head_transaction_sha256=(
                            context.domain_events.head_transaction_sha256
                        ),
                        generation=context.domain_events.generation,
                        events=b05_events,
                    )
                )
            opened = open_prepared_steps(state)
            if len(opened) != 1:
                return False
            prepared = opened[0]
            if (
                request.subject_ref != prepared.step.step_id
                or view.task_execution.current_plan_revision_id
                != prepared.activation.plan_revision_id
                or request.artifact_refs != prepared.projection.artifact_refs
            ):
                return False
            expected_cursor_kind = (
                CursorKind.PROVIDER_INTENT
                if self._kind == "provider"
                else CursorKind.TOOL_INTENT
            )
            intents = tuple(
                item.body.cursor
                for item in state.decoded_events
                if isinstance(item.body, StepCursorEventData)
                and item.body.cursor.step_id == prepared.step.step_id
                and item.body.cursor.attempt_id == request.idempotency_key
                and item.body.cursor.kind is expected_cursor_kind
            )
            if len(intents) != 1:
                return False
            intent = intents[0]
            if (
                request.intent_ref != intent.attempt_id
                or request.intent_sha256 != canonical_sha256(intent)
                or intent.frozen_step_sha256 != prepared.frozen_snapshot_sha256
            ):
                return False
            terminal_kinds = {
                CursorKind.PROVIDER_COMPLETED,
                CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                CursorKind.TOOL_COMPLETED,
                CursorKind.TOOL_OUTCOME_UNKNOWN,
            }
            if any(
                item.body.cursor.attempt_id == intent.attempt_id
                and item.body.cursor.kind in terminal_kinds
                for item in state.decoded_events
                if isinstance(item.body, StepCursorEventData)
            ):
                return False
            session = view.current_session
            if session is None:
                return False
            if context.generation == prepared.activation.generation:
                return (
                    session.session_id == prepared.activation.session_id
                    and session.lease_id == prepared.activation.lease_id
                )
            recovery_claims = tuple(
                item.body.cursor
                for item in state.decoded_events
                if isinstance(item.body, StepCursorEventData)
                and item.body.cursor.step_id == prepared.step.step_id
                and item.body.cursor.kind is CursorKind.RECOVERY_CLAIM
            )
            return bool(
                recovery_claims
                and recovery_claims[-1].recovery_session_id == session.session_id
                and recovery_claims[-1].recovery_generation == context.generation
            )
        except (TypeError, ValueError, B05ConflictError, B05CorruptionError):
            return False


class ProviderEffectIntentVerifier(StepEffectIntentVerifier):
    def __init__(
        self,
        *,
        codec: B05EventCodec,
        reader: B05DomainReader | None = None,
    ) -> None:
        super().__init__(codec=codec, kind="provider", reader=reader)


class ToolEffectIntentVerifier(StepEffectIntentVerifier):
    def __init__(
        self,
        *,
        codec: B05EventCodec,
        reader: B05DomainReader | None = None,
    ) -> None:
        super().__init__(codec=codec, kind="tool", reader=reader)
        self._child_intent_reader = None

    def bind_child_intent_reader(self, reader: object) -> None:
        if self._child_intent_reader is not None or not callable(
            getattr(reader, "verify_child_tool_effect_start", None)
        ):
            raise B05ConflictError("Child tool intent authority is invalid or already bound")
        self._child_intent_reader = reader

    def rollback_child_intent_reader(self, reader: object) -> None:
        if self._child_intent_reader is not reader:
            raise B05ConflictError("Child tool intent authority changed before rollback")
        self._child_intent_reader = None

    def __call__(self, request, context) -> bool:
        if super().__call__(request, context):
            return True
        reader = self._child_intent_reader
        return bool(
            reader is not None
            and reader.verify_child_tool_effect_start(request, context)
        )


def _completed_support_tool_fact(
    *,
    goal_coverage_item_ids: tuple[str, ...],
    active_plan_item_id: str,
    outcome: StepOutcome,
    failure_class: ProposalFailureClass,
    tool_receipt_refs: tuple[str, ...],
) -> bool:
    return (
        outcome is StepOutcome.COMPLETED
        and failure_class is ProposalFailureClass.NONE
        and bool(tool_receipt_refs)
        and active_plan_item_id not in goal_coverage_item_ids
    )


class StepController:
    def __init__(
        self,
        *,
        admission: AdmissionSnapshotPort | None,
        domain_reader: B05DomainReader | None,
        writer: B05FencedWriter | None,
        codec: B05EventCodec | None,
        route_port: RouteCapabilityPort | None,
        context_port: ContextArtifactPort | None,
        budget_port: BudgetPort | None,
        provider_executor: ProviderAtomicExecutor | None,
        tool_port: ToolExecutionPort | None,
        effect_start_authority: EffectStartFencePort | None,
        revocation_port: DispatchRevocationPort | None,
        closure_verifier: StepOutcomeEvidenceVerifier | None,
        progress_policy: StepProgressPolicyPort | None,
        progress_budget: ProgressBudgetPort | None,
        cross_domain_gate: CrossDomainObligationGate | None = None,
        authority_ref: str = B05_AUTHORITY_REF,
    ) -> None:
        self._admission = admission
        self._reader = domain_reader
        self._writer = writer
        self._codec = codec
        self._route = route_port
        self._context = context_port
        self._budget = budget_port
        self._provider = provider_executor
        self._tools = tool_port
        self._effect_start = effect_start_authority
        self._revocation = revocation_port
        self._closure_verifier = closure_verifier
        self._progress_policy = progress_policy
        self._progress_budget = progress_budget
        self._cross_domain_gate = cross_domain_gate
        self._authority_ref = authority_ref

    def _core(self) -> tuple[B05DomainReader, B05FencedWriter, B05EventCodec]:
        if self._reader is None or self._writer is None or self._codec is None:
            raise B05DormantError("B05 Step domain adapters are not composed")
        return self._reader, self._writer, self._codec

    def _assert_cross_domain_clear(self, execution_id: str, *, operation: str) -> None:
        if self._cross_domain_gate is None:
            raise B05DormantError("B05 cross-domain obligation gate is not composed")
        self._cross_domain_gate.assert_clear(execution_id, operation=operation)

    def _after_readonly_wait(
        self, view: LifecycleView, fence: LeaseFence
    ) -> tuple[LifecycleView, LeaseFence]:
        reader, _writer, _codec = self._core()
        _main_session_checkpoint(view.execution_id)
        current = reader.read_lifecycle_view(view.execution_id)
        if current.head_transaction_sha256 == view.head_transaction_sha256:
            return current, fence
        if not _verify_lease_renewal_suffix(
            reader,
            execution_id=view.execution_id,
            predecessor_sequence=view.head_sequence,
            predecessor_sha256=view.head_transaction_sha256,
            successor=current,
        ):
            raise B05ConflictError("readonly Step preparation changed business authority")
        refreshed = _fence(current)
        if not _same_lease_identity(fence, refreshed):
            raise B05ConflictError("readonly Step preparation lost its lease identity")
        return current, refreshed

    def _current_effect_view(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        occurred_at_unix_ms: int,
    ) -> LifecycleView:
        reader, _writer, codec = self._core()
        view = reader.read_lifecycle_view(prepared.activation.execution_id)
        state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(state, prepared)
        session = view.current_session
        recovered = view.generation != prepared.activation.generation
        recovery_claims = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.RECOVERY_CLAIM
        )
        recovery_authorized = bool(
            recovered
            and recovery_claims
            and recovery_claims[-1].recovery_session_id == lease_fence.session_id
            and recovery_claims[-1].recovery_generation == lease_fence.generation
        )
        if (
            view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or view.generation != lease_fence.generation
            or view.task_execution.current_plan_revision_id
            != prepared.activation.plan_revision_id
            or lease_fence.task_execution_id != view.execution_id
            or lease_fence.ledger_sequence != view.head_sequence
            or lease_fence.lease_owner_ref != lease_owner_ref
            or occurred_at_unix_ms >= lease_fence.lease_deadline_unix_ms
            or session is None
            or session.session_id != lease_fence.session_id
            or session.lease_id != lease_fence.lease_id
            or session.lease_owner_ref != lease_owner_ref
            or session.lease_generation != lease_fence.generation
            or session.lease_deadline_unix_ms != lease_fence.lease_deadline_unix_ms
            or (
                not recovered
                and (
                    lease_fence.session_id != prepared.activation.session_id
                    or lease_fence.lease_id != prepared.activation.lease_id
                )
            )
            or (recovered and not recovery_authorized)
        ):
            raise B05ConflictError("effect dispatch lacks current B04 lease authority")
        return view

    @staticmethod
    def _effect_lease_fence(lease_fence: LeaseFence) -> EffectLeaseFence:
        return EffectLeaseFence.model_validate(lease_fence.model_dump(mode="json"))

    @staticmethod
    def _existing_effect_receipt(
        view: LifecycleView,
        *,
        authority_ref: str,
        kind: Literal["provider", "tool"],
        attempt_id: str,
    ) -> EffectStartReceipt | None:
        collisions = tuple(
            receipt
            for receipt in view.effect_start_receipts
            if receipt.idempotency_key == attempt_id
        )
        if not collisions:
            return None
        if len(collisions) != 1:
            raise B05CorruptionError("effect Attempt has multiple protected receipts")
        receipt = collisions[0]
        if (
            receipt.authority_ref != authority_ref
            or receipt.kind != kind
            or receipt.task_execution_id != view.execution_id
        ):
            raise B05CorruptionError("effect Attempt is bound to a foreign B04 receipt")
        return receipt

    @staticmethod
    def _open_effect_start_request(
        view: LifecycleView,
        *,
        authority_ref: str,
        kind: Literal["provider", "tool"],
        attempt_id: str,
        step_id: str,
        intent_sha256: str,
    ) -> ProviderEffectStartRequest | ToolEffectStartRequest | None:
        matches = tuple(
            item
            for item in view.open_effect_start_authorizations
            if item.authority_ref == authority_ref
            and item.kind == kind
            and item.idempotency_key == attempt_id
        )
        if not matches:
            return None
        if len(matches) != 1:
            raise B05CorruptionError("effect Attempt has multiple open authorizations")
        request = matches[0].request
        expected_type = (
            ProviderEffectStartRequest if kind == "provider" else ToolEffectStartRequest
        )
        if (
            not isinstance(request, expected_type)
            or request.task_execution_id != view.execution_id
            or request.subject_ref != step_id
            or request.intent_ref != attempt_id
            or request.intent_sha256 != intent_sha256
        ):
            raise B05CorruptionError(
                "open effect authorization conflicts with the durable Attempt"
            )
        return request

    def _validate_and_refresh_effect_receipt(
        self,
        *,
        request: ProviderEffectStartRequest | ToolEffectStartRequest,
        receipt: EffectStartReceipt,
        lease_fence: LeaseFence,
        expected_kind: Literal["provider", "tool"],
    ) -> LeaseFence:
        reader, _writer, _codec = self._core()
        refreshed = reader.read_lifecycle_view(request.task_execution_id)
        if (
            receipt.authority_ref != request.authority_ref
            or receipt.kind != expected_kind
            or receipt.task_execution_id != request.task_execution_id
            or receipt.idempotency_key != request.idempotency_key
            or receipt.request_sha256 != canonical_sha256(request)
            or receipt.authorized_generation != request.expected_generation
            or receipt.authorized_sequence != request.expected_head_sequence + 1
            or receipt.committed_sequence <= receipt.authorized_sequence
            or receipt.resulting_generation > refreshed.generation
            or receipt.committed_sequence > refreshed.head_sequence
            or not any(item == receipt for item in refreshed.effect_start_receipts)
        ):
            raise B05CorruptionError(f"{expected_kind} effect-start receipt is foreign")
        session = refreshed.current_session
        if (
            refreshed.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or session is None
            or session.session_id != lease_fence.session_id
            or session.lease_id != lease_fence.lease_id
            or session.lease_generation != lease_fence.generation
        ):
            raise B05ConflictError(
                "effect start committed but current session must recover its result"
            )
        return lease_fence.model_copy(
            update={
                "ledger_sequence": refreshed.head_sequence,
            }
        )

    def _refresh_tool_terminal_fence(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
        result: ToolExecutionResult,
        receipt: EffectStartReceipt,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        occurred_at_unix_ms: int,
    ) -> LeaseFence:
        reader, _writer, codec = self._core()
        successor = reader.read_lifecycle_view(prepared.activation.execution_id)
        if successor.head_sequence == lease_fence.ledger_sequence:
            return lease_fence
        if result.terminal_binding is None:
            raise B05ConflictError(
                "tool dispatch advanced B04 without typed terminal evidence"
            )
        deadline = lease_fence.lease_deadline_unix_ms
        session = successor.current_session
        if session is not None and session.lease_deadline_unix_ms != deadline:
            owner = _current_main_session_owner()
            if (
                owner is None
                or not _same_lease_identity(owner.fence, lease_fence)
                or owner.fence.lease_deadline_unix_ms != session.lease_deadline_unix_ms
            ):
                raise B05ConflictError("tool terminal lost its owner's renewed fence")
            deadline = owner.fence.lease_deadline_unix_ms
        refreshed = lease_fence.model_copy(
            update={
                "ledger_sequence": successor.head_sequence,
                "lease_deadline_unix_ms": deadline,
            }
        )
        current = self._current_effect_view(
            prepared=prepared,
            cursor=cursor,
            lease_fence=refreshed,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )
        durable_receipt = self._existing_effect_receipt(
            current,
            authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
            kind="tool",
            attempt_id=cursor.attempt_id,
        )
        state = codec.read_fold(reader, prepared.activation.execution_id)
        if durable_receipt != receipt or latest_cursor(
            state, step_id=prepared.step.step_id
        ) != cursor:
            raise B05ConflictError(
                "tool terminal evidence lost its exact open-Step predecessor"
            )
        return refreshed

    def _start_provider_if_needed(
        self,
        *,
        prepared: PreparedStepSnapshot,
        cursor: StepExecutionCursor,
        view: LifecycleView,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
    ) -> tuple[EffectStartReceipt, LeaseFence]:
        assert self._effect_start is not None
        receipt = self._existing_effect_receipt(
            view,
            authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
            kind="provider",
            attempt_id=cursor.attempt_id,
        )
        if receipt is not None:
            return receipt, lease_fence
        intent_sha256 = canonical_sha256(cursor)
        request = self._open_effect_start_request(
            view,
            authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
            kind="provider",
            attempt_id=cursor.attempt_id,
            step_id=prepared.step.step_id,
            intent_sha256=intent_sha256,
        )
        if request is None:
            request = ProviderEffectStartRequest(
                authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
                task_execution_id=view.execution_id,
                command_id=_stable_ref(
                    "provider-effect-start", view.execution_id, cursor.attempt_id
                ),
                idempotency_key=cursor.attempt_id,
                expected_head_sequence=view.head_sequence,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                expected_generation=view.generation,
                subject_ref=prepared.step.step_id,
                intent_ref=cursor.attempt_id,
                intent_sha256=intent_sha256,
                start_deadline_unix_ms=lease_fence.lease_deadline_unix_ms,
                lease_fence=self._effect_lease_fence(lease_fence),
                lease_owner_ref=lease_owner_ref,
                artifact_refs=prepared.projection.artifact_refs,
            )
        receipt = self._effect_start.start_if_current(request)
        return receipt, self._validate_and_refresh_effect_receipt(
            request=request,
            receipt=receipt,
            lease_fence=lease_fence,
            expected_kind="provider",
        )

    def _start_tool_if_needed(
        self,
        *,
        prepared: PreparedStepSnapshot,
        request: ToolInvocationRequest,
        cursor: StepExecutionCursor,
        view: LifecycleView,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
    ) -> tuple[EffectStartReceipt, LeaseFence]:
        assert self._effect_start is not None
        receipt = self._existing_effect_receipt(
            view,
            authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
            kind="tool",
            attempt_id=cursor.attempt_id,
        )
        if receipt is not None:
            return receipt, lease_fence
        intent_sha256 = canonical_sha256(cursor)
        effect_request = self._open_effect_start_request(
            view,
            authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
            kind="tool",
            attempt_id=cursor.attempt_id,
            step_id=prepared.step.step_id,
            intent_sha256=intent_sha256,
        )
        if effect_request is None:
            effect_request = ToolEffectStartRequest(
                authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
                task_execution_id=view.execution_id,
                command_id=_stable_ref(
                    "tool-effect-start", view.execution_id, cursor.attempt_id
                ),
                idempotency_key=cursor.attempt_id,
                expected_head_sequence=view.head_sequence,
                expected_head_transaction_sha256=view.head_transaction_sha256,
                expected_generation=view.generation,
                subject_ref=prepared.step.step_id,
                intent_ref=cursor.attempt_id,
                intent_sha256=intent_sha256,
                start_deadline_unix_ms=lease_fence.lease_deadline_unix_ms,
                lease_fence=self._effect_lease_fence(lease_fence),
                lease_owner_ref=lease_owner_ref,
                artifact_refs=prepared.projection.artifact_refs,
            )
        receipt = self._effect_start.start_if_current(effect_request)
        return receipt, self._validate_and_refresh_effect_receipt(
            request=effect_request,
            receipt=receipt,
            lease_fence=lease_fence,
            expected_kind="tool",
        )

    def _write_body(
        self,
        *,
        execution_id: str,
        event_type: str,
        body: WorkbenchV2Contract,
        semantic_digest: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
        state: B05FoldState,
        view: LifecycleView,
        artifact_refs: tuple[ArtifactRef, ...] = (),
    ) -> None:
        reader, writer, codec = self._core()
        del reader
        fact = codec.make_fact(
            event_type=event_type,
            body=body,
            command_id=command_id,
            command_payload_sha256=semantic_digest,
            basis=basis_from_view(view, lease_fence),
            previous_state=state,
            artifact_refs=artifact_refs,
        )
        writer.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation=event_type,
                task_phase=TaskPhase.EXECUTING,
                facts=(fact,),
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )

    def recover_incomplete_step_grant(
        self,
        execution_id: str,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        occurred_at_unix_ms: int,
    ) -> PreparedStepSnapshot | UnpreparedStepGrantSettlement | None:
        """Resolve a grant committed before its matching StepPrepared fact."""

        reader, _writer, codec = self._core()
        if self._admission is None or self._budget is None:
            raise B05DormantError("admission and B06 recovery adapters are required")
        state = codec.read_fold(reader, execution_id)
        if open_prepared_steps(state):
            return None
        view = reader.read_lifecycle_view(execution_id)
        session = view.current_session
        if (
            view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
            or lease_fence.task_execution_id != execution_id
            or lease_fence.generation != view.generation
            or lease_fence.ledger_sequence != view.head_sequence
            or lease_fence.lease_owner_ref != lease_owner_ref
            or session is None
            or session.session_id != lease_fence.session_id
            or session.lease_id != lease_fence.lease_id
            or session.lease_owner_ref != lease_owner_ref
        ):
            raise B05ConflictError(
                "incomplete Step grant recovery lacks the current lease fence"
            )
        incomplete: list[
            tuple[
                object, StepProjectionPreparedAuthorityRef, IncompleteStepGrantSnapshot
            ]
        ] = []
        for item in _unmaterialized_projection_items(state):
            body = item.body
            assert isinstance(body, StepProjectionPreparedEventData)
            request = body.prepared.projection_request
            status = self._budget.incomplete_step_grant(
                execution_id=execution_id,
                generation=request.generation,
                plan_revision_id=request.plan_revision_id,
                active_plan_item_id=request.active_plan_item_id,
                projection_prepared_ref=body.prepared.projection_prepared_ref,
            )
            if status is None or status.state is IncompleteStepGrantState.SETTLED:
                continue
            if status.state is IncompleteStepGrantState.UNKNOWN_LIABILITY:
                raise B05CorruptionError(
                    "unprepared Step grant retained unknown liability"
                )
            incomplete.append((item, _projection_authority_from_item(item), status))
        if not incomplete:
            return None
        if len(incomplete) != 1:
            raise B05CorruptionError(
                "TaskExecution has multiple active unprepared Step grants"
            )
        item, authority, status = incomplete[0]
        body = item.body
        assert isinstance(body, StepProjectionPreparedEventData)
        record = body.prepared
        request = record.projection_request
        grant = status.grant
        expected_budget_request = step_budget_request_from_grant(grant)
        if (
            expected_budget_request.projection_prepared_authority != authority
            or expected_budget_request
            != step_budget_request_from_projection_prepared(
                body,
                authority,
                b04_head_sequence=expected_budget_request.b04_head_sequence,
                b04_head_transaction_sha256=(
                    expected_budget_request.b04_head_transaction_sha256
                ),
            )
        ):
            raise B05CorruptionError(
                "unprepared Step grant conflicts with projection authority"
            )
        plan = latest_plan_revision(state)
        active_item = next(
            (
                plan_item
                for plan_item in plan.items
                if plan_item.item_id == request.active_plan_item_id
            ),
            None,
        )
        admission = self._admission.read_admission_snapshot(execution_id)
        if admission is None:
            raise B05DormantError("frozen admission snapshot is unavailable")
        can_materialize = bool(
            view.generation >= request.generation
            and status.route_settings_revision is not None
            and status.route_settings_revision == record.route.settings_revision
            and record.route.settings_revision == grant.settings_revision
            and view.task_execution.current_plan_revision_id == request.plan_revision_id
            and plan.plan_revision_id == request.plan_revision_id
            and canonical_sha256(plan) == request.plan_sha256
            and plan.generation_fence == request.generation
            and active_item is not None
            and active_item.state is PlanItemState.ACTIVE
            and admission.request_sha256 == request.admission_request_sha256
        )
        if not can_materialize:
            settlement_ref = _stable_ref(
                "b06-unprepared-step-settlement",
                execution_id,
                grant.grant_id,
            )
            return self._budget.settle_unprepared_step_grant(
                UnpreparedStepGrantSettlementRequest(
                    execution_id=execution_id,
                    generation=view.generation,
                    b04_head_sequence=view.head_sequence,
                    b04_head_transaction_sha256=(view.head_transaction_sha256),
                    session_id=session.session_id,
                    lease_id=session.lease_id,
                    grant=grant,
                    settlement_ref=settlement_ref,
                )
            )

        self._assert_cross_domain_clear(
            execution_id,
            operation="recover_incomplete_step_grant",
        )
        step_index = len(_prepared_events(state)) + 1
        activation = TaskActivationSnapshot(
            execution_id=execution_id,
            plan_revision_id=request.plan_revision_id,
            plan_sha256=request.plan_sha256,
            plan_revision=request.plan_revision,
            active_plan_item_id=request.active_plan_item_id,
            main_agent_owner_sha256=canonical_sha256(
                view.task_execution.main_agent_identity.as_ref()
            ),
            session_id=request.session_id,
            lease_id=request.lease_id,
            generation=request.generation,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            admission_request_sha256=request.admission_request_sha256,
        )
        step = Step(
            schema_version="2.0",
            step_id=(
                request.step_id
                or _stable_ref(
                    "step",
                    execution_id,
                    request.generation,
                    step_index,
                    record.projection_prepared_ref,
                )
            ),
            owner=_owner(view.task_execution),
            session_id=request.session_id,
            generation=request.generation,
            sequence=step_index,
            state=StepState.PREPARED,
            phase=TaskPhase.EXECUTING,
            plan_revision_id=request.plan_revision_id,
            model_option_ref=record.route.model_option_ref,
            settings_revision=record.route.settings_revision,
            private_route_fingerprint=record.route.private_route_fingerprint,
            reasoning_option_ref=record.route.reasoning_option_ref,
            context_revision=record.projection.context_revision,
            compaction_revision=record.projection.compaction_revision,
            tool_catalog_sha256=record.route.capability.tool_catalog_sha256,
            capability_envelope_sha256=(
                record.route.capability.capability_envelope_sha256
            ),
            budget_grant_id=grant.grant_id,
            unresolved_item_refs=(),
            created_at_unix_ms=occurred_at_unix_ms,
        )
        provider_request_sha256 = canonical_sha256(
            {
                "projection_sha256": canonical_sha256(record.projection),
                "route_sha256": canonical_sha256(record.route),
                "grant_sha256": grant.grant_sha256,
            }
        )
        values = {
            "schema_version": "1.0",
            "activation": activation.model_dump(mode="json"),
            "step": step.model_dump(mode="json"),
            "projection_prepared": body.model_dump(mode="json"),
            "projection_prepared_authority": authority.model_dump(mode="json"),
            "route": record.route.model_dump(mode="json"),
            "projection_request": request.model_dump(mode="json"),
            "projection": record.projection.model_dump(mode="json"),
            "effective_context": record.effective_context.model_dump(mode="json"),
            "budget_request": expected_budget_request.model_dump(mode="json"),
            "budget_grant": grant.model_dump(mode="json"),
            "provider_request_sha256": provider_request_sha256,
        }
        prepared = PreparedStepSnapshot(
            activation=activation,
            step=step,
            projection_prepared=body,
            projection_prepared_authority=authority,
            route=record.route,
            projection_request=request,
            projection=record.projection,
            effective_context=record.effective_context,
            budget_request=expected_budget_request,
            budget_grant=grant,
            provider_request_sha256=provider_request_sha256,
            frozen_snapshot_sha256=canonical_sha256(values),
        )
        command_id = _stable_ref(
            "recover-step-prepared-command",
            execution_id,
            record.projection_prepared_ref,
        )
        semantic_digest = canonical_sha256(
            {
                "operation": "recover_incomplete_step_grant",
                "projection_prepared_ref": record.projection_prepared_ref,
                "grant_id": grant.grant_id,
            }
        )
        try:
            self._write_body(
                execution_id=execution_id,
                event_type=STEP_PREPARED_EVENT,
                body=StepPreparedEventData(prepared=prepared),
                semantic_digest=semantic_digest,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                occurred_at_unix_ms=occurred_at_unix_ms,
                state=state,
                view=view,
                artifact_refs=(),
            )
        except Exception:
            recovered_state = codec.read_fold(reader, execution_id)
            matching = tuple(
                item
                for item in open_prepared_steps(recovered_state)
                if item.projection_prepared_authority == authority
            )
            if len(matching) != 1 or matching[0] != prepared:
                raise
            return matching[0]
        return prepared

    def prepare_step(
        self,
        execution_id: str,
        *,
        plan_item_ref: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
        tool_disclosure_intent: StepToolDisclosureIntent = (
            StepToolDisclosureIntent.GENERIC
        ),
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None = None,
    ) -> PreparedStepSnapshot:
        reader, _writer, _codec = self._core()
        task_store = getattr(reader, "task_store", None)
        read_scope = getattr(task_store, "read_scope", None)
        if read_scope is None:
            return self._prepare_step(
                execution_id,
                plan_item_ref=plan_item_ref,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                occurred_at_unix_ms=occurred_at_unix_ms,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )
        with read_scope(execution_id):
            return self._prepare_step(
                execution_id,
                plan_item_ref=plan_item_ref,
                lease_fence=lease_fence,
                lease_owner_ref=lease_owner_ref,
                command_id=command_id,
                occurred_at_unix_ms=occurred_at_unix_ms,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )

    def _prepare_step(
        self,
        execution_id: str,
        *,
        plan_item_ref: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
        tool_disclosure_intent: StepToolDisclosureIntent,
        child_allocation_guidance: ModelSafeChildAllocationGuidance | None,
    ) -> PreparedStepSnapshot:
        reader, _writer, codec = self._core()
        if (
            self._admission is None
            or self._route is None
            or self._context is None
            or self._budget is None
        ):
            raise B05DormantError(
                "Admission/B06/B07 route, context, and budget adapters are required"
            )
        if type(tool_disclosure_intent) is not StepToolDisclosureIntent:
            raise B05ProposalError(
                "Step tool disclosure intent must be controller-typed"
            )
        semantic_digest = canonical_sha256(
            {
                "operation": "prepare_step",
                "execution_id": execution_id,
                "plan_item_ref": plan_item_ref,
                "tool_disclosure_intent": tool_disclosure_intent.value,
                "child_allocation_guidance": (
                    None
                    if child_allocation_guidance is None
                    else child_allocation_guidance.model_dump(mode="json")
                ),
            }
        )
        state = codec.read_fold(reader, execution_id)
        if self._authority_ref == B05_AUTHORITY_REF:
            command_items = tuple(item for item in state.decoded_events if item.envelope.command_id == command_id)
            if command_items and not any(isinstance(item.body, StepPreparedEventData) for item in command_items):
                if any(item.envelope.command_payload_sha256 != semantic_digest for item in command_items):
                    raise B05ConflictError("B05 preparation command is bound to another payload")
                if tuple(item.record.event_type for item in command_items) != (
                    STEP_PROJECTION_INTENT_EVENT, STEP_PROJECTION_PREPARED_EVENT,
                ):
                    raise B05CorruptionError("B05 preparation refusal has invalid input evidence")
                intent, projection = (item.body for item in command_items)
                grant = self._budget.durable_step_grant(
                    execution_id=execution_id, generation=intent.generation,
                    plan_revision_id=intent.plan_revision_id,
                    active_plan_item_id=intent.active_plan_item_id,
                    projection_prepared_ref=projection.prepared.projection_prepared_ref,
                )
                if grant is None or grant.allows_step_execution:
                    raise B05CorruptionError("B05 preparation refusal lost its budget decision")
                raise B05StepBudgetRefused("the durable preparation decision refused execution")
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic_digest,
            event_type=STEP_PREPARED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, StepPreparedEventData)
            return replay.prepared
        self._assert_cross_domain_clear(execution_id, operation="prepare_step")
        if open_prepared_steps(state):
            raise B05ConflictError("TaskExecution already has an open Step")
        plan_revision = latest_plan_revision(state)
        admission = self._admission.read_admission_snapshot(execution_id)
        if admission is None:
            raise B05DormantError("frozen admission snapshot is unavailable")
        before = reader.read_lifecycle_view(execution_id)
        task = before.task_execution
        if (
            task.lifecycle_state is not TaskLifecycleState.ACTIVE
            or task.current_plan_revision_id != plan_revision.plan_revision_id
            or plan_revision.generation_fence != task.generation
            or admission.execution_id != execution_id
            or admission.request.goal != task.goal
            or admission.request.acceptance_contract != task.acceptance_contract
            or plan_revision.goal_sha256 != canonical_sha256(admission.request.goal)
            or plan_revision.acceptance_contract_sha256
            != canonical_sha256(admission.request.acceptance_contract)
        ):
            raise B05ConflictError(
                "Step preparation admission/plan/task fence is stale"
            )
        prospective_step_index = len(_prepared_events(state)) + 1
        prospective_step_id = _stable_ref(
            "step",
            execution_id,
            task.generation,
            prospective_step_index,
            semantic_digest,
        )
        active_item = next(
            (item for item in plan_revision.items if item.item_id == plan_item_ref),
            None,
        )
        if active_item is None or active_item.state is not PlanItemState.ACTIVE:
            raise B05ProposalError("Step preparation requires an active PlanItem")

        current_session = before.current_session
        if (
            current_session is None
            or current_session.session_id != lease_fence.session_id
            or current_session.lease_id != lease_fence.lease_id
            or current_session.lease_owner_ref != lease_owner_ref
            or before.generation != lease_fence.generation
            or lease_fence.task_execution_id != execution_id
            or lease_fence.ledger_sequence != before.head_sequence
        ):
            raise B05ConflictError("Step preparation session/lease fence is stale")
        if self._authority_ref == B05_AUTHORITY_REF:
            from .step_preparation_phase import prepare_step_phase

            return prepare_step_phase(
                self, execution_id=execution_id, plan_item_ref=plan_item_ref,
                step_id=prospective_step_id, semantic_digest=semantic_digest,
                command_id=command_id, lease_owner_ref=lease_owner_ref,
                occurred_at_unix_ms=occurred_at_unix_ms,
                tool_disclosure_intent=tool_disclosure_intent,
                child_allocation_guidance=child_allocation_guidance,
            )
        projection_items = _projection_prepared_items(
            state,
            execution_id=execution_id,
            generation=task.generation,
            plan_revision_id=plan_revision.plan_revision_id,
            active_plan_item_id=plan_item_ref,
        )
        if len(projection_items) > 1:
            raise B05CorruptionError(
                "logical Step has multiple projection authority records"
            )
        if projection_items:
            projection_item = projection_items[0]
            verify_projection = getattr(
                self._context, "verify_step_projection_prepared", None
            )
            if callable(verify_projection):
                if not verify_projection(projection_item.body):
                    raise B05ConflictError(
                        "durable Step projection could not be verified before grant"
                    )
                before, lease_fence = self._after_readonly_wait(before, lease_fence)
                state = codec.read_fold(reader, execution_id)
        else:
            prepare_intent = getattr(
                self._context,
                "prepare_step_projection_intent",
                None,
            )
            composition_ready = getattr(
                self._context,
                "production_composition_ready",
                None,
            )
            intent_items = projection_intent_items(
                state,
                execution_id=execution_id,
                generation=task.generation,
                plan_revision_id=plan_revision.plan_revision_id,
                active_plan_item_id=plan_item_ref,
            )
            if len(intent_items) > 1:
                raise B05CorruptionError(
                    "logical Step has multiple projection intent records"
                )
            if (
                callable(prepare_intent)
                and callable(composition_ready)
                and composition_ready(reader=reader)
            ):
                if intent_items:
                    intent_item = intent_items[0]
                    if (
                        intent_item.body.step_id != prospective_step_id
                        or intent_item.body.tool_disclosure_intent
                        is not tool_disclosure_intent
                        or intent_item.body.child_allocation_guidance
                        != child_allocation_guidance
                    ):
                        raise B05ConflictError(
                            "logical Step already has another controller disclosure intent"
                        )
                else:
                    intent_kwargs = {
                        "active_plan_item_id": plan_item_ref,
                        "step_id": prospective_step_id,
                    }
                    if tool_disclosure_intent is not StepToolDisclosureIntent.GENERIC:
                        intent_kwargs["tool_disclosure_intent"] = (
                            tool_disclosure_intent
                        )
                    if child_allocation_guidance is not None:
                        intent_kwargs["child_allocation_guidance"] = (
                            child_allocation_guidance
                        )
                    intent = prepare_intent(execution_id, **intent_kwargs)
                    before, lease_fence = self._after_readonly_wait(before, lease_fence)
                    state = codec.read_fold(reader, execution_id)
                    if not isinstance(intent, StepProjectionIntentEventData):
                        raise B05DormantError(
                            "B07 context authority did not return a typed intent"
                        )
                    if (
                        intent.execution_id != execution_id
                        or intent.generation != task.generation
                        or not _verify_lease_renewal_suffix(
                            reader,
                            execution_id=execution_id,
                            predecessor_sequence=intent.source_b04_head_sequence,
                            predecessor_sha256=intent.source_b04_head_transaction_sha256,
                            successor=before,
                        )
                        or intent.session_id != lease_fence.session_id
                        or intent.lease_id != lease_fence.lease_id
                        or intent.lease_deadline_unix_ms
                        > lease_fence.lease_deadline_unix_ms
                        or intent.admission_request_sha256
                        != admission.request_sha256
                        or intent.plan_revision_id != plan_revision.plan_revision_id
                        or intent.plan_revision != plan_revision.revision
                        or intent.plan_sha256 != canonical_sha256(plan_revision)
                        or intent.goal_sha256 != plan_revision.goal_sha256
                        or intent.acceptance_contract_sha256
                        != plan_revision.acceptance_contract_sha256
                        or intent.active_plan_item_id != plan_item_ref
                        or intent.step_id != prospective_step_id
                        or intent.child_allocation_guidance
                        != child_allocation_guidance
                        or intent.tool_disclosure_intent
                        is not tool_disclosure_intent
                    ):
                        raise B05ConflictError(
                            "Step projection intent is outside the controller fence"
                        )
                    intent_command_id = _stable_ref(
                        "step-projection-intent-command",
                        execution_id,
                        task.generation,
                        plan_revision.plan_revision_id,
                        plan_item_ref,
                        prospective_step_id,
                    )
                    try:
                        self._write_body(
                            execution_id=execution_id,
                            event_type=STEP_PROJECTION_INTENT_EVENT,
                            body=intent,
                            semantic_digest=canonical_sha256(intent),
                            lease_fence=lease_fence,
                            lease_owner_ref=lease_owner_ref,
                            command_id=intent_command_id,
                            occurred_at_unix_ms=occurred_at_unix_ms,
                            state=state,
                            view=before,
                            artifact_refs=(
                                (
                                    intent.tool_authority.task_catalog_ref.catalog_artifact,
                                )
                                if intent.tool_authority.task_catalog_ref is not None
                                else ()
                            ),
                        )
                    except Exception:
                        recovered_state = codec.read_fold(reader, execution_id)
                        recovered = projection_intent_items(
                            recovered_state,
                            execution_id=execution_id,
                            generation=task.generation,
                            plan_revision_id=plan_revision.plan_revision_id,
                            active_plan_item_id=plan_item_ref,
                        )
                        if len(recovered) != 1 or recovered[0].body != intent:
                            raise
                    state = codec.read_fold(reader, execution_id)
                    intent_items = projection_intent_items(
                        state,
                        execution_id=execution_id,
                        generation=task.generation,
                        plan_revision_id=plan_revision.plan_revision_id,
                        active_plan_item_id=plan_item_ref,
                    )
                    if len(intent_items) != 1:
                        raise B05CorruptionError(
                            "committed Step projection intent is not uniquely readable"
                        )
                    intent_item = intent_items[0]
                before = reader.read_lifecycle_view(execution_id)
                current_session = before.current_session
                if (
                    not _verify_lease_renewal_suffix(
                        reader,
                        execution_id=execution_id,
                        predecessor_sequence=intent_item.record.transaction_sequence,
                        predecessor_sha256=intent_item.record.transaction_sha256,
                        successor=before,
                    )
                    or current_session is None
                    or current_session.session_id != intent_item.body.session_id
                    or current_session.lease_id != intent_item.body.lease_id
                    or current_session.lease_deadline_unix_ms is None
                    or current_session.lease_deadline_unix_ms
                    < intent_item.body.lease_deadline_unix_ms
                ):
                    raise B05ConflictError(
                        "Step projection intent lost its exact post-commit fence"
                    )
                lease_fence = _fence(before)
                route = intent_item.body.route
                projection_request = context_projection_request_from_intent(
                    intent_item.body,
                    committed_b04_sequence=intent_item.record.transaction_sequence,
                    committed_b04_transaction_sha256=(
                        intent_item.record.transaction_sha256
                    ),
                )
            else:
                # Non-production test seams retain their pre-composer shape.
                route = self._route.freeze_route(
                    task_execution=task,
                    plan_revision=plan_revision,
                    active_plan_item_id=plan_item_ref,
                )
                projection_request = ContextProjectionRequest(
                    execution_id=execution_id,
                    generation=task.generation,
                    b04_head_sequence=before.head_sequence,
                    b04_head_transaction_sha256=before.head_transaction_sha256,
                    session_id=lease_fence.session_id,
                    lease_id=lease_fence.lease_id,
                    lease_deadline_unix_ms=lease_fence.lease_deadline_unix_ms,
                    plan_revision_id=plan_revision.plan_revision_id,
                    plan_revision=plan_revision.revision,
                    plan_sha256=canonical_sha256(plan_revision),
                    active_plan_item_id=plan_item_ref,
                    admission_request_sha256=admission.request_sha256,
                    goal_sha256=plan_revision.goal_sha256,
                    acceptance_contract_sha256=(
                        plan_revision.acceptance_contract_sha256
                    ),
                    capability_envelope_sha256=(
                        route.capability.capability_envelope_sha256
                    ),
                    tool_catalog_sha256=route.capability.tool_catalog_sha256,
                    provider_ref=route.provider_ref,
                    model_option_ref=route.model_option_ref,
                    reasoning_option_ref=route.reasoning_option_ref,
                    step_id=prospective_step_id,
                    child_allocation_guidance=child_allocation_guidance,
                )
            projection_prepared = self._context.build_step_projection_prepared(
                projection_request,
                route=route,
            )
            before, lease_fence = self._after_readonly_wait(before, lease_fence)
            state = codec.read_fold(reader, execution_id)
            projection_command_id = _stable_ref(
                "step-projection-prepared-command",
                execution_id,
                task.generation,
                plan_revision.plan_revision_id,
                plan_item_ref,
                prospective_step_id,
            )
            projection_semantic_digest = canonical_sha256(
                {
                    "operation": STEP_PROJECTION_PREPARED_EVENT,
                    "projection_prepared_ref": (
                        projection_prepared.prepared.projection_prepared_ref
                    ),
                    "record_sha256": projection_prepared.prepared.record_sha256,
                }
            )
            try:
                self._write_body(
                    execution_id=execution_id,
                    event_type=STEP_PROJECTION_PREPARED_EVENT,
                    body=projection_prepared,
                    semantic_digest=projection_semantic_digest,
                    lease_fence=lease_fence,
                    lease_owner_ref=lease_owner_ref,
                    command_id=projection_command_id,
                    occurred_at_unix_ms=occurred_at_unix_ms,
                    state=state,
                    view=before,
                    artifact_refs=(projection_prepared.authority_artifact,),
                )
            except Exception:
                recovered_state = codec.read_fold(reader, execution_id)
                recovered_items = _projection_prepared_items(
                    recovered_state,
                    execution_id=execution_id,
                    generation=task.generation,
                    plan_revision_id=plan_revision.plan_revision_id,
                    active_plan_item_id=plan_item_ref,
                )
                if (
                    len(recovered_items) != 1
                    or recovered_items[0].body != projection_prepared
                ):
                    raise
            state = codec.read_fold(reader, execution_id)
            projection_items = _projection_prepared_items(
                state,
                execution_id=execution_id,
                generation=task.generation,
                plan_revision_id=plan_revision.plan_revision_id,
                active_plan_item_id=plan_item_ref,
            )
            if len(projection_items) != 1:
                raise B05CorruptionError(
                    "committed Step projection authority is not uniquely readable"
                )
            projection_item = projection_items[0]

        projection_prepared = projection_item.body
        if not isinstance(projection_prepared, StepProjectionPreparedEventData):
            raise B05CorruptionError("Step projection authority body is invalid")
        projection_authority = _projection_authority_from_item(projection_item)
        authority_record = projection_prepared.prepared
        projection_request = authority_record.projection_request
        projection = authority_record.projection
        route = authority_record.route
        effective = authority_record.effective_context
        if (
            projection_request.execution_id != execution_id
            or projection_request.generation != task.generation
            or projection_request.plan_revision_id != plan_revision.plan_revision_id
            or projection_request.plan_sha256 != canonical_sha256(plan_revision)
            or projection_request.active_plan_item_id != plan_item_ref
            or (
                projection_request.step_id is not None
                and projection_request.step_id != prospective_step_id
            )
            or projection_request.session_id != lease_fence.session_id
            or projection_request.lease_id != lease_fence.lease_id
        ):
            raise B05ConflictError(
                "durable Step projection belongs to another predecessor"
            )

        checkpoint = _main_session_checkpoint(execution_id)
        if checkpoint is not None:
            if not _same_lease_identity(lease_fence, checkpoint):
                raise B05ConflictError("Step projection lost its Main owner")
            lease_fence = checkpoint
        recovered_grant = self._budget.durable_step_grant(
            execution_id=execution_id,
            generation=task.generation,
            plan_revision_id=plan_revision.plan_revision_id,
            active_plan_item_id=plan_item_ref,
            projection_prepared_ref=authority_record.projection_prepared_ref,
        )
        if recovered_grant is None:
            grant_view = reader.read_lifecycle_view(execution_id)
            grant_session = grant_view.current_session
            if (
                grant_view.generation != task.generation
                or grant_view.task_execution.current_plan_revision_id
                != plan_revision.plan_revision_id
                or grant_session is None
                or grant_session.session_id != projection_request.session_id
                or grant_session.lease_id != projection_request.lease_id
                or grant_session.lease_deadline_unix_ms is None
                or projection_request.lease_deadline_unix_ms
                > grant_session.lease_deadline_unix_ms
            ):
                raise B05ConflictError(
                    "Step projection authority is stale before B06 grant"
                )
            budget_request = step_budget_request_from_projection_prepared(
                projection_prepared,
                projection_authority,
                b04_head_sequence=grant_view.head_sequence,
                b04_head_transaction_sha256=(grant_view.head_transaction_sha256),
            )
            grant = self._budget.grant_step(budget_request)
        else:
            budget_request = step_budget_request_from_grant(recovered_grant)
            if budget_request.projection_prepared_authority != projection_authority:
                raise B05ConflictError(
                    "durable B06 grant belongs to another projection authority"
                )
            grant = recovered_grant
            recovery_status = self._budget.incomplete_step_grant(
                execution_id=execution_id,
                generation=task.generation,
                plan_revision_id=plan_revision.plan_revision_id,
                active_plan_item_id=plan_item_ref,
                projection_prepared_ref=authority_record.projection_prepared_ref,
            )
            if recovery_status is None or recovery_status.grant != grant:
                raise B05CorruptionError(
                    "durable B06 grant lacks its exact recovery binding"
                )
            if recovery_status.state is IncompleteStepGrantState.UNKNOWN_LIABILITY:
                raise B05CorruptionError(
                    "durable B06 grant retained unknown execution liability"
                )
            if recovery_status.state is IncompleteStepGrantState.SETTLED:
                raise B05ConflictError("durable B06 grant was already settled")
            if (
                recovery_status.route_settings_revision is None
                or recovery_status.route_settings_revision != route.settings_revision
                or recovery_status.route_admission_task_settings_sha256 is None
                or recovery_status.route_admission_task_settings_sha256
                != route.admission_task_settings_sha256
                or route.settings_revision != grant.settings_revision
            ):
                self._budget.settle_unprepared_step_grant(
                    UnpreparedStepGrantSettlementRequest(
                        execution_id=execution_id,
                        generation=before.generation,
                        b04_head_sequence=before.head_sequence,
                        b04_head_transaction_sha256=before.head_transaction_sha256,
                        session_id=current_session.session_id,
                        lease_id=current_session.lease_id,
                        grant=grant,
                        settlement_ref=_stable_ref(
                            "b06-unprepared-step-settlement",
                            execution_id,
                            grant.grant_id,
                        ),
                    )
                )
                raise B05ConflictError(
                    "durable B06 grant Task settings authority differs from frozen route"
                )
        grant_mismatches = []
        if recovered_grant is not None and recovered_grant != grant:
            grant_mismatches.append("recovered_grant")
        if grant.request_sha256 != canonical_sha256(budget_request):
            grant_mismatches.append("request_sha256")
        if grant.final_projection_sha256 != canonical_sha256(projection):
            grant_mismatches.append("projection_sha256")
        if grant.settings_revision != route.settings_revision:
            grant_mismatches.append("settings_revision")
        if (
            not grant_mismatches
            and grant.decision in {BudgetDecision.REFUSED, BudgetDecision.EMERGENCY_FUSED}
            and grant.reservation_id is None
        ):
            raise B05StepBudgetRefused(
                "the exact durable Step grant refused fresh execution"
            )
        if not grant.allows_step_execution:
            grant_mismatches.append(f"decision={grant.decision.value}")
        if grant.reservation_id is None:
            grant_mismatches.append("reservation_missing")
        if grant_mismatches:
            raise B05ConflictError(
                "B06 refused or did not grant the exact durable projection: "
                + ", ".join(grant_mismatches)
            )

        # B06 is a fenced writer: its durable grant may advance the B04 head.
        _main_session_checkpoint(execution_id)
        state = codec.read_fold(reader, execution_id)
        view = reader.read_lifecycle_view(execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic_digest,
            event_type=STEP_PREPARED_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, StepPreparedEventData)
            if replay.prepared.budget_grant != grant:
                raise B05CorruptionError(
                    "Step replay conflicts with the durable B06 reservation"
                )
            return replay.prepared
        matching_open = tuple(
            item
            for item in open_prepared_steps(state)
            if item.projection_prepared_authority == projection_authority
        )
        if len(matching_open) == 1:
            if matching_open[0].budget_grant != grant:
                raise B05CorruptionError(
                    "durable Step conflicts with its projection grant"
                )
            return matching_open[0]
        if len(matching_open) > 1:
            raise B05CorruptionError("projection authority has multiple open Steps")
        # grant_step returns the accepted durable decision. Keep that exact
        # result; freshness belongs to the current lifecycle/session fence.
        current_session = view.current_session
        if (
            view.head_sequence < before.head_sequence
            or view.head_sequence < budget_request.b04_head_sequence
            or view.generation != before.generation
            or view.task_execution.current_plan_revision_id
            != plan_revision.plan_revision_id
            or current_session is None
            or current_session.session_id != budget_request.session_id
            or current_session.lease_id != budget_request.lease_id
            or current_session.lease_owner_ref != lease_owner_ref
            or current_session.lease_deadline_unix_ms is None
            or budget_request.lease_deadline_unix_ms
            > current_session.lease_deadline_unix_ms
            or open_prepared_steps(state)
        ):
            raise B05ConflictError(
                "B04 Step/grant/session facts changed during Step preparation"
            )
        successor_fence = _fence(view)
        step_index = len(_prepared_events(state)) + 1
        step_id = projection_request.step_id or prospective_step_id
        if step_index != prospective_step_index or step_id != prospective_step_id:
            raise B05ConflictError("projected Step identity changed before materialization")
        activation = TaskActivationSnapshot(
            execution_id=execution_id,
            plan_revision_id=plan_revision.plan_revision_id,
            plan_sha256=canonical_sha256(plan_revision),
            plan_revision=plan_revision.revision,
            active_plan_item_id=plan_item_ref,
            main_agent_owner_sha256=canonical_sha256(task.main_agent_identity.as_ref()),
            session_id=lease_fence.session_id,
            lease_id=lease_fence.lease_id,
            generation=task.generation,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            admission_request_sha256=admission.request_sha256,
        )
        step = Step(
            schema_version="2.0",
            step_id=step_id,
            owner=_owner(task),
            session_id=lease_fence.session_id,
            generation=task.generation,
            sequence=step_index,
            state=StepState.PREPARED,
            phase=TaskPhase.EXECUTING,
            plan_revision_id=plan_revision.plan_revision_id,
            model_option_ref=route.model_option_ref,
            settings_revision=route.settings_revision,
            private_route_fingerprint=route.private_route_fingerprint,
            reasoning_option_ref=route.reasoning_option_ref,
            context_revision=projection.context_revision,
            compaction_revision=projection.compaction_revision,
            tool_catalog_sha256=route.capability.tool_catalog_sha256,
            capability_envelope_sha256=route.capability.capability_envelope_sha256,
            budget_grant_id=grant.grant_id,
            unresolved_item_refs=(),
            created_at_unix_ms=occurred_at_unix_ms,
        )
        provider_request_sha256 = canonical_sha256(
            {
                "projection_sha256": canonical_sha256(projection),
                "route_sha256": canonical_sha256(route),
                "grant_sha256": grant.grant_sha256,
            }
        )
        frozen_snapshot_sha256 = canonical_sha256(
            {
                "schema_version": "1.0",
                "activation": activation.model_dump(mode="json"),
                "step": step.model_dump(mode="json"),
                "projection_prepared": projection_prepared.model_dump(mode="json"),
                "projection_prepared_authority": (
                    projection_authority.model_dump(mode="json")
                ),
                "route": route.model_dump(mode="json"),
                "projection_request": projection_request.model_dump(mode="json"),
                "projection": projection.model_dump(mode="json"),
                "effective_context": effective.model_dump(mode="json"),
                "budget_request": budget_request.model_dump(mode="json"),
                "budget_grant": grant.model_dump(mode="json"),
                "provider_request_sha256": provider_request_sha256,
            }
        )
        prepared = PreparedStepSnapshot(
            activation=activation,
            step=step,
            projection_prepared=projection_prepared,
            projection_prepared_authority=projection_authority,
            route=route,
            projection_request=projection_request,
            projection=projection,
            effective_context=effective,
            budget_request=budget_request,
            budget_grant=grant,
            provider_request_sha256=provider_request_sha256,
            frozen_snapshot_sha256=frozen_snapshot_sha256,
        )
        self._write_body(
            execution_id=execution_id,
            event_type=STEP_PREPARED_EVENT,
            body=StepPreparedEventData(prepared=prepared),
            semantic_digest=semantic_digest,
            lease_fence=successor_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
            state=state,
            view=view,
            artifact_refs=(),
        )
        return prepared

    def _persist_cursor(
        self,
        *,
        execution_id: str,
        cursor: StepExecutionCursor,
        command_id: str,
        semantic_digest: str,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        occurred_at_unix_ms: int,
    ) -> StepExecutionCursor:
        reader, _writer, codec = self._core()
        state = codec.read_fold(reader, execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic_digest,
            event_type=STEP_CURSOR_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, StepCursorEventData)
            return replay.cursor
        view = reader.read_lifecycle_view(execution_id)
        self._write_body(
            execution_id=execution_id,
            event_type=STEP_CURSOR_EVENT,
            body=StepCursorEventData(cursor=cursor),
            semantic_digest=semantic_digest,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
            state=state,
            view=view,
        )
        return cursor

    def provider_intent(
        self,
        prepared: PreparedStepSnapshot,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> StepExecutionCursor:
        reader, _writer, codec = self._core()
        state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(state, prepared)
        prior = latest_cursor(state, step_id=prepared.step.step_id)
        revision = 1 if prior is None else prior.cursor_revision + 1
        attempt_id = _stable_ref("provider-attempt", prepared.step.step_id)
        semantic = canonical_sha256(
            {
                "operation": "provider_intent",
                "frozen_step_sha256": prepared.frozen_snapshot_sha256,
                "attempt_id": attempt_id,
            }
        )
        cursor = StepExecutionCursor(
            step_id=prepared.step.step_id,
            cursor_revision=revision,
            kind=CursorKind.PROVIDER_INTENT,
            attempt_id=attempt_id,
            request_sha256=prepared.provider_request_sha256,
            frozen_step_sha256=prepared.frozen_snapshot_sha256,
            outcome_known=False,
        )
        return self._persist_cursor(
            execution_id=prepared.activation.execution_id,
            cursor=cursor,
            command_id=command_id,
            semantic_digest=semantic,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def _refresh_provider_dispatch_fence(
        self, *, prepared, cursor, state, effect_fence, dispatch_predecessor_head
    ):
        reader, _writer, codec = self._core()
        successor = reader.read_lifecycle_view(prepared.activation.execution_id)
        if successor.head_sequence == effect_fence.ledger_sequence:
            return state, effect_fence
        session = successor.current_session
        verify = getattr(self._budget, "verify_provider_dispatch_successor", None)
        successor_state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(successor_state, prepared)
        if (
            successor.execution_id != prepared.activation.execution_id
            or successor.generation != effect_fence.generation
            or successor.task_execution.current_plan_revision_id
            != prepared.activation.plan_revision_id
            or session is None
            or session.session_id != effect_fence.session_id
            or session.lease_id != effect_fence.lease_id
            or session.lease_owner_ref != effect_fence.lease_owner_ref
            or session.lease_generation != effect_fence.generation
            or session.lease_deadline_unix_ms != effect_fence.lease_deadline_unix_ms
            or dispatch_predecessor_head is None
            or not callable(verify)
            or verify(
                prepared=prepared,
                attempt_ref=cursor.attempt_id,
                prior_head_sequence=dispatch_predecessor_head[0],
                prior_head_transaction_sha256=dispatch_predecessor_head[1],
                successor_head_sequence=successor.head_sequence,
                successor_head_transaction_sha256=successor.head_transaction_sha256,
                session_id=effect_fence.session_id,
                lease_id=effect_fence.lease_id,
                lease_owner_ref=effect_fence.lease_owner_ref,
            ) is not True
            or latest_cursor(successor_state, step_id=prepared.step.step_id) != cursor
            or any(
                isinstance(item.body, StepCursorEventData)
                and item.body.cursor.step_id == prepared.step.step_id
                and item.body.cursor.kind in {
                    CursorKind.PROVIDER_COMPLETED, CursorKind.PROVIDER_OUTCOME_UNKNOWN
                }
                for item in successor_state.decoded_events
            )
        ):
            raise B05ConflictError(
                "provider dispatch advanced B04 outside its exact B06 receipt"
            )
        return successor_state, _fence(successor)

    @timed("step.reconcile-dispatch-provider")
    def reconcile_or_dispatch_provider(
        self,
        prepared: PreparedStepSnapshot,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> StepExecutionCursor:
        if (
            self._provider is None
            or self._revocation is None
            or self._effect_start is None
        ):
            raise B05DormantError(
                "provider reconcile/revocation/atomic dispatch adapters are not composed"
            )
        reader, _writer, codec = self._core()
        state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(state, prepared)
        intents = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.PROVIDER_INTENT
        )
        if not intents:
            raise B05ConflictError("durable provider intent must exist before dispatch")
        cursor = intents[-1]
        semantic = canonical_sha256(
            {
                "operation": "provider_result",
                "intent": cursor.model_dump(mode="json"),
            }
        )
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=STEP_CURSOR_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, StepCursorEventData)
            return replay.cursor
        terminal_kinds = {
            CursorKind.PROVIDER_COMPLETED,
            CursorKind.PROVIDER_OUTCOME_UNKNOWN,
        }
        if any(
            item.body.cursor.attempt_id == cursor.attempt_id
            and item.body.cursor.kind in terminal_kinds
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
        ):
            raise B05ConflictError("provider Attempt already has a durable outcome")
        effect_fence = lease_fence
        dispatch_predecessor_head: tuple[int, str] | None = None
        owner = _current_main_session_owner()

        def maintain_provider_wait():
            nonlocal state, effect_fence
            current = reader.read_lifecycle_view(prepared.activation.execution_id)
            if current.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
                if owner is not None:
                    effect_fence = owner.checkpoint()
                return
            # Consume the single B06 dispatch before our first lease renewal.
            state, effect_fence = self._refresh_provider_dispatch_fence(
                prepared=prepared, cursor=cursor, state=state,
                effect_fence=effect_fence,
                dispatch_predecessor_head=dispatch_predecessor_head,
            )
            if owner is not None:
                effect_fence = owner.checkpoint(expected_fence=effect_fence)

        with _main_session_checkpoint_scope(maintain_provider_wait):
            reconcile = self._provider.reconcile(
                prepared=prepared, attempt_id=cursor.attempt_id
            )
        if reader.read_lifecycle_view(
            prepared.activation.execution_id
        ).task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return cursor
        if reconcile.state is ProviderReconcileState.NOT_STARTED:
            authority_view = self._current_effect_view(
                prepared=prepared,
                cursor=cursor,
                lease_fence=effect_fence,
                lease_owner_ref=lease_owner_ref,
                occurred_at_unix_ms=occurred_at_unix_ms,
            )
            existing_receipt = self._existing_effect_receipt(
                authority_view,
                authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
                kind="provider",
                attempt_id=cursor.attempt_id,
            )
            open_authorization = self._open_effect_start_request(
                authority_view,
                authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
                kind="provider",
                attempt_id=cursor.attempt_id,
                step_id=prepared.step.step_id,
                intent_sha256=canonical_sha256(cursor),
            )
            if existing_receipt is None and open_authorization is None:
                self._revocation.assert_provider_dispatch_allowed(
                    execution_id=prepared.activation.execution_id,
                    provider_ref=prepared.route.provider_ref,
                    credential_generation=prepared.route.credential_generation,
                )
            receipt, effect_fence = self._start_provider_if_needed(
                prepared=prepared,
                cursor=cursor,
                view=authority_view,
                lease_fence=effect_fence,
                lease_owner_ref=lease_owner_ref,
            )
            dispatch_predecessor_view = reader.read_lifecycle_view(
                prepared.activation.execution_id
            )
            if (
                dispatch_predecessor_view.head_sequence
                != effect_fence.ledger_sequence
            ):
                raise B05ConflictError(
                    "provider effect receipt did not yield its exact B04 head"
                )
            dispatch_predecessor_head = (
                dispatch_predecessor_view.head_sequence,
                dispatch_predecessor_view.head_transaction_sha256,
            )
            with _main_session_checkpoint_scope(maintain_provider_wait):
                result = self._provider.dispatch_claimed(
                    prepared=prepared,
                    attempt_id=cursor.attempt_id,
                    claim=receipt,
                )
        else:
            assert reconcile.result is not None
            authority_view = self._current_effect_view(
                prepared=prepared,
                cursor=cursor,
                lease_fence=effect_fence,
                lease_owner_ref=lease_owner_ref,
                occurred_at_unix_ms=occurred_at_unix_ms,
            )
            receipt = self._existing_effect_receipt(
                authority_view,
                authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
                kind="provider",
                attempt_id=cursor.attempt_id,
            )
            if receipt is None:
                raise B05CorruptionError(
                    "provider result lacks a protected B04 effect-start receipt"
                )
            result = reconcile.result

        maintain_provider_wait()
        if reader.read_lifecycle_view(
            prepared.activation.execution_id
        ).task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return cursor
        if (
            result.attempt_id != cursor.attempt_id
            or result.request_sha256 != cursor.request_sha256
        ):
            raise B05CorruptionError("provider result conflicts with durable intent")
        known = result.state == "completed"
        current_cursor = latest_cursor(state, step_id=prepared.step.step_id)
        assert current_cursor is not None
        terminal = StepExecutionCursor(
            step_id=cursor.step_id,
            cursor_revision=current_cursor.cursor_revision + 1,
            kind=(
                CursorKind.PROVIDER_COMPLETED
                if known
                else CursorKind.PROVIDER_OUTCOME_UNKNOWN
            ),
            attempt_id=cursor.attempt_id,
            request_sha256=cursor.request_sha256,
            frozen_step_sha256=cursor.frozen_step_sha256,
            receipt_ref=result.receipt_ref,
            result_sha256=result.result_sha256,
            effect_start_receipt_sha256=canonical_sha256(receipt),
            effect_start_sink_claim_ref=receipt.sink_claim.sink_claim_ref,
            outcome_known=known,
        )
        return self._persist_cursor(
            execution_id=prepared.activation.execution_id,
            cursor=terminal,
            command_id=command_id,
            semantic_digest=semantic,
            lease_fence=effect_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def ensure_tool_runtime(self, prepared: PreparedStepSnapshot) -> bool:
        """Publish a disclosed managed runtime before opening a B04 effect."""

        ensure = getattr(self._tools, "ensure_ready", None)
        if not callable(ensure):
            return False
        return bool(ensure(prepared))

    def tool_intent(
        self,
        prepared: PreparedStepSnapshot,
        request: ToolInvocationRequest,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> StepExecutionCursor:
        if request.step_id != prepared.step.step_id:
            raise B05ProposalError("tool request belongs to another Step")
        if request.tool_ref not in prepared.route.capability.allowed_tool_refs:
            raise B05ProposalError(
                "tool is outside the frozen Task capability envelope"
            )
        authority = prepared.projection_request.tool_authority
        if authority is not None and request.tool_ref not in authority.descriptor_refs:
            raise B05ProposalError(
                "tool was not disclosed by the controller-owned Step authority"
            )
        reader, _writer, codec = self._core()
        state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(state, prepared)
        prior_intents = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.TOOL_INTENT
        )
        if prior_intents:
            if (
                len(prior_intents) == 1
                and prior_intents[0].request_sha256 == canonical_sha256(request)
            ):
                return prior_intents[0]
            raise B05ConflictError("one Step can persist only one tool Attempt")
        prior = latest_cursor(state, step_id=prepared.step.step_id)
        revision = 1 if prior is None else prior.cursor_revision + 1
        request_sha = canonical_sha256(request)
        attempt_id = _stable_ref(
            "tool-attempt", prepared.step.step_id, request.tool_ref, request_sha
        )
        cursor = StepExecutionCursor(
            step_id=prepared.step.step_id,
            cursor_revision=revision,
            kind=CursorKind.TOOL_INTENT,
            attempt_id=attempt_id,
            request_sha256=request_sha,
            frozen_step_sha256=prepared.frozen_snapshot_sha256,
            outcome_known=False,
        )
        semantic = canonical_sha256(
            {"operation": "tool_intent", "request": request.model_dump(mode="json")}
        )
        return self._persist_cursor(
            execution_id=prepared.activation.execution_id,
            cursor=cursor,
            command_id=command_id,
            semantic_digest=semantic,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def reconcile_or_dispatch_tool(
        self,
        prepared: PreparedStepSnapshot,
        request: ToolInvocationRequest,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> StepExecutionCursor:
        if (
            self._tools is None
            or self._revocation is None
            or self._effect_start is None
        ):
            raise B05DormantError(
                "B09 tool/revocation/atomic dispatch adapters are not composed"
            )
        reader, _writer, codec = self._core()
        state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(state, prepared)
        intents = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.TOOL_INTENT
        )
        if not intents:
            raise B05ConflictError("durable tool intent must exist before dispatch")
        if len(intents) != 1:
            raise B05CorruptionError("one Step cannot own multiple tool Attempts")
        cursor = intents[-1]
        if cursor.request_sha256 != canonical_sha256(request):
            raise B05ConflictError("tool request changed after durable intent")
        semantic = canonical_sha256(
            {
                "operation": "tool_result",
                "intent": cursor.model_dump(mode="json"),
            }
        )
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=STEP_CURSOR_EVENT,
        )
        if replay is not None:
            assert isinstance(replay, StepCursorEventData)
            return replay.cursor
        prior_terminals = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.attempt_id == cursor.attempt_id
            and item.body.cursor.kind
            in {
                CursorKind.TOOL_COMPLETED,
                CursorKind.TOOL_OUTCOME_UNKNOWN,
            }
        )
        if any(item.kind is CursorKind.TOOL_COMPLETED for item in prior_terminals):
            raise B05ConflictError("tool Attempt already has a known outcome")
        before_reconcile = reader.read_lifecycle_view(prepared.activation.execution_id)
        reconcile = self._tools.reconcile(attempt_id=cursor.attempt_id)
        effect_fence = lease_fence
        if reader.read_lifecycle_view(
            prepared.activation.execution_id
        ).task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return cursor
        if prior_terminals:
            if reconcile.state is ProviderReconcileState.NOT_STARTED:
                raise B05CorruptionError(
                    "unknown tool Attempt lost its execution responsibility"
                )
            if reconcile.state is ProviderReconcileState.OUTCOME_UNKNOWN:
                return prior_terminals[-1]
        if reconcile.state is ProviderReconcileState.NOT_STARTED:
            _current, effect_fence = self._after_readonly_wait(
                before_reconcile, lease_fence
            )
            authority_view = self._current_effect_view(
                prepared=prepared,
                cursor=cursor,
                lease_fence=effect_fence,
                lease_owner_ref=lease_owner_ref,
                occurred_at_unix_ms=occurred_at_unix_ms,
            )
            existing_receipt = self._existing_effect_receipt(
                authority_view,
                authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
                kind="tool",
                attempt_id=cursor.attempt_id,
            )
            open_authorization = self._open_effect_start_request(
                authority_view,
                authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
                kind="tool",
                attempt_id=cursor.attempt_id,
                step_id=prepared.step.step_id,
                intent_sha256=canonical_sha256(cursor),
            )
            if existing_receipt is None and open_authorization is None:
                self._revocation.assert_tool_dispatch_allowed(
                    execution_id=prepared.activation.execution_id,
                    tool_ref=request.tool_ref,
                )
            receipt, effect_fence = self._start_tool_if_needed(
                prepared=prepared,
                request=request,
                cursor=cursor,
                view=authority_view,
                lease_fence=effect_fence,
                lease_owner_ref=lease_owner_ref,
            )
            result = self._tools.dispatch_claimed(
                request=request,
                attempt_id=cursor.attempt_id,
                claim=receipt,
            )
        else:
            if reconcile.result is None:
                raise B05CorruptionError("tool reconcile omitted its terminal result")
            receipt = self._existing_effect_receipt(
                before_reconcile,
                authority_ref=B05_TOOL_EFFECT_AUTHORITY_REF,
                kind="tool",
                attempt_id=cursor.attempt_id,
            )
            if receipt is None:
                raise B05CorruptionError(
                    "tool result lacks a protected B04 effect-start receipt"
                )
            result = reconcile.result
        if (
            result.attempt_id != cursor.attempt_id
            or result.request_sha256 != cursor.request_sha256
        ):
            raise B05CorruptionError("tool result conflicts with durable Attempt")
        _main_session_checkpoint(prepared.activation.execution_id)
        if reader.read_lifecycle_view(
            prepared.activation.execution_id
        ).task_execution.lifecycle_state is TaskLifecycleState.CANCELLING:
            return cursor
        effect_fence = self._refresh_tool_terminal_fence(
            prepared=prepared,
            cursor=cursor,
            result=result,
            receipt=receipt,
            lease_fence=effect_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )
        known = result.state == "completed"
        current_cursor = latest_cursor(state, step_id=prepared.step.step_id)
        assert current_cursor is not None
        terminal = StepExecutionCursor(
            step_id=cursor.step_id,
            cursor_revision=current_cursor.cursor_revision + 1,
            kind=(
                CursorKind.TOOL_COMPLETED if known else CursorKind.TOOL_OUTCOME_UNKNOWN
            ),
            attempt_id=cursor.attempt_id,
            request_sha256=cursor.request_sha256,
            frozen_step_sha256=cursor.frozen_step_sha256,
            receipt_ref=result.receipt_ref,
            result_sha256=result.result_sha256,
            effect_start_receipt_sha256=canonical_sha256(receipt),
            effect_start_sink_claim_ref=receipt.sink_claim.sink_claim_ref,
            outcome_known=known,
            tool_terminal_binding=result.terminal_binding,
        )
        return self._persist_cursor(
            execution_id=prepared.activation.execution_id,
            cursor=terminal,
            command_id=command_id,
            semantic_digest=semantic,
            lease_fence=effect_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def recover_step(
        self,
        prepared: PreparedStepSnapshot,
        *,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
    ) -> StepExecutionCursor:
        reader, _writer, codec = self._core()
        state = codec.read_fold(reader, prepared.activation.execution_id)
        _require_open_prepared(state, prepared)
        prior = latest_cursor(state, step_id=prepared.step.step_id)
        revision = 1 if prior is None else prior.cursor_revision + 1
        cursor = StepExecutionCursor(
            step_id=prepared.step.step_id,
            cursor_revision=revision,
            kind=CursorKind.RECOVERY_CLAIM,
            attempt_id=_stable_ref("recovery", prepared.step.step_id, command_id),
            request_sha256=prepared.provider_request_sha256,
            frozen_step_sha256=prepared.frozen_snapshot_sha256,
            outcome_known=False,
            recovery_session_id=lease_fence.session_id,
            recovery_generation=lease_fence.generation,
        )
        semantic = canonical_sha256(
            {
                "operation": "recover_step",
                "frozen_step_sha256": prepared.frozen_snapshot_sha256,
                "recovery_session_id": lease_fence.session_id,
                "recovery_generation": lease_fence.generation,
            }
        )
        return self._persist_cursor(
            execution_id=prepared.activation.execution_id,
            cursor=cursor,
            command_id=command_id,
            semantic_digest=semantic,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )

    def close_step(
        self,
        prepared: PreparedStepSnapshot,
        *,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
        proposal_application: ProposalApplicationRequest | None = None,
        terminal_completion: bool = False,
    ) -> StepCloseResult:
        from .budget import BudgetGovernor
        from .step_result_phase import step_result_candidate

        arguments = dict(
            outcome=outcome, proposal=proposal, lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref, command_id=command_id,
            occurred_at_unix_ms=occurred_at_unix_ms,
            proposal_application=proposal_application, terminal_completion=terminal_completion,
        )
        if type(self._progress_budget) is not BudgetGovernor:
            if self._authority_ref == B05_AUTHORITY_REF:
                raise B05DormantError("production Step close requires the fixed B06 result phase")
            return self._close_step_result(prepared, **arguments)
        with step_result_candidate(
            self, prepared, command_id=command_id, lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref, occurred_at_unix_ms=occurred_at_unix_ms,
        ) as candidate:
            try:
                result = self._close_step_result(prepared, _candidate=candidate, **arguments)
                if candidate.close_proposal is not None:
                    candidate.publish()
                return result
            except Exception as error:
                # Only this verified accounting checkpoint is a legal partial
                # result. No fallback is possible after any publication attempt.
                if (candidate.accounting is not None and candidate.accounting_operations
                        and not candidate.publishing):
                    try:
                        candidate.publish(accounting_only=True)
                    except Exception as accounting_error:
                        error.add_note("Verified accounting could not be published under its original result fence.")
                        raise error from accounting_error
                raise

    def _close_step_result(
        self,
        prepared: PreparedStepSnapshot,
        *,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        lease_fence: LeaseFence,
        lease_owner_ref: str,
        command_id: str,
        occurred_at_unix_ms: int,
        proposal_application: ProposalApplicationRequest | None = None,
        terminal_completion: bool = False,
        _candidate=None,
    ) -> StepCloseResult:
        if self._authority_ref == B05_AUTHORITY_REF and _candidate is None:
            raise B05DormantError("production Step close cannot bypass its fixed result phase")
        reader, writer, codec = self._core()
        if (
            self._closure_verifier is None
            or self._progress_policy is None
            or self._progress_budget is None
        ):
            raise B05DormantError(
                "Step evidence, progress policy, and B06 continuation adapters are required"
            )
        semantic_payload = {
            "operation": "close_step",
            "frozen_step_sha256": prepared.frozen_snapshot_sha256,
            "outcome": outcome.value,
            "progress_proposal": proposal.model_dump(mode="json"),
        }
        if terminal_completion:
            semantic_payload["terminal_completion"] = True
        semantic = canonical_sha256(semantic_payload)
        state = codec.read_fold(reader, prepared.activation.execution_id)
        closed_replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=STEP_CLOSED_EVENT,
        )
        if closed_replay is not None:
            if not isinstance(closed_replay, StepClosedEventData):
                raise B05CorruptionError("Step close replay type conflicts")
            progress_replay = codec.replay_body(
                state,
                command_id=command_id,
                command_payload_sha256=semantic,
                event_type=PROGRESS_COMMITTED_EVENT,
            )
            plan_replay = (
                codec.replay_body(
                    state,
                    command_id=command_id,
                    command_payload_sha256=semantic,
                    event_type=PLAN_COMMITTED_EVENT,
                )
                if closed_replay.step.plan_revision_id
                != closed_replay.new_plan_revision_id
                else None
            )
            if not isinstance(progress_replay, ProgressCommittedEventData):
                raise B05CorruptionError("Step progress replay is missing")
            if proposal_application is not None:
                applied_replay = codec.replay_body(
                    state,
                    command_id=command_id,
                    command_payload_sha256=semantic,
                    event_type=PROPOSAL_APPLIED_EVENT,
                )
                if not isinstance(applied_replay, ProposalAppliedEventData):
                    raise B05CorruptionError(
                        "progress close replay lacks its proposal application receipt"
                    )
            return StepCloseResult(
                step=closed_replay.step,
                progress=progress_replay,
                plan=_replayed_close_plan(
                    state, closed_replay, progress_replay, plan_replay
                ),
            )
        if proposal_application is not None and (
            proposal_application.application_kind
            is not ProposalApplicationKind.PROGRESS
            or proposal_application.proposal_sha256 != canonical_sha256(proposal)
            or proposal_application.source_step_id != prepared.step.step_id
            or proposal_application.action_command_id != command_id
        ):
            raise B05CorruptionError("progress proposal application identity conflicts")
        _require_open_prepared(state, prepared)
        predecessor = latest_plan_revision(state)
        if (
            predecessor.plan_revision_id != prepared.activation.plan_revision_id
            or canonical_sha256(predecessor) != prepared.activation.plan_sha256
        ):
            raise B05ConflictError("open Step no longer owns the durable plan head")
        active_item = next(
            (
                item
                for item in predecessor.items
                if item.item_id == prepared.activation.active_plan_item_id
            ),
            None,
        )
        if active_item is None or active_item.state is not PlanItemState.ACTIVE:
            raise B05CorruptionError("open Step does not own an active PlanItem")
        if terminal_completion and (
            not is_autonomous_loop_plan(predecessor)
            or outcome is not StepOutcome.COMPLETED
            or proposal.tool_call is not None
            or proposal.child_allocations
        ):
            raise B05ProposalError(
                "terminal completion requires one effect-free autonomous Agent turn"
            )

        cursors = tuple(
            item.body.cursor
            for item in state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
        )
        provider_terminals = tuple(
            cursor
            for cursor in cursors
            if cursor.kind
            in {
                CursorKind.PROVIDER_COMPLETED,
                CursorKind.PROVIDER_OUTCOME_UNKNOWN,
            }
        )
        if len(provider_terminals) != 1:
            raise B05ConflictError("Step close requires one durable provider outcome")
        provider_cursor = provider_terminals[0]
        if (
            outcome is StepOutcome.COMPLETED
            and provider_cursor.kind is not CursorKind.PROVIDER_COMPLETED
        ):
            raise B05ConflictError("unknown provider outcome cannot complete a Step")
        tool_intent_ids = {
            cursor.attempt_id
            for cursor in cursors
            if cursor.kind is CursorKind.TOOL_INTENT
        }
        latest_tool_terminal_by_attempt: dict[str, StepExecutionCursor] = {}
        for cursor in cursors:
            if cursor.kind in {
                CursorKind.TOOL_COMPLETED,
                CursorKind.TOOL_OUTCOME_UNKNOWN,
            }:
                latest_tool_terminal_by_attempt[cursor.attempt_id] = cursor
        tool_terminals = tuple(latest_tool_terminal_by_attempt.values())
        if {cursor.attempt_id for cursor in tool_terminals} != tool_intent_ids:
            raise B05ConflictError("Step close has an unresolved tool Attempt")
        verification = self._closure_verifier.verify_closure(
            prepared=prepared,
            provider_cursor=provider_cursor,
            tool_cursors=tool_terminals,
            outcome=outcome,
            proposal=proposal,
        )
        if (
            verification.execution_id != prepared.activation.execution_id
            or verification.step_id != prepared.step.step_id
            or verification.frozen_step_sha256 != prepared.frozen_snapshot_sha256
            or verification.proposal_sha256 != canonical_sha256(proposal)
            or verification.outcome is not outcome
            or verification.provider_receipt_ref != provider_cursor.receipt_ref
            or verification.tool_receipt_refs
            != tuple(cursor.receipt_ref for cursor in tool_terminals)
            or not set(verification.verified_evidence_refs)
            <= set(proposal.evidence_refs)
            or not set(verification.verified_unresolved_item_refs)
            <= set(proposal.unresolved_item_refs)
        ):
            raise B05CorruptionError("Step closure verifier returned foreign facts")
        self._current_effect_view(
            prepared=prepared,
            cursor=provider_cursor,
            lease_fence=lease_fence,
            lease_owner_ref=lease_owner_ref,
            occurred_at_unix_ms=occurred_at_unix_ms,
        )
        view = reader.read_lifecycle_view(prepared.activation.execution_id)
        task = view.task_execution
        session = view.current_session
        if (
            task.lifecycle_state is not TaskLifecycleState.ACTIVE
            or task.current_plan_revision_id != predecessor.plan_revision_id
            or session is None
            or session.session_id != lease_fence.session_id
            or session.lease_id != lease_fence.lease_id
            or session.lease_owner_ref != lease_owner_ref
            or view.generation != lease_fence.generation
        ):
            raise B05ConflictError("Step close plan/task fence is stale")
        account_provider = getattr(
            self._progress_budget,
            "account_provider_step",
            None,
        )
        if callable(account_provider):
            accounting_predecessor = view
            accounting_commit = account_provider(
                prepared=prepared,
                provider_cursor=provider_cursor,
                outcome=outcome,
                proposal=proposal,
                verification=verification,
                predecessor_head_sequence=accounting_predecessor.head_sequence,
                predecessor_head_transaction_sha256=(
                    accounting_predecessor.head_transaction_sha256
                ),
            )
            assessment = getattr(accounting_commit, "assessment", None)
            if (
                assessment is None
                or assessment.execution_id != task.execution_id
                or assessment.generation != view.generation
                or assessment.step_id != prepared.step.step_id
                or assessment.plan_item_id != active_item.item_id
                or assessment.attempt_ref != provider_cursor.attempt_id
                or assessment.verified_evidence_refs
                != verification.verified_evidence_refs
            ):
                raise B05CorruptionError(
                    "B06 provider accounting returned a foreign progress assessment"
                )
            accounting_successor = view if _candidate is not None else reader.read_lifecycle_view(
                prepared.activation.execution_id
            )
            successor_session = accounting_successor.current_session
            successor_state = state if _candidate is not None else codec.read_fold(
                reader,
                prepared.activation.execution_id,
            )
            successor_terminals = tuple(
                item.body.cursor
                for item in successor_state.decoded_events
                if isinstance(item.body, StepCursorEventData)
                and item.body.cursor.step_id == prepared.step.step_id
                and item.body.cursor.kind
                in {
                    CursorKind.PROVIDER_COMPLETED,
                    CursorKind.PROVIDER_OUTCOME_UNKNOWN,
                }
            )
            if (
                accounting_successor.execution_id != task.execution_id
                or accounting_successor.generation != view.generation
                or accounting_successor.task_execution.current_plan_revision_id
                != predecessor.plan_revision_id
                or successor_session is None
                or successor_session.session_id != lease_fence.session_id
                or successor_session.lease_id != lease_fence.lease_id
                or successor_session.lease_owner_ref != lease_owner_ref
                or successor_session.lease_generation != view.generation
                or successor_session.lease_deadline_unix_ms
                != lease_fence.lease_deadline_unix_ms
                or successor_state.decoded_events != state.decoded_events
                or successor_terminals != (provider_cursor,)
                or latest_plan_revision(successor_state) != predecessor
                or (_candidate is None and (getattr(accounting_commit, "predecessor_head_sequence", None)
                != accounting_predecessor.head_sequence
                or getattr(
                    accounting_commit,
                    "predecessor_head_transaction_sha256",
                    None,
                )
                != accounting_predecessor.head_transaction_sha256
                or getattr(accounting_commit, "successor_head_sequence", None)
                != accounting_successor.head_sequence
                or getattr(
                    accounting_commit,
                    "successor_head_transaction_sha256",
                    None,
                )
                != accounting_successor.head_transaction_sha256))
            ):
                raise B05ConflictError(
                    "provider accounting changed the B05 fence or returned foreign facts"
                )
            if _candidate is not None and accounting_commit is not _candidate.accounting:
                raise B05CorruptionError("provider accounting returned a foreign local candidate")
            if (
                accounting_successor.head_sequence
                != accounting_predecessor.head_sequence
            ):
                view = accounting_successor
                task = view.task_execution
                lease_fence = lease_fence.model_copy(
                    update={"ledger_sequence": view.head_sequence}
                )
        elif self._authority_ref == B05_AUTHORITY_REF:
            raise B05DormantError(
                "production Step close lacks provider accounting authority"
            )
        policy = self._progress_policy.decide_progress(
            plan=predecessor,
            prepared=prepared,
            outcome=outcome,
            proposal=proposal,
            verification=verification,
        )
        if (
            policy.plan_sha256 != canonical_sha256(predecessor)
            or policy.proposal_sha256 != canonical_sha256(proposal)
            or policy.verification_sha256 != verification.verification_sha256
            or policy.outcome is not outcome
        ):
            raise B05CorruptionError("Step progress policy returned foreign facts")
        proposed_target_state = (
            PlanItemState.COMPLETED
            if terminal_completion
            else PlanItemState(policy.controller_item_state)
        )
        completed_support_tool = _completed_support_tool_fact(
            goal_coverage_item_ids=predecessor.goal_coverage_item_ids,
            active_plan_item_id=active_item.item_id,
            outcome=outcome,
            failure_class=policy.failure_class,
            tool_receipt_refs=verification.tool_receipt_refs,
        )
        if (
            proposed_target_state is PlanItemState.COMPLETED
            and not verification.verified_evidence_refs
            and not policy.approved_child_allocations
            and not completed_support_tool
            and not terminal_completion
        ):
            raise B05ProposalError(
                "completed PlanItem requires verified durable evidence or "
                "an approved controller action"
            )
        continuation = ContinuationProposal(
            schema_version="2.0",
            proposal_id=_stable_ref("continuation", prepared.step.step_id, semantic),
            task_execution_id=task.execution_id,
            proposed_by=_owner(task),
            generation=view.generation,
            plan_revision_id=predecessor.plan_revision_id,
            completed_plan_item_ids=(active_item.item_id,)
            if proposed_target_state is PlanItemState.COMPLETED
            else (),
            new_evidence=verification.verified_evidence_refs,
            unresolved_questions=verification.verified_unresolved_item_refs,
            failure_class=policy.failure_class,
            next_actions=policy.normalized_next_actions,
            requested_tranche=policy.normalized_requested_tranche,
            child_allocations=policy.approved_child_allocations,
            stop_conditions=policy.normalized_stop_conditions,
            submitted_at_unix_ms=occurred_at_unix_ms,
        )
        reservation_id = prepared.budget_grant.reservation_id
        if reservation_id is None:
            raise B05CorruptionError("open Step lacks its exact B06 reservation")
        settlement = self._progress_budget.bind_step_settlement(
            execution_id=task.execution_id,
            step_id=prepared.step.step_id,
            plan_item_id=active_item.item_id,
            reservation_id=reservation_id,
            progress_assessment_ref=policy.progress_assessment_ref,
            progress_assessment_sha256=policy.progress_assessment_sha256,
        )
        if (
            settlement.execution_id != task.execution_id
            or settlement.step_id != prepared.step.step_id
            or settlement.plan_item_id != active_item.item_id
            or settlement.reservation_id != reservation_id
            or settlement.reservation_sha256 != prepared.budget_grant.reservation_sha256
            or settlement.progress_assessment_ref != policy.progress_assessment_ref
            or settlement.progress_assessment_sha256
            != policy.progress_assessment_sha256
        ):
            raise B05CorruptionError("B06 settlement binding belongs to another Step")
        continuation_request = ContinuationBudgetRequest(
            execution_id=task.execution_id,
            generation=view.generation,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            session_id=lease_fence.session_id,
            lease_id=lease_fence.lease_id,
            step_id=prepared.step.step_id,
            plan_item_id=active_item.item_id,
            predecessor_plan_revision_id=predecessor.plan_revision_id,
            predecessor_plan_sha256=canonical_sha256(predecessor),
            predecessor_plan_revision=predecessor.revision,
            settlement=settlement,
            continuation=continuation,
        )
        budget_decision = self._progress_budget.durable_continuation_decision(
            task.execution_id, continuation.proposal_id
        )
        if budget_decision is None:
            budget_decision = self._progress_budget.review_continuation(
                continuation_request
            )
        else:
            continuation_request = budget_decision.request
        if (
            budget_decision.request != continuation_request
            or budget_decision.request_sha256 != canonical_sha256(continuation_request)
            or budget_decision.continuation_sha256 != canonical_sha256(continuation)
            or not budget_decision.step_closure_authorized
            or budget_decision.closure_step_id != prepared.step.step_id
            or budget_decision.progress_assessment_ref != policy.progress_assessment_ref
            or budget_decision.progress_assessment_sha256
            != policy.progress_assessment_sha256
            or budget_decision.settlement_ref != settlement.settlement_ref
            or budget_decision.settlement_sha256 != settlement.settlement_sha256
        ):
            raise B05ConflictError(
                "B06 did not authorize closure for the exact settled Step"
            )
        committed_target_state = (
            PlanItemState.BLOCKED
            if proposed_target_state in {PlanItemState.ACTIVE, PlanItemState.READY}
            and not budget_decision.continuation_authorized
            else proposed_target_state
        )
        transitioned = tuple(
            item.model_copy(update={"state": committed_target_state})
            if item.item_id == active_item.item_id
            and item.state is not committed_target_state
            else item
            for item in predecessor.items
        )
        transitioned_by_id = {item.item_id: item for item in transitioned}
        promoted = tuple(
            item.model_copy(update={"state": PlanItemState.READY})
            if item.state is PlanItemState.CANDIDATE
            and all(
                transitioned_by_id[dependency].state is PlanItemState.COMPLETED
                for dependency in item.depends_on
            )
            else item
            for item in transitioned
        )

        # Legacy adapters may still commit independently. The production phase
        # keeps its real predecessor and advances only the local budget cursor.
        if _candidate is None:
            state = codec.read_fold(reader, task.execution_id)
            view = reader.read_lifecycle_view(task.execution_id)
        replay = codec.replay_body(
            state,
            command_id=command_id,
            command_payload_sha256=semantic,
            event_type=STEP_CLOSED_EVENT,
        )
        if replay is not None:
            if not isinstance(replay, StepClosedEventData):
                raise B05CorruptionError("Step close replay type conflicts")
            progress_replay = codec.replay_body(
                state,
                command_id=command_id,
                command_payload_sha256=semantic,
                event_type=PROGRESS_COMMITTED_EVENT,
            )
            plan_replay = (
                codec.replay_body(
                    state,
                    command_id=command_id,
                    command_payload_sha256=semantic,
                    event_type=PLAN_COMMITTED_EVENT,
                )
                if replay.step.plan_revision_id != replay.new_plan_revision_id
                else None
            )
            if not isinstance(progress_replay, ProgressCommittedEventData):
                raise B05CorruptionError("Step close replay is incomplete")
            return StepCloseResult(
                step=replay.step,
                progress=progress_replay,
                plan=_replayed_close_plan(state, replay, progress_replay, plan_replay),
            )
        _require_open_prepared(state, prepared)
        current_predecessor = latest_plan_revision(state)
        current_session = view.current_session
        if (
            current_predecessor != predecessor
            or view.task_execution.current_plan_revision_id
            != predecessor.plan_revision_id
            or view.generation != continuation_request.generation
            or current_session is None
            or current_session.session_id != continuation_request.session_id
            or current_session.lease_id != continuation_request.lease_id
            or current_session.lease_owner_ref != lease_owner_ref
            or view.head_sequence < continuation_request.b04_head_sequence
        ):
            raise B05ConflictError(
                "B04 Step/plan/session facts changed after continuation decision"
            )
        successor_fence = lease_fence.model_copy(
            update={"ledger_sequence": view.head_sequence}
        )
        task = view.task_execution
        plan_changed = (
            promoted != predecessor.items
            or predecessor.generation_fence != view.generation
        )
        plan = predecessor
        if plan_changed:
            plan_id = _stable_ref(
                "plan",
                task.execution_id,
                predecessor.revision + 1,
                predecessor.plan_revision_id,
                "progress",
                prepared.step.step_id,
                semantic,
            )
            plan = predecessor.model_copy(
                update={
                    "plan_revision_id": plan_id,
                    "revision": predecessor.revision + 1,
                    "previous_plan_revision_id": predecessor.plan_revision_id,
                    "reason": (
                        "Controller committed the model-owned autonomous terminal "
                        "decision."
                        if terminal_completion
                        else "Controller committed the autonomous Agent turn and "
                        "preserved its continuation."
                        if is_autonomous_loop_plan(predecessor)
                        else "Controller committed verified Step progress and advanced "
                        "dependency-eligible items."
                    ),
                    "proposed_by": _owner(task),
                    "generation_fence": view.generation,
                    "items": promoted,
                    "committed_sequence": view.head_sequence + 1,
                    "committed_at_unix_ms": occurred_at_unix_ms,
                }
            ).validate_for_commit(task_execution=task)
        closed = prepared.step.model_copy(
            update={
                "state": StepState.CLOSED,
                "outcome": outcome,
                "unresolved_item_refs": tuple(
                    verification.verified_unresolved_item_refs
                ),
                "closed_at_unix_ms": occurred_at_unix_ms,
            }
        )
        closed_body = StepClosedEventData(
            step=closed,
            active_plan_item_id=prepared.activation.active_plan_item_id,
            evidence_refs=verification.verified_evidence_refs,
            unresolved_item_refs=verification.verified_unresolved_item_refs,
            provider_receipt_ref=verification.provider_receipt_ref,
            tool_receipt_refs=verification.tool_receipt_refs,
            closure_verification_sha256=verification.verification_sha256,
            new_plan_revision_id=plan.plan_revision_id,
        )
        progress_body = ProgressCommittedEventData(
            proposal=proposal,
            proposal_sha256=canonical_sha256(proposal),
            continuation=continuation,
            step_id=prepared.step.step_id,
            plan_item_id=active_item.item_id,
            controller_item_state=committed_target_state.value,
            closure_verification_sha256=verification.verification_sha256,
            budget_decision_ref=budget_decision.decision_ref,
            budget_decision_sha256=budget_decision.decision_sha256,
            predecessor_plan_revision_id=predecessor.plan_revision_id,
            predecessor_plan_sha256=canonical_sha256(predecessor),
            predecessor_plan_revision=predecessor.revision,
            new_plan_revision_id=plan.plan_revision_id,
        )
        basis = basis_from_view(view, successor_fence)
        closed_fact = codec.make_fact(
            event_type=STEP_CLOSED_EVENT,
            body=closed_body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis,
            previous_state=state,
            artifact_refs=verification.verified_evidence_refs,
        )
        progress_state = advance_fold_for_fact(
            state, closed_fact, generation=view.generation
        )
        progress_fact = codec.make_fact(
            event_type=PROGRESS_COMMITTED_EVENT,
            body=progress_body,
            command_id=command_id,
            command_payload_sha256=semantic,
            basis=basis,
            previous_state=progress_state,
            artifact_refs=verification.verified_evidence_refs,
        )
        next_state = advance_fold_for_fact(
            progress_state, progress_fact, generation=view.generation
        )
        facts = (closed_fact, progress_fact)
        if plan_changed:
            plan_body = PlanCommittedEventData(
                plan=plan,
                plan_sha256=canonical_sha256(plan),
                predecessor=PlanPredecessorFence(
                    plan_revision_id=predecessor.plan_revision_id,
                    plan_sha256=canonical_sha256(predecessor),
                    revision=predecessor.revision,
                    b04_head_sequence=view.head_sequence,
                    b04_head_transaction_sha256=view.head_transaction_sha256,
                    generation=view.generation,
                    lease_id=successor_fence.lease_id,
                ),
                proposal_sha256=canonical_sha256(proposal),
            )
            plan_fact = codec.make_fact(
                event_type=PLAN_COMMITTED_EVENT,
                body=plan_body,
                command_id=command_id,
                command_payload_sha256=semantic,
                basis=basis,
                previous_state=next_state,
            )
            facts += (plan_fact,)
            next_state = advance_fold_for_fact(
                next_state, plan_fact, generation=view.generation
            )
        if proposal_application is not None:
            application_fact = codec.make_fact(
                event_type=PROPOSAL_APPLIED_EVENT,
                body=proposal_applied_body(
                    proposal_application,
                    result_sha256=canonical_sha256(progress_body),
                ),
                command_id=command_id,
                command_payload_sha256=semantic,
                basis=basis,
                previous_state=next_state,
                artifact_refs=verification.verified_evidence_refs,
            )
            facts += (application_fact,)
        close_writer = writer.apply_fenced_domain_mutation if _candidate is None else _candidate.accept_close
        close_writer(
            task.execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=successor_fence,
            lease_owner_ref=lease_owner_ref,
            command_id=command_id,
            proposal=PerTaskMutationProposal(
                authority_ref=self._authority_ref,
                operation="b05.step.close_progress",
                task_phase=TaskPhase.EXECUTING,
                current_plan_revision_id=plan.plan_revision_id,
                facts=facts,
                occurred_at_unix_ms=occurred_at_unix_ms,
            ),
            observed_wall_clock_unix_ms=occurred_at_unix_ms,
        )
        return StepCloseResult(step=closed, progress=progress_body, plan=plan)


__all__ = [
    "B05_PROVIDER_EFFECT_AUTHORITY_REF",
    "B05_TOOL_EFFECT_AUTHORITY_REF",
    "BudgetPort",
    "CapabilityDisclosureSnapshot",
    "CompactPreparedStepSnapshot",
    "CompactStepPreparedEventData",
    "ChildExecutionPort",
    "ContextArtifactPort",
    "ContextProjectionRequest",
    "ContinuationBudgetRequest",
    "CursorKind",
    "DispatchRevocationPort",
    "EffectiveContextLimitSnapshot",
    "FinalContextProjection",
    "FrozenRouteSnapshot",
    "FrozenStepToolDisclosureRef",
    "FrozenStepToolAuthority",
    "FrozenTaskToolCatalogRef",
    "IMMUTABLE_PROMPT_MEDIA_TYPE",
    "IncompleteStepGrantSnapshot",
    "IncompleteStepGrantState",
    "PreparedStepSnapshot",
    "ProviderAtomicExecutor",
    "ProviderEffectIntentVerifier",
    "ProviderExecutionResult",
    "ProviderReconcileResult",
    "ProviderReconcileState",
    "ProgressBudgetDecision",
    "ProgressBudgetPort",
    "ReferencedPreparedStepSnapshot",
    "ReferencedStepPreparedEventData",
    "ReferencedStepProjectionPreparedEventData",
    "RouteCapabilityPort",
    "STEP_CLOSED_EVENT",
    "STEP_CURSOR_EVENT",
    "STEP_PROJECTION_INTENT_EVENT",
    "TASK_TOOL_CATALOG_MEDIA_TYPE",
    "STEP_PROJECTION_PREPARED_AUTHORITY_REF",
    "STEP_PROJECTION_PREPARED_EVENT",
    "STEP_PROJECTION_PREPARED_BODY_CODEC",
    "STEP_PROJECTION_PREPARED_REFERENCE_BODY_REF",
    "STEP_PROJECTION_PREPARED_MEDIA_TYPE",
    "STEP_PREPARED_EVENT",
    "STEP_PREPARED_BODY_CODEC",
    "STEP_PREPARED_COMPACT_BODY_REF",
    "STEP_PREPARED_REFERENCE_BODY_REF",
    "StepBudgetGrant",
    "StepBudgetPredecessorFence",
    "StepBudgetRequest",
    "StepBudgetSettlementBinding",
    "StepClosedEventData",
    "StepCloseResult",
    "StepController",
    "StepClosureVerification",
    "StepCursorEventData",
    "StepExecutionCursor",
    "StepEffectIntentVerifier",
    "StepPreparedEventData",
    "StepOutcomeEvidenceVerifier",
    "StepProgressPolicyDecision",
    "StepReservationLimits",
    "StepProgressPolicyPort",
    "StepProjectionIntentAuthorityPort",
    "StepProjectionIntentEventData",
    "StepProjectionPolicyBaseline",
    "StepProjectionPreparedAuthorityRef",
    "StepProjectionPreparedEventData",
    "StepProjectionPreparedRecord",
    "StepToolDisclosureIntent",
    "TaskActivationSnapshot",
    "ToolExecutionPort",
    "ToolEffectIntentVerifier",
    "ToolExecutionResult",
    "ToolInvocationRequest",
    "ToolReconcileResult",
    "UnpreparedStepGrantSettlement",
    "UnpreparedStepGrantSettlementRequest",
    "calculate_effective_context_limit",
    "context_projection_request_from_intent",
    "latest_cursor",
    "open_prepared_steps",
    "projection_intent_items",
    "step_budget_request_from_grant",
    "step_budget_request_from_projection_prepared",
    "step_projection_artifact_refs",
    "step_prepared_event_artifact_refs",
    "b05_event_artifact_dependencies",
    "resolve_step_projection_authority",
    "step_projection_prepared_ref",
]
