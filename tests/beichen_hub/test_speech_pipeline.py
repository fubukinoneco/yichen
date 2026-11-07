from dataclasses import replace
from types import SimpleNamespace
import threading
import time
import pytest
from core.beichen_hub.contracts import HubResponseKind, ResponseTextItem, RunDirective, RunDirectiveKind, EventType, HubRunStatus, ResponseDeliveryStatus
from core.beichen_hub.speech import SpeechServiceError
from core.beichen_hub.speech_delivery import is_speech_delivery_feedback, submit_speech_failure
from core.llm_core.contracts import MediaAsset, MediaSource, MediaSourceType

from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder, _start_with_trusted_activity_host, attachment_payload,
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
