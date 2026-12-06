from __future__ import annotations

from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2 import budget as budget_module
from core.yichen_llm_workbench.v2 import lifecycle as lifecycle_module
from core.yichen_llm_workbench.v2 import measurements as measurement_module
from core.yichen_llm_workbench.v2.accepted_domain_payload import accepted_domain_payload
from core.yichen_llm_workbench.v2.budget import (
    AttemptReservationRequest,
    B06ConflictError,
    BudgetUsageRecord,
    SettlementDisposition,
    SettlementRequest,
    binding_from_view,
)
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes, canonical_sha256
from core.yichen_llm_workbench.v2.generated_digests import _DigestCreation, create_with_digests
from core.yichen_llm_workbench.v2.lifecycle import PerTaskMutationProposal
from core.yichen_llm_workbench.v2.measurements import (
    MeasuredBudgetVector,
    MeasurementContract,
    ToolBudgetSettlementBinding,
    UsageMeasurementBinding,
)
from core.yichen_llm_workbench.v2.steps import StepBudgetGrant, StepBudgetRequest
from core.yichen_llm_workbench.v2.store.events import LedgerEvent
from core.yichen_llm_workbench.v2.store.projections import projection_event_value
from core.yichen_llm_workbench.v2.store.records import LedgerTransaction
from tests.yichen_llm_workbench.v2 import test_planning as planning_fixtures
from tests.yichen_llm_workbench.v2.test_budget import (
    NOW,
    TEST_B06_AUTHORITY_REF,
    _dispatch,
    _limits,
    _owner,
    _stack,
    _step_request,
    _typed_usage_binding,
    _usage,
)
from tests.yichen_llm_workbench.v2.test_steps import (
    _Budget,
    _Provider,
    _Revocation,
    _active_plan,
    _b05_stack,
    _effect_stack,
    _provider_completed_step,
    _step_controller,
)


@pytest.mark.parametrize(
    ("encoded", "expected_error"),
    [(b"{", lifecycle_module.LifecycleError),
     (b"[]", lifecycle_module.LifecycleError),
     (b"{}", ValidationError)],
)
def test_cold_lifecycle_model_reports_original_validation_failure(
    tmp_path, monkeypatch, encoded, expected_error,
):
    authority = SimpleNamespace(read_bytes=lambda: encoded, verify=lambda: None)
    monkeypatch.setattr(
        lifecycle_module, "_PinnedRegularFileAuthority",
        lambda *args, **kwargs: nullcontext(authority),
    )
    with pytest.raises(expected_error):
        lifecycle_module._read_json_model(tmp_path / "invalid.json", PerTaskMutationProposal)


def test_verification_scope_owns_typed_arguments_and_exact_proposal_without_json(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = _stack(tmp_path)
    view, fold, state, _basis, _fence = stack.governor._snapshot(stack.execution_id)
    policy = state.envelope.policy
    value = _limits(wall_time_ms=7)
    replacement = _limits(wall_time_ms=8)
    proposal = PerTaskMutationProposal(
        authority_ref=TEST_B06_AUTHORITY_REF,
        operation="scope-probe",
        current_plan_revision_id=view.task_execution.current_plan_revision_id,
        occurred_at_unix_ms=NOW,
    )
    other_proposal = proposal.model_copy()
    changed_view = view.model_copy(update={"head_sequence": view.head_sequence + 1})

    def unexpected(*args, **kwargs):
        raise AssertionError("memory-only verification must not encode or hash JSON")

    monkeypatch.setattr(budget_module, "canonical_sha256", unexpected)
    monkeypatch.setattr(budget_module, "canonical_json_bytes", unexpected)
    with stack.verifier._record_verification_scope(view, fold, state, policy) as scope:
        arguments = {"reservation": value, "count": 1}
        assert scope.resolve(kind="typed", arguments=arguments, operation=lambda: "proof") == "proof"
        arguments["reservation"] = replacement
        with pytest.raises(B06ConflictError, match="authority changed"):
            scope.resolve(
                kind="typed", arguments={"count": 1, "reservation": value},
                operation=lambda: "conflicting-proof",
            )
        scope.freeze(proposal)
        assert scope.resolve(
            kind="typed", arguments={"count": 1, "reservation": value}, operation=unexpected,
        ) == "proof"
        assert scope.resolve(kind="typed", arguments=arguments, operation=unexpected) is None
        assert scope.resolve(
            kind="typed", arguments={"count": True, "reservation": value}, operation=unexpected,
        ) is None
        assert scope.resolve(
            kind="different", arguments={"count": 1, "reservation": value}, operation=unexpected,
        ) is None
        with pytest.raises(TypeError, match="immutable typed"):
            scope.resolve(kind="typed", arguments={"mutable": []}, operation=unexpected)
        assert scope.accepts(verifier=stack.verifier, proposal=proposal, view=view)
        assert not scope.accepts(verifier=stack.verifier, proposal=other_proposal, view=view)
        assert not scope.accepts(verifier=stack.verifier, proposal=proposal, view=changed_view)
        with pytest.raises(B06ConflictError, match="already frozen"):
            scope.freeze(proposal)


def test_generated_budget_digests_are_single_pass_and_cold_input_remains_strict(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = _stack(tmp_path)
    request = _step_request(stack, "item-typed", exact=80, effective=100, digest_character="1")
    grant = stack.governor.grant_step(request)
    state = stack.governor.read_state(stack.execution_id)
    decision = state.step_decisions[-1]
    reservation = state.reservation(grant.reservation_id).reservation

    attempt = stack.governor.reserve_attempt(AttemptReservationRequest(
        binding=binding_from_view(stack.lifecycle.read_lifecycle_view(stack.execution_id)),
        reserved_by=_owner(stack), consumer=_owner(stack), attempt_id="typed-attempt",
        requested=_limits(wall_time_ms=1000), caller_idempotency_key="typed-attempt",
    ))
    dispatch = _dispatch(stack, attempt, "typed-effect")
    actual_usage = _usage(wall_time_ms=250)
    measurement_binding = _typed_usage_binding(
        stack, reservation=attempt, dispatch=dispatch,
        cumulative_usage=actual_usage, usage_receipt_ref="typed-usage",
    )
    assert type(actual_usage) is MeasuredBudgetVector
    assert type(measurement_binding) is UsageMeasurementBinding
    scope_view, scope_fold, scope_state, _, _ = stack.governor._snapshot(stack.execution_id)
    scope_proposal = PerTaskMutationProposal(
        authority_ref=TEST_B06_AUTHORITY_REF, operation="measurement-scope-probe",
        current_plan_revision_id=scope_view.task_execution.current_plan_revision_id,
        occurred_at_unix_ms=NOW,
    )
    with stack.verifier._record_verification_scope(
        scope_view, scope_fold, scope_state, scope_state.envelope.policy,
    ) as scope:
        arguments = {"measurement_binding": measurement_binding, "cumulative_usage": actual_usage}
        assert scope.resolve(kind="usage-measurement", arguments=arguments, operation=lambda: "proof") == "proof"
        scope.freeze(scope_proposal)
        assert scope.resolve(kind="usage-measurement", arguments=arguments, operation=lambda: None) == "proof"
    settlement = stack.governor.settle_reservation(SettlementRequest(
        binding=binding_from_view(stack.lifecycle.read_lifecycle_view(stack.execution_id)),
        reservation_id=attempt.reservation_id, settlement_ref="typed-settlement",
        disposition=SettlementDisposition.SUCCEEDED, cumulative_usage=actual_usage,
        measurement_binding=measurement_binding,
        usage_receipt_ref="typed-usage", caller_idempotency_key="typed-settlement",
    ))
    _, fold, _, _, _ = stack.governor._snapshot(stack.execution_id)
    usage = next(
        item.body.usage for item in reversed(fold.decoded_events)
        if isinstance(getattr(item.body, "usage", None), BudgetUsageRecord)
    )
    tool_settlement = create_with_digests(
        ToolBudgetSettlementBinding, digest_fields=("binding_sha256",),
        reservation_id=attempt.reservation_id,
        settlement_ref=settlement.settlement_ref,
        settlement_sha256=settlement.settlement_sha256,
        measurement_verification=settlement.measurement_verification,
        terminal_state="settled",
    )
    records = (
        (state.envelope.policy, "policy_sha256"),
        (decision, "decision_sha256"),
        (reservation, "reservation_sha256"),
        (usage, "usage_sha256"),
        (settlement, "settlement_sha256"),
        (measurement_binding.provenance[0], "provenance_sha256"),
        (measurement_binding, "binding_sha256"),
        (settlement.measurement_verification, "verification_sha256"),
        (tool_settlement, "binding_sha256"),
    )
    for record, digest_field in records:
        values = {
            name: getattr(record, name) for name in type(record).model_fields if name != digest_field
        }
        digest_calls = []

        def counted(value):
            if isinstance(value, dict) and value.keys() == values.keys():
                digest_calls.append(value)
            return canonical_sha256(value)

        with monkeypatch.context() as patch:
            if isinstance(record, MeasurementContract):
                patch.setattr(measurement_module, "_canonical_sha256", counted)
            else:
                patch.setattr(budget_module, "canonical_sha256", counted)
            generated = create_with_digests(type(record), digest_fields=(digest_field,), **values)
        assert len(digest_calls) == 1
        assert canonical_json_bytes(generated) == canonical_json_bytes(record)
        assert type(record).model_validate_json(canonical_json_bytes(record)) == record
        hostile = record.model_dump(mode="json")
        hostile[digest_field] = "f" * 64
        with pytest.raises(ValidationError, match="digest does not match"):
            type(record).model_validate_json(canonical_json_bytes(hostile))
        with pytest.raises(ValidationError, match="digest does not match"):
            type(record).model_validate_json(
                canonical_json_bytes(hostile),
                context=_DigestCreation(record, frozenset({digest_field})),
            )

    for record, digest_field, changes in (
        (measurement_binding.provenance[0], "provenance_sha256", {"generation": 0}),
        (measurement_binding, "binding_sha256", {"dispatch_ref": None, "dispatch_sha256": None}),
        (settlement.measurement_verification, "verification_sha256", {"dispatch_ref": None}),
        (tool_settlement, "binding_sha256", {"terminal_state": "unknown_liability"}),
    ):
        values = {name: getattr(record, name) for name in type(record).model_fields if name != digest_field}
        with pytest.raises(ValidationError):
            create_with_digests(type(record), digest_fields=(digest_field,), **{**values, **changes})

    # An internal narrow projection carries the original typed request through
    # validation; only cold input has to rebuild that predecessor request.
    def no_request_reconstruction(*args, **kwargs):
        raise AssertionError("accepted request was reconstructed")

    with monkeypatch.context() as patch:
        patch.setattr(StepBudgetRequest, "__init__", no_request_reconstruction)
        assert stack.governor._narrow_step_grant(decision, reservation) == grant
        values = {name: getattr(grant, name) for name in StepBudgetGrant.model_fields}
        values["final_projection_ref"] = "another-projection"
        with pytest.raises(ValidationError, match="exact predecessor"):
            StepBudgetGrant._from_request(request, **values)
    assert StepBudgetGrant.model_validate_json(canonical_json_bytes(grant)) == grant
    hostile = grant.model_dump(mode="json")
    hostile["final_projection_ref"] = "another-projection"
    hostile["grant_sha256"] = canonical_sha256({k: v for k, v in hostile.items() if k != "grant_sha256"})
    with pytest.raises(ValidationError, match="exact predecessor"):
        StepBudgetGrant.model_validate_json(canonical_json_bytes(hostile))


def test_step_prepare_keeps_successful_grant_instead_of_reprojecting(tmp_path: Path) -> None:
    stack = _b05_stack(tmp_path)
    active, fence = _active_plan(stack)

    class BudgetWithOwnedResult(_Budget):
        def durable_step_grant(self, **kwargs):
            assert not self.grants, "successful grant was needlessly reprojected"
            return super().durable_step_grant(**kwargs)

    budget = BudgetWithOwnedResult([])
    controller = _step_controller(stack, budget=budget)
    prepared = controller.prepare_step(
        stack[0], plan_item_ref=next(item.item_id for item in active.items if item.state.value == "active"),
        lease_fence=fence, lease_owner_ref="worker-1", command_id="owned-grant",
        occurred_at_unix_ms=NOW,
    )
    assert prepared.budget_grant is next(iter(budget.grants.values()))


def test_effect_start_warm_handoff_retains_typed_facts_and_cold_checks(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    class EpochOwner:
        pass

    owner = EpochOwner()
    registrations = []
    original_controller = planning_fixtures._controller

    def live_controller(*args, **kwargs):
        result = original_controller(*args, **kwargs)
        store = result[1]
        registrations.append((store, store._arm_kernel_live_epoch(owner)))
        return result

    # The ordinary fixture completes recovery without a kernel epoch request.
    # Arm before its real startup pipeline so this test exercises live ownership.
    monkeypatch.setattr(planning_fixtures, "_controller", live_controller)
    owned_facts = []
    original_projection = lifecycle_module.projection_event_value

    def require_owned(model_type, event):
        if model_type in (
            lifecycle_module.EffectStartAuthorizationFact,
            lifecycle_module.EffectStartCommitFact,
        ):
            accepted = accepted_domain_payload(event, model_type)
            assert accepted is not None, "fresh effect fact was treated as cold JSON"
            assert original_projection(model_type, event) is accepted.body
            owned_facts.append((model_type, event, accepted.body))
        return original_projection(model_type, event)

    try:
        stack, provider_sink, _tool_sink = _effect_stack(tmp_path)
        store, request = registrations[0]
        assert store._kernel_live_epoch_is_owned(owner, request)
        active, fence = _active_plan(stack)
        controller = _step_controller(
            stack, provider=_Provider(), revocation=_Revocation(), effect_start=stack[3],
        )
        with monkeypatch.context() as patch:
            patch.setattr(lifecycle_module, "projection_event_value", require_owned)
            _provider_completed_step(stack, controller, active, fence, prefix="owned-effect")
        assert provider_sink.claim_count == 1
        assert {item[0] for item in owned_facts} == {
            lifecycle_module.EffectStartAuthorizationFact, lifecycle_module.EffectStartCommitFact,
        }
        warm_view = stack[2].read_lifecycle_view(stack[0])
        durable_bytes = tuple(canonical_json_bytes(item) for item in store.read_transactions(stack[0]))
    finally:
        for store, request in registrations:
            if store._kernel_live_epoch_is_owned(owner, request):
                store._close_kernel_live_epoch(owner, request)
            elif store._kernel_live_epoch_is_armed(owner, request):
                store._disarm_kernel_live_epoch(owner, request)

    # No live cache or runtime payload provenance crosses the durable boundary.
    cold_transactions = tuple(LedgerTransaction.model_validate_json(data) for data in durable_bytes)
    fact_types = {
        lifecycle_module.EFFECT_START_AUTHORIZED_EVENT: lifecycle_module.EffectStartAuthorizationFact,
        lifecycle_module.EFFECT_START_RECEIPT_EVENT: lifecycle_module.EffectStartCommitFact,
    }
    for transaction in cold_transactions:
        for event in transaction.events:
            if event.event_type in fact_types:
                assert accepted_domain_payload(event, fact_types[event.event_type]) is None
    assert stack[2]._view_from_transactions(stack[0], cold_transactions) == warm_view
    for model_type, event, fact in owned_facts:
        cold = LedgerEvent.model_validate_json(canonical_json_bytes(event))
        assert accepted_domain_payload(cold, model_type) is None
        assert projection_event_value(model_type, cold) == fact
        hostile = fact.model_dump(mode="json")
        hostile["request_sha256"] = "f" * 64
        with pytest.raises(ValidationError):
            model_type.model_validate_json(canonical_json_bytes(hostile))
