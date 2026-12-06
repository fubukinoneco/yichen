"""Native Beichen chat, real tools and real adapter; no network or installed identity."""

import json
import threading

from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.llm_core.contracts import ErrorInfo
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.http_transport import HttpTransport
from core.llm_core.remote_call.providers.deepseek.continuation import DeepSeekToolContinuation

from .test_deepseek_default_channel import USER_FLASH_MODEL
from .test_sidecar_application import (
    CaptureResponder, _pin_test_primary_chat, _start_with_trusted_activity_host,
    conversation_request, resource_fixture,
)


def test_native_thinking_tool_subturns_and_redacted_model_terminal(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    catalog_path = roots.resource_root / "core/llm_core/config/channels.json"
    catalog = json.loads(catalog_path.read_text(encoding="utf-8"))
    channel = next(row for row in catalog["channels"] if row["channel_id"] == "deepseek")
    channel.update(enabled=True, credential_ref="env:YICHEN_LLM_DEEPSEEK_SYNTHETIC", base_url="https://api.deepseek.com",
                   models=[{**USER_FLASH_MODEL, "default_parameters": {"thinking": {"type": "enabled"}}}])
    catalog_path.write_text(json.dumps(catalog), encoding="utf-8")
    _pin_test_primary_chat(roots)
    roles_path = roots.data_root / "runtime_state/beichen_hub/native_frontend.json"
    roles = json.loads(roles_path.read_text(encoding="utf-8"))
    roles["roles"]["primary_chat"].update(channel_id="deepseek", model_id="deepseek_flash")
    roles_path.write_text(json.dumps(roles), encoding="utf-8")
    monkeypatch.setenv("YICHEN_LLM_DEEPSEEK_SYNTHETIC", "sk-test-native")

    actions = [
        ("beichen_explore_package", {"package_id": "beichen.behavior.communication"}),
        ("beichen_explore_package", {"package_id": "beichen.behavior.creation"}),
        ("beichen_describe_capability", {"name": "engineering.fs.read_text"}),
        ("beichen_describe_capability", {"name": "engineering.fs.write_text"}),
        ("beichen_explore_package", {"package_id": "beichen.behavior.system"}),
        ("beichen_describe_capability", {"name": "beichen.health.check"}),
        ("beichen_health_check", {}),
        ("beichen_describe_capability", {"name": "engineering.fs.list_directory"}),
    ]
    observed = []
    private_error = "synthetic upstream body must not reach a chat response"

    def wire(_transport, method, path, *, json_body, **_options):
        assert (method, path, json_body["model"]) == ("POST", "/chat/completions", "deepseek-v4-flash")
        assert json_body["thinking"] == {"type": "enabled"}
        messages = json_body["messages"]
        tools = [message for message in messages if message["role"] == "tool"]
        assistants = [message for message in messages if message.get("tool_calls")]
        scenario = "reject" if "scenario-reject" in str(messages) else "complete"
        prefix = f"private-thinking-{scenario}-"
        observed.append((scenario, [json.loads(item["content"])["status"] for item in tools]))
        if any(item.get("reasoning_content") != f"{prefix}{i}" for i, item in enumerate(assistants)):
            raise ProviderError(ErrorInfo(code="REMOTE-002", module="REMOTE", message=private_error))
        assert [item["tool_call_id"] for item in tools] == [
            call["id"] for assistant in assistants for call in assistant["tool_calls"]
        ]
        index = len(assistants)
        if index == len(actions):
            message, finish = {"content": "eight receipts completed"}, "stop"
        else:
            names = {tool["function"]["name"] for tool in json_body["tools"]}
            name, args = actions[index]
            assert name in names
            call = {"id": f"call-{index}", "type": "function",
                    "function": {"name": name, "arguments": json.dumps(args, separators=(",", ":"))}}
            message, finish = {"reasoning_content": f"{prefix}{index}", "tool_calls": [call]}, "tool_calls"
        return {"id": f"r-{index}", "choices": [{"message": message, "finish_reason": finish}]}

    monkeypatch.setattr(HttpTransport, "request_json", wire)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    try:
        for scenario in ("complete", "reject"):
            request = conversation_request(f"continuation-{scenario}")
            request.payload.update(text=f"scenario-{scenario}", session_id=f"session-{scenario}")
            reply = CaptureResponder()
            with monkeypatch.context() as patch:
                if scenario == "reject":
                    # Lose just the eighth assistant subturn, after the tool already succeeded.
                    lookup = DeepSeekToolContinuation.lookup
                    patch.setattr(DeepSeekToolContinuation, "lookup", lambda self, route, calls:
                        None if calls and calls[0].call_id == "call-7" else lookup(self, route, calls))
                sidecar.handle(request, reply, threading.Event())
            steps = [results for attempt, results in observed if attempt == scenario]
            assert steps == [["succeeded"] * n for n in range(9)], (reply.failure, steps)
            if scenario == "complete":
                assert reply.failure is None and reply.result["status"] == "completed"
                assert ("delta", {"kind": "text", "text": "eight receipts completed"}) in reply.events
            else:
                assert reply.failure == ("beichen.agent_model_failed", False)
                status = next(payload for _, payload in reply.events if payload.get("item_id") == "model-failure")
                assert status["text"] == "模型调用失败：远程请求参数错误（REMOTE-002）"
                stored = sidecar.conversation_history.list_messages(
                    workspace_id="workspace-01", actor_id="person-01", session_id=f"session-{scenario}"
                )
                assert any(item["label"] == status["text"] and item["state"] == "failed"
                           for item in stored["messages"][-1]["progress"])
                assert private_error not in str(stored)
            assert "private-thinking-" not in str(reply.events)
            assert private_error not in str(reply.events)
    finally:
        sidecar.stop()
