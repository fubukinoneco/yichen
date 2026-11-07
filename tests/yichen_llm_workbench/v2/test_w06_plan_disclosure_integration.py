from __future__ import annotations

from pathlib import Path

from core.yichen_llm_workbench.v2.contracts import (
    PlanItemState,
    StepToolDisclosureIntent,
)
from core.yichen_llm_workbench.v2.main_agent import (
    _active_step_tool_disclosure_intent,
    _model_safe_plan_projection,
)
from tests.yichen_llm_workbench.v2.test_planning import (
    NOW,
    _b05_stack,
    _refresh_fence,
)


def test_autonomous_plan_persists_the_generic_tool_disclosure(
    tmp_path: Path,
) -> None:
    execution_id, admission, lifecycle, _leases, _scheduler, fence, _codec, planning = (
        _b05_stack(tmp_path)
    )
    initial = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-autonomous-plan",
        occurred_at_unix_ms=NOW,
    )
    assert len(initial.items) == 1
    [loop_item] = initial.items
    assert loop_item.state is PlanItemState.ACTIVE
    assert loop_item.tool_disclosure_intent is StepToolDisclosureIntent.GENERIC

    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    active = planning.activate_plan_item(
        execution_id,
        plan_item_ref=loop_item.item_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="activate-autonomous-plan",
        occurred_at_unix_ms=NOW,
    )
    assert active == initial
    assert (
        _active_step_tool_disclosure_intent(active, plan_item_id=loop_item.item_id)
        is StepToolDisclosureIntent.GENERIC
    )

    snapshot = admission.read_admission_snapshot(execution_id)
    assert snapshot is not None
    projected = _model_safe_plan_projection(
        active,
        canonical_goal=snapshot.request.goal,
        acceptance=snapshot.request.acceptance_contract,
    )
    assert len(projected.items) == 1
    assert projected.items[0].item_id == loop_item.item_id
    assert (
        projected.items[0].tool_disclosure_intent
        is StepToolDisclosureIntent.GENERIC
    )
