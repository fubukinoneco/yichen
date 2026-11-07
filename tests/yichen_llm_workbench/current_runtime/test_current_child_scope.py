"""Delegated children see parent inputs as background, not a repeated assignment."""
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state


def test_actual_child_wire_isolates_parent_assignment_and_preserves_inputs(tmp_path, monkeypatch):
    parent_context = {
        "instructions": "You must allocate two real children before completing the parent task.",
        "reference": {"section": "shared-reference", "value": 23},
    }
    parent_business_input = {
        "instructions": "The parent must coordinate both child results.",
        "source": {"text": "Keep this source available to both children."},
    }
    child_states, child_scopes = [], []

    def respond(request):
        state = task_state(request)
        if state["goal"].startswith("Return delegated result "):
            child_states.append(state)
            child = next(session for session in fixture.kernel.coordinator.sessions()
                         if getattr(session.spec.request, "goal", None) == state["goal"])
            parent = fixture.kernel.coordinator.get(child.spec.parent_execution_id)
            child_scopes.append((child.spec.materialized_inputs is parent.spec.materialized_inputs,
                set(child.spec.envelope.allowed_capability_refs) <= set(parent.spec.envelope.allowed_capability_refs),
                child.spec.maximum_children == 0))
            return response(state["goal"])
        if not state["history"]:
            guidance = state["child_guidance"]
            return proposal_response({"kind": "progress", "proposal": {
                "summary": "Allocate the two independent assignments.",
                "child_allocations": [{
                    "candidate_ref": "child-" + label,
                    "objective": "Return delegated result " + label,
                    "completion_contract": {"summary": "Result " + label, "criteria": ["Return " + label]},
                    "proposed_model_option_ref": guidance["model_options"][0],
                    "selection_reason": "Independent delegated task.", "capability_subset": [],
                } for label in ("A", "B")],
            }})
        return response("Both delegated results received.")

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as fixture:
        settings = fixture.kernel.configuration.settings_store.load()
        applied = fixture.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "child-scope-settings", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
        assert applied.error is None, applied
        result = fixture.task.call({"schema_version": "2.0", "operation": "llm.task.submit",
            "caller_idempotency_key": "child-scope", "task_port_ref": "port:current-kernel-fixture",
            "goal": "Coordinate two delegated results.", "context": parent_context,
            "business_input": parent_business_input,
            "acceptance_contract": {"summary": "Both results", "criteria": ["Receive A and B"],
                "forbidden_outcomes": ["Do not modify the shared source."]}})
        assert result.admitted, result
        parent = next(session for session in fixture.kernel.coordinator.sessions()
                      if session.spec.parent_execution_id is None)
        assert parent.done.wait(20)
        assert parent.terminal_disposition.value == "completed", (parent.summary, parent.errors)
        assert len(child_states) == 2
        for state in child_states:
            assert state["context"] == {"parent_background": parent_context}
            assert state["business_input"] == {"parent_background": parent_business_input}
            assert "instructions" not in state["context"]
            assert "instructions" not in state["business_input"]
            assert state["child_guidance"] is None
            delegated = next(item for item in state["instructions"] if item.get("role") == "delegated_child")
            assert "already the delegated child" in delegated["instructions"]
            assert "Do not inherit the parent's obligation" in delegated["instructions"]
            assert delegated["parent_constraints"]["forbidden_outcomes"] == ["Do not modify the shared source."]
            label = state["goal"].rsplit(" ", 1)[1]
            assert state["acceptance"]["criteria"] == ["Return " + label]
        children = [session for session in fixture.kernel.coordinator.sessions() if session is not parent]
        assert len(children) == 2
        assert len(child_scopes) == 2 and all(all(scope) for scope in child_scopes)
        assert all(not hasattr(child.spec, "materialized_inputs") for child in children)
