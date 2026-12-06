"""Explicit one-shot probe using Beichen's actual provider adapters."""

from __future__ import annotations

import tempfile
import base64
import io
import wave
from typing import Any

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.bundled_local_channel import is_bundled_reviewer
from core.llm_core.channel_permit import ChannelPermitUnavailable, physical_channel_permit
from core.shared.model_connection_test import (
    CONNECTION_TEST_TIMEOUT_SECONDS,
    ConnectionTestUnavailable,
    require_connection_output,
)
from core.llm_core.contracts import ChannelsConfig, LLMRequest, Operation
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.http_transport import provider_request_timeout


def prepare_model_connection_test(application: Any, channel_id: str, model_id: str):
    runtime = application.llm_core_runtime
    return prepare_registered_connection_test(
        runtime.config_store, runtime.runtime_config, channel_id, model_id,
        credential_ready=application._llm_channel_credential_ready,
    )


def prepare_registered_connection_test(store, runtime_config, channel_id, model_id, *, credential_ready):
    channel = next((item for item in store.load_channels().channels
                    if item.channel_id == channel_id), None)
    model = next((item for item in channel.models if item.model_id == model_id), None) if channel else None
    if channel is None or model is None:
        raise ConnectionTestUnavailable("model_not_found")
    if is_bundled_reviewer(adapter=channel.adapter, channel_id=channel.channel_id,
                           provider_id=channel.provider_id, model_id=model.model_id):
        raise ConnectionTestUnavailable("approval_review_only", unsupported=True)
    if not channel.enabled:
        raise ConnectionTestUnavailable("channel_unavailable")
    if not credential_ready(channel):
        raise ConnectionTestUnavailable("credential_missing")
    if channel.adapter in {"local_speech", "local_placeholder", "gpt_sovits_minimal"}:
        raise ConnectionTestUnavailable("bounded_local_test_unavailable", unsupported=True)
    operation = {"chat": Operation.CHAT, "vision": Operation.CHAT, "embedding": Operation.EMBEDDING,
                 "rerank": Operation.RERANK, "tts": Operation.TEXT_TO_SPEECH,
                 "stt": Operation.SPEECH_TO_TEXT}.get(channel.channel_role)
    if channel.channel_role == "vision":
        if channel.adapter not in {"openai", "qwen", "glm", "ollama", "deepseek", "volcengine"}:
            raise ConnectionTestUnavailable("operation_unsupported", unsupported=True)
        # This ephemeral transport probe tests text connectivity only. It does
        # not add chat/vision capabilities to the persisted production model.
        model = model.model_copy(update={"operations": {Operation.CHAT}})
    if operation is None or operation not in model.operations:
        raise ConnectionTestUnavailable("operation_unsupported", unsupported=True)
    registered = channel
    defaults = {key: value for key, value in model.default_parameters.items()
                if operation is Operation.TEXT_TO_SPEECH and key in {"voice", "audio_format"}}
    channel = channel.model_copy(update={"models": [model.model_copy(update={"default_parameters": defaults})]})
    test_input = {
        Operation.CHAT: {"messages": [{"role": "user", "content": [{"type": "text", "text": "Reply OK."}]}]},
        Operation.EMBEDDING: {"texts": ["OK"]},
        Operation.RERANK: {"query": "OK", "documents": ["OK"]},
        Operation.TEXT_TO_SPEECH: {"text": "OK"},
    }.get(operation)
    if operation is Operation.SPEECH_TO_TEXT:
        audio = io.BytesIO()
        with wave.open(audio, "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(16000)
            wav.writeframes(b"\0\0" * 4000)
        test_input = {"media": {"media_type": "audio", "filename": "connection-test.wav",
            "sources": [{"kind": "base64", "mime_type": "audio/wav",
                         "value": base64.b64encode(audio.getvalue()).decode("ascii")}]}}
    request = LLMRequest(route={"channel_id": channel_id, "model_id": model_id},
                         operation=operation, input=test_input,
                         parameters={"provider_options": {"think": False}}
                         if operation is Operation.CHAT and channel.adapter == "ollama" else {})

    def call() -> None:
        # Isolate generated speech artifacts from personal media and memory.
        with tempfile.TemporaryDirectory(prefix="yichen-model-test-") as temporary:
            media = runtime_config.media.model_copy(update={
                "artifact_dir": temporary, "allowed_local_roots": [temporary],
                "download_timeout_seconds": CONNECTION_TEST_TIMEOUT_SECONDS,
            })
            config = runtime_config.model_copy(update={
                "media": media,
                "retry": runtime_config.retry.model_copy(update={
                    "timeout_seconds": CONNECTION_TEST_TIMEOUT_SECONDS,
                    "timeout_is_hard_ceiling": True, "timeout_is_fixed_budget": True,
                    "max_retries": 0, "max_reconnects": 0,
                }),
            })
            manager = LLMManager(ChannelsConfig(channels=[channel]), config, ArtifactManager(media))
            try:
                try:
                    with physical_channel_permit(
                        store.channel_permit_root, channel_id, registered.max_concurrent, timeout_seconds=5.0,
                    ):
                        latest = next((row for row in store.load_channels().channels if row.channel_id == channel_id), None)
                        if latest != registered or not credential_ready(latest):
                            raise ConnectionTestUnavailable("channel_changed")
                        with provider_request_timeout(CONNECTION_TEST_TIMEOUT_SECONDS - 5.0):
                            output = manager.execute(request)
                except ChannelPermitUnavailable:
                    raise ConnectionTestUnavailable("channel_busy") from None
                if operation is Operation.SPEECH_TO_TEXT and channel.adapter == "openai":
                    provider_output = output.data.get("provider")
                    if not isinstance(provider_output, dict) or not isinstance(provider_output.get("text"), str):
                        raise ConnectionTestUnavailable("response_invalid")
                require_connection_output(operation.value, output.data, output.artifacts)
            finally:
                manager.close()

    return operation.value, call
