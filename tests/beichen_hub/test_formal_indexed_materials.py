from __future__ import annotations

import hashlib
import json
import os
import sqlite3
from contextlib import closing
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from core.beichen_hub.xingshi_graph.formal_analysis import (
    _canonical_json, _freeze_formal_table_rows,
    _freeze_relationship_subjects, _sha256_json, _utf8_chunks,
    _formal_period_window_for_timezone, _target_journal_absence_proof_sha256,
    XingshiFormalSubmitPayload, XingshiFormalTaskKind,
    formal_input_sha256, materialize_formal_submit_wire_payload,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import XingshiFormalTaskCapabilityProvider
from core.beichen_hub.xingshi_graph import formal_result_store

from .test_formal_material_durability import _budget
from .test_xingshi_formal_long_task import _fixture, _stop_fixture_notebooks, _tracked_artifact_store
from .test_xingshi_formal_analysis import _submit_payload_for_retry_hashes


def _install_view(store, context, **updates):
    view = store.load_reading_view(context.root_event.source.metadata["formal_reading_view_sha256"])
    view.pop("view_sha256")
    view.update(updates)
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view["view_sha256"]
    return view


def _register(store, context):
    metadata = dict(context.root_event.source.metadata)
    metadata.update(workspace_id="workspace-1", formal_generation=1, formal_artifact_owner_id="owner-1")
    context.root_event.source.metadata.update(metadata)
    context.root_event.actor = SimpleNamespace(external_id="owner-1")
    context.invocation_id = "inv_" + "2" * 32
    return store.ensure_formal_task_binding(context.run_id, metadata)


@pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only")
@pytest.mark.parametrize("operation", ["source_overview", "source_table", "reflection_overview", "finish"])
@pytest.mark.parametrize("extended_root", [False, True], ids=["plain", "extended"])
def test_empty_daily_cognition_tools_use_exact_frozen_material_on_windows_paths(
    tmp_path, monkeypatch, operation, extended_root,
):
    root = tmp_path / "runtime # % \u8d44\u6599"
    root = Path("\\\\?\\" + str(root)) if extended_root else root
    store, context, tools, _ = _fixture(root, task_kind="daily_cognition_and_temporary_knowledge", ledger_ready=False)
    view = _install_view(
        store, context, selected_evidence_batches=[], allowed_source_refs=[],
        formal_table_views={}, formal_table_bindings={},
        reflection_task_context={"schema_version": 1, "eligibility": "not_mature"},
    )
    original = store.directory / "inputs" / f"{view['view_sha256']}.json"
    original_bytes = original.read_bytes()

    # An empty review does not issue an index query, unlike these four tools.
    assert tools["xingshi_formal_review"].execute({}, context)["finished"] is False
    store._material_indexes.clear()

    def unnecessary_rebuild(*_args, **_kwargs):
        raise AssertionError("a valid index was rebuilt instead of opened read-only")

    monkeypatch.setattr(store, "load_reading_view", unnecessary_rebuild)
    if operation == "source_overview":
        result = tools["xingshi_formal_source"].execute({"action": "overview"}, context)
        assert result["page_count"] == 0
        assert result["fillable_tables"] == ["cognitions", "temporary_knowledge"]
    elif operation == "source_table":
        result = tools["xingshi_formal_source"].execute(
            {"action": "table", "collection": "cognitions", "limit": 5}, context,
        )
        assert result["row_count"] == 0 and result["current_rows"] == []
    elif operation == "reflection_overview":
        result = tools["xingshi_formal_reflection"].execute({"action": "overview"}, context)
        assert result["eligibility"] == "not_mature"
    else:
        result = tools["xingshi_formal_finish"].execute({}, context)
        assert result["finished"] and result["decision"] == "noop"
    assert original.read_bytes() == original_bytes


def test_large_target_ordinals_exact_revision_and_hot_paths_do_not_reload(tmp_path, monkeypatch):
    store, context, tools, refs = _fixture(tmp_path)
    rows = [{"record_id": f"event-{i:05d}", "revision": i + 7, "summary": f"event {i}"} for i in range(10_005)]
    visible, revisions = _freeze_formal_table_rows({"events": rows})
    view = _install_view(store, context, formal_table_views=visible, formal_table_bindings=revisions)
    binding = _register(store, context)
    index = store.material_resolver(binding)
    assert not list((store.directory / "reading_indexes").glob("*.json"))
    assert not (store.directory / "source_read_indexes").exists()
    assert not (store.directory / "tool_results").exists()
    assert index.row("events", "event-10004")["revision"] == 10011
    provider = XingshiFormalTaskCapabilityProvider(lambda: store)
    aliases, _ = provider._aliases(index)
    normalized = provider._normalize_item("events", {"existing_event_id": "event-10004", "summary": "updated event", "source_refs": [index.source_alias(refs[0])]},
                                           alias_to_ref=aliases, state={"binding": binding}, reading_view=index)
    assert normalized["expected_revision"] == 10011
    assert index.row_page("events", 10_001, 3)[-1]["event_id"] == "event-10003"

    def whole_read_forbidden(*_args, **_kwargs):
        raise AssertionError("hot path attempted a whole view/state reload")

    monkeypatch.setattr(store, "load_reading_view", whole_read_forbidden)
    monkeypatch.setattr(store, "ensure_formal_task_state", whole_read_forbidden)
    assert tools["xingshi_formal_source"].execute({"action": "table", "collection": "events", "offset": 10_001, "limit": 3}, context)["row_count"] == 10_005
    assert tools["xingshi_formal_source"].execute({"action": "page", "page": 1}, context)["records"]
    alias = index.source_alias(refs[1])
    assert tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias}, context)["records"]
    assert index.view_sha256 == view["view_sha256"]


def test_index_missing_or_corrupt_rebuild_keeps_original_digest_and_legacy_json(tmp_path):
    store, context, _, refs = _fixture(tmp_path)
    binding = _register(store, context)
    digest = binding["formal_reading_view_sha256"]
    original = store.directory / "inputs" / f"{digest}.json"
    original_bytes = original.read_bytes()
    legacy = store.directory / "reading_indexes" / f"{digest}.json"
    store._write_bytes_once(legacy, b'{"legacy":"retained"}')
    index = store.material_resolver(binding)
    index.path.unlink()
    assert index.source_alias(refs[0]) == "source_000001"
    assert original.read_bytes() == original_bytes
    assert legacy.read_bytes() == b'{"legacy":"retained"}'
    restarted = _tracked_artifact_store(store.directory)
    restarted_binding = restarted.ensure_formal_task_binding(context.run_id, context.root_event.source.metadata)
    restarted_index = restarted.material_resolver(restarted_binding)
    with closing(sqlite3.connect(restarted_index.path)) as db, db:
        db.execute("UPDATE pages SET payload='{}' WHERE kind='projected' AND ordinal=0")
    assert restarted_index.page("projected", 0)["records"]
    assert hashlib.sha256(original.read_bytes()).hexdigest() == hashlib.sha256(original_bytes).hexdigest()
    assert restarted.load_reading_view(digest)["view_sha256"] == digest


def test_relationship_channel_target_and_membership_resolvers_above_10000(tmp_path):
    store, context, _, refs = _fixture(tmp_path, task_kind="daily_relationship_and_organization")
    raw = {"subjects": [{"sort_key": f"{i:06d}", "candidate_id": f"candidate-{i}", "person_id": f"PID_{i}",
                         "revision": i + 1, "channel_identity_index": {"qq": str(i)},
                         "current_channel_identity_index": {"qq": str(i)}, "names": [f"person {i}"],
                         "current_values": {"long_term_summary": f"person {i}"}} for i in range(1, 10_003)]}
    visible, bindings = _freeze_relationship_subjects(raw)
    tables, revisions = _freeze_formal_table_rows({"organizations": [{"record_id": "org-1", "revision": 29, "title": "organization"}]})
    tables["relationships"] = visible
    _install_view(store, context, formal_table_views=tables, formal_table_bindings=revisions, relationship_subject_bindings=bindings)
    index = store.material_resolver(_register(store, context))
    assert index.subject("P010002")["expected_revision"] == 10003
    assert index.channel_alias("C010002") == {"key": "qq", "value": "10002", "attached": True}
    assert index.has_relationship_target(("person", "PID_10002"))
    assert index.has_relationship_target(("channel", "qq", "10002"))
    assert index.has_membership_identity("qq", "10002")
    provider = XingshiFormalTaskCapabilityProvider(lambda: store)
    state = store.ensure_formal_task_state(context.run_id, context.root_event.source.metadata)
    aliases, _ = provider._aliases(index)
    source_alias = index.source_alias(refs[0])
    relationship = provider._normalize_item("relationships", {"subject_alias": "P010002", "long_term_summary": "updated",
                                                              "source_refs": [source_alias],
                                                              "person_relationship_patches": [{"target_subject_alias": "P000001", "operation": "remove"}]},
                                            alias_to_ref=aliases, state=state, reading_view=index)
    assert relationship["person_id"] == "PID_10002" and relationship["expected_revision"] == 10003
    assert relationship["source_refs"] == [refs[0]]
    assert relationship["person_relationship_patches"] == [{"operation": "remove", "target_person_id": "PID_1"}]
    membership = provider._normalize_item("organization_memberships", {"organization_id": "org-1", "person_subject_alias": "P010002", "operation": "upsert", "relation_label": "member", "source_refs": [source_alias]},
                                          alias_to_ref=aliases, state=state, reading_view=index)
    assert membership["person_id"] == "PID_10002"
    assert membership["source_refs"] == [refs[0]]
    state["staged"]["organization_memberships"]["member"] = membership
    provider._validate_membership_dependencies(state, index)
    membership["person_id"] = "PID_not_real"
    with pytest.raises(ValueError, match="membership_person_requires_relationship"):
        provider._validate_membership_dependencies(state, index)


def test_v2_multilingual_escaped_ranges_use_complete_budget_and_do_not_rehash_or_respill(tmp_path, monkeypatch):
    store, context, tools, _ = _fixture(tmp_path)
    context.run_id = "run_" + "1" * 32
    _register(store, context)
    value = {"body": "\u4e2d\U0001f642\"\\\n\r\t" * 100_000, "tail": "FINAL_CANARY"}
    expected = _canonical_json(value).encode("utf-8")
    assert len(expected) > 1024 * 1024
    locator = store.save_formal_tool_result(context.run_id, value)
    assert locator["schema_version"] == 2 and "page_count" not in locator
    assert len(list((store.directory / "tool_results" / "blobs").iterdir())) == 1
    assert len(list((store.directory / "tool_results" / "manifests").iterdir())) == 1

    real_sha256 = hashlib.sha256
    def no_blob_hash(data=None):
        assert data is not None, "range read rehashed the whole published blob"
        return real_sha256(data)
    monkeypatch.setattr(formal_result_store, "hashlib", SimpleNamespace(sha256=no_blob_hash))
    def respill_forbidden(*_args):
        raise AssertionError("range response recursively externalized")
    monkeypatch.setattr(store, "save_formal_tool_result", respill_forbidden)
    request = {"action": "result", "result_ref": locator["result_ref"], "byte_start": 0}
    parts, cursor = [], 0
    while request:
        maximum = (700, 1024, 4096, 8192)[len(parts) % 4]
        context.read_budget = _budget(context.run_id, context.invocation_id, maximum)
        response = tools["xingshi_formal_source"].execute(request, context)
        assert len(_canonical_json(response).encode("utf-8")) <= maximum
        assert response["byte_start"] == cursor
        chunk = response["chunk_text"].encode("utf-8")
        cursor += len(chunk)
        assert response["byte_end_exclusive"] == cursor
        assert chunk and response["result_ref"] == locator["result_ref"]
        parts.append(chunk)
        request = response["next_read_request"]
    assert b"".join(parts) == expected
    assert json.loads(b"".join(parts))["tail"] == "FINAL_CANARY"
    emoji_offset = expected.index("\U0001f642".encode("utf-8"))
    with pytest.raises(ValueError, match="utf8_offset_invalid"):
        store.read_formal_tool_result(context.run_id, locator["result_ref"], byte_start=emoji_offset + 1)
    with pytest.raises(ValueError, match="binding_invalid"):
        store.read_formal_tool_result("another-run", locator["result_ref"], byte_start=0)


def test_v1_page_meaning_is_unchanged(tmp_path):
    store, context, _, _ = _fixture(tmp_path)
    _register(store, context)
    expected = _canonical_json({"body": "legacy \u4e2d\"\\" * 1000})
    pages, offset = [], 0
    chunks = _utf8_chunks(expected, 1024)
    for ordinal, text in enumerate(chunks):
        size = len(text.encode("utf-8"))
        batch = store.save_evidence_batch({"tier": "formal_tool_result", "ordinal": ordinal,
                                          "record_count": 1, "char_count": len(text), "fragments": [],
                                          "memory_refs": [], "evidence_refs": [], "text": text,
                                          "byte_start": offset, "byte_end_exclusive": offset + size})
        pages.append({key: batch[key] for key in ("batch_ref", "batch_sha256")})
        offset += size
    manifest = {"beichen_run_id": context.run_id, "result_sha256": hashlib.sha256(expected.encode("utf-8")).hexdigest(), "total_bytes": offset, "pages": pages}
    digest = _sha256_json(manifest)
    store._write_once(store.directory / "tool_results" / f"{digest}.json", manifest)
    result_ref = f"xingshi-formal-result:{digest}"
    assert "".join(store.read_formal_tool_result(context.run_id, result_ref, page)["chunk_text"] for page in range(len(chunks))) == expected
    assert store.read_formal_tool_result(context.run_id, result_ref, 1)["chunk_text"] == chunks[1]
    assert store.read_formal_tool_result(context.run_id, result_ref, 1)["next_read_request"]["page"] == 2


@pytest.mark.parametrize("field_name", ["formal_table_rows", "relationship_subjects"])
def test_target_transfer_materializes_before_semantic_hash(tmp_path, field_name):
    store = _tracked_artifact_store(tmp_path / "formal")
    raw = _submit_payload_for_retry_hashes().model_dump(mode="json")
    kind = XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION
    start, end = _formal_period_window_for_timezone(kind, raw["period_key"], "UTC")
    raw.update(task_kind=kind.value, step_kind=kind.value, window_start_unix_ms=start, window_end_exclusive_unix_ms=end,
               source_manifest_ref="xingshi-formal-manifest:" + "a" * 64)
    journal_id = f"daily:{kind.value}:{raw['period_key']}"
    raw["target_journal_binding"] = {"journal_id": journal_id, "snapshot": None, "snapshot_sha256": _sha256_json(None),
                                      "expected_revision": None, "absence_proof_sha256": _target_journal_absence_proof_sha256(
                                          workspace_id=raw["workspace_id"], task_kind=kind, period_key=raw["period_key"], journal_id=journal_id)}
    material = ({"organizations": [{"record_id": "org-1", "revision": 37, "title": "organization", "perception": "\u4e2d" * 20_000}]}
                if field_name == "formal_table_rows" else {"subjects": []})
    raw[field_name] = material
    inline = XingshiFormalSubmitPayload.model_validate(raw)
    descriptor = store.save_transfer_json(field_name, material)
    wire = dict(raw)
    wire.pop(field_name)
    wire[f"{field_name}_artifact"] = descriptor.model_dump(mode="json")
    restored = materialize_formal_submit_wire_payload(wire, store)
    assert restored.model_dump(mode="json") == inline.model_dump(mode="json")
    view = {"view_sha256": "2" * 64}
    assert formal_input_sha256(restored, view) == formal_input_sha256(inline, view)


def test_state_cache_is_bounded_by_entries_and_total_bytes(tmp_path):
    store, context, _, _ = _fixture(tmp_path)
    state = store.ensure_formal_task_state(context.run_id, context.root_event.source.metadata)
    for ordinal in range(70):
        entry = {**state, "cache_payload": "x" * (128 * 1024)}
        store._cache_put(store._formal_task_states, str(ordinal), entry, limit=store._FORMAL_TASK_STATE_CACHE_LIMIT)
    assert len(store._formal_task_states) <= store._FORMAL_TASK_STATE_CACHE_LIMIT
    assert sum(len(_canonical_json(value).encode("utf-8")) for value in store._formal_task_states.values()) <= store._FORMAL_TASK_STATE_CACHE_TOTAL_BYTES
    store._cache_put(store._formal_task_states, "too-large", {**state, "cache_payload": "x" * (513 * 1024)}, limit=store._FORMAL_TASK_STATE_CACHE_LIMIT)
    assert "too-large" not in store._formal_task_states
    snapshot = store._formal_reflection_snapshot(state)
    for ordinal in range(70):
        entry = {**snapshot, "reflection_draft": {"rationale": "x" * (128 * 1024)}}
        store._cache_put(store._formal_reflection_states, str(ordinal), entry, limit=store._FORMAL_REFLECTION_CACHE_LIMIT)
    assert len(store._formal_reflection_states) <= store._FORMAL_REFLECTION_CACHE_LIMIT
    assert sum(len(_canonical_json(value).encode("utf-8")) for value in store._formal_reflection_states.values()) <= store._FORMAL_REFLECTION_CACHE_TOTAL_BYTES
    store._cache_put(store._formal_reflection_states, "too-large", {**snapshot, "reflection_draft": {"rationale": "x" * (store._FORMAL_REFLECTION_CACHE_ENTRY_BYTES + 1)}}, limit=store._FORMAL_REFLECTION_CACHE_LIMIT)
    assert "too-large" not in store._formal_reflection_states


def test_host_admission_registers_small_binding_without_loading_material_or_state(tmp_path, monkeypatch):
    store, context, _, _ = _fixture(tmp_path)
    def whole_read_forbidden(*_args, **_kwargs):
        raise AssertionError("fresh host admission loaded whole material/state")
    monkeypatch.setattr(store, "load_reading_view", whole_read_forbidden)
    monkeypatch.setattr(store, "ensure_formal_task_state", whole_read_forbidden)
    binding = store.register_admitted_formal_task_binding(context.run_id, context.root_event.source.metadata)
    assert store.ensure_formal_task_binding(context.run_id, context.root_event.source.metadata) == binding
    assert not store._formal_task_state_path(context.run_id).exists()


def test_reflection_index_selects_large_evidence_pages_without_whole_material_or_state_reads(tmp_path, monkeypatch):
    store, context, _, _ = _fixture(tmp_path)
    reflection = {"schema_version": 1, "eligibility": "due", "preview": {"target": {"revision": 7, "content": "frozen reference"}}}
    pages = [{"batch_ref": f"reflection-{ordinal}", "content": f"page {ordinal}: " + "\u4e2d\"\\" * 8000}
             for ordinal in range(64)]
    prompt_state = {"persona_prompt_utf8": "frozen prompt " * 10_000, "work_mode_prompts": {"1": "frozen work mode"}}
    view = _install_view(store, context, reflection_task_context=reflection,
                         reflection_evidence_bundle={"p0_batches": pages}, reflection_prompt_state=prompt_state)
    binding = store.register_admitted_formal_task_binding(context.run_id, context.root_event.source.metadata)
    index = store.material_resolver(binding)
    assert not store._formal_task_state_path(context.run_id).exists()

    def whole_read_forbidden(*_args, **_kwargs):
        raise AssertionError("indexed reflection read loaded whole view/state")
    monkeypatch.setattr(store, "load_reading_view", whole_read_forbidden)
    monkeypatch.setattr(store, "load_formal_task_state", whole_read_forbidden)
    monkeypatch.setattr(store, "ensure_formal_task_state", whole_read_forbidden)
    queries = []
    query = index._query
    def observe(statement, parameters):
        queries.append((statement, parameters))
        return query(statement, parameters)
    monkeypatch.setattr(index, "_query", observe)
    assert index.reflection_page_count(context.run_id) == 64
    assert index.reflection_context(context.run_id) == reflection
    for ordinal in (0, 31, 63):
        assert index.reflection_page(context.run_id, ordinal) == pages[ordinal]
    assert index.header("reflection_prompt_state") == prompt_state
    page_queries = [(statement, parameters) for statement, parameters in queries if "FROM pages" in statement]
    assert [parameters for _, parameters in page_queries] == [("reflection", 0), ("reflection", 31), ("reflection", 63)]
    assert all("ordinal=?" in statement for statement, _ in page_queries)
    assert index.view_sha256 == view["view_sha256"]


def test_reflection_provider_uses_compact_state_and_independent_bounded_draft_cache(tmp_path, monkeypatch):
    from .test_xingshi_formal_reflection_capability import _fixture as reflection_fixture
    from .test_formal_autonomous_delivery import _read_complete_result
    store, context, tools = reflection_fixture(tmp_path)
    reflection = store.load_formal_task_state(context.run_id)["reflection_context"]
    template = reflection.pop("evidence_pages")[0]
    pages = [{**template, "content": f"evidence {ordinal}: " + "\u4e2d\"\\" * 8000} for ordinal in range(32)]
    _install_view(store, context, reflection_task_context=reflection, reflection_evidence_bundle={"p0_batches": pages})
    context.run_id = "run_" + "5" * 32
    binding = _register(store, context)
    store.material_resolver(binding)
    tools["xingshi_formal_reflection"].execute({"action": "submit", "disposition": "no_change", "rationale": "The current reference still applies."}, context)
    state = store.load_formal_task_state(context.run_id)
    assert "evidence_pages" not in state["reflection_context"]
    assert "content" not in state["reflection_context"]["preview"]["target"]
    assert state["reflection_context"]["reflection_material_indexed"]
    assert store._formal_task_state_path(context.run_id).stat().st_size < 16 * 1024

    def grow_other_mutation_state(current):
        current["cache_test_payload"] = "x" * (1024 * 1024)
        return current
    store.mutate_formal_task_state(context.run_id, context.root_event.source.metadata, grow_other_mutation_state)
    assert context.run_id not in store._formal_task_states

    def whole_read_forbidden(*_args, **_kwargs):
        raise AssertionError("reflection hot path loaded/copied full material/state")
    with monkeypatch.context() as guarded:
        for name in ("load_reading_view", "load_formal_task_state", "ensure_formal_task_state", "_read_formal_task_state"):
            guarded.setattr(store, name, whole_read_forbidden)
        overview = tools["xingshi_formal_reflection"].execute({"action": "overview"}, context)
        assert overview["target"]["content"] == "reference"
        assert overview["draft"]["rationale"] == "The current reference still applies."
        for ordinal in (0, 15, 31):
            output = tools["xingshi_formal_reflection"].execute({"action": "read", "page": ordinal}, context)
            complete = _read_complete_result(tools, context, output) if output.get("status") == "result_requires_paging" else output
            assert complete["content"]["content"] == pages[ordinal]["content"]
        assert len(store._formal_reflection_states) <= store._FORMAL_REFLECTION_CACHE_LIMIT
        assert sum(len(_canonical_json(value).encode("utf-8")) for value in store._formal_reflection_states.values()) <= store._FORMAL_REFLECTION_CACHE_TOTAL_BYTES
    tools["xingshi_formal_reflection"].execute({"action": "remove"}, context)
    with monkeypatch.context() as guarded:
        guarded.setattr(store, "_read_formal_task_state", whole_read_forbidden)
        guarded.setattr(store, "ensure_formal_task_state", whole_read_forbidden)
        assert tools["xingshi_formal_reflection"].execute({"action": "overview"}, context)["draft"] is None


def test_legacy_reflection_state_is_imported_once_and_remains_rebuild_authority(tmp_path, monkeypatch):
    from .test_xingshi_formal_reflection_capability import _fixture as reflection_fixture
    from .test_formal_autonomous_delivery import _read_complete_result
    store, context, _ = reflection_fixture(tmp_path)
    def expand_legacy(current):
        template = current["reflection_context"]["evidence_pages"][0]
        current["reflection_context"]["evidence_pages"] = [{**template, "content": f"legacy {ordinal}: " + "\u4e2d\"\\" * 6000} for ordinal in range(16)]
        return current
    legacy = store.mutate_formal_task_state(context.run_id, context.root_event.source.metadata, expand_legacy)
    original_path = store.directory / "inputs" / (context.root_event.source.metadata["formal_reading_view_sha256"] + ".json")
    original_bytes = original_path.read_bytes()
    _register(store, context)
    restarted = _tracked_artifact_store(store.directory)
    provider = XingshiFormalTaskCapabilityProvider(lambda: restarted)
    tools = {item.definition.llm_name: item.handler for item in provider.load()}
    reads = []
    read_state = restarted._read_formal_task_state
    def observed(path):
        reads.append(path)
        return read_state(path)
    monkeypatch.setattr(restarted, "_read_formal_task_state", observed)
    assert tools["xingshi_formal_reflection"].execute({"action": "overview"}, context)["target"]["content"] == "reference"
    assert len(reads) == 1
    def whole_read_forbidden(*_args, **_kwargs):
        raise AssertionError("legacy reflection reread full state/view per page")
    monkeypatch.setattr(restarted, "_read_formal_task_state", whole_read_forbidden)
    monkeypatch.setattr(restarted, "load_reading_view", whole_read_forbidden)
    monkeypatch.setattr(restarted, "ensure_formal_task_state", whole_read_forbidden)
    for ordinal in (0, 7, 15):
        output = tools["xingshi_formal_reflection"].execute({"action": "read", "page": ordinal}, context)
        complete = _read_complete_result(tools, context, output) if output.get("status") == "result_requires_paging" else output
        assert complete["content"]["content"] == legacy["reflection_context"]["evidence_pages"][ordinal]["content"]
    assert original_path.read_bytes() == original_bytes
    assert json.loads(store._formal_task_state_path(context.run_id).read_text(encoding="utf-8"))["reflection_context"]["evidence_pages"]


def test_reflection_continuation_keeps_draft_and_does_not_copy_legacy_evidence_into_child_state(tmp_path):
    from .test_xingshi_formal_reflection_capability import _fixture as reflection_fixture
    from .test_formal_autonomous_delivery import _read_complete_result
    store, source, tools = reflection_fixture(tmp_path)
    source.root_event.source.metadata["formal_continuation_binding_sha256"] = "4" * 64
    def expand(current):
        current["reflection_context"]["evidence_pages"][0]["content"] = "\u4e2d\"\\" * 90_000
        return current
    original = store.mutate_formal_task_state(source.run_id, source.root_event.source.metadata, expand)
    _register(store, source)
    tools["xingshi_formal_reflection"].execute({"action": "submit", "disposition": "no_change", "rationale": "Carry this draft forward."}, source)
    metadata = {**source.root_event.source.metadata, "formal_attempt": 2, "formal_input_sha256": "9" * 64,
                "formal_continuation_source_beichen_run_id": source.run_id}
    child = SimpleNamespace(run_id="run_" + "a" * 32, invocation_id=source.invocation_id,
                            root_event=SimpleNamespace(actor=source.root_event.actor,
                                                       source=SimpleNamespace(adapter="xingshi_formal", metadata=metadata)))
    assert tools["xingshi_formal_reflection"].execute({"action": "overview"}, child)["draft"]["rationale"] == "Carry this draft forward."
    child_state = store.load_formal_task_state(child.run_id)
    assert "evidence_pages" not in child_state["reflection_context"]
    assert store._formal_task_state_path(child.run_id).stat().st_size < 16 * 1024
    output = tools["xingshi_formal_reflection"].execute({"action": "read", "page": 0}, child)
    complete = _read_complete_result(tools, child, output) if output.get("status") == "result_requires_paging" else output
    assert complete["content"]["content"] == original["reflection_context"]["evidence_pages"][0]["content"]


def test_reflection_frozen_input_survives_primary_eof_and_complete_result_paging(tmp_path):
    from .test_xingshi_formal_reflection_capability import _fixture as reflection_fixture
    from .test_formal_autonomous_delivery import _read_complete_result
    store, context, tools = reflection_fixture(tmp_path)
    reflection_context = store.load_formal_task_state(context.run_id)["reflection_context"]
    pages = reflection_context.pop("evidence_pages")
    pages.append({**pages[0], "content": "\u4e2d\"\\" * 12_000 + "REFLECTION_CANARY"})
    _install_view(store, context, reflection_task_context=reflection_context, reflection_evidence_bundle={"p0_batches": pages})
    context.run_id = "run_" + "9" * 32
    _register(store, context)
    source_eof = tools["xingshi_formal_source"].execute({"action": "page", "page": 0}, context)
    assert not source_eof["has_more"] and "notice" in source_eof
    first = tools["xingshi_formal_reflection"].execute({"action": "read", "page": 0}, context)
    assert first["content"]["content"] == "frozen reflection evidence" and first["next_page"] == 1
    large = tools["xingshi_formal_reflection"].execute({"action": "read", "page": 1}, context)
    assert large["status"] == "result_requires_paging"
    full = _read_complete_result(tools, context, large)
    assert full["content"]["content"] == pages[1]["content"]
    assert not full["has_more"] and "反思证据已到末尾" in full["notice"]
    eof = tools["xingshi_formal_reflection"].execute({"action": "read", "page": 2}, context)
    assert eof["content"] is None and eof["next_page"] is None and not eof["has_more"]
    assert "反思证据没有更多内容" in eof["notice"]
    with pytest.raises(ValueError, match="reflection_page_invalid"):
        tools["xingshi_formal_reflection"].execute({"action": "read", "page": -1}, context)
    assert tools["xingshi_formal_reflection"].execute({"action": "submit", "disposition": "no_change", "rationale": "No clear change is warranted."}, context)["submitted"]
    assert tools["xingshi_formal_finish"].execute({}, context)["finished"]


def test_post_mutation_publication_failure_is_uncertain_and_does_not_roll_back(tmp_path, monkeypatch):
    store, context, tools, refs = _fixture(tmp_path)
    context.run_id = "run_" + "1" * 32
    index = store.material_resolver(_register(store, context))
    context.read_budget = _budget(context.run_id, context.invocation_id, 128)
    stage = tools["xingshi_formal_stage"]
    def publication_failure(*_args, **_kwargs):
        raise OSError("capacity exhausted")
    monkeypatch.setattr(store.artifact_lifecycle, "publish", publication_failure)
    with pytest.raises(HubRuntimeError) as caught:
        stage.execute({"action": "upsert", "collection": "events", "summary": "Persisted event", "source_refs": [index.source_alias(refs[0])]}, context)
    assert caught.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
    assert caught.value.details["side_effect_persisted"] is True
    assert "result_ref" not in caught.value.details and "no_effect" not in caught.value.details
    assert isinstance(caught.value.__cause__, OSError)
    assert store.load_formal_task_state(context.run_id)["staged"]["events"]
    assert not (store.directory / "tool_results").exists()
    restarted = _tracked_artifact_store(store.directory)
    assert restarted.load_formal_task_state(context.run_id)["staged"]["events"]
