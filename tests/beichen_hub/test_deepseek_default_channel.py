from __future__ import annotations

import json
import shutil
from pathlib import Path

import httpx
import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import _prepare_llm_config
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.config_store import ConfigStore
from core.llm_core.remote_call.base import ProviderError, own_tool_continuation
from core.llm_core.contracts import (
    ChannelConfig,
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMRequest,
    LLMRoute,
    MediaSettings,
    Operation,
    RuntimeConfig,
    ToolCall,
    ToolDefinition,
)
from core.llm_core.remote_call.http_transport import HttpTransport
from core.llm_core.remote_call.providers.deepseek.adapter import DeepSeekAdapter
from core.llm_core.remote_call.providers.deepseek.continuation import DeepSeekToolContinuation


PROJECT_ROOT = Path(__file__).resolve().parents[2]
PRODUCTION_CONFIG = PROJECT_ROOT / "core" / "llm_core" / "config"
USER_FLASH_MODEL = {
    "model_id": "deepseek_flash",
    "provider_model": "deepseek-v4-flash",
    "operations": ["chat"],
    "capabilities": ["tool_calling", "streaming"],
    "default_parameters": {"thinking": {"type": "disabled"}},
}


def _config_roots(tmp_path: Path) -> tuple[Path, Path, SidecarRoots]:
    resource_root = tmp_path / "resources"
    source = resource_root / "core" / "llm_core" / "config"
    data_root = tmp_path / "data"
    target = data_root / "config" / "llm_core"
    shutil.copytree(PRODUCTION_CONFIG, source)
    shutil.copytree(source, target)
    return source, target, SidecarRoots.resolve(str(data_root), str(resource_root))


def _update_deepseek(
    path: Path,
    *,
    base_url: str = "https://api.deepseek.com",
    models: list[dict[str, object]] | None = None,
) -> None:
    payload = json.loads(path.read_text(encoding="utf-8"))
    deepseek = next(
        channel
        for channel in payload["channels"]
        if channel["channel_id"] == "deepseek"
    )
    deepseek.update(
        {
            "enabled": False,
            "base_url": base_url,
            "api_key": "existing-user-key",
            "max_concurrent": 3,
            "headers": {"X-User-Header": "preserve"},
            "models": [] if models is None else models,
            "options": {
                "api_variant": "openai_chat_completions",
                "user_option": "preserve",
            },
        }
    )
    path.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def test_prepare_config_keeps_official_empty_stub_and_user_fields(
    tmp_path: Path,
) -> None:
    _, target, roots = _config_roots(tmp_path)
    _update_deepseek(target / "channels.json")
    route_path = roots.data_root / "state" / "native_frontend.json"
    route_path.parent.mkdir(parents=True, exist_ok=True)
    route_path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "roles": {
                    "primary_chat": {
                        "enabled": True,
                        "channel_id": "openai",
                        "model_id": "user-model",
                    }
                },
            }
        ),
        encoding="utf-8",
    )
    route_before = route_path.read_bytes()

    assert _prepare_llm_config(roots) == target

    deepseek = next(
        channel
        for channel in ConfigStore(target).load_channels().channels
        if channel.channel_id == "deepseek"
    )
    assert deepseek.enabled is False
    assert deepseek.api_key == "existing-user-key"
    assert deepseek.max_concurrent == 3
    assert deepseek.headers == {"X-User-Header": "preserve"}
    assert deepseek.options == {
        "api_variant": "openai_chat_completions",
        "user_option": "preserve",
    }
    assert deepseek.models == []
    assert route_path.read_bytes() == route_before
    first = (target / "channels.json").read_bytes()
    _prepare_llm_config(roots)
    assert (target / "channels.json").read_bytes() == first


def test_fresh_catalog_keeps_packaged_channel_without_models(
    tmp_path: Path,
) -> None:
    source, target, roots = _config_roots(tmp_path)
    before = (target / "channels.json").read_bytes()

    _prepare_llm_config(roots)

    assert (source / "channels.json").read_bytes() == before
    before_model = next(channel for channel in json.loads(before)["channels"] if channel["channel_id"] == "deepseek")
    after_model = next(channel for channel in ConfigStore(target).load_registered_channels().channels
                       if channel.channel_id == "deepseek")
    assert after_model == type(after_model).model_validate(before_model)
    assert after_model.models == []


@pytest.mark.parametrize(
    ("base_url", "models"),
    [
        ("https://private.example/v1", []),
        ("https://api.deepseek.com", [USER_FLASH_MODEL]),
        (
            "https://api.deepseek.com",
            [
                {
                    "model_id": "user_model",
                    "provider_model": "user-provider-model",
                    "operations": ["chat"],
                    "capabilities": ["tool_calling"],
                    "default_parameters": {"temperature": 0.2},
                }
            ],
        ),
    ],
)
def test_custom_or_populated_deepseek_channel_is_never_rewritten(
    tmp_path: Path,
    base_url: str,
    models: list[dict[str, object]],
) -> None:
    _, target, roots = _config_roots(tmp_path)
    _update_deepseek(
        target / "channels.json",
        base_url=base_url,
        models=models,
    )

    _prepare_llm_config(roots)

    deepseek = next(
        channel
        for channel in ConfigStore(target).load_channels().channels
        if channel.channel_id == "deepseek"
    )
    assert deepseek.base_url == base_url
    assert [model.model_id for model in deepseek.models] == [
        str(model["model_id"]) for model in models
    ]
    assert deepseek.api_key == "existing-user-key"


def test_user_configured_deepseek_transport_preserves_wire_contract_on_tool_continuation(
    tmp_path: Path,
) -> None:
    packaged = next(
        channel
        for channel in ConfigStore(PRODUCTION_CONFIG).load_channels().channels
        if channel.channel_id == "deepseek"
    )
    active = ChannelConfig.model_validate(
        {
            **packaged.model_dump(mode="json"),
            "enabled": True,
            "api_key": "sk-test",
            "models": [USER_FLASH_MODEL],
        }
    )
    observed: list[tuple[str, str | None, dict[str, object]]] = []

    def handler(request: httpx.Request) -> httpx.Response:
        observed.append(
            (
                request.url.path,
                request.headers.get("Authorization"),
                json.loads(request.content),
            )
        )
        if len(observed) == 1:
            return httpx.Response(
                200,
                json={
                    "id": "deepseek-tool-call",
                    "choices": [
                        {
                            "message": {
                                "content": None,
                                "tool_calls": [
                                    {
                                        "id": "call-status",
                                        "type": "function",
                                        "function": {
                                            "name": "read_status",
                                            "arguments": "{}",
                                        },
                                    }
                                ],
                            },
                            "finish_reason": "tool_calls",
                        }
                    ],
                },
            )
        return httpx.Response(
            200,
            json={
                "id": "deepseek-tool-result",
                "choices": [
                    {
                        "message": {"content": "ok"},
                        "finish_reason": "stop",
                    }
                ],
            },
        )

    runtime = RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    adapter = DeepSeekAdapter(
        active,
        runtime,
        ArtifactManager(runtime.media, base_dir=tmp_path),
    )
    adapter.transport.close()
    adapter.transport = HttpTransport(
        base_url=active.base_url,
        headers={"Authorization": "Bearer sk-test"},
        timeout_seconds=2,
        transport=httpx.MockTransport(handler),
    )
    try:
        tool = ToolDefinition(
            name="read_status",
            description="Read current status.",
            parameters={
                "type": "object",
                "properties": {},
                "additionalProperties": False,
            },
        )
        first_request = LLMRequest(
            route=LLMRoute(
                channel_id="deepseek",
                model_id="deepseek_flash",
            ),
            operation=Operation.CHAT,
            input=LLMInput(
                messages=[
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text="hello")],
                    )
                ]
            ),
            tools=[tool],
        )
        first = adapter.execute(first_request)
        assert first.data["tool_calls"][0]["name"] == "read_status"
        second = adapter.execute(
            first_request.model_copy(
                update={
                    "input": LLMInput(
                        messages=[
                            ChatMessage(
                                role="user",
                                content=[ContentPart(type="text", text="hello")],
                            ),
                            ChatMessage(
                                role="assistant",
                                tool_calls=[
                                    ToolCall(
                                        call_id="call-status",
                                        name="read_status",
                                        arguments={},
                                    )
                                ],
                            ),
                            ChatMessage(
                                role="tool",
                                tool_call_id="call-status",
                                content=[
                                    ContentPart(
                                        type="text",
                                        text='{"status":"ready"}',
                                    )
                                ],
                            ),
                        ]
                    )
                }
            )
        )
        assert second.data["text"] == "ok"
    finally:
        adapter.close()

    assert len(observed) == 2
    assert {path for path, _, _ in observed} == {"/chat/completions"}
    assert {authorization for _, authorization, _ in observed} == {
        "Bearer sk-test"
    }
    assert {payload["model"] for _, _, payload in observed} == {
        "deepseek-v4-flash"
    }
    assert all(
        payload["thinking"] == {"type": "disabled"}
        for _, _, payload in observed
    )
    assert observed[0][2]["tools"][0]["function"]["name"] == "read_status"
    assert observed[1][2]["messages"][-1] == {
        "role": "tool",
        "tool_call_id": "call-status",
        "content": '{"status":"ready"}',
    }


def test_native_deepseek_tool_continuation_uses_only_the_original_run_and_tool_batch(tmp_path: Path) -> None:
    packaged = next(channel for channel in ConfigStore(PRODUCTION_CONFIG).load_channels().channels
                    if channel.channel_id == "deepseek")
    active = ChannelConfig.model_validate({
        **packaged.model_dump(mode="json"), "enabled": True, "api_key": "sk-fixture",
        "models": [{**USER_FLASH_MODEL, "default_parameters": {"thinking": {"type": "enabled"}}}],
    })
    runtime = RuntimeConfig(media=MediaSettings(
        allowed_local_roots=[str(tmp_path)], artifact_dir=str(tmp_path / "artifacts"),
    ))
    reason = "synthetic private continuation"
    tool = ToolDefinition(name="read_status", description="Read status.", parameters={"type": "object"})
    call = ToolCall(call_id="call-status", name="read_status", arguments={"page": 1})
    first = LLMRequest(route=LLMRoute(channel_id="deepseek", model_id="deepseek_flash"),
        operation=Operation.CHAT, input=LLMInput(messages=[
            ChatMessage(role="user", content=[ContentPart(type="text", text="hello")]),
        ]), tools=[tool])
    followup = first.model_copy(update={"input": LLMInput(messages=[
        *(first.input.messages or []),
        ChatMessage(role="assistant", tool_calls=[call]),
        ChatMessage(role="tool", tool_call_id=call.call_id, content=[ContentPart(type="text", text="ready")]),
    ])})

    def provider(request: httpx.Request) -> httpx.Response:
        payload = json.loads(request.content)
        assert payload["thinking"] == {"type": "enabled"}
        if payload["messages"][-1]["role"] != "tool":
            return httpx.Response(200, json={"id": "model-one", "choices": [{"finish_reason": "tool_calls",
                "message": {"reasoning_content": reason, "tool_calls": [
                    {"id": call.call_id, "type": "function", "function": {"name": call.name, "arguments": '{"page":1}'}},
                ]}}]})
        if payload["messages"][-2].get("reasoning_content") != reason:
            return httpx.Response(400, json={"error": {"message": "required continuation missing"}})
        return httpx.Response(200, json={"id": "model-two",
            "choices": [{"finish_reason": "stop", "message": {"content": "done"}}]})

    adapter = DeepSeekAdapter(active, runtime, ArtifactManager(runtime.media, base_dir=tmp_path))
    adapter.transport.close()
    adapter.transport = HttpTransport(base_url=active.base_url, headers={}, timeout_seconds=2,
                                      transport=httpx.MockTransport(provider))
    continuation = DeepSeekToolContinuation()
    try:
        with own_tool_continuation(continuation):
            output = adapter.execute(first)
            assert "_furnace_continuation" not in output.data
            assert adapter.execute(followup).data["text"] == "done"
            altered = call.model_copy(update={"arguments": {"page": 2}})
            assert continuation.lookup(first.route, [altered]) is None
            assert continuation.lookup(first.route.model_copy(update={"channel_id": "other"}), [call]) is None
            assert continuation.lookup(first.route.model_copy(update={"model_id": "other"}), [call]) is None
        assert "furnace_continuations" not in followup.metadata
        with own_tool_continuation(DeepSeekToolContinuation()), pytest.raises(ProviderError):
            adapter.execute(followup)
        with pytest.raises(ProviderError):
            adapter.execute(followup)
    finally:
        adapter.close()


def test_beichen_management_catalog_retains_deepseek_without_a_default_route(
    tmp_path: Path,
) -> None:
    application = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=PRODUCTION_CONFIG,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    try:
        payload = application.llm_channel_management_payload()
        deepseek = next(
            channel
            for channel in payload["channels"]
            if channel["channel_id"] == "deepseek"
        )
        assert deepseek["enabled"] is False
        assert deepseek["adapter"] == "deepseek"
        assert deepseek["base_url"] == "https://api.deepseek.com"
        assert deepseek["api_key_present"] is False
        assert deepseek["credential_ready"] is False
        assert deepseek["models"] == []
        assert not any(route["channel_id"] == "deepseek" for route in payload["routes"])
        template = next(
            item for item in payload["templates"] if item["adapter"] == "deepseek"
        )
        assert template["models"] == []
    finally:
        application.stop()
