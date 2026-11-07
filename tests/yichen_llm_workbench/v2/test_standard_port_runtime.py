from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace

import pytest

import core.yichen_llm_workbench.runtime as runtime_module
from core.yichen_llm_workbench.v2.budget import B06Error
from core.yichen_llm_workbench.v2.measurements import BudgetMeasurement
from core.yichen_llm_workbench.v2.measurements import FRAMEWORK_BUDGET_DIMENSIONS
from core.yichen_llm_workbench.v2.standard_control_port import (
    ControlCommandService,
    _ResolvedControlTask,
)
from core.yichen_llm_workbench.v2.contracts import (
    FinalLedgerRecord,
    ChildDeliveryState,
    ChildResourceState,
    ChildWorkDisposition,
    FrameworkBudgetProjection,
    FrameworkBudgetVector,
    FrameworkRemainingBudgetVector,
    OwnerRef,
    ParentReviewDisposition,
    TaskLifecycleState,
    TaskOriginEnvelope,
    TaskOriginKind,
)
from core.yichen_llm_workbench.v2.kernel import (
    KernelConflictError,
    KernelControlPlanePlan,
    KernelDormantError,
    create_workbench_v2_production_kernel,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    LifecycleConflictError,
    LifecycleError,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.standard_port_authority import (
    StandardPortAuthorityRegistry,
)
from core.yichen_llm_workbench.v2.standard_task_port import (
    StandardTaskPortService,
    _StandardTaskResolutionHints,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    CONTROL_CATALOG_READ_AUTHORITY,
    CONTROL_DIAGNOSTICS_AUTHORITY,
    CONTROL_MODEL_OPTIONS_READ_AUTHORITY,
    CONTROL_SETTINGS_READ_AUTHORITY,
    CONTROL_SETTINGS_WRITE_AUTHORITY,
    CONTROL_TASK_CANCEL_AUTHORITY,
    CONTROL_TASK_FUSE_AUTHORITY,
    CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
    ControlDisclosureClass,
    ControlTaskScope,
    MAX_CONTROL_MONITOR_ITEMS,
    StandardControlCallerGrant,
    StandardPortAuthorizationError,
    StandardTaskCallerGrant,
)
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.terminal_reports import (
    derive_terminal_report,
    terminal_report_recipient_scope_sha256,
)
from core.yichen_llm_workbench.v2.store import (
    FinalLedgerStore,
    LedgerConflictError,
    LedgerCorruptionError,
    TaskExecutionStore,
)
from core.yichen_llm_workbench.v2.standard_task_refs import final_public_task_ref
from tests.yichen_llm_workbench.v2._standard_port_test_client import (
    TemporaryStandardPortClient,
)
from tests.yichen_llm_workbench.v2.test_final_records import (
    _create_live_task,
    _final_record,
)
from tests.yichen_llm_workbench.v2.test_finalization import (
    _candidate,
    _finalizing_stack,
)
from tests.yichen_llm_workbench.v2.test_kernel import _graph
from tests.yichen_llm_workbench.v2.test_budget import _stack as _budget_stack
from tests.yichen_llm_workbench.v2.test_contracts import _child_identity, _child_name


def _origin(owner_id: str, *, caller_ref: str | None = None) -> TaskOriginEnvelope:
    resolved_caller_ref = caller_ref or f"caller:{owner_id}"
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        owner=OwnerRef(
            owner_namespace="person/workbench",
            owner_id=owner_id,
        ),
        caller_ref=resolved_caller_ref,
        authenticated=True,
        authentication_context_ref=f"auth:{resolved_caller_ref}",
        beichen_consultation_allowed=False,
    )


def _standard_terminal_record(
    execution_id: str,
    *,
    caller_ref: str,
    finalized_at_unix_ms: int,
) -> FinalLedgerRecord:
    record = _final_record(
        execution_id,
        caller_ref=caller_ref,
        finalized_at_unix_ms=finalized_at_unix_ms,
    )
    title = record.main_agent.title_snapshot.model_copy(
        update={"task_port_ref": "port:test"}
    )
    main_agent = record.main_agent.model_copy(
        update={
            "task_port_ref": "port:test",
            "title_snapshot": title,
        }
    )
    return record.model_copy(
        update={
            "task_port_ref": "port:test",
            "main_agent": main_agent,
        }
    )


def _control_race_service(
    root: Path,
    *,
    operation: str,
    land_terminal: bool,
):
    task_store = TaskExecutionStore(root)
    final_store = FinalLedgerStore(root)
    record = _standard_terminal_record(
        f"terminal-race-{operation.rsplit('.', 1)[-1]}-{int(land_terminal)}",
        caller_ref="caller:control-race",
        finalized_at_unix_ms=20,
    )
    _create_live_task(task_store, record)
    landed = False

    def fail_after_optional_terminal_landing():
        nonlocal landed
        if land_terminal and not landed:
            final_store.commit_final_record(record, task_store=task_store)
            landed = True

    class RaceLifecycle:
        def request_cancel_outcome(self, *_args, **_kwargs):
            fail_after_optional_terminal_landing()
            raise LifecycleError("injected cancellation race")

    class RaceBudget:
        def activate_administrative_fuse(self, *_args, **_kwargs):
            fail_after_optional_terminal_landing()
            raise B06Error("injected fuse race")

    service = ControlCommandService(
        control_settings=object(),  # type: ignore[arg-type]
        task_store=task_store,
        final_store=final_store,
        lifecycle=RaceLifecycle(),  # type: ignore[arg-type]
        budget=RaceBudget(),  # type: ignore[arg-type]
        scheduler=object(),  # type: ignore[arg-type]
        provider_health=lambda: {},
        clock=lambda: 21,
    )
    caller = StandardControlCallerGrant(
        owner=record.owner,
        caller_ref="control:race",
        authentication_context_ref="auth:control-race",
        authenticated=True,
        disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ControlTaskScope.OWNER,
        authority_refs=(
            CONTROL_TASK_CANCEL_AUTHORITY
            if operation == "llm.control.task.cancel"
            else CONTROL_TASK_FUSE_AUTHORITY,
        ),
    )
    return service, caller, final_public_task_ref(record)


@pytest.mark.parametrize(
    "operation",
    ("llm.control.task.cancel", "llm.control.task.fuse"),
)
@pytest.mark.parametrize("land_terminal", (False, True))
def test_control_mutation_failure_converges_only_to_scope_visible_final_ledger(
    tmp_path: Path,
    operation: str,
    land_terminal: bool,
) -> None:
    service, caller, execution_ref = _control_race_service(
        tmp_path / f"{operation.rsplit('.', 1)[-1]}-{int(land_terminal)}",
        operation=operation,
        land_terminal=land_terminal,
    )
    response = service.dispatch(
        {
            "schema_version": "2.0",
            "operation": operation,
            "caller_idempotency_key": "control-terminal-race",
            "execution_ref": execution_ref,
            "reason": "Exercise deterministic terminal convergence.",
        },
        caller=caller,
    )

    if land_terminal:
        assert response.disposition.name == "ALREADY_TERMINAL"
        assert response.lifecycle_state is TaskLifecycleState.TERMINAL
        assert response.receipt is None
        assert response.error is None
        if operation == "llm.control.task.fuse":
            assert response.fuse_sha256 is None
    else:
        assert response.disposition.value == "rejected"
        assert response.lifecycle_state is None
        assert response.receipt is None
        assert response.error is not None and response.error.retryable


def test_control_service_authenticates_before_inspecting_unknown_payload(
    tmp_path: Path,
) -> None:
    service, _caller, _execution_ref = _control_race_service(
        tmp_path / "authentication-order",
        operation="llm.control.task.cancel",
        land_terminal=False,
    )
    with pytest.raises(StandardPortAuthorizationError):
        service.dispatch(  # type: ignore[arg-type]
            object(),
            caller=object(),
        )


def _task_cancel_transition_service(
    root: Path,
    *,
    terminal_after_first_read: bool,
):
    record = _standard_terminal_record(
        f"task-cancel-transition-{int(terminal_after_first_read)}",
        caller_ref="caller:task-cancel-transition",
        finalized_at_unix_ms=20,
    )
    durable_store = TaskExecutionStore(root)
    _create_live_task(durable_store, record)
    terminal_projection, terminal_inbox = durable_store.read_projections(
        record.task_execution_id
    )
    terminal_task = terminal_projection.task_execution
    assert terminal_task is not None
    active_projection = terminal_projection.model_copy(
        update={
            "task_execution": terminal_task.model_copy(
                update={
                    "lifecycle_state": TaskLifecycleState.FINALIZING,
                    "terminal_disposition": None,
                    "final_ledger_record_id": None,
                }
            )
        }
    )
    reads = {"count": 0}

    def read_projections(execution_id: str):
        assert execution_id == record.task_execution_id
        reads["count"] += 1
        projection = (
            terminal_projection
            if terminal_after_first_read and reads["count"] > 1
            else active_projection
        )
        return projection, terminal_inbox

    task_store = SimpleNamespace(
        list_live_execution_ids=lambda: (record.task_execution_id,),
        has_live_task=lambda execution_id: execution_id == record.task_execution_id,
        read_projections=read_projections,
    )
    final_store = SimpleNamespace(
        list_records=lambda: (),
        load_record=lambda _execution_id: None,
    )

    class ConflictLifecycle:
        def request_cancel(self, execution_id: str, **_kwargs):
            assert execution_id == record.task_execution_id
            assert reads["count"] == 1
            raise LifecycleConflictError("injected unrelated lifecycle conflict")

    origin = _origin("owner-1", caller_ref=record.caller_ref)
    caller = StandardTaskCallerGrant(
        origin=origin,
        allowed_task_port_refs=("port:test",),
    )
    service = StandardTaskPortService(
        admission=SimpleNamespace(authenticate_origin=lambda value: value),
        task_store=task_store,  # type: ignore[arg-type]
        final_store=final_store,  # type: ignore[arg-type]
        lifecycle=ConflictLifecycle(),  # type: ignore[arg-type]
        control_settings=object(),  # type: ignore[arg-type]
        clock=lambda: 21,
    )
    return service, caller, final_public_task_ref(record), reads


def test_task_cancel_reports_live_terminal_before_final_ledger_as_already_terminal(
    tmp_path: Path,
) -> None:
    record = _standard_terminal_record(
        "task-cancel-live-terminal",
        caller_ref="caller:task-cancel-live-terminal",
        finalized_at_unix_ms=20,
    )
    task_store = TaskExecutionStore(tmp_path / "live-terminal")
    _create_live_task(task_store, record)

    class UnusedLifecycle:
        def request_cancel(self, *_args, **_kwargs):
            raise AssertionError("terminal Task cancellation reached lifecycle mutation")

    origin = _origin("owner-1", caller_ref=record.caller_ref)
    caller = StandardTaskCallerGrant(
        origin=origin,
        allowed_task_port_refs=("port:test",),
    )
    service = StandardTaskPortService(
        admission=SimpleNamespace(authenticate_origin=lambda value: value),
        task_store=task_store,
        final_store=FinalLedgerStore(tmp_path / "live-terminal"),
        lifecycle=UnusedLifecycle(),  # type: ignore[arg-type]
        control_settings=object(),  # type: ignore[arg-type]
        clock=lambda: 21,
    )

    response = service.dispatch(
        {
            "schema_version": "2.0",
            "operation": "llm.task.cancel",
            "caller_idempotency_key": "cancel-live-terminal",
            "execution_ref": final_public_task_ref(record),
            "reason": "Observe the terminal-before-publication state.",
        },
        caller=caller,
    )

    assert response.disposition.value == "already_terminal"
    assert response.lifecycle_state is TaskLifecycleState.TERMINAL
    assert response.error is None


def test_task_cancel_conflict_refreshes_live_terminal_state(
    tmp_path: Path,
) -> None:
    service, caller, execution_ref, reads = _task_cancel_transition_service(
        tmp_path / "terminal-race",
        terminal_after_first_read=True,
    )

    response = service.dispatch(
        {
            "schema_version": "2.0",
            "operation": "llm.task.cancel",
            "caller_idempotency_key": "cancel-terminal-race",
            "execution_ref": execution_ref,
            "reason": "Exercise deterministic terminal convergence.",
        },
        caller=caller,
    )

    assert reads["count"] == 2
    assert response.disposition.value == "already_terminal"
    assert response.lifecycle_state is TaskLifecycleState.TERMINAL
    assert response.error is None


def test_task_cancel_does_not_swallow_unrelated_lifecycle_conflict(
    tmp_path: Path,
) -> None:
    service, caller, execution_ref, reads = _task_cancel_transition_service(
        tmp_path / "unrelated-conflict",
        terminal_after_first_read=False,
    )

    with pytest.raises(
        LifecycleConflictError,
        match="injected unrelated lifecycle conflict",
    ):
        service.dispatch(
            {
                "schema_version": "2.0",
                "operation": "llm.task.cancel",
                "caller_idempotency_key": "cancel-unrelated-conflict",
                "execution_ref": execution_ref,
                "reason": "Preserve an unrelated conflict.",
            },
            caller=caller,
        )

    assert reads["count"] == 2


def test_task_monitor_projects_bounded_canonical_budget_and_effect_start_facts(
    tmp_path: Path,
) -> None:
    stack = _budget_stack(tmp_path / "monitor-budget")
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    budget = stack.governor.read_state(stack.execution_id)
    active_budget = budget.model_copy(update={
        "root_remaining": budget.root_remaining.model_copy(update={
            "wall_time_ms": BudgetMeasurement.unknown(),
        }),
    })
    # Projection-only doubles carry deliberately sensitive fields. The real B06
    # fold and read scope above remain the authority for all budget facts.
    secret = "PRIVATE-provider-channel-key-prompt-tool-args-cookie-file-path"
    children = tuple(
        SimpleNamespace(
            child_identity=_child_identity(),
            child_name_lease=SimpleNamespace(name_snapshot=_child_name()),
            assignment_id=f"assignment:{index}",
            updated_at_unix_ms=index,
            work_disposition=ChildWorkDisposition.RUNNING,
            delivery_state=ChildDeliveryState.NONE,
            resource_state=ChildResourceState.LEASED,
            parent_review=ParentReviewDisposition.PENDING,
            report_missing=False,
            delegated_objective=secret,
            private_route_fingerprint=secret,
        )
        for index in range(MAX_CONTROL_MONITOR_ITEMS + 1)
    )
    authorizations = tuple(
        SimpleNamespace(
            kind="provider" if index % 2 else "tool",
            authorized_sequence=index + 2,
            trusted_now_unix_ms=100 + index,
            authorization_payload_sha256=f"{index:064x}",
            request=secret,
        )
        for index in range(MAX_CONTROL_MONITOR_ITEMS + 1)
    )
    last = authorizations[-1]
    receipt = SimpleNamespace(
        authorization_payload_sha256=last.authorization_payload_sha256,
        committed_sequence=100,
        sink_claim=SimpleNamespace(started_at_unix_ms=200, sink_claim_receipt=secret),
    )
    projected_view = SimpleNamespace(
        **{
            **view.__dict__,
            "current_session": view.current_session,
            "child_assignments": children,
            "effect_start_authorizations": authorizations,
            "effect_start_receipts": (receipt,),
        }
    )
    settings = SimpleNamespace(snapshot=lambda: SimpleNamespace(
        settings=SimpleNamespace(agent_name_display_locale=DisplayLanguage.EN)
    ))
    service = ControlCommandService(
        control_settings=settings,
        task_store=stack.task_store,
        final_store=object(),
        lifecycle=SimpleNamespace(read_lifecycle_view=lambda _execution_id: projected_view),
        budget=SimpleNamespace(read_state=lambda _execution_id: active_budget),
        scheduler=object(),
        provider_health=lambda: {},
        clock=lambda: 200,
    )
    result = service._task_state(
        "task:" + "a" * 64,
        _ResolvedControlTask(kind="active", execution_id=stack.execution_id),
    )
    assert result.budget.hard_limits == budget.envelope.policy.hard_limits
    assert result.budget.soft_remaining == budget.soft_remaining
    assert result.budget.root_remaining == active_budget.root_remaining
    assert result.budget.root_remaining.wall_time_ms.state.value == "unknown"
    assert result.budget.root_remaining.wall_time_ms.value is None
    assert result.budget.total_known_consumed == budget.total_known_consumed
    assert result.budget.grant_count == 1
    assert result.budget.reservation_count == len(budget.reservations)
    assert len(result.children) == MAX_CONTROL_MONITOR_ITEMS
    assert result.children[0].updated_at_unix_ms == MAX_CONTROL_MONITOR_ITEMS
    assert result.children_truncated is True
    assert len(result.recent_effect_attempts) == MAX_CONTROL_MONITOR_ITEMS
    assert result.effect_attempt_count == MAX_CONTROL_MONITOR_ITEMS + 1
    assert result.effect_attempts_truncated is True
    assert result.recent_effect_attempts[0].start_state == "started"
    assert result.recent_effect_attempts[0].started_at_unix_ms == 200
    assert result.recent_effect_attempts[1].start_state == "authorized"
    assert result.recent_effect_attempts[1].started_at_unix_ms is None
    assert secret not in result.model_dump_json()
    assert stack.lifecycle.read_lifecycle_view(stack.execution_id).head_sequence == view.head_sequence


def test_terminal_monitor_preserves_unknown_budget_without_reopening_task() -> None:
    record = _standard_terminal_record(
        "terminal-monitor-unknown", caller_ref="caller:monitor", finalized_at_unix_ms=20
    )
    record = record.model_copy(update={"budget_summary": record.budget_summary.model_copy(update={
        "remaining_unknown_dimensions": ("wall_time_ms",),
        "unknown_liability_refs": ("private:liability",),
        "canonical_budget_state_sha256": "b" * 64,
    })})
    service = ControlCommandService(
        control_settings=SimpleNamespace(snapshot=lambda: SimpleNamespace(
            settings=SimpleNamespace(agent_name_display_locale=DisplayLanguage.EN)
        )),
        task_store=object(),
        final_store=object(),
        lifecycle=object(),
        budget=object(),
        scheduler=object(),
        provider_health=lambda: {},
        clock=lambda: 21,
    )
    state = service._task_state(
        final_public_task_ref(record),
        _ResolvedControlTask(kind="final", execution_id=record.task_execution_id, final_record=record),
    )
    assert state.budget.root_remaining.wall_time_ms.state.value == "unknown"
    assert state.budget.root_remaining.wall_time_ms.value is None
    assert "input_tokens" not in state.budget.model_dump_json()
    assert state.budget.reservation_count is None
    assert state.budget.unknown_liability_count == 1
    assert "private:liability" not in state.model_dump_json()
    assert state.recent_effect_attempts is None


def test_terminal_monitor_projects_fresh_framework_budget_union() -> None:
    record = _standard_terminal_record(
        "terminal-monitor-framework", caller_ref="caller:monitor", finalized_at_unix_ms=20
    )
    remaining = FrameworkRemainingBudgetVector(
        **{
            field: BudgetMeasurement.known(0)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    record = record.model_copy(update={
        "budget_summary": FrameworkBudgetProjection(
            source="final-ledger",
            hard_envelope_sha256="a" * 64,
            total_granted=FrameworkBudgetVector(main_lease_ms=10),
            total_consumed=FrameworkBudgetVector(wall_time_ms=3),
            total_refunded=FrameworkBudgetVector(),
            remaining=remaining,
            grant_count=1,
            reservation_count=2,
            dispatch_count=1,
            settlement_count=1,
            emergency_fused=False,
            canonical_budget_state_sha256="b" * 64,
        ),
    })
    service = ControlCommandService(
        control_settings=SimpleNamespace(snapshot=lambda: SimpleNamespace(
            settings=SimpleNamespace(agent_name_display_locale=DisplayLanguage.EN)
        )),
        task_store=object(),
        final_store=object(),
        lifecycle=object(),
        budget=object(),
        scheduler=object(),
        provider_health=lambda: {},
        clock=lambda: 21,
    )
    state = service._task_state(
        final_public_task_ref(record),
        _ResolvedControlTask(kind="final", execution_id=record.task_execution_id, final_record=record),
    )
    assert state.budget.total_known_consumed.wall_time_ms == 3
    assert state.budget.total_granted is not None
    assert state.budget.total_granted.main_lease_ms == 10
    assert state.budget.reservation_count == 2
    assert state.budget.dispatch_count == 1
    assert "input_tokens" not in state.budget.model_dump_json()


def test_task_resolution_hints_are_bounded_lru_locators() -> None:
    hints = _StandardTaskResolutionHints(limit=2)
    hints.remember("task:" + "a" * 64, "execution-a")
    hints.remember("task:" + "b" * 64, "execution-b")

    assert hints.execution_id_for("task:" + "a" * 64) == "execution-a"
    hints.remember("task:" + "c" * 64, "execution-c")

    assert hints.execution_id_for("task:" + "b" * 64) is None
    assert hints.execution_id_for("task:" + "a" * 64) == "execution-a"
    assert hints.execution_id_for("task:" + "c" * 64) == "execution-c"


def test_default_task_resolution_hints_bound_and_kernel_isolation() -> None:
    hints = _StandardTaskResolutionHints()
    for ordinal in range(4097):
        digest = f"{ordinal:064x}"
        hints.remember("task:" + digest, f"execution-{ordinal}")

    assert hints.execution_id_for("task:" + f"{0:064x}") is None
    assert (
        hints.execution_id_for("task:" + f"{4096:064x}")
        == "execution-4096"
    )
    restarted_kernel_hints = _StandardTaskResolutionHints()
    assert restarted_kernel_hints.execution_id_for(
        "task:" + f"{4096:064x}"
    ) is None


def test_task_resolution_hints_are_thread_safe_within_the_bound() -> None:
    hints = _StandardTaskResolutionHints()

    def remember_and_read(ordinal: int) -> bool:
        execution_ref = "task:" + f"{ordinal:064x}"
        execution_id = f"execution-{ordinal}"
        hints.remember(execution_ref, execution_id)
        return hints.execution_id_for(execution_ref) == execution_id

    with ThreadPoolExecutor(max_workers=8) as executor:
        assert all(executor.map(remember_and_read, range(512)))


def test_cleaned_task_hint_is_evicted_before_the_slow_not_found_fallback() -> None:
    origin = _origin("cleaned-hint", caller_ref="caller:cleaned-hint")
    caller = StandardTaskCallerGrant(
        origin=origin,
        allowed_task_port_refs=("port:test",),
    )
    execution_ref = "task:" + "d" * 64
    execution_id = "cleaned-execution"
    hints = _StandardTaskResolutionHints()
    hints.remember(execution_ref, execution_id)
    scans = {"final": 0, "live": 0}

    def list_final_records():
        scans["final"] += 1
        return ()

    def list_live_execution_ids():
        scans["live"] += 1
        return ()

    service = StandardTaskPortService(
        admission=SimpleNamespace(),
        task_store=SimpleNamespace(
            has_live_task=lambda _execution_id: False,
            list_live_execution_ids=list_live_execution_ids,
        ),
        final_store=SimpleNamespace(
            load_record=lambda _execution_id: None,
            list_records=list_final_records,
        ),
        lifecycle=SimpleNamespace(),
        control_settings=SimpleNamespace(),
        clock=lambda: 0,
        resolution_hints=hints,
    )

    assert service._resolve(execution_ref, caller=caller, origin=origin) is None
    assert hints.execution_id_for(execution_ref) is None
    assert scans == {"final": 1, "live": 1}


def test_kernel_task_dispatch_paths_share_scoped_resolution_hints(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    authority = StandardPortAuthorityRegistry()
    caller = StandardTaskCallerGrant(
        origin=_origin("hint-owner", caller_ref="caller:hint-primary"),
        allowed_task_port_refs=("port:test",),
    )
    task_evidence = authority.register_task(caller)
    foreign_evidence = authority.register_task(
        StandardTaskCallerGrant(
            origin=_origin("hint-owner", caller_ref="caller:hint-foreign"),
            allowed_task_port_refs=("port:test",),
        )
    )
    control_evidence = authority.register_control(
        StandardControlCallerGrant(
            owner=caller.origin.owner,
            caller_ref="control:hint-owner",
            authentication_context_ref="auth:control-hint-owner",
            authenticated=True,
            disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
            task_scope=ControlTaskScope.WORKBENCH_MANAGEMENT,
            authority_refs=(CONTROL_TASK_OBSERVATION_READ_AUTHORITY,),
        )
    )
    authority.seal()
    graph = _graph(
        tmp_path / "hint-data",
        tmp_path / "hint-config",
        require_dispatch=False,
        complete_startup_handoff=True,
        standard_port_authority=authority,
    )
    application = graph.issue()
    task_port = application.issue_task_port(evidence=task_evidence)
    foreign_port = application.issue_task_port(evidence=foreign_evidence)
    control_port = application.issue_control_port(evidence=control_evidence)
    try:
        submitted = task_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.task.submit",
                "caller_idempotency_key": "resolution-hint-submit",
                "task_port_ref": "port:test",
                "goal": "Exercise one kernel-owned Task locator.",
                "acceptance_contract": {
                    "summary": "Keep canonical scope checks on the fast path.",
                    "criteria": ["Resolve only the authenticated caller's task."],
                    "forbidden_outcomes": ["Cache Task state or permissions."],
                    "output_schema_ref": None,
                },
                "context": {},
                "task_files": [],
                "asset_bindings": [],
                "business_input": {},
            }
        )
        assert submitted.execution_ref is not None
        execution_ref = submitted.execution_ref

        def forbid_global_inventory(*_args, **_kwargs):
            raise AssertionError("known Task lookup performed a global inventory scan")

        with monkeypatch.context() as patch:
            patch.setattr(
                graph.composition.task_store,
                "list_live_execution_ids",
                forbid_global_inventory,
            )
            patch.setattr(
                graph.composition.admission.scheduler._final_store,
                "list_records",
                forbid_global_inventory,
            )
            trusted_host_lookup = application.dispatch_trusted_host_task(
                caller=caller,
                payload={
                    "schema_version": "2.0",
                    "operation": "llm.task.get",
                    "execution_ref": execution_ref,
                },
            )
            assert trusted_host_lookup.disposition.value == "active"
            assert task_port.call(
                {
                    "schema_version": "2.0",
                    "operation": "llm.task.get",
                    "execution_ref": execution_ref,
                }
            ).disposition.value == "active"
            assert foreign_port.call(
                {
                    "schema_version": "2.0",
                    "operation": "llm.task.get",
                    "execution_ref": execution_ref,
                }
            ).disposition.value == "not_found"
            observed = control_port.call(
                {
                    "schema_version": "2.0",
                    "operation": "llm.control.observation.task.get",
                    "execution_ref": execution_ref,
                }
            )
            assert observed.disposition.value == "active"
            assert observed.task is not None
            assert observed.task.execution_ref == execution_ref
    finally:
        graph.close()


def test_standard_ports_call_unique_kernel_without_external_effects(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    authority = StandardPortAuthorityRegistry()
    task_grant = StandardTaskCallerGrant(
        origin=_origin("owner-1", caller_ref="caller:primary"),
        allowed_task_port_refs=("port:test",),
    )
    task_evidence = authority.register_task(task_grant)
    foreign_task_evidence = authority.register_task(
        StandardTaskCallerGrant(
            origin=_origin("owner-1", caller_ref="caller:foreign"),
            allowed_task_port_refs=("port:test",),
        )
    )
    control_grant = StandardControlCallerGrant(
        owner=task_grant.origin.owner,
        caller_ref="workbench-settings-test",
        authentication_context_ref="auth:workbench-settings-test",
        authenticated=True,
        disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
        task_scope=ControlTaskScope.OWNER,
        authority_refs=(
            CONTROL_CATALOG_READ_AUTHORITY,
            CONTROL_MODEL_OPTIONS_READ_AUTHORITY,
            CONTROL_SETTINGS_READ_AUTHORITY,
            CONTROL_SETTINGS_WRITE_AUTHORITY,
            CONTROL_TASK_CANCEL_AUTHORITY,
            CONTROL_TASK_FUSE_AUTHORITY,
            CONTROL_DIAGNOSTICS_AUTHORITY,
        ),
    )
    control_evidence = authority.register_control(control_grant)
    assert ControlCommandService._command_id(
        caller=control_grant,
        operation="llm.control.apply",
        caller_idempotency_key="stable-command-key",
    ) == ControlCommandService._command_id(
        caller=control_grant.model_copy(
            update={"authentication_context_ref": "auth:rotated-context"}
        ),
        operation="llm.control.apply",
        caller_idempotency_key="stable-command-key",
    )
    limited_control_evidence = authority.register_control(
        StandardControlCallerGrant(
            owner=task_grant.origin.owner,
            caller_ref="workbench-settings-limited",
            authentication_context_ref="auth:workbench-settings-limited",
            authenticated=True,
            disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
            task_scope=ControlTaskScope.OWNER,
            authority_refs=(CONTROL_SETTINGS_READ_AUTHORITY,),
        )
    )
    authority.seal()
    graph = _graph(
        tmp_path / "data",
        tmp_path / "config",
        require_dispatch=False,
        complete_startup_handoff=True,
        standard_port_authority=authority,
    )
    physical_provider_calls: list[tuple[object, ...]] = []

    def forbidden_provider(*arguments, **_kwargs):
        physical_provider_calls.append(arguments)
        raise AssertionError("standard port attempted a physical provider call")

    monkeypatch.setattr(runtime_module, "ProviderClient", forbidden_provider)
    split_control_plan = KernelControlPlanePlan(
        config_dir=graph.control_plane_plan.config_dir,
        model_options=graph.control_plane_plan.model_options,
        name_catalog=NameCatalog.load_managed(),
        consultation_policies={},
    )
    with pytest.raises(KernelConflictError, match="one managed Agent name catalog"):
        create_workbench_v2_production_kernel(
            composition=graph.composition,
            effect_queue=graph.queue,
            provider_runtime_plan=graph.runtime_plan,
            provider_routes=(graph.registration,),
            control_plane_plan=split_control_plan,
            standard_port_authority=authority,
            web_runtime_plan=graph.web_runtime_plan,
        )
    application = graph.issue()
    task_port = application.issue_task_port(evidence=task_evidence)
    foreign_task_port = application.issue_task_port(evidence=foreign_task_evidence)
    control_port = application.issue_control_port(evidence=control_evidence)
    limited_control_port = application.issue_control_port(
        evidence=limited_control_evidence
    )
    for forbidden_operation in (
        "startup",
        "reconcile",
        "dispatch_claimed",
        "compose_web_runtime",
        "compose_tool_runtime",
        "finalize_execution",
        "stop",
    ):
        assert not hasattr(task_port, forbidden_operation)
        assert not hasattr(control_port, forbidden_operation)
    client = TemporaryStandardPortClient(
        task_port,
        control_port=control_port,
    )
    submit_payload = {
        "schema_version": "2.0",
        "operation": "llm.task.submit",
        "caller_idempotency_key": "b14a-runtime-submit-1",
        "task_port_ref": "port:test",
        "goal": "Exercise the bounded standard Task interface.",
        "acceptance_contract": {
            "summary": "Observe admission, lookup, listing, and cancellation.",
            "criteria": ["Use the unique Workbench kernel."],
            "forbidden_outcomes": ["Dispatch a physical provider."],
            "output_schema_ref": None,
        },
        "context": {},
        "task_files": [],
        "asset_bindings": [],
        "business_input": {"test_case": "b14a-standard-port"},
    }
    execution_ref: str | None = None
    try:
        submitted = client.task(submit_payload)
        assert submitted["admitted"] is True
        assert submitted["lifecycle_state"] == "queued"
        execution_ref = str(submitted["execution_ref"])
        assert execution_ref.startswith("task:")
        assert "execution_id" not in submitted

        replay = client.task(submit_payload)
        assert replay == submitted

        lookup = client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.get",
                "execution_ref": execution_ref,
            }
        )
        assert lookup["disposition"] == "active"
        assert lookup["task"]["execution_ref"] == execution_ref
        assert lookup["task"]["lifecycle_state"] == "queued"

        listing = client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.list",
                "limit": 200,
            }
        )
        assert execution_ref in {
            item["execution_ref"] for item in listing["tasks"]
        }

        foreign_client = TemporaryStandardPortClient(
            foreign_task_port,
        )
        foreign_lookup = foreign_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.get",
                "execution_ref": execution_ref,
            }
        )
        assert foreign_lookup["disposition"] == "not_found"
        assert foreign_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.list",
                "limit": 200,
            }
        )["tasks"] == []

        cancelled = client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.cancel",
                "caller_idempotency_key": "b14a-runtime-cancel-1",
                "execution_ref": execution_ref,
                "reason": "Close the bounded interface exercise.",
            }
        )
        assert cancelled["disposition"] == "cancelling"
        assert cancelled["lifecycle_state"] == "cancelling"
        replayed_cancel = client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.cancel",
                "caller_idempotency_key": "b14a-runtime-cancel-1",
                "execution_ref": execution_ref,
                "reason": "Close the bounded interface exercise.",
            }
        )
        assert replayed_cancel["disposition"] == "already_cancelling"
        assert client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.get",
                "execution_ref": execution_ref,
            }
        )["task"]["lifecycle_state"] == "cancelling"

        catalog = client.control(
            {"schema_version": "2.0", "operation": "llm.control.catalog"}
        )
        assert {
            item["command_ref"]
            for item in catalog["commands"]
            if item["available"]
        } == {
            "llm.control.catalog",
            "llm.control.snapshot",
            "llm.control.apply",
            "llm.control.task.cancel",
            "llm.control.task.fuse",
            "llm.control.diagnostics",
            "llm.control.diagnostics.capture",
        }
        snapshot = client.control(
            {"schema_version": "2.0", "operation": "llm.control.snapshot"}
        )
        assert snapshot["settings"]["settings_revision"] == 1
        encoded_snapshot = str(snapshot).casefold()
        for forbidden in (
            "api_key",
            "base_url",
            "channel_id",
            "credential",
            "private_route_binding",
            "provider_id",
        ):
            assert forbidden not in encoded_snapshot

        applied = client.control(
            {
                "schema_version": "2.0",
                "operation": "llm.control.apply",
                "caller_idempotency_key": "b14a-control-apply-1",
                "expected_settings_revision": 1,
                "patch": {"active_main_slots": 6},
            }
        )
        assert applied["disposition"] == "applied"
        assert applied["settings_revision"] == 2
        assert applied["changes"] == [
            {
                "field_name": "active_main_slots",
                "effect_boundary": "next-acquisition",
            }
        ]

        fuse_submission = client.task(
            {
                **submit_payload,
                "caller_idempotency_key": "b14a-runtime-fuse-submit-1",
                "goal": "Exercise the atomic administrative emergency stop.",
            }
        )
        fuse_ref = fuse_submission["execution_ref"]
        fuse_payload = {
            "schema_version": "2.0",
            "operation": "llm.control.task.fuse",
            "caller_idempotency_key": "b14a-control-fuse-1",
            "execution_ref": fuse_ref,
            "reason": "Stop this queued Task through the controller fuse.",
        }
        fused = client.control(fuse_payload)
        assert fused["disposition"] == "activated"
        assert fused["lifecycle_state"] == "cancelling"
        assert len(fused["fuse_sha256"]) == 64
        assert fused["receipt"]["replayed"] is False
        replayed_fuse = client.control(fuse_payload)
        assert replayed_fuse["disposition"] == "replayed"
        assert replayed_fuse["receipt"]["replayed"] is True
        assert {
            key: value
            for key, value in replayed_fuse["receipt"].items()
            if key != "replayed"
        } == {
            key: value
            for key, value in fused["receipt"].items()
            if key != "replayed"
        }
        assert (
            replayed_fuse["receipt"]["domain_receipt_ref"]
            == fused["receipt"]["domain_receipt_ref"]
        )
        fused_state = client.control(
            {
                "schema_version": "2.0",
                "operation": "llm.control.diagnostics",
                "view": "task-state",
                "execution_ref": fuse_ref,
                "limit": 50,
            }
        )["task_state"]
        assert fused_state["cancel_requested"] is True
        assert fused_state["emergency_fused"] is True
        assert fused_state["main_agent"]["display_name"]
        assert fused_state["main_agent"]["logical_state"] is not None
        assert fused_state["children"] == []
        assert fused_state["children_truncated"] is False
        assert fused_state["budget"]["source"] == "b06"
        assert fused_state["ledger"]["source"] == "task-ledger"
        assert fused_state["ledger"]["last_sequence"] > 0
        assert fused_state["recent_effect_attempts"] == []
        assert fused_state["effect_attempt_count"] == 0
        assert fused_state["effect_attempts_truncated"] is False
        assert "goal" not in fused_state
        assert "display_title" not in fused_state["main_agent"]

        control_cancel_submission = client.task(
            {
                **submit_payload,
                "caller_idempotency_key": "b14a-runtime-control-cancel-submit-1",
                "goal": "Exercise the ordinary Control cancellation path.",
            }
        )
        control_cancel_payload = {
            "schema_version": "2.0",
            "operation": "llm.control.task.cancel",
            "caller_idempotency_key": "b14a-control-cancel-1",
            "execution_ref": control_cancel_submission["execution_ref"],
            "reason": "Cancel this queued Task through ordinary control.",
        }
        control_cancelled = client.control(control_cancel_payload)
        assert control_cancelled["disposition"] == "cancelling"
        assert control_cancelled["lifecycle_state"] == "cancelling"
        assert control_cancelled["receipt"]["replayed"] is False
        control_cancel_replay = client.control(control_cancel_payload)
        assert control_cancel_replay["disposition"] == "already_cancelling"
        assert control_cancel_replay["receipt"]["replayed"] is True
        assert (
            control_cancel_replay["receipt"]["domain_receipt_ref"]
            == control_cancelled["receipt"]["domain_receipt_ref"]
        )
        control_cancel_conflict = client.control(
            {
                **control_cancel_payload,
                "reason": "Reuse the command key for a different request.",
            }
        )
        assert control_cancel_conflict["disposition"] == "rejected"
        assert (
            control_cancel_conflict["error"]["code"]
            == "control_idempotency_conflict"
        )
        limited_client = TemporaryStandardPortClient(
            task_port,
            control_port=limited_control_port,
        )
        limited_snapshot = limited_client.control(
            {"schema_version": "2.0", "operation": "llm.control.snapshot"}
        )
        assert limited_snapshot["model_settings"] is None
        assert limited_snapshot["model_options"] is None
        with pytest.raises(StandardPortAuthorizationError):
            limited_control_port.call(
                {
                    "schema_version": "malformed-before-authority",
                    "operation": "llm.control.apply",
                }
            )
        with pytest.raises(StandardPortAuthorizationError):
            application.issue_control_port(
                evidence=task_evidence,  # type: ignore[arg-type]
            )
        assert physical_provider_calls == []
    finally:
        graph.close()

    assert execution_ref is not None
    with pytest.raises(KernelDormantError):
        task_port.call(
            {
                "schema_version": "2.0",
                "operation": "llm.task.get",
                "execution_ref": execution_ref,
            },
        )


def test_terminal_candidate_window_remains_pollable_until_final_ledger_publishes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    (
        execution_id,
        task_store,
        _allocator,
        lifecycle,
        final_store,
        finalizing,
    ) = _finalizing_stack(tmp_path / "terminal-candidate-window")
    candidate = _candidate(final_store, finalizing)
    final_store.prepare_final_candidate(
        candidate,
        task_store=task_store,
        lifecycle_controller=lifecycle,
    )
    lifecycle.commit_terminal_from_final_candidate(
        execution_id,
        final_store=final_store,
        candidate_id=candidate.candidate_id,
        command_id=candidate.terminal_command_id,
    )
    assert final_store.load_record(execution_id) is None

    origin = finalizing.task_execution.origin
    caller = StandardTaskCallerGrant(
        origin=origin,
        allowed_task_port_refs=(finalizing.task_execution.task_port_ref,),
    )
    service = StandardTaskPortService(
        admission=SimpleNamespace(authenticate_origin=lambda value: value),
        task_store=task_store,
        final_store=final_store,
        lifecycle=lifecycle,
        control_settings=SimpleNamespace(
            snapshot=lambda: SimpleNamespace(
                settings=SimpleNamespace(
                    agent_name_display_locale=DisplayLanguage.EN,
                )
            )
        ),
        clock=lambda: candidate.record.finalized_at_unix_ms,
    )
    execution_ref = final_public_task_ref(candidate.record)

    def call(operation: str, **fields):
        return service.dispatch(
            {"schema_version": "2.0", "operation": operation, **fields},
            caller=caller,
        )

    interim = call("llm.task.get", execution_ref=execution_ref)
    assert interim.task is not None
    assert interim.task.lifecycle_state is TaskLifecycleState.FINALIZING
    assert interim.task.terminal_disposition is None
    assert interim.task.finalized_at_unix_ms is None

    with monkeypatch.context() as patch:
        def corrupt_target_projection(_execution_id):
            raise LedgerCorruptionError("injected canonical Task corruption")

        patch.setattr(task_store, "read_projections", corrupt_target_projection)
        with pytest.raises(LedgerCorruptionError, match="canonical Task corruption"):
            call("llm.task.get", execution_ref=execution_ref)

    listed = call("llm.task.list", limit=50)
    assert [item.execution_ref for item in listed.tasks] == [execution_ref]
    assert listed.tasks[0].lifecycle_state is TaskLifecycleState.FINALIZING
    assert call("llm.task.terminal-report.pull", limit=50).reports == ()

    original_final_inventory = final_store.list_records
    allow_final_publication_inventory = [False]

    def forbid_global_inventory():
        if allow_final_publication_inventory[0]:
            return original_final_inventory()
        raise AssertionError("hinted final lookup performed a global inventory scan")

    def publish_final_during_missing_live_read(observed_execution_id):
        assert observed_execution_id == execution_id
        allow_final_publication_inventory[0] = True
        try:
            assert final_store.promote_final_candidate(
                execution_id=execution_id,
                candidate_id=candidate.candidate_id,
                task_store=task_store,
            ) == candidate.record
        finally:
            allow_final_publication_inventory[0] = False
        raise LedgerConflictError("live Task disappeared during final publication")

    with monkeypatch.context() as patch:
        patch.setattr(final_store, "list_records", forbid_global_inventory)
        patch.setattr(
            task_store, "list_live_execution_ids", forbid_global_inventory
        )
        patch.setattr(
            task_store,
            "read_projections",
            publish_final_during_missing_live_read,
        )
        final = call("llm.task.get", execution_ref=execution_ref)
        focused_reports = call(
            "llm.task.terminal-report.pull",
            execution_ref=execution_ref,
            limit=1,
        ).reports
        assert len(focused_reports) == 1
        acknowledged = call(
            "llm.task.terminal-report.ack",
            caller_idempotency_key="hinted-terminal-ack",
            report_ref=focused_reports[0].report_ref,
            disposition="accepted",
            reason=None,
        )
    assert final.task is not None
    assert final.task.lifecycle_state is TaskLifecycleState.TERMINAL
    assert final.task.terminal_disposition is candidate.record.terminal_disposition
    assert final.task.finalized_at_unix_ms == candidate.record.finalized_at_unix_ms
    assert acknowledged.acknowledged is True
    assert call("llm.task.terminal-report.pull", limit=50).reports == ()


def test_control_task_state_projects_one_ordered_finalization_transition(
    tmp_path: Path,
) -> None:
    (
        execution_id,
        task_store,
        _allocator,
        lifecycle,
        final_store,
        finalizing,
    ) = _finalizing_stack(tmp_path / "control-terminal-transition")
    candidate = _candidate(final_store, finalizing)
    final_store.prepare_final_candidate(
        candidate,
        task_store=task_store,
        lifecycle_controller=lifecycle,
    )
    lifecycle.commit_terminal_from_final_candidate(
        execution_id,
        final_store=final_store,
        candidate_id=candidate.candidate_id,
        command_id=candidate.terminal_command_id,
    )

    terminal_view = lifecycle.read_lifecycle_view(execution_id)
    assert terminal_view.task_execution.lifecycle_state is TaskLifecycleState.TERMINAL
    assert final_store.load_record(execution_id) is None
    budget = SimpleNamespace(
        generation=terminal_view.generation,
        envelope=None,
        fuse=None,
        continuation_decisions=(),
        reservations=(),
        aggregate_revision=0,
    )
    service = ControlCommandService(
        control_settings=SimpleNamespace(snapshot=lambda: SimpleNamespace(
            settings=SimpleNamespace(agent_name_display_locale=DisplayLanguage.EN)
        )),
        task_store=task_store,
        final_store=final_store,
        lifecycle=lifecycle,
        budget=SimpleNamespace(read_state=lambda _execution_id: budget),
        scheduler=object(),
        provider_health=lambda: {},
        clock=lambda: candidate.record.finalized_at_unix_ms,
    )
    execution_ref = final_public_task_ref(candidate.record)
    stale_active_resolution = _ResolvedControlTask(
        kind="active",
        execution_id=execution_id,
    )

    interim = service._task_state(execution_ref, stale_active_resolution)
    assert interim.lifecycle_state is TaskLifecycleState.FINALIZING
    assert interim.terminal_disposition is None
    assert interim.phase is terminal_view.task_execution.phase

    final_store.promote_final_candidate(
        execution_id=execution_id,
        candidate_id=candidate.candidate_id,
        task_store=task_store,
    )
    published = service._task_state(execution_ref, stale_active_resolution)
    assert published.lifecycle_state is TaskLifecycleState.TERMINAL
    assert published.terminal_disposition is candidate.record.terminal_disposition
    assert published.phase is None


def test_terminal_reports_pull_and_ack_stay_in_authenticated_caller_scope(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    authority = StandardPortAuthorityRegistry()
    primary_grant = StandardTaskCallerGrant(
        origin=_origin("owner-1", caller_ref="caller:primary"),
        allowed_task_port_refs=("port:test",),
    )
    primary_evidence = authority.register_task(primary_grant)
    foreign_evidence = authority.register_task(
        StandardTaskCallerGrant(
            origin=_origin("owner-1", caller_ref="caller:foreign"),
            allowed_task_port_refs=("port:test",),
        )
    )
    control_evidence = authority.register_control(
        StandardControlCallerGrant(
            owner=primary_grant.origin.owner,
            caller_ref="caller:terminal-diagnostics",
            authentication_context_ref="auth:terminal-diagnostics",
            authenticated=True,
            disclosure_class=ControlDisclosureClass.WORKBENCH_OWNER,
            task_scope=ControlTaskScope.OWNER,
            authority_refs=(CONTROL_DIAGNOSTICS_AUTHORITY,),
        )
    )
    beichen_owner_evidence = authority.register_control(
        StandardControlCallerGrant(
            owner=primary_grant.origin.owner,
            caller_ref="caller:beichen-owner-diagnostics",
            authentication_context_ref="auth:beichen-owner-diagnostics",
            authenticated=True,
            disclosure_class=ControlDisclosureClass.BEICHEN_FULL_CONTROL,
            task_scope=ControlTaskScope.OWNER,
            authority_refs=(CONTROL_DIAGNOSTICS_AUTHORITY,),
        )
    )
    from core.yichen_llm_workbench.v2.sidecar_runtime import _sidecar_grants

    # Exercise the production desktop grant, not a test-only broad scope.
    management_evidence = authority.register_control(
        _sidecar_grants("test-desktop-session")[2]
    )
    authority.seal()
    graph = _graph(
        tmp_path / "data",
        tmp_path / "config",
        require_dispatch=False,
        complete_startup_handoff=True,
        standard_port_authority=authority,
    )
    physical_provider_calls: list[tuple[object, ...]] = []

    def forbidden_provider(*arguments, **_kwargs):
        physical_provider_calls.append(arguments)
        raise AssertionError("terminal report port attempted a physical provider call")

    monkeypatch.setattr(runtime_module, "ProviderClient", forbidden_provider)
    application = graph.issue()
    primary_port = application.issue_task_port(evidence=primary_evidence)
    foreign_port = application.issue_task_port(evidence=foreign_evidence)
    control_port = application.issue_control_port(evidence=control_evidence)
    beichen_owner_control_port = application.issue_control_port(
        evidence=beichen_owner_evidence
    )
    management_control_port = application.issue_control_port(
        evidence=management_evidence
    )
    primary_client = TemporaryStandardPortClient(
        primary_port,
        control_port=control_port,
    )
    foreign_client = TemporaryStandardPortClient(foreign_port)
    beichen_owner_client = TemporaryStandardPortClient(
        primary_port,
        control_port=beichen_owner_control_port,
    )
    management_client = TemporaryStandardPortClient(
        primary_port,
        control_port=management_control_port,
    )
    primary_early = _standard_terminal_record(
        "terminal-primary-early",
        caller_ref="caller:primary",
        finalized_at_unix_ms=20,
    )
    primary_late = _standard_terminal_record(
        "terminal-primary-late",
        caller_ref="caller:primary",
        finalized_at_unix_ms=30,
    )
    foreign_record = _standard_terminal_record(
        "terminal-foreign",
        caller_ref="caller:foreign",
        finalized_at_unix_ms=10,
    )
    other_owner_record = _standard_terminal_record(
        "terminal-other-owner",
        caller_ref="caller:other-owner",
        finalized_at_unix_ms=40,
    ).model_copy(
        update={
            "owner": OwnerRef(
                owner_namespace="person/workbench",
                owner_id="owner-2",
            )
        }
    )
    final_store = graph.composition.admission.scheduler._final_store
    try:
        armed = management_client.control({
            "schema_version": "2.0",
            "operation": "llm.control.diagnostics.capture",
            "action": "arm-next-task",
            "window_ms": 120_000,
        })
        # This fixture already contains a queued task. Authorization succeeds,
        # but arming must not attach a capture to work that was already admitted.
        assert armed["state"] == "busy"
        for record in (
            primary_early,
            primary_late,
            foreign_record,
            other_owner_record,
        ):
            _create_live_task(graph.composition.task_store, record)
            final_store.commit_final_record(
                record,
                task_store=graph.composition.task_store,
            )

        final_state = primary_client.control(
            {
                "schema_version": "2.0",
                "operation": "llm.control.diagnostics",
                "view": "task-state",
                "execution_ref": final_public_task_ref(primary_early),
                "limit": 50,
            }
        )["task_state"]
        assert final_state["lifecycle_state"] == "terminal"
        assert final_state["cleanup_state"] == "pending"
        assert final_state["generation"] is None
        assert final_state["cancel_requested"] is None
        assert final_state["emergency_fused"] is False
        assert final_state["main_agent"]["display_name"]
        assert final_state["main_agent"]["logical_state"] is None
        assert final_state["main_agent"]["session_state"] is None
        assert final_state["budget"]["source"] == "final-ledger"
        assert final_state["budget"]["total_known_consumed"]["wall_time_ms"] == 75
        assert "input_tokens" not in final_state["budget"]["total_known_consumed"]
        assert final_state["budget"]["grant_count"] == 1
        assert final_state["budget"]["settlement_count"] == 1
        assert final_state["budget"]["reservation_count"] is None
        assert final_state["budget"]["dispatch_count"] is None
        assert final_state["budget"]["hard_limits"] is None
        assert final_state["ledger"]["last_sequence"] == primary_early.last_ledger_sequence
        assert final_state["recent_effect_attempts"] is None
        assert final_state["effect_attempt_count"] is None
        assert final_state["effect_attempts_truncated"] is None

        health = primary_client.control(
            {
                "schema_version": "2.0",
                "operation": "llm.control.diagnostics",
                "view": "health",
                "limit": 50,
            }
        )["health"]
        assert health["pending_terminal_reports"] == 3
        assert health["pending_cleanup_tasks"] == 3
        other_ref = final_public_task_ref(other_owner_record)
        owner_scoped = beichen_owner_client.control(
            {
                "schema_version": "2.0",
                "operation": "llm.control.diagnostics",
                "view": "task-state",
                "execution_ref": other_ref,
                "limit": 50,
            }
        )
        assert owner_scoped["task_state"] is None
        assert owner_scoped["error"]["code"] == "control_task_not_found"
        management_state = management_client.control(
            {
                "schema_version": "2.0",
                "operation": "llm.control.diagnostics",
                "view": "task-state",
                "execution_ref": other_ref,
                "limit": 50,
            }
        )
        assert management_state["task_state"]["lifecycle_state"] == "terminal"

        expected_primary_reports = tuple(
            derive_terminal_report(record)
            for record in (primary_early, primary_late)
        )
        first_page = primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "limit": 1,
            }
        )
        assert [item["report_ref"] for item in first_page["reports"]] == [
            expected_primary_reports[0].report_ref
        ]

        focused_late = primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "execution_ref": final_public_task_ref(primary_late),
                "limit": 1,
            }
        )
        assert [item["report_ref"] for item in focused_late["reports"]] == [
            expected_primary_reports[1].report_ref
        ]
        assert primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "execution_ref": final_public_task_ref(foreign_record),
                "limit": 1,
            }
        )["reports"] == []

        pulled = primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "limit": 50,
            }
        )
        assert [item["report_ref"] for item in pulled["reports"]] == [
            item.report_ref for item in expected_primary_reports
        ]
        assert [item["external_task_ref"] for item in pulled["reports"]] == [None, None]
        encoded_report = str(pulled["reports"]).casefold()
        for forbidden in (
            "api_key",
            "browser",
            "channel_id",
            "cookie",
            "credential",
            "profile",
            "provider_id",
        ):
            assert forbidden not in encoded_report

        foreign_pulled = foreign_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "limit": 50,
            }
        )
        assert [item["report_ref"] for item in foreign_pulled["reports"]] == [
            derive_terminal_report(foreign_record).report_ref
        ]

        first_report = pulled["reports"][0]
        foreign_acknowledgement = foreign_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.ack",
                "caller_idempotency_key": "b14a-runtime-terminal-foreign-ack-1",
                "report_ref": first_report["report_ref"],
                "disposition": "accepted",
                "reason": None,
            }
        )
        assert foreign_acknowledgement["acknowledged"] is False
        assert foreign_acknowledgement["acknowledged_at_unix_ms"] is None
        assert foreign_acknowledgement["error"]["code"] == "terminal_report_not_found"

        acknowledgement_payload = {
            "schema_version": "2.0",
            "operation": "llm.task.terminal-report.ack",
            "caller_idempotency_key": "b14a-runtime-terminal-primary-ack-1",
            "report_ref": first_report["report_ref"],
            "disposition": "accepted",
            "reason": None,
        }
        acknowledged = primary_client.task(acknowledgement_payload)
        assert acknowledged["acknowledged"] is True
        assert acknowledged["acknowledged_at_unix_ms"] >= 20
        assert primary_client.task(acknowledgement_payload) == acknowledged
        conflicting_key = primary_client.task(
            {
                **acknowledgement_payload,
                "caller_idempotency_key": "b14a-runtime-terminal-conflicting-key-1",
            }
        )
        conflicting_disposition = primary_client.task(
            {
                **acknowledgement_payload,
                "disposition": "dropped",
                "reason": "The caller no longer needs this report.",
            }
        )
        for conflict in (conflicting_key, conflicting_disposition):
            assert conflict["acknowledged"] is False
            assert conflict["acknowledged_at_unix_ms"] is None
            assert conflict["error"] == {
                "code": "terminal_report_ack_conflict",
                "message": "The terminal report acknowledgement could not be accepted.",
                "retryable": False,
            }
        receipt = final_store.terminal_reports.receipt_for(primary_early)
        assert receipt is not None
        assert (
            receipt.recipient_scope_sha256
            == terminal_report_recipient_scope_sha256(primary_early)
        )

        pending_after_ack = primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "limit": 50,
            }
        )
        assert [item["report_ref"] for item in pending_after_ack["reports"]] == [
            expected_primary_reports[1].report_ref
        ]
        dropped_report = pending_after_ack["reports"][0]
        dropped = primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.ack",
                "caller_idempotency_key": "b14a-runtime-terminal-primary-drop-1",
                "report_ref": dropped_report["report_ref"],
                "disposition": "dropped",
                "reason": "The caller does not require this terminal report.",
            }
        )
        assert dropped["acknowledged"] is True
        assert dropped["disposition"] == "dropped"
        assert dropped["error"] is None
        assert final_store.terminal_reports.is_settled(primary_late)
        assert primary_client.task(
            {
                "schema_version": "2.0",
                "operation": "llm.task.terminal-report.pull",
                "limit": 50,
            }
        )["reports"] == []
        assert physical_provider_calls == []
    finally:
        graph.close()
