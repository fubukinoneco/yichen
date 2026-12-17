from __future__ import annotations

import json
from pathlib import Path

import pytest
from pydantic import ValidationError

from core.llm_core.config_store import ConfigStore, ConfigStoreError
from core.llm_core.contracts import (
    ChannelConfig,
    ChatMessage,
    ContentPart,
    DebugConfig,
    LLMInput,
    LLMRequest,
    LLMRoute,
    MediaAsset,
    MediaSource,
    MediaSourceType,
    ModelSpec,
    Operation,
    ToolCall,
    ToolChoice,
    ToolChoiceMode,
    ToolDefinition,
)
from core.llm_core.debug import DebugEvent, DebugLogger, redact
from core.llm_core.remote_call.registry import ProviderRegistry


def request_for(operation: Operation) -> LLMRequest:
    route = LLMRoute(channel_id="local_a", model_id="local_all")
    if operation in {Operation.CHAT, Operation.IMAGE_UNDERSTANDING}:
        value = LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="hello")],
                )
            ]
        )
    elif operation == Operation.EMBEDDING:
        value = LLMInput(texts=["hello"])
    elif operation == Operation.RERANK:
        value = LLMInput(query="hello", documents=["hello"])
    elif operation in {Operation.IMAGE_GENERATION, Operation.VIDEO_GENERATION}:
        value = LLMInput(prompt="hello")
    elif operation in {Operation.SPEECH_TO_TEXT, Operation.OCR}:
        is_ocr = operation is Operation.OCR
        value = LLMInput(
            media=MediaAsset(
                media_type="image" if is_ocr else "audio",
                sources=[
                    MediaSource(
                        kind=MediaSourceType.BASE64,
                        value="UklGRg==",
                        mime_type="image/png" if is_ocr else "audio/wav",
                    )
                ],
            )
        )
    else:
        value = LLMInput(text="hello")
    return LLMRequest(route=route, operation=operation, input=value)


@pytest.mark.parametrize("operation", list(Operation))
def test_all_operations_validate(operation: Operation) -> None:
    assert request_for(operation).operation == operation


def test_only_chat_can_stream() -> None:
    with pytest.raises(ValidationError):
        LLMRequest(
            route=LLMRoute(channel_id="c", model_id="m"),
            operation=Operation.EMBEDDING,
            stream=True,
            input=LLMInput(texts=["x"]),
        )


def test_reply_to_must_be_json_serializable() -> None:
    with pytest.raises(ValidationError):
        LLMRequest(
            route=LLMRoute(channel_id="c", model_id="m"),
            operation=Operation.EMBEDDING,
            input=LLMInput(texts=["x"]),
            reply_to=object(),
        )


def test_tool_messages_and_request_contracts() -> None:
    call = ToolCall(
        call_id="provider-call-1",
        name="read_file",
        arguments={"path": "a.py"},
    )
    assistant = ChatMessage(role="assistant", tool_calls=[call])
    result = ChatMessage(
        role="tool",
        tool_call_id=call.call_id,
        content=[ContentPart(type="text", text='{"ok":true}')],
    )
    request = request_for(Operation.CHAT)
    request = LLMRequest(
        route=request.route,
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                *(request.input.messages or []),
                assistant,
                result,
            ]
        ),
        tools=[
            ToolDefinition(
                name="read_file",
                parameters={
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"],
                },
            )
        ],
        tool_choice=ToolChoice(
            mode=ToolChoiceMode.NAMED,
            name="read_file",
        ),
    )
    restored = LLMRequest.model_validate(request.model_dump())
    assert restored.tools[0].name == "read_file"
    assert restored.input.messages is not None
    assert restored.input.messages[-1].role == "tool"


def test_invalid_tool_message_is_rejected() -> None:
    with pytest.raises(ValidationError):
        ChatMessage(
            role="tool",
            content=[ContentPart(type="text", text="result")],
        )


def test_provider_options_cannot_override_tool_contract() -> None:
    with pytest.raises(ValidationError, match="first-class"):
        LLMRequest(
            route=LLMRoute(channel_id="c", model_id="m"),
            operation=Operation.CHAT,
            input=LLMInput(
                messages=[
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text="hello")],
                    )
                ]
            ),
            parameters={"provider_options": {"tools": []}},
        )


@pytest.mark.parametrize(
    "field",
    ["model", "messages", "stream", "prompt", "temperature"],
)
def test_provider_options_cannot_override_first_class_fields(field: str) -> None:
    with pytest.raises(ValidationError, match="first-class"):
        LLMRequest(
            route=LLMRoute(channel_id="c", model_id="m"),
            operation=Operation.CHAT,
            input=LLMInput(
                messages=[
                    ChatMessage(
                        role="user",
                        content=[ContentPart(type="text", text="hello")],
                    )
                ]
            ),
            parameters={"provider_options": {field: "override"}},
        )


def test_structured_response_format_is_bounded_and_provider_text_is_reserved() -> None:
    request = LLMRequest(
        route=LLMRoute(channel_id="c", model_id="m"),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="return JSON")],
                )
            ]
        ),
        parameters={
            "response_format": {
                "type": "json_schema",
                "name": "resource_index",
                "strict": True,
                "schema": {
                    "type": "object",
                    "additionalProperties": False,
                    "properties": {},
                },
            }
        },
    )
    assert isinstance(request.parameters.response_format, dict)

    with pytest.raises(ValidationError, match="unknown fields"):
        LLMRequest.model_validate(
            {
                **request.model_dump(),
                "parameters": {
                    "response_format": {
                        "type": "json_object",
                        "unexpected": True,
                    }
                },
            }
        )

    with pytest.raises(ValidationError, match="first-class"):
        LLMRequest.model_validate(
            {
                **request.model_dump(),
                "parameters": {"provider_options": {"text": {}}},
            }
        )

    with pytest.raises(ValidationError, match="schema limit"):
        LLMRequest.model_validate(
            {
                **request.model_dump(),
                "parameters": {
                    "response_format": {
                        "type": "json_schema",
                        "name": "resource_index",
                        "strict": True,
                        "schema": {"description": "x" * 70_000},
                    }
                },
            }
        )


@pytest.mark.parametrize("field", ["model", "messages", "stream", "tools"])
def test_model_defaults_cannot_override_route_or_input(field: str) -> None:
    with pytest.raises(ValidationError, match="route or input"):
        ModelSpec(
            model_id="model_a",
            provider_model="provider-model-a",
            operations={Operation.CHAT},
            default_parameters={field: "override"},
        )


@pytest.mark.parametrize(
    "credential_key",
    [
        "accessToken",
        "api_token",
        "authToken",
        "clientSecret",
        "bearer_token",
        "refresh_token",
        "secret_key",
        "private_key",
        "subscription_key",
        "function_key",
    ],
)
def test_model_defaults_reject_nested_plaintext_credentials(
    credential_key: str,
) -> None:
    with pytest.raises(ValidationError, match="plaintext credentials"):
        ModelSpec(
            model_id="model_a",
            provider_model="provider-model-a",
            operations={Operation.CHAT},
            default_parameters={"nested": {credential_key: "secret"}},
        )


def test_config_crud_and_template(config_dir: Path) -> None:
    store = ConfigStore(config_dir)
    created = store.create_channel_from_template("deepseek", "deepseek_second")
    assert created.channel_id == "deepseek_second"
    assert created.api_key == ""
    assert created.credential_ref == ""
    assert created.models == []
    loaded = store.load_channels()
    assert any(item.channel_id == "deepseek_second" for item in loaded.channels)

    updated = created.model_copy(
        update={
            "enabled": True,
            "models": [
                ModelSpec(
                    model_id="configured_model",
                    provider_model="configured-provider-model",
                    operations={Operation.CHAT},
                )
            ],
        }
    )
    store.update_channel(created.channel_id, updated)
    assert next(
        item for item in store.load_channels().channels
        if item.channel_id == created.channel_id
    ).enabled

    store.delete_channel(created.channel_id)
    assert all(
        item.channel_id != created.channel_id
        for item in store.load_channels().channels
    )
    json.loads((config_dir / "channels.json").read_text(encoding="utf-8"))


def test_disabled_channel_can_be_unconfigured_but_enabled_channel_cannot() -> None:
    unconfigured = ChannelConfig(
        channel_id="channel_a",
        provider_id="openai",
        adapter="openai",
        auth_kind="bearer",
        models=[],
    )
    assert unconfigured.enabled is False
    with pytest.raises(ValidationError, match="must define at least one model"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            enabled=True,
            models=[],
        )


def test_provider_registry_discovers_builtins() -> None:
    registry = ProviderRegistry()
    registry.discover()
    assert set(registry.manifests()) == {
        "deepseek",
        "glm",
        "ollama",
        "openai",
        "qwen",
        "volcengine",
    }


def test_provider_templates_do_not_contain_credentials() -> None:
    providers = (
        Path(__file__).parents[1]
        / "core"
        / "llm_core"
        / "remote_call"
        / "providers"
    )
    for provider_id in ("deepseek", "glm", "ollama", "openai", "qwen"):
        template = json.loads(
            (providers / provider_id / "channel_template.json").read_text(
                encoding="utf-8"
            )
        )
        assert template["api_key"] == ""
        assert "credential_ref" not in template
        assert template["enabled"] is False
        if provider_id != "glm":
            assert template["models"] == []


def test_default_channel_catalog_keeps_speech_and_official_deepseek_default() -> None:
    path = (
        Path(__file__).parents[1]
        / "core"
        / "llm_core"
        / "config"
        / "channels.json"
    )
    raw = json.loads(path.read_text(encoding="utf-8"))
    channels = raw["channels"]
    assert [channel["channel_id"] for channel in channels] == [
        "local_stt",
        "local_tts",
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_tts",
        "volcengine_stt",
        "volcengine_embedding",
        "qwen_tts",
        "qwen_stt",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
    ]
    local_stt, local_tts, *profiles = channels
    assert local_stt["enabled"] is False
    assert local_tts["enabled"] is False
    assert {
        operation
        for model in local_stt["models"]
        for operation in model["operations"]
    } == {"speech_to_text"}
    assert {
        operation
        for model in local_tts["models"]
        for operation in model["operations"]
    } == {"text_to_speech"}
    assert all(channel["enabled"] is False for channel in profiles)
    assert all(
        channel["models"] == []
        for channel in profiles
        if channel["channel_id"] != "deepseek"
    )
    deepseek = next(channel for channel in profiles if channel["channel_id"] == "deepseek")
    assert deepseek["models"] == [{
        "model_id": "deepseek_flash",
        "provider_model": "deepseek-v4-flash",
        "operations": ["chat"],
        "capabilities": ["streaming", "tool_calling"],
        "default_parameters": {"thinking": {"type": "disabled"}},
    }]
    assert all(channel["api_key"] == "" for channel in channels)
    assert [channel["auth_kind"] for channel in channels] == [
        "none",
        "none",
        "none",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
        "bearer",
    ]
    assert channels[2]["base_url"] == "http://localhost:11434/api"
    assert channels[3]["base_url"] == "https://api.openai.com/v1"
    assert channels[4]["base_url"] == "https://api.deepseek.com"
    assert channels[5]["base_url"] == (
        "https://dashscope.aliyuncs.com/compatible-mode/v1"
    )
    assert channels[6]["base_url"] == "https://open.bigmodel.cn/api/paas/v4"
    assert channels[7]["base_url"] == "https://ark.cn-beijing.volces.com/api/plan/v3"


def test_channel_serialization_writes_direct_api_key() -> None:
    channel = ChannelConfig(
        channel_id="channel_a",
        provider_id="openai",
        adapter="openai",
        auth_kind="bearer",
        credential_ref="env:OPENAI_API_KEY",
        api_key="runtime-only-secret",
        models=[],
    )
    payload = channel.model_dump(mode="json")
    assert payload["credential_ref"] == "env:OPENAI_API_KEY"
    assert payload["api_key"] == "runtime-only-secret"


def test_config_store_persists_direct_channel_api_key(
    config_dir: Path,
) -> None:
    store = ConfigStore(config_dir)
    channel = ChannelConfig(
        channel_id="direct_key_channel",
        provider_id="openai",
        adapter="openai",
        auth_kind="bearer",
        api_key="must-be-written",
        models=[],
    )
    store.add_channel(channel)

    assert "must-be-written" in store.channels_path.read_text(encoding="utf-8")
    saved = next(
        item
        for item in store.load_channels().channels
        if item.channel_id == "direct_key_channel"
    )
    assert saved.api_key == "must-be-written"


def test_config_store_revalidates_copied_channel_models(config_dir: Path) -> None:
    store = ConfigStore(config_dir)
    current = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "local_a"
    )
    invalid = current.model_copy(update={"models": []})
    with pytest.raises(ConfigStoreError, match="invalid channel configuration"):
        store.update_channel(current.channel_id, invalid)
    reloaded = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "local_a"
    )
    assert reloaded.models


def test_reserved_transport_headers_are_rejected() -> None:
    with pytest.raises(ValidationError, match="cannot override"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            headers={"Authorization": "Bearer injected"},
            models=[],
        )


@pytest.mark.parametrize(
    "header_name",
    [
        "X-Auth-Token",
        "X-Client-Secret",
        "X-Private-Key",
        "X-API-Token",
        "Ocp-Apim-Subscription-Key",
    ],
)
def test_authentication_like_transport_headers_are_rejected(
    header_name: str,
) -> None:
    with pytest.raises(ValidationError, match="cannot override"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            headers={header_name: "secret"},
            models=[],
        )


@pytest.mark.parametrize(
    "credential_key",
    [
        "accessToken",
        "api_token",
        "authToken",
        "clientSecret",
        "bearer_token",
        "refresh_token",
        "secret_key",
        "private_key",
        "subscription_key",
        "function_key",
    ],
)
def test_channel_options_reject_nested_plaintext_credentials(
    credential_key: str,
) -> None:
    with pytest.raises(ValidationError, match="plaintext credentials"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            options={"nested": {credential_key: "secret"}},
            models=[],
        )


def test_model_token_parameters_are_not_mistaken_for_credentials() -> None:
    model = ModelSpec(
        model_id="model_a",
        provider_model="provider-model-a",
        operations={Operation.CHAT},
        default_parameters={
            "eos_token": "<eos>",
            "bos_token": "<bos>",
            "pad_token": "<pad>",
            "stop_token": "<stop>",
        },
    )
    channel = ChannelConfig(
        channel_id="channel_a",
        provider_id="openai",
        adapter="openai",
        auth_kind="bearer",
        options={"eos_token": "<eos>"},
        models=[model],
    )

    assert channel.models[0].default_parameters["eos_token"] == "<eos>"


@pytest.mark.parametrize(
    "base_url",
    [
        "https://api.example.test/v1?api_key=secret",
        "https://api.example.test/v1#secret",
    ],
)
def test_channel_base_url_rejects_query_and_fragment(base_url: str) -> None:
    with pytest.raises(ValidationError, match="query, or fragment"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            base_url=base_url,
            models=[],
        )


@pytest.mark.parametrize(
    "credential_ref",
    ["OPENAI_API_KEY", "env:", "env:HAS-HYPHEN", "vault:openai"],
)
def test_invalid_credential_reference_is_rejected(credential_ref: str) -> None:
    with pytest.raises(ValidationError, match="env:NAME"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            credential_ref=credential_ref,
            models=[],
        )


@pytest.mark.parametrize(
    "credential_ref",
    [
        "env:OPENAI_API_KEY",
        "env:YICHEN_LLM_OPENAI_TEAM_A_KEY",
    ],
)
def test_credential_reference_accepts_only_adapter_scoped_names(
    credential_ref: str,
) -> None:
    channel = ChannelConfig(
        channel_id="channel_a",
        provider_id="openai",
        adapter="openai",
        auth_kind="bearer",
        credential_ref=credential_ref,
        models=[],
    )
    assert channel.credential_ref == credential_ref


@pytest.mark.parametrize(
    "adapter,credential_ref",
    [
        ("openai", "env:AWS_SECRET_ACCESS_KEY"),
        ("qwen", "env:OPENAI_API_KEY"),
        ("openai", "env:YICHEN_LLM_QWEN_TEAM_A_KEY"),
    ],
)
def test_credential_reference_rejects_unrelated_environment_secrets(
    adapter: str,
    credential_ref: str,
) -> None:
    with pytest.raises(ValidationError, match="official environment variable"):
        ChannelConfig(
            channel_id="channel_a",
            provider_id=adapter,
            adapter=adapter,
            auth_kind="bearer",
            credential_ref=credential_ref,
            models=[],
        )


@pytest.mark.parametrize(
    "base_url",
    [
        "http://provider.example/v1",
        "https://user:password@provider.example/v1",
    ],
)
def test_bearer_channel_rejects_insecure_remote_endpoint(base_url: str) -> None:
    with pytest.raises(ValidationError):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            base_url=base_url,
            auth_kind="bearer",
            credential_ref="env:OPENAI_API_KEY",
            models=[],
        )


@pytest.mark.parametrize(
    "base_url",
    ["https://proxy.example/v1", "http://127.0.0.1:11434/v1"],
)
def test_bearer_channel_accepts_https_proxy_or_loopback(base_url: str) -> None:
    channel = ChannelConfig(
        channel_id="channel_a",
        provider_id="openai",
        adapter="openai",
        base_url=base_url,
        auth_kind="bearer",
        credential_ref="env:OPENAI_API_KEY",
        models=[],
    )
    assert channel.base_url == base_url


@pytest.mark.parametrize(
    "field,value",
    [
        ("channel_id", "contains space"),
        ("channel_id", "\u6e20\u9053"),
        ("provider_id", "x" * 129),
        ("adapter", "OpenAI"),
    ],
)
def test_channel_identifiers_match_desktop_contract(
    field: str,
    value: str,
) -> None:
    payload = {
        "channel_id": "channel_a",
        "provider_id": "openai",
        "adapter": "openai",
        "auth_kind": "bearer",
        "models": [],
        field: value,
    }
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate(payload)


def test_channel_limits_match_desktop_contract() -> None:
    models = [
        ModelSpec(
            model_id=f"model_{index}",
            provider_model=f"provider-model-{index}",
            operations={Operation.CHAT},
        )
        for index in range(129)
    ]
    with pytest.raises(ValidationError):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            max_concurrent=33,
            models=[],
        )
    with pytest.raises(ValidationError):
        ChannelConfig(
            channel_id="channel_a",
            provider_id="openai",
            adapter="openai",
            auth_kind="bearer",
            models=models,
        )


def test_no_auth_channel_rejects_in_memory_credential() -> None:
    with pytest.raises(ValidationError, match="non-none auth_kind"):
        ChannelConfig(
            channel_id="ollama_local",
            provider_id="ollama",
            adapter="ollama",
            auth_kind="none",
            api_key="unexpected-secret",
            models=[],
        )


@pytest.mark.parametrize("adapter", ["deepseek", "glm", "openai", "qwen"])
def test_remote_bearer_adapters_reject_no_auth_configuration(adapter: str) -> None:
    with pytest.raises(ValidationError, match="requires bearer authentication"):
        ChannelConfig(
            channel_id=f"{adapter}_channel",
            provider_id=adapter,
            adapter=adapter,
            auth_kind="none",
            models=[],
        )


def test_copy_template_directory_ignores_python_cache(
    config_dir: Path,
    tmp_path: Path,
) -> None:
    provider_root = tmp_path / "providers"
    source = provider_root / "sample"
    cache = source / "__pycache__"
    cache.mkdir(parents=True)
    (source / "adapter.py").write_text("VALUE = 1\n", encoding="utf-8")
    (cache / "adapter.pyc").write_bytes(b"cache")

    target = tmp_path / "copied"
    ConfigStore(config_dir).copy_template_directory(
        "sample",
        target,
        provider_root=provider_root,
    )

    assert (target / "adapter.py").is_file()
    assert not (target / "__pycache__").exists()


def test_debug_format_and_redaction() -> None:
    event = DebugEvent(
        module="QUEUE",
        code="QUEUE-003",
        level="ERROR",
        description="渠道超时",
    )
    assert event.human() == "QUEUE模块 QUEUE-003 错误：渠道超时"
    clean = redact(
        {
            "api_key": "secret",
            "Authorization": "Bearer secret",
            "messages": [{"content": "private"}],
            "input_tokens": 12,
            "max_tokens": 100,
        }
    )
    assert clean["api_key"] == "***"
    assert clean["Authorization"] == "***"
    assert clean["messages"] == "<content omitted>"
    assert clean["input_tokens"] == 12
    assert clean["max_tokens"] == 100
    assert redact("api key: ****1cbb is invalid") == "api key: *** is invalid"
    assert redact("received sk-test-redact") == "received sk-***"


def test_debug_logger_redacts_description(tmp_path: Path) -> None:
    path = tmp_path / "debug.jsonl"
    logger = DebugLogger(
        DebugConfig(console=False, jsonl_path=str(path))
    )
    logger.emit(
        DebugEvent(
            module="REMOTE",
            code="REMOTE-001",
            level="ERROR",
            description="Authentication failed for sk-test-redact",
        )
    )
    content = path.read_text(encoding="utf-8")
    assert "sk-test-redact" not in content
    assert "sk-***" in content
