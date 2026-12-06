from __future__ import annotations

import json

import pytest
from pydantic import ValidationError

from core.beichen_hub.agent.messages import TOOL_RESULT_INLINE_MAX_BYTES
from core.beichen_hub.xingshi_graph.formal_analysis import (
    MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES,
    XingshiFormalProposalEnvelope,
    XingshiFormalStepKind,
    XingshiFormalSubmitPayload,
    XingshiFormalTaskKind,
    XingshiTargetJournalBinding,
    XingshiRelationshipProposal,
    _formal_long_task_rules,
    _model_visible_formal_reading_view,
    _model_visible_formal_value,
    _source_ref_alias_maps,
    build_formal_inbound_event,
    formal_continuation_binding_sha256,
    formal_input_sha256,
)


def _keys(value):
    if isinstance(value, dict):
        for key, nested in value.items():
            yield key
            yield from _keys(nested)
    elif isinstance(value, list):
        for nested in value:
            yield from _keys(nested)


def _submit_payload_for_retry_hashes() -> XingshiFormalSubmitPayload:
    return XingshiFormalSubmitPayload.model_construct(
        run_id="formal-run-1",
        job_id="formal-job-1",
        step_id="03-daily-event",
        attempt=1,
        continuation_source_beichen_run_id=None,
        workspace_id="workspace-1",
        actor_id="actor-1",
        task_kind=XingshiFormalTaskKind.DAILY_EVENT,
        period_key="2026-09-04",
        timezone_name="UTC",
        window_start_unix_ms=1,
        window_end_exclusive_unix_ms=2,
        generation=1,
        supersedes_run_id=None,
        supersession_kind=None,
        source_fingerprint_sha256="a" * 64,
        target_journal_binding=XingshiTargetJournalBinding.model_construct(
            journal_id="daily-event:2026-09-04",
            expected_revision=None,
            snapshot_sha256="b" * 64,
            snapshot=None,
            absence_proof_sha256="c" * 64,
        ),
        step_kind=XingshiFormalStepKind.DAILY_EVENT,
        graph_hash="d" * 64,
        binding_version=1,
        prompt_bundle_hash="e" * 64,
        output_contract_version="xingshi.proposal.v1",
        source_manifest_sha256="f" * 64,
        p0_policy_id="xingshi.p0.restricted_reading.v1",
        p0_receipt_sha256="1" * 64,
        source_manifest_ref="manifest-1",
        source_batch_refs=["batch-1"],
        business_source_bundle=None,
        formal_table_rows=None,
        relationship_subjects=None,
        reflection_task_context=None,
        reflection_evidence_bundle=None,
        channel_id="channel-1",
        model_id="model-1",
        route_generation=1,
    )


def test_retry_source_is_host_only_and_attempt_neutral_binding_is_stable() -> None:
    reading_view = {"view_sha256": "2" * 64}
    first = _submit_payload_for_retry_hashes()
    retried_same_attempt = first.model_copy(
        update={"continuation_source_beichen_run_id": "run_" + "3" * 32}
    )
    later_attempt = retried_same_attempt.model_copy(update={"attempt": 2})

    assert formal_input_sha256(first, reading_view) == formal_input_sha256(
        retried_same_attempt,
        reading_view,
    )
    assert formal_continuation_binding_sha256(
        first,
        reading_view,
    ) == formal_continuation_binding_sha256(later_attempt, reading_view)
    assert formal_input_sha256(first, reading_view) != formal_input_sha256(
        later_attempt,
        reading_view,
    )

    event = build_formal_inbound_event(
        later_attempt,
        prompt="formal task",
        input_sha256=formal_input_sha256(later_attempt, reading_view),
        reading_view_sha256=reading_view["view_sha256"],
        continuation_source_beichen_run_id="run_" + "3" * 32,
    )
    assert event.source.metadata[
        "formal_continuation_source_beichen_run_id"
    ] == "run_" + "3" * 32


def test_model_projection_removes_every_hash_and_technical_binding() -> None:
    projected = _model_visible_formal_value(
        {
            "content": "semantic source",
            "nested": {
                "source_manifest_sha256": "a" * 64,
                "candidate_digest_sha256": "b" * 64,
                "arbitrary_hash": "c" * 64,
                "run_id": "run-1",
                "revision": 4,
                "cognition_id": "cognition-1",
            },
        }
    )
    assert projected["content"] == "semantic source"
    assert projected["nested"] == {"cognition_id": "cognition-1"}
    assert not any("hash" in key.casefold() or "sha256" in key.casefold() for key in _keys(projected))


def test_source_aliases_are_stable_and_model_sized() -> None:
    refs = [
        "20260826-000000001+0000-0000000001",
        "20260826-000000002+0000-0000000002",
    ]
    ref_to_alias, alias_to_ref = _source_ref_alias_maps(refs)
    assert ref_to_alias == {refs[0]: "source_000001", refs[1]: "source_000002"}
    assert alias_to_ref == {"source_000001": refs[0], "source_000002": refs[1]}


def test_model_projection_bounds_source_selection_summary_without_raw_ids() -> None:
    source_ids = [f"selection-only-{index:03d}" for index in range(250)]
    projected = _model_visible_formal_reading_view(
        {
            "source_selection": {
                "start_at": "2026-09-01T00:00:00+08:00",
                "end_before": "2026-09-02T00:00:00+08:00",
                "source_ids": source_ids,
            },
            "selected_evidence_batches": [],
            "allowed_source_refs": [],
        }
    )

    assert projected["source_selection"] == {
        "requested_source_count": 250,
        "selection_applied": False,
        "start_at": "2026-09-01T00:00:00+08:00",
        "end_before": "2026-09-02T00:00:00+08:00",
    }
    serialized = json.dumps(projected, ensure_ascii=False)
    assert "source_ids" not in serialized
    assert all(source_id not in serialized for source_id in source_ids)


def test_model_visible_source_pages_fit_inline_delivery_without_losing_records() -> None:
    assert MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES + 1024 < TOOL_RESULT_INLINE_MAX_BYTES
    refs = [
        f"20260904-000000000+0000-{index:010d}" for index in range(60)
    ]
    long_text = "long source " + ("x" * 50_000)
    records = [
        {
            "fragment_index": 1,
            "fragment_count": 1,
            "text": long_text if index == 30 else f"source {index} " + ("x" * 900),
            "allowed_source_refs": [source_ref],
            "memory_ref": source_ref,
        }
        for index, source_ref in enumerate(refs)
    ]
    projected = _model_visible_formal_reading_view(
        {
            "source_kind": "formal_memory_bundle",
            "selected_evidence_batches": [
                {
                    "version": "xingshi.evidence_batch.v1",
                    "tier": "p0",
                    "ordinal": 1,
                    "records": records,
                }
            ],
            "allowed_source_refs": refs,
        }
    )

    pages = projected["selected_evidence_batches"]
    assert len(pages) > 3
    assert all(
        len(
            json.dumps(
                page,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            ).encode("utf-8")
        )
        <= MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES
        for page in pages
    )
    flattened = [record for page in pages for record in page["records"]]
    aliases = {record["memory_ref"] for record in flattened}
    assert aliases == {f"source_{index:06d}" for index in range(1, 61)}
    long_alias = "source_000031"
    assert "".join(
        record["text"] for record in flattened if record["memory_ref"] == long_alias
    ) == long_text


@pytest.mark.parametrize(
    "task_kind",
    [
        XingshiFormalTaskKind.DAILY_EVENT,
        XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
        XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
        XingshiFormalTaskKind.WEEKLY_JOURNAL,
        XingshiFormalTaskKind.MONTHLY_JOURNAL,
        XingshiFormalTaskKind.YEARLY_JOURNAL,
    ],
)
def test_each_model_lane_has_one_complete_non_framework_work_brief(task_kind) -> None:
    rules = _formal_long_task_rules(task_kind)
    assert rules
    assert "query_plan" not in rules
    assert "candidate_digest" not in rules
    assert "sha256" not in rules.casefold()
    assert "哈希" not in rules


def test_optional_proposal_fields_are_not_materialized() -> None:
    value = {
        "schema_version": 1,
        "proposal_mode": "task_bound_direct",
        "run_id": "run-1",
        "step_id": "step-1",
        "source_manifest_sha256": "a" * 64,
        "events": [{"summary": "event", "source_refs": ["source-1"]}],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [],
        "temporary_knowledge": [],
        "organizations": [],
        "organization_memberships": [],
        "journals": [],
        "self_reflection": None,
    }
    envelope = XingshiFormalProposalEnvelope.model_validate(value)
    wire = envelope.model_dump(mode="json", exclude_none=True)
    assert set(wire["events"][0]) == {"summary", "source_refs"}
    assert "cognition_fast_map" not in wire


def test_relationship_patch_is_sparse_and_full_edges_only_clear() -> None:
    sparse = {
        "person_id": "PID_00000000000000000000000001",
        "expected_revision": 1,
        "occurred_week": "2026-W35",
        "source_refs": ["source-1"],
        "person_relationship_patches": [
            {
                "operation": "remove",
                "target_person_id": "PID_00000000000000000000000002",
            }
        ],
    }
    proposal = XingshiRelationshipProposal.model_validate(sparse)
    wire = proposal.model_dump(mode="json", exclude_none=True)
    assert "objective_relationships" not in wire
    assert "person_relationships" not in wire
    assert wire["person_relationship_patches"][0]["operation"] == "remove"

    invalid = dict(sparse)
    invalid["person_relationships"] = []
    with pytest.raises(ValidationError):
        XingshiRelationshipProposal.model_validate(invalid)

    invalid_full = dict(sparse)
    invalid_full.pop("person_relationship_patches")
    invalid_full["person_relationships"] = [
        {
            "target_person_id": "PID_00000000000000000000000002",
            "relation_labels": ["colleague"],
            "source_refs": ["source-1"],
        }
    ]
    with pytest.raises(ValidationError):
        XingshiRelationshipProposal.model_validate(invalid_full)


def test_proposal_rejects_removed_fast_map_and_model_hash_fields() -> None:
    base = {
        "schema_version": 1,
        "proposal_mode": "task_bound_direct",
        "run_id": "run-1",
        "step_id": "step-1",
        "source_manifest_sha256": "a" * 64,
        "events": [],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [],
        "temporary_knowledge": [],
        "organizations": [],
        "organization_memberships": [],
        "journals": [],
        "self_reflection": None,
    }
    for removed in (
        {"cognition_fast_map": []},
        {"candidate_digest_sha256": "b" * 64},
    ):
        with pytest.raises(ValidationError):
            XingshiFormalProposalEnvelope.model_validate({**base, **removed})
