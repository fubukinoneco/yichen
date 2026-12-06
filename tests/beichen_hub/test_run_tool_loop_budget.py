from __future__ import annotations

import zipfile

import pytest

from core.beichen_hub import (
    CapabilityDefinition, CapabilityRegistration, HubRunStatus, InteractionKind, SameActorConfirmationPolicy,
)
from core.beichen_hub.agent.messages import TOOL_LOOP_REVIEW_PROMPT, compact_transcript
from core.beichen_hub.contracts import HubResponseKind, RunDirectiveKind
from core.beichen_hub.contracts.agent import AgentToolLoopGuard
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.errors import HUB_AGENT_REPEATED_TOOL_CALL, HUB_AGENT_TOOL_LOOP_STALLED
from core.beichen_hub.lifecycle_budget import RunBudgetController
from core.beichen_hub.processor import RunContext
from core.beichen_hub.responsibility.config import ResponsibilityConfig
from core.beichen_hub.responsibility.contracts import BudgetDimension
from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem

from .runtime_factories import interaction_event
from .test_agent_runner import (
    build_runtime, core_admin_message_event, final_output, wait_until,
)
from .test_conversation_file_exchange import _provider
from .test_lifecycle_budget import service_for


def _tool_output(label: str, *calls: tuple[str, dict]) -> ChatOutput:
    return ChatOutput(items=[ToolCallOutputItem(tool_call=ToolCall(
        call_id=f"{label}-{index}", name=name, arguments=arguments,
    )) for index, (name, arguments) in enumerate(calls)])


def _prompt(request) -> str:
    return "\n".join(part.text for part in request.input.messages[0].content if part.text)


def _synthetic_runtime(tmp_path, outputs, *, registrations=()):
    state = service_for(tmp_path / "state", responsibility_config=ResponsibilityConfig(
        initial_model_output_tokens=2_000, renewal_model_output_tokens=2_000,
    ))
    controller = RunBudgetController(state.responsibilities)
    runtime, gateway, recorder, runner, registry = build_runtime(
        tmp_path, outputs, registrations=registrations, budget_controller=controller,
        run_repository=state.run_repository,
    )
    runner._sessions = state.agent_sessions
    return state, runtime, gateway, recorder, runner, registry


def _engineering_registrations(tmp_path, names):
    return tuple(registration for registration in _provider(tmp_path).load()
                 if registration.definition.llm_name in names)


def _direct_test_registrations(monkeypatch, runner):
    # The scoped engineering handlers, admission, and executor are real. The
    # fixture supplies their schemas directly instead of reenacting D2/D3.
    monkeypatch.setattr(runner._prompt_manager, "_project_d0_provider_tools", lambda catalog: catalog)


def _events(recorder, name: str) -> list[dict]:
    return [event for event in recorder.process_events if isinstance(event, dict) and event.get("event") == name]


def _terminal(runtime, run_id: str):
    wait_until(lambda: runtime.get_run(run_id).status in {
        HubRunStatus.COMPLETED, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT,
    })
    return runtime.get_run(run_id)


def test_similar_zip_tools_and_different_arguments_are_not_a_loop(tmp_path, monkeypatch) -> None:
    project = tmp_path / "project"
    project.mkdir()
    with zipfile.ZipFile(project / "broken.zip", "w") as archive:
        archive.writestr("../out.txt", "untrusted")
    search = "engineering_fs_search_paths"
    names = {"engineering_fs_list_zip", "engineering_fs_read_zip_text", "engineering_fs_extract_zip", search}
    registrations = _engineering_registrations(project, names)
    outputs = [
        _tool_output(f"round-{index}", (tool, {"path": "broken.zip", **args}),
                     (search, {"pattern": pattern, "limit": index + 1}))
        for index, (tool, args, pattern) in enumerate([
            ("engineering_fs_list_zip", {}, "*.zip"),
            ("engineering_fs_read_zip_text", {"member": "out.txt"}, "broken.zip"),
            ("engineering_fs_extract_zip", {"destination": "expanded"}, "*.zip"),
            ("engineering_fs_list_zip", {"offset": 200}, "broken.zip"),
        ])
    ]
    state, runtime, gateway, recorder, runner, _ = _synthetic_runtime(
        tmp_path, [*outputs, final_output("The invalid archive was not unpacked.")], registrations=registrations,
    )
    _direct_test_registrations(monkeypatch, runner)
    state.start()
    runtime.start()
    try:
        run_id = runtime.submit_event(core_admin_message_event("loop:archive")).run_id
        terminal = _terminal(runtime, run_id)
        assert terminal.status == HubRunStatus.COMPLETED
        assert runtime.get_response(timeout=1).kind == HubResponseKind.FINAL
        assert len(gateway.requests) == 5
        assert not (project / "expanded").exists()
        assert [result.status.value for result, _ in recorder.results] == ["failed", "succeeded"] * 4
        account = state.responsibilities.get_standalone_run_budget(run_id)
        assert account.consumed[BudgetDimension.TOOL_CALLS] == 8
        assert account.consumed[BudgetDimension.MODEL_INVOCATIONS] == 5
        assert not account.reserved
        assert not _events(recorder, "agent.loop_guard")
        assert _events(recorder, "agent.lifecycle_budget_renewal")
        assert "尚未批准" in _prompt(gateway.requests[0])
    finally:
        runtime.stop()
        state.stop()


@pytest.mark.parametrize("corrected", [False, True])
def test_exact_repeat_is_not_executed_and_gets_a_durable_corrective_turn(tmp_path, monkeypatch, corrected) -> None:
    project = tmp_path / "project"
    project.mkdir()
    search = "engineering_fs_search_paths"
    query = (search, {"pattern": "not-found.txt", "limit": 8})
    reordered = (search, {"limit": 8, "pattern": "not-found.txt"})
    other = (search, {"pattern": "other.txt", "limit": 8})
    last_outputs = (
        [_tool_output("corrected", other), final_output("Checked the other target.")]
        if corrected else [_tool_output("ignored-review", query)]
    )
    state, runtime, gateway, recorder, runner, _ = _synthetic_runtime(
        tmp_path, [
            _tool_output("first", query), _tool_output("repeat", reordered),
            _tool_output("blocked", query), *last_outputs,
        ],
        registrations=_engineering_registrations(project, {search}),
    )
    _direct_test_registrations(monkeypatch, runner)
    invoke = gateway.invoke

    def observe_recovery(request, *, run_id, **kwargs):
        if len(gateway.requests) == 3:
            saved = state.agent_sessions.get(run_id)
            assert saved.transcript[-1].content[0].text == TOOL_LOOP_REVIEW_PROMPT
            assert any(item.reviewed for item in saved.tool_loop_guard.observations.values())
            assistant, result, prompt = request.input.messages[-3:]
            assert assistant.tool_calls[0].call_id == result.tool_call_id == "blocked-0"
            assert result.role == "tool" and "not_started" in result.content[0].text
            assert prompt.role == "user" and prompt.content[0].text == TOOL_LOOP_REVIEW_PROMPT
            compacted = compact_transcript(saved.transcript, max_tokens=512, max_bytes=1536, target_ratio=0.75)
            assert compacted.removed_messages and compacted.messages[-3:] == [assistant, result, prompt]
        return invoke(request, run_id=run_id, **kwargs)

    monkeypatch.setattr(gateway, "invoke", observe_recovery)
    state.start()
    runtime.start()
    try:
        run_id = runtime.submit_event(core_admin_message_event("loop:exact")).run_id
        terminal = _terminal(runtime, run_id)
        response = runtime.get_response(timeout=1)
        assert [result.error_code for result, _ in recorder.results] == [
            None, None, HUB_AGENT_REPEATED_TOOL_CALL,
            None if corrected else HUB_AGENT_REPEATED_TOOL_CALL,
        ]
        assert len(gateway.requests) == (5 if corrected else 4)
        outcomes = [event["outcome"] for event in _events(recorder, "agent.loop_guard")]
        if corrected:
            assert terminal.status == HubRunStatus.COMPLETED
            assert response.items[0].text == "Checked the other target."
            assert outcomes == ["review_requested"]
        else:
            assert terminal.status == HubRunStatus.FAILED
            assert response.items[0].code == HUB_AGENT_TOOL_LOOP_STALLED
            assert outcomes == ["review_requested", "stopped"]
    finally:
        runtime.stop()
        state.stop()


def test_real_pages_new_same_path_content_and_unknown_work_are_not_stalls(tmp_path, monkeypatch) -> None:
    project = tmp_path / "project"
    project.mkdir()
    source = project / "source.txt"
    source.write_bytes(b"same\r\nsame\r\nsame\r\nsame\r\nsame\r\n")
    read = "engineering_fs_read_text"
    search = "engineering_fs_search_paths"

    class PendingPoll:
        calls = 0

        def execute(self, arguments, context):
            self.calls += 1
            if self.calls == 2:
                source.write_bytes(b"changed\r\nsame\r\nsame\r\nsame\r\nsame\r\n")
            return {"state": "pending", "task_ref": "original", "retry_after_seconds": 1}

    poll = PendingPoll()
    poll_definition = CapabilityDefinition(capability_id="fixture.poll", llm_name="fixture_poll",
                                           description="Read the original task status.",
                                           input_schema={"type": "object"})
    calls = [_tool_output(f"page-{i}", (read, {"path": "source.txt", "start_line": i, "max_lines": 1}))
             for i in range(1, 6)]
    calls.extend(_tool_output(f"poll-{i}", (search, {"pattern": "*.txt"}), ("fixture_poll", {})) for i in range(5))
    calls.append(_tool_output("changed", (read, {"path": "source.txt", "start_line": 1, "max_lines": 1})))
    registrations = (*_engineering_registrations(project, {read, search}), CapabilityRegistration(
        definition=poll_definition, handler=poll,
    ))
    state, runtime, gateway, recorder, runner, _ = _synthetic_runtime(
        tmp_path, [*calls, final_output("Checked all pages and the changed first page.")], registrations=registrations,
    )
    _direct_test_registrations(monkeypatch, runner)
    state.start()
    runtime.start()
    try:
        run_id = runtime.submit_event(core_admin_message_event("loop:pages")).run_id
        assert _terminal(runtime, run_id).status == HubRunStatus.COMPLETED
        assert runtime.get_response(timeout=1).kind == HubResponseKind.FINAL
        assert len(gateway.requests) == len(calls) + 1
        assert poll.calls == 5
        assert all(result.error_code is None for result, _ in recorder.results if result.llm_name == "fixture_poll")
        assert [event["outcome"] for event in _events(recorder, "agent.loop_guard")] == ["review_requested"] * 3
        assert _events(recorder, "agent.lifecycle_budget_renewal")
        assert any(result.output.get("content") == "changed\r\n" for result, _ in recorder.results), [
            (result.status, result.error_code, result.output) for result, _ in recorder.results if result.llm_name == read
        ]
    finally:
        runtime.stop()
        state.stop()


def test_typed_user_answer_restarts_repeat_evidence(tmp_path, monkeypatch) -> None:
    project = tmp_path / "project"
    project.mkdir()
    search = "engineering_fs_search_paths"
    query = (search, {"pattern": "not-found.txt"})
    outputs = [
        _tool_output("first", query), _tool_output("repeat", query),
        _tool_output("wait", ("beichen_request_input", {"prompt": "Which file?"})),
        _tool_output("same-goal", query), _tool_output("same-goal-last", query),
        final_output("Clarified request completed."),
        _tool_output("new", query), _tool_output("new-repeat", query),
        final_output("New request completed."),
    ]
    state, runtime, gateway, recorder, runner, _ = _synthetic_runtime(
        tmp_path, outputs, registrations=_engineering_registrations(project, {search}),
    )
    _direct_test_registrations(monkeypatch, runner)
    state.start()
    runtime.start()
    try:
        first_id = runtime.submit_event(core_admin_message_event("loop:old")).run_id
        wait_until(lambda: runtime.get_run(first_id).status == HubRunStatus.WAITING_FOR_INPUT)
        waiting = runtime.get_run(first_id)
        prompt = runtime.get_response(timeout=1)
        assert prompt.run_id == first_id
        pending = waiting.pending_interaction
        assert pending is not None
        assert any(item.matches == 2 for item in state.agent_sessions.get(first_id).tool_loop_guard.observations.values())
        resumed = runtime.submit_event(interaction_event(
            "loop:exact-input", run_id=first_id, interaction_id=pending.interaction_id,
            interaction_kind=InteractionKind.INPUT,
        ))
        assert resumed.run_id == first_id
        assert _terminal(runtime, first_id).status == HubRunStatus.COMPLETED
        assert len(gateway.requests) == 6
        assert runtime.get_response(timeout=1).items[0].text == "Clarified request completed."

        second_id = runtime.submit_event(core_admin_message_event("loop:new", text="New objective")).run_id
        assert second_id != first_id
        assert _terminal(runtime, second_id).status == HubRunStatus.COMPLETED
        assert runtime.get_response(timeout=1).items[0].text == "New request completed."
        assert not _events(recorder, "agent.loop_guard")
    finally:
        runtime.stop()
        state.stop()


def test_a_different_empty_query_is_not_a_proven_repeat(tmp_path, monkeypatch) -> None:
    project = tmp_path / "project"
    project.mkdir()
    search = "engineering_fs_search_paths"
    calls = [_tool_output(f"query-{i}", (search, {"pattern": f"missing-{i}.txt"})) for i in range(6)]
    state, runtime, gateway, recorder, runner, _ = _synthetic_runtime(
        tmp_path, [*calls, final_output("Checked distinct candidate names.")],
        registrations=_engineering_registrations(project, {search}),
    )
    _direct_test_registrations(monkeypatch, runner)
    state.start()
    runtime.start()
    try:
        run_id = runtime.submit_event(core_admin_message_event("loop:separate-scopes")).run_id
        assert _terminal(runtime, run_id).status == HubRunStatus.COMPLETED
        assert len(gateway.requests) == len(calls) + 1
        assert not _events(recorder, "agent.loop_guard")
        assert all(result.output["matches"] == [] for result, _ in recorder.results)
    finally:
        runtime.stop()
        state.stop()


def test_same_path_handoff_does_not_carry_old_loop_counter(tmp_path, monkeypatch) -> None:
    project = tmp_path / "project"
    project.mkdir()
    search = "engineering_fs_search_paths"
    query = (search, {"pattern": "same-source.txt"})
    state, runtime, gateway, recorder, runner, _ = _synthetic_runtime(
        tmp_path, [*[_tool_output(f"old-{i}", query) for i in range(4)],
                   _tool_output("new-query", query), final_output("New request done.")],
        registrations=_engineering_registrations(project, {search}),
    )
    _direct_test_registrations(monkeypatch, runner)
    original = gateway.invoke
    later = []

    def enqueue_new_request(*args, **kwargs):
        if len(gateway.requests) == 3:
            later.append(runtime.submit_event(core_admin_message_event("loop:new-goal", text="Check another objective")))
        return original(*args, **kwargs)

    monkeypatch.setattr(gateway, "invoke", enqueue_new_request)
    state.start()
    runtime.start()
    try:
        first = runtime.submit_event(core_admin_message_event("loop:pre-handoff"))
        assert _terminal(runtime, first.run_id).completion_reason == "later_same_path_input"
        assert _terminal(runtime, later[0].run_id).status == HubRunStatus.COMPLETED
        assert runtime.get_response(timeout=1).items[0].text == "New request done."
        assert len(recorder.results) == 4
        assert [event["outcome"] for event in _events(recorder, "agent.loop_guard")] == ["review_requested"]
        assert "同路径先前上下文只是历史" in _prompt(gateway.requests[4])
    finally:
        runtime.stop()
        state.stop()


def test_persisted_stop_recovery_does_not_make_another_model_call(tmp_path, monkeypatch) -> None:
    state, _, gateway, _, runner, _ = _synthetic_runtime(tmp_path, [])
    state.start()
    try:
        event = core_admin_message_event("loop:recover-stop")
        submitted = state.run_repository.register_event(
            event, scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        lease = state.agent_sessions.acquire(run_id=submitted.run_id, root_event_id=event.event_id, generation=1)
        state.agent_sessions.save(lease, lease.session.model_copy(update={
            "tool_loop_guard": AgentToolLoopGuard(repeated_windows=3, last_reason="repeated_result", stopped=True),
        }))
        state.agent_sessions.release(lease)
        context = RunContext(
            run_state=state.run_repository.get(submitted.run_id).state,
            root_event=event, trigger_event=event, generation=2,
            _advance_phase=lambda *_args: None, _publish=lambda *_args: None, _is_cancelled=lambda: False,
        )

        def unexpected(*args, **kwargs):
            raise AssertionError("recovery cannot authorize another operation")

        monkeypatch.setattr(runner._budget_controller, "ensure_segment", unexpected)
        directive = runner.process(context)
        assert directive.kind == RunDirectiveKind.FAIL
        assert directive.failure_code == HUB_AGENT_TOOL_LOOP_STALLED
        assert not gateway.requests
    finally:
        state.stop()
