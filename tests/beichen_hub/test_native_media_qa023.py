from __future__ import annotations

import base64
import json
import time
from pathlib import Path
from types import SimpleNamespace

import pytest
from PIL import Image

from core.beichen_hub.agent.runner import AgentRunner
from core.beichen_hub.connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER
from core.beichen_hub.contracts import AttachmentContentPart, AttachmentLocator, AttachmentReference, MessagePayload, SourceContext, new_run_id
from core.beichen_hub.contracts.capability import TOOL_MODEL_ATTACHMENT_MARKER
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.processor import RunModelSnapshot, capture_run_model_scope
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.prompting.vision_caption import ImageCaptionService
from core.beichen_hub.sidecar_application import _select_admitted_chat_route, _validate_conversation_attachments
from core.beichen_hub.speech import BeichenSpeechService, SpeechServiceError
from core.llm_core import ChannelConfig, ChatMessage, ContentPart, LLMInput, LLMRequest, LLMRoute, MediaAsset, MediaSource, Operation
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings
from core.llm_core.llm_manager import RouteSnapshot
from core.llm_core.local_deploy.adapter import LocalPlaceholderAdapter
from core.llm_core.local_deploy.speech import LocalSpeechAdapter
from core.llm_core.remote_call.providers.glm.adapter import GLMAdapter
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from tests.beichen_hub.runtime_factories import message_event
from tests.beichen_hub.test_vision_caption import _Gateway


def native_event(attachments=(), *, text="Please read what you can.", session="current"):
    event = message_event(f"native-{session}", session_id=session, text=text)
    return event.model_copy(update={
        "source": SourceContext(adapter=NATIVE_RUNTIME_ADAPTER, instance_id="native-qa023", module_id=NATIVE_CONNECTOR_ID),
        "payload": MessagePayload(content=[*event.payload.content, *(AttachmentContentPart(attachment=item) for item in attachments)]),
    })


def attachment_payload(path, index, kind, mime):
    return {"attachment_id": f"att_{index:032x}", "transfer_id": f"transfer-{index}", "display_name": path.name,
            "media_kind": kind, "mime_type": mime, "size_bytes": path.stat().st_size, "temporary": True,
            "local_path": str(path)}


def frozen_test_routes(root, event, *, capabilities=(), vision=None, adapter="openai", maximum=1024,
                       provider_model="fixture"):
    artifacts = ArtifactManager(MediaSettings(artifact_dir=str(root / "artifacts"), allowed_local_roots=[str(root)],
                                              max_inline_bytes=maximum))
    encoder = object.__new__(GLMAdapter) if adapter == "glm" else SimpleNamespace()
    encoder.artifacts = artifacts
    versions = {}
    for model_id, operation, declared in (("chat", Operation.CHAT, capabilities),
                                           ("vision", Operation.IMAGE_UNDERSTANDING, vision)):
        if declared is None:
            continue
        channel = ChannelConfig(channel_id=model_id, provider_id=adapter, adapter=adapter, enabled=True,
                                auth_kind="bearer" if adapter in {"glm", "openai"} else "none",
                                models=[{"model_id": model_id, "provider_model": provider_model, "operations": {operation},
                                         "capabilities": set(declared)}])
        versions[(model_id, model_id, operation)] = SimpleNamespace(channel=channel, adapter=encoder)
    binding = lambda role: {"channel_id": role, "model_id": role, "enabled": True}
    snapshot = RunModelSnapshot(primary=binding("chat"), vision=binding("vision") if vision is not None else None,
                                routes=RouteSnapshot(1, object(), versions))
    return SimpleNamespace(root_event=event, trigger_event=event, model_snapshot=snapshot,
                           run_state=SimpleNamespace(run_id=new_run_id()), generation=1, is_cancelled=lambda: False), encoder


def invoke_primary(run, messages=None, *, request=None, invocation_id="inv-test"):
    captured = []
    runner = object.__new__(AgentRunner)
    runner._history_attachment_reader = None
    runner._browser_capture_upload_root = None
    runner._browser_capture_model_max_bytes = 1024
    runner._begin_model_status = lambda *_args: None
    runner._finish_model_status = lambda *_args, **_options: None

    def invoke(request, **_options):
        from core.beichen_hub.contracts import LLMInvocationOutcome
        captured.append(request)
        return SimpleNamespace(outcome=LLMInvocationOutcome.COMPLETED)

    runner._gateway = SimpleNamespace(invoke=invoke)
    if request is None:
        request = LLMRequest(route=LLMRoute(channel_id="chat", model_id="chat"), operation=Operation.CHAT,
                             input=LLMInput(messages=messages))
    runner._invoke_primary(context=run, request=request, invocation_id=invocation_id)
    return captured[0]


def _reference(part):
    return json.loads(part.text.partition("]")[2])


@pytest.fixture
def native_files(tmp_path):
    text = tmp_path / "note.txt"
    photo = tmp_path / "photo.png"
    broken = tmp_path / "broken.png"
    audio = tmp_path / "speech.wav"
    video = tmp_path / "clip.mp4"
    text.write_bytes(b"Evidence from this note.\n")
    Image.new("RGB", (6, 4), (30, 100, 200)).save(photo)
    broken.write_bytes(b"not an image")
    audio.write_bytes(b"synthetic audio reference")
    video.write_bytes(b"synthetic video reference")
    parts = _validate_conversation_attachments([
        attachment_payload(text, 1, "file", "text/plain"),
        attachment_payload(photo, 2, "image", "image/png"),
        attachment_payload(audio, 3, "audio", "audio/wav"),
        attachment_payload(video, 4, "video", "video/mp4"),
        attachment_payload(broken, 5, "image", "image/png"),
    ], allowed_root=tmp_path)
    return native_event(parts), parts, (text, photo, audio, video, broken)


def test_native_mixed_input_uses_local_text_and_keeps_unsupported_originals_out(tmp_path, native_files):
    event, attachments, paths = native_files
    run, encoder = frozen_test_routes(tmp_path, event, capabilities={"audio_input", "video_input", "tool_calling"})
    model_message = CurrentContentAdapter(native_data_root=tmp_path).to_user_message(event)
    request = invoke_primary(run, [model_message])
    wire = OpenAIAdapter._chat_completions_content(encoder, request.input.messages[0].content)
    images = [part for part in wire if part["type"] == "image_url"]
    text = "\n".join(part["text"] for part in wire if part["type"] == "text")
    assert len(images) == 1
    assert base64.b64decode(images[0]["image_url"]["url"].partition(",")[2], validate=True) == paths[1].read_bytes()
    assert request.metadata["beichen_allow_unadvertised_images"] is True
    assert "Please read what you can." in text and "Evidence from this note." in text and "local_utf8_text" in text
    assert "beichen.multimedia.read_media" in text
    assert "reference_only" in text and all(str(path).replace("\\", "\\\\") not in text for path in paths[1:])
    assert all(path.exists() for path in paths)
    assert [part.attachment for part in event.payload.content[1:]] == attachments
    note = _reference(request.input.messages[0].content[1])
    assert note["text"] == paths[0].read_text(encoding="utf-8") and "path" not in note
    assert _select_admitted_chat_route(run.model_snapshot)["model_id"] == "chat"


def test_primary_with_declared_vision_encodes_only_valid_current_original(tmp_path, native_files):
    event, _, paths = native_files
    run, encoder = frozen_test_routes(tmp_path, event, capabilities={"vision_input", "tool_calling"})
    model_message = CurrentContentAdapter(native_data_root=tmp_path).to_user_message(event)
    request = invoke_primary(run, [model_message])
    wire = OpenAIAdapter._chat_completions_content(encoder, request.input.messages[0].content)
    images = [part["image_url"]["url"] for part in wire if part["type"] == "image_url"]
    assert len(images) == 1 and images[0].startswith("data:image/png;base64,")
    assert base64.b64decode(images[0].partition(",")[2]) == paths[1].read_bytes()
    assert "invalid_image_original" in json.dumps(wire)
    assert model_message.content[2].media.sources[0].kind.value == "local_path"


def test_native_projected_selection_and_jpeg_encoding_preserve_owner_scope(tmp_path, native_files):
    _, attachments, _ = native_files
    path = tmp_path / "verified.jpg"
    Image.new("RGB", (6, 4), (200, 100, 30)).save(path)
    selected = _validate_conversation_attachments([attachment_payload(path, 6, "image", "image/jpeg")], allowed_root=tmp_path)[0]
    event = native_event((attachments[0], selected))
    normalized = LegacyInboundEventAdapter().adapt(event)
    visible = SimpleNamespace(content=(normalized.content[0], normalized.content[2]),
                              role=SimpleNamespace(value="user"), source_information_id="selected-only")
    message = CurrentContentAdapter(native_data_root=tmp_path).to_projected_user_message(visible, source_event=event)
    assert all("Evidence from this note." not in (part.text or "") for part in message.content)
    assert attachments[0].attachment_id not in message.content[-1].text
    run, encoder = frozen_test_routes(tmp_path, event, capabilities={"vision_input"})
    wire = OpenAIAdapter._chat_completions_content(encoder, invoke_primary(run, [message]).input.messages[0].content)
    jpeg = next(part["image_url"]["url"] for part in wire if part["type"] == "image_url")
    assert jpeg.startswith("data:image/jpeg;base64,")
    assert base64.b64decode(jpeg.partition(",")[2]) == path.read_bytes()
    other, _ = frozen_test_routes(tmp_path, native_event(session="different"), capabilities={"vision_input"})
    other.trigger_event = event
    denied = invoke_primary(other, [message]).input.messages[0].content
    assert "current_attachment_authority_unavailable" in denied[1].text


@pytest.mark.parametrize("capabilities,adapter,maximum,reason", [
    ({"vision_input"}, "fixture_unverified", 1024, "adapter_has_no_verified_image_encoder"),
    ({"vision_input"}, "openai", 16, "model_inline_limit"),
])
def test_provider_capability_encoding_and_size_are_independent(tmp_path, native_files, capabilities, adapter, maximum, reason):
    event, _, _ = native_files
    run, _ = frozen_test_routes(tmp_path, event, capabilities=capabilities, adapter=adapter, maximum=maximum)
    parts = invoke_primary(run, [CurrentContentAdapter().to_user_message(event)]).input.messages[0].content
    assert all(part.type == "text" for part in parts)
    assert reason in parts[2].text


def test_glm_keeps_authorized_video_url_but_not_unverified_encodings_or_old_grants(tmp_path, monkeypatch, native_files):
    def network_forbidden(*_args, **_kwargs):
        pytest.fail("The URL decision must not resolve or fetch a provider resource.")

    monkeypatch.setattr("socket.getaddrinfo", network_forbidden)

    def remote_attachment(name, mime_type, *, kind="video"):
        return AttachmentReference(media_type=kind, filename=name, mime_type=mime_type, size_bytes=12_345,
            locators=[AttachmentLocator(kind="url", value=f"https://media.example.test/{name}")])

    good = remote_attachment("owned.mp4", "video/mp4")
    invalid = remote_attachment("unsupported.webm", "video/webm")
    unverifiable = remote_attachment("sample.wav", "audio/wav", kind="audio")
    source = SourceContext(adapter="fixture_connector", instance_id="fixture-account", module_id="fixture.connector")
    event = native_event((good, invalid, unverifiable)).model_copy(update={"source": source})
    message = CurrentContentAdapter().to_user_message(event)
    run, encoder = frozen_test_routes(tmp_path, event, capabilities={"audio_input", "video_input"},
                                      adapter="glm", provider_model="glm-5.3-flash")
    wire = encoder._chat_message(invoke_primary(run, [message]).input.messages[0])["content"]
    assert [part["type"] for part in wire] == ["text", "video_url", "text", "text", "text"]
    assert wire[1] == {"type": "video_url", "video_url": {"url": good.locators[0].value}}
    assert "video_format_not_admitted" in wire[2]["text"]
    assert "audio_chat_wire_not_verified" in wire[3]["text"]
    assert "Please read what you can." in wire[0]["text"]
    for changed, capabilities, adapter, reason in (
        (event, set(), "glm", "video_input_not_declared"),
        (event, {"video_input"}, "openai", "adapter_has_no_verified_video_encoder"),
        (native_event().model_copy(update={"source": source}), {"video_input"}, "glm", "current_attachment_authority_unavailable"),
    ):
        mismatch, _ = frozen_test_routes(tmp_path, changed, capabilities=capabilities, adapter=adapter)
        denied = invoke_primary(mismatch, [message]).input.messages[0].content
        assert reason in denied[1].text and "media.example.test" not in denied[1].text

    older, _ = frozen_test_routes(tmp_path, event, capabilities={"video_input"}, adapter="glm",
                                 provider_model="glm-4v-plus-0111")
    assert "video_model_limits_not_verified" in invoke_primary(older, [message]).input.messages[0].content[1].text

    for size in (None, 200_000_001):
        changed = native_event((good.model_copy(update={"size_bytes": size}),)).model_copy(update={"source": source})
        oversized, _ = frozen_test_routes(tmp_path, changed, capabilities={"video_input"}, adapter="glm")
        assert "video_url_size_not_admitted" in invoke_primary(
            oversized, [CurrentContentAdapter().to_user_message(changed)]).input.messages[0].content[1].text

    _, attachments, paths = native_files
    mixed_event = native_event((good, attachments[1])).model_copy(update={"source": source})
    mixed, encoder = frozen_test_routes(tmp_path, mixed_event, capabilities={"vision_input", "video_input"},
                                        adapter="glm", provider_model="glm-5.3-flash")
    message = CurrentContentAdapter().to_user_message(mixed_event)
    mixed_wire = encoder._chat_message(invoke_primary(mixed, [message]).input.messages[0])["content"]
    assert [part["type"] for part in mixed_wire] == ["text", "text", "image_url", "text"]
    assert "glm_video_and_image_inputs_cannot_mix" in mixed_wire[1]["text"]
    assert base64.b64decode(mixed_wire[2]["image_url"]["url"].partition(",")[2]) == paths[1].read_bytes()


@pytest.mark.parametrize("enabled", [False, True])
def test_vision_caption_independently_requires_route_admission(tmp_path, native_files, enabled):
    event, _, paths = native_files
    run, _ = frozen_test_routes(tmp_path, event, vision=set() if enabled else None)
    gateway = _Gateway(text="Synthetic caption, not a real model.")
    service = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway)
    raw = CurrentContentAdapter().to_user_message(event)
    with capture_run_model_scope(run):
        projected = service.caption_user_message(raw, run_id=run.run_state.run_id, invocation_id="inv-vision")
    chat = invoke_primary(run, [projected]).input.messages[0]
    assert len(gateway.calls) == int(enabled)
    if enabled:
        assert all(part.type == "text" for part in chat.content)
        vision_request = gateway.calls[0][0]
        image = vision_request.input.messages[0].content[1]
        assert vision_request.operation == Operation.IMAGE_UNDERSTANDING
        assert base64.b64decode(image.media.sources[0].value) == paths[1].read_bytes()
        assert "Synthetic caption" in chat.content[2].text
    else:
        assert base64.b64decode(chat.content[2].media.sources[0].value) == paths[1].read_bytes()


def _frame(path: Path, *, run_id, expires):
    return ChatMessage(role="user", content=[ContentPart(type="text", text="Frame reference, seek 0.0"),
        ContentPart(type="image", media=MediaAsset(media_type="image", filename=path.name,
            sources=[MediaSource(kind="local_path", value=str(path), mime_type="image/png", temporary=True)],
            metadata={TOOL_MODEL_ATTACHMENT_MARKER: {"run_id": run_id, "expires_at_unix_ms": expires}}))])


def test_tool_frames_and_restored_history_follow_capabilities_and_current_authority(tmp_path, native_files):
    old_event, _, paths = native_files
    no_vision, _ = frozen_test_routes(tmp_path, native_event(), vision=set())
    vision, _ = frozen_test_routes(tmp_path, native_event(), capabilities={"vision_input"}, vision={"vision_input"})
    future = int(time.time() * 1000) + 60_000
    history = ChatMessage.model_validate_json(CurrentContentAdapter().to_user_message(old_event).model_dump_json())
    fresh = _frame(paths[1], run_id=vision.run_state.run_id, expires=future)
    denied = _frame(paths[1], run_id=no_vision.run_state.run_id, expires=future)
    expired = _frame(paths[1], run_id=vision.run_state.run_id, expires=0)
    assert invoke_primary(no_vision, [denied]).input.messages[0].content[1].type == "image"
    request = invoke_primary(vision, [history, fresh, expired, denied])
    assert "current_attachment_authority_unavailable" in request.input.messages[0].content[2].text
    assert request.input.messages[1].content[1].type == "image"
    assert all("tool_frame_expired_or_other_run" in message.content[1].text for message in request.input.messages[2:])
    gateway = _Gateway(text="Synthetic caption.")
    service = ImageCaptionService(role_settings=SimpleNamespace(), gateway=gateway)
    with capture_run_model_scope(vision):
        for message in (history, expired, denied, fresh):
            service.caption_user_message(message, run_id=vision.run_state.run_id, invocation_id="inv-test")
    assert len(gateway.calls) == 1


def test_borrowed_binary_has_no_new_path_read_and_keeps_current_owner_id(tmp_path):
    path = tmp_path / "borrowed.mp4"
    size = 10 * 1024 * 1024 + 1
    raw = {"attachment_id": f"att_{1:032x}", "transfer_id": "borrow-1", "display_name": path.name,
           "media_kind": "video", "mime_type": "video/mp4", "size_bytes": size, "temporary": True,
           "source_kind": "native_borrowed_file"}
    attachments = _validate_conversation_attachments([raw], allowed_root=tmp_path,
        describe_borrowed=lambda _: {"path": str(path), "size_bytes": size})
    message = CurrentContentAdapter(native_data_root=tmp_path).to_user_message(native_event(attachments))
    reference = _reference(message.content[1])
    assert reference["reason"] == "borrowed_media_has_no_local_binary_reader"
    assert reference["attachment_id"] == raw["attachment_id"] and "path" not in reference
    assert attachments[0].locators[0].value == str(path)


@pytest.mark.parametrize("adapter_type", [LocalSpeechAdapter, LocalPlaceholderAdapter])
def test_local_only_stt_rejects_remote_before_read_and_reuses_same_admitted_local_route(tmp_path, monkeypatch, adapter_type):
    service = BeichenSpeechService(gateway=object(), runtime=object(), data_root=tmp_path)
    submitted = []

    def invoke(request, **options):
        submitted.append((request, options["admitted_routes"]))
        return SimpleNamespace(terminal_event=SimpleNamespace(data={"text": "Synthetic local transcription."}))

    monkeypatch.setattr(service, "_invoke", invoke)
    binding = {"channel_id": "stt", "model_id": "stt", "enabled": True}
    key = ("stt", "stt", Operation.SPEECH_TO_TEXT)
    remote = SimpleNamespace(adapter=object())
    snapshot = lambda adapter: RunModelSnapshot(primary=None, vision=None, stt=binding,
                                                 routes=RouteSnapshot(1, object(), {key: adapter}))
    with pytest.raises(SpeechServiceError, match="speech.local_transcription_unavailable"):
        service.transcribe_file(tmp_path / "not-opened.wav", _require_local=True, _model_snapshot=snapshot(remote))
    assert not submitted and not list(service._inbox.iterdir())
    source = tmp_path / "stub.wav"
    source.write_bytes(b"this fixture does not run an STT model")
    local = SimpleNamespace(adapter=object.__new__(adapter_type))
    assert service.transcribe_file(source, _require_local=True, _model_snapshot=snapshot(local)) == "Synthetic local transcription."
    assert submitted[0][1]._routes[key] is local
    assert service.transcribe_file(source, _model_snapshot=snapshot(remote)) == "Synthetic local transcription."
    assert submitted[1][1]._routes[key] is remote and submitted[1][0].operation == Operation.SPEECH_TO_TEXT
    assert not list(service._inbox.iterdir()) and source.exists()
