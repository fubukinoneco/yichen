import json

import pytest

from core.yichen_llm_workbench.v2.contracts import AcceptanceContract, BudgetVector
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    ModelFacingTaskState, ModelFacingWorkGuidance, ModelFacingChildGuidance,
    ModelFacingChildResult, ManagedProviderWireError, build_current_task_wire,
)
from core.yichen_llm_workbench.v2.task_runtime_protocol import accept_current_proposal, current_protocol_feedback


def state(**updates):
    value = ModelFacingTaskState(goal="Return one sentence.",
        acceptance=AcceptanceContract(summary="One sentence", criteria=("One sentence returned",)),
        instructions=("Be concise.", "Use only authorized tools."),
        work_guidance=ModelFacingWorkGuidance(instruction="Complete the task.",
            objective="Return one sentence.", acceptance_criteria=("One sentence returned",),
            stop_conditions=("Finish the task",), response_options=("progress", "terminal")))
    return value.model_copy(update=updates) if updates else value


def terminal(summary="One sentence."):
    return json.dumps({"kind": "terminal", "proposal": {"disposition": "completed",
        "summary": summary, "acceptance_review": [{"review_note": "Checked the sentence."}],
        "self_review": "The response satisfies the task."}})


def test_current_wire_uses_current_state_without_old_prompt():
    task = state()
    wire = build_current_task_wire(task)
    assert json.loads(wire.messages[1]["content"])["goal"] == task.goal
    assert accept_current_proposal(terminal(), state=task).proposal.summary == "One sentence."


def test_natural_language_is_delivery_not_a_filesystem_command():
    result = accept_current_proposal(terminal("The report is ready in the ordinary sense, not a file path."), state=state())
    assert result.proposal_kind == "terminal"


def test_child_minimal_result_is_natural_language_not_root_acceptance_or_tool_authority():
    text = "The answer is x=5. This text mentions a path but does not write a file."
    raw = {"kind": "terminal", "proposal": {"disposition": "completed", "summary": text}}
    accepted = accept_current_proposal(json.dumps(raw), state=state(), child_result=True)
    assert accepted.proposal.summary == text
    assert accepted.model_dump() == raw
    with pytest.raises(ManagedProviderWireError):
        accept_current_proposal(json.dumps(raw), state=state())
    raw["proposal"]["tool_call"] = {"descriptor_ref": "tool:hidden", "arguments": {}}
    with pytest.raises(ManagedProviderWireError):
        accept_current_proposal(json.dumps(raw), state=state(), child_result=True)


def test_child_old_misnested_review_gets_minimal_repair_guidance_without_guessing_success():
    raw = json.loads(terminal("x=5"))
    raw["proposal"]["acceptance_review"][0]["overall_evidence_refs"] = ["artifact:invented"]
    with pytest.raises(ManagedProviderWireError) as caught:
        accept_current_proposal(json.dumps(raw), state=state(), child_result=True)
    feedback = current_protocol_feedback(caught.value, child_result=True)
    assert "natural-language summary" in feedback["instruction"]
    minimal = feedback["terminal_shape_example"]
    assert set(minimal["proposal"]) == {"disposition", "summary"}
    assert accept_current_proposal(json.dumps(minimal), state=state(), child_result=True).proposal_kind == "terminal"
    assert accept_current_proposal(terminal(), state=state(), child_result=True).proposal_kind == "terminal"
    wire = build_current_task_wire(state(), child_result=True)
    assert "No acceptance_review" in wire.messages[0]["content"]
    assert "A blocked or failed Child ends only that assignment" in wire.messages[0]["content"]
    assert "exactly one acceptance_review" not in wire.messages[0]["content"]


def test_disallowed_tool_and_fabricated_artifact_are_rejected():
    with pytest.raises(ManagedProviderWireError):
        accept_current_proposal(json.dumps({"kind": "progress", "proposal": {
            "summary": "Call tool", "tool_call": {"descriptor_ref": "tool:hidden", "arguments": {}}}}), state=state())
    with pytest.raises(ManagedProviderWireError):
        accept_current_proposal(json.dumps({"kind": "progress", "proposal": {
            "summary": "Result", "evidence_refs": ["artifact:invented"]}}), state=state())


def test_acceptance_is_covered_without_model_written_internal_hashes():
    result = accept_current_proposal(terminal(), state=state())
    assert len(result.proposal.acceptance_review[0].acceptance_criterion_sha256) == 64
    raw = json.loads(terminal())
    raw["proposal"]["acceptance_review"] = []
    with pytest.raises(ManagedProviderWireError):
        accept_current_proposal(json.dumps(raw), state=state())


def test_identical_review_wording_still_binds_distinct_ordered_criteria():
    task = state(acceptance=AcceptanceContract(summary="Two checks", criteria=("First", "Second")))
    raw = json.loads(terminal())
    raw["proposal"]["acceptance_review"] *= 2
    accepted = accept_current_proposal(json.dumps(raw), state=task)
    assert len({item.acceptance_criterion_sha256 for item in accepted.proposal.acceptance_review}) == 2
    assert "acceptance_criterion_sha256" not in json.dumps(accepted.model_dump())


def test_child_review_does_not_require_ledger_receipts_or_an_extra_turn():
    task = state(history=(ModelFacingChildResult(assignment_id="child-one", terminal_state="completed", conclusion="Done"),))
    result = accept_current_proposal(json.dumps({"kind": "progress", "proposal": {
        "summary": "Reviewed", "child_result_reviews": [{"assignment_id": "child-one", "disposition": "accepted"}]}}), state=task)
    assert result.child_reviews[0]["assignment_id"] == "child-one"
    assert accept_current_proposal(terminal(), state=task).proposal_kind == "terminal"


def test_child_budget_is_supplied_by_framework_not_model():
    task = state(child_guidance=ModelFacingChildGuidance(available_allocations=1, model_options=("model:child",)))
    allocation = {"candidate_ref": "child-one", "objective": "Independent work",
        "completion_contract": {"summary": "Return result", "criteria": ["Result returned"]},
        "proposed_model_option_ref": "model:child", "selection_reason": "Independent useful work",
        "capability_subset": []}
    tranche = BudgetVector(wall_time_ms=100)
    result = accept_current_proposal(json.dumps({"kind": "progress", "proposal": {
        "summary": "Delegate", "child_allocations": [allocation]}}), state=task, child_tranche=tranche)
    assert result.proposal.child_allocations[0].requested_tranche == tranche
    allocation["requested_tranche"] = {"wall_time_ms": 999999}
    with pytest.raises(ManagedProviderWireError):
        accept_current_proposal(json.dumps({"kind": "progress", "proposal": {
            "summary": "Delegate", "child_allocations": [allocation]}}), state=task, child_tranche=tranche)


def test_misnested_self_review_reports_locations_without_echoing_values():
    raw = json.loads(terminal())
    raw["proposal"]["acceptance_review"][0]["self_review"] = raw["proposal"].pop("self_review")
    raw["proposal"]["summary"] = "private-business-answer"
    with pytest.raises(ManagedProviderWireError) as caught:
        accept_current_proposal(json.dumps(raw), state=state())
    feedback = current_protocol_feedback(caught.value)
    assert {item["path"] for item in feedback["issues"]} == {
        "$.proposal.acceptance_review[0].self_review", "$.proposal.self_review"}
    assert "private-business-answer" not in json.dumps(feedback)
    assert "directly to proposal" in feedback["instruction"]
    assert accept_current_proposal(json.dumps(feedback["terminal_shape_example"]), state=state()).proposal_kind == "terminal"


@pytest.mark.parametrize("field,value,path,expected", [
    ("residual_risks", "private-token", "$.proposal.residual_risks", "array"),
    ("overall_evidence_refs", [123], "$.proposal.overall_evidence_refs[0]", "string"),
])
def test_field_type_feedback_is_precise(field, value, path, expected):
    raw = json.loads(terminal())
    raw["proposal"][field] = value
    with pytest.raises(ManagedProviderWireError) as caught:
        accept_current_proposal(json.dumps(raw), state=state())
    issue = current_protocol_feedback(caught.value)["issues"][0]
    assert issue == {"path": path, "rule": "type", "expected": "Expected JSON type: " + expected}


def test_syntax_diagnostic_has_position_not_source_and_does_not_repair():
    text = '{"kind":"terminal","proposal":{"summary":"private-token"}'
    with pytest.raises(ManagedProviderWireError) as caught:
        accept_current_proposal(text, state=state())
    feedback = current_protocol_feedback(caught.value)
    assert feedback["issues"][0]["column"] == len(text) + 1
    assert feedback["issues"][0]["rule"] == "json_syntax"
    assert "private-token" not in json.dumps(feedback)


def test_schema_diagnostics_are_bounded_and_mask_arbitrary_keys():
    raw = json.loads(terminal())
    raw["private-token-as-key"] = "private-token-as-value"
    raw["proposal"]["residual_risks"] = list(range(100))
    with pytest.raises(ManagedProviderWireError) as caught:
        accept_current_proposal(json.dumps(raw), state=state())
    feedback = current_protocol_feedback(caught.value)
    assert len(feedback["issues"]) == 4
    assert "private-token" not in json.dumps(feedback)
    assert len(json.dumps(feedback)) < 4000


def test_protocol_prompt_states_types_for_optional_and_nested_fields():
    instruction = build_current_task_wire(state()).messages[0]["content"]
    for phrase in ("residual_risks is an array of strings", "self_review is a required string directly inside proposal",
                   "next_actions, and stop_conditions are arrays of strings", "requested_answer_schema is a JSON"):
        assert phrase in instruction


def test_multiple_missing_fields_each_get_their_own_schema_path():
    with pytest.raises(ManagedProviderWireError) as caught:
        accept_current_proposal('{"kind":"terminal","proposal":{}}', state=state())
    paths = {item["path"] for item in current_protocol_feedback(caught.value)["issues"]}
    assert paths == {"$.proposal.disposition", "$.proposal.summary", "$.proposal.acceptance_review", "$.proposal.self_review"}
