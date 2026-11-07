from __future__ import annotations

import json

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub.contracts import CapabilityCatalogSnapshot, ControlMode
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiCognitionProposal,
    XingshiEventProposal,
    XingshiFormalProposalEnvelope,
    XingshiFormalTaskKind,
    XingshiJournalProposal,
    XingshiOrganizationMembershipProposal,
    XingshiOrganizationProposal,
    XingshiPersonRelationshipEdgePatchProposal,
    XingshiPersonRelationshipEdgeProposal,
    XingshiRelationshipProposal,
    XingshiTemporaryKnowledgeProposal,
    _freeze_formal_table_rows,
    _sha256_json,
    proposal_payload,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
    _TASK_COLLECTIONS,
    _cognition_input_schema,
    _stage_input_schema,
    project_formal_task_tools,
)
from .test_xingshi_formal_long_task import (
    _fixture,
    _stop_fixture_notebooks,
)


def _install_tables(store, context, rows):
    metadata = context.root_event.source.metadata
    view = store.load_reading_view(metadata["formal_reading_view_sha256"])
    visible, bindings = _freeze_formal_table_rows(rows)
    view["formal_table_views"] = visible
    view["formal_table_bindings"] = bindings
    view.pop("view_sha256")
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    metadata["formal_reading_view_sha256"] = view["view_sha256"]


def _knowledge_row(**changes):
    return {
        "record_id": "knowledge-existing",
        "knowledge_id": "knowledge-existing",
        "content": "An existing nonpersonal explanation.",
        "classification_basis": None,
        "notes": None,
        "tags": None,
        "source_refs": [],
        "revision": 7,
        "modified_at": "2026-10-14T01:02:03.000Z",
        **changes,
    }


@pytest.mark.parametrize("kind", list(_TASK_COLLECTIONS))
def test_task_provider_projection_preserves_authority_and_only_exposes_current_forms(kind):
    definitions = [registration.definition for registration in XingshiFormalTaskCapabilityProvider(lambda: None).load()]
    catalog = CapabilityCatalogSnapshot.create(
        generation=1, work_mode_id=1, control_mode=ControlMode.PROJECT,
        capabilities=definitions,
    )
    projected = project_formal_task_tools(catalog, kind)
    assert projected.capabilities == catalog.capabilities
    assert projected.catalog_hash == catalog.catalog_hash
    assert projected.provider_tools_hash != catalog.provider_tools_hash
    names = {tool.name for tool in projected.tools}
    cognition = kind == XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE
    assert ("xingshi_formal_cognition" in names) == cognition
    assert ("xingshi_formal_reflection" in names) == cognition
    assert len(projected.tools) == (6 if cognition else 4)
    source = next(tool for tool in projected.tools if tool.name == "xingshi_formal_source")
    table = next(form for form in source.parameters["oneOf"] if form["properties"]["action"]["const"] == "table")
    assert set(table["properties"]["collection"]["enum"]) == _TASK_COLLECTIONS[kind]
    stage = next(tool for tool in projected.tools if tool.name == "xingshi_formal_stage")
    collections = set()
    for form in stage.parameters["oneOf"]:
        selector = form["properties"]["collection"]
        collections.update(selector.get("enum", [selector.get("const")]))
    assert collections == _TASK_COLLECTIONS[kind]
    if kind in {XingshiFormalTaskKind.WEEKLY_JOURNAL, XingshiFormalTaskKind.YEARLY_JOURNAL}:
        assert "last_month_plan_review" not in json.dumps(stage.parameters)
        assert "new_month_plan" not in json.dumps(stage.parameters)


@pytest.mark.parametrize("kind", [kind for kind in _TASK_COLLECTIONS if kind != XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE])
@pytest.mark.parametrize("action", ["overview", "read", "remove", "submit"])
def test_non_cognition_reflection_calls_are_rejected_before_any_mutation(tmp_path, kind, action):
    store, context, tools, _ = _fixture(tmp_path, task_kind=kind.value, ledger_ready=False)
    with pytest.raises(ValueError, match="reflection_task_not_allowed"):
        tools["xingshi_formal_reflection"].execute({"action": action}, context)
    state = store.load_formal_task_state(context.run_id)
    assert state is None or state.get("reflection_draft") is None


@pytest.mark.parametrize(("model", "row"), [
    (XingshiCognitionProposal, {"payload": {"cognition_id": "cognition-new", "content": "Personal understanding."}}),
    (XingshiTemporaryKnowledgeProposal, {"knowledge_id": "knowledge-new", "content": "A general mechanism."}),
    (XingshiRelationshipProposal, {"person_id": "PID_one", "expected_revision": 4, "occurred_week": "2026-W41", "temporary_notes": "An update."}),
    (XingshiPersonRelationshipEdgeProposal, {"target_person_id": "PID_two", "relation_labels": ["friend"]}),
    (XingshiOrganizationProposal, {"organization_id": "organization-one", "organization_kind": "group", "title": "A group"}),
    (XingshiOrganizationMembershipProposal, {"operation": "upsert", "organization_id": "organization-one", "person_channel_identity": {"key": "qq", "value": "10001"}, "relation_label": "member"}),
    (XingshiJournalProposal, {"kind": "weekly", "journal_id": "journal-one", "title": "A week", "content": "Personal reflection.", "period_start": "2026-10-05", "period_end": "2026-10-11"}),
])
def test_non_event_proposal_dtos_default_sources_without_relaxing_supplied_refs(model, row):
    parsed = model.model_validate(row)
    assert parsed.source_refs == []
    assert model.model_validate(parsed.model_dump(mode="json", exclude_none=True)) == parsed
    with pytest.raises(ValidationError):
        model.model_validate({**row, "source_refs": ["invalid source with spaces"]})
    with pytest.raises(ValidationError):
        model.model_validate({**row, "source_refs": ["source-one", "source-one"]})


def test_event_refs_and_relationship_selectors_remain_required():
    with pytest.raises(ValidationError):
        XingshiEventProposal(summary="An event.")
    with pytest.raises(ValidationError):
        XingshiEventProposal(summary="An event.", source_refs=[])
    edge = XingshiPersonRelationshipEdgePatchProposal(
        operation="upsert", target_person_id="PID_two", relation_labels=["friend"],
    )
    assert edge.source_refs is None
    for row in (
        {"operation": "upsert", "relation_labels": ["friend"]},
        {"operation": "upsert", "target_person_id": "10001", "relation_labels": ["friend"]},
        {"operation": "remove", "target_person_id": "PID_two", "source_refs": []},
    ):
        with pytest.raises(ValidationError):
            XingshiPersonRelationshipEdgePatchProposal.model_validate(row)


def test_optional_cognition_sources_preserve_search_terms_full_old_body_and_trusted_revision(tmp_path):
    class Bridge:
        def request(self, run_id, operation, payload):
            assert payload["source_refs"] == []
            return {
                **{key: payload[key] for key in ("schema_version", "formal_run_id", "formal_step_id", "source_manifest_sha256", "source_refs")},
                "candidate": {key: payload[key] for key in ("candidate_statement", "synonym_terms", "near_synonym_terms", "antonym_or_reverse_terms", "tags")},
                "channel_counts": {"tag": 1, "synonym": 0, "near_synonym": 0, "antonym_or_reverse": 0},
                "cognitions": [{"cognition": {"cognition_id": "cognition-old", "content": "The complete existing cognition body.", "revision": 9}, "channels": ["tag"]}],
            }

    store, context, tools, _ = _fixture(tmp_path, task_kind="daily_cognition_and_temporary_knowledge", bridge=Bridge(), ledger_ready=False)
    request = {
        "action": "upsert", "candidate_statement": "A personal understanding.",
        "synonym_terms": ["same"], "near_synonym_terms": ["near"],
        "antonym_or_reverse_terms": ["opposite"], "tags": ["method"],
    }
    validator = Draft202012Validator(_cognition_input_schema())
    assert not list(validator.iter_errors(request))
    assert list(validator.iter_errors({**request, "synonym_terms": []}))
    candidate = tools["xingshi_formal_cognition"].execute(request, context)
    assert candidate["source_refs"] == []
    assert candidate["cognitions"][0]["cognition"]["content"] == "The complete existing cognition body."
    assert "revision" not in candidate["cognitions"][0]["cognition"]
    tools["xingshi_formal_stage"].execute({
        "action": "upsert", "collection": "cognitions", "operation": "replace",
        "old_refs": [{"cognition_id": "cognition-old"}],
        "outputs": [{"cognition_id": "cognition-old", "content": "A revised personal understanding."}],
        "judgment": "A meaningful refinement.",
    }, context)
    tools["xingshi_formal_finish"].execute({}, context)
    proposal = store.load_formal_task_state(context.run_id)["finish"]["proposal"]
    assert proposal["cognitions"][0]["source_refs"] == []
    assert proposal["cognitions"][0]["expected_revision"] == 9
    assert proposal["cognition_revisions"][0]["all_old_refs"] == [{"cognition_id": "cognition-old", "revision": 9}]


@pytest.mark.parametrize("operation", ["create", "update", "delete"])
def test_knowledge_operation_reaches_finish_artifact_and_result_store_with_bound_revision(tmp_path, operation):
    store, context, tools, _ = _fixture(tmp_path, task_kind="daily_cognition_and_temporary_knowledge", ledger_ready=False)
    _install_tables(store, context, {"temporary_knowledge": [_knowledge_row()]})
    table = tools["xingshi_formal_source"].execute({"action": "table", "collection": "temporary_knowledge"}, context)
    target = table["current_rows"][0]
    assert target["knowledge_id"] == "knowledge-existing" and "revision" not in target
    request = {"action": "upsert", "collection": "temporary_knowledge", "operation": operation}
    if operation == "create":
        request["content"] = "A new general mechanism."
    else:
        request.update(knowledge_id=target["knowledge_id"], expected_modified_at=target["modified_at"])
        if operation == "update":
            request["content"] = "A corrected general mechanism."
    assert not list(Draft202012Validator(_stage_input_schema()).iter_errors(request))
    staged = tools["xingshi_formal_stage"].execute(request, context)
    assert staged["staged"]
    tools["xingshi_formal_finish"].execute({}, context)
    state = store.load_formal_task_state(context.run_id)
    proposal = state["finish"]["proposal"]
    row = proposal["temporary_knowledge"][0]
    assert row["source_refs"] == [] and "expected_modified_at" not in row
    assert row.get("operation", "create") == operation
    assert row.get("expected_revision") == (None if operation == "create" else 7)
    assert ("content" in row) == (operation != "delete")
    decoded = XingshiFormalProposalEnvelope.model_validate(proposal)
    serialized, digest = proposal_payload(decoded)
    assert serialized == proposal and digest == state["finish"]["proposal_sha256"]
    descriptor = store.save_formal_tool_result(context.run_id, proposal)
    result = store.read_formal_tool_result(context.run_id, descriptor["result_ref"], byte_start=0, maximum_payload_bytes=20000)
    assert json.loads(result["chunk_text"]) == proposal


def test_knowledge_create_collision_is_early_but_identical_payload_is_idempotent(tmp_path):
    store, context, tools, _ = _fixture(tmp_path, task_kind="daily_cognition_and_temporary_knowledge", ledger_ready=False)
    _install_tables(store, context, {"temporary_knowledge": [_knowledge_row()]})
    request = {"action": "upsert", "collection": "temporary_knowledge", "knowledge_id": "knowledge-existing", "content": _knowledge_row()["content"]}
    assert tools["xingshi_formal_stage"].execute(request, context)["staged"]
    with pytest.raises(HubRuntimeError) as error:
        tools["xingshi_formal_stage"].execute({**request, "content": "Different content."}, context)
    assert error.value.details["reason"] == "temporary_knowledge_create_conflict"
    with pytest.raises(HubRuntimeError):
        tools["xingshi_formal_stage"].execute({**request, "tags": ["new-tag"]}, context)
    assert tools["xingshi_formal_stage"].execute({"action": "remove", "collection": "temporary_knowledge", "item_key": "knowledge-existing"}, context)["removed"]
    assert tools["xingshi_formal_finish"].execute({}, context)["decision"] == "noop"


@pytest.mark.parametrize("changes", [
    {"knowledge_id": "knowledge-not-returned"},
    {"expected_modified_at": "2026-10-14T01:02:04.000Z"},
    {"expected_modified_at": None},
    {"expected_revision": 7},
    {"source_refs": ["not-a-returned-source-alias"]},
])
def test_knowledge_changes_reject_untrusted_or_stale_bindings_and_supplied_false_sources(tmp_path, changes):
    store, context, tools, _ = _fixture(tmp_path, task_kind="daily_cognition_and_temporary_knowledge", ledger_ready=False)
    _install_tables(store, context, {"temporary_knowledge": [_knowledge_row()]})
    request = {"action": "upsert", "collection": "temporary_knowledge", "operation": "update", "knowledge_id": "knowledge-existing", "expected_modified_at": _knowledge_row()["modified_at"], "content": "A corrected mechanism.", **changes}
    with pytest.raises((ValueError, HubRuntimeError)):
        tools["xingshi_formal_stage"].execute(request, context)
    state = store.load_formal_task_state(context.run_id)
    assert not state["staged"]["temporary_knowledge"]


def test_restore_error_knowledge_row_cannot_become_a_mutation_target(tmp_path):
    store, context, tools, _ = _fixture(tmp_path, task_kind="daily_cognition_and_temporary_knowledge", ledger_ready=False)
    _install_tables(store, context, {"temporary_knowledge": [_knowledge_row(restore_error={"code": "body_unavailable"})]})
    with pytest.raises(ValueError, match="knowledge_selector_unavailable"):
        tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": "temporary_knowledge", "operation": "delete", "knowledge_id": "knowledge-existing", "expected_modified_at": _knowledge_row()["modified_at"]}, context)


@pytest.mark.parametrize("kind", ["weekly_journal", "yearly_journal"])
def test_journal_table_does_not_expose_monthly_fields(tmp_path, kind):
    _, context, tools, _ = _fixture(tmp_path, task_kind=kind, ledger_ready=False)
    table = tools["xingshi_formal_source"].execute({"action": "table", "collection": "journals"}, context)
    assert "last_month_plan_review" not in json.dumps(table)
    assert "new_month_plan" not in json.dumps(table)
