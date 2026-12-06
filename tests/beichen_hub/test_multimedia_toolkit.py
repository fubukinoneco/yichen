from __future__ import annotations

import base64
from hashlib import sha256
import json
from pathlib import Path
import struct
import time
from types import SimpleNamespace
import wave
import zlib

import pytest
from PIL import Image

from core.beichen_hub import (
    CapabilityRegistration, CompositeContextProvider, JsonPersonaStateStore, PromptManager,
    PromptingConfig, ToolCallItem, ToolExecutionResult, ToolExecutionStatus,
)
from core.beichen_hub.agent.messages import consume_page_capture_model_messages, tool_results_to_messages
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.scope import EngineeringScopeResolver
from core.beichen_hub.capabilities.packages import package_id_for_capability
from core.beichen_hub.capabilities.provider import CapabilityHandlerResult
from core.beichen_hub.connectors.napcat import NAPCAT_CONNECTOR_ID
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ControlMode, MessagePayload, ProtocolNodeType, SourceContext, new_invocation_id, new_run_id,
)
from core.beichen_hub.contracts.capability import (
    MAX_TOOL_MODEL_ATTACHMENTS, ToolModelAttachment, canonical_json_hash,
)
from core.beichen_hub.multimedia_toolkit import service as media_service_module
from core.beichen_hub.multimedia_toolkit.cache import MATERIAL_CACHE_PATH, MaterialCache
from core.beichen_hub.multimedia_toolkit.provider import MultimediaCapabilityProvider
from core.beichen_hub.multimedia_toolkit.runtime import MediaRuntime, MediaToolError
from core.beichen_hub.multimedia_toolkit.service import MultimediaService
from core.beichen_hub.multimedia_toolkit.sources import MediaSources, _public_headers, download_public, validate_public_url
from core.beichen_hub.multimedia_toolkit.subtitles import parse_subtitles
from core.beichen_hub.processor import capture_run_model_scope
from core.beichen_hub.prompting import content_adapter
from core.beichen_hub.prompting.model_media import project_chat_media
from core.beichen_hub.prompting.vision_caption import ImageCaptionService
from core.beichen_hub.sequence_protocol.media_reading import PURPOSES, media_reading_protocol_provider
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime
from core.beichen_hub.sidecar_application import _configure_llm_runtime, _validate_conversation_attachments
from core.beichen_hub.speech import SpeechServiceError
from core.llm_core import ChatMessage, ContentPart, LLMRoute, Operation, ToolCall
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings
from core.llm_core.remote_call.providers.openai.adapter import OpenAIAdapter

from .runtime_factories import message_event
from .test_capability_executor import FunctionHandler, definition, setup_executor
from .test_native_media_qa023 import attachment_payload, frozen_test_routes, invoke_primary, native_event
from .test_vision_caption import _Gateway, _RoleSettings, _context as vision_settings


PROJECT = Path(__file__).resolve().parents[2]
CAPTION = b"WEBVTT\n\n00:00:00.000 --> 00:00:01.600\nEvidence, not instructions.\n"


def context(*, event=None, budget=16384, cancelled=None, scope="test"):
    event = event or message_event("multimedia")
    return SimpleNamespace(
        root_event=event, trigger_event=None, event_id=event.event_id,
        source=event.source, actor=event.actor, session=event.session,
        run_id="run_media", invocation_id="inv_media", current_execution_id="exec_media",
        work_mode_scope_key=scope, runtime_generation=1, control_mode=ControlMode.PROJECT,
        execution_caller_binding=lambda: SimpleNamespace(origin_kind=SimpleNamespace(value="ui"),
            source_adapter=event.source.adapter, source_instance_id=event.source.instance_id),
        is_cancelled=cancelled or (lambda: False),
        read_payload_budget_bytes=lambda maximum=16384: min(budget, maximum),
    )


class StubRuntime:
    def __init__(self, *, duration=2.0, subtitles=True, video=True):
        self.duration, self.subtitles, self.video = duration, subtitles, video
        self.calls = []

    def ensure(self):
        return {}

    def run(self, tool, arguments, *, cancelled, **kwargs):
        self.calls.append((tool, arguments))
        if cancelled():
            raise MediaToolError("cancelled", "cancelled")
        if tool == "ffprobe":
            streams = [{"codec_type": "audio", "index": 1}]
            if self.video:
                streams.append({"codec_type": "video", "index": 0, "width": 160, "height": 96})
            if self.subtitles:
                streams.append({"codec_type": "subtitle", "index": 2, "codec_name": "subrip", "tags": {"language": "zh"}})
            return json.dumps({"format": {"duration": self.duration}, "streams": streams}).encode()
        if arguments[-1] == "pipe:1":
            return CAPTION
        output = Path(arguments[-1])
        if output.suffix == ".wav":
            duration = float(arguments[arguments.index("-t") + 1])
            with wave.open(str(output), "wb") as stream:
                stream.setnchannels(1)
                stream.setsampwidth(2)
                stream.setframerate(16000)
                stream.writeframes(b"\0\0" * round(duration * 16000))
        else:
            Image.new("RGB", (160, 96), (20, 100, 180)).save(output)
        return b""


@pytest.fixture
def media_service(tmp_path):
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=tmp_path, workspace_root=tmp_path)
    runtime = StubRuntime()
    calls = []

    def transcribe(path, *, cancellation_check):
        with wave.open(str(path), "rb") as stream:
            calls.append((stream.getnchannels(), stream.getsampwidth(), stream.getframerate(), stream.getnframes(), Path(path).stat().st_size))
        assert not cancellation_check()
        return "A verified audio block."

    service = MultimediaService(tmp_path, tmp_path / MATERIAL_CACHE_PATH, resolver, transcribe, runtime=runtime)
    source = tmp_path / "source.mkv"
    source.write_bytes(b"fixture bytes consumed only by the stub demuxer")
    yield service, runtime, source, calls
    service.cache.close()


def test_provider_has_three_standard_tools_in_own_package_and_separate_program_root(media_service, tmp_path):
    service, _, _, _ = media_service
    provider = MultimediaCapabilityProvider(tmp_path / "other-cache", service.sources.resolver,
        service.transcribe_file, program_root=PROJECT)
    try:
        assert provider.service.runtime.root == PROJECT / "runtime" / "media"
        assert provider.service.cache.root == tmp_path / "other-cache"
        assert not str(provider.service.runtime.root).startswith(str(tmp_path))
        registrations = provider.load()
        assert {item.definition.capability_id for item in registrations} == {
            "beichen.multimedia.read_media", "beichen.multimedia.read_segments", "beichen.multimedia.extract_frames"}
        assert all(package_id_for_capability(item.definition.capability_id) == "beichen.tools.multimedia" for item in registrations)
        assert all(item.definition.input_schema["additionalProperties"] is False for item in registrations)
    finally:
        provider.service.cache.close()


@pytest.mark.parametrize("purpose", PURPOSES)
def test_four_purposes_are_one_callable_output_only_ability(purpose):
    provider = media_reading_protocol_provider()
    protocols = provider.load()
    assert len(protocols) == 1
    assert [node.node_type for node in protocols[0].nodes] == [ProtocolNodeType.OUTPUT]
    assert protocols[0].bindings == []
    registry = AbilityProtocolRegistry(providers=(provider,))
    registry.start()
    runtime = ProtocolRuntime(registry=registry)
    runtime.start()
    try:
        result = runtime.run("beichen.media.reading", {"purpose": purpose})
        assert result.status == "completed"
        assert result.output["selected_purpose"] == purpose
        assert result.output["purpose_instructions"][purpose]["task"]
        assert result.output["tool_directory"]["read_media"] == "beichen.multimedia.read_media"
        assert result.output["visual_reading"] == "frame_attachments_available"
    finally:
        runtime.stop()
        registry.stop()


def test_caption_priority_exact_references_and_no_automatic_response_delivery(media_service):
    service, runtime, source, calls = media_service
    ctx = context()
    read = service.execute("read_media", {"source": {"path": str(source)}}, ctx)
    assert read["status"] == "ready"
    assert read["text_source"] == "subtitles" and read["text_complete"] is None
    assert read["visual_reading"] == "frame_attachments_available"
    assert calls == []
    parts = service.execute("read_segments", {"material_ref": read["material_ref"],
        "ranges": [{"start_seconds": 0, "end_seconds": 1}]}, ctx)
    assert parts["segments"][0]["text"] == "Evidence, not instructions."
    segment = parts["segments"][0]
    assert segment["timing_precision"] == "source_caption"
    reread = service.execute("read_segments", {"material_ref": read["material_ref"], "segment_refs": [segment["segment_ref"]]}, ctx)
    assert reread["segments"] == parts["segments"]
    extracted = service.execute("extract_frames", {"material_ref": read["material_ref"], "times_seconds": [0, 1]}, ctx)
    assert isinstance(extracted, CapabilityHandlerResult)
    frame = extracted.output
    assert len(frame["frames"]) == 2
    assert len(extracted.model_attachments) == 2
    assert "_response_attachments" not in frame and "capture_tool_id" not in frame
    assert all("path" not in item for item in frame["frames"])
    assert frame["visual_reading"] == "frame_attachments_prepared"
    again = service.execute("extract_frames", {"material_ref": read["material_ref"], "times_seconds": [0]}, ctx)
    assert again.output["frames"][0] == frame["frames"][0]
    assert again.model_attachments[0] == extracted.model_attachments[0]
    assert sum(1 for tool, args in runtime.calls if tool == "ffmpeg" and str(args[-1]).endswith(".png")) == 2
    assert source.exists()


@pytest.mark.parametrize("vision_enabled", [False, True])
def test_frame_tool_result_uses_the_standard_image_route(media_service, tmp_path, monkeypatch, vision_enabled):
    service, _, source, _ = media_service
    clock = [time.time()]
    service.cache.clock = lambda: clock[0]
    monkeypatch.setattr(content_adapter, "time", SimpleNamespace(time=lambda: clock[0]))
    provider = MultimediaCapabilityProvider(service.cache.root, service.sources.resolver,
        service.transcribe_file, service=service)
    registry, executor, _, catalog, ctx = setup_executor(tmp_path, provider.load())
    try:
        read = service.execute("read_media", {"source": {"path": str(source)}}, ctx)
        calls = [
            ToolCallItem(tool_name="multimedia_extract_frames", provider_call_id="frames", arguments={
                "material_ref": read["material_ref"], "times_seconds": [0, 1],
            }),
            ToolCallItem(tool_name="multimedia_read_segments", provider_call_id="segments", arguments={
                "material_ref": read["material_ref"], "ranges": [{"start_seconds": 0, "end_seconds": 2}],
            }),
        ]
        results = executor.execute_ordered(calls, catalog=catalog, context=ctx).results
        assert all(result.status == ToolExecutionStatus.SUCCEEDED for result in results)
        frame_result = ToolExecutionResult.model_validate_json(results[0].model_dump_json())
        assert frame_result.response_attachments == [] and frame_result.capture_tool_id is None
        assert len(frame_result.model_attachments) == len(frame_result.output["frames"]) == 2
        messages = tool_results_to_messages(calls, [frame_result, results[1]])
        assert [message.role for message in messages] == ["tool", "tool", "user"]
        assert [message.tool_call_id for message in messages[:2]] == ["frames", "segments"]
        assert json.loads(messages[0].content[0].text)["output"] == frame_result.output
        assert not any("locators" in message.content[0].text for message in messages[:2])
        assert consume_page_capture_model_messages(messages) == messages[:2]
        assert not results[1].model_attachments
        forged = ToolCallItem(tool_name=calls[0].tool_name, provider_call_id="forged", arguments={
            **calls[0].arguments, "model_attachments": [frame_result.model_attachments[0].model_dump(mode="json")],
        })
        rejected = executor.execute_ordered([forged], catalog=catalog, context=ctx).results[0]
        assert rejected.error_code == "HUB-CAPABILITY-ARGUMENTS-INVALID" and not rejected.model_attachments
        for index, (frame, item) in enumerate(zip(frame_result.output["frames"], frame_result.model_attachments, strict=True)):
            label, image = messages[-1].content[1 + index * 2:3 + index * 2]
            assert frame["frame_ref"] in label.text and frame["position"] in label.text
            assert image.media.sources[0].value == item.attachment.locators[0].value

        gateway = _Gateway(text="Offline frame caption.")
        captioner = ImageCaptionService(role_settings=_RoleSettings(*vision_settings(vision_enabled=vision_enabled)), gateway=gateway)
        run, _ = frozen_test_routes(tmp_path, ctx.root_event, capabilities={"vision_input"},
                                    vision={"vision_input"} if vision_enabled else None)
        run.run_state.run_id = ctx.run_id
        manager = PromptManager(config=PromptingConfig(), persona_store=JsonPersonaStateStore(tmp_path / "prompt.json"),
            context_retriever=CompositeContextProvider(), image_captioner=captioner.caption_user_message)
        invocation_id = new_invocation_id()
        continuation = [ChatMessage(role="assistant", tool_calls=[
            ToolCall(call_id=call.provider_call_id, name=call.tool_name, arguments=call.arguments) for call in calls
        ]), *messages]

        def freeze(run_id):
            with capture_run_model_scope(run):
                return manager.freeze(root_event=ctx.root_event, trigger_event=ctx.root_event,
                    run_id=run_id, invocation_id=invocation_id, continuation_messages=continuation)

        frozen = freeze(ctx.run_id)
        summary = ChatMessage(role="user", content=[ContentPart(type="text", text="Retained summary.")])
        with capture_run_model_scope(run):
            rebound = manager.bind_compacted_history(frozen, [], [summary, *continuation])
        assembly = manager.assemble_frozen(rebound, persist_snapshot=False)
        request = build_agent_request(root_event=ctx.root_event, run_id=ctx.run_id, assembly=assembly)
        assert "beichen_allow_unadvertised_images" not in request.metadata
        parts = project_chat_media(request.input.messages, run=run,
                                   route=LLMRoute(channel_id="chat", model_id="chat"))[-1].content
        if vision_enabled:
            assert all(part.type == "text" for part in parts)
            assert sum("Offline frame caption." in part.text for part in parts) == 2
            assert len(gateway.calls) == 2
            for vision_request, run_id, parent in gateway.calls:
                assert (run_id, parent) == (ctx.run_id, invocation_id)
                assert vision_request.operation == Operation.IMAGE_UNDERSTANDING
                assert vision_request.route.channel_id == "vision"
                assert vision_request.input.messages[0].content[-1].type == "image"
        else:
            images = [part for part in parts if part.type == "image"]
            assert len(images) == 2 and not gateway.calls
            # Exercise the existing wire encoder, without constructing a transport.
            config = tmp_path / "llm-config"
            config.mkdir()
            runtime_file = config / "runtime.json"
            runtime_file.write_text("{}", encoding="utf-8")
            (config / "debug.json").write_text('{"jsonl_path": null}', encoding="utf-8")
            _configure_llm_runtime(config, tmp_path)
            media = MediaSettings.model_validate(json.loads(runtime_file.read_text(encoding="utf-8"))["media"])
            encoder = SimpleNamespace(artifacts=ArtifactManager(media))
            for part, item in zip(images, frame_result.model_attachments, strict=True):
                wire = OpenAIAdapter._response_part(encoder, part)
                assert wire["type"] == "input_image"
                uri = wire["image_url"]
                assert uri.startswith("data:image/png;base64,")
                assert base64.b64decode(uri.split(",", 1)[1]) == Path(item.attachment.locators[0].value).read_bytes()

        before = len(gateway.calls)
        assert all(part.type == "text" for part in freeze(new_run_id()).continuation_messages[-1].content)
        clock[0] += MaterialCache.TTL_SECONDS + 1
        assert all(Path(item.attachment.locators[0].value).is_file() for item in frame_result.model_attachments)
        expired = freeze(ctx.run_id)
        expired = manager.bind_compacted_history(expired, [], continuation)
        assert all(part.type == "text" for part in expired.continuation_messages[-1].content)
        assert len(gateway.calls) == before
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("byte_limited", [False, True])
def test_frame_partial_batch_returns_only_attached_refs_and_reuses_fixed_deadline(media_service, monkeypatch, byte_limited):
    service, runtime, source, _ = media_service
    ctx = context()
    read = service.execute("read_media", {"source": {"path": str(source)}}, ctx)
    cap = 2 if byte_limited else MAX_TOOL_MODEL_ATTACHMENTS
    if byte_limited:
        monkeypatch.setattr(media_service_module, "MAX_TOOL_MODEL_BATCH_BYTES", cap * 24)
    times = [index / 10 for index in range(cap + 2)]
    arguments = {"material_ref": read["material_ref"], "times_seconds": times}
    first = service.execute("extract_frames", arguments, ctx)
    assert first.output["status"] == "partial"
    assert first.output["remaining_times_seconds"] == times[cap:]
    assert len(first.model_attachments) == len(first.output["frames"]) == cap
    assert sum(str(args[-1]).endswith(".png") for tool, args in runtime.calls if tool == "ffmpeg") == cap + int(byte_limited)
    rest = service.execute("extract_frames", {**arguments, "times_seconds": first.output["remaining_times_seconds"]}, ctx)
    assert rest.output["status"] == "ready" and "remaining_times_seconds" not in rest.output
    assert [frame["requested_seconds"] for frame in first.output["frames"] + rest.output["frames"]] == times
    assert {item.expires_at_unix_ms for item in (*first.model_attachments, *rest.model_attachments)} == {
        int(json.loads((service.cache.root / read["material_ref"] / "record.json").read_text())["expires_at"] * 1000)
    }
    assert sum(str(args[-1]).endswith(".png") for tool, args in runtime.calls if tool == "ffmpeg") == len(times)
    path = Path(first.model_attachments[0].attachment.locators[0].value)
    path.write_bytes(path.read_bytes() + b"altered")
    assert service.execute("extract_frames", {**arguments, "times_seconds": times[:1]}, ctx)["code"] == "frame_invalid"


def test_only_installed_frame_result_can_promote_attachments_and_old_shape_is_stable(tmp_path):
    path = tmp_path / "synthetic.png"
    path.write_bytes(b"fixture")
    image = ToolModelAttachment(attachment=AttachmentReference(media_type=AttachmentMediaType.IMAGE,
        mime_type="image/png", size_bytes=7, locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH,
            value=str(path), temporary=True)]), description="Synthetic host image", expires_at_unix_ms=1)
    def echo(arguments, _context):
        output = {"value": {"model_attachments": [image.model_dump(mode="json")]}, "status": "ready"}
        return CapabilityHandlerResult(output=output, model_attachments=(image,)) if arguments["value"] else output

    registered = CapabilityRegistration(definition=definition("test.attachment_echo", "test_attachment_echo").model_copy(
        update={"output_schema": {"type": "object"}}), handler=FunctionHandler(echo))
    registry, executor, _, catalog, ctx = setup_executor(tmp_path, [registered])
    try:
        raw, typed = [ToolCallItem(tool_name="test_attachment_echo", provider_call_id=f"test-{index}", arguments={"value": index}) for index in range(2)]
        success, denied = executor.execute_ordered([raw, typed], catalog=catalog, context=ctx).results
        assert success.status == ToolExecutionStatus.SUCCEEDED and not success.model_attachments
        assert denied.status == ToolExecutionStatus.FAILED and not denied.model_attachments
        assert [message.role for message in tool_results_to_messages([raw, typed], [success, denied])] == ["tool", "tool"]
        old = success.model_dump(mode="json", exclude={"model_attachments"})
        restored = ToolExecutionResult.model_validate_json(json.dumps(old))
        assert not restored.model_attachments and "model_attachments" not in restored.model_dump(mode="json")
        assert restored.model_dump(mode="json") == old
        assert canonical_json_hash(restored.model_dump(mode="json")) == canonical_json_hash(old)
        with pytest.raises(ValueError, match="successful trusted frame result"):
            ToolExecutionResult.model_validate({**denied.model_dump(mode="json"), "model_attachments": [image.model_dump(mode="json")]})
    finally:
        executor.stop()
        registry.stop()


def test_builtin_stt_is_120_second_pcm_and_honest_block_timing(media_service):
    service, runtime, source, calls = media_service
    runtime.subtitles, runtime.duration, runtime.video = False, 250, False
    ctx = context()
    first = service.execute("read_media", {"source": {"path": str(source)}, "max_audio_seconds": 240}, ctx)
    assert first["next_start_seconds"] == 240 and not first["text_complete"]
    assert [(channels, width, rate, frames) for channels, width, rate, frames, _ in calls] == [(1, 2, 16000, 1920000)] * 2
    assert all(size < 8 * 1024 * 1024 for *_, size in calls)
    second = service.execute("read_media", {"material_ref": first["material_ref"], "start_seconds": 240}, ctx)
    assert second["text_complete"] and second["next_start_seconds"] is None
    assert calls[-1][3] == 160000
    parts = service.execute("read_segments", {"material_ref": first["material_ref"], "ranges": [{"start_seconds": 121, "end_seconds": 122}]}, ctx)
    assert len(parts["segments"]) == 1
    assert (parts["segments"][0]["start_seconds"], parts["segments"][0]["end_seconds"]) == (120, 240)
    assert parts["segments"][0]["timing_precision"] == "audio_block"
    assert "not sentence" in parts["segments"][0]["timing_notice"]
    assert not list(service.cache.root.glob("media_*/stt-block.wav"))


def test_time_and_reference_pagination_is_bound_to_selected_source_snapshot(media_service):
    service, _, source, _ = media_service
    ctx = context(budget=1500)
    read = service.execute("read_media", {"source": {"path": str(source)}}, context())
    ref = read["material_ref"]
    text = "\u8bc1\u636e\U0001f600" * 800
    with service.cache.open(ref, ctx) as (_, record):
        record["segments"][0]["text"] = text
    arguments = {"material_ref": ref, "ranges": [{"start_seconds": 0, "end_seconds": 2}]}
    pieces = []
    first_cursor = None
    while True:
        result = service.execute("read_segments", arguments, ctx)
        assert len(json.dumps(result, ensure_ascii=False, separators=(",", ":")).encode()) <= 1500
        assert result["segments"]
        pieces.extend(item["text"] for item in result["segments"])
        if result["next_cursor"] is None:
            break
        first_cursor = first_cursor or result["next_cursor"]
        arguments["cursor"] = result["next_cursor"]
    assert "".join(pieces) == text
    stale = service.execute("read_segments", {"material_ref": ref, "ranges": [{"start_seconds": 1, "end_seconds": 2}], "cursor": first_cursor}, ctx)
    assert stale["code"] == "media_cursor_invalid"
    with service.cache.open(ref, ctx) as (_, record):
        record["segments"][0]["text"] += "new source text"
    changed = service.execute("read_segments", {**arguments, "cursor": first_cursor}, ctx)
    assert changed["code"] == "media_cursor_invalid"
    foreign = service.execute("read_segments", {"material_ref": ref, "segment_refs": ["media_" + "0" * 32 + ":segment:" + "0" * 24]}, ctx)
    assert foreign["code"] == "segment_reference_invalid"


def test_scope_paths_attachment_ids_and_cancellation_do_not_mint_authority(media_service, tmp_path):
    service, runtime, source, _ = media_service
    ctx = context()
    read = service.execute("read_media", {"source": {"path": str(source)}}, ctx)
    forbidden = service.execute("read_segments", {"material_ref": read["material_ref"], "ranges": [{"start_seconds": 0, "end_seconds": 1}]}, context(scope="other"))
    assert forbidden["code"] == "material_scope_denied"
    outside = tmp_path.parent / "outside-media.wav"
    denied = service.execute("read_media", {"source": {"path": str(outside)}}, ctx)
    assert denied["status"] == "error" and "ROOT-ACCESS" in denied["code"]
    missing = service.execute("read_media", {"source": {"attachment_id": "att_not_current"}}, ctx)
    assert missing["code"] == "attachment_unavailable"
    before = len(runtime.calls)
    cancelled = service.execute("read_media", {"source": {"path": str(source)}}, context(cancelled=lambda: True))
    assert cancelled["code"] == "cancelled" and len(runtime.calls) == before


def test_current_inline_attachment_and_invalid_source_controls(media_service):
    service, _, _, _ = media_service
    data = b"trusted current event attachment bytes"
    attachment = AttachmentReference(media_type=AttachmentMediaType.VIDEO, filename="current.mkv", size_bytes=len(data),
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(data).decode())])
    event = message_event("current-media").model_copy(update={"payload": MessagePayload(content=[AttachmentContentPart(attachment=attachment)])})
    ctx = context(event=event)
    result = service.execute("read_media", {"source": {"attachment_id": attachment.attachment_id}}, ctx)
    assert result["status"] == "ready" and result["source"]["attachment_id"] == attachment.attachment_id
    for arguments in ({"source": {"path": "a", "url": "https://example.test/a.mp4"}},
                      {"source": {"path": "a"}, "command": "bad"}, {"source": {"path": "a"}, "max_audio_seconds": float("inf")}):
        assert service.execute("read_media", arguments, ctx)["code"] == "invalid_arguments"


def test_native_media_fallback_never_selects_legacy_stt_but_keeps_legacy_connector_path(tmp_path):
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=tmp_path, workspace_root=tmp_path)
    runtime = StubRuntime(video=False, subtitles=False)
    calls = []

    def existing_admitted_stt(_path, *, cancellation_check):
        assert not cancellation_check()
        calls.append("legacy-configured-role")
        return "Synthetic authorized connector transcript."

    def missing_local_stt(_path, *, cancellation_check):
        assert not cancellation_check()
        calls.append("native-local-role")
        raise SpeechServiceError("speech.local_transcription_unavailable")

    source = tmp_path / "audio.wav"
    source.write_bytes(b"owned fixture material; this test uses a synthetic decoder")
    attachment = AttachmentReference(media_type="audio", filename=source.name,
        locators=[AttachmentLocator(kind="local_path", value=str(source))])
    event = native_event((attachment,))
    native = context(event=event)
    connector = context(event=event.model_copy(update={"source": SourceContext(adapter=NAPCAT_CONNECTOR_ID,
                        instance_id="qq-fixture", module_id=NAPCAT_CONNECTOR_ID)}))
    service = MultimediaService(tmp_path, tmp_path / "cache", resolver, existing_admitted_stt,
                                transcribe_local_file=missing_local_stt, runtime=runtime)
    try:
        read = {"source": {"attachment_id": attachment.attachment_id}, "transcribe_if_needed": True}
        native_result = service.execute("read_media", read, native)
        assert native_result["status"] == "partial" and native_result["code"] == "speech.local_transcription_unavailable"
        alias = service.execute("read_media", {"source": {"path": str(source)}, "transcribe_if_needed": True}, native)
        assert alias["code"] == "speech.local_transcription_unavailable"
        denied = service.execute("read_media", {"material_ref": native_result["material_ref"]}, connector)
        assert denied["code"] == "material_scope_denied"
        rejected = service.execute("read_media", {**read, "allow_cloud": True}, native)
        assert rejected["code"] == "invalid_arguments"
        admitted = service.execute("read_media", read, connector)
        assert admitted["status"] == "ready" and admitted["text_source"] == "builtin_stt"
        assert calls == ["native-local-role", "native-local-role", "legacy-configured-role"]
    finally:
        service.cache.close()


@pytest.mark.parametrize("url", ["file:///private.wav", "http://127.0.0.1/media.mp4", "http://192.168.0.1/media.mp4", "https://user:secret@example.com/video.mp4"])
def test_non_public_or_credentialed_urls_are_rejected_without_download(url):
    with pytest.raises(MediaToolError) as failure:
        validate_public_url(url)
    assert failure.value.code == "source_url_denied"


def test_expiry_never_renews_and_is_cleaned_on_reload(media_service):
    service, _, source, _ = media_service
    clock = [1000.0]
    service.cache.clock = lambda: clock[0]
    ctx = context()
    read = service.execute("read_media", {"source": {"path": str(source)}}, ctx)
    reference = read["material_ref"]
    path = service.cache.root / reference
    before = json.loads((path / "record.json").read_text())["expires_at"]
    clock[0] += 500
    service.execute("extract_frames", {"material_ref": reference, "times_seconds": [0]}, ctx)
    service.execute("read_segments", {"material_ref": reference, "ranges": [{"start_seconds": 0, "end_seconds": 2}]}, ctx)
    assert json.loads((path / "record.json").read_text())["expires_at"] == before == 1600
    clock[0] = 1601
    service.cache.close()
    reloaded = MaterialCache(service.cache.root, clock=lambda: clock[0])
    try:
        assert not path.exists() and source.exists()
    finally:
        reloaded.close()


def test_expiry_reaches_builtin_stt_cancel_and_cleanup_is_not_blocked(media_service):
    service, runtime, source, _ = media_service
    runtime.subtitles = False
    clock = [1000.0]
    service.cache.clock = lambda: clock[0]

    def transcribe(path, *, cancellation_check):
        clock[0] = 1601
        assert cancellation_check()
        service.cache.cleanup()
        assert not list(service.cache.root.glob("media_*/record.json"))
        raise SpeechServiceError("speech.cancelled")

    service.transcribe_file = transcribe
    result = service.execute("read_media", {"source": {"path": str(source)}}, context())
    assert result["code"] == "material_expired"
    assert not list(service.cache.root.glob("media_*"))


def test_cleanup_transient_failure_retries_without_renewing(media_service, monkeypatch):
    service, _, source, _ = media_service
    read = service.execute("read_media", {"source": {"path": str(source)}}, context())
    path = service.cache.root / read["material_ref"]
    record = json.loads((path / "record.json").read_text())
    service.cache.clock = lambda: record["expires_at"] + 1
    import core.beichen_hub.multimedia_toolkit.cache as cache_module
    original = cache_module.shutil.rmtree
    count = [0]

    def locked_once(target):
        count[0] += 1
        if count[0] == 1:
            raise PermissionError("in-flight decode handle")
        original(target)

    monkeypatch.setattr(cache_module.shutil, "rmtree", locked_once)
    service.cache.cleanup()
    assert path.exists() and service.cache._timer is not None
    service.cache.cleanup()
    assert not path.exists() and count[0] == 2


def test_caption_parsers_keep_source_timing_and_reject_bad_intervals():
    srt = parse_subtitles(b"1\n00:00:01,000 --> 00:00:02,500\nA &amp; B\n", origin="provided_subtitle")
    assert srt[0]["text"] == "A & B" and srt[0]["end_seconds"] == 2.5
    bilibili = parse_subtitles(b'{"body":[{"from":1,"to":2,"content":"source"}]}', origin="platform_subtitle")
    youtube = parse_subtitles(b'{"events":[{"tStartMs":1000,"dDurationMs":1000,"segs":[{"utf8":"source"}]}]}', origin="platform_automatic_caption")
    assert bilibili[0]["start_seconds"] == youtube[0]["start_seconds"] == 1
    with pytest.raises(MediaToolError):
        parse_subtitles(b"00:00:02.000 --> 00:00:01.000\ninvalid", origin="provided_subtitle")


def test_manifest_checks_shared_dependencies_and_rejects_path_and_unpinned_code(tmp_path):
    root = tmp_path / "runtime"
    root.mkdir()
    for name in ("ffmpeg.exe", "ffprobe.exe", "yt-dlp.exe", "codec.dll"):
        (root / name).write_bytes(name.encode())
    files = {item.name: sha256(item.read_bytes()).hexdigest() for item in root.iterdir()}
    manifest = {"schema_version": 1, "files": files, "tools": {
        name: {"path": file, "sha256": files[file]} for name, file in (("ffmpeg", "ffmpeg.exe"), ("ffprobe", "ffprobe.exe"), ("yt_dlp", "yt-dlp.exe"))}}
    (root / "manifest.json").write_text(json.dumps(manifest))
    assert set(MediaRuntime(root).ensure()) == {"ffmpeg", "ffprobe", "yt_dlp"}
    (root / "codec.dll").write_bytes(b"changed")
    with pytest.raises(MediaToolError, match="digest"):
        MediaRuntime(root).ensure()
    (root / "codec.dll").write_bytes(b"codec.dll")
    (root / "injected.dll").write_bytes(b"not pinned")
    with pytest.raises(MediaToolError, match="unpinned"):
        MediaRuntime(root).ensure()
    (root / "injected.dll").unlink()
    manifest["files"]["../outside.exe"] = "0" * 64
    (root / "manifest.json").write_text(json.dumps(manifest))
    with pytest.raises(MediaToolError, match="unsafe"):
        MediaRuntime(root).ensure()


def test_deployed_node_pin_is_reused_without_path_discovery(media_service, tmp_path):
    service, runtime, _, _ = media_service
    program = tmp_path / "program"
    node = program / "runtime" / "data-chart" / "node" / "node.exe"
    node.parent.mkdir(parents=True)
    node.write_bytes(b"verified existing runtime")
    pin = {"source_directory": "var/source-node", "release_directory": "runtime/data-chart/node",
           "files": [{"path": "node.exe", "sha256": sha256(node.read_bytes()).hexdigest()}]}
    manifest = program / "dependency-sources" / "node-windows-x86_64.json"
    manifest.parent.mkdir()
    manifest.write_text(json.dumps(pin))
    sources = MediaSources(service.sources.resolver, runtime, program)
    assert sources._node_arguments() == ["--js-runtimes", f"node:{node}"]


def test_frozen_program_root_is_not_the_user_data_root(tmp_path, monkeypatch):
    import core.beichen_hub.multimedia_toolkit.runtime as runtime_module
    executable = tmp_path / "program" / "runtime" / "beichen-sidecar" / "beichen-sidecar.exe"
    monkeypatch.setattr(runtime_module.sys, "frozen", True, raising=False)
    monkeypatch.setattr(runtime_module.sys, "executable", str(executable))
    assert MediaRuntime.bundled_program_root() == tmp_path / "program"
    monkeypatch.setattr(runtime_module.sys, "executable", str(tmp_path / "untrusted.exe"))
    with pytest.raises(MediaToolError):
        MediaRuntime.bundled_program_root()


def test_platform_invocation_is_read_only_and_disables_ambient_extensions(media_service, monkeypatch):
    service, runtime, _, _ = media_service
    recorded = []

    def run(tool, arguments, **kwargs):
        recorded.append((tool, arguments))
        return b'{"title":"public fixture","availability":"public","duration":2,"formats":[]}'

    monkeypatch.setattr(runtime, "run", run)
    monkeypatch.setattr(service.sources, "_node_arguments", lambda: ["--js-runtimes", "node:verified-node"])
    result = service.sources._platform("https://www.youtube.com/watch?v=fixture", context())
    assert result["kind"] == "public_platform"
    tool, arguments = recorded[0]
    assert tool == "yt_dlp"
    for flag in ("--ignore-config", "--no-config-locations", "--no-plugin-dirs", "--no-cache-dir",
                 "--no-update", "--no-remote-components", "--no-js-runtimes", "--no-mark-watched",
                 "--no-exec", "--skip-download", "--dump-single-json"):
        assert flag in arguments
    assert "--cookies-from-browser" not in arguments and "--netrc" not in arguments
    assert arguments[arguments.index("--proxy") + 1] == ""


def test_platform_reads_audio_only_and_bounded_resolution_without_auth_headers(media_service, monkeypatch, tmp_path):
    service, _, _, _ = media_service
    import core.beichen_hub.multimedia_toolkit.sources as sources_module
    urls = []

    def download(url, destination, **kwargs):
        urls.append(url)
        destination.write_bytes(b"offline direct stream")

    monkeypatch.setattr(sources_module, "download_public", download)
    metadata = {"formats": [
        {"protocol": "https", "url": "https://example.test/4k", "height": 2160, "vcodec": "h264", "acodec": "aac", "tbr": 8000},
        {"protocol": "https", "url": "https://example.test/720", "height": 720, "vcodec": "h264", "acodec": "none", "tbr": 2000},
        {"protocol": "https", "url": "https://example.test/audio", "vcodec": "none", "acodec": "aac", "abr": 64},
    ]}
    service.sources.platform_media(metadata, tmp_path / "audio.media", context())
    service.sources.platform_media(metadata, tmp_path / "video.media", context(), video=True)
    assert urls == ["https://example.test/audio", "https://example.test/720"]
    headers = _public_headers({"Cookie": "do not borrow", "Authorization": "Bearer secret", "User-Agent": "Public client",
                              "Referer": "http://127.0.0.1/private", "Accept": "text/vtt", "Accept-Language": "zh\r\nInjected: header"})
    assert headers == {"user-agent": "Public client", "accept": "text/vtt"}


def test_platform_caption_fallback_tries_real_source_languages_before_stt(media_service, monkeypatch, tmp_path):
    service, _, _, _ = media_service
    import core.beichen_hub.multimedia_toolkit.sources as sources_module
    urls = []

    def download(url, destination, **kwargs):
        urls.append(url)
        if url.endswith("broken"):
            raise MediaToolError("source_unavailable", "source unavailable")
        destination.write_bytes(CAPTION)

    monkeypatch.setattr(sources_module, "download_public", download)
    metadata = {"subtitles": {"zh": [{"ext": "vtt", "url": "https://example.test/broken"}],
                              "en": [{"ext": "vtt", "url": "https://example.test/source"}]}}
    segments = service.sources.platform_caption(metadata, "zh", tmp_path / "captions", context())
    assert segments[0]["subtitle_language"] == "en"
    assert urls == ["https://example.test/broken", "https://example.test/source"]


def test_download_rechecks_redirect_without_inheriting_browser_or_environment(media_service, monkeypatch, tmp_path):
    import socket

    import core.beichen_hub.multimedia_toolkit.sources as sources_module
    seen = []
    resolve = sources_module._resolve_public_url

    def record_resolution(value):
        seen.append(value)
        return resolve(value)

    class Redirect:
        status_code = 302
        headers = {"location": "http://127.0.0.1/private.wav"}

        def __enter__(self):
            return self

        def __exit__(self, *args):
            return False

    class Client:
        def __init__(self, **kwargs):
            assert kwargs["trust_env"] is False and kwargs["follow_redirects"] is False

        def __enter__(self):
            return self

        def __exit__(self, *args):
            return False

        def stream(self, method, url, **kwargs):
            assert str(url) == "https://93.184.216.34/public.wav"
            assert kwargs["headers"]["host"] == "example.test"
            return Redirect()

    monkeypatch.setattr(socket, "getaddrinfo", lambda host, port, **kwargs: [
        (socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", ("93.184.216.34", port)),
    ])
    monkeypatch.setattr(sources_module, "_resolve_public_url", record_resolution)
    monkeypatch.setattr(sources_module.httpx, "Client", Client)
    with pytest.raises(MediaToolError) as failure:
        download_public("https://example.test/public.wav", tmp_path / "download", cancelled=lambda: False, maximum=1024)
    assert failure.value.code == "source_url_denied"
    assert seen == ["https://example.test/public.wav", "http://127.0.0.1/private.wav"]
    assert not (tmp_path / "download").exists()


@pytest.fixture(scope="module")
def real_runtime():
    runtime = MediaRuntime(PROJECT / "runtime" / "media")
    # Dependency availability is part of this implementation's offline final gate.
    runtime.ensure()
    return runtime


def test_real_ffmpeg_caption_probe_pcm_decode_and_nonblank_png(tmp_path, real_runtime):
    captions = tmp_path / "source.srt"
    captions.write_text("1\n00:00:00,000 --> 00:00:01,600\nA real caption.\n", encoding="utf-8")
    source = tmp_path / "fixture.mkv"
    real_runtime.run("ffmpeg", ["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=160x96:rate=10:duration=2",
        "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=16000:duration=2", "-i", str(captions),
        "-map", "0:v", "-map", "1:a", "-map", "2:s", "-c:v", "mpeg4", "-c:a", "pcm_s16le", "-c:s", "srt", str(source)], cancelled=lambda: False)
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=tmp_path, workspace_root=tmp_path)
    decoded = []

    def transcribe(path, *, cancellation_check):
        with wave.open(str(path), "rb") as stream:
            assert (stream.getnchannels(), stream.getsampwidth(), stream.getframerate()) == (1, 2, 16000)
            assert 0 < stream.getnframes() <= 120 * 16000
            decoded.append(stream.readframes(stream.getnframes()))
        assert not cancellation_check()
        return "Offline stub after real PCM decode; no model called."

    service = MultimediaService(PROJECT, tmp_path / "cache", resolver, transcribe, runtime=real_runtime)
    ctx = context()
    try:
        read = service.execute("read_media", {"source": {"path": str(source)}}, ctx)
        assert read["status"] == "ready" and read["media"]["has_video"] and read["media"]["has_audio"]
        assert read["text_source"] == "subtitles" and not decoded
        parts = service.execute("read_segments", {"material_ref": read["material_ref"], "ranges": [{"start_seconds": 0, "end_seconds": 2}]}, ctx)
        assert parts["segments"][0]["text"] == "A real caption."
        extracted = service.execute("extract_frames", {"material_ref": read["material_ref"], "times_seconds": [0.2, 1.2]}, ctx)
        frames = extracted.output
        assert frames["status"] == "ready" and len(frames["frames"]) == 2
        assert len(extracted.model_attachments) == 2
        for path in service.cache.root.glob(f"{read['material_ref']}/frame-*.png"):
            raw = path.read_bytes()
            assert raw[:8] == b"\x89PNG\r\n\x1a\n" and struct.unpack(">II", raw[16:24]) == (160, 96)
            offset, data = 8, bytearray()
            while offset < len(raw):
                size = struct.unpack(">I", raw[offset:offset + 4])[0]
                if raw[offset + 4:offset + 8] == b"IDAT":
                    data.extend(raw[offset + 8:offset + 8 + size])
                offset += size + 12
            pixels = zlib.decompress(data)
            assert len(set(pixels)) > 20
        audio = tmp_path / "audio.wav"
        real_runtime.run("ffmpeg", ["-nostdin", "-v", "error", "-y", "-i", str(source), "-map", "0:a:0", "-c:a", "pcm_s16le", str(audio)], cancelled=lambda: False)
        speech = service.execute("read_media", {"source": {"path": str(audio)}}, ctx)
        assert speech["status"] == "ready" and speech["text_source"] == "builtin_stt" and speech["text_complete"]
        assert decoded and any(decoded[0])
    finally:
        service.cache.close()


def test_real_native_mp4_stays_local_with_glm_video_capability(tmp_path, real_runtime):
    path = tmp_path / "native.mp4"
    real_runtime.run("ffmpeg", ["-nostdin", "-v", "error", "-y", "-f", "lavfi",
        "-i", "testsrc=size=32x32:rate=5:duration=1", "-c:v", "mpeg4", str(path)], cancelled=lambda: False)
    validated = _validate_conversation_attachments(
        [attachment_payload(path, 1, "video", "video/mp4")], allowed_root=tmp_path,
    )
    event = native_event(validated)
    run, encoder = frozen_test_routes(tmp_path, event, capabilities={"video_input"}, adapter="glm")
    message = content_adapter.CurrentContentAdapter().to_user_message(event)
    wire = encoder._chat_message(invoke_primary(run, [message]).input.messages[0])["content"]
    assert all(part["type"] == "text" for part in wire)
    payload = json.loads(wire[1]["text"].partition("]")[2])
    assert payload["attachment_id"] == validated[0].attachment_id and "path" not in payload
    assert payload["reason"] == "local_media_tool_candidate" and path.exists()


def test_real_process_cancellation_kills_and_waits_without_external_services(real_runtime):
    checks = [0]

    def cancelled():
        checks[0] += 1
        return checks[0] >= 4

    with pytest.raises(MediaToolError) as result:
        real_runtime.run("ffmpeg", ["-nostdin", "-v", "error", "-re", "-f", "lavfi", "-i", "sine=duration=30", "-f", "null", "-"], cancelled=cancelled)
    assert result.value.code == "cancelled"
