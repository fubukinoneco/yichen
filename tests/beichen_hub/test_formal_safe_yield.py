from __future__ import annotations

import json
import threading
from contextlib import ExitStack
from types import SimpleNamespace

import pytest

from core.beichen_hub import AgentConfig, AgentRunner, BeichenHubRuntime, HubRunStatus, HubRuntimeConfig
from core.beichen_hub.agent import runner as runner_module
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.contracts import (
    AgentPendingModelInvocation,
    AgentPendingTerminalResponse,
    AgentPendingToolBatch,
    AgentSession,
    HubRunState,
    ModelNextAction,
    ModelOutput,
    ResponseFormalTaskTerminalItem,
    RunDirectiveKind,
    ToolCallItem,
    ToolExecutionStatus,
    new_invocation_id,
)
from core.beichen_hub.delivery import ResponseDeliveryService
from core.beichen_hub.experience_journal import ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.formal_task_scheduling import FormalTaskReference
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.prompting.context import CompositeContextProvider
from core.beichen_hub.prompting.manager import _FORMAL_LONG_TASK_CAPABILITIES
from core.beichen_hub.sidecar_application import _formal_long_task_terminal_item
from core.beichen_hub.xingshi_graph.context_provider import SQLiteNotebookV3ContextProvider
from core.beichen_hub.xingshi_graph.formal_analysis import (
    XingshiFormalSubmitPayload,
    _source_ref_alias_maps,
    build_formal_prompt,
    build_formal_inbound_event,
    build_frozen_reading_view,
    formal_input_sha256,
    prepare_formal_source,
)
from core.beichen_hub.xingshi_graph.formal_task_capabilities import XingshiFormalTaskCapabilityProvider
from core.beichen_hub.xingshi_graph.notebook_v3 import ThreadLedgerRef
from core.beichen_hub.xingshi_graph.thread_ledger_adapter import NotebookThreadLedgerAdapter
from core.llm_core import ChatMessage, ChatOutput, ContentPart, ReasoningOutputItem, TextOutputItem, ToolCall, ToolCallOutputItem

from .test_agent_runner import core_admin_message_event, final_output, wait_until
from .test_formal_autonomous_delivery import _formal_d3_runner_fixture, _formal_runner_registrations
from .test_model_result_durable import _fixture as _durable_runner_fixture
from .test_xingshi_daily_formal import _organizer_member, _prepare_payload
from .test_xingshi_formal_analysis import _submit_payload_for_retry_hashes
from .test_xingshi_formal_long_task import _fixture, _stop_fixture_notebooks


def _calls(*calls):
    return ChatOutput(items=[
        ToolCallOutputItem(tool_call=ToolCall(call_id=call_id, name=name, arguments=arguments))
        for call_id, name, arguments in calls
    ])


def _render(request):
    return "\n".join(
        json.dumps(message.model_dump(mode="json"), ensure_ascii=False)
        for message in request.input.messages or ()
    )


@pytest.mark.parametrize("reason", [
    "direct_user_interaction", "personality_model_switch",
    "formal_task_dependency", "managed_child_dependency",
])
def test_safe_yield_atomically_accumulates_active_time_without_queue_or_double_count(monkeypatch, reason):
    runner = object.__new__(AgentRunner)
    runner.config = AgentConfig(max_active_seconds=15)
    saved = []
    events = []
    runner._recorder = SimpleNamespace(record_process_event=events.append)
    runner._save = lambda _lease, session: saved.append(session) or session
    event = core_admin_message_event("safe-yield-active-time")
    state = HubRunState.create(event.event_id)
    context = SimpleNamespace(run_state=state, trigger_event=event)
    completed = [
        ChatMessage(role="assistant", tool_calls=[ToolCall(call_id="settled-write", name="write", arguments={})]),
        ChatMessage(role="tool", tool_call_id="settled-write", content=[ContentPart(type="text", text="settled-result")]),
    ]
    tentative = ChatMessage(role="assistant", tool_calls=[ToolCall(call_id="tentative-write", name="write", arguments={})])
    session = AgentSession(
        run_id=state.run_id, root_event_id=event.event_id, active_elapsed_seconds=7,
        transcript=[*completed, tentative],
        pending=AgentPendingModelInvocation(invocation_id=new_invocation_id(), channel_id="test", model_id="test"),
        model_result_recovery_required=True,
    )
    output = ModelOutput(invocation_id=session.pending.invocation_id,
                         items=[ToolCallItem(tool_name="write", arguments={})],
                         next_action=ModelNextAction.EXECUTE_TOOLS)
    now = [103.0]
    monkeypatch.setattr(runner_module.time, "monotonic", lambda: now[0])

    first = runner._yield_at_safe_boundary(
        context, None, session, active_started=100.0, output=output, reason=reason,
        settled_model_invocation_id=session.pending.invocation_id,
    )
    assert first.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY
    assert len(saved) == 1
    assert saved[0].active_elapsed_seconds == 10
    assert saved[0].pending is None and saved[0].transcript == completed
    assert not saved[0].model_result_recovery_required
    assert saved[0].safe_boundary_checkpoint.reason == reason
    assert saved[0].safe_boundary_checkpoint.source_run_id == session.run_id

    # A large queued interval is excluded; only this second process call's
    # active interval is added to the same checkpoint in its one existing save.
    now[0] = 10_004.0
    second = runner._yield_at_safe_boundary(
        context, None, saved[0], active_started=10_000.0, output=None, reason=reason,
    )
    assert second.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY
    assert len(saved) == 2 and len(events) == 2
    assert saved[1].active_elapsed_seconds == 14
    assert saved[1].run_id == session.run_id and saved[1].root_event_id == session.root_event_id
    assert saved[1].transcript == completed and saved[1].pending is None
    now[0] = 10_005.0
    deadline = runner._check_active_deadline(saved[1], 10_004.0)
    assert deadline.kind == RunDirectiveKind.TIME_OUT
    assert len(saved) == 2


@pytest.mark.parametrize("proof", ["not-settled", "no-output", "another-invocation", "another-output"])
def test_safe_yield_cannot_clear_a_model_recovery_obligation_without_the_exact_settled_output(monkeypatch, proof):
    runner = object.__new__(AgentRunner)
    saved = []
    runner._save = lambda _lease, session: saved.append(session) or session
    runner._recorder = SimpleNamespace(record_process_event=lambda _event: None)
    event = core_admin_message_event("preserved-model-recovery")
    state = HubRunState.create(event.event_id)
    pending = AgentPendingModelInvocation(invocation_id=new_invocation_id(), channel_id="test", model_id="test")
    session = AgentSession(run_id=state.run_id, root_event_id=event.event_id,
                           pending=pending, model_result_recovery_required=True)
    output = ModelOutput(invocation_id=pending.invocation_id,
                         items=[ToolCallItem(tool_name="write", arguments={})],
                         next_action=ModelNextAction.EXECUTE_TOOLS)
    settled = pending.invocation_id
    if proof == "not-settled":
        settled = None
    elif proof == "no-output":
        output = None
    elif proof == "another-invocation":
        settled = new_invocation_id()
    else:
        output = output.model_copy(update={"invocation_id": new_invocation_id()})
    monkeypatch.setattr(runner_module.time, "monotonic", lambda: 103.0)
    directive = runner._yield_at_safe_boundary(
        SimpleNamespace(run_state=state, trigger_event=event), None, session,
        active_started=100.0, output=output, reason="direct_user_interaction",
        settled_model_invocation_id=settled,
    )
    assert directive.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY
    assert len(saved) == 1 and saved[0].active_elapsed_seconds == 3
    assert saved[0].pending == pending and saved[0].model_result_recovery_required


@pytest.mark.parametrize("pending_kind", ["unknown-model", "returned-model", "tool-batch", "terminal"])
def test_safe_yield_preserves_pending_recovery_and_resumes_without_duplicate_work(tmp_path, monkeypatch, pending_kind):
    from .test_agent_runner import CountingHandler, capability
    from core.beichen_hub.errors import HubRuntimeError

    class InterruptedThought:
        fail = pending_kind == "returned-model"

        def record_model_thought(self, **_kwargs):
            if self.fail:
                raise HubRuntimeError("TEST-SAFE-YIELD-THOUGHT-INTERRUPTED", "Retain the returned model for recovery.")

    thought = InterruptedThought()
    handler = CountingHandler("preserved-tool")
    outputs = ([_calls(("recover-once", "recover_once", {})), final_output("done")]
               if pending_kind == "tool-batch" else [final_output("done")])
    if pending_kind == "returned-model":
        outputs = [ChatOutput(items=[ReasoningOutputItem(text="recoverable thought"), TextOutputItem(text="done")])]
    runner, gateway, evidence, context, deliveries = _durable_runner_fixture(
        tmp_path, thought=thought, outputs=outputs,
        registrations=(capability("test.recover_once", "recover_once", handler),),
    )
    original_execute = runner._execute_pending_tool_batch
    try:
        if pending_kind == "unknown-model":
            lease = runner.session_repository.acquire(run_id=context.run_state.run_id,
                                                     root_event_id=context.root_event.event_id,
                                                     generation=context.generation)
            pending = AgentPendingModelInvocation(invocation_id=new_invocation_id(), channel_id="test", model_id="test")
            runner.session_repository.save(lease, lease.session.model_copy(update={
                "pending": pending, "model_result_recovery_required": True,
            }))
            runner.session_repository.release(lease)
        elif pending_kind == "tool-batch":
            def interrupted_execute(*_args, **_kwargs):
                raise HubRuntimeError("TEST-SAFE-YIELD-TOOL-INTERRUPTED", "Retain the prepared tool batch.")

            monkeypatch.setattr(runner, "_execute_pending_tool_batch", interrupted_execute)
            assert runner.process(context).kind == RunDirectiveKind.FAIL
            monkeypatch.setattr(runner, "_execute_pending_tool_batch", original_execute)
        elif pending_kind == "terminal":
            def interrupted_publish(*_args):
                raise HubRuntimeError("TEST-SAFE-YIELD-PUBLISH-INTERRUPTED", "Retain the prepared final delivery.")

            from dataclasses import replace
            assert runner.process(replace(context, _publish=interrupted_publish)).kind == RunDirectiveKind.FAIL
        else:
            assert runner.process(context).kind == RunDirectiveKind.FAIL
            thought.fail = False
        before = runner.session_repository.get(context.run_state.run_id)
        expected_type = {
            "unknown-model": AgentPendingModelInvocation, "returned-model": AgentPendingModelInvocation,
            "tool-batch": AgentPendingToolBatch, "terminal": AgentPendingTerminalResponse,
        }[pending_kind]
        assert isinstance(before.pending, expected_type)
        assert handler.calls == 0
        lease = runner.session_repository.acquire(run_id=before.run_id, root_event_id=before.root_event_id,
                                                 generation=context.generation)
        try:
            directive = runner._yield_at_safe_boundary(
                context, lease, lease.session, active_started=runner_module.time.monotonic(),
                output=None, reason="direct_user_interaction",
            )
            assert directive.kind == RunDirectiveKind.REQUEUE_AT_SAFE_BOUNDARY
        finally:
            runner.session_repository.release(lease)
        after = runner.session_repository.get(before.run_id)
        assert after.pending == before.pending and after.transcript == before.transcript
        assert after.model_result_recovery_required == before.model_result_recovery_required
        assert after.safe_boundary_checkpoint.reason == "direct_user_interaction"
        resumed = runner.process(context)
        if pending_kind == "unknown-model":
            assert resumed.kind == RunDirectiveKind.FAIL
            assert resumed.failure_code == "HUB-AGENT-MODEL-INVOCATION-UNCERTAIN"
            assert not gateway.requests and not deliveries
            retained = runner.session_repository.get(before.run_id)
            assert retained.pending == before.pending and retained.model_result_recovery_required
        else:
            assert resumed.kind == RunDirectiveKind.COMPLETE, resumed.model_dump(mode="json")
            assert len(gateway.requests) == (2 if pending_kind == "tool-batch" else 1)
            assert handler.calls == (1 if pending_kind == "tool-batch" else 0)
            assert len(deliveries) == 1 and deliveries[0][1][0].text == "done"
    finally:
        runner._capability_executor.stop()
        evidence.stop()


@pytest.mark.parametrize("with_ledger", [False, True], ids=["autonomous-no-ledger", "optional-ledger-not-cleared"])
def test_formal_task_resumes_same_durable_work_after_two_direct_conversations(tmp_path, monkeypatch, with_ledger):
    store, tool_context, _, _ = _fixture(tmp_path / "tools", ledger_ready=False)
    notebook = tool_context.notebook_repository
    prepared_payload = _prepare_payload([
        _organizer_member(1, "first memory in the frozen formal source"),
        _organizer_member(2, "second memory in the frozen formal source"),
    ])
    prepared_payload = prepared_payload.model_copy(update={
        "route": {**prepared_payload.route, "channel_id": "test-channel", "model_id": "test-model"},
    })
    receipt = prepare_formal_source(None, store, prepared_payload)["receipt"]
    reading = receipt["reading_view"]
    raw = _submit_payload_for_retry_hashes().model_dump(mode="json")
    prepared_value = prepared_payload.model_dump(mode="json")
    for key in (
        "run_id", "workspace_id", "task_kind", "period_key", "timezone_name",
        "window_start_unix_ms", "window_end_exclusive_unix_ms", "generation",
        "source_fingerprint_sha256", "target_journal_binding", "graph_hash",
        "binding_version", "prompt_bundle_hash",
    ):
        raw[key] = prepared_value[key]
    raw.update({
        "actor_id": tool_context.root_event.source.metadata["formal_artifact_owner_id"],
        "source_manifest_sha256": reading["projection_sha256"],
        "p0_policy_id": reading["projection_policy_id"], "p0_receipt_sha256": reading["receipt_sha256"],
        "source_manifest_ref": receipt["manifest_ref"],
        "source_batch_refs": [item["batch_ref"] for item in reading["batches"]],
        "channel_id": prepared_payload.route["channel_id"], "model_id": prepared_payload.route["model_id"],
        "route_generation": prepared_payload.route["generation"],
    })
    payload = XingshiFormalSubmitPayload.model_validate(raw)
    view, _, _ = build_frozen_reading_view(payload, store)
    store.save_reading_view(view)
    refs = view["allowed_source_refs"]
    aliases = _source_ref_alias_maps(refs)[0]
    provider = XingshiFormalTaskCapabilityProvider(lambda: store, notebook_repository_provider=lambda: notebook)
    registrations = _formal_runner_registrations(provider, notebook)
    alias = aliases[refs[0]]
    stage_summary = "STAGED_FORMAL_RESULT_CANARY"
    ledger_goal = "FORMAL_THREAD_ONLY_LEDGER_CANARY"
    ledger_evidence = "Keep the first frozen source understanding across conversations."
    ordinary_note = "ORDINARY_NOTEBOOK_MEMORY_CANARY"
    first_calls = [
        ("settled-stage", "xingshi_formal_stage", {"action": "upsert", "collection": "events", "summary": stage_summary, "source_refs": [alias]}),
    ]
    if with_ledger:
        first_calls.append(("selected-ledger-write", "xsy_ledger_write", {"goal": ledger_goal, "confirmed_evidence": [ledger_evidence]}))
    resumed_calls = [("resumed-frozen-source", "xingshi_formal_source", {
        "action": "read", "source_alias": aliases[refs[1]], "page": 0, "page_bytes": 8_192,
    })]
    if with_ledger:
        resumed_calls.append(("resumed-ledger-query", "xsy_ledger_query", {}))
    outputs = [
        _calls(*first_calls),
        _calls(("discarded-before-direct-1", "xingshi_formal_source", {"action": "overview"})),
        final_output("direct reply 1"),
        _calls(*resumed_calls),
        _calls(("discarded-before-direct-2", "xingshi_formal_source", {"action": "overview"})),
        final_output("direct reply 2"),
        _calls(("resumed-staged-review", "xingshi_formal_review", {})),
        _calls(("finish-same-task", "xingshi_formal_finish", {})),
    ]
    runner, gateway, evidence, _, _, state = _formal_d3_runner_fixture(
        tmp_path / "runner", outputs=outputs, registrations=registrations,
    )
    runner._prompt_manager.context_retriever = CompositeContextProvider((SQLiteNotebookV3ContextProvider(notebook),))
    runner._allow_legacy_unprojected_input = False
    runner.bind_formal_terminal_provider(lambda context: _formal_long_task_terminal_item(store, context))
    state.logical_work_threads.bind_ledger_port(NotebookThreadLedgerAdapter(notebook))
    notebook.set_active_note_current("temporary_memo", content=ordinary_note, modified_by="safe-yield-fixture")
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    information = InformationControlService(state.information_control, journal)
    delivery = ResponseDeliveryService(state.response_outbox)
    delivery.bind_result_observer(information.record_response_delivery_result)
    information.bind_delivered_source(lambda: delivery.list_delivered(limit=100))
    runtime = BeichenHubRuntime(
        processor=runner, repository=state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
        components=(runner._capability_executor._registry, runner._capability_executor, journal, information),
        recorder=runner._recorder, response_delivery=delivery, information_control=information,
        information_adapter=state.information_adapter, logical_work_threads=state.logical_work_threads,
        formal_task_scheduling=state.formal_task_scheduling,
        terminal_run_observer=runner.session_repository.mark_cleanup_if_unleased,
    )
    reached_formal = [threading.Event(), threading.Event()]
    release_formal = [threading.Event(), threading.Event()]
    reached_direct = [threading.Event(), threading.Event()]
    release_direct = [threading.Event(), threading.Event()]
    invocations = []
    original_invoke = gateway.invoke

    def controlled_model(request, *, run_id, invocation_id, cancellation_check):
        index = len(invocations)
        invocations.append((run_id, invocation_id, request))
        if index in {1, 4}:
            boundary = 0 if index == 1 else 1
            reached_formal[boundary].set()
            assert release_formal[boundary].wait(timeout=10)
        if index in {2, 5}:
            boundary = 0 if index == 2 else 1
            reached_direct[boundary].set()
            assert release_direct[boundary].wait(timeout=10)
        return original_invoke(request, run_id=run_id, invocation_id=invocation_id, cancellation_check=cancellation_check)

    monkeypatch.setattr(gateway, "invoke", controlled_model)
    event = build_formal_inbound_event(
        payload, prompt=build_formal_prompt(payload, view),
        input_sha256=formal_input_sha256(payload, view), reading_view_sha256=view["view_sha256"],
    )
    direct_runs = []
    queued_sessions = []
    frozen_binding = None
    formal_ref = None
    try:
        runtime.start()
        formal = runtime.submit_formal_event(
            event, task=FormalTaskReference(payload.run_id, payload.job_id),
            on_accepted=lambda submission: store.register_admitted_formal_task_binding(str(submission.run_id), event.source.metadata),
        )
        for boundary in range(2):
            assert reached_formal[boundary].wait(timeout=10)
            task_state = store.load_formal_task_state(str(formal.run_id))
            assert len(task_state["staged"]["events"]) == 1 and task_state["finish"] is None
            if frozen_binding is None:
                frozen_binding = task_state["binding"]
                formal_ref = state.logical_work_threads.thread_for_run(formal.run_id).ref
            assert task_state["binding"] == frozen_binding
            assert state.logical_work_threads.thread_for_run(formal.run_id).ref == formal_ref
            direct_event = core_admin_message_event(
                f"formal-safe-yield-direct-{boundary}", session_id="ordinary-conversation",
                actor_id=payload.actor_id, text=f"Answer this ordinary conversation {boundary} now.",
            ).model_copy(update={"direct_user_interaction": True})
            direct = runtime.submit_event(direct_event)
            direct_runs.append(direct.run_id)
            release_formal[boundary].set()
            assert reached_direct[boundary].wait(timeout=10)
            assert runtime.get_run(formal.run_id).status == HubRunStatus.QUEUED
            assert runtime._coordinator.active_count == 1
            queued = runner.session_repository.get(formal.run_id)
            queued_sessions.append(queued)
            assert queued.run_id == formal.run_id and queued.root_event_id == event.event_id
            assert queued.pending is None
            assert queued.safe_boundary_checkpoint.reason == "direct_user_interaction"
            assert queued.active_elapsed_seconds > (queued_sessions[boundary - 1].active_elapsed_seconds if boundary else 0)
            tool_messages = {message.tool_call_id for message in queued.transcript if message.role == "tool"}
            assert "settled-stage" in tool_messages
            assert ("selected-ledger-write" in tool_messages) == with_ledger
            direct_index = 2 if boundary == 0 else 5
            direct_rendered = _render(invocations[direct_index][2])
            assert ordinary_note in direct_rendered
            assert ledger_goal not in direct_rendered and ledger_evidence not in direct_rendered
            assert stage_summary not in direct_rendered
            direct_ref = state.logical_work_threads.thread_for_run(direct.run_id).ref
            assert direct_ref != formal_ref
            assert not notebook.list_tasks(ThreadLedgerRef(direct_ref.thread_id, direct_ref.generation))
            assert store.load_formal_task_state(str(formal.run_id))["binding"] == frozen_binding
            record = state.run_repository.get(formal.run_id)
            assert record.root_event.session == event.session
            assert record.execution_generation is None
            assert queued.last_generation == runtime.generation
            release_direct[boundary].set()
            wait_until(lambda: runtime.get_run(direct.run_id).status == HubRunStatus.COMPLETED)
            response = runtime.get_response(timeout=2)
            assert response.run_id == direct.run_id and response.items[0].text == f"direct reply {boundary + 1}"

        wait_until(lambda: runtime.get_run(formal.run_id).status == HubRunStatus.COMPLETED)
        response = runtime.get_response(timeout=2)
        assert response.run_id == formal.run_id
        assert len(response.items) == 1 and isinstance(response.items[0], ResponseFormalTaskTerminalItem)
        assert response.items[0].beichen_run_id == formal.run_id
        assert len(invocations) == len(outputs) == len(gateway.requests) == 8
        assert [item[0] for item in invocations] == [
            formal.run_id, formal.run_id, direct_runs[0], formal.run_id,
            formal.run_id, direct_runs[1], formal.run_id, formal.run_id,
        ]
        for index in [0, 1, 3, 4, 6, 7]:
            row = evidence.trace_database.read_one(
                "SELECT snapshot_id FROM model_result_pending WHERE invocation_id = ?", (invocations[index][1],),
            )
            snapshot = evidence.prompt_snapshots.get(row["snapshot_id"])
            assert snapshot.logical_work_thread == formal_ref
            assert snapshot.model_binding.personality_generation == runtime.generation
            assert {item.capability_id for item in snapshot.capability_catalog.capabilities} == _FORMAL_LONG_TASK_CAPABILITIES
            assert any(item.provider_id == "xingshi.notebook.v3" and item.status == "ready" for item in snapshot.context.providers)
            if index in {3, 6, 7}:
                rendered = _render(invocations[index][2])
                assert stage_summary in rendered
                assert (ledger_goal in rendered) == with_ledger
                assert (ledger_evidence in rendered) == with_ledger
                ledger_fragments = [item.fragment for item in snapshot.context.selected
                                    if item.fragment.metadata.get("notebook_segment_kind") == "thread_ledger"]
                if with_ledger:
                    assert len(ledger_fragments) == 1
                    assert ledger_goal in ledger_fragments[0].content and ledger_evidence in ledger_fragments[0].content
                    assert ledger_fragments[0].metadata["logical_work_thread_id"] == formal_ref.thread_id
                    assert ledger_fragments[0].metadata["thread_work_generation"] == formal_ref.generation
                else:
                    assert not ledger_fragments
        for index in [2, 5]:
            row = evidence.trace_database.read_one(
                "SELECT snapshot_id FROM model_result_pending WHERE invocation_id = ?", (invocations[index][1],),
            )
            snapshot = evidence.prompt_snapshots.get(row["snapshot_id"])
            assert snapshot.logical_work_thread != formal_ref
            assert any(ordinary_note in item.fragment.content for item in snapshot.context.selected)
            assert not any(item.fragment.metadata.get("notebook_segment_kind") == "thread_ledger" for item in snapshot.context.selected)
        results = [result for result, _ in runner._capability_executor._recorder.results if result.run_id == formal.run_id]
        assert all(result.status == ToolExecutionStatus.SUCCEEDED for result in results)
        assert [result.provider_call_id for result in results].count("settled-stage") == 1
        assert not any((result.provider_call_id or "").startswith("discarded-before-direct-") for result in results)
        assert [result.provider_call_id for result in results].count("finish-same-task") == 1
        source_result = next(result for result in results if result.provider_call_id == "resumed-frozen-source")
        assert "second memory" in json.dumps(source_result.output)
        review = next(result for result in results if result.provider_call_id == "resumed-staged-review")
        assert stage_summary in json.dumps(review.output)
        foundational = {item.definition.capability_id for item in registrations if item.definition.foundational}
        assert {"xsy.notebook.ledger_write", "xsy.notebook.ledger_query", "xsy.notebook.ledger_clear"} <= foundational
        assert not any(item.definition.foundational for item in provider.load())
        for result in results:
            proof = state.tool_executions.project_evidence(result.execution_id, ToolEvidenceTier.T0)
            grant = proof.content["invocation_grant"]
            assert proof.complete and proof.content["caller_binding"]["origin_kind"] == "model"
            if result.capability_id in foundational:
                assert grant is None
                continue
            assert grant["used_count"] == 1
            assert grant["model_generation"] == runtime.generation
            assert grant["logical_work_thread_id"] == formal_ref.thread_id
            assert grant["logical_work_thread_generation"] == formal_ref.generation
        task_state = store.load_formal_task_state(str(formal.run_id))
        assert task_state["binding"] == frozen_binding
        assert task_state["finish"]["decision"] == "completed"
        assert [item["summary"] for item in task_state["finish"]["proposal"]["events"]] == [stage_summary]
        tasks = notebook.list_tasks(ThreadLedgerRef(formal_ref.thread_id, formal_ref.generation))
        if with_ledger:
            assert len(tasks) == 1 and tasks[0].goal == ledger_goal
            assert tasks[0].confirmed_evidence == (ledger_evidence,)
            assert [result.provider_call_id for result in results].count("selected-ledger-write") == 1
        else:
            assert not tasks and not any((result.capability_id or "").startswith("xsy.notebook.ledger_") for result in results)
        assert not any(result.capability_id == "xsy.notebook.ledger_clear" for result in results)
        assert all(ledger_goal not in field.content and ledger_evidence not in field.content for field in notebook.read_active_notes())
    finally:
        for gate in (*release_formal, *release_direct):
            gate.set()
        with ExitStack() as cleanup:
            for close in (store.close, notebook.stop, state.stop, evidence.stop, journal.stop,
                          information.stop, runner._capability_executor.stop, runtime.stop):
                cleanup.callback(close)
