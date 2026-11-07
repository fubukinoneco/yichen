from __future__ import annotations

import json
import shutil
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from core.beichen_hub import (
    BeichenApplication,
    LLMCoreMaintenanceConfig,
)

from .test_native_frontend import TEST_ACCESS_TOKEN, request_json


def claim_for_run(
    base_url: str,
    run_id: str,
    *,
    response_kind: str = "final",
) -> dict:
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        _, value = request_json(
            base_url + "/api/responses?consumer_id=deepseek-mock&limit=20"
        )
        for delivery in value["deliveries"]:
            response = delivery["response"]
            request_json(
                base_url + "/api/responses/ack",
                method="POST",
                payload={
                    "response_id": response["response_id"],
                    "consumer_id": value["consumer_id"],
                    "lease_id": delivery["lease_id"],
                },
            )
            if response["run_id"] == run_id and response["kind"] == response_kind:
                return response
        time.sleep(0.02)
    raise AssertionError(f"no response for run {run_id}")


def test_deepseek_adapter_webui_tool_loop(
    tmp_path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    requests: list[dict] = []
    request_paths: list[str] = []
    request_authorizations: list[str | None] = []
    monkeypatch.setenv(
        "YICHEN_LLM_DEEPSEEK_E2E_KEY",
        "sk-local-integration-test",
    )
    monkeypatch.setenv("NO_PROXY", "127.0.0.1,localhost")
    monkeypatch.setenv("no_proxy", "127.0.0.1,localhost")

    class DeepSeekHandler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            length = int(self.headers["Content-Length"])
            body = json.loads(self.rfile.read(length))
            requests.append(body)
            request_paths.append(self.path)
            request_authorizations.append(self.headers["Authorization"])
            user_text = "\n".join(
                str(item.get("content") or "")
                for item in body["messages"]
                if item["role"] == "user"
            )
            if "工具闭环验收" not in user_text:
                message = {"content": "北辰真实链路正常"}
                finish_reason = "stop"
            elif any(
                item["role"] == "tool" and item.get("tool_call_id") == "call-health"
                for item in body["messages"]
            ):
                receipt = next(
                    json.loads(item["content"])
                    for item in body["messages"]
                    if item["role"] == "tool" and item.get("tool_call_id") == "call-health"
                )
                message = {"content": (
                    "北辰中枢健康状态正常。"
                    if receipt["status"] == "succeeded"
                    else "健康检查调用失败。"
                )}
                finish_reason = "stop"
            else:
                health_disclosed = any(
                    tool["function"]["name"] == "beichen_health_check"
                    for tool in body.get("tools", [])
                )
                message = {
                    "content": "正在检查健康状态。",
                    "tool_calls": [
                        {
                            "id": "call-health" if health_disclosed else "call-describe",
                            "type": "function",
                            "function": {
                                "name": (
                                    "beichen_health_check" if health_disclosed
                                    else "beichen_describe_capability"
                                ),
                                "arguments": (
                                    "{}" if health_disclosed
                                    else json.dumps({"name": "beichen.health.check"})
                                ),
                            },
                        }
                    ],
                }
                finish_reason = "tool_calls"
            payload = json.dumps(
                {
                    "id": f"mock-{len(requests)}",
                    "choices": [
                        {
                            "message": message,
                            "finish_reason": finish_reason,
                        }
                    ],
                    "usage": {
                        "prompt_tokens": 10,
                        "completion_tokens": 5,
                        "total_tokens": 15,
                    },
                }
            ).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, format, *args) -> None:
            del format, args

    server = ThreadingHTTPServer(("127.0.0.1", 0), DeepSeekHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    config_dir = tmp_path / "core_config"
    config_dir.mkdir()
    source_config = Path(__file__).resolve().parents[2] / "core" / "llm_core" / "config"
    shutil.copy(source_config / "runtime.json", config_dir / "runtime.json")
    shutil.copy(source_config / "debug.json", config_dir / "debug.json")
    channels = json.loads((source_config / "channels.json").read_text(encoding="utf-8"))
    for channel in channels["channels"]:
        channel["enabled"] = channel["channel_id"] == "deepseek"
        if channel["channel_id"] == "deepseek":
            channel["base_url"] = f"http://127.0.0.1:{server.server_address[1]}"
            channel["credential_ref"] = "env:YICHEN_LLM_DEEPSEEK_E2E_KEY"
            assert [model["model_id"] for model in channel["models"]] == [
                "deepseek_flash"
            ]
    (config_dir / "channels.json").write_text(
        json.dumps(channels, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )

    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = app.create_native_frontend(
        port=0,
        access_token=TEST_ACCESS_TOKEN,
    )
    app.start()
    frontend.start()
    try:
        _, settings = request_json(frontend.url + "/api/settings")
        assert settings["selected"] == {
            "channel_id": "deepseek",
            "model_id": "deepseek_flash",
        }
        _, normal = request_json(
            frontend.url + "/api/chat",
            method="POST",
            payload={
                "text": "请只回复：北辰真实链路正常",
                "session_id": "mock-normal",
            },
        )
        normal_response = claim_for_run(
            frontend.url,
            normal["run_id"],
        )
        assert normal_response["items"][0]["text"] == "北辰真实链路正常"

        _, tool = request_json(
            frontend.url + "/api/chat",
            method="POST",
            payload={
                "text": ("工具闭环验收：必须调用 beichen_health_check。"),
                "session_id": "mock-tool",
            },
        )
        tool_response = claim_for_run(frontend.url, tool["run_id"])
        assert tool_response["items"][0]["text"] == "北辰中枢健康状态正常。"
        _, traces = request_json(
            frontend.url + f"/api/trace?run_id={tool['run_id']}&limit=500"
        )
        categories = {item["category"] for item in traces["records"]}
        assert {"tool_call", "tool_result", "model_output"} <= categories

        assert len(requests) == 4
        assert request_paths == ["/chat/completions"] * 4
        assert request_authorizations == ["Bearer sk-local-integration-test"] * 4
        assert {request["model"] for request in requests} == {"deepseek-v4-flash"}
        assert all(
            request["thinking"] == {"type": "disabled"} for request in requests
        )
        assert any(
            tool["function"]["name"] == "beichen_health_check"
            for request in requests
            for tool in request.get("tools", [])
        )
        receipts = {
            item["tool_call_id"]: json.loads(item["content"])
            for item in requests[-1]["messages"]
            if item["role"] == "tool"
        }
        assert set(receipts) == {"call-describe", "call-health"}
        assert all(receipt["status"] == "succeeded" for receipt in receipts.values())
        assert receipts["call-describe"]["output"]["target_id"] == "beichen.health.check"
        assert "counts.active/queued/waiting" in (
            receipts["call-describe"]["output"]["definition"]["description"]
        )
    finally:
        frontend.stop()
        app.stop()
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
