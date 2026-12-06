"""A late physical outcome clears current liability, never repeats the task."""
import threading

import pytest

from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, submit, task_state
from core.yichen_llm_workbench.v2.task_runtime_tools import current_tool_failure
from core.yichen_llm_workbench.v2.tools.child_coordination import ChildCoordinationToolBackend


@pytest.mark.parametrize("delegated", [False, True])
def test_late_tool_result_retires_root_and_child_without_rewriting_report(tmp_path, monkeypatch, delegated):
    allow_result = threading.Event()
    physical, queries = [], []
    original = ChildCoordinationToolBackend.execute
    known, observed_states = {}, []

    def execute(backend, request, *, context):
        physical.append(request.attempt_ref)
        known[request.attempt_ref] = original(backend, request, context=context)
        return current_tool_failure(request, code="test_response_not_yet_known", unknown=True)

    def reconcile(backend, request, *, context):
        context.assert_request(request)
        context.raise_if_cancelled()
        queries.append(request.attempt_ref)
        return known[request.attempt_ref] if allow_result.is_set() else None

    monkeypatch.setattr(ChildCoordinationToolBackend, "execute", execute)
    monkeypatch.setattr(ChildCoordinationToolBackend, "reconcile", reconcile)

    def respond(request):
        state = task_state(request)
        observed_states.append(state)
        if delegated and state["goal"] != "Inspect one independent task.":
            if not state["history"]:
                guidance = state["child_guidance"]
                return proposal_response({"kind": "progress", "proposal": {
                    "summary": "Delegate the independent observation.", "child_allocations": [{
                        "candidate_ref": "child-observation", "objective": "Inspect one independent task.",
                        "completion_contract": {"summary": "Return the observation", "criteria": ["Inspect once"]},
                        "proposed_model_option_ref": guidance["model_options"][0],
                        "selection_reason": "Independent observation.",
                        "capability_subset": guidance["capability_options"],
                    }]}})
            return response()
        if not state["history"]:
            descriptor = next(row["descriptor_ref"] for row in state["tools"] if "child.coordination" in row["descriptor_ref"])
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Inspect the current task list.",
                "tool_call": {"descriptor_ref": descriptor, "arguments": {"action": "list"}},
            }})
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as fixture:
        if delegated:
            settings = fixture.kernel.configuration.settings_store.load()
            applied = fixture.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
                "caller_idempotency_key": "late-child-settings", "expected_settings_revision": settings.revision,
                "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}})
            assert applied.error is None
        admitted = submit(fixture.task)
        root = next(row for row in fixture.kernel.coordinator.sessions() if row.spec.parent_execution_id is None)
        assert root.done.wait(20), root.summary
        root.future.result()
        assert len(physical) == 1, repr({"terminals": [row.summary for row in fixture.kernel.coordinator.sessions()],
            "child_states": [{"goal": state["goal"], "tools": [row["descriptor_ref"] for row in state["tools"]],
                "tool_results": [row for row in state["history"] if row["kind"] == "tool"]}
                for state in observed_states if state["goal"] == "Inspect one independent task."]})
        assert root.owner.snapshot().open_attempt_count == 1
        if delegated:
            child_results = [row for row in root.owner.snapshot().context.value.history
                             if row.kind == "child"]
            # An accepted UNKNOWN child still reaches its parent; the liability
            # barrier is independent of business delivery and cannot be hidden.
            assert len(child_results) == 1
            child = next(row for row in fixture.kernel.coordinator.sessions()
                         if row.spec.parent_execution_id == root.execution_id)
            assert child_results[0].terminal_state == child.terminal_disposition.value
            assert root.terminal_disposition.value != "completed"
            assert sum(state["goal"] != "Inspect one independent task."
                       for state in observed_states) == 1
        pulled = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull",
            "execution_ref": admitted.execution_ref, "limit": 1})
        assert len(pulled.reports) == 1
        original_report = pulled.reports[0]
        ack = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
            "caller_idempotency_key": "late-ack", "report_ref": original_report.report_ref, "disposition": "accepted"})
        assert ack.error is None
        allow_result.set()
        with root.changed:
            assert root.changed.wait_for(lambda: root.owner.snapshot().status.value == "retired", timeout=12)
        for row in fixture.kernel.coordinator.sessions():
            with row.changed:
                assert row.changed.wait_for(lambda: row.owner.snapshot().status.value == "retired", timeout=12)
        assert len(physical) == 1 and queries
        assert root.report == original_report
        events = fixture.kernel.journal.read(root.execution_id).events
        assert sum(row.location.kind == "external_outcome_resolved" for row in events) == (2 if delegated else 1)
        assert sum(row.location.kind == "tool_request" for row in events) == 1
        if delegated:
            root_terminal = next(row.payload for row in events
                                 if row.location.kind == "task_terminal"
                                 and row.location.execution_id == root.execution_id)
            assert root_terminal["child_reply_budget"]["granted"] == 1
            assert root_terminal["child_reply_budget"]["used"] == 0
        assert not root.owner.snapshot().open_attempt_count
