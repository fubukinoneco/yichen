from dataclasses import replace
import asyncio
import json
import queue
from types import SimpleNamespace
import threading
import time
import pytest
from core.beichen_hub.contracts import HubResponseKind, ResponseTextItem, RunDirective, RunDirectiveKind, EventType, HubRunStatus, ResponseDeliveryStatus
from core.beichen_hub.speech import SpeechServiceError
from core.beichen_hub.speech_delivery import is_speech_delivery_feedback, submit_speech_failure
from core.llm_core.contracts import ChannelConfig, ChatOutput, MediaAsset, MediaSource, MediaSourceType, Operation, TextOutputItem
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderAdapter, ProviderResult

from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION, CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION, CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    SidecarApplicationRuntime,
)
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder, _TrustedActivityHostGateway, _start_with_trusted_activity_host, attachment_payload,
    conversation_request, resource_fixture,
)


def test_preparing_speech_does_not_hold_bridge_or_precede_later_text(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    started, release = threading.Event(), threading.Event()
    admitted = []

    def transcribe(*args, **kwargs):
        started.set()
        assert release.wait(3)
        return "spoken B"

    def submit(**kwargs):
        admitted.append(kwargs)
        raise RuntimeError("stop at admission")

    monkeypatch.setattr(runtime.application.speech, "transcribe_file", transcribe)
    monkeypatch.setattr(runtime.adapter, "submit_message", submit)
    voice = roots.data_root / "uploads" / "voice.wav"
    voice.parent.mkdir(parents=True, exist_ok=True)
    voice.write_bytes(b"RIFF0000WAVE")
    request = replace(conversation_request("speech-B"), operation="conversation.submit")
    request.payload.update(text="", speech_input=True, attachments=[{
        **attachment_payload(voice, index=1, media_kind="audio"), "capture_origin": "desktop_microphone",
    }])
    try:
        preparing = CaptureResponder()
        runtime.handle(request, preparing, threading.Event())
        assert started.wait(1)
        assert preparing.result == {"status": "preparing", "phase": "speech_transcription"}
        assert admitted == []
        assert runtime.yichen_bridge._active_parent is None
        later = replace(conversation_request("text-C"), operation="conversation.submit")
        later.payload["text"] = "text C"
        runtime.handle(later, CaptureResponder(), threading.Event())
        assert [row["text"] for row in admitted] == ["text C"]
        release.set()
        poll = replace(request, request_id="poll-B", operation="conversation.poll", payload={"request_id": "speech-B"})
        deadline = time.monotonic() + 2
        while len(admitted) < 2 and time.monotonic() < deadline:
            runtime.handle(poll, CaptureResponder(), threading.Event())
            time.sleep(.01)
        assert [row["text"] for row in admitted] == ["text C", "spoken B"]
    finally:
        release.set()
        runtime.stop()


def test_preparing_cancel_never_submits_late_transcript(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    started, release = threading.Event(), threading.Event()
    def transcribe(*args, **kwargs):
        started.set()
        assert release.wait(3)
        return "late"
    monkeypatch.setattr(runtime.application.speech, "transcribe_file", transcribe)
    admitted = []
    monkeypatch.setattr(runtime.adapter, "submit_message", lambda **kwargs: admitted.append(kwargs))
    voice = roots.data_root / "uploads" / "voice.wav"
    voice.parent.mkdir(parents=True, exist_ok=True)
    voice.write_bytes(b"RIFF0000WAVE")
    request = replace(conversation_request("speech-cancel"), operation="conversation.submit")
    request.payload.update(text="", speech_input=True, attachments=[{**attachment_payload(voice,index=1,media_kind="audio"), "capture_origin":"desktop_microphone"}])
    try:
        runtime.handle(request, CaptureResponder(), threading.Event())
        assert started.wait(1)
        poll = replace(request, request_id="poll-cancel", operation="conversation.poll", payload={"request_id":request.request_id,"cancelled":True})
        cancelled = CaptureResponder()
        runtime.handle(poll, cancelled, threading.Event())
        assert cancelled.failure == ("speech.inference_cancelled", False)
        release.set()
        assert admitted == []
    finally:
        release.set()
        runtime.stop()


def _model_admission_voice_fixture(runtime, monkeypatch):
    started, release = threading.Event(), threading.Event()
    calls = queue.Queue()
    original_adapter = LLMManager._create_adapter

    class SpeechFixture(ProviderAdapter):
        provider_id = "voice-fixture"

        def execute(self, request, progress=None, resume_state=None):
            selected = self.channel.models[0].default_parameters["voice"]
            calls.put((request.operation, self.channel.base_url, self.channel.api_key, selected))
            if request.operation == Operation.SPEECH_TO_TEXT:
                if not started.is_set():
                    started.set()
                    assert release.wait(5)
                return ProviderResult(data={"text": "synthetic speech"})
            if request.operation == Operation.CHAT:
                return ProviderResult(data=ChatOutput(items=[TextOutputItem(text="synthetic reply")]).to_event_data())
            target = self.artifacts.artifact_dir / f"{request.request_id}.wav"
            target.write_bytes(b"RIFF0000WAVE")
            return ProviderResult(artifacts=[MediaAsset(media_type="audio", filename=target.name, sources=[
                MediaSource(kind=MediaSourceType.LOCAL_PATH, value=str(target), mime_type="audio/wav")])])

        def reconnect(self):
            pass

        def close(self):
            pass

    def make_adapter(manager, channel):
        return (SpeechFixture(channel, manager.runtime_config, manager.artifacts) if channel.channel_id == "voice-fixture"
                else original_adapter(manager, channel))

    monkeypatch.setattr(LLMManager, "_create_adapter", make_adapter)
    app = runtime.application
    core = app.llm_core_runtime
    row = ChannelConfig(channel_id="voice-fixture", provider_id="voice-fixture", adapter="openai", enabled=True,
        base_url="https://old.example/v1", auth_kind="bearer", api_key="old-fixture-key",
        models=[{"model_id": "voice-model", "provider_model": "voice-fixture", "default_parameters": {"voice": "old-voice"},
                 "operations": [Operation.CHAT, Operation.SPEECH_TO_TEXT, Operation.TEXT_TO_SPEECH]}])
    core.config_store.add_channel(row)
    core.refresh_channel_catalog()
    role = {"channel_id": row.channel_id, "model_id": row.models[0].model_id, "enabled": True}
    app.model_role_settings.update({"roles": {"primary_chat": role}})
    app.model_role_settings.update({"roles": {"primary_chat": role, "stt": role, "tts": role}})

    def edit():
        channel = row.model_copy(update={"base_url": "https://new.example/v1", "api_key": "new-fixture-key",
            "models": [row.models[0].model_copy(update={"default_parameters": {"voice": "new-voice"}})]})
        core.config_store.update_channel(row.channel_id, channel)
        core.refresh_channel_catalog()
        release.set()

    return started, release, calls, edit


def _expect_original_then_edited_voice_calls(calls):
    operations = [Operation.SPEECH_TO_TEXT, Operation.SPEECH_TO_TEXT, Operation.CHAT, Operation.TEXT_TO_SPEECH]
    assert [calls.get(timeout=1) for _ in range(8)] == [
        (op, endpoint, credential, voice)
        for endpoint, credential, voice in (("https://old.example/v1", "old-fixture-key", "old-voice"),
                                            ("https://new.example/v1", "new-fixture-key", "new-voice"))
        for op in operations
    ]


def test_native_voice_retains_one_model_admission_across_stt_run_and_tts(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(runtime)
    app = runtime.application

    def request_for(ref):
        attachments = []
        for index in (1, 2):
            voice = roots.data_root / "uploads" / f"{ref}-{index}.wav"
            voice.parent.mkdir(parents=True, exist_ok=True)
            voice.write_bytes(b"RIFF0000WAVE")
            attachments.append({**attachment_payload(voice, index=index, media_kind="audio"),
                                "capture_origin": "desktop_microphone"})
        request = replace(conversation_request(ref), operation="conversation.submit")
        request.payload.update(text="", speech_input=True, attachments=attachments, speech_output=True)
        return request

    def complete(request):
        poll = replace(request, request_id=f"poll-{request.request_id}", operation="conversation.poll",
                       payload={"request_id": request.request_id})
        limit = time.monotonic() + 4
        run_id = None
        while time.monotonic() < limit:
            result = CaptureResponder()
            runtime.handle(poll, result, threading.Event())
            if result.failure is not None:
                state = app.runtime.get_run(run_id) if run_id is not None else None
                pytest.fail(f"{result.failure}; state={state}; events={result.events}; calls={list(calls.queue)}")
            if result.result:
                run_id = result.result.get("run_id", run_id)
            if result.result and result.result.get("status") == "completed":
                return
            time.sleep(0.01)
        raise AssertionError("the original native voice workflow did not complete")

    release = None
    try:
        started, release, calls, edit = _model_admission_voice_fixture(runtime, monkeypatch)
        app.framework_channel.settings.update({"expected_revision": 0, "group_require_trigger": True,
            "group_regex_triggers": [], "tts_reply_policy": "always_voice"})
        original = request_for("voice-original")
        runtime.handle(original, CaptureResponder(), threading.Event())
        assert started.wait(2)
        edit()
        complete(original)
        later = request_for("voice-next")
        runtime.handle(later, CaptureResponder(), threading.Event())
        complete(later)
        _expect_original_then_edited_voice_calls(calls)
    finally:
        if release is not None:
            release.set()
        runtime.stop()


def test_onebot_voice_retains_admission_after_the_original_run_is_terminal(tmp_path, monkeypatch):
    class OneBotHost(_TrustedActivityHostGateway):
        def __init__(self):
            super().__init__()
            self.bound = []

        def request(self, *, parent_request_id, operation, payload, timeout_seconds=30):
            if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
                assert payload["source_adapter"] == "napcat.qq.main"
                return {"authority_token": payload["event_id"], "expires_in_seconds": 60}
            if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
                self.bound.append(payload["run_id"])
                return {"bound": True}
            if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
                return {"released": True}
            if operation == "beichen.activity.publish":
                return {"accepted": True}
            if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
                assert payload["run_id"] in self.bound and payload["authority_token"].startswith("evt_")
                operation, payload = payload["operation"], payload["payload"]
            return super().request(parent_request_id=parent_request_id, operation=operation,
                                   payload=payload, timeout_seconds=timeout_seconds)

    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    runtime = SidecarApplicationRuntime(roots)
    host = OneBotHost()
    runtime.start(host_gateway=host)
    runtime.yichen_bridge.install_connector_ingress("fixture-onebot")
    app = runtime.application
    server = app.onebot_server
    diagnostics = []
    record_error = server._record_error

    def observe_error(name, payload, **kwargs):
        diagnostics.append((name, payload))
        record_error(name, payload, **kwargs)

    monkeypatch.setattr(server, "_record_error", observe_error)
    wav = tmp_path / "record.wav"
    wav.write_bytes(b"RIFF0000WAVEfmt " + bytes(32))

    class OneBotWire:
        def __init__(self):
            self.sent = []

        async def send(self, raw):
            action = json.loads(raw)
            if action["action"] == "get_record":
                result = {"file": str(wav)}
            else:
                self.sent.append(action)
                result = {"message_id": str(5000 + len(self.sent))}
            await server._handle_message(self, json.dumps({
                "status": "ok", "retcode": 0, "data": result, "echo": action["echo"],
            }))

    async def scenario():
        sock = OneBotWire()

        async def submit(message_id, records):
            message = [{"type": "record", "data": {"file": f"voice-{index}.amr"}} for index in range(records)]
            await server._handle_message(sock, json.dumps({
                "post_type": "message", "message_type": "private", "message_id": message_id,
                "user_id": 20002, "self_id": 30003, "message": message or "later text",
            }))

        async def deliver(index, *, live_scope=True):
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                if len(host.bound) > index:
                    run_id = host.bound[index]
                    status = app.runtime.get_run(run_id).status
                    assert status != HubRunStatus.FAILED, app.runtime.get_run(run_id).failure_code
                    if status == HubRunStatus.COMPLETED:
                        break
                await asyncio.sleep(0.02)
            else:
                pytest.fail(f"OneBot Run did not complete; bound={host.bound}; diagnostics={diagnostics}")
            if not live_scope:
                with server._lock:
                    server._response_models.pop(run_id, None)
            response, = app.runtime.claim_responses(
                adapter="napcat.qq.main", instance_id=server._connector.runtime_instance_id,
                consumer_id=server._consumer_id, limit=1, lease_seconds=60,
            )
            assert response.response.run_id == run_id
            await server._deliver_response(sock, response)
            result = app.runtime.inspect_response(response.response.response_id)
            assert result.status is ResponseDeliveryStatus.DELIVERED
            if live_scope:
                assert result.prepared_delivery["attachments"]
                assert sock.sent[-1]["params"]["message"][0]["type"] == "record"
            else:
                assert result.prepared_delivery == {
                    "attachments": [], "speech_error": "speech.model_admission_unavailable",
                }
                assert sock.sent[-1]["params"]["message"][0]["type"] == "text"

        await submit(502, 2)
        assert await asyncio.to_thread(started.wait, 5)
        await asyncio.to_thread(edit)
        await deliver(0)
        await submit(503, 2)
        await deliver(1)
        _expect_original_then_edited_voice_calls(calls)
        await submit(504, 0)
        await deliver(2, live_scope=False)
        assert calls.get_nowait()[0] is Operation.CHAT and calls.empty()

    release = None
    try:
        started, release, calls, edit = _model_admission_voice_fixture(runtime, monkeypatch)
        app.napcat_settings.update({"speech": {"stt_enabled": True, "tts_enabled": True,
                                  "record_allowed_roots": [str(tmp_path)], "tts_dual_output": False}})
        assert server._loop is not None
        asyncio.run_coroutine_threadsafe(scenario(), server._loop).result(timeout=28)
    finally:
        if release is not None:
            release.set()
        runtime.stop()


@pytest.mark.parametrize("failed_segment", ["First segment", "Last segment"])
def test_segment_speech_is_independent_and_terminal_feedback_is_visible(tmp_path, monkeypatch, failed_segment):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    sidecar.application.framework_channel.settings.update({
        "expected_revision": 0, "group_require_trigger": True, "group_regex_triggers": [],
        "tts_reply_policy": "always_voice",
    })
    entered, release, published = threading.Event(), threading.Event(), threading.Event()
    contexts, synthesized, wakes = [], [], []
    output = roots.data_root / "artifacts" / "segment.wav"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_bytes(b"RIFF0000WAVE")

    def process(context):
        contexts.append(context)
        if is_speech_delivery_feedback(context.root_event):
            for kind, text in ((HubResponseKind.PROGRESS, "Recovery progress"), (HubResponseKind.FINAL, "Recovery final")):
                context.publish(kind, [ResponseTextItem(text=text)])
        else:
            context.publish(HubResponseKind.PROGRESS, [ResponseTextItem(text="First segment")])
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text="Last segment")])
            published.set()
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    def synthesize(text, **kwargs):
        synthesized.append(text)
        if text == "First segment":
            entered.set()
            assert release.wait(3)
        if text == failed_segment:
            raise SpeechServiceError("speech.inference_timed_out")
        if failed_segment == "First segment":
            deadline = time.monotonic() + 2
            while len(contexts) < 2 and time.monotonic() < deadline:
                time.sleep(.01)
            # The completed feedback Run is temporarily held behind this older
            # response by cross-Run path ordering. Its follower must not retire.
            time.sleep(.05)
        return MediaAsset(media_type="audio", filename=output.name, sources=[
            MediaSource(kind=MediaSourceType.LOCAL_PATH, value=str(output), mime_type="audio/wav")
        ])

    bridge_request = sidecar.yichen_bridge.request
    def host_request(run_id, operation, payload):
        if operation == "yichen.conversation.desktop_response_publish":
            wakes.append(payload)
            return {"accepted": True}
        return bridge_request(run_id, operation, payload)

    monkeypatch.setattr(sidecar.application.agent_runner, "process", process)
    monkeypatch.setattr(sidecar.application.speech, "synthesize", synthesize)
    monkeypatch.setattr(sidecar.yichen_bridge, "request", host_request)
    request = replace(conversation_request("segment-output"), operation="conversation.submit")
    request.payload["speech_output"] = True
    try:
        first = CaptureResponder()
        sidecar.handle(request, first, threading.Event())
        poll = replace(request, request_id="segment-poll", operation="conversation.poll", payload={"request_id":request.request_id})
        deadline = time.monotonic() + 5
        while not entered.is_set() and time.monotonic() < deadline:
            sidecar.handle(poll, CaptureResponder(), threading.Event())
            time.sleep(.01)
        assert entered.is_set()
        assert published.wait(1), "the model must publish FINAL without waiting for PROGRESS speech"
        release.set()
        result = CaptureResponder()
        while (result.result or {}).get("status") != "completed" and time.monotonic() < deadline:
            result = CaptureResponder()
            sidecar.handle(poll, result, threading.Event())
            assert result.failure is None
            time.sleep(.01)
        assert result.result["status"] == "completed"
        while len(wakes) < 2 and time.monotonic() < deadline:
            time.sleep(.01)
        assert synthesized == ["First segment", "Last segment"]
        assert len(contexts) == 2
        feedback = contexts[1].root_event
        assert feedback.event_type == EventType.SYSTEM_EVENT
        assert feedback.payload.data["text_delivered"] is True
        assert "原文已成功发送" in feedback.payload.content[0].text
        assert "不要因此重复发送原文" in feedback.payload.content[0].text
        history = sidecar.conversation_history.list_messages(workspace_id="workspace-01", actor_id="person-01", session_id="session-01")["messages"]
        assert [row["text"] for row in history] == ["hello", "First segment\n\nLast segment", "Recovery progress", "Recovery final"]
        assert len(history[1]["attachments"]) == 1
        assert history[1]["request_id"] == request.request_id
        assert all(row["role"] == "assistant" for row in history[1:])
        assert [row["text"] for row in wakes] == ["Recovery progress", "Recovery final"]
        assert all(row["session_id"] == "session-01" for row in wakes)
        replay = CaptureResponder()
        sidecar.handle(replace(request, operation="conversation.send"), replay, threading.Event())
        assert replay.failure is None
        assert synthesized == ["First segment", "Last segment"]
        assert len(contexts) == 2
        replayed_history = sidecar.conversation_history.list_messages(workspace_id="workspace-01", actor_id="person-01", session_id="session-01")["messages"]
        assert [row["text"] for row in replayed_history] == [row["text"] for row in history]
        assert replayed_history[1]["attachments"] == history[1]["attachments"]
    finally:
        release.set()
        sidecar.stop()


@pytest.mark.parametrize("delivery_status,run_status", [
    (ResponseDeliveryStatus.PENDING, HubRunStatus.RUNNING),
    (ResponseDeliveryStatus.PUBLICATION_UNCERTAIN, HubRunStatus.COMPLETED),
    (ResponseDeliveryStatus.DEAD_LETTER, HubRunStatus.COMPLETED),
    (ResponseDeliveryStatus.DELIVERED, HubRunStatus.CANCELLED),
])
def test_speech_failure_never_claims_text_delivered_without_a_receipt(delivery_status, run_status):
    submitted = []
    runtime = SimpleNamespace(
        inspect_response=lambda _: SimpleNamespace(status=delivery_status),
        get_run_record=lambda _: SimpleNamespace(state=SimpleNamespace(status=run_status)),
        submit_event=submitted.append,
    )
    response = SimpleNamespace(response_id="resp_" + "a" * 32, run_id="run_" + "b" * 32)
    assert submit_speech_failure(runtime, response, "speech.synthesis_failed") is None
    assert submitted == []
