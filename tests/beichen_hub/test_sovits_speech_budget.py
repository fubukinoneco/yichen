from __future__ import annotations

import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub.speech import BeichenSpeechService, SpeechServiceError
from core.llm_core import LLMInput, LLMParameters, LLMRequest, LLMRoute, MediaAsset, MediaSource, MediaSourceType, Operation
from core.llm_core.remote_call.base import ProviderError
from tests import test_sovits_channel as native


def _service(tmp_path, monkeypatch, *, adapter="gpt_sovits_minimal", mode="cpu_fp32",
             policy=90, explicit=None, duration=50, submit_seconds=0):
    clock = SimpleNamespace(now=10.0)
    monkeypatch.setattr("core.beichen_hub.speech.time.monotonic", lambda: clock.now)
    channel = SimpleNamespace(channel_id="speech", adapter=adapter, enabled=True,
        options={"mode": mode}, models=[SimpleNamespace(model_id="tts", default_parameters={},
                                                       operations={Operation.TEXT_TO_SPEECH})])
    runtime = SimpleNamespace(channels_config=SimpleNamespace(channels=[channel]))
    media = MediaAsset(media_type="audio", filename="synthetic.wav", sources=[
        MediaSource(kind=MediaSourceType.LOCAL_PATH, value=str(tmp_path / "synthetic.wav"), mime_type="audio/wav")])
    result = SimpleNamespace(outcome="completed", terminal_event=SimpleNamespace(
        artifacts=[media], data={}, error=None))
    class Handle:
        def __init__(self):
            self.remaining = duration
            self.waits = []
            self.abandoned = []
        def wait(self, timeout):
            self.waits.append(timeout)
            consumed = min(timeout, self.remaining)
            clock.now += consumed
            self.remaining -= consumed
            if self.remaining > 0:
                raise TimeoutError()
            return result
        def abandon(self, **kwargs):
            self.abandoned.append(kwargs)
    handle = Handle()
    class Gateway:
        requests = []
        def submit(self, request, *, run_id, execution=None):
            self.requests.append(request)
            self.execution = execution
            clock.now += submit_seconds
            return handle
    gateway = Gateway()
    service = BeichenSpeechService(gateway=gateway, runtime=runtime, data_root=tmp_path,
        timeout_seconds=explicit, sovits_cpu_timeout_seconds=policy)
    return service, gateway, handle, clock, media


def _synthesize(service, **kwargs):
    return service.synthesize("Synthetic", channel_id="speech", model_id="tts", **kwargs)


def test_only_explicit_native_cpu_policy_allows_fifty_second_request(tmp_path, monkeypatch):
    service, gateway, handle, clock, media = _service(tmp_path, monkeypatch)
    assert _synthesize(service) == media
    assert handle.waits == [90]
    assert len(gateway.requests) == 1 and handle.abandoned == []
    assert clock.now == 60


@pytest.mark.parametrize("settings", [
    {"policy": None}, {"adapter": "local_speech"},
    {"mode": "gpu_fp32"}, {"mode": "gpu_fp16"},
])
def test_default_other_tts_and_gpu_keep_forty_five_seconds(tmp_path, monkeypatch, settings):
    service, gateway, handle, clock, _ = _service(tmp_path, monkeypatch, **settings)
    with pytest.raises(SpeechServiceError) as failure:
        _synthesize(service)
    assert failure.value.code == "speech.inference_timed_out"
    assert handle.waits == [45]
    assert len(gateway.requests) == 1
    assert handle.abandoned[0]["code"] == "speech.inference_timed_out"
    assert clock.now == 55
    diagnostic = failure.value.invocation_diagnostic
    assert (diagnostic.stage, diagnostic.elapsed_ms, diagnostic.queue_ms) == ("speech_result_wait", 45000, 0)
    assert diagnostic.request_id == gateway.requests[0].request_id
    assert diagnostic.trace_id.startswith("run_")


@pytest.mark.parametrize("explicit", [5, 30, 45, 80])
def test_explicit_shorter_service_limit_is_not_raised(tmp_path, monkeypatch, explicit):
    service, _, _, _, _ = _service(tmp_path, monkeypatch, explicit=explicit)
    request = LLMRequest(route=LLMRoute(channel_id="speech", model_id="tts"),
        operation=Operation.TEXT_TO_SPEECH, input=LLMInput(text="Synthetic"), parameters=LLMParameters())
    assert service._invocation_timeout_seconds(request, "tts") == explicit
    assert service._invocation_timeout_seconds(request, "stt") == explicit


def test_stt_never_receives_native_cpu_extension(tmp_path, monkeypatch):
    service, _, _, _, media = _service(tmp_path, monkeypatch)
    request = LLMRequest(route=LLMRoute(channel_id="speech", model_id="tts"),
        operation=Operation.SPEECH_TO_TEXT, input=LLMInput(media=media), parameters=LLMParameters())
    assert service._invocation_timeout_seconds(request, "stt") == 45


def test_unresolved_route_or_invalid_native_config_cannot_gain_budget(tmp_path, monkeypatch):
    service, _, _, _, _ = _service(tmp_path, monkeypatch)
    request = LLMRequest(route=LLMRoute(channel_id="speech", model_id="missing"),
        operation=Operation.TEXT_TO_SPEECH, input=LLMInput(text="Synthetic"), parameters=LLMParameters())
    assert service._invocation_timeout_seconds(request, "tts") == 45
    request = request.model_copy(update={"route": request.route.model_copy(update={"model_id": "tts"})})
    service._runtime.channels_config.channels[0].options["mode"] = "unknown"
    assert service._invocation_timeout_seconds(request, "tts") == 45


def test_delivery_budget_lookup_failure_does_not_block_text_fallback(tmp_path, monkeypatch):
    service, _, _, _, _ = _service(tmp_path, monkeypatch)

    def unreadable_binding(_role):
        raise OSError("unreadable speech settings")

    service._role_settings = SimpleNamespace(binding=unreadable_binding)
    assert service.synthesis_delivery_timeout_seconds(90, None) == 90


@pytest.mark.parametrize("channel_mode,request_mode,expected", [
    ("cpu_fp32", "gpu_fp16", 45), ("gpu_fp16", "cpu_fp32", 90),
])
def test_budget_uses_effective_native_mode_not_just_saved_channel_mode(
    tmp_path, monkeypatch, channel_mode, request_mode, expected
):
    service, _, _, _, _ = _service(tmp_path, monkeypatch, mode=channel_mode)
    request = LLMRequest(route=LLMRoute(channel_id="speech", model_id="tts"),
        operation=Operation.TEXT_TO_SPEECH, input=LLMInput(text="Synthetic"),
        parameters=LLMParameters(provider_options={"mode": request_mode}))
    assert service._invocation_timeout_seconds(request, "tts") == expected


def test_tool_caller_cap_is_minimum_not_an_extension(tmp_path, monkeypatch):
    service, gateway, handle, clock, _ = _service(tmp_path, monkeypatch, duration=65)
    with pytest.raises(SpeechServiceError) as failure:
        _synthesize(service, timeout_seconds=60)
    assert failure.value.code == "speech.inference_timed_out"
    assert handle.waits == [60] and clock.now == 70
    assert len(gateway.requests) == 1
    assert handle.abandoned[0]["code"] == "speech.inference_timed_out"


def test_large_caller_cap_cannot_raise_route_budget(tmp_path, monkeypatch):
    service, _, handle, _, media = _service(tmp_path, monkeypatch)
    assert _synthesize(service, timeout_seconds=200) == media
    assert handle.waits == [90]


@pytest.mark.parametrize("timeout", [0, -1, True, "60", float("nan"), float("inf")],
                         ids=["zero", "negative", "boolean", "string", "nan", "infinity"])
def test_invalid_caller_budget_is_rejected_before_dispatch(tmp_path, monkeypatch, timeout):
    service, gateway, handle, _, _ = _service(tmp_path, monkeypatch)
    with pytest.raises(SpeechServiceError) as failure:
        _synthesize(service, timeout_seconds=timeout)
    assert failure.value.code == "speech.synthesis_input_invalid"
    assert gateway.requests == [] and handle.waits == []


def test_queue_and_submit_consume_the_same_native_cpu_deadline(tmp_path, monkeypatch):
    service, gateway, handle, clock, media = _service(tmp_path, monkeypatch, submit_seconds=9)
    class QueuedLock:
        queue_seconds = 12
        releases = 0
        def acquire(self, *, timeout):
            consumed = min(timeout, self.queue_seconds)
            self.queue_seconds -= consumed
            clock.now += consumed
            return self.queue_seconds <= 1e-9
        def release(self):
            self.releases += 1
    lock = QueuedLock()
    service._invoke_locks["tts"] = lock
    assert _synthesize(service) == media
    assert handle.waits[0] == pytest.approx(69)
    assert len(gateway.requests) == 1 and lock.releases == 1
    assert handle.abandoned == []


def test_expired_submission_abandons_once_without_wait_or_retry(tmp_path, monkeypatch):
    service, gateway, handle, _, _ = _service(tmp_path, monkeypatch, submit_seconds=91)
    with pytest.raises(SpeechServiceError) as failure:
        _synthesize(service)
    assert failure.value.code == "speech.inference_timed_out"
    diagnostic = failure.value.invocation_diagnostic
    assert (diagnostic.stage, diagnostic.elapsed_ms, diagnostic.queue_ms) == ("speech_gateway_submit", 91000, 0)
    assert diagnostic.request_id == gateway.requests[0].request_id
    assert len(gateway.requests) == 1 and handle.waits == []
    assert len(handle.abandoned) == 1
    assert not service._invoke_locks["tts"].locked()


def test_context_cancellation_still_abandons_native_cpu_request(tmp_path, monkeypatch):
    service, gateway, handle, _, _ = _service(tmp_path, monkeypatch)
    with pytest.raises(SpeechServiceError) as failure:
        _synthesize(service, timeout_seconds=60, cancellation_check=lambda: bool(gateway.requests))
    assert failure.value.code == "speech.inference_cancelled"
    assert len(gateway.requests) == 1 and handle.waits == []
    assert handle.abandoned[0]["code"] == "speech.inference_cancelled"
    assert not service._invoke_locks["tts"].locked()


@pytest.mark.parametrize("mode,warm_budget", [("cpu_fp32", 90), ("gpu_fp16", 45)])
def test_real_adapter_grants_one_bounded_cold_window_then_returns_to_warm_limit(
    tmp_path, monkeypatch, mode, warm_budget,
):
    service, gateway, handle, clock, _ = _service(tmp_path, monkeypatch, duration=120)
    instance, workers = native.adapter(tmp_path, monkeypatch, mode=mode)
    request = native.request()
    key = (request.route.channel_id, request.route.model_id, request.operation)
    routes = SimpleNamespace(_routes={key: SimpleNamespace(channel=instance.channel, adapter=instance)})
    models = SimpleNamespace(tts={"enabled": True, "channel_id": key[0], "model_id": key[1]}, routes=routes)
    try:
        assert service.synthesis_delivery_timeout_seconds(90, models) == 190
        assert workers == []  # Checking the selected route does not start or warm it.
        service._invoke(request, role="tts", role_bound=True, cancellation_check=None, admitted_routes=routes)
        assert handle.waits == [175] and clock.now == 130
        assert gateway.execution.deadline == 185 and len(gateway.requests) == 1 and handle.abandoned == []

        instance.execute(request)
        assert service._invocation_timeout_seconds(request, "tts", routes) == warm_budget
        other_voice = native.request(voice="other-voice")
        assert service._invocation_timeout_seconds(other_voice, "tts", routes) == 175
        instance._idle_close(instance._idle_generation)
        assert workers[0].closed
        assert service._invocation_timeout_seconds(request, "tts", routes) == 175

        handle.remaining = 176
        with pytest.raises(SpeechServiceError, match="speech.inference_timed_out"):
            service._invoke(request, role="tts", role_bound=True, cancellation_check=None, admitted_routes=routes)
        assert len(gateway.requests) == 2 and len(handle.abandoned) == 1

        service._timeout_is_explicit = True
        assert service._invocation_timeout_seconds(request, "tts", routes) == 45
        assert service.synthesis_delivery_timeout_seconds(90, models) == 90
    finally:
        instance.close()


def test_native_adapter_retirement_unblocks_and_rejects_late_inference(tmp_path, monkeypatch):
    instance, _ = native.adapter(tmp_path, monkeypatch)
    entered, release = threading.Event(), threading.Event()
    failures = []
    class Worker:
        closed = False
        def infer(self, payload):
            entered.set()
            assert release.wait(3)
            return {"ok": False, "error": "worker_exited"}
        def close(self):
            self.closed = True
            release.set()
    worker = Worker()
    monkeypatch.setattr(instance, "_create_worker", lambda: worker)
    def execute():
        try:
            instance.execute(native.request())
        except ProviderError as error:
            failures.append(error.error.code)
    thread = threading.Thread(target=execute, daemon=True)
    thread.start()
    try:
        assert entered.wait(1)
        instance.reconnect()
        thread.join(2)
        assert not thread.is_alive() and worker.closed
        assert failures == ["SOVITS-CANCELLED"]
        assert not instance._busy.locked()
        assert not list(instance.artifacts.artifact_dir.glob("*.wav"))
    finally:
        release.set()
        thread.join(2)
        instance.close()
