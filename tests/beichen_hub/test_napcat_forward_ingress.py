from __future__ import annotations

import asyncio
import base64
import io
import json
import wave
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
    MessagePayload,
    StructuredContentPart,
    SubmissionResult,
    TextContentPart,
    new_run_id,
)
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.state_store import (
    ConnectorIngressStatus,
    RuntimeStateConfig,
    RuntimeStateService,
)
from tests.beichen_hub.test_prompt_source_provenance import _projection


ROOT_ID = "7428119253891874113"
NESTED_ID = "7428119253891874114"
SELF_ID = 30003
OUTER_ACTOR = 20002
QUOTED_ACTOR = 40004
QUOTE_TYPE = "qq.forwarded_messages.v1"
PNG_BYTES = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMB/6XfWEQAAAAASUVORK5CYII="
)


def _segment(kind, **data):
    return {"type": kind, "data": data}


def _text(value):
    return _segment("text", text=value)


def _forward(identifier=ROOT_ID, **data):
    return _segment("forward", id=identifier, **data)


def _child(*segments, account=QUOTED_ACTOR):
    return {
        "time": 1794477519,
        "user_id": account,
        "sender": {
            "user_id": account,
            "nickname": "quoted original",
            "card": "quoted label",
            "role": "owner",
            "token": "private-sender-key",
        },
        "group_id": 55555,
        "message": list(segments),
        "raw_message": "private-raw-message",
    }


def _event(message, **fields):
    return {
        "post_type": "message",
        "message_type": "private",
        "message_id": 10984671,
        "self_id": SELF_ID,
        "user_id": OUTER_ACTOR,
        "sender": {"nickname": "outer speaker"},
        "time": 1794477919,
        "message": message,
        **fields,
    }


def _ok(data):
    return {"status": "ok", "retcode": 0, "data": data}


class _Socket:
    def __init__(self, server, handlers=None):
        self.server = server
        self.remote_address = ("127.0.0.1", 6199)
        self.request_headers = {"X-Self-ID": str(SELF_ID)}
        self.handlers = handlers or {}
        self.actions = []

    async def send(self, encoded):
        request = json.loads(encoded)
        action = request["action"]
        self.actions.append((action, request["params"]))
        if action in self.handlers:
            response = self.handlers[action](request)
            if asyncio.iscoroutine(response):
                response = await response
        elif action == "get_login_info":
            response = _ok({"user_id": SELF_ID, "nickname": "synthetic bot"})
        else:
            raise AssertionError(f"Unexpected action: {action}")
        await self.reply(request, response)

    async def reply(self, request, response):
        await self.server._handle_message(
            self, json.dumps({**response, "echo": request["echo"]})
        )


def _server(tmp_path, *, settings=None, repository=None):
    store = NapCatSettingsStore(tmp_path / "napcat.json", route_provider=lambda: [])
    if settings:
        store.update(settings)
    artifact_dir = tmp_path / "artifacts"
    artifact_dir.mkdir()
    server = OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(settings=store.load()),
        settings_store=store,
        claim_responses=lambda **kwargs: (),
        ack_response=lambda *args, **kwargs: None,
        nack_response=lambda *args, **kwargs: None,
        artifact_dir=artifact_dir,
        ingress_repository=repository,
    )
    submitted = []

    def submit(event):
        submitted.append(event)
        return SubmissionResult(
            event_id=event.event_id,
            run_id=new_run_id(),
            accepted=True,
            scheduled=event.execution is not None,
            current_status=HubRunStatus.QUEUED,
        )

    server._submit_event = submit
    server._loop = asyncio.get_running_loop()
    server._ingress_queue = asyncio.Queue()
    return server, submitted


def _activate(server, socket):
    with server._lock:
        server._active_ingress_websocket = socket
        server._advance_connection_generation_locked()
        server._quote_journal_websocket = socket


def _quotes(event):
    return [
        part.data for part in event.payload.content
        if isinstance(part, StructuredContentPart) and part.content_type == QUOTE_TYPE
    ]


def test_cq_normalization_composes_with_forward_and_everyone_fix(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("quoted body"))]})})
        _activate(server, socket)
        assert await server._process_event(socket, _event(
            f"[CQ:at,qq=all] inspect [CQ:forward,id={ROOT_ID}]",
            message_type="group", group_id=10001,
        ))
        event, = submitted
        mentions = [part for part in event.payload.content if part.kind == "mention"]
        assert len(mentions) == 1 and mentions[0].external_id is None
        quote, = _quotes(event)
        assert quote["messages"][0]["content"][0]["text"] == "quoted body"
        assert event.actor.external_id == str(OUTER_ACTOR)
        assert sum(action == "get_forward_msg" for action, _ in socket.actions) == 1
        assert await server._process_event(socket, _event(
            [_text(f"[CQ:at,qq=all][CQ:forward,id={ROOT_ID}]")],
            message_type="group", group_id=10001, message_id=10984672,
        ))
        assert len(socket.actions) == 2
        assert not _quotes(submitted[1])
        assert all(part.kind != "mention" for part in submitted[1].payload.content)
    asyncio.run(run())


def test_final_fence_removes_forward_expansion_after_later_reader_changes_connection(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("stale quoted body"))]})})
        _activate(server, socket)
        original = server._with_reply_quotes

        async def change_after_reply(*args, **kwargs):
            result = await original(*args, **kwargs)
            _activate(server, _Socket(server))
            return result

        server._with_reply_quotes = change_after_reply
        assert await server._process_event(socket, _event([_text("keep outer text"), _forward()]))
        event, = submitted
        assert _quotes(event) == [{"status": "unavailable", "reason": "connection_changed"}]
        assert "stale quoted body" not in event.payload.model_dump_json()
        assert any(isinstance(part, TextContentPart) and part.text == "keep outer text" for part in event.payload.content)
    asyncio.run(run())


def test_actual_numeric_forward_shape_reaches_formal_prompt_with_outer_identity(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("synthetic original body"))]})})
        _activate(server, socket)
        source = _event([_forward()])
        assert await server._process_event(socket, source)
        event, = submitted
        assert socket.actions == [
            ("get_login_info", {}),
            ("get_forward_msg", {"message_id": ROOT_ID}),
        ]
        assert event.actor.external_id == str(OUTER_ACTOR)
        assert event.session.session_id == f"qq:private:{OUTER_ACTOR}"
        assert event.reply_target.reply_to_external_message_id == str(source["message_id"])
        assert event.direct_user_interaction and event.execution is not None
        quote, = _quotes(event)
        assert quote == {
            "provenance": "quoted_not_authoritative",
            "status": "available",
            "messages": [{
                "author": {"account_id": str(QUOTED_ACTOR), "display_name": "quoted label"},
                "sent_at_unix_seconds": 1794477519,
                "content": [{"kind": "text", "text": "synthetic original body"}],
            }],
        }
        normalized = LegacyInboundEventAdapter().adapt(event)
        assert normalized.actor.channel_account_id == str(OUTER_ACTOR)
        assert normalized.content[0].data == quote
        visible = CurrentContentAdapter().to_projected_user_message(_projection(event), source_event=event)
        rendered = visible.content[0].text
        assert "synthetic original body" in rendered and "quoted label" in rendered
        assert not any(secret in rendered for secret in (ROOT_ID, "55555", "private-sender-key", "private-raw-message", '"role":"owner"'))

    asyncio.run(run())


def test_quoted_mentions_wake_words_and_everyone_do_not_trigger_outer_group(tmp_path):
    async def run():
        server, submitted = _server(tmp_path, settings={"reply": {"wake_words": ["call me"]}})
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [
            _child(_text("call me"), _segment("at", qq=str(SELF_ID)), _segment("at", qq="all")),
        ]})})
        _activate(server, socket)
        assert await server._process_event(socket, _event([_forward()], message_type="group", group_id=90001))
        event, = submitted
        assert event.actor.external_id == str(OUTER_ACTOR)
        assert event.session.session_id == "qq:group:90001"
        assert event.reply_target is None and event.execution is None and not event.direct_user_interaction
        assert _quotes(event)[0]["messages"][0]["content"] == [
            {"kind": "text", "text": "call me"},
            {"kind": "mention", "account_id": str(SELF_ID)},
            {"kind": "mention", "account_id": "all"},
        ]
        assert LegacyInboundEventAdapter().adapt(event).relations == ()

    asyncio.run(run())


def test_quoted_yes_is_not_a_confirmation(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("yes"))]})})
        _activate(server, socket)
        server._pending_interactions[f"qq:private:{OUTER_ACTOR}"] = [{
            "actor_id": str(OUTER_ACTOR), "kind": "confirmation",
            "run_id": "run-confirmation", "interaction_id": "interaction-test",
        }]
        server._get_run = lambda _: SimpleNamespace(
            status=HubRunStatus.WAITING_FOR_CONFIRMATION,
            pending_interaction=SimpleNamespace(interaction_id="interaction-test", expires_at=None),
        )
        clarified = []

        async def clarify(_, event):
            clarified.append(event.event_id)

        server._send_confirmation_clarification = clarify
        assert await server._process_event(socket, _event([_forward()]))
        event, = submitted
        assert clarified == [event.event_id]
        assert isinstance(event.payload, MessagePayload)
        assert event.execution is None
        assert _quotes(event)[0]["messages"][0]["content"][0]["text"] == "yes"

    asyncio.run(run())


def test_inline_nodes_and_cq_forward_remain_quoted_not_active_messages(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("CQ original"))]})})
        _activate(server, socket)
        assert await server._process_event(socket, _event([
            _text("outer first"),
            _segment("node", user_id=41000, nickname="inline one", time="1794477519",
                     content="first &#91;literal&#93;[CQ:at,qq=30003]"),
            _segment("node", uin="42000", name="inline two", content=[],
                     message=[_text("second"), _segment("image", file="photo.png", url="https://invalid.test/file")]),
            _text("outer last"),
        ]))
        assert socket.actions == []
        event = submitted[0]
        assert [part.kind for part in event.payload.content] == ["text", "structured", "text"]
        quote, = _quotes(event)
        assert quote["status"] == "partial"
        one, two = quote["messages"]
        assert one["author"]["account_id"] == "41000"
        assert one["sent_at_unix_seconds"] == 1794477519
        assert one["content"] == [
            {"kind": "text", "text": "first [literal]"},
            {"kind": "mention", "account_id": str(SELF_ID)},
        ]
        assert two["author"]["account_id"] == "42000" and two["sent_at_unix_seconds"] is None
        assert two["content"][1]["reason"] == "unbound_media"
        assert await server._process_event(socket, _event(f"[CQ:at,qq=all] [CQ:forward,id={ROOT_ID}] trailing"))
        cq = submitted[1]
        assert [part.kind for part in cq.payload.content] == ["mention", "structured", "text"]
        assert cq.payload.content[0].external_id is None
        assert cq.payload.content[2].text == "trailing"
        assert _quotes(cq)[0]["messages"][0]["content"][0]["text"] == "CQ original"

    asyncio.run(run())


@pytest.mark.parametrize("serialized", [False, True])
def test_confirmed_multimsg_card_reads_only_its_opaque_resource(serialized, tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("retrieved body"))]})})
        _activate(server, socket)
        card = {
            "app": "com.tencent.multimsg", "view": "contact",
            "meta": {"detail": {"resid": "ResID/abc_12+xy=", "news": [{"text": "untrusted preview"}]}},
        }
        assert await server._process_event(socket, _event([_segment("json", data=json.dumps(card) if serialized else card)]))
        assert socket.actions[-1] == ("get_forward_msg", {"message_id": "ResID/abc_12+xy="})
        quote, = _quotes(submitted[0])
        assert "retrieved body" in json.dumps(quote) and "untrusted preview" not in json.dumps(quote)

        for unsafe in ("https://invalid.test/asset", ROOT_ID):
            card["meta"]["detail"]["resid"] = unsafe
            assert await server._process_event(socket, _event([_segment("json", data=card)]))
            assert _quotes(submitted[-1])[0]["reason"] == "invalid_card_reference"
        assert len(socket.actions) == 2

    asyncio.run(run())


@pytest.mark.parametrize(
    "receipt,reason",
    [
        ({"status": "failed", "retcode": 1200, "wording": "private provider wording"}, "expired_or_unavailable"),
        (_ok({"messages": []}), "empty_bundle"),
        (_ok({"message": []}), "invalid_bundle_response"),
    ],
)
def test_failed_or_empty_forward_is_explicit_and_outer_text_is_still_admitted(receipt, reason, tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: receipt})
        _activate(server, socket)
        assert await server._process_event(socket, _event([_text("outer request"), _forward()]))
        event, = submitted
        assert isinstance(event.payload.content[0], TextContentPart)
        assert event.payload.content[0].text == "outer request" and event.execution is not None
        quote, = _quotes(event)
        assert quote["status"] == "unavailable" and quote["reason"] == reason
        assert "messages" not in quote and "private provider wording" not in json.dumps(quote)

    asyncio.run(run())


def test_stalled_action_send_is_bounded_and_next_message_is_not_poisoned(tmp_path, monkeypatch):
    monkeypatch.setattr(onebot_server, "_FORWARD_TIMEOUT_SECONDS", 0.05, raising=False)

    async def run():
        server, submitted = _server(tmp_path)

        async def stalled_send(_):
            await asyncio.Event().wait()

        socket = _Socket(server, {"get_forward_msg": stalled_send})
        _activate(server, socket)
        assert await asyncio.wait_for(server._process_event(socket, _event([_forward()])), timeout=1)
        assert _quotes(submitted[0])[0]["reason"] == "timeout"
        assert submitted[0].execution is not None
        assert server._pending_echo == {}
        assert server._generation_bound_echoes == {}
        assert await server._process_event(socket, _event([_text("next request")], message_id=10984672))
        assert submitted[1].payload.content[0].text == "next request"

    asyncio.run(run())


def test_nested_content_reuse_cycle_and_depth_limits(tmp_path):
    async def run():
        server, submitted = _server(tmp_path, settings={"forward": {"nested_parse_depth": 1}})
        response = {
            ROOT_ID: [_child(
                _forward(NESTED_ID),
                _forward(NESTED_ID),
                _forward(ROOT_ID),
                _forward("7428119253891874115", content=[_child(_text("inline child"), _forward("7428119253891874116"))]),
            )],
            NESTED_ID: [_child(_text("fetched child"))],
        }
        socket = _Socket(server, {"get_forward_msg": lambda action: _ok({"messages": response[action["params"]["message_id"]]})})
        _activate(server, socket)
        assert await server._process_event(socket, _event([_forward(), _forward()]))
        quote, duplicate_root = _quotes(submitted[0])
        assert quote["status"] == "partial"
        nested, duplicate, cyclic, inline = quote["messages"][0]["content"]
        assert nested["messages"][0]["content"][0]["text"] == "fetched child"
        assert duplicate["reason"] == duplicate_root["reason"] == "duplicate_reference"
        assert cyclic["reason"] == "cyclic_reference"
        assert inline["messages"][0]["content"][1]["reason"] == "depth_limit"
        assert socket.actions == [
            ("get_login_info", {}),
            ("get_forward_msg", {"message_id": ROOT_ID}),
            ("get_forward_msg", {"message_id": NESTED_ID}),
        ]

    asyncio.run(run())


def test_record_and_multibyte_body_budgets(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("short"))] * 130})})
        _activate(server, socket)
        assert await server._process_event(socket, _event([_forward()]))
        quote, = _quotes(submitted[0])
        assert quote["status"] == "partial" and quote["reason"] == "record_or_segment_limit"
        assert len(quote["messages"]) == 100
        body = "\u4f60" * 32000
        socket.handlers["get_forward_msg"] = lambda _: _ok({"messages": [_child(_text(body))]})
        assert await server._process_event(socket, _event([_forward()], message_id=10984672))
        quote, = _quotes(submitted[1])
        text = quote["messages"][0]["content"][0]
        assert quote["status"] == "partial" and text["truncated"]
        assert 0 < len(text["text"].encode("utf-8")) <= 24 * 1024

    asyncio.run(run())


def test_generation_change_discards_old_reply_and_wrong_socket_cannot_supply_it(tmp_path, monkeypatch):
    monkeypatch.setattr(onebot_server, "_FORWARD_ACTION_TIMEOUT_SECONDS", 0.12, raising=False)

    async def run():
        server, submitted = _server(tmp_path)
        replacement = _Socket(server)

        async def wrong_socket(action):
            await replacement.reply(action, _ok({"messages": [_child(_text("wrong socket"))]}))
            return _ok({"messages": [_child(_text("correct socket"))]})

        socket = _Socket(server, {"get_forward_msg": wrong_socket})
        _activate(server, socket)
        assert await server._process_event(socket, _event([_forward()]))
        quote, = _quotes(submitted[0])
        assert quote["messages"][0]["content"][0]["text"] == "correct socket"

        async def stale_socket(_):
            _activate(server, replacement)
            return _ok({"messages": [_child(_text("stale data"))]})

        socket.handlers["get_forward_msg"] = stale_socket
        assert await server._process_event(socket, _event([_text("outer"), _forward()], message_id=10984672))
        assert submitted[1].payload.content[0].text == "outer"
        assert _quotes(submitted[1])[0]["reason"] == "connection_changed"
        assert replacement.actions == []
        assert server._pending_echo == {}
        assert server._generation_bound_echoes == {}

    asyncio.run(run())


def test_durable_ingress_deduplicates_outer_record_and_rejects_account_mismatch(tmp_path):
    async def run():
        state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
        state.start()
        try:
            server, submitted = _server(tmp_path, repository=state.connector_ingress)
            socket = _Socket(server, {"get_forward_msg": lambda _: _ok({"messages": [_child(_text("one quote"))]})})
            _activate(server, socket)
            payload = _event([_forward()])
            encoded = json.dumps(payload)
            for _ in range(2):
                await server._handle_message(socket, encoded)
            await server._drain_durable_ingress(socket)
            await server._handle_message(socket, encoded)
            await server._drain_durable_ingress(socket)
            record = state.connector_ingress.get_by_stable_event(server._stable_event_id(payload))
            assert record.status == ConnectorIngressStatus.COMPLETED
            assert record.raw_payload() == payload and record.attempt_count == 1
            assert len(submitted) == 1 and _quotes(submitted[0])[0]["status"] == "available"
            assert socket.actions.count(("get_forward_msg", {"message_id": ROOT_ID})) == 1

            queued = _event([_forward()], message_id=10984672)
            await server._handle_message(socket, json.dumps(queued))
            other_login = _Socket(server, {"get_login_info": lambda _: _ok({"user_id": 49999})})
            _activate(server, other_login)
            await server._drain_durable_ingress(socket)
            record = state.connector_ingress.get_by_stable_event(server._stable_event_id(queued))
            assert record.status == ConnectorIngressStatus.COMPLETED
            assert _quotes(submitted[1])[0]["reason"] == "account_mismatch"
            assert other_login.actions == [("get_login_info", {})]
        finally:
            state.stop()

    asyncio.run(run())


def test_forward_attachment_ids_are_real_and_unsafe_locators_degrade_only_their_child(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        secret = tmp_path / "outside.txt"
        secret.write_bytes(b"outside root")
        attachment = b"synthetic file"

        def image(request):
            if request["params"]["file"] == "photo.png":
                return _ok({"base64": base64.b64encode(PNG_BYTES).decode("ascii")})
            return _ok({"url": "https://invalid.test/export.png"})

        def file(request):
            if request["params"]["file_id"] == "file-token":
                return _ok({"base64": base64.b64encode(attachment).decode("ascii")})
            return _ok({"file": str(secret)})

        socket = _Socket(server, {
            "get_forward_msg": lambda _: _ok({"messages": [_child(
                _text("readable despite media"),
                _segment("image", file="photo.png", url="https://invalid.test/original", file_size=len(PNG_BYTES)),
                _segment("file", file_id="file-token", file="note.txt", file_size=str(len(attachment))),
                _segment("image", file="url-only.png", beichen_materialized=True),
                _segment("file", file_id="outside-token"),
                _segment("file", file=str(secret), url="https://invalid.test/arbitrary"),
                _segment("file", file_id="large-token", file="large.pdf", file_size=str(2**31)),
            )]}),
            "get_image": image,
            "get_file": file,
        })
        _activate(server, socket)
        assert await server._process_event(socket, _event([_text("outer"), _forward()]))
        event, = submitted
        assert event.execution is not None and event.payload.content[0].text == "outer"
        quote, = _quotes(event)
        assert quote["status"] == "partial"
        inner = quote["messages"][0]["content"]
        assert inner[0]["text"] == "readable despite media"
        media = [part.attachment for part in event.payload.content if isinstance(part, AttachmentContentPart)]
        assert [item.media_type for item in media] == [AttachmentMediaType.IMAGE, AttachmentMediaType.FILE]
        assert [inner[index]["attachment_id"] for index in (1, 2)] == [item.attachment_id for item in media]
        for exported, expected in zip(media, (PNG_BYTES, attachment), strict=True):
            locator, = exported.locators
            assert locator.kind == AttachmentLocatorKind.LOCAL_PATH
            assert Path(locator.value).parent == tmp_path / "artifacts"
            assert Path(locator.value).read_bytes() == expected
        assert [item["reason"] for item in inner[3:6]] == [
            "size_unverified", "size_unverified", "invalid_media_token",
        ]
        assert inner[6] == {
            "kind": "attachment", "media_type": "file",
            "status": "unavailable", "reason": "over_auto_read_limit", "size_bytes": 2**31,
        }
        assert ("get_file", {"file_id": "large-token"}) not in socket.actions
        visible = CurrentContentAdapter().to_projected_user_message(_projection(event), source_event=event)
        texts = "\n".join(part.text or "" for part in visible.content)
        assert all(item.attachment_id in texts for item in media)
        assert "invalid.test" not in texts and "outside.txt" not in texts
        assert str(secret) not in texts and "beichen_materialized" not in texts

    asyncio.run(run())


def test_quoted_audio_and_video_stay_typed_but_only_project_tool_references(tmp_path):
    async def run():
        server, submitted = _server(tmp_path)
        wav = io.BytesIO()
        with wave.open(wav, "wb") as writer:
            writer.setparams((1, 2, 8000, 0, "NONE", "not compressed"))
            writer.writeframes(b"\x00\x00" * 16)
        video = b"\x00\x00\x00\x18ftypmp42" + b"test bytes"
        socket = _Socket(server, {
            "get_forward_msg": lambda _: _ok({"messages": [_child(
                _text("outer model can be text-only"),
                _forward(NESTED_ID, content=[_child(
                    _segment("record", file="voice-token"),
                    _segment("video", file="clip.mp4", file_size=len(video)),
                )]),
            )]}),
            "get_record": lambda _: _ok({"base64": base64.b64encode(wav.getvalue()).decode("ascii")}),
            "get_file": lambda _: _ok({"base64": base64.b64encode(video).decode("ascii")}),
        })
        _activate(server, socket)
        assert await server._process_event(socket, _event([_forward()]))
        event, = submitted
        assert socket.actions[-2:] == [
            ("get_record", {"file": "voice-token", "out_format": "wav"}),
            ("get_file", {"file_id": "clip.mp4"}),
        ]
        media = [part.attachment for part in event.payload.content if isinstance(part, AttachmentContentPart)]
        assert [item.media_type for item in media] == [AttachmentMediaType.AUDIO, AttachmentMediaType.VIDEO]
        assert media[0].mime_type == "audio/wav"
        projection = _projection(event)
        adapter = CurrentContentAdapter()
        for rendered in (adapter.to_user_message(event), adapter.to_projected_user_message(projection, source_event=event)):
            assert all(part.type == "text" and part.media is None for part in rendered.content)
            texts = [part.text for part in rendered.content]
            references = [item for item in texts if item.startswith("[BEICHEN_QUOTED_ATTACHMENT]")]
            assert len(references) == 2
            manifest = json.loads(texts[-1].removeprefix("[BEICHEN_MESSAGE_ATTACHMENTS]"))
            assert manifest["source_event_id"] == str(event.event_id)
            assert [item["attachment_id"] for item in manifest["attachments"]] == [item.attachment_id for item in media]
            assert all(item["content_access"] == "local_or_embedded" for item in manifest["attachments"])
            assert not any("napcat-forward-record-" in item and '"path":' in item for item in texts)

        # An unrelated structured part cannot turn ordinary audio into a quote.
        quote = event.payload.content[0].model_copy(update={"content_type": "untrusted.user.json"})
        other = event.model_copy(update={"payload": event.payload.model_copy(update={
            "content": [quote, *event.payload.content[1:]],
        })})
        ordinary = adapter.to_user_message(other)
        assert ordinary.content[1].type == "audio"
        assert "unverified_video_source" in ordinary.content[2].text
        assert media[1].attachment_id not in ordinary.content[-1].text

    asyncio.run(run())
