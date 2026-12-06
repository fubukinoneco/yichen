from __future__ import annotations

import json
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub.agent.config import AgentConfig
from core.beichen_hub.contracts import AgentSession, LogicalWorkThreadRef, RunDirectiveKind, ToolCallItem, ToolExecutionResult, ToolExecutionStatus, utc_now, AssistantMessageItem, StatusMessageItem, StatusKind, OutputVisibility, ModelOutput, ModelNextAction
from core.beichen_hub.contracts.agent import AgentReadBudget
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.xingshi_graph.formal_analysis import (
    _build_evidence_batches, _formal_memory_v3_p0_item,
    _formal_memory_v3_projection_class, _model_visible_evidence_batch,
    _model_visible_formal_reading_view, _require_whole_record_evidence_batches,
    _sha256_json, prepare_formal_source,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import ThreadLedgerRef
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider
from core.llm_core import ChatMessage, ContentPart, LLMRoute

from .test_model_result_durable import _fixture as _runner_fixture
from .test_xingshi_daily_formal import _organizer_member, _prepare_payload
from .test_xingshi_formal_long_task import _fixture, _stop_fixture_notebooks, _tracked_artifact_store
from .test_yichen_gateway_capabilities import XingshiContractBridge, RUN_ID, INVOCATION_ID, BUSINESS_MODIFIED_AT


def _budget(run_id: str, invocation_id: str, maximum: int) -> AgentReadBudget:
    return AgentReadBudget(run_id=run_id, invocation_id=invocation_id, snapshot_id="snapshot-1", budget_version="b" * 64,
                           estimated_request_tokens=1024, input_limit_tokens=4096, reserved_output_tokens=256,
                           transcript_bytes=2048, transcript_limit_bytes=65536, maximum_payload_bytes=maximum)


def _install_material(store, context, source_ref, text):
    batches = _build_evidence_batches([{"section": "frozen", "record_id": source_ref,
                                       "memory_refs": [source_ref], "evidence_refs": [],
                                       "value": {"body": text}}], tier="p0")
    _require_whole_record_evidence_batches(batches)
    view = {"version": "xingshi.reading.v1", "source_kind": "prepared_formal_memory",
            "selected_evidence_batches": [_model_visible_evidence_batch(batch) for batch in batches],
            "allowed_source_refs": [source_ref], "available_evidence_refs": []}
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view["view_sha256"]
    return view, batches


def test_large_logical_memory_is_frozen_in_complete_bounded_batches(tmp_path):
    body = "HEAD " + ('\u4e2d"\\\n' * 50000) + " TAIL"
    payload = _prepare_payload([_organizer_member(1, body)])
    store = _tracked_artifact_store(tmp_path / "formal")
    result = prepare_formal_source(None, store, payload)
    manifest = store.load_source_manifest(result["receipt"]["manifest_ref"], result["receipt"]["manifest_sha256"])
    batches = [store.load_evidence_batch(item["batch_ref"]) for item in manifest["batches"]]
    assert len(batches) > 4
    assert all(item["stored_bytes"] <= 48 * 1024 for item in manifest["batches"])
    _require_whole_record_evidence_batches(batches)
    fragments = [fragment for batch in batches for fragment in batch["fragments"]]
    restored = json.loads("".join(fragment["text"] for fragment in fragments))
    assert restored["value"]["content"][0]["text"] == body
    assert len({fragment["record_id"] for fragment in fragments}) == 1
    with pytest.raises(ValueError, match="incomplete"):
        _require_whole_record_evidence_batches(batches[:-1])


def test_head_tail_alias_is_valid_initially_and_explicit_pages_are_lossless(tmp_path):
    store, context, tools, refs = _fixture(tmp_path)
    body = "HEAD " + ("\u4e2d\n\"\\" * 12000) + " MIDDLE_CANARY " + ("tail " * 10000) + " TAIL"
    view, _ = _install_material(store, context, refs[0], body)
    projected = _model_visible_formal_reading_view(view)
    initial = next(record for batch in projected["selected_evidence_batches"] for record in batch["records"])
    alias = initial["allowed_source_refs"][0]
    assert initial["content"]["projection_kind"] == "head_tail"
    assert "MIDDLE_CANARY" not in json.dumps(initial)
    assert initial["content"]["exact_read"]["source_alias"] == alias
    context.run_id = RUN_ID
    context.invocation_id = INVOCATION_ID
    context.read_budget = _budget(context.run_id, context.invocation_id, 8192)
    implicit = tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias}, context)
    assert implicit["status"] == "too_long" and not implicit["records"]
    request = implicit["read_request"]
    chunks = []
    while request is not None:
        page = tools["xingshi_formal_source"].execute(request, context)
        assert page["page_bytes"] == 8192
        assert len(json.dumps(page, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")) <= 8192
        chunks.extend(record["text"] for record in page["records"])
        request = page["next_read_request"]
    assert json.loads("".join(chunks))["value"]["body"] == body
    context.read_budget = _budget(context.run_id, context.invocation_id, 0)
    overflow = tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias, "page": 0}, context)
    assert overflow["status"] == "context_budget_exceeded"
    assert not overflow["requires_ledger_checkpoint"] and not overflow["records"]


def test_frozen_source_rejects_file_corruption_without_false_complete(tmp_path):
    store, context, _, refs = _fixture(tmp_path)
    view, batches = _install_material(store, context, refs[0], "body " * 10000)
    batch = store.save_evidence_batch(batches[0])
    path = store.directory / "evidence_batches" / (batch["batch_sha256"] + ".json")
    damaged = json.loads(path.read_text(encoding="utf-8"))
    damaged["fragments"][0]["text"] += "changed"
    path.write_text(json.dumps(damaged, ensure_ascii=False), encoding="utf-8")
    with pytest.raises(ValueError, match="evidence_batch_invalid"):
        store.load_evidence_batch(batch["batch_ref"])
    view_path = store.directory / "inputs" / (view["view_sha256"] + ".json")
    damaged_view = json.loads(view_path.read_text(encoding="utf-8"))
    damaged_view["selected_evidence_batches"][0]["records"][0]["text"] += "changed"
    view_path.write_text(json.dumps(damaged_view, ensure_ascii=False), encoding="utf-8")
    with pytest.raises(ValueError, match="reading_view_invalid"):
        _tracked_artifact_store(store.directory).load_reading_view(view["view_sha256"])


def test_finish_noop_does_not_require_ledger_write_or_clear(tmp_path):
    store, context, tools, _ = _fixture(tmp_path, ledger_ready=False)
    notebook = context.notebook_repository
    ref = ThreadLedgerRef(context.logical_work_thread.thread_id, context.logical_work_thread.generation)
    assert tools["xingshi_formal_finish"].execute({}, context)["decision"] == "noop"
    state = store.load_formal_task_state(context.run_id)
    assert "ledger_completion_witness" not in state
    notebook.write_task_current(ref, goal="Review this task", next_step="Finish after clearing")
    notebook.stop()
    notebook.start()
    assert tools["xingshi_formal_finish"].execute({}, context)["decision"] == "noop"
    assert notebook.ledger_completion_witness(ref, permitted_source_run_ids=[context.run_id])["active_task_count"] == 1
    context.logical_work_thread = None
    assert tools["xingshi_formal_finish"].execute({}, context)["finished"] is True


def test_ledger_witness_rejects_other_run_owner_and_hash_damage(tmp_path):
    _, context, _, _ = _fixture(tmp_path)
    notebook = context.notebook_repository
    ref = ThreadLedgerRef(context.logical_work_thread.thread_id, 1)
    with pytest.raises(RuntimeError, match="owner_mismatch"):
        notebook.ledger_completion_witness(ref, permitted_source_run_ids=["different-formal-run"])
    with notebook.database.transaction() as connection:
        connection.execute("UPDATE notebook_backup_change_log SET payload_sha256 = ? WHERE table_name = 'thread_ledger_tasks' AND operation = 'create'", ("0" * 64,))
    with pytest.raises(RuntimeError, match="witness_corrupted"):
        notebook.ledger_completion_witness(ref, permitted_source_run_ids=[context.run_id])


@pytest.mark.parametrize("kind,proof_valid", [("tool", True), ("reply", True), ("tool", False)])
def test_thought_index_uses_host_invocation_witness_not_prose(kind, proof_valid):
    member = _organizer_member(1, "unused")
    source = member["organizer_input"]
    final = source["final_standard_information"]
    actor = {"kind": "beichen", "channel_account_id": "beichen:self", "display_name_snapshot": "self"}
    parts = [{"kind": "structured", "content_type": "beichen.model.thought.v1", "data": {
        "text": "FULL_THOUGHT_CANARY", "host_output_binding": {"schema_version": 1, "owner": "beichen.agent.runner",
        "run_id": "run-1", "invocation_id": "invocation-1", "output_kind": kind, "requested_tool_names": ["tool"]}}}]
    final.update(actor=actor, direction="internal", category="beichen_thought", content=parts,
                 runtime={"run_id": "run-1", "step_id": "invocation-1"}, source_proof={
                     "connector_id": "beichen.llm_gateway", "adapter": "beichen.model_output_adapter",
                     "protocol": "provider-reasoning-output-v1", "normalization_version": "beichen-thought-v1" if proof_valid else "untrusted"})
    source["zones"].update(memory_type="internal.beichen_thought", body_parts=parts)
    source["zones"]["source_identity"]["actor"] = actor
    source.pop("input_sha256")
    source["input_sha256"] = _sha256_json(source)
    member["organizer_input_sha256"] = source["input_sha256"]
    member["member_sha256"] = _sha256_json({key: value for key, value in member.items() if key not in {"organizer_input", "member_sha256"}})
    parsed = _prepare_payload([member]).formal_memory_source_bundle.frozen_bundle.organizer_input_manifest.members[0]
    assert _formal_memory_v3_projection_class(parsed) == ("tool" if kind == "tool" and proof_valid else "primary")
    batches = _build_evidence_batches([_formal_memory_v3_p0_item(parsed)], tier="p0")
    view = {"allowed_source_refs": [parsed.canonical_memory_id], "selected_evidence_batches": [_model_visible_evidence_batch(batch) for batch in batches]}
    projected = _model_visible_formal_reading_view(view)
    text = json.dumps(projected)
    assert ("FULL_THOUGHT_CANARY" not in text) == (kind == "tool" and proof_valid)
    assert "FULL_THOUGHT_CANARY" in json.dumps(_model_visible_formal_reading_view(view, compact=False))


def test_ordinary_exact_read_requires_explicit_paging_and_uses_actual_host_budget():
    bridge = XingshiContractBridge()
    handler = next(item.handler for item in YichenGatewayCapabilityProvider(bridge).load() if item.definition.llm_name == "xingshi_get_record")
    context = SimpleNamespace(run_id=RUN_ID, invocation_id=INVOCATION_ID, read_budget=_budget(RUN_ID, INVOCATION_ID, 2048))
    args = {"dataset": "weekly_journals", "record_id": "weekly-2026-W31", "modified_at": BUSINESS_MODIFIED_AT}
    implicit = handler.execute(args, context)
    assert implicit["status"] == "too_long" and "chunk_text" not in implicit
    chunks = []
    request = implicit["read_request"]
    while True:
        page = handler.execute(request, context)
        chunks.append(page["chunk_text"])
        if page["next_offset"] is None:
            break
        request = {**request, "byte_offset": page["next_offset"]}
    expected = json.dumps(bridge.business_record, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    assert "".join(chunks) == expected
    context.read_budget = _budget(RUN_ID, INVOCATION_ID, 0)
    calls = len(bridge.calls)
    assert handler.execute(args, context)["status"] == "context_budget_exceeded"
    assert len(bridge.calls) == calls


def test_formal_budget_reduction_compacts_without_ledger_and_never_rewrites_pending(tmp_path):
    class FailingThought:
        def record_model_thought(self, **_kwargs):
            raise HubRuntimeError("TEST-STOP", "Keep durable result pending for this test.")

    runner, gateway, evidence, context, _ = _runner_fixture(tmp_path, thought=FailingThought())
    event = context.root_event.model_copy(update={"source": context.root_event.source.model_copy(update={
        "adapter": "xingshi_formal", "metadata": {**context.root_event.source.metadata,
        "context_policy": "formal_input_only", "tool_policy": "formal_long_task", "reply_policy": "formal_outbox_only"}})})
    context = replace(context, root_event=event, trigger_event=event)
    material = ChatMessage(role="user", content=[ContentPart(type="text", text="UNBOOKED_RAW_BODY" * 5000)])
    newest = ChatMessage(role="user", content=[ContentPart(type="text", text="Continue this frozen task.")])
    lease = runner.session_repository.acquire(run_id=context.run_state.run_id, root_event_id=event.event_id, generation=1)
    runner.session_repository.save(lease, lease.session.model_copy(update={"transcript": [material, newest], "formal_material_checkpoint_required": True}))
    runner.session_repository.release(lease)
    runner.config = AgentConfig(max_context_tokens=8000, reserved_output_tokens=256, max_transcript_bytes=1024)
    try:
        assert runner.process(context).kind == RunDirectiveKind.FAIL
        assert len(gateway.requests) == 1
        request_text = json.dumps(gateway.requests[0].input.model_dump(mode="json"), ensure_ascii=False)
        assert "UNBOOKED_RAW_BODY" * 5000 not in request_text
        assert "Continue this frozen task." in request_text
        assert "unbooked_material_locator_only" not in request_text
        session = runner.session_repository.get(context.run_state.run_id)
        assert material not in session.transcript and newest in session.transcript
        result = runner._recorder.load_model_result(run_id=session.run_id, invocation_id=session.pending.invocation_id, event_id=session.root_event_id)
        assert result["payload"]["resume"]["read_budget"] is not None
        original_hash = result["result_sha256"]
        runner.config = AgentConfig(max_context_tokens=4000, reserved_output_tokens=256, max_transcript_bytes=1024)
        assert runner.process(context).kind == RunDirectiveKind.FAIL
        assert len(gateway.requests) == 1
        restored = runner._recorder.load_model_result(run_id=session.run_id, invocation_id=session.pending.invocation_id, event_id=session.root_event_id)
        assert restored["result_sha256"] == original_hash
    finally:
        runner._capability_executor.stop()
        evidence.stop()


@pytest.mark.parametrize("size", [100, 50000])
def test_formal_material_does_not_enable_ledger_compaction_gate(tmp_path, size):
    runner, _, evidence, context, _ = _runner_fixture(tmp_path)
    lease = runner.session_repository.acquire(run_id=context.run_state.run_id, root_event_id=context.root_event.event_id, generation=1)
    call = ToolCallItem(tool_name="xingshi_formal_source", provider_call_id="provider-call", arguments={})
    now = utc_now()
    result = ToolExecutionResult(execution_id="exec_" + "8" * 32, run_id=lease.run_id, invocation_id=INVOCATION_ID, tool_call_id=call.tool_call_id,
                                 item_index=0, capability_id="beichen.xingshi.formal_task.source", llm_name=call.tool_name,
                                 status=ToolExecutionStatus.SUCCEEDED, output={"records": [{"text": "x" * size}]},
                                 catalog_generation=1, catalog_hash="a" * 64, started_at=now, finished_at=now)
    try:
        session = runner._append_tool_results(context, lease, lease.session, [call], [result])
        assert not session.formal_material_checkpoint_required
        ledger = result.model_copy(update={"execution_id": "exec_" + "9" * 32, "capability_id": "xsy.notebook.ledger_write", "output": {"written": True}})
        session = runner._append_tool_results(context, lease, session, [call], [ledger])
        assert not session.formal_material_checkpoint_required
    finally:
        runner.session_repository.release(lease)
        runner._capability_executor.stop()
        evidence.stop()


@pytest.mark.parametrize("action,items,kind", [
    (ModelNextAction.EXECUTE_TOOLS, [ToolCallItem(tool_name="actual_tool", provider_call_id="actual-call"), AssistantMessageItem(content="mixed progress")], "tool"),
    (ModelNextAction.FINAL, [AssistantMessageItem(content="actual reply")], "reply"),
    (ModelNextAction.FINAL, [StatusMessageItem(content="failure only", status=StatusKind.ERROR)], None),
    (ModelNextAction.FINAL, [AssistantMessageItem(content="internal handoff", visibility=OutputVisibility.INTERNAL)], None),
])
def test_host_cot_kind_follows_real_action_and_public_reply_not_reasoning_text(tmp_path, action, items, kind):
    class ThoughtRecorder:
        calls = []

        def record_model_thought(self, **kwargs):
            self.calls.append(kwargs)

    thought = ThoughtRecorder()
    runner, _, evidence, context, _ = _runner_fixture(tmp_path, thought=thought)
    output = ModelOutput(invocation_id=INVOCATION_ID, next_action=action, items=items, reasoning="I might be answering or calling tools; this text is not a kind witness.")
    try:
        runner._record_model_thought(context=context, output=output, invocation_id=INVOCATION_ID,
                                     route=LLMRoute(channel_id="channel", model_id="model"), observed_at=utc_now())
        assert len(thought.calls) == int(kind is not None)
        if kind is not None:
            assert thought.calls[0]["host_output_kind"] == kind
            assert thought.calls[0]["host_tool_names"] == (("actual_tool",) if kind == "tool" else ())
    finally:
        runner._capability_executor.stop()
        evidence.stop()
