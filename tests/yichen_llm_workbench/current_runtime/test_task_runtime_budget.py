from __future__ import annotations

import builtins
import hashlib
import json
from dataclasses import replace

import pytest

from core.yichen_llm_workbench.v2.budget import (
    B06ConflictError,
    BudgetLimitVector,
    BudgetMode,
    BudgetPolicySnapshot,
    ReservationKind,
    SettlementDisposition,
    _step_input_capacity,
    _budget_vector_to_limits,
)
from core.yichen_llm_workbench.v2.contracts import BudgetDecision, BudgetVector
from core.yichen_llm_workbench.v2.measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    BudgetMeasurement,
    MeasuredBudgetVector,
    MeasurementState,
)
from core.yichen_llm_workbench.v2.task_runtime_budget import (
    BudgetEffectKind,
    RuntimeBudgetConflict,
    RuntimeBudgetState,
    dispatch_runtime_budget,
    reserve_runtime_budget,
    runtime_child_capacity,
    settle_runtime_budget,
    continue_runtime_budget,
    derive_child_policy,
    current_child_tranche_limits,
    RuntimeProgressFacts,
    ensure_runtime_capacity,
)
from core.yichen_llm_workbench.v2.task_runtime_state import (
    RuntimeAttemptKind,
    RuntimeAttemptStatus,
    RuntimeDataRef,
    RuntimeStateConflict,
    RuntimeTaskRegistry,
    RuntimeTaskUpdate,
    RuntimeValueRef,
)


def _vector(value):
    return BudgetLimitVector(**dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, value))


def test_current_capacity_refills_only_actual_missing_soft_amount():
    state = RuntimeBudgetState.initial(_policy())
    assert ensure_runtime_capacity(state, required=_vector(100)) is state
    depleted = replace(state, soft_remaining=_vector(10))
    restored = ensure_runtime_capacity(depleted, required=_vector(100))
    assert restored.soft_remaining == _vector(100)
    assert restored.consumed is state.consumed
    assert ensure_runtime_capacity(restored, required=_vector(100)) is restored
    assert ensure_runtime_capacity(depleted, required=_vector(1001)) is depleted
    fused = replace(depleted, mode=BudgetMode.FUSED)
    assert ensure_runtime_capacity(fused, required=_vector(100)) is fused


def _policy(*, fuse=()):
    return BudgetPolicySnapshot.create(
        policy_ref="policy:test-runtime",
        settings_revision=1,
        admission_task_settings_sha256="1" * 64,
        hard_limits=_vector(1000),
        initial_soft_tranche=_vector(500),
        maximum_step_attempt_reservation=_vector(100),
        maximum_continuation_tranche=_vector(200),
        closure_tranche=_vector(10),
        minimum_marginal_value_bps=1,
        soft_warning_remaining_bps=100,
        fuse_on_unknown_dimensions=fuse,
    )


def test_current_continuation_retains_capacity_without_new_grant():
    state = RuntimeBudgetState.initial(_policy())
    result = continue_runtime_budget(state, requested=BudgetVector(), facts=RuntimeProgressFacts())
    assert result.state is state
    assert result.decision == "retained"


def test_current_continuation_requires_progress_for_additional_capacity():
    state = replace(RuntimeBudgetState.initial(_policy()), soft_remaining=_vector(0))
    desired = BudgetVector(**dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 200))
    closed = continue_runtime_budget(state, requested=desired, facts=RuntimeProgressFacts())
    assert closed.state.mode is BudgetMode.CLOSURE_ONLY
    with pytest.raises(RuntimeBudgetConflict):
        continue_runtime_budget(closed.state, requested=desired, facts=RuntimeProgressFacts(marginal_value_bps=1000))
    granted = continue_runtime_budget(state, requested=desired, facts=RuntimeProgressFacts(marginal_value_bps=1000))
    assert granted.state.soft_remaining == _budget_vector_to_limits(desired)


def test_child_policy_cannot_exceed_the_reserved_lifetime():
    parent = _policy()
    tranche = BudgetVector(**dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 80))
    child = derive_child_policy(parent, tranche, allowed_tool_refs=())
    assert child.hard_limits == current_child_tranche_limits(tranche)
    assert child.initial_soft_tranche == current_child_tranche_limits(tranche)
    assert child.maximum_step_attempt_reservation == current_child_tranche_limits(tranche)
    with pytest.raises(RuntimeBudgetConflict):
        derive_child_policy(parent, BudgetVector(**dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 2000)), allowed_tool_refs=())


def _reserve(state, *, effect=BudgetEffectKind.TOOL, attempt="attempt:one"):
    kind = {
        BudgetEffectKind.TOOL: ReservationKind.ATTEMPT,
        BudgetEffectKind.PROVIDER: ReservationKind.STEP,
        BudgetEffectKind.CHILD: ReservationKind.CHILD_TRANCHE,
    }[effect]
    return reserve_runtime_budget(
        state,
        attempt_ref=attempt,
        kind=kind,
        effect_kind=effect,
        requested=state.policy.maximum_step_attempt_reservation,
        effective_input_tokens=4000 if effect is BudgetEffectKind.PROVIDER else 0,
    )


def _dispatch(grant):
    return dispatch_runtime_budget(
        grant.state,
        reservation_number=grant.reservation.reservation_number,
        attempt_ref=grant.reservation.attempt_ref,
    )


def _settle(state, *, usage=None, disposition=SettlementDisposition.SUCCEEDED, **values):
    return settle_runtime_budget(
        state,
        reservation_number=1,
        attempt_ref="attempt:one",
        usage=usage or MeasuredBudgetVector.from_framework_usage(tool_cost_units=30),
        measurement_ref="journal:result",
        disposition=disposition,
        **values,
    )


def _unknown_tool_usage():
    return MeasuredBudgetVector(
        **{
            name: BudgetMeasurement.unknown() if name == "tool_cost_units" else BudgetMeasurement.known(0)
            for name in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def test_grant_keeps_existing_capacity_rule_without_history_or_digest():
    initial = RuntimeBudgetState.initial(_policy())
    grant = _reserve(initial, effect=BudgetEffectKind.PROVIDER)
    assert grant.decision is BudgetDecision.APPROVED
    assert grant.granted_input_tokens == _step_input_capacity(
        effective_input_tokens=4000,
        template=initial.policy.maximum_step_attempt_reservation,
        soft=initial.soft_remaining,
        root=initial.policy.hard_limits,
    )
    assert initial.reservations == ()
    assert initial.soft_remaining.tool_cost_units == 500
    assert grant.state.soft_remaining.tool_cost_units == 400
    assert grant.state.remaining.tool_cost_units.value == 900
    with pytest.raises(RuntimeBudgetConflict, match="Earlier provider"):
        _reserve(grant.state, effect=BudgetEffectKind.PROVIDER, attempt="attempt:two")


@pytest.mark.parametrize("mode,decision", [
    (BudgetMode.CLOSURE_ONLY, BudgetDecision.REFUSED),
    (BudgetMode.FUSED, BudgetDecision.EMERGENCY_FUSED),
])
def test_closed_or_fused_budget_cannot_grant(mode, decision):
    state = replace(RuntimeBudgetState.initial(_policy()), mode=mode)
    grant = _reserve(state)
    assert grant.decision is decision
    assert grant.reservation is None
    assert grant.state is state


def test_insufficient_soft_and_duplicate_attempt_do_not_change_state():
    state = RuntimeBudgetState.initial(_policy())
    refused = _reserve(replace(state, soft_remaining=_vector(99)))
    assert refused.decision is BudgetDecision.REFUSED
    assert refused.state.reservations == ()
    granted = _reserve(state)
    with pytest.raises(RuntimeBudgetConflict, match="already"):
        _reserve(granted.state)


def test_success_charges_usage_once_and_releases_reservation_body():
    state = _dispatch(_reserve(RuntimeBudgetState.initial(_policy())))
    result = _settle(state)
    assert result.state.consumed.tool_cost_units == 30
    assert result.state.soft_remaining.tool_cost_units == 470
    assert result.state.remaining.tool_cost_units.value == 970
    assert result.released.tool_cost_units == 70
    assert result.state.reservations == ()
    with pytest.raises(RuntimeBudgetConflict, match="already settled"):
        _settle(result.state)


def test_cancel_before_dispatch_preserves_actual_preparation_usage():
    state = _reserve(RuntimeBudgetState.initial(_policy())).state
    result = _settle(
        state,
        usage=MeasuredBudgetVector.from_framework_usage(active_time_ms=12, database_write_bytes=32),
        disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
    )
    assert result.state.consumed.active_time_ms == 12
    assert result.state.consumed.database_write_bytes == 32
    assert result.state.consumed.tool_cost_units == 0
    assert result.state.soft_remaining.active_time_ms == 488


def test_not_executed_is_not_a_backdoor_to_refund_dispatched_usage():
    initial = RuntimeBudgetState.initial(_policy())
    claimed = _reserve(initial).state
    with pytest.raises(RuntimeBudgetConflict, match="requires a dispatch"):
        _settle(claimed)
    dispatched = dispatch_runtime_budget(claimed, reservation_number=1, attempt_ref="attempt:one")
    with pytest.raises(RuntimeBudgetConflict, match="fresh dispatch"):
        dispatch_runtime_budget(dispatched, reservation_number=1, attempt_ref="attempt:one")
    with pytest.raises(RuntimeBudgetConflict, match="not-started evidence"):
        _settle(dispatched, disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED)
    with pytest.raises(RuntimeBudgetConflict, match="effect-only"):
        _settle(
            dispatched,
            disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
            not_started_evidence_ref="tool:verified-not-started",
        )
    result = _settle(
        dispatched,
        usage=MeasuredBudgetVector.from_framework_usage(active_time_ms=2),
        disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
        not_started_evidence_ref="tool:verified-not-started",
    )
    assert result.state.reservations == ()
    assert result.state.consumed.active_time_ms == 2


def test_unknown_tool_cost_remains_reserved_without_fusing_other_work():
    state = _dispatch(_reserve(RuntimeBudgetState.initial(_policy(fuse=("tool_cost_units",)))))
    result = _settle(state, usage=_unknown_tool_usage(), disposition=SettlementDisposition.OUTCOME_UNKNOWN)
    assert result.unresolved
    assert result.released.is_zero()
    assert result.state.mode is BudgetMode.ACTIVE
    assert result.state.remaining.tool_cost_units.state is MeasurementState.KNOWN
    assert result.state.remaining.tool_cost_units.value == 900
    assert result.state.soft_remaining.tool_cost_units == 400
    with pytest.raises(RuntimeBudgetConflict, match="explicit reconciliation"):
        _settle(result.state)
    with pytest.raises(RuntimeBudgetConflict, match="prior liability"):
        _settle(result.state, disposition=SettlementDisposition.RECONCILED, reconciliation_of="wrong")
    resolved = _settle(
        result.state,
        usage=MeasuredBudgetVector.from_framework_usage(tool_cost_units=50),
        disposition=SettlementDisposition.RECONCILED,
        reconciliation_of=result.measurement_ref,
    )
    assert not resolved.unresolved
    assert resolved.state.reservations == ()
    assert resolved.state.consumed.tool_cost_units == 50
    assert resolved.state.soft_remaining.tool_cost_units == 450


def test_unknown_provider_framework_cost_is_not_silently_zero():
    state = _dispatch(_reserve(RuntimeBudgetState.initial(_policy(fuse=("tool_cost_units",))), effect=BudgetEffectKind.PROVIDER))
    result = _settle(state, usage=_unknown_tool_usage(), disposition=SettlementDisposition.OUTCOME_UNKNOWN)
    assert result.state.mode is BudgetMode.FUSED
    assert result.state.remaining.tool_cost_units.state is MeasurementState.UNKNOWN
    assert runtime_child_capacity(result.state, tranche=BudgetVector(wall_time_ms=1), maximum_count=8) == 0


def test_reconciliation_charges_only_delta_and_rejects_usage_regression():
    state = _dispatch(_reserve(RuntimeBudgetState.initial(_policy())))
    first = _settle(state, disposition=SettlementDisposition.OUTCOME_UNKNOWN)
    with pytest.raises(B06ConflictError, match="regressed"):
        _settle(
            first.state,
            usage=MeasuredBudgetVector.from_framework_usage(tool_cost_units=29),
            disposition=SettlementDisposition.RECONCILED,
            reconciliation_of=first.measurement_ref,
        )
    second = _settle(
        first.state,
        usage=MeasuredBudgetVector.from_framework_usage(tool_cost_units=40),
        disposition=SettlementDisposition.RECONCILED,
        reconciliation_of=first.measurement_ref,
    )
    assert second.state.consumed.tool_cost_units == 40
    assert second.state.soft_remaining.tool_cost_units == 460


def test_tool_reservation_overage_keeps_actual_usage_and_fuses():
    state = _dispatch(_reserve(RuntimeBudgetState.initial(_policy())))
    result = _settle(state, usage=MeasuredBudgetVector.from_framework_usage(tool_cost_units=120))
    assert result.state.consumed.tool_cost_units == 120
    assert result.state.soft_remaining.tool_cost_units == 380
    assert result.state.mode is BudgetMode.FUSED
    assert result.state.fuse_dimensions == ("tool_cost_units",)
    assert result.state.reservations == ()


def test_many_settled_steps_do_not_retain_reservation_history():
    state = RuntimeBudgetState.initial(_policy())
    zero = MeasuredBudgetVector.from_framework_usage()
    for index in range(60):
        attempt = f"attempt:{index}"
        grant = _reserve(state, attempt=attempt)
        state = _dispatch(grant)
        state = settle_runtime_budget(
            state,
            reservation_number=grant.reservation.reservation_number,
            attempt_ref=attempt,
            usage=zero,
            measurement_ref=f"result:{index}",
            disposition=SettlementDisposition.SUCCEEDED,
        ).state
    assert not state.reservations
    assert state.next_reservation_number == 61
    assert state.soft_remaining == state.policy.initial_soft_tranche


def test_internal_budget_transitions_use_no_json_hash_or_files(monkeypatch):
    policy = _policy()
    usage = MeasuredBudgetVector.from_framework_usage(tool_cost_units=30)

    def forbidden(*args, **kwargs):
        raise AssertionError("Internal current-budget operation crossed an IO/encoding boundary")

    with monkeypatch.context() as patch:
        for name in ("dumps", "loads", "dump", "load"):
            patch.setattr(json, name, forbidden)
        patch.setattr(builtins, "open", forbidden)
        patch.setattr(hashlib, "sha256", forbidden)
        state = RuntimeBudgetState.initial(policy)
        state = _dispatch(_reserve(state))
        result = _settle(state, usage=usage)
    assert result.state.consumed.tool_cost_units == 30


def _owner_with_budget():
    owner = RuntimeTaskRegistry().admit(
        execution_id="task:budget-integration",
        command_id="admit",
        admission=RuntimeValueRef("admission", ("accepted",)),
    )
    state = RuntimeBudgetState.initial(_policy())
    owner.publish(
        expected=owner.snapshot().version,
        command_id="budget:initialize",
        update=RuntimeTaskUpdate(budget=RuntimeValueRef("budget:initial", state)),
    )
    grant = _reserve(state)
    claim = owner.claim_attempt(
        expected=owner.snapshot().version,
        command_id="tool:claim",
        attempt_id="attempt:one",
        kind=RuntimeAttemptKind.TOOL,
        request_ref=RuntimeDataRef("journal:request"),
        budget=RuntimeValueRef("budget:reserved", grant.state),
    )
    return owner, claim.attempt


def test_owner_cancel_does_not_retire_before_preparation_cost_is_settled():
    owner, token = _owner_with_budget()
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("journal:cancel"))
    owner.request_terminal(
        expected=owner.snapshot().version,
        command_id="terminal",
        terminal_ref=RuntimeDataRef("journal:terminal"),
    )
    snapshot = owner.snapshot()
    assert snapshot.open_attempt_count == 0
    assert not snapshot.release_ready
    with pytest.raises(RuntimeStateConflict, match="responsibility"):
        owner.retire(expected=snapshot.version, command_id="retire")
    settled = _settle(
        snapshot.budget.value,
        usage=MeasuredBudgetVector.from_framework_usage(active_time_ms=12),
        disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
    )
    owner.accept_result(
        expected=snapshot.version,
        command_id="tool:result",
        token=token,
        outcome=RuntimeAttemptStatus.NOT_EXECUTED,
        result_ref=RuntimeDataRef("journal:result"),
        usage_ref=RuntimeDataRef("journal:result"),
        budget=RuntimeValueRef("budget:settled", settled.state),
    )
    assert owner.snapshot().budget.value.consumed.active_time_ms == 12
    assert owner.snapshot().release_ready
    owner.retire(expected=owner.snapshot().version, command_id="retire")
    assert owner.snapshot().budget is None


def test_owner_late_reconciliation_settles_budget_and_result_in_one_publication():
    owner, token = _owner_with_budget()
    snapshot = owner.snapshot()
    dispatched_budget = dispatch_runtime_budget(
        snapshot.budget.value, reservation_number=1, attempt_ref="attempt:one"
    )
    owner.mark_dispatched(
        expected=snapshot.version,
        command_id="tool:dispatch",
        token=token,
        budget=RuntimeValueRef("budget:dispatched", dispatched_budget),
    )
    snapshot = owner.snapshot()
    unknown = _settle(snapshot.budget.value, usage=_unknown_tool_usage(), disposition=SettlementDisposition.OUTCOME_UNKNOWN)
    owner.accept_result(
        expected=snapshot.version,
        command_id="tool:unknown",
        token=token,
        outcome=RuntimeAttemptStatus.UNKNOWN,
        result_ref=RuntimeDataRef("journal:unknown"),
        usage_ref=RuntimeDataRef("journal:unknown"),
        budget=RuntimeValueRef("budget:unknown", unknown.state),
    )
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("journal:cancel"))
    owner.request_terminal(
        expected=owner.snapshot().version,
        command_id="terminal",
        terminal_ref=RuntimeDataRef("journal:terminal"),
    )
    snapshot = owner.snapshot()
    assert snapshot.unknown_attempt_count == 1
    assert not snapshot.release_ready
    resolved = _settle(
        snapshot.budget.value,
        disposition=SettlementDisposition.RECONCILED,
        reconciliation_of=unknown.measurement_ref,
    )
    budget_ref = RuntimeValueRef("budget:resolved", resolved.state)
    values = dict(
        expected=snapshot.version,
        command_id="tool:resolved",
        token=token,
        outcome=RuntimeAttemptStatus.FAILED,
        result_ref=RuntimeDataRef("journal:resolved"),
        usage_ref=RuntimeDataRef("journal:resolved"),
        budget=budget_ref,
    )
    assert owner.resolve_unknown(**values).applied
    assert not owner.resolve_unknown(**values).applied
    assert owner.snapshot().unknown_attempt_count == 0
    assert owner.snapshot().budget.value.consumed.tool_cost_units == 30
    assert owner.snapshot().release_ready


def test_budget_fuse_blocks_previously_reserved_but_not_dispatched_work():
    state = RuntimeBudgetState.initial(_policy())
    first = _reserve(state)
    second = _reserve(first.state, attempt="attempt:two")
    dispatched = dispatch_runtime_budget(second.state, reservation_number=1, attempt_ref="attempt:one")
    fused = _settle(dispatched, usage=MeasuredBudgetVector.from_framework_usage(tool_cost_units=120)).state
    assert fused.mode is BudgetMode.FUSED
    with pytest.raises(RuntimeBudgetConflict, match="barrier"):
        dispatch_runtime_budget(fused, reservation_number=2, attempt_ref="attempt:two")


def test_non_tool_unknown_blocks_fresh_dispatch_even_without_unknown_dimensions():
    state = RuntimeBudgetState.initial(_policy())
    provider = _reserve(state, effect=BudgetEffectKind.PROVIDER)
    tool = _reserve(provider.state, attempt="attempt:two")
    dispatched = dispatch_runtime_budget(tool.state, reservation_number=1, attempt_ref="attempt:one")
    unresolved = _settle(dispatched, disposition=SettlementDisposition.OUTCOME_UNKNOWN).state
    assert unresolved.mode is BudgetMode.ACTIVE
    assert not unresolved.remaining.unknown_dimensions()
    with pytest.raises(RuntimeBudgetConflict, match="barrier"):
        dispatch_runtime_budget(unresolved, reservation_number=2, attempt_ref="attempt:two")


@pytest.mark.parametrize("number", [True, 1.0, "1", 0, -1])
def test_reservation_numbers_are_not_coerced(number):
    state = _reserve(RuntimeBudgetState.initial(_policy())).state
    with pytest.raises(ValueError, match="positive integer"):
        state.reservation(number)


@pytest.mark.parametrize("reference", [True, {"verified": True}, ""])
def test_not_started_evidence_must_be_a_typed_reference(reference):
    state = _dispatch(_reserve(RuntimeBudgetState.initial(_policy())))
    with pytest.raises(ValueError, match="reference"):
        _settle(
            state,
            usage=MeasuredBudgetVector.from_framework_usage(),
            disposition=SettlementDisposition.FAILED_NOT_EXECUTED,
            not_started_evidence_ref=reference,
        )


def test_unknown_preparation_cost_cannot_turn_into_an_executed_effect():
    state = _reserve(RuntimeBudgetState.initial(_policy())).state
    usage = MeasuredBudgetVector(
        **{
            name: BudgetMeasurement.unknown() if name == "active_time_ms" else BudgetMeasurement.known(0)
            for name in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    unresolved = _settle(state, usage=usage, disposition=SettlementDisposition.FAILED_NOT_EXECUTED)
    retained = unresolved.state.reservation(1)
    assert retained.not_executed
    assert not retained.was_dispatched
    assert unresolved.state.remaining.active_time_ms.state is MeasurementState.UNKNOWN
    with pytest.raises(RuntimeBudgetConflict, match="effect-only"):
        _settle(
            unresolved.state,
            usage=MeasuredBudgetVector.from_framework_usage(active_time_ms=9, tool_cost_units=1),
            disposition=SettlementDisposition.RECONCILED,
            reconciliation_of=unresolved.measurement_ref,
        )
    resolved = _settle(
        unresolved.state,
        usage=MeasuredBudgetVector.from_framework_usage(active_time_ms=9),
        disposition=SettlementDisposition.RECONCILED,
        reconciliation_of=unresolved.measurement_ref,
    )
    assert not resolved.unresolved
    assert resolved.state.consumed.active_time_ms == 9
    assert resolved.state.consumed.tool_cost_units == 0
