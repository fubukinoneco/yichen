from __future__ import annotations

import asyncio
import base64
import hashlib
import json
import threading
import time
from datetime import datetime, timezone
from pathlib import Path

import pytest

from core.beichen_hub.connectors import NapCatQQConnector, NapCatSettingsStore, OneBotReverseWebSocketServer
from core.beichen_hub.connectors import onebot_server
from core.beichen_hub.connectors.napcat_reply import QQ_REPLY_IMAGE_PROOF
from core.beichen_hub.contracts import (
    AttachmentContentPart, HubRunStatus, StructuredContentPart, SubmissionResult, new_run_id,
)
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.prompting.content_adapter import CurrentContentAdapter
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from tests.beichen_hub.runtime_state_fixtures import legacy_runtime_database
from tests.beichen_hub.test_onebot_server import _delivery
from tests.beichen_hub.test_prompt_source_provenance import _projection


BOT = 30003
PEER = 20002
QUOTE_ID = -934561
OUTER_ID = 433987
TIME = 1794477519
QUOTE = "qq.replied_message.v1"
PNG = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMB/6XfWEQAAAAASUVORK5CYII="


def seg(kind, **data):
    return {"type": kind, "data": data}


def text(value):
    return seg("text", text=value)


def reply(identifier=str(QUOTE_ID), **data):
    return seg("reply", id=identifier, **data)


def event(*parts, **fields):
    return {
        "post_type": "message", "message_type": "private", "sub_type": "friend", "self_id": BOT,
        "user_id": PEER, "message_id": OUTER_ID, "time": TIME + 20, "message": list(parts), **fields,
    }


def quoted(*parts, **fields):
    return event(
        *parts, message_id=QUOTE_ID, time=TIME,
        sender={"user_id": PEER, "nickname": "quoted label", "role": "owner", "token": "sender-secret"},
        raw_message="raw-secret", metadata={"token": "private-metadata-secret"}, **fields,
    )


def ok(data):
    return {"status": "ok", "retcode": 0, "data": data}


class Socket:
    def __init__(self, server, handlers=None, *, account=BOT):
        self.server = server
        self.handlers = handlers or {}
        self.actions = []
        self.request_headers = {"X-Self-ID": str(account)}

    async def send(self, encoded):
        request = json.loads(encoded)
        action = request["action"]
        self.actions.append((action, request["params"]))
        if action in self.handlers:
            response = self.handlers[action](request)
            if asyncio.iscoroutine(response):
                response = await response
        elif action == "get_login_info":
            response = ok({"user_id": BOT})
        else:
            raise AssertionError(f"Unexpected action: {action}")
        if response is not None:
            await self.receive(request, response)

    async def receive(self, request, response):
        await self.server._handle_message(self, json.dumps({**response, "echo": request["echo"]}))


class HandshakeSocket(Socket):
    def __init__(self, server, frames, *, host, token=None, include_header=True, drain=True):
        super().__init__(server, {"get_msg": lambda _: {"status": "failed", "retcode": 100, "data": None}})
        self.remote_address = (host, 33911)
        self.frames = frames
        self.drain = drain
        if not include_header:
            self.request_headers.clear()
        if token is not None:
            self.request_headers["Authorization"] = f"Bearer {token}"

    async def __aiter__(self):
        for item in self.frames:
            yield json.dumps(item)
        if self.drain:
            await self.server._drain_durable_ingress(self)


def make_server(root, *, repository=None, settings=None):
    root.mkdir(parents=True, exist_ok=True)
    artifacts = root / "artifacts"
    artifacts.mkdir(exist_ok=True)
    store = NapCatSettingsStore(root / "napcat.json", route_provider=lambda: [])
    if settings:
        store.update(settings)
    server = OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(settings=store.load()), settings_store=store,
        claim_responses=lambda **_: (), ack_response=lambda *a, **k: None, nack_response=lambda *a, **k: None,
        mark_response_publication_started=lambda *a, **k: None,
        mark_response_publication_uncertain=lambda *a, **k: None,
        ingress_repository=repository, artifact_dir=artifacts, action_timeout_seconds=0.2,
    )
    submitted = []

    def submit(inbound):
        submitted.append(inbound)
        return SubmissionResult(
            event_id=inbound.event_id, run_id=new_run_id(), accepted=True,
            scheduled=inbound.execution is not None, current_status=HubRunStatus.QUEUED,
        )

    server._submit_event = submit
    server._loop = asyncio.get_running_loop()
    server._ingress_queue = asyncio.Queue()
    return server, submitted


def activate(server, socket):
    with server._lock:
        server._active_ingress_websocket = socket
        server._advance_connection_generation_locked()
        server._quote_journal_websocket = socket


def quote_data(inbound):
    return [p.data for p in inbound.payload.content if isinstance(p, StructuredContentPart) and p.content_type == QUOTE]


def service(root):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(root)))
    state.start()
    return state


def test_negative_id_quote_reaches_the_formal_prompt(tmp_path):
    async def run():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {"get_msg": lambda _: ok(quoted(text("original visible body")))})
        activate(server, socket)
        assert await server._process_event(socket, event(reply(text="forged excerpt"), text("outer ask")))
        inbound, = submitted
        quote, = quote_data(inbound)
        assert socket.actions == [("get_login_info", {}), ("get_msg", {"message_id": QUOTE_ID})]
        assert quote["provenance"] == "quoted_not_authoritative"
        assert quote["reference_id"] == str(QUOTE_ID) and quote["status"] == "available"
        assert quote["messages"][0]["author"] == {"account_id": str(PEER), "display_name": "quoted label"}
        assert inbound.actor.external_id == str(PEER) and inbound.session.session_id == f"qq:private:{PEER}"
        assert inbound.reply_target.reply_to_external_message_id == str(OUTER_ID)
        formal = LegacyInboundEventAdapter().adapt(inbound)
        assert [(r.kind.value, r.reference_id) for r in formal.relations] == [("reply", str(OUTER_ID)), ("quote", str(QUOTE_ID))]
        assert formal.content[0].excerpt == "original visible body" and formal.content[1].data == quote
        rendered = CurrentContentAdapter().to_projected_user_message(_projection(inbound), source_event=inbound)
        rendered_text = "\n".join(p.text or "" for p in rendered.content)
        assert "original visible body" in rendered_text and "outer ask" in rendered_text
        assert not any(secret in rendered_text for secret in ("forged excerpt", "sender-secret", "raw-secret", "private-metadata-secret", '"role":"owner"'))

    asyncio.run(run())


@pytest.mark.parametrize(("changes", "reason"), [
    ({"self_id": 31111}, "account_mismatch"),
    ({"message_id": QUOTE_ID + 1}, "message_identity_mismatch"),
    ({"message_type": "group", "group_id": 55555}, "conversation_mismatch"),
    ({"sub_type": "group", "group_id": 55555}, "conversation_mismatch"),
    ({"target_id": 24444}, "conversation_mismatch"),
    ({"user_id": 24444, "sender": {"user_id": 24444}}, "conversation_mismatch"),
    ({"user_id": BOT, "sender": {"user_id": BOT}}, "private_peer_unverified"),
    ({"time": TIME + 21}, "message_time_mismatch"),
])
def test_mismatched_reply_receipts_keep_outer_message_only(tmp_path, changes, reason):
    async def run():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {"get_msg": lambda _: ok({**quoted(text("forbidden payload"), seg("image", file="forbidden_image")), **changes})})
        activate(server, socket)
        assert await server._process_event(socket, event(reply(), text("outer still here")))
        inbound, = submitted
        assert [action for action, _ in socket.actions] == ["get_login_info", "get_msg"]
        quote, = quote_data(inbound)
        assert quote["status"] == "unavailable" and quote["reason"] == reason and not quote["messages"]
        assert "forbidden payload" not in inbound.model_dump_json() and "outer still here" in inbound.model_dump_json()

    asyncio.run(run())


def test_scope_and_cycle_limits_leave_nested_mentions_non_triggering(tmp_path):
    async def run():
        server, submitted = make_server(tmp_path, settings={"reply": {"wake_words": ["invoke bot"]}})
        body = quoted(text("invoke bot"), seg("at", qq=str(BOT)), seg("at", qq="all"), reply(str(OUTER_ID)), reply("-5"))
        socket = Socket(server, {"get_msg": lambda _: ok({**body, "message_type": "group", "group_id": 55555, "sub_type": "normal"})})
        activate(server, socket)
        assert await server._process_event(socket, event(
            reply(), reply(), reply(str(OUTER_ID)), reply(True), reply("-8"), text("ordinary group message"),
            message_type="group", group_id=55555, sub_type="normal",
        ))
        inbound, = submitted
        assert inbound.reply_target is None and not inbound.direct_user_interaction and inbound.execution is None
        quotes = quote_data(inbound)
        assert [item["reason"] for item in quotes] == [
            "some_content_unavailable", "duplicate_reference", "cyclic_reference", "invalid_reference", "reference_limit",
        ]
        assert [item.get("reason") for item in quotes[0]["messages"][0]["content"][-2:]] == ["cyclic_reference", "depth_limit"]
        assert socket.actions == [("get_login_info", {}), ("get_msg", {"message_id": QUOTE_ID})]
        formal = LegacyInboundEventAdapter().adapt(inbound)
        assert {relation.kind.value for relation in formal.relations} == {"quote"}
        assert not any(getattr(part, "kind", None) == "mention" for part in formal.content)

    asyncio.run(run())


def test_group_scope_mismatch_does_not_project_foreign_body(tmp_path):
    async def run():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {"get_msg": lambda _: ok(quoted(text("other group"), message_type="group", group_id=12345))})
        activate(server, socket)
        assert await server._process_event(socket, event(reply(), message_type="group", group_id=55555))
        assert quote_data(submitted[0])[0]["reason"] == "conversation_mismatch"

    asyncio.run(run())


def test_cq_body_is_parsed_without_turning_literal_array_text_into_references(tmp_path):
    from core.beichen_hub.connectors.napcat_message import normalize_onebot_message

    async def run():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {"get_msg": lambda _: ok(quoted(message="body&#91;&#93;[CQ:at,qq=30003][CQ:reply,id=-5]"))})
        activate(server, socket)
        inbound, _ = normalize_onebot_message(f"[CQ:reply,id={QUOTE_ID}]ask")
        assert await server._process_event(socket, event(message=inbound))
        assert quote_data(submitted[0])[0]["messages"][0]["content"] == [
            {"kind": "text", "text": "body[]"}, {"kind": "mention", "account_id": str(BOT)},
            {"kind": "reply", "reference_id": "-5", "status": "unavailable", "reason": "depth_limit"},
        ]
        assert await server._process_event(socket, event(text(f"[CQ:reply,id={QUOTE_ID}]literal"), message_id=OUTER_ID + 1))
        assert not quote_data(submitted[1]) and len(socket.actions) == 2

    asyncio.run(run())


@pytest.mark.parametrize("connection_changes", [False, True])
def test_timeout_or_socket_generation_change_is_isolated(tmp_path, monkeypatch, connection_changes):
    monkeypatch.setattr(onebot_server, "_FORWARD_TIMEOUT_SECONDS", 0.06)

    async def run():
        server, submitted = make_server(tmp_path)

        async def get_msg(request):
            if connection_changes:
                replacement = Socket(server)
                activate(server, replacement)
                await replacement.receive(request, ok(quoted(text("wrong socket body"))))
            else:
                await asyncio.sleep(2)

        socket = Socket(server, {"get_msg": get_msg})
        activate(server, socket)
        assert await server._process_event(socket, event(reply(), text("keep outer")))
        quote, = quote_data(submitted[0])
        assert quote["reason"] == ("connection_changed" if connection_changes else "timeout")
        assert not server._pending_echo and not server._generation_bound_echoes
        assert "wrong socket body" not in submitted[0].model_dump_json()

    asyncio.run(run())


@pytest.mark.parametrize("settings,account", [({"whitelist": {"enabled": True}}, BOT), (None, BOT + 1)])
def test_unauthorized_outer_scope_never_reads_quote(tmp_path, settings, account):
    async def run():
        server, submitted = make_server(tmp_path, settings=settings)
        socket = Socket(server, account=account)
        activate(server, socket)
        assert await server._process_event(socket, event(reply()))
        quote, = quote_data(submitted[0])
        assert quote["reason"] == ("read_not_allowed" if settings else "account_mismatch")
        assert [action for action, _ in socket.actions] == ([] if settings else ["get_login_info"])

    asyncio.run(run())


def test_reply_and_forward_share_login_and_a_single_submit(tmp_path):
    async def run():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {
            "get_forward_msg": lambda _: ok({"messages": [quoted(text("forward content"))]}),
            "get_msg": lambda _: ok(quoted(text("reply content"))),
        })
        activate(server, socket)
        assert await server._process_event(socket, event(reply(), seg("forward", id="7428119253891874113")))
        inbound, = submitted
        assert [action for action, _ in socket.actions] == ["get_login_info", "get_forward_msg", "get_msg"]
        assert "forward content" in inbound.model_dump_json() and "reply content" in inbound.model_dump_json()

    asyncio.run(run())


def test_quote_text_and_segment_budgets_mark_a_partial_read(tmp_path):
    async def run():
        server, submitted = make_server(tmp_path)
        body = quoted(text("\u8bfb" * 10000), *(seg("face", id="12") for _ in range(60)))
        socket = Socket(server, {"get_msg": lambda _: ok(body)})
        activate(server, socket)
        assert await server._process_event(socket, event(reply(), text("outer unchanged")))
        inbound, = submitted
        quote, = quote_data(inbound)
        entries = quote["messages"][0]["content"]
        assert quote["status"] == "partial" and len(entries) == 48 and entries[0]["truncated"]
        assert len(entries[0]["text"].encode("utf-8")) <= 8 * 1024
        assert len(inbound.payload.content[0].excerpt.encode("utf-8")) <= 256
        assert inbound.payload.content[-1].text == "outer unchanged"

    asyncio.run(run())


def test_quote_media_requires_current_image_receipt_and_never_fetches_untrusted_url(tmp_path):
    async def run():
        server, submitted = make_server(tmp_path)
        socket = Socket(server, {
            "get_msg": lambda _: ok(quoted(text("quoted text"), seg("image", file="image_id.png", file_size=len(base64.b64decode(PNG))), seg("video", file="http://127.0.0.1/private", url="http://127.0.0.1/private"))),
            "get_image": lambda _: ok({"base64": PNG}),
        })
        activate(server, socket)
        assert await server._process_event(socket, event(reply()))
        inbound, = submitted
        quote, = quote_data(inbound)
        part, = [p for p in inbound.payload.content if isinstance(p, AttachmentContentPart)]
        entries = quote["messages"][0]["content"]
        assert quote["status"] == "partial" and entries[1]["attachment_id"] == part.attachment.attachment_id
        assert entries[2]["reason"] == "invalid_media_token"
        assert [action for action, _ in socket.actions] == ["get_login_info", "get_msg", "get_image"]
        locator, = part.attachment.locators
        assert Path(locator.value).is_relative_to(tmp_path / "artifacts")
        assert Path(locator.value).read_bytes() == base64.b64decode(PNG)
        adapter = CurrentContentAdapter()
        prompt = adapter.to_projected_user_message(_projection(inbound), source_event=inbound)
        image, = [p for p in prompt.content if p.type == "image"]
        assert image.media.asset_id == part.attachment.attachment_id
        assert image.media.metadata[QQ_REPLY_IMAGE_PROOF] == str(inbound.event_id)
        rendered = "\n".join(p.text or "" for p in prompt.content)
        assert "BEICHEN_QUOTED_ATTACHMENT" not in rendered and part.attachment.attachment_id in rendered
        assert "127.0.0.1" not in rendered and PNG not in rendered and locator.value not in rendered

        unsealed = part.attachment.model_copy(update={"metadata": {}})
        old_event = inbound.model_copy(update={"payload": inbound.payload.model_copy(update={"content": [
            item.model_copy(update={"attachment": unsealed}) if item is part else item
            for item in inbound.payload.content
        ]})})
        old_prompt = adapter.to_projected_user_message(_projection(old_event), source_event=old_event)
        assert not any(item.type == "image" for item in old_prompt.content)
        assert "BEICHEN_QUOTED_ATTACHMENT" in "\n".join(p.text or "" for p in old_prompt.content)

    asyncio.run(run())


def test_completed_message_sent_reuses_only_same_account_and_peer_journal(tmp_path):
    state = service(tmp_path / "state")

    async def run():
        repository = state.connector_ingress
        server, submitted = make_server(tmp_path, repository=repository)
        socket = Socket(server)
        activate(server, socket)
        original = {
            **quoted(text("locally received bot text")), "post_type": "message_sent", "user_id": BOT,
            "target_id": PEER, "sender": {"user_id": BOT},
        }
        await server._handle_message(socket, json.dumps(original))
        await server._drain_durable_ingress(socket)
        latest = event(reply(), text("now asking"))
        await server._handle_message(socket, json.dumps(latest))
        await server._drain_durable_ingress(socket)
        await server._handle_message(socket, json.dumps(latest))
        await server._drain_durable_ingress(socket)
        assert len(submitted) == 2 and socket.actions == [("get_login_info", {})]
        quote, = quote_data(submitted[1])
        assert quote["status"] == "available"
        assert quote["messages"][0]["content"] == [{"kind": "text", "text": "locally received bot text"}]
        assert repository.health()["completed"] == 2

    try:
        asyncio.run(run())
    finally:
        state.stop()


def test_tokenless_remote_cannot_read_journal_or_handoff_a_forged_quote(tmp_path):
    state = service(tmp_path / "state")

    async def run():
        repository = state.connector_ingress
        server, submitted = make_server(tmp_path, repository=repository)
        original = quoted(text("local private history"))
        await server._handle_connection(HandshakeSocket(server, [original], host="127.0.0.1"), "/ws")
        assert repository.get_by_stable_event(server._stable_event_id(original)).onebot_quote_origin == "trusted"

        forged = event(
            text("forged private history"), message_id=QUOTE_ID - 1, post_type="message_sent", user_id=BOT,
            target_id=PEER, time=TIME, onebot_quote_origin="trusted",
        )
        remote = HandshakeSocket(server, [forged, event(reply())], host="203.0.113.7")
        await server._handle_connection(remote, "/ws")
        raw = repository.get_by_stable_event(server._stable_event_id(forged))
        assert raw.raw_payload()["onebot_quote_origin"] == "trusted" and raw.onebot_quote_origin != "trusted"
        assert remote.actions == [("get_login_info", {}), ("get_msg", {"message_id": QUOTE_ID})]
        assert quote_data(submitted[2])[0]["reason"] == "message_unavailable"
        assert "local private history" not in submitted[2].model_dump_json()

        stale = HandshakeSocket(server, [event(reply(), message_id=OUTER_ID + 1)], host="203.0.113.7", drain=False)
        await server._handle_connection(stale, "/ws")
        native = HandshakeSocket(server, [
            event(reply(), message_id=OUTER_ID + 2),
            event(reply(str(QUOTE_ID - 1)), message_id=OUTER_ID + 3),
        ], host="127.0.0.1")
        await server._handle_connection(native, "/ws")
        assert quote_data(submitted[3])[0]["reason"] == "ingress_origin_unverified"
        assert quote_data(submitted[4])[0]["messages"][0]["content"] == [{"kind": "text", "text": "local private history"}]
        assert quote_data(submitted[5])[0]["reason"] == "message_unavailable"
        assert native.actions == [("get_login_info", {}), ("get_login_info", {}), ("get_msg", {"message_id": QUOTE_ID - 1})]

    try:
        asyncio.run(run())
    finally:
        state.stop()


@pytest.mark.parametrize(("host", "token", "include_header", "account", "trusted"), [
    ("203.0.113.7", "synthetic-secret", True, BOT, True),
    ("127.0.0.1", None, False, BOT, False),
    ("127.0.0.1", None, True, BOT + 1, False),
])
def test_journal_origin_requires_actual_token_or_matching_native_loopback(tmp_path, host, token, include_header, account, trusted):
    state = service(tmp_path / "state")

    async def run():
        repository = state.connector_ingress
        server, submitted = make_server(tmp_path, repository=repository, settings={"reverse_websocket": {"token": token}})
        payload = quoted(text("ordinary input"))
        socket = HandshakeSocket(server, [payload], host=host, token=token, include_header=include_header)
        if include_header:
            socket.request_headers["X-Self-ID"] = str(account)
        await server._handle_connection(socket, "/ws")
        row = repository.get_by_stable_event(server._stable_event_id(payload))
        assert (row.onebot_quote_origin == "trusted") is trusted
        assert len(submitted) == 1 and row.status.value == "completed"

    try:
        asyncio.run(run())
    finally:
        state.stop()


@pytest.mark.parametrize("mode", ["success", "wrong_peer", "different_body", "old_time", "wrong_socket", "invalid_ack", "sqlite_locked"])
def test_private_delivery_receipt_proves_exact_body_without_new_sends(tmp_path, monkeypatch, mode):
    root = tmp_path / "state"
    state = service(root)
    receipt_written = threading.Event()
    release_receipt = threading.Event()
    receipt_errors = []

    async def send():
        server, submitted = make_server(tmp_path, repository=state.connector_ingress)
        assert not submitted
        acked = []
        server._ack_response = lambda response_id, **_: acked.append(response_id)
        original = state.connector_ingress.bind_onebot_private_reply_receipt

        def bind(**fields):
            try:
                if mode == "sqlite_locked":
                    assert release_receipt.wait(2)
                original(**fields)
            except Exception as exc:
                receipt_errors.append(type(exc))
                raise
            finally:
                receipt_written.set()

        monkeypatch.setattr(state.connector_ingress, "bind_onebot_private_reply_receipt", bind)

        async def sent(request):
            if mode == "wrong_socket":
                await Socket(server).receive(request, ok({"message_id": QUOTE_ID}))
                return None
            if mode == "invalid_ack":
                return {"status": "failed", "retcode": 9, "data": {"message_id": QUOTE_ID}}
            return ok({"message_id": QUOTE_ID})

        socket = Socket(server, {"send_private_msg": sent})
        activate(server, socket)
        delivery = _delivery()
        if mode == "sqlite_locked":
            with state._database._lock:
                try:
                    await asyncio.wait_for(server._deliver_response(socket, delivery), timeout=0.5)
                    assert acked == [delivery.response.response_id] and not receipt_written.is_set()
                finally:
                    release_receipt.set()
                assert await asyncio.to_thread(receipt_written.wait, 1)
                assert receipt_errors == [TimeoutError]
        else:
            await server._deliver_response(socket, delivery)
            assert acked == ([] if mode == "invalid_ack" else [delivery.response.response_id])
        assert [action for action, _ in socket.actions] == ["send_private_msg"]
        assert not server._pending_private_reply_proofs
        if mode not in {"wrong_socket", "invalid_ack"}:
            assert await asyncio.to_thread(receipt_written.wait, 1)
        else:
            assert not server._reply_receipt_call.health()["worker_started"]

    try:
        asyncio.run(send())
    finally:
        state.stop()

    # Use a different server and re-open SQLite; no in-memory proof crosses this boundary.
    state = service(root)

    async def receive():
        server, submitted = make_server(tmp_path, repository=state.connector_ingress)
        now = int(time.time())
        body = {
            **quoted(text("different private body" if mode == "different_body" else "hello qq")),
            "user_id": BOT, "sender": {"user_id": BOT, "nickname": "ambiguous result label"},
            "time": now - (121 if mode == "old_time" else 0),
        }
        socket = Socket(server, {"get_msg": lambda _: ok(body)})
        activate(server, socket)
        assert await server._process_event(socket, event(reply(), user_id=26666 if mode == "wrong_peer" else PEER, time=now + 1))
        quote, = quote_data(submitted[0])
        assert [action for action, _ in socket.actions] == ["get_login_info", "get_msg"]
        if mode == "success":
            assert quote["messages"][0]["content"] == [{"kind": "text", "text": "hello qq"}]
            assert quote["messages"][0]["author"]["display_name"] == str(BOT)
            assert quote["messages"][0]["sent_at_unix_seconds"] is None
        else:
            assert quote["reason"] == "private_peer_unverified" and not quote["messages"]

    try:
        asyncio.run(receive())
    finally:
        state.stop()


def test_runtime_state_v29_migration_and_private_receipt_id_collision(tmp_path):
    from core.beichen_hub.state_store.config import RuntimeStateConfigStore

    config = RuntimeStateConfig(data_directory=str(tmp_path))
    path = RuntimeStateConfigStore.database_path(config)
    legacy = quoted(text("unproven old journal"), onebot_quote_origin="trusted")
    raw_payload = json.dumps(
        legacy, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False,
    )
    digest = hashlib.sha256(raw_payload.encode("utf-8")).hexdigest()
    now = datetime.now(timezone.utc).isoformat()
    version_sql = "SELECT value FROM schema_meta WHERE key = 'schema_version'"
    settings_sql = "SELECT key, value FROM schema_meta WHERE key <> 'schema_version' ORDER BY key"
    spool_sql = "SELECT * FROM connector_ingress_spool ORDER BY spool_id"
    caller_access_tables = (
        "sequence_caller_access_state",
        "sequence_caller_access_operations",
    )
    with legacy_runtime_database(path, version=29) as connection:
        assert connection.execute(version_sql).fetchone()[0] == "29"
        tables = {
            row["name"] for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
        assert tables.isdisjoint(("onebot_private_reply_receipts", *caller_access_tables))
        assert "onebot_quote_origin" not in {
            row["name"] for row in connection.execute("PRAGMA table_info(connector_ingress_spool)")
        }
        # Observe committed steps without substituting the production migrator.
        connection.execute(
            "CREATE TABLE test_schema_steps (old_version TEXT, new_version TEXT)"
        )
        connection.execute(
            """CREATE TRIGGER test_schema_version_update
            AFTER UPDATE OF value ON schema_meta WHEN OLD.key = 'schema_version'
            BEGIN
                INSERT INTO test_schema_steps VALUES (OLD.value, NEW.value);
            END"""
        )
        connection.execute(
            "INSERT INTO schema_meta(key, value) VALUES (?, ?)",
            ("test_legacy_setting", '  {"retained": true}  '),
        )
        connection.execute(
            """INSERT INTO connector_ingress_spool (
                spool_id, stable_event_id, connector_instance_id, config_revision, raw_payload_json,
                raw_payload_sha256, status, attempt_count, next_attempt_at, created_at, updated_at, completed_at
            ) VALUES ('legacy-spool', 'legacy-event', 'napcat-main', 'legacy-config', ?, ?,
                      'completed', 2, ?, ?, ?, ?)""",
            (raw_payload, digest, now, now, now, now),
        )
        original_spool = dict(connection.execute(spool_sql).fetchone())
        original_settings = [tuple(row) for row in connection.execute(settings_sql)]

    keys = dict(
        connector_instance_id="napcat-main", self_id=str(BOT), message_id=QUOTE_ID,
        peer_id=str(PEER), body_sha256="a" * 64,
    )
    collision = {**keys, "peer_id": "24000"}
    observed_at = time.time()
    receipts_sql = "SELECT * FROM onebot_private_reply_receipts"
    for reopened in (False, True):
        state = service(tmp_path)
        try:
            db = state._database
            assert db.read_one(version_sql)[0] == "31"
            assert [
                tuple(row) for row in db.read_all(
                    "SELECT old_version, new_version FROM test_schema_steps ORDER BY rowid"
                )
            ] == [("29", "30"), ("30", "31")]
            assert [dict(row) for row in db.read_all(spool_sql)] == [
                {**original_spool, "onebot_quote_origin": None}
            ]
            assert [tuple(row) for row in db.read_all(settings_sql)] == original_settings
            for table in caller_access_tables:
                assert not db.read_all(f"SELECT * FROM {table}")
            repository = state.connector_ingress
            record = repository.get("legacy-spool")
            assert record is not None
            assert record.raw_payload() == legacy
            assert record.onebot_quote_origin is None
            assert not repository.recent_onebot_messages(
                connector_instance_id="napcat-main", self_id=str(BOT), message_ids=(QUOTE_ID,),
            )
            if not reopened:
                assert not db.read_all(receipts_sql)
                repository.bind_onebot_private_reply_receipt(**keys, observed_at_unix=observed_at)
                assert repository.has_onebot_private_reply_receipt(**keys, sent_at_unix=int(observed_at))
                repository.bind_onebot_private_reply_receipt(**collision, observed_at_unix=observed_at)
            assert not repository.has_onebot_private_reply_receipt(**keys, sent_at_unix=int(observed_at))
            assert not repository.has_onebot_private_reply_receipt(**collision, sent_at_unix=int(observed_at))
            assert [dict(row) for row in db.read_all(receipts_sql)] == [
                {**keys, "body_sha256": None, "observed_at_unix": observed_at}
            ]
        finally:
            state.stop()
