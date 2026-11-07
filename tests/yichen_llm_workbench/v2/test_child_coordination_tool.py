from __future__ import annotations

import json
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    OwnerRef,
    ToolAttemptState,
    ToolExecutionDisposition,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.lifecycle import LifecycleController
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.production_host import (
    prepare_workbench_v2_production_host,
)
from core.yichen_llm_workbench.v2.store.final_records import FinalLedgerStore
from core.yichen_llm_workbench.v2.task_runtime_kernel import (
    CurrentTaskProductionConfiguration,
)
from core.yichen_llm_workbench.v2.tools import (
    InMemoryToolAttemptLedger,
    InMemoryToolBudgetAuthority,
    ToolResultProjector,
    UnifiedToolExecutionGateway,
)
from core.yichen_llm_workbench.v2.tools.child_coordination import (
    CHILD_COORDINATION_DESCRIPTOR_REF,
    CHILD_COORDINATION_EXECUTION_AUTHORITY_REF,
    CHILD_COORDINATION_MAX_WAIT_MS,
    ChildCoordinationToolBackend,
    ChildCoordinationToolError,
    create_child_coordination_tool_components,
)
from core.yichen_llm_workbench.v2.tools.execution_context import (
    DetachedToolExecutionContextFactory,
    ToolExecutionCancelled,
    ToolExecutionContextError,
)
from core.yichen_llm_workbench.v2.tools.tool_attempt_records import ToolBackendRequest
from tests.yichen_llm_workbench.v2.test_admission import (
    _controller,
    _origin,
    _request,
)
from tests.yichen_llm_workbench.v2.legacy_child_fixture import (
    _complete,
    _publish_parent_final_with_detached_children,
    _spawn,
    _spawn_request,
    _stack,
)
from tests.yichen_llm_workbench.v2.test_lifecycle import _active_task
from tests.yichen_llm_workbench.v2.test_production_host import _grants
from tests.yichen_llm_workbench.v2.test_unified_tools import (
    NOW,
    _EffectVerifier,
    _artifact_service_for_store,
    _invocation,
    _registry_context,
)


def _main_owner(lifecycle: LifecycleController, execution_id: str) -> AgentExecutionOwner:
    view = lifecycle.read_lifecycle_view(execution_id)
    return AgentExecutionOwner(
        task_execution_id=execution_id,
        identity=view.main_agent.identity,
    )


def _gateway(
    *, components, task_store, execution_context_factory=None,
) -> UnifiedToolExecutionGateway:
    return UnifiedToolExecutionGateway(
        ledger=InMemoryToolAttemptLedger(),
        budget_authority=InMemoryToolBudgetAuthority(),
        result_projector=ToolResultProjector(
            _artifact_service_for_store(task_store)
        ),
        backends={components.descriptor.descriptor_ref: components.backend},
        backend_identity_authorities={
            components.authority.authority_ref: components.authority,
        },
        effect_start_verifier=_EffectVerifier(),
        execution_context_factory=execution_context_factory,
        clock=lambda: NOW + 30,
        allow_volatile_test_ledger=True,
    )


def test_child_coordination_profile_reserves_the_standard_result_lifecycle() -> None:
    profile = create_child_coordination_tool_components(
        checked_at_unix_ms=NOW
    ).profile

    assert profile.reservation.artifact_bytes == 4 * 1024 * 1024
    assert profile.reservation.model_projection_bytes == 2 * 32 * 1024
    assert profile.reservation.ui_projection_bytes == 2 * 12 * 1024
    assert profile.reservation.database_write_bytes == 2 * 12 * 1024
    assert profile.reservation.step_working_set_bytes == 2 * 1024 * 1024


def _backend_request(descriptor, arguments, *, descriptor_sha256=None):
    request = ToolBackendRequest.create(
        execution_id="child-coordination-unit-task",
        generation=1,
        step_id="step-child-coordination",
        attempt_ref="attempt-child-coordination",
        call_ref="call-child-coordination",
        descriptor_ref=descriptor.descriptor_ref,
        descriptor_sha256=(
            descriptor.descriptor_sha256 if descriptor_sha256 is None else descriptor_sha256
        ),
        arguments=arguments,
        idempotency_key="child-coordination-unit-request",
        effect_receipt_ref="child-coordination-unit-effect",
        effect_receipt_sha256="e" * 64,
        timeout_ms=descriptor.timeout_ms,
        deadline_unix_ms=NOW + descriptor.timeout_ms,
    )
    context = DetachedToolExecutionContextFactory(wall_clock_ms=lambda: NOW).create(request)
    return request, context


def _bound_unit_backend():
    components = create_child_coordination_tool_components(checked_at_unix_ms=NOW)
    store = SimpleNamespace(data_root="unit-root", has_live_task=lambda execution_id: False)
    lifecycle = SimpleNamespace(
        task_store=store,
        read_lifecycle_view=lambda execution_id: SimpleNamespace(
            task_execution=SimpleNamespace(owner="unit-owner")
        ),
    )
    components.backend.bind(
        lifecycle=lifecycle,
        scheduler=SimpleNamespace(task_store=store),
        final_store=SimpleNamespace(data_root="unit-root", load_record=lambda execution_id: None),
    )
    return components


@pytest.mark.parametrize(
    ("arguments", "code"),
    [
        ({"action": []}, "invalid_action"),
        ({"action": "unknown"}, "invalid_action"),
        ({"action": "list", "task_execution_id": ""}, "invalid_target"),
        ({"action": "read"}, "invalid_assignment"),
        ({"action": "list", "assignment_id": 1}, "invalid_assignment"),
        ({"action": "wait", "after_sequence": True}, "invalid_wait_bounds"),
        ({"action": "wait", "after_sequence": None}, "invalid_wait_bounds"),
        ({"action": "wait", "timeout_ms": CHILD_COORDINATION_MAX_WAIT_MS + 1}, "invalid_wait_bounds"),
        ({"action": "status", "assignment_id": "absent"}, "assignment_not_found"),
        ({"action": "read", "assignment_id": "absent"}, "assignment_not_found"),
    ],
)
def test_expected_child_request_failure_has_receipt_and_followup_can_succeed(
    monkeypatch, arguments, code,
) -> None:
    components = _bound_unit_backend()
    backend = components.backend
    monkeypatch.setattr(backend, "_snapshot", lambda **kwargs: (1, []))
    request, context = _backend_request(components.descriptor, arguments)

    assert backend.query(request, context=context) is None
    for operation in (backend.execute, backend.reconcile):
        outcome = operation(request, context=context)
        assert outcome.state is ToolAttemptState.FAILED
        assert outcome.disposition is ToolExecutionDisposition.EXECUTED_NO_EFFECT
        assert outcome.executed and outcome.outcome_known and outcome.effect is False
        assert outcome.error is not None and outcome.error.code.endswith("." + code)
        assert not outcome.retryable and not outcome.error.retryable
        assert outcome.responsibility_receipt_ref is None
        assert outcome.measurement_responsibility_receipt_ref is None
        assert not outcome.cumulative_usage.unknown_dimensions()
        [provenance] = outcome.measurement_provenance
        assert provenance.source_receipt_ref == outcome.receipt_ref

    followup, context = _backend_request(components.descriptor, {"action": "list"})
    outcome = backend.execute(followup, context=context)
    assert outcome.state is ToolAttemptState.SUCCEEDED
    assert outcome.error is None and outcome.payload["assignments"] == []


def test_missing_child_target_is_known_failure_without_masking_storage_failure(monkeypatch) -> None:
    components = _bound_unit_backend()
    request, context = _backend_request(
        components.descriptor, {"action": "list", "task_execution_id": "absent-task"}
    )
    outcome = components.backend.execute(request, context=context)
    assert outcome.state is ToolAttemptState.FAILED
    assert outcome.error.code.endswith(".task_not_found")

    def denied_storage(execution_id):
        raise PermissionError("storage authority unavailable")

    monkeypatch.setattr(components.backend._final_store, "load_record", denied_storage)
    with pytest.raises(PermissionError, match="storage authority unavailable"):
        components.backend.execute(request, context=context)


def test_child_runtime_identity_binding_and_cancellation_are_not_request_failures(monkeypatch) -> None:
    components = create_child_coordination_tool_components(checked_at_unix_ms=NOW)
    request, context = _backend_request(components.descriptor, {"action": "list"})
    with pytest.raises(ChildCoordinationToolError, match="runtime is not bound"):
        components.backend.execute(request, context=context)

    components = _bound_unit_backend()
    with pytest.raises(ToolExecutionContextError, match="another request"):
        components.backend.execute(request, context=replace(context, attempt_ref="wrong-attempt"))
    other_descriptor_request, other_descriptor_context = _backend_request(
        components.descriptor, {"action": "list"}, descriptor_sha256="a" * 64,
    )
    with pytest.raises(ChildCoordinationToolError, match="descriptor differs"):
        components.backend.execute(other_descriptor_request, context=other_descriptor_context)
    with pytest.raises(ChildCoordinationToolError, match="cannot be rebound"):
        components.backend.bind(lifecycle=None, scheduler=None, final_store=None)

    def broken_snapshot(**kwargs):
        raise ChildCoordinationToolError("Child assignment list exceeds the bounded tool projection")

    monkeypatch.setattr(components.backend, "_snapshot", broken_snapshot)
    with pytest.raises(ChildCoordinationToolError, match="exceeds the bounded"):
        components.backend.execute(request, context=context)
    cancelled = replace(context, cancellation=SimpleNamespace(is_set=lambda: True, reason_code="owner_cancelled"))
    with pytest.raises(ToolExecutionCancelled, match="owner_cancelled"):
        components.backend.execute(request, context=cancelled)


def test_child_wait_expires_at_nonzero_budget_without_a_revision_change(monkeypatch) -> None:
    components = _bound_unit_backend()
    elapsed_seconds = 0.0
    waits = []

    def wait_for_change(*, after_revision: int, timeout_seconds: float):
        nonlocal elapsed_seconds
        assert after_revision == 1
        waits.append(timeout_seconds)
        elapsed_seconds += timeout_seconds
        return after_revision

    monkeypatch.setattr(components.backend, "_monotonic", lambda: elapsed_seconds)
    monkeypatch.setattr(components.backend, "_snapshot", lambda **kwargs: (1, []))
    components.backend._scheduler.snapshot = lambda: SimpleNamespace(revision=1)
    components.backend._scheduler.wait_for_change = wait_for_change
    request, context = _backend_request(
        components.descriptor,
        {"action": "wait", "after_sequence": 1, "timeout_ms": 2_000},
    )

    outcome = components.backend.execute(request, context=context)

    assert outcome.state is ToolAttemptState.SUCCEEDED
    assert outcome.payload["timed_out"] is True
    assert outcome.payload["sequence"] == 1
    assert waits == [1.0, 1.0]
    assert elapsed_seconds == 2.0


def _invoke(
    *,
    gateway: UnifiedToolExecutionGateway,
    descriptor,
    envelope,
    disclosure,
    owner: AgentExecutionOwner,
    attempt_ref: str,
    arguments: dict[str, object],
    task_store,
    expected_state: ToolAttemptState = ToolAttemptState.SUCCEEDED,
) -> dict[str, object]:
    invocation, receipt, decision = _invocation(
        descriptor,
        envelope,
        disclosure,
        attempt_ref=attempt_ref,
        arguments=arguments,
        execution_id=owner.task_execution_id,
        owner=owner,
    )
    pair = gateway.execute(
        envelope=envelope,
        disclosure=disclosure,
        invocation=invocation,
        effect_receipt=receipt,
        authorization=decision,
    )
    result = pair.projected_result.result
    assert result.attempt_state is expected_state
    assert result.outcome_known and result.executed and result.effect is False
    assert result.disposition is ToolExecutionDisposition.EXECUTED_NO_EFFECT
    assert pair.settlement is not None
    if expected_state is ToolAttemptState.FAILED:
        assert result.error is not None
        assert result.retryable is False
    artifact = pair.projected_result.artifact_bundle.descriptor.artifact
    payload = json.loads(
        task_store.read_artifact(owner.task_execution_id, artifact).decode("utf-8")
    )
    if expected_state is ToolAttemptState.FAILED:
        assert payload["failure_code"] == result.error.code
    return payload


def test_production_registers_one_exact_child_coordination_backend_for_every_task_port(
    tmp_path: Path,
) -> None:
    task_grant, control_grant = _grants()
    host = prepare_workbench_v2_production_host(
        roots=WorkbenchRoots.resolve(
            str(tmp_path / "production-data"),
            str(Path(__file__).resolve().parents[3]),
        ),
        task_callers={"terminal": task_grant},
        control_callers={"owner": control_grant},
        expose_managed_web_tools=False,
        checked_at_unix_ms=1_777_000_000_000,
    )
    try:
        assembly = host._assembly
        assert type(assembly.composition) is CurrentTaskProductionConfiguration
        descriptor = next(
            item
            for item in assembly.composition.tool_registry.management_snapshot.descriptors
            if item.descriptor_ref == CHILD_COORDINATION_DESCRIPTOR_REF
        )
        backend = assembly.tool_backends[CHILD_COORDINATION_DESCRIPTOR_REF]
        authority = assembly.tool_backend_identity_authorities[
            CHILD_COORDINATION_EXECUTION_AUTHORITY_REF
        ]

        assert type(backend) is ChildCoordinationToolBackend
        assert authority.verify_backend_identity(
            descriptor=descriptor,
            backend=backend,
        ) is True
        assert descriptor.timeout_ms == CHILD_COORDINATION_MAX_WAIT_MS + 1_000
        assert descriptor == create_child_coordination_tool_components(
            checked_at_unix_ms=1_777_000_000_000,
        ).descriptor
        assert all(
            CHILD_COORDINATION_DESCRIPTOR_REF in route.capability.allowed_tool_refs
            for route in assembly.composition.route_registry._routes.values()
        )
    finally:
        host.stop()
        host.retire()


def test_main_uses_b09_to_list_status_read_and_bounded_wait_while_other_owner_is_denied(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    stack = _stack(tmp_path)
    stack.lifecycle._queue_notifier = stack.scheduler
    assignment = _spawn(stack, _spawn_request(stack, 1))
    components = create_child_coordination_tool_components(
        checked_at_unix_ms=NOW
    )
    components.backend.bind(
        lifecycle=stack.lifecycle,
        scheduler=stack.scheduler,
        final_store=stack.controller.final_store,
    )
    _registry, envelope, disclosure = _registry_context(
        components.descriptor,
        execution_id=stack.execution_id,
    )
    gateway = _gateway(
        components=components,
        task_store=stack.controller.task_store,
        execution_context_factory=DetachedToolExecutionContextFactory(
            wall_clock_ms=lambda: NOW + 30,
            monotonic_ns=lambda: 0,
        ),
    )
    owner = _main_owner(stack.lifecycle, stack.execution_id)

    missing = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-missing",
        arguments={"action": "read", "assignment_id": "model-selected-missing-id"},
        task_store=stack.controller.task_store,
        expected_state=ToolAttemptState.FAILED,
    )
    assert missing["failure_code"].endswith(".assignment_not_found")

    listed = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-list",
        arguments={"action": "list"},
        task_store=stack.controller.task_store,
    )
    [listed_assignment] = listed["assignments"]
    assert listed_assignment["assignment_id"] == assignment.assignment_id
    assert "result" not in listed_assignment
    assert "delegated_objective" not in listed_assignment

    status = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-status",
        arguments={
            "action": "status",
            "assignment_id": assignment.assignment_id,
        },
        task_store=stack.controller.task_store,
    )
    [status_assignment] = status["assignments"]
    assert status_assignment["result_available"] is False
    assert status_assignment["delegated_objective"] == assignment.delegated_objective
    assert "result" not in status_assignment

    timed_out = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-zero-wait",
        arguments={
            "action": "wait",
            "after_sequence": status["sequence"],
            "timeout_ms": 0,
        },
        task_store=stack.controller.task_store,
    )
    assert timed_out["timed_out"] is True
    assert timed_out["sequence"] == status["sequence"]

    original_wait = stack.scheduler.wait_for_change
    wait_revisions = []

    def observed_wait(*, after_revision: int, timeout_seconds: float):
        assert not wait_revisions
        assert timeout_seconds == 1.0
        _complete(stack, assignment.assignment_id)
        revision = original_wait(
            after_revision=after_revision,
            timeout_seconds=timeout_seconds,
        )
        assert revision > after_revision
        wait_revisions.append(revision)
        return revision

    # Exercise the durable change at the wait boundary without timing disk writes.
    monkeypatch.setattr(components.backend, "_monotonic", lambda: 0.0)
    monkeypatch.setattr(stack.scheduler, "wait_for_change", observed_wait)
    changed = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-wait",
        arguments={
            "action": "wait",
            "after_sequence": status["sequence"],
            "timeout_ms": 2_000,
        },
        task_store=stack.controller.task_store,
    )
    assert len(wait_revisions) == 1
    assert changed["timed_out"] is False
    assert changed["sequence"] > status["sequence"]

    read = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-read",
        arguments={
            "action": "read",
            "assignment_id": assignment.assignment_id,
        },
        task_store=stack.controller.task_store,
    )
    [read_assignment] = read["assignments"]
    assert read_assignment["result_available"] is True
    assert read_assignment["result"]["conclusion_summary"] == (
        f"Durable result for {assignment.assignment_id}."
    )

    other_controller, _other_store, _other_allocator, _other_scheduler = _controller(
        tmp_path,
        catalog=NameCatalog.load_managed(),
    )
    other_origin = _origin(
        auth_ref="auth-other-owner",
        caller_ref="caller-other-owner",
    ).model_copy(
        update={
            "owner": OwnerRef(
                owner_namespace="person/other-workbench",
                owner_id="owner-2",
            )
        }
    )
    other = other_controller.submit(
        _request(key="submit-other-owner"),
        origin=other_origin,
    )
    assert other.execution_id is not None
    denied = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        attempt_ref="child-coordination-foreign-owner",
        arguments={
            "action": "status",
            "task_execution_id": other.execution_id,
            "assignment_id": assignment.assignment_id,
        },
        owner=owner,
        task_store=stack.controller.task_store,
        expected_state=ToolAttemptState.FAILED,
    )
    assert denied["failure_code"].endswith(".target_not_authorized")
    assert "assignments" not in denied


def test_explicit_later_main_reads_post_final_child_without_restarting_parent(
    tmp_path: Path,
) -> None:
    old = _stack(tmp_path)
    assignment = _spawn(old, _spawn_request(old, 1))
    final = _publish_parent_final_with_detached_children(
        old,
        (assignment,),
        suffix="child-coordination-read",
    )
    final_sha256 = canonical_sha256(final)
    _complete(old, assignment.assignment_id)
    final_store = FinalLedgerStore(tmp_path)
    post_final_revision = final_store.post_final_child_revision(old.execution_id)
    launch_calls = old.runtime.launch_calls
    assert not old.controller.task_store.has_live_task(old.execution_id)

    (
        requester_id,
        requester_store,
        requester_scheduler,
        _requester_leases,
        _requester_fence,
    ) = _active_task(tmp_path, key="query-post-final-child")
    requester_lifecycle = LifecycleController(
        requester_store,
        queue_notifier=requester_scheduler,
    )
    components = create_child_coordination_tool_components(
        checked_at_unix_ms=NOW
    )
    components.backend.bind(
        lifecycle=requester_lifecycle,
        scheduler=requester_scheduler,
        final_store=final_store,
    )
    _registry, envelope, disclosure = _registry_context(
        components.descriptor,
        execution_id=requester_id,
    )
    gateway = _gateway(components=components, task_store=requester_store)
    owner = _main_owner(requester_lifecycle, requester_id)

    payload = _invoke(
        gateway=gateway,
        descriptor=components.descriptor,
        envelope=envelope,
        disclosure=disclosure,
        owner=owner,
        attempt_ref="child-coordination-post-final-read",
        arguments={
            "action": "read",
            "task_execution_id": old.execution_id,
            "assignment_id": assignment.assignment_id,
        },
        task_store=requester_store,
    )

    [row] = payload["assignments"]
    assert row["source"] == "post_final_child_settlement"
    assert row["result"]["conclusion_summary"] == (
        f"Durable result for {assignment.assignment_id}."
    )
    assert not old.controller.task_store.has_live_task(old.execution_id)
    assert old.runtime.launch_calls == launch_calls
    assert old.notifier.calls == []
    assert final_store.post_final_child_revision(old.execution_id) == post_final_revision
    assert canonical_sha256(final_store.load_record(old.execution_id)) == final_sha256
