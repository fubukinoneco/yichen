from __future__ import annotations

import re
from collections.abc import Mapping
from enum import StrEnum
from typing import Callable, Literal, Protocol

from pydantic import Field, JsonValue, model_validator

from .contracts import (
    ArtifactRef,
    BudgetVector,
    ChildAllocationProposal,
    PlanRevision,
    ProposalFailureClass,
    RequiredTrue,
    StepOutcome,
    WorkbenchV2Contract,
    canonical_sha256,
)
from .steps import (
    PreparedStepSnapshot,
    ProgressProposal,
    StepClosureVerification,
    StepProgressPolicyDecision,
)
from .planning import is_autonomous_loop_plan


PROGRESS_SCHEMA_VERSION: Literal["1.0"] = "1.0"
PROGRESS_OBSERVATION_EVENT = "b06.progress.observation_recorded"
PROGRESS_ASSESSMENT_EVENT = "b06.progress.assessment_recorded"
_SHA256_PATTERN = r"^[0-9a-f]{64}$"


def _json_ready(value: object) -> JsonValue:
    if isinstance(value, WorkbenchV2Contract):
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


class ProgressError(RuntimeError):
    code = "llm.workbench.v2.progress_error"


class ProgressDormantError(ProgressError):
    code = "llm.workbench.v2.progress_dormant"


class ProgressConflictError(ProgressError):
    code = "llm.workbench.v2.progress_conflict"


class ProgressFailureClass(StrEnum):
    NONE = "none"
    TRANSIENT_NETWORK = "transient_network"
    RATE_LIMITED = "rate_limited"
    CREDENTIAL = "credential"
    PROVIDER_UNAVAILABLE = "provider_unavailable"
    TOOL_UNAVAILABLE = "tool_unavailable"
    BUDGET_SOFT_EXHAUSTED = "budget_soft_exhausted"
    BUDGET_UNAVAILABLE = "budget_unavailable"
    POLICY_REJECTED = "policy_rejected"
    EMPTY_RESULT = "empty_result"
    DUPLICATE_RESULT = "duplicate_result"
    PERMANENT = "permanent"
    PROTOCOL = "protocol"
    CANCELLED = "cancelled"
    OUTCOME_UNKNOWN = "outcome_unknown"


class ProgressDisposition(StrEnum):
    SUBSTANTIVE = "substantive"
    CONFLICT_DISCOVERED = "conflict_discovered"
    JUSTIFIED_RETRY = "justified_retry"
    NO_PROGRESS = "no_progress"
    OUTCOME_UNKNOWN = "outcome_unknown"


class ProgressObservation(WorkbenchV2Contract):
    """Controller-verified research and evidence facts for one Attempt/Step.

    Technical success is deliberately only an observation. It never implies
    semantic progress without a source/content/evidence/conflict/unknown delta.
    """

    schema_version: Literal["1.0"] = PROGRESS_SCHEMA_VERSION
    observation_id: str = Field(min_length=1, max_length=192)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    query_intent: str = Field(min_length=1, max_length=4_096)
    normalized_query_cluster: str = Field(min_length=1, max_length=512)
    source_digests: tuple[str, ...] = Field(default=(), max_length=2_048)
    page_content_digests: tuple[str, ...] = Field(default=(), max_length=2_048)
    evidence_coverage_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    conflict_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    unresolved_before: tuple[str, ...] = Field(default=(), max_length=2_048)
    unresolved_after: tuple[str, ...] = Field(default=(), max_length=2_048)
    verified_evidence_refs: tuple[ArtifactRef, ...] = Field(
        default=(), max_length=512
    )
    failure_class: ProgressFailureClass
    technical_success: bool
    executed: bool | None
    outcome_known: bool
    duplicate_revision_reason: str | None = Field(
        default=None, min_length=1, max_length=4_096
    )
    receipt_ref: str | None = Field(default=None, min_length=1, max_length=192)
    observed_at_unix_ms: int = Field(ge=0)
    verified_by_controller: RequiredTrue

    @model_validator(mode="after")
    def validate_observation(self) -> "ProgressObservation":
        digest_groups = (self.source_digests, self.page_content_digests)
        if any(
            any(re.fullmatch(_SHA256_PATTERN, item) is None for item in group)
            for group in digest_groups
        ):
            raise ValueError("source and page content digests must be lowercase SHA-256")
        unique_groups = (
            self.source_digests,
            self.page_content_digests,
            self.evidence_coverage_refs,
            self.conflict_refs,
            self.unresolved_before,
            self.unresolved_after,
        )
        if any(len(set(group)) != len(group) for group in unique_groups):
            raise ValueError("progress observation fact lists must be unique")
        if self.query_intent != self.query_intent.strip():
            raise ValueError("query intent must be trimmed")
        if self.normalized_query_cluster != self.normalized_query_cluster.strip():
            raise ValueError("normalized query cluster must be trimmed")
        if self.duplicate_revision_reason is not None and (
            self.duplicate_revision_reason != self.duplicate_revision_reason.strip()
        ):
            raise ValueError("duplicate revision reason must be trimmed")
        if self.outcome_known != (self.executed is not None):
            raise ValueError("known outcomes require an explicit executed fact")
        if not self.outcome_known and (
            self.failure_class is not ProgressFailureClass.OUTCOME_UNKNOWN
            or self.receipt_ref is None
            or self.technical_success
        ):
            raise ValueError("unknown outcomes require their failure class and receipt")
        if self.outcome_known and (
            self.failure_class is ProgressFailureClass.OUTCOME_UNKNOWN
        ):
            raise ValueError("known outcomes cannot claim outcome_unknown")
        if self.technical_success and self.executed is not True:
            raise ValueError("technical success requires a known executed outcome")
        if self.technical_success and self.failure_class not in {
            ProgressFailureClass.NONE,
            ProgressFailureClass.EMPTY_RESULT,
            ProgressFailureClass.DUPLICATE_RESULT,
        }:
            raise ValueError("technical success conflicts with the failure class")
        if not self.technical_success and self.failure_class is ProgressFailureClass.NONE:
            raise ValueError("technical failure requires a classified failure")
        if self.executed is False and (
            self.technical_success
            or self.source_digests
            or self.page_content_digests
            or self.evidence_coverage_refs
            or self.conflict_refs
            or self.verified_evidence_refs
            or set(self.unresolved_before) != set(self.unresolved_after)
        ):
            raise ValueError(
                "not-executed observations cannot claim evidence or unknown reduction"
            )
        return self


class ProgressAssessment(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROGRESS_SCHEMA_VERSION
    assessment_id: str = Field(min_length=1, max_length=192)
    observation_id: str = Field(min_length=1, max_length=192)
    observation_sha256: str = Field(pattern=_SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    query_intent: str = Field(min_length=1, max_length=4_096)
    normalized_query_cluster: str = Field(min_length=1, max_length=512)
    new_source_digests: tuple[str, ...] = Field(default=(), max_length=2_048)
    repeated_source_digests: tuple[str, ...] = Field(default=(), max_length=2_048)
    new_page_content_digests: tuple[str, ...] = Field(default=(), max_length=2_048)
    repeated_page_content_digests: tuple[str, ...] = Field(
        default=(), max_length=2_048
    )
    new_evidence_coverage_refs: tuple[str, ...] = Field(
        default=(), max_length=2_048
    )
    repeated_evidence_coverage_refs: tuple[str, ...] = Field(
        default=(), max_length=2_048
    )
    new_conflict_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    unknowns_reduced: tuple[str, ...] = Field(default=(), max_length=2_048)
    unknowns_remaining: tuple[str, ...] = Field(default=(), max_length=2_048)
    query_cluster_seen_before: bool
    duplicate_without_revision_reason: bool
    legitimate_revision_reason: str | None = Field(
        default=None, min_length=1, max_length=4_096
    )
    failure_class: ProgressFailureClass
    disposition: ProgressDisposition
    technical_success: bool
    executed: bool | None
    outcome_known: bool
    factual_progress: bool
    marginal_value_bps: int = Field(ge=0, le=10_000)
    verified_evidence_refs: tuple[ArtifactRef, ...] = Field(
        default=(), max_length=512
    )
    assessed_at_unix_ms: int = Field(ge=0)
    assessed_by_controller: RequiredTrue
    assessment_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_assessment(self) -> "ProgressAssessment":
        unsigned = self.model_dump(mode="json", exclude={"assessment_sha256"})
        if canonical_sha256(unsigned) != self.assessment_sha256:
            raise ValueError("progress assessment digest does not match")
        if self.factual_progress != (
            self.disposition
            in {
                ProgressDisposition.SUBSTANTIVE,
                ProgressDisposition.CONFLICT_DISCOVERED,
            }
        ):
            raise ValueError("progress disposition conflicts with factual progress")
        if self.duplicate_without_revision_reason and (
            not self.query_cluster_seen_before
            or self.legitimate_revision_reason is not None
            or self.factual_progress
        ):
            raise ValueError("duplicate-without-reason facts are inconsistent")
        if self.outcome_known != (
            self.disposition is not ProgressDisposition.OUTCOME_UNKNOWN
        ):
            raise ValueError("progress disposition conflicts with outcome knowledge")
        if self.technical_success and self.executed is not True:
            raise ValueError("assessment technical success requires execution")
        return self


class ProgressObservationBindingVerification(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROGRESS_SCHEMA_VERSION
    authority_ref: str = Field(min_length=1, max_length=192)
    observation_sha256: str = Field(pattern=_SHA256_PATTERN)
    execution_id: str = Field(min_length=1, max_length=192)
    generation: int = Field(ge=1)
    main_agent_owner_sha256: str = Field(pattern=_SHA256_PATTERN)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    session_id: str = Field(min_length=1, max_length=192)
    lease_id: str = Field(min_length=1, max_length=192)
    plan_revision_id: str = Field(min_length=1, max_length=192)
    step_id: str = Field(min_length=1, max_length=192)
    plan_item_id: str = Field(min_length=1, max_length=192)
    attempt_ref: str = Field(min_length=1, max_length=192)
    receipt_ref: str | None = Field(default=None, min_length=1, max_length=192)
    artifact_lineage_sha256: str = Field(pattern=_SHA256_PATTERN)
    verification_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self) -> "ProgressObservationBindingVerification":
        unsigned = self.model_dump(mode="json", exclude={"verification_sha256"})
        if canonical_sha256(unsigned) != self.verification_sha256:
            raise ValueError("progress observation binding digest does not match")
        return self


class ProgressObservationRecorded(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROGRESS_SCHEMA_VERSION
    observation: ProgressObservation
    observation_sha256: str = Field(pattern=_SHA256_PATTERN)
    binding_verification: ProgressObservationBindingVerification

    @model_validator(mode="after")
    def validate_digest(self) -> "ProgressObservationRecorded":
        if canonical_sha256(self.observation) != self.observation_sha256:
            raise ValueError("progress observation event digest does not match")
        verification = self.binding_verification
        if (
            verification.observation_sha256 != self.observation_sha256
            or verification.execution_id != self.observation.execution_id
            or verification.generation != self.observation.generation
            or verification.step_id != self.observation.step_id
            or verification.plan_item_id != self.observation.plan_item_id
            or verification.attempt_ref != self.observation.attempt_ref
            or verification.receipt_ref != self.observation.receipt_ref
            or verification.artifact_lineage_sha256
            != canonical_sha256(
                [
                    item.model_dump(mode="json")
                    for item in self.observation.verified_evidence_refs
                ]
            )
        ):
            raise ValueError("progress observation binding verification is not exact")
        return self


class ProgressAssessmentRecorded(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROGRESS_SCHEMA_VERSION
    assessment: ProgressAssessment
    assessment_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self) -> "ProgressAssessmentRecorded":
        if canonical_sha256(self.assessment) != self.assessment_sha256:
            raise ValueError("progress assessment event digest does not match")
        return self


def progress_event_registry() -> dict[str, type[WorkbenchV2Contract]]:
    return {
        PROGRESS_OBSERVATION_EVENT: ProgressObservationRecorded,
        PROGRESS_ASSESSMENT_EVENT: ProgressAssessmentRecorded,
    }


class ProgressEvaluator:
    """Deterministic factual delta evaluator; it has no fixed retry-count kill."""

    def assess(
        self,
        observation: ProgressObservation,
        *,
        history: tuple[ProgressObservation, ...],
    ) -> ProgressAssessment:
        prior_sources = {item for row in history for item in row.source_digests}
        prior_pages = {item for row in history for item in row.page_content_digests}
        prior_coverage = {
            item for row in history for item in row.evidence_coverage_refs
        }
        prior_conflicts = {item for row in history for item in row.conflict_refs}
        prior_clusters = {row.normalized_query_cluster for row in history}

        new_sources = tuple(
            item for item in observation.source_digests if item not in prior_sources
        )
        repeated_sources = tuple(
            item for item in observation.source_digests if item in prior_sources
        )
        new_pages = tuple(
            item
            for item in observation.page_content_digests
            if item not in prior_pages
        )
        repeated_pages = tuple(
            item
            for item in observation.page_content_digests
            if item in prior_pages
        )
        new_coverage = tuple(
            item
            for item in observation.evidence_coverage_refs
            if item not in prior_coverage
        )
        repeated_coverage = tuple(
            item
            for item in observation.evidence_coverage_refs
            if item in prior_coverage
        )
        new_conflicts = tuple(
            item for item in observation.conflict_refs if item not in prior_conflicts
        )
        after_unknowns = set(observation.unresolved_after)
        unknowns_reduced = tuple(
            item for item in observation.unresolved_before if item not in after_unknowns
        )
        cluster_seen = observation.normalized_query_cluster in prior_clusters
        has_delta = bool(
            new_sources
            or new_pages
            or new_coverage
            or new_conflicts
            or unknowns_reduced
        )
        legitimate_reason = observation.duplicate_revision_reason if cluster_seen else None
        duplicate_without_reason = (
            cluster_seen and not has_delta and legitimate_reason is None
        )

        if observation.executed is False:
            disposition = ProgressDisposition.NO_PROGRESS
        elif not observation.outcome_known:
            disposition = ProgressDisposition.OUTCOME_UNKNOWN
        elif has_delta and new_conflicts:
            disposition = ProgressDisposition.CONFLICT_DISCOVERED
        elif has_delta:
            disposition = ProgressDisposition.SUBSTANTIVE
        elif (
            observation.failure_class
            is ProgressFailureClass.BUDGET_SOFT_EXHAUSTED
        ):
            # The durable B06/B09 refusal is itself the controller-verified
            # reason for a new Attempt.  It is not a model-authored retry hint
            # and therefore does not require a duplicate-revision reason.
            disposition = ProgressDisposition.JUSTIFIED_RETRY
        elif legitimate_reason is not None and observation.failure_class in {
            ProgressFailureClass.TRANSIENT_NETWORK,
            ProgressFailureClass.RATE_LIMITED,
            ProgressFailureClass.PROVIDER_UNAVAILABLE,
            ProgressFailureClass.TOOL_UNAVAILABLE,
        }:
            disposition = ProgressDisposition.JUSTIFIED_RETRY
        else:
            disposition = ProgressDisposition.NO_PROGRESS

        score = min(
            10_000,
            len(new_coverage) * 2_500
            + len(unknowns_reduced) * 2_000
            + len(new_pages) * 1_000
            + len(new_sources) * 500
            + len(new_conflicts) * 1_000
            + (250 if disposition is ProgressDisposition.JUSTIFIED_RETRY else 0),
        )
        values = {
            "schema_version": PROGRESS_SCHEMA_VERSION,
            "assessment_id": f"progress-assessment-{canonical_sha256(observation)[:48]}",
            "observation_id": observation.observation_id,
            "observation_sha256": canonical_sha256(observation),
            "execution_id": observation.execution_id,
            "generation": observation.generation,
            "step_id": observation.step_id,
            "plan_item_id": observation.plan_item_id,
            "attempt_ref": observation.attempt_ref,
            "query_intent": observation.query_intent,
            "normalized_query_cluster": observation.normalized_query_cluster,
            "new_source_digests": new_sources,
            "repeated_source_digests": repeated_sources,
            "new_page_content_digests": new_pages,
            "repeated_page_content_digests": repeated_pages,
            "new_evidence_coverage_refs": new_coverage,
            "repeated_evidence_coverage_refs": repeated_coverage,
            "new_conflict_refs": new_conflicts,
            "unknowns_reduced": unknowns_reduced,
            "unknowns_remaining": observation.unresolved_after,
            "query_cluster_seen_before": cluster_seen,
            "duplicate_without_revision_reason": duplicate_without_reason,
            "legitimate_revision_reason": legitimate_reason,
            "failure_class": observation.failure_class,
            "disposition": disposition,
            "technical_success": observation.technical_success,
            "executed": observation.executed,
            "outcome_known": observation.outcome_known,
            "factual_progress": disposition
            in {
                ProgressDisposition.SUBSTANTIVE,
                ProgressDisposition.CONFLICT_DISCOVERED,
            },
            "marginal_value_bps": score,
            "verified_evidence_refs": observation.verified_evidence_refs,
            "assessed_at_unix_ms": observation.observed_at_unix_ms,
            "assessed_by_controller": True,
        }
        return ProgressAssessment(
            **values,
            assessment_sha256=_fields_sha256(values),
        )


class ProgressAssessmentSource(Protocol):
    def assessment_for_step(
        self, execution_id: str, step_id: str
    ) -> ProgressAssessment | None: ...

    def assessments_for_execution(
        self, execution_id: str
    ) -> tuple[ProgressAssessment, ...]: ...

    def reconciled_progress_assessment_refs(
        self, execution_id: str
    ) -> tuple[str, ...]: ...

    def open_budget_liability_refs(self, execution_id: str) -> tuple[str, ...]: ...


class ProgressPolicyAdapter:
    """B05 policy adapter backed only by controller-verified progress facts."""

    def __init__(
        self,
        source: ProgressAssessmentSource | None,
        *,
        policy_ref: str = "policy:b06-progress-v1",
        child_allocation_normalizer: Callable[..., tuple[ChildAllocationProposal, ...]]
        | None = None,
        child_continuation_normalizer: Callable[..., BudgetVector] | None = None,
    ) -> None:
        self._source = source
        self._policy_ref = policy_ref
        self._child_allocation_normalizer = child_allocation_normalizer
        self._child_continuation_normalizer = child_continuation_normalizer

    def decide_progress(
        self,
        *,
        plan: PlanRevision,
        prepared: PreparedStepSnapshot,
        outcome: StepOutcome,
        proposal: ProgressProposal,
        verification: StepClosureVerification,
    ) -> StepProgressPolicyDecision:
        if self._source is None:
            raise ProgressDormantError("progress assessment source is not composed")
        assessment = self._source.assessment_for_step(
            prepared.activation.execution_id,
            prepared.step.step_id,
        )
        if assessment is None:
            raise ProgressDormantError("verified progress assessment is unavailable")
        if (
            assessment.generation != prepared.step.generation
            or assessment.plan_item_id != prepared.activation.active_plan_item_id
        ):
            raise ProgressConflictError("progress assessment belongs to another Step")
        assessed_evidence = {
            canonical_sha256(item) for item in assessment.verified_evidence_refs
        }
        verified_evidence = {
            canonical_sha256(item) for item in verification.verified_evidence_refs
        }
        if not verified_evidence <= assessed_evidence:
            raise ProgressConflictError(
                "model evidence is not covered by controller progress facts"
            )

        approved_child_allocations: tuple[ChildAllocationProposal, ...] = ()
        child_setup_requested = (
            outcome is StepOutcome.COMPLETED
            and assessment.failure_class is ProgressFailureClass.NONE
            and bool(proposal.child_allocations)
            and self._child_allocation_normalizer is not None
        )
        if child_setup_requested:
            approved_child_allocations = self._child_allocation_normalizer(
                plan=plan,
                prepared=prepared,
                proposal=proposal,
            )
            if type(approved_child_allocations) is not tuple:
                raise ProgressConflictError(
                    "Child allocation normalizer returned foreign facts"
                )
            if approved_child_allocations and (
                len(approved_child_allocations) != len(proposal.child_allocations)
                or any(
                    type(item) is not ChildAllocationProposal
                    for item in approved_child_allocations
                )
                or {
                    item.candidate_ref for item in approved_child_allocations
                }
                != {item.candidate_ref for item in proposal.child_allocations}
                or len(
                    {
                        canonical_sha256(item)
                        for item in approved_child_allocations
                    }
                )
                != len(approved_child_allocations)
            ):
                raise ProgressConflictError(
                    "Child allocation normalizer returned foreign, duplicate, or partial facts"
                )

        autonomous_loop = is_autonomous_loop_plan(plan)
        if autonomous_loop:
            # Every nonterminal provider turn is just another turn in the same
            # model-owned Task. The framework neither promotes nor rejects the
            # business work and never manufactures an inspection stage.
            item_state = "active"
        else:
            # This state machine is retained only to resume Tasks admitted by
            # the former staged controller protocol.
            if assessment.failure_class is ProgressFailureClass.BUDGET_UNAVAILABLE:
                item_state = "blocked"
            elif child_setup_requested:
                item_state = (
                    "completed" if approved_child_allocations else "abandoned"
                )
            elif (
                outcome is StepOutcome.COMPLETED
                and assessment.factual_progress
                and verification.verified_evidence_refs
            ):
                item_state = "completed"
            elif assessment.failure_class in {
                ProgressFailureClass.CREDENTIAL,
                ProgressFailureClass.POLICY_REJECTED,
                ProgressFailureClass.PERMANENT,
                ProgressFailureClass.PROTOCOL,
                ProgressFailureClass.CANCELLED,
                ProgressFailureClass.OUTCOME_UNKNOWN,
            }:
                item_state = "blocked"
            elif (
                assessment.failure_class
                is ProgressFailureClass.BUDGET_SOFT_EXHAUSTED
                and assessment.disposition is ProgressDisposition.JUSTIFIED_RETRY
            ):
                item_state = "ready"
            elif (
                outcome is StepOutcome.COMPLETED
                and assessment.failure_class is ProgressFailureClass.NONE
                and verification.tool_receipt_refs
                and not verification.verified_evidence_refs
            ):
                item_state = (
                    "ready"
                    if prepared.activation.active_plan_item_id
                    in plan.goal_coverage_item_ids
                    else "completed"
                )
            else:
                item_state = "abandoned"

        failure_class = _proposal_failure_class(assessment)
        normalized_requested_tranche = proposal.requested_tranche
        if approved_child_allocations:
            if self._child_continuation_normalizer is None:
                raise ProgressConflictError(
                    "approved Child allocations lack parent continuation authority"
                )
            normalized_requested_tranche = self._child_continuation_normalizer(
                proposal=proposal,
                approved_allocations=approved_child_allocations,
            )
            if type(normalized_requested_tranche) is not BudgetVector:
                raise ProgressConflictError(
                    "Child continuation normalizer returned a foreign budget"
                )
        values = {
            "schema_version": PROGRESS_SCHEMA_VERSION,
            "policy_ref": self._policy_ref,
            "plan_sha256": canonical_sha256(plan),
            "proposal_sha256": canonical_sha256(proposal),
            "verification_sha256": verification.verification_sha256,
            "outcome": outcome,
            "controller_item_state": item_state,
            "failure_class": failure_class,
            "normalized_next_actions": proposal.next_actions,
            "normalized_stop_conditions": proposal.stop_conditions,
            "normalized_requested_tranche": normalized_requested_tranche,
            "approved_child_allocations": approved_child_allocations,
            "progress_assessment_ref": assessment.assessment_id,
            "progress_assessment_sha256": assessment.assessment_sha256,
        }
        return StepProgressPolicyDecision(
            **values,
            decision_sha256=_fields_sha256(values),
        )

    def assess_finalization(
        self,
        execution_id: str,
        *,
        required_coverage_refs: tuple[str, ...],
    ) -> "ProgressFinalizationAssessment":
        if self._source is None:
            raise ProgressDormantError("progress assessment source is not composed")
        assessments = self._source.assessments_for_execution(execution_id)
        covered = {
            ref for item in assessments for ref in item.new_evidence_coverage_refs
        }
        required = set(required_coverage_refs)
        current_unknowns: set[str] = set()
        for item in assessments:
            current_unknowns.difference_update(item.unknowns_reduced)
            current_unknowns.update(item.unknowns_remaining)
        blocking_unknowns = tuple(sorted(current_unknowns))
        reconciliation_reader = getattr(
            self._source,
            "reconciled_progress_assessment_refs",
            None,
        )
        reconciled = (
            set(reconciliation_reader(execution_id))
            if reconciliation_reader is not None
            else set()
        )
        unresolved_unknown_outcomes = tuple(
            item.assessment_id
            for item in assessments
            if item.disposition is ProgressDisposition.OUTCOME_UNKNOWN
            and item.assessment_id not in reconciled
        )
        liability_reader = getattr(
            self._source,
            "open_budget_liability_refs",
            None,
        )
        open_liabilities = (
            tuple(liability_reader(execution_id))
            if liability_reader is not None
            else ("budget-liability-source-unavailable",)
        )
        values = {
            "schema_version": PROGRESS_SCHEMA_VERSION,
            "execution_id": execution_id,
            "assessment_refs": tuple(item.assessment_id for item in assessments),
            "uncovered_coverage_refs": tuple(sorted(required - covered)),
            "blocking_unknown_refs": blocking_unknowns,
            "unknown_outcome_assessment_refs": unresolved_unknown_outcomes,
            "open_budget_liability_refs": open_liabilities,
            "finalizable": not (
                required - covered
                or blocking_unknowns
                or unresolved_unknown_outcomes
                or open_liabilities
            ),
        }
        return ProgressFinalizationAssessment(
            **values,
            finalization_sha256=_fields_sha256(values),
        )


class ProgressFinalizationAssessment(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = PROGRESS_SCHEMA_VERSION
    execution_id: str = Field(min_length=1, max_length=192)
    assessment_refs: tuple[str, ...] = Field(default=(), max_length=100_000)
    uncovered_coverage_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    blocking_unknown_refs: tuple[str, ...] = Field(default=(), max_length=2_048)
    unknown_outcome_assessment_refs: tuple[str, ...] = Field(
        default=(), max_length=2_048
    )
    open_budget_liability_refs: tuple[str, ...] = Field(
        default=(), max_length=100_000
    )
    finalizable: bool
    finalization_sha256: str = Field(pattern=_SHA256_PATTERN)

    @model_validator(mode="after")
    def validate_digest(self) -> "ProgressFinalizationAssessment":
        unsigned = self.model_dump(mode="json", exclude={"finalization_sha256"})
        if canonical_sha256(unsigned) != self.finalization_sha256:
            raise ValueError("progress finalization digest does not match")
        expected = not (
            self.uncovered_coverage_refs
            or self.blocking_unknown_refs
            or self.unknown_outcome_assessment_refs
            or self.open_budget_liability_refs
        )
        if self.finalizable != expected:
            raise ValueError("progress finalization boolean conflicts with facts")
        return self


def _proposal_failure_class(
    assessment: ProgressAssessment,
) -> ProposalFailureClass:
    mapping = {
        ProgressFailureClass.NONE: ProposalFailureClass.NONE,
        ProgressFailureClass.TRANSIENT_NETWORK: ProposalFailureClass.TRANSIENT,
        ProgressFailureClass.RATE_LIMITED: ProposalFailureClass.TRANSIENT,
        ProgressFailureClass.CREDENTIAL: ProposalFailureClass.POLICY_BLOCKED,
        ProgressFailureClass.PROVIDER_UNAVAILABLE: (
            ProposalFailureClass.PROVIDER_UNAVAILABLE
        ),
        ProgressFailureClass.TOOL_UNAVAILABLE: ProposalFailureClass.TOOL_UNAVAILABLE,
        ProgressFailureClass.BUDGET_SOFT_EXHAUSTED: ProposalFailureClass.TRANSIENT,
        ProgressFailureClass.BUDGET_UNAVAILABLE: ProposalFailureClass.POLICY_BLOCKED,
        ProgressFailureClass.POLICY_REJECTED: ProposalFailureClass.POLICY_BLOCKED,
        ProgressFailureClass.EMPTY_RESULT: ProposalFailureClass.EVIDENCE_GAP,
        ProgressFailureClass.DUPLICATE_RESULT: ProposalFailureClass.ZERO_PROGRESS,
        ProgressFailureClass.PERMANENT: ProposalFailureClass.EVIDENCE_GAP,
        ProgressFailureClass.PROTOCOL: ProposalFailureClass.POLICY_BLOCKED,
        ProgressFailureClass.CANCELLED: ProposalFailureClass.POLICY_BLOCKED,
        ProgressFailureClass.OUTCOME_UNKNOWN: ProposalFailureClass.OUTCOME_UNKNOWN,
    }
    if assessment.duplicate_without_revision_reason:
        return ProposalFailureClass.ZERO_PROGRESS
    return mapping[assessment.failure_class]


__all__ = [
    "PROGRESS_ASSESSMENT_EVENT",
    "PROGRESS_OBSERVATION_EVENT",
    "ProgressAssessment",
    "ProgressAssessmentRecorded",
    "ProgressAssessmentSource",
    "ProgressConflictError",
    "ProgressDisposition",
    "ProgressDormantError",
    "ProgressError",
    "ProgressEvaluator",
    "ProgressFailureClass",
    "ProgressFinalizationAssessment",
    "ProgressObservation",
    "ProgressObservationBindingVerification",
    "ProgressObservationRecorded",
    "ProgressPolicyAdapter",
    "progress_event_registry",
]
