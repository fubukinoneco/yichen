import json
import threading

import pytest

from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, submit, task_state


def narrative():
    return proposal_response({"kind": "progress", "proposal": {"summary": "Working on the next step."}})


def invalid_terminal():
    return proposal_response({"kind": "terminal", "proposal": {
        "disposition": "completed", "summary": "3", "acceptance_review": [
            {"review_note": "Checked", "self_review": "Wrong location"}]}})


def test_repair_feedback_reaches_model_and_corrected_terminal_is_accepted(tmp_path, monkeypatch):
    def respond(request):
        history = task_state(request)["history"]
        if not history:
            return invalid_terminal()
        feedback = history[-1]["content"]
        assert feedback["error"] == "provider_protocol_invalid"
        assert any(issue["path"] == "$.proposal.self_review" for issue in feedback["issues"])
        return response("3")

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        assert submit(f.task).admitted
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20)
        assert session.terminal_disposition.value == "completed", session.summary
        assert session.summary == "3" and len(f.calls) == 2
        assert session.owner.snapshot().open_attempt_count == 0


@pytest.mark.parametrize("finish", [True, False])
def test_internal_progress_is_allowed_but_repeated_empty_turns_stop(tmp_path, monkeypatch, finish):
    limits = []

    def respond(request):
        if not limits:
            limits.append(f.kernel.coordinator.sessions()[0].spec.budget_policy.maximum_step_attempt_reservation.protocol_corrections)
        history = task_state(request)["history"]
        turns = sum(row["kind"] == "assistant" for row in history)
        if turns:
            assert history[-1]["content"]["warning"] == "progress_without_action"
        return response() if finish and turns == 2 else narrative()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        assert submit(f.task).admitted
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20)
        if finish:
            assert session.terminal_disposition.value == "completed", session.summary
            assert len(f.calls) == 3
        else:
            assert session.terminal_disposition.value == "failed", session.summary
            assert "provider_progress_stalled" in session.summary
            assert len(f.calls) == max(1, limits[0]) + 1
            assert session.errors[0].sanitized_summary == session.summary
        assert session.owner.snapshot().open_attempt_count == 0


def test_repeated_protocol_failure_retains_last_schema_path(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: invalid_terminal()) as f:
        assert submit(f.task).admitted
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20)
        assert session.terminal_disposition.value == "failed", session.summary
        assert "provider_protocol_correction_limit" in session.summary
        assert "$.proposal.self_review" in session.summary
        assert session.errors[0].sanitized_summary == session.summary
        assert session.owner.snapshot().open_attempt_count == 0


def test_child_budget_refusal_reaches_parent_without_preventing_own_completion(tmp_path, monkeypatch):
    child_results = []
    child_calls = []

    def respond(request):
        state = task_state(request)
        history = state["history"]
        if state["goal"] == "Calculate 1+2.":
            # Periodic lawful progress resets consecutive errors, not cumulative
            # correction usage or the one actual next correction reservation.
            child_calls.append(state)
            if len(child_calls) % 5 == 0:
                return narrative()
            return invalid_terminal()
        if not history:
            return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate the calculation.",
                "child_allocations": [{"candidate_ref": "arithmetic", "objective": "Calculate 1+2.",
                    "completion_contract": {"summary": "Return result", "criteria": ["Return 3"]},
                    "proposed_model_option_ref": state["child_guidance"]["model_options"][0],
                    "selection_reason": "User requested delegation", "capability_subset": []}]}})
        child = next(row for row in history if row["kind"] == "child")
        child_results.append(child)
        assert child["terminal_state"] == "blocked"
        return response("3; calculated directly after the child failed.")

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        applied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "recovery-children", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}})
        assert applied.error is None
        assert submit(f.task).admitted
        parent = f.kernel.coordinator.sessions()[0]
        assert parent.done.wait(20)
        assert child_results, parent.summary
        result = child_results[0]
        assert result["terminal_state"] == "blocked", result
        assert "protocol_corrections(required=1,remaining=0,soft=0)" in result["conclusion"], result
        assert "last_protocol_issue=" in result["conclusion"]
        assert "$.proposal.self_review" in result["conclusion"]
        assert parent.terminal_disposition.value == "completed", parent.summary
        assert parent.summary == "3; calculated directly after the child failed."
        child = next(item for item in f.kernel.coordinator.sessions() if item is not parent)
        assert child.errors[0].code == "CurrentBudgetExhausted"
        assert child.parent_delivery_complete
        assert all(item.owner.snapshot().open_attempt_count == 0 for item in (parent, child))
        terminal = next(event.payload for event in f.kernel.journal.read(parent.execution_id).events
            if event.location.kind == "task_terminal" and event.location.execution_id == child.execution_id)
        assert "protocol_corrections" in json.dumps(terminal)


def test_child_allocation_refusal_is_feedback_not_parent_failure(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.task_runtime_coordinator import CurrentBudgetExhausted
    from core.yichen_llm_workbench.v2.task_runtime_state import RuntimeAttemptKind

    def respond(request):
        state = task_state(request)
        if state["history"]:
            feedback = next(row for row in state["history"] if row["kind"] == "tool")
            assert feedback["content"]["error"] == "child_allocation_budget_unavailable"
            return response("Solved directly without starting a child.")
        return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate once",
            "child_allocations": [{"candidate_ref": "candidate", "objective": "Independent check",
                "completion_contract": {"summary": "Return result", "criteria": ["Return result"]},
                "proposed_model_option_ref": state["child_guidance"]["model_options"][0],
                "selection_reason": "Independent work", "capability_subset": []}]}})

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        assert f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "allocation-refusal", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}}).error is None
        coordinator = f.kernel.coordinator
        original_claim = coordinator._claim

        def refuse_child(session, kind, *args, **kwargs):
            if kind is RuntimeAttemptKind.CHILD:
                raise CurrentBudgetExhausted("capacity unavailable at reservation")
            return original_claim(session, kind, *args, **kwargs)

        monkeypatch.setattr(coordinator, "_claim", refuse_child)
        assert submit(f.task).admitted
        parent = coordinator.sessions()[0]
        assert parent.done.wait(20)
        parent.future.result()
        assert parent.terminal_disposition.value == "completed", parent.summary
        assert len(coordinator.sessions()) == 1
        assert not parent.children


def test_parent_can_replace_failed_child_and_receive_minimal_result_directly(tmp_path, monkeypatch):
    child_calls = []
    def respond(request):
        state = task_state(request)
        if state["goal"] in {"First approach", "Use a different approach"}:
            child_calls.append(state["goal"])
            return proposal_response({"kind": "terminal", "proposal": {
                "disposition": "blocked" if state["goal"] == "First approach" else "completed",
                "summary": "This approach cannot solve the problem." if state["goal"] == "First approach" else "x=5"}})
        children = [row for row in state["history"] if row["kind"] == "child"]
        if len(children) == 2:
            assert children[0]["terminal_state"] == "blocked"
            assert children[1]["terminal_state"] == "completed"
            assert children[1]["conclusion"] == "x=5"
            return response("x=5")
        objective = "First approach" if not children else "Use a different approach"
        assert state["child_guidance"]["available_allocations"] == 1
        return proposal_response({"kind": "progress", "proposal": {"summary": objective,
            "child_allocations": [{"candidate_ref": "arithmetic", "objective": objective,
                "completion_contract": {"summary": "Return result", "criteria": ["Return x=5"]},
                "proposed_model_option_ref": state["child_guidance"]["model_options"][0],
                "selection_reason": "Different approach after known failure", "capability_subset": []}]}})

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        assert f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "replacement-child", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}}).error is None
        assert submit(f.task).admitted
        parent = f.kernel.coordinator.sessions()[0]
        assert parent.done.wait(20)
        assert parent.terminal_disposition.value == "completed", parent.summary
        assert parent.summary == "x=5"
        assert child_calls == ["First approach", "Use a different approach"]
        assert len(parent.children) == 2
        assert all(child.parent_delivery_complete for child in parent.children.values())
        assert all(child.owner.snapshot().open_attempt_count == 0 for child in parent.children.values())
        terminal_events = [event.payload for event in f.kernel.journal.read(parent.execution_id).events
            if event.location.kind == "task_terminal" and event.location.execution_id != parent.execution_id]
        assert all(not item["structured_self_review_committed"] for item in terminal_events)
        assert all(not item["acceptance_coverage_verified"] for item in terminal_events)


@pytest.mark.parametrize("cancel", [False, True])
def test_narrative_waits_for_pending_child_and_can_be_cancelled(tmp_path, monkeypatch, cancel):
    release_child, waiting, announced = threading.Event(), threading.Event(), threading.Event()
    parent_calls = []

    def respond(request):
        state = task_state(request)
        if state["goal"] == "Slow child":
            assert release_child.wait(15)
            return response("Slow child done")
        if state["goal"] == "Fast child":
            return response("Fast child done")
        parent_calls.append(state)
        if not state["history"]:
            parent = f.kernel.coordinator.sessions()[0]
            original_park = f.kernel.coordinator._park_until

            def observe_park(session, ready):
                for wake in original_park(session, ready):
                    if session is parent and announced.is_set() and not wake.done():
                        waiting.set()
                    yield wake

            monkeypatch.setattr(f.kernel.coordinator, "_park_until", observe_park)
            return proposal_response({"kind": "progress", "proposal": {"summary": "Run both children",
                "child_allocations": [{"candidate_ref": goal.replace(" ", "-"), "objective": goal,
                    "completion_contract": {"summary": "Return result", "criteria": ["Return result"]},
                    "proposed_model_option_ref": state["child_guidance"]["model_options"][0],
                    "selection_reason": "Independent task", "capability_subset": []}
                    for goal in ("Fast child", "Slow child")]}})
        if len(parent_calls) == 2:
            announced.set()
            return narrative()
        assert release_child.is_set()
        assert len([row for row in state["history"] if row["kind"] == "child"]) == 2
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        applied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "waiting-children", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
        assert applied.error is None
        try:
            assert submit(f.task).admitted
            parent = f.kernel.coordinator.sessions()[0]
            assert waiting.wait(15), "Parent did not wait for actual pending child delivery"
            assert len(parent_calls) == 2
            if cancel:
                assert f.kernel.coordinator.cancel(parent, "cancel-pending-child")
            release_child.set()
            assert parent.done.wait(20)
            assert parent.terminal_disposition.value == ("cancelled" if cancel else "completed"), parent.summary
            assert len(parent_calls) == (2 if cancel else 3)
            assert all(item.owner.snapshot().open_attempt_count == 0 for item in f.kernel.coordinator.sessions())
        finally:
            release_child.set()
