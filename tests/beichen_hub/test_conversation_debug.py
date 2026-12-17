from __future__ import annotations

import json
import threading
from copy import deepcopy
from dataclasses import replace
from types import SimpleNamespace

import pytest

from core.beichen_hub.agent import AgentConfig
from core.beichen_hub.application import (
    BeichenApplication,
    ConversationDebugSettings,
    Module01RuntimeRevisionConflict,
    RuntimeHubSettingsStore,
)
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.contracts import (
    AssistantMessageItem,
    EventType,
    HubRunState,
    InteractionKind,
    InteractionResponsePayload,
    ModelNextAction,
    ModelOutput,
    OutputVisibility,
    ToolCallItem,
    TraceCategory,
    TraceRecord,
    new_invocation_id,
    new_wait_id,
)
from core.beichen_hub.conversation_debug import (
    COT_ITEM_MAX_BYTES,
    COT_MESSAGE_MAX_BYTES,
    COT_PAGE_MAX_BYTES,
    project_reasoning_records,
    supplement_history_message,
)
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.beichen_hub.run_repository import RunRecord
from core.beichen_hub.system_event_journal import SystemEventJournal
from core.beichen_hub.sidecar_application import (
    _conversation_history_debug_view,
    _emit_tool_progress,
    _validate_history_query,
)


class _TraceReader:
    def __init__(self, records):
        self.records = records
        self.calls = []

    def trace_for_run(self, run_id, *, limit):
        self.calls.append((run_id, limit))
        return self.records[:limit]


class _Responder:
    def __init__(self):
        self.events = []

    def event(self, kind, payload):
        self.events.append((kind, payload))


def _native_fixture(request_id="request-01"):
    native = NativeInteractionConnector()
    scope = {
        "owner_id": "person-01", "principal_id": "principal-person-01",
        "workspace_id": "workspace-01", "desktop_session_id": "desktop-conversation",
        "desktop_worker_generation": 2,
    }
    information = native.text_information(
        text="private input is not debugging output", channel_id="unused", model_id="unused",
        session_id=scope["desktop_session_id"], workspace_id=scope["workspace_id"],
        actor_id=scope["owner_id"], external_event_id=request_id, trusted_host_scope=scope,
    )
    event = native.bridge.to_inbound_event(information)
    event = event.model_copy(update={
        "source": event.source.model_copy(update={
            "metadata": {**event.source.metadata, "beichen_trusted_host_scope": scope},
        }),
    })
    record = RunRecord(
        state=HubRunState.create(event.event_id), root_event=event,
        trigger_event=event, scheduling_key="native:test",
    )
    return native, record


def _model_trace(record, *, reasoning="provider reasoning", internal=False, calls=None):
    output = ModelOutput(
        invocation_id=new_invocation_id(),
        items=calls or [AssistantMessageItem(
            content="Formal reply", visibility=OutputVisibility.INTERNAL if internal else OutputVisibility.PUBLIC,
        )],
        next_action=ModelNextAction.EXECUTE_TOOLS if calls else ModelNextAction.FINAL,
        reasoning=reasoning,
    )
    trace = TraceRecord(
        category=TraceCategory.MODEL_OUTPUT, name="model.output.adapted",
        source_component="beichen.agent_runner", run_id=record.state.run_id,
        event_id=record.root_event.event_id, invocation_id=output.invocation_id,
        payload={**output.model_dump(mode="json"), "work_mode_id": 1},
    )
    return trace


def _application(record, native, records, *, enabled):
    settings = SimpleNamespace(conversation_debug=ConversationDebugSettings(cot_enabled=enabled))
    traces = _TraceReader(tuple(records))
    repository = SimpleNamespace(find_by_deduplication_key=lambda key: record)
    return SimpleNamespace(
        module01_runtime_settings=lambda: settings, native_connector=native,
        runtime=SimpleNamespace(get_run_record=lambda run_id: record),
        runtime_state=SimpleNamespace(run_repository=repository), xingshi_graph=traces,
    ), settings


def _query():
    return {
        "workspace_id": "workspace-01", "actor_id": "person-01",
        "session_id": "desktop-conversation", "cursor": None,
    }


def _history():
    return {"messages": [{
        "message_id": "request-01:assistant", "request_id": "request-01",
        "session_id": "desktop-conversation", "role": "assistant", "text": "Formal reply",
        "attachments": [], "progress": [], "blocks": [{"kind": "text", "text": "Formal reply"}],
        "created_at_unix_ms": 1,
    }], "next_cursor": None}


def test_debug_setting_defaults_strict_boolean_and_persists_with_cas(tmp_path):
    path = tmp_path / "settings.json"
    store = RuntimeHubSettingsStore(path)
    initial = store.load_module01_runtime()
    assert initial.conversation_debug.cot_enabled is False
    saved = store.update_module01_runtime(
        expected_revision=0, agent_updates={}, responsibility_updates={},
        conversation_debug_updates={"cot_enabled": True},
    )
    assert saved.revision == 1 and saved.conversation_debug.cot_enabled is True
    persisted = json.loads(path.read_text(encoding="utf-8"))["module01_runtime"]
    assert persisted["conversation_debug"] == {"cot_enabled": True}
    assert store.load_module01_runtime().conversation_debug.cot_enabled is True
    before = path.read_bytes()
    with pytest.raises(Module01RuntimeRevisionConflict):
        store.update_module01_runtime(
            expected_revision=0, agent_updates={}, responsibility_updates={},
            conversation_debug_updates={"cot_enabled": False},
        )
    for value in ("true", 1, None, [], {}):
        with pytest.raises(ValueError):
            store.update_module01_runtime(
                expected_revision=1, agent_updates={}, responsibility_updates={},
                conversation_debug_updates={"cot_enabled": value},
            )
    assert path.read_bytes() == before


def test_debug_only_update_does_not_replace_agent_or_responsibility(tmp_path):
    app = object.__new__(BeichenApplication)
    app._module01_runtime_lock = threading.RLock()
    app.hub_settings = RuntimeHubSettingsStore(tmp_path / "settings.json")
    app._module01_runtime = app.hub_settings.load_module01_runtime()
    app._module01_agent_base = AgentConfig()
    app._module01_responsibility_base = app._module01_runtime.responsibility
    original = app._module01_runtime.agent
    app.agent_runner = SimpleNamespace(config=original)
    app.runtime_state = SimpleNamespace(replace_responsibility_config=lambda config: pytest.fail("budget activation"))
    app.runtime_evidence = SystemEventJournal(tmp_path / "events")
    app.update_module01_runtime_policy(
        expected_revision=0, agent_updates={}, responsibility_updates={},
        conversation_debug_updates={"cot_enabled": True},
    )
    assert app.agent_runner.config is original
    assert app._module01_runtime.conversation_debug.cot_enabled
    assert not app.runtime_evidence.debug_enabled


def test_native_settings_debug_update_is_separate_and_rejects_coercion():
    writes = []
    frontend = object.__new__(NativePseudoFrontend)
    frontend.application = SimpleNamespace(update_module01_runtime_policy=lambda **kwargs: (
        writes.append(kwargs) or SimpleNamespace(revision=4)
    ))
    frontend._module01_settings_payload = lambda: {"revision": 4, "conversation_debug": {"cot_enabled": True}}
    payload = {"action": "update_runtime_policy", "expected_revision": 3, "conversation_debug": {"cot_enabled": True}}
    receipt = frontend._update_module01_runtime_policy(payload)
    assert receipt["settings"]["conversation_debug"]["cot_enabled"] is True
    assert writes == [{"expected_revision": 3, "agent_updates": {}, "responsibility_updates": {}, "conversation_debug_updates": {"cot_enabled": True}}]
    for value in ("true", 1, None):
        with pytest.raises(ValueError, match="boolean"):
            frontend._update_module01_runtime_policy({**payload, "conversation_debug": {"cot_enabled": value}})
    assert len(writes) == 1


def test_main_provider_reasoning_is_separate_from_body_and_internal_outputs():
    _, record = _native_fixture()
    main = _model_trace(record)
    internal = _model_trace(record, reasoning="internal-only thought", internal=True)
    absent = _model_trace(record, reasoning=None)
    worker = main.model_copy(update={"source_component": "worker-model"})
    candidates = project_reasoning_records(
        (worker, absent, internal, main), run_id=record.state.run_id,
        root_event_id=record.root_event.event_id,
    )
    assert len(candidates) == 1
    reasoning = candidates[0].progress["reasoning"]
    assert reasoning["text"] == "provider reasoning" and reasoning["scope"] == "reply"
    assert "Formal reply" not in json.dumps(reasoning)
    assert "private input" not in json.dumps(reasoning)


def test_tool_reasoning_joins_real_internal_call_ids_without_reading_tool_body():
    _, record = _native_fixture()
    call = ToolCallItem(tool_name="search", provider_call_id="provider-opaque")
    main = _model_trace(record, calls=[call])
    tool = TraceRecord(
        category=TraceCategory.TOOL_CALL, name="tool.execution.requested",
        source_component="beichen.capability_executor", run_id=record.state.run_id,
        event_id=record.root_event.event_id, invocation_id=main.invocation_id,
        tool_call_id=call.tool_call_id,
        payload={"llm_name": "search", "output": "hidden worker body", "reasoning": "hidden worker COT"},
    )
    candidates = project_reasoning_records(
        (tool, main), run_id=record.state.run_id, root_event_id=record.root_event.event_id,
    )
    assert candidates[0].progress["reasoning"]["tool_call_ids"] == [call.tool_call_id]
    assert candidates[0].progress["reasoning"]["scope"] == "tool_round"
    assert "hidden worker" not in json.dumps(candidates[0].progress)
    assert project_reasoning_records(
        (main,), run_id=record.state.run_id, root_event_id=record.root_event.event_id,
    ) == []


def test_history_debug_view_is_read_only_and_off_does_not_read_trace():
    native, record = _native_fixture()
    main = _model_trace(record)
    app, settings = _application(record, native, (main,), enabled=False)
    stored = _history()
    original = deepcopy(stored)
    closed = _conversation_history_debug_view(app, _query(), stored)
    assert closed["messages"] == original["messages"] and closed["cot_enabled"] is False
    assert app.xingshi_graph.calls == []
    settings.conversation_debug = ConversationDebugSettings(cot_enabled=True)
    opened = _conversation_history_debug_view(app, _query(), stored)
    assert opened["cot_enabled"] is True
    message = opened["messages"][0]
    assert message["text"] == original["messages"][0]["text"]
    assert message["blocks"][0]["progress"]["reasoning"]["text"] == "provider reasoning"
    assert stored == original
    settings.conversation_debug = ConversationDebugSettings(cot_enabled=False)
    assert _conversation_history_debug_view(app, _query(), stored)["messages"] == original["messages"]


def test_desktop_history_storage_namespace_requires_authenticated_real_workspace():
    native, record = _native_fixture()
    app, _ = _application(record, native, (_model_trace(record),), enabled=True)
    query = {**_query(), "workspace_id": "yichen.desktop.history.v1", "current_workspace_id": "workspace-01"}
    database_query = _validate_history_query(query, include_session=True)
    assert "current_workspace_id" not in database_query
    opened = _conversation_history_debug_view(app, query, _history())
    assert opened["messages"][0]["progress"][0]["reasoning"]["text"] == "provider reasoning"
    app.xingshi_graph.calls.clear()
    for workspace in (None, "other-workspace"):
        closed = _conversation_history_debug_view(app, {**query, "current_workspace_id": workspace}, _history())
        assert closed["messages"][0]["progress"] == []
    assert app.xingshi_graph.calls == []


def test_interaction_history_selects_only_the_matching_main_model_round():
    native, record = _native_fixture()
    prior = _model_trace(record, reasoning="previous main round")
    _, interaction_seed = _native_fixture("request-02")
    seed = interaction_seed.root_event
    interaction = seed.model_copy(update={
        "event_type": EventType.INTERACTION_RESPONSE,
        "execution": None,
        "payload": InteractionResponsePayload(
            run_id=record.state.run_id, interaction_id=new_wait_id(),
            interaction_kind=InteractionKind.INPUT, content=seed.payload.content,
        ),
        "deduplication_key": "native.interaction.main:interaction:request-02",
    })
    resumed = _model_trace(record, reasoning="resumed main round")
    record = replace(record, trigger_event=interaction, interaction_events=(interaction,))
    app, _ = _application(record, native, (resumed, prior), enabled=True)
    previous = _conversation_history_debug_view(app, _query(), _history())
    assert [item["reasoning"]["text"] for item in previous["messages"][0]["progress"]] == ["previous main round"]
    history = _history()
    history["messages"][0]["request_id"] = "request-02"
    current = _conversation_history_debug_view(app, _query(), history)
    assert [item["reasoning"]["text"] for item in current["messages"][0]["progress"]] == ["resumed main round"]


@pytest.mark.parametrize("field,value", [("actor_id", "other-person"), ("workspace_id", "other-workspace"), ("session_id", "other-session")])
def test_debug_history_never_reads_other_owner_workspace_or_session(field, value):
    native, record = _native_fixture()
    app, _ = _application(record, native, (_model_trace(record),), enabled=True)
    result = _conversation_history_debug_view(app, {**_query(), field: value}, _history())
    assert app.xingshi_graph.calls == []
    assert result["messages"][0]["progress"] == []


def test_debug_utf8_and_total_budgets_report_truncation():
    _, record = _native_fixture()
    traces = tuple(_model_trace(record, reasoning="模型" * COT_ITEM_MAX_BYTES) for _ in range(8))
    candidates = project_reasoning_records(traces, run_id=record.state.run_id, root_event_id=record.root_event.event_id)
    assert all(len(item.progress["reasoning"]["text"].encode("utf-8")) <= COT_ITEM_MAX_BYTES for item in candidates)
    assert all(item.progress["reasoning"]["truncated"] for item in candidates)
    result, used, truncated = supplement_history_message(_history()["messages"][0], candidates, byte_budget=COT_PAGE_MAX_BYTES)
    assert used <= COT_MESSAGE_MAX_BYTES and truncated
    assert len(result["progress"]) < len(candidates)
    invalid = _model_trace(record, reasoning="bad\ud800utf8")
    assert project_reasoning_records((invalid,), run_id=record.state.run_id, root_event_id=record.root_event.event_id) == []


def test_live_debug_config_changes_and_read_supplements_are_not_normal_history_progress():
    native, record = _native_fixture()
    main = _model_trace(record)
    app, settings = _application(record, native, (main,), enabled=False)
    responder, seen = _Responder(), set()
    scope = {**_query(), "request_id": "request-01"}
    assert _emit_tool_progress(app, record.state.run_id, responder, seen, cot_scope=scope) == []
    assert responder.events == []
    assert _emit_tool_progress(app, record.state.run_id, responder, seen, cot_scope=scope) == []
    assert responder.events == []
    settings.conversation_debug = ConversationDebugSettings(cot_enabled=True)
    assert _emit_tool_progress(app, record.state.run_id, responder, seen, cot_scope=scope) == []
    assert responder.events[0] == ("status", {"kind": "conversation_debug", "cot_enabled": True})
    assert responder.events[1][1]["reasoning"]["text"] == "provider reasoning"
    settings.conversation_debug = ConversationDebugSettings(cot_enabled=False)
    _emit_tool_progress(app, record.state.run_id, responder, seen, cot_scope=scope)
    assert responder.events[-1] == ("status", {"kind": "conversation_debug", "cot_enabled": False})
    settings.conversation_debug = ConversationDebugSettings(cot_enabled=True)
    _emit_tool_progress(app, record.state.run_id, responder, seen, cot_scope=scope)
    assert responder.events[-1][1]["reasoning"]["text"] == "provider reasoning"


def test_initial_enabled_debug_config_arrives_before_the_reasoning_item():
    native, record = _native_fixture()
    app, _ = _application(record, native, (_model_trace(record),), enabled=True)
    responder = _Responder()
    _emit_tool_progress(
        app, record.state.run_id, responder, set(),
        cot_scope={**_query(), "request_id": "request-01"},
    )
    assert responder.events[0] == ("status", {"kind": "conversation_debug", "cot_enabled": True})
    assert responder.events[1][1]["reasoning"]["text"] == "provider reasoning"
