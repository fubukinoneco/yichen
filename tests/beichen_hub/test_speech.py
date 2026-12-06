from __future__ import annotations

import threading
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub.speech import BeichenSpeechService, SpeechServiceError
from core.beichen_hub.capabilities.speech import SpeechCapabilityProvider
from core.beichen_hub.contracts import AttachmentReference
from core.llm_core import MediaAsset, MediaSource, MediaSourceType


class _Handle:
    def __init__(self, result) -> None:
        self.result = result

    def wait(self, timeout):
        assert 0 < timeout <= 120
        return self.result

    def abandon(self, **kwargs) -> None:
        raise AssertionError(f"unexpected abandon: {kwargs}")


class _Gateway:
    def __init__(self, results) -> None:
        self.results = list(results)
        self.requests = []

    def submit(self, request, *, run_id):
        assert run_id
        self.requests.append(request)
        return _Handle(self.results.pop(0))


def test_speech_service_routes_stt_and_cleans_staged_audio(tmp_path) -> None:
    source = tmp_path / "source.wav"
    source.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    gateway = _Gateway(
        [
            SimpleNamespace(
                outcome="completed",
                terminal_event=SimpleNamespace(
                    data={"text": "  你好  "},
                    artifacts=[],
                    error=None,
                ),
            )
        ]
    )
    service = BeichenSpeechService(
        gateway=gateway,
        runtime=SimpleNamespace(health_snapshot=lambda: {"channels": {}}),
        data_root=tmp_path,
    )

    assert (
        service.transcribe_file(
            source,
            channel_id="speech-channel",
            model_id="stt-model",
            trusted_inside_data_root=True,
        )
        == "你好"
    )
    assert gateway.requests[0].operation.value == "speech_to_text"
    assert gateway.requests[0].route.channel_id == "speech-channel"
    assert gateway.requests[0].route.model_id == "stt-model"
    assert not list((tmp_path / "uploads" / "speech").glob("*.wav"))


def test_speech_service_returns_exact_local_tts_artifact(tmp_path) -> None:
    output = tmp_path / "tts.wav"
    output.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    media = MediaAsset(
        media_type="audio",
        filename="tts.wav",
        sources=[
            MediaSource(
                kind=MediaSourceType.LOCAL_PATH,
                value=str(output),
                mime_type="audio/wav",
            )
        ],
    )
    gateway = _Gateway(
        [
            SimpleNamespace(
                outcome="completed",
                terminal_event=SimpleNamespace(
                    data={},
                    artifacts=[media],
                    error=None,
                ),
            )
        ]
    )
    service = BeichenSpeechService(
        gateway=gateway,
        runtime=SimpleNamespace(health_snapshot=lambda: {"channels": {}}),
        data_root=tmp_path,
    )

    assert (
        service.synthesize(
            "你好",
            channel_id="speech-channel",
            model_id="tts-model",
            voice="speaker-2",
        )
        == media
    )
    request = gateway.requests[0]
    assert request.operation.value == "text_to_speech"
    assert request.parameters.voice == "speaker-2"


def test_speech_service_normalizes_missing_audio_before_gateway_submit(
    tmp_path,
) -> None:
    gateway = _Gateway([])
    service = BeichenSpeechService(
        gateway=gateway,
        runtime=SimpleNamespace(health_snapshot=lambda: {"channels": {}}),
        data_root=tmp_path,
    )

    with pytest.raises(SpeechServiceError) as raised:
        service.transcribe_file(
            tmp_path / "missing.wav",
            channel_id="speech-channel",
            model_id="stt-model",
        )

    assert raised.value.code == "speech.audio_invalid"
    assert raised.value.retryable is False
    assert gateway.requests == []


def test_speech_service_cancellation_abandons_inference_and_returns_error(
    tmp_path,
) -> None:
    source = tmp_path / "cancel.wav"
    source.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")

    class WaitingHandle:
        abandoned = None

        def wait(self, timeout):
            raise AssertionError(f"wait should not run after cancellation: {timeout}")

        def abandon(self, **kwargs):
            self.abandoned = kwargs

    handle = WaitingHandle()

    class WaitingGateway:
        def submit(self, request, *, run_id):
            del request, run_id
            cancelled.set()
            return handle

    cancelled = threading.Event()
    service = BeichenSpeechService(
        gateway=WaitingGateway(),
        runtime=SimpleNamespace(health_snapshot=lambda: {"channels": {}}),
        data_root=tmp_path,
    )

    with pytest.raises(SpeechServiceError) as raised:
        service.transcribe_file(
            source,
            channel_id="speech-channel",
            model_id="stt-model",
            cancellation_check=cancelled.is_set,
        )

    assert raised.value.code == "speech.inference_cancelled"
    assert handle.abandoned["code"] == "speech.inference_cancelled"


@pytest.mark.parametrize("cancel", [False, True])
def test_speech_service_queue_wait_observes_deadline_and_cancellation(
    tmp_path, cancel
) -> None:
    gateway = _Gateway([])
    finished = []
    status = SimpleNamespace(
        begin=lambda *args: "token",
        finish=lambda *args, **kw: finished.append(kw),
    )
    service = BeichenSpeechService(
        gateway=gateway,
        runtime=None,
        data_root=tmp_path,
        role_status=status,
    )
    service._timeout_seconds = 0.05
    cancelled = threading.Event()
    if cancel:
        cancelled.set()
    service._invoke_locks["tts"].acquire()
    started = time.monotonic()
    try:
        with pytest.raises(SpeechServiceError) as raised:
            service.synthesize(
                "hello",
                channel_id="speech-channel",
                model_id="tts-model",
                cancellation_check=cancelled.is_set,
            )
        assert service._invoke_locks["tts"].locked(), "must not release another request's lock"
    finally:
        service._invoke_locks["tts"].release()
    code = "speech.inference_cancelled" if cancel else "speech.inference_timed_out"
    assert raised.value.code == code
    assert raised.value.retryable is not cancel
    assert time.monotonic() - started < 1
    assert gateway.requests == []
    assert finished == [{"succeeded": False, "error_code": code}]
    diagnostic = raised.value.invocation_diagnostic
    assert diagnostic.stage == "speech_service_queue" and diagnostic.queue_ms == diagnostic.elapsed_ms
    assert diagnostic.request_id is None and diagnostic.trace_id is None


def test_speech_service_submit_consumes_existing_deadline(tmp_path, monkeypatch) -> None:
    now = [10.0]
    abandoned = []
    handle = SimpleNamespace(
        wait=lambda **kwargs: pytest.fail("expired submission must not wait"),
        abandon=lambda **kwargs: abandoned.append(kwargs),
    )

    def submit(request, *, run_id):
        del request, run_id
        now[0] += 6
        return handle

    service = BeichenSpeechService(
        gateway=SimpleNamespace(submit=submit),
        runtime=None,
        data_root=tmp_path,
        timeout_seconds=5,
    )
    monkeypatch.setattr("core.beichen_hub.speech.time.monotonic", lambda: now[0])
    with pytest.raises(SpeechServiceError) as raised:
        service.synthesize("hello", channel_id="speech", model_id="tts")
    assert raised.value.code == "speech.inference_timed_out"
    assert abandoned[0]["code"] == "speech.inference_timed_out"
    assert not service._invoke_locks["tts"].locked()


@pytest.mark.parametrize("cancel", [False, True])
def test_speech_abandon_retires_real_core_without_waiting_for_native_inference(
    tmp_path, config_dir, monkeypatch, cancel
) -> None:
    from core.beichen_hub import HubRuntimeConfig, LLMCoreGateway
    from core.llm_core.local_deploy.speech import LocalSpeechAdapter
    from core.llm_core.remote_call.base import ProviderResult
    from core.llm_core.runtime import LLMCoreRuntime

    core = LLMCoreRuntime(config_dir)
    core.runtime_config.retry.max_retries = 0
    original = core.manager._adapters["local_a"]
    adapter = LocalSpeechAdapter(original.channel, core.runtime_config, core.artifacts)
    core.manager._adapters["local_a"] = adapter
    entered = threading.Event()
    release = threading.Event()
    returned = threading.Event()
    finished = threading.Event()
    errors = []
    execute = adapter.execute

    def gated_transcribe(request):
        del request
        adapter._recognizer = object()
        entered.set()
        assert release.wait(4)
        return ProviderResult(data={"text": "late"})

    def tracked_execute(*args, **kwargs):
        try:
            return execute(*args, **kwargs)
        finally:
            if release.is_set():
                returned.set()

    monkeypatch.setattr(adapter, "_transcribe", gated_transcribe)
    monkeypatch.setattr(adapter, "execute", tracked_execute)
    gateway = LLMCoreGateway(
        hub_config=HubRuntimeConfig(llm_event_poll_seconds=0.005),
        core_runtime=core,
    )
    service = BeichenSpeechService(gateway=gateway, runtime=core, data_root=tmp_path)
    service._timeout_seconds = 0.15
    source = tmp_path / "gated.wav"
    source.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")

    def transcribe():
        try:
            service.transcribe_file(
                source,
                channel_id="local_a",
                model_id="sensevoice_zh_int8",
                cancellation_check=entered.is_set if cancel else None,
            )
        except SpeechServiceError as exc:
            errors.append(exc)
        finally:
            finished.set()

    gateway.start()
    worker = threading.Thread(target=transcribe, daemon=True)
    worker.start()
    try:
        assert entered.wait(1)
        assert finished.wait(1), "speech abandonment blocked on native inference"
        assert errors[0].code == (
            "speech.inference_cancelled" if cancel else "speech.inference_timed_out"
        )
        assert not returned.is_set()
        assert adapter._reset_requested.is_set()
        assert not list((tmp_path / "uploads" / "speech").glob("*.wav"))
        service._timeout_seconds = 1
        with pytest.raises(SpeechServiceError) as busy:
            service.transcribe_file(
                source, channel_id="local_a", model_id="sensevoice_zh_int8"
            )
        assert busy.value.code == "LOCAL-SPEECH-006"
        assert busy.value.retryable is True
        release.set()
        assert returned.wait(1)
        assert adapter._recognizer is None
        monkeypatch.setattr(
            adapter, "_transcribe", lambda request: ProviderResult(data={"text": "recovered"})
        )
        assert service.transcribe_file(
            source, channel_id="local_a", model_id="sensevoice_zh_int8"
        ) == "recovered"
    finally:
        release.set()
        worker.join(2)
        gateway.stop()


def test_speech_service_does_not_infer_an_unconfigured_route(tmp_path) -> None:
    source = tmp_path / "source.wav"
    source.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    gateway = _Gateway([])
    service = BeichenSpeechService(
        gateway=gateway,
        runtime=SimpleNamespace(
            health_snapshot=lambda: {
                "channels": {
                    "local_placeholder": {
                        "status": "ready",
                        "models": {
                            "sensevoice_zh_int8": {"available": True},
                        },
                    }
                }
            }
        ),
        data_root=tmp_path,
    )

    health = service.health()
    with pytest.raises(SpeechServiceError) as stt_error:
        service.transcribe_file(source)
    with pytest.raises(SpeechServiceError) as tts_error:
        service.synthesize("hello")

    assert health["status"] == "unconfigured"
    assert health["channel_id"] is None
    assert health["stt_model_id"] is None
    assert health["tts_channel_id"] is None
    assert health["tts_model_id"] is None
    assert health["stt_status"] == "unconfigured"
    assert health["tts_status"] == "unconfigured"
    assert health["details"] == {}
    assert stt_error.value.code == "speech.stt_unconfigured"
    assert tts_error.value.code == "speech.tts_unconfigured"
    assert gateway.requests == []


def test_speech_service_respects_an_explicitly_disabled_role(tmp_path) -> None:
    class DisabledRoles:
        @staticmethod
        def binding(role):
            return {
                "enabled": False,
                "channel_id": "configured-speech",
                "model_id": f"{role}-model",
            }

    gateway = _Gateway([])
    service = BeichenSpeechService(
        gateway=gateway,
        runtime=SimpleNamespace(
            health_snapshot=lambda: {
                "channels": {"configured-speech": {"status": "ready"}}
            }
        ),
        data_root=tmp_path,
        role_settings=DisabledRoles(),
    )

    health = service.health()
    with pytest.raises(SpeechServiceError) as raised:
        service.synthesize(
            "hello",
            channel_id="explicit-channel",
            model_id="explicit-model",
        )

    assert health["status"] == "disabled"
    assert health["stt_status"] == "disabled"
    assert health["tts_status"] == "disabled"
    assert raised.value.code == "speech.tts_disabled"
    assert gateway.requests == []


@pytest.mark.parametrize(("role", "change"), [
    ("stt", "clear"), ("tts", "clear"), ("tts", "replace"), ("stt", "explicit_without_role"),
])
def test_native_speech_checks_admitted_role_at_physical_dispatch(tmp_path, monkeypatch, role, change):
    from core.llm_core.contracts import Operation
    from .test_furnace_private import _row, _setup, _WAV

    operation = Operation.SPEECH_TO_TEXT if role == "stt" else Operation.TEXT_TO_SPEECH
    binding = {"channel_id": "original", "model_id": "m", "enabled": True}
    live = {role: None if change == "explicit_without_role" else binding}
    worker_started = threading.Event()

    def observe(event):
        if event["stage"] == "task.worker_started":
            live[role] = {**binding, "channel_id": "replacement"} if change == "replace" else None
            worker_started.set()

    channels = [_row(name, operations={operation}).model_copy(update={"channel_role": role})
                for name in ("original", "replacement")]
    owner, core, gateway, _, calls, release = _setup(tmp_path, monkeypatch, channels, process_observer=observe)
    try:
        service = BeichenSpeechService(gateway=gateway, runtime=core, data_root=core.artifacts.artifact_dir,
                                       role_settings=SimpleNamespace(binding=live.get))
        source = tmp_path / "recording.wav"
        source.write_bytes(_WAV)
        invoke, content = ((service.transcribe_file, source) if role == "stt" else (service.synthesize, "read"))
        if change == "clear":
            with pytest.raises(SpeechServiceError) as raised:
                invoke(content)
            assert raised.value.code == "furnace.authority_revoked"
        else:
            kwargs = {"channel_id": "original", "model_id": "m"} if change == "explicit_without_role" else {}
            assert invoke(content, **kwargs)
            assert calls.get_nowait()[:2] == ("original", operation)
        assert worker_started.is_set() and calls.empty()
    finally:
        release.set()
        owner.close()
        gateway.stop()


def test_speech_capability_returns_audio_as_response_attachment(tmp_path) -> None:
    output = tmp_path / "tool-tts.wav"
    output.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    media = MediaAsset(
        media_type="audio",
        filename=output.name,
        sources=[
            MediaSource(
                kind=MediaSourceType.LOCAL_PATH,
                value=str(output),
                mime_type="audio/wav",
                temporary=True,
            )
        ],
    )

    class Service:
        def synthesize(self, text, **kwargs):
            assert text == "请听"
            assert kwargs["voice"] == "speaker-5"
            assert kwargs["timeout_seconds"] == 60.0
            assert kwargs["cancellation_check"]() is False
            return media

    registration = SpeechCapabilityProvider(Service()).load()[0]
    result = registration.handler.execute(
        {"text": "请听", "voice": "speaker-5"},
        SimpleNamespace(is_cancelled=lambda: False),
    )

    assert registration.definition.llm_name == "beichen_speech_synthesize"
    assert registration.definition.timeout_seconds == 60.0
    assert result["_response_attachments"][0]["media_type"] == "audio"
    assert result["_response_attachments"][0]["locators"][0]["value"] == str(output)
    attachment = AttachmentReference.model_validate(result["_response_attachments"][0])
    assert attachment.attachment_id.startswith("att_")


def test_speech_service_defers_voice_to_channel_and_ignores_role_binding(
    tmp_path,
) -> None:
    output = tmp_path / "channel-voice.wav"
    output.write_bytes(b"RIFF\x24\x00\x00\x00WAVE")
    media = MediaAsset(
        media_type="audio",
        filename=output.name,
        sources=[
            MediaSource(
                kind=MediaSourceType.LOCAL_PATH,
                value=str(output),
                mime_type="audio/wav",
            )
        ],
    )
    gateway = _Gateway(
        [
            SimpleNamespace(
                outcome="completed",
                terminal_event=SimpleNamespace(data={}, artifacts=[media], error=None),
            )
        ]
    )

    class Roles:
        @staticmethod
        def binding(role):
            assert role == "tts"
            return {
                "enabled": True,
                "channel_id": "local_placeholder",
                "model_id": "vits_aishell3_zh_int8",
                "voice": "speaker-21",
            }

    service = BeichenSpeechService(
        gateway=gateway,
        runtime=SimpleNamespace(health_snapshot=lambda: {"channels": {}}),
        data_root=tmp_path,
        role_settings=Roles(),
    )

    assert service.synthesize("你好") == media
    # 音色由渠道自己控制；角色绑定里的 voice 不再参与解析。
    assert gateway.requests[0].parameters.voice is None
