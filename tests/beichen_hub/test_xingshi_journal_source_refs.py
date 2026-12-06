from __future__ import annotations

from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub.xingshi_graph.formal_analysis import (
    MAX_FORMAL_JOURNAL_SOURCE_REFS,
    XingshiFormalArtifactStore,
    XingshiFormalProposalEnvelope,
    XingshiFormalTaskKind,
    XingshiTargetJournalBinding,
    XingshiTargetJournalSnapshot,
    _expected_journal_binding,
    _sha256_json,
    _source_ref_alias_maps,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import (
    XingshiFormalTaskCapabilityProvider,
)


def _weekly_journal_envelope(source_refs: list[str]) -> XingshiFormalProposalEnvelope:
    kind, journal_id, period_start, period_end = _expected_journal_binding(
        XingshiFormalTaskKind.WEEKLY_JOURNAL,
        "2026-W35",
    )
    return XingshiFormalProposalEnvelope.model_validate(
        {
            "schema_version": 1,
            "proposal_mode": "task_bound_direct",
            "run_id": "formal-run-1",
            "step_id": "formal-step-1",
            "source_manifest_sha256": "a" * 64,
            "events": [],
            "cognitions": [],
            "cognition_revisions": [],
            "relationships": [],
            "temporary_knowledge": [],
            "organizations": [],
            "organization_memberships": [],
            "journals": [
                {
                    "kind": kind,
                    "journal_id": journal_id,
                    "title": "Weekly journal",
                    "content": "A source-backed weekly summary.",
                    "period_start": period_start,
                    "period_end": period_end,
                    "source_refs": source_refs,
                }
            ],
            "self_reflection": None,
        }
    )


def test_journal_stage_allows_omitted_source_refs_and_documents_whole_record_aliases() -> None:
    stage = next(
        item.definition
        for item in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if item.definition.llm_name == "xingshi_formal_stage"
    )
    validator = Draft202012Validator(stage.input_schema)
    form = {
        "action": "upsert",
        "collection": "journals",
        "title": "Yearly journal",
        "content": "A concise source-backed summary.",
    }

    assert not list(validator.iter_errors(form))
    assert not list(validator.iter_errors({**form, "source_refs": []}))
    assert "source_refs 可省略" in stage.description
    assert "整体来源短别名" in stage.description
    assert "不展开下级日记历史来源" in stage.description
    assert "日记旧引用不自动累加" in stage.description


def test_journal_form_keeps_128_aliases_while_host_proposal_accepts_explicit_132_refs() -> None:
    raw_refs = [
        f"formal-memory-record-with-a-long-stable-identifier-{index:04d}"
        for index in range(1, 133)
    ]
    ref_to_alias, alias_to_ref = _source_ref_alias_maps(raw_refs)
    visible_aliases = [ref_to_alias[ref] for ref in raw_refs[:52]]

    stage_schema = next(
        registration.definition.input_schema
        for registration in XingshiFormalTaskCapabilityProvider(lambda: None).load()
        if registration.definition.llm_name == "xingshi_formal_stage"
    )
    validator = Draft202012Validator(stage_schema)
    form_aliases = [f"source_{index:06d}" for index in range(1, 130)]
    form = {
        "action": "upsert",
        "collection": "journals",
        "title": "Weekly journal",
        "content": "A source-backed weekly summary.",
        "source_refs": form_aliases[:128],
    }
    assert not list(validator.iter_errors(form))
    assert list(validator.iter_errors({**form, "source_refs": form_aliases}))

    expanded = XingshiFormalTaskCapabilityProvider._expand_aliases(
        {"source_refs": visible_aliases},
        alias_to_ref,
    )["source_refs"]
    assert expanded == raw_refs[:52]

    normalized = _weekly_journal_envelope(raw_refs)
    persisted = normalized.model_dump(mode="json", exclude_none=True)
    persisted["self_reflection"] = None
    assert persisted["journals"][0]["source_refs"] == raw_refs
    assert XingshiFormalProposalEnvelope.model_validate(persisted) == normalized


def test_empty_journal_sources_do_not_inherit_target_provenance_through_finish(tmp_path) -> None:
    kind, journal_id, period_start, period_end = _expected_journal_binding(
        XingshiFormalTaskKind.WEEKLY_JOURNAL,
        "2026-W35",
    )
    historical_refs = [
        "formal-memory-record-with-a-long-stable-identifier-0001",
        "formal-memory-record-with-a-long-stable-identifier-0002",
    ]
    snapshot = XingshiTargetJournalSnapshot(
        journal_id=journal_id,
        title="Prior weekly journal",
        content="Prior source-backed weekly summary.",
        period_start=period_start,
        period_end=period_end,
        source_refs=historical_refs,
        origin_run_id="formal-run-prior",
        revision=1,
    )
    target = XingshiTargetJournalBinding(
        journal_id=journal_id,
        expected_revision=1,
        snapshot_sha256=_sha256_json(snapshot.model_dump(mode="json")),
        snapshot=snapshot,
    )
    store = XingshiFormalArtifactStore(tmp_path / "formal")
    reading_view = {
        "version": "xingshi.reading.v1",
        "source_kind": "journal_bundle",
        "selected_evidence_batches": [],
        "allowed_source_refs": [],
        "available_evidence_refs": [],
        "target_journal_binding": target.model_dump(mode="json"),
    }
    reading_view["view_sha256"] = _sha256_json(reading_view)
    store.save_reading_view(reading_view)
    metadata = {
        "tool_policy": "formal_long_task",
        "formal_job_id": "job-1",
        "formal_run_id": "formal-run-1",
        "formal_step_id": "formal-step-1",
        "formal_step_kind": "weekly_journal",
        "formal_task_kind": "weekly_journal",
        "formal_period_key": "2026-W35",
        "formal_attempt": 1,
        "formal_input_sha256": "1" * 64,
        "formal_reading_view_sha256": reading_view["view_sha256"],
        "formal_source_manifest_sha256": "2" * 64,
    }
    context = SimpleNamespace(
        run_id="beichen-run-1",
        root_event=SimpleNamespace(
            source=SimpleNamespace(
                adapter="xingshi_formal",
                metadata=metadata,
            )
        ),
    )
    tools = {
        item.definition.llm_name: item.handler
        for item in XingshiFormalTaskCapabilityProvider(lambda: store).load()
    }

    overview = tools["xingshi_formal_source"].execute(
        {"action": "overview"}, context
    )
    assert overview["page_count"] == 0
    staged = tools["xingshi_formal_stage"].execute(
        {
            "action": "upsert",
            "collection": "journals",
            "title": "Updated weekly journal",
            "content": "A replacement based on the existing target record.",
            "source_refs": [],
        },
        context,
    )
    assert staged["counts"]["journals"] == 1
    reviewed = tools["xingshi_formal_review"].execute({}, context)
    assert reviewed["counts"]["journals"] == 1
    assert reviewed["staged"]["journals"][0]["source_refs"] == []

    finished = tools["xingshi_formal_finish"].execute({}, context)
    assert finished["decision"] == "completed"
    state = store.load_formal_task_state("beichen-run-1")
    assert state is not None
    proposal = state["finish"]["proposal"]
    assert len(proposal["journals"]) == 1
    persisted_refs = proposal["journals"][0]["source_refs"]
    assert persisted_refs == []
    assert len(persisted_refs) == len(set(persisted_refs))
    assert proposal["journals"][0]["kind"] == kind
    assert store.load_reading_view(reading_view["view_sha256"])["target_journal_binding"]["snapshot"]["source_refs"] == historical_refs
    store.close()


def test_host_journal_proposal_rejects_more_than_1024_source_refs() -> None:
    source_refs = [
        f"source_{index:06d}"
        for index in range(1, MAX_FORMAL_JOURNAL_SOURCE_REFS + 2)
    ]
    with pytest.raises(ValidationError, match="at most 1024"):
        _weekly_journal_envelope(source_refs)
