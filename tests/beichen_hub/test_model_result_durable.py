from __future__ import annotations

import json
from contextlib import ExitStack
from datetime import timedelta
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    AgentPendingModelInvocation, HubRunPhase, HubRunState, HubRunStatus, ResponseDeliveryStatus,
    RunDirectiveKind, new_invocation_id, new_response_id, new_run_id, utc_now,
)
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.errors import HUB_AGENT_MODEL_INVOCATION_UNCERTAIN, HubRuntimeError
from core.beichen_hub import RuntimeStateConfig, RuntimeStateService, SameActorConfirmationPolicy
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.lifecycle_budget import BudgetRenewalContext, RunBudgetController
from core.beichen_hub.processor import RunContext
from core.beichen_hub.responsibility.contracts import (
    BudgetDimension, BudgetReservationState, EvidenceReference, new_budget_reservation_id,
)
from core.beichen_hub.responsibility.errors import HUB_RESPONSIBILITY_BUDGET_CONFLICT
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.speech_delivery import submit_speech_failure
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core import ChatOutput, ReasoningOutputItem, TextOutputItem, ToolCall, ToolCallOutputItem, UsageInfo

from .test_agent_runner import CountingHandler, build_runtime, capability, core_admin_message_event


def _fixture(
    tmp_path, *, thought=None, text="answer", reasoning="thought", outputs=None,
    registrations=(), event=None, runtime_state=None, run_state=None, generation=1,
):
    _, gateway, _, runner, registry = build_runtime(
        tmp_path,
        outputs or [ChatOutput(items=[ReasoningOutputItem(text=reasoning), TextOutputItem(text=text)])],
        thought_recorder=thought,
        registrations=registrations,
        budget_controller=RunBudgetController(runtime_state.responsibilities) if runtime_state else None,
    )
    if runtime_state is not None:
        runner._sessions = runtime_state.agent_sessions
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "trace")))
    evidence.start()
    runner._recorder = XingshiRecorder(evidence.trace_repository)
    runner._durable_results_enabled = True
    runner._prompt_manager.snapshot_repository = evidence.prompt_snapshots
    registry.start()
    runner._capability_executor.start()
    event = event or core_admin_message_event("durable-result")
    state = run_state or HubRunState.create(event.event_id).model_copy(update={"status": HubRunStatus.RUNNING, "phase": HubRunPhase.LOADING_CONTEXT})
    deliveries = []
    context = RunContext(
        run_state=state, root_event=event, trigger_event=event, generation=generation,
        _advance_phase=lambda _phase, _invocation: state,
        _publish=lambda kind, items, metadata, key: deliveries.append((kind, items, metadata, key)),
        _is_cancelled=lambda: False,
    )
    return runner, gateway, evidence, context, deliveries


@pytest.mark.parametrize("stage", [
    "unsettled", "settled_unmarked", "reconciled_unmarked", "unknown", "wrong_checkpoint", "wrong_operation",
])
def test_cold_model_result_recovery_settles_only_durable_model_usage(tmp_path, stage):
    event = core_admin_message_event("cold-budget-result")
    invocation_id = new_invocation_id()
    config = RuntimeStateConfig(data_directory=str(tmp_path / "state"))
    actual = {
        BudgetDimension.MODEL_INVOCATIONS: 1,
        BudgetDimension.MODEL_INPUT_TOKENS: 17,
        BudgetDimension.MODEL_OUTPUT_TOKENS: 6,
        BudgetDimension.ACTIVE_MILLISECONDS: 5,
    }
    with ExitStack() as resources:
        state = RuntimeStateService(config=config)
        state.start()
        resources.callback(state.stop)
        submitted = state.run_repository.register_event(
            event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy(),
        )
        run_id = submitted.run_id
        claimed = state.run_repository.claim_for_execution(run_id, generation=1, lease_id="original-run-lease")
        runner, gateway, evidence, context, deliveries = _fixture(
            tmp_path, event=event, runtime_state=state, run_state=claimed.state,
        )
        resources.callback(evidence.stop)
        resources.callback(runner._capability_executor.stop)
        budget = runner._budget_controller
        segment = budget.ensure_segment(run_id)
        reservation = budget.reserve_model_invocation(
            segment, operation_id=new_invocation_id() if stage == "wrong_operation" else invocation_id,
            estimated_input_tokens=32, estimated_output_tokens=32, estimated_active_milliseconds=100,
            renewal=BudgetRenewalContext({}, "synthetic model result", utc_now()),
        ).reservation
        assert reservation is not None
        route, binding = runner._resolve_primary_model(context)
        assembly = runner._prompt_manager.assemble(
            root_event=event, trigger_event=event, run_id=run_id, invocation_id=invocation_id,
            model_binding=binding, runtime_generation=1,
        )
        reference = {"run_id": run_id, "invocation_id": invocation_id, "event_id": event.event_id}
        lease = state.agent_sessions.acquire(run_id=run_id, root_event_id=event.event_id, generation=1)
        state.agent_sessions.save(lease, lease.session.model_copy(update={
            "model_invocation_count": 1, "model_result_recovery_required": True,
            "pending": AgentPendingModelInvocation(
                invocation_id=invocation_id, channel_id=route.channel_id, model_id=route.model_id,
                budget_reservation_id=(new_budget_reservation_id() if stage == "wrong_checkpoint" else reservation.reservation_id),
            ),
        }))
        state.agent_sessions.release(lease)
        request = build_agent_request(root_event=event, run_id=run_id, assembly=assembly, model_route=route)
        invocation = gateway.invoke(request, run_id=run_id, invocation_id=invocation_id, cancellation_check=lambda: False)
        assert len(gateway.requests) == 1 and not deliveries
        if stage != "unknown":
            terminal = invocation.terminal_event.model_copy(update={"usage": UsageInfo(input_tokens=17, output_tokens=6)})
            runner._recorder.persist_model_result(root_event=event, invocation=invocation.model_copy(update={"terminal_event": terminal}), resume={
                "snapshot_id": assembly.snapshot.snapshot_id,
                "work_mode": assembly.work_mode.model_dump(mode="json"),
                "model_binding": binding.model_dump(mode="json"),
                "route": route.model_dump(mode="json"),
                "budget_reservation": reservation.model_dump(mode="json"),
                "estimated_request_tokens": 32, "invocation_active_milliseconds": 5,
                "provider_model_generation": 1,
            })
            stored = runner._recorder.load_model_result(**reference)
            assert stored["completed_children"] == set()
            result_evidence = EvidenceReference(
                owner_module="beichen.xingshi_graph", reference_kind="model.result.terminal_pending",
                reference_id=stored["terminal_trace_id"], version_id=assembly.snapshot.snapshot_id,
                content_sha256=stored["result_sha256"], reader_capability="beichen.xingshi_graph.get_trace",
            )
        if stage == "settled_unmarked":
            budget.settle(reservation, actual=actual)
        elif stage == "reconciled_unmarked":
            budget.mark_uncertain(reservation)
            budget.settle_recovered_model_invocation(
                segment, reservation, invocation_id=invocation_id, actual=actual, evidence=result_evidence,
            )

    with ExitStack() as resources:
        state = RuntimeStateService(config=config)
        state.start()
        resources.callback(state.stop)
        before = state.responsibilities.get_budget_reservation(reservation.reservation_id)
        closed_before_restart = stage in {"settled_unmarked", "reconciled_unmarked"}
        assert before.status == (BudgetReservationState.SETTLED if closed_before_restart else BudgetReservationState.UNCERTAIN)
        assert [record.state.run_id for record in state.run_repository.recover_runnable()] == [run_id]
        claimed = state.run_repository.claim_for_execution(run_id, generation=2, lease_id="cold-run-lease")
        runner, gateway, evidence, context, deliveries = _fixture(
            tmp_path, event=event, runtime_state=state, run_state=claimed.state, generation=2,
        )
        resources.callback(evidence.stop)
        resources.callback(runner._capability_executor.stop)
        resumed = runner.process(context)
        assert not gateway.requests
        after = state.responsibilities.get_budget_reservation(reservation.reservation_id)
        account = state.responsibilities.get_standalone_run_budget(run_id)
        expected_failures = {
            "unknown": HUB_AGENT_MODEL_INVOCATION_UNCERTAIN,
            "wrong_checkpoint": "HUB-AGENT-MODEL-RESULT-CORRUPTED",
            "wrong_operation": HUB_RESPONSIBILITY_BUDGET_CONFLICT,
        }
        if stage in expected_failures:
            assert resumed.kind == RunDirectiveKind.FAIL and resumed.failure_code == expected_failures[stage]
            assert after == before and not deliveries
            assert not account.consumed and account.reserved == reservation.requested
            return

        assert resumed.kind == RunDirectiveKind.COMPLETE, resumed.failure_code
        assert after.status == BudgetReservationState.SETTLED and after.actual == actual
        assert after.reconciliation_reference == (None if stage == "settled_unmarked" else result_evidence)
        if closed_before_restart:
            assert after == before
        assert len(deliveries) == 1
        assert deliveries[0][1][0].text == "answer" and deliveries[0][3] == f"model:{invocation_id}:final"
        closed = runner._recorder.load_model_result(**reference)
        assert closed["status"] == "completed" and "budget" in closed["completed_children"]
        ledger, _ = state.responsibilities.list_budget_ledger(account.account_id)
        assert account.consumed == actual and not account.reserved
        settled = [entry for entry in ledger if entry.entry_kind == "settle"]
        assert len(settled) == len(actual) and {entry.dimension: entry.amount for entry in settled} == actual
        assert len({entry.command_id for entry in settled}) == 1
        assert {entry.reservation_id for entry in settled} == {reservation.reservation_id}
        if after.reconciliation_reference is not None:
            cleanup = evidence.prompt_snapshots.cleanup(retention_days=1, now=utc_now() + timedelta(days=2))
            assert cleanup["deleted_snapshots"] == 1
            trace = evidence.get_trace(after.reconciliation_reference.reference_id)
            assert (trace.run_id, trace.invocation_id, trace.event_id, trace.snapshot_id) == (
                run_id, invocation_id, event.event_id, assembly.snapshot.snapshot_id,
            )
            assert trace.payload == stored["payload"]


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


@pytest.mark.parametrize("tool_first", [False, True])
def test_speech_feedback_replay_preserves_reasoning_without_unowned_thought(tmp_path, monkeypatch, tool_first):
    origin = core_admin_message_event("speech-source")
    reply = SimpleNamespace(response_id=new_response_id(), run_id=new_run_id(), reply_target=origin.reply_target)
    event = submit_speech_failure(SimpleNamespace(
        inspect_response=lambda _: SimpleNamespace(status=ResponseDeliveryStatus.DELIVERED),
        get_run_record=lambda _: SimpleNamespace(root_event=origin, state=SimpleNamespace(status=HubRunStatus.COMPLETED)),
        submit_event=lambda event: event,
    ), reply, "speech.inference_failed")

    class NoInboundExperience:
        calls = 0

        def record_model_thought(self, **_kwargs):
            self.calls += 1
            raise HubRuntimeError("beichen.information_control.not_ready", "No journaled source experience.")

    thought = NoInboundExperience()
    handler = CountingHandler("speech-repair-read")
    reasoning = ReasoningOutputItem(text="Retained feedback reasoning")
    final = ChatOutput(items=[reasoning, TextOutputItem(text="Speech repair note")])
    tool = ChatOutput(items=[reasoning, ToolCallOutputItem(tool_call=ToolCall(
        call_id="speech-repair-call", name="speech_repair_probe", arguments={},
    ))])
    runner, gateway, evidence, context, deliveries = _fixture(
        tmp_path, thought=thought, event=event, outputs=[tool, final] if tool_first else [final],
        registrations=(capability("test.speech_repair_probe", "speech_repair_probe", handler),),
    )
    complete_child = runner._complete_model_result_child
    interrupted = False

    def interrupt_before_thought(context, invocation_id, child):
        nonlocal interrupted
        complete_child(context, invocation_id, child)
        if child == "budget" and not interrupted:
            interrupted = True
            raise HubRuntimeError("TEST-FEEDBACK-INTERRUPTED", "Interrupted after adapting the model result.")

    monkeypatch.setattr(runner, "_complete_model_result_child", interrupt_before_thought)
    try:
        first = runner.process(context)
        assert first.failure_code == "TEST-FEEDBACK-INTERRUPTED"
        assert len(gateway.requests) == 1 and handler.calls == 0 and not deliveries
        session = runner.session_repository.get(context.run_state.run_id)
        assert isinstance(session.pending, AgentPendingModelInvocation)
        result_ids = {"run_id": session.run_id, "invocation_id": session.pending.invocation_id,
                      "event_id": session.root_event_id}
        before = runner._recorder.load_model_result(**result_ids)
        assert before["status"] == "pending" and "thought" not in before["completed_children"]
        evidence.stop()
        evidence.start()

        resumed = runner.process(context)
        assert resumed.kind == RunDirectiveKind.COMPLETE, resumed.failure_code
        assert thought.calls == 0 and handler.calls == int(tool_first)
        assert len(gateway.requests) == 1 + int(tool_first)
        assert len(deliveries) == 1 and deliveries[0][1][0].text == "Speech repair note"
        closed = runner._recorder.load_model_result(**result_ids)
        assert closed["status"] == "completed"
        assert {"thought", "projection"} <= closed["completed_children"]
        assert closed["payload"]["invocation"]["terminal_event"]["data"]["items"][0]["text"] == reasoning.text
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
