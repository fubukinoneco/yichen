from __future__ import annotations

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from time import monotonic
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError, ToolCapability
from core.conversation_framework.tools import SIBLING_CREATE_DESCRIPTOR_REF, sibling_title
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


def _scope(session):
    return {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}


@pytest.mark.parametrize("arguments", [
    {}, {"title": " "}, {"title": 7}, {"title": "wrong\0title"}, {"title": "a" * 129},
    {"title": "X", "project_id": "f" * 32}, {"title": "X", "permission_mode": "full"},
    {"title": "X", "subject_id": "admin"}, {"title": "X", "mutation_id": "a" * 32},
])
def test_sibling_title_rejects_non_title_authority(arguments):
    with pytest.raises(FrameworkError, match="sibling_arguments_invalid"):
        sibling_title(arguments)


def test_sibling_creation_uses_real_guarded_gateway_and_conversation_receipts(tmp_path):
    seen_outcomes = []
    physical_calls = []
    task_allowlists = []
    proposals = {}
    admin = FrameworkActor("operator", "local-workspace", core_admin=True)
    actor = [admin]

    class LoopbackModel(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            last = wire["messages"][-1]
            if last["role"] == "tool":
                seen_outcomes.append(json.loads(last["content"]))
                message = {"content": "Tool response received"}
                finish_reason = "stop"
            else:
                [declaration] = wire["tools"]
                function = declaration["function"]
                assert set(function["parameters"]["properties"]) == {"title"}
                assert function["parameters"]["additionalProperties"] is False
                message = {"content": "", "tool_calls": [{"id": "call_sibling", "type": "function", "function": {
                    "name": function["name"], "arguments": json.dumps(proposals[last["content"]]),
                }}]}
                finish_reason = "tool_calls"
            body = json.dumps({"choices": [{"message": message, "finish_reason": finish_reason}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), LoopbackModel)
    provider_thread = Thread(target=provider.serve_forever, daemon=True)
    provider_thread.start()
    runtime, *_ = _runtime(tmp_path, configured=False)

    def host_factory(**kwargs):
        task_allowlists.append(kwargs["task_port_non_web_tool_refs"])
        return prepare_workbench_v2_production_host(**kwargs)

    def framework_factory(*, roots, model_options, tool_options):
        def policy(_, __, ref, arguments):
            if ref == SIBLING_CREATE_DESCRIPTOR_REF and arguments == {"title": "Allowed custom"}:
                return ToolCapability("approvable", custom="allow", effect_revision="test-owner-policy.v1")
            return ToolCapability("denied")

        owner = ConversationFramework(roots.data_root.parent / "framework", resolve_actor=lambda: actor[0],
            model_options=model_options,
            tool_options=lambda: tuple(ref for ref in tool_options() if ref == SIBLING_CREATE_DESCRIPTOR_REF),
            policy_capability=policy)
        create = owner.create_sibling

        def observe_create(binding, *, mutation_id, title):
            physical_calls.append((binding.conversation_id, title, mutation_id))
            receipt = create(binding, mutation_id=mutation_id, title=title)
            if title == "Lost reply":
                raise FrameworkError("session_create_unknown")
            return receipt

        owner.create_sibling = observe_create
        return owner

    runtime._host_factory = host_factory
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime._interactive_framework_factory = framework_factory

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, (operation, result.failure, runtime._request_failure_diagnostics.recent(limit=2))
        return result.completed

    def framework(operation, **payload):
        return call("conversation.framework." + operation, payload)

    def create_session(title, mode, project_id=None):
        return framework("session.create", mutation_id=uuid4().hex, title=title,
            permission_mode=mode, project_id=project_id)["session"]

    def start(session, text, **arguments):
        proposals[text] = arguments
        request = {**_scope(session), "request_id": uuid4().hex, "text": text}
        return request, call("llm.interactive.turn.start", request)

    def events_until(session, turn, predicate):
        deadline = monotonic() + 12
        cursor = 0
        events = []
        while monotonic() < deadline:
            page = call("llm.interactive.events.read", {**_scope(session), "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            events.extend(event for event in page["events"] if event["payload"].get("turn_id") == turn["turn_id"])
            if any(predicate(event) for event in events):
                return events
        pytest.fail(f"Missing event for {turn['turn_id']}: {events}")

    def terminal(session, turn, expected):
        terminal_states = {"completed", "failed", "interrupted", "unknown"}
        events = events_until(session, turn,
            lambda event: event["kind"] == "turn.state" and event["payload"]["state"] in terminal_states)
        assert events[-1]["payload"]["state"] == expected, events
        return events

    def approve(session, turn, decision):
        events = events_until(session, turn, lambda event: event["kind"] == "approval.requested")
        pending = next(event["payload"] for event in events if event["kind"] == "approval.requested")
        assert pending["ref"] == SIBLING_CREATE_DESCRIPTOR_REF and pending["mode"] == "user_approval"
        assert pending["preview"]["title"] == proposals[turn["text"]]["title"]
        assert len(physical_calls) == 0
        request = {**_scope(session), "decision": decision,
            **{key: pending[key] for key in ("approval_id", "action_sha256", "permission_revision")}}
        return framework("approval.resolve", **request)

    try:
        runtime.start()
        settings = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        providers = call("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="loopback-sibling-model")
        setup["expected_revision"] = providers["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
            credential_value="test-loopback-only")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        apply_fixture_channel(runtime, setup)
        model = provider_model_option_ref("backup_chat", "backup_model")
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "sibling-test-default-model",
            "expected_settings_revision": settings["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": model}})["disposition"] == "applied"
        assert SIBLING_CREATE_DESCRIPTOR_REF in runtime._host.interactive_tool_refs()
        assert task_allowlists and all(SIBLING_CREATE_DESCRIPTOR_REF not in refs
            for ports in task_allowlists for refs in ports.values())

        project = framework("project.create", mutation_id=uuid4().hex, title="Project")
        project_id = project["project"]["project_id"]
        user = create_session("User source", "user_approval", project_id)

        _, denied = start(user, "deny", title="Denied child")
        approve(user, denied, "deny")
        terminal(user, denied, "completed")
        assert not physical_calls
        assert {row["title"] for row in framework("session.list", project_id=project_id)["sessions"]} == {"User source"}

        request, allowed = start(user, "approve", title="Approved sibling")
        approve(user, allowed, "approve")
        events = terminal(user, allowed, "completed")
        assert "consumed" in {event["payload"].get("status") for event in events if event["kind"] == "approval.resolved"}
        assert call("llm.interactive.turn.start", request) == allowed
        assert len(physical_calls) == 1 and seen_outcomes[-1]["effect"] is True
        sibling = seen_outcomes[-1]["result"]
        assert sibling["title"] == "Approved sibling" and sibling["project_id"] == project_id
        assert sibling["permission_mode"] == "user_approval" and sibling["logical_project"] is False
        new_scope = {key: sibling[key] for key in ("project_id", "conversation_id")}
        assert call("llm.interactive.events.read", new_scope)["events"] == []
        assert framework("agent.view", **new_scope)["manager_uid"] is None

        auto = create_session("Automatic source", "auto_review")
        _, direct = start(auto, "auto", title="Independent sibling")
        events = terminal(auto, direct, "completed")
        assert all(event["kind"] != "approval.requested" for event in events)
        independent = seen_outcomes[-1]["result"]
        assert independent["logical_project"] is True and independent["project_id"] != auto["project_id"]
        assert independent["permission_mode"] == "auto_review"

        custom = create_session("Custom source", "custom", project_id)
        _, unconfigured = start(custom, "custom-denied", title="Denied custom")
        terminal(custom, unconfigured, "completed")
        assert len(physical_calls) == 2
        _, configured = start(custom, "custom-allowed", title="Allowed custom")
        terminal(custom, configured, "completed")
        assert len(physical_calls) == 3 and seen_outcomes[-1]["result"]["permission_mode"] == "custom"

        full = create_session("Full source", "full", project_id)
        _, forged = start(full, "forge", title="Wrong scope", project_id="e" * 32, permission_mode="full")
        terminal(full, forged, "failed")
        assert len(physical_calls) == 3

        assert call("llm.interactive.model_options", _scope(full))["default_model_option_ref"] == model
        actor[0] = FrameworkActor(admin.subject_id, admin.workspace_id,
            features=frozenset({"session.read", "session.send", "project.read", "tool.execute"}),
            model_refs=frozenset({model}), tool_refs=frozenset({SIBLING_CREATE_DESCRIPTOR_REF}), permission_revision=1)
        _, limited = start(full, "limited", title="Outside ceiling")
        events = events_until(full, limited, lambda event: event["kind"] == "turn.state"
            and event["payload"]["state"] in {"completed", "failed"})
        assert events[-1]["payload"]["state"] != "unknown" and len(physical_calls) == 3
        actor[0] = admin

        request, uncertain = start(full, "loss", title="Lost reply")
        terminal(full, uncertain, "unknown")
        assert call("llm.interactive.turn.start", request) == uncertain
        assert [row["title"] for row in framework("session.list", project_id=project_id)["sessions"]].count("Lost reply") == 1
        assert len(physical_calls) == 4
    finally:
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            provider_thread.join(5)
    assert runtime.terminal_zero_active
