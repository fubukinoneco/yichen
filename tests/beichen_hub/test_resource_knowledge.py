from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import shutil
import sqlite3
from threading import Event
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime, SidecarRoots
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError, SidecarRequest
from core.llm_core.contracts import ChatOutput, TextOutputItem, ToolCall, ToolCallOutputItem, UsageInfo
from core.llm_core.remote_call.base import ProviderResult
from core.resource_knowledge.settings import KnowledgeSettings, default_knowledge_settings
from core.resource_knowledge.store import checked_page, invoke_conversation_store_tool, invoke_store_tool, json_bytes
from core.resource_knowledge.tasks import (
    SOURCE_PREPARING, WRITE_UNCONFIRMED, KnowledgeError, LearningPolicy, Material, Source, TaskBook,
    knowledge_conversation_workspace, task_event,
)
from core.resource_knowledge import workspace as knowledge_workspace
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder,
    _TrustedActivityHostGateway,
    _pin_test_primary_chat,
    conversation_request,
    resource_fixture,
)


def _row(identifier: str, *, content: str, pending: bool = True, **extra) -> dict:
    return {"id": identifier, "revision": 1, "title": "Exact title", "tags": ["fixture"],
            "content": content, "pending": pending, **extra}


class _NativeKnowledgeHost(_TrustedActivityHostGateway):
    """Fake transport boundary; the Beichen application, scheduler and tool loop stay real."""

    def __init__(self) -> None:
        super().__init__()
        self.bound = {}
        self.released = {}
        self.bind_mismatch = False
        self.temporary = []
        self.formal = []
        self.model_offsets = []
        self.stored_fields = None
        self.prepare_ref = "a" * 32
        self.polls_at_zero = 0

    def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
        if not operation.startswith(("resource.knowledge.", "xingshi.knowledge.")):
            return super().request(parent_request_id=parent_request_id, operation=operation, payload=payload,
                                   timeout_seconds=timeout_seconds)
        self.calls.append((parent_request_id, operation, deepcopy(payload)))
        if operation == "resource.knowledge.sources":
            assert not payload
            return {
                "local": {"state": "ready", "rows": [
                    {"id": "doc-first", "title": "A fixture document", "kind": "txt", "supported": True,
                     "has_standard_material": False},
                    {"id": "doc-second", "title": "Another document", "kind": "txt", "supported": True,
                     "has_standard_material": None},
                ]},
                "external": {"state": "ready", "rows": [
                    {"id": "external-private-url", "title": "Private canonical URL", "kind": "webpage", "supported": True},
                ]},
            }
        if operation == "resource.knowledge.bind_run":
            if self.bind_mismatch:
                return {"beichen_run_id": "run_" + "e" * 32}
            assert parent_request_id not in self.bound
            self.bound[parent_request_id] = payload["beichen_run_id"]
            self.released[parent_request_id] = Event()
            return payload
        if operation == "resource.knowledge.release":
            assert payload == {"beichen_run_id": self.bound.pop(parent_request_id)}
            self.released[parent_request_id].set()
            return payload
        if operation == "resource.knowledge.prepare":
            assert parent_request_id == "learn-native" and parent_request_id in self.bound
            assert payload == {"id": "doc-first", "kind": "local"}
            return {"id": "doc-first", "status": "preparing", "preparation_ref": self.prepare_ref,
                    "stage": "queued", "done": None, "total": None}
        if operation == "resource.knowledge.read":
            assert parent_request_id == "learn-native" and parent_request_id in self.bound
            assert payload["id"] == "doc-first" and payload["kind"] == "local" and payload["preparation_ref"] == self.prepare_ref
            offset = payload["offset"]
            receipt = {"id": payload["id"], "offset": offset, "preparation_ref": self.prepare_ref}
            if not offset:
                self.polls_at_zero += 1
                if self.polls_at_zero == 1:
                    return dict(receipt, status="preparing", stage="converting", done=0, total=1)
            self.model_offsets.append(offset)
            return dict(receipt, status="ready", text="A real " if not offset else "fixture paragraph.",
                        next_offset=7 if not offset else None)
        if operation in {"xingshi.knowledge.list", "resource.knowledge.list_full"}:
            rows = self.formal if payload["scope"] == "formal" else self.temporary
            if payload["scope"] == "pending":
                rows = [row for row in rows if row["pending"]]
            offset = payload.get("offset", 0)
            visible = rows[offset:offset + payload.get("limit", 20)]
            following = offset + len(visible)
            if operation == "xingshi.knowledge.list":
                visible = [{key: value for key, value in row.items() if key not in (
                    "content", "custom_fields", "field_schema_snapshot")} for row in visible]
            return {"records": visible, "total": len(rows), "next_offset": following if following < len(rows) else None}
        if parent_request_id == "ordinary-native":
            if operation == "xingshi.knowledge.write":
                assert payload["scope"] == "temporary"
                raise SidecarHostGatewayError("xingshi.knowledge.forbidden")
            if operation == "xingshi.knowledge.read":
                rows = self.formal if payload["scope"] == "formal" else self.temporary
                row, = [item for item in rows if item["id"] == payload["id"] and item["revision"] == payload["revision"]]
                return dict(row, byte_offset=0, next_offset=None, total_bytes=len(row["content"].encode("utf-8")))
        assert parent_request_id in self.bound
        if operation == "xingshi.knowledge.write":
            assert parent_request_id == "learn-native" and payload["scope"] == "temporary"
            self.stored_fields = payload["field_schema_snapshot"]
            row = _row("temporary-one", content=payload["content"], custom_fields=payload["custom_fields"],
                       field_schema_snapshot=self.stored_fields)
            self.temporary.append(row)
            return {"record": dict(row), "disposition": "created", "related": []}
        if operation == "xingshi.knowledge.read":
            assert parent_request_id == "internalize-native" and payload["scope"] == "temporary"
            row = self.temporary[0]
            assert payload["id"] == row["id"] and payload["revision"] == row["revision"]
            return dict(row, byte_offset=0, next_offset=None, total_bytes=len(row["content"].encode("utf-8")))
        if operation == "xingshi.knowledge.internalize":
            assert parent_request_id == "internalize-native"
            assert payload["sources"] == [{"id": "temporary-one", "revision": 1}]
            row = _row("formal-one", content=payload["entry"]["content"], pending=False)
            self.formal.append(row)
            self.temporary[0]["pending"] = False
            return {"record": row, "disposition": "created", "related": [], "internalized": payload["sources"]}
        raise AssertionError(f"unexpected scoped host operation: {operation}")


def _invoke(sidecar, action, args=None, *, request_id=None, person_id="person-01", workspace_id="workspace-01"):
    request_id = request_id or action
    request = conversation_request(request_id)
    call = SidecarRequest(request_id, "beichen.knowledge." + action, request.trace,
                          {"person_id": person_id, "workspace_id": workspace_id, "args": args or {}},
                          request.max_output_bytes)
    response = CaptureResponder()
    sidecar.handle(call, response, Event())
    return response


def test_native_conversation_opens_knowledge_package_and_keeps_native_permission(tmp_path, monkeypatch):
    from core.beichen_hub.capabilities.packages import XINGSHI_KNOWLEDGE_PACKAGE_ID
    from core.llm_core.llm_manager import LLMManager

    actions = [
        ("beichen_explore_package", {"package_id": XINGSHI_KNOWLEDGE_PACKAGE_ID}),
        ("beichen_describe_capability", {"name": "xingshi_knowledge_list"}),
        ("xingshi_knowledge_list", {"scope": "temporary", "query": "Exact title"}),
        ("xingshi_knowledge_list", {"scope": "formal", "query": "Exact title"}),
        ("beichen_describe_capability", {"name": "xingshi_knowledge_read"}),
        ("xingshi_knowledge_read", {"scope": "temporary", "id": "legacy-temp", "revision": 1}),
        ("xingshi_knowledge_read", {"scope": "formal", "id": "formal-history", "revision": 1}),
        ("beichen_describe_capability", {"name": "xingshi_knowledge_write"}),
        ("xingshi_knowledge_write", {"scope": "temporary", "title": "Do not save", "content": "Host will deny."}),
    ]
    requests = []
    original = LLMManager._create_adapter

    def adapter_factory(manager, channel):
        adapter = original(manager, channel)
        if channel.channel_id == "local_test":
            def execute(request, *args, **kwargs):
                index = len(requests)
                requests.append(request)
                if index < len(actions):
                    name, arguments = actions[index]
                    assert name in {tool.name for tool in request.tools}
                    items = [ToolCallOutputItem(tool_call=ToolCall(
                        call_id=f"ordinary-call-{index}", name=name, arguments=arguments))]
                else:
                    items = [TextOutputItem(text="Both existing entries were read; the write was denied.")]
                return ProviderResult(data=ChatOutput(items=items, finish_reason="tool_calls" if index < len(actions)
                                                      else "stop").to_event_data(),
                                      usage=UsageInfo(input_tokens=1, output_tokens=2, total_tokens=3))

            adapter.execute = execute
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", adapter_factory)
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "fixture")))
    _pin_test_primary_chat(roots)
    sidecar, host = SidecarApplicationRuntime(roots), _NativeKnowledgeHost()
    host.temporary.append(_row("legacy-temp", content="Original temporary content"))
    host.formal.append(_row("formal-history", content="Original formal content", pending=False))
    sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
    sidecar.bind_native_owner_person("person-01")
    sidecar.start(host_gateway=host)
    try:
        sidecar.grant_bootstrap_effects("c" * 64)
        reference = conversation_request("ordinary-native")
        native = SidecarRequest(reference.request_id, "conversation.submit", reference.trace, {
            **reference.payload, "text": "Open Xingshi knowledge, read both kinds, and record a note if allowed.",
            "beichen_trusted_host_scope": {"owner_id": "person-01", "principal_id": "device-principal",
                                           "workspace_id": "workspace-01", "desktop_session_id": "session-01",
                                           "desktop_worker_generation": 1},
        }, reference.max_output_bytes)
        submitted = CaptureResponder()
        sidecar.handle(native, submitted, Event())
        assert submitted.failure is None and submitted.result["accepted"]

        poll = SidecarRequest("poll-ordinary-native", "conversation.poll", reference.trace,
                              {"request_id": native.request_id}, reference.max_output_bytes)
        deadline = time.monotonic() + 16
        while True:
            result = CaptureResponder()
            sidecar.handle(poll, result, Event())
            assert result.failure is None, result.failure
            if result.result["status"] == "completed":
                break
            assert time.monotonic() < deadline, sidecar.application.runtime.get_run(submitted.result["run_id"])
            time.sleep(0.01)

        event = sidecar.application.runtime.get_run_record(submitted.result["run_id"]).root_event
        assert knowledge_conversation_workspace(event, person_id="person-01") == "workspace-01"
        external = event.model_copy(update={"source": event.source.model_copy(update={"adapter": "external_connector"})})
        assert knowledge_conversation_workspace(external) is None
        assert knowledge_conversation_workspace(event, person_id="visitor") is None
        initial = {tool.name for tool in requests[0].tools}
        assert not any(name.startswith(("resource_knowledge_", "xingshi_knowledge_")) for name in initial)
        assert len(requests) == len(actions) + 1
        assert not any(tool.name.startswith("resource_knowledge_") or tool.name == "xingshi_knowledge_internalize"
                       for request in requests for tool in request.tools)
        explored = "".join(part.text for message in requests[1].input.messages if message.role == "tool"
                           for part in message.content)
        assert XINGSHI_KNOWLEDGE_PACKAGE_ID in explored and "xingshi_knowledge_read" in explored
        assert "xingshi_knowledge_internalize" not in explored and "resource_knowledge_read_source" not in explored
        feedback = requests[-1].model_dump_json()
        assert all(value in feedback for value in ("Original temporary content", "Original formal content",
                                                   "xingshi.knowledge.forbidden"))
        assert [(operation, payload["scope"]) for parent, operation, payload in host.calls
                if parent == native.request_id and operation.startswith("xingshi.knowledge.")] == [
            ("xingshi.knowledge.list", "temporary"), ("xingshi.knowledge.list", "formal"),
            ("xingshi.knowledge.read", "temporary"), ("xingshi.knowledge.read", "formal"),
            ("xingshi.knowledge.write", "temporary"),
        ]
        assert len(host.temporary) == len(host.formal) == 1 and not host.bound
        access = sidecar.application.sequence_resources_access
        from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
        target = CallerAccessTarget(kind="tool_group", id=XINGSHI_KNOWLEDGE_PACKAGE_ID)
        assert access.allows("beichen", target, "discovery")
        assert not access.allows("workbench", target, "discovery") and not access.allows("workbench", target, "use")
    finally:
        sidecar.stop()


def test_conversation_cannot_borrow_different_active_parent_or_internalize():
    from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge

    host = _NativeKnowledgeHost()
    bridge = _SidecarYichenHostBridge(host)
    bridge.begin("not-the-owning-request")
    source = SimpleNamespace(external_event_id="owning-request")
    context = SimpleNamespace(run_id="other-run", trigger_event=SimpleNamespace(source=source), root_event=None)
    with pytest.raises(SidecarHostGatewayError, match="host_gateway_context_unavailable"):
        bridge.request_conversation_knowledge_host(context, "xingshi.knowledge.list", {"scope": "temporary"})
    bridge.bind_run(context.run_id, "not-the-owning-request")
    with pytest.raises(SidecarHostGatewayError, match="host_gateway_context_unavailable"):
        bridge.request_conversation_knowledge_host(context, "xingshi.knowledge.list", {"scope": "temporary"})
    for operation in ["xingshi.knowledge.internalize", "resource.knowledge.read", "resource.knowledge.prepare"]:
        with pytest.raises(SidecarHostGatewayError, match="knowledge.operation_not_allowed"):
            bridge.request_conversation_knowledge_host(context, operation, {})
    assert not host.calls

    def native(operation, arguments):
        assert operation == "xingshi.knowledge.write" and arguments["scope"] == "temporary"
        host.temporary.append(_row("accepted", content=arguments["content"]))
        return {"record": host.temporary[0], "disposition": "created", "related": []}

    effect = {"scope": "temporary", "title": "Authorized note", "content": "Actual note"}
    assert invoke_conversation_store_tool(native, "write", dict(effect, scope="formal"), budget=1024)["code"] == (
        "knowledge.operation_not_allowed")
    assert invoke_conversation_store_tool(native, "internalize", {}, budget=1024)["code"] == "knowledge.operation_not_allowed"
    assert not host.temporary
    assert invoke_conversation_store_tool(native, "write", effect, budget=1024)["record"]["id"] == "accepted"


def test_native_sidecar_knowledge_runs_use_one_runtime_and_exact_host_parents(tmp_path, monkeypatch):
    from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
    from core.beichen_hub.coordinator import scheduling_key_for_event
    from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge
    from core.llm_core.llm_manager import LLMManager

    learn = [
        ("resource_knowledge_read_source", {"source_id": "doc-first"}),
        ("resource_knowledge_read_source", {"source_id": "doc-first", "offset": 7}),
        ("xingshi_knowledge_write", {"scope": "temporary", "title": "Exact title", "content": "Reading evidence",
                                    "custom_fields": {"source": ["doc-first paragraph 1"]}}),
        ("resource_knowledge_report_source", {"source_id": "doc-first", "status": "learned"}),
    ]
    internalize = [
        ("resource_knowledge_list_pending", {}),
        ("xingshi_knowledge_read", {"scope": "temporary", "id": "temporary-one", "revision": 1}),
        ("xingshi_knowledge_internalize", {"sources": [{"id": "temporary-one", "revision": 1}],
                                         "entry": {"title": "Exact title", "content": "Reviewed knowledge"}}),
    ]
    counters = {"learn": 0, "internalize": 0}
    seen_catalogs, model_prompts = {}, {}
    usage = UsageInfo(input_tokens=1, output_tokens=2, total_tokens=3)
    original = LLMManager._create_adapter
    observed_framework_requests = []
    bridge_request = _SidecarYichenHostBridge.request

    def observe_bridge(bridge, run_id, operation, payload):
        observed_framework_requests.append((run_id, operation))
        return bridge_request(bridge, run_id, operation, payload)

    def adapter_factory(manager, channel):
        adapter = original(manager, channel)
        if channel.channel_id != "local_test":
            return adapter

        def execute(request, *args, **kwargs):
            names = {item.name for item in request.tools}
            kind, script = ("learn", learn) if "resource_knowledge_read_source" in names else ("internalize", internalize)
            index = counters[kind]
            counters[kind] += 1
            if index == 0:
                seen_catalogs[kind] = names
                model_prompts[kind] = request.model_dump_json()
            selected = script[index] if index < len(script) else None
            items = ([ToolCallOutputItem(tool_call=ToolCall(call_id=f"{kind}-call-{index}", name=selected[0],
                                                         arguments=selected[1]))] if selected else
                     [TextOutputItem(text=f"Verified {kind} terminal")])
            return ProviderResult(data=ChatOutput(items=items, finish_reason="tool_calls" if selected else "stop")
                                  .to_event_data(), usage=usage)

        adapter.execute = execute
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", adapter_factory)
    monkeypatch.setattr(_SidecarYichenHostBridge, "request", observe_bridge)
    monkeypatch.setattr(knowledge_workspace, "_LOCAL_PREPARATION_POLL_SECONDS", 0.0)
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "fixture")))
    _pin_test_primary_chat(roots)

    def prepare():
        sidecar, host = SidecarApplicationRuntime(roots), _NativeKnowledgeHost()
        sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
        sidecar.bind_native_owner_person("person-01")
        sidecar.start(host_gateway=host)
        return sidecar, host

    sidecar, host = prepare()
    try:
        assert _invoke(sidecar, "learning_start", {"sources": []}).failure == (
            "knowledge.beichen_runtime_unavailable", False)
        sidecar.grant_bootstrap_effects("c" * 64)
        application = sidecar.application
        assert application is not None
        assert _invoke(sidecar, "settings_load", person_id="visitor").failure == ("knowledge.owner_mismatch", False)

        policies = _invoke(sidecar, "settings_load").result
        policies.update(learn_prompt="learn-window-fixture", internalize_prompt="internalize-window-fixture")
        assert _invoke(sidecar, "settings_save", {"settings": policies}).result == policies
        assert _invoke(sidecar, "settings_load", workspace_id="other-workspace").result == default_knowledge_settings()
        assert {row["id"] for row in _invoke(sidecar, "settings_framework").result["sections"]} == {"learn", "internalize"}
        assert _invoke(sidecar, "learning_start", {"sources": [{"kind": "local", "id": "missing"}]}).failure == (
            "knowledge.source_unavailable_or_unsupported", False)

        selection = {"sources": [{"kind": "local", "id": "doc-first"}]}
        with monkeypatch.context() as offline:
            offline.setattr(application.model_role_settings, "runnable_binding", lambda role: None)
            assert _invoke(sidecar, "learning_start", selection, request_id="no-primary").failure == (
                "knowledge.beichen_model_unavailable", False)
        assert not any(parent == "no-primary" for parent, _, _ in host.calls)
        assert _invoke(sidecar, "learning_start",
                       {"sources": [{"kind": "external", "id": "external-private-url"}]}).failure == (
            "knowledge.external_url_unavailable", False)
        host.bind_mismatch = True
        denied = _invoke(sidecar, "learning_start", selection, request_id="bad-bind")
        assert denied.failure == ("knowledge.native_run_binding_invalid", False)
        assert not host.model_offsets
        host.bind_mismatch = False

        def wait_for_run(action, args, request_id):
            started = _invoke(sidecar, action, args, request_id=request_id)
            assert started.failure is None, started.failure
            run_id = started.result["beichen_run_id"]
            assert host.released[request_id].wait(12), application.runtime.get_run(run_id)
            state = application.runtime.get_run(run_id)
            assert state.status == HubRunStatus.COMPLETED, (state, observed_framework_requests)
            assert application.runtime.get_run_record(run_id).root_event.source.external_event_id == started.result["task_id"]
            return run_id

        learned_run = wait_for_run("learning_start", selection, "learn-native")
        assert sidecar._knowledge_owner.store_tool(
            "write", {"scope": "temporary"}, SimpleNamespace(run_id=learned_run)) == {
                "status": "error", "code": "knowledge.task_scope_unavailable"}
        loaded = _invoke(sidecar, "workspace_load").result
        assert loaded["route"] == {"kind": "beichen", "state": "ready"}
        local = loaded["sources"]["local"]["rows"]
        assert [row["learned"] for row in local] == [True, False]
        assert [row["has_standard_material"] for row in local] == [False, None]
        external = loaded["sources"]["external"]["rows"][0]
        assert external["supported"] is True and external["kind"] == "web" and "canonical_url" not in external
        assert loaded["tasks"][0]["phase"] == "completed" and loaded["tasks"][0]["beichen_run_id"] == learned_run
        assert loaded["temporary"]["pending_count"] == 1 and loaded["formal"]["total"] == 0
        assert host.model_offsets == [0, 7] and host.stored_fields == [policies["fields"][2]]
        assert [(action.removeprefix("resource.knowledge."), payload.get("offset"))
                for parent, action, payload in host.calls if parent == "learn-native"
                and action in {"resource.knowledge.prepare", "resource.knowledge.read"}] == [
                    ("prepare", None), ("read", 0), ("read", 0), ("read", 7),
                ]

        formal_run = wait_for_run("internalize_start", {}, "internalize-native")
        final = _invoke(sidecar, "workspace_load").result
        assert final["temporary"]["pending_count"] == 0 and final["formal"]["total"] == 1
        assert final["tasks"][0]["processed_count"] == 1 and final["tasks"][0]["beichen_run_id"] == formal_run
        prepared = _invoke(sidecar, "entries", {"scope": "temporary", "offset": 0, "limit": 1}).result
        assert prepared["entries"][0]["content"] == "Reading evidence" and prepared["entries"][0]["pending"] is False
        assert _invoke(sidecar, "entries", {"scope": "formal"}).result["entries"][0]["content"] == "Reviewed knowledge"
        assert sidecar.application is application and host.bound == {}
        assert counters == {"learn": 5, "internalize": 4}
        assert seen_catalogs == {
            "learn": {"resource_knowledge_read_source", "resource_knowledge_report_source",
                      "xingshi_knowledge_list", "xingshi_knowledge_read", "xingshi_knowledge_write"},
            "internalize": {"resource_knowledge_list_pending", "xingshi_knowledge_list",
                            "xingshi_knowledge_read", "xingshi_knowledge_internalize"},
        }
        assert "learn-window-fixture" in model_prompts["learn"] and "internalize-window-fixture" not in model_prompts["learn"]
        assert "internalize-window-fixture" in model_prompts["internalize"] and "learn-window-fixture" not in model_prompts["internalize"]
        for run_id in (learned_run, formal_run):
            assert (run_id, "xingshi.identity.resolve") in observed_framework_requests
        for parent, operation, payload in host.calls:
            if operation == "xingshi.identity.resolve":
                assert parent in {"learn-native", "internalize-native"}
                assert payload == {"ingress_domain": "system_internal", "stable_endpoint": "module:resource_knowledge",
                                   "channel_account_id": "person-01"}

        # Persist exactly the cold crash boundary, without scheduling old work or inventing a surviving host grant.
        stale_book = TaskBook(person_id="person-01", workspace_id="workspace-01")
        stale_task = stale_book.create("internalize", pending=frozenset({("old-row", 1)}))
        stale_event = task_event(stale_task, workspace_id="workspace-01", person_id="person-01")
        stale = application.runtime_state.run_repository.register_event(
            stale_event, scheduling_key=scheduling_key_for_event(stale_event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
    finally:
        sidecar.stop()

    reopened, fresh_host = prepare()
    try:
        reopened.grant_bootstrap_effects("d" * 64)
        state = reopened.application.runtime.get_run(stale.run_id)
        assert state.status == HubRunStatus.CANCELLED and state.cancellation_reason == "knowledge.beichen_interrupted"
        current = _invoke(reopened, "workspace_load").result
        assert current["tasks"] == [{"id": stale_task.id, "kind": "internalize", "phase": "interrupted",
                                     "error": "knowledge.beichen_interrupted", "beichen_run_id": stale.run_id,
                                     "beichen_phase": "cancelled"}]
        assert current["sources"]["local"]["rows"][0]["learned"] is True
        assert counters == {"learn": 5, "internalize": 4} and not fresh_host.bound
    finally:
        reopened.stop()


@pytest.mark.parametrize("continued", [True, False])
def test_preparation_progress_does_not_mark_read_or_failure(monkeypatch, continued):
    monkeypatch.setattr(knowledge_workspace, "_LOCAL_PREPARATION_WAIT_SECONDS", 0.0)
    operations = []
    available = False
    ref = "b" * 32

    def native(operation, payload):
        operations.append((operation, dict(payload)))
        response = {"id": "cold-doc", "preparation_ref": ref}
        assert payload["id"] == "cold-doc" and payload["kind"] == "local"
        if operation == "resource.knowledge.read":
            assert payload["preparation_ref"] == ref
            response["offset"] = payload["offset"]
            if available:
                return dict(response, status="ready", text="Real converted text.", next_offset=None)
        return dict(response, status="preparing", stage="converting", done=1, total=2)

    reader = knowledge_workspace._NativeSourceReader(native, "cold-doc")
    source = Source("cold-doc", "local", "Cold document", "docx", lambda: Material("file", None, read_page=reader))
    book = TaskBook(person_id="owner", workspace_id="work", require_complete_source=True)
    task = book.create("learn", sources=(source,))
    book.prepare(task)
    context = SimpleNamespace(is_cancelled=lambda: False, read_payload_budget_bytes=lambda *args: 1024)
    assert book.read_source(task, source.id, 0, context) == {
        "status": "preparing", "source_id": "cold-doc", "offset": 0, "stage": "converting", "done": 1, "total": 2,
    }
    assert not task.read_errors and not task.observed and not task.source_with_content
    for outcome in ("learned", "failed"):
        with pytest.raises(KnowledgeError, match=SOURCE_PREPARING):
            book.report_source(task, source.id, outcome, "")
    if continued:
        available = True
        assert book.read_source(task, source.id, 0, context)["text"] == "Real converted text."
        book.report_source(task, source.id, "learned", "")
        assert [operation for operation, _ in operations] == ["resource.knowledge.prepare", "resource.knowledge.read",
                                                              "resource.knowledge.read"]
    book.finish(task, completed=True)
    if continued:
        assert task.phase == "completed" and book.learned() == {("local", "cold-doc")}
    else:
        assert task.phase == "interrupted" and not book.learned()
        assert task.source_results[source.id] == {"status": "unconfirmed", "reason": SOURCE_PREPARING}
        assert book.create("learn", sources=(source,)).phase == "queued"


@pytest.mark.parametrize(("case", "code"), [
    ("requires_ocr", "knowledge.local_material_requires_ocr"),
    ("other_ref", "knowledge.material_paging_invalid"),
    ("interrupted", "knowledge.source_preparation_interrupted"),
    ("cancelled", "knowledge.beichen_interrupted"),
])
def test_native_preparation_cancellation_and_source_failures_are_explicit(case, code):
    calls = []
    cancelled = Event()
    ref = "b" * 32

    def native(operation, payload):
        calls.append(operation)
        receipt = {"id": "cold-doc", "preparation_ref": ref}
        if operation == "resource.knowledge.prepare":
            return dict(receipt, status="preparing", stage="queued", done=None, total=None)
        receipt["offset"] = payload["offset"]
        if case == "interrupted":
            return dict(receipt, status="preparing", stage="interrupted", done=None, total=None)
        if case == "requires_ocr":
            return dict(receipt, status="failed", code="knowledge.local_material_requires_ocr")
        if case == "cancelled":
            cancelled.set()
        return dict(receipt, status="ready", preparation_ref="c" * 32, text="Wrong snapshot", next_offset=None)

    reader = knowledge_workspace._NativeSourceReader(native, "cold-doc")
    with pytest.raises(KnowledgeError, match=code):
        reader(SimpleNamespace(is_cancelled=cancelled.is_set), 0)
    assert calls == ["resource.knowledge.prepare", "resource.knowledge.read"]


@pytest.mark.parametrize(("host_error", "expected_phase", "expected_error"), [
    ("xingshi.knowledge.forbidden", "failed", "xingshi.knowledge.forbidden"),
    ("sidecar.host_request_timed_out", "unconfirmed", "knowledge.write_unconfirmed"),
])
def test_full_source_proof_and_native_write_failure_do_not_mark_learned(
        tmp_path, host_error, expected_phase, expected_error):
    marks = tmp_path / "marks.json"
    settings = dict(default_knowledge_settings(), read_window_bytes=1024)
    book = TaskBook(person_id="owner", workspace_id="workspace", marks_path=marks, require_complete_source=True,
                    load_policy=lambda: LearningPolicy.from_settings(settings))
    document = 'chapter one: "a"\n' * 95
    source = Source("only-picked", "local", "source", "txt", lambda: Material("source", True, lambda ctx: document))
    ctx = SimpleNamespace(read_payload_budget_bytes=lambda *args: 1024, is_cancelled=lambda: False)
    arguments = {"scope": "temporary", "title": "Chapter", "content": "Knowledge"}

    def denied(*args):
        raise SidecarHostGatewayError(host_error)

    task = book.create("learn", sources=(source,))
    book.prepare(task)
    book.admitted(task, "run_" + "b" * 32)
    assert invoke_store_tool(book, task, denied, "write", arguments, budget=1024)["code"] == "knowledge.source_read_required"
    page = book.read_source(task, source.id, 0, ctx)
    assert page["next_offset"] > 0
    with pytest.raises(KnowledgeError, match="knowledge.source_read_required"):
        book.report_source(task, source.id, "learned", "")
    with pytest.raises(KnowledgeError, match="knowledge.source_not_selected"):
        book.read_source(task, "different", 0, ctx)
    second = book.read_source(task, source.id, page["next_offset"], ctx)
    assert page["text"] + second["text"] == document and second["next_offset"] is None
    if expected_phase == "unconfirmed":
        with pytest.raises(HubRuntimeError) as error:
            invoke_store_tool(book, task, denied, "write", arguments, budget=1024)
        assert error.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN and error.value.details["native_cause"] == host_error
    else:
        assert invoke_store_tool(book, task, denied, "write", arguments, budget=1024)["code"] == host_error
    book.report_source(task, source.id, "learned", "")
    book.finish(task, completed=True)
    assert task.phase == expected_phase and task.error == expected_error
    assert not marks.exists() and not book.learned()
    if expected_phase == "unconfirmed":
        assert book.create("learn", sources=(source,)).phase == "queued"
        return

    successful = book.create("learn", sources=(source,))
    book.prepare(successful)
    page = book.read_source(successful, source.id, 0, ctx)
    book.read_source(successful, source.id, page["next_offset"], ctx)
    book.report_source(successful, source.id, "learned", "")
    book.finish(successful, completed=True)
    assert successful.phase == "completed"
    assert TaskBook(person_id="owner", workspace_id="workspace", marks_path=marks).learned() == {("local", "only-picked")}


def test_committed_write_without_receipt_blocks_model_replay_and_survives_cold_start(tmp_path):
    relative = "runtime_state/beichen_hub/resource_knowledge"
    root = tmp_path / "owner" / relative
    owner = knowledge_workspace.KnowledgeWorkspaceOwner(root, person_id="owner", application=lambda: None)
    workspace = owner._workspace("work")
    policies = default_knowledge_settings() | {"learn_prompt": "Original learning policy"}
    workspace.settings.save(policies)
    marks = workspace.settings.path.with_name("learned.json")
    book = workspace.book
    source = Source("picked", "local", "Chapter", "txt", lambda: Material("Chapter", True, lambda _: "Actual reading."))
    task = book.create("learn", sources=(source,))
    book.prepare(task)
    book.admitted(task, "run_" + "d" * 32)
    context = SimpleNamespace(is_cancelled=lambda: False, read_payload_budget_bytes=lambda *args: 1024)
    assert book.read_source(task, source.id, 0, context)["next_offset"] is None
    original = {"scope": "temporary", "title": "Evidence", "content": "First write"}
    path = tmp_path / "committed-native-fixture.sqlite3"
    with sqlite3.connect(path) as db:
        db.execute("CREATE TABLE knowledge (content TEXT)")
    committed, return_receipt, retry_started = Event(), Event(), Event()
    native_calls = []

    def native(operation, payload):
        native_calls.append(operation)
        if operation == "xingshi.knowledge.list":
            return {"records": [_row("actual", content="First write")], "total": 1, "next_offset": None}
        assert operation == "xingshi.knowledge.write"
        with sqlite3.connect(path) as db:
            db.execute("INSERT INTO knowledge (content) VALUES (?)", (payload["content"],))
        committed.set()
        assert return_receipt.wait(3), "test failed to release the native response gate"
        raise SidecarHostGatewayError("sidecar.host_request_timed_out")

    def model_retries():
        retry_started.set()
        return invoke_store_tool(book, task, native, "write", dict(original, title="Different title"), budget=2048)

    with ThreadPoolExecutor(max_workers=2) as models:
        first = models.submit(invoke_store_tool, book, task, native, "write", original, budget=2048)
        try:
            assert committed.wait(3)
            cold = TaskBook(person_id="owner", workspace_id="work", marks_path=marks)
            assert cold.recent() == [{"id": task.id, "kind": "learn", "phase": "unconfirmed",
                                      "beichen_run_id": task.run_id, "error": WRITE_UNCONFIRMED}]
            assert not cold.learned()
            second = models.submit(model_retries)
            assert retry_started.wait(3)
        finally:
            return_receipt.set()
        with pytest.raises(HubRuntimeError) as lost:
            first.result(timeout=3)
        assert lost.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        assert lost.value.details == {"knowledge_code": WRITE_UNCONFIRMED, "native_cause": "sidecar.host_request_timed_out"}
        assert second.result(timeout=3) == {"status": "unconfirmed", "code": WRITE_UNCONFIRMED}
    assert invoke_store_tool(book, task, native, "list", {"scope": "temporary"}, budget=2048)["total"] == 1
    assert native_calls == ["xingshi.knowledge.write", "xingshi.knowledge.list"]
    with sqlite3.connect(path) as db:
        assert db.execute("SELECT content FROM knowledge").fetchall() == [("First write",)]

    book.report_source(task, source.id, "learned", "")
    book.finish(task, completed=True)
    assert task.phase == "unconfirmed" and not book.learned()
    assert book.create("learn", sources=(source,)).phase == cold.create("learn", sources=(source,)).phase == "queued"

    learned_source = Source("prior", "local", "Prior chapter", "txt",
                            lambda: Material("Prior chapter", True, lambda _: "Earlier verified reading."))
    learned = book.create("learn", sources=(learned_source,))
    book.prepare(learned)
    assert book.read_source(learned, learned_source.id, 0, context)["next_offset"] is None
    book.report_source(learned, learned_source.id, "learned", "")
    book.finish(learned, completed=True)
    assert learned.phase == "completed"
    owner.close()
    backup = shutil.copytree(tmp_path / "owner", tmp_path / "cold")
    restored = shutil.copytree(backup, tmp_path / "restored")
    replacement = knowledge_workspace.KnowledgeWorkspaceOwner(restored / relative, person_id="owner",
                                                               application=lambda: None)
    scoped = replacement._workspace("work")
    assert scoped.settings.load() == policies
    assert scoped.book.learned() == {("local", "prior")}
    assert scoped.book.recent() == [{"id": task.id, "kind": "learn", "phase": "unconfirmed",
                                     "beichen_run_id": task.run_id, "error": WRITE_UNCONFIRMED}]
    assert not replacement._workspace("other-work").book.recent()
    assert not replacement._workspace("other-work").book.learned()
    visitor = knowledge_workspace.KnowledgeWorkspaceOwner(restored / relative, person_id="different-owner",
                                                           application=lambda: None)
    assert visitor._workspace("work").settings.load() == default_knowledge_settings()
    assert not visitor._workspace("work").book.recent() and not visitor._workspace("work").book.learned()
    assert native_calls == ["xingshi.knowledge.write", "xingshi.knowledge.list"]


def test_native_pages_use_actual_offsets_and_selected_revisions(tmp_path):
    rows = [_row("selected", content="body"), _row("next", content="a second entry")]
    page = checked_page({"records": rows[:1], "total": 2, "next_offset": 1}, 0, 20, full=True)
    assert page["next_offset"] == 1 and page["records"][0]["content"] == "body"
    with pytest.raises(KnowledgeError, match="knowledge.store_page_invalid"):
        checked_page({"records": rows[:1], "total": 2, "next_offset": 20}, 0, 20, full=True)

    settings = KnowledgeSettings(tmp_path / "settings.json")
    save = {**default_knowledge_settings(), "related_limit": 3}
    assert settings.save(save) == settings.load()
    with pytest.raises(KnowledgeError, match="knowledge.settings_invalid"):
        settings.save({**save, "fields": save["fields"] * 2})
    assert settings.load() == save

    book = TaskBook(person_id="owner", workspace_id="workspace", require_complete_source=True,
                    load_policy=lambda: LearningPolicy.from_settings(settings.load()))
    task = book.create("internalize", pending=frozenset({("selected", 1)}))
    book.prepare(task)
    content = '"\\\u4e2d\n' * 240
    keys = {"sources": [{"id": "selected", "revision": 1}]}
    args = {"scope": "temporary", "id": "selected", "revision": 1}
    total = len(content.encode("utf-8"))
    seen = []

    def native(operation, arguments):
        seen.append((operation, arguments))
        if operation == "xingshi.knowledge.read":
            start = arguments.get("byte_offset", 0)
            remaining = content.encode("utf-8")[start:].decode("utf-8")
            return _row("selected", content=remaining, byte_offset=start, next_offset=None, total_bytes=total,
                        field_schema_snapshot=save["fields"][2:3], custom_fields={"source": ["fixture page 1"]})
        assert operation == "xingshi.knowledge.internalize" and arguments["related_limit"] == 3
        return {"record": _row("formal-new", content="formal"), "disposition": "created", "related": [],
                "internalized": [{"id": "selected", "revision": 1}]}

    assert invoke_store_tool(book, task, native, "internalize", keys, budget=560)["code"] == "knowledge.entry_read_required"
    assert invoke_store_tool(book, task, native, "internalize", {"sources": [{"id": "selected", "revision": 2}]},
                             budget=560)["code"] == "knowledge.pending_revision_not_selected"
    assert not seen
    field_page = invoke_store_tool(book, task, native, "read", dict(args, field_offset=0), budget=560)
    assert field_page["custom_fields"] == {"source": ["fixture page 1"]}
    assert invoke_store_tool(book, task, native, "internalize", keys, budget=560)["code"] == "knowledge.entry_read_required"
    offset, text = 0, []
    while offset is not None:
        read = invoke_store_tool(book, task, native, "read", dict(args, byte_offset=offset), budget=560)
        assert read["byte_offset"] == offset and json_bytes(read) <= 560
        text.append(read["content"])
        offset = read["next_offset"]
    assert len(text) > 1 and "".join(text) == content
    assert invoke_store_tool(book, task, native, "internalize", keys, budget=560)["internalized"] == keys["sources"]
    book.finish(task, completed=True)
    assert task.phase == "completed"
