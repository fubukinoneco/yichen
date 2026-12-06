from __future__ import annotations

from collections.abc import Callable, Mapping
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.consultation import (
    CONSULTATION_OBLIGATION_AUTHORITY_REF,
    ConsultationCrossDomainGate,
    ConsultationObligationVerifier,
)
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    OwnerRef,
    PlanItem,
    PlanItemState,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskLifecycleState,
    TaskPhase,
    TaskSubmitRequest,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.leases import LeaseFence, MainSessionLeaseManager
from core.yichen_llm_workbench.v2.lifecycle import (
    BarrierEvidenceVerifier,
    EffectStartAuthorityRegistration,
    LifecycleController,
)
from core.yichen_llm_workbench.v2.main_agent import (
    B05DomainVerifier,
    b05_event_registry,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.planning import (
    B05_AUTHORITY_REF,
    B05CorruptionError,
    B05EventCodec,
    PlanCommittedEventData,
    PlanPredecessorFence,
    PlanningController,
    _initial_plan,
    eligible_plan_item_ids,
    require_autonomous_loop_plan,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
)
from tests.yichen_llm_workbench.v2.test_contracts import _queued_task


NOW = 1_777_000_000_100


def _origin(*, beichen: bool = False) -> TaskOriginEnvelope:
    owner = OwnerRef(owner_namespace="person/workbench", owner_id="owner-1")
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=(
            TaskOriginKind.BEICHEN if beichen else TaskOriginKind.WORKBENCH_USER
        ),
        owner=owner,
        caller_ref="beichen-caller" if beichen else "caller-1",
        authenticated=True,
        authentication_context_ref="auth-1",
        beichen_consultation_allowed=beichen,
    )


def _request(
    *,
    goal: str = "Produce a durable result.",
    criteria: tuple[str, ...] = ("Commit the result.",),
    key: str = "submit-1",
) -> TaskSubmitRequest:
    return TaskSubmitRequest(
        schema_version="2.0",
        operation="llm.task.submit",
        caller_idempotency_key=key,
        external_task_ref=None,
        task_port_ref="port:test",
        goal=goal,
        acceptance_contract=AcceptanceContract(
            summary="Return durable evidence for every acceptance condition.",
            criteria=criteria,
            forbidden_outcomes=(),
            output_schema_ref=None,
        ),
        context={},
        task_files=(),
        asset_bindings=(),
        business_input={},
    )


def _refresh_fence(view, fence: LeaseFence) -> LeaseFence:
    return fence.model_copy(update={"ledger_sequence": view.head_sequence})


def _b05_stack(
    root: Path,
    *,
    request: TaskSubmitRequest | None = None,
    origin: TaskOriginEnvelope | None = None,
    name_catalog: NameCatalog | None = None,
    barrier_verifiers: Mapping[str, BarrierEvidenceVerifier] | None = None,
    effect_start_authorities: Callable[
        [B05EventCodec], Mapping[str, EffectStartAuthorityRegistration]
    ]
    | None = None,
    wall_clock: Callable[[], int] = lambda: NOW,
    task_settings_provider=None,
):
    admission, task_store, _allocator, scheduler = _controller(
        root,
        catalog=name_catalog,
        task_settings_provider=task_settings_provider,
    )
    submitted = admission.submit(request or _request(), origin=origin or _origin())
    assert submitted.execution_id is not None
    execution_id = submitted.execution_id
    codec = B05EventCodec(b05_event_registry(), artifact_store=task_store)
    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers=barrier_verifiers,
        effect_start_authorities=(
            effect_start_authorities(codec) if effect_start_authorities else None
        ),
        queue_notifier=scheduler,
    )
    lifecycle._domain_mutation_verifiers[B05_AUTHORITY_REF] = B05DomainVerifier(
        reader=lifecycle,
        codec=codec,
    )
    lifecycle._consultation_obligation_verifiers[
        CONSULTATION_OBLIGATION_AUTHORITY_REF
    ] = ConsultationObligationVerifier(reader=lifecycle, codec=codec)
    leases = MainSessionLeaseManager(
        task_store,
        wall_clock=wall_clock,
        lifecycle_controller=lifecycle,
    )
    _complete_store_startup_handoff(task_store)
    fence = scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=wall_clock(),
    )
    assert fence is not None
    planning = PlanningController(
        admission=admission,
        domain_reader=lifecycle,
        writer=leases,
        codec=codec,
        cross_domain_gate=ConsultationCrossDomainGate(
            reader=lifecycle,
            codec=codec,
        ),
    )
    return execution_id, admission, lifecycle, leases, scheduler, fence, codec, planning


def _active_task():
    return _queued_task().model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.ACTIVE,
            "phase": TaskPhase.PLANNING,
            "generation": 1,
        }
    )


def _initial():
    return _initial_plan(
        _active_task(),
        command_id="command-initial-plan",
        sequence=2,
        occurred_at_unix_ms=2,
    )


def test_initial_plan_is_the_single_autonomous_sentinel() -> None:
    plan = require_autonomous_loop_plan(_initial())
    assert len(plan.items) == 1
    assert eligible_plan_item_ids(plan) == (plan.items[0].item_id,)
    assert plan.unknowns == ()
    assert plan.evidence_requirements == ()
    assert plan.parallel_groups == ()
    assert plan.items[0].state is PlanItemState.ACTIVE


def test_initial_autonomous_plan_needs_no_activation_revision(tmp_path: Path) -> None:
    execution_id, _, lifecycle, _, _, fence, codec, planning = _b05_stack(tmp_path)
    initial = planning.commit_initial_plan(
        execution_id,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="initial-active-plan",
        occurred_at_unix_ms=NOW,
    )
    before = lifecycle.read_lifecycle_view(execution_id)
    active = planning.activate_plan_item(
        execution_id,
        plan_item_ref=initial.items[0].item_id,
        lease_fence=_refresh_fence(before, fence),
        lease_owner_ref="worker-1",
        command_id="unnecessary-activation",
        occurred_at_unix_ms=NOW,
    )
    assert active == initial
    assert lifecycle.read_lifecycle_view(execution_id) == before
    assert len(codec.read_fold(lifecycle, execution_id).decoded_events) == 1


def test_valid_non_autonomous_plan_fails_closed() -> None:
    plan = _initial()
    second = PlanItem(
        item_id="legacy-item",
        objective="Legacy controller-owned business stage.",
        acceptance_criteria=plan.items[0].acceptance_criteria,
        state=PlanItemState.READY,
        delegation_candidate=False,
    )
    legacy = plan.model_copy(update={"items": (*plan.items, second)})
    with pytest.raises(B05CorruptionError, match="unsupported durable agent protocol"):
        require_autonomous_loop_plan(legacy)
    with pytest.raises(B05CorruptionError, match="unsupported durable agent protocol"):
        eligible_plan_item_ids(legacy)


def _fence(predecessor):
    return PlanPredecessorFence(
        plan_revision_id=predecessor.plan_revision_id,
        plan_sha256=canonical_sha256(predecessor),
        revision=predecessor.revision,
        b04_head_sequence=2,
        b04_head_transaction_sha256="0" * 64,
        generation=1,
        lease_id="lease-1",
    )


def test_plan_commit_rejects_a_non_singleton_successor() -> None:
    predecessor = _initial()
    successor = predecessor.model_copy(
        update={
            "plan_revision_id": "legacy-successor",
            "revision": 2,
            "previous_plan_revision_id": predecessor.plan_revision_id,
            "items": (
                *predecessor.items,
                PlanItem(
                    item_id="legacy-extra-item",
                    objective="Legacy extra stage.",
                    acceptance_criteria=predecessor.items[0].acceptance_criteria,
                    state=PlanItemState.READY,
                    delegation_candidate=False,
                ),
            ),
            "committed_sequence": 3,
            "committed_at_unix_ms": 3,
        }
    )
    with pytest.raises(B05CorruptionError, match="unsupported durable agent protocol"):
        PlanCommittedEventData(
            plan=successor,
            plan_sha256=canonical_sha256(successor),
            predecessor=_fence(predecessor),
        )


def test_autonomous_successor_preserves_the_singleton_invariant() -> None:
    predecessor = _initial()
    successor = predecessor.model_copy(
        update={
            "plan_revision_id": "agent-loop-plan-successor",
            "revision": 2,
            "previous_plan_revision_id": predecessor.plan_revision_id,
            "items": (
                predecessor.items[0].model_copy(
                    update={"state": PlanItemState.ACTIVE}
                ),
            ),
            "committed_sequence": 3,
            "committed_at_unix_ms": 3,
        }
    )
    committed = PlanCommittedEventData(
        plan=successor,
        plan_sha256=canonical_sha256(successor),
        predecessor=_fence(predecessor),
    )
    assert require_autonomous_loop_plan(committed.plan) == successor
