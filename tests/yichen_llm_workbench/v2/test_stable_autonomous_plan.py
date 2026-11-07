from __future__ import annotations

from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.budget import (
    B06CorruptionError,
    B06EventCodec,
    BudgetLedgerProjector,
    _assert_exact_step_grant_identity,
    _step_grant_identity,
    b06_event_registry,
)
from core.yichen_llm_workbench.v2.contracts import (
    StepOutcome,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.children import ChildSpawnRequest
from core.yichen_llm_workbench.v2.kernel import (
    KernelConflictError,
    _KernelChildAllocationAuthority,
)
from core.yichen_llm_workbench.v2.lifecycle import DomainEventView
from core.yichen_llm_workbench.v2.main_agent import b05_event_registry
from core.yichen_llm_workbench.v2.planning import (
    B05EventCodec,
    PlanCommittedEventData,
    ProgressCommittedEventData,
    latest_plan_revision,
)
from core.yichen_llm_workbench.v2.steps import (
    StepPreparedEventData,
    StepClosedEventData,
    StepProjectionPreparedRecord,
    step_projection_prepared_ref,
)
from tests.yichen_llm_workbench.v2.test_budget import (
    _observation,
    _record_progress,
    _settle_step_assessment,
    _stack,
    _step_request,
)
from tests.yichen_llm_workbench.v2.test_planning import NOW, _refresh_fence
from tests.yichen_llm_workbench.v2.test_steps import (
    _Budget,
    _ClosureVerifier,
    _ProgressBudget,
    _ProgressPolicy,
    _Provider,
    _Revocation,
    _active_plan,
    _child_allocation,
    _child_setup_progress,
    _effect_stack,
    _progress,
    _provider_completed_step,
    _step_controller,
)


class _CountedProgressBudget(_ProgressBudget):
    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self.review_calls = 0

    def review_continuation(self, request):
        self.review_calls += 1
        return super().review_continuation(request)


def test_nonterminal_turns_share_plan_but_not_step_projection_or_budget_identity(
    tmp_path: Path,
) -> None:
    stack, _, _ = _effect_stack(tmp_path)
    execution_id, _, lifecycle, leases, _, _, codec, _ = stack
    initial, fence = _active_plan(stack)
    budget = _Budget([])
    continuation = _CountedProgressBudget()
    prepared_steps = []
    closures = []
    first_controller = None
    for ordinal in range(3):
        controller = _step_controller(
            stack,
            provider=_Provider(),
            revocation=_Revocation(),
            effect_start=leases,
            closure_verifier=_ClosureVerifier(),
            progress_policy=_ProgressPolicy(controller_item_state="active"),
            progress_budget=continuation,
            budget=budget,
        )
        first_controller = first_controller or controller
        prepared, fence = _provider_completed_step(
            stack, controller, initial, fence, prefix=f"stable-{ordinal}"
        )
        terminal = ordinal == 2
        closed = controller.close_step(
            prepared,
            outcome=StepOutcome.COMPLETED,
            proposal=_progress(),
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id=f"stable-close-{ordinal}",
            occurred_at_unix_ms=NOW,
            terminal_completion=terminal,
        )
        prepared_steps.append(prepared)
        closures.append(closed)
        fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
        if not terminal:
            assert closed.plan is initial or closed.plan == initial
            assert closed.progress.controller_item_state == "active"
            assert closed.progress.new_plan_revision_id == initial.plan_revision_id
            assert closed.progress.continuation.completed_plan_item_ids == ()

    assert len({item.step.step_id for item in prepared_steps}) == 3
    assert len({item.projection_prepared_authority for item in prepared_steps}) == 3
    assert len({
        item.projection_prepared_authority.projection_prepared_ref
        for item in prepared_steps
    }) == 3
    for prepared in prepared_steps:
        assert step_projection_prepared_ref(prepared.projection_request) == (
            prepared.projection_prepared_authority.projection_prepared_ref
        )
    assert len({item.budget_grant.request_sha256 for item in prepared_steps}) == 3
    assert continuation.review_calls == 3
    assert closures[-1].plan.revision == initial.revision + 1
    assert closures[-1].plan.items[0].state.value == "completed"
    warm = codec.read_fold(lifecycle, execution_id)
    stream = DomainEventView.model_validate_json(
        canonical_json_bytes(lifecycle.read_domain_events(execution_id))
    )
    cold = B05EventCodec(b05_event_registry()).fold(
        stream, artifact_store=lifecycle.task_store
    )
    assert latest_plan_revision(cold) == latest_plan_revision(warm) == closures[-1].plan
    assert sum(isinstance(item.body, PlanCommittedEventData) for item in cold.decoded_events) == 2
    assert tuple(
        item.body.prepared for item in cold.decoded_events
        if isinstance(item.body, StepPreparedEventData)
    ) == tuple(prepared_steps)

    # Replay the first close after a later real plan revision, from a cold codec.
    assert first_controller is not None
    first_controller._codec = B05EventCodec(b05_event_registry())
    replay = first_controller.close_step(
        prepared_steps[0],
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="stable-close-0",
        occurred_at_unix_ms=NOW,
    )
    assert replay == closures[0]
    assert continuation.review_calls == 3

    # Older production authorities already had Step IDs but plan-scoped refs.
    record = prepared_steps[0].projection_prepared.prepared
    legacy = record.model_dump(mode="json", exclude={"record_sha256"})
    legacy["projection_prepared_ref"] = step_projection_prepared_ref(
        record.projection_request, legacy_plan_scoped=True
    )
    restored = StepProjectionPreparedRecord.model_validate_json(canonical_json_bytes({
        **legacy, "record_sha256": canonical_sha256(legacy),
    }))
    assert restored.projection_request == record.projection_request
    assert restored.projection_prepared_ref != record.projection_prepared_ref


def test_active_plan_recovers_one_lost_continuation_without_second_review(
    tmp_path: Path,
) -> None:
    stack, _, _ = _effect_stack(tmp_path)
    execution_id, _, lifecycle, leases, _, _, codec, _ = stack
    initial, fence = _active_plan(stack)
    continuation = _CountedProgressBudget(
        lifecycle=lifecycle,
        leases=leases,
        advance_on_review=True,
        lose_after_decision_once=True,
    )
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(controller_item_state="active"),
        progress_budget=continuation,
    )
    prepared, fence = _provider_completed_step(
        stack, controller, initial, fence, prefix="stable-lost-continuation"
    )
    with pytest.raises(RuntimeError, match="continuation response loss"):
        controller.close_step(
            prepared,
            outcome=StepOutcome.COMPLETED,
            proposal=_progress(),
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="stable-lost-close",
            occurred_at_unix_ms=NOW,
        )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    closed = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_progress(),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="stable-lost-close",
        occurred_at_unix_ms=NOW,
    )
    assert closed.plan == initial
    assert continuation.review_calls == 1
    assert len(continuation.decisions) == 1
    assert latest_plan_revision(codec.read_fold(lifecycle, execution_id)) == initial


def test_stable_child_allocation_requires_exact_atomic_step_approval(tmp_path: Path) -> None:
    stack, _, _ = _effect_stack(tmp_path)
    execution_id, _, lifecycle, leases, _, _, codec, _ = stack
    initial, fence = _active_plan(stack)
    allocation = _child_allocation()
    controller = _step_controller(
        stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ProgressPolicy(
            controller_item_state="active", approved_child_allocations=(allocation,),
        ),
        progress_budget=_ProgressBudget(),
    )
    prepared, fence = _provider_completed_step(
        stack, controller, initial, fence, prefix="stable-child-allocation"
    )
    result = controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=_child_setup_progress(allocation),
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="stable-child-approval",
        occurred_at_unix_ms=NOW,
    )
    fold = codec.read_fold(lifecycle, execution_id)
    request = ChildSpawnRequest(
        assignment_id="child-assignment-stable",
        task_execution_id=execution_id,
        proposed_by=result.progress.continuation.proposed_by,
        allocation=allocation,
        capability_subset=allocation.capability_subset,
        input_artifacts=result.progress.continuation.new_evidence,
        proposed_at_unix_ms=NOW,
    )
    bind = _KernelChildAllocationAuthority._approved_binding_from_fold
    progress, committed = bind(request, generation=fence.generation, fold=fold)
    assert progress == result.progress
    assert committed.plan == initial
    assert committed.proposal_sha256 is None

    progress_event = next(
        item for item in fold.decoded_events
        if isinstance(item.body, ProgressCommittedEventData)
    )
    closed_event = next(
        item for item in fold.decoded_events
        if isinstance(item.body, StepClosedEventData)
    )
    replacements = (
        None,
        closed_event.model_copy(update={
            "record": closed_event.record.model_copy(update={
                "transaction_sequence": closed_event.record.transaction_sequence - 1,
            }),
        }),
        closed_event.model_copy(update={
            "record": closed_event.record.model_copy(update={
                "transaction_sha256": "0" * 64,
            }),
        }),
        closed_event.model_copy(update={
            "record": closed_event.record.model_copy(update={
                "event_index": progress_event.record.event_index + 1,
            }),
        }),
        closed_event.model_copy(update={
            "body": closed_event.body.model_copy(update={
                "closure_verification_sha256": "0" * 64,
            }),
        }),
    )
    for replacement in replacements:
        altered = fold.model_copy(update={
            "decoded_events": tuple(
                replacement if item is closed_event else item
                for item in fold.decoded_events
                if item is not closed_event or replacement is not None
            ),
        })
        with pytest.raises(KernelConflictError, match="stable Child allocation"):
            bind(request, generation=fence.generation, fold=altered)
    for changes in (
        {"predecessor_plan_sha256": "0" * 64},
        {"predecessor_plan_revision": initial.revision + 1},
    ):
        altered_progress = progress_event.model_copy(update={
            "body": progress_event.body.model_copy(update=changes),
        })
        altered = fold.model_copy(update={
            "decoded_events": tuple(
                altered_progress if item is progress_event else item
                for item in fold.decoded_events
            ),
        })
        with pytest.raises(KernelConflictError, match="stable Child allocation"):
            bind(request, generation=fence.generation, fold=altered)


def test_budget_grants_use_exact_turn_authority_with_same_plan_and_item(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    requests = []
    grants = []
    for ordinal, character in enumerate(("1", "2")):
        request = _step_request(
            stack, "shared-loop-item", exact=20, effective=40,
            digest_character=character,
        )
        grant = stack.governor.grant_step(request)
        assert grant.allows_step_execution
        requests.append(request)
        grants.append(grant)
        assert stack.governor.grant_step(request) == grant
        if ordinal == 0:
            state = stack.governor.read_state(stack.execution_id)
            reservation = state.reservation(grant.reservation_id).reservation
            observation = _observation(
                stack, "stable-turn-one", step_id="stable-step-one",
                plan_item_id=request.active_plan_item_id,
            )
            assessment = _record_progress(stack, observation)
            _settle_step_assessment(
                stack, reservation=reservation, observation=observation,
                assessment=assessment, suffix="stable-first-turn",
            )
    assert requests[0].plan_revision_id == requests[1].plan_revision_id
    assert grants[0].grant_id != grants[1].grant_id
    assert grants[0].reservation_id != grants[1].reservation_id
    for request, grant in zip(requests, grants, strict=True):
        assert stack.governor.durable_step_grant(
            execution_id=request.execution_id, generation=request.generation,
            plan_revision_id=request.plan_revision_id,
            active_plan_item_id=request.active_plan_item_id,
            projection_prepared_ref=request.projection_prepared_authority.projection_prepared_ref,
        ) == grant
    with pytest.raises(B06CorruptionError, match="multiple durable budget decisions"):
        stack.governor.durable_step_grant(
            execution_id=requests[0].execution_id,
            generation=requests[0].generation,
            plan_revision_id=requests[0].plan_revision_id,
            active_plan_item_id=requests[0].active_plan_item_id,
        )
    cold = BudgetLedgerProjector().project(
        B06EventCodec(b06_event_registry()).fold(
            stack.lifecycle.read_domain_events(
                stack.execution_id, event_types=tuple(b06_event_registry())
            )
        )
    )
    assert len(cold.step_decisions) == 2


def test_legacy_plan_scoped_budget_identity_remains_valid(tmp_path: Path) -> None:
    stack = _stack(tmp_path)
    request = _step_request(
        stack, "legacy-item", exact=20, effective=40, digest_character="1"
    )
    grant = stack.governor.grant_step(request)
    state = stack.governor.read_state(stack.execution_id)
    decision = state.step_decisions[0]
    reservation = state.reservation(grant.reservation_id).reservation
    key, decision_ref, reservation_id = _step_grant_identity(
        execution_id=request.execution_id, generation=request.generation,
        plan_revision_id=request.plan_revision_id,
        active_plan_item_id=request.active_plan_item_id,
    )
    decision_values = decision.model_dump(mode="json", exclude={"decision_sha256"})
    decision_values.update({
        "logical_step_key": key, "idempotency_key": key,
        "decision_ref": decision_ref, "reservation_id": reservation_id,
    })
    legacy_decision = type(decision).model_validate_json(canonical_json_bytes({
        **decision_values, "decision_sha256": canonical_sha256(decision_values),
    }))
    reservation_values = reservation.model_dump(
        mode="json", exclude={"reservation_sha256"}
    )
    reservation_values.update({
        "stable_key": key, "reservation_id": reservation_id,
    })
    legacy_reservation = type(reservation).model_validate_json(canonical_json_bytes({
        **reservation_values, "reservation_sha256": canonical_sha256(reservation_values),
    }))
    _assert_exact_step_grant_identity(legacy_decision, legacy_reservation)
