from __future__ import annotations

import threading

import pytest

from core.beichen_hub import (
    BeichenHubRuntime, HubRunStatus, HubRuntimeConfig, RunDirective, RunDirectiveKind,
)
from core.beichen_hub.agent.messages import discard_unexecuted_tail_calls
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.llm_core import ChatMessage, ContentPart, ToolCall

from .runtime_factories import message_event
from .test_logical_work_threads import _RecordingLedger, _state_service, _wait_until
from .test_agent_runner import (
    CountingHandler, build_runtime, capability, core_admin_message_event, final_output,
)
from core.llm_core import ChatOutput, TextOutputItem, ToolCallOutputItem


def test_handoff_discards_only_tail_calls_preserving_published_body_and_source():
    complete = ChatMessage(role="user", content=[ContentPart(type="text", text="prior")])
    pending = ChatMessage(
        role="assistant",
        content=[ContentPart(type="text", text="Published complete natural language.")],
        tool_calls=[ToolCall(call_id="pending", name="unused", arguments={})],
        context_source_information_id="response-published",
    )
    retained = discard_unexecuted_tail_calls([complete, pending])
    assert retained[0] == complete
    assert retained[1].content == pending.content
    assert retained[1].context_source_information_id == "response-published"
    assert retained[1].tool_calls == []
    assert pending.tool_calls
    assert discard_unexecuted_tail_calls([
        complete, pending.model_copy(update={"content": []}),
    ]) == [complete]


def test_published_mixed_body_survives_real_runner_handoff_without_stale_tool(tmp_path, monkeypatch):
    handler = CountingHandler("stale")
    body = "Published before the tool; keep this whole sentence in memory."
    runtime, gateway, _, runner, _ = build_runtime(
        tmp_path,
        [ChatOutput(items=[
            TextOutputItem(text=body),
            ToolCallOutputItem(tool_call=ToolCall(call_id="never-execute", name="test_echo", arguments={"value": 1})),
        ]), final_output("Updated answer after the interruption.")],
        registrations=(capability("test.echo", "test_echo", handler),),
    )
    submitted = []
    original = runner._tool_context

    def insert_after_publication(*args, **kwargs):
        if not submitted:
            submitted.append(runtime.submit_event(core_admin_message_event("interactive:after-publication", text="New instruction")))
        return original(*args, **kwargs)

    monkeypatch.setattr(runner, "_tool_context", insert_after_publication)
    runtime.start()
    try:
        first = runtime.submit_event(core_admin_message_event("interactive:before-publication"))
        _wait_until(lambda: bool(submitted) and runtime.get_run(submitted[0].run_id).status == HubRunStatus.COMPLETED)
        assert handler.calls == 0
        assert runtime.get_run(first.run_id).completion_reason == "later_same_path_input"
        published = runtime.get_response(timeout=1)
        final = runtime.get_response(timeout=1)
        assert published.run_id == first.run_id and published.items[0].text == body
        assert final.run_id == submitted[0].run_id
        retained = next(message for message in gateway.requests[1].input.messages if message.role == "assistant" and any(part.text == body for part in message.content))
        assert retained.context_source_information_id == published.response_id
        # The executor returned a safe-boundary receipt without dispatching the
        # call. Keep that completed protocol pair rather than erase its result.
        assert any(
            message.role == "tool" and message.tool_call_id == "never-execute"
            for message in gateway.requests[1].input.messages
        )
        assert len(gateway.requests) == 2
    finally:
        runtime.stop()


@pytest.mark.parametrize("silent_policy", ["no_reply", "silent_task"])
def test_record_only_input_does_not_block_handoff_or_allow_other_path_to_overtake(
    tmp_path, silent_policy,
):
    state = _state_service(tmp_path)
    state.start()
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    started = threading.Event()
    release = threading.Event()
    order = []
    refs = {}
    events = {name: message_event(f"interactive:{name}", session_id=("other" if name == "D" else "same")) for name in "ABCD"}
    events["B"] = events["B"].model_copy(update={
        "execution": None,
        "reply_target": None,
        "direct_user_interaction": False,
        "source": events["B"].source.model_copy(update={"metadata": {"reply_policy": silent_policy}}),
    })

    class Processor:
        def process(self, context):
            name = next(name for name, event in events.items() if event.event_id == context.root_event.event_id)
            order.append(name)
            refs[name] = context.logical_work_thread
            if name == "A":
                started.set()
                assert release.wait(timeout=3)
                target = context.next_later_input()
                assert target is not None and target[1] == events["C"].event_id
                context.inherit_later_input_work_thread(target[0])
                assert state.logical_work_threads.queued_handoff_paths() == {scheduling_key_for_event(events["A"])}
                return RunDirective(kind=RunDirectiveKind.COMPLETE, safe_boundary_reason="later_same_path_input")
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    runtime = BeichenHubRuntime(
        processor=Processor(), repository=state.run_repository,
        logical_work_threads=state.logical_work_threads,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005),
    )
    runtime.start()
    try:
        results = {"A": runtime.submit_event(events["A"])}
        assert started.wait(timeout=3)
        # D is deliberately ahead of the silent same-path head in normal rotation.
        for name in "DBC":
            results[name] = runtime.submit_event(events[name])
        release.set()
        _wait_until(lambda: all(runtime.get_run(result.run_id).status == HubRunStatus.COMPLETED for result in results.values()))
        assert order == list("ABCD")
        assert refs["B"] is None
        assert refs["A"] == refs["C"]
        assert refs["D"] != refs["A"]
        assert runtime.get_run(results["A"].run_id).completion_reason == "later_same_path_input"
        assert state.logical_work_threads.queued_handoff_paths() == set()
    finally:
        release.set()
        runtime.stop()
        state.stop()


@pytest.mark.parametrize(
    "background,incoming_silent,expected",
    [(False, False, None), (True, True, None), (True, False, "direct_user_interaction")],
)
def test_cross_path_direct_priority_only_interrupts_background_with_replying_input(
    background, incoming_silent, expected,
):
    started, release = threading.Event(), threading.Event()
    reasons = []
    first = message_event("priority:current", session_id="current")
    if background:
        first = first.model_copy(update={"reply_target": None})
    else:
        first = first.model_copy(update={"source": first.source.model_copy(update={"metadata": {"reply_policy": "should_reply"}})})
    incoming = message_event("priority:incoming", session_id="other").model_copy(update={"direct_user_interaction": True})
    if incoming_silent:
        incoming = incoming.model_copy(update={
            "execution": None, "reply_target": None,
            "source": incoming.source.model_copy(update={"metadata": {"reply_policy": "no_reply"}}),
        })

    class Processor:
        def process(self, context):
            if context.root_event.event_id == first.event_id:
                started.set()
                assert release.wait(timeout=3)
                reasons.append(context.safe_boundary_reason())
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    runtime = BeichenHubRuntime(processor=Processor(), config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005))
    runtime.start()
    try:
        current = runtime.submit_event(first)
        assert started.wait(timeout=3)
        later = runtime.submit_event(incoming)
        release.set()
        _wait_until(lambda: runtime.get_run(later.run_id).status == HubRunStatus.COMPLETED)
        assert runtime.get_run(current.run_id).status == HubRunStatus.COMPLETED
        assert reasons == [expected]
    finally:
        release.set()
        runtime.stop()


@pytest.mark.parametrize("callback,policy", [(False, "no_reply"), (True, "no_reply"), (True, "should_reply")])
def test_private_callback_keeps_its_fifo_turn_but_record_only_input_does_not_block_handoff(callback, policy):
    from core.beichen_hub.agent_tasks.event_factory import AgentTaskFeedback, AgentTaskFeedbackStatus, build_agent_task_feedback_event

    started, release = threading.Event(), threading.Event()
    selected = []
    first = message_event("selection:current", session_id="same").model_copy(update={"direct_user_interaction": True})
    ordinary = message_event("selection:silent", session_id="same")
    newest = message_event("selection:next-user", session_id="same").model_copy(update={"direct_user_interaction": True})
    if callback:
        later = build_agent_task_feedback_event(
            AgentTaskFeedback(task_id="child", task_name="child", task_summary="compute", status=AgentTaskFeedbackStatus.COMPLETED, result_summary="5"),
            context_event=ordinary,
            execution=ordinary.execution,
        )
    else:
        later = ordinary.model_copy(update={"execution": None, "reply_target": None})
    later = later.model_copy(update={"source": later.source.model_copy(update={"metadata": {**later.source.metadata, "reply_policy": policy}})})

    class Processor:
        def process(self, context):
            if context.root_event.event_id == first.event_id:
                started.set()
                assert release.wait(timeout=3)
            selected.append((context.root_event.event_id, context.next_later_input(), context.safe_boundary_reason()))
            return RunDirective(kind=RunDirectiveKind.COMPLETE)

    runtime = BeichenHubRuntime(processor=Processor(), config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005))
    runtime.start()
    try:
        runtime.submit_event(first)
        assert started.wait(timeout=3)
        runtime.submit_event(later)
        result = runtime.submit_event(newest)
        release.set()
        _wait_until(lambda: runtime.get_run(result.run_id).status == HubRunStatus.COMPLETED)
        assert [row[0] for row in selected] == [first.event_id, later.event_id, newest.event_id]
        target = ((result.run_id, newest.event_id), "later_same_path_input")
        assert selected[0][1:] == ((None, None) if callback else target)
        if callback:
            # Do not put callback instructions or replies into the following user run.
            assert selected[1][1:] == (None, None)
    finally:
        release.set()
        runtime.stop()
