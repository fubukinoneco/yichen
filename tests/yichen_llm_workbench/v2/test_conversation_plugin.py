from __future__ import annotations

from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from time import monotonic
from uuid import uuid4

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor
from core.conversation_framework.tools import PLUGIN_SKILL_DESCRIPTOR_REF
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


@pytest.mark.parametrize("veto", [False, True])
def test_plugin_material_and_skill_document_reach_only_the_selected_conversation_model(tmp_path, veto):
    source = tmp_path / "selected-plugin"
    source.mkdir()
    (source / "yichen-plugin.json").write_text(json.dumps({
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "proof.plugin", "version": "1",
        "display_name": "Scoped material", "files": ["note.txt", "skill.md", "mcp.json"],
        "skills": ["skill.md"], "mcp_configs": ["mcp.json"],
        "prompt_contributions": [{"contribution_id": "fixture", "slot": "task_context", "material": "note.txt"}],
        "extension_api_version": 1,
        "lifecycle": [
            {"phase": "after_tool", "hook_id": "skill_complete", "descriptor_ref": PLUGIN_SKILL_DESCRIPTOR_REF,
             "outcome": "succeeded", "label": "Scoped skill observed"},
            {"phase": "after_turn", "hook_id": "turn_complete", "outcome": "completed", "label": "Scoped turn ended"},
            *([{"phase": "before_tool", "hook_id": "deny_skill", "descriptor_ref": PLUGIN_SKILL_DESCRIPTOR_REF,
                "action": "deny"}] if veto else []),
        ],
    }), encoding="utf-8")
    (source / "note.txt").write_text("plugin-material-sentinel", encoding="utf-8")
    (source / "skill.md").write_text("plugin-skill-document-sentinel", encoding="utf-8")
    (source / "mcp.json").write_text('{"command":"must-not-run"}', encoding="utf-8")

    seen = []
    tool_outcomes = []
    task_allowlists = []
    skill_tool = "wb_" + sha256(PLUGIN_SKILL_DESCRIPTOR_REF.encode()).hexdigest()[:32]
    actor = FrameworkActor("local-operator", "local-workspace", core_admin=True)

    class LoopbackModel(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seen.append(wire)
            last = wire["messages"][-1]
            tools = [item["function"]["name"] for item in wire.get("tools", ())]
            if last["role"] == "tool":
                tool_outcomes.append(json.loads(last["content"]))
                message, reason = {"content": "Skill result observed"}, "stop"
            elif last["content"] in {"selected turn", "forged skill"}:
                assert skill_tool in tools
                context = next(item for item in wire["messages"] if item["content"].startswith("Selected plugin material"))
                assert context["role"] == "user"
                material = json.loads(context["content"].split(": ", 1)[1])
                assert [row["text"] for row in material["contributions"]] == ["plugin-material-sentinel"]
                assert "plugin-skill-document-sentinel" not in context["content"]
                assert "plugin-material-sentinel" not in wire["messages"][0]["content"]
                ref = material["skills"][0]["skill_ref"] if last["content"] == "selected turn" else "f" * 32
                message = {"content": "", "tool_calls": [{"id": uuid4().hex, "type": "function", "function": {
                    "name": skill_tool, "arguments": json.dumps({"skill_ref": ref}),
                }}]}
                reason = "tool_calls"
            else:
                assert skill_tool not in tools
                assert all("plugin-material-sentinel" not in item["content"] for item in wire["messages"])
                assert "must-not-run" not in json.dumps(wire)
                message, reason = {"content": "No plugin material"}, "stop"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    provider = ThreadingHTTPServer(("127.0.0.1", 0), LoopbackModel)
    thread = Thread(target=provider.serve_forever, daemon=True)
    thread.start()
    runtime, *_ = _runtime(tmp_path, configured=False)

    def framework_factory(*, roots, model_options, tool_options):
        return ConversationFramework(roots.data_root.parent / "framework", resolve_actor=lambda: actor,
            model_options=model_options, tool_options=lambda: tuple(ref for ref in tool_options()
                                                                  if ref == PLUGIN_SKILL_DESCRIPTOR_REF),
            plugin_data_root=roots.data_root.parent / "plugins", select_plugin_directory=lambda: source)

    def host_factory(**kwargs):
        task_allowlists.append(kwargs["task_port_non_web_tool_refs"])
        return prepare_workbench_v2_production_host(**kwargs)

    runtime._host_factory = host_factory
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime._interactive_framework_factory = framework_factory

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, (operation, result.failure)
        return result.completed

    def framework(operation, **payload):
        return call("conversation.framework." + operation, payload)

    def session(title):
        row = framework("session.create", mutation_id=uuid4().hex, project_id=None,
                        permission_mode="full", title=title)["session"]
        return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

    def run(scope, text, *, without_plugins=False):
        receipt = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": text,
            **({"without_plugins": True} if without_plugins else {})})
        cursor = 0
        events = []
        deadline = monotonic() + 12
        while monotonic() < deadline:
            page = call("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            events.extend(page["events"])
            for event in page["events"]:
                payload = event["payload"]
                if (event["kind"] == "turn.state" and payload["turn_id"] == receipt["turn_id"]
                        and payload["state"] in {"completed", "failed", "interrupted", "unknown"}):
                    assert payload["state"] == "completed", payload
                    return [item for item in events if item["payload"].get("turn_id") == receipt["turn_id"]]
        raise AssertionError("missing terminal receipt")

    try:
        runtime.start()
        settings = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        providers = call("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="loopback-plugin-model")
        setup["expected_revision"] = providers["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
            credential_value="fixture-loopback-only")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        apply_fixture_channel(runtime, setup)
        model = provider_model_option_ref("backup_chat", "backup_model")
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "plugin-test-model", "expected_settings_revision": settings["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": model}})["disposition"] == "applied"
        assert PLUGIN_SKILL_DESCRIPTOR_REF in runtime._host.interactive_tool_refs()
        assert all(PLUGIN_SKILL_DESCRIPTOR_REF not in refs for ports in task_allowlists for refs in ports.values())

        preview = framework("plugin.import.preview", request_id=uuid4().hex)
        installed = framework("plugin.import.commit", mutation_id=uuid4().hex, preview_id=preview["preview_id"],
                              expected_revision=preview["revision"])
        assert installed["plugin"]["mcp_state"] == "owner_required"
        enabled = framework("plugin.enable", mutation_id=uuid4().hex, expected_revision=installed["revision"],
                            plugin_id="proof.plugin", enabled=True)
        chosen, other = session("Chosen"), session("Other")
        def notices(events):
            return [(event["kind"], notice["hook_id"]) for event in events
                    for notice in event["payload"].get("plugin_notices", ())]

        assert not notices(run(other, "other conversation"))
        framework("plugin.selection.update", **chosen, mutation_id=uuid4().hex,
                  expected_revision=0, plugin_ids=["proof.plugin"])
        events = run(chosen, "selected turn")
        if veto:
            assert tool_outcomes[0] == {"error": "tool_denied", "executed": False, "reason_code": "plugin_policy_denied"}
            assert not any(event["kind"] == "approval.requested" for event in events)
            assert notices(events) == [("turn.state", "turn_complete")]
        else:
            assert tool_outcomes[0]["result"]["text"] == "plugin-skill-document-sentinel"
            assert tool_outcomes[0]["effect"] is False
            assert notices(events) == [("tool.state", "skill_complete"), ("turn.state", "turn_complete")]
        events = run(chosen, "forged skill")
        expected_denial = {"error": "tool_denied", "executed": False,
            **({"reason_code": "plugin_policy_denied"} if veto else {})}
        assert tool_outcomes[1] == expected_denial
        assert notices(events) == [("turn.state", "turn_complete")]
        assert not notices(run(chosen, "explicitly without plugins", without_plugins=True))
        framework("plugin.enable", mutation_id=uuid4().hex, expected_revision=enabled["revision"],
                  plugin_id="proof.plugin", enabled=False)
        assert framework("plugin.selection.read", **chosen)["plugin_ids"] == []
        assert not notices(run(chosen, "after disable"))
        assert len(seen) == 7
    finally:
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            thread.join(5)
    assert runtime.terminal_zero_active
