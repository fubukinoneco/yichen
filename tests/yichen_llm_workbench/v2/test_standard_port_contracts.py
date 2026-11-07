from __future__ import annotations

import json
from contextlib import nullcontext
from pathlib import Path
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.contracts import (
    TaskSubmitRequest,
    TaskLifecycleState,
    TaskLookupDisposition,
    TaskPhase,
)
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.standard_control_port import (
    CONTROL_COMMAND_DESCRIPTORS,
    ControlCommandService,
    OpaqueControlTaskResolver,
    parse_standard_control_request,
)
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    ControlEffectBoundary,
    ControlTaskScope,
    CONTROL_TASK_OBSERVATION_READ_AUTHORITY,
    MAX_CONTROL_MONITOR_ITEMS,
    StandardControlCallerGrant,
    StandardControlDiagnosticsCaptureRequest,
    StandardControlDiagnosticsCaptureResponse,
    StandardControlEffectAttemptProjection,
    StandardControlTaskProgressProjection,
    StandardControlTaskStateProjection,
    StandardControlTaskTimingProjection,
    StandardPortAuthorizationError,
    StandardPortProtocolError,
    StandardTaskDisplaySnapshot,
    StandardTaskGetRequest,
    StandardTaskGetResponse,
    StandardTaskSummary,
    StandardTaskSubmitRequest,
)
from core.yichen_llm_workbench.v2.timing_diagnostics import (
    TaskTimingCaptureOwner,
    diagnostic_span,
    record_probe_metric,
    record_release_probe,
    record_timeline_event,
    record_timing_operation,
    timing_operation,
    timing_span,
)
from core.yichen_llm_workbench.v2.standard_task_port import (
    parse_standard_task_request,
)
from core.yichen_llm_workbench.v2.standard_task_refs import public_task_ref
from core.yichen_llm_workbench.v2.terminal_reports import TerminalReport
from core.yichen_llm_workbench.v2.store.store import _atomic_write_bytes


def _submit_payload() -> dict[str, object]:
    return {
        "schema_version": "2.0",
        "operation": "llm.task.submit",
        "caller_idempotency_key": "b14a-contract-submit-1",
        "task_port_ref": "port:test",
        "goal": "Complete one bounded task.",
        "acceptance_contract": {
            "summary": "Return a durable result.",
            "criteria": ["Commit the accepted result."],
            "forbidden_outcomes": [],
            "output_schema_ref": None,
        },
        "context": {},
        "task_files": [],
        "asset_bindings": [],
        "business_input": {},
    }


@pytest.mark.parametrize("separator", ("\n", "\n\n", "\r\n", "\t"))
def test_standard_task_goal_formatting_survives_json_and_internal_conversion(
    separator: str,
) -> None:
    goal = f"Produce the result.{separator}Preserve its evidence."
    payload = {**_submit_payload(), "goal": goal}
    request = parse_standard_task_request(json.loads(json.dumps(payload)))
    assert type(request) is StandardTaskSubmitRequest
    restored = StandardTaskSubmitRequest.model_validate_json(request.model_dump_json())
    internal = TaskSubmitRequest.model_validate_json(restored.model_dump_json())
    assert request.goal == restored.goal == internal.goal == goal


@pytest.mark.parametrize(
    "goal",
    (
        "", " \t\r\n", " leading", "trailing\n",
        "a\x00b", "a\x1fb", "a\x7fb", "a\x85b", "a\x9fb",
    ),
)
def test_standard_task_goal_rejects_blank_untrimmed_and_unsafe_controls(goal: str) -> None:
    with pytest.raises(StandardPortProtocolError):
        parse_standard_task_request({**_submit_payload(), "goal": goal})


@pytest.mark.parametrize("field_name", ("caller_idempotency_key", "task_port_ref"))
def test_standard_task_goal_formatting_does_not_relax_identifiers(field_name: str) -> None:
    with pytest.raises(StandardPortProtocolError):
        parse_standard_task_request({**_submit_payload(), field_name: "first\nsecond"})


def _terminal_report_ack_payload() -> dict[str, object]:
    return {
        "schema_version": "2.0",
        "operation": "llm.task.terminal-report.ack",
        "caller_idempotency_key": "b14a-contract-terminal-ack-1",
        "report_ref": "terminal-report:" + "a" * 64,
        "disposition": "accepted",
        "reason": None,
    }


class _TimingTestScheduler:
    def __init__(self, *, busy: bool = False) -> None:
        values = ("internal-id",) if busy else ()
        self._snapshot = SimpleNamespace(
            queued_execution_ids=values,
            active_execution_ids=(),
            closing_execution_ids=(),
        )

    def snapshot(self):
        return self._snapshot


def _timing_management_caller() -> StandardControlCallerGrant:
    from core.yichen_llm_workbench.v2.sidecar_runtime import _sidecar_grants

    return _sidecar_grants("test-timing-session")[2]


def _timing_service(owner: TaskTimingCaptureOwner, *, busy: bool = False):
    def arm(
        window_ms: int,
        *,
        profile_mode: str,
        execution_id: str | None = None,
    ):
        if execution_id is None:
            return owner.arm_next_task(window_ms, profile_mode)  # type: ignore[arg-type]
        return owner.arm_task(execution_id, window_ms, profile_mode)  # type: ignore[arg-type]

    return ControlCommandService(
        control_settings=object(),  # type: ignore[arg-type]
        task_store=object(),  # type: ignore[arg-type]
        final_store=object(),  # type: ignore[arg-type]
        lifecycle=object(),  # type: ignore[arg-type]
        budget=object(),  # type: ignore[arg-type]
        scheduler=_TimingTestScheduler(busy=busy),  # type: ignore[arg-type]
        provider_health=lambda: {},
        clock=lambda: 0,
        timing_capture_arm=arm,
        timing_capture_reader=owner.snapshot,
    )


def test_timing_capture_is_opt_in_bounded_and_task_correlated() -> None:
    monotonic = [1_000_000_000]
    wall = [100_000]
    owner = TaskTimingCaptureOwner(
        monotonic_ns=lambda: monotonic[0],
        wall_clock_ms=lambda: wall[0],
    )
    assert owner.snapshot("task-internal-a") is None
    assert owner.arm_next_task(5_000) == {
        "state": "armed", "window_ms": 5_000, "profile_mode": "timing",
    }
    assert owner.arm_next_task(5_000)["state"] == "busy"

    with owner.task_scope("task-internal-a") as capturing:
        assert capturing is True
        with timing_span("driver.controller-cycle"):
            record_timing_operation("store.task-commit", 2_500_000)
        with pytest.raises(RuntimeError, match="preserved"):
            with timing_span("provider.wait-terminal"):
                raise RuntimeError("preserved")
    snapshot = owner.snapshot("task-internal-a")
    assert snapshot is not None
    assert snapshot["state"] == "capturing"
    assert snapshot["captured_at_unix_ms"] == 100_000
    assert snapshot["completed_at_unix_ms"] is None
    assert [item["stage"] for item in snapshot["spans"]] == [
        "driver.controller-cycle",
        "provider.wait-terminal",
    ]
    assert snapshot["spans"][1]["outcome"] == "failed"
    assert snapshot["counters"] == (
        {
            "operation": "store.task-commit",
            "count": 1,
            "total_ms": 2,
            "max_ms": 2,
        },
    )
    assert owner.snapshot("task-internal-b") is None

    wall[0] = 100_250
    owner.complete("task-internal-a")
    completed = owner.snapshot("task-internal-a")
    assert completed is not None
    assert completed["state"] == "complete"
    assert completed["completed_at_unix_ms"] == 100_250
    StandardControlTaskTimingProjection.model_validate(completed)

    assert owner.arm_next_task(1_000)["state"] == "armed"
    with owner.task_scope("task-internal-b") as capturing:
        assert capturing is True
    assert owner.snapshot("task-internal-a") is None


def test_diagnostic_span_records_begin_and_failed_end_without_hiding_error() -> None:
    persisted: list[tuple[str, str, int | None]] = []
    owner = TaskTimingCaptureOwner(
        transition_observer=lambda _execution_id, stage, outcome, ordinal: (
            persisted.append((stage, outcome, ordinal))
        )
    )
    assert owner.arm_next_task(5_000)["state"] == "armed"

    with owner.task_scope("task-diagnostic-span") as capturing:
        assert capturing is True
        with pytest.raises(RuntimeError, match="preserved"):
            with diagnostic_span(
                "driver.main.run_until_yield",
                caller="main",
                attempt_ordinal=1,
            ):
                raise RuntimeError("preserved")

    snapshot = owner.snapshot("task-diagnostic-span")
    assert snapshot is not None
    assert [(item["stage"], item["outcome"]) for item in snapshot["spans"]] == [
        ("driver.main.run_until_yield", "failed")
    ]
    assert [
        (item["stage"], item["outcome"])
        for item in snapshot["timeline"]["events"]
    ] == [
        ("driver.main.run_until_yield-begin", "started"),
        ("driver.main.run_until_yield-end", "failed"),
    ]
    assert persisted == [
        ("driver.main.run_until_yield-begin", "started", 1),
        ("driver.main.run_until_yield-end", "failed", 1),
    ]


def test_timing_transition_observer_is_opt_in_and_cannot_break_task() -> None:
    calls: list[str] = []

    def fail_open_observer(
        _execution_id: str,
        stage: str,
        _outcome: str,
        _attempt_ordinal: int | None,
    ) -> None:
        calls.append(stage)
        raise RuntimeError("diagnostic sink unavailable")

    owner = TaskTimingCaptureOwner(transition_observer=fail_open_observer)
    owner.record_timeline_event_for_execution(
        "task-observer",
        "driver.before-arm",
        caller="main",
        outcome="started",
    )
    assert calls == []
    assert owner.arm_task("task-observer", 5_000)["state"] == "active"

    with owner.task_scope("task-observer"):
        with diagnostic_span("driver.observer-fail-open", caller="main"):
            pass

    assert calls == [
        "driver.observer-fail-open-begin",
        "driver.observer-fail-open-end",
    ]
    snapshot = owner.snapshot("task-observer")
    assert snapshot is not None
    assert snapshot["spans"][0]["outcome"] == "completed"


def test_task_progress_projection_is_bounded_and_rejects_inconsistent_counts() -> None:
    value = {
        "cycle_phase": "controller-yielded",
        "latest_controller_yield": "provider_result_durable",
        "latest_decoded_proposal_kind": "terminal",
        "latest_decoded_proposal_state": "applied",
        "blocked_head_sha256_prefix": "a" * 16,
        "open_prepared_step_count": 1,
        "closed_step_count": 2,
        "provider_intent_count": 2,
        "provider_completed_count": 2,
        "provider_outcome_unknown_count": 0,
        "child_result_count": 1,
        "child_review_pending_count": 1,
        "child_reviewed_count": 0,
        "child_reconciled_count": 0,
        "plan_ready_count": 1,
        "plan_active_count": 1,
        "plan_eligible_count": 1,
    }
    assert StandardControlTaskProgressProjection.model_validate(value).model_dump() == value
    with pytest.raises(ValidationError):
        StandardControlTaskProgressProjection.model_validate(
            {**value, "provider_completed_count": 3}
        )
    with pytest.raises(ValidationError):
        StandardControlTaskProgressProjection.model_validate(
            {**value, "child_review_pending_count": 0}
        )
    with pytest.raises(ValidationError):
        StandardControlTaskProgressProjection.model_validate(
            {**value, "latest_decoded_proposal_kind": "arbitrary"}
        )
    with pytest.raises(ValidationError):
        StandardControlTaskProgressProjection.model_validate(
            {**value, "latest_decoded_proposal_state": "arbitrary"}
        )

    legacy = {
        key: item
        for key, item in value.items()
        if key not in {"latest_decoded_proposal_kind", "latest_decoded_proposal_state"}
    }
    legacy_projection = StandardControlTaskProgressProjection.model_validate(legacy)
    assert legacy_projection.latest_decoded_proposal_kind is None
    assert legacy_projection.latest_decoded_proposal_state == "none"

    service = _timing_service(TaskTimingCaptureOwner())
    service._task_progress_reader = lambda execution_id: (
        value if execution_id == "task-internal-a" else None
    )
    projected = service._task_progress("task-internal-a")
    assert projected is not None
    assert projected.model_dump(mode="json") == value
    service._task_progress_reader = lambda _execution_id: {
        "cycle_phase": "controller-running"
    }
    assert service._task_progress("task-internal-a") is None


def test_timing_summary_uses_provider_interval_union_and_worker_thread_cpu() -> None:
    monotonic = [1_000_000_000]
    thread_cpu = [500_000_000]
    owner = TaskTimingCaptureOwner(
        monotonic_ns=lambda: monotonic[0],
        wall_clock_ms=lambda: 100_000,
        thread_cpu_ns=lambda: thread_cpu[0],
    )
    owner.arm_next_task(5_000)

    with owner.task_scope("timing-summary"):
        active = owner.snapshot("timing-summary")
        assert active is not None
        assert active["worker_wall_ms"] is None
        assert active["worker_thread_cpu_ms"] is None
        assert active["provider_submit_and_wait_wall_ms"] is None
        assert active["unattributed_worker_wall_ms"] is None

        monotonic[0] += 10_000_000
        thread_cpu[0] += 4_000_000
        with timing_span("provider.submit-and-wait"):
            monotonic[0] += 2_000_000
            thread_cpu[0] += 1_000_000
            with timing_span("provider.submit-and-wait"):
                monotonic[0] += 8_000_000
                thread_cpu[0] += 1_000_000
            monotonic[0] += 10_000_000
            thread_cpu[0] += 1_000_000
        monotonic[0] += 30_000_000
        thread_cpu[0] += 2_000_000

    snapshot = owner.snapshot("timing-summary")
    assert snapshot is not None
    assert snapshot["worker_wall_ms"] == 60
    assert snapshot["worker_thread_cpu_ms"] == 9
    assert snapshot["provider_submit_and_wait_wall_ms"] == 20
    assert snapshot["unattributed_worker_wall_ms"] == 40
    StandardControlTaskTimingProjection.model_validate(snapshot)


def test_timing_stage_aggregates_separate_nested_self_thread_cpu() -> None:
    monotonic = [1_000_000_000]
    thread_cpu = [500_000_000]
    owner = TaskTimingCaptureOwner(
        monotonic_ns=lambda: monotonic[0],
        wall_clock_ms=lambda: 100_000,
        thread_cpu_ns=lambda: thread_cpu[0],
    )
    owner.arm_next_task(5_000)

    with owner.task_scope("stage-aggregate-task"):
        with timing_span("driver.outer"):
            monotonic[0] += 2_000_000
            thread_cpu[0] += 2_000_000
            with pytest.raises(RuntimeError, match="nested business failure"):
                with timing_span("driver.inner"):
                    monotonic[0] += 3_000_000
                    thread_cpu[0] += 3_000_000
                    raise RuntimeError("nested business failure")
            monotonic[0] += 5_000_000
            thread_cpu[0] += 5_000_000

    snapshot = owner.snapshot("stage-aggregate-task")
    assert snapshot is not None
    aggregates = {item["stage"]: item for item in snapshot["stage_aggregates"]}
    assert aggregates["driver.outer"] == {
        "stage": "driver.outer",
        "count": 1,
        "failed_count": 0,
        "inclusive_wall_ms": 10,
        "thread_cpu_available": True,
        "inclusive_thread_cpu_ms": 10,
        "self_thread_cpu_ms": 7,
    }
    assert aggregates["driver.inner"] == {
        "stage": "driver.inner",
        "count": 1,
        "failed_count": 1,
        "inclusive_wall_ms": 3,
        "thread_cpu_available": True,
        "inclusive_thread_cpu_ms": 3,
        "self_thread_cpu_ms": 3,
    }
    assert snapshot["stage_aggregates_truncated"] is False
    StandardControlTaskTimingProjection.model_validate(snapshot)


def test_task_timeline_captures_multiple_worker_entries_until_true_terminal() -> None:
    monotonic = [1_000_000_000]
    wall = [100_000]
    owner = TaskTimingCaptureOwner(
        monotonic_ns=lambda: monotonic[0],
        wall_clock_ms=lambda: wall[0],
    )
    execution_id = "delivery-timeline-task"

    assert owner.arm_task(execution_id, 1_200_000) == {
        "state": "active",
        "window_ms": 1_200_000,
        "profile_mode": "timing",
    }
    with owner.task_scope(execution_id) as capturing:
        assert capturing is True
        record_timeline_event(
            "driver.worker-start",
            caller="main",
            outcome="started",
            critical=True,
        )
        monotonic[0] += 2_000_000
        wall[0] += 2
        record_timeline_event(
            "driver.worker-exit",
            caller="main",
            outcome="yielded",
        )

    first_worker = owner.snapshot(execution_id)
    assert first_worker is not None
    assert first_worker["state"] == "capturing"
    assert first_worker["completed_at_unix_ms"] is None

    with owner.task_scope(execution_id) as capturing:
        assert capturing is True
        monotonic[0] += 3_000_000
        wall[0] += 3
        record_timeline_event(
            "driver.worker-start",
            caller="main",
            outcome="started",
            critical=True,
        )
        record_timeline_event(
            "finalization.task-terminal-commit-end",
            caller="main",
            outcome="committed",
            critical=True,
        )

    owner.complete(execution_id)
    snapshot = owner.snapshot(execution_id)
    assert snapshot is not None
    timeline = snapshot["timeline"]
    assert isinstance(timeline, dict)
    assert timeline["schema_version"] == "1.0"
    assert timeline["state"] == "complete"
    assert [item["stage"] for item in timeline["events"]] == [
        "driver.worker-start",
        "driver.worker-exit",
        "driver.worker-start",
        "finalization.task-terminal-commit-end",
    ]
    counts = {item["stage"]: item["count"] for item in timeline["stage_counts"]}
    assert counts["driver.worker-start"] == 2
    assert counts["finalization.task-terminal-commit-end"] == 1
    StandardControlTaskTimingProjection.model_validate(snapshot)


def test_task_timeline_is_bounded_and_retains_critical_terminal_transition() -> None:
    owner = TaskTimingCaptureOwner()
    execution_id = "bounded-delivery-timeline"
    owner.arm_task(execution_id, 1_800_000)
    with owner.task_scope(execution_id):
        for _ in range(128):
            record_timeline_event(
                "driver.controller-cycle-begin",
                caller="main",
                outcome="started",
            )
        record_timeline_event(
            "finalization.final-record-publish-end",
            caller="main",
            outcome="published",
            critical=True,
        )
    owner.complete(execution_id)
    snapshot = owner.snapshot(execution_id)
    assert snapshot is not None
    timeline = snapshot["timeline"]
    assert isinstance(timeline, dict)
    assert len(timeline["events"]) == 128
    assert timeline["dropped_event_count"] == 1
    assert timeline["truncated"] is True
    assert snapshot["truncated"] is True
    assert timeline["events"][-1]["stage"] == "finalization.final-record-publish-end"
    StandardControlTaskTimingProjection.model_validate(snapshot)


def test_task_timeline_retains_critical_terminal_tail_when_full_of_critical_events() -> None:
    owner = TaskTimingCaptureOwner()
    execution_id = "bounded-critical-delivery-timeline"
    owner.arm_task(execution_id, 1_800_000)
    with owner.task_scope(execution_id):
        for _ in range(128):
            record_timeline_event(
                "driver.worker-start",
                caller="main",
                outcome="started",
                critical=True,
            )
        record_timeline_event(
            "finalization.final-record-publish-end",
            caller="main",
            outcome="published",
            critical=True,
        )
        record_timeline_event(
            "driver.worker-terminal-observed",
            caller="main",
            outcome="completed",
            critical=True,
        )
    owner.complete(execution_id)
    snapshot = owner.snapshot(execution_id)
    assert snapshot is not None
    timeline = snapshot["timeline"]
    assert isinstance(timeline, dict)
    assert len(timeline["events"]) == 128
    assert timeline["dropped_event_count"] == 2
    assert timeline["truncated"] is True
    assert [item["stage"] for item in timeline["events"][-2:]] == [
        "finalization.final-record-publish-end",
        "driver.worker-terminal-observed",
    ]
    assert timeline["events"][0]["sequence"] == 3
    counts = {item["stage"]: item["count"] for item in timeline["stage_counts"]}
    assert counts["driver.worker-start"] == 128
    StandardControlTaskTimingProjection.model_validate(snapshot)


def test_completed_timing_capture_remains_readable_through_original_window_tail() -> None:
    monotonic = [1_000_000_000]
    wall = [100_000]
    owner = TaskTimingCaptureOwner(
        monotonic_ns=lambda: monotonic[0],
        wall_clock_ms=lambda: wall[0],
    )
    execution_id = "late-delivery-timing"
    owner.arm_task(execution_id, 1_200_000)

    with owner.task_scope(execution_id):
        monotonic[0] += 120_000_000_000
        wall[0] += 120_000
        record_timeline_event(
            "finalization.final-record-publish-end",
            caller="main",
            outcome="published",
            critical=True,
        )
    owner.complete(execution_id)

    monotonic[0] += 720_000_000_000
    wall[0] += 720_000
    snapshot = owner.snapshot(execution_id)
    assert snapshot is not None
    assert snapshot["state"] == "complete"
    assert snapshot["completed_at_unix_ms"] == 220_000
    assert snapshot["timeline"]["events"][-1]["stage"] == (
        "finalization.final-record-publish-end"
    )

    monotonic[0] += 960_000_001_000
    wall[0] += 960_000
    assert owner.snapshot(execution_id) is None


def test_task_timeline_window_preserves_stack_profile_cap() -> None:
    owner = TaskTimingCaptureOwner()
    assert owner.arm_task("long-timing-task", 1_800_000)["state"] == "active"
    assert TaskTimingCaptureOwner().arm_task(
        "bounded-long-stack-task", 900_000, "first-party-stacks"
    )["state"] == "active"
    assert StandardControlDiagnosticsCaptureResponse(
        action="arm-next-task",
        state="armed",
        window_ms=900_000,
        profile_mode="first-party-stacks",
    ).window_ms == 900_000
    with pytest.raises(ValueError):
        TaskTimingCaptureOwner().arm_task("too-long-timing-task", 1_800_001)
    with pytest.raises(ValueError):
        TaskTimingCaptureOwner().arm_task(
            "too-long-stack-task",
            900_001,
            "first-party-stacks",
        )
    with pytest.raises(ValidationError):
        StandardControlDiagnosticsCaptureResponse(
            action="arm-next-task",
            state="armed",
            window_ms=900_001,
            profile_mode="first-party-stacks",
        )


def test_capture_operation_requires_idle_management_scope() -> None:
    owner = TaskTimingCaptureOwner()
    payload = StandardControlDiagnosticsCaptureRequest(
        schema_version="2.0",
        operation="llm.control.diagnostics.capture",
        action="arm-next-task",
        window_ms=120_000,
    ).model_dump(mode="json")
    response = _timing_service(owner).dispatch(
        payload,
        caller=_timing_management_caller(),
    )
    assert response.model_dump(mode="json") == {
        "schema_version": "2.0",
        "operation": "llm.control.diagnostics.capture.result",
        "action": "arm-next-task",
        "state": "armed",
        "execution_ref": None,
        "window_ms": 120_000,
        "profile_mode": "timing",
    }
    assert _timing_service(TaskTimingCaptureOwner(), busy=True).dispatch(
        payload,
        caller=_timing_management_caller(),
    ).state == "busy"

    owner_caller = _timing_management_caller().model_copy(
        update={"task_scope": ControlTaskScope.OWNER}
    )
    with pytest.raises(StandardPortAuthorizationError):
        _timing_service(TaskTimingCaptureOwner()).dispatch(
            payload,
            caller=owner_caller,
        )


def test_capture_operation_binds_management_to_component_and_beichen_tasks() -> None:
    from core.yichen_llm_workbench.v2.sidecar_runtime import (
        _SidecarComponentOriginAuthority,
        _sidecar_grants,
    )

    management = _sidecar_grants("test-timing-session")[2]
    origin_authority = _SidecarComponentOriginAuthority("test-timing-session")
    component = origin_authority.grant(
        {
            "person_id": "person-a",
            "component_id": "inspiration-generator",
            "instance_id": "instance-a",
        }
    )
    beichen = origin_authority.beichen_grant(
        {
            "person_id": "person-a",
            "workspace_id": "workspace-a",
            "instance_id": "beichen-instance-a",
        }
    )
    tasks: dict[str, SimpleNamespace] = {}
    execution_refs: dict[str, str] = {}
    for execution_id, grant in (
        ("component-timing-task", component),
        ("beichen-timing-task", beichen),
    ):
        task = SimpleNamespace(
            execution_id=execution_id,
            task_port_ref=grant.allowed_task_port_refs[0],
            origin=grant.origin,
            owner=grant.origin.owner,
        )
        tasks[execution_id] = task
        execution_refs[execution_id] = public_task_ref(
            origin=task.origin,
            task_port_ref=task.task_port_ref,
            execution_id=execution_id,
        )
        assert task.owner != management.owner

    task_store = SimpleNamespace(
        has_live_task=lambda execution_id: execution_id in tasks,
        list_live_execution_ids=lambda: tuple(tasks),
        read_scope=lambda _execution_id: nullcontext(),
        read_projections=lambda execution_id: (
            SimpleNamespace(task_execution=tasks[execution_id]),
            None,
        ),
    )
    resolver = OpaqueControlTaskResolver(
        task_store=task_store,
        final_store=SimpleNamespace(
            list_records=lambda: (),
            load_record=lambda _execution_id: None,
        ),
    )
    def payload_for(execution_ref):
        return {
            "schema_version": "2.0",
            "operation": "llm.control.diagnostics.capture",
            "action": "arm-task",
            "execution_ref": execution_ref,
            "window_ms": 1_200_000,
        }

    for execution_id, execution_ref in execution_refs.items():
        owner = TaskTimingCaptureOwner()
        service = _timing_service(owner)
        service._resolver = resolver
        response = service.dispatch(payload_for(execution_ref), caller=management)
        assert response.action == "arm-task"
        assert response.execution_ref == execution_ref
        assert response.state == "active"
        assert owner.snapshot(execution_id) is not None

    ordinary = management.model_copy(update={"task_scope": ControlTaskScope.OWNER})
    component_ref = execution_refs["component-timing-task"]
    assert resolver.resolve(component_ref, caller=ordinary) is None
    ordinary_service = _timing_service(TaskTimingCaptureOwner())
    ordinary_service._resolver = resolver
    assert ordinary_service.dispatch(payload_for(component_ref), caller=ordinary).state == "busy"

    unauthenticated_payload = management.model_dump(mode="python")
    unauthenticated_payload["authenticated"] = False
    unauthenticated = StandardControlCallerGrant.model_construct(
        **unauthenticated_payload,
    )
    with pytest.raises(StandardPortAuthorizationError):
        _timing_service(TaskTimingCaptureOwner()).dispatch(
            payload_for(component_ref),
            caller=unauthenticated,
        )
    missing_diagnostics = management.model_copy(
        update={"authority_refs": (CONTROL_TASK_OBSERVATION_READ_AUTHORITY,)}
    )
    with pytest.raises(StandardPortAuthorizationError):
        _timing_service(TaskTimingCaptureOwner()).dispatch(
            payload_for(component_ref),
            caller=missing_diagnostics,
        )

    for payload in (
        {
            "schema_version": "2.0",
            "operation": "llm.control.diagnostics.capture",
            "action": "arm-next-task",
            "execution_ref": execution_ref,
            "window_ms": 1_000,
        },
        {
            "schema_version": "2.0",
            "operation": "llm.control.diagnostics.capture",
            "action": "arm-task",
            "window_ms": 1_000,
        },
        {
            "schema_version": "2.0",
            "operation": "llm.control.diagnostics.capture",
            "action": "arm-task",
            "execution_ref": execution_ref,
            "window_ms": 900_001,
            "profile_mode": "first-party-stacks",
        },
    ):
        with pytest.raises(StandardPortProtocolError):
            parse_standard_control_request(payload)


def test_stack_mode_is_forwarded_and_busy_does_not_replace_active_mode() -> None:
    owner = TaskTimingCaptureOwner()
    service = _timing_service(owner)
    payload = {
        "schema_version": "2.0", "operation": "llm.control.diagnostics.capture",
        "action": "arm-next-task", "window_ms": 5_000,
        "profile_mode": "first-party-stacks",
    }
    response = service.dispatch(payload, caller=_timing_management_caller())
    assert response.state == "armed"
    assert response.profile_mode == "first-party-stacks"
    busy = service.dispatch(
        {**payload, "profile_mode": "timing"}, caller=_timing_management_caller()
    )
    assert busy.state == "busy"
    assert busy.profile_mode == "timing"
    with owner.task_scope("profile-capture"):
        assert service._task_timing_capture("profile-capture").profile is not None
    owner.stop()


def test_timing_capture_arm_and_retention_expire_without_late_capture() -> None:
    monotonic = [10_000_000_000]
    wall = [200_000]
    owner = TaskTimingCaptureOwner(
        monotonic_ns=lambda: monotonic[0],
        wall_clock_ms=lambda: wall[0],
    )
    assert owner.arm_next_task(1_000)["state"] == "armed"
    monotonic[0] += 1_001_000_000
    with owner.task_scope("unrelated-late-task") as capturing:
        assert capturing is False
    assert owner.snapshot("unrelated-late-task") is None

    assert owner.arm_next_task(2_000)["state"] == "armed"
    with owner.task_scope("captured-task") as capturing:
        assert capturing is True
    owner.complete("captured-task")
    assert owner.snapshot("captured-task") is not None
    # Retention starts at the original two-second window tail, not completion.
    monotonic[0] += 602_002_000_000
    assert owner.snapshot("captured-task") is None

    assert owner.arm_next_task(1_000)["state"] == "armed"
    with owner.task_scope("expired-before-first-read"):
        pass
    monotonic[0] += 601_001_000_000
    assert owner.snapshot("expired-before-first-read") is None


def test_timing_capture_has_hard_entry_bounds() -> None:
    owner = TaskTimingCaptureOwner()
    assert owner.arm_next_task(30_000)["state"] == "armed"
    with owner.task_scope("bounded-task"):
        for index in range(65):
            with timing_span(f"stage.{index}"):
                pass
        with timing_span("stage.0"):
            pass
        for index in range(33):
            record_timing_operation(f"operation.{index}", 1)
        for index in range(65):
            record_probe_metric(f"probe.{index}", units=index)
        for index in range(17):
            record_release_probe(
                "managed-inputs",
                phase="after-terminal-report-ack",
                outcome=f"attempt-{index}",
            )
    snapshot = owner.snapshot("bounded-task")
    assert snapshot is not None
    assert len(snapshot["spans"]) == 64
    assert len(snapshot["stage_aggregates"]) == 64
    assert snapshot["stage_aggregates"][0]["count"] == 2
    assert snapshot["stage_aggregates_truncated"] is True
    assert len(snapshot["counters"]) == 32
    assert len(snapshot["probe_metrics"]) == 64
    assert snapshot["probe_global_truncated"] is True
    assert snapshot["probe_subject_truncated"] is False
    assert len(snapshot["release_probes"]) == 16
    assert snapshot["truncated"] is True


def test_timing_stage_cpu_failure_is_null_and_business_failures_pass_through() -> None:
    def unavailable_thread_cpu() -> int:
        raise RuntimeError("thread CPU clock unavailable")

    owner = TaskTimingCaptureOwner(thread_cpu_ns=unavailable_thread_cpu)
    owner.arm_next_task(30_000)
    business_failure = RuntimeError("business failure")
    with owner.task_scope("stage-cpu-unavailable"):
        with pytest.raises(RuntimeError) as captured:
            with timing_span("driver.failed-work"):
                raise business_failure
        assert captured.value is business_failure

    snapshot = owner.snapshot("stage-cpu-unavailable")
    assert snapshot is not None
    aggregate = snapshot["stage_aggregates"][0]
    assert aggregate["failed_count"] == 1
    assert aggregate["thread_cpu_available"] is False
    assert aggregate["inclusive_thread_cpu_ms"] is None
    assert aggregate["self_thread_cpu_ms"] is None
    StandardControlTaskTimingProjection.model_validate(snapshot)

    disabled_failure = RuntimeError("disabled business failure")
    with pytest.raises(RuntimeError) as disabled_captured:
        with timing_span("driver.disabled"):
            raise disabled_failure
    assert disabled_captured.value is disabled_failure


def test_store_publication_is_counted_only_inside_capture(tmp_path: Path) -> None:
    owner = TaskTimingCaptureOwner()
    destination = tmp_path / "timing-probe.json"
    _atomic_write_bytes(destination, b"{}", stage="test-outside-capture")
    assert owner.snapshot("captured-store-task") is None

    assert owner.arm_next_task(30_000)["state"] == "armed"

    def reject_before_replace(stage: str, _path: Path) -> None:
        if stage.endswith(".before_replace"):
            raise RuntimeError("store publication fault")

    with owner.task_scope("captured-store-task"):
        _atomic_write_bytes(destination, b'{"captured":true}', stage="test-capture")
        with pytest.raises(RuntimeError, match="store publication fault"):
            _atomic_write_bytes(
                destination, b'{"must_not_publish":true}',
                stage="test-fault", fault_injector=reject_before_replace,
            )
    snapshot = owner.snapshot("captured-store-task")
    assert snapshot is not None
    counters = {item["operation"]: item for item in snapshot["counters"]}
    assert counters["store.atomic-write"]["count"] == 2
    assert counters["store.write-flush"]["count"] == 2
    assert counters["store.fsync"]["count"] >= 2
    assert counters["store.atomic-replace"]["count"] == 1
    assert destination.read_bytes() == b'{"captured":true}'


def test_timing_clock_failure_is_fail_open_and_deadline_stops_counters() -> None:
    monotonic = [50_000_000_000]
    clock_fails = [False]

    def clock() -> int:
        if clock_fails[0]:
            raise RuntimeError("telemetry clock unavailable")
        return monotonic[0]

    owner = TaskTimingCaptureOwner(monotonic_ns=clock, wall_clock_ms=lambda: 300_000)
    assert owner.arm_next_task(1_000)["state"] == "armed"
    with owner.task_scope("clock-failure-task"):
        record_timing_operation("store.before-deadline", 1)
        clock_fails[0] = True
        body_executed = False
        with timing_span("driver.clock-failure"):
            body_executed = True
        assert body_executed is True
        clock_fails[0] = False
        with pytest.raises(RuntimeError, match="business failure"):
            with timing_operation("store.clock-failure"):
                clock_fails[0] = True
                raise RuntimeError("business failure")
        clock_fails[0] = False
        monotonic[0] += 1_001_000_000
        record_timing_operation("store.after-deadline", 1)

    snapshot = owner.snapshot("clock-failure-task")
    assert snapshot is not None
    assert snapshot["state"] == "expired"
    assert snapshot["worker_wall_ms"] == 1_000
    assert snapshot["worker_thread_cpu_ms"] is None
    assert snapshot["provider_submit_and_wait_wall_ms"] == 0
    assert snapshot["unattributed_worker_wall_ms"] == 1_000
    assert snapshot["truncated"] is True
    assert [item["operation"] for item in snapshot["counters"]] == [
        "store.before-deadline"
    ]

    wall_fails = [False]

    def wall_clock() -> int:
        if wall_fails[0]:
            raise RuntimeError("telemetry wall clock unavailable")
        return 400_000

    completion_owner = TaskTimingCaptureOwner(wall_clock_ms=wall_clock)
    assert completion_owner.arm_next_task(1_000)["state"] == "armed"
    with completion_owner.task_scope("completion-clock-failure"):
        pass
    wall_fails[0] = True
    completion_owner.complete("completion-clock-failure")
    completed = completion_owner.snapshot("completion-clock-failure")
    assert completed is not None
    assert completed["state"] == "complete"
    assert completed["completed_at_unix_ms"] >= completed["captured_at_unix_ms"]
    StandardControlTaskTimingProjection.model_validate(completed)


def test_control_monitor_is_bounded_and_cannot_accept_private_attempt_payloads() -> None:
    attempt = {
        "effect_ref": "effect:" + "b" * 64,
        "kind": "provider",
        "start_state": "authorized",
        "authorized_sequence": 2,
        "authorized_at_unix_ms": 10,
    }
    payload = {
        "execution_ref": "task:" + "a" * 64,
        "lifecycle_state": "queued",
        "phase": "initializing",
        "generation": 0,
        "cancel_requested": False,
        "emergency_fused": False,
        "consultation_open": False,
        "child_assignments": 0,
        "child_results": 0,
        "updated_at_unix_ms": 10,
        "recent_effect_attempts": [attempt] * MAX_CONTROL_MONITOR_ITEMS,
        "effect_attempt_count": MAX_CONTROL_MONITOR_ITEMS + 1,
        "effect_attempts_truncated": True,
    }
    StandardControlTaskStateProjection.model_validate_json(json.dumps(payload))
    with pytest.raises(ValidationError):
        StandardControlTaskStateProjection.model_validate_json(json.dumps({
            **payload, "recent_effect_attempts": [attempt] * (MAX_CONTROL_MONITOR_ITEMS + 1),
        }))
    with pytest.raises(ValidationError):
        StandardControlTaskStateProjection.model_validate_json(json.dumps({
            **payload, "effect_attempts_truncated": False,
        }))
    for private_field in (
        "provider",
        "channel",
        "key",
        "prompt",
        "tool_args",
        "path",
        "cookie",
        "outcome",
        "result",
        "success",
        "error",
    ):
        with pytest.raises(ValidationError):
            StandardControlEffectAttemptProjection.model_validate_json(json.dumps({
                **attempt, private_field: "private",
            }))
    with pytest.raises(ValidationError):
        StandardControlEffectAttemptProjection.model_validate_json(json.dumps({
            **attempt, "start_state": "started",
        }))


def test_standard_task_submit_rejects_every_external_authority_family() -> None:
    forbidden = {
        "channel_id": "channel-1",
        "model_id": "model-1",
        "provider_id": "provider-1",
        "model_option_ref": "model-option-1",
        "budget": {"tokens": 1},
        "tools": ["tool-1"],
        "skill_path": "skills/unsafe",
        "mcp_server": "mcp-1",
        "child": {"slots": 1},
        "profile": "profile-1",
        "cookie": "secret",
        "agent_authority_namespace": "caller/selected",
        "agent_id": "caller-agent",
        "name_ref": "name:orion",
        "title_source_policy": "caller-policy",
        "display_locale": "en",
        "origin": {"authenticated": True},
        "caller_ref": "self-declared-caller",
    }
    parse_standard_task_request(_submit_payload())
    for field_name, value in forbidden.items():
        payload = {**_submit_payload(), field_name: value}
        with pytest.raises(StandardPortProtocolError) as raised:
            parse_standard_task_request(payload)
        assert raised.value.error.code == "task_port_request_invalid"


def test_terminal_report_wire_is_strict_and_has_no_delivery_escape_hatches() -> None:
    pull_payload = {
        "schema_version": "2.0",
        "operation": "llm.task.terminal-report.pull",
        "limit": 50,
    }
    parse_standard_task_request(pull_payload)
    focused = parse_standard_task_request(
        {**pull_payload, "execution_ref": "task:" + "a" * 64}
    )
    assert focused.execution_ref == "task:" + "a" * 64
    parse_standard_task_request(_terminal_report_ack_payload())

    for payload in (
        {**pull_payload, "limit": 0},
        {**pull_payload, "limit": 51},
        {**pull_payload, "execution_ref": "task:invalid"},
        {**_terminal_report_ack_payload(), "reason": "Not accepted."},
        {
            **_terminal_report_ack_payload(),
            "disposition": "dropped",
            "reason": None,
        },
    ):
        with pytest.raises(StandardPortProtocolError) as raised:
            parse_standard_task_request(payload)
        assert raised.value.error.code == "task_port_request_invalid"

    for field_name, value in {
        "api_key": "secret",
        "browser_profile": "profile-1",
        "callback": "https://example.invalid/callback",
        "channel": "channel-1",
        "channel_id": "channel-1",
        "delivery_sink": "sink-1",
        "key": "secret",
        "lease": "lease-1",
        "profile": "profile-1",
        "provider": "provider-1",
        "provider_id": "provider-1",
        "report_sha256": "b" * 64,
        "recipient_scope_sha256": "c" * 64,
        "route": "route-1",
        "ttl": 60,
    }.items():
        with pytest.raises(StandardPortProtocolError) as raised:
            parse_standard_task_request(
                {**_terminal_report_ack_payload(), field_name: value}
            )
        assert raised.value.error.code == "task_port_request_invalid"

    report_fields = set(TerminalReport.model_fields)
    for forbidden in (
        "api_key",
        "browser",
        "channel",
        "cookie",
        "credential",
        "profile",
        "provider",
        "recipient_scope_sha256",
        "route",
        "sink",
    ):
        assert forbidden not in report_fields


def test_standard_task_wire_uses_only_opaque_scope_bound_views() -> None:
    request = StandardTaskGetRequest(
        schema_version="2.0",
        operation="llm.task.get",
        execution_ref="task:" + "a" * 64,
    )
    summary = StandardTaskSummary(
        execution_ref=request.execution_ref,
        task_port_ref="port:test",
        lifecycle_state=TaskLifecycleState.QUEUED,
        phase=TaskPhase.INITIALIZING,
        terminal_disposition=None,
        display=StandardTaskDisplaySnapshot(
            display_locale=DisplayLanguage.ZH_CN,
            display_name="猎户座",
            display_title="猎户座：完成一次有限任务。",
        ),
        created_at_unix_ms=1,
        updated_at_unix_ms=1,
    )
    response = StandardTaskGetResponse(
        execution_ref=request.execution_ref,
        disposition=TaskLookupDisposition.ACTIVE,
        task=summary,
        error=None,
    )
    payload = response.model_dump(mode="json")
    encoded = json.dumps(payload, ensure_ascii=False, sort_keys=True).casefold()
    assert "execution_id" not in StandardTaskGetRequest.model_fields
    assert "execution_id" not in encoded
    for forbidden in (
        "agent_id",
        "authority_namespace",
        "budget",
        "channel",
        "child",
        "cleanup",
        "cookie",
        "credential",
        "generation",
        "lease",
        "model_option",
        "name_ref",
        "plan_revision",
        "profile",
        "provider",
        "session",
        "title_source",
        "tool_effect",
    ):
        assert forbidden not in encoded


def test_standard_control_catalog_exposes_one_active_control_surface() -> None:
    descriptors = {item.command_ref: item for item in CONTROL_COMMAND_DESCRIPTORS}
    assert set(descriptors) == {
        "llm.control.catalog",
        "llm.control.snapshot",
        "llm.control.apply",
        "llm.control.task.cancel",
        "llm.control.task.fuse",
        "llm.control.diagnostics",
        "llm.control.diagnostics.capture",
        "llm.control.managed-catalog.get",
        "llm.control.managed-catalog.reconfigure",
    }
    host_commands = {
        "llm.control.managed-catalog.get",
        "llm.control.managed-catalog.reconfigure",
    }
    assert {
        item.command_ref for item in descriptors.values() if item.available
    } == set(descriptors) - host_commands
    assert descriptors["llm.control.managed-catalog.reconfigure"].effect_boundaries == (
        ControlEffectBoundary.ZERO_ACTIVE_REBUILD,
    )
    assert descriptors["llm.control.apply"].effect_boundaries == (
        ControlEffectBoundary.NEXT_TASK,
        ControlEffectBoundary.NEXT_ACQUISITION,
        ControlEffectBoundary.PROJECTION_ONLY,
    )
    encoded = json.dumps(
        [item.model_dump(mode="json") for item in descriptors.values()],
        sort_keys=True,
    ).casefold()
    for forbidden in ("browser", "cookie", "profile", "webview2", "cdp", "hwnd"):
        assert forbidden not in encoded


def test_standard_control_wire_rejects_in_band_identity_and_escape_metadata() -> None:
    base = {"schema_version": "2.0", "operation": "llm.control.catalog"}
    parse_standard_control_request(base)
    for field_name, value in {
        "owner": {"owner_namespace": "forged", "owner_id": "forged"},
        "caller_ref": "forged",
        "authenticated": True,
        "authority_refs": ["workbench.control.settings.write"],
        "disclosure_class": "beichen-full-control",
        "task_scope": "workbench-management",
        "metadata": {"command": "llm.control.apply"},
        "profile": "browser-profile",
    }.items():
        with pytest.raises(StandardPortProtocolError) as raised:
            parse_standard_control_request({**base, field_name: value})
        assert raised.value.error.code == "control_port_request_invalid"
