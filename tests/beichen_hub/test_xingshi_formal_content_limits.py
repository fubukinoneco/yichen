from __future__ import annotations

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiCognitionPayload,
    XingshiJournalProposal,
    XingshiTemporaryKnowledgeProposal,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import _stage_item_schema


@pytest.mark.parametrize("character", ["a", "\u4e2d", "\U0001f600"])
@pytest.mark.parametrize("length", [65_536, 65_537])
@pytest.mark.parametrize("kind", ["cognition", "temporary_knowledge", "weekly", "monthly", "yearly"])
def test_formal_content_character_limits(kind: str, character: str, length: int) -> None:
    content = character * length
    forms = _stage_item_schema()["oneOf"]
    if kind == "cognition":
        model = XingshiCognitionPayload
        payload = {"cognition_id": "cognition-1", "content": content}
        schema = forms[1]["properties"]["outputs"]["items"]["properties"]["content"]
    elif kind == "temporary_knowledge":
        model = XingshiTemporaryKnowledgeProposal
        payload = {
            "knowledge_id": "knowledge-1", "content": content,
            "source_refs": ["source-1"],
        }
        schema = forms[2]["properties"]["content"]
    else:
        model = XingshiJournalProposal
        start, end = {
            "weekly": ("2026-09-21", "2026-09-28"),
            "monthly": ("2026-09-01", "2026-10-01"),
            "yearly": ("2026-01-01", "2027-01-01"),
        }[kind]
        payload = {
            "kind": kind, "journal_id": "journal-1", "title": "Journal",
            "content": content, "period_start": start, "period_end": end,
            "source_refs": [],
        }
        schema = forms[6]["properties"]["content"]

    assert schema["maxLength"] == 65_536
    assert model.model_json_schema()["properties"]["content"]["maxLength"] == 65_536
    if length == 65_536:
        assert model.model_validate(payload).content == content
        assert Draft202012Validator(schema).is_valid(content)
    else:
        with pytest.raises(ValidationError):
            model.model_validate(payload)
        assert not Draft202012Validator(schema).is_valid(content)


def test_formal_optional_notes_keep_existing_byte_budget() -> None:
    notes = "a" * 262_144
    assert XingshiCognitionPayload(
        cognition_id="cognition-1", content="Content", notes=notes,
    ).notes == notes
    with pytest.raises(ValidationError):
        XingshiCognitionPayload(
            cognition_id="cognition-1", content="Content", notes=notes + "a",
        )
