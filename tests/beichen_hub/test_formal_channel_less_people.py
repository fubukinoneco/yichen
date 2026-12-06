from __future__ import annotations

import json
from hashlib import sha256
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalArtifactStore,
    XingshiFormalProposalEnvelope,
    XingshiOrganizationMembershipProposal,
    XingshiRelationshipProposal,
    _freeze_relationship_subjects,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import XingshiFormalTaskCapabilityProvider

from .test_xingshi_formal_long_task import (
    _fixture, _install_relationship_view, _stop_fixture_notebooks,
)


PERSON_ID = "PID_00000000000000000000000001"
CORE = {
    "objective_identity_attributes": {"kinship": "mother"},
    "objective_relationships": [],
    "subjective_relationships": [],
    "subjective_affinity": 0,
    "knowledge_and_experiences": [],
    "long_term_summary": "The user's mother.",
}


def _relationship_fixture(tmp_path, *, channels=None):
    store, context, tools, _ = _fixture(
        tmp_path, task_kind="daily_relationship_and_organization", ledger_ready=False,
    )
    channels = channels or {}
    visible, bindings = _freeze_relationship_subjects({"subjects": [{
        "sort_key": "person:one", "candidate_id": "candidate-existing",
        "person_id": PERSON_ID, "revision": 7,
        "channel_identity_index": channels, "current_channel_identity_index": channels,
        "names": ["Saved relative"], "current_values": dict(CORE),
    }, {
        "sort_key": "person:two", "candidate_id": "candidate-second",
        "person_id": "PID_00000000000000000000000002", "revision": 8,
        "channel_identity_index": {}, "current_channel_identity_index": {},
        "names": ["Another saved relative"], "current_values": dict(CORE),
    }]})
    _install_relationship_view(store, context, visible_subjects=visible, subject_bindings=bindings)
    return store, context, tools


def _stage(tools, context, collection, **fields):
    return tools["xingshi_formal_stage"].execute({
        "action": "upsert", "collection": collection, **fields,
    }, context)


def _organization(tools, context):
    return _stage(tools, context, "organizations", organization_kind="family", title="Family")["item_key"]


def test_explicit_local_person_schema_and_empty_channel_dto():
    schema = next(item.definition.input_schema
                  for item in XingshiFormalTaskCapabilityProvider(lambda: None).load()
                  if item.definition.llm_name == "xingshi_formal_stage")
    validator = Draft202012Validator(schema)
    create = {"action": "upsert", "collection": "relationships", "new_local_person": True, **CORE}
    assert not list(validator.iter_errors(create))
    assert list(validator.iter_errors({**create, "subject_alias": "P000001"}))
    assert list(validator.iter_errors({key: value for key, value in create.items() if key != "long_term_summary"}))
    assert list(validator.iter_errors({**create, "channel_identity_index": {"guessed": "123"}}))
    assert XingshiRelationshipProposal.model_validate({
        **CORE, "candidate_id": "candidate-local", "channel_identity_index": {},
        "occurred_week": "2026-W36",
    }).channel_identity_index == {}
    for selector in ({"person_id": PERSON_ID}, {"person_candidate_id": "candidate-local"}):
        assert XingshiOrganizationMembershipProposal.model_validate({
            "organization_id": "family", "operation": "upsert", "relation_label": "member", **selector,
        })
    with pytest.raises(ValidationError, match="exactly one"):
        XingshiOrganizationMembershipProposal.model_validate({
            "organization_id": "family", "operation": "remove", "person_id": PERSON_ID,
            "person_candidate_id": "candidate-local",
        })


def test_whole_relationship_freeze_keeps_channel_less_people_writable(tmp_path):
    store, context, tools = _relationship_fixture(tmp_path)
    table = tools["xingshi_formal_source"].execute({"action": "table", "collection": "relationships"}, context)
    assert table["row_count"] == 2
    assert all(row["can_stage_relationship"] and row["channel_identities"] == [] for row in table["current_rows"])
    _stage(tools, context, "relationships", subject_alias="P000001", temporary_notes="A saved relative's note.",
           person_relationship_patches=[{"operation": "upsert", "target_subject_alias": "P000002", "relation_labels": ["relative"]}])
    organization_id = _organization(tools, context)
    _stage(tools, context, "organization_memberships", organization_id=organization_id,
           person_subject_alias="P000001", operation="upsert", relation_label="member")
    tools["xingshi_formal_finish"].execute({}, context)
    proposal = store.load_formal_task_state(context.run_id)["finish"]["proposal"]
    assert proposal["relationships"][0]["person_id"] == PERSON_ID
    assert proposal["relationships"][0]["expected_revision"] == 7
    assert proposal["organization_memberships"][0]["person_id"] == PERSON_ID


@pytest.mark.parametrize("membership_first", [True, False])
def test_membership_and_last_channel_removal_have_no_order_dependency(tmp_path, membership_first):
    store, context, tools = _relationship_fixture(tmp_path, channels={"qq-account": "10001"})
    organization_id = _organization(tools, context)
    def membership():
        _stage(tools, context, "organization_memberships", organization_id=organization_id,
               person_subject_alias="P000001", operation="upsert", relation_label="member")
    def remove_channel():
        _stage(tools, context, "relationships", subject_alias="P000001",
               channel_identity_patches=[{"operation": "remove", "channel_alias": "C000001"}])
    for operation in (membership, remove_channel) if membership_first else (remove_channel, membership):
        operation()
    tools["xingshi_formal_finish"].execute({}, context)
    proposal = store.load_formal_task_state(context.run_id)["finish"]["proposal"]
    assert proposal["organization_memberships"][0]["person_id"] == PERSON_ID
    assert "person_channel_identity" not in proposal["organization_memberships"][0]
    assert proposal["relationships"][0]["expected_revision"] == 7
    assert proposal["relationships"][0]["channel_identity_patches"] == [{
        "operation": "remove", "channel_identity": {"key": "qq-account", "value": "10001"},
    }]


def test_local_people_get_stable_distinct_aliases_link_and_continue(tmp_path):
    store, context, tools = _relationship_fixture(tmp_path)
    context.root_event.source.metadata["formal_continuation_binding_sha256"] = "4" * 64
    first = _stage(tools, context, "relationships", new_local_person=True, **CORE)
    second = _stage(tools, context, "relationships", new_local_person=True, **CORE)
    assert first["subject_alias"] == "P000003" and second["subject_alias"] == "P000004"
    _stage(tools, context, "relationships", subject_alias=first["subject_alias"],
           person_relationship_patches=[{"operation": "upsert", "target_subject_alias": second["subject_alias"], "relation_labels": ["relative"]}])
    _stage(tools, context, "relationships", subject_alias=first["subject_alias"], temporary_notes="A later draft edit.")
    organization_id = _organization(tools, context)
    _stage(tools, context, "organization_memberships", organization_id=organization_id,
           person_subject_alias=second["subject_alias"], operation="upsert", relation_label="member")
    original = store.load_formal_task_state(context.run_id)
    candidates = original["local_person_subjects"]
    assert len(set(candidates.values())) == 2
    assert all(row["channel_identity_index"] == {} for row in original["staged"]["relationships"].values())
    store.close()
    reopened = XingshiFormalArtifactStore(tmp_path / "formal")
    try:
        assert reopened.load_formal_task_state(context.run_id)["local_person_subjects"] == candidates
        continued_context = SimpleNamespace(
            run_id="beichen-run-2", logical_work_thread=context.logical_work_thread,
            root_event=SimpleNamespace(actor=context.root_event.actor, source=SimpleNamespace(
                adapter="xingshi_formal", metadata={**context.root_event.source.metadata,
                    "formal_attempt": 2, "formal_continuation_source_beichen_run_id": context.run_id},
            )),
        )
        continued_tools = {item.definition.llm_name: item.handler
                           for item in XingshiFormalTaskCapabilityProvider(lambda: reopened).load()}
        table = continued_tools["xingshi_formal_source"].execute({
            "action": "table", "collection": "relationships", "offset": 1, "limit": 2,
        }, continued_context)
        assert table["row_count"] == 4 and table["next_offset"] == 3
        assert [row["subject_alias"] for row in table["current_rows"]] == ["P000002", "P000003"]
        review = continued_tools["xingshi_formal_review"].execute({}, continued_context)
        assert "candidate_local_" not in json.dumps(review)
        assert [row["subject_alias"] for row in review["local_person_subjects"]] == ["P000003", "P000004"]
        assert reopened.load_formal_task_state(continued_context.run_id)["local_person_subjects"] == candidates
        continued_tools["xingshi_formal_finish"].execute({}, continued_context)
        proposal = reopened.load_formal_task_state(continued_context.run_id)["finish"]["proposal"]
        assert proposal["relationships"][0]["temporary_notes"] == "A later draft edit."
        assert proposal["relationships"][0]["person_relationship_patches"][0]["target_candidate_id"] == candidates["P000004"]
        assert proposal["organization_memberships"][0]["person_candidate_id"] == candidates["P000004"]
    finally:
        reopened.close()


def test_withdrawal_retains_alias_and_rechecks_link_dependencies(tmp_path):
    store, context, tools = _relationship_fixture(tmp_path)
    relative = _stage(tools, context, "relationships", new_local_person=True, **CORE)
    alias = relative["subject_alias"]
    candidate_id = store.load_formal_task_state(context.run_id)["local_person_subjects"][alias]
    _stage(tools, context, "relationships", subject_alias="P000001",
           person_relationship_patches=[{"operation": "upsert", "target_subject_alias": alias, "relation_labels": ["relative"]}])
    tools["xingshi_formal_stage"].execute({"action": "remove", "collection": "relationships", "item_key": relative["item_key"]}, context)
    with pytest.raises(ValueError, match="relationship_target_requires_relationship"):
        tools["xingshi_formal_finish"].execute({}, context)
    next_person = _stage(tools, context, "relationships", new_local_person=True, **CORE)
    assert next_person["subject_alias"] != alias
    _stage(tools, context, "relationships", subject_alias=alias, **CORE)
    assert store.load_formal_task_state(context.run_id)["local_person_subjects"][alias] == candidate_id
    with pytest.raises(ValueError, match="relationship_target_invalid"):
        _stage(tools, context, "relationships", subject_alias="P000002",
               person_relationship_patches=[{"operation": "upsert", "target_candidate_id": candidate_id, "relation_labels": ["relative"]}])
    tools["xingshi_formal_finish"].execute({}, context)


def test_multiple_existing_people_and_new_relative_finish_as_one_proposal(tmp_path):
    store, context, tools = _relationship_fixture(tmp_path)
    relative = _stage(tools, context, "relationships", new_local_person=True, **CORE)
    _stage(tools, context, "relationships", subject_alias="P000001", temporary_notes="First saved person's change.",
           person_relationship_patches=[{"operation": "upsert", "target_subject_alias": relative["subject_alias"], "relation_labels": ["relative"]}])
    _stage(tools, context, "relationships", subject_alias="P000002", temporary_notes="Second saved person's change.",
           person_relationship_patches=[{"operation": "upsert", "target_subject_alias": "P000001", "relation_labels": ["relative"]}])
    organization_id = _organization(tools, context)
    for alias in ("P000001", "P000002", relative["subject_alias"]):
        _stage(tools, context, "organization_memberships", organization_id=organization_id,
               person_subject_alias=alias, operation="upsert", relation_label="member")
    tools["xingshi_formal_finish"].execute({}, context)
    proposal = store.load_formal_task_state(context.run_id)["finish"]["proposal"]
    updates = [row for row in proposal["relationships"] if row.get("expected_revision") is not None]
    creates = [row for row in proposal["relationships"] if row.get("expected_revision") is None]
    assert {row["person_id"] for row in updates} == {PERSON_ID, "PID_00000000000000000000000002"}
    assert {row["expected_revision"] for row in updates} == {7, 8}
    assert len(creates) == 1 and creates[0]["channel_identity_index"] == {}
    assert len(proposal["organization_memberships"]) == 3
    assert updates[0]["person_relationship_patches"][0]["target_candidate_id"] == creates[0]["candidate_id"]
    for duplicate, message in ((updates[0], "existing relationship update"), (creates[0], "relationship candidate")):
        with pytest.raises(ValidationError, match=message):
            XingshiFormalProposalEnvelope.model_validate({
                **proposal, "relationships": [*proposal["relationships"], duplicate],
            })


@pytest.mark.parametrize("with_ordinary_channel", [False, True])
@pytest.mark.parametrize("operation", ["upsert", "remove"])
def test_frozen_native_channel_alias_cannot_be_patched(tmp_path, with_ordinary_channel, operation):
    native_identity = "a" * 64
    native_key = "account_" + sha256(f"yichen_native\0beichen-global\0{native_identity}".encode()).hexdigest()[:32]
    channels = {native_key: native_identity}
    if with_ordinary_channel:
        channels["qq-account"] = "10001"
    store, context, tools = _relationship_fixture(tmp_path, channels=channels)
    table = tools["xingshi_formal_source"].execute({"action": "table", "collection": "relationships"}, context)
    native_alias = next(row["channel_alias"] for row in table["current_rows"][0]["channel_identities"]
                        if row["identity_hint"] == native_identity)
    with pytest.raises(ValueError, match="relationship_native_channel_patch_forbidden"):
        _stage(tools, context, "relationships", subject_alias="P000001", temporary_notes="Must not apply.",
               channel_identity_patches=[{"operation": operation, "channel_alias": native_alias}])
    state = store.load_formal_task_state(context.run_id)
    assert state["staged"]["relationships"] == {} and state["finish"] is None
    index = store.material_resolver(state["binding"])
    assert index.subject("P000001")["current_channel_identity_index"] == channels
