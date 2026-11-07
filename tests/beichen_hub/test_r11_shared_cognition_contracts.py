from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalArtifactStore, XingshiFormalProposalEnvelope, _sha256_json,
    _source_ref_alias_maps, proposal_payload,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import _TASK_COLLECTIONS
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository, ACTIVE_NOTE_FIELD_DEFINITIONS
from tests.fixtures.formal_failure_diagnostics_bridge import fixtures as failure_fixtures
from .test_xingshi_formal_long_task import _fixture, _stop_fixture_notebooks


_CASES = (
    ("daily_event", "2026-09-02", "events", {"summary": "Synthetic event."}),
    ("daily_cognition_and_temporary_knowledge", "2026-09-02", "temporary_knowledge", {"content": "Synthetic general mechanism."}),
    ("daily_relationship_and_organization", "2026-09-02", "organizations", {"organization_kind": "group", "title": "Synthetic group"}),
    ("weekly_journal", "2026-W35", "journals", {"title": "Synthetic week", "content": "Synthetic weekly reflection."}),
    ("monthly_journal", "2026-08", "journals", {"title": "Synthetic month", "content": "Synthetic monthly reflection.",
        "last_month_plan_review": "Synthetic review.", "new_month_plan": "Synthetic plan."}),
    ("yearly_journal", "2025", "journals", {"title": "Synthetic year", "content": "Synthetic yearly reflection."}),
)


@pytest.mark.parametrize(("kind", "period", "collection", "item"), _CASES)
def test_six_chain_shared_stage_finish_proposal_and_independent_read(tmp_path, kind, period, collection, item):
    store, context, tools, refs = _fixture(tmp_path, task_kind=kind, ledger_ready=False)
    context.root_event.source.metadata["formal_period_key"] = period
    _, aliases = _source_ref_alias_maps(refs)
    alias = sorted(aliases)[0]
    forbidden = next(name for name in ("events", "temporary_knowledge", "organizations", "journals")
        if name not in _TASK_COLLECTIONS[next(key for key in _TASK_COLLECTIONS if key.value == kind)])
    with pytest.raises(ValueError, match="stage_collection_not_allowed"):
        tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": forbidden}, context)
    staged = tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": collection,
        **item, "source_refs": [alias]}, context)
    assert staged["staged"] and staged["counts"][collection] == 1
    assert tools["xingshi_formal_review"].execute({}, context)["finished"] is False
    assert tools["xingshi_formal_finish"].execute({}, context)["decision"] == "completed"
    state = store.load_formal_task_state(context.run_id)
    proposal = state["finish"]["proposal"]
    parsed = XingshiFormalProposalEnvelope.model_validate(proposal)
    payload, digest = proposal_payload(parsed)
    assert payload == proposal and digest == state["finish"]["proposal_sha256"] == _sha256_json(proposal)
    assert proposal["run_id"] == state["binding"]["formal_run_id"]
    assert proposal["step_id"] == state["binding"]["formal_step_id"]
    assert proposal["source_manifest_sha256"] == state["binding"]["formal_source_manifest_sha256"]
    assert proposal[collection][0]["source_refs"] == [aliases[alias]]
    if collection == "journals":
        assert len(proposal["journals"]) == 1
        assert proposal["journals"][0]["content"]
        assert ("new_month_plan" in proposal["journals"][0]) == (kind == "monthly_journal")
    with pytest.raises(ValueError, match="already_finished"):
        tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": collection,
            **item, "source_refs": [alias]}, context)
    assert tools["xingshi_formal_finish"].execute({}, context)["decision"] == "completed"
    store.close()
    reopened = XingshiFormalArtifactStore(store.directory)
    try:
        assert reopened.load_formal_task_state(context.run_id)["finish"] == state["finish"]
    finally:
        reopened.close()


@pytest.mark.parametrize("kind", [case[0] for case in _CASES])
def test_daily_noop_and_required_single_journal_are_distinct(tmp_path, kind):
    store, context, tools, _ = _fixture(tmp_path, task_kind=kind, ledger_ready=False)
    if kind.endswith("journal"):
        with pytest.raises(ValueError, match="required_journal_missing"):
            tools["xingshi_formal_finish"].execute({}, context)
        assert store.load_formal_task_state(context.run_id).get("finish") is None
    else:
        assert tools["xingshi_formal_finish"].execute({}, context)["decision"] == "noop"
        assert not any(store.load_formal_task_state(context.run_id)["finish"]["proposal"][key]
            for key in ("events", "cognitions", "temporary_knowledge", "relationships", "organizations", "journals"))


def test_failure_producer_matrix_is_content_free_and_failure_specific():
    cases = failure_fixtures()
    assert cases["owner_mismatch_rejected"] is True
    for name in ("completed", "cancelled", "budget_timeout"):
        assert cases[name]["detail_source"] == "not_applicable"
        assert cases[name]["typed_terminal"] is None
    assert cases["typed_model_failure"]["typed_terminal"]["timeout_subtype"] == "read"
    assert cases["legacy_model_failure"]["legacy_terminal_error_code"] == "REMOTE-005"
    assert "secret" not in json.dumps(cases)


def test_notebook_six_field_owner_projection_survives_independent_reopen_without_global_clear(tmp_path):
    path = tmp_path / "synthetic-notebook.sqlite3"
    repository = SQLiteNotebookV3Repository(path)
    repository.start()
    try:
        for field, _, _ in ACTIVE_NOTE_FIELD_DEFINITIONS:
            current = next(row for row in repository.read_active_notes() if row.field_key == field)
            repository.set_active_note(field, content=f"Synthetic retained {field}.",
                expected_revision=current.revision, modified_by="synthetic-owner",
                reason="Synthetic fixture baseline." if field == "emotion_calibration" else None)
        before = {row.field_key: row.to_dict() for row in repository.read_active_notes()}
        repository.set_active_note("temporary_memo", content="Pending B. Unknown C.",
            expected_revision=before["temporary_memo"]["revision"], modified_by="synthetic-owner")
    finally:
        repository.stop()
    for _ in range(2):
        reopened = SQLiteNotebookV3Repository(path)
        reopened.start()
        try:
            application = SimpleNamespace(xingshi_graph=SimpleNamespace(notebook_v3_repository=reopened),
                persona_store=SimpleNamespace(snapshot=lambda: SimpleNamespace(work_modes=[SimpleNamespace(mode_id=1)])))
            class Responder:
                result = None
                def complete(self, value): self.result = value
                def fail(self, code, **_): pytest.fail(code)
            responder = Responder()
            SidecarApplicationRuntime._handle_settings_projection(SimpleNamespace(application=application),
                SimpleNamespace(operation="settings.notebook.read", payload={}), responder)
            assert responder.result["total"] == 6
            rows = {row["field_key"]: row for row in responder.result["rows"]}
            assert set(rows) == set(before)
            for key, previous in before.items():
                if key != "temporary_memo": assert rows[key] == previous
            assert rows["temporary_memo"]["content"] == "Pending B. Unknown C."
            assert rows["temporary_memo"]["revision"] > before["temporary_memo"]["revision"]
            assert "Pending B. Unknown C." in responder.result["prompt"]["content"]
        finally:
            reopened.stop()


def test_recorded_progress_and_original_mutation_id_close_the_python_projection():
    from tests.fixtures.conversation_diagnostics_b3_bridge import fixtures
    cases = fixtures()
    result = cases["recorded_progress"]
    assert result["journal_mutations"][0]["result"]["mutation_id"] == "gateway-" + "c" * 32
    progress = result["progress"]
    assert progress["semantic_progress"] == "unknown"
    assert progress["model_observations"][0]["input_tokens"] == 31
    assert progress["model_observations"][0]["parameters_sha256"] is None
    assert progress["tools"][0]["arguments_sha256"] == "a" * 64
    assert progress["tools"][0]["result_sha256"] == "b" * 64
    assert cases["found_full"]["progress"]["tools"][0]["arguments_sha256"] is None
    assert cases["found_full"]["progress"]["tools"][0]["result_sha256"] is None
