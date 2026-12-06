from __future__ import annotations

from dataclasses import dataclass

import pytest
from pydantic import ValidationError

from types import SimpleNamespace

from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    ArtifactRef,
    BudgetVector,
    ChildAllocationProposal,
    ProposalFailureClass,
    StepOutcome,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.planning import ProgressProposal
from core.yichen_llm_workbench.v2.progress import (
    ProgressDisposition,
    ProgressConflictError,
    ProgressEvaluator,
    ProgressFailureClass,
    ProgressObservation,
    ProgressPolicyAdapter,
)
from core.yichen_llm_workbench.v2.steps import StepClosureVerification
from tests.yichen_llm_workbench.v2.semantic_fixtures import validated_active_plan


NOW = 1_777_000_000_200


def _sha(character: str) -> str:
    return character * 64


def _artifact(character: str = "a") -> ArtifactRef:
    return ArtifactRef(
        artifact_ref=f"artifact-{character}",
        sha256=_sha(character),
        media_type="application/json",
        size_bytes=17,
    )


def _observation(
    observation_id: str,
    *,
    cluster: str = "intent:primary",
    sources: tuple[str, ...] = (),
    pages: tuple[str, ...] = (),
    coverage: tuple[str, ...] = (),
    conflicts: tuple[str, ...] = (),
    unresolved_before: tuple[str, ...] = (),
    unresolved_after: tuple[str, ...] = (),
    evidence: tuple[ArtifactRef, ...] = (),
    failure: ProgressFailureClass = ProgressFailureClass.NONE,
    technical_success: bool = True,
    executed: bool | None = True,
    outcome_known: bool = True,
    duplicate_reason: str | None = None,
    receipt_ref: str | None = "receipt-1",
    plan_item_id: str = "item-1",
) -> ProgressObservation:
    return ProgressObservation(
        observation_id=observation_id,
        execution_id="execution-1",
        generation=1,
        step_id="step-1",
        plan_item_id=plan_item_id,
        attempt_ref=f"attempt-{observation_id}",
        query_intent="Find controller-verifiable evidence.",
        normalized_query_cluster=cluster,
        source_digests=sources,
        page_content_digests=pages,
        evidence_coverage_refs=coverage,
        conflict_refs=conflicts,
        unresolved_before=unresolved_before,
        unresolved_after=unresolved_after,
        verified_evidence_refs=evidence,
        failure_class=failure,
        technical_success=technical_success,
        executed=executed,
        outcome_known=outcome_known,
        duplicate_revision_reason=duplicate_reason,
        receipt_ref=receipt_ref,
        observed_at_unix_ms=NOW,
        verified_by_controller=True,
    )


def test_progress_is_factual_delta_not_tool_success_or_fixed_retry_count() -> None:
    evaluator = ProgressEvaluator()
    first = _observation(
        "obs-1",
        sources=(_sha("1"),),
        pages=(_sha("2"),),
        coverage=("criterion-1",),
        unresolved_before=("unknown-1", "unknown-2"),
        unresolved_after=("unknown-2",),
        evidence=(_artifact(),),
    )
    first_assessment = evaluator.assess(first, history=())
    assert first_assessment.factual_progress
    assert first_assessment.new_source_digests == (_sha("1"),)
    assert first_assessment.new_page_content_digests == (_sha("2"),)
    assert first_assessment.new_evidence_coverage_refs == ("criterion-1",)
    assert first_assessment.unknowns_reduced == ("unknown-1",)

    duplicate = _observation(
        "obs-2",
        sources=first.source_digests,
        pages=first.page_content_digests,
        coverage=first.evidence_coverage_refs,
        failure=ProgressFailureClass.DUPLICATE_RESULT,
    )
    duplicate_assessment = evaluator.assess(duplicate, history=(first,))
    assert duplicate_assessment.technical_success
    assert not duplicate_assessment.factual_progress
    assert duplicate_assessment.duplicate_without_revision_reason
    assert duplicate_assessment.disposition is ProgressDisposition.NO_PROGRESS

    history = (first,) + tuple(
        _observation(
            f"duplicate-{index}",
            sources=first.source_digests,
            pages=first.page_content_digests,
            failure=ProgressFailureClass.DUPLICATE_RESULT,
        )
        for index in range(30)
    )
    retry = _observation(
        "obs-retry",
        failure=ProgressFailureClass.TRANSIENT_NETWORK,
        technical_success=False,
        executed=True,
        duplicate_reason="Retry after a controller-observed transient transport reset.",
    )
    retry_assessment = evaluator.assess(retry, history=history)
    assert retry_assessment.disposition is ProgressDisposition.JUSTIFIED_RETRY
    assert retry_assessment.marginal_value_bps > 0


def test_conflict_and_partial_evidence_survive_technical_failure() -> None:
    evaluator = ProgressEvaluator()
    failed_with_evidence = _observation(
        "obs-partial",
        pages=(_sha("3"),),
        conflicts=("conflict-price-date",),
        evidence=(_artifact("b"),),
        failure=ProgressFailureClass.TRANSIENT_NETWORK,
        technical_success=False,
        executed=True,
    )
    assessment = evaluator.assess(failed_with_evidence, history=())
    assert assessment.factual_progress
    assert assessment.failure_class is ProgressFailureClass.TRANSIENT_NETWORK
    assert assessment.disposition is ProgressDisposition.CONFLICT_DISCOVERED


def test_only_controller_verified_soft_budget_refusal_justifies_new_attempt() -> None:
    evaluator = ProgressEvaluator()
    soft = _observation(
        "obs-budget-soft",
        failure=ProgressFailureClass.BUDGET_SOFT_EXHAUSTED,
        technical_success=False,
        executed=True,
    )
    unavailable = _observation(
        "obs-budget-unavailable",
        failure=ProgressFailureClass.BUDGET_UNAVAILABLE,
        technical_success=False,
        executed=True,
    )

    soft_assessment = evaluator.assess(soft, history=())
    unavailable_assessment = evaluator.assess(unavailable, history=())

    assert soft_assessment.disposition is ProgressDisposition.JUSTIFIED_RETRY
    assert unavailable_assessment.disposition is ProgressDisposition.NO_PROGRESS

    source = _AssessmentSource((soft_assessment,))
    proposal = ProgressProposal(
        summary="The controller refused the tool reservation before dispatch.",
        requested_tranche=BudgetVector(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Try the work in a new controller-approved Attempt.",),
        stop_conditions=("Stop if the controller denies continuation.",),
    )
    prepared = SimpleNamespace(
        activation=SimpleNamespace(
            execution_id="execution-1",
            active_plan_item_id="item-1",
        ),
        step=SimpleNamespace(step_id="step-1", generation=1),
    )
    verification = SimpleNamespace(
        verification_sha256=_sha("9"),
        verified_evidence_refs=(),
    )
    decision = ProgressPolicyAdapter(source).decide_progress(
        plan={"schema_version": "2.0", "plan_revision_id": "plan-1"},
        prepared=prepared,
        outcome=StepOutcome.FAILED,
        proposal=proposal,
        verification=verification,
    )
    assert decision.controller_item_state == "ready"
    assert decision.failure_class is ProposalFailureClass.TRANSIENT

    blocked = ProgressPolicyAdapter(
        _AssessmentSource((unavailable_assessment,))
    ).decide_progress(
        plan={"schema_version": "2.0", "plan_revision_id": "plan-1"},
        prepared=prepared,
        outcome=StepOutcome.FAILED,
        proposal=proposal,
        verification=verification,
    )
    assert blocked.controller_item_state == "blocked"
    assert blocked.failure_class is ProposalFailureClass.POLICY_BLOCKED


@pytest.mark.parametrize(
    "updates",
    [
        {"technical_success": True, "executed": False},
        {
            "technical_success": True,
            "executed": None,
            "outcome_known": False,
            "failure_class": ProgressFailureClass.OUTCOME_UNKNOWN,
        },
        {"technical_success": False, "failure_class": ProgressFailureClass.NONE},
        {
            "executed": False,
            "technical_success": False,
            "failure_class": ProgressFailureClass.POLICY_REJECTED,
            "source_digests": (_sha("4"),),
        },
        {
            "executed": False,
            "technical_success": False,
            "failure_class": ProgressFailureClass.POLICY_REJECTED,
            "unresolved_before": ("unknown-before-policy",),
            "unresolved_after": (),
        },
    ],
)
def test_progress_status_matrix_rejects_false_execution_claims(updates) -> None:
    payload = _observation("obs-base").model_dump(mode="python")
    payload.update(updates)
    with pytest.raises(ValidationError):
        ProgressObservation.model_validate(payload)

    payload = _observation("obs-base").model_dump(mode="python")
    payload["verified_by_controller"] = False
    with pytest.raises(ValidationError):
        ProgressObservation.model_validate(payload)


@dataclass
class _AssessmentSource:
    assessments: tuple
    reconciled: tuple[str, ...] = ()
    liabilities: tuple[str, ...] = ()

    def assessment_for_step(self, execution_id: str, step_id: str):
        return next(
            (
                item
                for item in reversed(self.assessments)
                if item.execution_id == execution_id and item.step_id == step_id
            ),
            None,
        )

    def assessments_for_execution(self, execution_id: str):
        return tuple(
            item for item in self.assessments if item.execution_id == execution_id
        )

    def reconciled_progress_assessment_refs(self, execution_id: str):
        del execution_id
        return self.reconciled

    def open_budget_liability_refs(self, execution_id: str):
        del execution_id
        return self.liabilities


def _child_allocation(character: str = "a") -> ChildAllocationProposal:
    return ChildAllocationProposal(
        candidate_ref=f"candidate:{character}",
        objective=f"Complete bounded Child objective {character}.",
        completion_contract=AcceptanceContract(
            summary="Return one durable Child result.",
            criteria=("Commit the result before resource release.",),
        ),
        proposed_model_option_ref="model:child",
        selection_reason="The controller-approved Plan selected this candidate.",
        requested_tranche=BudgetVector(wall_time_ms=10),
    )


def _progress_decision_inputs(
    *,
    child_allocations: tuple[ChildAllocationProposal, ...] = (),
    active_plan_item_id: str = "item-1",
):
    proposal = ProgressProposal(
        summary="Inspect the controller-persisted tool result.",
        requested_tranche=BudgetVector(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Review the persisted tool result.",),
        stop_conditions=("Stop after the evidence is accepted.",),
        child_allocations=child_allocations,
    )
    prepared = SimpleNamespace(
        activation=SimpleNamespace(
            execution_id="execution-1",
            active_plan_item_id=active_plan_item_id,
        ),
        step=SimpleNamespace(step_id="step-1", generation=1),
    )
    return proposal, prepared


def _closure_verification(
    proposal: ProgressProposal,
    *,
    tool_receipt_refs: tuple[str, ...] = (),
) -> StepClosureVerification:
    values = {
        "schema_version": "1.0",
        "verifier_ref": "verifier:test",
        "execution_id": "execution-1",
        "step_id": "step-1",
        "frozen_step_sha256": _sha("7"),
        "proposal_sha256": canonical_sha256(proposal),
        "outcome": StepOutcome.COMPLETED,
        "provider_receipt_ref": "provider-receipt-1",
        "tool_receipt_refs": tool_receipt_refs,
        "verified_evidence_refs": (),
        "verified_unresolved_item_refs": (),
    }
    unsigned = {
        **values,
        "outcome": StepOutcome.COMPLETED.value,
        "tool_receipt_refs": list(tool_receipt_refs),
        "verified_evidence_refs": [],
        "verified_unresolved_item_refs": [],
    }
    return StepClosureVerification(
        **values,
        verification_sha256=canonical_sha256(unsigned),
    )


class _PlanStub(dict):
    @property
    def goal_coverage_item_ids(self) -> tuple[str, ...]:
        return tuple(self["goal_coverage_item_ids"])


def _plan(*, goal_coverage_item_ids: tuple[str, ...]) -> _PlanStub:
    return _PlanStub(
        schema_version="2.0",
        plan_revision_id="plan-1",
        goal_coverage_item_ids=list(goal_coverage_item_ids),
    )


def test_autonomous_nonterminal_tool_turn_keeps_the_sentinel_active() -> None:
    item_id = "agent-loop-item-progress"
    assessment = ProgressEvaluator().assess(
        _observation("obs-tool", plan_item_id=item_id),
        history=(),
    )
    assert not assessment.factual_progress
    proposal, prepared = _progress_decision_inputs(active_plan_item_id=item_id)
    verification = _closure_verification(
        proposal,
        tool_receipt_refs=("tool-receipt-1",),
    )
    acceptance = AcceptanceContract(
        summary="Return the autonomous result.",
        criteria=("The autonomous result is complete.",),
    )
    plan = validated_active_plan(
        execution_id="execution-1",
        generation=1,
        committed_sequence=1,
        goal="Complete the autonomous task.",
        acceptance=acceptance,
        plan_revision_id="agent-loop-plan-progress",
        item_id=item_id,
    )

    decision = ProgressPolicyAdapter(
        _AssessmentSource((assessment,))
    ).decide_progress(
        plan=plan,
        prepared=prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=proposal,
        verification=verification,
    )

    assert decision.controller_item_state == "active"


def test_completed_tool_result_completes_non_goal_support_item() -> None:
    assessment = ProgressEvaluator().assess(
        _observation("obs-support-tool"),
        history=(),
    )
    proposal, prepared = _progress_decision_inputs()

    decision = ProgressPolicyAdapter(
        _AssessmentSource((assessment,))
    ).decide_progress(
        plan=_plan(goal_coverage_item_ids=("item-final",)),
        prepared=prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=proposal,
        verification=_closure_verification(
            proposal,
            tool_receipt_refs=("tool-receipt-1",),
        ),
    )

    assert decision.controller_item_state == "completed"


@pytest.mark.parametrize(
    ("observation", "outcome", "expected_state"),
    [
        (
            _observation(
                "obs-failed-tool",
                pages=(_sha("8"),),
                failure=ProgressFailureClass.TRANSIENT_NETWORK,
                technical_success=False,
            ),
            StepOutcome.FAILED,
            "abandoned",
        ),
        (
            _observation(
                "obs-unknown-tool",
                failure=ProgressFailureClass.OUTCOME_UNKNOWN,
                technical_success=False,
                executed=None,
                outcome_known=False,
                receipt_ref="responsibility-receipt-unknown",
            ),
            StepOutcome.FAILED,
            "blocked",
        ),
    ],
)
def test_tool_receipt_does_not_mask_failed_or_unknown_progress(
    observation: ProgressObservation,
    outcome: StepOutcome,
    expected_state: str,
) -> None:
    assessment = ProgressEvaluator().assess(observation, history=())
    proposal, prepared = _progress_decision_inputs()
    verification = SimpleNamespace(
        verification_sha256=_sha("9"),
        tool_receipt_refs=("tool-receipt-1",),
        verified_evidence_refs=(),
    )

    decision = ProgressPolicyAdapter(
        _AssessmentSource((assessment,))
    ).decide_progress(
        plan=_plan(goal_coverage_item_ids=("item-final",)),
        prepared=prepared,
        outcome=outcome,
        proposal=proposal,
        verification=verification,
    )

    assert decision.controller_item_state == expected_state


def test_complete_child_setup_requires_every_controller_approved_allocation() -> None:
    allocations = (_child_allocation("a"), _child_allocation("b"))
    normalized_allocations = tuple(
        item.model_copy(
            update={"selection_reason": "Controller froze the selected Child route."}
        )
        for item in allocations
    )
    proposal, prepared = _progress_decision_inputs(child_allocations=allocations)
    verification = _closure_verification(proposal)
    assessment = ProgressEvaluator().assess(
        _observation("obs-child-setup"),
        history=(),
    )
    normalized_tranche = BudgetVector(wall_time_ms=25)

    decision = ProgressPolicyAdapter(
        _AssessmentSource((assessment,)),
        child_allocation_normalizer=lambda **_kwargs: normalized_allocations,
        child_continuation_normalizer=(
            lambda **_kwargs: normalized_tranche
        ),
    ).decide_progress(
        plan={"schema_version": "2.0", "plan_revision_id": "plan-1"},
        prepared=prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=proposal,
        verification=verification,
    )

    assert decision.controller_item_state == "completed"
    assert decision.approved_child_allocations == normalized_allocations
    assert decision.normalized_requested_tranche == normalized_tranche


def test_empty_child_approval_does_not_complete_setup() -> None:
    proposal, prepared = _progress_decision_inputs(
        child_allocations=(_child_allocation(),)
    )
    assessment = ProgressEvaluator().assess(
        _observation("obs-empty-child-setup"),
        history=(),
    )

    decision = ProgressPolicyAdapter(
        _AssessmentSource((assessment,)),
        child_allocation_normalizer=lambda **_kwargs: (),
    ).decide_progress(
        plan={"schema_version": "2.0", "plan_revision_id": "plan-1"},
        prepared=prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=proposal,
        verification=_closure_verification(proposal),
    )

    assert decision.controller_item_state == "abandoned"
    assert decision.approved_child_allocations == ()


@pytest.mark.parametrize("normalized", ["partial", "foreign"])
def test_partial_or_foreign_child_approval_is_rejected(normalized: str) -> None:
    allocations = (_child_allocation("a"), _child_allocation("b"))
    proposal, prepared = _progress_decision_inputs(child_allocations=allocations)
    assessment = ProgressEvaluator().assess(
        _observation(f"obs-{normalized}-child-setup"),
        history=(),
    )
    approved = (
        (allocations[0],)
        if normalized == "partial"
        else (allocations[0], _child_allocation("foreign"))
    )

    with pytest.raises(ProgressConflictError):
        ProgressPolicyAdapter(
            _AssessmentSource((assessment,)),
            child_allocation_normalizer=lambda **_kwargs: approved,
        ).decide_progress(
            plan={"schema_version": "2.0", "plan_revision_id": "plan-1"},
            prepared=prepared,
            outcome=StepOutcome.COMPLETED,
            proposal=proposal,
            verification=_closure_verification(proposal),
        )


def test_failed_child_setup_never_calls_allocation_normalizer() -> None:
    proposal, prepared = _progress_decision_inputs(
        child_allocations=(_child_allocation(),)
    )
    assessment = ProgressEvaluator().assess(
        _observation(
            "obs-failed-child-setup",
            failure=ProgressFailureClass.TRANSIENT_NETWORK,
            technical_success=False,
        ),
        history=(),
    )

    def unexpected_normalizer(**_kwargs):
        raise AssertionError("failed setup must not normalize allocations")

    decision = ProgressPolicyAdapter(
        _AssessmentSource((assessment,)),
        child_allocation_normalizer=unexpected_normalizer,
    ).decide_progress(
        plan={"schema_version": "2.0", "plan_revision_id": "plan-1"},
        prepared=prepared,
        outcome=StepOutcome.FAILED,
        proposal=proposal,
        verification=SimpleNamespace(
            verification_sha256=_sha("9"),
            tool_receipt_refs=(),
            verified_evidence_refs=(),
        ),
    )

    assert decision.controller_item_state == "abandoned"
    assert decision.approved_child_allocations == ()


def test_finalization_uses_current_unknowns_and_explicit_reconciliation() -> None:
    evaluator = ProgressEvaluator()
    unknown = _observation(
        "obs-unknown",
        unresolved_after=("provider-outcome",),
        failure=ProgressFailureClass.OUTCOME_UNKNOWN,
        technical_success=False,
        executed=None,
        outcome_known=False,
        receipt_ref="responsibility-receipt-1",
    )
    unknown_assessment = evaluator.assess(unknown, history=())
    recovery = _observation(
        "obs-recovery",
        pages=(_sha("5"),),
        coverage=("criterion-1",),
        unresolved_before=("provider-outcome",),
        unresolved_after=(),
        evidence=(_artifact("c"),),
    )
    recovery_assessment = evaluator.assess(recovery, history=(unknown,))

    blocked_source = _AssessmentSource(
        (unknown_assessment, recovery_assessment),
        liabilities=("reservation-open",),
    )
    blocked = ProgressPolicyAdapter(blocked_source).assess_finalization(
        "execution-1",
        required_coverage_refs=("criterion-1",),
    )
    assert blocked.blocking_unknown_refs == ()
    assert blocked.unknown_outcome_assessment_refs == (
        unknown_assessment.assessment_id,
    )
    assert blocked.open_budget_liability_refs == ("reservation-open",)
    assert not blocked.finalizable

    reconciled_source = _AssessmentSource(
        (unknown_assessment, recovery_assessment),
        reconciled=(unknown_assessment.assessment_id,),
    )
    final = ProgressPolicyAdapter(reconciled_source).assess_finalization(
        "execution-1",
        required_coverage_refs=("criterion-1",),
    )
    assert final.finalizable
    assert final.unknown_outcome_assessment_refs == ()
    assert final.open_budget_liability_refs == ()
