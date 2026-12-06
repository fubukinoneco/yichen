from __future__ import annotations

import asyncio
from dataclasses import replace
import json
import threading
import time
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import (
    HubResponseKind, ResponseDeliveryStatus, ResponseTextItem, RunDirective, RunDirectiveKind,
)
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    SidecarApplicationRuntime, _record_host_gateway_failure,
)
from core.beichen_hub.sidecar_protocol import (
    SIDECAR_PROTOCOL_VERSION, SidecarHostGateway, SidecarHostGatewayError,
)
from core.beichen_hub.speech import SpeechServiceError
from core.llm_core.local_deploy.sovits_contract import (
    SovitsPackageError, read_package, resolve_package,
)
from core.llm_core.remote_call.base import ProviderError
from tests.test_sovits_channel import adapter, make_package, request as tts_request
from tests.test_sovits_mode_availability import runtime_manifest
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder, _TrustedActivityHostGateway, _start_with_trusted_activity_host,
    attachment_payload, conversation_request, resource_fixture,
)
from tests.beichen_hub.test_speech_delivery_outbox import make_server, ReceiptSocket
from tests.beichen_hub.test_onebot_server import _delivery


@pytest.mark.parametrize(("failure", "code", "status"), [
    ("missing", "SOVITS-MODEL-MISSING", "model_missing"),
    ("duplicate", "SOVITS-VOICE-DUPLICATE", "duplicate_id"),
    ("mode", "SOVITS-CONFIG", "mode_missing"),
    ("incomplete", "SOVITS-PACKAGE-INCOMPLETE", "needs_preparation"),
    ("reference", "SOVITS-REFERENCE-MISSING", "reference_missing"),
])
def test_sovits_preflight_has_typed_failure_no_worker_and_releases_busy(
    tmp_path, monkeypatch, failure, code, status,
):
    instance, workers = adapter(tmp_path, monkeypatch)
    directory = instance.paths.model_root / "official"
    manifest_path = directory / "voice.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    if failure == "missing":
        instance.channel.options["voice"] = "missing-voice"
    elif failure == "duplicate":
        make_package(instance.paths.model_root, name="duplicate")
    elif failure == "mode":
        instance.channel.options["mode"] = "gpu_fp32"
        runtime_manifest(instance, {"binary_modes": ["cpu_fp32"], "gpu_binary_available": False})
    elif failure == "incomplete":
        # An unreadable package is located by its directory, not its manifest.
        manifest["voice_id"] = instance.channel.options["voice"] = directory.name
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
        (directory / manifest["weights"]["sovits"]).unlink()
    else:
        del manifest["reference"]
        manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    try:
        for _ in range(2):
            with pytest.raises(ProviderError) as raised:
                instance.execute(tts_request())
            assert raised.value.error.code == code
            assert raised.value.error.retryable is False
            health = instance.health()
            assert health["status"] == status
            assert health["preflight_error"]["code"] == code
            assert health["inference_running"] is False
            assert health["verified_inference"] is False
            assert workers == []
            assert list(instance.artifacts.artifact_dir.glob("*.wav")) == []
            assert str(tmp_path) not in raised.value.error.message
    finally:
        instance.close()


def test_sovits_missing_package_recovers_on_same_adapter_without_restart(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch, voice="later-voice")
    try:
        with pytest.raises(ProviderError) as raised:
            instance.execute(tts_request())
        assert raised.value.error.code == "SOVITS-MODEL-MISSING"
        assert workers == []
        make_package(instance.paths.model_root, name="added", voice="later-voice")
        assert instance.health()["status"] == "not_verified"
        assert instance.health()["preflight_error"] is None
        result = instance.execute(tts_request())
        assert result.data["voice"] == "later-voice"
        assert len(workers) == 1
        assert instance.health()["status"] == "ready"
        assert instance.health()["last_error"] is None
        assert not instance._busy.locked()
    finally:
        instance.close()


def test_sovits_base_reference_override_is_validated_at_effect_boundary(tmp_path):
    directory = make_package(tmp_path)
    manifest_path = directory / "voice.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    del manifest["reference"]
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    assert "reference" not in read_package(directory)
    with pytest.raises(SovitsPackageError) as missing:
        resolve_package(tmp_path, "official-base", "cpu_fp32")
    assert missing.value.code == "SOVITS-REFERENCE-MISSING"
    reference = {"audio": "reference.wav", "text": "Synthetic user reference", "language": "en"}
    package = resolve_package(tmp_path, "official-base", "cpu_fp32", reference)
    assert package["reference_text"] == reference["text"]
    assert package["reference_audio"] == str((directory / "reference.wav").resolve())
    (tmp_path / "outside.wav").write_bytes((directory / "reference.wav").read_bytes())
    with pytest.raises(SovitsPackageError) as escape:
        resolve_package(tmp_path, "official-base", "cpu_fp32", {**reference, "audio": "../outside.wav"})
    assert escape.value.code == "SOVITS-REFERENCE-MISSING"
    manifest["reference"] = {**reference, "audio": "missing.wav"}
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    assert resolve_package(tmp_path, "official-base", "cpu_fp32", reference)["reference_text"] == reference["text"]


@pytest.mark.parametrize(("outcome", "code", "retryable"), [
    ("blank", "speech.transcription_empty", False),
    ("timeout", "speech.inference_timed_out", True),
    ("invalid", "speech.transcription_invalid", False),
])
def test_all_empty_stt_never_records_activity_history_or_submits_context_only(
    tmp_path, monkeypatch, outcome, code, retryable,
):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    gateway = _start_with_trusted_activity_host(runtime)
    voice = roots.data_root / "uploads/voice.wav"
    voice.parent.mkdir(parents=True, exist_ok=True)
    voice.write_bytes(b"RIFF0000WAVE")
    incoming = conversation_request("empty-voice")
    incoming.payload.update(text="", context_text="Background must not become a message.", speech_input=True,
                            attachments=[{**attachment_payload(voice, index=1, media_kind="audio"),
                                          "capture_origin": "desktop_microphone"}])
    submitted = []
    def transcribe(*args, **kwargs):
        if outcome == "timeout":
            raise SpeechServiceError(code, retryable=retryable)
        return " \n " if outcome == "blank" else None
    monkeypatch.setattr(runtime.application.speech, "transcribe_file", transcribe)
    monkeypatch.setattr(runtime.adapter, "submit_message", lambda **kwargs: submitted.append(kwargs))
    try:
        responder = CaptureResponder()
        runtime.handle(incoming, responder, threading.Event())
        assert responder.failure == (code, retryable)
        assert responder.result is None
        assert submitted == []
        assert gateway.calls == []
        assert runtime.yichen_bridge._active_parent is None
        history = runtime.conversation_history.list_messages(
            workspace_id="workspace-01", actor_id="person-01", session_id="session-01",
        )
        assert history["messages"] == []
        assert not any(item.get("phase") == "thinking" for _, item in responder.events)
    finally:
        runtime.stop()


def test_gateway_failure_diagnostic_distinguishes_remote_rejection_and_unbound_without_body():
    gateway = SidecarHostGateway()
    failures = []
    gateway.set_failure_observer(failures.append)
    with pytest.raises(SidecarHostGatewayError) as unbound:
        gateway.request(parent_request_id="speech-root", operation="xingshi.organizer.activity.record",
                        payload={"secret": "never-record-this"})
    assert unbound.value.diagnostic["stage"] == "host.request_unbound"
    class RejectingWriter:
        def write(self, frame):
            gateway.resolve({"type": "host_failure", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                             "gateway_request_id": frame["gateway_request_id"],
                             "code": "sidecar.host_gateway_unavailable"})
    gateway.bind(RejectingWriter())
    with pytest.raises(SidecarHostGatewayError) as rejected:
        gateway.request(parent_request_id="speech-root", operation="xingshi.organizer.activity.record",
                        payload={"secret": "never-record-this"})
    assert rejected.value.diagnostic["stage"] == "host.response_error"
    assert all(item["parent_request_id"] == "speech-root" for item in failures)
    assert "never-record-this" not in json.dumps(failures)
    assert gateway._pending == {}
    events = []
    application = SimpleNamespace(runtime_evidence=SimpleNamespace(system_event_journal=SimpleNamespace(
        record_operational_event=lambda **kwargs: events.append(kwargs),
    )))
    _record_host_gateway_failure(application, {**rejected.value.diagnostic, "payload": {"secret": "never-record-this"},
                                              "trace_id": "0" * 32, "message": "never-record-this"})
    assert events[0]["payload"]["trace_id"] == "0" * 32
    assert "never-record-this" not in json.dumps(events)
    assert set(events[0]["payload"]) == {"operation", "stage", "error_code", "exception_type",
                                          "parent_request_id", "gateway_request_id", "trace_id"}


def test_long_stt_parts_keep_original_root_through_activity_and_submit(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    gateway = _start_with_trusted_activity_host(runtime)
    started, release = threading.Event(), threading.Event()
    transcripts, submitted = [], []
    voice = roots.data_root / "uploads/parts.wav"
    voice.parent.mkdir(parents=True, exist_ok=True)
    voice.write_bytes(b"RIFF0000WAVE")
    incoming = replace(conversation_request("long-speech-root"), operation="conversation.submit")
    incoming.payload.update(text="", speech_input=True, attachments=[
        {**attachment_payload(voice, index=index, media_kind="audio"), "capture_origin": "desktop_microphone"}
        for index in (1, 2)
    ])
    def transcribe(*args, **kwargs):
        started.set()
        assert release.wait(3)
        transcripts.append(len(transcripts) + 1)
        return "part " + str(transcripts[-1])
    def submit(**kwargs):
        submitted.append(kwargs)
        raise RuntimeError("stop after the real activity and admission boundary")
    monkeypatch.setattr(runtime.application.speech, "transcribe_file", transcribe)
    monkeypatch.setattr(runtime.adapter, "submit_message", submit)
    try:
        preparing = CaptureResponder()
        runtime.handle(incoming, preparing, threading.Event())
        assert started.wait(1)
        assert preparing.result == {"status": "preparing", "phase": "speech_transcription"}
        assert runtime.yichen_bridge._active_parent is None
        assert submitted == []
        release.set()
        poll = replace(incoming, request_id="poll-not-the-root", operation="conversation.poll",
                       payload={"request_id": incoming.request_id})
        responder = CaptureResponder()
        deadline = time.monotonic() + 3
        while responder.failure is None:
            assert time.monotonic() < deadline
            runtime.handle(poll, responder, threading.Event())
            time.sleep(.01)
        assert responder.failure == ("beichen.conversation_submit_failed", True)
        assert [row["text"] for row in submitted] == ["part 1\npart 2"]
        assert submitted[0]["input_modality"] == "voice"
        assert submitted[0]["attachments"] == []
        assert gateway.calls
        assert all(parent == incoming.request_id for parent, _, _ in gateway.calls)
        assert runtime.yichen_bridge._active_parent is None
    finally:
        release.set()
        runtime.stop()


@pytest.mark.parametrize("speech_input", [True, False])
@pytest.mark.parametrize("terminal", ["completed", "failed", "cancelled"])
def test_preparing_stt_admission_poll_keeps_native_root_route_until_terminal(
    tmp_path, monkeypatch, speech_input, terminal,
):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    host = _TrustedActivityHostGateway()
    gateway = SidecarHostGateway()
    routes = {"speech-route-root"}
    class RoutedWriter:
        def write(self, frame):
            if frame["parent_request_id"] not in routes:
                response = {"type": "host_failure", "code": "sidecar.host_gateway_unavailable"}
            else:
                result = host.request(parent_request_id=frame["parent_request_id"],
                                      operation=frame["operation"], payload=frame["payload"])
                response = {"type": "host_result", "payload": result}
            gateway.resolve({**response, "protocol_version": SIDECAR_PROTOCOL_VERSION,
                             "gateway_request_id": frame["gateway_request_id"]})
    gateway.bind(RoutedWriter())
    runtime.start(host_gateway=gateway)
    # This fixture checks STT admission and the original host route only.
    runtime.application.framework_channel.settings.update({
        "expected_revision": 0, "group_require_trigger": True, "group_regex_triggers": [],
        "tts_reply_policy": "always_text",
    })
    stt_started, stt_release, processor_release, host_called = [threading.Event() for _ in range(4)]
    processor_run_ids = []
    voice = roots.data_root / "uploads/voice.wav"
    voice.parent.mkdir(parents=True, exist_ok=True)
    voice.write_bytes(b"RIFF0000WAVE")
    incoming = replace(conversation_request("speech-route-root"), operation="conversation.submit")
    incoming.payload.update(text="" if speech_input else "current typed text", speech_input=speech_input,
                            attachments=[{**attachment_payload(voice, index=1, media_kind="audio"),
                                          "capture_origin": "desktop_microphone"}] if speech_input else [])
    def transcribe(*args, **kwargs):
        stt_started.set()
        assert stt_release.wait(3)
        return "current synthetic transcript"
    def process(context):
        assert processor_release.wait(3)
        run_id = str(context.run_state.run_id)
        processor_run_ids.append(run_id)
        result = runtime.yichen_bridge.request(run_id, "yichen.capability_registry.prompt", {})
        assert result == {"content": ""}
        host_called.set()
        if terminal == "failed":
            raise RuntimeError("synthetic processor failure")
        context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="Synthetic answer")])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    monkeypatch.setattr(runtime.application.speech, "transcribe_file", transcribe)
    monkeypatch.setattr(runtime.application.agent_runner, "process", process)
    try:
        preparing = CaptureResponder()
        runtime.handle(incoming, preparing, threading.Event())
        if speech_input:
            assert stt_started.wait(1)
            assert preparing.result["status"] == "preparing"
            stt_release.set()
        else:
            assert preparing.result["accepted"] is True
            assert "status" not in preparing.result  # Existing initial submission receipt.
        poll = replace(incoming, request_id="unrelated-poll-id", operation="conversation.poll",
                       payload={"request_id": incoming.request_id})
        deadline = time.monotonic() + 3
        while True:
            assert time.monotonic() < deadline
            admission = CaptureResponder()
            runtime.handle(poll, admission, threading.Event())
            assert admission.failure is None
            if admission.result.get("run_id"):
                break
            time.sleep(.01)
        if speech_input:
            assert admission.result["accepted"] is True
        assert admission.result["status"] == "pending"
        # This is the native beichen.rs terminal decision, not a route fallback.
        if admission.result.get("status") not in {"preparing", "pending"}:
            routes.discard(incoming.request_id)
        if terminal == "cancelled":
            poll = replace(poll, payload={**poll.payload, "cancelled": True})
        else:
            processor_release.set()
        while True:
            assert time.monotonic() < deadline
            result = CaptureResponder()
            runtime.handle(poll, result, threading.Event())
            if result.failure is not None:
                routes.discard(incoming.request_id)
                break
            if result.result.get("status") not in {"preparing", "pending"}:
                routes.discard(incoming.request_id)
                break
            time.sleep(.01)
        if terminal == "completed":
            assert result.failure is None
            assert result.result["status"] == "completed"
        else:
            assert result.failure == ("beichen.conversation_failed" if terminal == "failed"
                                      else "sidecar.request_cancelled", False)
            assert result.result is None
        if terminal != "cancelled":
            assert host_called.is_set()
            assert processor_run_ids == [admission.result["run_id"]]
            assert [(parent, operation) for parent, operation, _ in host.calls
                    if operation == "yichen.capability_registry.prompt"] == [
                (incoming.request_id, "yichen.capability_registry.prompt")
            ]
        else:
            assert not host_called.is_set()
            assert processor_run_ids == []
            assert not any(operation == "yichen.capability_registry.prompt"
                           for _, operation, _ in host.calls)
        assert all(parent == incoming.request_id for parent, _, _ in host.calls)
        assert routes == set()
        assert incoming.request_id not in runtime._conversations
        assert runtime.yichen_bridge._active_parent is None
        assert not runtime.yichen_bridge._run_parents
    finally:
        stt_release.set()
        processor_release.set()
        runtime.stop()


def test_native_missing_sovits_keeps_text_and_releases_next_turn(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    runtime.application.framework_channel.settings.update({
        "expected_revision": 0, "group_require_trigger": True, "group_regex_triggers": [],
        "tts_reply_policy": "always_voice",
    })
    instance, workers = adapter(roots.data_root, monkeypatch, voice="later-voice")
    def process(context):
        context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="Synthetic normal text")])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    def synthesize(*args, **kwargs):
        try:
            return instance.execute(tts_request()).artifacts[0]
        except ProviderError as error:
            raise SpeechServiceError(error.error.code, retryable=error.error.retryable) from error
    monkeypatch.setattr(runtime.application.agent_runner, "process", process)
    monkeypatch.setattr(runtime.application.speech, "synthesize", synthesize)
    try:
        incoming = conversation_request("native-missing-voice")
        incoming.payload["speech_output"] = True
        first = CaptureResponder()
        runtime.handle(incoming, first, threading.Event())
        assert first.failure is None
        assert first.result["status"] == "completed"
        assert workers == []
        assert any(item.get("text") == "Synthetic normal text" for _, item in first.events)
        warnings = [item for _, item in first.events if item.get("item_id") == "speech-synthesis"]
        assert warnings[-1]["status"] == "warning"
        assert "未安装所选SoVITS音色模型" in warnings[-1]["text"]
        assert "文字回复不受影响" in warnings[-1]["text"]
        delivered = [item for item in runtime.application.runtime.inspect_run_responses(first.result["run_id"])
                     if item.status == ResponseDeliveryStatus.DELIVERED]
        assert delivered[-1].prepared_delivery["speech_error"] == "SOVITS-MODEL-MISSING"
        assert not instance._busy.locked()
        make_package(instance.paths.model_root, name="added", voice="later-voice")
        second = CaptureResponder()
        runtime.handle(replace(incoming, request_id="native-restored-voice"), second, threading.Event())
        assert second.failure is None
        assert second.result["status"] == "completed"
        assert len(workers) == 1
        assert any(item.get("kind") == "attachment" for _, item in second.events)
        assert not instance._busy.locked()
    finally:
        instance.close()
        runtime.stop()


def test_qq_missing_sovits_model_settles_text_once_and_next_voice_request_recovers(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch, voice="later-voice")
    async def case():
        repository = InMemoryResponseOutboxRepository()
        first = _delivery().response
        repository.enqueue(first, emission_key=first.response_id)
        feedback = []
        def synthesize(*args):
            try:
                return instance.execute(tts_request()).artifacts[0].sources[0].value
            except ProviderError as error:
                raise SpeechServiceError(error.error.code, retryable=error.error.retryable) from error
        server = make_server(tmp_path, repository, synthesize,
                             speech_failure_feedback=lambda response, error: feedback.append(error))
        server._loop = asyncio.get_running_loop()
        delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=server._lease_seconds)[0]
        socket = ReceiptSocket(server)
        await server._deliver_response(socket, delivery)
        assert workers == []
        assert len(socket.payloads) == 1
        assert repository.inspect(first.response_id).status == ResponseDeliveryStatus.DELIVERED
        assert "SOVITS-MODEL-MISSING" in repository.inspect(first.response_id).prepared_delivery["speech_error"]
        assert len(feedback) == 1
        assert repository.claim(consumer_id="retry", lease_seconds=1) == ()
        make_package(instance.paths.model_root, name="added", voice="later-voice")
        second = _delivery().response
        repository.enqueue(second, emission_key=second.response_id)
        delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=server._lease_seconds)[0]
        await server._deliver_response(socket, delivery)
        assert len(workers) == 1
        assert len(socket.payloads) == 3
        assert repository.inspect(second.response_id).status == ResponseDeliveryStatus.DELIVERED
        assert repository.inspect(second.response_id).prepared_delivery["speech_error"] is None
        assert len(feedback) == 1
        assert not instance._busy.locked()
    try:
        asyncio.run(case())
    finally:
        instance.close()
