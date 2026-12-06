from __future__ import annotations

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub.capabilities.packages import (
    capability_operation_guide,
    package_operation_guide,
)
from core.beichen_hub.capabilities.yichen_gateway import (
    _xingshi_business_mutation_payload_schema,
)
from core.beichen_hub.identity_channels import MACHINE_IDENTITY_ATTRIBUTE_KEYS
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalArtifactStore,
    XingshiRelationshipProposal,
    XingshiFormalTaskKind,
    _formal_long_task_rules,
    _source_ref_alias_maps,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)

from .test_xingshi_formal_long_task import _fixture, _install_relationship_view


OBJECTIVE = {
    "\u59d3\u540d": "Test person",
    "\u804c\u4e1a": "Software tester",
    "nickname": "General personal alias",
    "\u5b57\u53f7": "Confirmed style name",
}


def _proposal(attributes, **updates):
    return {
        "candidate_id": "candidate-1",
        "channel_identity_index": {"account_fixture": "member-fixture"},
        "objective_identity_attributes": attributes,
        "objective_relationships": [],
        "subjective_relationships": [],
        "subjective_affinity": 0,
        "knowledge_and_experiences": [],
        "long_term_summary": "A confirmed test contact.",
        "occurred_week": "2026-W35",
        "source_refs": ["source-1"],
        **updates,
    }


@pytest.mark.parametrize(
    "label",
    [
        "real_name",
        "\u59d3\u540d",
        "nickname",
        "\u5916\u53f7",
        "\u5b57\u53f7",
        "field\u200dname",
        "field\ue000name",
        "a" * 160,
        "\u540d" * 53 + "a",
        "\U0001f600" * 40,
    ],
)
def test_objective_labels_are_bounded_unicode_text_without_renaming(label):
    attributes = {label: "Confirmed fact"}
    parsed = XingshiRelationshipProposal.model_validate(_proposal(attributes))
    assert parsed.objective_identity_attributes == attributes
    assert parsed.channel_identity_index == {"account_fixture": "member-fixture"}
    assert (
        XingshiRelationshipProposal.model_validate_json(
            parsed.model_dump_json()
        ).objective_identity_attributes
        == attributes
    )


@pytest.mark.parametrize(
    "label",
    [
        "",
        " \u3000 ",
        "field\x00name",
        "field\nname",
        "field\x7fname",
        "field\x85name",
        "a" * 161,
        "\u540d" * 54,
        "\U0001f600" * 41,
    ],
)
def test_objective_labels_reject_blank_controls_and_oversized_utf8(label):
    with pytest.raises(ValidationError) as captured:
        XingshiRelationshipProposal.model_validate(_proposal({label: "Confirmed fact"}))
    assert any(
        error["loc"] == ("objective_identity_attributes",)
        for error in captured.value.errors()
    )


def test_objective_labels_keep_existing_map_and_value_limits():
    attributes = {f"label-{index}": "\u540d" * 682 + "aa" for index in range(64)}
    assert (
        XingshiRelationshipProposal.model_validate(
            _proposal(attributes)
        ).objective_identity_attributes
        == attributes
    )
    for invalid in (
        {**attributes, "label-64": "fact"},
        {"name": "\u540d" * 683},
        {"name": ""},
        {"name": " \u3000 "},
    ):
        with pytest.raises(ValidationError):
            XingshiRelationshipProposal.model_validate(_proposal(invalid))


@pytest.mark.parametrize("label", sorted(MACHINE_IDENTITY_ATTRIBUTE_KEYS))
def test_unicode_objective_labels_do_not_admit_reserved_machine_fields(label):
    with pytest.raises(ValidationError):
        XingshiRelationshipProposal.model_validate(_proposal({label: "10001"}))


@pytest.mark.parametrize(
    "field", ["candidate_id", "person_id", "channel_identity_index"]
)
def test_person_and_channel_identifiers_keep_their_existing_ascii_rules(field):
    updates = {field: "\u4eba\u7269"}
    if field == "person_id":
        updates.update(
            candidate_id=None, expected_revision=1, channel_identity_index=None
        )
    elif field == "channel_identity_index":
        updates[field] = {"\u6e20\u9053": "member-fixture"}
    with pytest.raises(ValidationError) as captured:
        XingshiRelationshipProposal.model_validate(_proposal(OBJECTIVE, **updates))
    assert any(error["loc"] == (field,) for error in captured.value.errors())


def test_stage_schema_and_form_expose_objective_label_and_value_boundaries():
    registration = next(
        item
        for item in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if item.definition.llm_name == "xingshi_formal_stage"
    )
    validator = Draft202012Validator(registration.definition.input_schema)
    args = {
        "action": "upsert",
        "collection": "relationships",
        "subject_alias": "P000001",
        "objective_identity_attributes": OBJECTIVE,
        "source_refs": ["source_000001"],
    }
    assert not list(validator.iter_errors(args))
    for attributes in (
        {"": "fact"},
        {"field\x85name": "fact"},
        {"name": 123},
        {"name": "  "},
    ):
        assert list(
            validator.iter_errors({**args, "objective_identity_attributes": attributes})
        )
    for label in MACHINE_IDENTITY_ATTRIBUTE_KEYS:
        assert list(
            validator.iter_errors(
                {**args, "objective_identity_attributes": {label: "identifier"}}
            )
        )


def test_relationship_guidance_distinguishes_personal_aliases_from_channel_metadata():
    rules = _formal_long_task_rules(
        XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION
    )
    assert "\u5916\u53f7\u6216\u5b57\u53f7" in rules
    assert "nicknames\u6216attributes" in rules
    assert "\u4e0d\u7b49\u4e8e\u672c\u673a\u539f\u751f\u4e3b\u4eba" in rules
    assert "endpoint" in rules and "PID" in rules
    people_guide = package_operation_guide("beichen.behavior.memory.people")
    assert (
        "\u4e0d\u51ednickname\u7b49\u5b57\u6bb5\u8bcd\u540d\u5224\u5f52\u5c5e"
        in people_guide
    )
    mutate_guide = capability_operation_guide("beichen.xingshi.mutate_business")
    assert "\u4e0d\u8981\u6c42real_name\u6216\u56fa\u5b9a\u6807\u7b7e" in mutate_guide
    schema = _xingshi_business_mutation_payload_schema("relationship_records", "update")
    validator = Draft202012Validator(schema)
    payload = {
        "objective_identity_attributes": OBJECTIVE,
        "channel_identities": [
            {
                "action": "upsert",
                "ingress_domain": "external_channel",
                "stable_endpoint": "qq:robot",
                "channel_account_id": "verified-member",
                "nicknames": ["Platform-only nickname"],
                "attributes": {"\u7fa4\u540d\u7247": ["Custom platform reference"]},
            }
        ],
    }
    assert not list(validator.iter_errors(payload))
    assert list(
        validator.iter_errors(
            {"objective_identity_attributes": {"person_id": "PID_OWNER"}}
        )
    )


def test_unicode_objective_labels_stage_finish_and_reload_without_changing_identity(
    tmp_path,
):
    store, context, tools, source_refs = _fixture(
        tmp_path, task_kind="daily_relationship_and_organization"
    )
    _install_relationship_view(
        store,
        context,
        visible_subjects=[
            {
                "subject_alias": "P000001",
                "names": ["Test person"],
                "existing_person": False,
                "can_stage_relationship": True,
                "current_values": {},
            }
        ],
        subject_bindings={
            "P000001": {
                "candidate_id": "candidate-1",
                "person_id": None,
                "expected_revision": None,
                "channel_identity_index": {"account_fixture": "member-fixture"},
                "current_channel_identity_index": {},
                "channel_identity_aliases": {},
                "channel_identities": {
                    "unclassified": {
                        "account_ids": [
                            {
                                "account_key": "account_fixture",
                                "account_id": "member-fixture",
                            }
                        ],
                        "nicknames": ["Platform-only nickname"],
                        "attributes": {
                            "\u7fa4\u540d\u7247": ["Custom platform reference"]
                        },
                    }
                },
            }
        },
    )
    aliases, _ = _source_ref_alias_maps(source_refs)
    source_alias = aliases[source_refs[0]]
    table = tools["xingshi_formal_source"].execute(
        {"action": "table", "collection": "relationships"}, context
    )
    assert "160 UTF-8 bytes" in table["field_help"]["objective_identity_attributes"]
    assert (
        "Unicode control characters (Cc)"
        in table["field_help"]["objective_identity_attributes"]
    )
    label_schema = table["form"]["properties"]["objective_identity_attributes"]
    assert label_schema["maxProperties"] == 64
    assert label_schema["propertyNames"]["maxLength"] == 160
    tools["xingshi_formal_source"].execute(
        {"action": "read", "source_alias": source_alias}, context
    )
    args = {
        "action": "upsert",
        "collection": "relationships",
        "subject_alias": "P000001",
        "objective_identity_attributes": OBJECTIVE,
        "objective_relationships": [],
        "subjective_relationships": [],
        "subjective_affinity": 0,
        "knowledge_and_experiences": [],
        "long_term_summary": "A confirmed test contact.",
        "source_refs": [source_alias],
    }
    staged = tools["xingshi_formal_stage"].execute(args, context)
    assert staged["counts"]["relationships"] == 1
    assert (
        tools["xingshi_formal_finish"].execute({}, context)["decision"] == "completed"
    )
    state = XingshiFormalArtifactStore(store.directory).load_formal_task_state(
        context.run_id
    )
    assert state is not None
    proposal = state["finish"]["proposal"]["relationships"][0]
    assert proposal["objective_identity_attributes"] == OBJECTIVE
    assert proposal["candidate_id"] == "candidate-1"
    assert proposal["channel_identity_index"] == {"account_fixture": "member-fixture"}
    group = proposal["channel_identities"]["unclassified"]
    assert group["nicknames"] == ["Platform-only nickname"]
    assert group["attributes"] == {"\u7fa4\u540d\u7247": ["Custom platform reference"]}
    assert (
        "Platform-only nickname"
        not in proposal["objective_identity_attributes"].values()
    )
    assert proposal["source_refs"] == [source_refs[0]]
