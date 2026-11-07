from __future__ import annotations

import json
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, replace
from pathlib import Path
from threading import Lock

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.budget import (
    AdministrativeFuseDisposition,
    AdministrativeFuseRequest,
    B06ConflictError,
    B06CorruptionError,
    B06AttemptReservationRejectedError,
    B06DomainVerifier,
    B06DormantError,
    B06ControllerEventBasis,
    B06EventBasis,
    B06EventCodec,
    CONTINUATION_DECISION_EVENT,
    DISPATCH_RECORDED_EVENT,
    STEP_GRANT_EVENT,
    BudgetDispatchRecord,
    BudgetDecision,
    BudgetGovernor,
    BudgetLedgerProjector,
    BudgetLimitVector,
    BudgetMeasurement,
    BudgetMode,
    BudgetPolicySnapshot,
    BudgetReservation,
    ChildClosureVerification,
    ChildSettlementRequest,
    ChildTerminalEvidence,
    ChildTrancheRequest,
    DispatchAccountingRequest,
    DispatchBindingVerification,
    DispatchRecordedEventData,
    EmergencyFuseRequest,
    FuseActivatedEventData,
    FuseTriggerKind,
    MeasurementState,
    MeasuredBudgetVector,
    ProgressObservationRequest,
    ReservationKind,
    ReservationTerminalState,
    SettlementDisposition,
    SettlementRequest,
    StaticBudgetPolicyResolver,
    ToolAttemptReservationProfile,
    UnpublishedChildTrancheCompensationRequest,
    UnpublishedChildTrancheCompensationVerification,
    ContinuationReviewBindingVerification,
    ContinuationDecisionEventData,
    ContinuationDecisionRecord,
    StepGrantBindingVerification,
    StepGrantDecisionRecord,
    StepGrantEventData,
    UsageAccountingRequest,
    UsageMeasurementBindingVerification,
    AttemptReservationRequest,
    AttemptReservationFailureReason,
    child_allocation_capacity,
    b06_event_registry,
    binding_from_view,
    deterministic_child_tranche_from_step_limit,
    framework_only_step_reservation_limits,
    normalize_child_continuation_request,
    validate_child_enabled_budget_policy,
)
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    ArtifactRef,
    BudgetVector,
    ChildAllocationProposal,
    ContinuationProposal,
    ProposalFailureClass,
    canonical_json_bytes,
    canonical_sha256,
    TaskLifecycleState,
)
from core.yichen_llm_workbench.v2.identity_contracts import AgentIdentity, AgentKind
from core.yichen_llm_workbench.v2.leases import LeaseFence, MainSessionLeaseManager
from core.yichen_llm_workbench.v2.lifecycle import (
    DomainEventRecord,
    DomainEventView,
    LifecycleController,
    LifecycleAuthorizationError,
    LifecycleCommandConflictError,
    PerTaskMutationProposal,
    CANCEL_INTENT_EVENT,
)
from core.yichen_llm_workbench.v2.measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    PROVIDER_OBSERVATION_DIMENSIONS,
    MeasurementProvenance,
    MeasurementSourceKind,
    RemainingBudgetVector,
    UsageMeasurementBinding,
    add_known_usage,
)
from core.yichen_llm_workbench.v2.progress import (
    ProgressFailureClass,
    ProgressObservation,
    ProgressObservationBindingVerification,
    ProgressPolicyAdapter,
)
from core.yichen_llm_workbench.v2.steps import (
    ContinuationBudgetRequest,
    IncompleteStepGrantState,
    StepBudgetRequest,
    StepProjectionPreparedAuthorityRef,
    UnpreparedStepGrantSettlementRequest,
)
from core.yichen_llm_workbench.v2.tools.descriptors import (
    canonical_tool_sha256,
)
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _origin,
    _request,
)
from tests.yichen_llm_workbench.v2.test_lifecycle import (
    _beichen_origin,
    _consultation,
    _obligation_verifier,
)


NOW = 1_777_000_000_200
TEST_B06_AUTHORITY_REF = "test:workbench:v2:b06-budget"


def _sha(character: str) -> str:
    return character * 64


def _limits(**values: int) -> BudgetLimitVector:
    return BudgetLimitVector.from_overrides(**values)


def _policy() -> BudgetPolicySnapshot:
    hard = _limits(
        wall_time_ms=200_000,
        active_time_ms=150_000,
        tool_cost_units=2_000,
        search_queries=200,
        page_reads=400,
        site_rate_units=400,
        model_retries=100,
        tool_retries=100,
        protocol_corrections=100,
        main_lease_ms=200_000,
        child_lease_ms=200_000,
        artifact_bytes=2_000_000,
        model_projection_bytes=500_000,
        ui_projection_bytes=500_000,
        step_working_set_bytes=1_000_000,
        database_write_bytes=1_000_000,
    )
    step = _limits(
        wall_time_ms=10_000,
        active_time_ms=8_000,
        tool_cost_units=100,
        search_queries=8,
        page_reads=16,
        site_rate_units=16,
        model_retries=4,
        tool_retries=4,
        protocol_corrections=4,
        main_lease_ms=10_000,
        artifact_bytes=100_000,
        model_projection_bytes=50_000,
        ui_projection_bytes=20_000,
        step_working_set_bytes=100_000,
        database_write_bytes=50_000,
    )
    initial_values = {
        field: getattr(step, field) * 5 for field in BudgetLimitVector.model_fields
    }
    initial_values["child_lease_ms"] = 50_000
    initial = _limits(**initial_values)
    continuation_values = {
        field: getattr(step, field) * 2 for field in BudgetLimitVector.model_fields
    }
    continuation_values["child_lease_ms"] = 20_000
    continuation = _limits(**continuation_values)
    closure = _limits(
        wall_time_ms=500,
        active_time_ms=500,
        artifact_bytes=10_000,
        database_write_bytes=10_000,
    )
    return BudgetPolicySnapshot.create(
        policy_ref="policy:test-b06",
        settings_revision=7,
        admission_task_settings_sha256="7" * 64,
        hard_limits=hard,
        initial_soft_tranche=initial,
        maximum_step_attempt_reservation=step,
        maximum_continuation_tranche=continuation,
        closure_tranche=closure,
        minimum_marginal_value_bps=1_000,
        soft_warning_remaining_bps=1_000,
        fuse_on_unknown_dimensions=(),
    )


def _policy_with_managed_child_slot_capacity(
    *,
    hard_child_lease_ms: int,
    maximum_continuation_child_lease_ms: int,
) -> BudgetPolicySnapshot:
    """Keep the raw Step legal while isolating managed-Child slot capacity."""

    base = _policy()
    one_child = deterministic_child_tranche_from_step_limit(
        base.maximum_step_attempt_reservation
    )
    aggregate = {
        field: 3 * getattr(one_child, field) for field in FRAMEWORK_BUDGET_DIMENSIONS
    }
    continuation = base.maximum_continuation_tranche.model_copy(
        update={
            **{
                field: max(
                    getattr(base.maximum_continuation_tranche, field),
                    aggregate[field],
                )
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            },
            "child_lease_ms": maximum_continuation_child_lease_ms,
        }
    )
    return BudgetPolicySnapshot.create(
        policy_ref=base.policy_ref,
        settings_revision=base.settings_revision,
        admission_task_settings_sha256=base.admission_task_settings_sha256,
        hard_limits=base.hard_limits.model_copy(
            update={"child_lease_ms": hard_child_lease_ms}
        ),
        initial_soft_tranche=base.initial_soft_tranche.model_copy(
            update={"child_lease_ms": hard_child_lease_ms}
        ),
        maximum_step_attempt_reservation=base.maximum_step_attempt_reservation,
        maximum_continuation_tranche=continuation,
        closure_tranche=base.closure_tranche,
        minimum_marginal_value_bps=base.minimum_marginal_value_bps,
        soft_warning_remaining_bps=base.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
        management_tool_registry_sha256=base.management_tool_registry_sha256,
        tool_attempt_profiles=base.tool_attempt_profiles,
    )


def test_child_slot_policy_requires_aggregate_deterministic_tranches_to_fit_hard_and_continuation() -> None:
    safe = _policy_with_managed_child_slot_capacity(
        hard_child_lease_ms=30_000,
        maximum_continuation_child_lease_ms=30_000,
    )
    one_child = deterministic_child_tranche_from_step_limit(
        safe.maximum_step_attempt_reservation
    )
    assert safe.maximum_step_attempt_reservation.child_lease_ms == 0
    assert safe.maximum_step_attempt_reservation.main_lease_ms == 10_000
    assert all(
        3 * getattr(one_child, field) <= getattr(safe.hard_limits, field)
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    )


    assert all(
        3 * getattr(one_child, field)
        <= getattr(safe.maximum_continuation_tranche, field)
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    )
    assert (
        validate_child_enabled_budget_policy(safe, child_slots_per_main=3) is safe
    )

    root_unsafe = _policy_with_managed_child_slot_capacity(
        hard_child_lease_ms=29_999,
        maximum_continuation_child_lease_ms=29_999,
    )
    assert all(
        getattr(root_unsafe.maximum_step_attempt_reservation, field)
        <= getattr(root_unsafe.hard_limits, field)
        for field in FRAMEWORK_BUDGET_DIMENSIONS
    )
    with pytest.raises(B06ConflictError, match="root hard envelope"):
        validate_child_enabled_budget_policy(root_unsafe, child_slots_per_main=3)
    assert (
        validate_child_enabled_budget_policy(root_unsafe, child_slots_per_main=0)
        is root_unsafe
    )

    continuation_unsafe = _policy_with_managed_child_slot_capacity(
        hard_child_lease_ms=30_000,
        maximum_continuation_child_lease_ms=29_999,
    )
    with pytest.raises(B06ConflictError, match="continuation grant"):
        validate_child_enabled_budget_policy(
            continuation_unsafe,
            child_slots_per_main=3,
        )


def test_budget_policy_create_preserves_accepted_tool_profile() -> None:
    profile = ToolAttemptReservationProfile.create(
        profile_ref="budget-profile:typed-create.v1",
        descriptor_ref="tool:typed-create",
        descriptor_sha256="1" * 64,
        cost_class_ref="cost:typed-create",
        rate_scope_ref="rate:typed-create",
        retry_policy_ref="retry:typed-create",
        timeout_ms=1,
        reservation=_limits(wall_time_ms=1, active_time_ms=1),
    )
    base = _policy()

    policy = BudgetPolicySnapshot.create(
        policy_ref="policy:typed-create",
        settings_revision=base.settings_revision,
        admission_task_settings_sha256=base.admission_task_settings_sha256,
        hard_limits=base.hard_limits,
        initial_soft_tranche=base.initial_soft_tranche,
        maximum_step_attempt_reservation=base.maximum_step_attempt_reservation,
        maximum_continuation_tranche=base.maximum_continuation_tranche,
        closure_tranche=base.closure_tranche,
        minimum_marginal_value_bps=base.minimum_marginal_value_bps,
        soft_warning_remaining_bps=base.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
        management_tool_registry_sha256="2" * 64,
        tool_attempt_profiles=(profile,),
    )

    assert policy.tool_attempt_profiles == (profile,)
    assert policy.tool_attempt_profiles[0] is profile
    assert BudgetPolicySnapshot.model_validate_json(
        canonical_json_bytes(policy)
    ) == policy


def test_static_budget_policy_materializes_once_per_live_source_and_rebuilds_cold(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    admission, task_store, _allocator, _scheduler = _controller(tmp_path)
    response = admission.submit(
        _request(key="budget-policy-live-source"),
        origin=_origin(caller_ref="caller-budget-policy-live-source"),
    )
    assert response.execution_id is not None
    execution_id = response.execution_id
    lifecycle = LifecycleController(task_store)

    calls = 0
    original_materialize = BudgetPolicySnapshot.materialize_for_admission

    def counted_materialize(self, snapshot):
        nonlocal calls
        calls += 1
        return original_materialize(self, snapshot)

    monkeypatch.setattr(
        BudgetPolicySnapshot,
        "materialize_for_admission",
        counted_materialize,
    )
    live_reader = _IncrementalBudgetReader(lifecycle)
    live_views = [lifecycle.read_lifecycle_view(execution_id)]
    live_reader.read_lifecycle_view = lambda _execution_id: live_views[0]
    template = _policy()
    resolver = StaticBudgetPolicyResolver(
        template,
        admission=admission,
        lifecycle=live_reader,
    )
    view = live_views[0]
    owner_sha256 = canonical_sha256(view.task_execution.main_agent_identity.as_ref())

    first = resolver.resolve_policy(
        execution_id=execution_id,
        main_agent_owner_sha256=owner_sha256,
    )
    assert first is not None
    live_views[0] = view.model_copy(
        update={
            "head_sequence": view.head_sequence + 1,
            "head_transaction_sha256": "f" * 64,
        }
    )
    second = resolver.resolve_policy(
        execution_id=execution_id,
        main_agent_owner_sha256=owner_sha256,
    )

    assert second is first
    assert calls == 1

    # A new live reader represents a cold/restarted epoch and must independently
    # validate and materialize the durable admission source.
    cold = StaticBudgetPolicyResolver(
        template,
        admission=admission,
        lifecycle=_IncrementalBudgetReader(lifecycle),
    ).resolve_policy(
        execution_id=execution_id,
        main_agent_owner_sha256=owner_sha256,
    )
    assert cold == first
    assert cold is not first
    assert calls == 2

    changed_template = BudgetPolicySnapshot.create(
        policy_ref="policy:test-b06-source-changed",
        settings_revision=template.settings_revision,
        admission_task_settings_sha256=(
            template.admission_task_settings_sha256
        ),
        hard_limits=template.hard_limits,
        initial_soft_tranche=template.initial_soft_tranche,
        maximum_step_attempt_reservation=(
            template.maximum_step_attempt_reservation
        ),
        maximum_continuation_tranche=template.maximum_continuation_tranche,
        closure_tranche=template.closure_tranche,
        minimum_marginal_value_bps=template.minimum_marginal_value_bps + 1,
        soft_warning_remaining_bps=template.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=template.fuse_on_unknown_dimensions,
    )
    changed = StaticBudgetPolicyResolver(
        changed_template,
        admission=admission,
        lifecycle=live_reader,
    ).resolve_policy(
        execution_id=execution_id,
        main_agent_owner_sha256=owner_sha256,
    )
    assert changed is not None
    assert changed.policy_sha256 != first.policy_sha256
    assert calls == 3


def test_child_continuation_normalizes_aggregate_shortfall_and_capacity_respects_slots() -> None:
    one_child = deterministic_child_tranche_from_step_limit(
        _policy().maximum_step_attempt_reservation
    )
    one_child_limits = BudgetLimitVector.from_overrides(
        **{
            field: getattr(one_child, field)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    model_requested = BudgetVector(
        wall_time_ms=10,
        active_time_ms=200,
    )
    normalized = normalize_child_continuation_request(
        model_requested=model_requested,
        approved_child_tranches=(one_child, one_child),
        current_soft=one_child_limits,
    )
    for field in FRAMEWORK_BUDGET_DIMENSIONS:
        assert getattr(normalized, field) == max(
            getattr(model_requested, field),
            (2 * getattr(one_child, field)) - getattr(one_child_limits, field),
        )

    def remaining_for(count: int) -> RemainingBudgetVector:
        return RemainingBudgetVector.known_zero(
            **{
                field: count * getattr(one_child_limits, field)
                for field in FRAMEWORK_BUDGET_DIMENSIONS
            }
        )

    assert (
        child_allocation_capacity(
            tranche=one_child,
            current_soft=one_child_limits,
            root_remaining=remaining_for(3),
            maximum_continuation=one_child_limits,
            maximum_count=2,
        )
        == 2
    )
    assert (
        child_allocation_capacity(
            tranche=one_child,
            current_soft=one_child_limits,
            root_remaining=remaining_for(3),
            maximum_continuation=one_child_limits,
            maximum_count=3,
        )
        == 2
    )
    assert (
        child_allocation_capacity(
            tranche=one_child,
            current_soft=one_child_limits,
            root_remaining=remaining_for(1),
            maximum_continuation=one_child_limits,
            maximum_count=2,
        )
        == 1
    )


class _ReaderProxy:
    target: LifecycleController | None = None

    def read_lifecycle_view(self, execution_id: str):
        assert self.target is not None
        return self.target.read_lifecycle_view(execution_id)

    def read_domain_events(self, execution_id: str, *, event_types=None):
        assert self.target is not None
        return self.target.read_domain_events(execution_id, event_types=event_types)


class _IncrementalBudgetReader:
    """In-memory live projection contract without arming a kernel epoch."""

    def __init__(self, target: LifecycleController) -> None:
        self._target = target
        self._lock = Lock()
        self._cells: dict[tuple[str, str, object], tuple[int, str, object]] = {}
        self._records: dict[tuple[str, str], DomainEventRecord] = {}

    def read_lifecycle_view(self, execution_id: str):
        return self._target.read_lifecycle_view(execution_id)

    def read_domain_events(self, execution_id: str, *, event_types=None):
        current = self._target.read_domain_events(
            execution_id, event_types=event_types
        )
        records = []
        for item in current.events:
            key = (item.event_id, item.payload_sha256)
            prior = self._records.setdefault(key, item)
            records.append(prior)
        return DomainEventView.model_construct(
            execution_id=current.execution_id,
            head_sequence=current.head_sequence,
            head_transaction_sha256=current.head_transaction_sha256,
            generation=current.generation,
            events=tuple(records),
        )

    def _project_live_value(
        self,
        execution_id: str,
        namespace: str,
        lineage: object,
        *,
        head_sequence: int,
        head_transaction_sha256: str,
        builder,
    ):
        key = (execution_id, namespace, lineage)
        with self._lock:
            current = self._cells.get(key)
            if current is not None and current[:2] == (
                head_sequence,
                head_transaction_sha256,
            ):
                return current[2]
            previous = (
                current[2]
                if current is not None and head_sequence > current[0]
                else None
            )
        value = builder(previous)
        with self._lock:
            current = self._cells.get(key)
            if current is not None and current[:2] == (
                head_sequence,
                head_transaction_sha256,
            ):
                return current[2]
            if current is None or head_sequence > current[0]:
                self._cells[key] = (
                    head_sequence,
                    head_transaction_sha256,
                    value,
                )
        return value


class _ReaderForbiddenDuringWriter:
    """Expose verifier reads and fail if the fenced writer asks for them again."""

    def __init__(self, target: _ReaderProxy) -> None:
        self._target = target
        self.forbid = False
        self.forbidden_calls = 0

    def _check(self) -> None:
        if self.forbid:
            self.forbidden_calls += 1
            raise AssertionError("fenced B06 verification reread its authority")

    def read_lifecycle_view(self, execution_id: str):
        self._check()
        return self._target.read_lifecycle_view(execution_id)

    def read_domain_events(self, execution_id: str, *, event_types=None):
        self._check()
        return self._target.read_domain_events(execution_id, event_types=event_types)


class _WriterWithB06ReadGuard:
    def __init__(self, target, reader: _ReaderForbiddenDuringWriter) -> None:
        self._target = target
        self._reader = reader

    def apply_fenced_domain_mutation(self, execution_id: str, **kwargs):
        self._reader.forbid = True
        try:
            return self._target.apply_fenced_domain_mutation(execution_id, **kwargs)
        finally:
            self._reader.forbid = False


class _WriterForbidsReadsAfterKnownCommit:
    """Make any governor recovery read after a normal writer return observable."""

    def __init__(self, target, reader: _ReaderForbiddenDuringWriter) -> None:
        self._target = target
        self._reader = reader

    def apply_fenced_domain_mutation(self, execution_id: str, **kwargs):
        result = self._target.apply_fenced_domain_mutation(execution_id, **kwargs)
        self._reader.forbid = True
        return result


class _StepBindingVerifier:
    def __init__(self, *, route_settings_revision: int | None = None) -> None:
        self.route_settings_revision = (
            _policy().settings_revision
            if route_settings_revision is None
            else route_settings_revision
        )

    def verify_step_budget_request(self, *, request, view):
        if (
            request.execution_id != view.execution_id
            or request.plan_revision_id != view.task_execution.current_plan_revision_id
        ):
            return None
        session = view.current_session
        assert (
            session is not None
            and session.lease_id is not None
            and session.lease_deadline_unix_ms is not None
        )
        if session.lease_deadline_unix_ms != request.lease_deadline_unix_ms:
            return None
        values = {
            "authority_ref": "test:b03-b05-step-binding",
            "request_sha256": canonical_sha256(request),
            "execution_id": request.execution_id,
            "generation": request.generation,
            "b04_head_sequence": request.b04_head_sequence,
            "b04_head_transaction_sha256": request.b04_head_transaction_sha256,
            "session_id": session.session_id,
            "lease_id": request.lease_id,
            "lease_deadline_unix_ms": request.lease_deadline_unix_ms,
            "plan_revision_id": request.plan_revision_id,
            "plan_sha256": request.plan_sha256,
            "active_plan_item_id": request.active_plan_item_id,
            "projection_prepared_authority": (
                request.projection_prepared_authority.model_dump(mode="json")
            ),
            "final_projection_ref": request.final_projection_ref,
            "final_projection_sha256": request.final_projection_sha256,
            "exact_serialized_bytes_sha256": (request.exact_serialized_bytes_sha256),
            "exact_serialized_size_bytes": request.exact_serialized_size_bytes,
            "effective_input_limit_tokens": request.effective_input_limit_tokens,
            "route_settings_revision": self.route_settings_revision,
            "route_admission_task_settings_sha256": (
                _policy().admission_task_settings_sha256
            ),
        }
        return StepGrantBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _ContinuationBindingVerifier:
    def __init__(self) -> None:
        self.calls = 0
        self.reject_on_call: int | None = None

    def verify_continuation_review_request(self, *, request, view):
        self.calls += 1
        if self.calls == self.reject_on_call:
            return None
        session = view.current_session
        if (
            request.execution_id != view.execution_id
            or request.generation != view.generation
            or request.predecessor_plan_revision_id
            != view.task_execution.current_plan_revision_id
            or session is None
            or session.session_id != request.session_id
            or session.lease_id != request.lease_id
        ):
            return None
        values = {
            "authority_ref": "test:b05-continuation-binding",
            "request_sha256": canonical_sha256(request),
            "execution_id": request.execution_id,
            "generation": request.generation,
            "b04_head_sequence": request.b04_head_sequence,
            "b04_head_transaction_sha256": request.b04_head_transaction_sha256,
            "session_id": request.session_id,
            "lease_id": request.lease_id,
            "step_id": request.step_id,
            "plan_item_id": request.plan_item_id,
            "predecessor_plan_revision_id": request.predecessor_plan_revision_id,
            "predecessor_plan_sha256": request.predecessor_plan_sha256,
            "predecessor_plan_revision": request.predecessor_plan_revision,
            "settlement_binding_sha256": request.settlement.binding_sha256,
        }
        return ContinuationReviewBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _ChildClosureVerifier:
    def verify_child_closure(self, *, evidence, reservation, view):
        if (
            evidence.execution_id != view.execution_id
            or evidence.reservation_id != reservation.reservation_id
            or evidence.assignment_id != reservation.assignment_id
        ):
            return None
        values = {
            "authority_ref": "test:b08-child-closure",
            "evidence_sha256": evidence.evidence_sha256,
            "reservation_sha256": reservation.reservation_sha256,
            "verified_terminal_and_cleanup": True,
        }
        return ChildClosureVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _UnpublishedChildTrancheVerifier:
    def __init__(self) -> None:
        self.published_assignments: set[str] = set()
        self.runtime_active_assignments: set[str] = set()
        self.tamper_second_verification = False
        self.verification_calls = 0

    def verify_unpublished_child_tranche_compensation(
        self, *, request, reservation, view
    ):
        self.verification_calls += 1
        if (
            request.assignment_id in self.published_assignments
            or request.assignment_id in self.runtime_active_assignments
            or request.binding.execution_id != view.execution_id
            or request.reservation_id != reservation.reservation_id
            or request.assignment_id != reservation.assignment_id
            or reservation.kind is not ReservationKind.CHILD_TRANCHE
        ):
            return None
        intent_payload_sha256 = canonical_sha256(
            {
                "assignment_id": request.assignment_id,
                "compensation_intent_ref": request.compensation_intent_ref,
            }
        )
        if self.tamper_second_verification and self.verification_calls > 1:
            intent_payload_sha256 = canonical_sha256(
                {"forged_compensation_intent": request.compensation_intent_ref}
            )
        values = {
            "authority_ref": "test:b08-unpublished-child-compensation",
            "request_sha256": canonical_sha256(request),
            "execution_id": view.execution_id,
            "generation": view.generation,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "assignment_id": request.assignment_id,
            "compensation_intent_ref": request.compensation_intent_ref,
            "compensation_intent_payload_sha256": intent_payload_sha256,
            "compensation_intent_ledger_sequence": view.head_sequence,
            "compensation_intent_transaction_sha256": (view.head_transaction_sha256),
            "identity_reservation_id": (
                f"identity-reservation-{request.assignment_id}"
            ),
            "identity_reservation_sha256": canonical_sha256(
                {"identity_reservation": request.assignment_id}
            ),
            "assignment_absent": True,
            "dispatch_absent": True,
            "usage_absent": True,
        }
        return UnpublishedChildTrancheCompensationVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _DispatchBindingVerifier:
    def __init__(self) -> None:
        self.bindings: dict[str, tuple[str, str, int, str, str, str, int]] = {}

    def bind(
        self,
        *,
        effect_ref: str,
        reservation_id: str,
        effect_kind: str,
        started_sequence: int,
        step_id: str,
        plan_item_id: str,
        attempt_ref: str,
        authorized_generation: int,
    ) -> None:
        self.bindings[effect_ref] = (
            reservation_id,
            effect_kind,
            started_sequence,
            step_id,
            plan_item_id,
            attempt_ref,
            authorized_generation,
        )

    def verify_dispatch_binding(self, *, effect_receipt_ref, reservation, view):
        binding = self.bindings.get(effect_receipt_ref)
        if binding is None or binding[0] != reservation.reservation_id:
            return None
        values = {
            "authority_ref": "test:b05-b09-dispatch-binding",
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "effect_receipt_ref": effect_receipt_ref,
            "authorization_payload_sha256": canonical_sha256(
                {"authorization": effect_receipt_ref}
            ),
            "effect_request_sha256": canonical_sha256({"request": effect_receipt_ref}),
            "effect_kind": binding[1],
            "effect_owner_sha256": canonical_sha256(reservation.reserved_by),
            "effect_subject_ref": (
                binding[3]
                if reservation.kind in {ReservationKind.STEP, ReservationKind.ATTEMPT}
                else reservation.subject_ref
            ),
            "effect_intent_ref": f"intent-{reservation.subject_ref}",
            "effect_intent_sha256": canonical_sha256(
                {"intent": reservation.subject_ref}
            ),
            "step_id": binding[3],
            "plan_item_id": binding[4],
            "attempt_ref": binding[5],
            "authorized_generation": binding[6],
            "effect_started_sequence": binding[2],
        }
        return DispatchBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _ProgressBindingVerifier:
    def __init__(self) -> None:
        self.rejected_attempt_refs: set[str] = set()

    def verify_progress_observation(self, *, observation, view):
        if observation.attempt_ref in self.rejected_attempt_refs:
            return None
        session = view.current_session
        assert session is not None and session.lease_id is not None
        values = {
            "schema_version": "1.0",
            "authority_ref": "test:b05-b07-b09-progress-binding",
            "observation_sha256": canonical_sha256(observation),
            "execution_id": observation.execution_id,
            "generation": observation.generation,
            "main_agent_owner_sha256": canonical_sha256(
                view.main_agent.identity.as_ref()
            ),
            "b04_head_sequence": view.head_sequence,
            "b04_head_transaction_sha256": view.head_transaction_sha256,
            "session_id": session.session_id,
            "lease_id": session.lease_id,
            "plan_revision_id": view.task_execution.current_plan_revision_id,
            "step_id": observation.step_id,
            "plan_item_id": observation.plan_item_id,
            "attempt_ref": observation.attempt_ref,
            "receipt_ref": observation.receipt_ref,
            "artifact_lineage_sha256": canonical_sha256(
                [
                    item.model_dump(mode="json")
                    for item in observation.verified_evidence_refs
                ]
            ),
        }
        return ProgressObservationBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _UsageMeasurementVerifier:
    """Legacy B06 fixtures get an explicit test authority, never implicit trust."""

    def verify_usage_measurement(
        self,
        *,
        measurement_binding,
        cumulative_usage,
        usage_receipt_ref,
        responsibility_receipt_ref,
        disposition,
        reservation,
        dispatch,
        view,
    ):
        del disposition
        if measurement_binding is not None:
            values = {
                "schema_version": "1.0",
                "verifier_ref": "test:b09-usage-measurement",
                "binding_sha256": measurement_binding.binding_sha256,
                "execution_id": measurement_binding.execution_id,
                "generation": measurement_binding.generation,
                "reservation_id": measurement_binding.reservation_id,
                "reservation_sha256": measurement_binding.reservation_sha256,
                "dispatch_ref": measurement_binding.dispatch_ref,
                "dispatch_sha256": measurement_binding.dispatch_sha256,
                "effect_receipt_ref": measurement_binding.effect_receipt_ref,
                "attempt_ref": measurement_binding.attempt_ref,
                "result_ref": measurement_binding.result_ref,
                "result_sha256": measurement_binding.result_sha256,
                "cumulative_usage_sha256": canonical_sha256(cumulative_usage),
                "measurement_provenance_sha256": canonical_tool_sha256(
                    measurement_binding.provenance
                ),
                "no_execution_evidence_ref": (
                    measurement_binding.no_execution_evidence_ref
                ),
                "responsibility_receipt_ref": responsibility_receipt_ref,
            }
            return UsageMeasurementBindingVerification(
                **values,
                verification_sha256=canonical_sha256(values),
            )
        binding_sha256 = canonical_sha256(
            {
                "reservation_id": reservation.reservation_id,
                "usage_receipt_ref": usage_receipt_ref,
                "cumulative_usage": cumulative_usage.model_dump(mode="json"),
            }
        )
        values = {
            "schema_version": "1.0",
            "verifier_ref": "test:b09-usage-measurement",
            "binding_sha256": binding_sha256,
            "execution_id": view.execution_id,
            "generation": view.generation,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "dispatch_ref": None if dispatch is None else dispatch.dispatch_ref,
            "dispatch_sha256": None if dispatch is None else dispatch.dispatch_sha256,
            "effect_receipt_ref": (
                None if dispatch is None else dispatch.effect_authorization_receipt_ref
            ),
            "attempt_ref": reservation.subject_ref,
            "result_ref": usage_receipt_ref,
            "result_sha256": canonical_sha256({"usage_receipt_ref": usage_receipt_ref}),
            "cumulative_usage_sha256": canonical_sha256(cumulative_usage),
            "measurement_provenance_sha256": canonical_sha256(
                {"test_receipt": usage_receipt_ref}
            ),
            "no_execution_evidence_ref": (
                f"test-no-execution:{reservation.reservation_id}"
                if dispatch is None
                else None
            ),
            "responsibility_receipt_ref": responsibility_receipt_ref,
        }
        return UsageMeasurementBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


@dataclass(frozen=True, slots=True)
class _TestB08BudgetAuthority:
    """Opt-in B08-shaped authority for legacy child-ledger fixtures."""

    reader: object
    dispatch: _DispatchBindingVerifier
    usage: _UsageMeasurementVerifier

    def ready(self, *, reader: object) -> bool:
        return reader is self.reader


class _BoundUsageMeasurementVerifier(_UsageMeasurementVerifier):
    def __init__(self) -> None:
        self.allowed_binding_sha256: str | None = None
        self.verification_calls = 0
        self.tamper_on_call: int | None = None

    def verify_usage_measurement(self, **kwargs):
        self.verification_calls += 1
        binding = kwargs["measurement_binding"]
        if binding is None or binding.binding_sha256 != self.allowed_binding_sha256:
            return None
        verification = super().verify_usage_measurement(**kwargs)
        if self.verification_calls != self.tamper_on_call:
            return verification
        values = verification.model_dump(
            mode="json",
            exclude={"verification_sha256"},
        )
        values["verifier_ref"] = "test:tampered-domain-verifier"
        return UsageMeasurementBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class _LostResponseWriter:
    def __init__(self, target) -> None:
        self._target = target
        self._raise_once = True

    def apply_fenced_domain_mutation(self, execution_id: str, **kwargs):
        result = self._target.apply_fenced_domain_mutation(execution_id, **kwargs)
        if self._raise_once:
            self._raise_once = False
            raise RuntimeError("simulated response loss after durable commit")
        return result


class _TamperProposalWriter:
    def __init__(self, target) -> None:
        self._target = target

    def apply_fenced_domain_mutation(self, execution_id: str, **kwargs):
        proposal = kwargs["proposal"]
        kwargs["proposal"] = proposal.model_copy(
            update={"occurred_at_unix_ms": proposal.occurred_at_unix_ms + 1}
        )
        return self._target.apply_fenced_domain_mutation(execution_id, **kwargs)


class _CaptureProposalWriter:
    def __init__(self) -> None:
        self.proposal = None

    def apply_fenced_domain_mutation(self, _execution_id: str, **kwargs):
        self.proposal = kwargs["proposal"]
        raise RuntimeError("captured raw B04 proposal")


class _HideActiveStepProjector:
    """Explicitly unsafe test projector used only to capture a forged proposal."""

    def __init__(self) -> None:
        self._strict = BudgetLedgerProjector()
        self._last = None

    def advance(self, *, previous, fold):
        try:
            cursor = self._strict.advance(previous=None, fold=fold)
        except B06CorruptionError:
            assert self._last is not None
            return self._last
        state = cursor.state.model_copy(
            update={
                "reservations": tuple(
                    snapshot
                    for snapshot in cursor.state.reservations
                    if not (
                        snapshot.reservation.kind is ReservationKind.STEP
                        and snapshot.terminal_state
                        is ReservationTerminalState.ACTIVE
                    )
                )
            }
        )
        self._last = replace(cursor, state=state)
        return self._last


@dataclass
class _Stack:
    execution_id: str
    lifecycle: LifecycleController
    leases: MainSessionLeaseManager
    governor: BudgetGovernor
    codec: B06EventCodec
    verifier: B06DomainVerifier
    dispatch_verifier: _DispatchBindingVerifier
    progress_verifier: _ProgressBindingVerifier
    continuation_verifier: _ContinuationBindingVerifier
    usage_verifier: _UsageMeasurementVerifier
    unpublished_child_verifier: _UnpublishedChildTrancheVerifier
    task_store: object


@dataclass
class _UndispatchedStack:
    execution_id: str
    task_store: object
    lifecycle: LifecycleController
    leases: MainSessionLeaseManager
    governor: BudgetGovernor
    codec: B06EventCodec
    verifier: B06DomainVerifier
    projector: BudgetLedgerProjector
    policy_resolver: StaticBudgetPolicyResolver
    proxy: _ReaderProxy


def _undispatched_stack(root: Path) -> _UndispatchedStack:
    admission, task_store, _allocator, scheduler = _controller(root)
    response = admission.submit(
        _request(key=f"submit-undispatched-{root.name}"),
        origin=_origin(caller_ref=f"caller-undispatched-{root.name}"),
    )
    assert response.execution_id is not None
    execution_id = response.execution_id
    proxy = _ReaderProxy()
    codec = B06EventCodec(b06_event_registry())
    projector = BudgetLedgerProjector()
    policy_resolver = StaticBudgetPolicyResolver(_policy())
    verifier = B06DomainVerifier(
        reader=proxy,
        codec=codec,
        projector=projector,
        policy_resolver=policy_resolver,
        authority_ref=TEST_B06_AUTHORITY_REF,
        _allow_nonproduction_step_binding=True,
    )
    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={TEST_B06_AUTHORITY_REF: verifier},
        queue_notifier=scheduler,
    )
    proxy.target = lifecycle
    leases = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: NOW,
        lifecycle_controller=lifecycle,
    )
    _complete_store_startup_handoff(task_store)
    governor = BudgetGovernor(
        reader=lifecycle,
        writer=leases,
        codec=codec,
        projector=projector,
        policy_resolver=policy_resolver,
        production_verifier=verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    return _UndispatchedStack(
        execution_id=execution_id,
        task_store=task_store,
        lifecycle=lifecycle,
        leases=leases,
        governor=governor,
        codec=codec,
        verifier=verifier,
        projector=projector,
        policy_resolver=policy_resolver,
        proxy=proxy,
    )


def _stack(
    root: Path,
    *,
    child_verifier: bool = True,
    dispatch_verifier_composed: bool = True,
    progress_verifier_composed: bool = True,
    usage_verifier: _UsageMeasurementVerifier | None = None,
    unpublished_child_verifier_composed: bool = True,
    lose_first_response: bool = False,
    test_b08_authority: bool = False,
    beichen: bool = False,
    policy: BudgetPolicySnapshot | None = None,
) -> _Stack:
    admission, task_store, _allocator, scheduler = _controller(root)
    response = admission.submit(
        _request(key=f"submit-{root.name}"),
        origin=(
            _beichen_origin()
            if beichen
            else _origin(caller_ref=f"caller-{root.name}")
        ),
    )
    assert response.execution_id is not None
    execution_id = response.execution_id
    proxy = _ReaderProxy()
    codec = B06EventCodec(b06_event_registry())
    policy_resolver = StaticBudgetPolicyResolver(policy or _policy())
    projector = BudgetLedgerProjector()
    dispatch_verifier = _DispatchBindingVerifier()
    progress_verifier = _ProgressBindingVerifier()
    continuation_verifier = _ContinuationBindingVerifier()
    usage_verifier = usage_verifier or _UsageMeasurementVerifier()
    unpublished_child_verifier = _UnpublishedChildTrancheVerifier()
    # Arithmetic tests use an explicitly non-production authority. Production
    # B03/B05/B07 composition is exercised with real roots in test_context.py.
    unit_step_binding = _StepBindingVerifier()
    verifier = B06DomainVerifier(
        reader=proxy,
        codec=codec,
        projector=projector,
        policy_resolver=policy_resolver,
        step_binding_verifier=unit_step_binding,
        continuation_binding_verifier=continuation_verifier,
        dispatch_binding_verifier=(
            dispatch_verifier if dispatch_verifier_composed else None
        ),
        progress_binding_verifier=(
            progress_verifier if progress_verifier_composed else None
        ),
        usage_measurement_verifier=usage_verifier,
        child_closure_verifier=_ChildClosureVerifier() if child_verifier else None,
        unpublished_child_tranche_verifier=(
            unpublished_child_verifier if unpublished_child_verifier_composed else None
        ),
        authority_ref=TEST_B06_AUTHORITY_REF,
        _allow_nonproduction_step_binding=True,
    )
    if test_b08_authority:
        # This opt-in authority only lets this legacy ledger fixture reuse its
        # test dispatch/usage verifiers; the default stack remains fail-closed.
        verifier._b08_extension = _TestB08BudgetAuthority(
            reader=proxy,
            dispatch=dispatch_verifier,
            usage=usage_verifier,
        )
    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={
            TEST_B06_AUTHORITY_REF: verifier,
            "test.plan": lambda proposal, view: (
                proposal.authority_ref == "test.plan"
                and view.execution_id == execution_id
            ),
        },
        consultation_obligation_verifiers=(
            {"b05.obligations": _obligation_verifier} if beichen else None
        ),
        queue_notifier=scheduler,
    )
    proxy.target = lifecycle
    leases = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: NOW,
        lifecycle_controller=lifecycle,
    )
    _complete_store_startup_handoff(task_store)
    fence = scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=NOW,
    )
    assert fence is not None
    writer = _LostResponseWriter(leases) if lose_first_response else leases
    governor = BudgetGovernor(
        reader=lifecycle,
        writer=writer,
        codec=codec,
        projector=projector,
        policy_resolver=policy_resolver,
        production_verifier=verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    governor.initialize_root(execution_id)
    view = lifecycle.read_lifecycle_view(execution_id)
    fence = fence.model_copy(update={"ledger_sequence": view.head_sequence})
    leases.apply_fenced_domain_mutation(
        execution_id,
        expected_head_transaction_sha256=view.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="test-current-plan",
        proposal=PerTaskMutationProposal(
            authority_ref="test.plan",
            operation="set-current-plan",
            current_plan_revision_id="plan-1",
            occurred_at_unix_ms=NOW,
        ),
        observed_wall_clock_unix_ms=NOW,
    )
    return _Stack(
        execution_id,
        lifecycle,
        leases,
        governor,
        codec,
        verifier,
        dispatch_verifier,
        progress_verifier,
        continuation_verifier,
        usage_verifier,
        unpublished_child_verifier,
        task_store,
    )


def _owner(stack: _Stack) -> AgentExecutionOwner:
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    return AgentExecutionOwner(
        task_execution_id=stack.execution_id,
        identity=view.main_agent.identity,
    )


def _reserve_unpublished_child(
    stack: _Stack,
    assignment_id: str,
    *,
    ordinal: int = 1,
):
    main = _owner(stack)
    durable_hlc_time = f"20260824T071530123457Z-{ordinal:06d}"
    child_identity = AgentIdentity(
        agent_authority_namespace=main.identity.agent_authority_namespace,
        agent_id=f"sirius@{durable_hlc_time}",
        agent_kind=AgentKind.CHILD,
        english_name_key="sirius",
        durable_hlc_time=durable_hlc_time,
    )
    child = AgentExecutionOwner(
        task_execution_id=stack.execution_id,
        identity=child_identity,
        parent_main_agent=main.identity.as_ref(),
        assignment_id=assignment_id,
    )
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    reservation = stack.governor.reserve_child_tranche(
        ChildTrancheRequest(
            binding=binding_from_view(view),
            parent_main=main,
            child=child,
            assignment_id=assignment_id,
            requested=_limits(
                wall_time_ms=120,
                child_lease_ms=120,
            ),
            caller_idempotency_key=f"reserve-{assignment_id}",
        )
    )
    return reservation, child


def _unpublished_compensation_request(
    stack: _Stack,
    reservation,
    *,
    caller_idempotency_key: str | None = None,
) -> UnpublishedChildTrancheCompensationRequest:
    assignment_id = reservation.assignment_id
    assert assignment_id is not None
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    return UnpublishedChildTrancheCompensationRequest(
        binding=binding_from_view(view),
        assignment_id=assignment_id,
        reservation_id=reservation.reservation_id,
        compensation_intent_ref=f"b08-compensation-intent-{assignment_id}",
        reason="B08 spawn preparation failed before assignment publication",
        caller_idempotency_key=(
            caller_idempotency_key or f"compensate-{assignment_id}"
        ),
    )


def _step_request(
    stack: _Stack,
    item_id: str,
    *,
    exact: int,
    effective: int,
    digest_character: str,
) -> StepBudgetRequest:
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = view.current_session
    assert (
        session is not None
        and session.lease_id is not None
        and session.lease_deadline_unix_ms is not None
    )
    authority_digest = _sha(digest_character)
    projection_authority = StepProjectionPreparedAuthorityRef(
        projection_prepared_ref=f"projection-prepared-{digest_character * 24}",
        record_sha256=authority_digest,
        authority_artifact=ArtifactRef(
            artifact_ref=f"artifact:{authority_digest}",
            sha256=authority_digest,
            media_type="application/vnd.yichen.step-projection-prepared+json",
            size_bytes=exact * 5,
        ),
        committed_b04_sequence=view.head_sequence,
        committed_b04_transaction_sha256=view.head_transaction_sha256,
        event_sha256=authority_digest,
    )
    return StepBudgetRequest(
        execution_id=stack.execution_id,
        generation=view.generation,
        b04_head_sequence=view.head_sequence,
        b04_head_transaction_sha256=view.head_transaction_sha256,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
        plan_revision_id="plan-1",
        plan_sha256=canonical_sha256({"plan_revision_id": "plan-1", "revision": 1}),
        active_plan_item_id=item_id,
        projection_prepared_authority=projection_authority,
        final_projection_ref=f"projection-{digest_character * 24}",
        final_projection_sha256=_sha(digest_character),
        exact_serialized_bytes_sha256=_sha(digest_character),
        exact_serialized_size_bytes=exact * 4,
        effective_input_limit_tokens=effective,
    )


def _usage(**values: int) -> MeasuredBudgetVector:
    return MeasuredBudgetVector.known_zero(**values)


def _typed_usage_binding(
    stack: _Stack,
    *,
    reservation,
    dispatch: BudgetDispatchRecord,
    cumulative_usage: MeasuredBudgetVector,
    usage_receipt_ref: str,
) -> UsageMeasurementBinding:
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    provenance_values = {
        "schema_version": "1.0",
        "authority_ref": "test:typed-tool-host",
        "source_kind": MeasurementSourceKind.TOOL_RECEIPT,
        "source_receipt_ref": usage_receipt_ref,
        "source_receipt_sha256": canonical_sha256({"receipt_ref": usage_receipt_ref}),
        "attempt_ref": reservation.subject_ref,
        "generation": view.generation,
        "method_ref": "test-cumulative-receipt-v1",
        "measured_at_unix_ms": NOW,
        "cumulative": True,
    }
    provenance = MeasurementProvenance(
        **provenance_values,
        provenance_sha256=canonical_sha256(provenance_values),
    )
    result_ref = f"result:{usage_receipt_ref}"
    values = {
        "schema_version": "1.0",
        "authority_ref": "test:b09-tool-gateway",
        "execution_id": stack.execution_id,
        "generation": view.generation,
        "reservation_id": reservation.reservation_id,
        "reservation_sha256": reservation.reservation_sha256,
        "dispatch_ref": dispatch.dispatch_ref,
        "dispatch_sha256": dispatch.dispatch_sha256,
        "effect_receipt_ref": dispatch.effect_authorization_receipt_ref,
        "effect_receipt_sha256": canonical_sha256(
            {"effect_receipt_ref": dispatch.effect_authorization_receipt_ref}
        ),
        "attempt_ref": reservation.subject_ref,
        "result_ref": result_ref,
        "result_sha256": canonical_sha256({"result_ref": result_ref}),
        "cumulative_usage": cumulative_usage,
        "provenance": (provenance,),
        "no_execution_evidence_ref": None,
        "no_execution_evidence_sha256": None,
        "responsibility_receipt_ref": None,
    }
    return UsageMeasurementBinding(
        **values,
        binding_sha256=canonical_tool_sha256(values),
    )


def _dispatch(
    stack: _Stack,
    reservation,
    effect_ref: str,
    *,
    effect_kind: str = "provider",
    started_sequence: int | None = None,
    step_id: str | None = None,
    plan_item_id: str | None = None,
    attempt_ref: str | None = None,
):
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    subject = reservation.subject_ref
    if reservation.kind is ReservationKind.ATTEMPT:
        suffix = subject.removeprefix("attempt-")
        step_id = step_id or f"step-{suffix}"
        plan_item_id = plan_item_id or "item-progress"
        attempt_ref = attempt_ref or subject
    elif reservation.kind is ReservationKind.STEP:
        step_id = step_id or f"step-{subject}"
        plan_item_id = plan_item_id or subject
        attempt_ref = attempt_ref or f"attempt-{subject}"
    else:
        step_id = step_id or f"step-{subject}"
        plan_item_id = plan_item_id or f"item-{subject}"
        attempt_ref = attempt_ref or f"attempt-{subject}"
    stack.dispatch_verifier.bind(
        effect_ref=effect_ref,
        reservation_id=reservation.reservation_id,
        effect_kind=effect_kind,
        started_sequence=started_sequence or view.head_sequence,
        step_id=step_id,
        plan_item_id=plan_item_id,
        attempt_ref=attempt_ref,
        authorized_generation=view.generation,
    )
    return stack.governor.record_dispatch(
        DispatchAccountingRequest(
            binding=binding_from_view(view),
            reservation_id=reservation.reservation_id,
            effect_authorization_receipt_ref=effect_ref,
            caller_idempotency_key=f"dispatch-{effect_ref}",
        )
    )


def test_unreported_is_narrow_provider_telemetry_not_budget_liability() -> None:
    observation = MeasuredBudgetVector.from_provider_observation(
        physically_started=True,
        wall_time_ms=1,
        database_write_bytes=0,
    )
    assert observation.unreported_dimensions() == PROVIDER_OBSERVATION_DIMENSIONS
    preserved = add_known_usage(observation, database_write_bytes=7)
    assert preserved.unreported_dimensions() == PROVIDER_OBSERVATION_DIMENSIONS
    assert preserved.database_write_bytes == BudgetMeasurement.known(7)

    with pytest.raises(ValidationError, match="provider-observation dimensions"):
        observation.model_copy(
            update={"artifact_bytes": BudgetMeasurement.unreported()}
        )
    remaining = RemainingBudgetVector.known_zero().model_dump(mode="python")
    remaining["input_tokens"] = BudgetMeasurement.unreported()
    with pytest.raises(ValidationError, match="Extra inputs are not permitted"):
        RemainingBudgetVector.model_validate(remaining)


def test_b06_commit_reuses_fixed_snapshot_during_fenced_verification(
    tmp_path: Path,
) -> None:
    """The writer-side verifier must not fold B06 a second time."""

    stack = _stack(tmp_path / "fixed-b06-snapshot")
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-fixed-b06-snapshot",
            requested=_limits(wall_time_ms=1),
            caller_idempotency_key="reserve-fixed-b06-snapshot",
        )
    )

    reader = _ReaderForbiddenDuringWriter(stack.verifier._reader)
    stack.verifier._reader = reader
    stack.governor._writer = _WriterWithB06ReadGuard(stack.leases, reader)

    dispatch = _dispatch(stack, reservation, "effect-fixed-b06-snapshot")

    assert dispatch.reservation_id == reservation.reservation_id
    assert reader.forbidden_calls == 0


def test_b06_known_commit_returns_without_recovery_reread(tmp_path: Path) -> None:
    stack = _stack(tmp_path / "known-commit-no-recovery")
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-known-commit-no-recovery",
            requested=_limits(wall_time_ms=1),
            caller_idempotency_key="reserve-known-commit-no-recovery",
        )
    )
    reader = _ReaderForbiddenDuringWriter(stack.verifier._reader)
    stack.verifier._reader = reader
    stack.governor._reader = reader
    stack.governor._writer = _WriterForbidsReadsAfterKnownCommit(
        stack.leases, reader
    )

    dispatch = _dispatch(stack, reservation, "effect-known-commit-no-recovery")

    assert dispatch.reservation_id == reservation.reservation_id
    assert reader.forbid
    assert reader.forbidden_calls == 0


def test_b06_live_projection_ignores_unrelated_head_without_decoding_prefix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    stack = _stack(tmp_path / "b06-unrelated-head")
    reader = _IncrementalBudgetReader(stack.lifecycle)
    stack.governor._reader = reader
    stack.verifier._reader = reader
    before = stack.governor.read_state(stack.execution_id)
    decoded_event_ids: list[str] = []
    original_decode = B06EventCodec.decode_record

    def counted_decode(self, record):
        decoded_event_ids.append(record.event_id)
        return original_decode(self, record)

    monkeypatch.setattr(B06EventCodec, "decode_record", counted_decode)
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = view.current_session
    assert session is not None
    assert session.lease_id is not None
    assert session.lease_owner_ref is not None
    assert session.lease_deadline_unix_ms is not None
    fence = LeaseFence(
        task_execution_id=view.execution_id,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
        generation=session.generation,
        ledger_sequence=view.head_sequence,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
    )
    stack.leases.apply_fenced_domain_mutation(
        stack.execution_id,
        expected_head_transaction_sha256=view.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref=session.lease_owner_ref,
        command_id="test-unrelated-plan-head",
        proposal=PerTaskMutationProposal(
            authority_ref="test.plan",
            operation="set-current-plan",
            current_plan_revision_id="plan-2",
            occurred_at_unix_ms=NOW,
        ),
        observed_wall_clock_unix_ms=NOW,
    )

    after = stack.governor.read_state(stack.execution_id)

    assert after == before
    assert decoded_event_ids == []


def test_b06_live_projection_and_verifier_decode_only_new_suffix(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    stack = _stack(tmp_path / "b06-suffix-only")
    reader = _IncrementalBudgetReader(stack.lifecycle)
    stack.governor._reader = reader
    stack.verifier._reader = reader
    before = stack.governor.read_state(stack.execution_id)
    prior_event_ids = {
        item.event_id
        for item in stack.lifecycle.read_domain_events(
            stack.execution_id, event_types=None
        ).events
        if item.event_type.startswith("b06.")
    }
    decoded_event_ids: list[str] = []
    decoded_candidates = []
    original_decode = B06EventCodec.decode_record

    def counted_decode(self, record):
        decoded_event_ids.append(record.event_id)
        if record.event_id.startswith("b06-verify-"):
            decoded_candidates.append(record)
        return original_decode(self, record)

    monkeypatch.setattr(B06EventCodec, "decode_record", counted_decode)
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-b06-suffix-only",
            requested=_limits(wall_time_ms=1),
            caller_idempotency_key="reserve-b06-suffix-only",
        )
    )
    _dispatch(stack, reservation, "effect-b06-suffix-only")
    assessment = _record_progress(stack, _observation(stack, "b06-suffix-only"))
    cumulative_usage = _usage(wall_time_ms=1)
    usage = stack.governor.record_usage(
        UsageAccountingRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=reservation.reservation_id,
            observation_ref="usage-observation-b06-suffix-only",
            cumulative_usage=cumulative_usage,
            usage_receipt_ref="usage-b06-suffix-only",
            caller_idempotency_key="usage-b06-suffix-only",
        )
    )
    settlement = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=reservation.reservation_id,
            settlement_ref="settlement-b06-suffix-only",
            disposition=(
                SettlementDisposition.SUCCEEDED
                if assessment.factual_progress
                else SettlementDisposition.EXECUTED_NO_EFFECT
            ),
            cumulative_usage=cumulative_usage,
            usage_receipt_ref="usage-settlement-b06-suffix-only",
            progress_assessment_ref=assessment.assessment_id,
            caller_idempotency_key="settlement-b06-suffix-only",
        )
    )
    after = stack.governor.read_state(stack.execution_id)

    assert decoded_event_ids
    assert decoded_candidates
    assert len({id(record) for record in decoded_candidates}) == len(decoded_candidates)
    assert prior_event_ids.isdisjoint(decoded_event_ids)
    assert before.reservation(reservation.reservation_id) is None
    snapshot = after.reservation(reservation.reservation_id)
    assert snapshot is not None
    assert usage.known_delta.wall_time_ms == 1
    assert settlement.terminal_state is ReservationTerminalState.SETTLED
    assert snapshot.terminal_state is ReservationTerminalState.SETTLED
    assert after.total_known_consumed.wall_time_ms == 1
    assert after.aggregate_revision > before.aggregate_revision

    # Preserve the suffix-only assertion above, then independently rebuild the
    # same durable B06 stream without the live cursor.
    monkeypatch.setattr(B06EventCodec, "decode_record", original_decode)
    stream = stack.lifecycle.read_domain_events(stack.execution_id, event_types=None)
    cold_fold = stack.codec.fold(
        DomainEventView.model_construct(
            execution_id=stream.execution_id,
            head_sequence=stream.head_sequence,
            head_transaction_sha256=stream.head_transaction_sha256,
            generation=stream.generation,
            events=tuple(
                item for item in stream.events if item.event_type.startswith("b06.")
            ),
        )
    )
    cold = BudgetLedgerProjector().project(cold_fold)

    assert after == cold


def test_b06_replay_scope_rejects_foreign_view_proposal_and_verifier(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path / "b06-scope-mismatch")
    view, fold, state, _basis, _fence = stack.governor._snapshot(
        stack.execution_id
    )
    policy = stack.governor._policy_resolver.resolve_policy(
        execution_id=stack.execution_id,
        main_agent_owner_sha256=canonical_sha256(view.main_agent.identity.as_ref()),
    )
    assert policy is not None
    proposal = PerTaskMutationProposal(
        authority_ref=TEST_B06_AUTHORITY_REF,
        operation="scope-probe",
        current_plan_revision_id=view.task_execution.current_plan_revision_id,
        occurred_at_unix_ms=NOW,
    )
    foreign_verifier = B06DomainVerifier(
        reader=stack.verifier._reader,
        codec=stack.codec,
        projector=stack.governor._projector,
        policy_resolver=stack.governor._policy_resolver,
        authority_ref=TEST_B06_AUTHORITY_REF,
        _allow_nonproduction_step_binding=True,
    )
    wrong_view = view.model_copy(update={"head_sequence": view.head_sequence + 1})
    wrong_proposal = proposal.model_copy(update={"operation": "scope-probe-other"})

    with stack.verifier._record_verification_scope(
        view, fold, state, policy
    ) as scope:
        scope.freeze(proposal)
        assert scope.accepts(verifier=stack.verifier, proposal=proposal, view=view)
        assert not scope.accepts(
            verifier=stack.verifier, proposal=wrong_proposal, view=view
        )
        assert not scope.accepts(
            verifier=stack.verifier, proposal=proposal, view=wrong_view
        )
        assert not scope.accepts(
            verifier=foreign_verifier, proposal=proposal, view=view
        )


def _observation(
    stack: _Stack,
    observation_id: str,
    *,
    failure: ProgressFailureClass = ProgressFailureClass.NONE,
    technical_success: bool = True,
    executed: bool | None = True,
    outcome_known: bool = True,
    page: str | None = None,
    evidence: ArtifactRef | None = None,
    unresolved_after: tuple[str, ...] = (),
    step_id: str | None = None,
    plan_item_id: str = "item-progress",
    attempt_ref: str | None = None,
) -> ProgressObservation:
    return ProgressObservation(
        observation_id=observation_id,
        execution_id=stack.execution_id,
        generation=stack.lifecycle.read_lifecycle_view(stack.execution_id).generation,
        step_id=step_id or f"step-{observation_id}",
        plan_item_id=plan_item_id,
        attempt_ref=attempt_ref or f"attempt-{observation_id}",
        query_intent="Verify the current plan item.",
        normalized_query_cluster=f"cluster-{observation_id}",
        source_digests=(),
        page_content_digests=(_sha(page),) if page is not None else (),
        evidence_coverage_refs=("criterion-1",) if evidence is not None else (),
        conflict_refs=(),
        unresolved_before=(),
        unresolved_after=unresolved_after,
        verified_evidence_refs=(evidence,) if evidence is not None else (),
        failure_class=failure,
        technical_success=technical_success,
        executed=executed,
        outcome_known=outcome_known,
        receipt_ref=f"receipt-{observation_id}",
        observed_at_unix_ms=NOW,
        verified_by_controller=True,
    )


def _record_progress(stack: _Stack, observation: ProgressObservation):
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    return stack.governor.record_progress_observation(
        ProgressObservationRequest(
            binding=binding_from_view(view),
            observation=observation,
            caller_idempotency_key=observation.observation_id,
        )
    )


def _settle_step_assessment(
    stack: _Stack,
    *,
    reservation,
    observation: ProgressObservation,
    assessment,
    suffix: str,
):
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        reservation.reservation_id
    )
    assert snapshot is not None
    if snapshot.dispatch is None:
        _dispatch(
            stack,
            reservation,
            f"effect-{suffix}",
            step_id=observation.step_id,
            plan_item_id=observation.plan_item_id,
            attempt_ref=observation.attempt_ref,
        )
    disposition = (
        SettlementDisposition.SUCCEEDED
        if assessment.factual_progress
        else SettlementDisposition.EXECUTED_NO_EFFECT
    )
    stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=reservation.reservation_id,
            settlement_ref=f"settlement-{suffix}",
            disposition=disposition,
            cumulative_usage=_usage(input_tokens=1, total_tokens=1),
            usage_receipt_ref=f"usage-{suffix}",
            progress_assessment_ref=assessment.assessment_id,
            caller_idempotency_key=f"settle-{suffix}",
        )
    )
    return stack.governor.bind_step_settlement(
        execution_id=stack.execution_id,
        step_id=observation.step_id,
        plan_item_id=observation.plan_item_id,
        reservation_id=reservation.reservation_id,
        progress_assessment_ref=assessment.assessment_id,
        progress_assessment_sha256=assessment.assessment_sha256,
    )


def _continuation_request(
    stack: _Stack,
    continuation: ContinuationProposal,
    settlement,
) -> ContinuationBudgetRequest:
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = view.current_session
    assert session is not None and session.lease_id is not None
    return ContinuationBudgetRequest(
        execution_id=stack.execution_id,
        generation=view.generation,
        b04_head_sequence=view.head_sequence,
        b04_head_transaction_sha256=view.head_transaction_sha256,
        session_id=session.session_id,
        lease_id=session.lease_id,
        step_id=settlement.step_id,
        plan_item_id=settlement.plan_item_id,
        predecessor_plan_revision_id="plan-1",
        predecessor_plan_sha256=canonical_sha256(
            {"plan_revision_id": "plan-1", "revision": 1}
        ),
        predecessor_plan_revision=1,
        settlement=settlement,
        continuation=continuation,
    )


def test_attempt_soft_capacity_refusal_is_durable_and_exactly_replayed(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    state = stack.governor.read_state(stack.execution_id)
    assert state.envelope is not None
    requested = _limits(wall_time_ms=state.soft_remaining.wall_time_ms + 1)
    assert requested.wall_time_ms <= state.root_remaining.wall_time_ms.value
    request = AttemptReservationRequest(
        binding=binding_from_view(view),
        reserved_by=_owner(stack),
        consumer=_owner(stack),
        attempt_id="attempt-soft-capacity-refusal",
        requested=requested,
        caller_idempotency_key="attempt-soft-capacity-refusal",
    )

    with pytest.raises(B06AttemptReservationRejectedError) as first_error:
        stack.governor.reserve_attempt(request)
    first = first_error.value.failure
    assert first.reason is AttemptReservationFailureReason.INSUFFICIENT_SOFT_TRANCHE
    refused_state = stack.governor.read_state(stack.execution_id)
    assert refused_state.attempt_reservation_failures == (first,)
    assert all(
        item.reservation.subject_ref != request.attempt_id
        for item in refused_state.reservations
    )

    # Replay uses the committed decision, not the now-stale B04 predecessor.
    with pytest.raises(B06AttemptReservationRejectedError) as replay_error:
        stack.governor.reserve_attempt(request)
    assert replay_error.value.failure == first

    changed = request.model_copy(
        update={
            "requested": _limits(
                wall_time_ms=requested.wall_time_ms + 1,
            )
        }
    )
    with pytest.raises(B06ConflictError):
        stack.governor.reserve_attempt(changed)


def test_tool_profile_must_fit_soft_grants_and_binds_every_task_attempt(
    tmp_path: Path,
) -> None:
    profile = ToolAttemptReservationProfile.create(
        profile_ref="budget-profile:tool:test.v1",
        descriptor_ref="tool:test",
        descriptor_sha256="1" * 64,
        cost_class_ref="cost:test",
        rate_scope_ref="rate:test",
        retry_policy_ref="retry:test",
        timeout_ms=1_000,
        reservation=_limits(
            wall_time_ms=1_000,
            active_time_ms=1_000,
            tool_cost_units=1,
        ),
    )
    base = _policy()

    def policy_with(
        continuation: BudgetLimitVector,
        *,
        initial: BudgetLimitVector | None = None,
    ) -> BudgetPolicySnapshot:
        return BudgetPolicySnapshot.create(
            policy_ref="policy:test-tool-authority",
            settings_revision=base.settings_revision,
            admission_task_settings_sha256=(
                base.admission_task_settings_sha256
            ),
            hard_limits=base.hard_limits,
            initial_soft_tranche=initial or base.initial_soft_tranche,
            maximum_step_attempt_reservation=(
                base.maximum_step_attempt_reservation
            ),
            maximum_continuation_tranche=continuation,
            closure_tranche=base.closure_tranche,
            minimum_marginal_value_bps=base.minimum_marginal_value_bps,
            soft_warning_remaining_bps=base.soft_warning_remaining_bps,
            fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
            management_tool_registry_sha256="2" * 64,
            tool_attempt_profiles=(profile,),
        )

    with pytest.raises(
        ValueError,
        match="cannot fit a continuation soft tranche",
    ):
        policy_with(
            _limits(
                wall_time_ms=1_000,
                active_time_ms=1_000,
            )
        )

    with pytest.raises(
        ValueError,
        match="cannot fit the initial soft tranche",
    ):
        policy_with(
            base.maximum_continuation_tranche,
            initial=_limits(
                wall_time_ms=1_000,
                active_time_ms=1_000,
            ),
        )

    stack = _stack(
        tmp_path,
        policy=policy_with(base.maximum_continuation_tranche),
    )
    request = AttemptReservationRequest(
        binding=binding_from_view(
            stack.lifecycle.read_lifecycle_view(stack.execution_id)
        ),
        reserved_by=_owner(stack),
        consumer=_owner(stack),
        attempt_id="attempt-without-frozen-tool-authority",
        requested=profile.reservation,
        caller_idempotency_key="attempt-without-frozen-tool-authority",
    )

    with pytest.raises(
        B06ConflictError,
        match="Task-frozen Tool profile",
    ):
        stack.governor.reserve_attempt(request)
    assert stack.governor.read_state(
        stack.execution_id
    ).attempt_reservation_failures == ()

    generic_stack = _stack(tmp_path / "generic-attempt")
    generic = generic_stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                generic_stack.lifecycle.read_lifecycle_view(
                    generic_stack.execution_id
                )
            ),
            reserved_by=_owner(generic_stack),
            consumer=_owner(generic_stack),
            attempt_id="attempt-generic-without-tool-profiles",
            requested=_limits(wall_time_ms=1, active_time_ms=1),
            caller_idempotency_key="attempt-generic-without-tool-profiles",
        )
    )
    assert generic.subject_ref == "attempt-generic-without-tool-profiles"


def test_known_tool_attempt_overage_is_truthfully_settled_and_atomically_fused(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-known-overage",
            requested=_limits(
                wall_time_ms=10,
                active_time_ms=10,
                tool_cost_units=1,
            ),
            caller_idempotency_key="attempt-known-overage",
        )
    )
    _dispatch(stack, reservation, "effect-known-overage")
    settlement = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=reservation.reservation_id,
            settlement_ref="settlement-known-overage",
            disposition=SettlementDisposition.SUCCEEDED,
            cumulative_usage=_usage(
                wall_time_ms=10,
                active_time_ms=10,
                tool_cost_units=2,
            ),
            usage_receipt_ref="usage-known-overage",
            caller_idempotency_key="settlement-known-overage",
        )
    )
    assert settlement.reservation_overage_dimensions == ("tool_cost_units",)
    state = stack.governor.read_state(stack.execution_id)
    assert state.total_known_consumed.tool_cost_units == 2
    assert state.mode is BudgetMode.FUSED
    assert state.fuse is not None
    assert state.fuse.triggering_dimensions == ("tool_cost_units",)
    snapshot = state.reservation(reservation.reservation_id)
    assert snapshot is not None
    assert snapshot.terminal_state is ReservationTerminalState.SETTLED


def test_root_policy_authority_response_loss_codec_and_generation_persistence(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path, lose_first_response=True)
    state = stack.governor.read_state(stack.execution_id)
    assert state.envelope is not None
    assert state.aggregate_revision == 1

    payload = state.envelope.policy.model_dump(mode="python")
    payload["model_hard_override"] = 1
    with pytest.raises(ValidationError):
        BudgetPolicySnapshot.model_validate(payload)

    child_identity = AgentIdentity(
        agent_authority_namespace=_owner(stack).identity.agent_authority_namespace,
        agent_id="sirius@20260824T071530123457Z-000000",
        agent_kind=AgentKind.CHILD,
        english_name_key="sirius",
        durable_hlc_time="20260824T071530123457Z-000000",
    )
    child_owner = AgentExecutionOwner(
        task_execution_id=stack.execution_id,
        identity=child_identity,
        parent_main_agent=_owner(stack).identity.as_ref(),
        assignment_id="assignment-1",
    )
    with pytest.raises(ValidationError):
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=child_owner,
            consumer=child_owner,
            attempt_id="attempt-child",
            requested=_limits(wall_time_ms=1),
            caller_idempotency_key="child-cannot-reserve-root",
        )

    measured = MeasuredBudgetVector.from_known(
        input_tokens=2,
        output_tokens=1,
        total_tokens=3,
    )
    assert measured.model_cost_microunits.state is MeasurementState.UNKNOWN
    with pytest.raises(ValidationError):
        MeasuredBudgetVector.known_zero(
            input_tokens=2,
            output_tokens=1,
            total_tokens=4,
        )

    provider_observation = MeasuredBudgetVector.from_provider_observation(
        physically_started=True,
        wall_time_ms=1,
    )
    assert provider_observation.unreported_dimensions() == (
        "input_tokens",
        "output_tokens",
        "context_resident_tokens",
        "total_tokens",
        "model_cost_microunits",
    )
    preserved = add_known_usage(provider_observation, database_write_bytes=7)
    assert preserved.unreported_dimensions() == (
        "input_tokens",
        "output_tokens",
        "context_resident_tokens",
        "total_tokens",
        "model_cost_microunits",
    )
    assert preserved.database_write_bytes.state is MeasurementState.UNKNOWN
    with pytest.raises(ValidationError, match="provider-observation dimensions"):
        provider_observation.model_copy(
            update={"artifact_bytes": BudgetMeasurement.unreported()}
        )
    remaining_payload = RemainingBudgetVector.known_zero().model_dump(mode="python")
    remaining_payload["input_tokens"] = BudgetMeasurement.unreported()
    with pytest.raises(ValidationError, match="Extra inputs are not permitted"):
        RemainingBudgetVector.model_validate(remaining_payload)

    valid_attempt = AttemptReservationRequest(
        binding=binding_from_view(
            stack.lifecycle.read_lifecycle_view(stack.execution_id)
        ),
        reserved_by=_owner(stack),
        consumer=_owner(stack),
        attempt_id="attempt-no-injection",
        requested=_limits(wall_time_ms=1),
        caller_idempotency_key="attempt-no-injection",
    )
    injected = valid_attempt.model_dump(mode="python")
    injected["hard_envelope_override"] = _limits(
        wall_time_ms=999_999,
    )
    with pytest.raises(ValidationError):
        AttemptReservationRequest.model_validate(injected)
    stream = stack.lifecycle.read_domain_events(stack.execution_id, event_types=None)
    root_record = next(
        item for item in stream.events if item.event_type.startswith("b06.")
    )
    corrupt_payload = json.loads(root_record.model_dump_json())
    corrupt_payload["payload"]["schema_version"] = "9.9"
    corrupt = type(root_record).model_validate_json(json.dumps(corrupt_payload))
    with pytest.raises(B06CorruptionError):
        stack.codec.decode_record(corrupt)

    billed = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-before-new-generation",
            requested=_limits(wall_time_ms=4),
            caller_idempotency_key="reserve-before-new-generation",
        )
    )
    _dispatch(stack, billed, "effect-before-new-generation")
    stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=billed.reservation_id,
            settlement_ref="settlement-before-new-generation",
            disposition=SettlementDisposition.SUCCEEDED,
            cumulative_usage=_usage(input_tokens=2, total_tokens=2, wall_time_ms=2),
            usage_receipt_ref="usage-before-new-generation",
            caller_idempotency_key="settlement-before-new-generation",
        )
    )
    delayed = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-dispatch-receipt-before-restart",
            requested=_limits(wall_time_ms=3),
            caller_idempotency_key="reserve-dispatch-receipt-before-restart",
        )
    )
    delayed_view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    stack.dispatch_verifier.bind(
        effect_ref="effect-authorized-before-restart",
        reservation_id=delayed.reservation_id,
        effect_kind="provider",
        started_sequence=delayed_view.head_sequence,
        step_id="step-dispatch-receipt-before-restart",
        plan_item_id="item-progress",
        attempt_ref=delayed.subject_ref,
        authorized_generation=delayed_view.generation,
    )

    before = stack.governor.read_state(stack.execution_id)
    assert before.total_known_consumed.wall_time_ms == 2
    stale_step_request = _step_request(
        stack,
        "item-stale-generation",
        exact=10,
        effective=20,
        digest_character="f",
    )
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = view.current_session
    assert session is not None and session.lease_deadline_unix_ms is not None
    stack.leases.takeover_expired(
        stack.execution_id,
        lease_owner_ref="worker-2",
        observed_wall_clock_unix_ms=session.lease_deadline_unix_ms,
    )
    after = stack.governor.read_state(stack.execution_id)
    assert after.generation == before.generation + 1
    assert after.envelope == before.envelope
    assert after.total_known_consumed == before.total_known_consumed
    assert stack.governor.initialize_root(stack.execution_id) == before.envelope
    with pytest.raises(B06ConflictError):
        stack.governor.grant_step(stale_step_request)
    delayed_dispatch = stack.governor.record_dispatch(
        DispatchAccountingRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=delayed.reservation_id,
            effect_authorization_receipt_ref="effect-authorized-before-restart",
            caller_idempotency_key="dispatch-authorized-before-restart",
        )
    )
    assert delayed_dispatch.binding_verification.authorized_generation == (
        before.generation
    )
    stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=delayed.reservation_id,
            settlement_ref="settle-authorized-before-restart",
            disposition=SettlementDisposition.SUCCEEDED,
            cumulative_usage=_usage(input_tokens=1, total_tokens=1, wall_time_ms=1),
            usage_receipt_ref="usage-authorized-before-restart",
            caller_idempotency_key="settle-authorized-before-restart",
        )
    )
    assert (
        stack.governor.read_state(stack.execution_id).total_known_consumed.wall_time_ms
        == 3
    )

    dormant = BudgetGovernor(
        reader=stack.lifecycle,
        writer=stack.leases,
        codec=stack.codec,
        projector=None,
        policy_resolver=StaticBudgetPolicyResolver(_policy()),
        production_verifier=None,
        clock=lambda: NOW,
    )
    with pytest.raises(B06DormantError):
        dormant.initialize_root(stack.execution_id)


def test_step_grant_does_not_reserve_provider_observation_dimensions(
    tmp_path: Path,
) -> None:
    projected = framework_only_step_reservation_limits(
        BudgetLimitVector.from_overrides(
            wall_time_ms=321,
            artifact_bytes=654,
        )
    )
    assert projected.wall_time_ms == 321
    assert projected.artifact_bytes == 654
    assert set(projected.model_dump(mode="json")) == {
        "schema_version",
        *FRAMEWORK_BUDGET_DIMENSIONS,
    }

    stack = _stack(tmp_path)
    request = _step_request(
        stack, "item-provider-observation-free", exact=80, effective=100,
        digest_character="0",
    )

    grant = stack.governor.grant_step(request)

    assert grant.allows_step_execution
    assert grant.granted_input_tokens == request.effective_input_limit_tokens
    assert grant.reservation_limits is not None
    assert set(grant.reservation_limits.model_dump(mode="json")) == {
        "schema_version",
        *FRAMEWORK_BUDGET_DIMENSIONS,
    }
    hostile = grant.model_dump(mode="json")
    hostile["reservation_limits"]["output_tokens"] = 1
    hostile["grant_sha256"] = canonical_sha256(
        {key: value for key, value in hostile.items() if key != "grant_sha256"}
    )
    with pytest.raises(ValidationError, match="Extra inputs are not permitted"):
        type(grant).model_validate_json(canonical_json_bytes(hostile))


def test_step_exact_binding_soft_decisions_continuation_replay_and_closure(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    approved_request = _step_request(
        stack, "item-approved", exact=80, effective=100, digest_character="1"
    )
    approved = stack.governor.grant_step(approved_request)
    assert approved.allows_step_execution and approved.granted_input_tokens == 100
    assert stack.governor.grant_step(approved_request) == approved
    assert (
        stack.governor.durable_step_grant(
            execution_id=stack.execution_id,
            generation=approved_request.generation,
            plan_revision_id=approved_request.plan_revision_id,
            active_plan_item_id=approved_request.active_plan_item_id,
        )
        == approved
    )
    durable = stack.governor.read_state(stack.execution_id).step_decisions[-1]
    assert durable.decision is BudgetDecision.APPROVED
    assert durable.reservation_id is not None
    reservation = stack.governor.read_state(stack.execution_id).reservation(
        durable.reservation_id
    )
    assert reservation is not None
    approved_reservation = reservation.reservation
    assert approved_reservation.reserved.wall_time_ms == 10_000
    assert approved_reservation.reserved.active_time_ms == 8_000

    changed = _step_request(
        stack, "item-approved", exact=80, effective=100, digest_character="2"
    )
    with pytest.raises(B06ConflictError):
        stack.governor.grant_step(changed)

    with pytest.raises(B06ConflictError, match="earlier Step reservation"):
        stack.governor.grant_step(
            _step_request(
                stack, "item-second-active", exact=1, effective=1, digest_character="3"
            )
        )

    closure_observation = _observation(
        stack,
        "no-progress",
        failure=ProgressFailureClass.EMPTY_RESULT,
        step_id="step-current",
        plan_item_id=approved_reservation.subject_ref,
        attempt_ref=f"attempt-{approved_reservation.subject_ref}",
    )
    assessment = _record_progress(
        stack,
        closure_observation,
    )
    closure_settlement = _settle_step_assessment(
        stack,
        reservation=approved_reservation,
        observation=closure_observation,
        assessment=assessment,
        suffix="closure-current-step",
    )
    continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-refuse-1",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=stack.lifecycle.read_lifecycle_view(stack.execution_id).generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(),
        new_evidence=assessment.verified_evidence_refs,
        unresolved_questions=("No new evidence was found.",),
        failure_class=ProposalFailureClass.ZERO_PROGRESS,
        next_actions=("Close the already-started Step.",),
        requested_tranche=BudgetVector(wall_time_ms=50),
        child_allocations=(),
        stop_conditions=("Stop after bounded closure.",),
        submitted_at_unix_ms=NOW,
    )
    continuation_request = _continuation_request(
        stack, continuation, closure_settlement
    )
    closure_decision = stack.governor.review_continuation(continuation_request)
    assert not closure_decision.continuation_authorized
    assert closure_decision.step_closure_authorized
    assert stack.governor.review_continuation(continuation_request) == closure_decision
    state = stack.governor.read_state(stack.execution_id)
    durable_closure = state.continuation_decisions[-1]
    assert durable_closure.decision is BudgetDecision.REFUSED
    assert durable_closure.closure_step_id == assessment.step_id
    assert state.mode is BudgetMode.CLOSURE_ONLY

    after_closure_request = _step_request(
        stack,
        "item-after-closure",
        exact=10,
        effective=20,
        digest_character="5",
    )
    refused_after_closure = stack.governor.grant_step(after_closure_request)
    assert not refused_after_closure.allows_step_execution
    assert refused_after_closure.decision is BudgetDecision.REFUSED
    assert refused_after_closure.granted_input_tokens == 0
    assert refused_after_closure.reservation_id is None
    assert stack.governor.grant_step(after_closure_request) == refused_after_closure
    assert (
        stack.governor.durable_step_grant(
            execution_id=stack.execution_id,
            generation=after_closure_request.generation,
            plan_revision_id=after_closure_request.plan_revision_id,
            active_plan_item_id=after_closure_request.active_plan_item_id,
        )
        == refused_after_closure
    )


def test_step_route_policy_revision_mismatch_fails_before_any_grant(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    before = stack.governor.read_state(stack.execution_id)
    binding = stack.verifier._step_binding_verifier
    assert isinstance(binding, _StepBindingVerifier)
    binding.route_settings_revision = _policy().settings_revision + 1

    with pytest.raises(B06ConflictError, match="Task settings authority differs"):
        stack.governor.grant_step(
            _step_request(
                stack,
                "item-settings-mismatch",
                exact=20,
                effective=40,
                digest_character="a",
            )
        )

    after = stack.governor.read_state(stack.execution_id)
    assert after == before
    assert after.step_decisions == ()
    assert after.reservations == ()


def test_unprepared_dispatched_step_is_typed_unknown_and_never_zero_settled(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    request = _step_request(
        stack,
        "item-unprepared-dispatched",
        exact=20,
        effective=40,
        digest_character="b",
    )
    grant = stack.governor.grant_step(request)
    assert grant.reservation_id is not None
    state = stack.governor.read_state(stack.execution_id)
    snapshot = state.reservation(grant.reservation_id)
    assert snapshot is not None
    _dispatch(stack, snapshot.reservation, "effect-unprepared-dispatched")
    root_with_liability = stack.governor.read_state(stack.execution_id).root_remaining

    incomplete = stack.governor.incomplete_step_grant(
        execution_id=stack.execution_id,
        generation=request.generation,
        plan_revision_id=request.plan_revision_id,
        active_plan_item_id=request.active_plan_item_id,
    )
    assert incomplete is not None
    assert incomplete.state is IncompleteStepGrantState.UNKNOWN_LIABILITY
    assert incomplete.settlement_ref is None
    assert incomplete.settlement_sha256 is None
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = view.current_session
    assert session is not None and session.lease_id is not None
    with pytest.raises(B06ConflictError, match="effect/usage facts"):
        stack.governor.settle_unprepared_step_grant(
            UnpreparedStepGrantSettlementRequest(
                execution_id=stack.execution_id,
                generation=view.generation,
                b04_head_sequence=view.head_sequence,
                b04_head_transaction_sha256=view.head_transaction_sha256,
                session_id=session.session_id,
                lease_id=session.lease_id,
                grant=grant,
                settlement_ref="settlement-unprepared-dispatched",
            )
        )
    retained = stack.governor.read_state(stack.execution_id)
    retained_snapshot = retained.reservation(grant.reservation_id)
    assert retained.root_remaining == root_with_liability
    assert retained_snapshot is not None
    assert retained_snapshot.terminal_state is ReservationTerminalState.ACTIVE
    assert retained_snapshot.retained_liability == retained_snapshot.reservation.reserved


def test_raw_b04_second_step_grant_is_rejected_by_verifier_and_projector(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    first = stack.governor.grant_step(
        _step_request(
            stack,
            "item-first-active",
            exact=20,
            effective=40,
            digest_character="c",
        )
    )
    assert first.reservation_id is not None
    strict_before = stack.governor.read_state(stack.execution_id)

    unsafe_projector = _HideActiveStepProjector()
    unsafe_verifier = B06DomainVerifier(
        reader=stack.lifecycle,
        codec=stack.codec,
        projector=unsafe_projector,
        policy_resolver=StaticBudgetPolicyResolver(_policy()),
        step_binding_verifier=_StepBindingVerifier(),
        authority_ref=TEST_B06_AUTHORITY_REF,
        _allow_nonproduction_step_binding=True,
    )
    capture = _CaptureProposalWriter()
    unsafe_governor = BudgetGovernor(
        reader=stack.lifecycle,
        writer=capture,
        codec=stack.codec,
        projector=unsafe_projector,
        policy_resolver=StaticBudgetPolicyResolver(_policy()),
        production_verifier=unsafe_verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    with pytest.raises(RuntimeError, match="captured raw B04 proposal"):
        unsafe_governor.grant_step(
            _step_request(
                stack,
                "item-forged-second",
                exact=20,
                effective=40,
                digest_character="d",
            )
        )
    proposal = capture.proposal
    assert proposal is not None and len(proposal.facts) == 1
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assert not stack.verifier(proposal, view)

    stream = stack.lifecycle.read_domain_events(stack.execution_id, event_types=None)
    existing = tuple(
        event for event in stream.events if event.event_type.startswith("b06.")
    )
    fact = proposal.facts[0]
    appended = DomainEventRecord(
        transaction_sequence=view.head_sequence + 1,
        transaction_sha256="0" * 64,
        generation=view.generation,
        event_index=0,
        event_id="test:raw-second-step-grant",
        event_type=fact.event_type,
        payload=json.loads(canonical_json_bytes(fact.payload)),
        payload_sha256=canonical_sha256(fact.payload),
        artifact_refs=fact.artifact_refs,
        occurred_at_unix_ms=NOW,
    )
    combined = stack.codec.fold(
        DomainEventView(
            execution_id=stack.execution_id,
            head_sequence=view.head_sequence + 1,
            head_transaction_sha256="0" * 64,
            generation=view.generation,
            events=existing + (appended,),
        )
    )
    with pytest.raises(B06CorruptionError, match="multiple active Step"):
        BudgetLedgerProjector().project(combined)

    session = view.current_session
    assert (
        session is not None
        and session.lease_id is not None
        and session.lease_owner_ref is not None
        and session.lease_deadline_unix_ms is not None
    )
    fence = LeaseFence(
        task_execution_id=stack.execution_id,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
        generation=view.generation,
        ledger_sequence=view.head_sequence,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
    )
    with pytest.raises(LifecycleAuthorizationError):
        stack.leases.apply_fenced_domain_mutation(
            stack.execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref=session.lease_owner_ref,
            command_id=str(fact.payload["command_id"]),
            proposal=proposal,
            observed_wall_clock_unix_ms=NOW,
        )
    assert stack.governor.read_state(stack.execution_id) == strict_before


@pytest.mark.parametrize(
    "tamper",
    ("decision_ref", "logical_key", "reservation_id", "command_id"),
)
def test_step_grant_deterministic_identity_is_recomputed_by_both_domains(
    tmp_path: Path,
    tamper: str,
) -> None:
    stack = _stack(tmp_path / tamper)
    capture = _CaptureProposalWriter()
    capture_governor = BudgetGovernor(
        reader=stack.lifecycle,
        writer=capture,
        codec=stack.codec,
        projector=BudgetLedgerProjector(),
        policy_resolver=StaticBudgetPolicyResolver(_policy()),
        production_verifier=stack.verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    with pytest.raises(RuntimeError, match="captured raw B04 proposal"):
        capture_governor.grant_step(
            _step_request(
                stack,
                "item-deterministic-identity",
                exact=20,
                effective=40,
                digest_character="e",
            )
        )
    proposal = capture.proposal
    assert proposal is not None and len(proposal.facts) == 1
    raw_fact = proposal.facts[0]
    raw_body = StepGrantEventData.model_validate_json(
        canonical_json_bytes(raw_fact.payload["body"])
    )
    assert raw_body.reservation is not None
    reservation = raw_body.reservation
    decision_values = raw_body.decision.model_dump(exclude={"decision_sha256"})
    decision_payload = raw_body.decision.model_dump(
        mode="json", exclude={"decision_sha256"}
    )
    if tamper == "decision_ref":
        decision_values["decision_ref"] = "b06-step-decision-forged"
        decision_payload["decision_ref"] = "b06-step-decision-forged"
    elif tamper == "logical_key":
        decision_values["logical_step_key"] = "b06-step-key-forged"
        decision_values["idempotency_key"] = "b06-step-key-forged"
        decision_payload["logical_step_key"] = "b06-step-key-forged"
        decision_payload["idempotency_key"] = "b06-step-key-forged"
    elif tamper == "reservation_id":
        reservation_values = reservation.model_dump(exclude={"reservation_sha256"})
        reservation_payload = reservation.model_dump(
            mode="json", exclude={"reservation_sha256"}
        )
        reservation_values["reservation_id"] = "b06-step-reservation-forged"
        reservation_payload["reservation_id"] = "b06-step-reservation-forged"
        reservation = BudgetReservation(
            **reservation_values,
            reservation_sha256=canonical_sha256(reservation_payload),
        )
        decision_values["reservation_id"] = reservation.reservation_id
        decision_payload["reservation_id"] = reservation.reservation_id
    forged_decision = StepGrantDecisionRecord(
        **decision_values,
        decision_sha256=canonical_sha256(decision_payload),
    )
    forged_body = StepGrantEventData(
        decision=forged_decision,
        reservation=reservation,
    )
    command_id = str(raw_fact.payload["command_id"])
    if tamper == "command_id":
        command_id = "b06-command-forged"
    current_view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    forged_fact = stack.codec.make_fact(
        event_type=STEP_GRANT_EVENT,
        body=forged_body,
        command_id=command_id,
        command_payload_sha256=str(raw_fact.payload["command_payload_sha256"]),
        basis=B06EventBasis.model_validate_json(
            canonical_json_bytes(raw_fact.payload["basis"])
        ),
        previous_state=stack.codec.read_fold(stack.lifecycle, stack.execution_id),
    )
    forged_proposal = proposal.model_copy(update={"facts": (forged_fact,)})
    assert not stack.verifier(forged_proposal, current_view)

    stream = stack.lifecycle.read_domain_events(stack.execution_id, event_types=None)
    existing = tuple(
        event for event in stream.events if event.event_type.startswith("b06.")
    )
    appended = DomainEventRecord(
        transaction_sequence=current_view.head_sequence + 1,
        transaction_sha256="0" * 64,
        generation=current_view.generation,
        event_index=0,
        event_id=f"test:forged-step-identity:{tamper}",
        event_type=forged_fact.event_type,
        payload=json.loads(canonical_json_bytes(forged_fact.payload)),
        payload_sha256=canonical_sha256(forged_fact.payload),
        artifact_refs=forged_fact.artifact_refs,
        occurred_at_unix_ms=NOW,
    )
    combined = stack.codec.fold(
        DomainEventView(
            execution_id=stack.execution_id,
            head_sequence=current_view.head_sequence + 1,
            head_transaction_sha256="0" * 64,
            generation=current_view.generation,
            events=existing + (appended,),
        )
    )
    with pytest.raises(B06CorruptionError, match="identity"):
        BudgetLedgerProjector().project(combined)


def test_continuation_retains_existing_tranche_and_preserves_legacy_refusal(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    grant = stack.governor.grant_step(
        _step_request(
            stack, "item-retained", exact=20, effective=40, digest_character="6"
        )
    )
    assert grant.reservation_id is not None
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        grant.reservation_id
    )
    assert snapshot is not None
    observation = _observation(
        stack,
        "retained-no-progress",
        failure=ProgressFailureClass.EMPTY_RESULT,
        step_id="step-retained",
        plan_item_id=snapshot.reservation.subject_ref,
        attempt_ref=f"attempt-{snapshot.reservation.subject_ref}",
    )
    assessment = _record_progress(stack, observation)
    settlement = _settle_step_assessment(
        stack,
        reservation=snapshot.reservation,
        observation=observation,
        assessment=assessment,
        suffix="retained-current-step",
    )
    assert not assessment.factual_progress and assessment.marginal_value_bps == 0
    continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-retained",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=assessment.generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(),
        new_evidence=assessment.verified_evidence_refs,
        unresolved_questions=("The plan item remains unresolved.",),
        failure_class=ProposalFailureClass.ZERO_PROGRESS,
        next_actions=("Review another source within the existing tranche.",),
        requested_tranche=BudgetVector(),
        stop_conditions=("Stop when the existing budget cannot admit a Step.",),
        submitted_at_unix_ms=NOW,
    )
    request = _continuation_request(stack, continuation, settlement)
    before = stack.governor.read_state(stack.execution_id)
    assert before.envelope is not None and before.mode is BudgetMode.ACTIVE
    policy = before.envelope.policy
    root = _limits(
        **{
            field: getattr(before.root_remaining, field).value
            for field in BudgetLimitVector.model_fields
        }
    )
    gate_inputs = {
        "assessment": assessment,
        "requested": continuation.requested_tranche,
        "mode": before.mode,
        "policy": policy,
        "soft": before.soft_remaining,
        "root": root,
    }
    can_retain = BudgetLedgerProjector._continuation_can_retain
    assert can_retain(**gate_inputs)
    for changed in (
        {"soft": BudgetLimitVector.zero()},
        {"soft": before.soft_remaining.model_copy(update={"active_time_ms": 0})},
        {"soft": before.soft_remaining.model_copy(update={"wall_time_ms": 0})},
        {"root": root.model_copy(update={"database_write_bytes": 0})},
        {"root": None},
        {"mode": BudgetMode.FUSED},
        {"mode": BudgetMode.CLOSURE_ONLY},
        {"requested": BudgetVector(wall_time_ms=1)},
        {"requested": BudgetVector(artifact_bytes=1)},
    ):
        assert not can_retain(**(gate_inputs | changed)), changed
    for failure in (
        ProgressFailureClass.CREDENTIAL,
        ProgressFailureClass.POLICY_REJECTED,
        ProgressFailureClass.PERMANENT,
        ProgressFailureClass.PROTOCOL,
        ProgressFailureClass.CANCELLED,
        ProgressFailureClass.OUTCOME_UNKNOWN,
    ):
        values = assessment.model_dump(mode="json", exclude={"assessment_sha256"})
        values["failure_class"] = failure.value
        if failure is ProgressFailureClass.OUTCOME_UNKNOWN:
            values.update(outcome_known=False, disposition="outcome_unknown")
        fatal_assessment = type(assessment).model_validate_json(
            canonical_json_bytes(
                {**values, "assessment_sha256": canonical_sha256(values)}
            )
        )
        assert not can_retain(**(gate_inputs | {"assessment": fatal_assessment}))

    # Capture one legitimate proposal; historical replay below does not write it.
    capture = _CaptureProposalWriter()
    capture_governor = BudgetGovernor(
        reader=stack.lifecycle,
        writer=capture,
        codec=stack.codec,
        projector=BudgetLedgerProjector(),
        policy_resolver=StaticBudgetPolicyResolver(policy),
        production_verifier=stack.verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    with pytest.raises(RuntimeError, match="captured raw B04 proposal"):
        capture_governor.review_continuation(request)
    assert capture.proposal is not None and len(capture.proposal.facts) == 1
    raw_fact = capture.proposal.facts[0]
    captured = ContinuationDecisionEventData.model_validate_json(
        canonical_json_bytes(raw_fact.payload["body"])
    ).decision
    assert captured.decision == "retained"
    previous_fold = stack.codec.read_fold(stack.lifecycle, stack.execution_id)
    previous_view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    stream = stack.lifecycle.read_domain_events(stack.execution_id, event_types=None)

    decision = stack.governor.review_continuation(request)
    assert decision.decision == "retained" and decision.continuation_authorized
    assert decision.step_closure_authorized and decision.closure_step_id == request.step_id
    assert decision.decision_sha256 == captured.decision_sha256
    assert stack.governor.review_continuation(request) == decision
    assert stack.governor.durable_continuation_decision(
        stack.execution_id, continuation.proposal_id
    ) == decision
    after = stack.governor.read_state(stack.execution_id)
    assert after.mode is BudgetMode.ACTIVE
    assert after.soft_remaining == before.soft_remaining
    assert after.root_remaining == before.root_remaining
    assert after.reservations == before.reservations
    assert after.progress_assessments == before.progress_assessments
    assert after.continuation_decisions == (captured,)
    assert captured.granted_tranche.is_zero() and captured.closure_tranche.is_zero()
    retained_request = _step_request(
        stack,
        "item-after-retained",
        exact=policy.maximum_step_attempt_reservation.wall_time_ms + 1,
        effective=300,
        digest_character="7",
    )
    retained_grant = stack.governor.grant_step(retained_request)
    assert retained_grant.decision is BudgetDecision.APPROVED
    assert retained_grant.allows_step_execution
    assert retained_grant.granted_input_tokens == 300
    assert retained_grant.reservation_id is not None
    assert retained_grant.reservation_sha256 is not None
    assert retained_grant.reservation_limits is not None
    assert stack.governor.grant_step(retained_request) == retained_grant

    # The pre-change zero-request REFUSED event retains its original meaning.
    legacy_values = captured.model_dump(mode="json", exclude={"decision_sha256"})
    legacy_values.update(
        decision=BudgetDecision.REFUSED.value,
        closure_tranche=policy.closure_tranche.model_dump(mode="json"),
        soft_remaining_after=policy.closure_tranche.model_dump(mode="json"),
        decision_reason=(
            "continuation value is insufficient or root capacity cannot fund it; "
            "only bounded closure is authorized"
        ),
    )
    legacy = ContinuationDecisionRecord.model_validate_json(
        canonical_json_bytes(
            {**legacy_values, "decision_sha256": canonical_sha256(legacy_values)}
        )
    )
    legacy_body = ContinuationDecisionEventData(decision=legacy)
    legacy_fact = stack.codec.make_fact(
        event_type=CONTINUATION_DECISION_EVENT,
        body=legacy_body,
        command_id=str(raw_fact.payload["command_id"]),
        command_payload_sha256=str(raw_fact.payload["command_payload_sha256"]),
        basis=B06EventBasis.model_validate_json(
            canonical_json_bytes(raw_fact.payload["basis"])
        ),
        previous_state=previous_fold,
        artifact_refs=raw_fact.artifact_refs,
    )
    legacy_event = DomainEventRecord(
        transaction_sequence=previous_view.head_sequence + 1,
        transaction_sha256="0" * 64,
        generation=previous_view.generation,
        event_index=0,
        event_id="test:legacy-zero-request-continuation",
        event_type=legacy_fact.event_type,
        payload=json.loads(canonical_json_bytes(legacy_fact.payload)),
        payload_sha256=canonical_sha256(legacy_fact.payload),
        artifact_refs=legacy_fact.artifact_refs,
        occurred_at_unix_ms=NOW,
    )
    legacy_fold = stack.codec.fold(
        DomainEventView(
            execution_id=stack.execution_id,
            head_sequence=previous_view.head_sequence + 1,
            head_transaction_sha256="0" * 64,
            generation=previous_view.generation,
            events=tuple(
                event for event in stream.events if event.event_type.startswith("b06.")
            ) + (legacy_event,),
        )
    )
    legacy_state = BudgetLedgerProjector().project(legacy_fold)
    assert legacy_state.mode is BudgetMode.CLOSURE_ONLY
    assert legacy_state.soft_remaining == policy.closure_tranche
    assert legacy_state.continuation_decisions == (legacy,)
    assert stack.codec.replay_bodies(
        legacy_fold,
        command_id=str(raw_fact.payload["command_id"]),
        command_payload_sha256=canonical_sha256(request),
    ) == (legacy_body,)
    legacy_response = stack.governor._narrow_progress_decision(legacy)
    assert legacy_response.decision is BudgetDecision.REFUSED
    assert not legacy_response.continuation_authorized
    assert legacy_response.decision_sha256 == legacy.decision_sha256


def test_approved_child_allocations_authorize_their_missing_parent_tranche(
    tmp_path: Path,
) -> None:
    base = _policy()
    policy = BudgetPolicySnapshot.create(
        policy_ref="policy:test-child-continuation",
        settings_revision=base.settings_revision,
        admission_task_settings_sha256=base.admission_task_settings_sha256,
        hard_limits=base.hard_limits,
        initial_soft_tranche=base.initial_soft_tranche.model_copy(
            update={"child_lease_ms": 0}
        ),
        maximum_step_attempt_reservation=base.maximum_step_attempt_reservation,
        maximum_continuation_tranche=base.maximum_continuation_tranche,
        closure_tranche=base.closure_tranche,
        minimum_marginal_value_bps=base.minimum_marginal_value_bps,
        soft_warning_remaining_bps=base.soft_warning_remaining_bps,
        fuse_on_unknown_dimensions=base.fuse_on_unknown_dimensions,
    )
    stack = _stack(tmp_path, policy=policy)
    grant = stack.governor.grant_step(
        _step_request(
            stack,
            "item-child-allocation",
            exact=20,
            effective=40,
            digest_character="c",
        )
    )
    assert grant.reservation_id is not None
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        grant.reservation_id
    )
    assert snapshot is not None
    observation = _observation(
        stack,
        "child-allocation-no-evidence",
        step_id="step-child-allocation",
        plan_item_id=snapshot.reservation.subject_ref,
        attempt_ref=f"attempt-{snapshot.reservation.subject_ref}",
    )
    assessment = _record_progress(stack, observation)
    assert not assessment.factual_progress
    assert assessment.marginal_value_bps == 0
    settlement = _settle_step_assessment(
        stack,
        reservation=snapshot.reservation,
        observation=observation,
        assessment=assessment,
        suffix="child-allocation",
    )

    child_tranche = deterministic_child_tranche_from_step_limit(
        policy.maximum_step_attempt_reservation
    )
    current = stack.governor.read_state(stack.execution_id)
    requested = normalize_child_continuation_request(
        model_requested=BudgetVector(),
        approved_child_tranches=(child_tranche, child_tranche),
        current_soft=current.soft_remaining,
    )
    allocations = tuple(
        ChildAllocationProposal(
            candidate_ref=f"child-{index}",
            objective=f"Complete independent Child objective {index}.",
            completion_contract=AcceptanceContract(
                summary="Return one durable Child result.",
                criteria=("The delegated objective is complete.",),
            ),
            proposed_model_option_ref="model:test-child",
            selection_reason="The work can proceed independently.",
            capability_subset=(),
            requested_tranche=child_tranche,
        )
        for index in (1, 2)
    )
    continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-child-allocation",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=assessment.generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(),
        new_evidence=(),
        unresolved_questions=(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Run both approved Child assignments.",),
        requested_tranche=requested,
        child_allocations=allocations,
        stop_conditions=("Stop after both Child results are reviewed.",),
        submitted_at_unix_ms=NOW,
    )
    decision = stack.governor.review_continuation(
        _continuation_request(stack, continuation, settlement)
    )

    assert decision.continuation_authorized
    assert decision.decision is BudgetDecision.APPROVED
    [durable] = stack.governor.read_state(stack.execution_id).continuation_decisions
    assert durable.closure_tranche.is_zero()
    assert durable.granted_tranche.child_lease_ms == requested.child_lease_ms
    after = stack.governor.read_state(stack.execution_id)
    assert after.mode is BudgetMode.ACTIVE
    assert after.soft_remaining.child_lease_ms >= (
        2 * child_tranche.child_lease_ms
    )


def test_continuation_approved_then_emergency_fuse_is_one_way(tmp_path: Path) -> None:
    stack = _stack(tmp_path)
    first_step_grant = stack.governor.grant_step(
        _step_request(
            stack, "item-progress", exact=20, effective=40, digest_character="6"
        )
    )
    assert first_step_grant.reservation_id is not None
    first_snapshot = stack.governor.read_state(stack.execution_id).reservation(
        first_step_grant.reservation_id
    )
    assert first_snapshot is not None
    evidence = ArtifactRef(
        artifact_ref="artifact-progress",
        sha256=_sha("6"),
        media_type="application/json",
        size_bytes=10,
    )
    first_observation = _observation(stack, "progress", page="7", evidence=evidence)
    assessment = _record_progress(
        stack,
        first_observation,
    )
    first_settlement = _settle_step_assessment(
        stack,
        reservation=first_snapshot.reservation,
        observation=first_observation,
        assessment=assessment,
        suffix="continuation-approved",
    )
    continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-approved-1",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=stack.lifecycle.read_lifecycle_view(stack.execution_id).generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(assessment.plan_item_id,),
        new_evidence=assessment.verified_evidence_refs,
        unresolved_questions=(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Continue with the current durable plan.",),
        requested_tranche=BudgetVector(wall_time_ms=100, active_time_ms=20),
        child_allocations=(),
        stop_conditions=("Stop when acceptance is covered.",),
        submitted_at_unix_ms=NOW,
    )
    continuation_request = _continuation_request(stack, continuation, first_settlement)
    with pytest.raises(ValidationError):
        continuation_request.model_copy(
            update={
                "continuation": continuation.model_copy(
                    update={"plan_revision_id": "future-plan-2"}
                )
            }
        )
    decision = stack.governor.review_continuation(continuation_request)
    assert decision.continuation_authorized
    assert stack.governor.review_continuation(continuation_request) == decision
    assert (
        stack.governor.durable_continuation_decision(
            stack.execution_id, continuation.proposal_id
        ).decision
        is BudgetDecision.APPROVED
    )
    with pytest.raises(B06ConflictError):
        stack.governor.review_continuation(
            continuation_request.model_copy(
                update={
                    "continuation": continuation.model_copy(
                        update={
                            "next_actions": (
                                "Change payload under the same proposal id.",
                            )
                        }
                    )
                }
            )
        )
    with pytest.raises(B06ConflictError):
        stack.governor.review_continuation(
            continuation_request.model_copy(
                update={
                    "continuation": continuation.model_copy(
                        update={"proposal_id": "continuation-reuses-assessment"}
                    )
                }
            )
        )

    second_step_grant = stack.governor.grant_step(
        _step_request(
            stack,
            "item-progress-second",
            exact=20,
            effective=40,
            digest_character="d",
        )
    )
    assert second_step_grant.reservation_id is not None
    second_snapshot = stack.governor.read_state(stack.execution_id).reservation(
        second_step_grant.reservation_id
    )
    assert second_snapshot is not None
    second_evidence = ArtifactRef(
        artifact_ref="artifact-progress-second",
        sha256=_sha("d"),
        media_type="application/json",
        size_bytes=11,
    )
    second_observation = _observation(
        stack,
        "progress-second",
        page="e",
        evidence=second_evidence,
        plan_item_id="item-progress-second",
    )
    second_assessment = _record_progress(
        stack,
        second_observation,
    )
    second_settlement = _settle_step_assessment(
        stack,
        reservation=second_snapshot.reservation,
        observation=second_observation,
        assessment=second_assessment,
        suffix="continuation-reduced",
    )
    budget_state = stack.governor.read_state(stack.execution_id)
    assert budget_state.envelope is not None
    continuation_cap = budget_state.envelope.policy.maximum_continuation_tranche
    reduced_continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-reduced-1",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=stack.lifecycle.read_lifecycle_view(stack.execution_id).generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(second_assessment.plan_item_id,),
        new_evidence=second_assessment.verified_evidence_refs,
        unresolved_questions=(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Continue within the controller-reduced tranche.",),
        requested_tranche=BudgetVector(
            wall_time_ms=continuation_cap.wall_time_ms + 1,
            active_time_ms=200,
        ),
        child_allocations=(),
        stop_conditions=("Stop at the next controller review.",),
        submitted_at_unix_ms=NOW,
    )
    reduced_request = _continuation_request(
        stack, reduced_continuation, second_settlement
    )
    reduced_decision = stack.governor.review_continuation(reduced_request)
    assert reduced_decision.continuation_authorized
    durable_reduced = stack.governor.durable_continuation_decision(
        stack.execution_id,
        reduced_continuation.proposal_id,
    )
    assert durable_reduced is not None
    assert durable_reduced.decision is BudgetDecision.REDUCED
    durable_reduced_record = stack.governor.durable_continuation_record(
        stack.execution_id,
        reduced_continuation.proposal_id,
    )
    assert durable_reduced_record is not None
    assert (
        durable_reduced_record.granted_tranche.wall_time_ms
        == continuation_cap.wall_time_ms
    )
    assert durable_reduced_record.granted_tranche.active_time_ms == 200

    closure_step_grant = stack.governor.grant_step(
        _step_request(
            stack,
            "item-fuse-closure",
            exact=20,
            effective=40,
            digest_character="9",
        )
    )
    assert closure_step_grant.reservation_id is not None
    closure_step_snapshot = stack.governor.read_state(stack.execution_id).reservation(
        closure_step_grant.reservation_id
    )
    assert closure_step_snapshot is not None
    fuse_observation = _observation(
        stack,
        "fuse-closure-progress",
        page="a",
        evidence=ArtifactRef(
            artifact_ref="artifact-fuse-closure",
            sha256=_sha("a"),
            media_type="application/json",
            size_bytes=12,
        ),
        plan_item_id="item-fuse-closure",
    )
    fuse_assessment = _record_progress(stack, fuse_observation)
    fuse_settlement = _settle_step_assessment(
        stack,
        reservation=closure_step_snapshot.reservation,
        observation=fuse_observation,
        assessment=fuse_assessment,
        suffix="fuse-closure",
    )
    fused_continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-fused-closure",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=stack.lifecycle.read_lifecycle_view(stack.execution_id).generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(fuse_assessment.plan_item_id,),
        new_evidence=fuse_assessment.verified_evidence_refs,
        unresolved_questions=(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Close the already-settled Step only.",),
        requested_tranche=BudgetVector(wall_time_ms=10),
        child_allocations=(),
        stop_conditions=("Do not start another Step.",),
        submitted_at_unix_ms=NOW,
    )

    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    fuse = stack.governor.activate_emergency_fuse(
        EmergencyFuseRequest(
            binding=binding_from_view(view),
            reason="controller emergency stop",
            triggering_dimensions=("wall_time_ms",),
            caller_idempotency_key="manual-fuse-1",
        )
    )
    different = stack.governor.activate_emergency_fuse(
        EmergencyFuseRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reason="model asks to undo or replace the fuse",
        triggering_dimensions=("wall_time_ms",),
            caller_idempotency_key="manual-fuse-2",
        )
    )
    assert different == fuse
    fused_closure_decision = stack.governor.review_continuation(
        _continuation_request(stack, fused_continuation, fuse_settlement)
    )
    assert fused_closure_decision.decision is BudgetDecision.EMERGENCY_FUSED
    assert not fused_closure_decision.continuation_authorized
    assert fused_closure_decision.step_closure_authorized
    assert fused_closure_decision.closure_step_id == fuse_assessment.step_id
    fused_grant = stack.governor.grant_step(
        _step_request(stack, "item-fused", exact=10, effective=20, digest_character="8")
    )
    assert not fused_grant.allows_step_execution
    assert (
        stack.governor.read_state(stack.execution_id).step_decisions[-1].decision
        is BudgetDecision.EMERGENCY_FUSED
    )


def test_administrative_fuse_queued_is_atomic_and_replays_without_a_second_fact(
    tmp_path: Path,
) -> None:
    stack = _undispatched_stack(tmp_path)
    before = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assert before.task_execution.lifecycle_state is TaskLifecycleState.QUEUED
    assert before.generation == 0 and before.current_session is None
    request = AdministrativeFuseRequest(
        execution_id=stack.execution_id,
        command_id="control-command:queued-fuse",
        reason="Administrative emergency stop.",
        requested_by="control.operator",
        occurred_at_unix_ms=NOW + 1,
    )

    first = stack.governor.activate_administrative_fuse(request)

    after = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assert first.disposition is AdministrativeFuseDisposition.ACTIVATED
    assert first.resulting_lifecycle_state is TaskLifecycleState.CANCELLING
    assert first.ledger_head_sequence == after.head_sequence
    assert first.ledger_head_transaction_sha256 == after.head_transaction_sha256
    assert first.resulting_generation == 1
    assert after.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
    assert after.generation == 1 and after.current_session is None
    committed = next(
        item
        for item in stack.task_store.read_transactions(stack.execution_id)
        if item.sequence == after.head_sequence
    )
    assert [item.event_type for item in committed.events[:2]] == [
        "b06.budget.fuse_activated",
        CANCEL_INTENT_EVENT,
    ]
    fold = stack.codec.read_fold(stack.lifecycle, stack.execution_id)
    assert len(fold.decoded_events) == 1
    decoded = fold.decoded_events[0]
    assert type(decoded.body) is FuseActivatedEventData
    assert isinstance(decoded.envelope.basis, B06ControllerEventBasis)
    assert decoded.envelope.basis.previous_generation == 0
    assert decoded.envelope.basis.resulting_generation == 1
    assert decoded.body.fuse.effective_trigger_kind is FuseTriggerKind.CONTROL_EMERGENCY
    assert decoded.body.fuse.triggering_dimensions == ()
    assert decoded.body.fuse.root_remaining_at_fuse is None
    state = stack.governor.read_state(stack.execution_id)
    assert state.envelope is None
    assert state.mode is BudgetMode.FUSED
    assert state.fuse == first.fuse

    replay = stack.governor.activate_administrative_fuse(
        request.model_copy(update={"occurred_at_unix_ms": NOW + 9})
    )
    assert replay.disposition is AdministrativeFuseDisposition.REPLAYED
    assert replay.ledger_head_sequence == first.ledger_head_sequence
    assert replay.fuse == first.fuse
    assert replay.fuse.activated_at_unix_ms == NOW + 1
    assert len(stack.codec.read_fold(stack.lifecycle, stack.execution_id).decoded_events) == 1
    with pytest.raises(LifecycleCommandConflictError):
        stack.governor.activate_administrative_fuse(
            request.model_copy(update={"reason": "A different emergency."})
        )

    already_request = request.model_copy(
        update={
            "command_id": "control-command:already-fused",
            "occurred_at_unix_ms": NOW + 10,
        }
    )
    already = stack.governor.activate_administrative_fuse(already_request)
    assert already.disposition is AdministrativeFuseDisposition.ALREADY_FUSED
    assert already.fuse == first.fuse
    assert len(stack.codec.read_fold(stack.lifecycle, stack.execution_id).decoded_events) == 1

    restarted_lifecycle = LifecycleController(
        stack.task_store,
        domain_mutation_verifiers={TEST_B06_AUTHORITY_REF: stack.verifier},
    )
    stack.proxy.target = restarted_lifecycle
    restarted = BudgetGovernor(
        reader=restarted_lifecycle,
        writer=stack.leases,
        codec=stack.codec,
        projector=stack.projector,
        policy_resolver=stack.policy_resolver,
        production_verifier=stack.verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    replayed_already = restarted.activate_administrative_fuse(
        already_request.model_copy(update={"occurred_at_unix_ms": NOW + 20})
    )
    assert replayed_already.disposition is AdministrativeFuseDisposition.REPLAYED
    assert replayed_already.ledger_head_sequence == already.ledger_head_sequence
    assert replayed_already.fuse == first.fuse


def test_administrative_fuse_active_uses_controller_basis_without_a_second_cancel(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    before = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assert before.task_execution.lifecycle_state is TaskLifecycleState.ACTIVE
    request = AdministrativeFuseRequest(
        execution_id=stack.execution_id,
        command_id="control-command:active-fuse",
        reason="Administrative emergency stop.",
        requested_by="control.operator",
        occurred_at_unix_ms=NOW + 1,
    )

    result = stack.governor.activate_administrative_fuse(request)

    after = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    fold = stack.codec.read_fold(stack.lifecycle, stack.execution_id)
    decoded = fold.decoded_events[-1]
    assert result.disposition is AdministrativeFuseDisposition.ACTIVATED
    assert result.resulting_lifecycle_state is TaskLifecycleState.CANCELLING
    assert after.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
    assert after.generation == before.generation
    assert after.current_session is not None
    assert type(decoded.body) is FuseActivatedEventData
    assert isinstance(decoded.envelope.basis, B06ControllerEventBasis)
    assert decoded.envelope.basis.previous_generation == before.generation
    assert decoded.envelope.basis.resulting_generation == after.generation
    assert stack.governor.read_state(stack.execution_id).mode is BudgetMode.FUSED


def test_administrative_fuse_waiting_for_beichen_commits_cancel_atomically(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path, beichen=True)
    active = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = active.current_session
    assert session is not None
    generation = active.generation
    consultation = _consultation(active).model_copy(
        update={"created_at_unix_ms": active.task_execution.updated_at_unix_ms}
    )
    waiting = stack.leases.enter_waiting(
        consultation,
        command_id="wait-before-administrative-fuse",
        obligation_authority_ref="b05.obligations",
        expected_head_transaction_sha256=active.head_transaction_sha256,
        lease_fence=LeaseFence(
            task_execution_id=stack.execution_id,
            session_id=session.session_id,
            lease_id=session.lease_id,
            lease_owner_ref=session.lease_owner_ref,
            generation=session.generation,
            ledger_sequence=active.head_sequence,
            lease_deadline_unix_ms=session.lease_deadline_unix_ms,
        ),
        lease_owner_ref=session.lease_owner_ref,
    )
    assert waiting.task_execution.lifecycle_state is TaskLifecycleState.WAITING_FOR_BEICHEN
    assert waiting.generation == generation
    assert waiting.current_session is None
    assert waiting.open_consultation is not None
    assert any(item.state.value == "released" for item in waiting.agent_sessions)

    result = stack.governor.activate_administrative_fuse(
        AdministrativeFuseRequest(
            execution_id=stack.execution_id,
            command_id="control-command:waiting-fuse",
            reason="Administrative emergency stop while awaiting consultation.",
            requested_by="control.operator",
            occurred_at_unix_ms=NOW + 1,
        )
    )

    after = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assert result.disposition is AdministrativeFuseDisposition.ACTIVATED
    assert result.resulting_lifecycle_state is TaskLifecycleState.CANCELLING
    assert result.resulting_generation == after.generation == generation
    assert after.current_session is None
    assert after.open_consultation is None
    assert after.cancel_intent_recorded
    assert any(item.state.value == "released" for item in after.agent_sessions)
    committed = next(
        item
        for item in stack.task_store.read_transactions(stack.execution_id)
        if item.sequence == result.ledger_head_sequence
    )
    assert committed.transaction_sha256 == result.ledger_head_transaction_sha256
    event_types = tuple(item.event_type for item in committed.events)
    assert "b06.budget.fuse_activated" in event_types
    assert CANCEL_INTENT_EVENT in event_types
    assert stack.governor.read_state(stack.execution_id).mode is BudgetMode.FUSED


def test_raw_continuation_fact_rechecks_typed_b05_binding(tmp_path: Path) -> None:
    stack = _stack(tmp_path)
    grant = stack.governor.grant_step(
        _step_request(
            stack,
            "item-raw-continuation",
            exact=20,
            effective=40,
            digest_character="b",
        )
    )
    assert grant.reservation_id is not None
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        grant.reservation_id
    )
    assert snapshot is not None
    observation = _observation(
        stack,
        "raw-continuation-progress",
        page="c",
        evidence=ArtifactRef(
            artifact_ref="artifact-raw-continuation",
            sha256=_sha("c"),
            media_type="application/json",
            size_bytes=13,
        ),
        plan_item_id="item-raw-continuation",
    )
    assessment = _record_progress(stack, observation)
    settlement = _settle_step_assessment(
        stack,
        reservation=snapshot.reservation,
        observation=observation,
        assessment=assessment,
        suffix="raw-continuation",
    )
    continuation = ContinuationProposal(
        schema_version="2.0",
        proposal_id="continuation-raw-verifier-recheck",
        task_execution_id=stack.execution_id,
        proposed_by=_owner(stack),
        generation=stack.lifecycle.read_lifecycle_view(stack.execution_id).generation,
        plan_revision_id="plan-1",
        completed_plan_item_ids=(assessment.plan_item_id,),
        new_evidence=assessment.verified_evidence_refs,
        unresolved_questions=(),
        failure_class=ProposalFailureClass.NONE,
        next_actions=("Continue only if the B05 binding re-verifies.",),
        requested_tranche=BudgetVector(wall_time_ms=10),
        child_allocations=(),
        stop_conditions=("Stop on verifier disagreement.",),
        submitted_at_unix_ms=NOW,
    )
    request = _continuation_request(stack, continuation, settlement)
    state = stack.governor.read_state(stack.execution_id)
    assert state.envelope is not None
    capture = _CaptureProposalWriter()
    capture_governor = BudgetGovernor(
        reader=stack.lifecycle,
        writer=capture,
        codec=stack.codec,
        projector=BudgetLedgerProjector(),
        policy_resolver=StaticBudgetPolicyResolver(state.envelope.policy),
        production_verifier=stack.verifier,
        clock=lambda: NOW,
        authority_ref=TEST_B06_AUTHORITY_REF,
    )
    stack.continuation_verifier.reject_on_call = 2
    with pytest.raises(RuntimeError, match="captured raw B04 proposal"):
        capture_governor.review_continuation(request)
    proposal = capture.proposal
    assert proposal is not None and len(proposal.facts) == 1
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assert not stack.verifier(proposal, view)
    assert stack.continuation_verifier.calls == 2
    assert (
        stack.governor.durable_continuation_decision(
            stack.execution_id, continuation.proposal_id
        )
        is None
    )


def test_concurrent_settlement_is_exactly_once_and_actual_usage_is_not_refunded(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    requested = _limits(
        wall_time_ms=1_000,
    )
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(view),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-concurrent",
            requested=requested,
            caller_idempotency_key="reserve-concurrent",
        )
    )
    _dispatch(stack, reservation, "effect-concurrent")
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    actual = _usage(
        input_tokens=20,
        output_tokens=10,
        total_tokens=30,
        model_cost_microunits=300,
        wall_time_ms=250,
    )
    request = SettlementRequest(
        binding=binding_from_view(view),
        reservation_id=reservation.reservation_id,
        settlement_ref="settlement-concurrent",
        disposition=SettlementDisposition.SUCCEEDED,
        cumulative_usage=actual,
        usage_receipt_ref="provider-usage-1",
        caller_idempotency_key="settle-concurrent",
    )
    with ThreadPoolExecutor(max_workers=2) as pool:
        results = tuple(pool.map(stack.governor.settle_reservation, (request, request)))
    assert results[0] == results[1]
    state = stack.governor.read_state(stack.execution_id)
    assert state.total_known_consumed.wall_time_ms == 250
    assert state.root_remaining.wall_time_ms.value == (
        state.envelope.policy.hard_limits.wall_time_ms - 250
    )
    snapshot = state.reservation(reservation.reservation_id)
    assert snapshot is not None
    assert snapshot.terminal_state is ReservationTerminalState.SETTLED

    changed = request.model_copy(
        update={
            "binding": binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            "cumulative_usage": _usage(
                input_tokens=21,
                output_tokens=10,
                total_tokens=31,
                model_cost_microunits=300,
                wall_time_ms=250,
            ),
        }
    )
    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(changed)


def test_unknown_tool_retains_reserved_liability_without_blocking_next_model(tmp_path: Path) -> None:
    stack = _stack(tmp_path)
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(stack.lifecycle.read_lifecycle_view(stack.execution_id)),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-tool-unknown",
            requested=_limits(wall_time_ms=500, artifact_bytes=10),
            caller_idempotency_key="reserve-tool-unknown",
        )
    )
    _dispatch(stack, reservation, "effect-tool-unknown", effect_kind="tool")
    remaining = stack.governor.read_state(stack.execution_id).root_remaining
    assessment = _record_progress(stack, _observation(
        stack, "tool-unknown", failure=ProgressFailureClass.OUTCOME_UNKNOWN,
        technical_success=False, executed=None, outcome_known=False,
    ))
    stack.governor.settle_reservation(SettlementRequest(
        binding=binding_from_view(stack.lifecycle.read_lifecycle_view(stack.execution_id)),
        reservation_id=reservation.reservation_id,
        settlement_ref="settlement-tool-unknown",
        disposition=SettlementDisposition.OUTCOME_UNKNOWN,
        cumulative_usage=MeasuredBudgetVector.unknown_all(),
        usage_receipt_ref="usage-tool-unknown",
        responsibility_receipt_ref="responsibility-tool-unknown",
        progress_assessment_ref=assessment.assessment_id,
        caller_idempotency_key="settle-tool-unknown",
    ))
    state = stack.governor.read_state(stack.execution_id)
    assert state.mode is BudgetMode.ACTIVE
    assert not state.root_remaining.unknown_dimensions()
    assert state.root_remaining == remaining
    assert state.reservation(reservation.reservation_id).retained_liability == reservation.reserved
    continuation = stack.governor.reserve_attempt(AttemptReservationRequest(
        binding=binding_from_view(stack.lifecycle.read_lifecycle_view(stack.execution_id)),
        reserved_by=_owner(stack), consumer=_owner(stack),
        attempt_id="attempt-model-after-tool-unknown",
        requested=_limits(wall_time_ms=1),
        caller_idempotency_key="reserve-model-after-tool-unknown",
    ))
    _dispatch(stack, continuation, "effect-model-after-tool-unknown")
    assert stack.governor.read_state(stack.execution_id).reservation(
        reservation.reservation_id
    ).retained_liability == reservation.reserved


def test_no_effect_failure_and_outcome_unknown_settle_real_cost_and_reconcile(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)

    cases = (
        (
            "policy",
            ProgressFailureClass.POLICY_REJECTED,
            False,
            False,
            SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
            None,
        ),
        (
            "no-effect",
            ProgressFailureClass.EMPTY_RESULT,
            True,
            True,
            SettlementDisposition.EXECUTED_NO_EFFECT,
            None,
        ),
        (
            "failed-partial",
            ProgressFailureClass.TRANSIENT_NETWORK,
            False,
            True,
            SettlementDisposition.FAILED,
            "9",
        ),
    )
    expected_cost = 0
    for index, (
        name,
        failure,
        technical_success,
        executed,
        disposition,
        page,
    ) in enumerate(cases, start=1):
        view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
        reservation = stack.governor.reserve_attempt(
            AttemptReservationRequest(
                binding=binding_from_view(view),
                reserved_by=_owner(stack),
                consumer=_owner(stack),
                attempt_id=f"attempt-{name}",
                requested=_limits(wall_time_ms=500),
                caller_idempotency_key=f"reserve-{name}",
            )
        )
        if disposition is not SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED:
            _dispatch(stack, reservation, f"effect-{name}")
        assessment = _record_progress(
            stack,
            _observation(
                stack,
                name,
                failure=failure,
                technical_success=technical_success,
                executed=executed,
                page=page,
            ),
        )
        if disposition is SettlementDisposition.FAILED:
            assert assessment.factual_progress
        else:
            assert not assessment.factual_progress
        cost = index * 10
        expected_cost += cost
        view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(view),
                reservation_id=reservation.reservation_id,
                settlement_ref=f"settlement-{name}",
                disposition=disposition,
                cumulative_usage=_usage(
                    input_tokens=index,
                    output_tokens=0,
                    total_tokens=index,
                    model_cost_microunits=cost,
                    wall_time_ms=cost,
                ),
                usage_receipt_ref=f"usage-{name}",
                progress_assessment_ref=assessment.assessment_id,
                caller_idempotency_key=f"settle-{name}",
            )
        )
    assert (
        stack.governor.read_state(
            stack.execution_id
        ).total_known_consumed.wall_time_ms
        == expected_cost
    )

    delayed = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-delayed-during-unknown",
            requested=_limits(wall_time_ms=2),
            caller_idempotency_key="reserve-delayed-during-unknown",
        )
    )
    pre_unknown_view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    stack.dispatch_verifier.bind(
        effect_ref="effect-started-before-noncritical-unknown",
        reservation_id=delayed.reservation_id,
        effect_kind="provider",
        started_sequence=pre_unknown_view.head_sequence,
        step_id="step-delayed-during-unknown",
        plan_item_id="item-progress",
        attempt_ref=delayed.subject_ref,
        authorized_generation=pre_unknown_view.generation,
    )
    noncritical = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-noncritical-unknown",
            requested=_limits(artifact_bytes=10),
            caller_idempotency_key="reserve-noncritical-unknown",
        )
    )
    _dispatch(stack, noncritical, "effect-noncritical-unknown")
    noncritical_assessment = _record_progress(
        stack,
        _observation(
            stack,
            "noncritical-unknown",
            failure=ProgressFailureClass.OUTCOME_UNKNOWN,
            technical_success=False,
            executed=None,
            outcome_known=False,
        ),
    )
    artifact_unknown = MeasuredBudgetVector.known_zero().model_copy(
        update={"artifact_bytes": BudgetMeasurement.unknown()}
    )
    noncritical_unknown = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=noncritical.reservation_id,
            settlement_ref="settlement-noncritical-unknown",
            disposition=SettlementDisposition.OUTCOME_UNKNOWN,
            cumulative_usage=artifact_unknown,
            usage_receipt_ref="usage-noncritical-unknown",
            responsibility_receipt_ref="responsibility-noncritical-unknown",
            progress_assessment_ref=noncritical_assessment.assessment_id,
            caller_idempotency_key="settlement-noncritical-unknown",
        )
    )
    assert stack.governor.read_state(stack.execution_id).mode is BudgetMode.ACTIVE
    with pytest.raises(B06ConflictError):
        _dispatch(stack, delayed, "effect-started-after-noncritical-unknown")

    def raw_dispatch_proposal(effect_ref: str):
        view, fold, _state, basis, _fence = stack.governor._snapshot(stack.execution_id)
        verification = stack.dispatch_verifier.verify_dispatch_binding(
            effect_receipt_ref=effect_ref,
            reservation=delayed,
            view=view,
        )
        assert verification is not None
        values = {
            "dispatch_ref": f"raw-dispatch-{effect_ref}",
            "reservation_id": delayed.reservation_id,
            "effect_authorization_receipt_ref": effect_ref,
            "binding_verification": verification.model_dump(mode="json"),
            "dispatched_at_unix_ms": NOW,
        }
        dispatch = BudgetDispatchRecord(
            dispatch_ref=values["dispatch_ref"],
            reservation_id=delayed.reservation_id,
            effect_authorization_receipt_ref=effect_ref,
            binding_verification=verification,
            dispatched_at_unix_ms=NOW,
            dispatch_sha256=canonical_sha256(values),
        )
        fact = stack.codec.make_fact(
            event_type=DISPATCH_RECORDED_EVENT,
            body=DispatchRecordedEventData(dispatch=dispatch),
            command_id=f"raw-command-{effect_ref}",
            command_payload_sha256=canonical_sha256({"effect_receipt_ref": effect_ref}),
            basis=basis,
            previous_state=fold,
        )
        return view, PerTaskMutationProposal(
            authority_ref=TEST_B06_AUTHORITY_REF,
            operation="budget.dispatch",
            facts=(fact,),
            occurred_at_unix_ms=NOW,
        )

    raw_view, raw_after_barrier = raw_dispatch_proposal(
        "effect-started-after-noncritical-unknown"
    )
    assert not stack.verifier(raw_after_barrier, raw_view)
    raw_view, raw_before_barrier = raw_dispatch_proposal(
        "effect-started-before-noncritical-unknown"
    )
    assert stack.verifier(raw_before_barrier, raw_view)

    delayed_dispatch = stack.governor.record_dispatch(
        DispatchAccountingRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=delayed.reservation_id,
            effect_authorization_receipt_ref=(
                "effect-started-before-noncritical-unknown"
            ),
            caller_idempotency_key="dispatch-started-before-noncritical-unknown",
        )
    )
    assert delayed_dispatch.reservation_id == delayed.reservation_id
    stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=delayed.reservation_id,
            settlement_ref="settle-delayed-during-unknown",
            disposition=SettlementDisposition.SUCCEEDED,
            cumulative_usage=_usage(),
            usage_receipt_ref="usage-delayed-during-unknown",
            caller_idempotency_key="settle-delayed-during-unknown",
        )
    )
    stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=noncritical.reservation_id,
            settlement_ref="reconcile-noncritical-unknown",
            disposition=SettlementDisposition.RECONCILED,
            cumulative_usage=_usage(),
            usage_receipt_ref="usage-reconciled-noncritical-unknown",
            progress_assessment_ref=noncritical_assessment.assessment_id,
            reconciliation_of=noncritical_unknown.settlement_ref,
            caller_idempotency_key="reconcile-noncritical-unknown",
        )
    )

    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(view),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-unknown",
            requested=_limits(wall_time_ms=500),
            caller_idempotency_key="reserve-unknown",
        )
    )
    _dispatch(stack, reservation, "effect-unknown")
    unknown_assessment = _record_progress(
        stack,
        _observation(
            stack,
            "unknown",
            failure=ProgressFailureClass.OUTCOME_UNKNOWN,
            technical_success=False,
            executed=None,
            outcome_known=False,
        ),
    )
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    unknown = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(view),
            reservation_id=reservation.reservation_id,
            settlement_ref="settlement-unknown",
            disposition=SettlementDisposition.OUTCOME_UNKNOWN,
            cumulative_usage=MeasuredBudgetVector.from_known(
                input_tokens=5,
                output_tokens=0,
                total_tokens=5,
            ),
            usage_receipt_ref="usage-unknown",
            responsibility_receipt_ref="responsibility-unknown",
            progress_assessment_ref=unknown_assessment.assessment_id,
            caller_idempotency_key="settle-unknown",
        )
    )
    assert unknown.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY
    assert unknown.released_unused.is_zero()
    state = stack.governor.read_state(stack.execution_id)
    assert state.mode is BudgetMode.ACTIVE
    assert state.root_remaining.wall_time_ms.state is MeasurementState.UNKNOWN
    assert reservation.reservation_id in stack.governor.open_budget_liability_refs(
        stack.execution_id
    )
    blocked_final = ProgressPolicyAdapter(stack.governor).assess_finalization(
        stack.execution_id,
        required_coverage_refs=(),
    )
    assert not blocked_final.finalizable

    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    reconciled = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(view),
            reservation_id=reservation.reservation_id,
            settlement_ref="settlement-reconciled",
            disposition=SettlementDisposition.RECONCILED,
            cumulative_usage=_usage(
                input_tokens=5,
                output_tokens=0,
                total_tokens=5,
                model_cost_microunits=70,
                wall_time_ms=90,
            ),
            usage_receipt_ref="usage-reconciled",
            progress_assessment_ref=unknown_assessment.assessment_id,
            reconciliation_of=unknown.settlement_ref,
            caller_idempotency_key="reconcile-unknown",
        )
    )
    assert reconciled.terminal_state is ReservationTerminalState.SETTLED
    assert stack.governor.open_budget_liability_refs(stack.execution_id) == ()
    assert unknown_assessment.assessment_id in (
        stack.governor.reconciled_progress_assessment_refs(stack.execution_id)
    )
    assert (
        ProgressPolicyAdapter(stack.governor)
        .assess_finalization(
            stack.execution_id,
            required_coverage_refs=(),
        )
        .finalizable
    )
    assert stack.governor.read_state(stack.execution_id).mode is BudgetMode.ACTIVE


def test_expired_main_lease_rejects_ordinary_not_executed_settlement(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-expired-ordinary-settlement",
            requested=_limits(wall_time_ms=3),
            caller_idempotency_key="reserve-expired-ordinary-settlement",
        )
    )
    assessment = _record_progress(
        stack,
        _observation(
            stack,
            "expired-ordinary-settlement",
            failure=ProgressFailureClass.POLICY_REJECTED,
            technical_success=False,
            executed=False,
        ),
    )
    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=reservation.reservation_id,
                settlement_ref="ordinary-settlement-without-progress",
                disposition=SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-ordinary-settlement-without-progress",
                caller_idempotency_key="ordinary-settlement-without-progress",
            )
        )
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    session = view.current_session
    assert session is not None and session.lease_deadline_unix_ms is not None
    stack.leases._observe_locked(
        stack.execution_id,
        session.lease_deadline_unix_ms,
    )

    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(view),
                reservation_id=reservation.reservation_id,
                settlement_ref="expired-ordinary-settlement",
                disposition=SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-expired-ordinary-settlement",
                progress_assessment_ref=assessment.assessment_id,
                caller_idempotency_key="settle-expired-ordinary-settlement",
            )
        )
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        reservation.reservation_id
    )
    assert snapshot is not None
    assert snapshot.terminal_state is ReservationTerminalState.ACTIVE


def test_dispatch_usage_settlement_and_progress_bindings_fail_closed(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path)
    first = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-binding-a",
            requested=_limits(wall_time_ms=5),
            caller_idempotency_key="reserve-binding-a",
        )
    )
    second = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-binding-b",
            requested=_limits(wall_time_ms=5, tool_cost_units=2),
            caller_idempotency_key="reserve-binding-b",
        )
    )
    first_dispatch = _dispatch(stack, first, "effect-binding-a")
    assert first_dispatch.reservation_id == first.reservation_id
    assert first_dispatch.binding_verification.effect_subject_ref == (
        first_dispatch.binding_verification.step_id
    )
    assert first_dispatch.binding_verification.effect_subject_ref != first.subject_ref

    with pytest.raises(B06ConflictError):
        _dispatch(
            stack,
            second,
            "effect-wrong-attempt-binding",
            attempt_ref="attempt-from-another-reservation",
        )

    with pytest.raises(B06ConflictError):
        stack.governor.record_dispatch(
            DispatchAccountingRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=second.reservation_id,
                effect_authorization_receipt_ref="effect-binding-a",
                caller_idempotency_key="cross-bound-dispatch",
            )
        )
    with pytest.raises(B06ConflictError):
        stack.governor.record_usage(
            UsageAccountingRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=second.reservation_id,
                observation_ref="usage-without-dispatch",
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-receipt-without-dispatch",
                caller_idempotency_key="usage-without-dispatch",
            )
        )
    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=second.reservation_id,
                settlement_ref="executed-without-dispatch",
                disposition=SettlementDisposition.SUCCEEDED,
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-executed-without-dispatch",
                caller_idempotency_key="executed-without-dispatch",
            )
        )

    policy_observation = _observation(
        stack,
        "binding-b",
        failure=ProgressFailureClass.POLICY_REJECTED,
        technical_success=False,
        executed=False,
    )
    policy_assessment = _record_progress(stack, policy_observation)
    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=second.reservation_id,
                settlement_ref="not-executed-false-tool-cost",
                disposition=SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
                cumulative_usage=_usage(tool_cost_units=1),
                usage_receipt_ref="usage-false-tool-cost",
                progress_assessment_ref=policy_assessment.assessment_id,
                caller_idempotency_key="not-executed-false-tool-cost",
            )
        )
    settled = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=second.reservation_id,
            settlement_ref="not-executed-real-model-cost",
            disposition=SettlementDisposition.POLICY_REJECTED_NOT_EXECUTED,
            cumulative_usage=_usage(
                input_tokens=1,
                total_tokens=1,
                model_cost_microunits=3,
                wall_time_ms=1,
            ),
            usage_receipt_ref="usage-real-model-cost",
            progress_assessment_ref=policy_assessment.assessment_id,
            caller_idempotency_key="not-executed-real-model-cost",
        )
    )
    assert settled.released_unused.wall_time_ms == 4

    dispatched_cancellation = _observation(
        stack,
        "binding-a-cancel",
        failure=ProgressFailureClass.CANCELLED,
        technical_success=False,
        executed=False,
        step_id=first_dispatch.binding_verification.step_id,
        plan_item_id=first_dispatch.binding_verification.plan_item_id,
        attempt_ref=first.subject_ref,
    )
    dispatched_cancellation_assessment = _record_progress(
        stack, dispatched_cancellation
    )
    forged_view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    forged_provenance_values = {
        "schema_version": "1.0",
        "authority_ref": "forged:local-no-execution",
        "source_kind": MeasurementSourceKind.LOCAL_NO_EXECUTION,
        "source_receipt_ref": "usage-forged-local-after-dispatch",
        "source_receipt_sha256": canonical_sha256(
            {"receipt_ref": "usage-forged-local-after-dispatch"}
        ),
        "attempt_ref": first.subject_ref,
        "generation": forged_view.generation,
        "method_ref": "forged-local-no-execution-v1",
        "measured_at_unix_ms": NOW,
        "cumulative": True,
    }
    forged_provenance = MeasurementProvenance(
        **forged_provenance_values,
        provenance_sha256=canonical_sha256(forged_provenance_values),
    )
    forged_binding_values = {
        "schema_version": "1.0",
        "authority_ref": "forged:b09-tool-gateway",
        "execution_id": stack.execution_id,
        "generation": forged_view.generation,
        "reservation_id": first.reservation_id,
        "reservation_sha256": first.reservation_sha256,
        "dispatch_ref": first_dispatch.dispatch_ref,
        "dispatch_sha256": first_dispatch.dispatch_sha256,
        "effect_receipt_ref": first_dispatch.effect_authorization_receipt_ref,
        "effect_receipt_sha256": canonical_sha256(
            {
                "effect_receipt_ref": (
                    first_dispatch.effect_authorization_receipt_ref
                )
            }
        ),
        "attempt_ref": first.subject_ref,
        "result_ref": "result:forged-local-after-dispatch",
        "result_sha256": canonical_sha256(
            {"result_ref": "result:forged-local-after-dispatch"}
        ),
        "cumulative_usage": _usage(),
        "provenance": (forged_provenance,),
        "no_execution_evidence_ref": "evidence:forged-local-after-dispatch",
        "no_execution_evidence_sha256": canonical_sha256(
            {"evidence_ref": "evidence:forged-local-after-dispatch"}
        ),
        "responsibility_receipt_ref": None,
    }
    forged_local_binding = UsageMeasurementBinding.model_construct(
        **forged_binding_values,
        binding_sha256=canonical_tool_sha256(forged_binding_values),
    )
    # Accounting dispatch can precede physical execution. The governor, not
    # the request schema, must reject a no-execution claim without B09 proof.
    with pytest.raises(
        B06ConflictError,
        match="post-dispatch not-executed settlement lacks exact B09 verification",
    ):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(forged_view),
                reservation_id=first.reservation_id,
                settlement_ref="forged-local-not-executed-after-dispatch",
                disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-forged-local-after-dispatch",
                measurement_binding=forged_local_binding,
                progress_assessment_ref=(
                    dispatched_cancellation_assessment.assessment_id
                ),
                caller_idempotency_key=(
                    "forged-local-not-executed-after-dispatch"
                ),
            )
        )
    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=first.reservation_id,
                settlement_ref="false-not-executed-after-dispatch",
                disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-false-not-executed",
                progress_assessment_ref=(
                    dispatched_cancellation_assessment.assessment_id
                ),
                caller_idempotency_key="false-not-executed-after-dispatch",
            )
        )
    cancelled_after_dispatch = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=first.reservation_id,
            settlement_ref="cancelled-after-dispatch",
            disposition=SettlementDisposition.CANCELLED,
            cumulative_usage=_usage(),
            usage_receipt_ref="usage-cancelled-after-dispatch",
            caller_idempotency_key="cancelled-after-dispatch",
        )
    )
    assert cancelled_after_dispatch.terminal_state is ReservationTerminalState.SETTLED

    cancelled_before_dispatch = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-cancelled-before-dispatch",
            requested=_limits(wall_time_ms=3),
            caller_idempotency_key="reserve-cancelled-before-dispatch",
        )
    )
    cancellation_assessment = _record_progress(
        stack,
        _observation(
            stack,
            "cancelled-before-dispatch",
            failure=ProgressFailureClass.CANCELLED,
            technical_success=False,
            executed=False,
        ),
    )
    with pytest.raises(B06ConflictError):
        stack.governor.settle_reservation(
            SettlementRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=cancelled_before_dispatch.reservation_id,
                settlement_ref="cancelled-without-dispatch-wrong-shape",
                disposition=SettlementDisposition.CANCELLED,
                cumulative_usage=_usage(),
                usage_receipt_ref="usage-cancelled-wrong-shape",
                caller_idempotency_key="cancelled-without-dispatch-wrong-shape",
            )
        )
    cancelled_without_dispatch = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=cancelled_before_dispatch.reservation_id,
            settlement_ref="cancelled-not-executed",
            disposition=SettlementDisposition.CANCELLED_NOT_EXECUTED,
            cumulative_usage=_usage(),
            usage_receipt_ref="usage-cancelled-not-executed",
            progress_assessment_ref=cancellation_assessment.assessment_id,
            caller_idempotency_key="cancelled-not-executed",
        )
    )
    assert cancelled_without_dispatch.released_unused.wall_time_ms == 3

    failed_preflight = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-credential-preflight",
            requested=_limits(wall_time_ms=10, active_time_ms=3),
            caller_idempotency_key="reserve-credential-preflight",
        )
    )
    failure_assessment = _record_progress(
        stack,
        _observation(
            stack,
            "credential-preflight",
            failure=ProgressFailureClass.CREDENTIAL,
            technical_success=False,
            executed=False,
        ),
    )
    failed_without_dispatch = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=failed_preflight.reservation_id,
            settlement_ref="failed-not-executed",
            disposition=SettlementDisposition.FAILED_NOT_EXECUTED,
            cumulative_usage=_usage(
                input_tokens=1,
                total_tokens=1,
                model_cost_microunits=2,
                wall_time_ms=3,
                active_time_ms=1,
            ),
            usage_receipt_ref="usage-failed-not-executed",
            progress_assessment_ref=failure_assessment.assessment_id,
            caller_idempotency_key="failed-not-executed",
        )
    )
    assert failed_without_dispatch.released_unused.active_time_ms == 2

    rejected = _observation(
        stack,
        "untrusted-progress",
        failure=ProgressFailureClass.EMPTY_RESULT,
    )
    stack.progress_verifier.rejected_attempt_refs.add(rejected.attempt_ref)
    with pytest.raises(B06ConflictError):
        _record_progress(stack, rejected)

    missing_progress = _stack(
        tmp_path / "missing-progress-binding",
        progress_verifier_composed=False,
    )
    with pytest.raises(B06DormantError):
        _record_progress(
            missing_progress,
            _observation(
                missing_progress,
                "no-progress-verifier",
                failure=ProgressFailureClass.EMPTY_RESULT,
            ),
        )

    missing_dispatch = _stack(
        tmp_path / "missing-dispatch-binding",
        dispatch_verifier_composed=False,
    )
    unbound = missing_dispatch.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                missing_dispatch.lifecycle.read_lifecycle_view(
                    missing_dispatch.execution_id
                )
            ),
            reserved_by=_owner(missing_dispatch),
            consumer=_owner(missing_dispatch),
            attempt_id="attempt-no-dispatch-verifier",
            requested=_limits(wall_time_ms=1),
            caller_idempotency_key="reserve-no-dispatch-verifier",
        )
    )
    with pytest.raises(B06DormantError):
        _dispatch(missing_dispatch, unbound, "effect-no-dispatch-verifier")


def test_typed_partial_measurement_is_recomputed_and_unknown_cannot_be_zeroed(
    tmp_path: Path,
) -> None:
    usage_verifier = _BoundUsageMeasurementVerifier()
    stack = _stack(tmp_path / "typed-measurement", usage_verifier=usage_verifier)
    reservation = stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reserved_by=_owner(stack),
            consumer=_owner(stack),
            attempt_id="attempt-typed-partial",
            requested=_limits(tool_cost_units=5),
            caller_idempotency_key="reserve-typed-partial",
        )
    )
    dispatch = _dispatch(stack, reservation, "effect-typed-partial")
    cumulative = MeasuredBudgetVector.from_known(
        model_cost_microunits=0,
        tool_cost_units=3,
    )
    measurement = _typed_usage_binding(
        stack,
        reservation=reservation,
        dispatch=dispatch,
        cumulative_usage=cumulative,
        usage_receipt_ref="usage-typed-partial",
    )
    usage_verifier.allowed_binding_sha256 = measurement.binding_sha256

    record = stack.governor.record_usage(
        UsageAccountingRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=reservation.reservation_id,
            observation_ref="observation-typed-partial",
            cumulative_usage=cumulative,
            usage_receipt_ref="usage-typed-partial",
            measurement_binding=measurement,
            caller_idempotency_key="usage-typed-partial",
        )
    )

    assert record.measurement_binding == measurement
    assert record.unknown_dimensions_after == cumulative.unknown_dimensions()
    assert "wall_time_ms" in record.unknown_dimensions_after
    assert usage_verifier.verification_calls == 1

    with pytest.raises(B06ConflictError):
        stack.governor.record_usage(
            UsageAccountingRequest(
                binding=binding_from_view(
                    stack.lifecycle.read_lifecycle_view(stack.execution_id)
                ),
                reservation_id=reservation.reservation_id,
                observation_ref="observation-illegal-unknown-to-zero",
                cumulative_usage=MeasuredBudgetVector.known_zero(tool_cost_units=3),
                usage_receipt_ref="usage-typed-partial",
                measurement_binding=measurement,
                caller_idempotency_key="usage-illegal-unknown-to-zero",
            )
        )

    settled_cumulative = MeasuredBudgetVector.known_zero(tool_cost_units=3)
    settlement_measurement = _typed_usage_binding(
        stack,
        reservation=reservation,
        dispatch=dispatch,
        cumulative_usage=settled_cumulative,
        usage_receipt_ref="usage-typed-settlement",
    )
    usage_verifier.allowed_binding_sha256 = settlement_measurement.binding_sha256
    verification_calls_before_settlement = usage_verifier.verification_calls
    settlement = stack.governor.settle_reservation(
        SettlementRequest(
            binding=binding_from_view(
                stack.lifecycle.read_lifecycle_view(stack.execution_id)
            ),
            reservation_id=reservation.reservation_id,
            settlement_ref="settlement-typed-partial",
            disposition=SettlementDisposition.SUCCEEDED,
            cumulative_usage=settled_cumulative,
            usage_receipt_ref="usage-typed-settlement",
            measurement_binding=settlement_measurement,
            caller_idempotency_key="settle-typed-partial",
        )
    )
    assert usage_verifier.verification_calls == verification_calls_before_settlement + 1
    assert settlement.measurement_binding == settlement_measurement

    tampering_verifier = _BoundUsageMeasurementVerifier()
    tamper_stack = _stack(
        tmp_path / "domain-recompute",
        usage_verifier=tampering_verifier,
    )
    tamper_reservation = tamper_stack.governor.reserve_attempt(
        AttemptReservationRequest(
            binding=binding_from_view(
                tamper_stack.lifecycle.read_lifecycle_view(tamper_stack.execution_id)
            ),
            reserved_by=_owner(tamper_stack),
            consumer=_owner(tamper_stack),
            attempt_id="attempt-domain-tamper",
            requested=_limits(tool_cost_units=5),
            caller_idempotency_key="reserve-domain-tamper",
        )
    )
    tamper_dispatch = _dispatch(
        tamper_stack,
        tamper_reservation,
        "effect-domain-tamper",
    )
    tamper_cumulative = MeasuredBudgetVector.from_known(
        model_cost_microunits=0,
        tool_cost_units=2,
    )
    tamper_measurement = _typed_usage_binding(
        tamper_stack,
        reservation=tamper_reservation,
        dispatch=tamper_dispatch,
        cumulative_usage=tamper_cumulative,
        usage_receipt_ref="usage-domain-tamper",
    )
    tampering_verifier.allowed_binding_sha256 = tamper_measurement.binding_sha256
    tamper_stack.governor._writer = _TamperProposalWriter(tamper_stack.leases)

    with pytest.raises(B06CorruptionError):
        tamper_stack.governor.record_usage(
            UsageAccountingRequest(
                binding=binding_from_view(
                    tamper_stack.lifecycle.read_lifecycle_view(
                        tamper_stack.execution_id
                    )
                ),
                reservation_id=tamper_reservation.reservation_id,
                observation_ref="observation-domain-tamper",
                cumulative_usage=tamper_cumulative,
                usage_receipt_ref="usage-domain-tamper",
                measurement_binding=tamper_measurement,
                caller_idempotency_key="usage-domain-tamper",
            )
        )
    assert tampering_verifier.verification_calls == 1
    tamper_snapshot = tamper_stack.governor.read_state(
        tamper_stack.execution_id
    ).reservation(tamper_reservation.reservation_id)
    assert tamper_snapshot is not None and tamper_snapshot.last_usage is None


def test_unpublished_child_tranche_compensation_is_exactly_once_after_response_loss(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path / "unpublished-response-loss")
    reservation, _child = _reserve_unpublished_child(
        stack, "assignment-unpublished-response-loss"
    )
    request = _unpublished_compensation_request(stack, reservation)

    # Lose the controller response after the B04 commit, then recover by command replay.
    stack.governor._writer = _LostResponseWriter(stack.leases)
    first = stack.governor.compensate_unpublished_child_tranche(request)
    assert first.released_unused == reservation.reserved
    assert stack.unpublished_child_verifier.verification_calls == 1

    state = stack.governor.read_state(stack.execution_id)
    snapshot = state.reservation(reservation.reservation_id)
    assert snapshot is not None
    assert snapshot.terminal_state is ReservationTerminalState.SETTLED
    assert snapshot.retained_liability.is_zero()
    assert snapshot.unpublished_child_compensation == first
    assert state.root_remaining.wall_time_ms.value == (
        state.envelope.policy.hard_limits.wall_time_ms
    )

    replay = stack.governor.compensate_unpublished_child_tranche(request)
    assert replay == first
    # Exact command replay reads the already verified durable fact; it must not
    # call a now-time external authority again after the state has advanced.
    assert stack.unpublished_child_verifier.verification_calls == 1


@pytest.mark.parametrize("rejection", ["published", "runtime-active"])
def test_unpublished_child_tranche_compensation_rejects_live_b08_state(
    tmp_path: Path,
    rejection: str,
) -> None:
    stack = _stack(tmp_path / rejection)
    assignment_id = f"assignment-{rejection}"
    reservation, _child = _reserve_unpublished_child(stack, assignment_id)
    if rejection == "published":
        stack.unpublished_child_verifier.published_assignments.add(assignment_id)
    else:
        stack.unpublished_child_verifier.runtime_active_assignments.add(assignment_id)

    with pytest.raises(B06ConflictError):
        stack.governor.compensate_unpublished_child_tranche(
            _unpublished_compensation_request(stack, reservation)
        )
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        reservation.reservation_id
    )
    assert snapshot is not None
    assert snapshot.terminal_state is ReservationTerminalState.ACTIVE
    assert snapshot.retained_liability == reservation.reserved


def test_unpublished_child_tranche_compensation_is_dormant_without_b08_verifier(
    tmp_path: Path,
) -> None:
    stack = _stack(
        tmp_path / "missing-unpublished-b08-verifier",
        unpublished_child_verifier_composed=False,
    )
    reservation, _child = _reserve_unpublished_child(
        stack, "assignment-missing-unpublished-b08-verifier"
    )
    with pytest.raises(B06DormantError):
        stack.governor.compensate_unpublished_child_tranche(
            _unpublished_compensation_request(stack, reservation)
        )


def test_unpublished_child_tranche_compensation_domain_recomputes_evidence(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path / "unpublished-domain-recompute")
    reservation, _child = _reserve_unpublished_child(
        stack, "assignment-unpublished-domain-recompute"
    )
    stack.unpublished_child_verifier.tamper_second_verification = True

    result = stack.governor.compensate_unpublished_child_tranche(
        _unpublished_compensation_request(stack, reservation)
    )
    assert result.released_unused == reservation.reserved
    assert stack.unpublished_child_verifier.verification_calls == 1
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        reservation.reservation_id
    )
    assert snapshot is not None
    assert snapshot.unpublished_child_compensation == result
    assert snapshot.terminal_state is ReservationTerminalState.SETTLED


@pytest.mark.parametrize("prior_state", ["dispatched", "usage", "unknown"])
def test_unpublished_child_tranche_compensation_rejects_effect_state(
    tmp_path: Path,
    prior_state: str,
) -> None:
    stack = _stack(
        tmp_path / f"unpublished-{prior_state}",
        test_b08_authority=True,
    )
    assignment_id = f"assignment-unpublished-{prior_state}"
    reservation, _child = _reserve_unpublished_child(stack, assignment_id)
    dispatch = _dispatch(
        stack,
        reservation,
        f"effect-{assignment_id}",
        effect_kind="child_assignment",
    )

    if prior_state == "usage":
        view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
        stack.governor.record_usage(
            UsageAccountingRequest(
                binding=binding_from_view(view),
                reservation_id=reservation.reservation_id,
                observation_ref=f"usage-observation-{assignment_id}",
                cumulative_usage=_usage(input_tokens=1, total_tokens=1),
                usage_receipt_ref=f"usage-receipt-{assignment_id}",
                caller_idempotency_key=f"usage-{assignment_id}",
            )
        )
    elif prior_state == "unknown":
        assessment = _record_progress(
            stack,
            _observation(
                stack,
                f"progress-{assignment_id}",
                failure=ProgressFailureClass.OUTCOME_UNKNOWN,
                technical_success=False,
                executed=None,
                outcome_known=False,
                step_id=f"step-{assignment_id}",
                plan_item_id=f"item-{assignment_id}",
                attempt_ref=f"attempt-{assignment_id}",
            ),
        )
        evidence_values = {
            "schema_version": "1.0",
            "execution_id": stack.execution_id,
            "assignment_id": assignment_id,
            "reservation_id": reservation.reservation_id,
            "child_result_record_ref": f"result-{assignment_id}",
            "child_result_sha256": canonical_sha256({"result": assignment_id}),
            "resource_released_receipt_ref": f"cleanup-{assignment_id}",
            "cleanup_receipt_refs": (f"cleanup-{assignment_id}",),
        }
        evidence = ChildTerminalEvidence(
            **evidence_values,
            evidence_sha256=canonical_sha256(
                {
                    **evidence_values,
                    "cleanup_receipt_refs": [f"cleanup-{assignment_id}"],
                }
            ),
        )
        verification = _ChildClosureVerifier().verify_child_closure(
            evidence=evidence,
            reservation=reservation,
            view=stack.lifecycle.read_lifecycle_view(stack.execution_id),
        )
        assert verification is not None
        view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
        settlement = stack.governor.settle_child_tranche(
            ChildSettlementRequest(
                settlement=SettlementRequest(
                    binding=binding_from_view(view),
                    reservation_id=reservation.reservation_id,
                    settlement_ref=f"settlement-{assignment_id}",
                    disposition=SettlementDisposition.OUTCOME_UNKNOWN,
                    cumulative_usage=_usage(),
                    usage_receipt_ref=f"unknown-usage-{assignment_id}",
                    responsibility_receipt_ref=(f"responsibility-{assignment_id}"),
                    progress_assessment_ref=assessment.assessment_id,
                    caller_idempotency_key=f"settle-{assignment_id}",
                ),
                evidence=evidence,
                verification=verification,
            )
        )
        assert settlement.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY

    request = _unpublished_compensation_request(stack, reservation)
    with pytest.raises(B06ConflictError):
        stack.governor.compensate_unpublished_child_tranche(request)
    snapshot = stack.governor.read_state(stack.execution_id).reservation(
        reservation.reservation_id
    )
    assert snapshot is not None
    if prior_state == "dispatched":
        assert snapshot.dispatch == dispatch
    elif prior_state == "usage":
        assert snapshot.last_usage is not None
    else:
        assert snapshot.terminal_state is ReservationTerminalState.UNKNOWN_LIABILITY


def test_child_tranche_returns_only_unused_after_verified_terminal_cleanup(
    tmp_path: Path,
) -> None:
    stack = _stack(tmp_path, test_b08_authority=True)
    main = _owner(stack)
    child_identity = AgentIdentity(
        agent_authority_namespace=main.identity.agent_authority_namespace,
        agent_id="sirius@20260824T071530123457Z-000000",
        agent_kind=AgentKind.CHILD,
        english_name_key="sirius",
        durable_hlc_time="20260824T071530123457Z-000000",
    )
    child = AgentExecutionOwner(
        task_execution_id=stack.execution_id,
        identity=child_identity,
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-child-1",
    )
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    reservation = stack.governor.reserve_child_tranche(
        ChildTrancheRequest(
            binding=binding_from_view(view),
            parent_main=main,
            child=child,
            assignment_id="assignment-child-1",
            requested=_limits(wall_time_ms=500, child_lease_ms=500),
            caller_idempotency_key="reserve-child-1",
        )
    )
    _dispatch(
        stack,
        reservation,
        "effect-child-assignment-1",
        effect_kind="child_assignment",
    )
    evidence_values = {
        "schema_version": "1.0",
        "execution_id": stack.execution_id,
        "assignment_id": "assignment-child-1",
        "reservation_id": reservation.reservation_id,
        "child_result_record_ref": "child-result-1",
        "child_result_sha256": _sha("a"),
        "resource_released_receipt_ref": "resource-release-1",
        "cleanup_receipt_refs": ("cleanup-1",),
    }
    evidence_digest_values = {
        **evidence_values,
        "cleanup_receipt_refs": ["cleanup-1"],
    }
    evidence = ChildTerminalEvidence(
        **evidence_values,
        evidence_sha256=canonical_sha256(evidence_digest_values),
    )
    verification = _ChildClosureVerifier().verify_child_closure(
        evidence=evidence,
        reservation=reservation,
        view=stack.lifecycle.read_lifecycle_view(stack.execution_id),
    )
    assert verification is not None
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    settlement = SettlementRequest(
        binding=binding_from_view(view),
        reservation_id=reservation.reservation_id,
        settlement_ref="settlement-child-1",
        disposition=SettlementDisposition.SUCCEEDED,
        cumulative_usage=_usage(
            input_tokens=10,
            output_tokens=5,
            total_tokens=15,
            model_cost_microunits=100,
            wall_time_ms=100,
            child_lease_ms=100,
        ),
        usage_receipt_ref="usage-child-1",
        caller_idempotency_key="settle-child-1",
    )
    result = stack.governor.settle_child_tranche(
        ChildSettlementRequest(
            settlement=settlement,
            evidence=evidence,
            verification=verification,
        )
    )
    assert result.released_unused.wall_time_ms == 400
    state = stack.governor.read_state(stack.execution_id)
    assert state.total_known_consumed.wall_time_ms == 100
    assert state.root_remaining.wall_time_ms.value == (
        state.envelope.policy.hard_limits.wall_time_ms - 100
    )

    with pytest.raises(ValidationError):
        ContinuationProposal(
            schema_version="2.0",
            proposal_id="child-cannot-renew",
            task_execution_id=stack.execution_id,
            proposed_by=child,
            generation=state.generation,
            plan_revision_id="plan-1",
            completed_plan_item_ids=(),
            new_evidence=(),
            unresolved_questions=(),
            failure_class=ProposalFailureClass.NONE,
            next_actions=("Continue.",),
            requested_tranche=BudgetVector(wall_time_ms=1),
            child_allocations=(),
            stop_conditions=("Stop.",),
            submitted_at_unix_ms=NOW,
        )

    missing = _stack(
        tmp_path / "missing-b08",
        child_verifier=False,
        test_b08_authority=True,
    )
    main = _owner(missing)
    child = child.model_copy(
        update={
            "task_execution_id": missing.execution_id,
            "parent_main_agent": main.identity.as_ref(),
        }
    )
    view = missing.lifecycle.read_lifecycle_view(missing.execution_id)
    child_reservation = missing.governor.reserve_child_tranche(
        ChildTrancheRequest(
            binding=binding_from_view(view),
            parent_main=main,
            child=child,
            assignment_id=child.assignment_id,
            requested=_limits(wall_time_ms=1, child_lease_ms=1),
            caller_idempotency_key="reserve-child-missing-verifier",
        )
    )
    _dispatch(
        missing,
        child_reservation,
        "effect-child-missing",
        effect_kind="child_assignment",
    )
    missing_evidence_values = {
        **evidence_values,
        "execution_id": missing.execution_id,
        "reservation_id": child_reservation.reservation_id,
    }
    missing_evidence_digest = {
        **missing_evidence_values,
        "cleanup_receipt_refs": ["cleanup-1"],
    }
    missing_evidence = ChildTerminalEvidence(
        **missing_evidence_values,
        evidence_sha256=canonical_sha256(missing_evidence_digest),
    )
    fake_verification_values = {
        "authority_ref": "test:b08-child-closure",
        "evidence_sha256": missing_evidence.evidence_sha256,
        "reservation_sha256": child_reservation.reservation_sha256,
        "verified_terminal_and_cleanup": True,
    }
    fake_verification = ChildClosureVerification(
        **fake_verification_values,
        verification_sha256=canonical_sha256(fake_verification_values),
    )
    view = missing.lifecycle.read_lifecycle_view(missing.execution_id)
    with pytest.raises(B06DormantError):
        missing.governor.settle_child_tranche(
            ChildSettlementRequest(
                settlement=SettlementRequest(
                    binding=binding_from_view(view),
                    reservation_id=child_reservation.reservation_id,
                    settlement_ref="settlement-child-missing",
                    disposition=SettlementDisposition.SUCCEEDED,
                    cumulative_usage=_usage(),
                    usage_receipt_ref="usage-child-missing",
                    caller_idempotency_key="settle-child-missing",
                ),
                evidence=missing_evidence,
                verification=fake_verification,
            )
        )
