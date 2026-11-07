from __future__ import annotations

from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    PlanAcceptanceCoverage,
    PlanItem,
    PlanItemState,
    PlanRevision,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.identity_contracts import AgentIdentity, AgentKind


def validated_active_plan(
    *,
    execution_id: str,
    generation: int,
    committed_sequence: int,
    goal: str,
    acceptance: AcceptanceContract,
    plan_revision_id: str = "plan:semantic-1",
    item_id: str = "plan-item:semantic-active",
    reason: str = "Use the validated active plan for semantic verification.",
    objective: str = "Preserve the verified task semantics.",
    identity: AgentIdentity | None = None,
) -> PlanRevision:
    """Build validated DTO input without reproducing lifecycle transitions."""

    owner_identity = identity or AgentIdentity(
        agent_authority_namespace="person/workbench",
        agent_id="bootes@20260824T071530123456Z-000042",
        agent_kind=AgentKind.MAIN,
        english_name_key="bootes",
        durable_hlc_time="20260824T071530123456Z-000042",
    )
    return PlanRevision(
        schema_version="2.0",
        plan_revision_id=plan_revision_id,
        task_execution_id=execution_id,
        proposed_by=AgentExecutionOwner(
            task_execution_id=execution_id,
            identity=owner_identity,
        ),
        generation_fence=generation,
        committed_by_controller=True,
        revision=1,
        reason=reason,
        goal_sha256=canonical_sha256(goal),
        acceptance_contract_sha256=canonical_sha256(acceptance),
        items=(
            PlanItem(
                item_id=item_id,
                objective=objective,
                acceptance_criteria=acceptance.criteria,
                state=PlanItemState.ACTIVE,
                delegation_candidate=False,
            ),
        ),
        goal_coverage_item_ids=(item_id,),
        acceptance_coverage=tuple(
            PlanAcceptanceCoverage(
                acceptance_criterion_sha256=canonical_sha256(criterion),
                plan_item_ids=(item_id,),
                evidence_requirement_ids=(),
            )
            for criterion in acceptance.criteria
        ),
        unknowns=(),
        evidence_requirements=(),
        parallel_groups=(),
        child_candidate_item_ids=(),
        stop_conditions=("Stop after the verified semantic work is complete.",),
        committed_sequence=committed_sequence,
        committed_at_unix_ms=1,
    )
