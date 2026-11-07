from __future__ import annotations

import io
import threading
import time
import wave

import numpy as np
import pytest

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import (
    ChannelConfig,
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMRequest,
    LLMRoute,
    MediaAsset,
    MediaSettings,
    MediaSource,
    MediaSourceType,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from core.llm_core.local_deploy.adapter import LocalPlaceholderAdapter
from core.llm_core.local_deploy.speech import LocalSpeechAdapter, _decode_pcm_wave
from core.llm_core.remote_call.base import ProviderError, ProviderResult


def test_pcm_wave_decoder_downmixes_and_resamples() -> None:
    payload = _pcm_wave(sample_rate=8_000, channels=2, frame_count=4_000)

    samples, sample_rate = _decode_pcm_wave(payload, np)

    assert sample_rate == 16_000
    assert samples.dtype == np.float32
    assert 7_990 <= samples.size <= 8_010


def test_local_speech_health_and_error_are_precise_when_models_are_missing(
    tmp_path,
) -> None:
    audio = tmp_path / "voice.wav"
    audio.write_bytes(_pcm_wave())
    adapter = LocalSpeechAdapter(
        _channel(tmp_path / "missing-models"),
        RuntimeConfig(media=MediaSettings(allowed_local_roots=[str(tmp_path)])),
        ArtifactManager(
            MediaSettings(
                allowed_local_roots=[str(tmp_path)],
                artifact_dir=str(tmp_path / "artifacts"),
            )
        ),
    )

    health = adapter.health()
    assert health["status"] == "model_missing"
    assert health["models"]["sensevoice_zh_int8"]["available"] is False

    request = LLMRequest(
        route=LLMRoute(
            channel_id="local_placeholder",
            model_id="sensevoice_zh_int8",
        ),
        operation=Operation.SPEECH_TO_TEXT,
        input=LLMInput(
            media=MediaAsset(
                media_type="audio",
                sources=[
                    MediaSource(
                        kind=MediaSourceType.LOCAL_PATH,
                        value=str(audio),
                        mime_type="audio/wav",
                    )
                ],
            )
        ),
    )
    with pytest.raises(ProviderError) as raised:
        adapter.execute(request)
    assert raised.value.error.code == "LOCAL-SPEECH-002"
    assert raised.value.error.details["model_id"] == "sensevoice_zh_int8"


def test_local_speech_health_does_not_report_models_available_without_runtime(
    tmp_path, monkeypatch
) -> None:
    adapter = LocalSpeechAdapter(
        _channel(tmp_path),
        RuntimeConfig(),
        ArtifactManager(
            MediaSettings(
                allowed_local_roots=[str(tmp_path)],
                artifact_dir=str(tmp_path / "artifacts"),
            )
        ),
    )
    monkeypatch.setattr(adapter, "_runtime_available", lambda: False)
    monkeypatch.setattr(adapter, "_missing_stt_files", lambda: [])
    monkeypatch.setattr(adapter, "_missing_tts_files", lambda: [])

    health = adapter.health()

    assert health["status"] == "runtime_missing"
    assert health["models"]["sensevoice_zh_int8"]["available"] is False
    assert health["models"]["vits_aishell3_zh_int8"]["available"] is False


def test_managed_local_channel_rejects_non_speech_and_reports_speech_health(
    tmp_path,
) -> None:
    adapter = LocalPlaceholderAdapter(
        _channel(tmp_path / "missing-models"),
        RuntimeConfig(),
        ArtifactManager(
            MediaSettings(
                allowed_local_roots=[str(tmp_path)],
                artifact_dir=str(tmp_path / "artifacts"),
            )
        ),
    )
    request = LLMRequest(
        route=LLMRoute(
            channel_id="local_placeholder",
            model_id="sensevoice_zh_int8",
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
    )

    with pytest.raises(ProviderError) as raised:
        adapter.execute(request)

    assert raised.value.error.code == "LOCAL-SPEECH-005"
    health = adapter.health()
    assert health["provider_id"] == "local"
    assert health["status"] == "model_missing"
    assert "speech_status" not in health
    adapter.close()


def test_managed_local_channel_contract_rejects_placeholder_chat_models() -> None:
    with pytest.raises(ValueError, match="managed local speech channel"):
        ChannelConfig(
            channel_id="local_placeholder",
            provider_id="local",
            adapter="local_placeholder",
            enabled=True,
            models=[
                ModelSpec(
                    model_id="local_all",
                    provider_model="placeholder",
                    operations={Operation.CHAT},
                )
            ],
        )


def test_local_speech_idle_timer_unloads_without_another_request(tmp_path) -> None:
    adapter = LocalSpeechAdapter(
        _channel(tmp_path),
        RuntimeConfig(),
        ArtifactManager(
            MediaSettings(
                allowed_local_roots=[str(tmp_path)],
                artifact_dir=str(tmp_path / "artifacts"),
            )
        ),
    )
    adapter._idle_unload_seconds = 0.03
    with adapter._lock:
        adapter._recognizer = object()
        adapter._last_used_monotonic = time.monotonic()
        adapter._schedule_idle_unload_locked()

    deadline = time.monotonic() + 1
    while adapter._recognizer is not None and time.monotonic() < deadline:
        time.sleep(0.01)

    assert adapter._recognizer is None
    assert adapter._last_used_monotonic is None
    adapter.close()


@pytest.mark.parametrize("retire", ["close", "reconnect"])
@pytest.mark.parametrize("fail", [False, True])
def test_local_speech_retirement_does_not_wait_for_native_inference(
    tmp_path, monkeypatch, retire, fail
) -> None:
    adapter = LocalSpeechAdapter(
        _channel(tmp_path),
        RuntimeConfig(),
        ArtifactManager(MediaSettings(artifact_dir=str(tmp_path / "artifacts"))),
    )
    request = LLMRequest(
        route=LLMRoute(channel_id="local_placeholder", model_id="sensevoice_zh_int8"),
        operation=Operation.SPEECH_TO_TEXT,
        input=LLMInput(
            media=MediaAsset(
                media_type="audio",
                sources=[
                    MediaSource(
                        kind=MediaSourceType.LOCAL_PATH,
                        value=str(tmp_path / "voice.wav"),
                    )
                ],
            )
        ),
    )
    entered = threading.Event()
    release = threading.Event()
    retired = threading.Event()
    outcomes = []

    def transcribe(request):
        del request
        adapter._recognizer = object()
        entered.set()
        assert release.wait(3)
        if fail:
            raise ValueError("native failure")
        return ProviderResult(data={"text": "done"})

    def execute():
        try:
            outcomes.append(adapter.execute(request))
        except Exception as exc:
            outcomes.append(exc)

    def retire_adapter():
        getattr(adapter, retire)()
        retired.set()

    monkeypatch.setattr(adapter, "_transcribe", transcribe)
    monkeypatch.setattr(adapter, "_runtime_available", lambda: True)
    worker = threading.Thread(target=execute, daemon=True)
    cleanup = threading.Thread(target=retire_adapter, daemon=True)
    worker.start()
    try:
        assert entered.wait(1)
        cleanup.start()
        assert retired.wait(1), "retirement must not wait for native inference"
        assert worker.is_alive()
        assert adapter._recognizer is not None
        health = adapter.health()
        assert health["inference_running"] is True
        assert health["reset_pending"] is True
        with pytest.raises(ProviderError) as raised:
            adapter.execute(request)
        assert raised.value.error.code == "LOCAL-SPEECH-006"
        assert raised.value.error.retryable is True
    finally:
        release.set()
        worker.join(2)
        if cleanup.ident is not None:
            cleanup.join(2)
    assert not worker.is_alive()
    assert isinstance(outcomes[0], ValueError if fail else ProviderResult)
    assert adapter._recognizer is None
    assert adapter._tts is None
    assert adapter._idle_timer is None
    assert adapter._reset_requested.is_set() is False
    monkeypatch.setattr(adapter, "_transcribe", lambda request: ProviderResult(data={}))
    assert isinstance(adapter.execute(request), ProviderResult)
    adapter.close()


def _channel(model_root) -> ChannelConfig:
    return ChannelConfig(
        channel_id="local_placeholder",
        provider_id="local",
        adapter="local_placeholder",
        enabled=True,
        models=[
            ModelSpec(
                model_id="sensevoice_zh_int8",
                provider_model="sensevoice_zh_int8",
                operations={Operation.SPEECH_TO_TEXT},
            )
        ],
        options={"model_root": str(model_root), "num_threads": 1},
    )


def _pcm_wave(
    *,
    sample_rate: int = 16_000,
    channels: int = 1,
    frame_count: int = 1_600,
) -> bytes:
    target = io.BytesIO()
    with wave.open(target, "wb") as output:
        output.setnchannels(channels)
        output.setsampwidth(2)
        output.setframerate(sample_rate)
        output.writeframes(b"\x00\x00" * frame_count * channels)
    return target.getvalue()
