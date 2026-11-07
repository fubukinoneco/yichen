from dataclasses import replace

import pytest

from core.yichen_llm_workbench.v2.budget import BudgetLimitVector, BudgetMode, ReservationKind, SettlementDisposition
from core.yichen_llm_workbench.v2.measurements import FRAMEWORK_BUDGET_DIMENSIONS, MeasuredBudgetVector, RemainingBudgetVector
from core.yichen_llm_workbench.v2.task_runtime_budget import (
    BudgetEffectKind, RuntimeBudgetConflict, RuntimeBudgetState, current_child_tranche_limits,
    current_provider_reservation, dispatch_runtime_budget, ensure_runtime_capacity,
    fixed_current_child_tranche, grant_runtime_child_reply, reserve_runtime_budget, settle_runtime_budget,
)
from .test_current_child_tool_budget import policy_and_tool


def exhausted():
    policy, _tool = policy_and_tool()
    state = RuntimeBudgetState.initial(policy)
    return replace(state, consumed=policy.hard_limits, soft_remaining=BudgetLimitVector.zero(),
                   remaining=RemainingBudgetVector.from_known(**dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 0)))


def reply_reservation(state, ref="reply"):
    return reserve_runtime_budget(state, attempt_ref=ref, kind=ReservationKind.STEP,
        effect_kind=BudgetEffectKind.PROVIDER, requested=current_provider_reservation(state.policy, correction=False),
        effective_input_tokens=100, protocol_correction=False, allow_child_reply=True)


def test_one_child_reply_grants_one_real_provider_dispatch_without_tool_or_child_capacity():
    state = exhausted()
    assert reply_reservation(state).reservation is None
    granted = grant_runtime_child_reply(state, assignment_id="child-one")
    assert grant_runtime_child_reply(granted, assignment_id="child-one") is granted
    for kind, effect in ((ReservationKind.ATTEMPT, BudgetEffectKind.TOOL),
                         (ReservationKind.CHILD_TRANCHE, BudgetEffectKind.CHILD)):
        assert reserve_runtime_budget(granted, attempt_ref="not-provider", kind=kind,
            effect_kind=effect, requested=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": 1})).reservation is None
        with pytest.raises(RuntimeBudgetConflict, match="only a provider"):
            reserve_runtime_budget(granted, attempt_ref="not-provider", kind=kind,
                effect_kind=effect, requested=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": 1}), allow_child_reply=True)
    grant = reply_reservation(granted)
    assert grant.reservation.child_reply_ref == "child-one"
    running = dispatch_runtime_budget(grant.state, reservation_number=grant.reservation.reservation_number, attempt_ref="reply")
    final = settle_runtime_budget(running, reservation_number=grant.reservation.reservation_number, attempt_ref="reply",
        usage=MeasuredBudgetVector.known_zero(wall_time_ms=10, active_time_ms=10, main_lease_ms=10),
        measurement_ref="known-reply", disposition=SettlementDisposition.SUCCEEDED).state
    assert final.policy is state.policy
    assert final.consumed.wall_time_ms == state.consumed.wall_time_ms + 10
    assert final.provider_reply_usage.wall_time_ms == 10
    assert final.remaining == state.remaining
    assert final.soft_remaining == state.soft_remaining
    assert final.used_child_reply_grants == ("child-one",)
    assert reply_reservation(final, "second-reply").reservation is None


def test_reply_grant_is_unused_when_ordinary_capacity_suffices():
    policy, _tool = policy_and_tool()
    state = grant_runtime_child_reply(RuntimeBudgetState.initial(policy), assignment_id="child-one")
    grant = reply_reservation(state)
    assert grant.reservation.child_reply_ref is None
    assert grant.state.used_child_reply_grants == ()


@pytest.mark.parametrize("failure", ["unknown", "overage", "already-fused"])
def test_reply_grants_cannot_bypass_unknown_responsibility_or_fuses(failure):
    state = grant_runtime_child_reply(exhausted(), assignment_id="child-one")
    state = grant_runtime_child_reply(state, assignment_id="child-two")
    if failure == "already-fused":
        assert reply_reservation(replace(state, mode=BudgetMode.FUSED)).reservation is None
        return
    grant = reply_reservation(state)
    running = dispatch_runtime_budget(grant.state, reservation_number=grant.reservation.reservation_number, attempt_ref="reply")
    settlement = settle_runtime_budget(running, reservation_number=grant.reservation.reservation_number, attempt_ref="reply",
        usage=MeasuredBudgetVector.unknown_all() if failure == "unknown" else MeasuredBudgetVector.known_zero(
            wall_time_ms=state.policy.maximum_step_attempt_reservation.wall_time_ms + 1),
        measurement_ref="unsafe-reply", disposition=SettlementDisposition.OUTCOME_UNKNOWN
        if failure == "unknown" else SettlementDisposition.SUCCEEDED)
    if failure == "unknown":
        with pytest.raises(RuntimeBudgetConflict, match="unresolved"):
            reply_reservation(settlement.state, "second")
    else:
        assert reply_reservation(settlement.state, "second").reservation is None
    assert settlement.state.used_child_reply_grants == ("child-one",)
    if failure == "unknown":
        assert settlement.unresolved and settlement.state.reservations
    else:
        assert settlement.state.mode is BudgetMode.FUSED
        assert settlement.state.provider_reply_usage.wall_time_ms == state.policy.maximum_step_attempt_reservation.wall_time_ms
        assert settlement.state.consumed.wall_time_ms - settlement.state.provider_reply_usage.wall_time_ms == state.consumed.wall_time_ms + 1


def test_descendant_reply_usage_is_counted_but_not_recharged_to_ancestor_tranches():
    policy, _tool = policy_and_tool()
    tranche = current_child_tranche_limits(fixed_current_child_tranche(policy, allowed_tool_refs=()))
    original = ensure_runtime_capacity(RuntimeBudgetState.initial(policy), required=tranche)
    for ancestor in ("parent", "grandparent"):
        grant = reserve_runtime_budget(original, attempt_ref=ancestor, kind=ReservationKind.CHILD_TRANCHE,
            effect_kind=BudgetEffectKind.CHILD, requested=tranche)
        number = grant.reservation.reservation_number
        running = dispatch_runtime_budget(grant.state, reservation_number=number, attempt_ref=ancestor)
        # Total includes authorized descendant reply usage, not just original tranche usage.
        result = settle_runtime_budget(running, reservation_number=number, attempt_ref=ancestor,
            usage=MeasuredBudgetVector.known_zero(wall_time_ms=130), measurement_ref="child-final",
            disposition=SettlementDisposition.SUCCEEDED, provider_reply_usage=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": 80})).state
        assert result.consumed.wall_time_ms == 130
        assert result.provider_reply_usage.wall_time_ms == 80
        assert result.remaining.wall_time_ms.value == policy.hard_limits.wall_time_ms - 50
        assert result.soft_remaining.wall_time_ms == original.soft_remaining.wall_time_ms - 50
        assert result.child_reply_grants == ()  # Settlement itself never creates a reply grant.
        assert result.mode is BudgetMode.ACTIVE


def test_late_child_reconciliation_only_applies_new_bonus_usage_and_keeps_real_total():
    policy, _tool = policy_and_tool()
    tranche = current_child_tranche_limits(fixed_current_child_tranche(policy, allowed_tool_refs=()))
    state = ensure_runtime_capacity(RuntimeBudgetState.initial(policy), required=tranche)
    grant = reserve_runtime_budget(state, attempt_ref="child", kind=ReservationKind.CHILD_TRANCHE,
        effect_kind=BudgetEffectKind.CHILD, requested=tranche)
    number = grant.reservation.reservation_number
    running = dispatch_runtime_budget(grant.state, reservation_number=number, attempt_ref="child")
    unknown = settle_runtime_budget(running, reservation_number=number, attempt_ref="child",
        usage=MeasuredBudgetVector.known_zero(wall_time_ms=80), measurement_ref="child-unknown",
        disposition=SettlementDisposition.OUTCOME_UNKNOWN, provider_reply_usage=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": 50})).state
    known = settle_runtime_budget(unknown, reservation_number=number, attempt_ref="child",
        usage=MeasuredBudgetVector.known_zero(wall_time_ms=130), measurement_ref="child-known",
        disposition=SettlementDisposition.RECONCILED, reconciliation_of="child-unknown",
        provider_reply_usage=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": 80})).state
    assert known.consumed.wall_time_ms == 130
    assert known.provider_reply_usage.wall_time_ms == 80
    assert known.soft_remaining.wall_time_ms == state.soft_remaining.wall_time_ms - 50
    assert known.remaining.wall_time_ms.value == policy.hard_limits.wall_time_ms - 50
    assert not known.reservations


def test_unused_bonus_reservation_does_not_refund_into_ordinary_budget():
    original = exhausted()
    grant = reply_reservation(grant_runtime_child_reply(original, assignment_id="child-one"))
    final = settle_runtime_budget(grant.state, reservation_number=grant.reservation.reservation_number,
        attempt_ref="reply", usage=MeasuredBudgetVector.known_zero(), measurement_ref="not-started",
        disposition=SettlementDisposition.FAILED_NOT_EXECUTED).state
    assert final.soft_remaining == original.soft_remaining
    assert final.remaining == original.remaining
    assert final.consumed == original.consumed
    assert final.used_child_reply_grants == ()
    assert reply_reservation(final, "retry").reservation is not None


def test_provider_reply_overage_remains_ordinary_responsibility_at_ancestor():
    policy, _tool = policy_and_tool()
    funded = policy.maximum_step_attempt_reservation.wall_time_ms
    before = RuntimeBudgetState.initial(policy)
    grant = reserve_runtime_budget(before, attempt_ref="child", kind=ReservationKind.CHILD_TRANCHE,
        effect_kind=BudgetEffectKind.CHILD, requested=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": 1}))
    running = dispatch_runtime_budget(grant.state, reservation_number=grant.reservation.reservation_number, attempt_ref="child")
    result = settle_runtime_budget(running, reservation_number=grant.reservation.reservation_number,
        attempt_ref="child", usage=MeasuredBudgetVector.known_zero(wall_time_ms=funded + 1),
        measurement_ref="capped-bonus", disposition=SettlementDisposition.FAILED,
        provider_reply_usage=BudgetLimitVector.zero().model_copy(update={"wall_time_ms": funded})).state
    assert result.consumed.wall_time_ms == funded + 1
    assert result.provider_reply_usage.wall_time_ms == funded
    assert result.remaining.wall_time_ms.value == before.remaining.wall_time_ms.value - 1
    assert result.soft_remaining.wall_time_ms == before.soft_remaining.wall_time_ms - 1


def test_real_nested_coordinator_reply_grant_survives_retirement_and_ancestor_settlement(tmp_path, monkeypatch):
    import time
    from core.yichen_llm_workbench.v2.contracts import BudgetVector
    from core.yichen_llm_workbench.v2.task_runtime_budget import derive_child_policy
    from .current_kernel_fixture import current_kernel_fixture
    from .test_current_task_flow import proposal_response, response, submit, task_state

    def allocate(state, objective):
        return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate once",
            "child_allocations": [{"candidate_ref": objective, "objective": objective,
                "completion_contract": {"summary": "Return result", "criteria": ["Return 5"]},
                "proposed_model_option_ref": state["child_guidance"]["model_options"][0],
                "selection_reason": "Independent calculation", "capability_subset": []}]}})

    def respond(request):
        state = task_state(request)
        results = [row for row in state["history"] if row["kind"] == "child"]
        if state["goal"] == "Grandchild":
            return proposal_response({"kind": "terminal", "proposal": {"disposition": "completed", "summary": "5"}})
        if state["goal"] == "Nested-child":
            if not results:
                time.sleep(0.005)  # Consume real measured time so a second full base step cannot fit.
                return allocate(state, "Grandchild")
            assert results[0]["conclusion"] == "5"
            return proposal_response({"kind": "terminal", "proposal": {"disposition": "completed", "summary": "5"}})
        return response("5") if results else allocate(state, "Nested-child")

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        assert f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "nested-budget-fixture", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}}).error is None
        coordinator = f.kernel.coordinator
        original_factory = coordinator.child_spec_factory
        original_drain = coordinator._drain_children

        def duplicate_transport_delivery(parent):
            with parent.changed:
                parent.child_deliveries.extend(tuple(parent.child_deliveries))
            original_drain(parent)

        def trusted_nested_spec(parent, allocation, execution_id):
            spec = original_factory(parent, allocation, execution_id)
            if allocation.objective != "Nested-child":
                return spec
            # Production children have no delegation capability. This trusted test
            # configuration exercises nested accounting without enabling it there.
            hard = spec.budget_policy.hard_limits.model_dump()
            hard["wall_time_ms"] = spec.budget_policy.maximum_step_attempt_reservation.wall_time_ms
            policy = derive_child_policy(spec.budget_policy, BudgetVector(**hard), allowed_tool_refs=())
            tranche = policy.maximum_step_attempt_reservation.model_dump()
            tranche["wall_time_ms"] = 1000
            return replace(spec, budget_policy=policy, maximum_children=1,
                child_tranche=BudgetVector(**tranche), state=spec.state.model_copy(update={
                    "child_guidance": parent.state.child_guidance}))

        monkeypatch.setattr(coordinator, "child_spec_factory", trusted_nested_spec)
        monkeypatch.setattr(coordinator, "_drain_children", duplicate_transport_delivery)
        assert submit(f.task).admitted
        root = coordinator.sessions()[0]
        assert root.done.wait(20), root.summary
        root.future.result()
        assert root.terminal_disposition.value == "completed", root.summary
        assert len(coordinator.sessions()) == 3
        assert all(item.owner.snapshot().status.value == "retired" for item in coordinator.sessions())
        terminals = [event.payload for event in f.kernel.journal.read(root.execution_id).events
                     if event.location.kind == "task_terminal"]
        child_terminal = next(item for item in terminals if item["child_reply_budget"]["used"] == 1)
        assert child_terminal["disposition"] == "completed"
        assert child_terminal["child_reply_budget"]["granted"] == 1
        bonus = child_terminal["child_reply_budget"]["provider_funded_usage"]["database_write_bytes"]
        assert bonus > 0
        root_terminal = terminals[-1]
        assert root_terminal["child_reply_budget"]["granted"] == 1
        assert root_terminal["child_reply_budget"]["provider_funded_usage"]["database_write_bytes"] == bonus
        assert root_terminal["usage"]["database_write_bytes"]["value"] >= bonus
        child = root.children[next(iter(root.children))]
        terminal_version = root.owner.snapshot().version
        root.child_deliveries.append((child, child.parent_attempt))
        coordinator._drain_children(root)
        assert root.owner.snapshot().version == terminal_version
        assert root.owner.snapshot().budget is None
