import json
import threading
from concurrent.futures import Future

import httpx
import pytest

from .current_kernel_fixture import current_kernel_fixture


def submit(port, key="one"):
    return port.call({"schema_version": "2.0", "operation": "llm.task.submit",
        "caller_idempotency_key": key, "task_port_ref": "port:current-kernel-fixture",
        "goal": "Return the exact sentence: Current task completed.",
        "acceptance_contract": {"summary": "Return one sentence", "criteria": ["Return the requested sentence"]}})


def response(text="Current task completed."):
    return httpx.Response(200, json={"id": "reply-one", "choices": [{"index": 0,
        "finish_reason": "stop", "message": {"role": "assistant", "content": json.dumps({
            "kind": "terminal", "proposal": {"disposition": "completed", "summary": text,
                "acceptance_review": [{"review_note": "Verified the exact sentence."}],
                "self_review": "The exact sentence was returned."}})}}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130}})


def proposal_response(proposal):
    return httpx.Response(200, json={"choices": [{"index": 0, "finish_reason": "stop",
        "message": {"role": "assistant", "content": json.dumps(proposal)}}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 30, "total_tokens": 130}})


def task_state(request):
    content = json.loads(request.content)["messages"][1]["content"]
    return json.loads(content if isinstance(content, str) else content[0]["text"])


def test_normal_entry_completes_without_legacy_ledger_and_records_wire_once(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: response()) as f:
        result = submit(f.task)
        assert result.admitted, result
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20), "Fixed transport task did not finish"
        assert session.spec.state.child_guidance is None
        assert session.terminal_disposition.value == "completed", (session.summary, session.errors)
        assert session.summary == "Current task completed."
        assert session.owner.snapshot().status.value == "retired"
        assert len(f.calls) == 1
        repeated = submit(f.task)
        assert repeated.execution_ref == result.execution_ref
        assert len(f.calls) == 1
        events = f.kernel.journal.read(session.execution_id).events
        assert [event.location.kind for event in events] == ["task_admitted", "model_request", "model_response", "task_terminal"]
        actual = json.loads(f.calls[0].content)
        recorded = next(event.payload for event in events if event.location.kind == "model_request")
        assert recorded["body"] == actual
        assert "headers" not in recorded
        assert "unit-only-secret" not in json.dumps(recorded)
        assert not list(f.data_root.rglob("ledger"))


def test_two_independent_tasks_do_not_reuse_admission_command(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: response()) as f:
        first, second = submit(f.task, "first"), submit(f.task, "second")
        assert first.admitted and second.admitted
        assert first.execution_ref != second.execution_ref
        for session in f.kernel.coordinator.sessions():
            assert session.done.wait(20)
            assert session.terminal_disposition.value == "completed", session.summary
        assert len(f.calls) == 2


def test_cancel_during_physical_response_records_late_result_without_successor(tmp_path, monkeypatch):
    started, finish = threading.Event(), threading.Event()

    def respond(request):
        started.set()
        assert finish.wait(10)
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        result = submit(f.task)
        assert result.admitted
        assert started.wait(10)
        session = f.kernel.coordinator.sessions()[0]
        try:
            assert f.kernel.coordinator.cancel(session, "test_cancel")
        finally:
            finish.set()
        assert session.done.wait(20)
        assert session.terminal_disposition.value == "cancelled", session.summary
        assert session.owner.snapshot().open_attempt_count == 0
        assert len(f.calls) == 1
        assert any(event.location.kind == "model_response" for event in f.kernel.journal.read(session.execution_id).events)


def test_tool_failure_returns_to_model_without_cancelling_task(tmp_path, monkeypatch):
    def respond(request):
        state = task_state(request)
        if not state["history"]:
            descriptor = next(item["descriptor_ref"] for item in state["tools"] if "child" in item["descriptor_ref"])
            return proposal_response({"kind": "progress", "proposal": {"summary": "Inspect a missing child.",
                "tool_call": {"descriptor_ref": descriptor, "arguments": {"action": "read", "assignment_id": "missing-child"}}}})
        assert state["history"][-1]["kind"] == "tool"
        assert "assignment_not_found" in json.dumps(state["history"][-1])
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        assert submit(f.task).admitted
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20)
        assert session.terminal_disposition.value == "completed", session.summary
        assert len(f.calls) == 2
        events = f.kernel.journal.read(session.execution_id).events
        assert sum(row.location.kind == "tool_request" for row in events) == 1
        assert sum(row.location.kind == "tool_result" for row in events) == 1
        assert not any(row.location.kind == "task_cancelled" for row in events)


def test_real_child_owner_returns_once_with_parent_linkage(tmp_path, monkeypatch):
    def respond(request):
        state = task_state(request)
        if state["goal"] == "Return the child result.":
            return response("Child result completed.")
        if not state["history"]:
            guidance = state["child_guidance"]
            assert guidance["available_allocations"] >= 1
            assert "maximum_children" not in guidance
            return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate independent work.",
                "child_allocations": [{"candidate_ref": "child-one", "objective": "Return the child result.",
                    "completion_contract": {"summary": "Child result", "criteria": ["Return the child result"]},
                    "proposed_model_option_ref": guidance["model_options"][0],
                    "selection_reason": "This checks an independently scoped child.", "capability_subset": []}]}})
        assert any(row["kind"] == "child" and row["conclusion"] == "Child result completed." for row in state["history"])
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        assert settings.allowed_child_model_refs == ()
        denied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "too-many-children", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1000}})
        assert denied.error.code == "settings_authority_exceeded"
        assert f.kernel.configuration.settings_store.load() == settings
        applied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "children", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
        assert applied.error is None, applied
        assert submit(f.task).admitted
        parent = f.kernel.coordinator.sessions()[0]
        assert parent.done.wait(20)
        assert parent.terminal_disposition.value == "completed", parent.summary
        sessions = f.kernel.coordinator.sessions()
        assert len(sessions) == 2
        child = next(item for item in sessions if item is not parent)
        assert child.spec.parent_execution_id == parent.execution_id
        assert child.spec.root_execution_id == parent.execution_id
        assert child.spec.agent_owner.assignment_id == child.execution_id
        assert len(f.calls) == 3
        assert parent.owner.snapshot().status.value == child.owner.snapshot().status.value == "retired"
        events = f.kernel.journal.read(parent.execution_id).events
        assert sum(row.location.kind == "task_admitted" for row in events) == 2
        assert all(row.location.parent_execution_id == parent.execution_id for row in events if row.location.execution_id == child.execution_id)


@pytest.mark.parametrize("first_candidate", ["child-a", "child-b"])
def test_child_batch_feedback_precedes_independent_results(tmp_path, monkeypatch, first_candidate):
    release_later, later_delivered = Future(), threading.Event()
    later_candidate = "child-b" if first_candidate == "child-a" else "child-a"
    objectives = {"child-a": "Return 42.", "child-b": "Return 36."}
    conclusions = {"child-a": "42", "child-b": "36"}
    parent_states = []

    def respond(request):
        state = task_state(request)
        for candidate, objective in objectives.items():
            if state["goal"] == objective:
                return response(conclusions[candidate])
        parent_states.append(state)
        if not state["history"]:
            guidance = state["child_guidance"]
            assert guidance["available_allocations"] == 2
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Delegate both independent calculations.",
                "child_allocations": [{"candidate_ref": candidate, "objective": objective,
                    "completion_contract": {"summary": objective, "criteria": [objective]},
                    "proposed_model_option_ref": guidance["model_options"][0],
                    "selection_reason": "Independent calculation.", "capability_subset": []}
                    for candidate, objective in objectives.items()]}})
        receipts = [row for row in state["history"] if row["kind"] == "child_allocations"]
        results = [row for row in state["history"] if row["kind"] == "child"]
        assert len(receipts) == 1
        assignments = {row["candidate_ref"]: row["assignment_id"] for row in receipts[0]["assignments"]}
        assert set(assignments) == set(objectives)
        assert len(set(assignments.values())) == 2
        assert state["history"].index(receipts[0]) < state["history"].index(results[0])
        for row in results:
            assert row["assignment_id"] == assignments[row["candidate_ref"]]
            assert row["conclusion"] == conclusions[row["candidate_ref"]]
        if len(parent_states) == 2:
            assert [row["candidate_ref"] for row in results] == [first_candidate]
            assert not later_delivered.is_set()
            release_later.set_result(None)
            assert later_delivered.wait(10), "Second Child did not deliver its result"
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Both assignments were accepted; awaiting the remaining result, not reallocating."}})
        assert len(parent_states) == 3
        assert {row["candidate_ref"] for row in results} == set(objectives)
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        coordinator = f.kernel.coordinator
        run_child = coordinator._run_child

        def controlled_child(child, parent, token, number):
            if child.candidate_ref == later_candidate:
                yield release_later
            try:
                yield from run_child(child, parent, token, number)
            finally:
                if child.candidate_ref == later_candidate:
                    later_delivered.set()

        monkeypatch.setattr(coordinator, "_run_child", controlled_child)
        settings = f.kernel.configuration.settings_store.load()
        applied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "batch-children", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
        assert applied.error is None, applied
        try:
            assert submit(f.task).admitted
            parent = coordinator.sessions()[0]
            assert parent.done.wait(20), "Parent did not finish the two-Child task"
            assert parent.terminal_disposition.value == "completed", parent.summary
            sessions = coordinator.sessions()
            assert len(sessions) == 3
            assert len(parent_states) == 3 and len(f.calls) == 5
            assert all(item.owner.snapshot().status.value == "retired" for item in sessions)
            assert all(item.owner.snapshot().open_attempt_count == 0 for item in sessions)
            assert all(item.parent_delivery_complete for item in sessions if item is not parent)
            events = f.kernel.journal.read(parent.execution_id).events
            assert sum(row.location.kind == "task_admitted" for row in events) == 3
        finally:
            if not release_later.done():
                release_later.set_result(None)


def test_compaction_updates_note_only_when_context_is_full(tmp_path, monkeypatch):
    compacted = []

    def respond(request):
        messages = json.loads(request.content)["messages"]
        if messages[0]["content"].startswith("Compress the task history"):
            compacted.append(messages[1]["content"])
            from core.yichen_llm_workbench.v2.managed_provider_wire import ModelFacingToolResult
            current = f.kernel.coordinator.sessions()[0]
            f.kernel.coordinator._add_history(current, ModelFacingToolResult(content={"late_result": 42}))
            return httpx.Response(200, json={"choices": [{"message": {"role": "assistant", "content": "No external effect was performed. Return the requested sentence."}, "finish_reason": "stop", "index": 0}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}})
        state = task_state(request)
        if state.get("rolling_note"):
            assert len(state["history"]) == 1
            assert state["history"][0]["content"] == {"late_result": 42}
            return response()
        assert len(state["history"]) < 6, "Compaction did not occur at the configured boundary"
        return proposal_response({"kind": "progress", "proposal": {"summary": "x" * 16000}})

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        settings = f.kernel.configuration.settings_store.load()
        applied = f.control.call({"schema_version": "2.0", "operation": "llm.control.apply", "caller_idempotency_key": "compact",
            "expected_settings_revision": settings.revision, "patch": {"compression_target_tokens": 12000}})
        assert applied.error is None, applied
        assert submit(f.task).admitted
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20)
        assert session.terminal_disposition.value == "completed", session.summary
        assert len(compacted) == 1
        assert session.owner.snapshot().status.value == "retired"


def test_expired_completed_unacknowledged_session_does_not_keep_files_open(tmp_path, monkeypatch):
    from datetime import timedelta
    with current_kernel_fixture(tmp_path, monkeypatch, lambda request: response()) as f:
        assert submit(f.task).admitted
        session = f.kernel.coordinator.sessions()[0]
        assert session.done.wait(20)
        session.future.result()
        f.kernel.coordinator.prune_expired(session.finalized_at + timedelta(days=8))
        assert not f.kernel.coordinator.sessions()
        assert f.kernel.coordinator.registry.get(session.execution_id) is None
