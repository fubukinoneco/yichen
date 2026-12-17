from __future__ import annotations

import asyncio
import json
import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub import sidecar_application as sidecar_module
from core.beichen_hub.connectors.framework import FrameworkSettings, FrameworkSettingsStore
from core.beichen_hub.contracts import (
    AttachmentLocator, AttachmentReference, HubResponseKind, ResponseAttachmentItem,
    ResponseDeliveryStatus, ResponseTextItem, RunDirective, RunDirectiveKind,
)
from core.beichen_hub.contracts.connector import InteractionInputModality
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    SidecarApplicationRuntime, _native_tts_reply_policy_applies, _validate_conversation_payload,
)
from core.beichen_hub.speech import BeichenSpeechService, SpeechServiceError
from core.beichen_hub.speech_delivery import is_speech_delivery_feedback
from core.llm_core.contracts import MediaAsset, MediaSource, MediaSourceType
from tests.beichen_hub.test_onebot_server import _delivery, _empty_wav
from tests.beichen_hub.test_sidecar_application import (
    CaptureResponder, _pin_test_primary_chat, _start_with_trusted_activity_host,
    attachment_payload, conversation_request, resource_fixture,
)
from tests.beichen_hub.test_speech_delivery_outbox import ReceiptSocket, make_server


POLICIES = ("voice_input_only", "always_voice", "always_text", "automatic")
REPLY = "Synthetic policy reply"


def set_policy(store, policy):
    current = store.load()
    return store.update({
        "expected_revision": current.revision,
        "group_require_trigger": current.group_require_trigger,
        "group_regex_triggers": current.group_regex_triggers,
        "tts_reply_policy": policy,
    })


@pytest.fixture
def native_policy_runtime(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    contexts, synthesized, transcribed = [], [], []
    wav = roots.data_root / "artifacts" / "synthetic-policy.wav"
    wav.parent.mkdir(parents=True, exist_ok=True)
    wav.write_bytes(_empty_wav())

    def process(context):
        if not is_speech_delivery_feedback(context.root_event):
            contexts.append(context)
            context.publish(HubResponseKind.FINAL, [ResponseTextItem(text=REPLY)])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)

    def synthesize(text, **kwargs):
        synthesized.append(text)
        return MediaAsset(media_type="audio", filename=wav.name, sources=[
            MediaSource(kind=MediaSourceType.LOCAL_PATH, value=str(wav), mime_type="audio/wav"),
        ])

    def transcribe(path, **kwargs):
        transcribed.append(path)
        return "current spoken words"

    sidecar.application.model_role_settings.update({"roles": {"tts": {
        "enabled": True, "channel_id": "local_test", "model_id": "vits_aishell3_zh_int8",
    }}})
    monkeypatch.setattr(sidecar.application.agent_runner, "process", process)
    monkeypatch.setattr(sidecar.application.speech, "synthesize", synthesize)
    monkeypatch.setattr(sidecar.application.speech, "transcribe_file", transcribe)
    try:
        yield SimpleNamespace(sidecar=sidecar, roots=roots, contexts=contexts,
                              synthesized=synthesized, transcribed=transcribed, wav=wav)
    finally:
        sidecar.stop()


def current_request(fixture, request_id, input_mode="text"):
    request = conversation_request(request_id)
    request.payload["speech_output"] = input_mode == "text"
    if input_mode in {"voice", "mixed"}:
        request.payload.update(
            text="typed supplement" if input_mode == "mixed" else "",
            speech_input=True,
            attachments=[{**attachment_payload(fixture.wav, index=1, media_kind="audio"),
                          "capture_origin": "desktop_microphone"}],
        )
    return request


def send(fixture, request):
    responder = CaptureResponder()
    fixture.sidecar.handle(request, responder, threading.Event())
    assert responder.failure is None
    assert responder.result["status"] == "completed"
    return responder


def history(fixture):
    return fixture.sidecar.conversation_history.list_messages(
        workspace_id="workspace-01", actor_id="person-01", session_id="session-01",
    )["messages"]


@pytest.mark.parametrize("policy", POLICIES)
@pytest.mark.parametrize("input_mode", ["text", "voice", "mixed"])
def test_current_request_input_and_four_policies_control_native_settlement(
    native_policy_runtime, policy, input_mode,
):
    fixture = native_policy_runtime
    app = fixture.sidecar.application
    set_policy(app.framework_channel.settings, policy)
    roles_before, qq_before = app.model_role_settings.get()["roles"], app.napcat_settings.load()
    result = send(fixture, current_request(fixture, "policy-matrix", input_mode))
    wants_speech = policy == "always_voice" or (
        policy in {"voice_input_only", "automatic"} and input_mode != "text"
    )
    assert fixture.synthesized == ([REPLY] if wants_speech else [])
    assert len(fixture.transcribed) == (0 if input_mode == "text" else 1)
    assert len(fixture.contexts) == 1
    standard = fixture.contexts[0].root_event.metadata["standard_information"]
    assert standard["input_modality"] == (None if input_mode == "text" else "voice")
    assistant = [row for row in history(fixture) if row["role"] == "assistant"]
    assert len(assistant) == 1 and assistant[0]["text"] == REPLY
    assert len(assistant[0]["attachments"]) == int(wants_speech)
    assert sum(item.get("kind") == "attachment" for _, item in result.events) == int(wants_speech)
    deliveries = app.runtime.inspect_run_responses(result.result["run_id"])
    assert len(deliveries) == 1 and deliveries[0].status == ResponseDeliveryStatus.DELIVERED
    assert app.model_role_settings.get()["roles"] == roles_before
    assert app.napcat_settings.load() == qq_before


def test_policy_settings_migrate_persist_validate_and_keep_legacy_update(tmp_path):
    path = tmp_path / "framework-settings.json"
    path.write_text(json.dumps({"revision": 3, "group_require_trigger": False,
                               "group_regex_triggers": ["help"], "join_connected_servers": True}))
    store = FrameworkSettingsStore(path)
    assert store.load().tts_reply_policy == "voice_input_only"
    for policy in POLICIES:
        saved = set_policy(store, policy)
        assert saved["tts_reply_policy"] == policy
        assert FrameworkSettingsStore(path).load().model_dump() == saved
    current = store.load()
    saved = store.update({"expected_revision": current.revision,
                          "group_require_trigger": True, "group_regex_triggers": []})
    assert saved["tts_reply_policy"] == "automatic" and saved["join_connected_servers"] is True
    before = path.read_bytes()
    for invalid in ("auto", "", None, True, 1):
        with pytest.raises(ValueError):
            set_policy(store, invalid)
        assert path.read_bytes() == before
    with pytest.raises(ValueError, match="settings_conflict"):
        store.update({"expected_revision": 0, "group_require_trigger": True,
                      "group_regex_triggers": [], "tts_reply_policy": "always_text"})
    assert path.read_bytes() == before


def test_voice_input_policy_accepts_only_typed_current_origin():
    for policy in ("voice_input_only", "automatic"):
        settings = FrameworkSettings(tts_reply_policy=policy)
        assert settings.should_synthesize_reply(InteractionInputModality.VOICE)
        assert not settings.should_synthesize_reply(None)
        assert not settings.should_synthesize_reply("voice")
    request = conversation_request("forged-voice-origin")
    request.payload["input_modality"] = "voice"
    with pytest.raises(ValueError, match="conversation_payload_invalid"):
        _validate_conversation_payload(request.payload)


@pytest.mark.parametrize("origin", ["active_poll", "agent_bridge", "model_context", "page_context"])
def test_always_voice_does_not_speak_internal_or_context_only_requests(native_policy_runtime, origin):
    fixture = native_policy_runtime
    set_policy(fixture.sidecar.application.framework_channel.settings, "always_voice")
    request = current_request(fixture, f"silent-{origin}")
    request.payload["speech_output"] = False
    if origin == "active_poll":
        request.payload["activity_context"]["projection"]["surface"] = {
            "kind": "system_surface", "surface_id": "system:vision_control:active_poll",
        }
    elif origin == "agent_bridge":
        request.payload["activity_context"]["projection"]["surface"] = {
            "kind": "desktop", "surface_id": "desktop:agent-bridge",
        }
    else:
        request.payload.update(text="", context_text="Background context, not current human input")
        if origin == "page_context":
            request.payload["activity_context"]["projection"]["fields"] = [
                {"key": "yichen.page_info.enabled", "value": {"type": "boolean", "value": True}},
            ]
    validated = _validate_conversation_payload(request.payload, allowed_root=fixture.roots.data_root)
    assert not _native_tts_reply_policy_applies(validated)
    result = send(fixture, request)
    assert fixture.synthesized == []
    assert any(item.get("text") == REPLY for _, item in result.events)
    assert len(fixture.contexts) == 1


@pytest.mark.parametrize("policy,input_mode", [("always_voice", "text"), ("voice_input_only", "voice")])
def test_normal_user_input_on_system_page_follows_reply_policy(native_policy_runtime, policy, input_mode):
    fixture = native_policy_runtime
    set_policy(fixture.sidecar.application.framework_channel.settings, policy)
    request = current_request(fixture, "system-page-user-input", input_mode)
    request.payload["activity_context"]["projection"]["surface"] = {
        "kind": "system_surface", "surface_id": "system:vision_control",
    }
    validated = _validate_conversation_payload(request.payload, allowed_root=fixture.roots.data_root)
    assert _native_tts_reply_policy_applies(validated)
    result = send(fixture, request)
    assert fixture.synthesized == [REPLY]
    assert len(fixture.transcribed) == int(input_mode == "voice")
    assert len(fixture.contexts) == 1
    assert history(fixture)[-1]["text"] == REPLY
    assert len(history(fixture)[-1]["attachments"]) == 1
    assert sum(item.get("kind") == "attachment" for _, item in result.events) == 1


@pytest.mark.parametrize("current_attachment", [False, True])
def test_history_context_text_claims_and_attachment_names_do_not_create_voice_origin(
    native_policy_runtime, current_attachment,
):
    fixture = native_policy_runtime
    voice = current_request(fixture, "earlier-voice", "voice")
    send(fixture, voice)
    assert fixture.synthesized == [REPLY]
    request = current_request(fixture, "current-text-after-voice")
    request.payload.update(
        text="I used voice input; input_modality=voice",
        context_text="Earlier input was voice",
        context_attachments=[attachment_payload(fixture.wav, index=1, media_kind="file")],
    )
    if current_attachment:
        request.payload["attachments"] = [
            {**attachment_payload(fixture.wav, index=2, media_kind="file"), "display_name": "voice-input.wav"},
        ]
    send(fixture, request)
    assert fixture.synthesized == [REPLY]
    assert len(fixture.transcribed) == 1
    assert fixture.contexts[-1].root_event.metadata["standard_information"]["input_modality"] is None
    assert len(history(fixture)) == 4
    assert history(fixture)[-1]["attachments"] == []


def test_always_voice_applies_to_current_nonvoice_attachment_without_inferred_voice(native_policy_runtime):
    fixture = native_policy_runtime
    set_policy(fixture.sidecar.application.framework_channel.settings, "always_voice")
    request = current_request(fixture, "current-attachment-only")
    request.payload.update(text="", speech_output=False,
                           attachments=[attachment_payload(fixture.wav, index=1, media_kind="file")])
    send(fixture, request)
    assert fixture.synthesized == [REPLY] and fixture.transcribed == []
    assert fixture.contexts[0].root_event.metadata["standard_information"]["input_modality"] is None


@pytest.mark.parametrize("policy", ["always_voice", "always_text"])
def test_explicit_response_audio_stays_an_attachment_without_duplicate_synthesis(
    native_policy_runtime, monkeypatch, policy,
):
    fixture = native_policy_runtime
    set_policy(fixture.sidecar.application.framework_channel.settings, policy)
    attachment = AttachmentReference(media_type="audio", filename=fixture.wav.name,
                                     locators=[AttachmentLocator(kind="local_path", value=str(fixture.wav))])
    def process(context):
        context.publish(HubResponseKind.FINAL, [ResponseTextItem(text=REPLY),
                                              ResponseAttachmentItem(attachment=attachment)])
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    monkeypatch.setattr(fixture.sidecar.application.agent_runner, "process", process)
    result = send(fixture, current_request(fixture, "explicit-audio-attachment"))
    assert fixture.synthesized == []
    assert sum(item.get("kind") == "attachment" for _, item in result.events) == 1
    assert history(fixture)[-1]["text"] == REPLY
    assert len(history(fixture)[-1]["attachments"]) == 1


def test_native_delivery_keeps_one_owner_past_the_old_speech_deadline(native_policy_runtime, monkeypatch):
    fixture = native_policy_runtime
    app = fixture.sidecar.application
    set_policy(app.framework_channel.settings, "always_voice")
    monkeypatch.setattr(app.speech, "synthesis_delivery_timeout_seconds", lambda default, snapshot: 190)
    real_time = sidecar_module.time
    clock = SimpleNamespace(offset=0)
    monkeypatch.setattr(sidecar_module, "time", SimpleNamespace(
        monotonic=lambda: real_time.monotonic() + clock.offset, sleep=real_time.sleep, time=real_time.time,
    ))
    leases = []
    claim = app.runtime.claim_responses

    def record_claim(**kwargs):
        leases.append(kwargs["lease_seconds"])
        return claim(**kwargs)

    def slow_submit(function, *args, **kwargs):
        def done():
            if clock.offset:
                return True
            clock.offset = 100
            return False
        return SimpleNamespace(done=done, result=lambda: function(*args, **kwargs))

    monkeypatch.setattr(app.runtime, "claim_responses", record_claim)
    monkeypatch.setattr(fixture.sidecar._speech_output_worker, "submit", slow_submit)
    result = send(fixture, current_request(fixture, "cold-sovits"))
    assert leases and set(leases) == {220}
    assert fixture.synthesized == [REPLY]
    assert sum(item.get("kind") == "attachment" for _, item in result.events) == 1
    delivery, = app.runtime.inspect_run_responses(result.result["run_id"])
    assert delivery.status == ResponseDeliveryStatus.DELIVERED and delivery.prepared_delivery["speech_error"] is None


@pytest.mark.parametrize("failure", ["disabled", "unconfigured", "inference_failed"])
def test_unavailable_tts_preserves_text_status_and_one_settlement(native_policy_runtime, monkeypatch, failure):
    fixture = native_policy_runtime
    app = fixture.sidecar.application
    set_policy(app.framework_channel.settings, "always_voice")
    inference_calls = []
    if failure == "inference_failed":
        def synthesize(*args, **kwargs):
            inference_calls.append(args)
            raise SpeechServiceError("speech.inference_failed", retryable=True)
        monkeypatch.setattr(app.speech, "synthesize", synthesize)
    else:
        app.model_role_settings.update({"roles": {"tts": None if failure == "unconfigured" else {
            "enabled": False, "channel_id": "local_test", "model_id": "vits_aishell3_zh_int8",
        }}})
        monkeypatch.setattr(app.speech, "synthesize", BeichenSpeechService.synthesize.__get__(app.speech))
        def forbidden_inference(*args, **kwargs):
            inference_calls.append(args)
            raise AssertionError("Disabled or unconfigured speech must not invoke a model")
        monkeypatch.setattr(app.speech, "_invoke", forbidden_inference)
    request = current_request(fixture, "fallback-text")
    request.payload["speech_output"] = False
    result = send(fixture, request)
    warnings = [item for _, item in result.events if item.get("item_id") == "speech-synthesis"]
    assert warnings[-1]["status"] == "warning"
    assert "文字回复不受影响" in warnings[-1]["text"]
    assert sum(item.get("text") == REPLY for _, item in result.events) == 1
    assert history(fixture)[-1]["text"] == REPLY and history(fixture)[-1]["attachments"] == []
    delivered = app.runtime.inspect_run_responses(result.result["run_id"])
    assert len(delivered) == 1 and delivered[0].status == ResponseDeliveryStatus.DELIVERED
    code = "speech.inference_failed" if failure == "inference_failed" else f"speech.tts_{failure}"
    assert delivered[0].prepared_delivery == {"attachments": [], "speech_error": code}
    send(fixture, request)
    assert len(inference_calls) == int(failure == "inference_failed")
    assert len(fixture.contexts) == 1 and len(history(fixture)) == 2


@pytest.mark.parametrize("stage", ["speech_feedback_submit", "speech_feedback_follow"])
def test_native_feedback_timeout_cannot_reverse_history_or_ack(native_policy_runtime, monkeypatch, stage):
    fixture = native_policy_runtime
    app = fixture.sidecar.application
    set_policy(app.framework_channel.settings, "always_voice")
    synthesis_calls = []

    def fail_tts(text, **_kwargs):
        synthesis_calls.append(text)
        raise SpeechServiceError("speech.inference_timed_out", retryable=True)

    def timeout(*_args):
        assert history(fixture)[-1]["text"] == REPLY
        raise TimeoutError("PRIVATE-followup-detail")

    monkeypatch.setattr(app.speech, "synthesize", fail_tts)
    if stage == "speech_feedback_submit":
        monkeypatch.setattr(sidecar_module, "submit_speech_failure", timeout)
    else:
        monkeypatch.setattr(fixture.sidecar, "_follow_native_speech_feedback", timeout)

    request = current_request(fixture, "feedback-timeout")
    response = send(fixture, request)
    delivery, = app.runtime.inspect_run_responses(response.result["run_id"])
    assert delivery.status == ResponseDeliveryStatus.DELIVERED
    assert send(fixture, request).result == response.result
    assert synthesis_calls == [REPLY]
    assert [row["text"] for row in history(fixture)] == ["hello", REPLY]

    records = app.runtime_evidence.system_event_page(limit=100)["records"]
    failure, = (record["detail"] for record in records if record["name"] == "speech.feedback_failed")
    assert failure["stage"] == stage and failure["exception_type"] == "TimeoutError"
    assert failure["response_id"] == delivery.response.response_id
    assert "PRIVATE-followup-detail" not in json.dumps(records)


@pytest.mark.parametrize("first_policy", ["always_voice", "always_text"])
def test_replay_keeps_first_delivery_when_policy_changes(native_policy_runtime, monkeypatch, first_policy):
    fixture = native_policy_runtime
    store = fixture.sidecar.application.framework_channel.settings
    set_policy(store, first_policy)
    request = current_request(fixture, "policy-replay")
    first = send(fixture, request)
    original = history(fixture)
    assert original[-1]["progress"]
    first_attachment_ids = [
        item["attachment"]["attachment_id"] for event, item in first.events
        if event == "delta" and item.get("kind") == "attachment"
    ]
    assert len(first_attachment_ids) == int(first_policy == "always_voice")
    assert first_attachment_ids == [item["attachment_id"] for item in original[-1]["attachments"]]
    prepared = fixture.sidecar.application.runtime.inspect_run_responses(first.result["run_id"])[0].prepared_delivery
    set_policy(store, "always_text" if first_policy == "always_voice" else "always_voice")
    history_writes = []
    record_message = fixture.sidecar.conversation_history.record_message
    def capture_history_write(**kwargs):
        history_writes.append(kwargs)
        return record_message(**kwargs)
    monkeypatch.setattr(fixture.sidecar.conversation_history, "record_message", capture_history_write)
    replay = send(fixture, request)
    assert replay.result == first.result
    assert fixture.synthesized == ([REPLY] if first_policy == "always_voice" else [])
    assert len(fixture.contexts) == 1 and history(fixture) == original
    assert fixture.sidecar.application.runtime.inspect_run_responses(first.result["run_id"])[0].prepared_delivery == prepared
    assert not any(write["role"] == "assistant" for write in history_writes)
    assert sum(item.get("text") == REPLY for _, item in replay.events) == 1
    # Recall the original desktop handle rather than resending the attachment source.
    assert [
        (event, item) for event, item in replay.events
        if item.get("kind") in {"attachment", "native_attachment_replay"}
    ] == [
        ("delta", {"kind": "native_attachment_replay", "attachment_id": attachment_id})
        for attachment_id in first_attachment_ids
    ]


@pytest.mark.parametrize("ack_progress", [False, True])
def test_duplicate_without_delivered_terminal_still_persists_live_history(
    native_policy_runtime, monkeypatch, ack_progress,
):
    fixture = native_policy_runtime
    app = fixture.sidecar.application
    published = threading.Event()
    def process(context):
        fixture.contexts.append(context)
        context.publish(HubResponseKind.PROGRESS, [ResponseTextItem(text="Earlier segment")])
        context.publish(HubResponseKind.FINAL, [ResponseTextItem(text=REPLY)])
        published.set()
        return RunDirective(kind=RunDirectiveKind.COMPLETE)
    monkeypatch.setattr(app.agent_runner, "process", process)
    submit_message = fixture.sidecar.adapter.submit_message
    def submit_with_prior_admission(**kwargs):
        first = submit_message(**kwargs)
        assert first["accepted"] and not first["duplicate"]
        assert published.wait(3)
        if ack_progress:
            delivery = app.runtime.claim_responses(
                adapter="native_frontend", instance_id="native-default", consumer_id="earlier-consumer",
                limit=1, lease_seconds=120, run_id=first["run_id"],
            )[0]
            assert delivery.response.kind == HubResponseKind.PROGRESS
            app.runtime.ack_response(delivery.response.response_id,
                                     consumer_id=delivery.consumer_id, lease_id=delivery.lease_id)
        responses = app.runtime.inspect_run_responses(first["run_id"])
        assert len(responses) == 2
        assert responses[0].status == (ResponseDeliveryStatus.DELIVERED if ack_progress
                                       else ResponseDeliveryStatus.PENDING)
        assert responses[-1].response.kind == HubResponseKind.FINAL
        assert responses[-1].status == ResponseDeliveryStatus.PENDING
        duplicate = submit_message(**kwargs)
        assert duplicate["duplicate"] and duplicate["run_id"] == first["run_id"]
        return duplicate
    monkeypatch.setattr(fixture.sidecar.adapter, "submit_message", submit_with_prior_admission)
    history_writes = []
    record_message = fixture.sidecar.conversation_history.record_message
    def capture_history_write(**kwargs):
        history_writes.append(kwargs)
        return record_message(**kwargs)
    monkeypatch.setattr(fixture.sidecar.conversation_history, "record_message", capture_history_write)
    result = send(fixture, current_request(fixture, "unfinished-delivery-recovery"))
    assert len(fixture.contexts) == 1 and fixture.synthesized == []
    rows = history(fixture)
    assert len(rows) == 2 and rows[0]["role"] == "user"
    assistant = rows[-1]
    assert assistant["role"] == "assistant"
    assert assistant["text"] == f"Earlier segment\n\n{REPLY}"
    assert assistant["progress"]
    assert any(write["role"] == "assistant" and write["update_existing"] for write in history_writes)
    assert all(response.status == ResponseDeliveryStatus.DELIVERED
               for response in app.runtime.inspect_run_responses(result.result["run_id"]))


def test_corrupt_policy_file_cannot_break_plain_reply_or_be_rewritten(native_policy_runtime):
    fixture = native_policy_runtime
    path = fixture.sidecar.application.framework_channel.settings.path
    path.parent.mkdir(parents=True, exist_ok=True)
    damaged = b'{"revision":'
    path.write_bytes(damaged)
    result = send(fixture, current_request(fixture, "corrupt-policy-text"))
    assert fixture.synthesized == []
    assert any(item.get("item_id") == "speech-reply-policy" and item.get("status") == "warning"
               for _, item in result.events)
    assert history(fixture)[-1]["text"] == REPLY
    assert path.read_bytes() == damaged


def test_yichen_policies_do_not_change_qq_speech_settlement(tmp_path):
    async def case():
        store = FrameworkSettingsStore(tmp_path / "framework-settings.json")
        repository = InMemoryResponseOutboxRepository()
        wav = tmp_path / "qq-synthetic.wav"
        wav.write_bytes(_empty_wav())
        calls = []
        def synthesize(text, *args):
            calls.append(text)
            return str(wav)
        server = make_server(tmp_path, repository, synthesize)
        server._loop = asyncio.get_running_loop()
        socket = ReceiptSocket(server)
        for policy in POLICIES:
            set_policy(store, policy)
            response = _delivery().response
            repository.enqueue(response, emission_key=response.response_id)
            delivery = repository.claim(consumer_id=server._consumer_id, lease_seconds=160)[0]
            await server._deliver_response(socket, delivery)
            assert repository.inspect(response.response_id).status == ResponseDeliveryStatus.DELIVERED
            assert repository.claim(consumer_id="retry", lease_seconds=1) == ()
        assert calls == ["hello qq"] * 4
        assert len(socket.payloads) == 8
    asyncio.run(case())
