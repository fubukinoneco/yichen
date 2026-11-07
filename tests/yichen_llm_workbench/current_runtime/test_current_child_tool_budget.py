from dataclasses import replace

from core.yichen_llm_workbench.v2.budget import ReservationKind, SettlementDisposition
from core.yichen_llm_workbench.v2.measurements import BudgetMeasurement, MeasuredBudgetVector
from core.yichen_llm_workbench.v2.production_config import _budget_policy
from core.yichen_llm_workbench.v2.task_runtime_budget import (
    BudgetEffectKind, RuntimeBudgetState, current_child_tranche_limits,
    derive_child_policy, dispatch_runtime_budget, ensure_runtime_capacity, fixed_current_child_tranche,
    reserve_runtime_budget, runtime_child_capacity, settle_runtime_budget,
    current_provider_reservation,
)
from core.yichen_llm_workbench.v2.tools.child_coordination import create_child_coordination_tool_components


def policy_and_tool():
    tool = create_child_coordination_tool_components(checked_at_unix_ms=1)
    policy = _budget_policy(1, "1" * 64, child_slots_per_main=2,
        management_tool_registry_sha256="2" * 64, tool_attempt_profiles=(tool.profile,))
    return policy, tool


def test_child_model_tool_model_cycle_is_reserved_without_increasing_parent_capacity():
    parent, tool = policy_and_tool()
    tranche = fixed_current_child_tranche(parent, allowed_tool_refs=(tool.descriptor.descriptor_ref,))
    limits = current_child_tranche_limits(tranche)
    assert limits.tool_cost_units == tool.profile.reservation.tool_cost_units
    assert limits.ui_projection_bytes >= tool.profile.reservation.ui_projection_bytes > 0
    assert limits.main_lease_ms == 0
    assert limits.child_lease_ms == 2 * parent.maximum_step_attempt_reservation.main_lease_ms
    parent_state = RuntimeBudgetState.initial(parent)
    assert runtime_child_capacity(parent_state, tranche=tranche, maximum_count=2) == 2
    constrained = replace(parent_state, remaining=parent_state.remaining.model_copy(update={
        "tool_cost_units": BudgetMeasurement.known(0)}))
    assert runtime_child_capacity(constrained, tranche=tranche, maximum_count=2) == 0
    root_grant = reserve_runtime_budget(ensure_runtime_capacity(parent_state, required=limits),
        attempt_ref="child-root", kind=ReservationKind.CHILD_TRANCHE,
        effect_kind=BudgetEffectKind.CHILD, requested=limits)
    assert root_grant.reservation is not None
    assert runtime_child_capacity(root_grant.state, tranche=tranche, maximum_count=1) == 1

    child = derive_child_policy(parent, tranche, allowed_tool_refs=(tool.descriptor.descriptor_ref,))
    assert child.tool_attempt_profiles == (tool.profile,)
    assert child.maximum_step_attempt_reservation.main_lease_ms == 0
    assert child.maximum_step_attempt_reservation.child_lease_ms > 0
    state = RuntimeBudgetState.initial(child)
    for index, kind in enumerate((ReservationKind.STEP, ReservationKind.ATTEMPT, ReservationKind.STEP)):
        attempt = "child-attempt-" + str(index)
        grant = reserve_runtime_budget(state, attempt_ref=attempt, kind=kind,
            effect_kind=BudgetEffectKind.TOOL if kind is ReservationKind.ATTEMPT else BudgetEffectKind.PROVIDER,
            requested=tool.profile.reservation if kind is ReservationKind.ATTEMPT else child.maximum_step_attempt_reservation,
            effective_input_tokens=100)
        assert grant.reservation is not None, (index, grant.decision)
        number = grant.reservation.reservation_number
        dispatched = dispatch_runtime_budget(grant.state, reservation_number=number, attempt_ref=attempt)
        settled = settle_runtime_budget(dispatched, reservation_number=number, attempt_ref=attempt,
            usage=MeasuredBudgetVector.known_zero(wall_time_ms=1, active_time_ms=1,
                child_lease_ms=int(kind is ReservationKind.STEP), tool_cost_units=int(kind is ReservationKind.ATTEMPT)),
            measurement_ref="measurement-" + str(index), disposition=SettlementDisposition.SUCCEEDED)
        state = settled.state
    assert not state.reservations
    assert state.consumed.tool_cost_units == 1


def test_child_without_tool_scope_does_not_inherit_tool_budget():
    parent, _tool = policy_and_tool()
    tranche = fixed_current_child_tranche(parent, allowed_tool_refs=())
    child = derive_child_policy(parent, tranche, allowed_tool_refs=())
    assert not child.tool_attempt_profiles
    assert tranche.tool_cost_units == 0
    assert tranche.wall_time_ms == 2 * parent.maximum_step_attempt_reservation.wall_time_ms
    assert child.hard_limits == current_child_tranche_limits(tranche)


def test_provider_reserves_only_actual_correction_but_preserves_all_other_fences():
    import pytest
    from core.yichen_llm_workbench.v2.task_runtime_budget import RuntimeBudgetConflict
    parent, _tool = policy_and_tool()
    child = derive_child_policy(parent, fixed_current_child_tranche(parent, allowed_tool_refs=()), allowed_tool_refs=())
    state = RuntimeBudgetState.initial(child)
    state = replace(state, consumed=state.consumed.model_copy(update={"protocol_corrections": 5}),
        remaining=state.remaining.model_copy(update={"protocol_corrections": BudgetMeasurement.known(3)}),
        soft_remaining=state.soft_remaining.model_copy(update={"protocol_corrections": 3}))
    required = current_provider_reservation(child, correction=True)
    assert required.protocol_corrections == 1
    assert required.model_copy(update={"protocol_corrections": 4}) == child.maximum_step_attempt_reservation
    grant = reserve_runtime_budget(state, attempt_ref="one-correction", kind=ReservationKind.STEP,
        effect_kind=BudgetEffectKind.PROVIDER, requested=required, effective_input_tokens=100, protocol_correction=True)
    assert grant.reservation is not None
    assert grant.state.policy.hard_limits == child.hard_limits
    with pytest.raises(RuntimeBudgetConflict, match="differs from policy"):
        reserve_runtime_budget(state, attempt_ref="underreserved", kind=ReservationKind.STEP,
            effect_kind=BudgetEffectKind.PROVIDER, requested=required.model_copy(update={"wall_time_ms": 1}),
            effective_input_tokens=100, protocol_correction=True)
    unknown = replace(state, remaining=state.remaining.model_copy(update={"wall_time_ms": BudgetMeasurement.unknown()}))
    assert reserve_runtime_budget(unknown, attempt_ref="unknown", kind=ReservationKind.STEP,
        effect_kind=BudgetEffectKind.PROVIDER, requested=required, effective_input_tokens=100,
        protocol_correction=True).reservation is None

