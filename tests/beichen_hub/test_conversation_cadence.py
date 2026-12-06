from __future__ import annotations

from queue import Empty

import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    AgentConfig,
    AgentPendingInput,
    AgentSession,
    HubRunStatus,
    InteractionKind,
    RuntimeStateConfig,
    RuntimeStateService,
)
from core.beichen_hub.agent import runner as runner_module
from core.beichen_hub.agent.config import AgentConfigStore
from core.beichen_hub.contracts import (
    HubResponseKind,
    OutputVisibility,
    StatusMessageItem,
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from core.llm_core import (
    ChatOutput,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    ReasoningOutputItem,
    TextOutputItem,
    ToolCall,
    ToolCallOutputItem,
)

from .runtime_factories import interaction_event
from .test_agent_runner import (
    CountingHandler,
    FakeGateway,
    build_runtime,
    capability,
    core_admin_message_event,
    final_output,
    wait_until,
)


def _has_hint(snapshot):
    return any("runtime:conversation_cadence" in module.sources for module in snapshot.modules)


def _streaks(session):
    return session.silent_tool_rounds, session.consecutive_public_progress_rounds


class _CadenceGateway(FakeGateway):
    def __init__(self, outputs, artifact_batches=None):
        super().__init__(outputs, artifact_batches)
        self.dispatched = []

    def invoke(self, request, *, run_id, invocation_id, cancellation_check):
        session = self.runner.session_repository.get(run_id)
        snapshot = self.runner._prompt_manager.snapshot_repository.get_for_invocation(
            invocation_id
        )
        assert snapshot is not None
        assert request.input.messages[0].content[0].text == snapshot.system_prompt
        self.dispatched.append((session, snapshot))
        return super().invoke(
            request,
            run_id=run_id,
            invocation_id=invocation_id,
            cancellation_check=cancellation_check,
        )


def _runtime(tmp_path, outputs, *, artifact_batches=None, **kwargs):
    gateway = _CadenceGateway(outputs, artifact_batches)
    echo = CountingHandler("echo")
    runtime, _, _, runner, _ = build_runtime(
        tmp_path,
        [],
        gateway_override=gateway,
        registrations=(capability("test.echo", "test_echo", echo),),
        **kwargs,
    )
    gateway.runner = runner
    return runtime, gateway, echo


def _tool_round(round_number, *texts, calls=1, wait=False):
    return ChatOutput(items=[
        ReasoningOutputItem(text="Internal reasoning is not public progress."),
        *(TextOutputItem(text=part) for part in texts),
        *(
            ToolCallOutputItem(tool_call=ToolCall(
                call_id=f"cadence-{round_number}-{index}",
                name="beichen_request_input" if wait else "test_echo",
                arguments={"prompt": "Which file?"} if wait else {
                    "value": round_number * 10 + index,
                },
            ))
            for index in range(calls)
        ),
    ])


def _responses(runtime):
    result = []
    while True:
        try:
            result.append(runtime.get_response_nowait())
        except Empty:
            return result


def _wait_for(runtime, run_id, expected):
    wait_until(lambda: runtime.get_run(run_id).status in (
        expected, HubRunStatus.FAILED, HubRunStatus.TIMED_OUT,
    ), timeout=15)
    assert runtime.get_run(run_id).status == expected, runtime.get_run(run_id)


@pytest.mark.parametrize(
    ("public", "rounds", "crossing", "hint_text"),
    [
        (False, 22, 21, "本 Run 此前已发起 21 次模型调用；最近连续 21 个工具轮没有发表公开正文。"),
        (True, 4, 3, "没有新的用户输入，你已连续 3 个工具轮在执行前发表了公开正文。"),
    ],
)
def test_cadence_crosses_once_per_streak_without_changing_outbound_text(
    tmp_path, public, rounds, crossing, hint_text,
):
    # Multiple tool calls and multiple prose segments are still just one round.
    texts = [[f"Found {i}", f"Checking {i}"] if public else [] for i in range(rounds)]
    runtime, gateway, echo = _runtime(
        tmp_path,
        [_tool_round(i, *parts, calls=2) for i, parts in enumerate(texts)]
        + [final_output("finished")],
    )
    runtime.start()
    try:
        run_id = runtime.submit_event(core_admin_message_event("cadence:boundary")).run_id
        _wait_for(runtime, run_id, HubRunStatus.COMPLETED)
        assert echo.calls == 2 * rounds
        assert len(gateway.dispatched) == rounds + 1
        for completed_rounds, (session, snapshot) in enumerate(gateway.dispatched):
            expected = (0, completed_rounds) if public else (completed_rounds, 0)
            assert _streaks(session) == expected
            assert session.model_invocation_count == completed_rounds + 1
            assert session.tool_call_count == 2 * completed_rounds
            assert session.pending_cadence_hint is None
            assert _has_hint(snapshot) is (completed_rounds == crossing)
            assert (hint_text in snapshot.system_prompt) is (completed_rounds == crossing)
        assert [
            item.text for response in _responses(runtime)
            for item in response.items if item.kind == "text"
        ] == [text for parts in texts for text in parts] + ["finished"]
    finally:
        runtime.stop()


def test_cadence_requires_committed_nonblank_model_progress_prose(tmp_path, monkeypatch):
    artifact_path = tmp_path / "provider-note.txt"
    artifact_path.write_text("attachment, not prose", encoding="utf-8")
    artifact = MediaAsset(
        asset_id="cadence-artifact",
        media_type="file",
        filename=artifact_path.name,
        sources=[MediaSource(
            kind=MediaSourceType.LOCAL_PATH,
            value=str(artifact_path),
            mime_type="text/plain",
            temporary=True,
        )],
    )
    runtime, gateway, _ = _runtime(
        tmp_path,
        [
            _tool_round(1, "Prose with attachment"),
            _tool_round(2),
            _tool_round(3, "   "),
            _tool_round(4),
            _tool_round(5, "Not committed"),
            _tool_round(6, "Public again"),
            final_output("finished"),
        ],
        artifact_batches=[[artifact], [artifact]],
    )
    adapt = runner_module.adapt_chat_invocation
    publish = runtime._publish_response

    def with_public_status(invocation):
        result = adapt(invocation)
        if any(getattr(item, "provider_call_id", None) == "cadence-4-0" for item in result.items):
            return result.model_copy(update={"items": [
                StatusMessageItem(content="Public status", visibility=OutputVisibility.PUBLIC),
                *result.items,
            ]})
        return result

    def suppress_one_publication(run_id, trigger, kind, items, metadata, emission_key, **kwargs):
        if kind == HubResponseKind.PROGRESS and any(
            item.kind == "text" and item.text == "Not committed" for item in items
        ):
            return None
        return publish(run_id, trigger, kind, items, metadata, emission_key, **kwargs)

    monkeypatch.setattr(runner_module, "adapt_chat_invocation", with_public_status)
    monkeypatch.setattr(runtime, "_publish_response", suppress_one_publication)
    runtime.start()
    try:
        run_id = runtime.submit_event(core_admin_message_event("cadence:classification")).run_id
        _wait_for(runtime, run_id, HubRunStatus.COMPLETED)
        assert [_streaks(session) for session, _ in gateway.dispatched] == [
            (0, 0), (0, 1), (1, 0), (2, 0), (3, 0), (4, 0), (0, 1),
        ]
        assert not any(_has_hint(snapshot) for _, snapshot in gateway.dispatched)
        items = [item for response in _responses(runtime) for item in response.items]
        assert sum(item.kind == "attachment" for item in items) == 2
        assert any(item.kind == "status" and item.text == "Public status" for item in items)
        assert [item.text for item in items if item.kind == "text" and item.text.strip()] == [
            "Prose with attachment", "Public again", "finished",
        ]
    finally:
        runtime.stop()


@pytest.mark.parametrize("public", [False, True])
def test_sqlite_reopen_and_matching_same_run_input_apply_only_the_due_hint(tmp_path, public):
    # Reduce the silence threshold here; the default threshold is exercised above.
    agent_config = AgentConfig(max_active_seconds=30, silent_tool_round_notice_threshold=1)
    state_config = RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    round_count = 3 if public else 2
    due_hint = "frequent_progress" if public else "long_silence"
    root = core_admin_message_event("cadence:recover")

    def tool_round(i, *, wait=False):
        return _tool_round(i, *([f"Progress {i}"] if public else []), wait=wait)

    def open_runtime(outputs):
        state = RuntimeStateService(config=state_config)
        state.start()
        try:
            runtime, gateway, _ = _runtime(
                tmp_path, outputs, agent_config=agent_config,
                run_repository=state.run_repository,
                session_repository=state.agent_sessions,
                tool_execution_repository=state.tool_executions,
            )
            runtime.start()
        except BaseException:
            state.stop()
            raise
        return state, runtime, gateway

    state, runtime, gateway = open_runtime(
        [tool_round(i) for i in range(round_count - 1)]
        + [tool_round(round_count - 1, wait=True)]
    )
    try:
        run_id = runtime.submit_event(root).run_id
        _wait_for(runtime, run_id, HubRunStatus.WAITING_FOR_INPUT)
        pending = state.agent_sessions.get(run_id)
        assert isinstance(pending.pending, AgentPendingInput)
        assert pending.pending_cadence_hint == due_hint
        assert len(gateway.dispatched) == round_count
        assert not any(_has_hint(snapshot) for _, snapshot in gateway.dispatched)
        interaction_id = pending.pending.interaction.interaction_id
    finally:
        runtime.stop()
        state.stop()

    continuation_count = 3 if public else 1
    state, runtime, gateway = open_runtime(
        [tool_round(round_count + i) for i in range(continuation_count)]
        + [final_output("resumed")]
    )
    try:
        _wait_for(runtime, run_id, HubRunStatus.WAITING_FOR_INPUT)
        restored = state.agent_sessions.get(run_id)
        assert _streaks(restored) == ((0, 3) if public else (2, 0))
        assert restored.pending_cadence_hint == due_hint
        assert restored.pending == pending.pending
        assert gateway.dispatched == []

        manager = gateway.runner._prompt_manager
        preview = manager.assemble(
            root_event=root,
            trigger_event=root,
            run_id=run_id,
            invocation_id=new_invocation_id(),
            model_invocation_count=restored.model_invocation_count,
            pending_cadence_hint=restored.pending_cadence_hint,
            silent_tool_rounds=restored.silent_tool_rounds,
            consecutive_public_progress_rounds=restored.consecutive_public_progress_rounds,
            persist_snapshot=False,
        )
        assert _has_hint(preview.snapshot)
        assert state.agent_sessions.get(run_id).pending_cadence_hint == due_hint

        runtime.submit_event(interaction_event(
            "cadence:recover:reply",
            run_id=run_id,
            interaction_id=interaction_id,
            interaction_kind=InteractionKind.INPUT,
        ))
        _wait_for(runtime, run_id, HubRunStatus.COMPLETED)
        resumed, snapshot = gateway.dispatched[0]
        assert _streaks(resumed) == ((0, 0) if public else (2, 0))
        assert resumed.pending_cadence_hint is None
        assert resumed.model_invocation_count == round_count + 1
        assert resumed.tool_call_count == round_count
        assert snapshot.run_id == run_id
        assert [i for i, (_, snapshot) in enumerate(gateway.dispatched) if _has_hint(snapshot)] == (
            [3] if public else [0]
        )
        last, _ = gateway.dispatched[-1]
        assert _streaks(last) == ((0, 3) if public else (3, 0))
        assert last.pending_cadence_hint is None
    finally:
        runtime.stop()
        state.stop()


def test_old_session_and_config_without_cadence_fields_remain_readable():
    fields = {"silent_tool_rounds", "consecutive_public_progress_rounds", "pending_cadence_hint"}
    session = AgentSession(
        run_id=new_run_id(),
        root_event_id=new_event_id(),
        model_invocation_count=4,
        tool_call_count=7,
    )
    restored = AgentSession.model_validate_json(session.model_dump_json(exclude=fields))
    assert _streaks(restored) == (0, 0)
    assert restored.pending_cadence_hint is None
    assert restored.model_invocation_count == 4
    assert restored.tool_call_count == 7
    for name in fields - {"pending_cadence_hint"}:
        with pytest.raises(ValidationError, match=name):
            AgentSession.model_validate({**session.model_dump(), name: -1})

    configurable = ("silent_tool_round_notice_threshold", "public_progress_round_notice_threshold")
    config = AgentConfig.model_validate({"tool_progress_notice_threshold": 1})
    assert config.tool_progress_notice_threshold == 1
    assert tuple(getattr(config, key) for key in configurable) == (20, 3)
    assert tuple(getattr(AgentConfigStore().load(), key) for key in configurable) == (20, 3)
    for name in configurable:
        with pytest.raises(ValidationError, match=name):
            AgentConfig.model_validate({name: 0})
