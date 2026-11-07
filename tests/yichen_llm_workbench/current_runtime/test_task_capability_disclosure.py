"""The model sees the exact capability requirements used by child admission."""
import json

import pytest

from core.yichen_llm_workbench.v2.production_config import ManagedNonWebToolBundle
from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state
from .test_task_runtime_attachments import (
    FileBackend, attachment, bundle_for, descriptor, dispatch, payload, replace_descriptor, root_for,
)


CAPABILITIES = ("capability:opaque-alpha", "capability:opaque-beta")
TOOL_REFS = ("tool:opaque:first-v1", "tool:opaque:second-v1", "tool:opaque:both-v1")


def mapping_case(directory, monkeypatch, *, swapped=False, subset=()):
    requirements = ((CAPABILITIES[int(swapped)],), (CAPABILITIES[1 - int(swapped)],), CAPABILITIES)
    items = tuple(replace_descriptor(descriptor(ref), display_name="Opaque task tool",
        description="Process a task item.", required_capability_refs=required)
        for ref, required in zip(TOOL_REFS, requirements))
    backends = tuple(FileBackend(item, directory / str(index), str(index))
        for index, item in enumerate(items))
    bundles = tuple(bundle_for(item, backend)[0] for item, backend in zip(items, backends))
    authority = type("ExactToolAuthority", (), {
        "authority_ref": items[0].origin.execution_authority_ref,
        "verify_backend_identity": lambda self, *, descriptor, backend: any(
            descriptor == item and backend is expected for item, expected in zip(items, backends)),
    })()
    bundle = ManagedNonWebToolBundle(descriptors=tuple(sorted(items, key=lambda item: item.descriptor_ref)),
        attempt_reservation_profiles=tuple(sorted((item.attempt_reservation_profiles[0] for item in bundles),
            key=lambda item: item.descriptor_ref)),
        backends={item.descriptor_ref: backend for item, backend in zip(items, backends)},
        backend_identity_authorities={authority.authority_ref: authority})
    seen = {}

    def respond(request):
        state = task_state(request)
        if state["goal"] == "child":
            seen["child"] = state
            child = next(row for row in fixture.kernel.coordinator.sessions()
                if row.spec.parent_execution_id is not None)
            assert {item["descriptor_ref"]: tuple(item["required_capability_refs"])
                for item in state["tools"]} == {
                    item.descriptor_ref: item.required_capability_refs for item in child.spec.envelope.descriptors}
            return response("Child done.")
        if not state["history"]:
            seen["parent"] = state
            seen["wire"] = json.loads(request.content)["messages"]
            parent = root_for(fixture, "mapping")
            assert {item["descriptor_ref"]: tuple(item["required_capability_refs"])
                for item in state["tools"]} == {
                    item.descriptor_ref: item.required_capability_refs for item in parent.spec.envelope.descriptors}
            seen["frozen_descriptors"] = tuple(parent.spec.envelope.descriptors)
            seen["frozen_envelope"] = parent.spec.envelope
            return proposal_response({"kind": "progress", "proposal": {"summary": "Delegate one bounded task.",
                "child_allocations": [{"candidate_ref": "one", "objective": "child",
                    "completion_contract": {"summary": "Return a result", "criteria": ["Return once"]},
                    "proposed_model_option_ref": state["child_guidance"]["model_options"][0],
                    "selection_reason": "Only the disclosed capability subset.", "capability_subset": list(subset)}]}})
        return response("Parent done.")

    released = []
    with current_kernel_fixture(directory / "kernel", monkeypatch, respond) as fixture:
        settings = fixture.kernel.configuration.settings_store.load()
        result = fixture.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "children", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 1}})
        assert result.error is None
        loan = attachment(fixture, "mapping", bundle, released)
        dispatch(fixture, payload("mapping", "parent"), loan)
        parent = root_for(fixture, "mapping")
        assert parent.done.wait(20)
        parent.future.result(timeout=5)
        assert parent.terminal_disposition.value == "completed", (parent.summary, parent.errors)
        assert tuple(seen["frozen_envelope"].descriptors) == seen["frozen_descriptors"]
        assert loan.released and released == ["mapping"]
        assert not any(backend.requests for backend in backends)
    seen["requirements"] = dict(zip(TOOL_REFS, requirements))
    return seen


@pytest.mark.parametrize("swapped", [False, True])
@pytest.mark.parametrize("subset", [(), (CAPABILITIES[0],), (CAPABILITIES[1],), CAPABILITIES])
def test_disclosed_requirements_match_frozen_envelope_and_child_subset(tmp_path, monkeypatch, swapped, subset):
    seen = mapping_case(tmp_path, monkeypatch, swapped=swapped, subset=subset)
    parent_tools = {item["descriptor_ref"]: item for item in seen["parent"]["tools"]}
    for ref, required in seen["requirements"].items():
        assert parent_tools[ref]["required_capability_refs"] == list(required)
    child_refs = {item["descriptor_ref"] for item in seen["child"]["tools"]} & set(TOOL_REFS)
    expected = {ref for ref, required in seen["requirements"].items() if set(required) <= set(subset)}
    assert child_refs == expected


def test_swapping_tool_requirements_is_visible_in_actual_parent_model_wire(tmp_path, monkeypatch):
    original = mapping_case(tmp_path / "original", monkeypatch, subset=(CAPABILITIES[0],))
    swapped = mapping_case(tmp_path / "swapped", monkeypatch, swapped=True, subset=(CAPABILITIES[0],))
    assert original["wire"] != swapped["wire"]
    assert original["parent"]["child_guidance"] == swapped["parent"]["child_guidance"]
    for state in (original["parent"], swapped["parent"]):
        for item in state["tools"]:
            item.pop("required_capability_refs")
    assert original["parent"] == swapped["parent"]
