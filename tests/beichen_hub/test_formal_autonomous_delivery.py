from __future__ import annotations

import json
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    AgentPendingTerminalResponse, HubResponse, HubResponseKind,
    ResponseFormalTaskTerminalItem, RunDirectiveKind, new_invocation_id,
    ToolExecutionStatus,
)
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED, HubRuntimeError
from core.beichen_hub.processor import RunCancelledError
from core.beichen_hub.sidecar_application import _formal_long_task_terminal_item, _validate_formal_terminal_signal
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalTaskKind, _build_formal_long_task_prompt,
    _sha256_json, _source_ref_alias_maps,
    MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import XingshiFormalTaskCapabilityProvider
from core.beichen_hub.xingshi_graph.notebook_capabilities import NotebookV3CapabilityProvider
from core.beichen_hub.xingshi_graph.notebook_v3 import ThreadLedgerRef
from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider
from core.beichen_hub.capabilities import CapabilityExecutor
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.agent.runner import AgentRunner
from core.beichen_hub.prompting import PromptManager
from core.beichen_hub import RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.prompting.manager import _FORMAL_LONG_TASK_CAPABILITIES
from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem

from .test_model_result_durable import _fixture as _runner_fixture
from .test_xingshi_formal_long_task import _fixture, _stop_fixture_notebooks, _tracked_artifact_store
from .test_yichen_gateway_capabilities import XingshiContractBridge


LONG_TASK_KINDS = (
    XingshiFormalTaskKind.DAILY_EVENT,
    XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
    XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
    XingshiFormalTaskKind.WEEKLY_JOURNAL,
    XingshiFormalTaskKind.MONTHLY_JOURNAL,
    XingshiFormalTaskKind.YEARLY_JOURNAL,
)


def _formal_runner_registrations(provider, notebook):
    readonly_ids = {"beichen.xingshi.query_business", "beichen.xingshi.get_business",
                    "beichen.xingshi.get_cognition", "beichen.xingshi.audit_cognition"}
    ledger_ids = {"xsy.notebook.ledger_write", "xsy.notebook.ledger_query", "xsy.notebook.ledger_clear"}
    registrations = (*provider.load(),
                     *(item for item in NotebookV3CapabilityProvider(notebook).load() if item.definition.capability_id in ledger_ids),
                     *(item for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load() if item.definition.capability_id in readonly_ids))
    assert {item.definition.capability_id for item in registrations} == _FORMAL_LONG_TASK_CAPABILITIES
    return registrations


def _formal_d3_runner_fixture(tmp_path, *, outputs, registrations):
    legacy, gateway, evidence, context, deliveries = _runner_fixture(tmp_path, outputs=outputs, registrations=registrations)
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "d3-state")))
    state.start()
    old_executor = legacy._capability_executor
    old_executor.stop()
    manager = PromptManager(
        config=legacy._prompt_manager.config,
        persona_store=legacy._prompt_manager.persona_store,
        tool_navigation_provider=old_executor._registry,
        snapshot_repository=evidence.prompt_snapshots,
        disclosure_repository=state.capability_disclosures,
    )
    executor = CapabilityExecutor(registry=old_executor._registry,
                                  recorder=old_executor._recorder,
                                  repository=state.tool_executions)
    assert context.root_event.execution is not None
    route = context.root_event.execution.model_route
    assert route is not None
    runner = AgentRunner(
        prompt_manager=manager, gateway=gateway, capability_executor=executor,
        recorder=legacy._recorder, config=legacy.config,
        session_repository=state.agent_sessions,
        disclosure_repository=state.capability_disclosures,
        primary_route_provider=lambda: {"channel_id": route.channel_id, "model_id": route.model_id,
                                        "personality_generation": 1, "configuration_revision": 1},
        allow_legacy_unprojected_input=True,
        allow_legacy_event_model_route=False,
        allow_legacy_model_without_invocation_grant=False,
    )
    executor.start()
    return runner, gateway, evidence, context, deliveries, state


def _read_complete_result(tools, context, output):
    request = output["read_request"]
    text = []
    offset = 0
    while request is not None:
        result = tools["xingshi_formal_source"].execute(request, context)
        assert result["byte_start"] == offset
        maximum = min(20 * 1024, getattr(getattr(context, "read_budget", None), "maximum_payload_bytes", 20 * 1024))
        assert len(json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")) <= maximum
        text.append(result["chunk_text"])
        offset = result["byte_end_exclusive"]
        request = result["next_read_request"]
    assert offset == output["total_bytes"]
    return json.loads("".join(text))


@pytest.mark.parametrize("task_kind", [kind.value for kind in LONG_TASK_KINDS])
def test_source_eof_is_stable_and_does_not_imply_read_coverage(tmp_path, task_kind):
    store, context, tools, refs = _fixture(tmp_path, task_kind=task_kind, ledger_ready=False)
    page = tools["xingshi_formal_source"].execute({"action": "page", "page": 1}, context)
    assert "本次来源已到末尾" in page["notice"]
    assert "来源到末尾本身不是业务完成回执" in page["notice"]
    exhausted = tools["xingshi_formal_source"].execute({"action": "page", "page": 2}, context)
    assert not exhausted["records"] and "没有更多来源内容" in exhausted["notice"]
    assert tools["xingshi_formal_source"].execute({"action": "page", "page": 2}, context) == exhausted
    alias = _source_ref_alias_maps(refs)[0][refs[0]]
    read = tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias, "page": 0}, context)
    assert "这条记忆无后续片段" in read["notice"]
    assert "不代表本任务全部来源结束" in read["notice"]
    assert store.load_formal_task_state(context.run_id)["finish"] is None


@pytest.mark.parametrize("task_kind", LONG_TASK_KINDS)
@pytest.mark.parametrize("empty", [True, False])
def test_initial_zero_or_single_page_uses_same_eof_notice(task_kind, empty):
    batches = [] if empty else [{"tier": "p0", "ordinal": 1, "records": []}]
    period_key = {
        XingshiFormalTaskKind.WEEKLY_JOURNAL: "2026-W36",
        XingshiFormalTaskKind.MONTHLY_JOURNAL: "2026-09",
        XingshiFormalTaskKind.YEARLY_JOURNAL: "2026",
    }.get(task_kind, "2026-09-02")
    prompt = _build_formal_long_task_prompt(SimpleNamespace(task_kind=task_kind, period_key=period_key), {
        "selected_evidence_batches": batches, "allowed_source_refs": [], "source_kind": "prepared_formal_memory",
    })
    assert "没有更多来源内容" in prompt if empty else "本次来源已到末尾" in prompt
    assert "来源到末尾本身不是业务完成回执" in prompt
    assert "必须至少成功调用一次" not in prompt
    assert "是否使用和怎样清理，由你自主决定" in prompt


def test_large_review_has_complete_task_bound_result_after_restart(tmp_path):
    store, context, tools, refs = _fixture(tmp_path, ledger_ready=False)
    alias = _source_ref_alias_maps(refs)[0][refs[0]]
    expected = []
    for index in range(9):
        summary = f"Event {index}: " + "中间内容\\\" " * 100 + f"MIDDLE_CANARY_{index} " + "中间内容\\\" " * 100
        assert len(summary.encode("utf-8")) <= MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES
        assert "\n" not in summary
        expected.append(summary)
        tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": "events",
                                               "summary": summary, "source_refs": [alias]}, context)
    output = tools["xingshi_formal_review"].execute({}, context)
    assert output["status"] == "result_requires_paging" and not output["complete"]
    assert output["total_bytes"] > 24 * 1024
    restarted = _tracked_artifact_store(store.directory)
    tools = {item.definition.llm_name: item.handler for item in XingshiFormalTaskCapabilityProvider(lambda: restarted).load()}
    full = _read_complete_result(tools, context, output)
    assert sorted(item["summary"] for item in full["staged"]["events"]) == sorted(expected)
    with pytest.raises(ValueError, match="tool_result_binding_invalid"):
        restarted.read_formal_tool_result("another-task", output["result_ref"], 0)
    assert "notice" not in full


def test_large_source_pages_do_not_reload_or_project_whole_view_after_restart(tmp_path, monkeypatch):
    store, context, tools, refs = _fixture(tmp_path, ledger_ready=False)
    view = store.load_reading_view(context.root_event.source.metadata["formal_reading_view_sha256"])
    view.pop("view_sha256")
    view["selected_evidence_batches"][0]["records"][0]["text"] = "middle " * 200000
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view["view_sha256"]
    # Create the task state before forbidding the legacy whole-view loader.
    binding = store.ensure_formal_task_binding(context.run_id, context.root_event.source.metadata)
    store.material_resolver(binding)
    restarted = _tracked_artifact_store(store.directory)
    restarted.ensure_formal_task_binding(context.run_id, context.root_event.source.metadata)
    monkeypatch.setattr(restarted, "load_reading_view", lambda *_: pytest.fail("whole view loaded during source paging"))
    provider = XingshiFormalTaskCapabilityProvider(lambda: restarted)
    tools = {item.definition.llm_name: item.handler for item in provider.load()}
    overview = tools["xingshi_formal_source"].execute({"action": "overview"}, context)
    assert overview["page_count"] > 0
    first = tools["xingshi_formal_source"].execute({"action": "page", "page": 0}, context)
    alias = first["records"][0]["source_aliases"][0]
    tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias, "page": 0}, context)
    from core.beichen_hub.xingshi_graph import formal_task_capabilities as module
    monkeypatch.setattr(module, "_paginate_model_visible_evidence_batches", lambda *_args, **_kwargs: pytest.fail("exact pages reprojected"))
    monkeypatch.setattr(restarted, "ensure_formal_task_state", lambda *_: pytest.fail("whole task state loaded during source paging"))
    later = tools["xingshi_formal_source"].execute({"action": "read", "source_alias": alias, "page": 1}, context)
    assert later["records"] and len(restarted._material_indexes) <= 64


def test_reading_workset_uses_explicit_resolvers_without_eager_page_loading(tmp_path, monkeypatch):
    store, context, _, _ = _fixture(tmp_path, ledger_ready=False)
    digest = context.root_event.source.metadata["formal_reading_view_sha256"]
    binding = store.ensure_formal_task_binding(context.run_id, context.root_event.source.metadata)
    index = store.material_resolver(binding)
    monkeypatch.setattr(index, "page", lambda *_args: pytest.fail("workset eagerly loaded source page"))
    provider = XingshiFormalTaskCapabilityProvider(lambda: store)
    workset = provider._reading_workset(store, {"binding": binding})
    assert workset["reading_view"] is index and index.page_count("projected") == 2
    assert index.view_sha256 == digest
    assert provider._reading_workset(store, {"binding": binding})["reading_view"] is index


@pytest.mark.parametrize("tail", ["none", "failed", "uncertain", "deferred", "deferred_unknown", "restart", "ready_restart", "ready_mismatch", "cancelled_restart", "ledger"])
def test_finish_uses_actual_seal_and_outbox_without_extra_model_report(tmp_path, tail):
    store, tool_context, _, _ = _fixture(tmp_path / "tools", ledger_ready=False)
    provider = XingshiFormalTaskCapabilityProvider(lambda: store)
    registrations = _formal_runner_registrations(provider, tool_context.notebook_repository)
    calls = []
    if tail == "ledger":
        calls.append(ToolCallOutputItem(tool_call=ToolCall(call_id="optional-ledger", name="xsy_ledger_write", arguments={
            "goal": "Carry the current source understanding between task fragments.",
            "confirmed_evidence": ["The frozen task source has two supplied memory records."],
        })))
    calls.append(ToolCallOutputItem(tool_call=ToolCall(call_id="finish-call", name="xingshi_formal_finish", arguments={})))
    if tail == "failed":
        calls.append(ToolCallOutputItem(tool_call=ToolCall(call_id="after-seal", name="xingshi_formal_stage",
                                                         arguments={"action": "remove", "collection": "events", "item_key": "missing"})))
    if tail in {"uncertain", "deferred", "deferred_unknown"}:
        source = next(item.handler for item in registrations if item.definition.llm_name == "xingshi_formal_source")
        def unknown(arguments, _context):
            code = HUB_CAPABILITY_SAFE_BOUNDARY_DEFERRED if tail != "uncertain" and arguments["action"] == "overview" else HUB_CAPABILITY_EXECUTION_UNCERTAIN
            raise HubRuntimeError(code, "Injected deferred boundary or unknown effect.")
        source._callback = unknown
        calls.append(ToolCallOutputItem(tool_call=ToolCall(call_id="unknown-effect", name="xingshi_formal_source", arguments={"action": "overview"})))
        if tail == "deferred_unknown":
            calls.append(ToolCallOutputItem(tool_call=ToolCall(call_id="after-deferred-unknown", name="xingshi_formal_source", arguments={"action": "page", "page": 0})))
    output = ChatOutput(items=calls)
    runner, gateway, evidence, context, deliveries, runtime_state = _formal_d3_runner_fixture(tmp_path / "runner", outputs=[output], registrations=registrations)
    metadata = {**context.root_event.source.metadata, **tool_context.root_event.source.metadata,
                "formal_artifact_owner_id": context.root_event.actor.external_id,
                "context_policy": "formal_input_only", "reply_policy": "formal_outbox_only"}
    event = context.root_event.model_copy(update={"source": context.root_event.source.model_copy(update={"adapter": "xingshi_formal", "metadata": metadata})})
    context = replace(context, root_event=event, trigger_event=event, logical_work_thread=tool_context.logical_work_thread)
    runner.bind_formal_terminal_provider(lambda value: _formal_long_task_terminal_item(store, value))
    try:
        if tail in {"restart", "ready_restart", "ready_mismatch", "cancelled_restart"}:
            def interrupted_publish(*_args):
                raise HubRuntimeError("TEST-PUBLISH-INTERRUPTED", "Injected before outbox publication.")
            interrupted = runner.process(replace(context, _publish=interrupted_publish))
            assert interrupted.kind == RunDirectiveKind.FAIL, interrupted.model_dump(mode="json")
            session = runner.session_repository.get(context.run_state.run_id)
            assert isinstance(session.pending, AgentPendingTerminalResponse)
            assert not runner.session_repository.mark_cleanup_if_unleased(session.run_id)
            lease = runner.session_repository.acquire(run_id=session.run_id, root_event_id=session.root_event_id, generation=1)
            session = lease.session
            session = type(session).model_validate_json(session.model_dump_json())
            invocation_id = session.pending.invocation_id
            if tail in {"ready_restart", "ready_mismatch", "cancelled_restart"}:
                session = session.model_copy(update={"pending": None, "formal_seal_ready_invocation_id": invocation_id})
            runner.session_repository.save(lease, session)
            runner.session_repository.release(lease)
            assert not runner.session_repository.mark_cleanup_if_unleased(session.run_id)
            evidence.stop()
            runtime_state.stop()
            runtime_state.start()
            evidence.start()
            if tail == "cancelled_restart":
                with pytest.raises(RunCancelledError):
                    runner.process(replace(context, _is_cancelled=lambda: True))
                assert len(gateway.requests) == 1 and not any(item[0] == HubResponseKind.FINAL for item in deliveries)
                return
            if tail == "ready_mismatch":
                event.source.metadata["formal_source_manifest_sha256"] = "9" * 64
                mismatch = runner.process(context)
                assert mismatch.kind == RunDirectiveKind.FAIL, mismatch.model_dump(mode="json")
                assert len(gateway.requests) == 1 and not any(item[0] == HubResponseKind.FINAL for item in deliveries)
                return
        directive = runner.process(context)
        assert directive.kind == (RunDirectiveKind.FAIL if tail in {"uncertain", "deferred_unknown"} else RunDirectiveKind.COMPLETE), directive.model_dump(mode="json")
        assert len(gateway.requests) == 1
        model_result = evidence.trace_database.read_one("SELECT invocation_id, snapshot_id FROM model_result_pending")
        assert model_result is not None, directive.model_dump(mode="json")
        snapshot = evidence.prompt_snapshots.get(model_result["snapshot_id"])
        assert {item.capability_id for item in snapshot.capability_catalog.capabilities} == _FORMAL_LONG_TASK_CAPABILITIES
        assert snapshot.model_binding is not None
        assert snapshot.model_binding.configuration_revision == 1
        results = [result for result, _ in runner._capability_executor._recorder.results]
        finish_results = [result for result in results if result.capability_id == "beichen.xingshi.formal_task.finish"]
        assert len(finish_results) == 1 and finish_results[0].status == ToolExecutionStatus.SUCCEEDED, directive.model_dump(mode="json")
        proof = runner._capability_executor.project_execution_evidence(finish_results[0].execution_id, ToolEvidenceTier.T0)
        assert proof.complete and proof.content["caller_binding"]["origin_kind"] == "model"
        grant = proof.content["invocation_grant"]
        assert grant is not None and grant["used_count"] == 1
        assert grant["invocation_id"] == model_result["invocation_id"]
        assert grant["provider_id"] == snapshot.model_binding.channel_id
        assert grant["model_id"] == snapshot.model_binding.model_id
        assert grant["configuration_revision"] == 1
        assert grant["logical_work_thread_id"] == context.logical_work_thread.thread_id
        assert grant["logical_work_thread_generation"] == context.logical_work_thread.generation
        assert grant["catalog_hash"] == snapshot.capability_catalog.catalog_hash
        stored_grant = runtime_state._database.read_one(
            "SELECT used_count, definition_receipt_id FROM capability_invocation_grants WHERE grant_id = ?", (grant["grant_id"],),
        )
        assert stored_grant is not None and stored_grant["used_count"] == 1
        assert stored_grant["definition_receipt_id"] == grant["definition_receipt_id"]
        ledger_results = [result for result in results if (result.capability_id or "").startswith("xsy.notebook.ledger_")]
        tasks = tool_context.notebook_repository.list_tasks(ThreadLedgerRef(tool_context.logical_work_thread.thread_id, tool_context.logical_work_thread.generation))
        if tail == "ledger":
            assert len(ledger_results) == 1 and ledger_results[0].status == ToolExecutionStatus.SUCCEEDED
            assert len(tasks) == 1 and tasks[0].goal == "Carry the current source understanding between task fragments."
            assert tasks[0].confirmed_evidence == ("The frozen task source has two supplied memory records.",)
        else:
            assert not ledger_results and not tasks
        if tail in {"uncertain", "deferred_unknown"}:
            assert not any(item[0] == HubResponseKind.FINAL for item in deliveries)
            assert store.load_formal_task_state(str(context.run_state.run_id))["finish"] is not None
            return
        final = next(item for item in deliveries if item[0] == HubResponseKind.FINAL)
        assert len(final[1]) == 1 and isinstance(final[1][0], ResponseFormalTaskTerminalItem)
        state = store.load_formal_task_state(str(context.run_state.run_id))
        assert state["finish"]["decision"] == "noop"
        assert "ledger_completion_witness" not in state
        pending = AgentPendingTerminalResponse(invocation_id=model_result["invocation_id"], items=final[1])
        recovered = AgentPendingTerminalResponse.model_validate_json(pending.model_dump_json())
        assert isinstance(recovered.items[0], ResponseFormalTaskTerminalItem)
    finally:
        runner._capability_executor.stop()
        evidence.stop()
        runtime_state.stop()


def test_formal_signal_cannot_be_substituted_for_other_seal():
    signal = ResponseFormalTaskTerminalItem(beichen_run_id="run_" + "1" * 32,
                                          formal_run_id="formal-1", formal_step_id="step-1", proposal_sha256="a" * 64)
    response = SimpleNamespace(items=[signal])
    job = SimpleNamespace(beichen_run_id=signal.beichen_run_id, run_id="formal-1", step_id="step-1")
    _validate_formal_terminal_signal(response, {"proposal_sha256": "a" * 64}, job)
    with pytest.raises(ValueError, match="proposal_binding_mismatch"):
        _validate_formal_terminal_signal(response, {"proposal_sha256": "b" * 64}, job)


def test_seal_proposal_digest_rejects_changed_durable_body_on_restart(tmp_path):
    store, context, tools, refs = _fixture(tmp_path, ledger_ready=False)
    tools["xingshi_formal_finish"].execute({}, context)
    path = store._formal_task_state_path(context.run_id)
    state = json.loads(path.read_text(encoding="utf-8"))
    state["finish"]["proposal"]["events"] = [{"summary": "Changed after seal", "source_refs": [refs[0]]}]
    path.write_text(json.dumps(state, ensure_ascii=False), encoding="utf-8")
    with pytest.raises(ValueError, match="task_state_invalid"):
        _tracked_artifact_store(store.directory).load_formal_task_state(context.run_id)


def test_typed_formal_terminal_is_never_published_to_ordinary_channel(tmp_path):
    runner, gateway, evidence, context, deliveries = _runner_fixture(tmp_path)
    signal = ResponseFormalTaskTerminalItem(beichen_run_id=context.run_state.run_id,
                                          formal_run_id="formal-1", formal_step_id="step-1", proposal_sha256="a" * 64)
    pending = AgentPendingTerminalResponse(invocation_id=new_invocation_id(), items=[signal])
    try:
        with pytest.raises(HubRuntimeError, match="cannot be published to a conversation channel"):
            runner._publish_terminal_response(context, pending)
        assert not gateway.requests and not deliveries
    finally:
        runner._capability_executor.stop()
        evidence.stop()


def test_cognition_old_ref_uses_real_frozen_revision_without_candidate_route(tmp_path):
    store, context, tools, _ = _fixture(tmp_path, task_kind="daily_cognition_and_temporary_knowledge", ledger_ready=False)
    view = store.load_reading_view(context.root_event.source.metadata["formal_reading_view_sha256"])
    view.pop("view_sha256")
    view["formal_table_views"] = {"cognitions": [{"cognition_id": "cognition-existing",
                                                  "content": "A real frozen cognition", "revision": 7}]}
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    context.root_event.source.metadata["formal_reading_view_sha256"] = view["view_sha256"]
    tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": "cognitions",
                                           "operation": "no_change", "old_refs": [{"cognition_id": "cognition-existing"}],
                                           "outputs": [], "judgment": "Keep the existing cognition."}, context)
    state = store.load_formal_task_state(context.run_id)
    assert state["cognition_candidates"] == {}
    operation = next(iter(state["staged"]["cognitions"].values()))
    assert operation["old_refs"] == [{"cognition_id": "cognition-existing", "revision": 7}]
    with pytest.raises(ValueError, match="cognition_revision_mismatch"):
        tools["xingshi_formal_stage"].execute({"action": "upsert", "collection": "cognitions",
                                               "operation": "no_change", "old_refs": [{"cognition_id": "unbound-id"}],
                                               "outputs": [], "judgment": "Not a trusted record."}, context)
