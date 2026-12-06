from __future__ import annotations

import asyncio
import base64
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.connectors import (
    NapCatQQConnector,
    NapCatSettingsStore,
    OneBotReverseWebSocketServer,
)
from core.beichen_hub.connectors import onebot_server
from core.beichen_hub.contracts import (
    AttachmentContentPart,
    AttachmentLocatorKind,
    AttachmentMediaType,
    HubRunStatus,
    StructuredContentPart,
    SubmissionResult,
    new_run_id,
)
from core.beichen_hub.multimedia_toolkit.sources import MediaSources
from core.beichen_hub.multimedia_toolkit import sources as media_sources
from core.beichen_hub.multimedia_toolkit.runtime import MediaToolError
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from tests.beichen_hub.test_prompt_source_provenance import _projection


VIDEO_CONTENT_TYPE = "qq.video_attachment.v1"
SELF_ID = 30003
ACTOR = 20002
ROOT_ID = "7428119253891874113"
MP4 = b"\x00\x00\x00\x18ftypmp42" + b"synthetic local video bytes"


def _segment(kind, **data):
    return {"type": kind, "data": data}


def _event(*segments, **other):
    return {
        "post_type": "message",
        "message_type": "private",
        "message_id": 2301,
        "user_id": ACTOR,
        "self_id": SELF_ID,
        "time": 1794477919,
        "message": list(segments),
        **other,
    }


def _receipt(data):
    return {"status": "ok", "retcode": 0, "data": data}


def _build(tmp_path, *, settings=None, actions=None):
    store = NapCatSettingsStore(tmp_path / "napcat.json", route_provider=lambda: [])
    if settings is not None:
        store.update(settings)
    artifacts = tmp_path / "artifacts"
    artifacts.mkdir()
    server = OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(settings=store.load()),
        settings_store=store,
        claim_responses=lambda **kwargs: (),
        ack_response=lambda *args, **kwargs: None,
        nack_response=lambda *args, **kwargs: None,
        artifact_dir=artifacts,
    )
    submitted = []

    def submit(event):
        submitted.append(event)
        return SubmissionResult(
            event_id=event.event_id, run_id=new_run_id(), accepted=True,
            scheduled=event.execution is not None, current_status=HubRunStatus.QUEUED,
        )

    server._loop = asyncio.get_running_loop()
    server._submit_event = submit
    sent = []
    responses = {
        "get_login_info": lambda _: _receipt({"user_id": SELF_ID}),
        "get_file": lambda _: _receipt({"base64": base64.b64encode(MP4).decode("ascii")}),
        **(actions or {}),
    }

    class Socket:
        async def send(self, encoded):
            request = json.loads(encoded)
            name = request["action"]
            sent.append((name, request["params"]))
            result = responses[name](request)
            if asyncio.iscoroutine(result):
                result = await result
            await server._handle_message(self, json.dumps({**result, "echo": request["echo"]}))

    socket = Socket()
    with server._lock:
        server._active_ingress_websocket = socket
        server._advance_connection_generation_locked()
    return server, socket, submitted, sent


def _video_parts(event):
    return [
        part for part in event.payload.content
        if isinstance(part, StructuredContentPart) and part.content_type == VIDEO_CONTENT_TYPE
    ]


def _tool_context(event):
    return SimpleNamespace(
        root_event=event, trigger_event=None, event_id=event.event_id,
        source=event.source, actor=event.actor, session=event.session, is_cancelled=lambda: False,
    )


def test_video_receipt_becomes_tool_attachment_not_chat_media(tmp_path):
    async def run():
        secret = tmp_path / "outside.txt"
        secret.write_bytes(b"untrusted path bytes")
        server, socket, submitted, sent = _build(tmp_path)
        assert await server._process_event(socket, _event(
            _segment("text", text="Read this video"),
            _segment("video", file="clip.mp4", file_size=len(MP4), url=str(secret), beichen_materialized=True),
            _segment("text", text="Second line"),
        ))
        event, = submitted
        assert sent == [
            ("get_login_info", {}),
            ("get_file", {"file_id": "clip.mp4"}),
        ]
        assert event.actor.external_id == str(ACTOR)
        assert [part.kind for part in event.payload.content] == ["text", "structured", "attachment", "text"]
        video, = _video_parts(event)
        attachment = event.payload.content[2].attachment
        assert attachment.media_type == AttachmentMediaType.VIDEO
        assert video.data["attachment_id"] == attachment.attachment_id
        locator, = attachment.locators
        assert locator.kind == AttachmentLocatorKind.LOCAL_PATH
        assert Path(locator.value).parent == tmp_path / "artifacts"
        assert Path(locator.value).read_bytes() == MP4
        assert "outside.txt" not in json.dumps(event.raw_payload)

        adapter = CurrentContentAdapter()
        for message in (
            adapter.to_user_message(event),
            adapter.to_projected_user_message(_projection(event), source_event=event),
        ):
            assert all(part.type == "text" and part.media is None for part in message.content)
            assert message.content[0].text == "Read this video"
            assert message.content[3].text == "Second line"
            manifest = json.loads(message.content[-1].text.removeprefix("[BEICHEN_MESSAGE_ATTACHMENTS]"))
            assert manifest["source_event_id"] == str(event.event_id)
            reference, = manifest["attachments"]
            assert reference["attachment_id"] == attachment.attachment_id
            assert reference["media_type"] == "video"
            assert reference["content_access"] == "local_or_embedded"
            assert "outside.txt" not in json.dumps(message.model_dump(mode="json"))

        output = tmp_path / "tool-video.mp4"
        tool = MediaSources(None, None, tmp_path)
        copied = tool.materialize({"attachment_id": attachment.attachment_id}, output, _tool_context(event))
        assert copied["attachment_id"] == attachment.attachment_id and output.read_bytes() == MP4

    asyncio.run(run())


@pytest.mark.parametrize("scenario", ["raw_path", "unknown_provider_file", "url_only", "outside_root"])
def test_unreadable_video_cannot_leak_unsafe_locator_or_drop_text(scenario, tmp_path):
    async def run():
        outside = tmp_path / "outside.mp4"
        outside.write_bytes(MP4)
        data = {
            "raw_path": None,
            "unknown_provider_file": {"file_id": "provider-only-id"},
            "url_only": {"url": "http://127.0.0.1:10000/do-not-request"},
            "outside_root": {"file": str(outside)},
        }[scenario]
        server, socket, submitted, sent = _build(tmp_path, actions={
            "get_file": lambda _: _receipt(data),
        })
        assert await server._process_event(socket, _event(
            _segment("text", text="outer survives"),
            _segment("video", file=str(outside) if data is None else "clip.mp4",
                     url=str(outside), file_size=len(MP4)),
        ))
        event, = submitted
        assert event.execution is not None
        assert event.payload.content[0].text == "outer survives"
        assert not any(isinstance(part, AttachmentContentPart) for part in event.payload.content)
        video, = _video_parts(event)
        assert video.data["status"] == "unavailable"
        assert video.data["reason"] == {
            "raw_path": "invalid_media_token",
            "unknown_provider_file": "export_unavailable",
            "url_only": "unsafe_source",
            "outside_root": "unsafe_source",
        }[scenario]
        assert "outside.mp4" not in json.dumps(event.raw_payload)
        assert sent == ([] if data is None else [("get_login_info", {}), ("get_file", {"file_id": "clip.mp4"})])

    asyncio.run(run())


def test_video_declared_size_over_auto_budget_never_fetches_or_claims_missing(tmp_path):
    async def run():
        server, socket, submitted, sent = _build(tmp_path)
        assert await server._process_event(socket, _event(_segment("video", file="long.mp4", file_size="2147483648")))
        assert sent == []
        video, = _video_parts(submitted[0])
        assert video.data == {"status": "unavailable", "reason": "over_auto_read_limit", "size_bytes": 2**31}

    asyncio.run(run())


def test_video_timeout_keeps_outer_text_and_releases_pending_echo(tmp_path, monkeypatch):
    monkeypatch.setattr(onebot_server, "_FORWARD_TIMEOUT_SECONDS", 0.05)

    async def run():
        async def stall(_):
            await asyncio.Event().wait()

        server, socket, submitted, _ = _build(tmp_path, actions={"get_file": stall})
        assert await asyncio.wait_for(server._process_event(socket, _event(
            _segment("text", text="first"), _segment("video", file="clip.mp4", file_size=len(MP4)),
        )), timeout=1)
        assert submitted[0].payload.content[0].text == "first"
        assert _video_parts(submitted[0])[0].data["reason"] == "timeout"
        assert server._pending_echo == {} and server._generation_bound_echoes == {}
        assert await server._process_event(socket, _event(_segment("text", text="next"), message_id=2302))
        assert submitted[1].payload.content[0].text == "next"

    asyncio.run(run())


@pytest.mark.parametrize("mentioned", [True, False])
def test_top_level_video_neither_creates_nor_suppresses_group_mention(mentioned, tmp_path):
    async def run():
        server, socket, submitted, _ = _build(tmp_path, settings={"reply": {"wake_words": ["callme"]}})
        segments = [_segment("video", file="clip.mp4", file_name="callme.mp4", file_size=len(MP4))]
        if mentioned:
            segments.append(_segment("at", qq=str(SELF_ID)))
        assert await server._process_event(socket, _event(*segments, message_type="group", group_id=66000))
        event, = submitted
        assert (event.execution is not None) == mentioned
        assert event.direct_user_interaction == mentioned
        assert (event.reply_target is not None) == mentioned
        assert _video_parts(event)[0].data["status"] == "available"

    asyncio.run(run())


def test_video_and_forward_share_one_fresh_login_receipt(tmp_path):
    async def run():
        server, socket, submitted, sent = _build(tmp_path, actions={
            "get_forward_msg": lambda _: _receipt({"messages": [{
                "user_id": 49999, "message": [_segment("text", text="quoted body")],
            }]}),
        })
        assert await server._process_event(socket, _event(
            _segment("video", file="clip.mp4", file_size=len(MP4)), _segment("forward", id=ROOT_ID),
        ))
        assert sent == [
            ("get_login_info", {}),
            ("get_forward_msg", {"message_id": ROOT_ID}),
            ("get_file", {"file_id": "clip.mp4"}),
        ]
        event, = submitted
        assert [part.kind for part in event.payload.content] == ["structured", "attachment", "structured"]
        assert _video_parts(event)[0].data["status"] == "available"
        assert event.payload.content[-1].data["messages"][0]["content"][0]["text"] == "quoted body"

    asyncio.run(run())


@pytest.mark.parametrize("declared", [None, 100 * 1024**2])
def test_deferred_public_video_uses_existing_attachment_reader_not_ingress_fetch(declared, tmp_path, monkeypatch):
    signed_url = "https://media.example.test/clip.mp4?auth=private-signature"
    called = []

    def fake_download(value, destination, **kwargs):
        called.append(value)
        destination.write_bytes(MP4)

    monkeypatch.setattr(media_sources, "download_public", fake_download)

    async def run():
        server, socket, submitted, sent = _build(tmp_path)
        assert await server._process_event(socket, _event(
            _segment("text", text="Read the video"),
            _segment("video", file="clip.mp4", file_size=declared, url=signed_url)
            if declared is not None else _segment("video", file="clip.mp4", url=signed_url),
        ))
        assert sent == [] and called == []
        event, = submitted
        video, = _video_parts(event)
        attachment = event.payload.content[-1].attachment
        assert video.data["status"] == "remote_reference_requires_validation"
        assert video.data["attachment_id"] == attachment.attachment_id
        locator, = attachment.locators
        assert locator.kind == AttachmentLocatorKind.URL and locator.value == signed_url
        assert signed_url not in json.dumps(event.raw_payload)
        prompt = CurrentContentAdapter().to_projected_user_message(_projection(event), source_event=event)
        assert all(part.type == "text" and part.media is None for part in prompt.content)
        assert "private-signature" not in json.dumps(prompt.model_dump(mode="json"))
        manifest = json.loads(prompt.content[-1].text.removeprefix("[BEICHEN_MESSAGE_ATTACHMENTS]"))
        assert manifest["attachments"][0]["content_access"] == "reference_only"
        assert manifest["attachments"][0]["size_bytes"] == declared
        if declared is None:
            output = tmp_path / "read-by-tool.mp4"
            MediaSources(None, None, tmp_path).materialize(
                {"attachment_id": attachment.attachment_id}, output, _tool_context(event),
            )
            assert called == [signed_url] and output.read_bytes() == MP4

    asyncio.run(run())


@pytest.mark.parametrize("url", [
    "file:///C:/private/video.mp4",
    "http://localhost/video",
    "http://192.168.0.1/video",
    "http://127.1/video",
    "https://owner:secret@media.example.test/video",
    "https://media.example.test\\private",
])
def test_unsafe_deferred_url_never_becomes_attachment(url, tmp_path):
    async def run():
        server, socket, submitted, sent = _build(tmp_path)
        assert await server._process_event(socket, _event(_segment("video", file="clip.mp4", url=url)))
        assert sent == []
        event, = submitted
        assert not any(isinstance(part, AttachmentContentPart) for part in event.payload.content)
        assert _video_parts(event)[0].data["reason"] == "size_unverified"

    asyncio.run(run())


def test_old_unbound_qq_video_is_neither_chat_media_nor_tool_locator(tmp_path):
    async def run():
        server, _, _, _ = _build(tmp_path)
        unverified = tmp_path / "unverified.mp4"
        unverified.write_bytes(MP4)
        legacy = server._connector.bridge.to_inbound_event(server._connector.information_from_onebot_event(
            _event(_segment("text", text="legacy outer"), _segment("video", file="clip.mp4", url=str(unverified))),
        ))
        video = legacy.payload.content[1].attachment
        adapter = CurrentContentAdapter()
        for prompt in (adapter.to_user_message(legacy), adapter.to_projected_user_message(_projection(legacy), source_event=legacy)):
            assert [part.type for part in prompt.content] == ["text", "text"]
            assert "unverified_video_source" in prompt.content[1].text
            assert video.attachment_id not in prompt.content[1].text
            assert "unverified.mp4" not in prompt.content[1].text
        destination = tmp_path / "must-not-read.mp4"
        tool = MediaSources(None, None, tmp_path)
        with pytest.raises(MediaToolError) as rejected:
            tool.materialize({"attachment_id": video.attachment_id}, destination, _tool_context(legacy))
        assert rejected.value.code == "attachment_unavailable" and not destination.exists()

        non_qq = legacy.model_copy(update={"source": legacy.source.model_copy(update={"adapter": "different.connector"})})
        tool.materialize({"attachment_id": video.attachment_id}, destination, _tool_context(non_qq))
        assert destination.read_bytes() == MP4

    asyncio.run(run())


@pytest.mark.parametrize("content_type", ["qq.forwarded_messages.v1", "qq.replied_message.v1"])
def test_current_proved_quoted_video_keeps_media_tool_contract(content_type, tmp_path):
    async def run():
        server, socket, submitted, _ = _build(tmp_path)
        assert await server._process_event(socket, _event(_segment("video", file="clip.mp4", file_size=len(MP4))))
        event, = submitted
        part = event.payload.content[1]
        identity = part.attachment.attachment_id
        quote = StructuredContentPart(content_type=content_type, data={
            "provenance": "quoted_not_authoritative",
            "status": "available",
            "messages": [{"content": [{
                "kind": "attachment", "media_type": "video", "status": "available", "attachment_id": identity,
            }]}],
        })
        event = event.model_copy(update={"payload": event.payload.model_copy(update={"content": [quote, part]})})
        destination = tmp_path / "quote-tool-video.mp4"
        MediaSources(None, None, tmp_path).materialize(
            {"attachment_id": identity}, destination, _tool_context(event),
        )
        assert destination.read_bytes() == MP4

    asyncio.run(run())


def test_cq_video_uses_same_attachment_path_and_keeps_mention_trigger(tmp_path):
    async def run():
        server, socket, submitted, sent = _build(tmp_path)
        assert await server._process_event(socket, _event(
            message_type="group", group_id=66000,
            message=f"[CQ:at,qq={SELF_ID}] [CQ:video,file=clip.mp4,file_size={len(MP4)}] hello",
        ))
        assert submitted[0].execution is not None
        assert _video_parts(submitted[0])[0].data["status"] == "available"
        assert sent[-1] == ("get_file", {"file_id": "clip.mp4"})

    asyncio.run(run())


def test_stale_video_export_does_not_publish_local_or_deferred_attachment(tmp_path, monkeypatch):
    monkeypatch.setattr(onebot_server, "_FORWARD_ACTION_TIMEOUT_SECONDS", 0.06)

    async def run():
        async def replace_connection(_):
            with server._lock:
                server._active_ingress_websocket = object()
                server._advance_connection_generation_locked()
            return _receipt({"base64": base64.b64encode(MP4).decode("ascii")})

        server, socket, submitted, _ = _build(tmp_path, actions={"get_file": replace_connection})
        assert await server._process_event(socket, _event(
            _segment("text", text="outer"),
            _segment("video", file="clip.mp4", file_size=len(MP4),
                     url="https://media.example.test/clip.mp4"),
        ))
        event, = submitted
        assert event.payload.content[0].text == "outer"
        assert not any(isinstance(part, AttachmentContentPart) for part in event.payload.content)
        assert _video_parts(event)[0].data["reason"] == "connection_changed"

    asyncio.run(run())
