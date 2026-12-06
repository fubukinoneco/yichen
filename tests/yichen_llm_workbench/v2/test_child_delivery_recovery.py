from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2.completion_outbox import fold_completion_outbox
from core.yichen_llm_workbench.v2.children import (
    ChildModelRoute,
    ChildRuntimeObservationState,
)
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    ChildDeliveryState,
    ChildResourceState,
    ChildWorkDisposition,
    ParentReviewDisposition,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.delegation import (
    B08BarrierVerifier,
    B08ChildClosureVerifier,
    B08DomainVerifier,
    B08UnpublishedChildTrancheVerifier,
    B06ChildTranchePort,
    ChildDelegationController,
)
from core.yichen_llm_workbench.v2.identity_contracts import NameLeaseState
from core.yichen_llm_workbench.v2.lifecycle import (
    CHILD_CONTROLLER_AUTHORITY_REF,
    LifecycleController,
    _LIFECYCLE_INTERNAL_CAPABILITY,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.store import IdentityAllocator, NamePoolExhaustedError
from tests.yichen_llm_workbench.v2.test_budget import _stack as _budget_stack
from tests.yichen_llm_workbench.v2.legacy_child_fixture import (
    _ArtifactAuthority,
    _AuthorizationPort,
    _Clock,
    _Notifier,
    _RuntimePort,
    _Stack,
    _begin_cancel,
    _complete,
    _completion_report,
    _consume,
    _spawn,
    _spawn_request,
    _stack,
)


def _production_budget_stack(tmp_path: Path) -> _Stack:
    budget_stack = _budget_stack(tmp_path)
    lifecycle = budget_stack.lifecycle
    task_store = lifecycle.task_store
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    clock = _Clock(
        lifecycle.read_lifecycle_view(
            budget_stack.execution_id
        ).task_execution.updated_at_unix_ms
    )
    budget = B06ChildTranchePort(
        governor=budget_stack.governor,
        lifecycle=lifecycle,
        closure_verifier=B08ChildClosureVerifier(task_store),
        clock=clock,
    )
    budget_stack.verifier._unpublished_child_tranche_verifier = (
        B08UnpublishedChildTrancheVerifier(task_store)
    )
    composition = lifecycle._issue_child_delegation_composition(
        _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
        current_time_authority=clock,
    )
    runtime = _RuntimePort(clock)
    notifier = _Notifier(clock)
    authorization = _AuthorizationPort(
        lifecycle,
        composition.controller_capability,
    )
    artifact_authority = _ArtifactAuthority(task_store)
    name_catalog = NameCatalog.load_managed()

    def allowed_model_refs(_view):
        return ("model:child",)

    def route_resolver(model_ref):
        return ChildModelRoute(
            model_option_ref=model_ref,
            private_route_fingerprint=canonical_sha256({"model": model_ref}),
        )

    def parent_capabilities(_view):
        return ("cap.read", "cap.write")

    def slot_limit(_view):
        return 3

    lifecycle._domain_mutation_verifiers[CHILD_CONTROLLER_AUTHORITY_REF] = (
        B08DomainVerifier(
            task_store,
            identity_allocator=allocator,
            name_catalog=name_catalog,
            budget_port=budget,
            runtime_port=runtime,
            authorization_port=authorization,
            artifact_authority=artifact_authority,
            notifier=notifier,
            allowed_model_refs=allowed_model_refs,
            route_resolver=route_resolver,
            parent_capabilities=parent_capabilities,
            slot_limit=slot_limit,
            current_time_authority=clock,
            _test_only=True,
        )
    )
    controller = ChildDelegationController(
        lifecycle=lifecycle,
        task_store=task_store,
        identity_allocator=allocator,
        name_catalog=name_catalog,
        budget_port=budget,
        runtime_port=runtime,
        authorization_port=authorization,
        artifact_authority=artifact_authority,
        notifier=notifier,
        allowed_model_refs=allowed_model_refs,
        route_resolver=route_resolver,
        parent_capabilities=parent_capabilities,
        _test_composition_capability=composition.controller_capability,
        _test_only=True,
        clock=clock,
        current_time_authority=clock,
    )
    view = lifecycle.read_lifecycle_view(budget_stack.execution_id)
    session = view.current_session
    assert session is not None
    fence = SimpleNamespace(
        task_execution_id=view.execution_id,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
        generation=session.generation,
        ledger_sequence=view.head_sequence,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
    )
    return _Stack(
        execution_id=budget_stack.execution_id,
        lifecycle=lifecycle,
        allocator=allocator,
        budget=budget,  # type: ignore[arg-type]
        runtime=runtime,
        notifier=notifier,
        authorization=authorization,
        artifact_authority=artifact_authority,
        controller=controller,
        clock=clock,
        spawn_issuer=composition.main_spawn_issuer,
        main_lease_fence=fence,
        scheduler=budget_stack.lifecycle._queue_notifier,
    )


def _restart(stack: _Stack, *, notification_fails: bool = False) -> _Stack:
    notifier = _Notifier(stack.clock, fail=notification_fails)
    barrier = B08BarrierVerifier(
        task_store=stack.controller.task_store,
        identity_allocator=stack.allocator,
        budget_port=stack.budget,
    )
    lifecycle = LifecycleController(
        stack.controller.task_store,
        barrier_evidence_verifiers={"child": barrier},
    )
    composition = lifecycle._issue_child_delegation_composition(
        _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
        current_time_authority=stack.clock,
    )
    authorization = _AuthorizationPort(
        lifecycle,
        composition.controller_capability,
    )
    artifact_authority = _ArtifactAuthority(stack.controller.task_store)
    lifecycle._domain_mutation_verifiers[CHILD_CONTROLLER_AUTHORITY_REF] = (
        B08DomainVerifier(
            stack.controller.task_store,
            identity_allocator=stack.allocator,
            name_catalog=stack.controller.name_catalog,
            budget_port=stack.budget,
            runtime_port=stack.runtime,
            authorization_port=authorization,
            artifact_authority=artifact_authority,
            notifier=notifier,
            allowed_model_refs=stack.controller.allowed_model_refs,
            route_resolver=stack.controller.route_resolver,
            parent_capabilities=stack.controller.parent_capabilities,
            slot_limit=stack.controller.slot_limit,
            current_time_authority=stack.clock,
            _test_only=True,
        )
    )
    controller = ChildDelegationController(
        lifecycle=lifecycle,
        task_store=stack.controller.task_store,
        identity_allocator=stack.allocator,
        name_catalog=stack.controller.name_catalog,
        budget_port=stack.budget,
        runtime_port=stack.runtime,
        authorization_port=authorization,
        artifact_authority=artifact_authority,
        notifier=notifier,
        allowed_model_refs=lambda _view: ("model:child",),
        route_resolver=stack.controller.route_resolver,
        parent_capabilities=lambda _view: ("cap.read", "cap.write"),
        _test_composition_capability=composition.controller_capability,
        _test_only=True,
        slot_limit=stack.controller.slot_limit,
        clock=stack.clock,
        current_time_authority=stack.clock,
    )
    return _Stack(
        execution_id=stack.execution_id,
        lifecycle=lifecycle,
        allocator=stack.allocator,
        budget=stack.budget,
        runtime=stack.runtime,
        notifier=notifier,
        authorization=authorization,
        artifact_authority=artifact_authority,
        controller=controller,
        clock=stack.clock,
        spawn_issuer=composition.main_spawn_issuer,
        main_lease_fence=stack.main_lease_fence,
        scheduler=stack.scheduler,
    )


def test_notification_loss_keeps_result_frees_resources_and_restart_rebuilds_inbox(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path, notifier_fail=True, slots=1)
    assignment = _spawn(stack, _spawn_request(stack, 1))
    receipt = _complete(stack, assignment.assignment_id)
    assert receipt.delivery_pending
    assert stack.runtime.active == {}
    assert stack.budget.is_closed(
        task_execution_id=stack.execution_id,
        assignment_id=assignment.assignment_id,
    )

    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    terminal = view.child_assignments[0]
    assert terminal.resource_state is ChildResourceState.RELEASED
    assert terminal.child_name_lease.state is NameLeaseState.RELEASED
    projection, inbox = stack.controller.task_store.load_projections(stack.execution_id)
    assert len(projection.child_results) == 1
    assert tuple(item.inbox_id for item in inbox.pending_items) == (
        assignment.assignment_id,
    )

    replacement = _spawn(stack, _spawn_request(stack, 2))
    assert replacement.assignment_id == "assignment-2"
    restarted = _restart(stack)
    rebuilt_projection, rebuilt_inbox = restarted.controller.task_store.load_projections(
        restarted.execution_id
    )
    assert len(rebuilt_projection.child_results) == 1
    assert rebuilt_inbox.pending_items[0].inbox_id == assignment.assignment_id
    assert restarted.controller.deliver_pending(restarted.execution_id) == 1
    reconciled = _consume(
        restarted,
        assignment.assignment_id,
        ParentReviewDisposition.ACCEPTED,
    )
    assert reconciled.delivery_state is ChildDeliveryState.RECONCILED
    assert restarted.controller.task_store.load_projections(
        restarted.execution_id
    )[1].pending_items == ()
    outbox = fold_completion_outbox(
        execution_id=restarted.execution_id,
        events=restarted.lifecycle.read_domain_events(restarted.execution_id).events,
    )
    assert all(
        item.notification is not None
        for item in outbox.items
        if item.envelope.assignment_id == assignment.assignment_id
    )


def test_wait_timeout_is_not_terminal_then_missing_runtime_is_lost_unknown(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    assignment = _spawn(stack, _spawn_request(stack, 1))
    before = stack.controller.task_store.load_head(stack.execution_id).sequence
    outcome = stack.controller.wait_for_result(
        execution_id=stack.execution_id,
        assignment_id=assignment.assignment_id,
    )
    after = stack.controller.task_store.load_head(stack.execution_id).sequence
    assert outcome.timed_out and not outcome.terminal
    assert after == before

    stack.runtime.observations[assignment.assignment_id] = (
        ChildRuntimeObservationState.MISSING
    )
    stack.runtime.unknown_cleanup.add(assignment.assignment_id)
    terminal = stack.controller.reconcile_runtime(
        execution_id=stack.execution_id,
        assignment_id=assignment.assignment_id,
    )
    assert terminal.work_disposition is ChildWorkDisposition.LOST
    assert terminal.report_missing
    assert terminal.resource_state is ChildResourceState.RELEASED
    assert terminal.child_name_lease.state is NameLeaseState.RELEASED
    result = stack.controller.task_store.load_projections(stack.execution_id)[0].child_results[0]
    assert result.outcome_unknown
    assert result.responsibility_receipt_refs
    assert stack.runtime.active == {}
    assert stack.budget.is_closed(
        task_execution_id=stack.execution_id,
        assignment_id=assignment.assignment_id,
    )


def test_parent_cancel_cascades_without_runtime_budget_or_name_leaks(tmp_path: Path) -> None:
    stack = _stack(tmp_path)
    assignments = [_spawn(stack, _spawn_request(stack, index)) for index in (1, 2)]
    stack.runtime.unknown_cancel.add(assignments[1].assignment_id)
    stack.runtime.unknown_cleanup.add(assignments[1].assignment_id)
    _begin_cancel(stack)
    closed = stack.controller.cancel_parent(execution_id=stack.execution_id)
    assert len(closed) == 2
    assert stack.runtime.active == {}
    assert all(
        stack.budget.is_closed(
            task_execution_id=stack.execution_id,
            assignment_id=item.assignment_id,
        )
        for item in closed
    )
    assert all(item.resource_state is ChildResourceState.RELEASED for item in closed)
    assert all(item.delivery_state is ChildDeliveryState.RECONCILED for item in closed)
    assert all(item.child_name_lease.state is NameLeaseState.RELEASED for item in closed)
    assert closed[1].work_disposition is ChildWorkDisposition.LOST


def test_spawn_response_loss_reconciles_same_identity_name_and_tranche(tmp_path: Path) -> None:
    stack = _stack(tmp_path)
    request = _spawn_request(stack, 1)
    stack.budget.fail_after_first_reserve = True
    recovered = _spawn(stack, request)
    allocator_projection = stack.allocator.load_projection("person/workbench")
    child_reservations = [
        item
        for item in allocator_projection.reservations
        if item.identity.agent_kind.value == "child"
    ]
    assert len(child_reservations) == 1
    assert len(stack.budget.reservations) == 1

    assert recovered.child_identity == child_reservations[0].identity
    assert stack.budget.reserve_calls == 1
    assert stack.runtime.launch_calls == 1
    replay = _spawn(stack, request)
    assert replay.child_identity == recovered.child_identity
    assert stack.runtime.launch_calls == 1

    second = _stack(tmp_path / "runtime-loss")
    second.runtime.fail_after_first_launch = True
    second_request = _spawn_request(second, 1)
    with pytest.raises(RuntimeError, match="response loss"):
        _spawn(second, second_request)
    durable_identity = next(
        item.child_identity
        for item in second.lifecycle.read_lifecycle_view(second.execution_id).child_assignments
        if item.assignment_id == second_request.assignment_id
    )
    recovered_runtime = _spawn(second, second_request)
    assert recovered_runtime.child_identity == durable_identity
    assert second.runtime.launch_calls == 1
    assert len(second.runtime.active) == 1


class _EmptyChildCatalog:
    def snapshots_for_allocator(self, *, pool):
        del pool
        return ()


def test_name_pool_exhaustion_has_no_assignment_budget_or_slot_claim(tmp_path: Path) -> None:
    stack = _stack(tmp_path, slots=1)
    verifier = stack.lifecycle._domain_mutation_verifiers[
        CHILD_CONTROLLER_AUTHORITY_REF
    ]
    original_catalog = stack.controller.name_catalog
    empty_catalog = _EmptyChildCatalog()
    stack.controller.name_catalog = empty_catalog  # type: ignore[assignment]
    verifier.name_catalog = empty_catalog  # type: ignore[attr-defined,assignment]
    request = _spawn_request(stack, 1)
    with pytest.raises(NamePoolExhaustedError):
        _spawn(stack, request)
    assert stack.budget.reservations == {}
    assert stack.lifecycle.read_lifecycle_view(stack.execution_id).child_assignments == ()
    child_reservations = [
        item
        for item in stack.allocator.load_projection("person/workbench").reservations
        if item.identity.agent_kind.value == "child"
    ]
    assert child_reservations == []

    stack.controller.name_catalog = original_catalog
    verifier.name_catalog = original_catalog  # type: ignore[attr-defined]
    assignment = _spawn(stack, _spawn_request(stack, 2))
    assert assignment.assignment_id == "assignment-2"


def test_rebuilt_cancel_restores_durable_b06_reservation_before_compensation(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = _production_budget_stack(tmp_path)
    request = _spawn_request(stack, 1)
    original_commit = stack.controller._commit

    def lose_budget_fact(**kwargs):
        if kwargs["operation"] == "budget-reserved":
            raise RuntimeError("simulated Task budget fact loss")
        return original_commit(**kwargs)

    monkeypatch.setattr(stack.controller, "_commit", lose_budget_fact)
    with pytest.raises(RuntimeError, match="budget fact loss"):
        _spawn(stack, request)
    identity_fact = stack.controller._identity_fact(
        stack.execution_id,
        request.assignment_id,
    )
    assert identity_fact is not None
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    parent = AgentExecutionOwner(
        task_execution_id=stack.execution_id,
        identity=view.main_agent.identity,
    )
    child = AgentExecutionOwner(
        task_execution_id=stack.execution_id,
        identity=identity_fact.reservation.identity,
        parent_main_agent=view.main_agent.identity.as_ref(),
        assignment_id=request.assignment_id,
    )
    durable = stack.budget.reservation_for_assignment(
        parent_main=parent,
        child=child,
        assignment_id=request.assignment_id,
    )
    assert durable is not None
    assert stack.controller._budget_fact(stack.execution_id, request.assignment_id) is None

    restarted = _restart(stack)
    _begin_cancel(restarted)
    assert restarted.controller.cancel_parent(execution_id=restarted.execution_id) == ()
    restored = restarted.controller._budget_fact(
        restarted.execution_id,
        request.assignment_id,
    )
    assert restored == durable
    assert stack.budget.is_closed(
        task_execution_id=stack.execution_id,
        assignment_id=request.assignment_id,
    )
    assert restarted.allocator.unpublished_reservations("person/workbench") == ()

    # Replaying through another controller instance neither re-reserves nor
    # duplicates Task compensation facts.
    replayed = _restart(restarted)
    assert replayed.controller.cancel_parent(execution_id=replayed.execution_id) == ()
    events = replayed.lifecycle.read_domain_events(replayed.execution_id).events
    assert sum(event.event_type == "b08.budget.reserved" for event in events) == 1
    assert sum(event.event_type == "b08.spawn.compensated" for event in events) == 1
    reservations = [
        item.reservation
        for item in stack.budget.governor.read_state(stack.execution_id).reservations
        if item.reservation.assignment_id == request.assignment_id
    ]
    assert len(reservations) == 1


@pytest.mark.parametrize(
    "crash_window",
    (
        "after_result_intent",
        "after_result_commit_before_name_release",
        "after_b06_close_before_task_fact",
    ),
)
def test_recover_execution_sagas_closes_completion_postcommit_windows(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    crash_window: str,
) -> None:
    stack = _stack(tmp_path / crash_window)
    assignment = _spawn(stack, _spawn_request(stack, 1))
    report = _completion_report(stack, assignment.assignment_id)

    if crash_window == "after_result_commit_before_name_release":
        monkeypatch.setattr(
            stack.controller,
            "_ensure_name_released",
            lambda _result: (_ for _ in ()).throw(
                RuntimeError("simulated crash before name release")
            ),
        )
    else:
        original_commit = stack.controller._commit

        def crash_at_commit(**kwargs):
            operation = kwargs["operation"]
            if crash_window == "after_result_intent" and operation == "result-committed":
                raise RuntimeError("simulated crash after result intent")
            if (
                crash_window == "after_b06_close_before_task_fact"
                and operation == "budget-closed"
            ):
                assert assignment.assignment_id in stack.budget.closures
                raise RuntimeError("simulated crash after B06 close")
            return original_commit(**kwargs)

        monkeypatch.setattr(stack.controller, "_commit", crash_at_commit)

    with pytest.raises(RuntimeError, match="simulated crash"):
        stack.controller.complete(report)

    restarted = _restart(stack)
    recovered = restarted.controller.recover_execution_sagas(
        restarted.execution_id
    )
    assert len(recovered) == 1
    assert recovered[0].resources_released
    assert recovered[0].name_released
    assert recovered[0].budget_closed
    assert not recovered[0].delivery_pending

    replayed = restarted.controller.recover_execution_sagas(
        restarted.execution_id
    )
    assert replayed == recovered
    assert restarted.notifier.calls == [assignment.assignment_id]
    projection, inbox = restarted.controller.task_store.load_projections(
        restarted.execution_id
    )
    assert len(projection.child_results) == 1
    assert tuple(item.inbox_id for item in inbox.pending_items) == (
        assignment.assignment_id,
    )
    terminal = restarted.lifecycle.read_lifecycle_view(
        restarted.execution_id
    ).child_assignments[0]
    assert terminal.resource_state is ChildResourceState.RELEASED
    assert terminal.child_name_lease.state is NameLeaseState.RELEASED
    assert terminal.delivery_state is ChildDeliveryState.NOTIFIED
    assert stack.budget.is_closed(
        task_execution_id=stack.execution_id,
        assignment_id=assignment.assignment_id,
    )

    reconciled = _consume(
        restarted,
        assignment.assignment_id,
        ParentReviewDisposition.ACCEPTED,
    )
    assert reconciled.delivery_state is ChildDeliveryState.RECONCILED
    barrier = restarted.controller.child_barrier_evidence(
        execution_id=restarted.execution_id
    )
    assert barrier.closed and barrier.open_obligation_refs == ()

    events = restarted.lifecycle.read_domain_events(restarted.execution_id).events
    assert sum(event.event_type == "b08.result.intent" for event in events) == 1
    assert sum(event.event_type == "child_result.snapshot" for event in events) == 1
    assert sum(event.event_type == "b08.budget.closed" for event in events) == 1
    assert sum(event.event_type == "b08.completion.enqueued" for event in events) == 1
