"""Use canonical provider audio messages on the existing bounded wire owner."""

from __future__ import annotations

import base64
import binascii
import time

from core.llm_core.contracts import (
    ArtifactPolicy, ChannelConfig, LLMInput, LLMParameters, LLMRequest, LLMRoute,
    MediaAsset, MediaSource, MediaSourceType, ModelSpec, Operation as CoreOperation, RuntimeConfig,
)
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.providers.glm.adapter import GLMAdapter
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from .assets import AssetResolutionError
from .contracts import AssetKind, Operation
from .providers import ProviderExecutionError


VOICE_INPUT_MAX_BYTES = 2 * 1024 * 1024
VOICE_OUTPUT_MAX_BYTES = 512 * 1024
VOICE_TEXT_MAX_BYTES = 4_000


class _OwnedVoiceArtifacts:
    def __init__(self, media: MediaAsset | None, wav: bytes | None):
        self.media, self.wav = media, wav

    def read_bytes(self, media):
        if media is not self.media or self.wav is None:
            raise ProviderExecutionError("llm.asset_manifest_missing", "Voice input is not bound to this provider attempt.")
        return self.wav, "audio/wav", "recording.wav"

    def materialize(self, asset, policy):
        if policy is not ArtifactPolicy.REFERENCE:
            raise ProviderExecutionError("llm.request_invalid", "Voice output must not write an independent artifact.")
        return asset


class _OwnedVoiceTransport:
    def __init__(self, provider, operation, output_limit):
        self._provider, self._operation, self._output_limit = provider, operation, output_limit
        self._used = False

    def request_json(self, method, path, *, json_body=None, data=None, files=None, expected_binary=False):
        transcribe = self._operation is Operation.SPEECH_TO_TEXT
        expected = "/audio/transcriptions" if transcribe else "/audio/speech"
        if (self._used or method != "POST" or path != expected or expected_binary == transcribe
                or (transcribe and (json_body is not None or data is None or files is None))
                or (not transcribe and (json_body is None or data is not None or files is not None))):
            raise ProviderExecutionError("llm.request_invalid", "Voice transport request is not the owned operation.")
        self._used = True
        return self._provider._request_json(method, path.lstrip("/"), json_body, form_data=data, files=files,
            expected_binary=expected_binary, wait_for_output=True,
            maximum_response_bytes=256 * 1024 if transcribe else self._output_limit,
            generation_deadline=time.monotonic() + 60.0)

    def close(self):
        # The Workbench runtime owns the transport and cancellation.
        return None


def execute_voice_provider(provider, request, model):
    operation, channel = request.operation, provider.channel
    transcribe = operation is Operation.SPEECH_TO_TEXT
    if channel.adapter != "openai" and not (transcribe and channel.adapter == "glm"):
        raise ProviderExecutionError("llm.operation_unsupported", "This provider does not have a Workbench voice adapter.")
    wav, media = None, None
    if transcribe:
        asset = provider._resolved_assets.get(request.input.get("asset_id"))
        if (asset is None or asset.kind is not AssetKind.AUDIO or asset.mime_type != "audio/wav"
                or provider._asset_manager is None or not 44 < asset.size_bytes <= VOICE_INPUT_MAX_BYTES):
            raise ProviderExecutionError("llm.asset_manifest_missing", "The voice recording lacks a verified WAV binding.")
        try:
            data_uri = provider._asset_manager.data_uri(asset, maximum_bytes=VOICE_INPUT_MAX_BYTES)
            encoded = data_uri.split(",", 1)[1]
            wav = base64.b64decode(encoded, validate=True)
        except (AssetResolutionError, ValueError, IndexError, binascii.Error) as error:
            raise ProviderExecutionError("llm.asset_manifest_missing", "The voice recording is unavailable.") from error
        media = MediaAsset(asset_id=asset.asset_id, media_type="audio", filename="recording.wav", sources=[
            MediaSource(kind=MediaSourceType.BASE64, value=encoded, mime_type="audio/wav")])
    else:
        text = request.input.get("text")
        if not isinstance(text, str) or not text.strip() or len(text.encode("utf-8")) > VOICE_TEXT_MAX_BYTES:
            raise ProviderExecutionError("llm.request_invalid", "Speech input exceeds its bounded text limit.")

    core_operation = CoreOperation(operation.value)
    core_channel = ChannelConfig(channel_id=channel.channel_id, provider_id=channel.provider_id,
        adapter=channel.adapter, channel_role="stt" if transcribe else "tts", enabled=channel.enabled,
        base_url=channel.base_url, auth_kind=channel.auth_kind, api_key=channel.api_key,
        headers=dict(channel.headers), options=dict(channel.options), max_concurrent=channel.max_concurrent,
        models=[ModelSpec(model_id=model.model_id, provider_model=model.provider_model,
                          operations={core_operation}, default_parameters=dict(model.default_parameters))])
    adapter_class = OpenAIAdapter if channel.adapter == "openai" else GLMAdapter
    adapter = adapter_class(core_channel, RuntimeConfig(), _OwnedVoiceArtifacts(media, wav))
    adapter.transport.close()
    result_limit = min(VOICE_OUTPUT_MAX_BYTES, max(1, (provider.runtime.max_result_bytes - 512) * 3 // 4))
    adapter.transport = _OwnedVoiceTransport(provider, operation, result_limit)
    audio_format = model.default_parameters.get("audio_format", "mp3")
    if audio_format not in {"mp3", "wav"}:
        audio_format = "mp3"
    core_request = LLMRequest(request_id=request.job_id,
        route=LLMRoute(channel_id=channel.channel_id, model_id=model.model_id), operation=core_operation,
        input=LLMInput(media=media, text=request.input.get("text")),
        parameters=LLMParameters(audio_format=None if transcribe else audio_format, artifact_policy=ArtifactPolicy.REFERENCE))
    try:
        result = adapter.execute(core_request)
    except ProviderError as error:
        raise ProviderExecutionError("llm.provider_response_failed", "The registered voice provider rejected the request.") from error
    finally:
        adapter.close()
    if transcribe:
        text = result.data.get("text")
        if not isinstance(text, str) or not text.strip() or len(text.encode("utf-8")) > 24_000:
            raise ProviderExecutionError("llm.provider_response_invalid.no_output", "The voice provider returned no usable transcription.")
        return {"data": {"text": text.strip()}}
    if len(result.artifacts) != 1 or len(result.artifacts[0].sources) != 1:
        raise ProviderExecutionError("llm.provider_response_invalid.no_output", "The voice provider returned no usable speech audio.")
    [source] = result.artifacts[0].sources
    try:
        body = base64.b64decode(source.value, validate=True) if source.kind is MediaSourceType.BASE64 else b""
    except (ValueError, binascii.Error):
        body = b""
    signature = ((body.startswith(b"RIFF") and body[8:12] == b"WAVE") if audio_format == "wav" else
                 body.startswith(b"ID3") or (len(body) > 2 and body[0] == 0xFF and body[1] & 0xE0 == 0xE0))
    if not signature or not 12 <= len(body) <= result_limit:
        raise ProviderExecutionError("llm.provider_response_invalid.no_output", "The voice provider returned invalid speech audio.")
    return {"data": {"audio_base64": source.value, "mime_type": "audio/wav" if audio_format == "wav" else "audio/mpeg"}}
