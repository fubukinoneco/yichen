from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace

import pytest

import core.yichen_llm_workbench.v2.finalization as finalization_module

from core.yichen_llm_workbench.v2.contracts import (
    AgentSessionState,
    ArtifactRef,
    BudgetSummary,
    BudgetVector,
    ChildAssignment,
    ChildDeliveryState,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    CleanupTarget,
    CleanupTargetKind,
    FinalLedgerRecord,
    FinalMainAgentSnapshot,
    NameLeaseState,
    ParentReviewDisposition,
    TaskLifecycleState,
    TerminalDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.finalization import (
    FinalizationController,
    FinalizationFactsError,
)
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.lifecycle import (
    BarrierDomainEvidence,
    LifecycleController,
)
from core.yichen_llm_workbench.v2.store.final_records import (
    FinalLedgerCandidate,
    FinalLedgerStore,
)
from core.yichen_llm_workbench.v2.steps import (
    CursorKind,
    StepCursorEventData,
    StepExecutionCursor,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _origin,
    _request,
)
from tests.yichen_llm_workbench.v2.test_contracts import (
    _acceptance as _contract_acceptance,
    _child_identity as _contract_child_identity,
    _child_lease as _contract_child_lease,
    _main_identity as _contract_main_identity,
)


def test_provider_failure_artifact_uses_only_exact_terminal_resolver(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    artifact = ArtifactRef(
        artifact_ref="artifact:" + "a" * 64,
        sha256="a" * 64,
        size_bytes=173,
        media_type="application/vnd.yichen.provider-result+json",
    )
    cursor = StepExecutionCursor(
        step_id="step-provider-failure",
        cursor_revision=2,
        kind=CursorKind.PROVIDER_COMPLETED,
        attempt_id="attempt-provider-failure",
        request_sha256="b" * 64,
        frozen_step_sha256="c" * 64,
        receipt_ref="provider-receipt-failure",
        result_sha256=artifact.sha256,
        effect_start_receipt_sha256="d" * 64,
        effect_start_sink_claim_ref="provider-sink-failure",
        outcome_known=True,
    )
    prepared = SimpleNamespace(
        step=SimpleNamespace(step_id=cursor.step_id),
    )
    state = SimpleNamespace(
        decoded_events=(
            SimpleNamespace(body=StepCursorEventData(cursor=cursor)),
        ),
    )
    b05 = SimpleNamespace(
        controller_closure=SimpleNamespace(reason_code="provider.failed"),
        state=state,
    )
    monkeypatch.setattr(
        finalization_module,
        "open_prepared_steps",
        lambda _state: (prepared,),
    )

    controller = object.__new__(FinalizationController)
    controller.provider_failure_resolver = None
    assert controller._provider_failure_artifact(b05) == (None, None)

    class Resolver:
        def read_terminal_receipt(self, **kwargs):
            assert kwargs == {
                "prepared": prepared,
                "cursor": cursor,
                "allow_cancelled_intent": True,
            }
            return SimpleNamespace(
                outcome_kind=SimpleNamespace(value="failed"),
                failure=SimpleNamespace(failure_code="provider_protocol_failed"),
                result_artifact=artifact,
                receipt_ref=cursor.receipt_ref,
            )

    controller.provider_failure_resolver = Resolver()
    assert controller._provider_failure_artifact(b05) == (
        artifact,
        cursor.receipt_ref,
    )

    controller.provider_failure_resolver = SimpleNamespace(
        read_terminal_receipt=lambda **_kwargs: SimpleNamespace(
            outcome_kind=SimpleNamespace(value="failed"),
            failure=SimpleNamespace(failure_code="provider_protocol_failed"),
            result_artifact=artifact.model_copy(update={"sha256": "e" * 64}),
            receipt_ref=cursor.receipt_ref,
        )
    )
    with pytest.raises(FinalizationFactsError, match="foreign terminal result"):
        controller._provider_failure_artifact(b05)


NOW = 1_777_000_000_000


class _Fault:
    def __init__(self, stage: str | None = None) -> None:
        self.stage = stage

    def __call__(self, stage: str, _path: Path) -> None:
        if stage == self.stage:
            raise OSError(stage)


def _domain_evidence(
    domain: str,
    execution_id: str,
    generation: int,
) -> BarrierDomainEvidence:
    values = {
        "schema_version": "2.0",
        "domain": domain,
        "task_execution_id": execution_id,
        "generation": generation,
        "source_authority": f"test.{domain}.authority",
        "source_sequence": 0,
        "source_head_sha256": canonical_sha256(
            [domain, execution_id, generation]
        ),
        "closed": True,
        "open_obligation_refs": [],
        "observed_at_unix_ms": NOW + 10,
    }
    return BarrierDomainEvidence(
        **{**values, "open_obligation_refs": ()},
        evidence_sha256=canonical_sha256(values),
    )


def _domain_verifier(domain: str):
    def verify(evidence: BarrierDomainEvidence, view) -> bool:
        return evidence == _domain_evidence(
            domain,
            view.execution_id,
            view.generation,
        )

    return verify


def _active_finalization_stack(root: Path):
    admission, task_store, allocator, scheduler = _controller(root)
    response = admission.submit(
        _request(key=f"finalization-{root.name}"),
        origin=_origin(caller_ref=f"finalization-{root.name}"),
    )
    assert response.execution_id is not None
    execution_id = response.execution_id
    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={
            "test.finalization.setup": lambda proposal, view: (
                proposal.authority_ref == "test.finalization.setup"
                and view.execution_id == execution_id
            ),
        },
        barrier_evidence_verifiers={
            "child": _domain_verifier("child"),
            "tool": _domain_verifier("tool"),
        },
        queue_notifier=scheduler,
    )
    leases = MainSessionLeaseManager(
        task_store,
        lifecycle_controller=lifecycle,
        wall_clock=lambda: NOW,
    )
    _complete_store_startup_handoff(task_store)
    fence = scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=NOW,
    )
    assert fence is not None
    return (
        execution_id,
        task_store,
        allocator,
        scheduler,
        lifecycle,
        leases,
        fence,
    )


def _finalizing_stack(root: Path, *, fault: _Fault | None = None):
    (
        execution_id,
        task_store,
        allocator,
        _scheduler,
        lifecycle,
        _leases,
        _fence,
    ) = _active_finalization_stack(root)
    final_store = FinalLedgerStore(root, fault_injector=fault)
    for domain in ("child", "tool"):
        view = lifecycle.read_lifecycle_view(execution_id)
        lifecycle.record_barrier_evidence(
            _domain_evidence(domain, execution_id, view.generation),
            command_id=f"barrier-{domain}",
        )
    finalizing = lifecycle.enter_finalizing(
        execution_id,
        command_id="enter-finalizing",
        occurred_at_unix_ms=NOW + 20,
    )
    return (
        execution_id,
        task_store,
        allocator,
        lifecycle,
        final_store,
        finalizing,
    )


def _candidate(
    final_store: FinalLedgerStore,
    view,
    *,
    root_sha256: str | None = None,
    source_generation: int | None = None,
    source_head_transaction_sha256: str | None = None,
    unclosed_child_assignment_ids: tuple[str, ...] = (),
) -> FinalLedgerCandidate:
    guard = view.finalization_guard
    assert guard is not None
    main = view.main_agent
    finalized_at = max(
        NOW + 100,
        guard.occurred_at_unix_ms + 1,
        view.task_execution.updated_at_unix_ms + 1,
        main.updated_at_unix_ms + 1,
    )
    authority_heads_sha256 = canonical_sha256(
        {
            "test_authority": True,
            "source_head": view.head_transaction_sha256,
        }
    )
    targets = [
        CleanupTarget(
            target_ref=view.execution_id,
            target_kind=CleanupTargetKind.TASK_EXECUTION,
            task_execution_id=view.execution_id,
            agent_owner=None,
        ),
        CleanupTarget(
            target_ref=main.identity.agent_id,
            target_kind=CleanupTargetKind.MAIN_AGENT,
            task_execution_id=view.execution_id,
            agent_owner=main.identity.as_ref(),
        ),
    ]
    targets.extend(
        CleanupTarget(
            target_ref=session.session_id,
            target_kind=CleanupTargetKind.AGENT_SESSION,
            task_execution_id=view.execution_id,
            agent_owner=main.identity.as_ref(),
        )
        for session in view.agent_sessions
        if session.state not in {AgentSessionState.RELEASED, AgentSessionState.LOST}
    )
    targets.append(
        CleanupTarget(
            target_ref=main.name_lease.lease_id,
            target_kind=CleanupTargetKind.NAME_LEASE,
            task_execution_id=view.execution_id,
            agent_owner=main.identity.as_ref(),
        )
    )
    record = FinalLedgerRecord(
        schema_version="2.0",
        final_record_id=f"final-{view.execution_id}",
        task_execution_id=view.execution_id,
        external_task_ref=view.task_execution.external_task_ref,
        owner=view.task_execution.owner,
        origin_kind=view.task_execution.origin.origin_kind,
        caller_ref=view.task_execution.origin.caller_ref,
        task_port_ref=view.task_execution.task_port_ref,
        main_agent=FinalMainAgentSnapshot(
            task_execution_id=view.execution_id,
            task_port_ref=main.task_port_ref,
            identity=main.identity,
            name_lease_id=main.name_lease.lease_id,
            name_lease_state_at_finalization=NameLeaseState.RESERVED,
            name_snapshot=main.name_lease.name_snapshot,
            title_snapshot=main.title_snapshot,
        ),
        lifecycle_state=TaskLifecycleState.TERMINAL,
        terminal_disposition=TerminalDisposition.COMPLETED,
        terminal_reason="Controller-verified terminal proposal.",
        goal_summary=view.task_execution.goal,
        final_plan_summary="Controller-verified bounded final plan.",
        budget_summary=BudgetSummary(
            hard_envelope_sha256="a" * 64,
            total_granted=BudgetVector(
                wall_time_ms=5,
                active_time_ms=7,
                main_lease_ms=11,
                ui_projection_bytes=13,
            ),
            total_consumed=BudgetVector(wall_time_ms=3),
            total_refunded=BudgetVector(),
            remaining_at_finalization=BudgetVector(wall_time_ms=9),
            grant_count=1,
            settlement_count=0,
            emergency_fused=False,
            canonical_budget_state_sha256="b" * 64,
        ),
        evidence=(),
        artifacts=(),
        tool_effects=(),
        child_contributions=(),
        errors=(),
        cleanup_continuation_id=f"cleanup-{view.execution_id}",
        pending_cleanup_targets=tuple(targets),
        finalization_barrier_committed=True,
        acceptance_coverage_verified=True,
        required_evidence_committed=True,
        structured_self_review_committed=True,
        open_consultation_request_id=None,
        unclosed_child_assignment_ids=unclosed_child_assignment_ids,
        unclosed_tool_attempt_ids=(),
        continuation_allowed=False,
        committed_by_controller=True,
        finalization_barrier_sequence=guard.committed_sequence,
        finalization_barrier_at_unix_ms=guard.occurred_at_unix_ms,
        finalization_barrier_transaction_sha256=(
            guard.committed_transaction_sha256
        ),
        authority_heads_sha256=authority_heads_sha256,
        last_ledger_sequence=view.head_sequence + 1,
        created_at_unix_ms=view.task_execution.created_at_unix_ms,
        finalized_at_unix_ms=finalized_at,
    )
    values = {
        "schema_version": "2.0",
        "candidate_id": f"candidate-{view.execution_id}",
        "task_execution_id": view.execution_id,
        "final_record_id": record.final_record_id,
        "canonical_data_root_sha256": (
            root_sha256 or final_store.canonical_data_root_sha256()
        ),
        "source_head_sequence": view.head_sequence,
        "source_head_transaction_sha256": (
            source_head_transaction_sha256 or view.head_transaction_sha256
        ),
        "source_generation": source_generation or view.generation,
        "finalization_guard_transaction_sha256": (
            guard.committed_transaction_sha256
        ),
        "authority_heads_sha256": authority_heads_sha256,
        "terminal_command_id": f"terminal-{view.execution_id}",
        "record": record,
        "record_sha256": canonical_sha256(record),
        "prepared_at_unix_ms": finalized_at,
        "prepared_by_controller": True,
    }
    return FinalLedgerCandidate(
        **values,
        candidate_sha256=canonical_sha256(
            {**values, "record": record.model_dump(mode="json")}
        ),
    )


def _verify_candidate(candidate: FinalLedgerCandidate) -> None:
    assert candidate.candidate_sha256 == canonical_sha256(
        candidate.model_dump(mode="json", exclude={"candidate_sha256"})
    )


def _committed_report_missing_child_facts() -> tuple[
    ChildAssignment,
    ChildResultRecord,
]:
    parent = _contract_main_identity()
    child = _contract_child_identity()
    result = ChildResultRecord(
        schema_version="2.0",
        child_result_record_id="child-result-1",
        assignment_id="assignment-1",
        task_execution_id="task-1",
        parent_main_agent=parent.as_ref(),
        child_identity=child,
        child_name_snapshot=_contract_child_lease(released=True).name_snapshot,
        terminal_disposition=ChildWorkDisposition.LOST,
        report_missing=True,
        conclusion_summary="The child result was durably recorded as lost.",
        budget_consumed=BudgetVector(),
        budget_refunded=BudgetVector(),
        resource_state=ChildResourceState.RELEASED,
        committed_sequence=18,
        committed_at_unix_ms=3,
        committed_by_controller=True,
    )
    assignment = ChildAssignment(
        schema_version="2.0",
        created_by_controller=True,
        assignment_id="assignment-1",
        task_execution_id="task-1",
        parent_main_agent=parent,
        child_identity=child,
        child_name_lease=_contract_child_lease(released=True),
        delegated_objective="Record the child terminal outcome.",
        completion_contract=_contract_acceptance(),
        capability_subset_sha256="a" * 64,
        budget_grant_id="budget-grant-1",
        model_option_ref="model-option-child",
        model_selection_reason="The child model is authorized for this assignment.",
        private_route_fingerprint="b" * 64,
        work_disposition=ChildWorkDisposition.LOST,
        delivery_state=ChildDeliveryState.RECONCILED,
        resource_state=ChildResourceState.RELEASED,
        current_generation=1,
        current_session_id=None,
        child_result_record_id=result.child_result_record_id,
        report_missing=True,
        parent_review=ParentReviewDisposition.ACCEPTED,
        created_at_unix_ms=1,
        updated_at_unix_ms=20,
    )
    return assignment, result


























def test_budget_vector_preserves_all_framework_dimensions() -> None:
    vector = BudgetVector(
        wall_time_ms=2,
        active_time_ms=3,
        main_lease_ms=7,
        ui_projection_bytes=11,
    )
    round_trip = BudgetVector.model_validate_json(canonical_json_bytes(vector))
    assert round_trip.wall_time_ms == 2
    assert round_trip.active_time_ms == 3
    assert round_trip.main_lease_ms == 7
    assert round_trip.ui_projection_bytes == 11
