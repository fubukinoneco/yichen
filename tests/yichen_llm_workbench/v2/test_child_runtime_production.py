from __future__ import annotations

import copy
import gc
import json
import multiprocessing
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from dataclasses import dataclass, replace
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from pydantic import ValidationError

import core.yichen_llm_workbench.runtime as runtime_module
import core.yichen_llm_workbench.v2.child_runtime as child_runtime_module
import core.yichen_llm_workbench.v2.delegation as delegation_module
import core.yichen_llm_workbench.v2.kernel as kernel_module
import core.yichen_llm_workbench.v2.provider_runtime_host as provider_host_module
import core.yichen_llm_workbench.v2.tool_runtime as tool_runtime_module
import tests.yichen_llm_workbench.v2.test_steps as step_test_module
from core.yichen_llm_workbench.providers import (
    ProviderAbortResult,
    ProviderExecutionError,
    merged_provider_parameters,
)
from core.yichen_llm_workbench.contracts import ModelSpec
from core.yichen_llm_workbench.runtime import WorkbenchRuntime
from core.yichen_llm_workbench.v2.child_runtime import build_child_runtime_binding
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    BudgetPolicySnapshot,
    ReservationTerminalState,
    SettlementDisposition,
    aggregate_child_tranche_capacity,
    deterministic_child_tranche_from_step_limit,
    validate_child_enabled_budget_policy,
)
from core.yichen_llm_workbench.v2.children import (
    ChildCompletionReport,
    ChildCompletionSource,
    ChildModelToolDescriptor,
    ChildRuntimeCleanupReceipt,
    ChildRuntimeObservationState,
    ChildRuntimeContext,
    ChildRuntimeLaunchRequest,
    ChildSpawnRequest,
    ChildToolCall,
    ChildToolIntent,
    child_assignment_messages_definition_sha256,
    validate_child_assignment_messages,
)
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    ArtifactRef,
    BudgetVector,
    CHILD_FRAMEWORK_USAGE_METHOD_V4,
    CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3,
    ChildAllocationProposal,
    ChildDeliveryState,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    ProposalFailureClass,
    StepOutcome,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    PROVIDER_OBSERVATION_DIMENSIONS,
    MeasuredBudgetVector,
)
from tests.yichen_llm_workbench.v2.test_contracts import (
    _child_identity,
    _child_name,
    _main_identity,
)
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.config import RoleModelDefaults, WorkbenchV2Settings
from core.yichen_llm_workbench.v2.delegation import (
    ChildCapacityError,
    ChildDelegationDisabledError,
    ChildRuntimeEvidenceError,
    ChildSpawnTerminatedError,
    RUNTIME_LAUNCH_ABORTED_EVENT,
    RUNTIME_LAUNCHED_EVENT,
    SPAWN_ABORTED_EVENT,
    SPAWN_INTENT_EVENT,
)
from core.yichen_llm_workbench.v2.identity_contracts import NameLeaseState
from core.yichen_llm_workbench.v2.kernel import (
    KernelConflictError,
    WorkbenchV2ApplicationPort,
)
from core.yichen_llm_workbench.v2.leases import LeaseConflictError
from core.yichen_llm_workbench.v2.planning import (
    ProgressProposal,
    eligible_plan_item_ids,
)
from core.yichen_llm_workbench.v2.steps import StepProgressPolicyDecision
from core.yichen_llm_workbench.v2.tools.web import WEB_SEARCH_DESCRIPTOR_REF
from tests.yichen_llm_workbench.v2.test_kernel import _Graph, _graph
from tests.yichen_llm_workbench.v2.legacy_context_fixture import _large_budget_policy
from tests.yichen_llm_workbench.v2.test_planning import NOW, _refresh_fence
from tests.yichen_llm_workbench.v2.test_steps import (
    _ClosureVerifier,
    _ProgressBudget,
    _Provider,
    _Revocation,
    _evidence,
    _provider_completed_step,
    _step_controller,
)
from tests.yichen_llm_workbench.v2._fresh_process_observer import (
    FreshProcessStageReporter,
    run_fresh_process,
)
from tests.yichen_llm_workbench.v2.kernel_child_scheduler_harness import (
    KernelChildSchedulerHarness,
)
from tests.yichen_llm_workbench.v2.phase_gate import PhaseGate


def _usage(
    *,
    input_tokens: object = 2,
    output_tokens: object = 1,
    total_tokens: object = 3,
    provider_usage: object | None = None,
) -> dict[str, object]:
    """Return the provider adapter's normalized usage envelope."""

    return {
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "total_tokens": total_tokens,
        "provider_usage": (
            {
                "prompt_eval_count": input_tokens,
                "eval_count": output_tokens,
            }
            if provider_usage is None
            else provider_usage
        ),
    }


_DEFAULT_USAGE = object()


class _ProviderHarness:
    def __init__(
        self,
        *,
        block: bool = False,
        usage: object = _DEFAULT_USAGE,
        failure: ProviderExecutionError | None = None,
    ) -> None:
        self.block = block
        self.usage = _usage() if usage is _DEFAULT_USAGE else usage
        self.failure = failure
        self.calls = 0
        self.requests = []
        self.entered = threading.Event()
        self.release = threading.Event()
        self._lock = threading.Lock()


class _ProviderClient:
    def __init__(self, harness: _ProviderHarness) -> None:
        self.harness = harness

    def execute(self, request, _model) -> dict[str, Any]:
        with self.harness._lock:
            self.harness.calls += 1
            self.harness.requests.append(request)
        self.harness.entered.set()
        if self.harness.block:
            assert self.harness.release.wait(timeout=300), "Child test provider was not released"
        if self.harness.failure is not None:
            raise self.harness.failure
        return {
            "data": {
                "text": json.dumps(
                    {"action": "complete", "result": "Canonical Child result."}
                ),
                "provider_response_id": "provider-private-route-detail",
                "status": "completed",
            },
            "artifacts": [],
            "usage": self.harness.usage,
        }

    def abort(self) -> ProviderAbortResult:
        self.harness.release.set()
        return ProviderAbortResult(
            provider_interrupted=True,
            resources_released=True,
            diagnostic="llm.test_child_provider_released",
        )

    def close(self) -> None:
        return None


class _ApproveAllChildAllocations:
    def decide_progress(self, *, plan, prepared, outcome, proposal, verification):
        del prepared
        values = {
            "schema_version": "1.0",
            "policy_ref": "policy:test-approved-child-allocations",
            "plan_sha256": canonical_sha256(plan),
            "proposal_sha256": canonical_sha256(proposal),
            "verification_sha256": verification.verification_sha256,
            "outcome": outcome,
            "controller_item_state": "ready",
            "failure_class": ProposalFailureClass.NONE,
            "normalized_next_actions": proposal.next_actions,
            "normalized_stop_conditions": proposal.stop_conditions,
            "normalized_requested_tranche": proposal.requested_tranche,
            "approved_child_allocations": proposal.child_allocations,
            "progress_assessment_ref": "progress-assessment-child-allocation",
            "progress_assessment_sha256": "b" * 64,
        }
        unsigned = {
            **values,
            "outcome": outcome.value,
            "failure_class": ProposalFailureClass.NONE.value,
            "normalized_next_actions": list(proposal.next_actions),
            "normalized_stop_conditions": list(proposal.stop_conditions),
            "normalized_requested_tranche": (
                proposal.requested_tranche.model_dump(mode="json")
            ),
            "approved_child_allocations": [
                item.model_dump(mode="json") for item in proposal.child_allocations
            ],
        }
        return StepProgressPolicyDecision(
            **values,
            decision_sha256=canonical_sha256(unsigned),
        )


def _approve_allocations(
    graph: _Graph,
    count: int,
    *, output_tokens: int = 500, tranche_overrides: dict[str, int] | None = None,
    resume_parent: bool = False,
    capabilities: tuple[str, ...] = (),
) -> tuple[ChildAllocationProposal, ...]:
    (
        execution_id,
        _admission,
        lifecycle,
        leases,
        _scheduler,
        fence,
        _codec,
        planning,
    ) = graph.stack
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    first = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="child-initial-plan",
        occurred_at_unix_ms=NOW,
    )
    now = NOW
    if resume_parent:
        now = fence.lease_deadline_unix_ms
        leases._observe_locked(execution_id, now)
        fence = leases.takeover_expired(
            execution_id, lease_owner_ref="worker-1",
            command_id="child-parent-resume", observed_wall_clock_unix_ms=now,
        )
        first = planning.rebind_plan_generation(
            execution_id, lease_fence=fence, lease_owner_ref="worker-1",
            command_id="child-parent-rebind", occurred_at_unix_ms=now,
        )
    child_refs = tuple(f"child-candidate-{index}" for index in range(count))
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    active = planning.activate_plan_item(
        execution_id,
        plan_item_ref=eligible_plan_item_ids(first)[0],
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="child-active-plan-item",
        occurred_at_unix_ms=now,
    )
    fence = _refresh_fence(lifecycle.read_lifecycle_view(execution_id), fence)
    allocations = tuple(
        ChildAllocationProposal(
            candidate_ref=child_ref,
            objective=f"Complete bounded Child objective {index}.",
            completion_contract=AcceptanceContract(
                summary="Return one canonical durable Child result.",
                criteria=("Commit the result before resource release.",),
            ),
            proposed_model_option_ref="model:test",
            selection_reason="The autonomous Main delegated independent bounded work.",
            capability_subset=capabilities,
            requested_tranche=BudgetVector(**{
                "wall_time_ms": 100_000,
                "active_time_ms": 100_000,
                "artifact_bytes": 1_000_000,
                "step_working_set_bytes": 1_000_000,
                "database_write_bytes": 1_000_000,
                **(tranche_overrides or {}),
            }),
        )
        for index, child_ref in enumerate(child_refs)
    )
    controller = _step_controller(
        graph.stack,
        provider=_Provider(),
        revocation=_Revocation(),
        effect_start=leases,
        closure_verifier=_ClosureVerifier(),
        progress_policy=_ApproveAllChildAllocations(),
        progress_budget=_ProgressBudget(),
    )
    with pytest.MonkeyPatch.context() as step_clock:
        step_clock.setattr(step_test_module, "NOW", now)
        prepared, fence = _provider_completed_step(
            graph.stack, controller, active, fence, prefix="child-allocation",
        )
    progress = ProgressProposal(
        summary="Approved the durable Child allocations.",
        evidence_refs=(_evidence(),),
        unresolved_item_refs=(),
        requested_tranche=BudgetVector(wall_time_ms=1),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Dispatch only the approved Child candidates.",),
        stop_conditions=("Stop on any allocation proof mismatch.",),
        child_allocations=allocations,
    )
    controller.close_step(
        prepared,
        outcome=StepOutcome.COMPLETED,
        proposal=progress,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="child-allocation-progress",
        occurred_at_unix_ms=now,
    )
    return allocations


@dataclass
class _Environment:
    graph: _Graph
    app: WorkbenchV2ApplicationPort
    scheduler: KernelChildSchedulerHarness
    harness: _ProviderHarness
    allocations: tuple[ChildAllocationProposal, ...]

    def close(self) -> None:
        self.harness.release.set()
        self.graph.close()


def _child_enabled_budget_policy(*, slots: int) -> BudgetPolicySnapshot:
    base = _large_budget_policy(settings_revision=8)
    managed_slots = max(WorkbenchV2Settings().child_slots_per_main, slots)
    aggregate = aggregate_child_tranche_capacity(
        deterministic_child_tranche_from_step_limit(
            base.maximum_step_attempt_reservation
        ),
        count=managed_slots,
    )

    def componentwise_max(
        left: BudgetLimitVector,
        right: BudgetLimitVector,
    ) -> BudgetLimitVector:
        return BudgetLimitVector.from_overrides(
            **{
                field: max(getattr(left, field), getattr(right, field))
                for field in BudgetLimitVector.model_fields
            }
        )

    hard = componentwise_max(base.hard_limits, aggregate)
    policy = BudgetPolicySnapshot.create(
        policy_ref=base.policy_ref,
        settings_revision=base.settings_revision,
        admission_task_settings_sha256=base.admission_task_settings_sha256,
        hard_limits=hard,
        initial_soft_tranche=hard,
        maximum_step_attempt_reservation=(
            base.maximum_step_attempt_reservation
        ),
        maximum_continuation_tranche=componentwise_max(
            base.maximum_continuation_tranche,
            aggregate,
        ),
        closure_tranche=base.closure_tranche,
        minimum_marginal_value_bps=base.minimum_marginal_value_bps,
        soft_warning_remaining_bps=base.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
    )
    return validate_child_enabled_budget_policy(
        policy,
        child_slots_per_main=managed_slots,
    )


def _environment(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    *,
    count: int = 4,
    block: bool = False,
    slots: int = 3,
    usage: object = _DEFAULT_USAGE,
    failure: ProviderExecutionError | None = None,
    output_tokens: int = 500,
    tranche_overrides: dict[str, int] | None = None,
    resume_parent: bool = False,
    wall_clock=None,
    compression_target_tokens: int = WorkbenchV2Settings().compression_target_tokens,
    child_capabilities: tuple[str, ...] = (),
) -> _Environment:
    graph = _graph(
        tmp_path / "data",
        tmp_path / "config",
        child_capabilities=child_capabilities,
        wall_clock=wall_clock,
        budget_policy=_child_enabled_budget_policy(slots=slots),
        task_settings_provider=lambda: WorkbenchV2Settings(
            default_main_model_ref="model:test",
            role_default_model_refs=RoleModelDefaults(chat="model:test"),
            allowed_child_model_refs=("model:test",),
            compression_target_tokens=compression_target_tokens,
        ),
    )
    allocations = _approve_allocations(
        graph, count, output_tokens=output_tokens, tranche_overrides=tranche_overrides,
        resume_parent=resume_parent,
        capabilities=child_capabilities,
    )
    if slots != 3:
        WorkbenchV2SettingsStore(graph.control_plane_plan.config_dir).apply_patch(
            {"child_slots_per_main": slots},
            expected_revision=1,
        )
    harness = _ProviderHarness(block=block, usage=usage, failure=failure)
    monkeypatch.setattr(
        runtime_module,
        "ProviderClient",
        lambda *_arguments, **_kwargs: _ProviderClient(harness),
    )
    monkeypatch.setattr(
        provider_host_module,
        "ProviderClient",
        lambda *_arguments, **_kwargs: _ProviderClient(harness),
    )
    scheduler = KernelChildSchedulerHarness.install(monkeypatch)
    return _Environment(
        graph=graph,
        app=graph.issue(),
        scheduler=scheduler,
        harness=harness,
        allocations=allocations,
    )


def _request(environment: _Environment, number: int) -> ChildSpawnRequest:
    view = environment.graph.composition.lifecycle.read_lifecycle_view(
        environment.graph.execution_id
    )
    return ChildSpawnRequest(
        assignment_id=f"production-assignment-{number}",
        task_execution_id=environment.graph.execution_id,
        proposed_by=AgentExecutionOwner(
            task_execution_id=environment.graph.execution_id,
            identity=view.main_agent.identity,
        ),
        allocation=environment.allocations[number],
        capability_subset=environment.allocations[number].capability_subset,
        proposed_at_unix_ms=NOW,
    )


def _finish(environment: _Environment, assignment_id: str):
    assert environment.harness.entered.wait(timeout=5)
    for _ in range(12):
        assignment = environment.scheduler.reconcile_child(
            execution_id=environment.graph.execution_id,
            assignment_id=assignment_id,
        )
        if assignment.child_result_record_id is not None:
            return assignment
        time.sleep(0.05)
    raise AssertionError("Child runtime did not reach a durable result")


def _child_result(environment: _Environment, assignment_id: str):
    view = environment.graph.composition.lifecycle.read_lifecycle_view(
        environment.graph.execution_id
    )
    return next(
        item for item in view.child_results if item.assignment_id == assignment_id
    )


def _child_reservation(environment: _Environment, assignment_id: str):
    budget = environment.graph.composition.budget_governor.read_state(
        environment.graph.execution_id
    )
    return next(
        item
        for item in budget.reservations
        if item.reservation.assignment_id == assignment_id
    )


def _child_settlement_count(graph: _Graph, reservation_id: str) -> int:
    return sum(
        event.event_type == "b06.budget.settlement_recorded"
        and event.payload.get("body", {}).get("settlement", {}).get("reservation_id")
        == reservation_id
        for transaction in graph.composition.task_store.read_transactions(graph.execution_id)
        for event in transaction.events
    )


def _child_settlement_snapshot(environment: _Environment, assignment_id: str):
    reservation = _child_reservation(environment, assignment_id)
    settlement = reservation.settlement
    assert settlement is not None
    return (
        settlement.cumulative_usage,
        settlement.usage_receipt_ref,
        settlement.settlement_sha256,
        _child_settlement_count(environment.graph, settlement.reservation_id),
    )


def _child_runtime_records(environment: _Environment, assignment):
    binding = environment.scheduler._port._kernel._child_runtime_binding
    assert binding is not None
    raw_runtime = binding._runtime_port._raw_port
    report = raw_runtime.terminal_report(
        task_execution_id=environment.graph.execution_id,
        assignment_id=assignment.assignment_id,
        expected_generation=assignment.current_generation,
    )
    assert report is not None
    state = raw_runtime._store.read(
        raw_runtime._identity(
            task_execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
            expected_generation=assignment.current_generation,
        )
    )
    assert state.cleanups
    return report, state.cleanups[-1].receipt, _child_result(
        environment, assignment.assignment_id
    )


def _fresh_child_recovery_worker(
    data_root: str,
    config_root: str,
    execution_id: str,
    assignment_id: str,
    budget_policy_json: dict[str, object],
    result_channel,
) -> None:
    reporter = FreshProcessStageReporter(result_channel)
    graph: _Graph | None = None
    original_submit_impl = WorkbenchRuntime._submit_impl
    submit_attempts = 0
    payload: dict[str, object] | None = None
    primary_error: str | None = None
    cleanup_error: str | None = None
    worker_patch = pytest.MonkeyPatch()

    def forbid_child_resend(self, request, *args, **kwargs):
        nonlocal submit_attempts
        if request.job_id.startswith("b08-child-"):
            submit_attempts += 1
            raise AssertionError("fresh B08 recovery attempted a second physical send")
        return original_submit_impl(self, request, *args, **kwargs)

    try:
        reporter.stage("worker_started")
        WorkbenchRuntime._submit_impl = forbid_child_resend
        graph = _graph(
            Path(data_root),
            Path(config_root),
            require_dispatch=False,
            complete_startup_handoff=False,
            child_capabilities=(),
            budget_policy=BudgetPolicySnapshot.model_validate(budget_policy_json),
        )
        reporter.stage("graph_reopened")
        scheduler = KernelChildSchedulerHarness.install(worker_patch)
        app = graph.issue()
        reporter.stage("kernel_issued")
        startup = app.startup()
        reporter.stage("startup_complete")
        view = graph.composition.lifecycle.read_lifecycle_view(execution_id)
        assignment = next(
            item
            for item in view.child_assignments
            if item.assignment_id == assignment_id
        )
        child_result = next(
            (
                item
                for item in view.child_results
                if item.assignment_id == assignment_id
            ),
            None,
        )
        budget = graph.composition.budget_governor.read_state(execution_id)
        reservation = next(
            item
            for item in budget.reservations
            if item.reservation.assignment_id == assignment_id
        )
        replay_stable = False
        if child_result is not None and reservation.settlement is not None:
            settlement = reservation.settlement
            usage, _ = delegation_module._child_result_usage(
                graph.composition.task_store, child_result,
            )
            assert usage == settlement.cumulative_usage
            verified = delegation_module.B08ChildUsageMeasurementVerifier(
                graph.composition.task_store,
            ).verify_usage_measurement(
                measurement_binding=None,
                cumulative_usage=usage,
                usage_receipt_ref=settlement.usage_receipt_ref,
                responsibility_receipt_ref=settlement.responsibility_receipt_ref,
                disposition=settlement.disposition,
                reservation=reservation.reservation,
                dispatch=reservation.dispatch,
                view=view,
            )
            assert verified is not None
            assert verified.binding_sha256 == settlement.measurement_verification.binding_sha256
            assert verified.measurement_provenance_sha256 == (
                settlement.measurement_verification.measurement_provenance_sha256
            )
            binding = scheduler._port._kernel._child_runtime_binding
            assert binding is not None
            controller = binding._controller
            intent = controller._result_intent(execution_id, assignment_id)
            assert intent is not None
            before_head = view.head_sequence
            controller.budget_port.close(
                reservation=controller._budget_fact(execution_id, assignment_id),
                report=intent.report,
                child_result_record_id=child_result.child_result_record_id,
                child_result_sha256=canonical_sha256(child_result),
                cleanup=controller._cleanup(execution_id, assignment_id),
                idempotency_key=delegation_module._stable_ref(
                    "b08-budget-close", execution_id, assignment_id,
                ),
            )
            after = graph.composition.budget_governor.read_state(execution_id)
            assert after == budget
            assert graph.composition.lifecycle.read_lifecycle_view(execution_id).head_sequence == before_head
            replay_stable = True
        result_transaction_event_types = None
        if child_result is not None:
            result_transaction = next(
                transaction
                for transaction in graph.composition.task_store.read_transactions(
                    execution_id
                )
                if transaction.sequence == child_result.committed_sequence
            )
            result_transaction_event_types = tuple(
                event.event_type for event in result_transaction.events
            )
        payload = {
            "submit_attempts": submit_attempts,
            "startup_state": startup.startup_state,
            "startup_phases": startup.completed_recovery_phases,
            "startup_blockers": tuple(
                (item.blocker_kind, item.diagnostic)
                for item in startup.startup_blockers
            ),
            "work_disposition": assignment.work_disposition.value,
            "delivery_state": assignment.delivery_state.value,
            "parent_review": assignment.parent_review.value,
            "cancel_requested_by": view.cancel_requested_by,
            "replay_stable": replay_stable,
            "resource_state": assignment.resource_state.value,
            "report_missing": (
                None if child_result is None else child_result.report_missing
            ),
            "outcome_unknown": (
                None if child_result is None else child_result.outcome_unknown
            ),
            "result_terminal_disposition": (
                None
                if child_result is None
                else child_result.terminal_disposition.value
            ),
            "result_responsibility_receipt_refs": (
                None
                if child_result is None
                else child_result.responsibility_receipt_refs
            ),
            "result_measurement_method_ref": (
                None
                if child_result is None
                else child_result.measurement_method_ref
            ),
            "result_transaction_event_types": result_transaction_event_types,
            "budget_terminal_state": reservation.terminal_state.value,
            "budget_settlement_disposition": (
                None
                if reservation.settlement is None
                else reservation.settlement.disposition.value
            ),
            "budget_responsibility_receipt_ref": (
                None
                if reservation.settlement is None
                else reservation.settlement.responsibility_receipt_ref
            ),
            "result_measured_usage": (
                None
                if child_result is None or child_result.measured_usage is None
                else child_result.measured_usage.model_dump(mode="json")
            ),
            "settlement_usage": (
                None
                if reservation.settlement is None
                else reservation.settlement.cumulative_usage.model_dump(mode="json")
            ),
            "settlement_usage_receipt_ref": (
                None
                if reservation.settlement is None
                else reservation.settlement.usage_receipt_ref
            ),
            "settlement_sha256": (
                None
                if reservation.settlement is None
                else reservation.settlement.settlement_sha256
            ),
            "settlement_count": _child_settlement_count(
                graph, reservation.reservation.reservation_id,
            ),
        }
        reporter.stage("state_read")
    except BaseException:
        primary_error = traceback.format_exc()
    finally:
        WorkbenchRuntime._submit_impl = original_submit_impl
        if graph is not None:
            try:
                graph.close()
            except BaseException:
                cleanup_error = traceback.format_exc()
        worker_patch.undo()
        try:
            if primary_error is not None:
                reporter.error(primary_error, cleanup_error=cleanup_error)
            elif cleanup_error is not None:
                reporter.error(cleanup_error)
            else:
                assert payload is not None
                reporter.result("complete", payload)
        finally:
            reporter.close()


def _run_fresh_child_recovery(
    *,
    data_root: Path,
    config_root: Path,
    execution_id: str,
    assignment_id: str,
    budget_policy: BudgetPolicySnapshot,
) -> dict[str, object]:
    context = multiprocessing.get_context("spawn")
    return run_fresh_process(
        context=context,
        target=_fresh_child_recovery_worker,
        args=(
            str(data_root),
            str(config_root),
            execution_id,
            assignment_id,
            budget_policy.model_dump(mode="python"),
        ),
        label="fresh B08 recovery",
        expected_stages=(
            "worker_started",
            "graph_reopened",
            "kernel_issued",
            "startup_complete",
            "state_read",
            "complete",
        ),
    )


def test_shipping_factory_is_dormant_and_kernel_port_exposes_no_raw_b08_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    dormant = build_child_runtime_binding()
    assert not dormant.production_composed
    with pytest.raises(TypeError):
        copy.copy(dormant)
    with pytest.raises(TypeError):
        build_child_runtime_binding(enabled=True)  # type: ignore[call-arg]

    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        assert not any(
            hasattr(environment.app, name)
            for name in (
                "controller",
                "main_spawn_issuer",
                "runtime_port",
                "child_runtime",
                "provider_runtime",
                "spawn_child",
                "reconcile_child",
            )
        )
        assert not hasattr(environment.app, "__dict__")
        assert type(environment.app).__slots__ == ("__weakref__",)
        assert not {
            "spawn_child",
            "reconcile_child",
            "child_scheduler",
            "child_controller",
        }.intersection(dir(environment.app))
        direct_referents = gc.get_referents(environment.app)
        assert not any(
            type(item).__name__
            in {
                "WorkbenchV2ProductionKernel",
                "_KernelB05ChildSchedulerPort",
                "ChildDelegationController",
                "WorkbenchChildRuntimePort",
            }
            for item in direct_referents
        )
    finally:
        environment.close()


def test_zero_slots_is_normal_delegation_disabled_without_saga_or_provider_call(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1, slots=0)
    request = _request(environment, 0)
    try:
        with pytest.raises(ChildDelegationDisabledError):
            environment.scheduler.spawn_child(request)
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        assert not any(event.event_type.startswith("b08.spawn.") for event in events)
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_durable_spawn_intent_recovery_closes_when_next_slot_is_disabled(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_commit = delegation_module.ChildDelegationController._commit
    failed_before_prepared = False

    def fail_after_spawn_intent(controller, **values):
        nonlocal failed_before_prepared
        if values["operation"] == "spawn-prepared" and not failed_before_prepared:
            failed_before_prepared = True
            raise RuntimeError("simulated crash after durable Child spawn intent")
        return original_commit(controller, **values)

    monkeypatch.setattr(
        delegation_module.ChildDelegationController,
        "_commit",
        fail_after_spawn_intent,
    )
    environment = _environment(tmp_path, monkeypatch, count=1)
    request = _request(environment, 0)
    try:
        with pytest.raises(RuntimeError, match="after durable Child spawn intent"):
            environment.scheduler.spawn_child(request)
        authority = environment.scheduler._port._kernel._child_main_authority
        assert authority is not None
        assert authority._inflight_requests == set()
        monkeypatch.setattr(
            delegation_module.ChildDelegationController,
            "_commit",
            original_commit,
        )
        WorkbenchV2SettingsStore(
            environment.graph.control_plane_plan.config_dir
        ).apply_patch(
            {"child_slots_per_main": 0},
            expected_revision=1,
        )
        binding = environment.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        assert binding._controller.recover_spawn_sagas(
            environment.graph.execution_id
        ) == ()

        view = environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        )
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        assert not view.child_assignments
        assert sum(event.event_type == SPAWN_INTENT_EVENT for event in events) == 1
        [aborted] = [
            event for event in events if event.event_type == SPAWN_ABORTED_EVENT
        ]
        assert (
            aborted.payload["reason"]
            == "delegation_disabled_before_slot_acquisition"
        )
        with pytest.raises(ChildSpawnTerminatedError):
            environment.scheduler.spawn_child(request)
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_existing_child_slot_reservation_survives_later_slot_disable(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_commit = delegation_module.ChildDelegationController._commit
    failed_after_prepared = False

    def fail_before_identity_fact(controller, **values):
        nonlocal failed_after_prepared
        if values["operation"] == "identity-reserved" and not failed_after_prepared:
            failed_after_prepared = True
            raise RuntimeError("simulated crash after durable Child slot reservation")
        return original_commit(controller, **values)

    monkeypatch.setattr(
        delegation_module.ChildDelegationController,
        "_commit",
        fail_before_identity_fact,
    )
    environment = _environment(tmp_path, monkeypatch, count=2)
    request = _request(environment, 0)
    try:
        with pytest.raises(RuntimeError, match="after durable Child slot reservation"):
            environment.scheduler.spawn_child(request)
        monkeypatch.setattr(
            delegation_module.ChildDelegationController,
            "_commit",
            original_commit,
        )
        WorkbenchV2SettingsStore(
            environment.graph.control_plane_plan.config_dir
        ).apply_patch(
            {"child_slots_per_main": 0},
            expected_revision=1,
        )

        assignment = environment.scheduler.spawn_child(request)

        assert assignment.work_disposition is ChildWorkDisposition.RUNNING
        assert assignment.resource_state is ChildResourceState.LEASED
        assert assignment.current_session_id is not None
        with pytest.raises(ChildDelegationDisabledError):
            environment.scheduler.spawn_child(_request(environment, 1))
    finally:
        environment.close()


def test_current_b05_allocation_proof_and_authorization_replay_fail_closed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    request = _request(environment, 0)
    forged = request.model_copy(
        update={
            "allocation": request.allocation.model_copy(
                update={"candidate_ref": "foreign-plan-candidate"}
            )
        }
    )
    try:
        with pytest.raises(KernelConflictError):
            environment.scheduler.spawn_child(forged)
        assignment = environment.scheduler.spawn_child(request)
        authority = environment.scheduler._port._kernel._child_main_authority
        assert authority is not None
        assert authority._inflight_requests == set()
        with pytest.raises(KernelConflictError):
            environment.scheduler.spawn_child(request)
        assert assignment.work_disposition is ChildWorkDisposition.RUNNING
        assert environment.harness.entered.wait(timeout=5)
        assert environment.harness.calls == 1
        assert authority._inflight_requests == set()
    finally:
        environment.close()


def test_child_optional_token_observation_does_not_authorize_physical_send(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    runtime_type = child_runtime_module._WorkbenchChildRuntimeBase
    original_prepare = runtime_type._prepare_input_envelope
    original_input = runtime_type._model_input

    def changed_input(**values):
        payload = original_input(**values)
        payload["messages"][1]["content"] += " "
        return payload

    def count_then_change(raw, request):
        envelope = original_prepare(raw, request)
        monkeypatch.setattr(runtime_type, "_model_input", staticmethod(changed_input))
        return envelope

    monkeypatch.setattr(runtime_type, "_prepare_input_envelope", count_then_change)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        raw = environment.scheduler._port._kernel._child_runtime_binding._runtime_port._raw_port
        state = raw._store.read(raw._identity(
            task_execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id, expected_generation=1,
        ))
        assert state.physical_start is not None
        assert state.launch_aborted is None
        assert environment.harness.entered.wait(timeout=5)
        assert environment.harness.calls == 1
        _finish(environment, assignment.assignment_id)
    finally:
        environment.close()


def test_child_chat_clears_provider_format_tools_and_output_defaults(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    """Child CHAT must not inherit model-native protocol or output caps."""

    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        assert environment.harness.entered.wait(timeout=5)
        assert len(environment.harness.requests) == 1
        request = environment.harness.requests[0]
        assert request.parameters == {
            "response_format": None,
            "tools": None,
            "tool_choice": None,
        }

        # ``ModelSpec`` normally rejects these caller-owned keys, but a route
        # loaded from an older configuration can still carry them.  Exercise
        # the merge boundary directly to prove Child clears them uniformly.
        model = ModelSpec.model_construct(
            model_id="child-defaults",
            provider_model="child-defaults",
            operations=set(),
            default_parameters={
                "response_format": {"type": "json_schema"},
                "tools": [{"type": "function", "function": {"name": "x"}}],
                "tool_choice": "required",
                "max_tokens": 4096,
                "max_output_tokens": 4096,
                "num_predict": 4096,
            },
        )
        merged = merged_provider_parameters(model, request)
        assert "response_format" not in merged
        assert "tools" not in merged
        assert "tool_choice" not in merged
        assert "max_tokens" not in merged
        assert "max_output_tokens" not in merged
        assert "num_predict" not in merged
        assert assignment.assignment_id
    finally:
        environment.close()


def _turn_provider_output(payload: object) -> dict[str, object]:
    return {
        "data": {
            "text": json.dumps(payload, separators=(",", ":")),
            "status": "completed",
        },
        "artifacts": [],
    }


def _rolling_note_provider_output(note: str) -> dict[str, object]:
    return {
        "data": {"text": note, "status": "completed"},
        "artifacts": [],
    }


def _install_turn_provider(
    monkeypatch: pytest.MonkeyPatch,
    outputs: list[dict[str, object]],
) -> None:
    def execute(client, request, _model) -> dict[str, object]:
        with client.harness._lock:
            client.harness.calls += 1
            client.harness.requests.append(request)
        client.harness.entered.set()
        result = outputs.pop(0) if outputs else _turn_provider_output(
            {"action": "fail", "error": "test provider exhausted"}
        )
        result.setdefault("usage", client.harness.usage)
        return result

    monkeypatch.setattr(_ProviderClient, "execute", execute)


def test_child_turn_protocol_requires_one_exact_action() -> None:
    with pytest.raises(child_runtime_module.ChildTurnProtocolError):
        child_runtime_module.parse_child_turn("plain result")
    assert child_runtime_module.parse_child_turn(
        {"data": {"text": '{"action":"continue","message":"next"}'}}
    ).action.value == "continue"
    assert child_runtime_module.parse_child_turn(
        '{"action":"tool_call","tool_call":{"tool_ref":"files.read","arguments":{}}}'
    ).tool_call is not None
    with pytest.raises(child_runtime_module.ChildTurnProtocolError):
        child_runtime_module.parse_child_turn(
            '{"action":"tool_call","tool":{"tool_ref":"files.read","arguments":{}}}'
        )
    with pytest.raises(child_runtime_module.ChildTurnProtocolError):
        child_runtime_module.parse_child_turn('{"action":"unknown"}')


def test_child_runtime_continue_then_complete(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    _install_turn_provider(
        monkeypatch,
        [
            _turn_provider_output({"action": "continue", "message": "checking"}),
            _turn_provider_output({"action": "complete", "result": "done"}),
        ],
    )
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        raw = environment.scheduler._port._kernel._child_runtime_binding._runtime_port._raw_port
        completed = _finish(environment, assignment.assignment_id)
        assert completed.child_result_record_id is not None
        assert environment.harness.calls == 2
        identity = raw._identity(
            task_execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
            expected_generation=1,
        )
        assert [item.transcript.action.value for item in raw._store.read(identity).turns] == [
            "continue",
            "complete",
        ]
    finally:
        environment.close()


def test_child_runtime_malformed_response_is_corrected_by_same_child(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    invalid_response = {"action": "complete", "result": 42}
    _install_turn_provider(
        monkeypatch,
        [
            _turn_provider_output(invalid_response),
            _turn_provider_output({"action": "complete", "result": "repaired"}),
        ],
    )
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        _finish(environment, assignment.assignment_id)
        assert environment.harness.calls == 2
        first_input = environment.harness.requests[0].input
        initial_instruction = first_input["messages"][0]["content"]
        expected_shapes = (
            '{"action":"continue","message":"Brief progress and next step."}',
            '{"action":"tool_call","tool_call":{"tool_ref":"exact.authorized.ref","arguments":{}}}',
            '{"action":"complete","result":"Final result as a string."}',
            '{"action":"fail","error":"Why the assignment cannot be completed."}',
        )
        assert all(shape in initial_instruction for shape in expected_shapes)
        assert "result, and error must be non-empty JSON strings" in initial_instruction

        second_input = environment.harness.requests[1].input
        assert any(
            message.get("role") == "assistant"
            and message.get("content")
            == json.dumps(invalid_response, separators=(",", ":"))
            for message in second_input["messages"]
        )
        correction = second_input["messages"][-1]
        assert correction["role"] == "user"
        assert "structurally invalid" in correction["content"]
        assert all(shape in correction["content"] for shape in expected_shapes)
        assert "result, and error must be non-empty JSON strings" in correction["content"]
    finally:
        environment.close()


def test_child_runtime_fail_action_is_terminal_failure(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    _install_turn_provider(
        monkeypatch,
        [_turn_provider_output({"action": "fail", "error": "cannot complete"})],
    )
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        completed = _finish(environment, assignment.assignment_id)
        assert completed.work_disposition is ChildWorkDisposition.FAILED
        assert environment.harness.calls == 1
    finally:
        environment.close()


def test_child_runtime_reconcile_replays_next_turn_without_provider_duplicate(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    _install_turn_provider(
        monkeypatch,
        [
            _turn_provider_output({"action": "continue", "message": "again"}),
            _turn_provider_output({"action": "complete", "result": "done"}),
        ],
    )
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        assert environment.harness.entered.wait(timeout=5)
        first = environment.scheduler.reconcile_child(
            execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
        )
        assert first.child_result_record_id is None
        second = environment.scheduler.reconcile_child(
            execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
        )
        assert second.child_result_record_id is not None
        replay = environment.scheduler.reconcile_child(
            execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
        )
        assert replay.child_result_record_id == second.child_result_record_id
        assert environment.harness.calls == 2
    finally:
        environment.close()


def test_child_runtime_rolls_context_twice_on_the_same_route(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    probe = _environment(
        tmp_path / "probe",
        monkeypatch,
        count=1,
        child_capabilities=(WEB_SEARCH_DESCRIPTOR_REF,),
    )
    try:
        spawn_request = _request(probe, 0)
        raw = probe.scheduler._port._kernel._child_runtime_binding._runtime_port._raw_port
        frozen_input = raw._prepare_input_envelope(spawn_request)
        initial = child_runtime_module._WorkbenchChildRuntimeBase._model_input(
            delegated_objective=spawn_request.allocation.objective,
            completion_contract=spawn_request.allocation.completion_contract,
            input_artifacts=spawn_request.input_artifacts,
            tools=frozen_input.tools,
        )
        initial_tokens = _child_context_estimated_tokens(initial)
    finally:
        probe.close()

    first_raw = "FIRST_RAW_CONTEXT_" + "a" * 1_200
    second_raw = "SECOND_RAW_CONTEXT_" + "b" * 1_200
    first_note = "FIRST_ROLLING_NOTE: objective retained; first checkpoint complete."
    second_note = "SECOND_ROLLING_NOTE: objective retained; both checkpoints complete."
    environment = _environment(
        tmp_path / "run",
        monkeypatch,
        count=1,
        compression_target_tokens=initial_tokens + 220,
        child_capabilities=(WEB_SEARCH_DESCRIPTOR_REF,),
    )
    _install_turn_provider(
        monkeypatch,
        [
            _turn_provider_output({"action": "continue", "message": first_raw}),
            _rolling_note_provider_output(first_note),
            _turn_provider_output({"action": "continue", "message": second_raw}),
            _rolling_note_provider_output(second_note),
            _turn_provider_output({"action": "complete", "result": "done"}),
        ],
    )
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        raw = environment.scheduler._port._kernel._child_runtime_binding._runtime_port._raw_port
        original_record_compaction = raw._record_compaction_fenced
        simulated_crash = {"raised": False}

        def crash_after_completed_compaction(**kwargs):
            if not simulated_crash["raised"]:
                simulated_crash["raised"] = True
                raise RuntimeError("simulated recovery boundary")
            return original_record_compaction(**kwargs)

        monkeypatch.setattr(raw, "_record_compaction_fenced", crash_after_completed_compaction)
        deadline = time.monotonic() + 10
        while True:
            try:
                environment.scheduler.reconcile_child(
                    execution_id=environment.graph.execution_id,
                    assignment_id=assignment.assignment_id,
                )
            except RuntimeError as error:
                assert str(error) == "simulated recovery boundary"
                break
            assert time.monotonic() < deadline
            time.sleep(0.01)
        assert [
            request.step_id for request in environment.harness.requests
            if request.step_id == "compaction-1"
        ] == ["compaction-1"]
        monkeypatch.setattr(raw, "_record_compaction_fenced", original_record_compaction)
        completed = _finish(environment, assignment.assignment_id)
        assert completed.child_result_record_id is not None

        requests = environment.harness.requests
        compactions = [
            request for request in requests
            if request.step_id.startswith("compaction-")
        ]
        assert [request.step_id for request in compactions] == [
            "compaction-1",
            "compaction-2",
        ]
        first_compaction_text = canonical_json_bytes(compactions[0].input).decode("utf-8")
        second_compaction_text = canonical_json_bytes(compactions[1].input).decode("utf-8")
        assert first_raw in first_compaction_text
        assert first_note in second_compaction_text
        assert second_raw in second_compaction_text
        assert all(
            request.channel_id == requests[0].channel_id
            and request.model_id == requests[0].model_id
            and request.definition_fingerprint == requests[0].definition_fingerprint
            for request in compactions
        )

        first_post = next(request for request in requests if request.step_id == "turn-1")
        first_post_text = canonical_json_bytes(first_post.input).decode("utf-8")
        assert first_note in first_post_text
        assert first_raw not in first_post_text
        assert WEB_SEARCH_DESCRIPTOR_REF in first_post_text

        second_post = next(request for request in requests if request.step_id == "turn-2")
        second_post_text = canonical_json_bytes(second_post.input).decode("utf-8")
        assert second_note in second_post_text
        assert first_note not in second_post_text
        assert first_raw not in second_post_text
        assert second_raw not in second_post_text
        assert WEB_SEARCH_DESCRIPTOR_REF in second_post_text

        raw = environment.scheduler._port._kernel._child_runtime_binding._runtime_port._raw_port
        identity = raw._identity(
            task_execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
            expected_generation=1,
        )
        state = raw._store.read(identity)
        assert first_note in canonical_json_bytes(state.compactions[0].next_input).decode()
        assert second_note in canonical_json_bytes(state.compactions[1].next_input).decode()
        assert all(
            "rolling_note" not in item.model_dump(mode="json")
            for item in state.compactions
        )
        assert all(item.next_input is None for item in state.turns)
        assert all(
            len(item.transcript.request_messages) <= 2 for item in state.turns
        )
        for _ in range(3):
            replay = environment.scheduler.reconcile_child(
                execution_id=environment.graph.execution_id,
                assignment_id=assignment.assignment_id,
            )
            assert replay.child_result_record_id == completed.child_result_record_id
        assert [
            request.step_id for request in environment.harness.requests
            if request.step_id.startswith("compaction-")
        ] == ["compaction-1", "compaction-2"]
    finally:
        environment.close()


def _child_context_input_values() -> dict[str, object]:
    return {
        "delegated_objective": "Complete the exact bounded Child work.",
        "completion_contract": AcceptanceContract(
            summary="Return the completed Child result to Main.",
            criteria=tuple(
                f"Preserve semantic criterion {index}: {'x' * 80}"
                for index in range(20)
            ),
        ),
        "input_artifacts": (
            ArtifactRef(
                artifact_ref="assignment-input-1",
                sha256="a" * 64,
                media_type="text/plain",
                size_bytes=23,
            ),
        ),
        "tools": (
            ChildModelToolDescriptor(
                descriptor_ref="tool.document.read",
                name="Read document",
                description="Read one authorized document.",
                input_schema={
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "page": {"type": "integer", "minimum": 1},
                    },
                    "required": ["path"],
                    "additionalProperties": False,
                },
            ),
        ),
    }


def _child_context_estimated_tokens(value: object) -> int:
    return child_runtime_module.estimate_provider_neutral_context_tokens_from_size(
        len(canonical_json_bytes(value))
    )


def test_child_input_uses_one_canonical_semantic_message() -> None:
    values = _child_context_input_values()
    model_input = child_runtime_module._WorkbenchChildRuntimeBase._model_input(**values)
    payload = json.loads(model_input["messages"][1]["content"])
    assert set(payload) == {
        "delegated_objective",
        "completion_contract",
        "input_artifacts",
        "tools",
    }
    assert payload["delegated_objective"] == values["delegated_objective"]
    assert payload["completion_contract"] == {
        "summary": values["completion_contract"].summary,
        "criteria": list(values["completion_contract"].criteria),
        "forbidden_outcomes": [],
        "output_schema_ref": None,
    }
    assert payload["input_artifacts"] == [
        {
            "artifact_ref": "assignment-input-1",
            "media_type": "text/plain",
            "size_bytes": 23,
        }
    ]
    assert payload["tools"] == [
        {
            "descriptor_ref": "tool.document.read",
            "name": "Read document",
            "description": "Read one authorized document.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "page": {"type": "integer", "minimum": 1},
                },
                "required": ["path"],
                "additionalProperties": False,
            },
        }
    ]
    assert "sha256" not in model_input["messages"][1]["content"]
    assert all(
        key not in model_input["messages"][1]["content"]
        for key in ("descriptor_sha256", "security", "budget", "usage")
    )
    changed_digest_values = dict(values)
    changed_digest_values["input_artifacts"] = (
        values["input_artifacts"][0].model_copy(update={"sha256": "b" * 64}),
    )
    assert (
        child_runtime_module._WorkbenchChildRuntimeBase._model_input(
            **changed_digest_values
        )
        == model_input
    )
    assert validate_child_assignment_messages(
        canonical_json_bytes(model_input)
    ) == model_input["messages"]
    assert len(child_assignment_messages_definition_sha256()) == 64


def test_child_physical_send_uses_the_same_canonical_assignment(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        spawn_request = _request(environment, 0)
        assignment = environment.scheduler.spawn_child(spawn_request)
        assert environment.harness.entered.wait(timeout=5)
        [provider_request] = environment.harness.requests
        assert provider_request.input == (
            child_runtime_module._WorkbenchChildRuntimeBase._model_input(
                delegated_objective=spawn_request.allocation.objective,
                completion_contract=spawn_request.allocation.completion_contract,
                input_artifacts=spawn_request.input_artifacts,
                tools=(),
            )
        )
        _finish(environment, assignment.assignment_id)
    finally:
        environment.close()


def test_child_explicit_image_artifact_uses_the_provider_media_path(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        content = b"\x89PNG\r\n\x1a\nchild-image"
        artifact = environment.graph.composition.task_store.put_artifact(
            environment.graph.execution_id,
            content,
            media_type="image/png",
        )
        binding = environment.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        runtime = binding._runtime_port._raw_port
        text_input = runtime._model_input(
            delegated_objective="Inspect the explicitly authorized image.",
            completion_contract=AcceptanceContract(
                summary="Inspect the image.",
                criteria=("Report the checked image result.",),
            ),
            input_artifacts=(artifact,),
            tools=(),
        )

        provider_input, capabilities = runtime._model_input_with_media(
            execution_id=environment.graph.execution_id,
            input_artifacts=(artifact,),
            input_payload=text_input,
        )

        assert capabilities == ("vision_input",)
        content_parts = provider_input["messages"][1]["content"]
        assert content_parts[0]["type"] == "text"
        assert content_parts[1]["type"] == "asset_ref"
        assert provider_input["asset_bindings"][0]["handle"]["kind"] == "image"
        assert provider_input["_resolved_asset_bindings"][0]["kind"] == "image"
    finally:
        environment.close()


def test_child_freezes_only_task_authorized_registered_tool_schema(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(
        tmp_path,
        monkeypatch,
        count=1,
        child_capabilities=(WEB_SEARCH_DESCRIPTOR_REF,),
    )
    try:
        request = _request(environment, 0)
        assignment = environment.scheduler.spawn_child(request)
        assert environment.harness.entered.wait(timeout=5)
        [provider_request] = environment.harness.requests
        payload = json.loads(provider_request.input["messages"][1]["content"])
        [tool] = payload["tools"]
        registered = {
            item.descriptor_ref: item
            for item in environment.graph.composition.tool_registry.management_snapshot.descriptors
        }[WEB_SEARCH_DESCRIPTOR_REF]
        assert tool == {
            "descriptor_ref": registered.descriptor_ref,
            "name": registered.display_name,
            "description": registered.description,
            "input_schema": registered.input_schema,
        }
        assert "capability_subset" not in payload
        assert not set(tool).intersection(
            {"descriptor_sha256", "security", "budget", "usage"}
        )
        _finish(environment, assignment.assignment_id)
    finally:
        environment.close()


def test_child_rejects_unavailable_tool_before_freezing_input(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        request = _request(environment, 0)
        allocation = request.allocation.model_copy(
            update={"capability_subset": (WEB_SEARCH_DESCRIPTOR_REF,)}
        )
        unauthorized = ChildSpawnRequest.model_validate(
            {
                **request.model_dump(mode="python"),
                "allocation": allocation.model_dump(mode="python"),
                "capability_subset": (WEB_SEARCH_DESCRIPTOR_REF,),
            }
        )
        raw = (
            environment.scheduler._port._kernel._child_runtime_binding
            ._runtime_port._raw_port
        )
        with pytest.raises(
            child_runtime_module.ChildRuntimeBindingError,
            match="unavailable Task tool",
        ):
            raw._prepare_input_envelope(unauthorized)
        assert not environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        ).child_assignments
    finally:
        environment.close()


def test_child_assignment_over_width_returns_an_actionable_error() -> None:
    values = _child_context_input_values()
    full = child_runtime_module._WorkbenchChildRuntimeBase._model_input(**values)
    full_tokens = _child_context_estimated_tokens(full)
    without_tools = child_runtime_module._WorkbenchChildRuntimeBase._model_input(
        **{**values, "tools": ()}
    )
    assert full_tokens > _child_context_estimated_tokens(without_tools)

    with pytest.raises(
        child_runtime_module.ChildContextTooLargeError
    ) as captured:
        child_runtime_module._WorkbenchChildRuntimeBase._checked_model_input(
            **values,
            effective_input_limit_tokens=full_tokens - 1,
        )

    error = captured.value
    assert error.code == "llm.workbench.v2.child_context_too_large"
    assert error.estimated_tokens == full_tokens
    assert error.effective_input_limit_tokens == full_tokens - 1
    assert "Revise the delegated objective or acceptance contract" in error.main_action


def test_child_assignment_over_width_fails_before_acquisition(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(
        tmp_path,
        monkeypatch,
        count=1,
        compression_target_tokens=100,
    )
    try:
        with pytest.raises(
            child_runtime_module.ChildContextTooLargeError
        ) as captured:
            environment.scheduler.spawn_child(_request(environment, 0))

        assert captured.value.effective_input_limit_tokens == 100
        assert environment.harness.calls == 0
        view = environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        )
        assert not view.child_assignments
    finally:
        environment.close()


def test_child_runtime_generation_is_independent_of_resumed_main_generation(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1, resume_parent=True)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        kernel = environment.scheduler._port._kernel
        intent = kernel._child_runtime_binding._controller._spawn_intent(
            environment.graph.execution_id, assignment.assignment_id,
        )
        assert intent.authorization.generation == 2
        assert intent.input_envelope.generation == 1
        assert assignment.current_generation == 1
        assert _child_reservation(environment, assignment.assignment_id).reservation.generation == 2
        assert environment.harness.entered.wait(timeout=5)
        assert environment.harness.calls == 1
        _finish(environment, assignment.assignment_id)
    finally:
        environment.close()


def test_issue_then_expiry_before_physical_start_closes_known_not_executed(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_scope = (
        kernel_module.KernelChildProviderExecutionAdapter._physical_start_scope
    )

    @contextmanager
    def expire_before_physical_start(adapter, raw_port, launch, **kwargs):
        intent = adapter._launch_intent(launch)
        adapter._kernel.composition.lease_manager._observe_locked(
            intent.authorization.task_execution_id,
            intent.authorization.lease_deadline_unix_ms,
        )
        with original_scope(adapter, raw_port, launch, **kwargs) as proof:
            yield proof

    monkeypatch.setattr(
        kernel_module.KernelChildProviderExecutionAdapter,
        "_physical_start_scope",
        expire_before_physical_start,
    )
    environment = _environment(tmp_path, monkeypatch, count=1)
    request = _request(environment, 0)
    try:
        assignment = environment.scheduler.spawn_child(request)
        view = environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        )
        result = next(
            item
            for item in view.child_results
            if item.assignment_id == assignment.assignment_id
        )
        budget = environment.graph.composition.budget_governor.read_state(
            environment.graph.execution_id
        ).reservations[0]
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        assert assignment.work_disposition is ChildWorkDisposition.FAILED
        assert assignment.resource_state is ChildResourceState.RELEASED
        assert assignment.current_generation == 0
        assert assignment.current_session_id is None
        assert result.outcome_unknown is False
        assert result.report_missing is False
        assert budget.terminal_state is ReservationTerminalState.SETTLED
        assert budget.settlement is not None
        assert (
            budget.settlement.disposition
            is SettlementDisposition.FAILED_NOT_EXECUTED
        )
        assert sum(
            event.event_type == RUNTIME_LAUNCH_ABORTED_EVENT
            for event in events
        ) == 1
        assert not any(event.event_type == RUNTIME_LAUNCHED_EVENT for event in events)
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_issue_then_main_session_change_before_physical_start_has_no_send(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_scope = (
        kernel_module.KernelChildProviderExecutionAdapter._physical_start_scope
    )

    @contextmanager
    def replace_main_session(adapter, raw_port, launch, **kwargs):
        intent = adapter._launch_intent(launch)
        leases = adapter._kernel.composition.lease_manager
        deadline = intent.authorization.lease_deadline_unix_ms
        leases._observe_locked(intent.authorization.task_execution_id, deadline)
        leases.takeover_expired(
            intent.authorization.task_execution_id,
            lease_owner_ref=intent.authorization.lease_owner_ref,
            command_id="replace-main-session-before-child-physical-start",
            observed_wall_clock_unix_ms=deadline,
        )
        with original_scope(adapter, raw_port, launch, **kwargs) as proof:
            yield proof

    monkeypatch.setattr(
        kernel_module.KernelChildProviderExecutionAdapter,
        "_physical_start_scope",
        replace_main_session,
    )
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        abort = next(
            event
            for event in events
            if event.event_type == RUNTIME_LAUNCH_ABORTED_EVENT
        )
        assert abort.payload["reason"] == "main_session_changed"
        assert assignment.work_disposition is ChildWorkDisposition.FAILED
        assert assignment.resource_state is ChildResourceState.RELEASED
        assert assignment.current_generation == 0
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_physical_start_fence_blocks_lease_renew_until_p_is_durable(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_scope = (
        kernel_module.KernelChildProviderExecutionAdapter._physical_start_scope
    )
    physical_start = PhaseGate("Child P lease-renew fence")
    physical_send = PhaseGate("Child physical send after lease-renew fence")

    @contextmanager
    def hold_after_physical_start(adapter, raw_port, launch, **kwargs):
        with original_scope(adapter, raw_port, launch, **kwargs) as proof:
            yield proof
            physical_start.enter(proof[0])
            physical_start.wait_for_release(timeout=10)
        physical_send.enter()
        physical_send.wait_for_release(timeout=60)

    monkeypatch.setattr(
        kernel_module.KernelChildProviderExecutionAdapter,
        "_physical_start_scope",
        hold_after_physical_start,
    )
    environment = _environment(tmp_path, monkeypatch, count=1)
    physical_start.install_contender_context_observer(
        monkeypatch,
        environment.graph.composition.task_store,
        "_fresh_runtime_fence",
    )
    try:
        with ThreadPoolExecutor(max_workers=2) as pool:
            try:
                spawned = pool.submit(
                    physical_send.run_worker,
                    "physical-start",
                    physical_start.run_worker,
                    "physical-start",
                    environment.scheduler.spawn_child,
                    _request(environment, 0),
                )
                allocation_proof = physical_start.wait_until_entered(timeout=300)
                assert allocation_proof is not None

                def renew_current_lease():
                    return environment.graph.composition.lease_manager.renew(
                        environment.graph.execution_id,
                        expected_ledger_sequence=(
                            allocation_proof.issued_head_sequence
                        ),
                        generation=allocation_proof.generation,
                        lease_id=allocation_proof.main_lease_id,
                        lease_owner_ref=allocation_proof.lease_owner_ref,
                        command_id="renew-while-child-p-fence-held",
                        observed_wall_clock_unix_ms=NOW,
                    )

                renewed = pool.submit(
                    physical_start.run_worker,
                    "contender",
                    renew_current_lease,
                )
                physical_start.assert_contender_waiting(renewed, timeout=5)
                physical_start.release()
                physical_send.wait_until_entered(timeout=30)
                physical_send.release()
                assignment = physical_send.join(spawned, timeout=300)
                try:
                    renewed_fence = physical_start.join(renewed, timeout=300)
                except LeaseConflictError:
                    renewed_fence = None
                if renewed_fence is not None:
                    assert renewed_fence.generation == allocation_proof.generation
            finally:
                physical_start.release()
                physical_send.release()
        assert assignment.current_generation == 1
        assert environment.harness.calls == 1
    finally:
        physical_start.release()
        physical_send.release()
        environment.close()


def test_parent_cancel_closes_published_claim_before_p_without_normal_recovery(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_scope = (
        kernel_module.KernelChildProviderExecutionAdapter._physical_start_scope
    )
    crashed = False

    @contextmanager
    def crash_once_before_physical_start(adapter, raw_port, launch, **kwargs):
        nonlocal crashed
        if not crashed:
            crashed = True
            raise RuntimeError("simulated crash after published claim and before P")
        with original_scope(adapter, raw_port, launch, **kwargs) as proof:
            yield proof

    monkeypatch.setattr(
        kernel_module.KernelChildProviderExecutionAdapter,
        "_physical_start_scope",
        crash_once_before_physical_start,
    )
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        with pytest.raises(RuntimeError, match="before P"):
            environment.scheduler.spawn_child(_request(environment, 0))
        before_cancel = environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        )
        assignment = before_cancel.child_assignments[0]
        assert assignment.work_disposition is ChildWorkDisposition.STARTING
        assert assignment.current_generation == 0
        environment.graph.composition.lifecycle.request_cancel(
            environment.graph.execution_id,
            command_id="cancel-published-child-before-p",
            reason="Parent cancelled before Child physical start.",
            requested_by="test-parent-cancel",
            occurred_at_unix_ms=NOW,
        )
        environment.scheduler.cancel_parent(
            execution_id=environment.graph.execution_id
        )
        environment.scheduler.cancel_parent(
            execution_id=environment.graph.execution_id
        )
        view = environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        )
        closed = view.child_assignments[0]
        budget = environment.graph.composition.budget_governor.read_state(
            environment.graph.execution_id
        ).reservations[0]
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        assert closed.work_disposition is ChildWorkDisposition.CANCELLED
        assert closed.resource_state is ChildResourceState.RELEASED
        assert closed.current_generation == 0
        assert budget.terminal_state is ReservationTerminalState.SETTLED
        assert budget.settlement is not None
        assert (
            budget.settlement.disposition
            is SettlementDisposition.CANCELLED_NOT_EXECUTED
        )
        assert sum(
            event.event_type == RUNTIME_LAUNCH_ABORTED_EVENT
            for event in events
        ) == 1
        assert not any(event.event_type == RUNTIME_LAUNCHED_EVENT for event in events)
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_fresh_startup_replays_published_launch_abort_without_resend(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_scope = (
        kernel_module.KernelChildProviderExecutionAdapter._physical_start_scope
    )
    original_close = (
        delegation_module.ChildDelegationController._close_launch_aborted_locked
    )
    crash_closure = True

    @contextmanager
    def expire_before_physical_start(adapter, raw_port, launch, **kwargs):
        intent = adapter._launch_intent(launch)
        adapter._kernel.composition.lease_manager._observe_locked(
            intent.authorization.task_execution_id,
            intent.authorization.lease_deadline_unix_ms,
        )
        with original_scope(adapter, raw_port, launch, **kwargs) as proof:
            yield proof

    def fail_after_runtime_abort(controller, receipt):
        nonlocal crash_closure
        if crash_closure:
            crash_closure = False
            raise RuntimeError("simulated crash after durable runtime launch abort")
        return original_close(controller, receipt)

    monkeypatch.setattr(
        kernel_module.KernelChildProviderExecutionAdapter,
        "_physical_start_scope",
        expire_before_physical_start,
    )
    monkeypatch.setattr(
        delegation_module.ChildDelegationController,
        "_close_launch_aborted_locked",
        fail_after_runtime_abort,
    )
    first = _environment(tmp_path, monkeypatch, count=1)
    try:
        with pytest.raises(RuntimeError, match="durable runtime launch abort"):
            first.scheduler.spawn_child(_request(first, 0))
        execution_id = first.graph.execution_id
        data_root = first.graph.composition.task_store.data_root
        config_root = first.graph.control_plane_plan.config_dir
        budget_state = first.graph.composition.budget_governor.read_state(execution_id)
        assert budget_state.envelope is not None
        view = first.graph.composition.lifecycle.read_lifecycle_view(execution_id)
        assert view.child_assignments[0].work_disposition is (
            ChildWorkDisposition.STARTING
        )
        assert not view.child_results
        assert first.harness.calls == 0

        first.graph.close()
        first.graph.kernel = None
        recovered = _run_fresh_child_recovery(
            data_root=data_root,
            config_root=config_root,
            execution_id=execution_id,
            assignment_id=view.child_assignments[0].assignment_id,
            budget_policy=budget_state.envelope.policy,
        )
        assert recovered["startup_blockers"] == (), recovered
        assert recovered["submit_attempts"] == 0
        assert recovered["work_disposition"] == ChildWorkDisposition.FAILED.value
        assert recovered["resource_state"] == ChildResourceState.RELEASED.value
        assert recovered["report_missing"] is False
        assert recovered["outcome_unknown"] is False
        assert recovered["budget_terminal_state"] == (
            ReservationTerminalState.SETTLED.value
        )
    finally:
        first.close()


def test_kernel_child_authority_rejects_future_foreign_and_expired_proposals(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=1)
    request = _request(environment, 0)
    view = environment.graph.composition.lifecycle.read_lifecycle_view(
        environment.graph.execution_id
    )
    assert view.current_session is not None
    try:
        with pytest.raises(KernelConflictError):
            environment.scheduler.spawn_child(
                request.model_copy(
                    update={"proposed_at_unix_ms": NOW + 1}
                )
            )
        with pytest.raises(KernelConflictError):
            environment.scheduler.spawn_child(
                request.model_copy(
                    update={
                        "proposed_by": request.proposed_by.model_copy(
                            update={
                                "identity": request.proposed_by.identity.model_copy(
                                    update={
                                        "agent_id": (
                                            "foreign-main@"
                                            + request.proposed_by.identity.durable_hlc_time
                                        ),
                                        "english_name_key": "foreign-main",
                                    }
                                )
                            }
                        )
                    }
                )
            )
        with pytest.raises(LeaseConflictError):
            environment.graph.composition.lease_manager.renew(
                environment.graph.execution_id,
                expected_ledger_sequence=view.head_sequence,
                generation=view.generation,
                lease_id=view.current_session.lease_id,
                lease_owner_ref=view.current_session.lease_owner_ref,
                command_id="observe-child-lease-expiry",
                observed_wall_clock_unix_ms=(
                    view.current_session.lease_deadline_unix_ms
                ),
            )
        with pytest.raises(KernelConflictError):
            environment.scheduler.spawn_child(request)
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        assert not any(event.event_type.startswith("b08.spawn.") for event in events)
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_production_capacity_rejects_before_spawn_intent(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(
        tmp_path,
        monkeypatch,
        count=2,
        block=True,
        slots=1,
    )
    try:
        environment.scheduler.spawn_child(_request(environment, 0))
        waiting_request = _request(environment, 1)
        with pytest.raises(ChildCapacityError):
            environment.scheduler.spawn_child(waiting_request)
        events = environment.graph.composition.lifecycle.read_domain_events(
            environment.graph.execution_id
        ).events
        assert not any(
            event.event_type == SPAWN_INTENT_EVENT
            and event.payload["request"]["assignment_id"]
            == waiting_request.assignment_id
            for event in events
        )
        assert environment.harness.calls == 1
    finally:
        environment.close()


def test_submit_response_loss_has_one_physical_send_and_result_precedes_outbox(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_submit_impl = WorkbenchRuntime._submit_impl
    lost = False

    def submit_then_lose(self, request, *args, **kwargs):
        nonlocal lost
        result = original_submit_impl(self, request, *args, **kwargs)
        if request.job_id.startswith("b08-child-") and not lost:
            lost = True
            raise RuntimeError("lost Child runtime submit response")
        return result

    monkeypatch.setattr(WorkbenchRuntime, "_submit_impl", submit_then_lose)
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        completed = _finish(environment, assignment.assignment_id)
        assert completed.child_result_record_id is not None
        assert lost and environment.harness.calls == 1
        result_transaction = next(
            transaction
            for transaction in environment.graph.composition.task_store.read_transactions(
                environment.graph.execution_id
            )
            if any(
                event.event_type == "child_result.snapshot"
                for event in transaction.events
            )
        )
        event_types = tuple(event.event_type for event in result_transaction.events)
        assert event_types.index("child_result.snapshot") < event_types.index(
            "b08.completion.enqueued"
        )
    finally:
        environment.close()


def test_child_release_failure_retries_before_publishing_released_result(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_release = WorkbenchRuntime._release_session_impl
    release_attempts: list[str] = []

    def fail_first_child_release(self, job_id: str):
        if job_id.startswith("b08-child-"):
            release_attempts.append(job_id)
            if len(release_attempts) == 1:
                raise RuntimeError("injected Child physical release failure")
        return original_release(self, job_id)

    monkeypatch.setattr(
        WorkbenchRuntime,
        "_release_session_impl",
        fail_first_child_release,
    )
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        assert environment.harness.entered.wait(timeout=5)
        with pytest.raises(
            ChildRuntimeEvidenceError,
            match="rejected cleanup lacks an unknown-liability responsibility receipt",
        ):
            environment.scheduler.reconcile_child(
                execution_id=environment.graph.execution_id,
                assignment_id=assignment.assignment_id,
            )

        failed_view = environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        )
        failed_assignment = next(
            item
            for item in failed_view.child_assignments
            if item.assignment_id == assignment.assignment_id
        )
        assert failed_assignment.resource_state is not ChildResourceState.RELEASED
        assert failed_assignment.child_result_record_id is None
        assert not failed_view.child_results

        binding = environment.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        raw_runtime = binding._runtime_port._raw_port
        private_state = raw_runtime._store.read(
            raw_runtime._identity(
                task_execution_id=environment.graph.execution_id,
                assignment_id=assignment.assignment_id,
                expected_generation=assignment.current_generation,
            )
        )
        assert private_state.cleanups[-1].receipt.runtime_absent is False

        completed = _finish(environment, assignment.assignment_id)
        assert completed.resource_state is ChildResourceState.RELEASED
        assert completed.child_result_record_id is not None
        assert environment.harness.calls == 1
        assert len(release_attempts) == 2
        assert release_attempts[0] == release_attempts[1]
        recovered_state = raw_runtime._store.read(
            raw_runtime._identity(
                task_execution_id=environment.graph.execution_id,
                assignment_id=assignment.assignment_id,
                expected_generation=assignment.current_generation,
            )
        )
        assert tuple(
            item.receipt.runtime_absent for item in recovered_state.cleanups
        ) == (False, True)
    finally:
        environment.close()


def test_v4_result_atomic_commit_delivery_and_recovery_without_resend(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = first.scheduler.spawn_child(_request(first, 0))
        binding = first.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        raw_runtime = binding._runtime_port._raw_port
        controller = binding._controller
        original_cleanup = child_runtime_module.WorkbenchChildRuntimePort.cleanup
        cleanup_interrupted = False

        def interrupt_after_result_intent(self, **kwargs):
            nonlocal cleanup_interrupted
            if (
                self is raw_runtime
                and kwargs["assignment_id"] == assignment.assignment_id
                and not cleanup_interrupted
            ):
                cleanup_interrupted = True
                raise RuntimeError("injected crash after durable Child result intent")
            return original_cleanup(self, **kwargs)

        monkeypatch.setattr(
            child_runtime_module.WorkbenchChildRuntimePort,
            "cleanup",
            interrupt_after_result_intent,
        )
        with pytest.raises(
            RuntimeError,
            match="injected crash after durable Child result intent",
        ):
            _finish(first, assignment.assignment_id)

        assert cleanup_interrupted
        intent = controller._result_intent(
            first.graph.execution_id,
            assignment.assignment_id,
        )
        assert intent is not None
        terminal_report = raw_runtime.terminal_report(
            task_execution_id=first.graph.execution_id,
            assignment_id=assignment.assignment_id,
            expected_generation=assignment.current_generation,
        )
        assert terminal_report == intent.report
        assert terminal_report.terminal_disposition is ChildWorkDisposition.COMPLETED
        assert terminal_report.measurement_method_ref == (
            CHILD_FRAMEWORK_USAGE_METHOD_V4
        )
        assert terminal_report.measured_usage is not None
        assert terminal_report.measured_usage.unknown_dimensions() == ()
        assert not (
            set(terminal_report.measured_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        assert not first.graph.composition.lifecycle.read_lifecycle_view(
            first.graph.execution_id
        ).child_results

        execution_id = first.graph.execution_id
        data_root = first.graph.composition.task_store.data_root
        config_root = first.graph.control_plane_plan.config_dir
        budget_state = first.graph.composition.budget_governor.read_state(execution_id)
        assert budget_state.envelope is not None
        assert first.harness.calls == 1
        first.graph.close()
        first.graph.kernel = None

        recovered = _run_fresh_child_recovery(
            data_root=data_root,
            config_root=config_root,
            execution_id=execution_id,
            assignment_id=assignment.assignment_id,
            budget_policy=budget_state.envelope.policy,
        )
        assert recovered["startup_blockers"] == (), recovered
        assert recovered["submit_attempts"] == 0
        assert recovered["work_disposition"] == ChildWorkDisposition.COMPLETED.value
        assert recovered["resource_state"] == ChildResourceState.RELEASED.value
        assert recovered["report_missing"] is False
        assert recovered["outcome_unknown"] is False
        assert recovered["result_terminal_disposition"] == (
            ChildWorkDisposition.COMPLETED.value
        )
        assert recovered["result_responsibility_receipt_refs"] == ()
        assert recovered["result_measurement_method_ref"] == (
            CHILD_FRAMEWORK_USAGE_METHOD_V4
        )
        assert recovered["budget_terminal_state"] == (
            ReservationTerminalState.SETTLED.value
        )
        assert recovered["budget_settlement_disposition"] == (
            SettlementDisposition.SUCCEEDED.value
        )
        assert recovered["budget_responsibility_receipt_ref"] is None
        # Startup retires the old parent and consumes its durable Child result.
        assert recovered["delivery_state"] == ChildDeliveryState.RECONCILED.value
        assert recovered["parent_review"] == "no_longer_needed"
        assert recovered["cancel_requested_by"] == (
            "workbench:v2:startup:restart_aborted"
        )
        result_product_types = (
            "b08.runtime.cleaned",
            "child_assignment.snapshot",
            "child_result.snapshot",
            "b08.completion.enqueued",
            "inbox.upsert",
        )
        assert tuple(
            event_type
            for event_type in recovered["result_transaction_event_types"]
            if event_type in result_product_types
        ) == result_product_types
        assert recovered["replay_stable"] is True
        assert recovered["settlement_count"] == 1
        usage = recovered["settlement_usage"]
        assert not set(usage) & set(PROVIDER_OBSERVATION_DIMENSIONS)
        assert usage["artifact_bytes"]["value"] == terminal_report.artifacts[0].size_bytes
        assert usage["database_write_bytes"]["value"] > (
            recovered["result_measured_usage"]["database_write_bytes"]["value"]
        )
    finally:
        first.close()


def test_physical_start_without_runtime_record_closes_unknown_liability_no_resend(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_submit_impl = WorkbenchRuntime._submit_impl
    submit_attempts = 0

    def lose_before_acceptance(self, request, *args, **kwargs):
        nonlocal submit_attempts
        if request.job_id.startswith("b08-child-"):
            submit_attempts += 1
            raise RuntimeError("runtime acceptance outcome unavailable")
        return original_submit_impl(self, request, *args, **kwargs)

    monkeypatch.setattr(WorkbenchRuntime, "_submit_impl", lose_before_acceptance)
    environment = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        completed = environment.scheduler.reconcile_child(
            execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
        )
        assert completed.work_disposition is ChildWorkDisposition.LOST
        assert completed.resource_state is ChildResourceState.RELEASED
        assert completed.child_name_lease.state is NameLeaseState.RELEASED
        assert completed.delivery_state in {
            ChildDeliveryState.COMMITTED,
            ChildDeliveryState.NOTIFIED,
        }
        result = next(
            item
            for item in environment.graph.composition.lifecycle.read_lifecycle_view(
                environment.graph.execution_id
            ).child_results
            if item.assignment_id == assignment.assignment_id
        )
        assert result.report_missing and result.outcome_unknown
        assert result.responsibility_receipt_refs
        budget = environment.graph.composition.budget_governor.read_state(
            environment.graph.execution_id
        )
        reservation = next(
            item
            for item in budget.reservations
            if item.reservation.assignment_id == assignment.assignment_id
        )
        assert reservation.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY
        assert submit_attempts == 1
        assert environment.harness.calls == 0
    finally:
        environment.close()


def test_fresh_kernel_startup_closes_durable_physical_start_without_resend(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    original_submit_impl = WorkbenchRuntime._submit_impl
    submit_attempts = 0

    def lose_before_acceptance(self, request, *args, **kwargs):
        nonlocal submit_attempts
        if request.job_id.startswith("b08-child-"):
            submit_attempts += 1
            raise RuntimeError("runtime acceptance outcome unavailable")
        return original_submit_impl(self, request, *args, **kwargs)

    monkeypatch.setattr(WorkbenchRuntime, "_submit_impl", lose_before_acceptance)
    first = _environment(tmp_path, monkeypatch, count=1)
    try:
        assignment = first.scheduler.spawn_child(_request(first, 0))
        execution_id = first.graph.execution_id
        data_root = first.graph.composition.task_store.data_root
        config_root = first.graph.control_plane_plan.config_dir
        budget_state = first.graph.composition.budget_governor.read_state(execution_id)
        assert budget_state.envelope is not None
        assert submit_attempts == 1
        assert first.harness.calls == 0

        first.graph.close()
        first.graph.kernel = None
        recovered = _run_fresh_child_recovery(
            data_root=data_root,
            config_root=config_root,
            execution_id=execution_id,
            assignment_id=assignment.assignment_id,
            budget_policy=budget_state.envelope.policy,
        )
        phases = tuple(recovered["startup_phases"])
        assert recovered["startup_blockers"] == (), recovered
        assert phases.index("provider_attempts") < phases.index(
            "b08_sagas_and_outbox"
        )
        assert submit_attempts == 1
        assert recovered["submit_attempts"] == 0
        assert recovered["work_disposition"] == ChildWorkDisposition.LOST.value
        assert recovered["resource_state"] == ChildResourceState.RELEASED.value
        assert recovered["report_missing"] is True
        assert recovered["outcome_unknown"] is True
        assert recovered["budget_terminal_state"] == (
            ReservationTerminalState.UNKNOWN_LIABILITY.value
        )
    finally:
        first.close()


def test_legacy_child_contracts_omit_measurement_fields_and_preserve_sha() -> None:
    records = (
        ChildCompletionReport(
            task_execution_id="task-1",
            assignment_id="assignment-1",
            child_identity=_child_identity(),
            runtime_generation=1,
            runtime_session_id="child-session-1",
            completion_source=ChildCompletionSource.CHILD_RUNTIME,
            source_receipt_ref="child-terminal-1",
            terminal_disposition=ChildWorkDisposition.COMPLETED,
            conclusion_summary="The child completed its delegated work.",
            reported_at_unix_ms=10,
        ),
        ChildRuntimeCleanupReceipt(
            task_execution_id="task-1",
            assignment_id="assignment-1",
            generation=1,
            session_id="child-session-1",
            cleanup_receipt_ref="child-cleanup-1",
            runtime_absent=True,
            outcome_known=True,
            cleaned_at_unix_ms=11,
        ),
        ChildResultRecord(
            schema_version="2.0",
            child_result_record_id="child-result-1",
            assignment_id="assignment-1",
            task_execution_id="task-1",
            parent_main_agent=_main_identity().as_ref(),
            child_identity=_child_identity(),
            child_name_snapshot=_child_name(),
            terminal_disposition=ChildWorkDisposition.COMPLETED,
            report_missing=False,
            conclusion_summary="The child completed its delegated work.",
            budget_consumed=BudgetVector(),
            budget_refunded=BudgetVector(),
            resource_state=ChildResourceState.RELEASED,
            committed_sequence=4,
            committed_at_unix_ms=12,
            committed_by_controller=True,
        ),
    )
    for record in records:
        payload = record.model_dump(mode="json")
        assert "measured_usage" not in payload
        assert "measurement_method_ref" not in payload
        restored = type(record).model_validate_json(canonical_json_bytes(payload))
        assert restored.model_dump(mode="json") == payload
        assert canonical_sha256(restored) == canonical_sha256(payload)
        assert canonical_sha256(record) == canonical_sha256(payload)


def _child_terminal_records(
    measured_usage: MeasuredBudgetVector,
    measurement_method_ref: str,
):
    budget = BudgetVector(**measured_usage.known_values())
    report = ChildCompletionReport(
        task_execution_id="task-1",
        assignment_id="assignment-1",
        child_identity=_child_identity(),
        runtime_generation=1,
        runtime_session_id="child-session-1",
        completion_source=ChildCompletionSource.CHILD_RUNTIME,
        source_receipt_ref="child-terminal-1",
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        conclusion_summary="The child completed its delegated work.",
        budget_consumed=budget,
        measured_usage=measured_usage,
        measurement_method_ref=measurement_method_ref,
        reported_at_unix_ms=10,
    )
    cleanup = ChildRuntimeCleanupReceipt(
        task_execution_id="task-1",
        assignment_id="assignment-1",
        generation=1,
        session_id="child-session-1",
        cleanup_receipt_ref="child-cleanup-1",
        runtime_absent=True,
        outcome_known=True,
        cleaned_at_unix_ms=11,
        measured_usage=measured_usage,
        measurement_method_ref=measurement_method_ref,
    )
    result = ChildResultRecord(
        schema_version="2.0",
        child_result_record_id="child-result-1",
        assignment_id="assignment-1",
        task_execution_id="task-1",
        parent_main_agent=_main_identity().as_ref(),
        child_identity=_child_identity(),
        child_name_snapshot=_child_name(),
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="The child completed its delegated work.",
        budget_consumed=budget,
        budget_refunded=BudgetVector(),
        measured_usage=measured_usage,
        measurement_method_ref=measurement_method_ref,
        resource_state=ChildResourceState.RELEASED,
        committed_sequence=4,
        committed_at_unix_ms=12,
        committed_by_controller=True,
    )
    return report, cleanup, result


def _framework_measurement_values() -> dict[str, int]:
    return {
        dimension: (3 if dimension == "database_write_bytes" else 0)
        for dimension in FRAMEWORK_BUDGET_DIMENSIONS
    }


def test_v4_child_terminal_contracts_accept_only_framework_owned_usage() -> None:
    framework_values = _framework_measurement_values()
    valid = MeasuredBudgetVector.from_framework_usage(**framework_values)
    records = _child_terminal_records(valid, CHILD_FRAMEWORK_USAGE_METHOD_V4)
    assert valid.unknown_dimensions() == ()
    assert not set(valid.model_fields_set) & set(PROVIDER_OBSERVATION_DIMENSIONS)
    assert not set(valid.model_dump(mode="json")) & set(PROVIDER_OBSERVATION_DIMENSIONS)
    assert all(
        record.measurement_method_ref == CHILD_FRAMEWORK_USAGE_METHOD_V4
        for record in records
    )
    for record in records:
        payload = record.model_dump(mode="json")
        for budget_field in ("budget_consumed", "budget_refunded"):
            if budget_field in payload:
                assert not set(payload[budget_field]) & set(
                    PROVIDER_OBSERVATION_DIMENSIONS
                )

    invalid_measurements = (
        MeasuredBudgetVector.known_zero(input_tokens=1, total_tokens=1),
        MeasuredBudgetVector.from_known(**framework_values),
        MeasuredBudgetVector.from_provider_observation(
            physically_started=True,
            **{
                dimension: value
                for dimension, value in framework_values.items()
                if dimension != "database_write_bytes"
            },
        ),
    )
    for record in records:
        for invalid in invalid_measurements:
            payload = record.model_dump(mode="python")
            payload["measured_usage"] = invalid
            if "budget_consumed" in payload:
                payload["budget_consumed"] = BudgetVector(**invalid.known_values())
            with pytest.raises(ValidationError, match="framework-owned Child usage"):
                type(record).model_validate(payload)

    report_payload = records[0].model_dump(mode="python")
    report_payload["budget_consumed"]["input_tokens"] = 1
    with pytest.raises(ValidationError, match="only for legacy V3"):
        ChildCompletionReport.model_validate(report_payload)


def _legacy_v3_child_terminal_records():
    usage = MeasuredBudgetVector.known_zero(
        input_tokens=5,
        output_tokens=2,
        context_resident_tokens=5,
        total_tokens=7,
        model_cost_microunits=11,
        wall_time_ms=13,
        active_time_ms=12,
        child_lease_ms=13,
        artifact_bytes=17,
        step_working_set_bytes=19,
        database_write_bytes=23,
    )
    return _child_terminal_records(usage, CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3)


def test_v3_child_terminal_wire_and_digest_remain_read_only_compatible() -> None:
    expected_sha256 = (
        "9e38e51dbb7b624c8c62f7a9a43000bdfb01534b3dc03c34b30c41071d0e26c0",
        "75174d4d7c3e27b05069cd6d88940211fb638b30f31b7fa75f7ec2c35b6ba029",
        "91182a30d1362924c02e1fbb732b18a290cc08631ddc48516f73c03a65882468",
    )
    for record, expected in zip(
        _legacy_v3_child_terminal_records(),
        expected_sha256,
        strict=True,
    ):
        original_json = canonical_json_bytes(record)
        original_payload = json.loads(original_json)
        if "budget_consumed" in original_payload:
            assert {
                dimension: original_payload["budget_consumed"][dimension]
                for dimension in PROVIDER_OBSERVATION_DIMENSIONS
            } == {
                "input_tokens": 5,
                "output_tokens": 2,
                "context_resident_tokens": 5,
                "total_tokens": 7,
                "model_cost_microunits": 11,
            }
            assert all(
                original_payload["budget_refunded"][dimension] == 0
                for dimension in PROVIDER_OBSERVATION_DIMENSIONS
            )
        restored = type(record).model_validate_json(original_json)
        assert restored.measurement_method_ref == CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3
        assert canonical_json_bytes(restored) == original_json
        assert canonical_sha256(restored) == expected


def test_child_failure_ignores_provider_telemetry_for_framework_accounting(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    partial_usage = {
        "input_tokens": 5,
        "output_tokens": 2,
        "total_tokens": 7,
        "provider_calls": 1,
    }
    failure = ProviderExecutionError(
        "llm.test.partial_failure",
        "provider failed after producing partial usage",
        usage=partial_usage,
    )
    environment = _environment(tmp_path, monkeypatch, count=1, failure=failure)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        completed = _finish(environment, assignment.assignment_id)
        assert completed.work_disposition is ChildWorkDisposition.FAILED
        report, cleanup, result = _child_runtime_records(environment, completed)

        assert report.terminal_disposition is ChildWorkDisposition.FAILED
        assert report.report_missing is False
        assert report.outcome_unknown is False
        assert report.measurement_method_ref == CHILD_FRAMEWORK_USAGE_METHOD_V4
        assert report.measured_usage is not None
        assert not report.measured_usage.unknown_dimensions()
        assert not (
            set(report.measured_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        for dimension in (
            "wall_time_ms",
            "active_time_ms",
            "artifact_bytes",
            "step_working_set_bytes",
            "database_write_bytes",
        ):
            assert getattr(report.measured_usage, dimension).value is not None

        assert cleanup.measured_usage is not None
        assert cleanup.measured_usage == result.measured_usage
        assert result.measured_usage is not None
        assert result.measured_usage.database_write_bytes.value is not None
        assert result.budget_consumed.database_write_bytes > 0
        assert result.outcome_unknown is False

        reservation = _child_reservation(environment, assignment.assignment_id)
        assert reservation.terminal_state is ReservationTerminalState.SETTLED
        assert reservation.settlement is not None
        assert reservation.settlement.disposition is SettlementDisposition.FAILED
        assert reservation.settlement.cumulative_usage.unknown_dimensions() == ()
        assert not (
            set(reservation.settlement.cumulative_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        assert reservation.settlement.cumulative_usage.database_write_bytes.value > (
            result.measured_usage.database_write_bytes.value
        )
        snapshot = _child_settlement_snapshot(environment, assignment.assignment_id)
        assert snapshot[3] == 1

        binding = environment.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        raw_runtime = binding._runtime_port._raw_port
        state = raw_runtime._store.read(raw_runtime._identity(
            task_execution_id=environment.graph.execution_id,
            assignment_id=assignment.assignment_id,
            expected_generation=assignment.current_generation,
        ))
        measured = raw_runtime._runtime_measurement(
            state=state,
            measured_at_unix_ms=cleanup.cleaned_at_unix_ms + 123,
            artifacts=report.artifacts,
        )
        assert not (
            set(measured.model_fields_set) & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        assert measured.artifact_bytes.value == report.artifacts[0].size_bytes
        assert measured.database_write_bytes.value > 0
        assert measured.step_working_set_bytes.value > 0
        assert measured.wall_time_ms == cleanup.measured_usage.wall_time_ms
        assert measured.active_time_ms == cleanup.measured_usage.active_time_ms
        assert (
            measured.child_lease_ms.value
            == cleanup.measured_usage.child_lease_ms.value + 123
        )
        assert _child_settlement_snapshot(environment, assignment.assignment_id) == snapshot
    finally:
        environment.close()


def test_child_context_length_failure_is_actionable_and_fully_released(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    provider_usage = {
        "input_tokens": 999_001,
        "output_tokens": 999_002,
        "total_tokens": 1_998_003,
        "provider_calls": 999_004,
    }
    failure = ProviderExecutionError(
        "llm.provider_context_length_unsupported",
        "private provider diagnostic that must not be projected",
        usage=provider_usage,
    )
    environment = _environment(tmp_path, monkeypatch, count=1, failure=failure)
    try:
        assignment = environment.scheduler.spawn_child(_request(environment, 0))
        completed = _finish(environment, assignment.assignment_id)
        report, cleanup, result = _child_runtime_records(environment, completed)

        assert completed.work_disposition is ChildWorkDisposition.FAILED
        assert completed.resource_state is ChildResourceState.RELEASED
        assert report.terminal_disposition is ChildWorkDisposition.FAILED
        assert report.conclusion_summary.startswith(
            "llm.provider_context_length_unsupported:"
        )
        assert "Lower the Workbench context width" in report.conclusion_summary
        assert "choose a model that supports it" in report.conclusion_summary
        assert "private provider diagnostic" not in report.conclusion_summary
        assert result.conclusion_summary == report.conclusion_summary
        assert report.measured_usage is not None
        assert not (
            set(report.measured_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        assert result.measured_usage is not None
        assert not (
            set(result.measured_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        assert cleanup.measured_usage is not None

        binding = environment.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        raw_runtime = binding._runtime_port._raw_port
        assert raw_runtime._runtime._jobs == {}
        assert environment.harness.calls == 1
    finally:
        environment.close()


def _direct_child_tool_intent(
    *,
    child_identity=None,
    assignment_id: str = "assignment-child-tools",
    tool_ref: str = "tool:test",
    capability_subset: tuple[str, ...] = ("tool:test",),
) -> ChildToolIntent:
    return ChildToolIntent(
        task_execution_id="task-child-tools",
        assignment_id=assignment_id,
        runtime_generation=1,
        task_generation=7,
        turn_index=0,
        child_identity=_child_identity() if child_identity is None else child_identity,
        step_id="child-tool-step-contract",
        attempt_ref="child-tool-attempt-contract",
        call=ChildToolCall(tool_ref=tool_ref, arguments={}),
        capability_subset=capability_subset,
        requested_at_unix_ms=100,
    )


def test_child_tool_intent_accepts_canonical_identity_and_rejects_kind_or_scope() -> None:
    intent = _direct_child_tool_intent()
    assert intent.child_identity == _child_identity()
    assert intent.assignment_id == "assignment-child-tools"

    with pytest.raises(ValueError, match="exceeds its assignment authority"):
        _direct_child_tool_intent(child_identity=_main_identity())
    with pytest.raises(ValueError, match="exceeds its assignment authority"):
        _direct_child_tool_intent(
            tool_ref="tool:outside",
            capability_subset=("tool:test",),
        )
    with pytest.raises(ValueError, match="exceeds its assignment authority"):
        _direct_child_tool_intent(
            capability_subset=("tool:z", "tool:a", "tool:test"),
        )


def test_child_tool_intent_keeps_b08_assignment_and_child_binding() -> None:
    identity = child_runtime_module._ChildRuntimeIdentity.create(
        execution_id="task-child-tools",
        assignment_id="assignment-child-tools",
        generation=1,
    )
    with pytest.raises(ValueError, match="belongs to another runtime"):
        child_runtime_module._create_fact(
            child_runtime_module._ChildRuntimeToolIntentFact,
            {
                "identity": identity,
                "intent": _direct_child_tool_intent(
                    assignment_id="assignment-other",
                ),
            },
        )

    expected_child = _child_identity()
    foreign_child = expected_child.model_copy(
        update={
            "agent_id": "vega@20260824T071530123457Z-000000",
            "english_name_key": "vega",
        }
    )
    fact = child_runtime_module._create_fact(
        child_runtime_module._ChildRuntimeToolIntentFact,
        {
            "identity": identity,
            "intent": _direct_child_tool_intent(child_identity=foreign_child),
        },
    )
    state = child_runtime_module._ChildRuntimeState(
        identity=identity,
        claimed=SimpleNamespace(
            launch_request=SimpleNamespace(
                context=SimpleNamespace(
                    child_identity=expected_child,
                    capability_subset=("tool:test",),
                    input_artifacts=(),
                )
            )
        ),
    )
    with pytest.raises(
        child_runtime_module.ChildRuntimeCorruptionError,
        match="duplicated or outside an active turn",
    ):
        child_runtime_module._ChildRuntimeStore._advance(
            state,
            child_runtime_module._TOOL_INTENT_RECORDED_EVENT,
            fact,
        )


def test_child_tool_intent_keeps_b04_current_assignment_binding() -> None:
    expected_child = _child_identity()
    foreign_child = expected_child.model_copy(
        update={
            "agent_id": "vega@20260824T071530123457Z-000000",
            "english_name_key": "vega",
        }
    )
    intent = _direct_child_tool_intent(child_identity=foreign_child)
    assignment = SimpleNamespace(
        assignment_id=intent.assignment_id,
        child_identity=expected_child,
        current_generation=1,
    )
    descriptor = SimpleNamespace(
        required_capability_refs=(),
        security=SimpleNamespace(permission_refs=()),
    )
    registry = SimpleNamespace(
        management_snapshot=SimpleNamespace(
            descriptor=lambda _ref: descriptor,
        )
    )
    composition = SimpleNamespace(
        lifecycle=SimpleNamespace(
            read_lifecycle_view=lambda _execution_id: SimpleNamespace(
                generation=7,
                child_assignments=(assignment,),
            )
        ),
        resolve_execution_materialization=lambda _execution_id: SimpleNamespace(
            route=SimpleNamespace(
                capability=SimpleNamespace(allowed_tool_refs=("tool:test",))
            )
        ),
        tool_registry=registry,
    )
    port = tool_runtime_module.KernelChildToolExecutionPort(
        kernel=SimpleNamespace(composition=composition),
        child_intent_reader=SimpleNamespace(
            child_tool_intent_for_task=lambda _execution_id, _attempt_ref: intent
        ),
    )
    with pytest.raises(
        tool_runtime_module.B05CorruptionError,
        match="lost its assignment authority",
    ):
        port._authority(intent)


class _ChildToolIntentStore:
    def __init__(self, *, fail_first_result: bool = False) -> None:
        self.state = child_runtime_module._ChildRuntimeState(
            identity=child_runtime_module._ChildRuntimeIdentity.create(
                execution_id="task-child-tools",
                assignment_id="assignment-child-tools",
                generation=1,
            )
        )
        self.fail_first_result = fail_first_result

    def append_fenced(self, _identity, *, event_type, fact, **_kwargs):
        if event_type == child_runtime_module._TOOL_INTENT_RECORDED_EVENT:
            self.state = replace(
                self.state,
                tool_intents=(*self.state.tool_intents, fact),
            )
        elif event_type == child_runtime_module._TOOL_RESULT_RECORDED_EVENT:
            if self.fail_first_result:
                self.fail_first_result = False
                raise child_runtime_module.ChildRuntimeConflictError("simulated crash")
            self.state = replace(
                self.state,
                tool_results=(*self.state.tool_results, fact),
            )
        return self.state


class _ChildB09Executor:
    def __init__(self) -> None:
        self.calls = []
        self.physical_calls = 0
        self.results = {}

    def execute(self, *, intent):
        self.calls.append(intent)
        if intent.attempt_ref not in self.results:
            self.physical_calls += 1
            self.results[intent.attempt_ref] = {"ok": True, "value": "done"}
        return self.results[intent.attempt_ref]


def _child_tool_launch(capabilities: tuple[str, ...]) -> ChildRuntimeLaunchRequest:
    return ChildRuntimeLaunchRequest(
        context=ChildRuntimeContext(
            task_execution_id="task-child-tools",
            assignment_id="assignment-child-tools",
            parent_main_agent=_main_identity().as_ref(),
            child_identity=_child_identity(),
            delegated_objective="Use the disclosed tool and finish.",
            completion_contract=AcceptanceContract(
                summary="Return the tool result.",
                criteria=("The result is returned.",),
            ),
            capability_subset=capabilities,
            model_option_ref="model:test",
            budget_reservation_id="child-budget-tools",
        ),
        generation=1,
        launch_idempotency_key="launch-child-tools",
        requested_at_unix_ms=100,
    )


def _child_tool_port(store, executor, *, task_store):
    port = object.__new__(child_runtime_module.WorkbenchChildRuntimePort)
    port.task_store = task_store
    port._store = store
    port._tool_executor = executor
    port._lifecycle = type(
        "Lifecycle",
        (),
        {"read_lifecycle_view": lambda _self, _execution_id: type(
            "View", (), {"generation": 7}
        )()},
    )()
    port._time = type(
        "Time", (), {"read_current_time_unix_ms": lambda _self, _execution_id: 200}
    )()
    return port


def test_child_tool_unauthorized_call_creates_no_intent_or_attempt(tmp_path) -> None:
    from core.yichen_llm_workbench.v2.store import TaskExecutionStore

    store = _ChildToolIntentStore()
    executor = _ChildB09Executor()
    port = _child_tool_port(store, executor, task_store=TaskExecutionStore(tmp_path))
    launch = _child_tool_launch(())
    identity = port._identity(
        task_execution_id=launch.context.task_execution_id,
        assignment_id=launch.context.assignment_id,
        expected_generation=1,
    )

    state, result = port._execute_child_tool(
        launch=launch,
        identity=identity,
        state=store.state,
        turn_index=0,
        call=ChildToolCall(tool_ref="tool:test", arguments={}),
    )

    assert result["error_code"] == "child_tool_not_authorized"
    assert state.tool_intents == ()
    assert executor.calls == []


def test_child_tool_recovery_reuses_attempt_and_same_arguments_next_turn_do_not(tmp_path) -> None:
    from core.yichen_llm_workbench.v2.store import TaskExecutionStore

    store = _ChildToolIntentStore(fail_first_result=True)
    executor = _ChildB09Executor()
    port = _child_tool_port(store, executor, task_store=TaskExecutionStore(tmp_path))
    launch = _child_tool_launch(("tool:test",))
    identity = port._identity(
        task_execution_id=launch.context.task_execution_id,
        assignment_id=launch.context.assignment_id,
        expected_generation=1,
    )
    call = ChildToolCall(tool_ref="tool:test", arguments={"same": True})

    with pytest.raises(child_runtime_module.ChildRuntimeConflictError):
        port._execute_child_tool(
            launch=launch, identity=identity, state=store.state,
            turn_index=0, call=call,
        )
    recovered, first = port._execute_child_tool(
        launch=launch, identity=identity, state=store.state,
        turn_index=0, call=call,
    )
    completed, second = port._execute_child_tool(
        launch=launch, identity=identity, state=recovered,
        turn_index=1, call=call,
    )

    assert first == second == {"ok": True, "value": "done"}
    assert executor.physical_calls == 2
    assert len(completed.tool_intents) == 2
    assert completed.tool_intents[0].intent.attempt_ref != completed.tool_intents[1].intent.attempt_ref
    assert executor.calls[0].attempt_ref == executor.calls[1].attempt_ref


def test_known_owned_cancel_keeps_framework_usage_only(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = _environment(tmp_path, monkeypatch, count=2, block=True)
    try:
        running = environment.scheduler.spawn_child(_request(environment, 0))
        assert environment.harness.entered.wait(timeout=5)
        queued = environment.scheduler.spawn_child(_request(environment, 1))
        assert queued.current_generation == 1
        assert queued.current_session_id is not None

        binding = environment.scheduler._port._kernel._child_runtime_binding
        assert binding is not None
        cancellation = binding._runtime_port.cancel(
            task_execution_id=environment.graph.execution_id,
            assignment_id=queued.assignment_id,
            expected_generation=queued.current_generation,
            session_id=queued.current_session_id,
        )
        assert cancellation.outcome_known is True
        assert cancellation.responsibility_receipt_ref is None

        environment.harness.release.set()
        for _ in range(50):
            observed = binding._runtime_port.observe(
                task_execution_id=environment.graph.execution_id,
                assignment_id=running.assignment_id,
                expected_generation=running.current_generation,
            )
            if observed.state is ChildRuntimeObservationState.TERMINAL:
                break
            time.sleep(0.02)
        assert observed.state is ChildRuntimeObservationState.TERMINAL
        assert not environment.graph.composition.lifecycle.read_lifecycle_view(
            environment.graph.execution_id
        ).child_results
        environment.graph.composition.lifecycle.request_cancel(
            environment.graph.execution_id,
            command_id="cancel-known-owned-child",
            reason="Parent cancelled the queued Child after owned cancellation.",
            requested_by="test-parent-cancel",
            occurred_at_unix_ms=NOW,
        )
        environment.scheduler.cancel_parent(
            execution_id=environment.graph.execution_id
        )

        finished_running = _child_result(environment, running.assignment_id)
        assert finished_running.terminal_disposition is ChildWorkDisposition.COMPLETED
        assert finished_running.measured_usage is not None
        assert not (
            set(finished_running.measured_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )

        completed = _child_result(environment, queued.assignment_id)
        assert completed.terminal_disposition is ChildWorkDisposition.CANCELLED
        assert completed.report_missing is False
        assert completed.outcome_unknown is False
        assert completed.resource_state is ChildResourceState.RELEASED
        assert completed.measured_usage is not None
        assert completed.measured_usage.unknown_dimensions() == ()
        assert not (
            set(completed.measured_usage.model_fields_set)
            & set(PROVIDER_OBSERVATION_DIMENSIONS)
        )
        assert completed.measured_usage.artifact_bytes.value is not None
        assert completed.measured_usage.step_working_set_bytes.value is not None
        assert completed.measured_usage.database_write_bytes.value is not None
        assert completed.measured_usage.database_write_bytes.value > 0
        assert completed.responsibility_receipt_refs == ()

        raw_runtime = binding._runtime_port._raw_port
        state = raw_runtime._store.read(raw_runtime._identity(
            task_execution_id=environment.graph.execution_id,
            assignment_id=queued.assignment_id,
            expected_generation=queued.current_generation,
        ))
        assert state.terminal is None
        cleanup = state.cleanups[-1].receipt
        assert cleanup.outcome_known is True
        assert cleanup.measured_usage == completed.measured_usage
        assert cleanup.measured_usage is not None
        assert cleanup.measured_usage.unknown_dimensions() == ()
        reservation = _child_reservation(environment, queued.assignment_id)
        assert reservation.terminal_state is ReservationTerminalState.SETTLED
        assert reservation.settlement.disposition is SettlementDisposition.CANCELLED
        assert reservation.settlement.responsibility_receipt_ref is None
        assert reservation.settlement.cumulative_usage.database_write_bytes.value > 0
        assert environment.harness.calls == 1
    finally:
        environment.close()
