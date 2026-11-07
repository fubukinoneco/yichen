from __future__ import annotations

import json
from datetime import timedelta

import pytest

from core.beichen_hub.contracts import AgentPendingModelInvocation, HubRunPhase, HubRunState, HubRunStatus, RunDirectiveKind, utc_now
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub import RuntimeStateConfig, RuntimeStateService, SameActorConfirmationPolicy
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.processor import RunContext
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core import ChatOutput, ReasoningOutputItem, TextOutputItem, ToolCall, ToolCallOutputItem

from .test_agent_runner import CountingHandler, build_runtime, capability, core_admin_message_event


def _fixture(tmp_path, *, thought=None, text="answer", reasoning="thought", outputs=None, registrations=()):
    _, gateway, _, runner, registry = build_runtime(
        tmp_path,
        outputs or [ChatOutput(items=[ReasoningOutputItem(text=reasoning), TextOutputItem(text=text)])],
        thought_recorder=thought,
        registrations=registrations,
    )
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "trace")))
    evidence.start()
    runner._recorder = XingshiRecorder(evidence.trace_repository)
    runner._durable_results_enabled = True
    runner._prompt_manager.snapshot_repository = evidence.prompt_snapshots
    registry.start()
    runner._capability_executor.start()
    event = core_admin_message_event("durable-result")
    state = HubRunState.create(event.event_id).model_copy(update={"status": HubRunStatus.RUNNING, "phase": HubRunPhase.LOADING_CONTEXT})
    deliveries = []
    context = RunContext(
        run_state=state, root_event=event, trigger_event=event, generation=1,
        _advance_phase=lambda _phase, _invocation: state,
        _publish=lambda kind, items, metadata, key: deliveries.append((kind, items, metadata, key)),
        _is_cancelled=lambda: False,
    )
    return runner, gateway, evidence, context, deliveries


def test_required_result_with_missing_checkpoint_fails_closed_without_new_invocation(tmp_path):
    runner, gateway, evidence, context, deliveries = _fixture(tmp_path)
    lease = runner.session_repository.acquire(run_id=context.run_state.run_id, root_event_id=context.root_event.event_id, generation=1)
    saved = runner.session_repository.save(lease, lease.session.model_copy(update={"model_result_recovery_required": True, "pending": None}))
    runner.session_repository.release(lease)
    try:
        result = runner.process(context)
        assert result.kind == RunDirectiveKind.FAIL
        assert result.failure_code == "HUB-AGENT-MODEL-RESULT-CORRUPTED"
        assert gateway.requests == [] and deliveries == []
        retained = runner.session_repository.get(saved.run_id)
        assert retained.model_result_recovery_required and retained.pending is None
        assert runner.session_repository.mark_cleanup_if_unleased(saved.run_id) is False
    finally:
        runner._capability_executor.stop()
        evidence.stop()


def test_complete_terminal_is_durable_before_long_thought_failure_and_replays_without_model(tmp_path) -> None:
    class FailingThought:
        fail = True
        calls = 0

        def record_model_thought(self, **_kwargs):
            self.calls += 1
            if self.fail:
                raise HubRuntimeError("TEST-JOURNAL-FAIL", "Injected thought journal failure.")

    thought = FailingThought()
    answer = "full answer " * 100000
    reasoning = "\u4e2d" * 400000
    runner, gateway, evidence, context, deliveries = _fixture(tmp_path, thought=thought, text=answer, reasoning=reasoning)
    try:
        first = runner.process(context)
        assert first.kind == RunDirectiveKind.FAIL
        assert deliveries == []
        session = runner.session_repository.get(context.run_state.run_id)
        assert isinstance(session.pending, AgentPendingModelInvocation)
        assert session.model_result_recovery_required is True
        assert runner.session_repository.mark_cleanup_if_unleased(session.run_id) is False
        result = runner._recorder.load_model_result(run_id=session.run_id, invocation_id=session.pending.invocation_id, event_id=session.root_event_id)
        raw_items = result["payload"]["invocation"]["terminal_event"]["data"]["items"]
        assert raw_items[0]["text"] == reasoning and raw_items[1]["text"] == answer
        assert "thought" not in result["completed_children"]
        thought.fail = False
        evidence.stop()
        evidence.start()
        second = runner.process(context)
        assert second.kind == RunDirectiveKind.COMPLETE
        assert len(gateway.requests) == 1
        assert len(deliveries) == 1 and deliveries[0][1][0].text == answer
        assert thought.calls == 2
        closed = runner._recorder.load_model_result(run_id=session.run_id, invocation_id=session.pending.invocation_id, event_id=session.root_event_id)
        assert closed["status"] == "completed"
        assert {"adapted_output", "thought", "projection", "provider_deliveries", "budget"} <= closed["completed_children"]
    finally:
        runner._capability_executor.stop()
        evidence.stop()


@pytest.mark.parametrize("damage", ["terminal", "snapshot", "output", "children"])
def test_durable_result_strong_hash_rejects_mutation_without_regeneration(tmp_path, damage) -> None:
    class FailingThought:
        def record_model_thought(self, **_kwargs):
            raise HubRuntimeError("TEST-JOURNAL-FAIL", "Injected failure.")

    runner, gateway, evidence, context, deliveries = _fixture(tmp_path, thought=FailingThought())
    try:
        assert runner.process(context).kind == RunDirectiveKind.FAIL
        index = evidence.trace_database.read_one("SELECT * FROM model_result_pending")
        with evidence.trace_database.transaction() as connection:
            if damage == "children":
                connection.execute("UPDATE model_result_pending SET completed_children_json='[\"thought\",\"projection\"]'")
            else:
                table, key, identity = ("prompt_snapshots", "snapshot_id", index["snapshot_id"]) if damage == "snapshot" else (
                    "trace_records", "trace_record_id", index["terminal_trace_id" if damage == "terminal" else "output_trace_id"],
                )
                connection.execute(f"UPDATE {table} SET payload_codec='json',payload=? WHERE {key}=?", (json.dumps({"changed": True}).encode(), identity))
        failed = runner.process(context)
        assert failed.kind == RunDirectiveKind.FAIL
        assert failed.failure_code == "HUB-AGENT-MODEL-RESULT-CORRUPTED"
        assert len(gateway.requests) == 1 and not deliveries
    finally:
        runner._capability_executor.stop()
        evidence.stop()


def test_pending_snapshot_reference_closure_survives_retention_and_tool_is_not_repeated(tmp_path) -> None:
    class FailingThought:
        fail = True

        def record_model_thought(self, **_kwargs):
            if self.fail:
                raise HubRuntimeError("TEST-JOURNAL-FAIL", "Injected failure.")

    thought = FailingThought()
    handler = CountingHandler("bounded-effect")
    tool = ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(call_id="stable-provider-call", name="bounded_effect", arguments={}))])
    final = ChatOutput(items=[ReasoningOutputItem(text="new thought"), TextOutputItem(text="done")])
    runner, gateway, evidence, context, deliveries = _fixture(tmp_path, thought=thought, outputs=[tool, final], registrations=(capability("test.bounded_effect", "bounded_effect", handler),))
    try:
        assert runner.process(context).kind == RunDirectiveKind.FAIL
        pending = evidence.trace_database.read_one("SELECT * FROM model_result_pending WHERE status='pending'")
        bindings = json.loads(pending["snapshot_bindings_json"])
        assert len(bindings) >= 2 and handler.calls == 1
        cleanup = evidence.prompt_snapshots.cleanup(retention_days=1, now=utc_now() + timedelta(days=20))
        assert cleanup["deleted_snapshots"] == 0
        assert evidence.prompt_snapshots.get(pending["snapshot_id"]).invocation_id == pending["invocation_id"]
        thought.fail = False
        assert runner.process(context).kind == RunDirectiveKind.COMPLETE
        assert handler.calls == 1 and len(gateway.requests) == 2 and len(deliveries) == 1
        cleanup = evidence.prompt_snapshots.cleanup(retention_days=1, now=utc_now() + timedelta(days=20))
        assert cleanup["deleted_snapshots"] == 2
    finally:
        runner._capability_executor.stop()
        evidence.stop()


def test_terminal_persist_failure_is_not_a_success_or_thought_delivery(tmp_path, monkeypatch) -> None:
    class Thought:
        calls = 0

        def record_model_thought(self, **_kwargs):
            self.calls += 1

    thought = Thought()
    runner, gateway, evidence, context, deliveries = _fixture(tmp_path, thought=thought)
    original = evidence.trace_repository.save_model_result
    monkeypatch.setattr(evidence.trace_repository, "save_model_result", lambda *args, **kwargs: (_ for _ in ()).throw(HubRuntimeError("HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED", "Model returned successfully; injected disk failure.")))
    try:
        failure = runner.process(context)
        assert failure.kind == RunDirectiveKind.FAIL
        assert failure.failure_code == "HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED"
        assert thought.calls == 0 and not deliveries
        assert runner.session_repository.get(context.run_state.run_id).model_result_recovery_required
        monkeypatch.setattr(evidence.trace_repository, "save_model_result", original)
        assert runner.process(context).kind == RunDirectiveKind.COMPLETE
        assert thought.calls == 1 and len(gateway.requests) == 1 and len(deliveries) == 1
    finally:
        runner._capability_executor.stop()
        evidence.stop()


def test_sqlite_terminal_cleanup_preserves_pending_recovery_until_durable_handoff(tmp_path) -> None:
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    try:
        event = core_admin_message_event("pending-session")
        submitted = state.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy())
        lease = state.agent_sessions.acquire(run_id=submitted.run_id, root_event_id=event.event_id, generation=1)
        state.agent_sessions.save(lease, lease.session.model_copy(update={"model_result_recovery_required": True}))
        state.agent_sessions.release(lease)
        assert state.agent_sessions.mark_cleanup_if_unleased(submitted.run_id) is False
        state.stop()
        state.start()
        assert state.agent_sessions.get(submitted.run_id).model_result_recovery_required is True
        lease = state.agent_sessions.acquire(run_id=submitted.run_id, root_event_id=event.event_id, generation=2)
        state.agent_sessions.save(lease, lease.session.model_copy(update={"model_result_recovery_required": False}))
        state.agent_sessions.release(lease)
        assert state.agent_sessions.mark_cleanup_if_unleased(submitted.run_id) is True
    finally:
        state.stop()
