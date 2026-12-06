"""Safe failure attribution through the real current-task queue, never a live model."""
import json
import threading

import httpx
import pytest

from core.yichen_llm_workbench.providers import ProviderExecutionError
from core.yichen_llm_workbench.v2.measurements import MeasuredBudgetVector
from core.yichen_llm_workbench.v2.task_runtime_history import CurrentTaskHistoryPort
from core.yichen_llm_workbench.v2.task_runtime_provider import current_provider_failure_code
from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeAttemptStatus
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, submit, task_state


PRIVATE_DETAIL = "private-http-body-and-exception-detail-must-not-reach-diagnostics"
OBJECTIVES = {"child-a": "Return child A.", "child-b": "Return child B."}


def enable_children(fixture, count=2):
    settings = fixture.kernel.configuration.settings_store.load()
    applied = fixture.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
        "caller_idempotency_key": "diagnostic-child-settings", "expected_settings_revision": settings.revision,
        "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": count}})
    assert applied.error is None, applied


def allocate(state, candidates):
    guidance = state["child_guidance"]
    return proposal_response({"kind": "progress", "proposal": {
        "summary": "Delegate independently scoped work.",
        "child_allocations": [{"candidate_ref": candidate, "objective": OBJECTIVES[candidate],
            "completion_contract": {"summary": "Return the child result", "criteria": [OBJECTIVES[candidate]]},
            "proposed_model_option_ref": guidance["model_options"][0],
            "selection_reason": "Independent bounded result.", "capability_subset": []}
            for candidate in candidates]}})


def assert_failure(session, code, stage):
    error, = session.errors
    assert error.code == code
    assert error.retryable is False
    assert error.sanitized_summary == session.summary
    assert f"stage={stage}" in session.summary
    assert f"execution_id={session.execution_id}" in session.summary
    assert "attempt_id=attempt-" in session.summary
    assert PRIVATE_DETAIL not in session.summary
    assert set(error.model_dump()) == {"code", "sanitized_summary", "retryable"}


@pytest.mark.parametrize("error,expected", [
    (RuntimeError("llm.workbench.queue_full"), "llm.workbench.queue_full"),
    (RuntimeError("llm.workbench.runtime_not_started"), "llm.workbench.runtime_not_started"),
    (RuntimeError("llm.workbench.v2_provider_execution_unauthorized"),
        "llm.workbench.v2_provider_execution_unauthorized"),
    (ProviderExecutionError("llm.provider_request_failed", PRIVATE_DETAIL), "llm.provider_request_failed"),
    (ProviderExecutionError("llm.interactive.sequence_catalog_changed", PRIVATE_DETAIL),
        "llm.interactive.sequence_catalog_changed"),
    (ProviderExecutionError("llm.task.sequence_catalog_changed", PRIVATE_DETAIL),
        "llm.task.sequence_catalog_changed"),
    ({"code": "llm.interactive.plugin_material_changed", "message": PRIVATE_DETAIL},
        "llm.interactive.plugin_material_changed"),
    ({"code": "llm.provider_unreachable", "message": PRIVATE_DETAIL, "detail": PRIVATE_DETAIL},
        "llm.provider_unreachable"),
    (RuntimeError("llm.workbench.queue_full: " + PRIVATE_DETAIL), None),
    (RuntimeError("llm." + PRIVATE_DETAIL), None),
    (RuntimeError("llm.workbench.queue_full", PRIVATE_DETAIL), None),
    (ValueError("llm.workbench.queue_full"), None),
    ({"code": "llm." + PRIVATE_DETAIL}, None),
    (ProviderExecutionError("llm." + PRIVATE_DETAIL, PRIVATE_DETAIL), None),
])
def test_provider_failure_classification_is_an_exact_allowlist(error, expected):
    assert current_provider_failure_code(error) == expected


@pytest.mark.parametrize("concurrency", [1, 2])
@pytest.mark.parametrize("first_candidate", ["child-a", "child-b"])
def test_same_model_queue_child_failure_parent_success_and_late_delivery(
        tmp_path, monkeypatch, concurrency, first_candidate):
    first_submitted, both_submitted, release_later = (threading.Event() for _ in range(3))
    later_entered = threading.Event()
    later_candidate = next(item for item in OBJECTIVES if item != first_candidate)
    registered, submissions, parent_states, physical_order = set(), [], [], []
    counter_lock = threading.Lock()
    active = peak = 0

    def respond(request):
        nonlocal active, peak
        state = task_state(request)
        candidate = next((key for key, goal in OBJECTIVES.items() if state["goal"] == goal), None)
        with counter_lock:
            active += 1
            peak = max(peak, active)
        try:
            if candidate is not None:
                if candidate == first_candidate:
                    assert both_submitted.wait(10), "Both children must enter the real runtime queue"
                    if concurrency == 2:
                        assert later_entered.wait(10), "Capacity two must execute both child requests concurrently"
                    with counter_lock:
                        physical_order.append(candidate)
                    return httpx.Response(503, json={"error": {"message": PRIVATE_DETAIL}})
                later_entered.set()
                assert release_later.wait(10), "First child result must reach its parent before the later response"
                with counter_lock:
                    physical_order.append(candidate)
                return response("Second child completed.")
            parent_states.append(state)
            if not state["history"]:
                return allocate(state, OBJECTIVES)
            results = [row for row in state["history"] if row["kind"] == "child"]
            if len(results) != 2:
                return proposal_response({"kind": "progress", "proposal": {"summary": "Await the accepted child."}})
            assert [row["candidate_ref"] for row in results] == [first_candidate, later_candidate]
            assert results[0]["terminal_state"] == "failed"
            assert "llm.provider_request_failed" in results[0]["conclusion"]
            assert "stage=provider_terminal" in results[0]["conclusion"]
            assert results[1]["terminal_state"] == "completed"
            return response()
        finally:
            with counter_lock:
                active -= 1

    with current_kernel_fixture(tmp_path, monkeypatch, respond, runtime_concurrency=concurrency) as f:
        coordinator, adapter = f.kernel.coordinator, f.kernel.coordinator.provider
        original_submit, original_run_child = adapter.submit, coordinator._run_child
        original_drain = coordinator._drain_children

        def observe_submit(owner, token, request, **kwargs):
            session = coordinator.get(token.execution_id)
            result = original_submit(owner, token, request, **kwargs)
            submissions.append((token.execution_id, token.attempt_id, request.model_id))
            if session.candidate_ref is not None:
                with counter_lock:
                    registered.add(session.candidate_ref)
                    if session.candidate_ref == first_candidate:
                        first_submitted.set()
                    if len(registered) == 2:
                        both_submitted.set()
            return result

        def order_child(child, *args):
            if child.candidate_ref == later_candidate:
                assert first_submitted.wait(10)
            return original_run_child(child, *args)

        def observe_drain(session):
            result = original_drain(session)
            context = session.owner.snapshot().context
            if context is not None and any(row.kind == "child" and row.candidate_ref == first_candidate
                                          for row in context.value.history):
                release_later.set()
            return result

        monkeypatch.setattr(adapter, "submit", observe_submit)
        monkeypatch.setattr(coordinator, "_run_child", order_child)
        monkeypatch.setattr(coordinator, "_drain_children", observe_drain)
        enable_children(f)
        try:
            admitted = submit(f.task)
            assert admitted.admitted
            root = coordinator.sessions()[0]
            assert root.done.wait(20), "Real queue must not deadlock when parent and children use one model"
            root.future.result()
            assert root.terminal_disposition.value == "completed", root.summary
            children = {row.candidate_ref: row for row in coordinator.sessions() if row is not root}
            failed = children[first_candidate]
            assert_failure(failed, "llm.provider_request_failed", "provider_terminal")
            assert physical_order == [first_candidate, later_candidate]
            assert peak == concurrency
            assert len({model for _, _, model in submissions}) == 1
            assert len({(execution, attempt) for execution, attempt, _ in submissions}) == len(submissions)
            assert sum(execution == failed.execution_id for execution, _, _ in submissions) == 1
            assert sum(task_state(call)["goal"] == OBJECTIVES[later_candidate] for call in f.calls) == 1
            assert PRIVATE_DETAIL not in json.dumps(parent_states)
            assert all(row.owner.snapshot().status.value == "retired" for row in coordinator.sessions())
            assert all(row.owner.snapshot().open_attempt_count == 0 for row in coordinator.sessions())
            assert all(row.parent_delivery_complete for row in children.values())
            assert not adapter._attempts and not adapter._consumed

            history = CurrentTaskHistoryPort(journal=f.kernel.journal)
            restored = next(row for row in history.sessions() if row.spec.execution_id == failed.execution_id)
            assert restored.errors == failed.errors
            projected = f.kernel.task_port_service.summary(restored)
            assert projected.errors == failed.errors
            report = f.kernel.task_port_service.report(root)
            original_snapshot = root.owner.snapshot()
            count = len(f.calls)
            with root.changed:
                root.child_deliveries.extend((child, child.parent_attempt) for child in children.values())
            coordinator._drain_children(root)
            assert root.owner.snapshot() == original_snapshot
            assert f.kernel.task_port_service.report(root) is report
            assert not root.child_deliveries and len(f.calls) == count
            assert submit(f.task).execution_ref == admitted.execution_ref
            assert len(f.calls) == count
        finally:
            first_submitted.set()
            both_submitted.set()
            release_later.set()


@pytest.mark.parametrize("cause,expected", [
    ("llm.workbench.queue_full", "llm.workbench.queue_full"),
    ("llm.workbench.runtime_not_started", "llm.workbench.runtime_not_started"),
    ("llm.workbench.v2_provider_execution_unauthorized", "llm.workbench.v2_provider_execution_unauthorized"),
    ("llm.workbench.queue_full: " + PRIVATE_DETAIL, "provider_submit_failed"),
])
def test_not_registered_child_failure_retains_safe_cause_and_parent_can_complete(
        tmp_path, monkeypatch, cause, expected):
    parent_states, rejected = [], []

    def respond(request):
        state = task_state(request)
        parent_states.append(state)
        if not state["history"]:
            return allocate(state, ["child-a"])
        child, = [row for row in state["history"] if row["kind"] == "child"]
        assert child["terminal_state"] == "failed"
        assert expected in child["conclusion"] and "stage=provider_submit" in child["conclusion"]
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond, runtime_concurrency=1) as f:
        runtime = f.kernel._provider_runtime
        submit_impl = runtime._submit_impl

        def reject(request, **kwargs):
            if request.job_id.startswith("child-"):
                rejected.append((request.job_id, request.step_id))
                raise RuntimeError(cause)
            return submit_impl(request, **kwargs)

        monkeypatch.setattr(runtime, "_submit_impl", reject)
        enable_children(f, 1)
        assert submit(f.task).admitted
        root = f.kernel.coordinator.sessions()[0]
        assert root.done.wait(20)
        root.future.result()
        assert root.terminal_disposition.value == "completed", root.summary
        child = next(row for row in f.kernel.coordinator.sessions() if row is not root)
        assert_failure(child, expected, "provider_submit")
        assert len(rejected) == 1 and len(f.calls) == 2
        events = f.kernel.journal.read(root.execution_id).events
        failed, = [row for row in events if row.location.execution_id == child.execution_id
                   and row.location.kind == "model_response"]
        assert failed.location.attempt_id == rejected[0][1]
        assert failed.location.parent_execution_id == root.execution_id
        assert failed.payload["error"] == {"code": expected, "stage": "provider_submit",
            "execution_id": child.execution_id, "attempt_id": rejected[0][1]}
        assert failed.payload["submission_state"] == "not_registered"
        assert failed.payload["physically_started"] is False
        assert PRIVATE_DETAIL not in json.dumps(failed.payload)
        assert PRIVATE_DETAIL not in json.dumps(parent_states)
        assert root.owner.snapshot().status.value == child.owner.snapshot().status.value == "retired"


@pytest.mark.parametrize("lost_stage", ["submit", "wait"])
def test_registered_lost_receipt_keeps_correlation_without_repeating_child(tmp_path, monkeypatch, lost_stage):
    def respond(request):
        state = task_state(request)
        if state["goal"] == OBJECTIVES["child-a"]:
            return response("Child completed despite a lost submission receipt.")
        return allocate(state, ["child-a"]) if not state["history"] else response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond, runtime_concurrency=1) as f:
        adapter = f.kernel.coordinator.provider
        invoke, lost = adapter._invoke, []

        def lose_receipt(operation, *args, **kwargs):
            result = invoke(operation, *args, **kwargs)
            execution = args[0].job_id if operation == "submit" else args[0] if operation == "wait" else None
            if operation == lost_stage and execution.startswith("child-") and not lost:
                if operation == "submit":
                    request = args[0]
                    invoke("wait", request.job_id, request.step_id, timeout_seconds=10)
                    lost.append((request.job_id, request.step_id))
                else:
                    lost.append((args[0], args[1]))
                raise RuntimeError("llm.workbench.invocation_conflict")
            return result

        monkeypatch.setattr(adapter, "_invoke", lose_receipt)
        enable_children(f, 1)
        assert submit(f.task).admitted
        root = f.kernel.coordinator.sessions()[0]
        assert root.done.wait(20)
        root.future.result()
        assert root.terminal_disposition.value == "completed", root.summary
        child = next(row for row in f.kernel.coordinator.sessions() if row is not root)
        assert child.terminal_disposition.value == "completed"
        assert len(lost) == 1 and len(f.calls) == 3
        diagnostics = [row for row in f.kernel.journal.read(root.execution_id).events
                       if row.location.execution_id == child.execution_id
                       and row.payload.get("submission_state") == "registered"]
        diagnostic, = diagnostics
        assert diagnostic.location.attempt_id == lost[0][1]
        assert diagnostic.payload["error"]["code"] == "llm.workbench.invocation_conflict"
        assert diagnostic.payload["error"]["stage"] == "provider_" + lost_stage
        assert child.owner.snapshot().open_attempt_count == 0


def test_unknown_submit_is_not_redispatched_and_late_proof_does_not_rewrite_report(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: response()) as f:
        coordinator, adapter = f.kernel.coordinator, f.kernel.coordinator.provider
        invoke, attempted, tokens = adapter._invoke, [], []
        original_submit = adapter.submit

        def capture_token(owner, token, request, **kwargs):
            tokens.append(token)
            return original_submit(owner, token, request, **kwargs)

        def unavailable(operation, *args, **kwargs):
            if operation == "submit":
                attempted.append(args[0])
                raise RuntimeError(PRIVATE_DETAIL)
            if operation == "submission_outcome":
                raise RuntimeError(PRIVATE_DETAIL)
            return invoke(operation, *args, **kwargs)

        monkeypatch.setattr(adapter, "_invoke", unavailable)
        monkeypatch.setattr(adapter, "submit", capture_token)
        admitted = submit(f.task)
        assert admitted.admitted
        root = coordinator.sessions()[0]
        assert root.done.wait(20)
        root.future.result()
        assert_failure(root, "provider_submit_failed", "provider_submit")
        assert len(attempted) == 1 and not f.calls
        snapshot = root.owner.snapshot()
        assert snapshot.open_attempt_count == 1
        assert not coordinator.cancel(root, "already_terminal")
        with pytest.raises(RuntimeError, match="not_quiescent"):
            adapter.retire()
        report = f.kernel.task_port_service.report(root)
        assert submit(f.task).execution_ref == admitted.execution_ref
        assert len(attempted) == 1
        token, = tokens
        assert root.owner.attempt(token).status is RuntimeAttemptStatus.UNKNOWN
        with pytest.raises(RuntimeError, match="single-use"):
            adapter.submit(root.owner, token, attempted[0])
        monkeypatch.setattr(adapter, "_invoke", invoke)
        assert adapter.submission_outcome(root.owner, token).state.value == "not_registered"
        reservation = next(item for item in snapshot.budget.value.reservations if item.attempt_ref == token.attempt_id)
        assert coordinator._resolve_responsibility(root, token, reservation.reservation_number,
            MeasuredBudgetVector.known_zero(), RuntimeAttemptStatus.NOT_EXECUTED,
            {"kind": "model", "physically_started": False})
        coordinator._retire_reconciled(root)
        assert root.owner.snapshot().status.value == "retired"
        assert not adapter._attempts and not adapter._consumed
        assert f.kernel.task_port_service.report(root) is report
        assert len(attempted) == 1 and not f.calls


def test_registered_diagnostic_write_failure_cannot_skip_physical_cleanup(tmp_path, monkeypatch):
    entered, release = threading.Event(), threading.Event()
    operations = []

    def respond(request):
        entered.set()
        assert release.wait(10)
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        coordinator, adapter = f.kernel.coordinator, f.kernel.coordinator.provider
        invoke, append = adapter._invoke, coordinator._append
        injected = False

        def lose_wait(operation, *args, **kwargs):
            nonlocal injected
            if operation == "completion_signal" and not injected:
                assert entered.wait(10)
                injected = True
                raise RuntimeError("llm.workbench.invocation_not_found")
            result = invoke(operation, *args, **kwargs)
            if operation == "cancel":
                operations.append("cancel")
                release.set()
            elif operation == "wait":
                assert result["physical_finished"] is True
                operations.append("physical_finished")
            return result

        def reject_diagnostic(session, kind, payload, **kwargs):
            if payload.get("submission_state") == "registered":
                operations.append("diagnostic")
                raise OSError(PRIVATE_DETAIL)
            return append(session, kind, payload, **kwargs)

        monkeypatch.setattr(adapter, "_invoke", lose_wait)
        monkeypatch.setattr(coordinator, "_append", reject_diagnostic)
        try:
            assert submit(f.task).admitted
            root = coordinator.sessions()[0]
            assert root.done.wait(20)
            root.future.result()
            assert operations == ["cancel", "physical_finished", "diagnostic"]
            assert len(f.calls) == 1
            assert root.owner.snapshot().open_attempt_count == 1
            assert root.terminal_disposition.value == "failed"
            assert PRIVATE_DETAIL not in root.summary
            assert (root.execution_id, next(iter(adapter._attempts))[1]) in adapter._attempts
        finally:
            release.set()


def test_same_model_credential_generation_change_keeps_authorization_rejection(tmp_path, monkeypatch):
    parent_results = []
    def respond(request):
        state = task_state(request)
        assert not state["history"]
        return allocate(state, ["child-a"])

    with current_kernel_fixture(tmp_path, monkeypatch, respond, runtime_concurrency=1) as f:
        coordinator = f.kernel.coordinator
        original_finish = coordinator._finish
        child_spec_factory = coordinator.child_spec_factory

        def rotate_after_child_admission(*args):
            spec = child_spec_factory(*args)
            f.kernel.credential_store.set_channel_secret("external_chat", "rotated-unit-only-secret")
            return spec

        def capture_parent_results(session, *args):
            if session.spec.parent_execution_id is None:
                parent_results.extend(row for row in session.owner.snapshot().context.value.history if row.kind == "child")
            return original_finish(session, *args)

        monkeypatch.setattr(coordinator, "_finish", capture_parent_results)
        monkeypatch.setattr(coordinator, "child_spec_factory", rotate_after_child_admission)
        enable_children(f, 1)
        assert submit(f.task).admitted
        root = f.kernel.coordinator.sessions()[0]
        assert root.done.wait(20)
        root.future.result()
        child = next(row for row in f.kernel.coordinator.sessions() if row is not root)
        code = "llm.workbench.v2_provider_execution_unauthorized"
        assert_failure(child, code, "provider_submit")
        assert_failure(root, code, "provider_submit")
        assert len(f.calls) == 1
        result, = parent_results
        assert result.assignment_id == child.execution_id
        assert code in result.conclusion
        assert child.owner.snapshot().status.value == root.owner.snapshot().status.value == "retired"


def test_cancelled_child_late_physical_response_never_starts_successor(tmp_path, monkeypatch):
    entered, release = threading.Event(), threading.Event()

    def respond(request):
        state = task_state(request)
        if state["goal"] == OBJECTIVES["child-a"]:
            entered.set()
            assert release.wait(10)
            return response("A late child answer must not revive the task.")
        assert not state["history"]
        return allocate(state, ["child-a"])

    with current_kernel_fixture(tmp_path, monkeypatch, respond, runtime_concurrency=1) as f:
        enable_children(f, 1)
        assert submit(f.task).admitted
        root = f.kernel.coordinator.sessions()[0]
        try:
            assert entered.wait(10)
            assert f.kernel.coordinator.cancel(root, "test_parent_cancelled")
        finally:
            release.set()
        assert root.done.wait(20)
        root.future.result()
        child = next(row for row in f.kernel.coordinator.sessions() if row is not root)
        assert child.terminal_disposition.value == root.terminal_disposition.value == "cancelled"
        assert len(f.calls) == 2
        assert all(row.owner.snapshot().status.value == "retired" for row in (root, child))
        assert all(row.owner.snapshot().open_attempt_count == 0 for row in (root, child))
        report = f.kernel.task_port_service.report(root)
        with root.changed:
            root.child_deliveries.append((child, child.parent_attempt))
        f.kernel.coordinator._drain_children(root)
        assert f.kernel.task_port_service.report(root) is report
        assert len(f.calls) == 2
