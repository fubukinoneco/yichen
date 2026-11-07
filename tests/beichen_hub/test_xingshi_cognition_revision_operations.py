from __future__ import annotations

import pytest

from core.beichen_hub.errors import HUB_CAPABILITY_ARGUMENTS_INVALID, HubRuntimeError
from core.beichen_hub.xingshi_graph.formal_analysis import _source_ref_alias_maps
from tests.beichen_hub.test_xingshi_formal_long_task import _fixture


class _CognitionPrepareBridge:
    def __init__(self, cognitions: list[dict[str, object]]) -> None:
        self.cognitions = cognitions
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        return {
            "schema_version": 1,
            "formal_run_id": payload["formal_run_id"],
            "formal_step_id": payload["formal_step_id"],
            "source_manifest_sha256": payload["source_manifest_sha256"],
            "source_refs": payload["source_refs"],
            "candidate": {
                key: payload[key]
                for key in (
                    "candidate_statement",
                    "synonym_terms",
                    "near_synonym_terms",
                    "antonym_or_reverse_terms",
                    "tags",
                )
            },
            "channel_counts": {
                "tag": len(self.cognitions),
                "synonym": len(self.cognitions),
                "near_synonym": len(self.cognitions),
                "antonym_or_reverse": len(self.cognitions),
            },
            "cognitions": [
                {
                    "cognition": cognition,
                    "channels": [
                        "tag",
                        "synonym",
                        "near_synonym",
                        "antonym_or_reverse",
                    ],
                    "synonym_score_micros": 900_000,
                    "near_synonym_score_micros": 800_000,
                    "antonym_or_reverse_score_micros": 700_000,
                }
                for cognition in self.cognitions
            ],
        }


def _old_cognition(cognition_id: str, revision: int) -> dict[str, object]:
    return {
        "cognition_id": cognition_id,
        "content": f"Existing cognition {cognition_id}.",
        "notes": "Existing boundary notes.",
        "score": 70,
        "tags": ["method"],
        "revision": revision,
    }


def _prepare_task(tmp_path, old_cognitions: list[dict[str, object]]):
    bridge = _CognitionPrepareBridge(old_cognitions)
    store, context, tools, source_refs = _fixture(
        tmp_path,
        task_kind="daily_cognition_and_temporary_knowledge",
        bridge=bridge,
    )
    _, alias_to_ref = _source_ref_alias_maps(source_refs)
    source_alias = sorted(alias_to_ref)[0]
    prepared = tools["xingshi_formal_cognition"].execute(
        {
            "action": "upsert",
            "candidate_statement": "A candidate insight for revision.",
            "synonym_terms": ["same"],
            "near_synonym_terms": ["near"],
            "antonym_or_reverse_terms": ["reverse"],
            "tags": ["method"],
            "source_refs": [source_alias],
        },
        context,
    )
    assert prepared["candidate_alias"] == "C000001"
    assert bridge.calls[0][0:2] == (
        "beichen-run-1",
        "xingshi.formal.task_bound.cognition.prepare",
    )
    return store, context, tools, source_alias, source_refs


def _output(
    content: str,
    source_alias: str,
    *,
    cognition_id: str | None = None,
    score: int | None = None,
    tags: list[str] | None = None,
) -> dict[str, object]:
    value: dict[str, object] = {
        "content": content,
        "source_refs": [source_alias],
    }
    if cognition_id is not None:
        value["cognition_id"] = cognition_id
    if score is not None:
        value["score"] = score
    if tags is not None:
        value["tags"] = tags
    return value


@pytest.mark.parametrize(
    (
        "operation",
        "old_cognitions",
        "output_targets",
        "output_values",
    ),
    [
        (
            "replace",
            [_old_cognition("cognition-old-a", 3)],
            ["cognition-old-a"],
            [{"content": "Replacement cognition."}],
        ),
        (
            "merge",
            [
                _old_cognition("cognition-old-a", 3),
                _old_cognition("cognition-old-b", 7),
            ],
            ["cognition-old-a"],
            [{"content": "Merged cognition."}],
        ),
        (
            "split",
            [_old_cognition("cognition-old-a", 3)],
            ["cognition-old-a", None],
            [
                {"content": "First split cognition."},
                {"content": "Second split cognition."},
            ],
        ),
        (
            "retag",
            [_old_cognition("cognition-old-a", 3)],
            ["cognition-old-a"],
            [{"content": "Retagged cognition.", "tags": ["revised-method"]}],
        ),
        (
            "reweight",
            [_old_cognition("cognition-old-a", 3)],
            ["cognition-old-a"],
            [{"content": "Reweighted cognition.", "score": 85}],
        ),
        (
            "retire",
            [_old_cognition("cognition-old-a", 3)],
            [],
            [],
        ),
    ],
)
def test_cognition_revision_operations_normalize_and_finish_transactionally(
    tmp_path,
    operation: str,
    old_cognitions: list[dict[str, object]],
    output_targets: list[str | None],
    output_values: list[dict[str, object]],
) -> None:
    store, context, tools, source_alias, source_refs = _prepare_task(
        tmp_path, old_cognitions
    )
    outputs = [
        _output(
            str(values["content"]),
            source_alias,
            cognition_id=target,
            score=values.get("score"),
            tags=values.get("tags"),
        )
        for target, values in zip(output_targets, output_values, strict=True)
    ]
    old_refs = [
        {"cognition_id": str(cognition["cognition_id"])}
        for cognition in old_cognitions
    ]
    staged = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "cognitions",
            "operation": operation,
            "old_refs": old_refs,
            "outputs": outputs,
            "judgment": f"{operation} recalled cognition rows.",
        },
        context,
    )
    assert staged["counts"]["cognitions"] == 1
    tools["xingshi_formal_review"].execute({}, context)
    finished = tools["xingshi_formal_finish"].execute({}, context)
    assert finished["decision"] == "completed"

    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    proposal = state["finish"]["proposal"]
    cognitions = proposal["cognitions"]
    revisions = proposal["cognition_revisions"]
    assert len(cognitions) == len(outputs)
    assert len(revisions) == max(1, len(outputs))
    assert {revision["operations"][0]["kind"] for revision in revisions} == {
        operation
    }
    assert all(
        revision["all_old_refs"]
        == [
            {
                "cognition_id": cognition["cognition_id"],
                "revision": cognition["revision"],
            }
            for cognition in old_cognitions
        ]
        for revision in revisions
    )

    if operation == "retire":
        assert cognitions == []
        assert "new_cognition" not in revisions[0]
        return

    assert all(row["source_refs"] == [source_refs[0]] for row in cognitions)
    expected_revisions = {
        str(cognition["cognition_id"]): int(cognition["revision"])
        for cognition in old_cognitions
    }
    assert [row.get("expected_revision") for row in cognitions] == [
        expected_revisions.get(target) if target is not None else None
        for target in output_targets
    ]
    assert [row["payload"]["content"] for row in cognitions] == [
        values["content"] for values in output_values
    ]
    if operation == "split":
        assert cognitions[0]["payload"]["cognition_id"] == "cognition-old-a"
        assert cognitions[1]["payload"]["cognition_id"] != "cognition-old-a"
    if operation == "retag":
        assert cognitions[0]["payload"]["tags"] == ["revised-method"]
    if operation == "reweight":
        assert cognitions[0]["payload"]["score"] == 85


def test_replace_rejects_a_new_cognition_id_for_a_recalled_row(tmp_path) -> None:
    _, context, tools, source_alias, _ = _prepare_task(
        tmp_path,
        [_old_cognition("cognition-old-a", 3)],
    )

    with pytest.raises(
        ValueError,
        match="xingshi\\.formal\\.cognition_revision_mismatch",
    ):
        tools["xingshi_formal_stage"].execute(
            {
                "action": "upsert",
                "collection": "cognitions",
                "operation": "replace",
                "old_refs": [{"cognition_id": "cognition-old-a"}],
                "outputs": [
                    _output(
                        "Incorrectly creates a replacement row.",
                        source_alias,
                    )
                ],
                "judgment": "This must retain the recalled identity.",
            },
            context,
        )


def test_create_requires_one_output_and_multiple_creates_stage_independently(
    tmp_path,
) -> None:
    store, context, tools, source_alias, _ = _prepare_task(tmp_path, [])
    before = store.load_formal_task_state("beichen-run-1")
    assert before is not None
    staged_before = before["staged"]["cognitions"]

    with pytest.raises(HubRuntimeError) as captured:
        tools["xingshi_formal_stage"].execute(
            {
                "action": "upsert",
                "collection": "cognitions",
                "operation": "create",
                "old_refs": [],
                "outputs": [
                    _output("First cognition.", source_alias),
                    _output("Second cognition.", source_alias),
                ],
                "judgment": "Create two distinct cognitions.",
            },
            context,
        )

    error = captured.value
    assert error.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert "create" in error.message
    assert "0 old_refs and 2 outputs" in error.message
    assert "exactly 1 output" in error.message
    assert error.details == {
        "reason": "cognition_operation_shape_invalid",
        "operation": "create",
        "old_ref_count": 0,
        "output_count": 2,
    }
    after_rejection = store.load_formal_task_state("beichen-run-1")
    assert after_rejection is not None
    assert after_rejection["staged"]["cognitions"] == staged_before

    for content in ("First cognition.", "Second cognition."):
        result = tools["xingshi_formal_stage"].execute(
            {
                "action": "upsert",
                "collection": "cognitions",
                "operation": "create",
                "old_refs": [],
                "outputs": [_output(content, source_alias)],
                "judgment": "Create one cognition.",
            },
            context,
        )
        assert result["staged"] is True

    after_creates = store.load_formal_task_state("beichen-run-1")
    assert after_creates is not None
    assert len(after_creates["staged"]["cognitions"]) == 2
