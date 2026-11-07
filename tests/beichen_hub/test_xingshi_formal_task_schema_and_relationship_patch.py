from __future__ import annotations

from typing import Any

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiOrganizationMembershipProposal,
    XingshiRelationshipProposal,
    _freeze_formal_table_rows,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)


def _schema(llm_name: str) -> dict[str, Any]:
    return next(
        registration.definition.input_schema
        for registration in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if registration.definition.llm_name == llm_name
    )


def test_table_view_is_explicitly_paginated() -> None:
    validator = Draft202012Validator(_schema("xingshi_formal_source"))
    assert not list(validator.iter_errors(
        {"action": "table", "collection": "events", "offset": 50, "limit": 50}
    ))
    assert list(validator.iter_errors(
        {"action": "table", "collection": "events", "limit": 51}
    ))


def test_relationship_create_requires_full_core_and_update_is_sparse() -> None:
    create = {
        "candidate_id": "candidate-1",
        "channel_identity_index": {"qq": "10001"},
        "objective_identity_attributes": {"name": "Alice"},
        "objective_relationships": [],
        "subjective_relationships": [],
        "subjective_affinity": 0,
        "knowledge_and_experiences": [],
        "long_term_summary": "Known through a confirmed channel.",
        "occurred_week": "2026-W35",
        "source_refs": ["source-1"],
    }
    assert XingshiRelationshipProposal.model_validate(create)
    update = {
        "person_id": "PID_00000000000000000000000001",
        "temporary_notes": "A short-lived supported note.",
        "occurred_week": "2026-W35",
        "source_refs": ["source-1"],
        "expected_revision": 2,
    }
    parsed = XingshiRelationshipProposal.model_validate(update)
    assert parsed.channel_identity_index is None
    assert parsed.objective_relationships is None

    patched = XingshiRelationshipProposal.model_validate(
        {
            **update,
            "channel_identity_patches": [
                {
                    "operation": "upsert",
                    "channel_identity": {"key": "qq-alt", "value": "10002"},
                }
            ],
        }
    )
    assert patched.channel_identity_patches is not None


def test_relationship_summary_rejects_blank_text_and_form_uses_channel_aliases() -> None:
    with pytest.raises(ValidationError):
        XingshiRelationshipProposal.model_validate(
            {
                "candidate_id": "candidate-1",
                "channel_identity_index": {"qq": "10001"},
                "objective_identity_attributes": {"name": "Alice"},
                "objective_relationships": [],
                "subjective_relationships": [],
                "subjective_affinity": 0,
                "knowledge_and_experiences": [],
                "long_term_summary": "   ",
                "occurred_week": "2026-W35",
                "source_refs": ["source-1"],
            }
        )
    stage = Draft202012Validator(_schema("xingshi_formal_stage"))
    assert not list(
        stage.iter_errors(
            {
                "action": "upsert",
                "collection": "relationships",
                "subject_alias": "P000001",
                "channel_identity_patches": [
                    {"operation": "upsert", "channel_alias": "C000002"}
                ],
                "source_refs": ["source_000001"],
            }
        )
    )


def test_stage_schema_advertises_only_flat_upserts() -> None:
    stage = Draft202012Validator(_schema("xingshi_formal_stage"))
    flat = {
        "action": "upsert",
        "collection": "events",
        "summary": "A source-backed event",
        "source_refs": ["source_000001"],
        "score": 85,
    }
    nested = {
        "action": "upsert",
        "collection": "events",
        "item": {
            "summary": "A source-backed event",
            "source_refs": ["source_000001"],
        },
    }
    hybrid = {**nested, "summary": "A source-backed event"}

    assert not list(stage.iter_errors(flat))
    assert list(stage.iter_errors(nested))
    assert list(stage.iter_errors(hybrid))


def test_stage_schema_keeps_membership_action_and_operation_distinct() -> None:
    stage = Draft202012Validator(_schema("xingshi_formal_stage"))

    assert not list(
        stage.iter_errors(
            {
                "action": "upsert",
                "collection": "organization_memberships",
                "operation": "upsert",
                "organization_id": "organization-1",
                "person_subject_alias": "P000001",
                "relation_label": "member",
                "source_refs": ["source_000001"],
            }
        )
    )


def test_relationship_form_and_tool_description_require_direct_nested_arrays() -> None:
    provider = XingshiFormalTaskCapabilityProvider(lambda: None)
    stage_registration = next(
        registration
        for registration in provider.load()
        if registration.definition.llm_name == "xingshi_formal_stage"
    )
    description = stage_registration.definition.description
    assert "person_relationship_patches 内的 relation_labels/source_refs" in description
    assert "不用 {item:[...]} 包装" in description

    stage = Draft202012Validator(stage_registration.definition.input_schema)
    valid = {
        "action": "upsert",
        "collection": "relationships",
        "subject_alias": "P000001",
        "person_relationship_patches": [
            {
                "operation": "upsert",
                "target_subject_alias": "P000002",
                "relation_labels": ["collaborator"],
                "source_refs": ["source_000001"],
            }
        ],
        "source_refs": ["source_000001"],
    }
    wrapped = {
        **valid,
        "person_relationship_patches": [
            {
                **valid["person_relationship_patches"][0],
                "relation_labels": {"item": ["collaborator"]},
                "source_refs": {"item": ["source_000001"]},
            }
        ],
    }
    assert not list(stage.iter_errors(valid))
    assert list(stage.iter_errors(wrapped))


def test_membership_upsert_and_remove_are_distinct_current_forms() -> None:
    base = {
        "organization_id": "organization-1",
        "person_channel_identity": {"key": "qq", "value": "10001"},
        "source_refs": ["source-1"],
    }
    upsert = XingshiOrganizationMembershipProposal.model_validate(
        {**base, "operation": "upsert", "relation_label": "member"}
    )
    remove = XingshiOrganizationMembershipProposal.model_validate(
        {**base, "operation": "remove"}
    )
    assert upsert.relation_label == "member"
    assert remove.relation_label is None


def _membership_row(person_id: str) -> dict[str, Any]:
    return {
        "record_id": "membership:organization-1:relationship-1",
        "organization_id": "organization-1",
        "organization_title": "Research Group",
        "person_record_id": "relationship-1",
        "person_id": person_id,
        "objective_identity_attributes": {"name": "Alice"},
        "relation_label": "member",
        "notes": "confirmed membership",
        "other_organizations": [
            {
                "organization_id": "organization-2",
                "title": "Standards Group",
                "relation_label": "advisor",
            }
        ],
        "updated_at_unix_ms": 1_725_000_000_000,
    }


def _membership_subjects(
    *aliases: str,
    person_id: str = "PID_00000000000000000000000001",
) -> tuple[dict[str, dict[str, str]], list[dict[str, Any]]]:
    return (
        {alias: {"person_id": person_id} for alias in aliases},
        [
            {"subject_alias": alias, "names": [f"Alice {index}"]}
            for index, alias in enumerate(aliases, start=1)
        ],
    )


def test_current_membership_rows_use_subject_aliases_without_person_ids() -> None:
    bindings, relationships = _membership_subjects("P000001")
    visible, private = _freeze_formal_table_rows(
        {"organization_memberships": [_membership_row(bindings["P000001"]["person_id"])]},
        relationship_subject_bindings=bindings,
        relationship_rows=relationships,
    )
    assert "organization_memberships" not in private
    assert visible["organization_memberships"] == [
        {
            "organization_id": "organization-1",
            "organization_title": "Research Group",
            "person_subject_alias": "P000001",
            "person_names": ["Alice 1"],
            "relation_label": "member",
            "notes": "confirmed membership",
            "other_organizations": [
                {
                    "organization_id": "organization-2",
                    "title": "Standards Group",
                    "relation_label": "advisor",
                }
            ],
        }
    ]
    assert "person_id" not in repr(visible)
    assert "person_record_id" not in repr(visible)


@pytest.mark.parametrize("aliases", [("P000001",), ("P000001", "P000002")])
def test_membership_rows_reject_unknown_or_ambiguous_person_binding(aliases) -> None:
    bindings, relationships = _membership_subjects(*aliases)
    person_id = (
        "PID_00000000000000000000000002"
        if len(aliases) == 1
        else bindings[aliases[0]]["person_id"]
    )
    with pytest.raises(ValueError, match="membership_subject_binding_invalid"):
        _freeze_formal_table_rows(
            {"organization_memberships": [_membership_row(person_id)]},
            relationship_subject_bindings=bindings,
            relationship_rows=relationships,
        )


def test_empty_membership_table_is_a_complete_empty_view() -> None:
    visible, private = _freeze_formal_table_rows(
        {"organization_memberships": []},
        relationship_subject_bindings={},
        relationship_rows=[],
    )
    assert visible["organization_memberships"] == []
    assert "organization_memberships" not in private


def test_formal_model_schemas_never_request_revisions_or_hashes() -> None:
    schemas = [
        registration.definition.input_schema
        for registration in XingshiFormalTaskCapabilityProvider(lambda: None).load()
    ]
    text = repr(schemas).lower()
    assert "expected_revision" not in text
    assert "sha256" not in text
