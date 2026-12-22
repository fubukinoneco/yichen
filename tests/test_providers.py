from __future__ import annotations

import gzip
import json
import struct
from contextlib import contextmanager
from pathlib import Path

import httpx
import pytest

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import (
    ArtifactPolicy,
    ChannelConfig,
    ChannelsConfig,
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    MediaAsset,
    MediaSettings,
    MediaSource,
    MediaSourceType,
    Operation,
    RuntimeConfig,
    ToolCall,
    ToolDefinition,
)
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.http_transport import HttpTransport
from core.llm_core.remote_call.base import ProviderError, private_model_invocation
from core.llm_core.remote_call.providers.deepseek.adapter import DeepSeekAdapter
from core.llm_core.remote_call.providers.glm.adapter import GLMAdapter
from core.llm_core.remote_call.providers.ollama.adapter import OllamaAdapter
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter
from core.llm_core.remote_call.providers.qwen.adapter import QwenAdapter
from core.llm_core.remote_call.providers.volcengine.adapter import (
    VolcengineAdapter,
    _parse_server_frame,
    _tts_event_frame,
)


TEST_MODELS = {
    "deepseek": [
        {
            "model_id": "deepseek_flash",
            "provider_model": "test-deepseek-model",
            "operations": ["chat"],
            "capabilities": ["streaming", "reasoning", "tool_calling"],
        }
    ],
    "ollama": [
        {
            "model_id": "ollama_chat",
            "provider_model": "test-ollama-model",
            "operations": ["chat"],
            "capabilities": ["streaming", "reasoning", "tool_calling"],
        }
    ],
    "openai": [
        {
            "model_id": "gpt_default",
            "provider_model": "test-openai-chat-model",
            "operations": ["chat"],
            "capabilities": ["streaming", "reasoning", "tool_calling"],
        },
        {
            "model_id": "openai_embedding",
            "provider_model": "test-openai-embedding-model",
            "operations": ["embedding"],
        },
        {
            "model_id": "openai_image",
            "provider_model": "test-openai-image-model",
            "operations": ["image_generation"],
        },
        {
            "model_id": "openai_transcribe",
            "provider_model": "test-openai-transcription-model",
            "operations": ["speech_to_text"],
        },
        {
            "model_id": "openai_tts",
            "provider_model": "test-openai-speech-model",
            "operations": ["text_to_speech"],
            "default_parameters": {"voice": "alloy"},
        },
    ],
    "qwen": [
        {
            "model_id": "qwen_chat",
            "provider_model": "test-qwen-model",
            "operations": ["chat"],
            "capabilities": ["streaming", "reasoning", "tool_calling"],
        },
        {
            "model_id": "qwen_embedding",
            "provider_model": "test-qwen-embedding-model",
            "operations": ["embedding"],
        },
        {
            "model_id": "qwen_tts",
            "provider_model": "test-qwen-tts-model",
            "operations": ["text_to_speech"],
            "default_parameters": {"voice": "Cherry"},
        },
    ],
    "volcengine": [
        {
            "model_id": "volc_chat",
            "provider_model": "test-volc-chat-model",
            "operations": ["chat"],
            "capabilities": ["streaming", "vision_input", "tool_calling"],
        },
        {
            "model_id": "volc_vision",
            "provider_model": "test-volc-vision-model",
            "operations": ["image_understanding"],
            "capabilities": ["vision_input"],
        },
        {
            "model_id": "volc_embedding",
            "provider_model": "test-volc-embedding-model",
            "operations": ["embedding"],
        },
    ],
    "glm": [
        {
            "model_id": "glm_chat",
            "provider_model": "test-glm-chat-model",
            "operations": ["chat"],
            "capabilities": ["streaming", "reasoning", "tool_calling"],
        },
        {
            "model_id": "glm_embedding",
            "provider_model": "test-glm-embedding-model",
            "operations": ["embedding"],
        },
        {
            "model_id": "glm_rerank",
            "provider_model": "test-glm-rerank-model",
            "operations": ["rerank"],
        },
        {
            "model_id": "glm_image",
            "provider_model": "test-glm-image-model",
            "operations": ["image_generation"],
        },
        {
            "model_id": "glm_video",
            "provider_model": "test-glm-video-model",
            "operations": ["video_generation"],
        },
    ],
}


def load_channel(provider: str) -> ChannelConfig:
    path = (
        Path(__file__).parents[1]
        / "core"
        / "llm_core"
        / "remote_call"
        / "providers"
        / provider
        / "channel_template.json"
    )
    data = json.loads(path.read_text(encoding="utf-8"))
    if not data["models"]:
        data["models"] = TEST_MODELS[provider]
    data["enabled"] = True
    if data.get("auth_kind") == "bearer":
        data["api_key"] = "test-key"
    return ChannelConfig.model_validate(data)


def adapter_with_mock(
    adapter_class,
    provider: str,
    handler,
    tmp_path,
    *,
    channel: ChannelConfig | None = None,
    runtime: RuntimeConfig | None = None,
):
    channel = channel or load_channel(provider)
    runtime = runtime or RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    artifacts = ArtifactManager(runtime.media, base_dir=tmp_path)
    adapter = adapter_class(channel, runtime, artifacts)
    adapter.transport.close()
    adapter.transport = HttpTransport(
        base_url=channel.base_url,
        headers={"Authorization": "Bearer test-key"},
        timeout_seconds=2,
        transport=httpx.MockTransport(handler),
    )
    return adapter


def test_openai_compatible_provider_honors_opt_in_http_timeout_ceiling(
    tmp_path,
) -> None:
    observed_timeout: dict[str, float] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        observed_timeout.update(request.extensions["timeout"])
        return httpx.Response(
            200,
            json={
                "id": "resp-timeout-ceiling",
                "status": "completed",
                "output": [],
                "output_text": "ok",
            },
        )

    runtime = RuntimeConfig.model_validate(
        {
            "retry": {
                "timeout_seconds": 45,
                "timeout_is_hard_ceiling": True,
            },
            "media": {
                "allowed_local_roots": [str(tmp_path)],
                "artifact_dir": str(tmp_path / "artifacts"),
            },
        }
    )
    adapter = adapter_with_mock(
        OpenAIAdapter,
        "openai",
        handler,
        tmp_path,
        runtime=runtime,
    )
    try:
        request = chat_request("openai_new", "gpt_default").model_copy(
            update={"parameters": LLMParameters(max_tokens=100_000)}
        )
        adapter.execute(request)

        assert observed_timeout == {
            "connect": 45,
            "read": 45,
            "write": 45,
            "pool": 45,
        }
    finally:
        adapter.close()


def test_openai_compatible_provider_honors_fixed_model_budget(tmp_path) -> None:
    observed_timeout: dict[str, float] = {}

    def handler(request: httpx.Request) -> httpx.Response:
        observed_timeout.update(request.extensions["timeout"])
        return httpx.Response(
            200,
            json={"id": "resp-fixed-budget", "status": "completed", "output": [], "output_text": "ok"},
        )

    runtime = RuntimeConfig.model_validate(
        {
            "retry": {
                "timeout_seconds": 300,
                "timeout_is_hard_ceiling": True,
                "timeout_is_fixed_budget": True,
            },
            "media": {
                "allowed_local_roots": [str(tmp_path)],
                "artifact_dir": str(tmp_path / "artifacts"),
            },
        }
    )
    adapter = adapter_with_mock(
        OpenAIAdapter,
        "openai",
        handler,
        tmp_path,
        runtime=runtime,
    )
    try:
        request = chat_request("openai_new", "gpt_default").model_copy(
            update={"parameters": LLMParameters(max_tokens=1)}
        )
        adapter.execute(request)
    finally:
        adapter.close()

    assert observed_timeout == {
        "connect": 300,
        "read": 300,
        "write": 300,
        "pool": 300,
    }


def chat_request(channel_id: str, model_id: str, *, stream=False):
    return LLMRequest(
        route=LLMRoute(channel_id=channel_id, model_id=model_id),
        operation=Operation.CHAT,
        stream=stream,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="hello")],
                )
            ]
        ),
    )


@pytest.mark.parametrize(
    ("adapter_class", "provider"),
    [(OpenAIAdapter, "openai"), (VolcengineAdapter, "volcengine")],
)
def test_context_source_provenance_stays_out_of_provider_messages(
    tmp_path, adapter_class, provider
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise AssertionError("serialization must not issue a network request")

    adapter = adapter_with_mock(adapter_class, provider, handler, tmp_path)
    message = ChatMessage(
        role="user",
        content=[ContentPart(type="text", text="hello")],
        context_source_information_id="INTERNAL_SOURCE_MUST_NOT_REACH_MODEL",
    )
    try:
        assert adapter._chat_completions_message(message) == {
            "role": "user", "content": "hello"
        }
    finally:
        adapter.close()


def image_chat_request(channel_id: str, model_id: str) -> LLMRequest:
    return LLMRequest(
        route=LLMRoute(channel_id=channel_id, model_id=model_id),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[
                        ContentPart(type="text", text="before"),
                        ContentPart(
                            type="image",
                            media=MediaAsset(
                                media_type="image",
                                sources=[
                                    MediaSource(
                                        kind=MediaSourceType.BASE64,
                                        value="aW1hZ2U=",
                                        mime_type="image/png",
                                    )
                                ],
                            ),
                        ),
                        ContentPart(type="text", text="after"),
                    ],
                )
            ]
        ),
    )


def tool_request(channel_id: str, model_id: str) -> LLMRequest:
    return LLMRequest(
        route=LLMRoute(channel_id=channel_id, model_id=model_id),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="inspect the project")],
                )
            ]
        ),
        tools=[
            ToolDefinition(
                name="read_file",
                description="Read one file.",
                parameters={
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"],
                },
            ),
            ToolDefinition(
                name="run_tests",
                description="Run project tests.",
                parameters={"type": "object", "properties": {}},
            ),
        ],
    )


@pytest.mark.parametrize(
    "options",
    [{}, {"api_variant": "responses"}],
)
def test_volcengine_coding_base_normalizes_chat_completions(options) -> None:
    channel = ChannelConfig(
        channel_id="huoshan",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://ark.cn-beijing.volces.com/api/coding/v3/",
        auth_kind="bearer",
        api_key="test-key",
        options=options,
        models=[
            {
                "model_id": "ark_code_latest",
                "provider_model": "ark-code-latest",
                "operations": ["chat"],
            }
        ],
    )

    assert channel.options["api_variant"] == "openai_chat_completions"


def test_volcengine_coding_chat_completions_tools_and_usage(tmp_path) -> None:
    channel = ChannelConfig(
        channel_id="huoshan",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://ark.cn-beijing.volces.com/api/coding/v3",
        auth_kind="bearer",
        api_key="test-key",
        options={"api_variant": "responses"},
        models=[
            {
                "model_id": "ark_code_latest",
                "provider_model": "ark-code-latest",
                "operations": ["chat"],
                "capabilities": ["tool_calling"],
            }
        ],
    )

    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert request.url.path == "/api/coding/v3/chat/completions"
        assert body["model"] == "ark-code-latest"
        assert body["stream"] is False
        assert body["tool_choice"] == "auto"
        assert [item["type"] for item in body["tools"]] == [
            "function",
            "function",
        ]
        assert [item["function"]["name"] for item in body["tools"]] == [
            "read_file",
            "run_tests",
        ]
        return httpx.Response(
            200,
            json={
                "id": "chatcmpl-volcengine",
                "choices": [
                    {
                        "message": {
                            "role": "assistant",
                            "content": None,
                            "tool_calls": [
                                {
                                    "id": "call-read",
                                    "type": "function",
                                    "function": {
                                        "name": "read_file",
                                        "arguments": '{"path":"README.md"}',
                                    },
                                }
                            ],
                        },
                        "finish_reason": "tool_calls",
                    }
                ],
                "usage": {
                    "prompt_tokens": 7,
                    "completion_tokens": 3,
                    "total_tokens": 10,
                },
            },
        )

    adapter = adapter_with_mock(
        OpenAIAdapter,
        "openai",
        handler,
        tmp_path,
        channel=channel,
    )
    try:
        result = adapter.execute(tool_request("huoshan", "ark_code_latest"))
        assert result.data["provider_response_id"] == "chatcmpl-volcengine"
        assert result.data["tool_calls"] == [
            {
                "call_id": "call-read",
                "name": "read_file",
                "arguments": {"path": "README.md"},
                "provider_item_id": None,
                "metadata": {"type": "function"},
            }
        ]
        assert result.usage is not None
        assert result.usage.input_tokens == 7
        assert result.usage.output_tokens == 3
        assert result.usage.total_tokens == 10
    finally:
        adapter.close()


def test_llm_manager_allows_only_unspecified_legacy_tool_capabilities(
    tmp_path,
) -> None:
    channel = ChannelConfig(
        channel_id="huoshan",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://example.test/v1",
        auth_kind="bearer",
        api_key="test-key",
        models=[
            {
                "model_id": "legacy_unspecified",
                "provider_model": "legacy-unspecified",
                "operations": ["chat"],
                "capabilities": [],
            },
            {
                "model_id": "explicit_reasoning_only",
                "provider_model": "explicit-reasoning-only",
                "operations": ["chat"],
                "capabilities": ["reasoning"],
            },
        ],
    )
    runtime = RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    manager = LLMManager(
        ChannelsConfig(channels=[channel]),
        runtime,
        ArtifactManager(runtime.media, base_dir=tmp_path),
    )
    try:
        _, legacy = manager.validate(
            tool_request("huoshan", "legacy_unspecified")
        )
        assert legacy.capabilities == set()

        with pytest.raises(ProviderError) as unsupported:
            manager.validate(
                tool_request("huoshan", "explicit_reasoning_only")
            )
        assert unsupported.value.error.code == "MSG-002"
        assert "does not support tool calling" in unsupported.value.error.message
    finally:
        manager.close()


def test_llm_manager_allows_only_explicit_beichen_image_passthrough(tmp_path) -> None:
    channel = ChannelConfig(
        channel_id="chat",
        provider_id="openai",
        adapter="openai",
        enabled=True,
        base_url="https://example.test/v1",
        auth_kind="bearer",
        api_key="test-key",
        models=[
            {
                "model_id": "chat-model",
                "provider_model": "chat-model",
                "operations": ["chat"],
                "capabilities": ["tool_calling"],
            }
        ],
    )
    runtime = RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    manager = LLMManager(
        ChannelsConfig(channels=[channel]),
        runtime,
        ArtifactManager(runtime.media, base_dir=tmp_path),
    )
    request = LLMRequest(
        route=LLMRoute(channel_id="chat", model_id="chat-model"),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[
                        ContentPart(type="text", text="inspect"),
                        ContentPart(
                            type="image",
                            media=MediaAsset(
                                media_type="image",
                                sources=[
                                    MediaSource(
                                        kind=MediaSourceType.BASE64,
                                        value="aW1hZ2U=",
                                        mime_type="image/png",
                                    )
                                ],
                            ),
                        ),
                    ],
                )
            ]
        ),
    )
    try:
        with pytest.raises(ProviderError) as unsupported:
            manager.validate(request)
        assert unsupported.value.error.code == "MSG-002"

        _, model = manager.validate(
            request.model_copy(
                update={"metadata": {"beichen_allow_unadvertised_images": True}}
            )
        )
        assert model.model_id == "chat-model"

        audio_request = request.model_copy(
            update={
                "input": LLMInput(
                    messages=[
                        ChatMessage(
                            role="user",
                            content=[
                                ContentPart(
                                    type="audio",
                                    media=MediaAsset(
                                        media_type="audio",
                                        sources=[
                                            MediaSource(
                                                kind=MediaSourceType.BASE64,
                                                value="YXVkaW8=",
                                                mime_type="audio/wav",
                                            )
                                        ],
                                    ),
                                )
                            ],
                        )
                    ]
                ),
                "metadata": {"beichen_allow_unadvertised_images": True},
            }
        )
        with pytest.raises(ProviderError) as unsupported_audio:
            manager.validate(audio_request)
        assert unsupported_audio.value.error.code == "MSG-002"
    finally:
        manager.close()


def test_beichen_saved_chat_model_defaults_to_tool_calling() -> None:
    from core.beichen_hub.application import BeichenApplication

    model = BeichenApplication._llm_model_spec(
        {
            "model_id": "ark_code_latest",
            "provider_model": "ark-code-latest",
            "operations": ["chat"],
            "capabilities": [],
        }
    )

    assert model.capabilities == {"tool_calling"}


def test_deepseek_chat_and_stream(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert request.url.path.endswith("/chat/completions")
        if body["stream"]:
            content = (
                'data: {"choices":[{"delta":{"content":"OK"},"finish_reason":null}]}\n\n'
                'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n'
                'data: {"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}\n\n'
                "data: [DONE]\n\n"
            )
            return httpx.Response(200, text=content)
        return httpx.Response(
            200,
            json={
                "id": "ds-1",
                "choices": [{"message": {"content": "OK"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            },
        )

    adapter = adapter_with_mock(DeepSeekAdapter, "deepseek", handler, tmp_path)
    try:
        request = chat_request("deepseek_new", "deepseek_flash")
        assert adapter.execute(request).data["text"] == "OK"
        streamed = list(
            adapter.stream(request.model_copy(update={"stream": True}))
        )
        assert streamed[0].data["text"] == "OK"
        assert streamed[-1].kind == "completed"
        assert streamed[-1].usage is not None
        assert streamed[-1].usage.total_tokens == 2
    finally:
        adapter.close()


@pytest.mark.parametrize(
    ("adapter_class", "provider", "channel_id", "model_id"),
    [
        (DeepSeekAdapter, "deepseek", "deepseek_new", "deepseek_flash"),
        (QwenAdapter, "qwen", "qwen_new", "qwen_chat"),
    ],
)
def test_openai_compatible_chat_serializes_unadvertised_images(
    tmp_path,
    adapter_class,
    provider: str,
    channel_id: str,
    model_id: str,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert body["messages"][0]["content"] == [
            {"type": "text", "text": "before"},
            {
                "type": "image_url",
                "image_url": {"url": "data:image/png;base64,aW1hZ2U="},
            },
            {"type": "text", "text": "after"},
        ]
        return httpx.Response(
            200,
            json={
                "id": "chat-image",
                "choices": [
                    {"message": {"content": "OK"}, "finish_reason": "stop"}
                ],
            },
        )

    adapter = adapter_with_mock(adapter_class, provider, handler, tmp_path)
    try:
        assert adapter.execute(image_chat_request(channel_id, model_id)).data["text"] == "OK"
    finally:
        adapter.close()


def test_deepseek_json_output_uses_official_object_wire_shape(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert body["response_format"] == {"type": "json_object"}
        assert body["max_tokens"] == 512
        return httpx.Response(
            200,
            json={
                "id": "ds-json",
                "choices": [
                    {
                        "message": {"content": '{"category":"mixed_collection"}'},
                        "finish_reason": "stop",
                    }
                ],
            },
        )

    adapter = adapter_with_mock(DeepSeekAdapter, "deepseek", handler, tmp_path)
    try:
        request = chat_request("deepseek_new", "deepseek_flash").model_copy(
            update={
                "parameters": LLMParameters(
                    response_format={"type": "json_object"},
                    max_tokens=512,
                )
            }
        )
        assert adapter.execute(request).data["text"].startswith("{")
    finally:
        adapter.close()


def test_deepseek_mixed_and_multiple_tool_calls_are_ordered(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert [item["function"]["name"] for item in body["tools"]] == [
            "read_file",
            "run_tests",
        ]
        assert body["tool_choice"] == "auto"
        return httpx.Response(
            200,
            json={
                "id": "ds-tools",
                "choices": [
                    {
                        "message": {
                            "content": "我先读取文件。",
                            "tool_calls": [
                                {
                                    "id": "call-read",
                                    "type": "function",
                                    "function": {
                                        "name": "read_file",
                                        "arguments": '{"path":"core/a.py"}',
                                    },
                                },
                                {
                                    "id": "call-test",
                                    "type": "function",
                                    "function": {
                                        "name": "run_tests",
                                        "arguments": "{}",
                                    },
                                },
                            ],
                        },
                        "finish_reason": "tool_calls",
                    }
                ],
            },
        )

    adapter = adapter_with_mock(DeepSeekAdapter, "deepseek", handler, tmp_path)
    try:
        result = adapter.execute(tool_request("deepseek_new", "deepseek_flash"))
        assert [item["kind"] for item in result.data["items"]] == [
            "text",
            "tool_call",
            "tool_call",
        ]
        assert [call["name"] for call in result.data["tool_calls"]] == [
            "read_file",
            "run_tests",
        ]
    finally:
        adapter.close()


def test_ollama_native_chat_and_json_lines_stream(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert request.url.path.endswith("/api/chat")
        assert body["model"] == "test-ollama-model"
        assert body["options"] == {
            "temperature": 0.1,
            "top_p": 0.2,
            "num_predict": 12,
            "stop": ["canonical-stop"],
        }
        if body["stream"]:
            return httpx.Response(
                200,
                text=(
                    '{"message":{"thinking":"check"},"done":false}\n'
                    '{"message":{"content":"OK"},"done":false}\n'
                    '{"message":{},"done":true,"done_reason":"stop",'
                    '"prompt_eval_count":1,"eval_count":1}\n'
                ),
            )
        return httpx.Response(
            200,
            json={
                "model": "test-ollama-model",
                "message": {"role": "assistant", "content": "OK"},
                "done": True,
                "done_reason": "stop",
                "prompt_eval_count": 1,
                "eval_count": 1,
            },
        )

    adapter = adapter_with_mock(OllamaAdapter, "ollama", handler, tmp_path)
    try:
        request = chat_request("ollama_new", "ollama_chat").model_copy(
            update={
                "parameters": LLMParameters(
                    temperature=0.1,
                    top_p=0.2,
                    max_tokens=12,
                    stop=["canonical-stop"],
                    provider_options={
                        "options": {
                            "temperature": 1.9,
                            "top_p": 1.0,
                            "num_predict": 999,
                            "stop": ["override"],
                        }
                    },
                )
            }
        )
        result = adapter.execute(request)
        assert result.data["text"] == "OK"
        assert result.usage is not None
        assert result.usage.total_tokens == 2
        events = list(adapter.stream(request.model_copy(update={"stream": True})))
        assert events[0].data["reasoning"] == "check"
        assert events[1].data["text"] == "OK"
        assert events[-1].kind == "completed"
        assert events[-1].usage is not None
        assert events[-1].usage.total_tokens == 2
    finally:
        adapter.close()


@pytest.mark.parametrize("body", [
    '{"message":{"content":"OK"},"done":true,"prompt_eval_count":2,"eval_count":1}',
    '{"message":{"content":"O"}}\n{"message":{"content":"K"},"done":true,"prompt_eval_count":2,"eval_count":1}\n',
])
def test_private_ollama_assembles_chat_only_at_the_done_frame(tmp_path, body):
    def handler(request):
        assert json.loads(request.content)["stream"] is True
        return httpx.Response(200, text=body)

    adapter = adapter_with_mock(OllamaAdapter, "ollama", handler, tmp_path)
    try:
        with private_model_invocation(True):
            result = adapter.execute(chat_request("ollama_new", "ollama_chat"))
        assert result.data["text"] == "OK"
        assert result.usage.total_tokens == 3
    finally:
        adapter.close()


@pytest.mark.parametrize("body", [
    '{"message":{"content":"incomplete"}}\n', "not-json\n", '{"done":true}\n{"done":true}\n',
])
def test_private_ollama_invalid_stream_never_delivers_partial_success(tmp_path, body):
    adapter = adapter_with_mock(OllamaAdapter, "ollama", lambda _: httpx.Response(200, text=body), tmp_path)
    try:
        with private_model_invocation(True), pytest.raises(ProviderError) as failed:
            adapter.execute(chat_request("ollama_new", "ollama_chat"))
        assert failed.value.error.code == "REMOTE-006"
    finally:
        adapter.close()


def test_ollama_chat_serializes_unadvertised_images(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert body["messages"][0] == {
            "role": "user",
            "content": "beforeafter",
            "images": ["aW1hZ2U="],
        }
        return httpx.Response(
            200,
            json={
                "model": "test-ollama-model",
                "message": {"role": "assistant", "content": "OK"},
                "done": True,
                "done_reason": "stop",
            },
        )

    adapter = adapter_with_mock(OllamaAdapter, "ollama", handler, tmp_path)
    try:
        assert adapter.execute(
            image_chat_request("ollama_new", "ollama_chat")
        ).data["text"] == "OK"
    finally:
        adapter.close()


def test_qwen_chat_completions_and_stream(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert request.url.path.endswith("/compatible-mode/v1/chat/completions")
        assert body["model"] == "test-qwen-model"
        if body["stream"]:
            return httpx.Response(
                200,
                text=(
                    'data: {"choices":[{"delta":{"reasoning_content":"check"},'
                    '"finish_reason":null}]}\n\n'
                    'data: {"choices":[{"delta":{"content":"OK"},'
                    '"finish_reason":null}]}\n\n'
                    'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n'
                    'data: {"choices":[],"usage":{"prompt_tokens":1,'
                    '"completion_tokens":1,"total_tokens":2}}\n\n'
                    'data: [DONE]\n\n'
                ),
            )
        return httpx.Response(
            200,
            json={
                "id": "qwen-1",
                "choices": [
                    {
                        "message": {
                            "reasoning_content": "check",
                            "content": "OK",
                        },
                        "finish_reason": "stop",
                    }
                ],
                "usage": {
                    "prompt_tokens": 1,
                    "completion_tokens": 1,
                    "total_tokens": 2,
                },
            },
        )

    adapter = adapter_with_mock(QwenAdapter, "qwen", handler, tmp_path)
    try:
        request = chat_request("qwen_new", "qwen_chat")
        result = adapter.execute(request)
        assert result.data["reasoning"] == "check"
        assert result.data["text"] == "OK"
        events = list(adapter.stream(request.model_copy(update={"stream": True})))
        assert events[0].data["reasoning"] == "check"
        assert events[1].data["text"] == "OK"
        assert events[-1].usage is not None
        assert events[-1].usage.total_tokens == 2
    finally:
        adapter.close()


def test_disabled_unconfigured_ollama_and_qwen_never_create_providers(
    tmp_path,
) -> None:
    class NoProviderRegistry:
        def discover(self) -> None:
            return None

        def get(self, provider_id: str):
            raise AssertionError(f"disabled provider was instantiated: {provider_id}")

    channels = ChannelsConfig(
        channels=[
            ChannelConfig(
                channel_id="ollama_disabled",
                provider_id="ollama",
                adapter="ollama",
                auth_kind="none",
                enabled=False,
                models=[],
            ),
            ChannelConfig(
                channel_id="qwen_disabled",
                provider_id="qwen",
                adapter="qwen",
                auth_kind="bearer",
                credential_ref="env:YICHEN_LLM_QWEN_UNSET_TEST_KEY",
                enabled=False,
                models=[],
            ),
        ]
    )
    runtime = RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    manager = LLMManager(
        channels,
        runtime,
        ArtifactManager(runtime.media, base_dir=tmp_path),
        registry=NoProviderRegistry(),  # type: ignore[arg-type]
    )
    assert manager.health() == {
        "ollama_disabled": {"status": "disabled", "provider_id": "ollama"},
        "qwen_disabled": {"status": "disabled", "provider_id": "qwen"},
    }
    for channel_id in ("ollama_disabled", "qwen_disabled"):
        with pytest.raises(ProviderError, match="missing or disabled"):
            manager.execute(chat_request(channel_id, "not-configured"))


def test_openai_structured_output_maps_to_responses_text_format(tmp_path) -> None:
    schema = {
        "type": "object",
        "additionalProperties": False,
        "properties": {"category": {"type": "string"}},
        "required": ["category"],
    }

    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert body["text"]["format"] == {
            "type": "json_schema",
            "name": "resource_index",
            "strict": True,
            "schema": schema,
        }
        assert "response_format" not in body
        return httpx.Response(
            200,
            json={
                "id": "response-json",
                "status": "completed",
                "output": [
                    {
                        "type": "message",
                        "content": [
                            {
                                "type": "output_text",
                                "text": '{"category":"mixed_collection"}',
                            }
                        ],
                    }
                ],
            },
        )

    adapter = adapter_with_mock(OpenAIAdapter, "openai", handler, tmp_path)
    try:
        request = chat_request("openai_new", "gpt_default").model_copy(
            update={
                "parameters": LLMParameters(
                    response_format={
                        "type": "json_schema",
                        "name": "resource_index",
                        "strict": True,
                        "schema": schema,
                    }
                )
            }
        )
        assert adapter.execute(request).data["text"].startswith("{")
    finally:
        adapter.close()


def test_openai_web_search_preserves_provider_native_sources(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert body["tools"][0] == {
            "type": "web_search_preview",
            "search_context_size": "high",
        }
        assert [tool["name"] for tool in body["tools"][1:]] == [
            "read_file",
            "run_tests",
        ]
        assert body["include"] == ["web_search_call.action.sources"]
        assert "web_search_options" not in body
        return httpx.Response(
            200,
            json={
                "id": "response-web",
                "status": "completed",
                "output": [
                    {
                        "type": "web_search_call",
                        "action": {
                            "sources": [
                                {
                                    "url": "https://example.com/review",
                                    "title": "Verified review",
                                }
                            ]
                        },
                    },
                    {
                        "type": "message",
                        "content": [
                            {
                                "type": "output_text",
                                "text": '{"evidence":[]}',
                                "annotations": [
                                    {
                                        "type": "url_citation",
                                        "url": "https://example.com/review",
                                        "title": "Verified review",
                                    },
                                    {
                                        "type": "url_citation",
                                        "url": "https://example.com/official",
                                        "title": "Official page",
                                    },
                                ],
                            }
                        ],
                    },
                ],
            },
        )

    adapter = adapter_with_mock(OpenAIAdapter, "openai", handler, tmp_path)
    try:
        request = tool_request("openai_new", "gpt_default").model_copy(
            update={
                "parameters": LLMParameters(
                    provider_options={
                        "web_search_options": {"search_context_size": "high"},
                        "include": ["web_search_call.action.sources"],
                    }
                )
            }
        )
        result = adapter.execute(request)
        assert result.data["provider_metadata"]["web_sources"] == [
            {
                "url": "https://example.com/review",
                "title": "Verified review",
            },
            {
                "url": "https://example.com/official",
                "title": "Official page",
            },
        ]
    finally:
        adapter.close()


def test_openai_supported_operations(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        path = request.url.path
        if path.endswith("/responses"):
            return httpx.Response(
                200,
                json={
                    "id": "resp-1",
                    "status": "completed",
                    "output": [
                        {
                            "type": "message",
                            "content": [{"type": "output_text", "text": "OK"}],
                        }
                    ],
                    "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2},
                },
            )
        if path.endswith("/embeddings"):
            return httpx.Response(200, json={"data": [{"index": 0, "embedding": [0.1]}]})
        if path.endswith("/images/generations"):
            return httpx.Response(200, json={"data": [{"b64_json": "aW1hZ2U="}]})
        if path.endswith("/audio/transcriptions"):
            return httpx.Response(200, json={"text": "heard"})
        if path.endswith("/audio/speech"):
            return httpx.Response(200, content=b"audio")
        raise AssertionError(path)

    adapter = adapter_with_mock(OpenAIAdapter, "openai", handler, tmp_path)
    channel_id = "openai_new"
    try:
        assert adapter.execute(chat_request(channel_id, "gpt_default")).data["text"] == "OK"
        embedding = LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="openai_embedding"),
            operation=Operation.EMBEDDING,
            input=LLMInput(texts=["x"]),
        )
        assert adapter.execute(embedding).data["embeddings"] == [[0.1]]
        image = LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="openai_image"),
            operation=Operation.IMAGE_GENERATION,
            input=LLMInput(prompt="x"),
            parameters=LLMParameters(artifact_policy=ArtifactPolicy.REFERENCE),
        )
        assert adapter.execute(image).artifacts[0].media_type == "image"
        audio = MediaAsset(
            media_type="audio",
            filename="x.wav",
            sources=[
                MediaSource(
                    kind=MediaSourceType.BASE64,
                    value="UklGRg==",
                    mime_type="audio/wav",
                )
            ],
        )
        stt = LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="openai_transcribe"),
            operation=Operation.SPEECH_TO_TEXT,
            input=LLMInput(media=audio),
        )
        assert adapter.execute(stt).data["text"] == "heard"
        tts = LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="openai_tts"),
            operation=Operation.TEXT_TO_SPEECH,
            input=LLMInput(text="hello"),
            parameters=LLMParameters(artifact_policy=ArtifactPolicy.REFERENCE),
        )
        assert adapter.execute(tts).artifacts[0].media_type == "audio"
    finally:
        adapter.close()


def test_openai_tool_history_and_ordered_output(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert [item.get("type", "message") for item in body["input"]] == [
            "message",
            "message",
            "function_call",
            "function_call_output",
        ]
        assert body["input"][2]["call_id"] == "call-old"
        assert body["input"][3] == {
            "type": "function_call_output",
            "call_id": "call-old",
            "output": '{"content":"old"}',
        }
        assert body["tools"][0]["name"] == "read_file"
        return httpx.Response(
            200,
            json={
                "id": "resp-tools",
                "status": "completed",
                "output": [
                    {
                        "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "检查结果"}],
                    },
                    {
                        "type": "function_call",
                        "id": "fc-item-1",
                        "call_id": "call-new",
                        "name": "read_file",
                        "arguments": '{"path":"new.py"}',
                        "status": "completed",
                    },
                    {
                        "type": "message",
                        "content": [
                            {"type": "output_text", "text": "继续检查。"}
                        ],
                    },
                ],
            },
        )

    adapter = adapter_with_mock(OpenAIAdapter, "openai", handler, tmp_path)
    request = tool_request("openai_new", "gpt_default")
    assert request.input.messages is not None
    request.input.messages.extend(
        [
            ChatMessage(
                role="assistant",
                content=[ContentPart(type="text", text="先读旧文件。")],
                tool_calls=[
                    ToolCall(
                        call_id="call-old",
                        name="read_file",
                        arguments={"path": "old.py"},
                        provider_item_id="fc-old",
                        metadata={"status": "completed"},
                    )
                ],
            ),
            ChatMessage(
                role="tool",
                tool_call_id="call-old",
                content=[
                    ContentPart(type="text", text='{"content":"old"}')
                ],
            ),
        ]
    )
    try:
        result = adapter.execute(request)
        assert [item["kind"] for item in result.data["items"]] == [
            "reasoning",
            "tool_call",
            "text",
        ]
        assert result.data["text"] == "继续检查。"
        assert result.data["tool_calls"][0]["provider_item_id"] == "fc-item-1"
    finally:
        adapter.close()


def test_openai_and_glm_streaming(tmp_path) -> None:
    def openai_handler(request: httpx.Request) -> httpx.Response:
        content = (
            'data: {"type":"response.output_text.delta","delta":"OK"}\n\n'
            'data: {"type":"response.completed","response":{"id":"r1","status":"completed","usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}\n\n'
            "data: [DONE]\n\n"
        )
        return httpx.Response(200, text=content)

    openai = adapter_with_mock(OpenAIAdapter, "openai", openai_handler, tmp_path)
    try:
        events = list(
            openai.stream(
                chat_request("openai_new", "gpt_default", stream=True)
            )
        )
        assert events[0].data["text"] == "OK"
        assert events[-1].kind == "completed"
    finally:
        openai.close()

    def glm_handler(request: httpx.Request) -> httpx.Response:
        content = (
            'data: {"choices":[{"delta":{"content":"OK"},"finish_reason":null}]}\n\n'
            'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n\n'
            'data: {"choices":[],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}\n\n'
            "data: [DONE]\n\n"
        )
        return httpx.Response(200, text=content)

    glm = adapter_with_mock(GLMAdapter, "glm", glm_handler, tmp_path)
    try:
        events = list(glm.stream(chat_request("glm_new", "glm_chat", stream=True)))
        assert events[0].data["text"] == "OK"
        assert events[-1].kind == "completed"
        assert events[-1].usage is not None
        assert events[-1].usage.total_tokens == 2
    finally:
        glm.close()


def test_glm_pure_tool_call_output(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        assert body["tool_choice"] == "auto"
        assert body["tools"][0]["function"]["name"] == "read_file"
        return httpx.Response(
            200,
            json={
                "id": "glm-tools",
                "choices": [
                    {
                        "message": {
                            "content": None,
                            "tool_calls": [
                                {
                                    "id": "glm-call-1",
                                    "type": "function",
                                    "function": {
                                        "name": "read_file",
                                        "arguments": '{"path":"x.py"}',
                                    },
                                }
                            ],
                        },
                        "finish_reason": "tool_calls",
                    }
                ],
            },
        )

    adapter = adapter_with_mock(GLMAdapter, "glm", handler, tmp_path)
    try:
        result = adapter.execute(tool_request("glm_new", "glm_chat"))
        assert [item["kind"] for item in result.data["items"]] == ["tool_call"]
        assert result.data["text"] == ""
        assert result.data["tool_calls"][0]["arguments"] == {"path": "x.py"}
    finally:
        adapter.close()


def test_http_transport_maps_retry_after(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            429,
            headers={"Retry-After": "0.25"},
            json={"error": {"message": "slow down"}},
        )

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=1,
        transport=httpx.MockTransport(handler),
    )
    try:
        try:
            transport.request_json("GET", "/limited")
        except ProviderError as exc:
            assert exc.error.code == "REMOTE-003"
            assert exc.error.retryable
            assert exc.retry_after == 0.25
        else:
            raise AssertionError("429 should raise ProviderError")
    finally:
        transport.close()


def test_http_transport_reads_streaming_error_response() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            401,
            json={
                "error": {
                    "message": "Authentication Fails, Your api key: ****1cbb is invalid"
                }
            },
        )

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=1,
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderError) as caught:
            list(transport.stream_sse("POST", "/stream", json_body={}))
        assert caught.value.error.code == "REMOTE-001"
        assert "Authentication Fails" in caught.value.error.message
    finally:
        transport.close()


@pytest.mark.parametrize(
    ("adapter_class", "provider", "model_id"),
    [
        (DeepSeekAdapter, "deepseek", "deepseek_flash"),
        (GLMAdapter, "glm", "glm_chat"),
        (OpenAIAdapter, "openai", "gpt_default"),
    ],
)
def test_all_remote_adapters_map_streaming_auth_errors(
    adapter_class,
    provider: str,
    model_id: str,
    tmp_path,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            401,
            json={"error": {"message": "invalid credential"}},
        )

    adapter = adapter_with_mock(adapter_class, provider, handler, tmp_path)
    try:
        with pytest.raises(ProviderError) as caught:
            list(adapter.stream(chat_request(f"{provider}_new", model_id, stream=True)))
        assert caught.value.error.code == "REMOTE-001"
        assert caught.value.error.message == "invalid credential"
    finally:
        adapter.close()


@pytest.mark.parametrize(
    ("adapter_class", "provider", "model_id", "api_key"),
    [
        (DeepSeekAdapter, "deepseek", "deepseek_flash", "sk-firstsk-second"),
        (OpenAIAdapter, "openai", "gpt_default", "sk-firstsk-second"),
        (GLMAdapter, "glm", "glm_chat", "credential with whitespace"),
    ],
)
def test_remote_adapters_reject_malformed_api_keys(
    adapter_class,
    provider: str,
    model_id: str,
    api_key: str,
    tmp_path,
) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        raise AssertionError("malformed key must be rejected before the HTTP request")

    adapter = adapter_with_mock(adapter_class, provider, handler, tmp_path)
    adapter.channel = adapter.channel.model_copy(update={"api_key": api_key})
    try:
        with pytest.raises(ProviderError) as caught:
            adapter.execute(chat_request(f"{provider}_new", model_id))
        assert caught.value.error.code == "REMOTE-001"
    finally:
        adapter.close()


def test_remote_adapter_resolves_environment_credential(
    monkeypatch,
    tmp_path,
) -> None:
    monkeypatch.delenv("DASHSCOPE_API_KEY", raising=False)
    data = {
        "channel_id": "qwen_env",
        "provider_id": "qwen",
        "adapter": "qwen",
        "enabled": True,
        "base_url": "https://dashscope.aliyuncs.com/compatible-mode/v1",
        "auth_kind": "bearer",
        "credential_ref": "env:DASHSCOPE_API_KEY",
        "models": TEST_MODELS["qwen"],
    }
    channel = ChannelConfig.model_validate(data)
    runtime = RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    adapter = QwenAdapter(
        channel,
        runtime,
        ArtifactManager(runtime.media, base_dir=tmp_path),
    )
    authorization_headers: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        authorization_headers.append(request.headers["Authorization"])
        assert request.headers["X-Client-Test"] == "preserved"
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {"content": "OK"},
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    try:
        adapter.channel = adapter.channel.model_copy(
            update={"headers": {"X-Client-Test": "preserved"}}
        )
        adapter.transport.headers["X-Client-Test"] = "preserved"
        adapter.transport._transport = httpx.MockTransport(handler)
        adapter.transport.reconnect()

        assert adapter.health()["status"] == "unconfigured"
        with pytest.raises(ProviderError) as missing:
            adapter.execute(chat_request("qwen_env", "qwen_chat"))
        assert missing.value.error.code == "REMOTE-001"
        assert authorization_headers == []

        monkeypatch.setenv("DASHSCOPE_API_KEY", "environment-secret-a")
        assert adapter.health()["status"] == "ready"
        assert adapter.execute(
            chat_request("qwen_env", "qwen_chat")
        ).data["text"] == "OK"

        monkeypatch.setenv("DASHSCOPE_API_KEY", "environment-secret-b")
        assert adapter.execute(
            chat_request("qwen_env", "qwen_chat")
        ).data["text"] == "OK"
        assert authorization_headers == [
            "Bearer environment-secret-a",
            "Bearer environment-secret-b",
        ]
    finally:
        adapter.close()


def test_missing_environment_credential_does_not_break_manager_startup(
    monkeypatch,
    tmp_path,
) -> None:
    monkeypatch.delenv("YICHEN_LLM_QWEN_MISSING_STARTUP_KEY", raising=False)
    channel = ChannelConfig(
        channel_id="qwen_missing_env",
        provider_id="qwen",
        adapter="qwen",
        enabled=True,
        base_url="https://dashscope.aliyuncs.com/compatible-mode/v1",
        auth_kind="bearer",
        credential_ref="env:YICHEN_LLM_QWEN_MISSING_STARTUP_KEY",
        models=TEST_MODELS["qwen"],
    )
    runtime = RuntimeConfig(
        media=MediaSettings(
            allowed_local_roots=[str(tmp_path)],
            artifact_dir=str(tmp_path / "artifacts"),
        )
    )
    manager = LLMManager(
        ChannelsConfig(channels=[channel]),
        runtime,
        ArtifactManager(runtime.media, base_dir=tmp_path),
    )
    adapter = manager._adapters["qwen_missing_env"]

    def unexpected_http(*args, **kwargs):
        raise AssertionError("missing credential must fail before HTTP")

    adapter.transport.request_json = unexpected_http  # type: ignore[method-assign]
    try:
        assert manager.health()["qwen_missing_env"]["status"] == "unconfigured"
        with pytest.raises(ProviderError) as missing:
            manager.execute(
                chat_request("qwen_missing_env", "qwen_chat")
            )
        assert missing.value.error.code == "REMOTE-001"
    finally:
        manager.close()


def test_http_transport_accepts_http_date_retry_after() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        return httpx.Response(
            429,
            headers={"Retry-After": "Wed, 21 Oct 2099 07:28:00 GMT"},
            json={"error": "slow down"},
        )

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=1,
        transport=httpx.MockTransport(handler),
    )
    try:
        with pytest.raises(ProviderError) as caught:
            transport.request_json("GET", "/limited")
        assert caught.value.error.code == "REMOTE-003"
        assert caught.value.error.message == "slow down"
        assert caught.value.retry_after is not None
        assert caught.value.retry_after > 0
    finally:
        transport.close()


def test_glm_all_operations(tmp_path) -> None:
    video_polls = 0

    def handler(request: httpx.Request) -> httpx.Response:
        nonlocal video_polls
        path = request.url.path
        if path.endswith("/chat/completions"):
            return httpx.Response(
                200,
                json={"choices": [{"message": {"content": "OK"}, "finish_reason": "stop"}]},
            )
        if path.endswith("/embeddings"):
            return httpx.Response(200, json={"data": [{"index": 0, "embedding": [0.2]}]})
        if path.endswith("/rerank"):
            return httpx.Response(200, json={"results": [{"index": 0, "score": 1.0}]})
        if path.endswith("/images/generations"):
            return httpx.Response(200, json={"data": [{"b64_json": "aW1hZ2U="}]})
        if path.endswith("/videos/generations"):
            return httpx.Response(200, json={"id": "video-1"})
        if path.endswith("/async-result/video-1"):
            video_polls += 1
            return httpx.Response(
                200,
                json={
                    "task_status": "SUCCESS",
                    "video_result": [{"url": "https://example.test/video.mp4"}],
                },
            )
        raise AssertionError(path)

    adapter = adapter_with_mock(GLMAdapter, "glm", handler, tmp_path)
    channel_id = "glm_new"
    reference = LLMParameters(artifact_policy=ArtifactPolicy.REFERENCE)
    requests = [
        chat_request(channel_id, "glm_chat"),
        LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="glm_embedding"),
            operation=Operation.EMBEDDING,
            input=LLMInput(texts=["x"]),
        ),
        LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="glm_rerank"),
            operation=Operation.RERANK,
            input=LLMInput(query="x", documents=["x"]),
        ),
        LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="glm_image"),
            operation=Operation.IMAGE_GENERATION,
            input=LLMInput(prompt="x"),
            parameters=reference,
        ),
        LLMRequest(
            route=LLMRoute(channel_id=channel_id, model_id="glm_video"),
            operation=Operation.VIDEO_GENERATION,
            input=LLMInput(prompt="x"),
            parameters=reference,
        ),
        ]
    try:
        progress = []
        results = [
            adapter.execute(
                request,
                progress=progress.append
                if request.operation == Operation.VIDEO_GENERATION
                else None,
            )
            for request in requests
        ]
        assert results[0].data["text"] == "OK"
        assert results[1].data["embeddings"] == [[0.2]]
        assert results[2].data["results"][0]["index"] == 0
        assert results[3].artifacts[0].media_type == "image"
        assert results[4].artifacts[0].media_type == "video"
        assert video_polls == 1
        assert [event.data["status"] for event in progress] == [
            "SUBMITTED",
            "SUCCESS",
        ]
    finally:
        adapter.close()


def test_glm_video_resume_skips_generation_submission(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        if request.method == "POST":
            raise AssertionError("resumed video task must not be submitted again")
        assert request.url.path.endswith("/async-result/video-1")
        return httpx.Response(
            200,
            json={
                "task_status": "SUCCESS",
                "video_result": [{"url": "https://example.test/video.mp4"}],
            },
        )

    adapter = adapter_with_mock(GLMAdapter, "glm", handler, tmp_path)
    request = LLMRequest(
        route=LLMRoute(channel_id="glm_new", model_id="glm_video"),
        operation=Operation.VIDEO_GENERATION,
        input=LLMInput(prompt="x"),
        parameters=LLMParameters(artifact_policy=ArtifactPolicy.REFERENCE),
    )
    progress = []
    try:
        result = adapter.execute(
            request,
            progress=progress.append,
            resume_state={"provider_task_id": "video-1"},
        )
        assert result.data["provider_task_id"] == "video-1"
        assert [event.data["status"] for event in progress] == [
            "RESUMED",
            "SUCCESS",
        ]
    finally:
        adapter.close()


def test_volcengine_vision_and_embedding(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        if request.url.path.endswith("/chat/completions"):
            assert body["model"] == "test-volc-vision-model"
            parts = body["messages"][0]["content"]
            assert any(part.get("type") == "image_url" for part in parts)
            return httpx.Response(
                200,
                json={
                    "choices": [
                        {
                            "message": {"role": "assistant", "content": "图片描述"},
                            "finish_reason": "stop",
                        }
                    ]
                },
            )
        assert request.url.path.endswith("/embeddings")
        assert body["model"] == "test-volc-embedding-model"
        return httpx.Response(
            200,
            json={"data": [{"index": 0, "embedding": [0.3]}], "model": "test-volc-embedding-model"},
        )

    adapter = adapter_with_mock(VolcengineAdapter, "volcengine", handler, tmp_path)
    image = MediaAsset(
        media_type="image",
        sources=[
            MediaSource(
                kind=MediaSourceType.BASE64,
                value="aW1hZ2U=",
                mime_type="image/png",
            )
        ],
    )
    vision = LLMRequest(
        route=LLMRoute(channel_id="volcengine", model_id="volc_vision"),
        operation=Operation.IMAGE_UNDERSTANDING,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[
                        ContentPart(type="text", text="describe"),
                        ContentPart(type="image", media=image),
                    ],
                )
            ]
        ),
    )
    embedding = LLMRequest(
        route=LLMRoute(channel_id="volcengine", model_id="volc_embedding"),
        operation=Operation.EMBEDDING,
        input=LLMInput(texts=["x"]),
    )
    try:
        vision_result = adapter.execute(vision)
        assert vision_result.data["text"] == "图片描述"
        embedding_result = adapter.execute(embedding)
        assert embedding_result.data["embeddings"] == [[0.3]]
    finally:
        adapter.close()


def test_volcengine_ws_frame_helpers() -> None:
    event = _tts_event_frame(1, b"{}")
    assert event[:4] == bytes([0x11, 0x14, 0x10, 0x00])
    assert struct.unpack(">i", event[4:8])[0] == 1
    assert struct.unpack(">I", event[8:12])[0] == 2

    server = (
        bytes([0x11, 0x94, 0x10, 0x00])
        + struct.pack(">i", 352)
        + struct.pack(">I", 0)
        + struct.pack(">I", 2)
        + b"{}"
    )
    parsed = _parse_server_frame(server)
    assert parsed["message_type"] == 0x9
    assert parsed["event"] == 352
    assert parsed["payload"] == b"{}"


@pytest.mark.parametrize("ack_code", [20000000, 41000001])
def test_volcengine_stt_sends_the_documented_frames(tmp_path, monkeypatch, ack_code) -> None:
    frames = []
    ack = gzip.compress(json.dumps({"code": ack_code}).encode())
    transcript = gzip.compress(json.dumps({"code": 20000000, "result": {"text": "recognized fixture"}}).encode())

    class Socket:
        def send(self, frame):
            frames.append(frame)

        def recv(self, **_kwargs):
            if len(frames) == 1:
                return bytes([0x11, 0x91, 0x11, 0x00]) + struct.pack(">iI", 1, len(ack)) + ack
            return bytes([0x11, 0x92, 0x11, 0x00]) + struct.pack(">I", len(transcript)) + transcript

    @contextmanager
    def connect(endpoint, *, additional_headers, **_kwargs):
        assert endpoint == "wss://openspeech.bytedance.com/api/v3/plan/sauc/bigmodel_async"
        assert additional_headers["X-Api-Resource-Id"] == "volc.seedasr.sauc.duration"
        yield Socket()

    monkeypatch.setattr("core.llm_core.remote_call.providers.volcengine.adapter.ws_connect", connect)
    registration = load_channel("volcengine").model_dump(mode="json")
    registration.update(channel_role="stt", models=[{
        "model_id": "fixture-stt", "provider_model": "bigmodel", "operations": ["speech_to_text"],
    }])
    channel = ChannelConfig.model_validate(registration)
    adapter = adapter_with_mock(VolcengineAdapter, "volcengine", None, tmp_path, channel=channel)
    try:
        asset = MediaAsset(media_type="audio", filename="sample.wav", sources=[
            MediaSource(kind=MediaSourceType.BASE64, value="UklGRg==", mime_type="audio/wav"),
        ])
        request = LLMRequest(route=LLMRoute(channel_id=channel.channel_id, model_id="fixture-stt"),
            operation=Operation.SPEECH_TO_TEXT, input=LLMInput(media=asset))
        if ack_code != 20000000:
            with pytest.raises(ProviderError, match="STT failed"):
                adapter.execute(request)
            assert len(frames) == 1
            return
        assert adapter.execute(request).data["text"] == "recognized fixture"
        start, final_audio = (_parse_server_frame(frame) for frame in frames)
        assert start["message_type"] == 1 and final_audio["message_type"] == 2
        assert start["sequence"] == 1 and start["compression"] == 1
        payload = json.loads(start["payload"])
        assert payload["request"]["model_name"] == "bigmodel"
        assert payload["audio"]["rate"] == 16000 and "sample_rate" not in payload["audio"]
        assert final_audio["flags"] == 3 and final_audio["sequence"] == -2 and final_audio["payload"] == b"RIFF"
    finally:
        adapter.close()


@pytest.mark.parametrize("host,expected", [
    ("dashscope.aliyuncs.com", "dashscope.aliyuncs.com"),
    ("sample.cn-beijing.maas.aliyuncs.com", "sample.cn-beijing.maas.aliyuncs.com"),
    ("dashscope-intl.aliyuncs.com", None),
    ("sample.ap-southeast-1.maas.aliyuncs.com", None),
    ("proxy.example.test", None),
])
def test_qwen_stt_does_not_redirect_a_channel_to_another_region(tmp_path, host, expected) -> None:
    base = f"https://{host}/api/v1"
    channel = load_channel("qwen").model_copy(update={"base_url": base})
    adapter = adapter_with_mock(QwenAdapter, "qwen", None, tmp_path, channel=channel)
    try:
        assert adapter._compatible_mode_base(base) == f"https://{host}/compatible-mode/v1"
        if expected is None:
            with pytest.raises(ProviderError, match="requires a Beijing endpoint"):
                adapter._default_stt_ws_url()
        else:
            assert adapter._default_stt_ws_url() == f"wss://{expected}/api-ws/v1/inference"
    finally:
        adapter.close()


def test_qwen_embedding_and_tts(tmp_path) -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        body = json.loads(request.content)
        if request.url.path.endswith("/compatible-mode/v1/embeddings"):
            assert body["model"] == "test-qwen-embedding-model"
            return httpx.Response(
                200,
                json={"data": [{"index": 0, "embedding": [0.4]}]},
            )
        assert request.url.path.endswith(
            "/api/v1/services/aigc/multimodal-generation/generation"
        )
        assert body["model"] == "test-qwen-tts-model"
        assert body["input"]["voice"] == "Cherry"
        return httpx.Response(
            200,
            json={
                "output": {
                    "audio": {
                        "url": "https://example.test/speech.wav",
                        "data": "",
                    }
                }
            },
        )

    adapter = adapter_with_mock(QwenAdapter, "qwen", handler, tmp_path)
    embedding = LLMRequest(
        route=LLMRoute(channel_id="qwen", model_id="qwen_embedding"),
        operation=Operation.EMBEDDING,
        input=LLMInput(texts=["x"]),
    )
    tts = LLMRequest(
        route=LLMRoute(channel_id="qwen", model_id="qwen_tts"),
        operation=Operation.TEXT_TO_SPEECH,
        input=LLMInput(text="你好"),
        parameters=LLMParameters(artifact_policy=ArtifactPolicy.REFERENCE),
    )
    try:
        embedding_result = adapter.execute(embedding)
        assert embedding_result.data["embeddings"] == [[0.4]]
        tts_result = adapter.execute(tts)
        assert tts_result.artifacts[0].sources[0].kind == MediaSourceType.URL
    finally:
        adapter.close()
